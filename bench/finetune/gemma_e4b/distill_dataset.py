#!/usr/bin/env python3
"""Distills Gemma 4 26B-A4B teacher outputs over canonical meetings.jsonl.

For each meeting in `meetings.jsonl`, queries the teacher for:
  1. `outcomes` (strict JSON schema)
  2. `summary` (Standard, plus randomly Brief or Detailed so E4B learns all formats)
  3. `title` (strict JSON schema, conditioned on summary + outcomes)

Every teacher reply is checked against Attune's deterministic quality gates
(valid JSON, required section headings, no raw `{P1}` inside titles, no leaked
speaker names when `{P1}` was required) before being written to chat-SFT JSONL.
"""
from __future__ import annotations

import argparse
import json
import os
import random
import re
import sys
from pathlib import Path
from typing import Any

# Allow running from repo root or bench/finetune/gemma_e4b/
COMMON_DIR = Path(__file__).resolve().parent.parent / "common"
if str(COMMON_DIR) not in sys.path:
    sys.path.insert(0, str(COMMON_DIR))

from llm_client import chat_complete, extract_json  # noqa: E402
from rust_prompts import export_one  # noqa: E402


def _valid_outcomes(obj: Any, meeting: dict[str, Any]) -> bool:
    if not isinstance(obj, dict) or not isinstance(obj.get("outcomes"), list):
        return False
    valid_turns = {f"t{i}" for i in range(1, len(meeting["passages"]) + 1)} | {
        f"n{i}" for i in range(1, len(meeting.get("notes") or []) + 1)
    }
    for item in obj["outcomes"]:
        if not isinstance(item, dict):
            return False
        if not item.get("title") or not isinstance(item.get("turns"), list) or not item["turns"]:
            return False
        if any(t not in valid_turns for t in item["turns"]):
            return False
    return True


def _valid_summary(text: str, headings: list[str]) -> bool:
    if len(text.strip()) < 40:
        return False
    for title in headings:
        if f"## {title}" not in text:
            return False
    return True


def _valid_title(obj: Any) -> bool:
    if not isinstance(obj, dict) or not isinstance(obj.get("title"), str):
        return False
    t = obj["title"].strip()
    if not t or len(t) > 80 or "{" in t or len(t.split()) > 10:
        return False
    return True


def _has_name_leak(text: str, speakers: dict[str, str]) -> bool:
    for name in speakers.values():
        if name and len(name) >= 3 and re.search(rf"\b{re.escape(name)}\b", text):
            return True
    return False


def _critic_outcomes(
    meeting: dict[str, Any],
    obj_o: dict[str, Any],
    schema: dict[str, Any],
    base_url: str,
    model: str,
    api_key: str,
    thinking: bool,
) -> dict[str, Any]:
    """Critic pass: verifies grounding, removes invented owners, fixes {P1} & Danish."""
    lang = "Danish" if meeting.get("language") == "da" else "English"
    sys_c = (
        "You are a strict editor verifying extracted meeting outcomes against a transcript. "
        "Fix any hallucinated commitment or invented owner, deduplicate overlapping items, "
        "replace any participant's real name with their {P1}/{P2}/... reference, ensure "
        f"natural idiomatic {lang} (no English calques if Danish), and return ONLY the corrected JSON."
    )
    usr_c = (
        f"PARTICIPANTS: {json.dumps(meeting.get('speakers', {}), ensure_ascii=False)}\n"
        f"DRAFT OUTCOMES JSON:\n{json.dumps(obj_o, ensure_ascii=False, indent=2)}\n\n"
        "TRANSCRIPT EXCERPTS:\n"
        + "\n".join(f"[t{p['turn']}] {{{p['speaker']}}}: {p['text']}" for p in meeting["passages"])
    )
    raw = chat_complete(
        base_url,
        model,
        sys_c,
        usr_c,
        api_key=api_key,
        temperature=0.0,
        max_tokens=4096 if thinking else 2048,
        schema=schema,
        thinking=thinking,
    )
    return extract_json(raw)


def _critic_summary(
    meeting: dict[str, Any],
    summary_md: str,
    headings_list: list[str],
    base_url: str,
    model: str,
    api_key: str,
    thinking: bool,
) -> str:
    """Critic pass: tightens summary, enforces {P1} refs, headings, and idiomatic language."""
    lang = "Danish" if meeting.get("language") == "da" else "English"
    headings = ", ".join(f"## {t}" for t in headings_list)
    sys_c = (
        "You are a strict editor polishing a meeting summary. Keep ONLY these exact Markdown "
        f"headings in order ({headings}). Replace any participant's real name with their "
        "{{P1}}/{{P2}}/... reference, remove any ungrounded claim, tighten prose, and ensure "
        f"natural idiomatic {lang}. Return ONLY the polished Markdown summary."
    )
    usr_c = (
        f"PARTICIPANTS: {json.dumps(meeting.get('speakers', {}), ensure_ascii=False)}\n"
        f"DRAFT SUMMARY:\n{summary_md}"
    )
    raw = chat_complete(
        base_url,
        model,
        sys_c,
        usr_c,
        api_key=api_key,
        temperature=0.0,
        max_tokens=3072 if thinking else 1536,
        thinking=thinking,
    )
    return re.sub(r"<think>.*?</think>", "", raw, flags=re.S).strip()


def distill_meeting(
    meeting: dict[str, Any],
    base_url: str,
    model: str,
    api_key: str,
    rng: random.Random,
    *,
    teacher_thinking: bool = False,
    critic: bool = False,
) -> list[dict[str, Any]]:
    records: list[dict[str, Any]] = []
    mid = meeting["id"]
    lang = meeting.get("language", "en")
    speakers = meeting.get("speakers", {})

    # 1. Outcomes pass (teacher may reason internally; we strip <think> before SFT)
    rec_o = export_one(meeting, "synthesis_outcomes")
    sys_o, usr_o, sch_o = rec_o["system"], rec_o["user"], rec_o["schema"]
    raw_o = chat_complete(
        base_url,
        model,
        sys_o,
        usr_o,
        api_key=api_key,
        temperature=0.0,
        max_tokens=4096 if teacher_thinking else 2048,
        schema=sch_o,
        thinking=teacher_thinking,
    )
    obj_o = extract_json(raw_o)
    if critic:
        obj_o = _critic_outcomes(meeting, obj_o, sch_o, base_url, model, api_key, teacher_thinking)
    if not _valid_outcomes(obj_o, meeting):
        raise ValueError(f"{mid}: teacher outcomes failed validation")
    canonical_o = json.dumps(obj_o, ensure_ascii=False)
    if _has_name_leak(canonical_o, speakers):
        raise ValueError(f"{mid}: teacher outcomes leaked participant name instead of {{P#}}")
    records.append(
        {
            "meeting_id": mid,
            "language": lang,
            "task": "synthesis_outcomes",
            "prompt_sha256": rec_o["prompt_sha256"],
            "messages": [
                {"role": "system", "content": sys_o},
                {"role": "user", "content": usr_o},
                {"role": "assistant", "content": canonical_o},
            ],
        }
    )

    outcomes_list = obj_o["outcomes"]

    # 2. Summary passes: always Standard + one of (Brief, Detailed)
    formats = ["standard", rng.choice(["brief", "detailed"])]
    standard_md = ""
    meeting_with_outcomes = {**meeting, "outcomes": outcomes_list}
    for fmt in formats:
        task_s = f"synthesis_summary_{fmt}"
        rec_s = export_one(meeting_with_outcomes, task_s)
        sys_s, usr_s = rec_s["system"], rec_s["user"]
        headings = list(rec_s.get("meta", {}).get("headings") or [])
        raw_s = chat_complete(
            base_url,
            model,
            sys_s,
            usr_s,
            api_key=api_key,
            temperature=0.0,
            max_tokens=3072 if teacher_thinking else 1536,
            thinking=teacher_thinking,
        )
        raw_s = re.sub(r"<think>.*?</think>", "", raw_s, flags=re.S).strip()
        if critic:
            raw_s = _critic_summary(meeting, raw_s, headings, base_url, model, api_key, teacher_thinking)
        if not _valid_summary(raw_s, headings) or _has_name_leak(raw_s, speakers):
            continue
        if fmt == "standard":
            standard_md = raw_s
        records.append(
            {
                "meeting_id": mid,
                "language": lang,
                "task": task_s,
                "prompt_sha256": rec_s["prompt_sha256"],
                "messages": [
                    {"role": "system", "content": sys_s},
                    {"role": "user", "content": usr_s},
                    {"role": "assistant", "content": raw_s},
                ],
            }
        )

    # 3. Title pass (from Standard summary + outcomes)
    if standard_md:
        rec_t = export_one({**meeting_with_outcomes, "summary": standard_md}, "synthesis_title")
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
        obj_t = extract_json(raw_t)
        if _valid_title(obj_t):
            records.append(
                {
                    "meeting_id": mid,
                    "language": lang,
                    "task": "synthesis_title",
                    "prompt_sha256": rec_t["prompt_sha256"],
                    "messages": [
                        {"role": "system", "content": sys_t},
                        {"role": "user", "content": usr_t},
                        {"role": "assistant", "content": json.dumps(obj_t, ensure_ascii=False)},
                    ],
                }
            )

    return records


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("meetings", help="Path to canonical meetings.jsonl")
    ap.add_argument("--base-url", required=True, help="Teacher OpenAI-compatible URL (e.g. http://127.0.0.1:8000/v1)")
    ap.add_argument("--model", required=True, help="Teacher model name (e.g. gemma-4-26B)")
    ap.add_argument("--api-key", default=os.environ.get("OPENAI_API_KEY", "EMPTY"))
    ap.add_argument("--out", required=True, help="Output chat-SFT JSONL path")
    ap.add_argument(
        "--teacher-thinking",
        action="store_true",
        help="Let a reasoning teacher think internally, then strip <think> for direct E4B SFT",
    )
    ap.add_argument(
        "--critic",
        action="store_true",
        help="Run a second critic pass to verify grounding, {P1} refs, and Danish/English fluency",
    )
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--workers", type=int, default=1, help="Concurrent distillation workers")
    args = ap.parse_args()

    from concurrent.futures import ThreadPoolExecutor, as_completed

    meetings = [json.loads(l) for l in open(args.meetings, encoding="utf-8") if l.strip()]
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    def _run_one(item: tuple[int, dict[str, Any]]) -> tuple[int, dict[str, Any], list[dict[str, Any]]]:
        idx, m = item
        recs = distill_meeting(
            m,
            args.base_url,
            args.model,
            args.api_key,
            random.Random(args.seed + idx * 1009),
            teacher_thinking=args.teacher_thinking,
            critic=args.critic,
        )
        return idx, m, recs

    total = 0
    done = 0
    with open(out_path, "w", encoding="utf-8") as fout:
        if args.workers <= 1:
            for idx, m in enumerate(meetings, 1):
                try:
                    _, _, recs = _run_one((idx, m))
                except Exception as exc:
                    print(f"[warn] [{idx}/{len(meetings)}] {m.get('id')} skipped: {exc}", file=sys.stderr, flush=True)
                    continue
                for r in recs:
                    fout.write(json.dumps(r, ensure_ascii=False) + "\n")
                fout.flush()
                total += len(recs)
                print(f"[{idx}/{len(meetings)}] {m['id']}: +{len(recs)} SFT examples (total={total})", flush=True)
        else:
            with ThreadPoolExecutor(max_workers=args.workers) as pool:
                futs = {pool.submit(_run_one, (idx, m)): (idx, m) for idx, m in enumerate(meetings, 1)}
                for fut in as_completed(futs):
                    idx, m = futs[fut]
                    done += 1
                    try:
                        _, _, recs = fut.result()
                    except Exception as exc:
                        print(f"[warn] [{done}/{len(meetings)}] {m.get('id')} skipped: {exc}", file=sys.stderr, flush=True)
                        continue
                    for r in recs:
                        fout.write(json.dumps(r, ensure_ascii=False) + "\n")
                    fout.flush()
                    total += len(recs)
                    print(f"[{done}/{len(meetings)}] {m['id']}: +{len(recs)} SFT examples (total={total})", flush=True)

    print(f"Wrote {total} distilled SFT records -> {out_path}")


if __name__ == "__main__":
    main()
