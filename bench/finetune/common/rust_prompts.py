#!/usr/bin/env python3
"""Loads Attune's single-source prompts and manifest exported by Rust.

Always runs `cargo build --locked -p attune-agents --example export-prompts`
once per process (fast no-op when unchanged) so a prompt edit never silently
reuses a stale binary, unless `ATTUNE_EXPORT_PROMPTS_BIN` is explicitly set.

Every exported record's `prompt_sha256` is verified against the checked-in
`crates/attune-agents/prompt_manifest.json`, so stale overrides or stale
manifests fail immediately.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
MANIFEST_PATH = ROOT / "crates" / "attune-agents" / "prompt_manifest.json"
UPDATE_MANIFEST_CMD = (
    "cargo run --locked -p attune-agents --example export-prompts -- --write-manifest"
)

_CACHED_BIN: Path | None = None
_CACHED_MANIFEST: dict[str, Any] | None = None


def load_manifest() -> dict[str, Any]:
    """Reads the checked-in `crates/attune-agents/prompt_manifest.json`."""
    global _CACHED_MANIFEST
    if _CACHED_MANIFEST is None:
        _CACHED_MANIFEST = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    return _CACHED_MANIFEST


def _resolve_bin() -> Path:
    global _CACHED_BIN
    if _CACHED_BIN is not None and _CACHED_BIN.is_file():
        return _CACHED_BIN

    override = os.environ.get("ATTUNE_EXPORT_PROMPTS_BIN")
    if override:
        p = Path(override)
        if not p.is_file():
            raise FileNotFoundError(f"ATTUNE_EXPORT_PROMPTS_BIN does not exist: {p}")
        _CACHED_BIN = p
        return p

    exe = ".exe" if os.name == "nt" else ""
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "-p",
            "attune-agents",
            "--example",
            "export-prompts",
        ],
        cwd=ROOT,
        check=True,
    )
    candidate = ROOT / "target" / "debug" / "examples" / f"export-prompts{exe}"
    if not candidate.is_file():
        raise RuntimeError(f"export-prompts binary not found after build: {candidate}")
    _CACHED_BIN = candidate
    return candidate


def _verify_record_hashes(records: list[dict[str, Any]]) -> None:
    manifest_tasks = load_manifest().get("tasks", {})
    for rec in records:
        task = str(rec.get("task") or "")
        got = str(rec.get("prompt_sha256") or "")
        spec = manifest_tasks.get(task)
        if not isinstance(spec, dict):
            raise RuntimeError(
                f"Exported task {task!r} is missing from {MANIFEST_PATH}. "
                f"Run: {UPDATE_MANIFEST_CMD}"
            )
        want = str(spec.get("prompt_sha256") or "")
        if got != want:
            raise RuntimeError(
                f"Prompt hash mismatch for task {task!r}: exporter produced {got}, "
                f"but {MANIFEST_PATH.name} has {want}. "
                f"Either the binary is stale or the manifest needs updating ({UPDATE_MANIFEST_CMD})."
            )


def export_for_meetings(
    meetings: list[dict[str, Any]],
    *,
    tasks: list[str] | None = None,
    model: str | None = None,
) -> list[dict[str, Any]]:
    """Runs `export-prompts --stdin` for `meetings` and returns verified records."""
    if not meetings:
        return []
    cmd = [str(_resolve_bin()), "--stdin"]
    if tasks:
        cmd.append(f"--tasks={','.join(tasks)}")
    if model:
        cmd.append(f"--model={model}")
    payload = "\n".join(json.dumps(m, ensure_ascii=False) for m in meetings) + "\n"
    proc = subprocess.run(
        cmd,
        input=payload,
        text=True,
        capture_output=True,
        cwd=ROOT,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"export-prompts failed (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    records = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
    _verify_record_hashes(records)
    return records


def export_one(
    meeting: dict[str, Any],
    task: str,
    *,
    model: str | None = None,
) -> dict[str, Any]:
    """Exports a single verified task record for `meeting`."""
    records = export_for_meetings([meeting], tasks=[task], model=model)
    if not records:
        raise RuntimeError(
            f"export-prompts produced no record for meeting={meeting.get('id')!r} task={task!r}"
        )
    return records[0]
