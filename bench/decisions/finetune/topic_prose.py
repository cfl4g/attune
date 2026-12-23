#!/usr/bin/env python3
"""Distillation & evaluation for Attune's resident live topic-prose prompts.

Mirrors the exact three `/v1/chat/completions` prompts and JSON schemas in
`crates/attune-agents/src/live_map/decision.rs` (`Mapper::topic_prose_request`):
  - `title_only`:        {"title"}              (initial <3 passages, max_tokens=32)
  - `title_and_summary`: {"title", "summary"}   (first summary at >=3 passages or Stop, max_tokens=160)
  - `summary_only`:      {"summary"}            (later +6 refreshes, agenda topics, Stop, max_tokens=140)

Usage:
  # Distill training/val SFT JSONL from normalized meetings JSONL via a teacher:
  python3 bench/decisions/finetune/topic_prose.py distill \
    --meetings data/meetings.jsonl \
    --out data/topic_prose.jsonl \
    --teacher-url http://127.0.0.1:8080 \
    --teacher-model gemma-4-31b-it

  # Evaluate a running llama-server (with 0002-h2o-lightning-text-generation.patch):
  python3 bench/decisions/finetune/topic_prose.py eval \
    --dataset data/topic_prose_val.jsonl \
    --server-url http://127.0.0.1:8080
"""
from __future__ import annotations

import argparse
import json
import random
import re
import sys
import time
from pathlib import Path
from typing import Any

# Allow importing shared helpers from bench/finetune/common.
ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "bench" / "finetune"))

from common.llm_client import chat_complete  # noqa: E402
from common.rust_prompts import export_one  # noqa: E402

MODE_TO_TASK = {
    "title_only": "live_topic_prose_title",
    "title_and_summary": "live_topic_prose_title_and_summary",
    "summary_only": "live_topic_prose_summary",
}

SPEAKER_RE = re.compile(r"\b(?:Speaker\s+\d+|Taler\s+\d+|\{P\d+\})\b", re.IGNORECASE)


def build_prompt(mode: str, language: str, excerpts: list[str]) -> tuple[str, str, dict[str, Any], int]:
    """Exports the exact `Mapper::topic_prose_request` prompt from Rust."""
    task = MODE_TO_TASK.get(mode)
    if task is None:
        raise ValueError(f"Unknown topic prose mode: {mode!r}")
    meeting = {
        "id": "topic-prose",
        "language": language,
        "passages": [{"turn": 1, "start_s": 0.0, "speaker": "P1", "text": "placeholder"}],
        "topic_prose_windows": [{"mode": mode, "excerpts": excerpts}],
    }
    rec = export_one(meeting, task)
    return rec["system"], rec["user"], rec["schema"], int(rec["max_tokens"])


def validate_reply(mode: str, raw: str) -> tuple[dict[str, str] | None, list[str]]:
    """Checks JSON validity and Attune's title/summary rules."""
    errors: list[str] = []
    try:
        parsed = json.loads(raw.strip())
    except Exception as exc:
        return None, [f"invalid_json: {exc}"]
    if not isinstance(parsed, dict):
        return None, ["not_object"]

    out: dict[str, str] = {}
    if mode in ("title_only", "title_and_summary"):
        title = parsed.get("title")
        if not isinstance(title, str) or not title.strip():
            errors.append("missing_title")
        else:
            t = title.strip()
            if len(t) > 80:
                errors.append("title_too_long")
            if "&" in t:
                errors.append("title_has_ampersand")
            if SPEAKER_RE.search(t):
                errors.append("title_has_speaker")
            if t.endswith((".", ":", ";")):
                errors.append("title_trailing_punct")
            if len(t.split()) > 6:
                errors.append("title_too_many_words")
            out["title"] = t

    if mode in ("title_and_summary", "summary_only"):
        summary = parsed.get("summary")
        if not isinstance(summary, str) or not summary.strip():
            errors.append("missing_summary")
        else:
            s = summary.strip()
            if len(s) > 420:
                errors.append("summary_too_long")
            if not s.endswith((".", "!", "?")):
                errors.append("summary_incomplete_sentence")
            out["summary"] = s

    return (out if not errors else None), errors


def format_excerpts(passages: list[dict[str, Any]]) -> list[str]:
    lines: list[str] = []
    for p in passages:
        speaker = p.get("speaker") or "Speaker 1"
        text = str(p.get("text", "")).strip()
        if text:
            lines.append(f"{speaker}: {text}")
    return lines


def extract_windows(meeting: dict[str, Any], rng: random.Random, max_per_meeting: int) -> list[tuple[str, list[str]]]:
    """Samples realistic (mode, excerpts) windows matching Attune's live cadence."""
    passages = meeting.get("passages") or []
    if len(passages) < 2:
        return []

    windows: list[tuple[str, list[str]]] = []
    n = len(passages)
    # Early 1-3 passage window for title_only.
    k_init = min(n, rng.choice([1, 2, 3]))
    windows.append(("title_only", format_excerpts(passages[:k_init])))

    # Mid/late 3-6 passage windows for title_and_summary and summary_only.
    if n >= 3:
        starts = list(range(0, max(1, n - 3), max(1, (n - 3) // max(1, max_per_meeting))))
        rng.shuffle(starts)
        for idx, start in enumerate(starts[: max(1, max_per_meeting - 1)]):
            w = min(6, n - start)
            mode = "title_and_summary" if idx % 2 == 0 else "summary_only"
            windows.append((mode, format_excerpts(passages[start : start + w])))

    return [(m, ex) for m, ex in windows if ex][:max_per_meeting]


def cmd_distill(args: argparse.Namespace) -> None:
    rng = random.Random(args.seed)
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    meetings: list[dict[str, Any]] = []
    with open(args.meetings, encoding="utf-8") as f:
        for line in f:
            if line.strip():
                meetings.append(json.loads(line))

    written = 0
    rejected = 0
    with open(out_path, "w", encoding="utf-8") as out_f:
        for m_idx, meeting in enumerate(meetings, 1):
            meeting_id = meeting.get("id", f"m{m_idx}")
            lang = meeting.get("language", "en")
            for mode, excerpts in extract_windows(meeting, rng, args.max_per_meeting):
                instructions, user_text, schema, max_tokens = build_prompt(mode, lang, excerpts)
                try:
                    raw = chat_complete(
                        args.teacher_url,
                        args.teacher_model,
                        instructions,
                        user_text,
                        api_key=args.api_key or "EMPTY",
                        schema=schema,
                        max_tokens=max_tokens,
                        temperature=0.0,
                        thinking=args.teacher_thinking,
                        timeout=args.timeout,
                    )
                except Exception as exc:
                    print(f"[warn] {meeting_id} ({mode}): teacher error: {exc}", file=sys.stderr)
                    rejected += 1
                    continue

                cleaned, errors = validate_reply(mode, raw)
                if cleaned is None:
                    print(f"[skip] {meeting_id} ({mode}): {errors} raw={raw[:120]!r}", file=sys.stderr)
                    rejected += 1
                    continue

                rec = {
                    "meeting_id": meeting_id,
                    "language": lang,
                    "mode": mode,
                    "task": f"topic_prose_{mode}",
                    "messages": [
                        {"role": "system", "content": instructions},
                        {"role": "user", "content": user_text},
                        {"role": "assistant", "content": json.dumps(cleaned, ensure_ascii=False)},
                    ],
                }
                out_f.write(json.dumps(rec, ensure_ascii=False) + "\n")
                written += 1

    print(f"Wrote {written} topic_prose examples to {out_path} ({rejected} rejected)")


def cmd_eval(args: argparse.Namespace) -> None:
    records: list[dict[str, Any]] = []
    with open(args.dataset, encoding="utf-8") as f:
        for line in f:
            if line.strip():
                records.append(json.loads(line))
    if args.limit > 0:
        records = records[: args.limit]

    ok = 0
    latencies: list[float] = []
    err_counts: dict[str, int] = {}
    for rec in records:
        mode = rec["mode"]
        lang = rec.get("language", "en")
        excerpts = rec["messages"][1]["content"].splitlines()
        instructions, user_text, schema, max_tokens = build_prompt(mode, lang, excerpts)
        t0 = time.perf_counter()
        raw = chat_complete(
            args.server_url,
            args.model,
            instructions,
            user_text,
            schema=schema,
            max_tokens=max_tokens,
            temperature=0.0,
            thinking=False,
            timeout=args.timeout,
        )
        latencies.append(time.perf_counter() - t0)
        cleaned, errors = validate_reply(mode, raw)
        if cleaned is not None:
            ok += 1
        else:
            for e in errors:
                err_counts[e] = err_counts.get(e, 0) + 1

    n = max(1, len(records))
    latencies.sort()
    p50 = latencies[len(latencies) // 2] if latencies else 0.0
    print(
        json.dumps(
            {
                "n": len(records),
                "pass_rate": round(ok / n, 4),
                "p50_s": round(p50, 3),
                "errors": err_counts,
            },
            indent=2,
        )
    )


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    d = sub.add_parser("distill", help="Distill live topic_prose SFT examples via a teacher")
    d.add_argument("--meetings", required=True, help="Normalized meetings JSONL")
    d.add_argument("--out", required=True, help="Output SFT JSONL")
    d.add_argument("--teacher-url", required=True, help="Teacher OpenAI-compatible base URL")
    d.add_argument("--teacher-model", default="gemma-4-31b-it")
    d.add_argument("--api-key", default="")
    d.add_argument("--teacher-thinking", action="store_true")
    d.add_argument("--max-per-meeting", type=int, default=4)
    d.add_argument("--timeout", type=int, default=120)
    d.add_argument("--seed", type=int, default=42)
    d.set_defaults(func=cmd_distill)

    e = sub.add_parser("eval", help="Evaluate a running llama-server on topic_prose examples")
    e.add_argument("--dataset", required=True, help="Held-out topic_prose JSONL")
    e.add_argument("--server-url", default="http://127.0.0.1:8080")
    e.add_argument("--model", default="h2o-lightning-4b")
    e.add_argument("--limit", type=int, default=0)
    e.add_argument("--timeout", type=int, default=60)
    e.set_defaults(func=cmd_eval)

    args = ap.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
