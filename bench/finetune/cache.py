#!/usr/bin/env python3
"""Versioned, prompt-hashed teacher output cache for Attune fine-tunes.

Maintains a Hugging Face dataset repo (`cfl4g/attune-finetune-data`, Apache-2.0)
holding canonical synthetic/public EN+DA meetings and per-task teacher outputs
keyed by `(meeting_id, item_id, task, prompt_sha256, teacher_model)`.

Subcommands:
  status        Compare local Rust `prompt_manifest.json` against cached outputs
  check-leaks   Abort if any training corpus meeting collides with eval holdouts
  fill-chat     Fill missing/stale chat-SFT teacher outputs (with validation + 1 retry)
  pull          Download `cfl4g/attune-finetune-data` snapshot into local dir
  push          Upload validated cache + manifest to `cfl4g/attune-finetune-data`
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import Any

COMMON_DIR = Path(__file__).resolve().parent / "common"
DECISIONS_FT_DIR = Path(__file__).resolve().parents[1] / "decisions" / "finetune"
for _d in (COMMON_DIR, DECISIONS_FT_DIR):
    if str(_d) not in sys.path:
        sys.path.insert(0, str(_d))

from llm_client import chat_complete, extract_json  # noqa: E402
from prompt import normalize_options, render_systemone_prompt  # noqa: E402


def normalize_transcript_hash(meeting: dict[str, Any]) -> str:
    """Normalized SHA-256 over a meeting's spoken text for leak detection."""
    passages = meeting.get("passages") or meeting.get("turns") or []
    parts = [re.sub(r"\s+", " ", str(p.get("text", "")).strip().lower()) for p in passages]
    blob = "\n".join(p for p in parts if p)
    return hashlib.sha256(blob.encode("utf-8")).hexdigest()


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def write_jsonl(path: Path, records: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        for rec in records:
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")


def check_leaks(corpus_path: Path, holdout_path: Path) -> list[str]:
    holdout = json.loads(holdout_path.read_text(encoding="utf-8"))
    blocked_ids = set(holdout.get("meeting_ids", []))
    blocked_hashes = set(holdout.get("transcript_sha256", []))
    errors: list[str] = []
    for rec in load_jsonl(corpus_path):
        mid = str(rec.get("id") or rec.get("meeting_id") or "")
        if mid in blocked_ids:
            errors.append(f"meeting_id collision with holdout: {mid}")
        if "passages" in rec or "turns" in rec:
            h = normalize_transcript_hash(rec)
            if h in blocked_hashes:
                errors.append(f"transcript hash collision with holdout: {mid} ({h[:12]})")
    return errors


def _leaked_names(text: str, speakers: dict[str, str]) -> list[str]:
    leaked = []
    for name in speakers.values():
        if name and name.lower() != "you" and len(name) >= 3:
            if re.search(rf"\b{re.escape(name)}\b", text):
                leaked.append(name)
    return leaked


def _collapse_ws(text: str) -> str:
    return " ".join(text.split())


def _normalize_quote(raw: str) -> str | None:
    """Matches Rust `synthesis::speaker_names::normalize_quote`."""
    strip_chars = ' \t\r\n"\'“”…. '
    s = raw.strip()
    while True:
        trimmed = s.strip(strip_chars)
        if len(trimmed) == len(s):
            break
        s = trimmed
    if ":" in s:
        prefix, rest = s.split(":", 1)
        p = prefix.strip()
        looks_like_label = (
            p.lower() == "you"
            or p.lower().startswith("speaker ")
            or (len(p.split()) == 1 and bool(p) and p[0].isupper())
        )
        if looks_like_label and rest.strip():
            s = rest.strip().strip(strip_chars)
    collapsed = _collapse_ws(s).lower()
    if len(collapsed) < 6 or len(collapsed.split()) < 2:
        return None
    return collapsed


def _extract_transcript_turns(user_input: str) -> list[dict[str, str]]:
    """Extracts (speaker, text) turns from the Rust synthesis_speaker_names prompt."""
    turns: list[dict[str, str]] = []
    in_transcript = False
    for raw_line in user_input.splitlines():
        s = raw_line.strip()
        if not s:
            continue
        if s.lower().startswith("transcript"):
            in_transcript = True
            continue
        if not in_transcript:
            continue
        if ":" in s:
            spk, text = s.split(":", 1)
            turns.append({"speaker": spk.strip(), "text": text.strip()})
        else:
            turns.append({"speaker": "", "text": s})
    return turns


def _req_body(req: dict[str, Any]) -> dict[str, Any]:
    return req.get("request") if isinstance(req.get("request"), dict) else req


def validate_chat_output(req: dict[str, Any], raw: str) -> tuple[str | None, list[str]]:
    """Deterministic pre-cache quality gate for a single chat-SFT teacher reply."""
    task = req["task"]
    body = _req_body(req)
    meta = req.get("meta") or {}
    errors: list[str] = []

    if body.get("thinking"):
        # For thinking-enabled tasks (e.g. post_ask), keep clean reply text.
        cleaned = raw.strip()
    else:
        cleaned = re.sub(r"<think>.*?</think>", "", raw, flags=re.S).strip()

    if not cleaned:
        return None, ["empty_reply"]

    if task in ("post_outcomes", "synthesis_outcomes"):
        try:
            obj = extract_json(cleaned)
        except Exception as exc:
            return None, [f"invalid_json:{exc}"]
        if not isinstance(obj, dict) or not isinstance(obj.get("outcomes"), list):
            return None, ["missing_outcomes_array"]
        valid_turns = set(meta.get("valid_turns") or [])
        for item in obj["outcomes"]:
            if not isinstance(item, dict) or not item.get("title"):
                errors.append("malformed_outcome_item")
                continue
            turns = item.get("turns") or []
            if not turns or (valid_turns and any(t not in valid_turns for t in turns)):
                errors.append("invalid_turn_citation")
        canonical = json.dumps(obj, ensure_ascii=False)
        leaks = _leaked_names(canonical, meta.get("speakers") or {})
        if leaks:
            errors.append(f"name_leak:{','.join(leaks)}")
        return (canonical if not errors else None), errors

    if task.startswith(("post_summary", "synthesis_summary_")):
        if len(cleaned) < 40:
            errors.append("summary_too_short")
        headings = meta.get("headings") or meta.get("required_headings") or meta.get("expected_headings") or []
        for heading in headings:
            if f"## {heading}" not in cleaned:
                errors.append(f"missing_heading:{heading}")
        leaks = _leaked_names(cleaned, meta.get("speakers") or {})
        if leaks:
            errors.append(f"name_leak:{','.join(leaks)}")
        return (cleaned if not errors else None), errors

    if task in ("post_title", "synthesis_title"):
        try:
            obj = extract_json(cleaned)
        except Exception as exc:
            return None, [f"invalid_json:{exc}"]
        title = str(obj.get("title") or "").strip() if isinstance(obj, dict) else ""
        if not title or len(title) > 80 or "{" in title or len(title.split()) > 10:
            errors.append("invalid_title")
        if title.endswith("."):
            errors.append("title_trailing_period")
        return (json.dumps({"title": title}, ensure_ascii=False) if not errors else None), errors

    if task in ("post_speaker_names", "synthesis_speaker_names"):
        try:
            obj = extract_json(cleaned)
        except Exception as exc:
            return None, [f"invalid_json:{exc}"]
        if not isinstance(obj, dict) or not isinstance(obj.get("speakers"), list):
            return None, ["missing_speakers_array"]
        eligible = set(meta.get("eligible_labels") or meta.get("eligible") or [])
        user_input = body.get("input") if "input" in body else body.get("user", "")
        transcript_turns = _extract_transcript_turns(str(user_input or ""))
        transcript_lines = [_collapse_ws(t["text"]).lower() for t in transcript_turns]
        seen_labels: set[str] = set()
        seen_names: set[str] = set()
        try:
            from eval_suite import verify_speaker_evidence
        except ImportError:
            verify_speaker_evidence = None  # type: ignore[assignment]

        for entry in obj["speakers"]:
            if not isinstance(entry, dict):
                errors.append("malformed_speaker_entry")
                continue
            ev = str(entry.get("evidence") or "").strip()
            lbl = str(entry.get("label") or "").strip()
            nm = str(entry.get("name") or "").strip()
            conf = entry.get("confidence")
            needs_evidence = "evidence" in (body.get("schema") or {}).get("properties", {}).get("speakers", {}).get("items", {}).get("properties", {})
            if needs_evidence:
                norm_q = _normalize_quote(ev)
                if not ev or norm_q is None:
                    errors.append(f"invalid_evidence:{lbl}")
                elif transcript_lines and not any(norm_q in line for line in transcript_lines):
                    errors.append(f"evidence_not_verbatim:{lbl}")
                elif (
                    verify_speaker_evidence is not None
                    and transcript_turns
                    and isinstance(conf, int)
                    and conf >= 75
                    and not verify_speaker_evidence(transcript_turns, ev, lbl, nm)
                ):
                    errors.append(f"evidence_not_supported:{lbl}")
            if eligible and lbl not in eligible:
                errors.append(f"ineligible_label:{lbl}")
            if lbl in seen_labels:
                errors.append(f"dup_label:{lbl}")
            seen_labels.add(lbl)
            if not nm or nm.lower().startswith("speaker") or nm.lower() in ("you", "unknown", "host"):
                errors.append(f"bad_name:{nm}")
            if nm.lower() in seen_names:
                errors.append(f"dup_name:{nm}")
            seen_names.add(nm.lower())
            if not isinstance(conf, int) or not (0 <= conf <= 100):
                errors.append("bad_confidence")
        # Ground-truth check when synthetic corpus supplies expected_post_speakers / forbidden names.
        forbidden = {n.lower() for n in (meta.get("third_party_names") or []) if n}
        if meta.get("you_name"):
            forbidden.add(str(meta["you_name"]).lower())
        expected_map = meta.get("expected_post_speakers")
        for entry in obj["speakers"]:
            if not isinstance(entry, dict):
                continue
            lbl = str(entry.get("label") or "").strip()
            nm = str(entry.get("name") or "").strip()
            conf = int(entry.get("confidence") or 0)
            if conf >= 75 and nm.lower() in forbidden:
                errors.append(f"forbidden_name_assigned:{nm}")
            if isinstance(expected_map, dict) and conf >= 75:
                exp_nm = expected_map.get(lbl)
                if exp_nm is None or exp_nm.lower() != nm.lower():
                    errors.append(f"wrong_speaker_attribution:{lbl}={nm}")
        canonical = json.dumps(obj, ensure_ascii=False)
        return (canonical if not errors else None), errors

    if task in ("post_parts_merge", "synthesis_parts_merge"):
        try:
            obj = extract_json(cleaned)
        except Exception as exc:
            return None, [f"invalid_json:{exc}"]
        if not isinstance(obj, dict) or not isinstance(obj.get("same"), list):
            return None, ["missing_same_array"]
        return json.dumps(obj, ensure_ascii=False), []

    if task in ("post_map_meeting", "map_meeting", "map_meeting_26b"):
        try:
            obj = extract_json(cleaned)
        except Exception as exc:
            return None, [f"invalid_json:{exc}"]
        if not isinstance(obj, dict) or not all(k in obj for k in ("topics", "turn_topics", "ops")):
            return None, ["missing_map_keys"]
        return json.dumps(obj, ensure_ascii=False), []

    if task in ("post_ask", "ask"):
        if len(cleaned) < 15:
            errors.append("ask_too_short")
        if meta.get("must_cite") and not re.search(r"\[\d+\]", cleaned):
            errors.append("missing_citation")
        return (cleaned if not errors else None), errors

    if task.startswith("live_topic_prose"):
        try:
            obj = extract_json(cleaned)
        except Exception as exc:
            return None, [f"invalid_json:{exc}"]
        if not isinstance(obj, dict):
            return None, ["not_object"]
        mode = meta.get("mode", "")
        if mode in ("title", "title_only", "title_summary", "title_and_summary"):
            t = str(obj.get("title") or "").strip()
            if not t or len(t) > 80 or "&" in t or len(t.split()) > 6 or t.endswith((".", ":", ";")):
                errors.append("bad_topic_title")
        if mode in ("title_summary", "title_and_summary", "summary", "summary_only"):
            s = str(obj.get("summary") or "").strip()
            if not s or len(s) > 420 or not s.endswith((".", "!", "?")):
                errors.append("bad_topic_summary")
        return (json.dumps(obj, ensure_ascii=False) if not errors else None), errors

    return cleaned, []


def _cache_key(rec: dict[str, Any]) -> tuple[str, str, str, str]:
    return (
        str(rec["meeting_id"]),
        str(rec.get("item_id", "0")),
        str(rec["task"]),
        str(rec["prompt_sha256"]),
    )


def cmd_status(args: argparse.Namespace) -> None:
    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    cache_dir = Path(args.cache_dir)
    tasks = manifest.get("tasks", {})
    print(f"Prompt manifest: {args.manifest} ({len(tasks)} tasks)")
    print(f"{'Task':<26} {'Prompt SHA':<14} {'Cached (fresh)':>15} {'Cached (stale)':>15}")
    print("-" * 74)
    for task, info in sorted(tasks.items()):
        sha = info["prompt_sha256"]
        fresh = stale = 0
        for sub in ("gemma_e4b", "lightning"):
            p = cache_dir / sub / f"{task}.jsonl"
            for rec in load_jsonl(p):
                if rec.get("prompt_sha256") == sha:
                    fresh += 1
                else:
                    stale += 1
        print(f"{task:<26} {sha[:12]:<14} {fresh:>15} {stale:>15}")


def cmd_check_leaks(args: argparse.Namespace) -> None:
    errs = check_leaks(Path(args.corpus), Path(args.holdout))
    if errs:
        for e in errs:
            print(f"[LEAK] {e}", file=sys.stderr)
        raise SystemExit(1)
    print(f"OK: zero holdout collisions between {args.corpus} and {args.holdout}")


def cmd_fill_chat(args: argparse.Namespace) -> None:
    raw_requests = load_jsonl(Path(args.requests))
    requests = []
    for idx, r in enumerate(raw_requests):
        if args.task_filter and r.get("task") != args.task_filter:
            continue
        r = dict(r)
        r.setdefault("item_id", _item_id_for(r, idx))
        requests.append(r)
    out_path = Path(args.cache_file)
    rej_path = Path(args.rejected) if args.rejected else out_path.with_suffix(".rejected.jsonl")

    existing = load_jsonl(out_path)
    have = {_cache_key(r) for r in existing}
    todo = [r for r in requests if _cache_key(r) not in have]
    print(f"Cache {out_path}: {len(existing)} cached, {len(todo)} missing of {len(requests)} requests", flush=True)
    if not todo:
        return

    def _run_one(req: dict[str, Any]) -> tuple[dict[str, Any] | None, dict[str, Any] | None]:
        body = _req_body(req)
        sys_p = body.get("instructions") if "instructions" in body else body.get("system", "")
        usr_p = body.get("input") if "input" in body else body.get("user", "")
        schema = body.get("schema")
        max_tokens = int(body.get("max_tokens", 2048))
        thinking = bool(args.teacher_thinking or body.get("thinking"))

        last_errs: list[str] = []
        last_raw = ""
        for attempt in range(2):
            cur_usr = usr_p
            if attempt == 1:
                cur_usr = (
                    f"{usr_p}\n\nPREVIOUS DRAFT FAILED VALIDATION ({', '.join(last_errs)}). "
                    "Fix every listed issue strictly while following all rules above."
                )
            try:
                raw = chat_complete(
                    args.base_url,
                    args.model,
                    sys_p,
                    cur_usr,
                    api_key=args.api_key,
                    temperature=0.0,
                    max_tokens=max(max_tokens, 3072 if thinking else max_tokens),
                    schema=schema,
                    thinking=thinking,
                    timeout=args.timeout,
                )
            except Exception as exc:
                last_errs = [f"api_error:{exc}"]
                continue
            last_raw = raw
            cleaned, errs = validate_chat_output(req, raw)
            if cleaned is not None:
                return (
                    {
                        "meeting_id": req["meeting_id"],
                        "item_id": req.get("item_id", "0"),
                        "language": (req.get("meta") or {}).get("language") or req.get("language", "en"),
                        "task": req["task"],
                        "prompt_sha256": req["prompt_sha256"],
                        "teacher_model": args.teacher_name or args.model,
                        "thinking": bool(body.get("thinking", False)),
                        "messages": [
                            {"role": "system", "content": sys_p},
                            {"role": "user", "content": usr_p},
                            {"role": "assistant", "content": cleaned},
                        ],
                    },
                    None,
                )
            last_errs = errs
        return None, {
            "meeting_id": req["meeting_id"],
            "item_id": req.get("item_id", "0"),
            "task": req["task"],
            "prompt_sha256": req["prompt_sha256"],
            "errors": last_errs,
            "raw_preview": last_raw[:400],
        }

    out_path.parent.mkdir(parents=True, exist_ok=True)
    added = 0
    rejected = 0
    err_counts: Counter[str] = Counter()
    with (
        open(out_path, "a", encoding="utf-8") as fout,
        open(rej_path, "a", encoding="utf-8") as frej,
    ):
        with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
            futs = [pool.submit(_run_one, req) for req in todo]
            for idx, fut in enumerate(as_completed(futs), 1):
                ok_rec, bad_rec = fut.result()
                if ok_rec is not None:
                    fout.write(json.dumps(ok_rec, ensure_ascii=False) + "\n")
                    fout.flush()
                    added += 1
                elif bad_rec is not None:
                    frej.write(json.dumps(bad_rec, ensure_ascii=False) + "\n")
                    frej.flush()
                    rejected += 1
                    for e in bad_rec["errors"]:
                        err_counts[e.split(":")[0]] += 1
                if idx % 10 == 0 or idx == len(todo):
                    print(f"[{idx}/{len(todo)}] +{added} cached, {rejected} rejected", flush=True)
    print(f"Done: +{added} cached -> {out_path}; {rejected} rejected ({dict(err_counts)})")


def _decision_kind(task: str, qkey: str) -> str:
    if task == "live_alerts":
        return "alert_window"
    if task in ("live_sentiment", "live_sentiment_stance", "live_sentiment_role"):
        return "stance" if (task == "live_sentiment_stance" or qkey.startswith("stance")) else "role"
    if task == "live_coach":
        return qkey
    if task == "live_recall":
        return "recall"
    if task == "live_speaker_names":
        return "speaker_name"
    return task


def _item_id_for(req: dict[str, Any], idx: int) -> str:
    if req.get("item_id"):
        return str(req["item_id"])
    meta = req.get("meta") or {}
    if meta.get("passage"):
        return str(meta["passage"])
    if meta.get("passage_index") is not None:
        return f"p{int(meta['passage_index']) + 1}"
    if meta.get("mode"):
        return str(meta["mode"])
    return f"item_{idx}"


def cmd_fill_decision(args: argparse.Namespace) -> None:
    """Labels Rust-exported `/v1/systemone` requests with a strong open-weight teacher."""
    requests = load_jsonl(Path(args.requests))
    out_path = Path(args.cache_file)
    rej_path = Path(args.rejected) if args.rejected else out_path.with_suffix(".rejected.jsonl")

    # Flatten each multi-question request into per-question cache items.
    flat_items: list[dict[str, Any]] = []
    for r_idx, req in enumerate(requests):
        if args.task_filter and req.get("task") != args.task_filter:
            continue
        body = _req_body(req)
        state = body["state"]
        questions = body["questions"]
        base_item_id = _item_id_for(req, r_idx)
        for qkey, qobj in questions.items():
            item_id = f"{base_item_id}:{qkey}"
            flat_items.append(
                {
                    "meeting_id": req["meeting_id"],
                    "item_id": item_id,
                    "task": req["task"],
                    "prompt_sha256": req["prompt_sha256"],
                    "language": (req.get("meta") or {}).get("language") or req.get("language", "en"),
                    "qkey": qkey,
                    "qkind": _decision_kind(req["task"], qkey),
                    "state": state,
                    "question": qobj,
                }
            )

    existing = load_jsonl(out_path)
    have = {_cache_key(r) for r in existing}
    todo = [r for r in flat_items if _cache_key(r) not in have]
    print(
        f"Decision cache {out_path}: {len(existing)} cached, {len(todo)} missing of {len(flat_items)} questions",
        flush=True,
    )
    if not todo:
        return

    sys_prompt = (
        "You are an expert meeting analyst creating calibrated training labels for a compact decision model. "
        "Read the conversation state and the question carefully, follow every attribution/condition rule strictly, "
        "and reply with JSON only: {\"reason\": \"brief 1-sentence justification\", \"answer\": \"<exact option key>\", \"confidence\": 0.50..0.98}."
    )

    def _run_one(item: dict[str, Any]) -> tuple[dict[str, Any] | None, dict[str, Any] | None]:
        prompt, option_keys, _labels, qtype = render_systemone_prompt(item["state"], item["question"])
        _, options = normalize_options(item["question"])
        opt_lines = []
        for opt in options:
            desc = opt["description"] or ("the statement holds" if opt["key"] == "true" else "it does not")
            opt_lines.append(f"- {opt['key']}: {desc}")
        instr = item["question"].get("instructions") or "Answer the question."
        user_prompt = (
            f"STATE:\n{item['state']}\n\n"
            f"QUESTION:\n{instr}\n\n"
            f"OPTIONS:\n" + "\n".join(opt_lines)
        )
        schema = {
            "type": "object",
            "properties": {
                "reason": {"type": "string", "maxLength": 220},
                "answer": {"type": "string", "enum": option_keys},
                "confidence": {"type": "number", "minimum": 0.5, "maximum": 0.99},
            },
            "required": ["reason", "answer", "confidence"],
            "additionalProperties": False,
        }
        last_err = ""
        for attempt in range(2):
            cur_usr = user_prompt if attempt == 0 else f"{user_prompt}\n\nPrevious attempt failed ({last_err}). Choose strictly from {option_keys}."
            try:
                raw = chat_complete(
                    args.base_url,
                    args.model,
                    sys_prompt,
                    cur_usr,
                    api_key=args.api_key,
                    temperature=0.0,
                    max_tokens=1024 if args.teacher_thinking else 256,
                    schema=schema,
                    thinking=bool(args.teacher_thinking),
                    timeout=args.timeout,
                )
                cleaned = re.sub(r"<think>.*?</think>", "", raw, flags=re.S).strip()
                obj = extract_json(cleaned)
                ans = str(obj.get("answer", "")).strip()
                if ans not in option_keys:
                    last_err = f"bad_answer:{ans}"
                    continue
                conf = float(obj.get("confidence", 0.88))
                conf = max(0.55, min(0.98, conf))
                t_idx = option_keys.index(ans)
                n_opts = len(option_keys)
                rest = (1.0 - conf) / max(1, n_opts - 1)
                teacher_probs = [round(conf if i == t_idx else rest, 4) for i in range(n_opts)]
                return (
                    {
                        "meeting_id": item["meeting_id"],
                        "item_id": item["item_id"],
                        "task": item["task"],
                        "question_key": item["qkey"],
                        "question_kind": item["qkind"],
                        "prompt_sha256": item["prompt_sha256"],
                        "teacher_model": args.teacher_name or args.model,
                        "language": item["language"],
                        "state": item["state"],
                        "prompt": prompt,
                        "option_keys": option_keys,
                        "target_index": t_idx,
                        "target_key": ans,
                        "teacher_probs": teacher_probs,
                        "qtype": qtype,
                        "reason": str(obj.get("reason", ""))[:220],
                    },
                    None,
                )
            except Exception as exc:
                last_err = f"err:{exc}"
        return None, {
            "meeting_id": item["meeting_id"],
            "item_id": item["item_id"],
            "task": item["task"],
            "prompt_sha256": item["prompt_sha256"],
            "error": last_err,
        }

    out_path.parent.mkdir(parents=True, exist_ok=True)
    added = rejected = 0
    with (
        open(out_path, "a", encoding="utf-8") as fout,
        open(rej_path, "a", encoding="utf-8") as frej,
    ):
        with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
            futs = [pool.submit(_run_one, it) for it in todo]
            for idx, fut in enumerate(as_completed(futs), 1):
                ok_rec, bad_rec = fut.result()
                if ok_rec is not None:
                    fout.write(json.dumps(ok_rec, ensure_ascii=False) + "\n")
                    fout.flush()
                    added += 1
                elif bad_rec is not None:
                    frej.write(json.dumps(bad_rec, ensure_ascii=False) + "\n")
                    frej.flush()
                    rejected += 1
                if idx % 25 == 0 or idx == len(todo):
                    print(f"[{idx}/{len(todo)}] +{added} cached, {rejected} rejected", flush=True)
    print(f"Done: +{added} cached -> {out_path}; {rejected} rejected")


def cmd_scan(args: argparse.Namespace) -> None:
    """Scans a cache directory before public upload for secrets, local paths, machine names, and eval leaks."""
    cache_dir = Path(args.cache_dir)
    holdout_path = Path(args.holdout)
    holdout = json.loads(holdout_path.read_text(encoding="utf-8")) if holdout_path.exists() else {}
    blocked_ids = set(holdout.get("meeting_ids", []))
    blocked_hashes = set(holdout.get("transcript_sha256", []))

    # Build 8-gram index from local eval fixtures so no eval text leaks into training.
    eval_ngrams: set[str] = set()
    for fx_str in (args.eval_fixtures or []):
        fx = Path(fx_str)
        if not fx.exists():
            continue
        data = json.loads(fx.read_text(encoding="utf-8"))
        items = data if isinstance(data, list) else [data]
        for item in items:
            for p in (item.get("passages") or item.get("turns") or []):
                words = re.findall(r"[a-zæøå0-9]+", str(p.get("text", "")).lower())
                for i in range(max(0, len(words) - 7)):
                    eval_ngrams.add(" ".join(words[i : i + 8]))

    secret_patterns = [
        ("hf_token", re.compile(r"\bhf_[A-Za-z0-9]{16,}\b")),
        ("gh_token", re.compile(r"\b(?:ghp|gho|github_pat)_[A-Za-z0-9_]{16,}\b")),
        ("openai_key", re.compile(r"\bsk-[A-Za-z0-9_-]{20,}\b")),
        ("local_path", re.compile(r"(?:/Users/[A-Za-z0-9._-]+/|/home/[A-Za-z0-9._-]+/|C:\\\\Users\\\\)")),
    ]
    user_token = os.environ.get("USER", "").strip()
    if user_token and len(user_token) >= 3:
        secret_patterns.append(("machine_user", re.compile(rf"\b{re.escape(user_token)}\b")))

    issues: list[str] = []
    files_scanned = 0
    for p in sorted(cache_dir.rglob("*")):
        if not p.is_file() or p.name.endswith(".rejected.jsonl"):
            continue
        if p.suffix not in (".jsonl", ".json", ".md", ".txt"):
            continue
        files_scanned += 1
        text = p.read_text(encoding="utf-8", errors="replace")
        for pname, pat in secret_patterns:
            m = pat.search(text)
            if m:
                issues.append(f"{p.relative_to(cache_dir)}: matched {pname} ({m.group(0)[:24]!r})")
        if p.suffix == ".jsonl":
            for ln, line in enumerate(text.splitlines(), 1):
                if not line.strip():
                    continue
                rec = json.loads(line)
                mid = str(rec.get("id") or rec.get("meeting_id") or "")
                if mid in blocked_ids:
                    issues.append(f"{p.relative_to(cache_dir)}:{ln}: blocked eval meeting_id {mid}")
                if "passages" in rec or "turns" in rec:
                    h = normalize_transcript_hash(rec)
                    if h in blocked_hashes:
                        issues.append(f"{p.relative_to(cache_dir)}:{ln}: blocked transcript hash {mid}")
                    for psg in (rec.get("passages") or rec.get("turns") or []):
                        words = re.findall(r"[a-zæøå0-9]+", str(psg.get("text", "")).lower())
                        for i in range(max(0, len(words) - 7)):
                            ng = " ".join(words[i : i + 8])
                            if ng in eval_ngrams:
                                issues.append(f"{p.relative_to(cache_dir)}:{ln}: eval 8-gram overlap ({ng!r})")
                                break

    if issues:
        for iss in issues[:50]:
            print(f"[SCAN FAIL] {iss}", file=sys.stderr)
        print(f"Total scan issues: {len(issues)}", file=sys.stderr)
        raise SystemExit(1)
    print(f"SCAN OK: {files_scanned} files clean (zero secrets, local paths, machine usernames, or eval leaks)")


def cmd_pull(args: argparse.Namespace) -> None:
    from huggingface_hub import snapshot_download

    snapshot_download(
        repo_id=args.repo,
        repo_type="dataset",
        local_dir=args.out_dir,
    )
    print(f"Pulled {args.repo} -> {args.out_dir}")


def cmd_push(args: argparse.Namespace) -> None:
    from huggingface_hub import HfApi

    api = HfApi()
    api.create_repo(repo_id=args.repo, repo_type="dataset", private=args.private, exist_ok=True)
    api.upload_folder(
        repo_id=args.repo,
        repo_type="dataset",
        folder_path=args.cache_dir,
        commit_message=args.message,
    )
    print(f"Pushed {args.cache_dir} -> https://huggingface.co/datasets/{args.repo}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_st = sub.add_parser("status")
    p_st.add_argument("--manifest", default="crates/attune-agents/prompt_manifest.json")
    p_st.add_argument("--cache-dir", required=True)
    p_st.set_defaults(func=cmd_status)

    p_lk = sub.add_parser("check-leaks")
    p_lk.add_argument("--corpus", required=True)
    p_lk.add_argument("--holdout", required=True)
    p_lk.set_defaults(func=cmd_check_leaks)

    p_fc = sub.add_parser("fill-chat")
    p_fc.add_argument("--requests", required=True)
    p_fc.add_argument("--cache-file", required=True)
    p_fc.add_argument("--rejected", default="")
    p_fc.add_argument("--task-filter", default="")
    p_fc.add_argument("--base-url", required=True)
    p_fc.add_argument("--model", required=True)
    p_fc.add_argument("--teacher-name", default="")
    p_fc.add_argument("--api-key", default=os.environ.get("OPENAI_API_KEY", "EMPTY"))
    p_fc.add_argument("--teacher-thinking", action="store_true")
    p_fc.add_argument("--workers", type=int, default=2)
    p_fc.add_argument("--timeout", type=int, default=300)
    p_fc.set_defaults(func=cmd_fill_chat)

    p_fd = sub.add_parser("fill-decision")
    p_fd.add_argument("--requests", required=True)
    p_fd.add_argument("--cache-file", required=True)
    p_fd.add_argument("--rejected", default="")
    p_fd.add_argument("--task-filter", default="")
    p_fd.add_argument("--base-url", required=True)
    p_fd.add_argument("--model", required=True)
    p_fd.add_argument("--teacher-name", default="")
    p_fd.add_argument("--api-key", default=os.environ.get("OPENAI_API_KEY", "EMPTY"))
    p_fd.add_argument("--teacher-thinking", action="store_true")
    p_fd.add_argument("--workers", type=int, default=4)
    p_fd.add_argument("--timeout", type=int, default=300)
    p_fd.set_defaults(func=cmd_fill_decision)

    p_sc = sub.add_parser("scan")
    p_sc.add_argument("--cache-dir", required=True)
    p_sc.add_argument("--holdout", default="bench/finetune/eval/eval_holdout.json")
    p_sc.add_argument(
        "--eval-fixtures",
        nargs="*",
        default=[
            "bench/finetune/eval/en-4spk-names-coach.json",
            "bench/finetune/eval/da-team-sync-names.json",
            "bench/finetune/eval/post_speaker_names_16.json",
            "crates/attune-agents/tests/fixtures/sales-call.json",
            "crates/attune-agents/tests/fixtures/gitlab-key-review.json",
        ],
    )
    p_sc.set_defaults(func=cmd_scan)

    p_pl = sub.add_parser("pull")
    p_pl.add_argument("--repo", default="cfl4g/attune-finetune-data")
    p_pl.add_argument("--out-dir", required=True)
    p_pl.set_defaults(func=cmd_pull)

    p_ps = sub.add_parser("push")
    p_ps.add_argument("--repo", default="cfl4g/attune-finetune-data")
    p_ps.add_argument("--cache-dir", required=True)
    p_ps.add_argument("--private", action="store_true")
    p_ps.add_argument("--message", default="Update Attune teacher cache")
    p_ps.set_defaults(func=cmd_push)

    args = ap.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
