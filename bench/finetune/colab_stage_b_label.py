#!/usr/bin/env python3
"""Stage B Colab runner: 31B teacher dev gate -> stateful EN+DA corpus -> local Rust export -> 31B labelling -> STOP for review.

Uses an active `attune-v3-label` A100-SXM4-80GB session running `google/gemma-4-31B-it@Q8_0`
(`llama-server -lv 4 -ngl 99 -c 16384 --parallel 4`, verifying 61/61 layers on GPU):
  1. Scores 31B on `bench/finetune/dev/dev_en_da_v31.json` FIRST (`teacher_dev_scores.json`).
  2. Generates 80 fresh stateful EN+DA meetings across 16 non-gate domains, downloads them
     to Mac, runs `check_overlap.py` against all 5 gate fixtures, exports exact stateful
     Rust requests locally via `export-prompts`, and uploads them back to the VM.
  3. Labels all requests with 31B using Stage B rubrics + generator-vs-teacher agreement
     filtering, syncing labels to Mac every 5 minutes.
  4. Downloads all accepted/conflict/rejected JSONLs + summary to `<archive-dir>/stage-b-labels/`,
     runs `check_overlap.py` on every accepted file, RELEASES THE GPU, and STOPS for review.
"""
from __future__ import annotations

import argparse
import gzip
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from colab_phase_c_archive import (  # noqa: E402
    LLAMA_COMMIT,
    SESSION,
    build_overtime_watchdog_shell,
    can_monitor_release_session,
    download_and_verify,
    env_with_path,
    make_watchdog_run_id,
    parse_sha_file,
    read_vm_watchdog_run_id,
    run_remote_bash,
    sanitize_log_file,
    stop_session,
    utc_now,
)

TEACHER_REPO = "ggml-org/gemma-4-31B-it-GGUF"
TEACHER_FILE = "gemma-4-31B-it-Q8_0.gguf"


def _monitor_and_finish(
    args: argparse.Namespace,
    env: dict[str, str],
    labels_dir: Path,
    v2_out: Path,
    has_v2_queue: bool,
    run_id: str | None = None,
) -> int:
    """Polls detached Stage B job via pure HTTP downloads, syncs every 4m, downloads finals, and releases GPU."""
    poll_n = 0
    final_rc: int | None = None
    consecutive_errors = 0
    log_tmp = args.out_dir / "stage_b_detached.log"
    rc_tmp = args.out_dir / "stage_b_detached.rc"
    while True:
        time.sleep(120)
        poll_n += 1
        do_sync = (poll_n % 2 == 0)
        try:
            rc_tmp.unlink(missing_ok=True)
            dl_log = subprocess.run(
                ["colab", "download", "-s", SESSION, "/content/work/stage_b_detached.log", str(log_tmp)],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
            if dl_log.returncode != 0:
                raise RuntimeError((dl_log.stderr or dl_log.stdout)[-200:])
            consecutive_errors = 0
            tail_lines = [l for l in log_tmp.read_text(encoding="utf-8", errors="replace").splitlines() if l.strip()][-3:]
            # Check if detached rc file exists
            dl_rc = subprocess.run(
                ["colab", "download", "-s", SESSION, "/content/work/stage_b_detached.rc", str(rc_tmp)],
                env=env,
                capture_output=True,
                text=True,
                timeout=45,
                check=False,
            )
            done_val = rc_tmp.read_text(encoding="utf-8").strip() if (dl_rc.returncode == 0 and rc_tmp.exists()) else ""
            print(f"[{utc_now()}] [stage-b-poll #{poll_n}] done={done_val!r} tail={' | '.join(tail_lines)}", flush=True)
            if do_sync and not done_val:
                try:
                    subprocess.run(
                        ["colab", "exec", "-s", SESSION],
                        input="import subprocess; subprocess.run(['tar', '-czf', '/content/stage_b_sync.tar.gz', '-C', '/content/work/stage_b', 'labels', 'v2_verified'], check=False)\n",
                        env=env,
                        text=True,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=60,
                        check=False,
                    )
                    dl = subprocess.run(
                        ["colab", "download", "-s", SESSION, "/content/stage_b_sync.tar.gz", str(args.out_dir / "stage_b_sync.tar.gz")],
                        env=env,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=120,
                        check=False,
                    )
                    if dl.returncode == 0 and (args.out_dir / "stage_b_sync.tar.gz").exists():
                        subprocess.run(["tar", "-xzf", str(args.out_dir / "stage_b_sync.tar.gz"), "-C", str(args.out_dir)], check=False)
                        if (args.out_dir / "v2_verified").exists():
                            v2_out.mkdir(parents=True, exist_ok=True)
                            for f in (args.out_dir / "v2_verified").glob("*"):
                                shutil.copy2(f, v2_out / f.name)
                except Exception as sync_exc:
                    print(f"[{utc_now()}] [stage-b-sync] warning: {sync_exc}", flush=True)
            if done_val == "0":
                final_rc = 0
                break
            if done_val:
                final_rc = int(done_val) if done_val.isdigit() else 1
                break
        except Exception as exc:
            consecutive_errors += 1
            print(f"[{utc_now()}] [stage-b-poll #{poll_n}] transient error ({consecutive_errors}): {exc}", flush=True)
            subprocess.run(["colab", "sessions"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30, check=False)
            if consecutive_errors >= 6:
                print(
                    f"[{utc_now()}] [stage-b-poll] 6 consecutive poll failures; HOLDING GPU for inspection/rescue.",
                    flush=True,
                )
                return 4

    rc_tmp.unlink(missing_ok=True)
    if final_rc != 0:
        # Rescue any labels already packaged before returning non-zero; hold GPU instead of destroying.
        rescue_tar = args.out_dir / "stage_b_labels_final.tar.gz"
        dl_rescue = subprocess.run(
            ["colab", "download", "-s", SESSION, "/content/work/stage_b_labels_final.tar.gz", str(rescue_tar)],
            env=env,
            capture_output=True,
            text=True,
            timeout=300,
            check=False,
        )
        if dl_rescue.returncode == 0 and rescue_tar.exists():
            labels_dir.mkdir(parents=True, exist_ok=True)
            subprocess.run(["tar", "-xzf", str(rescue_tar), "-C", str(labels_dir)], check=False)
            rescue_tar.unlink(missing_ok=True)
        print(
            f"[{utc_now()}] [stage-b-poll] Detached job exited rc={final_rc}; HOLDING GPU for inspection/rescue.",
            flush=True,
        )
        return final_rc

    # For --monitor-only, snapshot the active run_id BEFORE downloading so release is
    # authorized only if the same run is still active on the VM immediately before release.
    monitor_pre_download_run_id = read_vm_watchdog_run_id(env) if run_id is None else run_id
    sha_file = args.out_dir / "stage_b_sha256.txt"
    subprocess.run(
        ["colab", "download", "-s", SESSION, "/content/work/stage_b_sha256.txt", str(sha_file)],
        env=env,
        check=True,
        timeout=60,
    )
    shas = parse_sha_file(sha_file)

    if has_v2_queue:
        v2_tar = args.out_dir / "stage_b_v2_verified.tar.gz"
        if not download_and_verify(
            "/content/work/stage_b_v2_verified.tar.gz",
            v2_tar,
            shas["stage_b_v2_verified.tar.gz"],
            env,
        ):
            print(f"[{utc_now()}] [stage-b] ERROR: stage_b_v2_verified.tar.gz SHA-256 verification failed; HOLDING GPU.", flush=True)
            return 5
        v2_out.mkdir(parents=True, exist_ok=True)
        subprocess.run(["tar", "-xzf", str(v2_tar), "-C", str(v2_out)], check=True)
        v2_tar.unlink(missing_ok=True)

    final_tar = args.out_dir / "stage_b_labels_final.tar.gz"
    if not download_and_verify(
        "/content/work/stage_b_labels_final.tar.gz",
        final_tar,
        shas["stage_b_labels_final.tar.gz"],
        env,
    ):
        print(f"[{utc_now()}] [stage-b] ERROR: stage_b_labels_final.tar.gz SHA-256 verification failed; HOLDING GPU.", flush=True)
        return 5
    labels_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(["tar", "-xzf", str(final_tar), "-C", str(labels_dir)], check=True)
    final_tar.unlink(missing_ok=True)
    (args.out_dir / "stage_b_sync.tar.gz").unlink(missing_ok=True)
    shutil.rmtree(args.out_dir / "v2_verified", ignore_errors=True)

    tlog = args.out_dir / "teacher_stage_b.log"
    subprocess.run(["colab", "download", "-s", SESSION, "/content/work/teacher_stage_b.log", str(tlog)], env=env, check=False, timeout=60)
    if tlog.exists():
        sanitize_log_file(tlog)

    post_check_errors: list[str] = []
    ok_files = [p for p in sorted(labels_dir.glob("*.jsonl")) if not p.name.endswith((".conflicts.jsonl", ".rejected.jsonl"))]
    if not ok_files:
        post_check_errors.append("no accepted Stage B label JSONL files found for overlap check")
    else:
        try:
            overlap_res = subprocess.run(
                [sys.executable, str(HERE / "check_overlap.py"), *[str(p) for p in ok_files]],
                check=False,
            )
            if overlap_res.returncode != 0:
                post_check_errors.append(f"check_overlap.py exited rc={overlap_res.returncode}")
        except Exception as exc:
            post_check_errors.append(f"check_overlap.py crashed: {exc}")
    post_checks_passed = len(post_check_errors) == 0

    summary_path = args.out_dir / "stage_b_post_check_summary.json"
    summary_path.write_text(
        json.dumps(
            {
                "verified_at_utc": utc_now(),
                "verified_tarballs": sorted(shas.keys()),
                "ok_files": [p.name for p in ok_files],
                "post_checks_passed": post_checks_passed,
                "post_check_errors": post_check_errors,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )

    released_gpu = False
    if run_id is None and not can_monitor_release_session(monitor_pre_download_run_id, env):
        print(
            f"[{utc_now()}] [stage-b] WARN: --monitor-only refusing to release session {SESSION} "
            f"(VM run_id missing or changed from {monitor_pre_download_run_id!r}); stop manually if safe.",
            flush=True,
        )
    else:
        stop_session(
            "stage_b_labels_ready_for_review"
            if post_checks_passed
            else "stage_b_labels_downloaded_overlap_check_failed"
        )
        released_gpu = True
        subprocess.run(["colab", "usage"], env=env, timeout=45, check=False)
        subprocess.run(["colab", "sessions"], env=env, timeout=45, check=False)
    if post_checks_passed:
        print(
            f"[{utc_now()}] "
            + ("STAGE_B_LABELS_COMPLETE_AND_GPU_RELEASED" if released_gpu else "STAGE_B_LABELS_COMPLETE_GPU_KEPT"),
            flush=True,
        )
        return 0
    gpu_status = "GPU released" if released_gpu else "GPU kept"
    print(
        f"[{utc_now()}] STAGE_B_LABELS_POST_CHECKS_FAILED: {'; '.join(post_check_errors)} "
        f"(labels verified and kept; {gpu_status})",
        flush=True,
    )
    return 9


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo-root", type=Path, required=True)
    ap.add_argument("--out-dir", type=Path, required=True, help="Local archive dir for Stage B labels")
    ap.add_argument("--finetune-zip", type=Path, required=True)
    ap.add_argument("--export-bin", type=Path, required=True, help="Local Mac export-prompts binary")
    ap.add_argument("--count", type=int, default=80, help="Stateful EN+DA meetings to generate")
    ap.add_argument("--skip-tasks", default="live_sentiment_stance,live_sentiment_role")
    ap.add_argument("--skip-qkeys", default="", help="Comma-separated task:qkey pairs to skip (e.g. live_coach:asked_you)")
    ap.add_argument("--v2-relabel-queue", type=Path, default=None, help="Optional v2_relabel_31b_queue.jsonl to verify on the same 31B server")
    ap.add_argument("--dev-only", action="store_true", help="Stop after scoring 31B on dev_en_da_v31.json")
    ap.add_argument("--skip-dev", action="store_true", help="Skip Step 1 dev scoring if already completed")
    ap.add_argument("--skip-generate", action="store_true", help="Skip Step 2 generation and upload existing local corpus+requests from --out-dir")
    ap.add_argument("--monitor-only", action="store_true", help="Attach to an already-running detached Stage B job on SESSION, sync every 4m, download finals, and release GPU")
    ap.add_argument("--parallel", type=int, default=4, help="llama-server --parallel slots (use 8 with --skip-generate for 2x labelling throughput)")
    ap.add_argument("--keep-session", action="store_true", help="With --dev-only, keep the warm VM alive (30m failsafe) instead of releasing immediately")
    ap.add_argument("--reuse-vm", action="store_true", help="Reuse an already-booted warm 31B server on the active session")
    ap.add_argument("--min-dev-acc", type=float, default=0.75, help="Warn/print tasks below this teacher dev accuracy")
    args = ap.parse_args()

    env = env_with_path()
    args.out_dir.mkdir(parents=True, exist_ok=True)
    labels_dir = args.out_dir / "labels"
    v2_out = args.out_dir / "v2-verified"
    has_v2_queue = bool(args.v2_relabel_queue and args.v2_relabel_queue.exists())

    if args.monitor_only:
        return _monitor_and_finish(args, env, labels_dir, v2_out, has_v2_queue, run_id=None)

    dev_file = args.repo_root / "bench/finetune/dev/dev_en_da_v31_v2.json"

    # Pre-export dev set locally with exact Rust export-prompts so Colab needs no Cargo.
    dev_reqs = args.out_dir / "dev_en_da_v31_requests.jsonl"
    subprocess.run(
        [str(args.export_bin), str(dev_file), f"--out={dev_reqs}"],
        check=True,
    )

    subprocess.run(["colab", "upload", "-s", SESSION, str(args.finetune_zip), "/content/finetune.zip"], env=env, check=True, timeout=180)
    subprocess.run(["colab", "upload", "-s", SESSION, str(dev_reqs), "/content/dev_en_da_v31_requests.jsonl"], env=env, check=True, timeout=180)

    # Setup VM, build llama-server CUDA, download 31B Q8_0, verify 61/61 GPU offload
    cap_s = 1800 if (args.dev_only and args.keep_session) else 28800  # 30m dev-hold warning or 8h warning
    run_id = make_watchdog_run_id("stage-b-label")
    watchdog_snippet = build_overtime_watchdog_shell(
        cap_s=cap_s,
        log_file="/content/vm_watchdog_stage_b.log",
        label="Stage B",
        run_id=run_id,
    )
    if args.reuse_vm:
        reuse_cmd = f"""
set -euo pipefail
{watchdog_snippet}
export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work
pkill -9 -f "[s]tage_b_dataset.py" || true
rm -rf "$ATTUNE_DIR"
mkdir -p "$ATTUNE_DIR" "$WORK_DIR/stage_b"
unzip -q /content/finetune.zip -d "$ATTUNE_DIR"
pkill -9 llama-server || true
sleep 2
"$WORK_DIR/llama.cpp/build/bin/llama-server" \\
  -m "$WORK_DIR/gguf/{TEACHER_FILE}" \\
  --host 127.0.0.1 --port 8000 -ngl 99 -c 32768 --parallel {args.parallel} \\
  --flash-attn on --jinja --reasoning-budget 0 -lv 4 > "$WORK_DIR/teacher_stage_b.log" 2>&1 &
for i in $(seq 1 180); do
  if curl -sf http://127.0.0.1:8000/health >/dev/null; then break; fi
  sleep 2
done
curl -sf http://127.0.0.1:8000/health >/dev/null
grep -E "offloaded [0-9]+/[0-9]+ layers to GPU" "$WORK_DIR/teacher_stage_b.log" | tail -n 3
if ! grep -q "offloaded 61/61 layers to GPU" "$WORK_DIR/teacher_stage_b.log"; then
  echo "FATAL: 31B did not offload 61/61 layers to GPU!"
  exit 7
fi
echo "REUSE_VM_OK"
"""
        rc = run_remote_bash(reuse_cmd, env)
        if rc != 0:
            print(f"[{utc_now()}] [stage-b] Warm VM reuse failed rc={rc}; releasing GPU.", flush=True)
            stop_session("stage_b_reuse_failed")
            return rc
    else:
        boot_cmd = f"""
set -euo pipefail
{watchdog_snippet}

export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work
rm -rf "$ATTUNE_DIR"
mkdir -p "$ATTUNE_DIR" "$WORK_DIR"/{{gguf,stage_b}}
unzip -q /content/finetune.zip -d "$ATTUNE_DIR"
pip -q install -U huggingface_hub

cd "$WORK_DIR"
if [ ! -d llama.cpp ]; then
  curl -fsSL "https://github.com/ggml-org/llama.cpp/archive/{LLAMA_COMMIT}.tar.gz" -o llama.tar.gz
  mkdir llama.cpp && tar -xzf llama.tar.gz --strip-components=1 -C llama.cpp
fi
if [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-server" ]; then
  cmake -S llama.cpp -B llama.cpp/build \
    -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native \
    -DLLAMA_BUILD_SERVER=ON -DLLAMA_BUILD_TOOLS=ON \
    -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF
  cmake --build llama.cpp/build --target llama-server -j "$(nproc)"
fi

python3 - <<'PY'
from pathlib import Path
from huggingface_hub import hf_hub_download
p = Path("/content/work/gguf/{TEACHER_FILE}")
if not p.exists():
    hf_hub_download(repo_id="{TEACHER_REPO}", filename="{TEACHER_FILE}", local_dir="/content/work/gguf")
print("Teacher GGUF ready:", p, p.stat().st_size)
PY

pkill -9 llama-server || true
"$WORK_DIR/llama.cpp/build/bin/llama-server" \
  -m "$WORK_DIR/gguf/{TEACHER_FILE}" \
  --host 127.0.0.1 --port 8000 -ngl 99 -c 32768 --parallel {args.parallel} \
  --flash-attn on --jinja --reasoning-budget 0 -lv 4 > "$WORK_DIR/teacher_stage_b.log" 2>&1 &

for i in $(seq 1 180); do
  if curl -sf http://127.0.0.1:8000/health >/dev/null; then break; fi
  sleep 2
done
curl -sf http://127.0.0.1:8000/health >/dev/null
grep -E "offloaded [0-9]+/[0-9]+ layers to GPU" "$WORK_DIR/teacher_stage_b.log" | tail -n 3
if ! grep -q "offloaded 61/61 layers to GPU" "$WORK_DIR/teacher_stage_b.log"; then
  echo "FATAL: 31B did not offload 61/61 layers to GPU!"
  exit 7
fi
echo "TEACHER_31B_READY_61_61"
"""
        rc = run_remote_bash(boot_cmd, env)
        if rc != 0:
            if args.keep_session:
                print(
                    f"[{utc_now()}] [stage-b] Teacher boot failed rc={rc}; holding VM for fix/retry "
                    f"(release manually when done with: colab stop -s {SESSION}).",
                    flush=True,
                )
            else:
                print(f"[{utc_now()}] [stage-b] Teacher boot failed rc={rc}; releasing GPU.", flush=True)
                stop_session("stage_b_boot_failed")
            return rc

    # Step 1: Score 31B teacher on hand-labelled dev_en_da_v31_v2.json FIRST!
    if not args.skip_dev:
        dev_cmd = """
set -euo pipefail
python3 -u /content/attune-rs/bench/finetune/score_teacher_dev.py \
  --dev-file /content/attune-rs/bench/finetune/dev/dev_en_da_v31_v2.json \
  --pre-exported /content/dev_en_da_v31_requests.jsonl \
  --base-url http://127.0.0.1:8000/v1 \
  --model gemma-4-31b-it \
  --concurrency 4 \
  --out /content/work/stage_b/teacher_dev_scores.json
(
  cd /content/work/stage_b
  sha256sum teacher_dev_scores.json
) > /content/work/stage_b/teacher_dev_scores.sha256
"""
        rc = run_remote_bash(dev_cmd, env)
        if rc != 0:
            stop_session("stage_b_dev_score_failed")
            return rc
        dev_sha_path = args.out_dir / "teacher_dev_scores.sha256"
        dl_sha = subprocess.run(
            ["colab", "download", "-s", SESSION, "/content/work/stage_b/teacher_dev_scores.sha256", str(dev_sha_path)],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        dev_shas = parse_sha_file(dev_sha_path) if (dl_sha.returncode == 0 and dev_sha_path.exists()) else {}
        expected_dev_sha = dev_shas.get("teacher_dev_scores.json", "")
        local_dev_scores = args.out_dir / "teacher_dev_scores.json"
        if not expected_dev_sha or not download_and_verify(
            "/content/work/stage_b/teacher_dev_scores.json",
            local_dev_scores,
            expected_dev_sha,
            env,
        ):
            print(
                f"[{utc_now()}] [stage-b] ERROR: teacher_dev_scores.json SHA-256 verification failed; HOLDING GPU.",
                flush=True,
            )
            return 5
        dev_scores = json.loads(local_dev_scores.read_text(encoding="utf-8"))
        weak = {k: v for k, v in dev_scores["summary"].items() if v["acc"] < args.min_dev_acc}
        print(f"[{utc_now()}] [stage-b] Teacher dev scores SHA-256 verified and saved; tasks below {args.min_dev_acc}: {list(weak.keys())}", flush=True)
        if args.dev_only:
            if args.keep_session:
                print(
                    f"[{utc_now()}] [stage-b] --dev-only --keep-session: dev scores hash-verified locally; "
                    f"holding warm 31B VM (stop manually when done: colab stop -s {SESSION}).",
                    flush=True,
                )
            else:
                stop_session("stage_b_dev_only_done")
            return 0

    local_corpus = args.out_dir / "v31-stateful-corpus.jsonl"
    local_reqs = args.out_dir / "v31-stateful-requests.jsonl"
    if args.skip_generate:
        try:
            assert local_corpus.exists() and local_reqs.exists(), "missing local corpus/requests for --skip-generate"
            subprocess.run([sys.executable, str(HERE / "check_overlap.py"), str(local_corpus)], check=True)
            with tempfile.TemporaryDirectory() as td:
                req_gz = Path(td) / "v31-stateful-requests.jsonl.gz"
                with local_reqs.open("rb") as fi, gzip.open(req_gz, "wb", compresslevel=6) as fo:
                    shutil.copyfileobj(fi, fo)
                subprocess.run(["colab", "upload", "-s", SESSION, str(local_corpus), "/content/work/stage_b/v31-stateful-corpus.jsonl"], env=env, check=True, timeout=180)
                subprocess.run(["colab", "upload", "-s", SESSION, str(req_gz), "/content/work/stage_b/v31-stateful-requests.jsonl.gz"], env=env, check=True, timeout=180)
            rc = run_remote_bash("set -euo pipefail; gunzip -f /content/work/stage_b/v31-stateful-requests.jsonl.gz; wc -l /content/work/stage_b/v31-stateful-corpus.jsonl /content/work/stage_b/v31-stateful-requests.jsonl", env)
            if rc != 0:
                stop_session("stage_b_upload_existing_failed")
                return rc
        except Exception:
            stop_session("stage_b_skip_generate_failed")
            raise
    else:
        # Step 2: Generate 80 stateful EN+DA meetings on 31B, download to Mac, check overlap & export Rust requests locally!
        gen_cmd = f"""
set -euo pipefail
python3 -u /content/attune-rs/bench/finetune/stage_b_dataset.py generate-stateful \
  --base-url http://127.0.0.1:8000/v1 \
  --model gemma-4-31b-it \
  --count {args.count} \
  --concurrency {args.parallel} \
  --seed 1042 \
  --out /content/work/stage_b/v31-stateful-corpus.jsonl
"""
        rc = run_remote_bash(gen_cmd, env)
        if rc != 0:
            stop_session("stage_b_generate_failed")
            return rc

        subprocess.run(["colab", "download", "-s", SESSION, "/content/work/stage_b/v31-stateful-corpus.jsonl", str(local_corpus)], env=env, check=True, timeout=120)

        # Local gate-fixture overlap check + exact Rust stateful export on Mac
        try:
            subprocess.run([sys.executable, str(HERE / "check_overlap.py"), str(local_corpus)], check=True)
            meetings_list = [json.loads(l) for l in local_corpus.read_text(encoding="utf-8").splitlines() if l.strip()]
            corpus_json = args.out_dir / "v31-stateful-corpus.json"
            corpus_json.write_text(json.dumps(meetings_list, ensure_ascii=False), encoding="utf-8")
            subprocess.run([str(args.export_bin), str(corpus_json), f"--out={local_reqs}"], check=True)
            corpus_json.unlink(missing_ok=True)
            subprocess.run(["colab", "upload", "-s", SESSION, str(local_reqs), "/content/work/stage_b/v31-stateful-requests.jsonl"], env=env, check=True, timeout=300)
        except Exception:
            stop_session("stage_b_local_export_or_overlap_failed")
            raise

    # Seed any partial local cache on VM for seamless resume
    if has_v2_queue:
        with tempfile.TemporaryDirectory() as td:
            q_gz = Path(td) / "v2_relabel_31b_queue.jsonl.gz"
            with args.v2_relabel_queue.open("rb") as fi, gzip.open(q_gz, "wb", compresslevel=6) as fo:
                shutil.copyfileobj(fi, fo)
            subprocess.run(["colab", "upload", "-s", SESSION, str(q_gz), "/content/work/stage_b/v2_relabel_31b_queue.jsonl.gz"], env=env, check=True, timeout=180)
        run_remote_bash("set -euo pipefail; gunzip -f /content/work/stage_b/v2_relabel_31b_queue.jsonl.gz", env)

    if labels_dir.exists() and any(labels_dir.glob("*.jsonl")):
        with tempfile.TemporaryDirectory() as td:
            seed_tar = Path(td) / "seed_labels.tar.gz"
            subprocess.run(["tar", "-czf", str(seed_tar), "-C", str(labels_dir), "."], check=True)
            subprocess.run(["colab", "upload", "-s", SESSION, str(seed_tar), "/content/seed_labels.tar.gz"], env=env, check=True, timeout=180)
        run_remote_bash("set -euo pipefail; mkdir -p /content/work/stage_b/labels; tar -xzf /content/seed_labels.tar.gz -C /content/work/stage_b/labels", env)
    if v2_out.exists() and any(v2_out.glob("*.jsonl")):
        with tempfile.TemporaryDirectory() as td:
            seed_tar = Path(td) / "seed_v2.tar.gz"
            subprocess.run(["tar", "-czf", str(seed_tar), "-C", str(v2_out), "."], check=True)
            subprocess.run(["colab", "upload", "-s", SESSION, str(seed_tar), "/content/seed_v2.tar.gz"], env=env, check=True, timeout=180)
        run_remote_bash("set -euo pipefail; mkdir -p /content/work/stage_b/v2_verified; tar -xzf /content/seed_v2.tar.gz -C /content/work/stage_b/v2_verified", env)

    # Step 3: Run label-stateful (+ v2 verify-31b) DETACHED via nohup so the Jupyter kernel stays
    # free for short 2-second polls & real 5-minute off-VM syncs (100% immune to WebSocket drops!).
    v2_block = ""
    if has_v2_queue:
        v2_block = f"""
mkdir -p /content/work/stage_b/v2_verified
python3 -u /content/attune-rs/bench/finetune/rerender_v2_rows.py verify-31b \\
  --queue /content/work/stage_b/v2_relabel_31b_queue.jsonl \\
  --out-dir /content/work/stage_b/v2_verified \\
  --base-url http://127.0.0.1:8000/v1 \\
  --model gemma-4-31b-it \\
  --teacher-name "google/gemma-4-31B-it@Q8_0" \\
  --concurrency {args.parallel}
tar -czf /content/work/stage_b_v2_verified.tar.gz -C /content/work/stage_b/v2_verified .
"""

    launch_cmd = f"""
set -euo pipefail
mkdir -p /content/work/stage_b/labels /content/work/stage_b/v2_verified
rm -f /content/work/stage_b_detached.rc /content/work/stage_b_detached.log
cat <<'EOF_JOB' > /content/work/run_stage_b_detached.sh
#!/usr/bin/env bash
set -euo pipefail
python3 -u /content/attune-rs/bench/finetune/stage_b_dataset.py label-stateful \\
  --corpus /content/work/stage_b/v31-stateful-corpus.jsonl \\
  --pre-exported /content/work/stage_b/v31-stateful-requests.jsonl \\
  --skip-tasks "{args.skip_tasks}" \\
  --skip-qkeys "{args.skip_qkeys}" \\
  --base-url http://127.0.0.1:8000/v1 \\
  --model gemma-4-31b-it \\
  --teacher-name "google/gemma-4-31B-it@Q8_0" \\
  --concurrency {args.parallel} \\
  --out-dir /content/work/stage_b/labels
tar -czf /content/work/stage_b_labels_final.tar.gz -C /content/work/stage_b/labels .
{v2_block}
(
  cd /content/work
  sha256sum stage_b_labels_final.tar.gz
  [ -f stage_b_v2_verified.tar.gz ] && sha256sum stage_b_v2_verified.tar.gz || true
) > /content/work/stage_b_sha256.txt
EOF_JOB
chmod +x /content/work/run_stage_b_detached.sh
nohup bash -c 'bash /content/work/run_stage_b_detached.sh; echo $? > /content/work/stage_b_detached.rc' >/content/work/stage_b_detached.log 2>&1 < /dev/null &
echo $! > /content/work/stage_b_detached.pid
sleep 2
echo "DETACHED_PID=$(cat /content/work/stage_b_detached.pid)"
"""
    rc = run_remote_bash(launch_cmd, env)
    if rc != 0:
        stop_session("stage_b_launch_detached_failed")
        return rc

    return _monitor_and_finish(args, env, labels_dir, v2_out, has_v2_queue, run_id=run_id)


if __name__ == "__main__":
    raise SystemExit(main())
