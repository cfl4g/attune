#!/usr/bin/env python3
"""Run Phase C on a fresh 80 GB A100: E4B first (download+verify), then Lightning (download+verify).

Safeguards & reproducibility:
1. Pre-training 1 GiB random file resumable streaming download probe (/files/ with Range resume,
   fresh proxy tokens, SHA-256 verified, fails fast before training if broken or < 3 MiB/s).
2. Train Attune Gemma 4 E4B v3 FIRST (exact filtered cache, seed=42, truncated=0/skipped=0 gate),
   export imatrix GGUFs, DOWNLOAD + SHA-256 VERIFY all E4B artifacts into `<archive>/e4b-rerun1/`,
   and only then verify the adapter loads on `google/gemma-4-E4B-it` BEFORE starting Lightning.
3. Train Attune Lightning 4B v3 SECOND (exact filtered cache, seed=42, truncated=0/skipped=0 gate),
   export imatrix GGUFs, DOWNLOAD + SHA-256 VERIFY all Lightning rerun artifacts into
   `<archive>/lightning-rerun1/`, and only then verify the adapter loads on `h2oai/h2o-lightning-4b`.
4. Sanitize all logs of any tokens or colab proxy URLs, generate <archive>/manifest.json with
   SHA-256 of every file + full provenance (revisions, llama.cpp commit, package versions, GPU,
   seed, commands, script git commit), verify archive against manifest, and ONLY THEN release GPU.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

SESSION = "attune-v3-label"
LLAMA_COMMIT = "3ab385146cad1a374dadc40e042dcc50edceb046"
WATCHDOG_PID_FILE = "/content/vm_watchdog.pid"
WATCHDOG_RUN_ID_FILE = "/content/vm_watchdog.run_id"
WATCHDOG_VERIFIED_FLAG = "/content/vm_local_verified.flag"
LEGACY_WATCHDOG_PID_FILES: tuple[str, ...] = (
    "/content/vm_watchdog_archive.pid",
    "/content/vm_watchdog_stage_a.pid",
    "/content/vm_watchdog_stage_b.pid",
    "/content/vm_watchdog_v2_repro.pid",
    "/content/vm_watchdog_v31b.pid",
    "/content/vm_watchdog_v32.pid",
)
LEGACY_WATCHDOG_FLAGS: tuple[str, ...] = (
    "/content/phase_c_local_verified.flag",
    "/content/v31a_local_verified.flag",
    "/content/stage_b_local_verified.flag",
    "/content/v2_repro_local_verified.flag",
    "/content/v31b_local_verified.flag",
    "/content/v32_local_verified.flag",
)
TOKEN_URL_SCRUB_RE = re.compile(
    r"(https://[0-9]+-gpu-[^\s'\"<>]+|eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}|hf_[A-Za-z0-9]{20,}|ya29\.[A-Za-z0-9._-]{20,})"
)


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def env_with_path() -> dict[str, str]:
    env = os.environ.copy()
    env["PATH"] = f"{Path.home() / '.local' / 'bin'}:{env.get('PATH', '')}"
    return env


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(4 * 1024 * 1024):
            h.update(chunk)
    return h.hexdigest()


def sanitize_log_file(path: Path) -> int:
    if not path.exists():
        return 0
    txt = path.read_text(encoding="utf-8", errors="replace")
    cleaned, n = TOKEN_URL_SCRUB_RE.subn("[REDACTED]", txt)
    if n:
        path.write_text(cleaned, encoding="utf-8")
    return n


def make_watchdog_run_id(label: str) -> str:
    """Return a unique run identifier binding a watchdog to its own verified flag."""
    slug = re.sub(r"[^a-z0-9]+", "-", label.lower()).strip("-") or "run"
    return f"{slug}-{uuid.uuid4().hex[:12]}"


def _validate_watchdog_run_id(run_id: str) -> str:
    cleaned = run_id.strip() if isinstance(run_id, str) else ""
    if not cleaned or any(ch in cleaned for ch in ("\r", "\n")):
        raise ValueError(f"Invalid watchdog run_id (must be non-empty single line): {run_id!r}")
    return cleaned


def build_verified_watchdog_shell(
    cap_s: int | float,
    log_file: str,
    label: str,
    run_id: str | None = None,
    session: str = SESSION,
    warn_interval_s: int | float = 300,
    mirror_log: str | None = None,
    pid_file: str = WATCHDOG_PID_FILE,
    run_id_file: str = WATCHDOG_RUN_ID_FILE,
    verified_flag: str = WATCHDOG_VERIFIED_FLAG,
    legacy_pid_files: tuple[str, ...] = LEGACY_WATCHDOG_PID_FILES,
    legacy_flags: tuple[str, ...] = LEGACY_WATCHDOG_FLAGS,
) -> str:
    """Return a bash snippet starting a session-wide VM watchdog gated by a run-ID flag.

    Before any new work starts:
      1. Clears EVERY earlier verified flag (both the session-wide flag and all
         legacy per-runner flags) before tearing down earlier watchdogs.
      2. Stops EVERY earlier watchdog (both the session-wide PID file and all
         legacy per-runner PID files, validating positive integer PIDs) and removes
         those PID files.
      3. Records `run_id` in `run_id_file` and launches the new watchdog.

    At cap expiry, the watchdog releases the VM ONLY if `verified_flag` exists AND
    contains the exact line `run_id=<run_id>` matching THIS run. Otherwise it keeps
    the session alive and emits repeated warnings with the session name, elapsed
    time, and manual release command.
    """
    effective_run_id = _validate_watchdog_run_id(run_id) if run_id is not None else make_watchdog_run_id(label)
    q_flag = shlex.quote(verified_flag)
    q_pid = shlex.quote(pid_file)
    q_run_id_file = shlex.quote(run_id_file)
    q_run_id = shlex.quote(effective_run_id)
    q_log = shlex.quote(log_file)
    q_label = shlex.quote(label)
    q_session = shlex.quote(session)
    all_pids = " ".join(shlex.quote(p) for p in dict.fromkeys((pid_file, *legacy_pid_files)))
    all_flags = " ".join(shlex.quote(f) for f in dict.fromkeys((verified_flag, *legacy_flags)))
    mirror_line = f'  echo "$msg" >> {shlex.quote(mirror_log)} 2>/dev/null || true\n' if mirror_log else ""
    return (
        f"rm -f {all_flags} {q_run_id_file}\n"
        f"for _wd_pf in {all_pids}; do\n"
        f'  if [ -f "$_wd_pf" ]; then\n'
        f'    _wd_old_pid=$(cat "$_wd_pf" 2>/dev/null || true)\n'
        f'    case "$_wd_old_pid" in\n'
        f"      ''|*[!0-9]*|0) ;;\n"
        f"      *)\n"
        f'        kill -TERM "$_wd_old_pid" 2>/dev/null || true\n'
        f'        kill -KILL "$_wd_old_pid" 2>/dev/null || true\n'
        f"        ;;\n"
        f"    esac\n"
        f'    rm -f "$_wd_pf"\n'
        f"  fi\n"
        f"done\n"
        f"printf '%s\\n' {q_run_id} > {q_run_id_file}\n"
        f"self_unassign() {{\n"
        f'  if [ -n "${{TBE_RUNTIME_ADDR:-}}" ]; then\n'
        f'    curl -fsS -X POST "http://${{TBE_RUNTIME_ADDR}}/unassign" || true\n'
        f"  else\n"
        f"    python3 -c 'from google.colab import runtime; runtime.unassign()' 2>/dev/null || true\n"
        f"  fi\n"
        f"}}\n"
        f"(\n"
        f"  wd_label={q_label}\n"
        f"  wd_session={q_session}\n"
        f"  wd_run_id={q_run_id}\n"
        f"  wd_flag={q_flag}\n"
        f"  start_ts=$(date +%s)\n"
        f"  sleep {cap_s}\n"
        f"  while true; do\n"
        f"    elapsed=$(( $(date +%s) - start_ts ))\n"
        f'    if [ -f "$wd_flag" ] && grep -qxF "run_id=${{wd_run_id}}" "$wd_flag" 2>/dev/null; then\n'
        f'      msg="[vm-watchdog] ${{wd_label}} (run_id=${{wd_run_id}}) cap reached (${{elapsed}}s elapsed); local artifacts are hash-verified — releasing session ${{wd_session}}."\n'
        f'      echo "$msg"\n'
        f"{mirror_line}"
        f"      self_unassign\n"
        f"      exit 0\n"
        f"    fi\n"
        f'    msg="[vm-watchdog] WARNING: ${{wd_label}} (run_id=${{wd_run_id}}) cap reached (${{elapsed}}s elapsed) for session ${{wd_session}}, but local artifacts are NOT hash-verified yet. Keeping session alive; release manually when safe with: colab stop -s ${{wd_session}}"\n'
        f'    echo "$msg"\n'
        f"{mirror_line}"
        f"    sleep {warn_interval_s}\n"
        f"  done\n"
        f") >>{q_log} 2>&1 &\n"
        f"echo $! > {q_pid}\n"
    )


def read_vm_watchdog_run_id(
    env: dict[str, str],
    run_id_file: str = WATCHDOG_RUN_ID_FILE,
    session: str = SESSION,
) -> str | None:
    """Read the active VM watchdog's run_id (used by --monitor-only sessions)."""
    try:
        with tempfile.TemporaryDirectory() as td:
            local_p = Path(td) / "vm_watchdog.run_id"
            res = subprocess.run(
                ["colab", "download", "-s", session, run_id_file, str(local_p)],
                env=env,
                capture_output=True,
                text=True,
                timeout=45,
                check=False,
            )
            if res.returncode == 0 and local_p.exists():
                val = local_p.read_text(encoding="utf-8", errors="replace").strip()
                if val and "\n" not in val and "\r" not in val:
                    return val
    except (subprocess.TimeoutExpired, OSError):
        pass
    return None


def mark_local_artifacts_verified(
    run_id: str,
    env: dict[str, str],
    verified_flag: str = WATCHDOG_VERIFIED_FLAG,
    session: str = SESSION,
) -> bool:
    """Write the run-scoped VM verified marker ONLY after local SHA-256 verification succeeds."""
    clean_run_id = _validate_watchdog_run_id(run_id)
    payload = f"run_id={clean_run_id}\nverified_at_utc={utc_now()}\n"
    try:
        with tempfile.TemporaryDirectory() as td:
            local_flag = Path(td) / "verified.flag"
            local_flag.write_text(payload, encoding="utf-8")
            res = subprocess.run(
                ["colab", "upload", "-s", session, str(local_flag), verified_flag],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
            if res.returncode == 0:
                return True
    except (subprocess.TimeoutExpired, OSError) as exc:
        print(f"[{utc_now()}] [verify] WARN: colab upload of {verified_flag} failed ({exc}); falling back to colab exec.", flush=True)
    try:
        fallback = subprocess.run(
            ["colab", "exec", "-s", session, "--timeout", "0"],
            input=f"import pathlib; pathlib.Path({verified_flag!r}).write_text({payload!r}, encoding='utf-8')\n",
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        return fallback.returncode == 0
    except (subprocess.TimeoutExpired, OSError) as exc:
        print(f"[{utc_now()}] [verify] WARN: failed to mark {verified_flag} on VM ({exc}); proceeding with local manifest/stop.", flush=True)
        return False


def run_adapter_load_post_check(
    label: str,
    base_model: str,
    adapter_dir: str,
    env: dict[str, str],
    trust_remote_code: bool = True,
) -> tuple[bool, list[str]]:
    """Run VM adapter-load verification after local artifacts are verified and return `(ok, errors)`."""
    check_py = (
        "import torch\n"
        "from peft import PeftModel\n"
        "from transformers import AutoModelForCausalLM, AutoTokenizer\n"
        f"base = AutoModelForCausalLM.from_pretrained({base_model!r}, torch_dtype=torch.bfloat16, device_map='auto', trust_remote_code={trust_remote_code!r})\n"
        f"tok = AutoTokenizer.from_pretrained({adapter_dir!r}, trust_remote_code={trust_remote_code!r})\n"
        f"peft_m = PeftModel.from_pretrained(base, {adapter_dir!r})\n"
        "assert peft_m is not None and len(tok) > 0\n"
        f"print('ADAPTER_LOAD_OK:', {adapter_dir!r}, 'on', {base_model!r}, flush=True)\n"
        "del peft_m, base\n"
        "torch.cuda.empty_cache()\n"
    )
    try:
        res = subprocess.run(
            ["colab", "exec", "-s", SESSION, "--timeout", "0"],
            input=check_py,
            env=env,
            capture_output=True,
            text=True,
            timeout=600,
            check=False,
        )
    except Exception as exc:
        msg = f"{label} adapter load check raised: {exc}"
        print(f"[{utc_now()}] [verify] ERROR: {msg}; local artifacts are already verified.", flush=True)
        return False, [msg]
    if res.returncode == 0 and "ADAPTER_LOAD_OK:" in (res.stdout or ""):
        return True, []
    msg = f"{label} adapter load check failed (rc={res.returncode})"
    print(f"[{utc_now()}] [verify] ERROR: {msg}; local artifacts are already verified.", flush=True)
    return False, [msg]


def stop_session(reason: str) -> None:
    print(f"[{utc_now()}] [phase-c] Stopping Colab session {SESSION} ({reason})...", flush=True)
    subprocess.run(["colab", "stop", "-s", SESSION], env=env_with_path(), timeout=90, check=False)


def get_fresh_proxy() -> tuple[str, str]:
    from colab_cli.common import state
    state.use_public_api = False
    _, assignments = state.sync_sessions()
    s = state.get_session(SESSION)
    live = next((a for a in assignments if a.endpoint == s.endpoint), None)
    base_url = (live.runtime_proxy_info.url if live else s.url).rstrip("/")
    token = live.runtime_proxy_info.token if live else s.token
    return base_url, token


def stream_download_resumable(remote_path: str, local_path: Path, max_attempts: int = 10) -> tuple[bool, float]:
    import requests

    local_path.parent.mkdir(parents=True, exist_ok=True)
    part = local_path.with_suffix(local_path.suffix + ".part")
    rel = remote_path.lstrip("/")
    rel_candidates = [rel.removeprefix("content/"), rel]
    chosen_rel: str | None = None
    total_size: int | None = None
    t0 = time.time()
    bytes_transferred = 0

    for attempt in range(1, max_attempts + 1):
        try:
            base_url, token = get_fresh_proxy()
            headers = {
                "X-Colab-Client-Agent": "colab-cli",
                "X-Colab-Runtime-Proxy-Token": token,
            }
            existing = part.stat().st_size if part.exists() else 0
            if existing > 0:
                headers["Range"] = f"bytes={existing}-"

            urls = [f"{base_url}/files/{chosen_rel}"] if chosen_rel else [f"{base_url}/files/{c}" for c in rel_candidates]
            resp_ok = False
            for url in urls:
                with requests.get(url, headers=headers, stream=True, timeout=(30, 120)) as r:
                    if r.status_code == 404:
                        continue
                    if r.status_code == 416 and total_size and existing >= total_size:
                        resp_ok = True
                        break
                    if r.status_code not in (200, 206):
                        print(f"[{utc_now()}] [stream] {local_path.name} attempt={attempt} HTTP {r.status_code}", flush=True)
                        continue
                    chosen_rel = url.split("/files/", 1)[1]
                    if r.status_code == 206:
                        cr = r.headers.get("Content-Range", "")
                        m = re.search(r"/(\d+)$", cr)
                        if m:
                            total_size = int(m.group(1))
                        mode = "ab"
                    else:
                        existing = 0
                        cl = r.headers.get("Content-Length")
                        if cl and cl.isdigit():
                            total_size = int(cl)
                        mode = "wb"
                    with part.open(mode) as f:
                        for chunk in r.iter_content(chunk_size=4 * 1024 * 1024):
                            if chunk:
                                f.write(chunk)
                                existing += len(chunk)
                                bytes_transferred += len(chunk)
                    resp_ok = True
                    break

            if resp_ok and total_size is not None and existing == total_size:
                part.replace(local_path)
                elapsed = max(0.01, time.time() - t0)
                mb_s = (bytes_transferred / (1024 * 1024)) / elapsed
                print(
                    f"[{utc_now()}] [stream] OK {local_path.name} ({total_size/(1024*1024):.1f} MiB in {elapsed:.1f}s = {mb_s:.2f} MiB/s)",
                    flush=True,
                )
                return True, mb_s
            if resp_ok and total_size is None and part.exists() and part.stat().st_size > 0:
                part.replace(local_path)
                elapsed = max(0.01, time.time() - t0)
                mb_s = (bytes_transferred / (1024 * 1024)) / elapsed
                return True, mb_s
            print(
                f"[{utc_now()}] [stream] {local_path.name} attempt={attempt} partial={existing}/{total_size}; resuming...",
                flush=True,
            )
        except Exception as exc:
            print(f"[{utc_now()}] [stream] {local_path.name} attempt={attempt} error: {exc}; resuming...", flush=True)
        time.sleep(3)

    return False, 0.0


def check_min_free_gib(path: Path, min_gib: float, label: str) -> None:
    free_gib = shutil.disk_usage(path).free / (1024 ** 3)
    print(f"[{utc_now()}] [disk] {label}: {free_gib:.2f} GiB free (min required: {min_gib:.1f} GiB)", flush=True)
    if free_gib < min_gib:
        raise RuntimeError(f"Insufficient free disk space for {label}: {free_gib:.2f} GiB < {min_gib:.1f} GiB (holding GPU!)")


def download_and_verify(remote: str, local: Path, expected_sha: str, env: dict[str, str]) -> bool:
    if local.exists() and sha256_file(local) == expected_sha:
        print(f"[{utc_now()}] [verify] ALREADY OK {local.name} sha256={expected_sha[:16]}...", flush=True)
        return True
    local.with_suffix(local.suffix + ".part").unlink(missing_ok=True)

    # Keep Colab's kernel-idle watchdog alive while streaming multi-GB files.
    stop_hb = threading.Event()

    def _keepalive() -> None:
        while not stop_hb.wait(180):
            subprocess.run(
                ["colab", "exec", "-s", SESSION],
                input="1\n",
                env=env,
                text=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=45,
                check=False,
            )

    hb_thread = threading.Thread(target=_keepalive, daemon=True)
    hb_thread.start()
    try:
        for outer in range(1, 3):
            ok, _ = stream_download_resumable(remote, local, max_attempts=10)
            if ok and local.exists() and local.stat().st_size > 0:
                got = sha256_file(local)
                if got == expected_sha:
                    print(f"[{utc_now()}] [verify] OK {local.name} ({local.stat().st_size/(1024*1024):.1f} MiB) sha256={got[:16]}...", flush=True)
                    return True
                print(f"[{utc_now()}] [verify] MISMATCH {local.name} outer={outer} got={got[:16]} want={expected_sha[:16]}", flush=True)
                local.unlink(missing_ok=True)
            else:
                p = subprocess.run(["colab", "download", "-s", SESSION, remote, str(local)], env=env, timeout=1800, check=False)
                if p.returncode == 0 and local.exists() and sha256_file(local) == expected_sha:
                    print(f"[{utc_now()}] [verify] OK (fallback) {local.name} sha256={expected_sha[:16]}...", flush=True)
                    return True
        return False
    finally:
        stop_hb.set()


def run_remote_bash(bash_cmd: str, env: dict[str, str], check_dataset_gate: bool = False) -> int:
    remote_py = f'''
import re, subprocess, sys
cmd = {bash_cmd!r}
ds_re = re.compile(r"\\[(DecisionDataset|ChatSftDataset|ProseDataset)\\].*?truncated=(\\d+)\\s+skipped=(\\d+)")
p = subprocess.Popen(["bash", "-lc", cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)
gate_failed = False
for line in p.stdout:
    sys.stdout.write(line)
    sys.stdout.flush()
    if {check_dataset_gate!r}:
        m = ds_re.search(line)
        if m and (int(m.group(2)) != 0 or int(m.group(3)) != 0):
            sys.stdout.write(f"GATE_ABORT: {{m.group(1)}} truncated={{m.group(2)}} skipped={{m.group(3)}}\\n")
            sys.stdout.flush()
            gate_failed = True
            subprocess.run(["pkill", "-9", "-f", "train_.*lora\\.py"], check=False)
            p.terminate()
            break
rc = p.wait()
if gate_failed:
    raise SystemExit(4)
if rc != 0:
    raise SystemExit(rc)
'''
    proc = subprocess.Popen(
        ["colab", "exec", "-s", SESSION, "--timeout", "0"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        env=env,
        bufsize=1,
    )
    assert proc.stdin is not None and proc.stdout is not None
    proc.stdin.write(remote_py)
    proc.stdin.close()
    for line in proc.stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
    return proc.wait()


def run_1gb_probe(repo_root: Path, env: dict[str, str]) -> float:
    print(f"[{utc_now()}] [probe] Running pre-training 1 GiB resumable download probe...", flush=True)
    probe_py = r'''
import hashlib, subprocess
from pathlib import Path
p = Path("/content/dl_probe_1g.bin")
subprocess.run(["dd", "if=/dev/urandom", f"of={p}", "bs=4M", "count=256", "status=none"], check=True)
h = hashlib.sha256()
with p.open("rb") as f:
    while chunk := f.read(4 * 1024 * 1024):
        h.update(chunk)
print("PROBE_SHA256=" + h.hexdigest(), flush=True)
'''
    p = subprocess.run(
        ["colab", "exec", "-s", SESSION, "--timeout", "0"],
        input=probe_py,
        env=env,
        text=True,
        capture_output=True,
        timeout=180,
    )
    if p.returncode != 0:
        raise RuntimeError(f"Probe create failed: {p.stdout}\n{p.stderr}")
    m = re.search(r"PROBE_SHA256=([0-9a-f]{64})", p.stdout)
    if not m:
        raise RuntimeError(f"Missing PROBE_SHA256: {p.stdout}")
    vm_sha = m.group(1)

    local_probe = repo_root / "target" / "dl_probe_1g.bin"
    local_probe.unlink(missing_ok=True)
    local_probe.with_suffix(".bin.part").unlink(missing_ok=True)

    ok, mb_s = stream_download_resumable("/content/dl_probe_1g.bin", local_probe, max_attempts=6)
    subprocess.run(
        ["colab", "exec", "-s", SESSION],
        input="import os; os.path.exists('/content/dl_probe_1g.bin') and os.remove('/content/dl_probe_1g.bin')\n",
        env=env,
        text=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=60,
        check=False,
    )
    if not ok or not local_probe.exists():
        raise RuntimeError("1 GiB raw streaming probe failed")
    got_sha = sha256_file(local_probe)
    local_probe.unlink(missing_ok=True)
    if got_sha != vm_sha:
        raise RuntimeError(f"Probe SHA mismatch: got={got_sha} want={vm_sha}")
    print(f"[{utc_now()}] [probe] PASSED 1 GiB download probe: sha256={got_sha[:16]}... speed={mb_s:.2f} MiB/s", flush=True)
    return mb_s


def verify_adapter_load_on_vm(
    base_model: str,
    adapter_dir: str,
    env: dict[str, str],
    trust_remote_code: bool = True,
) -> bool:
    """Verify on the VM that a saved LoRA adapter loads cleanly on its base model."""
    return run_adapter_load_post_check(
        "VM", base_model, adapter_dir, env, trust_remote_code=trust_remote_code
    )[0]


def parse_sha_file(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for ln in path.read_text(encoding="utf-8").splitlines():
        parts = ln.strip().split()
        if len(parts) == 2:
            out[parts[1]] = parts[0]
    return out


def build_and_verify_manifest(archive_dir: Path, metadata: dict) -> dict:
    files_map: dict[str, dict] = {}
    for p in sorted(archive_dir.rglob("*")):
        if not p.is_file():
            continue
        if p.name == "manifest.json" or p.suffix in (".md", ".tsv", ".part"):
            continue
        rel = str(p.relative_to(archive_dir))
        files_map[rel] = {
            "size_bytes": p.stat().st_size,
            "sha256": sha256_file(p),
        }
    manifest = {
        "generated_at_utc": utc_now(),
        **metadata,
        "files": files_map,
    }
    mpath = archive_dir / "manifest.json"
    mpath.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

    # Verify every single manifest entry exists and matches size + sha256
    loaded = json.loads(mpath.read_text(encoding="utf-8"))
    for rel, entry in loaded["files"].items():
        fp = archive_dir / rel
        assert fp.exists(), f"Missing manifest file: {rel}"
        assert fp.stat().st_size == entry["size_bytes"], f"Size mismatch: {rel}"
        assert sha256_file(fp) == entry["sha256"], f"SHA mismatch: {rel}"
    print(f"[{utc_now()}] [manifest] Verified all {len(loaded['files'])} files in {archive_dir} against manifest.json!", flush=True)
    return loaded


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo-root", type=Path, required=True)
    ap.add_argument("--archive-dir", type=Path, required=True)
    ap.add_argument("--filtered-tar", type=Path, required=True)
    ap.add_argument("--finetune-zip", type=Path, required=True)
    ap.add_argument("--e4b-quants", default="Q4_0,Q4_K_M", help="Comma-separated E4B quants to export & download")
    ap.add_argument("--lightning-quants", default="Q4_K_M,Q5_K_M", help="Comma-separated Lightning quants to export & download")
    ap.add_argument("--skip-lightning", action="store_true", help="Only run E4B rerun")
    args = ap.parse_args()

    env = env_with_path()
    e4b_quants = [q.strip() for q in args.e4b_quants.split(",") if q.strip()]
    lgt_quants = [q.strip() for q in args.lightning_quants.split(",") if q.strip()]
    script_git_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.repo_root, text=True).strip()

    # Step 0: Prove 1 GiB resumable download path BEFORE spending training time
    mb_s = run_1gb_probe(args.repo_root, env)
    if mb_s < 3.0:
        print(f"[{utc_now()}] [probe] FATAL: speed {mb_s:.2f} MiB/s < 3.0 MiB/s; holding VM for diagnosis.", flush=True)
        return 6

    # Size overall backstop cap from measured download speed + training (~4h train + 4x download time, min 8h, max 12h)
    est_dl_s = (16384.0 / max(1.0, mb_s))
    overall_cap_s = int(min(43200, max(28800, 14400 + est_dl_s * 4)))
    print(f"[{utc_now()}] [phase-c] Probe={mb_s:.2f} MiB/s -> overall VM backstop cap={overall_cap_s/3600:.1f}h", flush=True)

    # Step 1: Upload zip + filtered cache + setup VM + build llama-quantize & llama-imatrix
    subprocess.run(["colab", "upload", "-s", SESSION, str(args.finetune_zip), "/content/finetune.zip"], env=env, check=True, timeout=180)
    subprocess.run(["colab", "upload", "-s", SESSION, str(args.filtered_tar), "/content/v3-cache-filtered.tar.gz"], env=env, check=True, timeout=180)

    run_id = make_watchdog_run_id("phase-c-archive")
    watchdog_snippet = build_verified_watchdog_shell(
        cap_s=overall_cap_s,
        log_file="/content/vm_watchdog_archive.log",
        label="Phase C archive",
        run_id=run_id,
    )
    setup_cmd = f"""
set -euo pipefail
{watchdog_snippet}

export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work
rm -rf "$ATTUNE_DIR" "$WORK_DIR/cache"
mkdir -p "$ATTUNE_DIR" "$WORK_DIR"/{{gguf,runs,train_gemma,train_lightning,cache}}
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

python3 - <<'PY'
import json, platform, subprocess, sys
from importlib.metadata import version
from pathlib import Path
from huggingface_hub import HfApi

api = HfApi()
revs = {{}}
for repo in ("google/gemma-4-31B-it", "google/gemma-4-E4B-it", "h2oai/h2o-lightning-4b", "h2oai/h2o-lightning-4b-gguf"):
    try:
        revs[repo] = api.model_info(repo).sha
    except Exception as e:
        revs[repo] = f"error: {{e}}"
pkgs = {{}}
for pkg in ("torch", "transformers", "peft", "accelerate", "huggingface-hub", "gguf", "sentencepiece", "protobuf"):
    try:
        pkgs[pkg] = version(pkg)
    except Exception:
        pkgs[pkg] = None
gpu = subprocess.check_output("nvidia-smi --query-gpu=name,memory.total,driver_version --format=csv,noheader", shell=True, text=True).strip()
Path("/content/work/env_provenance.json").write_text(json.dumps({{
    "python": sys.version,
    "platform": platform.platform(),
    "gpu": gpu,
    "llama_cpp_commit": "{LLAMA_COMMIT}",
    "hf_revisions": revs,
    "packages": pkgs,
    "seed": 42,
}}, indent=2) + "\\n", encoding="utf-8")
print("Saved env_provenance.json:", gpu)
PY
"""
    rc = run_remote_bash(setup_cmd, env)
    if rc != 0:
        print(f"[{utc_now()}] [phase-c] Setup failed rc={rc}; holding VM.", flush=True)
        return rc

    # Step 2: Train Gemma 4 E4B v3 FIRST, verify adapter loads on base model, export GGUFs, download & verify!
    e4b_quants_str = " ".join(e4b_quants)
    e4b_gguf_names = [f"attune-gemma4-e4b-v3-{q}.gguf" for q in e4b_quants]
    e4b_cmd = f"""
set -euo pipefail
export ATTUNE_DIR=/content/attune-rs
export WORK_DIR=/content/work

python3 - "$WORK_DIR/cache/gemma_e4b" "$WORK_DIR/train_gemma" <<'PY'
import json, random, sys
from pathlib import Path
src, dst = Path(sys.argv[1]), Path(sys.argv[2])
all_recs = []
for p in sorted(src.glob("*.jsonl")):
    if p.name.endswith(".rejected.jsonl"): continue
    recs = [json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip()]
    for _ in range(2 if p.stem == "synthesis_speaker_names" else 1):
        all_recs.extend(recs)
meetings = sorted({{r["meeting_id"] for r in all_recs}})
rng = random.Random(42)
rng.shuffle(meetings)
val_m = set(meetings[: max(1, int(round(len(meetings) * 0.12)))])
train = [r for r in all_recs if r["meeting_id"] not in val_m]
val = [r for r in all_recs if r["meeting_id"] in val_m]
(dst / "train.jsonl").write_text("\\n".join(json.dumps(r, ensure_ascii=False) for r in train) + "\\n", encoding="utf-8")
(dst / "val.jsonl").write_text("\\n".join(json.dumps(r, ensure_ascii=False) for r in val) + "\\n", encoding="utf-8")
print(f"Gemma E4B split: train={{len(train)}}, val={{len(val)}} ({{len(meetings)}} meetings)")
PY

PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True python3 -u "$ATTUNE_DIR/bench/finetune/gemma_e4b/train_sft_lora.py" \
  --base-model google/gemma-4-E4B-it \
  --train "$WORK_DIR/train_gemma/train.jsonl" \
  --val "$WORK_DIR/train_gemma/val.jsonl" \
  --out-dir "$WORK_DIR/runs/gemma_e4b_v3" \
  --epochs 3 --batch-size 2 --grad-accum 8 --lr 1.2e-4 \
  --lora-r 16 --lora-alpha 32 --max-length 4096 \
  --merge 2>&1 | tee "$WORK_DIR/runs/gemma_e4b_v3_train.log"

python3 -u "$ATTUNE_DIR/bench/finetune/common/gguf_export.py" \
  --merged-hf "$WORK_DIR/runs/gemma_e4b_v3/merged_hf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/train_gemma/train.jsonl" \
  --outtype bf16 --quants {e4b_quants_str} \
  --name attune-gemma4-e4b-v3 \
  --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/gemma_e4b_v3_export.log"

rm -rf "$WORK_DIR/runs/gemma_e4b_v3/merged_hf" "$WORK_DIR/gguf/attune-gemma4-e4b-v3-bf16.gguf"

# Pack E4B bundle (best_lora + tokenizer + history + train/val splits + calib + imatrix + logs)
mkdir -p "$WORK_DIR/e4b_meta_bundle"
cp -r "$WORK_DIR/runs/gemma_e4b_v3" "$WORK_DIR/e4b_meta_bundle/"
cp "$WORK_DIR/runs/gemma_e4b_v3_train.log" "$WORK_DIR/runs/gemma_e4b_v3_export.log" "$WORK_DIR/e4b_meta_bundle/"
cp "$WORK_DIR/train_gemma/train.jsonl" "$WORK_DIR/train_gemma/val.jsonl" "$WORK_DIR/e4b_meta_bundle/"
cp "$WORK_DIR/gguf/attune-gemma4-e4b-v3-calib.txt" "$WORK_DIR/gguf/attune-gemma4-e4b-v3-imatrix.dat" "$WORK_DIR/e4b_meta_bundle/"
tar -czf "$WORK_DIR/e4b_rerun1_bundle.tar.gz" -C "$WORK_DIR/e4b_meta_bundle" .
(
  cd "$WORK_DIR"
  sha256sum e4b_rerun1_bundle.tar.gz env_provenance.json
  cd "$WORK_DIR/gguf"
  sha256sum {' '.join(e4b_gguf_names)}
) > "$WORK_DIR/e4b_sha256.txt"
cat "$WORK_DIR/e4b_sha256.txt"
"""
    rc = run_remote_bash(e4b_cmd, env, check_dataset_gate=True)
    if rc != 0:
        print(f"[{utc_now()}] [phase-c] E4B training/export failed rc={rc}; holding VM.", flush=True)
        return rc

    # Download & verify ALL E4B artifacts BEFORE starting Lightning!
    e4b_dir = args.archive_dir / "e4b-rerun1"
    e4b_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(["colab", "download", "-s", SESSION, "/content/work/e4b_sha256.txt", str(e4b_dir / "e4b_sha256.txt")], env=env, check=True, timeout=60)
    e4b_shas = parse_sha_file(e4b_dir / "e4b_sha256.txt")

    if not download_and_verify("/content/work/env_provenance.json", args.archive_dir / "env_provenance.json", e4b_shas["env_provenance.json"], env):
        return 5
    # Adapter + splits + imatrix + logs FIRST!
    if not download_and_verify("/content/work/e4b_rerun1_bundle.tar.gz", e4b_dir / "e4b_rerun1_bundle.tar.gz", e4b_shas["e4b_rerun1_bundle.tar.gz"], env):
        return 5
    # Extract E4B bundle directly into e4b-rerun1/ and sanitize logs
    subprocess.run(["tar", "-xzf", str(e4b_dir / "e4b_rerun1_bundle.tar.gz"), "-C", str(e4b_dir)], check=True)
    (e4b_dir / "e4b_rerun1_bundle.tar.gz").unlink(missing_ok=True)
    for lf in e4b_dir.glob("*.log"):
        sanitize_log_file(lf)
    # Download E4B GGUFs in order (Q4_0 first, then Q4_K_M) after confirming >= 25 GiB free
    check_min_free_gib(args.archive_dir, 25.0, "E4B GGUFs")
    for gname in e4b_gguf_names:
        if not download_and_verify(f"/content/work/gguf/{gname}", e4b_dir / gname, e4b_shas[gname], env):
            return 5
    post_check_errors: list[str] = []
    e4b_adapter_ok, e4b_errs = run_adapter_load_post_check(
        "E4B", "google/gemma-4-E4B-it", "/content/work/runs/gemma_e4b_v3/best_lora", env, trust_remote_code=False
    )
    post_check_errors.extend(e4b_errs)
    print(f"[{utc_now()}] [phase-c] E4B RERUN1 100% VERIFIED LOCALLY BEFORE LIGHTNING STARTS!", flush=True)

    # Step 3: Train Attune Lightning 4B v3 SECOND (unless --skip-lightning)
    lgt_adapter_ok: bool | None = None
    lgt_gguf_names = [f"attune-lightning-4b-v3-{q}.gguf" for q in lgt_quants]
    if not args.skip_lightning:
        lgt_quants_str = " ".join(lgt_quants)
        lgt_cmd = f"""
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

python3 - "$WORK_DIR/cache/lightning" "$WORK_DIR/train_lightning" <<'PY'
import json, random, sys
from pathlib import Path
src, dst = Path(sys.argv[1]), Path(sys.argv[2])
all_recs = []
for name in (
    "live_speaker_names", "live_sentiment_stance", "live_sentiment_role",
    "live_coach", "live_alerts", "live_recall",
    "live_map_topic", "live_map_loop", "live_map_closes",
    "live_map_agenda", "live_map_outcomes", "live_map_name",
):
    p = src / f"{{name}}.jsonl"
    if p.exists():
        all_recs.extend(json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip())
prose_recs = []
for name in ("live_topic_prose_title", "live_topic_prose_title_and_summary", "live_topic_prose_summary"):
    p = src / f"{{name}}.jsonl"
    if p.exists():
        prose_recs.extend(json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip())
meetings = sorted({{r["meeting_id"] for r in all_recs}})
rng = random.Random(42)
rng.shuffle(meetings)
val_m = set(meetings[: max(1, int(round(len(meetings) * 0.12)))])
train = [r for r in all_recs if r["meeting_id"] not in val_m]
val = [r for r in all_recs if r["meeting_id"] in val_m]
(dst / "train.jsonl").write_text("\\n".join(json.dumps(r, ensure_ascii=False) for r in train) + "\\n", encoding="utf-8")
(dst / "val.jsonl").write_text("\\n".join(json.dumps(r, ensure_ascii=False) for r in val) + "\\n", encoding="utf-8")
(dst / "prose_train.jsonl").write_text(
    "\\n".join(json.dumps(r, ensure_ascii=False) for r in prose_recs if r["meeting_id"] not in val_m) + "\\n",
    encoding="utf-8",
)
print(f"Lightning split: train={{len(train)}}, val={{len(val)}}, prose={{len(prose_recs)}} ({{len(meetings)}} meetings)")
PY

PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True python3 -u "$ATTUNE_DIR/bench/decisions/finetune/train_lora.py" \
  --base-model h2oai/h2o-lightning-4b \
  --train "$WORK_DIR/train_lightning/train.jsonl" \
  --val "$WORK_DIR/train_lightning/val.jsonl" \
  --prose-train "$WORK_DIR/train_lightning/prose_train.jsonl" \
  --prose-weight 0.6 \
  --out-dir "$WORK_DIR/runs/lightning_v3" \
  --epochs 3 --batch-size 4 --grad-accum 8 --lr 1e-4 \
  --lora-r 16 --lora-alpha 32 --pos-weight 2.0 --max-length 3072 \
  --merge 2>&1 | tee "$WORK_DIR/runs/lightning_v3_train.log"

python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
  --merged-hf "$WORK_DIR/runs/lightning_v3/merged_hf" \
  --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/train_lightning/train.jsonl" \
  --quants {lgt_quants_str} \
  --name attune-lightning-4b-v3 \
  --out-dir "$WORK_DIR/gguf" 2>&1 | tee "$WORK_DIR/runs/lightning_v3_export.log"

rm -rf "$WORK_DIR/runs/lightning_v3/merged_hf" "$WORK_DIR/gguf/attune-lightning-4b-v3-f16.gguf"

mkdir -p "$WORK_DIR/lgt_meta_bundle"
cp -r "$WORK_DIR/runs/lightning_v3" "$WORK_DIR/lgt_meta_bundle/"
cp "$WORK_DIR/runs/lightning_v3_train.log" "$WORK_DIR/runs/lightning_v3_export.log" "$WORK_DIR/lgt_meta_bundle/"
cp "$WORK_DIR/train_lightning/train.jsonl" "$WORK_DIR/train_lightning/val.jsonl" "$WORK_DIR/train_lightning/prose_train.jsonl" "$WORK_DIR/lgt_meta_bundle/"
cp "$WORK_DIR/gguf/calib.txt" "$WORK_DIR/gguf/imatrix.dat" "$WORK_DIR/lgt_meta_bundle/"
tar -czf "$WORK_DIR/lightning_rerun1_bundle.tar.gz" -C "$WORK_DIR/lgt_meta_bundle" .
(
  cd "$WORK_DIR"
  sha256sum lightning_rerun1_bundle.tar.gz
  cd "$WORK_DIR/gguf"
  sha256sum {' '.join(lgt_gguf_names)}
) > "$WORK_DIR/lightning_sha256.txt"
cat "$WORK_DIR/lightning_sha256.txt"
"""
        rc = run_remote_bash(lgt_cmd, env, check_dataset_gate=True)
        if rc != 0:
            print(f"[{utc_now()}] [phase-c] Lightning rerun failed rc={rc}; E4B is ALREADY verified on Mac; holding VM.", flush=True)
            return rc

        lgt_dir = args.archive_dir / "lightning-rerun1"
        lgt_dir.mkdir(parents=True, exist_ok=True)
        subprocess.run(["colab", "download", "-s", SESSION, "/content/work/lightning_sha256.txt", str(lgt_dir / "lightning_sha256.txt")], env=env, check=True, timeout=60)
        lgt_shas = parse_sha_file(lgt_dir / "lightning_sha256.txt")

        if not download_and_verify("/content/work/lightning_rerun1_bundle.tar.gz", lgt_dir / "lightning_rerun1_bundle.tar.gz", lgt_shas["lightning_rerun1_bundle.tar.gz"], env):
            return 5
        subprocess.run(["tar", "-xzf", str(lgt_dir / "lightning_rerun1_bundle.tar.gz"), "-C", str(lgt_dir)], check=True)
        (lgt_dir / "lightning_rerun1_bundle.tar.gz").unlink(missing_ok=True)
        for lf in lgt_dir.glob("*.log"):
            sanitize_log_file(lf)
        # Ensure at least 12 GiB free for Lightning GGUFs (~5.5 GiB needed)
        check_min_free_gib(args.archive_dir, 12.0, "Lightning GGUFs")
        for gname in lgt_gguf_names:
            if not download_and_verify(f"/content/work/gguf/{gname}", lgt_dir / gname, lgt_shas[gname], env):
                return 5
        lgt_adapter_ok, lgt_errs = run_adapter_load_post_check(
            "Lightning", "h2oai/h2o-lightning-4b", "/content/work/runs/lightning_v3/best_lora", env
        )
        post_check_errors.extend(lgt_errs)
        print(f"[{utc_now()}] [phase-c] LIGHTNING RERUN1 100% VERIFIED LOCALLY!", flush=True)

    mark_local_artifacts_verified(run_id, env)
    post_checks_passed = len(post_check_errors) == 0

    # Step 4: Build & verify manifest.json across entire archive BEFORE releasing GPU!
    prov = json.loads((args.archive_dir / "env_provenance.json").read_text(encoding="utf-8"))
    metadata = {
        "script_git_commit": script_git_sha,
        "download_probe_mib_per_sec": round(mb_s, 2),
        "teacher_model": "google/gemma-4-31B-it@Q8_0",
        "trainer_state_note": "Both train_lora.py and train_sft_lora.py save best_lora/ (adapter_model.safetensors, adapter_config.json, tokenizer files) and history.json; neither saves optimizer/trainer state or a separate last-epoch checkpoint.",
        "run_separation_note": (
            "lightning-run1 holds the first-run GGUFs (FAILED gate; v2 stays; adapter lost on 30m download cutoff; archived filtered data, seed=42, and commands allow a rerun); e4b-rerun1 holds the matched adapter+GGUF rerun set from this E4B-only session."
            if args.skip_lightning
            else "lightning-run1 holds the first-run GGUFs (adapter lost on 30m download cutoff); e4b-rerun1 and lightning-rerun1 hold the matched adapter+GGUF rerun sets from this session."
        ),
        "commands": {
            "e4b_train": "train_sft_lora.py --base-model google/gemma-4-E4B-it --epochs 3 --batch-size 2 --grad-accum 8 --lr 1.2e-4 --lora-r 16 --lora-alpha 32 --max-length 4096 --merge",
            "e4b_export": f"gguf_export.py --outtype bf16 --quants {' '.join(e4b_quants)} --name attune-gemma4-e4b-v3",
            "lightning_train": "train_lora.py --base-model h2oai/h2o-lightning-4b --prose-weight 0.6 --epochs 3 --batch-size 4 --grad-accum 8 --lr 1e-4 --lora-r 16 --lora-alpha 32 --pos-weight 2.0 --max-length 3072 --merge",
            "lightning_export": f"export_gguf.py --quants {' '.join(lgt_quants)} --name attune-lightning-4b-v3",
        },
        "e4b_adapter_load_verified": e4b_adapter_ok,
        "lightning_adapter_load_verified": lgt_adapter_ok,
        "post_checks_passed": post_checks_passed,
        "post_check_errors": post_check_errors,
        "provenance": prov,
    }
    build_and_verify_manifest(args.archive_dir, metadata)

    # Step 5: Release GPU once artifacts & manifest are verified!
    stop_session("phase_c_archive_verified" if post_checks_passed else "phase_c_archive_verified_post_checks_failed")
    subprocess.run(["colab", "usage"], env=env, timeout=45, check=False)
    subprocess.run(["colab", "sessions"], env=env, timeout=45, check=False)
    if post_checks_passed:
        print(f"[{utc_now()}] PHASE_C_ARCHIVE_COMPLETE_AND_RELEASED", flush=True)
        return 0
    print(
        f"[{utc_now()}] PHASE_C_ARCHIVE_POST_CHECKS_FAILED: {'; '.join(post_check_errors)} "
        "(artifacts verified and kept; GPU released)",
        flush=True,
    )
    return 9


if __name__ == "__main__":
    raise SystemExit(main())
