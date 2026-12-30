#!/usr/bin/env python3
"""Lightning v3.2 training orchestrator: acquire A100-80GB, train from scratch, VM parity check, archive, release GPU.

Follows the exact v3.1b recipe from scratch on `h2oai/h2o-lightning-4b`:
  - Acquires a single `SHAPE_HIGHMEM` A100 80 GB session via Colab Public API
    (no fallback to smaller GPUs; releases any card < 75 GiB and retries).
  - Runs the 1 GiB resumable streaming download probe before training.
  - Trains 3 epochs (`bs=2, accum=20, lr=8e-5, r=16/alpha=32, pos-weight=1.5,
    kl-alpha=0.8, label-smoothing=0.05, pad-multiple=256, max-length=4096,
    seed=42, --save-all-epochs --save-trainer-state --select-by val_loss --merge`).
  - Exports imatrix `Q4_K_M` GGUF and packages all checkpoints BEFORE any
    post-training check that could fail.
  - Downloads and SHA-256 verifies the adapter/epochs/trainer-state/logs/splits
    bundle FIRST, then imatrix, then the GGUF(s) into `<archive-dir>/lightning-v3.2/`,
    with live per-epoch off-VM sync during training.
  - Only AFTER the local adapter and GGUF SHA-256s are verified, runs detached
    VM-side adapter-load and 10-row HF-vs-GGUF parity checks via `/v1/systemone`
    (polled over HTTP so `colab exec` timeouts cannot interrupt it).
  - Updates `manifest.json` and releases the GPU only after local SHA-256 checks pass.
"""
from __future__ import annotations

import argparse
import gzip
import json
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from colab_phase_c_archive import (  # noqa: E402
    LLAMA_COMMIT,
    SESSION,
    TOKEN_URL_SCRUB_RE,
    build_and_verify_manifest,
    build_overtime_watchdog_shell,
    can_monitor_release_session,
    check_min_free_gib,
    download_and_verify,
    env_with_path,
    log_hold_session,
    make_watchdog_run_id,
    parse_sha_file,
    read_vm_watchdog_run_id,
    run_1gb_probe,
    sanitize_log_file,
    sha256_file,
    stop_session,
    utc_now,
)


def acquire_a100_80gb(env: dict[str, str], max_hours: float = 24.0) -> tuple[str, bool]:
    """Acquire a single SHAPE_HIGHMEM A100 80 GB session.

    Returns `(gpu_info, is_fresh_session)` where `is_fresh_session` is `True` only
    when this call allocated a brand-new session (zero prior work on the VM).
    """
    deadline = time.time() + max_hours * 3600.0
    attempt = 0
    backoff_429 = 600

    # Check whether SESSION already exists before allocating a fresh one
    sess_out = subprocess.run(
        ["colab", "sessions"], env=env, capture_output=True, text=True, timeout=45, check=False
    )
    if sess_out.returncode != 0:
        safe_err = TOKEN_URL_SCRUB_RE.sub(
            "[REDACTED]", (sess_out.stdout or "") + "\n" + (sess_out.stderr or "")
        ).strip()
        raise RuntimeError(
            f"colab sessions failed (rc={sess_out.returncode}); refusing to assume fresh session: {safe_err[-300:]}"
        )
    if "No active sessions" not in (sess_out.stdout + sess_out.stderr) and SESSION in (
        sess_out.stdout + sess_out.stderr
    ):
        print(f"[{utc_now()}] [acquire] Found existing {SESSION}; checking GPU memory...", flush=True)
    else:
        while True:
            if time.time() > deadline:
                raise RuntimeError(f"Timed out after {max_hours}h waiting for SHAPE_HIGHMEM A100 80 GB")
            attempt += 1
            print(
                f"[{utc_now()}] [acquire] Attempt #{attempt}: colab start --gpu A100 --high-mem -s {SESSION}",
                flush=True,
            )
            try:
                res = subprocess.run(
                    ["colab", "start", "--gpu", "A100", "--high-mem", "-s", SESSION],
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=240,
                    check=False,
                )
            except subprocess.TimeoutExpired:
                print(
                    f"[{utc_now()}] [acquire] Attempt #{attempt} timed out after 240s; checking/cleaning stray session and retrying.",
                    flush=True,
                )
                subprocess.run(["colab", "stop", "-s", SESSION], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=45, check=False)
                time.sleep(random.randint(90, 150))
                continue
            combined = (res.stdout or "") + "\n" + (res.stderr or "")
            # Scrub any accidental tokens or runtime URLs before printing
            safe_msg = TOKEN_URL_SCRUB_RE.sub("[REDACTED]", combined).strip()
            if res.returncode == 0:
                print(f"[{utc_now()}] [acquire] Session started on attempt #{attempt}. Checking nvidia-smi...", flush=True)
                # Confirm GPU memory >= 75 GiB
                smi = subprocess.run(
                    ["colab", "exec", "-s", SESSION, "--timeout", "0"],
                    input="import subprocess; print(subprocess.check_output(['nvidia-smi', '--query-gpu=name,memory.total', '--format=csv,noheader'], text=True).strip())\n",
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=90,
                    check=False,
                )
                gpu_line = (smi.stdout or "").strip().splitlines()[-1] if (smi.stdout or "").strip() else ""
                m = re.search(r"(\d+)\s*MiB", gpu_line)
                mem_mib = int(m.group(1)) if m else 0
                print(f"[{utc_now()}] [acquire] GPU detected: {gpu_line!r} ({mem_mib} MiB)", flush=True)
                if mem_mib >= 75000:
                    return gpu_line, True
                print(
                    f"[{utc_now()}] [acquire] GPU memory {mem_mib} MiB < 75000 MiB (no fallback to 40 GB); releasing and retrying.",
                    flush=True,
                )
                stop_session("below_80gb_no_fallback")
                time.sleep(random.randint(90, 150))
                continue

            low = safe_msg.lower()
            if "429" in low or "rate limit" in low or "too many requests" in low:
                print(f"[{utc_now()}] [acquire] Rate limited (429); backing off {backoff_429}s.", flush=True)
                time.sleep(backoff_429)
                backoff_429 = min(1200, backoff_429 * 2)
                continue
            if any(k in low for k in ("503", "unavailable", "capacity", "resource_exhausted", "no backend", "cannot assign", "overloaded", "timed out")):
                backoff_429 = 600
                wait_s = random.randint(120, 180)
                print(
                    f"[{utc_now()}] [acquire] Capacity refusal (rc={res.returncode}): {safe_msg[-220:]} | sleeping {wait_s}s",
                    flush=True,
                )
                # Guard against stray partial session
                subprocess.run(["colab", "stop", "-s", SESSION], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=45, check=False)
                time.sleep(wait_s)
                continue
            # Unexpected non-capacity error (auth, billing, quota, bad request) -> stop and report!
            subprocess.run(["colab", "stop", "-s", SESSION], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=45, check=False)
            raise RuntimeError(f"Non-capacity Colab error (rc={res.returncode}): {safe_msg[-400:]}")

    # Verify already-existing session is >= 75 GiB (with retry on transient WebSocket timeout)
    gpu_line = ""
    for smi_try in range(1, 4):
        try:
            smi = subprocess.run(
                ["colab", "exec", "-s", SESSION, "--timeout", "0"],
                input="import subprocess; print(subprocess.check_output(['nvidia-smi', '--query-gpu=name,memory.total', '--format=csv,noheader'], text=True).strip())\n",
                env=env,
                capture_output=True,
                text=True,
                timeout=90,
                check=False,
            )
            if smi.returncode == 0 and (smi.stdout or "").strip():
                gpu_line = (smi.stdout or "").strip().splitlines()[-1]
                break
        except subprocess.TimeoutExpired:
            print(f"[{utc_now()}] [acquire] nvidia-smi check attempt #{smi_try} timed out; retrying...", flush=True)
            time.sleep(5)
    m = re.search(r"(\d+)\s*MiB", gpu_line)
    mem_mib = int(m.group(1)) if m else 0
    if mem_mib < 75000:
        log_hold_session("acquire", f"existing session GPU {gpu_line!r} < 75000 MiB (or nvidia-smi unavailable)")
        raise RuntimeError(
            f"Existing session GPU {gpu_line!r} < 75000 MiB; holding session {SESSION} "
            f"(stop manually when safe with: colab stop -s {SESSION})."
        )
    return gpu_line, False


def run_vm_post_checks_detached(
    out_dir: Path,
    env: dict[str, str],
    gguf_name: str = "attune-lightning-4b-v3.2-Q4_K_M.gguf",
    poll_interval_s: float = 15.0,
    max_wait_s: float = 1200.0,
) -> tuple[bool, dict, list[str]]:
    """Run adapter-load verification and /v1/systemone parity detached on the VM.

    Polls `/content/v32_parity.rc` and `/content/v32_parity.log` over HTTP
    (`colab download`) so `colab exec`'s default 30 s timeout and WebSocket drops
    can never abort the check. Callers MUST invoke this ONLY after the best
    adapter, checkpoints, and GGUF have already been downloaded and SHA-256
    verified locally. Returns `(adapter_ok, parity_summary, errors)`.
    """
    parity_script = f"""#!/usr/bin/env bash
set -uo pipefail
rm -f /content/v32_parity.rc /content/v32_parity.sha256 /content/work/runs/v32_hf_vs_gguf_10.json

echo "=== Phase 3a: Verifying lightning-v3.2 LoRA adapter and trainer_state.pt ==="
python3 - <<'PY'
import torch
from pathlib import Path
from peft import PeftModel
from transformers import AutoModelForCausalLM, AutoTokenizer
base = AutoModelForCausalLM.from_pretrained(
    "h2oai/h2o-lightning-4b",
    torch_dtype=torch.bfloat16,
    device_map="auto",
    trust_remote_code=True,
)
tok = AutoTokenizer.from_pretrained("/content/work/runs/lightning_v32/best_lora", trust_remote_code=True)
peft_m = PeftModel.from_pretrained(base, "/content/work/runs/lightning_v32/best_lora")
assert peft_m is not None and len(tok) > 0
ts_p = Path("/content/work/runs/lightning_v32/best_lora/trainer_state.pt")
ts = torch.load(ts_p, map_location="cpu", weights_only=False)
assert "optimizer_state_dict" in ts and "scheduler_state_dict" in ts
print(
    f"ADAPTER_LOAD_OK: lightning-v3.2 on h2oai/h2o-lightning-4b | "
    f"trainer_state epoch={{ts['epoch']}} step={{ts['global_step']}} "
    f"size={{ts_p.stat().st_size/(1024*1024):.1f}} MiB",
    flush=True,
)
del peft_m, base, ts
torch.cuda.empty_cache()
PY
adapter_rc=$?

echo "=== Phase 3b: Running 10-row HF-vs-GGUF parity via /v1/systemone ==="
python3 -u /content/attune-rs/bench/finetune/vm_parity_check.py \\
  --val-jsonl /content/work/v32/data/val.jsonl \\
  --merged-hf /content/work/runs/lightning_v32/merged_hf \\
  --gguf "/content/work/gguf/{gguf_name}" \\
  --llama-server /content/work/llama.cpp/build/bin/llama-server \\
  --out-json /content/work/runs/v32_hf_vs_gguf_10.json \\
  --port 18089
parity_rc=$?
if [ -f /content/work/runs/v32_hf_vs_gguf_10.json ]; then
  sha256sum /content/work/runs/v32_hf_vs_gguf_10.json | awk '{{print $1}}' > /content/v32_parity.sha256
fi
final_rc=0
if [ "$adapter_rc" -ne 0 ] || [ "$parity_rc" -ne 0 ]; then
  final_rc=1
fi
echo "${{adapter_rc}},${{parity_rc}},${{final_rc}}" > /content/v32_parity.rc
exit "$final_rc"
"""
    adapter_ok = False
    parity_summary: dict = {}
    errors: list[str] = []
    try:
        with tempfile.TemporaryDirectory() as td:
            sp = Path(td) / "run_v32_parity.sh"
            sp.write_text(parity_script, encoding="utf-8")
            subprocess.run(
                ["colab", "upload", "-s", SESSION, str(sp), "/content/run_v32_parity.sh"],
                env=env,
                check=True,
                timeout=120,
            )

        launch = subprocess.run(
            ["colab", "exec", "-s", SESSION, "--timeout", "0"],
            input=(
                "import pathlib, subprocess\n"
                "for p in ('/content/v32_parity.rc', '/content/v32_parity.sha256'):\n"
                "    pathlib.Path(p).unlink(missing_ok=True)\n"
                "subprocess.Popen("
                "['nohup', 'bash', '-c', 'bash /content/run_v32_parity.sh > /content/v32_parity.log 2>&1'], "
                "stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, "
                "close_fds=True, start_new_session=True)\n"
                "print('PARITY_DETACHED_LAUNCH_OK')\n"
            ),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        if launch.returncode != 0 or "PARITY_DETACHED_LAUNCH_OK" not in (launch.stdout or ""):
            msg = f"failed to launch detached VM post-checks (rc={launch.returncode})"
            errors.append(msg)
            print(
                f"[{utc_now()}] [v3.2] ERROR: {msg}; adapters and GGUF are already verified locally.",
                flush=True,
            )
            return False, {}, errors

        local_log = out_dir / "v32_parity_vm.log"
        local_rc = out_dir / "v32_parity_vm.rc"
        local_sha = out_dir / "v32_parity_vm.sha256"
        deadline = time.time() + max_wait_s
        poll_n = 0
        rc_val = ""
        while time.time() < deadline:
            time.sleep(poll_interval_s)
            poll_n += 1
            local_rc.unlink(missing_ok=True)
            dl_rc = subprocess.run(
                ["colab", "download", "-s", SESSION, "/content/v32_parity.rc", str(local_rc)],
                env=env,
                capture_output=True,
                text=True,
                timeout=45,
                check=False,
            )
            if dl_rc.returncode == 0 and local_rc.exists():
                rc_val = local_rc.read_text(encoding="utf-8", errors="replace").strip()
                if rc_val:
                    break
            # Periodic kernel heartbeat (~3 min) so Colab does not reap while polling
            if poll_n % 12 == 0:
                subprocess.run(
                    ["colab", "exec", "-s", SESSION, "--timeout", "0"],
                    input="print('HB_OK')\n",
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=60,
                    check=False,
                )

        subprocess.run(
            ["colab", "download", "-s", SESSION, "/content/v32_parity.log", str(local_log)],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        log_txt = ""
        if local_log.exists():
            sanitize_log_file(local_log)
            log_txt = local_log.read_text(encoding="utf-8", errors="replace")
            print(log_txt[-1200:], flush=True)
        local_rc.unlink(missing_ok=True)

        if not rc_val:
            msg = f"detached VM post-checks timed out after {max_wait_s:.0f}s"
            errors.append(msg)
            print(
                f"[{utc_now()}] [v3.2] ERROR: {msg} (adapter + GGUF ARE already verified locally).",
                flush=True,
            )
            return False, {}, errors

        rc_parts = [p.strip() for p in rc_val.split(",")]
        if len(rc_parts) == 3 and all(p.isdigit() for p in rc_parts):
            adapter_rc, parity_rc, _final_rc = (int(rc_parts[0]), int(rc_parts[1]), int(rc_parts[2]))
        else:
            adapter_rc, parity_rc = -1, -1
            errors.append(f"malformed VM post-checks rc ({rc_val!r})")

        adapter_ok = adapter_rc == 0 and ("ADAPTER_LOAD_OK:" in log_txt)
        if not adapter_ok:
            errors.append(f"VM adapter load check failed (adapter_rc={adapter_rc})")

        dl_sha = subprocess.run(
            ["colab", "download", "-s", SESSION, "/content/v32_parity.sha256", str(local_sha)],
            env=env,
            capture_output=True,
            text=True,
            timeout=45,
            check=False,
        )
        if dl_sha.returncode == 0 and local_sha.exists():
            psha = local_sha.read_text(encoding="utf-8").strip()
            local_sha.unlink(missing_ok=True)
            if re.fullmatch(r"[0-9a-f]{64}", psha):
                if download_and_verify(
                    "/content/work/runs/v32_hf_vs_gguf_10.json",
                    out_dir / "v32_hf_vs_gguf_10.json",
                    psha,
                    env,
                ):
                    pd = json.loads((out_dir / "v32_hf_vs_gguf_10.json").read_text(encoding="utf-8"))
                    parity_summary = {
                        "device": pd.get("device"),
                        "endpoint": pd.get("endpoint"),
                        "n": pd.get("n"),
                        "agree": pd.get("agree"),
                        "agreement": pd.get("agreement"),
                        "mean_abs_prob_diff": pd.get("mean_abs_prob_diff"),
                        "max_prob_diff": pd.get("max_prob_diff"),
                        "passed": bool(pd.get("passed")),
                        "fail_reasons": pd.get("fail_reasons", []),
                    }

        if not parity_summary:
            errors.append(f"VM parity did not produce a verified report (parity_rc={parity_rc})")
        elif not parity_summary.get("passed") or not parity_summary.get("n"):
            reasons = parity_summary.get("fail_reasons") or [f"passed={parity_summary.get('passed')} n={parity_summary.get('n')}"]
            errors.append(f"VM parity check failed: {'; '.join(str(r) for r in reasons)}")
        elif parity_rc != 0:
            errors.append(f"VM parity exited non-zero (parity_rc={parity_rc})")

        if errors:
            print(
                f"[{utc_now()}] [v3.2] ERROR: {'; '.join(errors)} (adapter + GGUF ARE already verified locally).",
                flush=True,
            )
        return adapter_ok, parity_summary, errors
    except Exception as p_exc:
        msg = f"VM post-checks exception: {p_exc}"
        errors.append(msg)
        print(
            f"[{utc_now()}] [v3.2] ERROR: {msg} (adapter + GGUF ARE already verified locally).",
            flush=True,
        )
        return adapter_ok, parity_summary, errors


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo-root", type=Path, required=True)
    ap.add_argument("--archive-dir", type=Path, required=True)
    ap.add_argument("--train-jsonl", type=Path, required=True)
    ap.add_argument("--val-jsonl", type=Path, required=True)
    ap.add_argument("--finetune-zip", type=Path, required=True)
    ap.add_argument("--epochs", type=int, default=3)
    ap.add_argument("--batch-size", type=int, default=2)
    ap.add_argument("--grad-accum", type=int, default=20)
    ap.add_argument("--lr", type=float, default=8e-5)
    ap.add_argument("--pos-weight", type=float, default=1.5)
    ap.add_argument("--kl-alpha", type=float, default=0.8)
    ap.add_argument("--quants", default="Q4_K_M")
    ap.add_argument("--skip-probe", action="store_true")
    ap.add_argument("--probe-mib-s", type=float, default=None)
    ap.add_argument("--skip-upload", action="store_true")
    ap.add_argument("--monitor-only", action="store_true")
    ap.add_argument("--keep-session", action="store_true")
    args = ap.parse_args()

    env = env_with_path()
    quants = [q.strip() for q in args.quants.split(",") if q.strip()]
    if not quants:
        raise ValueError("--quants must specify at least one quantization (e.g. Q4_K_M)")
    primary_gguf_name = f"attune-lightning-4b-v3.2-{quants[0]}.gguf"
    script_git_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.repo_root, text=True).strip()
    train_sha = sha256_file(args.train_jsonl)
    val_sha = sha256_file(args.val_jsonl)
    print(
        f"[{utc_now()}] [v3.2] Starting pipeline | git={script_git_sha[:12]} | "
        f"train_sha={train_sha} | val_sha={val_sha}",
        flush=True,
    )

    gpu_info, is_fresh_session = acquire_a100_80gb(env)
    print(f"[{utc_now()}] [v3.2] GPU_ALLOCATED: {gpu_info} (fresh={is_fresh_session})", flush=True)

    probe_mb_s: float | None = args.probe_mib_s
    if not args.skip_probe:
        probe_mb_s = run_1gb_probe(args.repo_root, env)
        if probe_mb_s < 3.0:
            if is_fresh_session:
                print(f"[{utc_now()}] [v3.2] FATAL: download speed {probe_mb_s:.2f} MiB/s < 3.0 on fresh session; releasing GPU.", flush=True)
                stop_session("v32_probe_too_slow")
            else:
                log_hold_session("v3.2", f"download speed {probe_mb_s:.2f} MiB/s < 3.0 on reused session")
            return 6

    if not args.skip_upload:
        with tempfile.TemporaryDirectory() as td:
            tr_gz = Path(td) / "v32-train.jsonl.gz"
            va_gz = Path(td) / "v32-val.jsonl.gz"
            with args.train_jsonl.open("rb") as fi, gzip.open(tr_gz, "wb", compresslevel=6) as fo:
                shutil.copyfileobj(fi, fo)
            with args.val_jsonl.open("rb") as fi, gzip.open(va_gz, "wb", compresslevel=6) as fo:
                shutil.copyfileobj(fi, fo)
            subprocess.run(["colab", "upload", "-s", SESSION, str(args.finetune_zip), "/content/finetune.zip"], env=env, check=True, timeout=180)
            subprocess.run(["colab", "upload", "-s", SESSION, str(tr_gz), "/content/v32-train.jsonl.gz"], env=env, check=True, timeout=180)
            subprocess.run(["colab", "upload", "-s", SESSION, str(va_gz), "/content/v32-val.jsonl.gz"], env=env, check=True, timeout=180)

    overall_cap_s = 25200  # 7.0h overtime warning threshold (warn-only; never auto-releases VM)
    run_id: str | None = read_vm_watchdog_run_id(env) if args.monitor_only else make_watchdog_run_id("v3.2")
    watchdog_snippet = (
        build_overtime_watchdog_shell(
            cap_s=overall_cap_s,
            log_file="/content/vm_watchdog_v32.log",
            label="v3.2",
            run_id=run_id,
            mirror_log="/content/v32_vm.log",
        )
        if not args.monitor_only
        else ""
    )
    setup_cmd = f"""
set -euo pipefail
pkill -9 llama-server || true
sleep 2
{watchdog_snippet}

export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work
rm -rf "$ATTUNE_DIR" "$WORK_DIR/v32" "$WORK_DIR/runs/lightning_v32" "$WORK_DIR/lgt_v32_bundle"
mkdir -p "$ATTUNE_DIR" "$WORK_DIR"/{{gguf,runs,v32/data}}
unzip -q /content/finetune.zip -d "$ATTUNE_DIR"
gunzip -c /content/v32-train.jsonl.gz > "$WORK_DIR/v32/data/train.jsonl"
gunzip -c /content/v32-val.jsonl.gz > "$WORK_DIR/v32/data/val.jsonl"
echo "{train_sha}  $WORK_DIR/v32/data/train.jsonl" | sha256sum -c -
echo "{val_sha}  $WORK_DIR/v32/data/val.jsonl" | sha256sum -c -
wc -l "$WORK_DIR/v32/data/train.jsonl" "$WORK_DIR/v32/data/val.jsonl"

pip -q install -U transformers peft accelerate huggingface_hub gguf sentencepiece protobuf requests
cd "$WORK_DIR"
if [ ! -d llama.cpp ]; then
  curl -fsSL "https://github.com/ggml-org/llama.cpp/archive/{LLAMA_COMMIT}.tar.gz" -o llama.tar.gz
  mkdir llama.cpp && tar -xzf llama.tar.gz --strip-components=1 -C llama.cpp
fi
if [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-quantize" ] || [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-imatrix" ] || [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-server" ]; then
  cmake -S llama.cpp -B llama.cpp/build \
    -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native \
    -DLLAMA_BUILD_SERVER=ON -DLLAMA_BUILD_TOOLS=ON \
    -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF
  cmake --build llama.cpp/build --target llama-quantize llama-imatrix llama-server -j "$(nproc)"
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
print("V32_TRAIN_PACKAGES:", json.dumps(pkgs))
open("/content/work/v32/packages.json", "w").write(json.dumps(pkgs, indent=2) + "\\n")
PY
"""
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
  --train "$WORK_DIR/v32/data/train.jsonl" \
  --val "$WORK_DIR/v32/data/val.jsonl" \
  --out-dir "$WORK_DIR/runs/lightning_v32" \
  --epochs {args.epochs} --batch-size {args.batch_size} --grad-accum {args.grad_accum} --lr {args.lr} \
  --lora-r 16 --lora-alpha 32 --label-smoothing 0.05 --pos-weight {args.pos_weight} \
  --kl-alpha {args.kl_alpha} --pad-multiple 256 --max-length 4096 --seed 42 \
  --save-all-epochs --save-trainer-state --select-by val_loss --merge 2>&1 | tee "$WORK_DIR/runs/lightning_v32_train.log"

# Export GGUF and package all checkpoints BEFORE any post-training check that can fail.
python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
  --merged-hf "$WORK_DIR/runs/lightning_v32/merged_hf" \
  --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/v32/data/train.jsonl" \
  --quants {quants_str} \
  --name attune-lightning-4b-v3.2 \
  --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/lightning_v32_export.log"

# Keep merged_hf on disk for Phase 3 parity (run AFTER Mac verifies adapter + imatrix + GGUF).
rm -f "$WORK_DIR/gguf/attune-lightning-4b-v3.2-f16.gguf"

# Check if another epoch beats the val_loss-best epoch by >3pp on closes, decision, owner, or asked_you.
ALT_EP=$(python3 - <<'PY'
import json
hist = [h for h in json.loads(open("/content/work/runs/lightning_v32/history.json").read()) if h["epoch"] >= 1]
best = min(hist, key=lambda h: h["val_loss"])
best_bk = best["metrics"].get("by_kind", {{}})
alt = None
best_gain = 0.0
for h in hist:
    if h["epoch"] == best["epoch"]:
        continue
    bk = h["metrics"].get("by_kind", {{}})
    for k in ("closes", "decision", "owner", "asked_you"):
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
ad = f"/content/work/runs/lightning_v32/epoch_{{ep}}"
out = f"/content/work/runs/lightning_v32/merged_ep{{ep}}"
base = AutoModelForCausalLM.from_pretrained("h2oai/h2o-lightning-4b", torch_dtype=torch.bfloat16, device_map="cpu", trust_remote_code=True)
merged = PeftModel.from_pretrained(base, ad).merge_and_unload()
merged.save_pretrained(out, safe_serialization=True)
AutoTokenizer.from_pretrained(ad, trust_remote_code=True).save_pretrained(out)
print(f"Merged epoch_{{ep}} -> {{out}}")
PY
  python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
    --merged-hf "$WORK_DIR/runs/lightning_v32/merged_ep${{ALT_EP}}" \
    --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
    --llama-cpp "$WORK_DIR/llama.cpp" \
    --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
    --calib-jsonl "$WORK_DIR/v32/data/train.jsonl" \
    --quants Q4_K_M \
    --name "attune-lightning-4b-v3.2-ep${{ALT_EP}}" \
    --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/lightning_v32_ep${{ALT_EP}}_export.log"
  rm -rf "$WORK_DIR/runs/lightning_v32/merged_ep${{ALT_EP}}" "$WORK_DIR/gguf/attune-lightning-4b-v3.2-ep${{ALT_EP}}-f16.gguf"
fi

# Package in strict durability download order:
#   1) final/best adapter, all epoch adapters, trainer_state.pt, logs, splits, packages.json (excluding merged_hf)
#   2) imatrix.dat + calib.txt
#   3) Q4_K_M GGUF(s)
rm -rf "$WORK_DIR/lgt_v32_adapters_logs" "$WORK_DIR/lgt_v32_imatrix"
mkdir -p "$WORK_DIR/lgt_v32_adapters_logs/lightning_v32" "$WORK_DIR/lgt_v32_imatrix"
for item in "$WORK_DIR/runs/lightning_v32"/*; do
  bn=$(basename "$item")
  if [ "$bn" != "merged_hf" ]; then
    cp -r "$item" "$WORK_DIR/lgt_v32_adapters_logs/lightning_v32/"
  fi
done
cp "$WORK_DIR/runs/lightning_v32_train.log" "$WORK_DIR/runs/lightning_v32_export.log" "$WORK_DIR/v32/packages.json" "$WORK_DIR/lgt_v32_adapters_logs/"
if [ -n "$ALT_EP" ] && [ -f "$WORK_DIR/runs/lightning_v32_ep${{ALT_EP}}_export.log" ]; then
  cp "$WORK_DIR/runs/lightning_v32_ep${{ALT_EP}}_export.log" "$WORK_DIR/lgt_v32_adapters_logs/"
fi
cp "$WORK_DIR/v32/data/train.jsonl" "$WORK_DIR/v32/data/val.jsonl" "$WORK_DIR/lgt_v32_adapters_logs/"
tar -czf "$WORK_DIR/lightning_v32_adapters_logs.tar.gz" -C "$WORK_DIR/lgt_v32_adapters_logs" .

cp "$WORK_DIR/gguf/calib.txt" "$WORK_DIR/gguf/imatrix.dat" "$WORK_DIR/lgt_v32_imatrix/"
tar -czf "$WORK_DIR/lightning_v32_imatrix.tar.gz" -C "$WORK_DIR/lgt_v32_imatrix" .
(
  cd "$WORK_DIR"
  sha256sum lightning_v32_adapters_logs.tar.gz
  sha256sum lightning_v32_imatrix.tar.gz
  cd "$WORK_DIR/gguf"
  for g in attune-lightning-4b-v3.2-*.gguf; do
    [ -f "$g" ] && sha256sum "$g"
  done
) > "$WORK_DIR/lightning_v32_sha256.txt"
cat "$WORK_DIR/lightning_v32_sha256.txt"
"""
    out_dir = args.archive_dir / "lightning-v3.2"
    out_dir.mkdir(parents=True, exist_ok=True)
    if not args.monitor_only:
        full_vm_script = setup_cmd + "\n" + train_cmd
        with tempfile.TemporaryDirectory() as td:
            script_p = Path(td) / "run_v32_vm.sh"
            wrapper_p = Path(td) / "run_v32_wrapper.sh"
            script_p.write_text("#!/usr/bin/env bash\n" + full_vm_script + "\n", encoding="utf-8")
            wrapper_p.write_text(
                "#!/usr/bin/env bash\n"
                "rm -f /content/v32_vm.rc\n"
                "bash /content/run_v32_vm.sh > /content/v32_vm.log 2>&1\n"
                "rc=$?\n"
                "echo $rc > /content/v32_vm.rc\n"
                "exit $rc\n",
                encoding="utf-8",
            )
            subprocess.run(["colab", "upload", "-s", SESSION, str(script_p), "/content/run_v32_vm.sh"], env=env, check=True, timeout=120)
            subprocess.run(["colab", "upload", "-s", SESSION, str(wrapper_p), "/content/run_v32_wrapper.sh"], env=env, check=True, timeout=120)

        # Launch detached on VM with retry in case of transient WebSocket drop
        launch_chk_path = out_dir / "v32_launch_chk.log"
        for launch_try in range(1, 6):
            try:
                launch_res = subprocess.run(
                    ["colab", "exec", "-s", SESSION, "--timeout", "0"],
                    input=(
                        "import subprocess\n"
                        "subprocess.Popen(['nohup', 'bash', '/content/run_v32_wrapper.sh'], "
                        "stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, "
                        "close_fds=True, start_new_session=True)\n"
                        "print('DETACHED_LAUNCH_OK')\n"
                    ),
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=60,
                    check=False,
                )
                if launch_res.returncode == 0 and "DETACHED_LAUNCH_OK" in (launch_res.stdout or ""):
                    print(f"[{utc_now()}] [v3.2] Detached VM job launched on attempt #{launch_try}. Polling via HTTP...", flush=True)
                    break
                print(f"[{utc_now()}] [v3.2] Launch attempt #{launch_try} failed (rc={launch_res.returncode}); checking log...", flush=True)
            except subprocess.TimeoutExpired:
                print(f"[{utc_now()}] [v3.2] Launch attempt #{launch_try} timed out; checking if /content/v32_vm.log appeared...", flush=True)
            # Check over HTTP whether the detached script already started before retrying
            chk_dl = subprocess.run(
                ["colab", "download", "-s", SESSION, "/content/v32_vm.log", str(launch_chk_path)],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=45,
                check=False,
            )
            launch_chk_path.unlink(missing_ok=True)
            if chk_dl.returncode == 0:
                print(f"[{utc_now()}] [v3.2] Detached VM job confirmed running via HTTP log. Polling via HTTP...", flush=True)
                break
            time.sleep(5)
        else:
            log_hold_session("v3.2", "failed to confirm detached VM script launch")
            return 4

    # Poll /content/v32_vm.log and /content/v32_vm.rc purely over HTTP (immune to WebSocket drops)
    local_vm_log = out_dir / "v32_vm_live.log"
    local_vm_rc = out_dir / "v32_vm_live.rc"
    gate_checked = False
    synced_epochs: set[int] = set()
    poll_n = 0
    consec_err = 0
    rc = 1
    while True:
        time.sleep(90)
        poll_n += 1
        try:
            local_vm_rc.unlink(missing_ok=True)
            dl_log = subprocess.run(
                ["colab", "download", "-s", SESSION, "/content/v32_vm.log", str(local_vm_log)],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
            if dl_log.returncode != 0:
                raise RuntimeError((dl_log.stderr or dl_log.stdout)[-200:])
            consec_err = 0
            log_text = local_vm_log.read_text(encoding="utf-8", errors="replace")
            lines = [l for l in log_text.splitlines() if l.strip()]
            tail = " | ".join(lines[-3:])[-280:]
            watchdog_warns = [l for l in lines if "[vm-watchdog] WARNING:" in l]
            if watchdog_warns:
                print(f"[{utc_now()}] [v3.2] {watchdog_warns[-1]}", flush=True)

            # Check truncated=0 skipped=0 gate across both train and val dataset lines
            m_bad = re.search(r"truncated=([1-9]\d*)|skipped=([1-9]\d*)", log_text)
            if m_bad:
                print(f"[{utc_now()}] [v3.2] FATAL dataset gate failed ({m_bad.group(0)}); holding VM for inspection.", flush=True)
                return 7
            if not gate_checked and len(re.findall(r"\[DecisionDataset\][^\n]*truncated=0\s+skipped=0", log_text)) >= 2:
                gate_checked = True
                print(f"[{utc_now()}] [v3.2] DATASET_GATE_OK (train & val truncated=0 skipped=0)", flush=True)

            # Live per-epoch off-VM backup + SHA-256 verification (also includes best_lora & trainer_state.pt)
            for ep_m in re.finditer(r"saved epoch checkpoint to /content/work/runs/lightning_v32/epoch_(\d+)", log_text):
                ep = int(ep_m.group(1))
                if ep in synced_epochs:
                    continue
                # Wait briefly so best_lora / trainer_state.pt finish flushing right after epoch_N
                time.sleep(6)
                print(f"[{utc_now()}] [v3.2] Detected epoch_{ep} saved on VM; packaging & verifying off-VM copy...", flush=True)
                tar_cmd = (
                    "import hashlib, subprocess, pathlib\n"
                    f"ep = {ep}\n"
                    "root = pathlib.Path('/content/work/runs/lightning_v32')\n"
                    "items = [f'epoch_{ep}']\n"
                    "if (root / 'best_lora').exists(): items.append('best_lora')\n"
                    "if (root / 'history.json').exists(): items.append('history.json')\n"
                    "if (root / 'last_trainer_state.pt').exists(): items.append('last_trainer_state.pt')\n"
                    "out = pathlib.Path(f'/content/work/epoch_{ep}_sync.tar.gz')\n"
                    "subprocess.run(['tar', '-czf', str(out), '-C', str(root)] + items, check=True)\n"
                    "h = hashlib.sha256(out.read_bytes()).hexdigest()\n"
                    "print(f'EPOCH_SYNC_SHA={h} BYTES={out.stat().st_size} ITEMS={items}')\n"
                )
                try:
                    t_res = subprocess.run(
                        ["colab", "exec", "-s", SESSION, "--timeout", "0"],
                        input=tar_cmd,
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=180,
                        check=False,
                    )
                    m_sha = re.search(r"EPOCH_SYNC_SHA=([0-9a-f]{64})", t_res.stdout or "")
                    if not m_sha:
                        print(f"[{utc_now()}] [v3.2] EPOCH_{ep}_SYNC_WARN: could not package ({(t_res.stdout + t_res.stderr)[-200:]})", flush=True)
                        continue
                    ep_sha = m_sha.group(1)
                    local_tar = out_dir / f"epoch_{ep}_sync.tar.gz"
                    if download_and_verify(f"/content/work/epoch_{ep}_sync.tar.gz", local_tar, ep_sha, env):
                        extract_root = out_dir / "lightning_v32"
                        extract_root.mkdir(parents=True, exist_ok=True)
                        subprocess.run(["tar", "-xzf", str(local_tar), "-C", str(extract_root)], check=True)
                        local_tar.unlink(missing_ok=True)
                        for md in extract_root.rglob("README.md"):
                            md.rename(md.with_name("adapter_readme.txt"))
                        synced_epochs.add(ep)
                        ts_exists = (extract_root / "best_lora" / "trainer_state.pt").exists()
                        ts_bytes = (extract_root / "best_lora" / "trainer_state.pt").stat().st_size if ts_exists else 0
                        marker = {
                            "epoch": ep,
                            "tar_sha256": ep_sha,
                            "verified_at_utc": utc_now(),
                            "trainer_state_synced": ts_exists,
                            "trainer_state_bytes": ts_bytes,
                        }
                        (out_dir / f"epoch_{ep}_verified.json").write_text(
                            json.dumps(marker, indent=2) + "\n", encoding="utf-8"
                        )
                        print(
                            f"[{utc_now()}] [v3.2] EPOCH_{ep}_SYNC_VERIFIED: sha256={ep_sha} "
                            f"trainer_state_bytes={ts_bytes}",
                            flush=True,
                        )
                    else:
                        print(f"[{utc_now()}] [v3.2] EPOCH_{ep}_SYNC_FAILED: download/sha256 mismatch (training continues!)", flush=True)
                except Exception as sync_exc:
                    print(f"[{utc_now()}] [v3.2] EPOCH_{ep}_SYNC_ERROR: {sync_exc} (training continues!)", flush=True)

            dl_rc = subprocess.run(
                ["colab", "download", "-s", SESSION, "/content/v32_vm.rc", str(local_vm_rc)],
                env=env,
                capture_output=True,
                text=True,
                timeout=45,
                check=False,
            )
            done_val = local_vm_rc.read_text(encoding="utf-8").strip() if (dl_rc.returncode == 0 and local_vm_rc.exists()) else ""
            # Every 2nd poll (~3 min) and on poll #1, run a real Jupyter kernel
            # execution heartbeat (with text=True and explicit HB_OK verification)
            # so Colab's 30-min idle-kernel reaper never reclaims the VM while
            # detached training runs.
            hb_status = "-"
            if poll_n == 1 or poll_n % 2 == 0:
                try:
                    hb_res = subprocess.run(
                        ["colab", "exec", "-s", SESSION],
                        input="print('HB_OK')\n",
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=60,
                        check=False,
                    )
                    hb_status = "ok" if (hb_res.returncode == 0 and "HB_OK" in (hb_res.stdout or "")) else f"fail({hb_res.returncode})"
                except Exception as hb_exc:
                    hb_status = f"err({type(hb_exc).__name__})"
            print(f"[{utc_now()}] [v3.2-poll #{poll_n}] done={done_val!r} hb={hb_status} synced={sorted(synced_epochs)} tail={tail}", flush=True)
            if done_val:
                rc = int(done_val) if done_val.isdigit() else 1
                break
        except Exception as exc:
            consec_err += 1
            print(f"[{utc_now()}] [v3.2-poll #{poll_n}] HTTP poll error #{consec_err}: {exc}", flush=True)
            if "File or directory not found" in str(exc) and consec_err >= 3:
                sess_chk = subprocess.run(["colab", "sessions"], env=env, capture_output=True, text=True, timeout=45, check=False)
                if "No active sessions" in (sess_chk.stdout + sess_chk.stderr):
                    print(f"[{utc_now()}] [v3.2] FATAL: Colab session disappeared from server; exiting.", flush=True)
                    return 8
            if consec_err >= 40:
                print(f"[{utc_now()}] [v3.2] 40 consecutive poll errors (~60m); holding VM / exiting without destroy.", flush=True)
                return 8

    local_vm_rc.unlink(missing_ok=True)
    if rc != 0:
        log_hold_session("v3.2", f"VM training/export script exited rc={rc}")
        return rc

    # Phase 2 (local): Download & SHA-256 verify ALL artifacts BEFORE any post-train checks,
    # in strict durability order:
    #   1) final/best adapter, all epoch adapters, trainer_state.pt, logs, splits
    #   2) imatrix.dat + calib.txt
    #   3) Q4_K_M GGUF(s)
    # For --monitor-only, snapshot the active run_id BEFORE download so release is only
    # allowed if the same run is still active on the VM immediately before release.
    monitor_pre_download_run_id = run_id or (read_vm_watchdog_run_id(env) if args.monitor_only else None)
    subprocess.run(
        ["colab", "download", "-s", SESSION, "/content/work/lightning_v32_sha256.txt", str(out_dir / "lightning_v32_sha256.txt")],
        env=env,
        check=True,
        timeout=60,
    )
    shas = parse_sha_file(out_dir / "lightning_v32_sha256.txt")

    if not download_and_verify(
        "/content/work/lightning_v32_adapters_logs.tar.gz",
        out_dir / "lightning_v32_adapters_logs.tar.gz",
        shas["lightning_v32_adapters_logs.tar.gz"],
        env,
    ):
        log_hold_session("v3.2", "adapters/logs bundle download/SHA-256 verification failed")
        return 5
    subprocess.run(["tar", "-xzf", str(out_dir / "lightning_v32_adapters_logs.tar.gz"), "-C", str(out_dir)], check=True)
    (out_dir / "lightning_v32_adapters_logs.tar.gz").unlink(missing_ok=True)
    for md in out_dir.rglob("README.md"):
        md.rename(md.with_name("adapter_readme.txt"))
    for lf in out_dir.glob("*.log"):
        sanitize_log_file(lf)

    if not download_and_verify(
        "/content/work/lightning_v32_imatrix.tar.gz",
        out_dir / "lightning_v32_imatrix.tar.gz",
        shas["lightning_v32_imatrix.tar.gz"],
        env,
    ):
        log_hold_session("v3.2", "imatrix download/SHA-256 verification failed")
        return 5
    subprocess.run(["tar", "-xzf", str(out_dir / "lightning_v32_imatrix.tar.gz"), "-C", str(out_dir)], check=True)
    (out_dir / "lightning_v32_imatrix.tar.gz").unlink(missing_ok=True)

    gguf_files = [k for k in sorted(shas.keys()) if k.endswith(".gguf")]
    check_min_free_gib(args.archive_dir, 15.0, "Lightning v3.2 GGUFs")
    for gname in gguf_files:
        if not download_and_verify(f"/content/work/gguf/{gname}", out_dir / gname, shas[gname], env):
            log_hold_session("v3.2", f"GGUF {gname} download/SHA-256 verification failed")
            return 5

    print(f"[{utc_now()}] [v3.2] ALL ADAPTERS, LOGS, IMATRIX, AND GGUFS VERIFIED LOCALLY. Running Phase 3 VM checks...", flush=True)

    # Confirm best_lora + primary GGUF exist and match SHA-256 locally BEFORE Phase 3 checks
    best_adapter_file = out_dir / "lightning_v32" / "best_lora" / "adapter_model.safetensors"
    primary_gguf = out_dir / primary_gguf_name
    if not best_adapter_file.exists():
        raise RuntimeError(f"Missing best_lora locally: {best_adapter_file}")
    if not primary_gguf.exists():
        raise RuntimeError(f"Missing primary GGUF locally: {primary_gguf}")
    if primary_gguf_name not in shas or sha256_file(primary_gguf) != shas[primary_gguf_name]:
        raise RuntimeError(f"Primary GGUF sha256 mismatch for {primary_gguf_name}")

    # Phase 3 (VM, ONLY AFTER best adapter + GGUF are verified locally):
    # Run adapter-load verification and 10-row HF-vs-GGUF parity via /v1/systemone
    # detached on the VM and poll over HTTP so colab exec's 30 s timeout cannot abort it.
    post_check_errors: list[str] = []
    parity_summary: dict = {}
    adapter_load_verified = False
    try:
        adapter_load_verified, parity_summary, post_check_errors = run_vm_post_checks_detached(
            out_dir, env, gguf_name=primary_gguf_name
        )
    except Exception as exc:
        post_check_errors = [f"VM post-checks crashed: {exc}"]
        print(
            f"[{utc_now()}] [v3.2] ERROR: VM post-checks crashed: {exc} "
            "(adapter + GGUF ARE already verified locally).",
            flush=True,
        )

    if not post_check_errors:
        if not adapter_load_verified:
            post_check_errors.append("VM adapter load check did not succeed")
        if not parity_summary or not parity_summary.get("passed") or not parity_summary.get("n"):
            post_check_errors.append("VM parity check did not pass or had zero comparisons")
    post_checks_passed = len(post_check_errors) == 0

    mpath = args.archive_dir / "manifest.json"
    existing_meta: dict = {}
    if mpath.exists():
        loaded = json.loads(mpath.read_text(encoding="utf-8"))
        existing_meta = {k: v for k, v in loaded.items() if k not in ("generated_at_utc", "files")}
    existing_meta["lightning_v32"] = {
        "script_git_commit": script_git_sha,
        "gpu": gpu_info,
        "download_probe_mib_s": round(probe_mb_s, 2) if probe_mb_s is not None else None,
        "train_jsonl": str(args.train_jsonl),
        "train_jsonl_sha256": train_sha,
        "val_jsonl": str(args.val_jsonl),
        "val_jsonl_sha256": val_sha,
        "trainer_state_saved": True,
        "vm_parity": parity_summary,
        "command": (
            f"train_lora.py --base-model h2oai/h2o-lightning-4b --epochs {args.epochs} "
            f"--batch-size {args.batch_size} --grad-accum {args.grad_accum} --lr {args.lr} "
            f"--lora-r 16 --lora-alpha 32 --label-smoothing 0.05 --pos-weight {args.pos_weight} "
            f"--kl-alpha {args.kl_alpha} --pad-multiple 256 --max-length 4096 --seed 42 "
            "--save-all-epochs --save-trainer-state --select-by val_loss --merge"
        ),
        "exported_ggufs": gguf_files,
        "adapter_load_verified": adapter_load_verified,
        "post_checks_passed": post_checks_passed,
        "post_check_errors": post_check_errors,
    }
    build_and_verify_manifest(args.archive_dir, existing_meta)

    released_gpu = False
    if not args.keep_session:
        if args.monitor_only and not can_monitor_release_session(monitor_pre_download_run_id, env):
            print(
                f"[{utc_now()}] [v3.2] WARN: --monitor-only refusing to release session {SESSION} "
                f"(VM run_id missing or changed from {monitor_pre_download_run_id!r}); stop manually if safe.",
                flush=True,
            )
        else:
            stop_session(
                "lightning_v32_verified"
                if post_checks_passed
                else "lightning_v32_artifacts_verified_post_checks_failed"
            )
            released_gpu = True
            subprocess.run(["colab", "usage"], env=env, timeout=45, check=False)
            subprocess.run(["colab", "sessions"], env=env, timeout=45, check=False)
    if post_checks_passed:
        print(f"[{utc_now()}] LIGHTNING_V32_COMPLETE", flush=True)
        return 0
    gpu_status = "GPU released" if released_gpu else "GPU kept"
    print(
        f"[{utc_now()}] LIGHTNING_V32_POST_CHECKS_FAILED: {'; '.join(post_check_errors)} "
        f"(artifacts verified and kept; {gpu_status})",
        flush=True,
    )
    return 9


if __name__ == "__main__":
    raise SystemExit(main())
