#!/usr/bin/env python3
"""Stage A: Settings-only Lightning v3.1a LoRA run + verified durable archive.

Trains `h2oai/h2o-lightning-4b` on the EXISTING filtered v3 live decision cache
MINUS `live_sentiment_role`, `live_sentiment_stance`, and `live_topic_prose`
(no new teacher labels) with corrected settings:
  --pos-weight 1.0 --kl-alpha 0.0 --label-smoothing 0.05 --epochs 2 --lr 6e-5

Verifies `truncated=0 skipped=0`, exports imatrix Q4_K_M & Q5_K_M GGUFs, downloads
adapter/splits/imatrix/logs FIRST then GGUFs into `<archive-dir>/lightning-v3.1a/`,
then verifies the saved LoRA adapter loads cleanly on `h2oai/h2o-lightning-4b`,
updates & verifies `<archive-dir>/manifest.json`, and releases the GPU only after
every local SHA-256 check passes.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

# Reuse proven resumable streaming, sanitization, provenance & manifest helpers.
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
    run_1gb_probe,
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
    ap.add_argument("--filtered-tar", type=Path, required=True)
    ap.add_argument("--finetune-zip", type=Path, required=True)
    ap.add_argument("--quants", default="Q4_K_M,Q5_K_M")
    ap.add_argument("--skip-probe", action="store_true", help="Skip 1 GiB probe if reusing a VM that already passed it")
    args = ap.parse_args()

    env = env_with_path()
    quants = [q.strip() for q in args.quants.split(",") if q.strip()]
    gguf_names = [f"attune-lightning-4b-v3.1a-{q}.gguf" for q in quants]
    script_git_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.repo_root, text=True).strip()

    mb_s: float | None = None
    if not args.skip_probe:
        mb_s = run_1gb_probe(args.repo_root, env)
        if mb_s < 3.0:
            print(f"[{utc_now()}] [stage-a] FATAL: download speed {mb_s:.2f} MiB/s < 3.0; holding VM.", flush=True)
            return 6

    overall_cap_s = 14400  # 4.0h backstop (releases ONLY once local artifacts are hash-verified)
    verified_flag = "/content/v31a_local_verified.flag"
    watchdog_snippet = build_verified_watchdog_shell(
        cap_s=overall_cap_s,
        verified_flag=verified_flag,
        pid_file="/content/vm_watchdog_stage_a.pid",
        log_file="/content/vm_watchdog_stage_a.log",
        label="Stage A",
    )
    subprocess.run(["colab", "upload", "-s", SESSION, str(args.finetune_zip), "/content/finetune.zip"], env=env, check=True, timeout=180)
    subprocess.run(["colab", "upload", "-s", SESSION, str(args.filtered_tar), "/content/v3-cache-filtered.tar.gz"], env=env, check=True, timeout=180)

    setup_cmd = f"""
set -euo pipefail
{watchdog_snippet}

export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work
rm -rf "$ATTUNE_DIR" "$WORK_DIR/cache" "$WORK_DIR/train_lightning_v31a" "$WORK_DIR/runs/lightning_v31a" "$WORK_DIR/lgt_v31a_bundle"
mkdir -p "$ATTUNE_DIR" "$WORK_DIR"/{{gguf,runs,train_lightning_v31a,cache}}
unzip -q /content/finetune.zip -d "$ATTUNE_DIR"
tar -xzf /content/v3-cache-filtered.tar.gz -C "$WORK_DIR/cache"

pip -q install -U transformers peft accelerate huggingface_hub gguf sentencepiece protobuf
cd "$WORK_DIR"
if [ ! -d llama.cpp ]; then
  curl -fsSL "https://github.com/ggml-org/llama.cpp/archive/{LLAMA_COMMIT}.tar.gz" -o llama.tar.gz
  mkdir llama.cpp && tar -xzf llama.tar.gz --strip-components=1 -C llama.cpp
fi
if [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-quantize" ] || [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-imatrix" ]; then
  cmake -S llama.cpp -B llama.cpp/build \
    -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native \
    -DLLAMA_BUILD_SERVER=OFF -DLLAMA_BUILD_TOOLS=ON \
    -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF
  cmake --build llama.cpp/build --target llama-quantize llama-imatrix -j "$(nproc)"
fi
"""
    rc = run_remote_bash(setup_cmd, env)
    if rc != 0:
        print(f"[{utc_now()}] [stage-a] Setup failed rc={rc}; holding VM.", flush=True)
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

python3 - "$WORK_DIR/cache/lightning" "$WORK_DIR/train_lightning_v31a" <<'PY'
import json, random, sys
from collections import Counter
from pathlib import Path

src, dst = Path(sys.argv[1]), Path(sys.argv[2])
SKIP = {{"live_sentiment_role", "live_sentiment_stance"}}
all_recs = []
task_counts = Counter()
for p in sorted(src.glob("*.jsonl")):
    if p.name.endswith(".rejected.jsonl"):
        continue
    if p.stem.startswith("live_topic_prose") or p.stem in SKIP:
        continue
    recs = [json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip()]
    all_recs.extend(recs)
    task_counts[p.stem] = len(recs)

meetings = sorted({{r["meeting_id"] for r in all_recs}})
rng = random.Random(42)
rng.shuffle(meetings)
val_m = set(meetings[: max(1, int(round(len(meetings) * 0.12)))])
train = [r for r in all_recs if r["meeting_id"] not in val_m]
val = [r for r in all_recs if r["meeting_id"] in val_m]
(dst / "train.jsonl").write_text("\\n".join(json.dumps(r, ensure_ascii=False) for r in train) + "\\n", encoding="utf-8")
(dst / "val.jsonl").write_text("\\n".join(json.dumps(r, ensure_ascii=False) for r in val) + "\\n", encoding="utf-8")
print(f"Lightning v3.1a split: train={{len(train)}}, val={{len(val)}} ({{len(meetings)}} meetings) tasks={{dict(sorted(task_counts.items()))}}")
PY

PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True python3 -u "$ATTUNE_DIR/bench/decisions/finetune/train_lora.py" \
  --base-model h2oai/h2o-lightning-4b \
  --train "$WORK_DIR/train_lightning_v31a/train.jsonl" \
  --val "$WORK_DIR/train_lightning_v31a/val.jsonl" \
  --out-dir "$WORK_DIR/runs/lightning_v31a" \
  --epochs 2 --batch-size 4 --grad-accum 8 --lr 6e-5 \
  --lora-r 16 --lora-alpha 32 --pos-weight 1.0 \
  --kl-alpha 0.0 --label-smoothing 0.05 --max-length 3072 --seed 42 \
  --merge 2>&1 | tee "$WORK_DIR/runs/lightning_v31a_train.log"

python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
  --merged-hf "$WORK_DIR/runs/lightning_v31a/merged_hf" \
  --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/train_lightning_v31a/train.jsonl" \
  --quants {quants_str} \
  --name attune-lightning-4b-v3.1a \
  --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/lightning_v31a_export.log"

rm -rf "$WORK_DIR/runs/lightning_v31a/merged_hf" "$WORK_DIR/gguf/attune-lightning-4b-v3.1a-f16.gguf"

mkdir -p "$WORK_DIR/lgt_v31a_bundle"
cp -r "$WORK_DIR/runs/lightning_v31a" "$WORK_DIR/lgt_v31a_bundle/"
cp "$WORK_DIR/runs/lightning_v31a_train.log" "$WORK_DIR/runs/lightning_v31a_export.log" "$WORK_DIR/lgt_v31a_bundle/"
cp "$WORK_DIR/train_lightning_v31a/train.jsonl" "$WORK_DIR/train_lightning_v31a/val.jsonl" "$WORK_DIR/lgt_v31a_bundle/"
cp "$WORK_DIR/gguf/calib.txt" "$WORK_DIR/gguf/imatrix.dat" "$WORK_DIR/lgt_v31a_bundle/"
tar -czf "$WORK_DIR/lightning_v31a_bundle.tar.gz" -C "$WORK_DIR/lgt_v31a_bundle" .
(
  cd "$WORK_DIR"
  sha256sum lightning_v31a_bundle.tar.gz
  cd "$WORK_DIR/gguf"
  sha256sum {' '.join(gguf_names)}
) > "$WORK_DIR/lightning_v31a_sha256.txt"
cat "$WORK_DIR/lightning_v31a_sha256.txt"
"""
    rc = run_remote_bash(train_cmd, env, check_dataset_gate=True)
    if rc != 0:
        print(f"[{utc_now()}] [stage-a] Training/export failed rc={rc}; holding VM.", flush=True)
        return rc

    out_dir = args.archive_dir / "lightning-v3.1a"
    out_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(["colab", "download", "-s", SESSION, "/content/work/lightning_v31a_sha256.txt", str(out_dir / "lightning_v31a_sha256.txt")], env=env, check=True, timeout=60)
    shas = parse_sha_file(out_dir / "lightning_v31a_sha256.txt")

    if not download_and_verify("/content/work/lightning_v31a_bundle.tar.gz", out_dir / "lightning_v31a_bundle.tar.gz", shas["lightning_v31a_bundle.tar.gz"], env):
        return 5
    subprocess.run(["tar", "-xzf", str(out_dir / "lightning_v31a_bundle.tar.gz"), "-C", str(out_dir)], check=True)
    (out_dir / "lightning_v31a_bundle.tar.gz").unlink(missing_ok=True)
    for md in out_dir.rglob("README.md"):
        md.rename(md.with_name("adapter_readme.txt"))
    for lf in out_dir.glob("*.log"):
        sanitize_log_file(lf)

    check_min_free_gib(args.archive_dir, 15.0, "Lightning v3.1a GGUFs")
    for gname in gguf_names:
        if not download_and_verify(f"/content/work/gguf/{gname}", out_dir / gname, shas[gname], env):
            return 5

    adapter_ok, post_check_errors = run_adapter_load_post_check(
        "VM", "h2oai/h2o-lightning-4b", "/content/work/runs/lightning_v31a/best_lora", env
    )
    post_checks_passed = len(post_check_errors) == 0
    mark_local_artifacts_verified(verified_flag, env)

    # Refresh manifest.json preserving existing metadata + recording Stage A run
    mpath = args.archive_dir / "manifest.json"
    existing_meta: dict = {}
    if mpath.exists():
        loaded = json.loads(mpath.read_text(encoding="utf-8"))
        existing_meta = {k: v for k, v in loaded.items() if k not in ("generated_at_utc", "files")}
    existing_meta["stage_a_lightning_v31a"] = {
        "script_git_commit": script_git_sha,
        "download_probe_mib_per_sec": round(mb_s, 2) if mb_s is not None else None,
        "excluded_tasks": ["live_sentiment_role", "live_sentiment_stance", "live_topic_prose_*"],
        "command": "train_lora.py --base-model h2oai/h2o-lightning-4b --epochs 2 --batch-size 4 --grad-accum 8 --lr 6e-5 --lora-r 16 --lora-alpha 32 --pos-weight 1.0 --kl-alpha 0.0 --label-smoothing 0.05 --max-length 3072 --seed 42 --merge",
        "export": f"export_gguf.py --quants {' '.join(quants)} --name attune-lightning-4b-v3.1a",
        "adapter_load_verified": adapter_ok,
        "post_checks_passed": post_checks_passed,
        "post_check_errors": post_check_errors,
    }
    build_and_verify_manifest(args.archive_dir, existing_meta)

    stop_session(
        "stage_a_lightning_v31a_verified"
        if post_checks_passed
        else "stage_a_lightning_v31a_artifacts_verified_post_checks_failed"
    )
    subprocess.run(["colab", "usage"], env=env, timeout=45, check=False)
    subprocess.run(["colab", "sessions"], env=env, timeout=45, check=False)
    if post_checks_passed:
        print(f"[{utc_now()}] STAGE_A_LIGHTNING_V31A_COMPLETE_AND_RELEASED", flush=True)
        return 0
    print(
        f"[{utc_now()}] STAGE_A_LIGHTNING_V31A_POST_CHECKS_FAILED: {'; '.join(post_check_errors)} "
        "(artifacts verified and kept; GPU released)",
        flush=True,
    )
    return 9


if __name__ == "__main__":
    raise SystemExit(main())
