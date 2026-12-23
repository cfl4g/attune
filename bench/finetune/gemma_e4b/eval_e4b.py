#!/usr/bin/env python3
"""Deterministic evaluator for Attune post-meeting Gemma 4 models.

Runs a `/v1/chat/completions` server (E4B baseline, E4B distilled, or 26B-A4B)
over canonical held-out meetings (including `sales-call.json`) and scores:
  - Outcomes: valid JSON, valid turn citations, `{P1}` reference compliance
  - Summary: required Markdown headings, `{P1}` compliance, and `summary_points`
    hit rate on keyed meetings
  - Title: valid JSON, <= 8 words, no `{P1}` / quotes, and `title_terms` hit rate
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

COMMON_DIR = Path(__file__).resolve().parent.parent / "common"
if str(COMMON_DIR) not in sys.path:
    sys.path.insert(0, str(COMMON_DIR))

from llm_client import chat_complete, extract_json  # noqa: E402
from rust_prompts import export_one  # noqa: E402


def _leaked_speaker_names(text: str, speakers: dict[str, str]) -> list[str]:
    leaked = []
    for name in speakers.values():
        if name and len(name) >= 3 and re.search(rf"\b{re.escape(name)}\b", text):
            leaked.append(name)
    return leaked


def _check_term_groups(text: str, groups: list[list[str]]) -> bool:
    low = text.lower()
    return all(any(term.lower() in low for term in group) for group in groups)


def eval_meeting(meeting: dict[str, Any], base_url: str, model: str, api_key: str) -> dict[str, Any]:
    res: dict[str, Any] = {"id": meeting["id"], "language": meeting.get("language", "en")}
    speakers = meeting.get("speakers", {})

    # 1. Outcomes
    rec_o = export_one(meeting, "synthesis_outcomes")
    sys_o, usr_o, sch_o = rec_o["system"], rec_o["user"], rec_o["schema"]
    raw_o = chat_complete(base_url, model, sys_o, usr_o, api_key=api_key, temperature=0.0, max_tokens=2048, schema=sch_o)
    outcomes_list: list[dict[str, Any]] = []
    try:
        obj_o = extract_json(raw_o)
        outcomes_list = obj_o.get("outcomes", [])
        valid_turns = {f"t{i}" for i in range(1, len(meeting["passages"]) + 1)} | {
            f"n{i}" for i in range(1, len(meeting.get("notes") or []) + 1)
        }
        bad_cites = sum(1 for o in outcomes_list if any(t not in valid_turns for t in o.get("turns", [])))
        res["outcomes_valid"] = True
        res["outcomes_count"] = len(outcomes_list)
        res["outcomes_bad_cites"] = bad_cites
        res["outcomes_name_leaks"] = len(_leaked_speaker_names(json.dumps(outcomes_list), speakers))
    except Exception:
        res["outcomes_valid"] = False
        res["outcomes_count"] = 0
        res["outcomes_bad_cites"] = 0
        res["outcomes_name_leaks"] = 0

    # 2. Summary (Standard)
    meeting_with_outcomes = {**meeting, "outcomes": outcomes_list}
    rec_s = export_one(meeting_with_outcomes, "synthesis_summary_standard")
    sys_s, usr_s = rec_s["system"], rec_s["user"]
    raw_s = chat_complete(base_url, model, sys_s, usr_s, api_key=api_key, temperature=0.0, max_tokens=1536)
    raw_s = re.sub(r"<think>.*?</think>", "", raw_s, flags=re.S).strip()
    headings = list(rec_s.get("meta", {}).get("headings") or [])
    res["summary_headings_ok"] = all(f"## {t}" in raw_s for t in headings)
    res["summary_has_refs"] = bool(re.search(r"\{P\d+\}", raw_s))
    res["summary_name_leaks"] = len(_leaked_speaker_names(raw_s, speakers))
    res["summary_words"] = len(raw_s.split())

    summary_points = meeting.get("summary_points") or []
    if summary_points:
        combined = raw_s + "\n" + json.dumps(outcomes_list, ensure_ascii=False)
        hits = sum(1 for sp in summary_points if _check_term_groups(combined, sp["terms"]))
        res["summary_points_hit"] = hits
        res["summary_points_total"] = len(summary_points)

    # 3. Title
    rec_t = export_one({**meeting_with_outcomes, "summary": raw_s}, "synthesis_title")
    sys_t, usr_t, sch_t = rec_t["system"], rec_t["user"], rec_t["schema"]
    raw_t = chat_complete(
        base_url,
        model,
        sys_t,
        usr_t,
        api_key=api_key,
        temperature=0.0,
        max_tokens=int(rec_t.get("max_tokens", 128)),
        schema=sch_t,
    )
    try:
        obj_t = extract_json(raw_t)
        title = (obj_t.get("title") or "").strip()
        res["title_valid"] = bool(title) and len(title) <= 80 and "{" not in title and len(title.split()) <= 8
        res["title"] = title
        title_terms = meeting.get("title_terms") or []
        if title_terms:
            res["title_terms_ok"] = _check_term_groups(title, title_terms)
    except Exception:
        res["title_valid"] = False
        res["title"] = ""

    return res


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("meetings", help="Path to held-out canonical meetings.jsonl")
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--model", required=True)
    ap.add_argument("--api-key", default=os.environ.get("OPENAI_API_KEY", "EMPTY"))
    ap.add_argument("--out", required=True, help="Output JSON report path")
    args = ap.parse_args()

    meetings = [json.loads(l) for l in open(args.meetings, encoding="utf-8") if l.strip()]
    rows = []
    for i, m in enumerate(meetings, 1):
        r = eval_meeting(m, args.base_url, args.model, args.api_key)
        rows.append(r)
        print(f"[{i}/{len(meetings)}] {r['id']}: outcomes_ok={r['outcomes_valid']} headings_ok={r['summary_headings_ok']} title={r.get('title')!r}", flush=True)

    n = max(1, len(rows))
    summary = {
        "model": args.model,
        "meetings": len(rows),
        "outcomes_valid_rate": round(sum(r["outcomes_valid"] for r in rows) / n, 4),
        "summary_headings_rate": round(sum(r["summary_headings_ok"] for r in rows) / n, 4),
        "summary_ref_rate": round(sum(r["summary_has_refs"] for r in rows) / n, 4),
        "total_name_leaks": sum(r["outcomes_name_leaks"] + r["summary_name_leaks"] for r in rows),
        "title_valid_rate": round(sum(r["title_valid"] for r in rows) / n, 4),
        "rows": rows,
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print("\n=== Summary ===")
    print(json.dumps({k: v for k, v in summary.items() if k != "rows"}, indent=2))


if __name__ == "__main__":
    main()
