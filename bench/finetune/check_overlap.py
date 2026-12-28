#!/usr/bin/env python3
"""Gate-fixture overlap and paraphrase checker for Stage B training/dev data.

Checks any meeting JSON/JSONL, exported requests JSONL, or labelled cache JSONL
against ALL held-out gate fixtures:
  - bench/decisions/suite/en-sales-call.json
  - bench/finetune/eval/en-4spk-names-coach.json
  - bench/finetune/eval/da-team-sync-names.json
  - bench/finetune/eval/post_speaker_names_16.json
  - bench/finetune/eval/eval_holdout.json

Fails non-zero if any meeting ID, normalized sentence (>=25 chars), word
6-gram, or gate-specific paraphrase phrase overlaps with any gate fixture.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
GATE_FILES = [
    ROOT / "bench/decisions/suite/en-sales-call.json",
    ROOT / "bench/finetune/eval/en-4spk-names-coach.json",
    ROOT / "bench/finetune/eval/da-team-sync-names.json",
    ROOT / "bench/finetune/eval/post_speaker_names_16.json",
    ROOT / "bench/finetune/eval/eval_holdout.json",
]

# Explicit gate-fixture phrases/entities that must never leak into new data.
BANNED_GATE_PHRASES = [
    "come back to you",
    "pilot agreement",
    "before we wrap up, can you confirm",
    "tallybook",
    "ledgerline",
    "thirty-day pilot",
    "horizon launch",
    "horizon billing",
    "zero-downtime rollback checklist",
    "kreditnotaer",
    "nis2-logaudit",
    "nis2 logaudit",
]


def _norm(text: str) -> str:
    return re.sub(r"\s+", " ", re.sub(r"[^\w\s]", " ", text.lower())).strip()


def _sentences(text: str) -> list[str]:
    parts = re.split(r"[.!?\n]+", text)
    out = []
    for p in parts:
        n = _norm(p)
        if len(n) >= 25:
            out.append(n)
    return out


def _ngrams(text: str, n: int = 6) -> set[str]:
    toks = _norm(text).split()
    if len(toks) < n:
        return set()
    return {" ".join(toks[i : i + n]) for i in range(len(toks) - n + 1)}


def _extract_texts_from_obj(obj: Any) -> tuple[set[str], list[str], set[str]]:
    mids: set[str] = set()
    texts: list[str] = []
    transcript_hashes: set[str] = set()

    def _walk(x: Any) -> None:
        if isinstance(x, list):
            for it in x:
                _walk(it)
            return
        if not isinstance(x, dict):
            return
        for k in ("id", "meeting_id"):
            if isinstance(x.get(k), str) and x[k].strip():
                mids.add(x[k].strip())
        if isinstance(x.get("meeting_ids"), list):
            for mid in x["meeting_ids"]:
                if isinstance(mid, str) and mid.strip():
                    mids.add(mid.strip())
        if isinstance(x.get("transcript_sha256"), list):
            for h in x["transcript_sha256"]:
                if isinstance(h, str) and h.strip():
                    transcript_hashes.add(h.strip().lower())
        if isinstance(x.get("meeting"), dict) and isinstance(x["meeting"].get("id"), str):
            mids.add(x["meeting"]["id"].strip())
        # Compute normalized transcript hash for meeting-level records so eval_holdout.json hashes apply.
        for turn_key in ("passages", "turns"):
            if isinstance(x.get(turn_key), list) and x[turn_key]:
                joined = "\n".join(
                    str(it.get("text") or "").strip()
                    for it in x[turn_key]
                    if isinstance(it, dict) and str(it.get("text") or "").strip()
                )
                if joined:
                    transcript_hashes.add(hashlib.sha256(_norm(joined).encode("utf-8")).hexdigest())
                    transcript_hashes.add(hashlib.sha256(joined.encode("utf-8")).hexdigest())
        for list_k in ("passages", "turns", "cases", "notes", "outcomes", "recall_pairs", "ask_questions", "alert_rules"):
            if isinstance(x.get(list_k), list):
                for item in x[list_k]:
                    if isinstance(item, dict):
                        for tk in ("text", "excerpt", "question", "title", "when"):
                            if isinstance(item.get(tk), str) and item[tk].strip():
                                texts.append(item[tk])
                        if isinstance(item.get("candidates"), list):
                            for c in item["candidates"]:
                                if isinstance(c, dict) and isinstance(c.get("excerpt"), str):
                                    texts.append(c["excerpt"])
                    elif isinstance(item, str) and item.strip():
                        texts.append(item)
        # Labelled / exported record text fields
        for tk in ("state", "prompt", "user", "text"):
            if isinstance(x.get(tk), str) and x[tk].strip():
                texts.append(x[tk])
        if isinstance(x.get("messages"), list):
            for m in x["messages"]:
                if isinstance(m, dict) and isinstance(m.get("content"), str):
                    texts.append(m["content"])

    _walk(obj)
    return mids, texts, transcript_hashes


def load_gate_index() -> tuple[set[str], set[str], set[str], dict[str, str]]:
    gate_ids: set[str] = set()
    gate_hashes: set[str] = set()
    gate_sents: set[str] = set()
    gate_ngrams: dict[str, str] = {}
    for gf in GATE_FILES:
        if not gf.exists():
            raise FileNotFoundError(f"Missing gate fixture: {gf}")
        obj = json.loads(gf.read_text(encoding="utf-8"))
        mids, texts, hashes = _extract_texts_from_obj(obj)
        gate_ids.update(mids)
        gate_hashes.update(hashes)
        for t in texts:
            for s in _sentences(t):
                gate_sents.add(s)
            for ng in _ngrams(t, 6):
                gate_ngrams.setdefault(ng, gf.name)
    return gate_ids, gate_hashes, gate_sents, gate_ngrams


def iter_input_records(path: Path) -> list[tuple[str, Any]]:
    raw = path.read_text(encoding="utf-8").strip()
    if not raw:
        return []
    if path.suffix == ".jsonl":
        return [(f"{path.name}:L{i + 1}", json.loads(ln)) for i, ln in enumerate(raw.splitlines()) if ln.strip()]
    obj = json.loads(raw)
    if isinstance(obj, list):
        return [(f"{path.name}[{i}]", item) for i, item in enumerate(obj)]
    return [(path.name, obj)]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("inputs", nargs="+", type=Path, help="JSON or JSONL files to check against all gate fixtures")
    args = ap.parse_args()

    gate_ids, gate_hashes, gate_sents, gate_ngrams = load_gate_index()
    violations: list[str] = []
    total_records = 0

    for p in args.inputs:
        for loc, obj in iter_input_records(p):
            total_records += 1
            mids, texts, hashes = _extract_texts_from_obj(obj)
            for mid in sorted(mids & gate_ids):
                violations.append(f"{loc}: gate meeting_id collision: {mid}")
            for h in sorted(hashes & gate_hashes):
                violations.append(f"{loc}: gate transcript_sha256 collision: {h[:16]}...")
            for t in texts:
                norm_t = _norm(t)
                for phrase in BANNED_GATE_PHRASES:
                    if _norm(phrase) in norm_t:
                        violations.append(f"{loc}: banned gate phrase {phrase!r}")
                for s in _sentences(t):
                    if s in gate_sents:
                        violations.append(f"{loc}: exact gate sentence overlap: {s[:90]!r}")
                for ng in _ngrams(t, 6):
                    if ng in gate_ngrams:
                        violations.append(f"{loc}: 6-gram overlap with {gate_ngrams[ng]}: {ng!r}")

    print(
        f"Overlap check scanned {total_records} records across {len(args.inputs)} file(s) "
        f"against {len(GATE_FILES)} gate fixtures ({len(gate_sents)} sentences, {len(gate_ngrams)} 6-grams)."
    )
    if violations:
        print(f"OVERLAP_FAIL: {len(violations)} violation(s) found:", file=sys.stderr)
        for v in violations[:50]:
            print(f"  - {v}", file=sys.stderr)
        if len(violations) > 50:
            print(f"  ... and {len(violations) - 50} more", file=sys.stderr)
        return 1
    print("OVERLAP_OK: 0 violations.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
