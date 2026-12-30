#!/usr/bin/env python3
"""Stage B training (`lightning-v3.1b`): train, verify, export Q4_K_M, archive, release GPU.

Runs on an already-acquired A100-SXM4-80GB session (`attune-v3-label`):
  1. Uploads `finetune.zip`, `v31b-train.jsonl.gz`, and `v31b-val.jsonl.gz`.
  2. Installs training packages, builds `llama-quantize` + `llama-imatrix` (if needed).
  3. Runs `train_lora.py` with `--save-all-epochs --select-by val_loss`, verifies
     `truncated=0 skipped=0`, and logs per-epoch validation accuracy for every kind.
  4. Exports imatrix `Q4_K_M` GGUF for `best_lora`. Also inspects `history.json`: if
     the best epoch by `val_loss` is >3pp worse on `closes`, `decision`, or `owner`
     than another epoch, also merges and exports that runner-up epoch's `Q4_K_M` GGUF
     so both can be evaluated locally in one session.
  5. Downloads & SHA-256 verifies the adapter/epochs/logs/splits/imatrix bundle FIRST,
     then GGUF(s) into `<archive-dir>/lightning-v3.1b/`, then runs `ADAPTER_LOAD_OK`
     verification on the VM, refreshes `manifest.json`, and releases the GPU only after
     every local SHA-256 check passes.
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
    ap.add_argument("--train-jsonl", type=Path, required=True)
    ap.add_argument("--val-jsonl", type=Path, required=True)
    ap.add_argument("--finetune-zip", type=Path, required=True)
    ap.add_argument("--epochs", type=int, default=3)
    ap.add_argument("--batch-size", type=int, default=2)
    ap.add_argument("--grad-accum", type=int, default=18)
    ap.add_argument("--lr", type=float, default=8e-5)
    ap.add_argument("--pos-weight", type=float, default=1.5)
    ap.add_argument("--kl-alpha", type=float, default=0.8)
    ap.add_argument("--quants", default="Q4_K_M")
    ap.add_argument("--keep-session", action="store_true")
    args = ap.parse_args()

    env = env_with_path()
    quants = [q.strip() for q in args.quants.split(",") if q.strip()]
    script_git_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.repo_root, text=True).strip()

    with tempfile.TemporaryDirectory() as td:
        tr_gz = Path(td) / "v31b-train.jsonl.gz"
        va_gz = Path(td) / "v31b-val.jsonl.gz"
        with args.train_jsonl.open("rb") as fi, gzip.open(tr_gz, "wb", compresslevel=6) as fo:
            shutil.copyfileobj(fi, fo)
        with args.val_jsonl.open("rb") as fi, gzip.open(va_gz, "wb", compresslevel=6) as fo:
            shutil.copyfileobj(fi, fo)
        subprocess.run(["colab", "upload", "-s", SESSION, str(args.finetune_zip), "/content/finetune.zip"], env=env, check=True, timeout=180)
        subprocess.run(["colab", "upload", "-s", SESSION, str(tr_gz), "/content/v31b-train.jsonl.gz"], env=env, check=True, timeout=180)
        subprocess.run(["colab", "upload", "-s", SESSION, str(va_gz), "/content/v31b-val.jsonl.gz"], env=env, check=True, timeout=180)

    overall_cap_s = 16200  # 4.5h hard backstop (releases ONLY once local artifacts are hash-verified)
    verified_flag = "/content/v31b_local_verified.flag"
    watchdog_snippet = build_verified_watchdog_shell(
        cap_s=overall_cap_s,
        verified_flag=verified_flag,
        pid_file="/content/vm_watchdog_v31b.pid",
        log_file="/content/vm_watchdog_v31b.log",
        label="Stage B train",
    )
    setup_cmd = f"""
set -euo pipefail
pkill -9 llama-server || true
sleep 2
{watchdog_snippet}

export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work
rm -rf "$ATTUNE_DIR" "$WORK_DIR/v31b" "$WORK_DIR/runs/lightning_v31b" "$WORK_DIR/lgt_v31b_bundle"
mkdir -p "$ATTUNE_DIR" "$WORK_DIR"/{{gguf,runs,v31b/data}}
unzip -q /content/finetune.zip -d "$ATTUNE_DIR"
gunzip -c /content/v31b-train.jsonl.gz > "$WORK_DIR/v31b/data/train.jsonl"
gunzip -c /content/v31b-val.jsonl.gz > "$WORK_DIR/v31b/data/val.jsonl"
wc -l "$WORK_DIR/v31b/data/train.jsonl" "$WORK_DIR/v31b/data/val.jsonl"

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
nvidia-smi --query-gpu=name,memory.total,memory.free --format=csv
python3 - <<'PY'
import importlib.metadata, json
pkgs = {{}}
for name in ("torch", "transformers", "peft", "accelerate", "huggingface-hub", "gguf", "sentencepiece", "protobuf"):
    try:
        pkgs[name] = importlib.metadata.version(name)
    except Exception:
        pkgs[name] = None
print("STAGE_B_TRAIN_PACKAGES:", json.dumps(pkgs))
open("/content/work/v31b/packages.json", "w").write(json.dumps(pkgs, indent=2) + "\\n")
PY
"""
    rc = run_remote_bash(setup_cmd, env)
    if rc != 0:
        print(f"[{utc_now()}] [v3.1b] Setup failed rc={rc}; releasing GPU.", flush=True)
        stop_session("v31b_setup_failed")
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

PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True python3 -u "$ATTUNE_DIR/bench/decisions/finetune/train_lora.py" \
  --base-model h2oai/h2o-lightning-4b \
  --train "$WORK_DIR/v31b/data/train.jsonl" \
  --val "$WORK_DIR/v31b/data/val.jsonl" \
  --out-dir "$WORK_DIR/runs/lightning_v31b" \
  --epochs {args.epochs} --batch-size {args.batch_size} --grad-accum {args.grad_accum} --lr {args.lr} \
  --lora-r 16 --lora-alpha 32 --label-smoothing 0.05 --pos-weight {args.pos_weight} \
  --kl-alpha {args.kl_alpha} --pad-multiple 256 --max-length 4096 --seed 42 \
  --save-all-epochs --select-by val_loss --merge 2>&1 | tee "$WORK_DIR/runs/lightning_v31b_train.log"

python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
  --merged-hf "$WORK_DIR/runs/lightning_v31b/merged_hf" \
  --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/v31b/data/train.jsonl" \
  --quants {quants_str} \
  --name attune-lightning-4b-v3.1b \
  --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/lightning_v31b_export.log"

rm -rf "$WORK_DIR/runs/lightning_v31b/merged_hf" "$WORK_DIR/gguf/attune-lightning-4b-v3.1b-f16.gguf"

# Check if another epoch beats the val_loss-best epoch by >3pp on closes, decision, or owner.
ALT_EP=$(python3 - <<'PY'
import json
hist = [h for h in json.loads(open("/content/work/runs/lightning_v31b/history.json").read()) if h["epoch"] >= 1]
best = min(hist, key=lambda h: h["val_loss"])
best_bk = best["metrics"].get("by_kind", {{}})
alt = None
best_gain = 0.0
for h in hist:
    if h["epoch"] == best["epoch"]:
        continue
    bk = h["metrics"].get("by_kind", {{}})
    for k in ("closes", "decision", "owner"):
        if k in bk and k in best_bk:
            gain = bk[k] - best_bk[k]
            if gain > 0.03 and gain > best_gain:
                best_gain = gain
                alt = h["epoch"]
print(alt if alt is not None else "")
PY
)
echo "ALT_EPOCH_TO_EXPORT=${{ALT_EP:-none}}"
if [ -n "$ALT_EP" ]; then
  echo "=== Merging and exporting runner-up epoch_${{ALT_EP}} for Mac A/B eval ==="
  python3 - "$ALT_EP" <<'PY'
import sys, torch
from peft import PeftModel
from transformers import AutoModelForCausalLM, AutoTokenizer
ep = sys.argv[1]
ad = f"/content/work/runs/lightning_v31b/epoch_{{ep}}"
out = f"/content/work/runs/lightning_v31b/merged_ep{{ep}}"
base = AutoModelForCausalLM.from_pretrained("h2oai/h2o-lightning-4b", torch_dtype=torch.bfloat16, device_map="cpu", trust_remote_code=True)
merged = PeftModel.from_pretrained(base, ad).merge_and_unload()
merged.save_pretrained(out, safe_serialization=True)
AutoTokenizer.from_pretrained(ad, trust_remote_code=True).save_pretrained(out)
print(f"Merged epoch_{{ep}} -> {{out}}")
PY
  python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
    --merged-hf "$WORK_DIR/runs/lightning_v31b/merged_ep${{ALT_EP}}" \
    --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
    --llama-cpp "$WORK_DIR/llama.cpp" \
    --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
    --calib-jsonl "$WORK_DIR/v31b/data/train.jsonl" \
    --quants Q4_K_M \
    --name "attune-lightning-4b-v3.1b-ep${{ALT_EP}}" \
    --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/lightning_v31b_ep${{ALT_EP}}_export.log"
  rm -rf "$WORK_DIR/runs/lightning_v31b/merged_ep${{ALT_EP}}" "$WORK_DIR/gguf/attune-lightning-4b-v3.1b-ep${{ALT_EP}}-f16.gguf"
fi

mkdir -p "$WORK_DIR/lgt_v31b_bundle"
cp -r "$WORK_DIR/runs/lightning_v31b" "$WORK_DIR/lgt_v31b_bundle/"
cp "$WORK_DIR/runs/lightning_v31b_train.log" "$WORK_DIR/runs/lightning_v31b_export.log" "$WORK_DIR/v31b/packages.json" "$WORK_DIR/lgt_v31b_bundle/"
if [ -n "$ALT_EP" ] && [ -f "$WORK_DIR/runs/lightning_v31b_ep${{ALT_EP}}_export.log" ]; then
  cp "$WORK_DIR/runs/lightning_v31b_ep${{ALT_EP}}_export.log" "$WORK_DIR/lgt_v31b_bundle/"
fi
cp "$WORK_DIR/v31b/data/train.jsonl" "$WORK_DIR/v31b/data/val.jsonl" "$WORK_DIR/lgt_v31b_bundle/"
cp "$WORK_DIR/gguf/calib.txt" "$WORK_DIR/gguf/imatrix.dat" "$WORK_DIR/lgt_v31b_bundle/"
tar -czf "$WORK_DIR/lightning_v31b_bundle.tar.gz" -C "$WORK_DIR/lgt_v31b_bundle" .
(
  cd "$WORK_DIR"
  sha256sum lightning_v31b_bundle.tar.gz
  cd "$WORK_DIR/gguf"
  for g in attune-lightning-4b-v3.1b-*.gguf; do
    [ -f "$g" ] && sha256sum "$g"
  done
) > "$WORK_DIR/lightning_v31b_sha256.txt"
cat "$WORK_DIR/lightning_v31b_sha256.txt"
"""
    rc = run_remote_bash(train_cmd, env, check_dataset_gate=True)
    if rc != 0:
        print(f"[{utc_now()}] [v3.1b] Training/export failed rc={rc}; HOLDING GPU for inspection/rescue.", flush=True)
        return rc

    out_dir = args.archive_dir / "lightning-v3.1b"
    out_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["colab", "download", "-s", SESSION, "/content/work/lightning_v31b_sha256.txt", str(out_dir / "lightning_v31b_sha256.txt")],
        env=env,
        check=True,
        timeout=60,
    )
    shas = parse_sha_file(out_dir / "lightning_v31b_sha256.txt")

    if not download_and_verify(
        "/content/work/lightning_v31b_bundle.tar.gz",
        out_dir / "lightning_v31b_bundle.tar.gz",
        shas["lightning_v31b_bundle.tar.gz"],
        env,
    ):
        print(f"[{utc_now()}] [v3.1b] ERROR: bundle download failed; HOLDING GPU.", flush=True)
        return 5
    subprocess.run(["tar", "-xzf", str(out_dir / "lightning_v31b_bundle.tar.gz"), "-C", str(out_dir)], check=True)
    (out_dir / "lightning_v31b_bundle.tar.gz").unlink(missing_ok=True)
    for md in out_dir.rglob("README.md"):
        md.rename(md.with_name("adapter_readme.txt"))
    for lf in out_dir.glob("*.log"):
        sanitize_log_file(lf)

    gguf_files = [k for k in sorted(shas.keys()) if k.endswith(".gguf")]
    check_min_free_gib(args.archive_dir, 15.0, "Lightning v3.1b GGUFs")
    for gname in gguf_files:
        if not download_and_verify(f"/content/work/gguf/{gname}", out_dir / gname, shas[gname], env):
            print(f"[{utc_now()}] [v3.1b] ERROR: GGUF {gname} download failed; HOLDING GPU.", flush=True)
            return 5

    adapter_ok, post_check_errors = run_adapter_load_post_check(
        "VM", "h2oai/h2o-lightning-4b", "/content/work/runs/lightning_v31b/best_lora", env
    )
    post_checks_passed = len(post_check_errors) == 0
    mark_local_artifacts_verified(verified_flag, env)

    mpath = args.archive_dir / "manifest.json"
    existing_meta: dict = {}
    if mpath.exists():
        loaded = json.loads(mpath.read_text(encoding="utf-8"))
        existing_meta = {k: v for k, v in loaded.items() if k not in ("generated_at_utc", "files")}
    existing_meta["stage_b_lightning_v31b"] = {
        "script_git_commit": script_git_sha,
        "train_jsonl": str(args.train_jsonl),
        "val_jsonl": str(args.val_jsonl),
        "command": (
            f"train_lora.py --base-model h2oai/h2o-lightning-4b --epochs {args.epochs} "
            f"--batch-size {args.batch_size} --grad-accum {args.grad_accum} --lr {args.lr} "
            f"--lora-r 16 --lora-alpha 32 --label-smoothing 0.05 --pos-weight {args.pos_weight} "
            f"--kl-alpha {args.kl_alpha} --pad-multiple 256 --max-length 4096 --seed 42 "
            "--save-all-epochs --select-by val_loss --merge"
        ),
        "exported_ggufs": gguf_files,
        "adapter_load_verified": adapter_ok,
        "post_checks_passed": post_checks_passed,
        "post_check_errors": post_check_errors,
    }
    build_and_verify_manifest(args.archive_dir, existing_meta)

    if not args.keep_session:
        stop_session(
            "stage_b_v31b_verified"
            if post_checks_passed
            else "stage_b_v31b_artifacts_verified_post_checks_failed"
        )
        subprocess.run(["colab", "usage"], env=env, timeout=45, check=False)
        subprocess.run(["colab", "sessions"], env=env, timeout=45, check=False)
    if post_checks_passed:
        print(f"[{utc_now()}] STAGE_B_LIGHTNING_V31B_COMPLETE", flush=True)
        return 0
    gpu_status = "GPU kept (--keep-session)" if args.keep_session else "GPU released"
    print(
        f"[{utc_now()}] STAGE_B_LIGHTNING_V31B_POST_CHECKS_FAILED: {'; '.join(post_check_errors)} "
        f"(artifacts verified and kept; {gpu_status})",
        flush=True,
    )
    return 9


if __name__ == "__main__":
    raise SystemExit(main())
