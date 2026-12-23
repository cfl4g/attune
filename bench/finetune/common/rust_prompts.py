#!/usr/bin/env python3
"""Loads Attune's single-source prompts and manifest exported by Rust.

Calls `crates/attune-agents/examples/export-prompts.rs` (building the debug
example binary once if needed) so Python training and eval scripts never carry
hand-copied prompt strings or JSON schemas.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
MANIFEST_PATH = ROOT / "crates" / "attune-agents" / "prompt_manifest.json"

_CACHED_BIN: Path | None = None


def load_manifest() -> dict[str, Any]:
    """Reads the checked-in `crates/attune-agents/prompt_manifest.json`."""
    return json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))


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
    for profile in ("debug", "release"):
        candidate = ROOT / "target" / profile / "examples" / f"export-prompts{exe}"
        if candidate.is_file():
            _CACHED_BIN = candidate
            return candidate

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


def export_for_meetings(
    meetings: list[dict[str, Any]],
    *,
    tasks: list[str] | None = None,
    model: str | None = None,
) -> list[dict[str, Any]]:
    """Runs `export-prompts --stdin` for `meetings` and returns parsed records."""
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
    return [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]


def export_one(
    meeting: dict[str, Any],
    task: str,
    *,
    model: str | None = None,
) -> dict[str, Any]:
    """Exports a single task record for `meeting`."""
    records = export_for_meetings([meeting], tasks=[task], model=model)
    if not records:
        raise RuntimeError(
            f"export-prompts produced no record for meeting={meeting.get('id')!r} task={task!r}"
        )
    return records[0]


def load_exported_jsonl(path: Path) -> dict[tuple[str, str], list[dict[str, Any]]]:
    """Loads a pre-exported JSONL file indexed by `(meeting_id, task)`."""
    by_key: dict[tuple[str, str], list[dict[str, Any]]] = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            if not line.strip():
                continue
            rec = json.loads(line)
            key = (str(rec["meeting_id"]), str(rec["task"]))
            by_key.setdefault(key, []).append(rec)
    return by_key
