#!/usr/bin/env python3
"""Score an OpenAI-compatible teacher LLM (e.g. Gemma 4 31B Q8_0) on a hand-labelled
EN+DA dev set BEFORE labelling Stage B training data at scale.

Exports exact production Rust requests via `rust_prompts.export_for_meetings`
(using the stateful `prompt_export.rs` exporter), queries the teacher with the
exact Stage B rubric, and reports per-task accuracy, FP, FN, swap, and F1 so
any task where the teacher is weak can be fixed or dropped before scaling up.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import re
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
COMMON_DIR = HERE / "common"
DECISIONS_FT_DIR = HERE.parent / "decisions" / "finetune"
for d in (str(COMMON_DIR), str(DECISIONS_FT_DIR)):
    if d not in sys.path:
        sys.path.insert(0, d)

from llm_client import chat_complete, extract_json  # noqa: E402
from prompt import normalize_options  # noqa: E402
from rust_prompts import export_for_meetings  # noqa: E402

# Task-specific Stage B disambiguation rubrics appended to the teacher system prompt
# (never altering the student prompt text, which stays 100% Rust-exported).
STAGE_B_TASK_RUBRICS: dict[str, str] = {
    "live_map_outcomes:decision": (
        "STRICT RULE for decision: Answer 'true' ONLY when the passage states a group choice, "
        "approval, policy, or settled scope/schedule decision taken by the meeting. "
        "Do NOT answer 'true' for a personal follow-up action commitment (e.g. 'I will send the "
        "report Thursday') or parking/deferring a topic for later — those are action or parked, NOT decisions."
    ),
    "live_map_loop:loop": (
        "STRICT RULE for loop: Answer 'none' for routine introductions, agenda framing, "
        "rhetorical/facilitation questions, status updates, and task delegations/requests. "
        "Answer 'question' only for a genuine unresolved work/product/decision question or "
        "feasibility doubt left unanswered in this passage; 'disagreement' only for a direct "
        "contradiction/refusal left unresolved; 'parked' only when a topic is explicitly deferred."
    ),
    "live_map_closes:closes": (
        "STRICT RULE for closes: Answer with an open item ID (L1..L4) ONLY when this passage "
        "directly answers, resolves, or decides that open item. Switching topics, deferring, or "
        "promising to check later and follow up does NOT close an open item — answer 'none'."
    ),
    "live_map_agenda:done": (
        "STRICT RULE for agenda_done: Answer 'true' ONLY when this passage actually satisfies the "
        "stated done_when criterion. Merely discussing or raising the agenda item is 'false'."
    ),
    "live_alerts": (
        "STRICT RULE for alerts: Judge ONLY the new passage against the exact condition. "
        "Mentioning related domain terms without meeting the actual trigger condition is 'false'."
    ),
    "live_coach:asked_you": (
        "STRICT RULE for asked_you: Answer 'true' ONLY when the conversation has a 'You' speaker "
        "AND the question is directed at You by You's name, by turn order (directly replying to You), "
        "or clearly as the sole addressee (e.g. an unaddressed 'can you / could you / kan du' expecting You). "
        "If the question begins with 'You are <Name>.', a question addressing <Name> (including first name "
        "when <Name> is a full name, or minor ASR spelling variants like Casper/Kasper or Hanna/Hannah) is "
        "directed at You ('true'), whereas a question addressing a different named colleague is 'false'. "
        "Answer 'false' for open group questions ('should we...'), questions explicitly addressing another "
        "named participant, rhetorical questions, or conversations where You is not present."
    ),
    "live_coach:dateless_commitment": (
        "STRICT RULE for dateless_commitment: Answer 'true' ONLY when 'You' makes a clear first-person "
        "commitment to perform a specific action or follow-up (e.g. 'I'll send...', 'Jeg tjekker...') "
        "WITHOUT mentioning any date, time, or timeframe. Questions to others, expressing group needs, "
        "status updates, completed actions, and group process proposals ('Let's decide...', 'Vi skal...') are 'false'."
    ),
}


def rubric_for(task: str, qkey: str) -> str:
    if f"{task}:{qkey}" in STAGE_B_TASK_RUBRICS:
        return STAGE_B_TASK_RUBRICS[f"{task}:{qkey}"]
    if task == "live_map_agenda" and qkey.startswith("done_"):
        return STAGE_B_TASK_RUBRICS["live_map_agenda:done"]
    return STAGE_B_TASK_RUBRICS.get(task, "")


def expected_answer(rec: dict[str, Any], qkey: str, fix: dict[str, Any]) -> tuple[str, str] | None:
    """Returns (metric_bucket, expected_key) or None if the fixture has no gold label."""
    task = rec["task"]
    meta = rec.get("meta") or {}
    passages = fix.get("passages") or []
    p_idx = meta.get("passage_index")
    p_ann = passages[p_idx] if isinstance(p_idx, int) and 0 <= p_idx < len(passages) else None
    qspec = rec["questions"][qkey]
    _, opts = normalize_options(qspec)
    opt_keys = [o["key"] for o in opts]

    if task == "live_map_topic" and p_ann is not None and "topic_action" in p_ann:
        want_raw = str(p_ann["topic_action"])
        criteria = qspec.get("criteria") or {}
        if want_raw == "continue":
            want = next((k for k, d in criteria.items() if k.startswith("T") and str(d).startswith("[CURRENT]")), None)
            if want is None:
                want = next((k for k in criteria if k.startswith("T")), "new")
        else:
            want = want_raw
        return ("topic", want) if want in opt_keys else None

    if task == "live_map_loop" and qkey == "loop" and p_ann is not None and "loop" in p_ann:
        want = str(p_ann["loop"])
        return ("loop", want) if want in opt_keys else None

    if task == "live_map_closes" and qkey == "closes" and p_ann is not None:
        alias_map = meta.get("open_loop_aliases") or {}
        rev = {v: k for k, v in alias_map.items()}
        raw_c = p_ann.get("closes_alias")
        if raw_c is None or str(raw_c).strip() in ("", "none"):
            return ("closes", "none")
        if raw_c in opt_keys:
            return ("closes", str(raw_c))
        if rev.get(str(raw_c)) in opt_keys:
            return ("closes", rev[str(raw_c)])
        return None

    if task == "live_map_agenda" and p_ann is not None:
        if qkey == "agenda" and "agenda" in p_ann:
            want = str(p_ann["agenda"])
            return ("agenda", want) if want in opt_keys else None
        if qkey.startswith("done_") and "agenda_done" in p_ann:
            aid = qkey.removeprefix("done_")
            want = "true" if aid in set(p_ann.get("agenda_done") or []) else "false"
            return ("agenda_done", want)

    if task == "live_map_outcomes" and p_ann is not None:
        if qkey in ("decision", "action", "wrap_up") and p_ann.get(qkey) is not None:
            return (qkey, "true" if bool(p_ann[qkey]) else "false")
        if qkey == "owner" and p_ann.get("owner") is not None:
            want = str(p_ann["owner"])
            criteria = qspec.get("criteria") or {}
            if want == "You" and "You" not in criteria:
                if "S0" in criteria:
                    want = "S0"
                else:
                    want = next(
                        (
                            k
                            for k, d in criteria.items()
                            if str(d).strip().lower() == "you"
                            or str(d).strip().endswith(" (You)")
                        ),
                        want,
                    )
            return ("owner", want) if want in opt_keys else None

    if task == "live_alerts" and p_ann is not None and qkey.startswith("q"):
        idx = int(qkey[1:]) - 1
        arr = p_ann.get("alerts") or []
        if 0 <= idx < len(arr):
            return ("live_alerts", "true" if bool(arr[idx]) else "false")

    if task == "live_coach" and p_ann is not None and qkey in ("asked_you", "dateless_commitment"):
        if p_ann.get(qkey) is not None:
            return (f"coach:{qkey}", "true" if bool(p_ann[qkey]) else "false")

    if task == "live_recall" and qkey.startswith("c"):
        alias = meta.get("passage")
        rp = next((r for r in (fix.get("recall_pairs") or []) if r.get("alias") == alias), None)
        if rp is not None:
            idx = int(qkey[1:])
            cands = rp.get("candidates") or []
            if 0 <= idx < len(cands):
                return ("live_recall", "true" if bool(cands[idx].get("relevant")) else "false")

    if task == "live_speaker_names" and p_ann is not None and qkey.startswith("n"):
        idx = int(qkey[1:])
        cands = meta.get("candidates") or []
        unnamed = {u["key"]: u["label"] for u in (meta.get("unnamed") or [])}
        if 0 <= idx < len(cands):
            cand = cands[idx]
            exp_m = next((m for m in (p_ann.get("name_mentions") or []) if m["name"] == cand), None)
            if exp_m is not None:
                tgt = exp_m["target"]
                if tgt.lower() == "you":
                    want = "you"
                else:
                    want = next((uk for uk, ul in unnamed.items() if ul.lower() == tgt.lower()), "none")
                return ("live_speaker_names", want) if want in opt_keys else None

    if task == "live_sentiment_stance" and qkey == "stance" and p_ann and p_ann.get("stance"):
        want = str(p_ann["stance"])
        return ("stance", want) if want in opt_keys else None

    if task == "live_sentiment_role" and qkey == "role" and p_ann and p_ann.get("role"):
        want = str(p_ann["role"])
        return ("role", want) if want in opt_keys else None

    return None


def query_teacher_decision(
    *,
    base_url: str,
    model: str,
    api_key: str,
    task: str,
    qkey: str,
    state: str,
    qspec: dict[str, Any],
    thinking: bool = False,
    timeout: float = 180.0,
) -> tuple[str, str]:
    """Query teacher LLM for one decision question; returns (answer_key, reason)."""
    _, opts = normalize_options(qspec)
    opt_keys = [o["key"] for o in opts]
    opt_lines = [
        f"- {o['key']}: {o['description'] or ('the statement holds' if o['key'] == 'true' else 'it does not')}"
        for o in opts
    ]
    rubric = rubric_for(task, qkey)
    sys_prompt = (
        "You are an expert meeting analyst creating high-precision training labels for a local meeting assistant. "
        "Read the state, question, and options carefully and reply with JSON only: "
        '{"reason": "brief 1-sentence justification", "answer": "<exact option key>"}.'
    )
    if rubric:
        sys_prompt += "\n\n" + rubric
    user_prompt = (
        f"STATE:\n{state}\n\n"
        f"QUESTION:\n{qspec.get('instructions', '')}\n\n"
        f"OPTIONS:\n" + "\n".join(opt_lines)
    )
    schema = {
        "type": "object",
        "properties": {
            "reason": {"type": "string", "maxLength": 220},
            "answer": {"type": "string", "enum": opt_keys},
        },
        "required": ["reason", "answer"],
        "additionalProperties": False,
    }
    raw = chat_complete(
        base_url,
        model,
        sys_prompt,
        user_prompt,
        api_key=api_key,
        temperature=0.0,
        max_tokens=1024 if thinking else 256,
        schema=schema,
        thinking=thinking,
        timeout=timeout,
    )
    obj = extract_json(raw)
    if not isinstance(obj, dict):
        raise ValueError(f"non-dict JSON reply: {type(obj).__name__}")
    ans = str(obj.get("answer", "")).strip()
    if ans not in opt_keys:
        raise ValueError(f"bad_answer:{ans}")
    return ans, str(obj.get("reason", ""))[:220]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--dev-file", type=Path, required=True)
    ap.add_argument("--pre-exported", type=Path, default=None, help="Pre-exported Rust requests JSONL (avoids Cargo on Colab)")
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--model", required=True)
    ap.add_argument("--api-key", default="EMPTY")
    ap.add_argument("--concurrency", type=int, default=4)
    ap.add_argument("--thinking", action="store_true")
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()

    meetings = json.loads(args.dev_file.read_text(encoding="utf-8"))
    if isinstance(meetings, dict):
        meetings = [meetings]
    by_id = {m["id"]: m for m in meetings}

    tasks = [
        "live_map_topic",
        "live_map_loop",
        "live_map_closes",
        "live_map_agenda",
        "live_map_outcomes",
        "live_alerts",
        "live_coach",
        "live_recall",
        "live_speaker_names",
        "live_sentiment_stance",
        "live_sentiment_role",
    ]
    if args.pre_exported is not None:
        tset = set(tasks)
        exported = [
            json.loads(l)
            for l in args.pre_exported.read_text(encoding="utf-8").splitlines()
            if l.strip()
        ]
        exported = [r for r in exported if r.get("task") in tset and r.get("meeting_id") in by_id]
    else:
        exported = export_for_meetings(meetings, tasks=tasks)
    items: list[tuple[dict[str, Any], str, str, str]] = []
    for rec in exported:
        fix = by_id[rec["meeting_id"]]
        for qkey in rec["questions"]:
            exp = expected_answer(rec, qkey, fix)
            if exp is not None:
                items.append((rec, qkey, exp[0], exp[1]))

    print(f"Scoring teacher {args.model} on {len(items)} hand-labelled dev questions...", flush=True)

    def _query(entry: tuple[dict[str, Any], str, str, str]) -> dict[str, Any]:
        rec, qkey, bucket, want = entry
        got, reason = query_teacher_decision(
            base_url=args.base_url,
            model=args.model,
            api_key=args.api_key,
            task=rec["task"],
            qkey=qkey,
            state=rec["state"],
            qspec=rec["questions"][qkey],
            thinking=bool(args.thinking),
        )
        return {
            "meeting_id": rec["meeting_id"],
            "passage": (rec.get("meta") or {}).get("passage"),
            "task": rec["task"],
            "qkey": qkey,
            "bucket": bucket,
            "want": want,
            "got": got,
            "ok": got == want,
            "reason": reason[:200],
        }

    rows: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as ex:
        for res in ex.map(_query, items):
            rows.append(res)

    stats: dict[str, dict[str, int]] = defaultdict(lambda: {"right": 0, "total": 0, "tp": 0, "fp": 0, "fn": 0, "swap": 0})
    neg = ("none", "false", "nobody", "neutral")
    for r in rows:
        c = stats[r["bucket"]]
        c["total"] += 1
        if r["ok"]:
            c["right"] += 1
            if r["want"] not in neg:
                c["tp"] += 1
        else:
            if r["want"] in neg and r["got"] not in neg:
                c["fp"] += 1
            elif r["want"] not in neg and r["got"] in neg:
                c["fn"] += 1
            else:
                c["swap"] += 1

    summary = {}
    for b, c in sorted(stats.items()):
        p = c["tp"] / (c["tp"] + c["fp"] + c["swap"]) if (c["tp"] + c["fp"] + c["swap"]) else 1.0
        rc = c["tp"] / (c["tp"] + c["fn"] + c["swap"]) if (c["tp"] + c["fn"] + c["swap"]) else 1.0
        f1 = (2 * p * rc / (p + rc)) if (p + rc) else 0.0
        summary[b] = {
            "right": c["right"],
            "total": c["total"],
            "acc": round(c["right"] / c["total"], 3),
            "tp": c["tp"],
            "fp": c["fp"],
            "fn": c["fn"],
            "swap": c["swap"],
            "precision": round(p, 3),
            "recall": round(rc, 3),
            "f1": round(f1, 3),
        }

    out_obj = {"teacher": args.model, "dev_file": str(args.dev_file), "summary": summary, "misses": [r for r in rows if not r["ok"]]}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(out_obj, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
