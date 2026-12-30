#!/usr/bin/env python3
"""Control run (`lightning-v2-repro`): current trainer on exact v2 rows & colab_track_a.ipynb settings.

Reuses an active A100-SXM4-80GB session (e.g. right after Stage B Step 1 teacher dev scoring):
  1. Stops llama-server to free VRAM and resets VM hard cap to 4.5h.
  2. Splits original `lightning-v2-synth-raw.jsonl` with `build_dataset.py split --val-ratio 0.15 --seed 42`.
  3. Trains with current `train_lora.py` using exact `colab_track_a.ipynb` settings:
     --epochs 3 --batch-size 2 --grad-accum 16 --lr 1e-4 --lora-r 16 --lora-alpha 32
     --label-smoothing 0.05 --pos-weight 2.0 --kl-alpha 0.35 --pad-multiple 256 --seed 42 --merge
  4. Exports imatrix GGUF (`Q4_K_M`), downloads & SHA-256 verifies artifacts into
     `<archive-dir>/lightning-v2-repro/`, verifies `ADAPTER_LOAD_OK` on the VM,
     refreshes `<archive-dir>/manifest.json`, and releases GPU.
"""
from __future__ import annotations

import argparse
import gzip
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from colab_phase_c_archive import (  # noqa: E402
    LLAMA_COMMIT,
    SESSION,
    build_and_verify_manifest,
    build_verified_watchdog_shell,
    check_min_free_gib,
    download_and_verify,
    env_with_path,
    mark_local_artifacts_verified,
    parse_sha_file,
    run_adapter_load_post_check,
    run_remote_bash,
    sanitize_log_file,
    stop_session,
    utc_now,
)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo-root", type=Path, required=True)
    ap.add_argument("--archive-dir", type=Path, required=True)
    ap.add_argument("--v2-raw-jsonl", type=Path, required=True)
    ap.add_argument("--finetune-zip", type=Path, required=True)
    ap.add_argument("--quants", default="Q4_K_M")
    ap.add_argument("--keep-session", action="store_true", help="Keep session alive after verification (default: release)")
    args = ap.parse_args()

    env = env_with_path()
    quants = [q.strip() for q in args.quants.split(",") if q.strip()]
    gguf_names = [f"attune-lightning-4b-v2-repro-{q}.gguf" for q in quants]
    script_git_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.repo_root, text=True).strip()

    # Compress v2 raw JSONL for fast upload (~4 MiB instead of 55 MiB)
    with tempfile.TemporaryDirectory() as td:
        gz_path = Path(td) / "lightning-v2-synth-raw.jsonl.gz"
        with args.v2_raw_jsonl.open("rb") as fi, gzip.open(gz_path, "wb", compresslevel=6) as fo:
            shutil.copyfileobj(fi, fo)
        subprocess.run(["colab", "upload", "-s", SESSION, str(args.finetune_zip), "/content/finetune.zip"], env=env, check=True, timeout=180)
        subprocess.run(["colab", "upload", "-s", SESSION, str(gz_path), "/content/lightning-v2-synth-raw.jsonl.gz"], env=env, check=True, timeout=180)

    overall_cap_s = 16200  # 4.5h hard backstop (releases ONLY once local artifacts are hash-verified)
    verified_flag = "/content/v2_repro_local_verified.flag"
    watchdog_snippet = build_verified_watchdog_shell(
        cap_s=overall_cap_s,
        verified_flag=verified_flag,
        pid_file="/content/vm_watchdog_v2_repro.pid",
        log_file="/content/vm_watchdog_v2_repro.log",
        label="Control v2-repro",
    )
    setup_cmd = f"""
set -euo pipefail
pkill -9 llama-server || true
sleep 2
if [ -f /content/vm_watchdog_stage_b.pid ]; then
  kill -9 "$(cat /content/vm_watchdog_stage_b.pid)" 2>/dev/null || true
fi
{watchdog_snippet}

export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work
rm -rf "$ATTUNE_DIR" "$WORK_DIR/v2_repro" "$WORK_DIR/runs/lightning_v2_repro" "$WORK_DIR/lgt_v2_repro_bundle"
mkdir -p "$ATTUNE_DIR" "$WORK_DIR"/{{gguf,runs,v2_repro/data}}
unzip -q /content/finetune.zip -d "$ATTUNE_DIR"
gunzip -c /content/lightning-v2-synth-raw.jsonl.gz > "$WORK_DIR/v2_repro/lightning-v2-synth-raw.jsonl"
wc -l "$WORK_DIR/v2_repro/lightning-v2-synth-raw.jsonl"

pip -q install -U transformers peft accelerate huggingface_hub gguf sentencepiece protobuf
cd "$WORK_DIR"
if [ ! -d llama.cpp ]; then
  curl -fsSL "https://github.com/ggml-org/llama.cpp/archive/{LLAMA_COMMIT}.tar.gz" -o llama.tar.gz
  mkdir llama.cpp && tar -xzf llama.tar.gz --strip-components=1 -C llama.cpp
fi
if [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-quantize" ] || [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-imatrix" ]; then
  cmake -S llama.cpp -B llama.cpp/build \
    -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native \
    -DLLAMA_BUILD_SERVER=ON -DLLAMA_BUILD_TOOLS=ON \
    -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF
  cmake --build llama.cpp/build --target llama-quantize llama-imatrix -j "$(nproc)"
fi
nvidia-smi --query-gpu=name,memory.used,memory.free --format=csv
python3 - <<'PY'
import importlib.metadata, json
pkgs = {{}}
for name in ("torch", "transformers", "peft", "accelerate", "huggingface-hub", "gguf", "sentencepiece", "protobuf"):
    try:
        pkgs[name] = importlib.metadata.version(name)
    except Exception:
        pkgs[name] = None
print("CONTROL_PACKAGES:", json.dumps(pkgs))
open("/content/work/v2_repro/packages.json", "w").write(json.dumps(pkgs, indent=2) + "\\n")
PY
"""
    rc = run_remote_bash(setup_cmd, env)
    if rc != 0:
        print(f"[{utc_now()}] [v2-repro] Setup failed rc={rc}; releasing GPU.", flush=True)
        stop_session("v2_repro_setup_failed")
        return rc

    quants_str = " ".join(quants)
    train_cmd = f"""
set -euo pipefail
export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work

python3 - "$WORK_DIR/gguf" <<'PY'
import sys
from pathlib import Path
from huggingface_hub import hf_hub_download
out_dir = Path(sys.argv[1])
if not (out_dir / "h2o-lightning-4b-Q4_K_M.gguf").exists():
    hf_hub_download(
        repo_id="h2oai/h2o-lightning-4b-gguf",
        filename="h2o-lightning-4b-Q4_K_M.gguf",
        revision="61f8d8b7a8c2d84426d0d143ca187f65d235934b",
        local_dir=str(out_dir),
    )
PY

python3 -u "$ATTUNE_DIR/bench/decisions/finetune/build_dataset.py" split \
  "$WORK_DIR/v2_repro/lightning-v2-synth-raw.jsonl" \
  --out-dir "$WORK_DIR/v2_repro/data" --val-ratio 0.15 --seed 42

PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True python3 -u "$ATTUNE_DIR/bench/decisions/finetune/train_lora.py" \
  --base-model h2oai/h2o-lightning-4b \
  --train "$WORK_DIR/v2_repro/data/train.jsonl" \
  --val "$WORK_DIR/v2_repro/data/val.jsonl" \
  --out-dir "$WORK_DIR/runs/lightning_v2_repro" \
  --epochs 3 --batch-size 2 --grad-accum 16 --lr 1e-4 \
  --lora-r 16 --lora-alpha 32 --label-smoothing 0.05 --pos-weight 2.0 \
  --kl-alpha 0.35 --pad-multiple 256 --seed 42 \
  --merge 2>&1 | tee "$WORK_DIR/runs/lightning_v2_repro_train.log"

python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
  --merged-hf "$WORK_DIR/runs/lightning_v2_repro/merged_hf" \
  --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/v2_repro/data/train.jsonl" \
  --quants {quants_str} \
  --name attune-lightning-4b-v2-repro \
  --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/lightning_v2_repro_export.log"

rm -rf "$WORK_DIR/runs/lightning_v2_repro/merged_hf" "$WORK_DIR/gguf/attune-lightning-4b-v2-repro-f16.gguf"

mkdir -p "$WORK_DIR/lgt_v2_repro_bundle"
cp -r "$WORK_DIR/runs/lightning_v2_repro" "$WORK_DIR/lgt_v2_repro_bundle/"
cp "$WORK_DIR/runs/lightning_v2_repro_train.log" "$WORK_DIR/runs/lightning_v2_repro_export.log" "$WORK_DIR/v2_repro/packages.json" "$WORK_DIR/lgt_v2_repro_bundle/"
cp "$WORK_DIR/v2_repro/data/train.jsonl" "$WORK_DIR/v2_repro/data/val.jsonl" "$WORK_DIR/lgt_v2_repro_bundle/"
cp "$WORK_DIR/gguf/calib.txt" "$WORK_DIR/gguf/imatrix.dat" "$WORK_DIR/lgt_v2_repro_bundle/"
tar -czf "$WORK_DIR/lightning_v2_repro_bundle.tar.gz" -C "$WORK_DIR/lgt_v2_repro_bundle" .
(
  cd "$WORK_DIR"
  sha256sum lightning_v2_repro_bundle.tar.gz
  cd "$WORK_DIR/gguf"
  sha256sum {' '.join(gguf_names)}
) > "$WORK_DIR/lightning_v2_repro_sha256.txt"
cat "$WORK_DIR/lightning_v2_repro_sha256.txt"
"""
    rc = run_remote_bash(train_cmd, env, check_dataset_gate=True)
    if rc != 0:
        print(f"[{utc_now()}] [v2-repro] Training/export failed rc={rc}; HOLDING GPU for inspection/rescue.", flush=True)
        return rc

    out_dir = args.archive_dir / "lightning-v2-repro"
    out_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(["colab", "download", "-s", SESSION, "/content/work/lightning_v2_repro_sha256.txt", str(out_dir / "lightning_v2_repro_sha256.txt")], env=env, check=True, timeout=60)
    shas = parse_sha_file(out_dir / "lightning_v2_repro_sha256.txt")

    if not download_and_verify("/content/work/lightning_v2_repro_bundle.tar.gz", out_dir / "lightning_v2_repro_bundle.tar.gz", shas["lightning_v2_repro_bundle.tar.gz"], env):
        print(f"[{utc_now()}] [v2-repro] ERROR: bundle download failed; HOLDING GPU.", flush=True)
        return 5
    subprocess.run(["tar", "-xzf", str(out_dir / "lightning_v2_repro_bundle.tar.gz"), "-C", str(out_dir)], check=True)
    (out_dir / "lightning_v2_repro_bundle.tar.gz").unlink(missing_ok=True)
    for md in out_dir.rglob("README.md"):
        md.rename(md.with_name("adapter_readme.txt"))
    for lf in out_dir.glob("*.log"):
        sanitize_log_file(lf)

    check_min_free_gib(args.archive_dir, 15.0, "Lightning v2-repro GGUFs")
    for gname in gguf_names:
        if not download_and_verify(f"/content/work/gguf/{gname}", out_dir / gname, shas[gname], env):
            print(f"[{utc_now()}] [v2-repro] ERROR: GGUF {gname} download failed; HOLDING GPU.", flush=True)
            return 5

    adapter_ok, post_check_errors = run_adapter_load_post_check(
        "VM", "h2oai/h2o-lightning-4b", "/content/work/runs/lightning_v2_repro/best_lora", env
    )
    post_checks_passed = len(post_check_errors) == 0
    mark_local_artifacts_verified(verified_flag, env)

    mpath = args.archive_dir / "manifest.json"
    existing_meta: dict = {}
    if mpath.exists():
        loaded = json.loads(mpath.read_text(encoding="utf-8"))
        existing_meta = {k: v for k, v in loaded.items() if k not in ("generated_at_utc", "files")}
    existing_meta["control_lightning_v2_repro"] = {
        "script_git_commit": script_git_sha,
        "input_dataset": "lightning-v2-inputs/lightning-v2-synth-raw.jsonl",
        "split": "build_dataset.py split --val-ratio 0.15 --seed 42",
        "command": "train_lora.py --base-model h2oai/h2o-lightning-4b --epochs 3 --batch-size 2 --grad-accum 16 --lr 1e-4 --lora-r 16 --lora-alpha 32 --label-smoothing 0.05 --pos-weight 2.0 --kl-alpha 0.35 --pad-multiple 256 --seed 42 --merge",
        "export": f"export_gguf.py --quants {' '.join(quants)} --name attune-lightning-4b-v2-repro",
        "adapter_load_verified": adapter_ok,
        "post_checks_passed": post_checks_passed,
        "post_check_errors": post_check_errors,
    }
    build_and_verify_manifest(args.archive_dir, existing_meta)

    if not args.keep_session:
        stop_session(
            "control_v2_repro_verified"
            if post_checks_passed
            else "control_v2_repro_artifacts_verified_post_checks_failed"
        )
        subprocess.run(["colab", "usage"], env=env, timeout=45, check=False)
        subprocess.run(["colab", "sessions"], env=env, timeout=45, check=False)
    if post_checks_passed:
        print(f"[{utc_now()}] CONTROL_LIGHTNING_V2_REPRO_COMPLETE", flush=True)
        return 0
    gpu_status = "GPU kept (--keep-session)" if args.keep_session else "GPU released"
    print(
        f"[{utc_now()}] CONTROL_LIGHTNING_V2_REPRO_POST_CHECKS_FAILED: {'; '.join(post_check_errors)} "
        f"(artifacts verified and kept; {gpu_status})",
        flush=True,
    )
    return 9


if __name__ == "__main__":
    raise SystemExit(main())
