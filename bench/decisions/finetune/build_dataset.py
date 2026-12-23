#!/usr/bin/env python3
"""Builds training/validation JSONL datasets for H2O-Lightning-4B Track A LoRA.

Subcommands:
  flatten         Convert captured `bench/decisions/suite/*.json` files into
                  per-question training JSONL records (with meeting-level
                  train/val splitting and alert-window augmentation).
  synth-meetings  Generate synthetic EN + DA meetings and per-question decision
                  records using a teacher OpenAI-compatible LLM endpoint.
  teacher-label   Attach calibrated soft probability targets (`teacher_probs`)
                  to JSONL records using a strong teacher model on Colab.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import random
import re
import sys
import urllib.request
from pathlib import Path
from typing import Any

from prompt import render_systemone_prompt

ROOT = Path(__file__).resolve().parents[3]
COMMON_DIR = ROOT / "bench" / "finetune" / "common"
if str(COMMON_DIR) not in sys.path:
    sys.path.insert(0, str(COMMON_DIR))

from rust_prompts import export_for_meetings  # noqa: E402

# Meeting archetypes for synthetic EN + DA generation covering Attune's types
# and common failure modes (topic shifts, parked items, unanswered questions,
# re-fired alerts, long monologues, Danish/English code-switching).
SYNTH_SCENARIOS: list[dict[str, Any]] = [
    {
        "language": "en",
        "language_name": "English",
        "type": "Sales call",
        "alert_rules": [
            "the prospect asks about price, a discount or contract terms",
            "the prospect says they need to involve someone else to decide",
            "someone says they will check something and come back to the others",
        ],
        "scenarios": [
            "B2B SaaS payroll migration with multi-currency objections and CFO sign-off",
            "Enterprise cloud security renewal with SOC2 questionnaire and volume discount ask",
            "Logistics ERP demo where ops lead worries about onboarding time and legacy SAP sync",
            "Analytics platform discovery call with a parked data-residency question and pilot scope",
        ],
    },
    {
        "language": "da",
        "language_name": "Danish",
        "type": "Sales call",
        "alert_rules": [
            "kunden spørger om pris, rabat eller kontraktvilkår",
            "kunden siger, at en anden skal inddrages i beslutningen",
            "nogen siger, at de vil undersøge noget og vende tilbage",
        ],
        "scenarios": [
            "Salgsmøde om faktureringssystem til dansk produktionsvirksomhed med e-conomic integration",
            "Opfølgning på it-sikkerhedspakke med NIS2-krav, prisforhandling og godkendelse fra bestyrelsen",
            "Demo af tidsregistrering til rådgivningsfirma med spørgsmål om GDPR og opstartstid",
            "Fornyelse af cloud-aftale med diskussion om bindingstid, support-SLA og dansk databehandleraftale",
        ],
    },
    {
        "language": "en",
        "language_name": "English",
        "type": "Team sync",
        "alert_rules": [
            "someone raises a blocker or delivery risk",
            "a deadline or scope change is proposed",
            "someone commits to a follow-up action item",
        ],
        "scenarios": [
            "Weekly engineering sprint sync with a flaky CI blocker and scope cut for Friday release",
            "Product + design review debating two onboarding flows, parking mobile layout for next week",
            "Incident postmortem follow-up assigning database migration and alerting tasks",
            "Quarterly roadmap planning with disagreement on hiring vs contractor budget",
        ],
    },
    {
        "language": "da",
        "language_name": "Danish",
        "type": "Team sync",
        "alert_rules": [
            "nogen nævner en blokering eller risiko for tidsplanen",
            "en deadline eller et scope foreslås ændret",
            "nogen påtager sig en opgave efter mødet",
        ],
        "scenarios": [
            "Ugentligt udviklingsmøde om ny mobilapp, forsinket API-integration og testplan",
            "Projektmøde om lancering af dansk kundeserviceportal med uenighed om bemanding",
            "Arkitekturmøde om dataplatform hvor sikkerhedsgennemgang udskydes til næste uge",
            "Statusmøde i ledelsesgruppen om budget, rekruttering og kundeleverancer i Q4",
        ],
    },
    {
        "language": "en",
        "language_name": "English",
        "type": "Client review",
        "alert_rules": [
            "the client expresses frustration with delivery speed or quality",
            "someone asks about SLA credits, scope creep, or billing",
            "someone commits to sending a document or follow-up",
        ],
        "scenarios": [
            "Quarterly business review with an enterprise retail client unhappy about dashboard latency",
            "Implementation check-in where client IT lead pushes back on SSO migration timeline",
            "Security compliance review discussing penetration test findings and audit deadline",
            "Renewal prep call where procurement asks for multi-year price lock and extra seats",
        ],
    },
    {
        "language": "da",
        "language_name": "Danish",
        "type": "Client review",
        "alert_rules": [
            "kunden udtrykker frustration over leveringstid eller kvalitet",
            "nogen spørger om SLA, merarbejde eller fakturering",
            "nogen lover at sende et dokument eller en opfølgning",
        ],
        "scenarios": [
            "Kvartalsmøde med dansk logistikkunde der er frustreret over fejl i ordreintegrationen",
            "Driftsstatus med offentlig kunde om oppetid, beredskabsplan og næste opgradering",
            "Sikkerhedsgennemgang med revisionschef om ISO 27001-afvigelser og tidsfrist",
            "Kontraktgennemgang med indkøbschef om licensmodel, supportniveau og forlængelse",
        ],
    },
    {
        "language": "en",
        "language_name": "English",
        "type": "1:1",
        "alert_rules": [
            "someone raises workload burnout or a team conflict",
            "a career goal, promotion, or role change is discussed",
            "someone asks for manager support or escalation",
        ],
        "scenarios": [
            "Engineering manager 1:1 with a senior developer feeling stretched across two projects",
            "Product lead 1:1 discussing ownership of a new enterprise launch and hiring help",
            "Design manager 1:1 working through conflicting stakeholder feedback and priorities",
            "Sales rep 1:1 reviewing stalled pipeline deals and asking for executive sponsorship",
        ],
    },
    {
        "language": "da",
        "language_name": "Danish",
        "type": "1:1",
        "alert_rules": [
            "nogen nævner travlhed, arbejdspres eller samarbejdsudfordringer",
            "karriereudvikling, rolle eller ansvar diskuteres",
            "nogen beder om opbakning eller eskalering fra lederen",
        ],
        "scenarios": [
            "1:1 mellem teamleder og seniorudvikler om arbejdspres og uklare prioriteter",
            "1:1 om overgang til tech lead-rolle, oplæring af nye kolleger og forventninger",
            "1:1 med projektleder der er bekymret for samarbejdet med ekstern leverandør",
            "1:1 med kundechef om svære forhandlinger og behov for ledelsesopbakning",
        ],
    },
]

def _chat_json(
    base_url: str,
    model: str,
    system: str,
    user: str,
    api_key: str = "EMPTY",
    temperature: float = 0.7,
    max_tokens: int = 3072,
    timeout: int = 180,
) -> str:
    url = base_url.rstrip("/") + "/chat/completions"
    payload = {
        "model": model,
        "temperature": temperature,
        "max_tokens": max_tokens,
        "reasoning_effort": "none",
        "chat_template_kwargs": {"enable_thinking": False},
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    }
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {api_key}",
        },
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.load(resp)
    return data["choices"][0]["message"]["content"]


def _extract_json_block(text: str) -> Any:
    text = text.strip()
    # Strip optional <think>...</think> blocks from reasoning models.
    text = re.sub(r"<think>.*?</think>", "", text, flags=re.S).strip()
    fence = re.search(r"```(?:json)?\s*(\{.*?\}|\[.*?\])\s*```", text, flags=re.S)
    if fence:
        return json.loads(fence.group(1))
    start = min((i for i in (text.find("{"), text.find("[")) if i != -1), default=-1)
    if start == -1:
        raise ValueError(f"no JSON object found in model output: {text[:200]!r}")
    return json.loads(text[start:])


def _export_alert_windows_for_suite(
    meeting: dict[str, Any],
    passages: list[dict[str, Any]],
    cases: list[dict[str, Any]],
) -> dict[tuple[int, int], tuple[str, dict[str, Any], str]]:
    """Builds exact `alerts.rs` compact-window requests via Rust `export-prompts`."""
    # Recover rule texts from the suite's alert_* questions (preserving order).
    rules_by_idx: dict[int, str] = {}
    for case in cases:
        for qkey, qspec in case.get("questions", {}).items():
            if not qkey.startswith("alert_"):
                continue
            try:
                r_idx = int(qkey.split("_", 1)[1])
            except ValueError:
                continue
            if r_idx in rules_by_idx:
                continue
            instr = str(qspec.get("instructions") or "")
            m = re.search(r"meet this condition:\s*(.+?)\?\s*$", instr)
            if m:
                rules_by_idx[r_idx] = m.group(1).strip()
    if not rules_by_idx:
        return {}
    alert_rules = [rules_by_idx[i] for i in sorted(rules_by_idx)]
    canonical = {
        "id": meeting["id"],
        "language": meeting.get("language", "en"),
        "type": meeting.get("type", "General"),
        "passages": [
            {
                "turn": i + 1,
                "start_s": float(p.get("start_s", i * 5.0)),
                "end_s": float(p.get("end_s", i * 5.0 + 4.0)),
                "speaker": p.get("speaker", "Speaker 1"),
                "text": p["text"],
            }
            for i, p in enumerate(passages)
        ],
        "alert_rules": alert_rules,
    }
    exported = export_for_meetings([canonical], tasks=["live_alerts"])
    out: dict[tuple[int, int], tuple[str, dict[str, Any], str]] = {}
    for rec in exported:
        p_idx = int(rec.get("meta", {}).get("passage_index", -1))
        state = rec["state"]
        sha = rec["prompt_sha256"]
        for qkey, qspec in rec["questions"].items():
            if qkey.startswith("q"):
                try:
                    r_idx = int(qkey[1:]) - 1
                except ValueError:
                    continue
                out[(p_idx, r_idx)] = (state, qspec, sha)
    return out


def flatten_suite(suite_path: Path, add_alert_windows: bool = True) -> list[dict[str, Any]]:
    """Flattens one captured decision suite into per-question training records."""
    suite = json.load(open(suite_path, encoding="utf-8"))
    meeting = suite["meeting"]
    passages = suite.get("passages", [])
    cases = suite["cases"]
    alert_windows = (
        _export_alert_windows_for_suite(meeting, passages, cases)
        if add_alert_windows and passages
        else {}
    )
    records: list[dict[str, Any]] = []

    for case in cases:
        state = case["state"]
        expected_map = case.get("expected", {})
        for qkey, question in case["questions"].items():
            exp = expected_map.get(qkey)
            if not exp or "want" not in exp:
                continue
            prompt, option_keys, label_texts, qtype = render_systemone_prompt(state, question)
            want = str(exp["want"])
            if want not in option_keys:
                continue
            rec = {
                "meeting_id": meeting["id"],
                "language": meeting.get("language", "en"),
                "meeting_type": meeting.get("type", "Meeting"),
                "passage": case["passage"],
                "question_key": qkey,
                "question_kind": exp.get("kind", qkey),
                "qtype": qtype,
                "state": state,
                "question": question,
                "option_keys": option_keys,
                "label_texts": label_texts,
                "prompt": prompt,
                "target_key": want,
                "target_index": option_keys.index(want),
                "source": str(suite_path.name),
            }
            records.append(rec)

            # Also emit the compact alert-worker context window (from Rust `alerts.rs`)
            # so LoRA trains on both full map state and compact alert state.
            if add_alert_windows and exp.get("kind") == "alert" and "rule" in exp:
                win = alert_windows.get((case["index"], int(exp["rule"])))
                if win is not None:
                    compact_state, q_win, sha = win
                    p2, keys2, labels2, qt2 = render_systemone_prompt(compact_state, q_win)
                    if want in keys2:
                        records.append(
                            {
                                **rec,
                                "state": compact_state,
                                "question": q_win,
                                "prompt": p2,
                                "option_keys": keys2,
                                "label_texts": labels2,
                                "qtype": qt2,
                                "target_index": keys2.index(want),
                                "question_kind": "alert_window",
                                "prompt_sha256": sha,
                            }
                        )
    return records


def cmd_flatten(args: argparse.Namespace) -> None:
    all_records: list[dict[str, Any]] = []
    for path_str in args.suites:
        all_records.extend(flatten_suite(Path(path_str), add_alert_windows=not args.no_alert_windows))

    if not all_records:
        raise SystemExit("No labeled records found in input suites.")

    # Meeting-level split so passages from one meeting never leak across train/val.
    held_out = set(args.val_meetings or [])
    meetings = sorted({r["meeting_id"] for r in all_records})
    if not held_out and args.val_ratio > 0 and len(meetings) > 1:
        rng = random.Random(args.seed)
        shuffled = list(meetings)
        rng.shuffle(shuffled)
        n_val = max(1, int(round(len(shuffled) * args.val_ratio)))
        held_out = set(shuffled[:n_val])

    train_recs = [r for r in all_records if r["meeting_id"] not in held_out]
    val_recs = [r for r in all_records if r["meeting_id"] in held_out]

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    with open(out_dir / "train.jsonl", "w", encoding="utf-8") as f:
        for r in train_recs:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    with open(out_dir / "val.jsonl", "w", encoding="utf-8") as f:
        for r in val_recs:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")

    print(
        f"Wrote {len(train_recs)} train ({len(meetings) - len(held_out)} meetings) "
        f"and {len(val_recs)} val ({len(held_out)} meetings) records to {out_dir}"
    )


def _synth_one_meeting(
    base_url: str,
    model: str,
    api_key: str,
    group: dict[str, Any],
    scenario: str,
    meeting_num: int,
) -> list[dict[str, Any]]:
    lang = group["language"]
    lang_name = group["language_name"]
    mtype = group["type"]
    rules = group["alert_rules"]

    system = (
        "You generate realistic multi-speaker meeting transcripts with exact per-passage "
        "annotations for training a local meeting decision model. Output valid JSON only."
    )
    user = f"""Create a realistic {lang_name} {mtype} transcript about: {scenario}.
Write 14 to 18 natural passages (speakers: Speaker 1, Speaker 2, Speaker 3) in {lang_name}.
Give each speaker a realistic first name in `speaker_names` (e.g., {"Søren, Mette, Freja" if lang == "da" else "Sarah, Marcus, Elena"}) and naturally have speakers mention at least 2 of those names via introductions or handoffs (e.g., {"'Hej, jeg hedder Søren', 'Over til Mette', 'Tak, Freja'" if lang == "da" else "'Hi, I'm Sarah', 'Over to Marcus', 'Thanks, Elena'"}).
Include:
- 3 agenda items (A1, A2, A3), where at least one is discussed & finished, one is only discussed, and one is parked or deferred.
- At least 1 unanswered question, 1 parked item or disagreement, and 1 later passage that closes an earlier open item.
- At least 1 clear decision, 1 action item with an owner, and 1 wrap-up passage.
- A natural variety of speaker stances across passages (`neutral`, `supportive`, `curious`, `uncertain`, `skeptical`, `concerned`, `frustrated`).
- Passages that naturally trigger (and passages that almost-but-do-not trigger) these alert rules:
  0: {rules[0]}
  1: {rules[1]}
  2: {rules[2]}
- Include 2 short backchannel passages (2-4 words) and 1 longer monologue (40-80 words).
- Include 2 `recall_pairs`: each links a passage alias that asks a question or references a past decision/policy to 1 truly relevant excerpt from a past meeting/doc (`relevant: true`) and 2 hard-negative distractors sharing keywords (`relevant: false`).

Return a single JSON object with this exact schema:
{{
  "speaker_names": {{
    "Speaker 1": "FirstName1",
    "Speaker 2": "FirstName2",
    "Speaker 3": "FirstName3"
  }},
  "agenda": [
    {{"id": "A1", "topic": "...", "done_when": "..."}},
    {{"id": "A2", "topic": "...", "done_when": "..."}},
    {{"id": "A3", "topic": "...", "done_when": "..."}}
  ],
  "passages": [
    {{
      "alias": "p1",
      "speaker": "Speaker 1",
      "text": "...",
      "topic_action": "new" | "continue" | "none",
      "topic_title": "2-5 word descriptive topic title if topic_action == new else null",
      "topic_distractors": ["narrow word", "vague filler title"] if topic_action == new else [],
      "loop": "none" | "question" | "disagreement" | "parked",
      "loop_label": "short summary if loop != none else null",
      "closes_alias": "pX if this passage resolves an earlier open loop else null",
      "agenda": "A1" | "A2" | "A3" | "none",
      "agenda_done": ["A1"] or [],
      "decision": true | false,
      "action": true | false,
      "owner": "S1" | "S2" | "S3" | "nobody",
      "wrap_up": true | false,
      "stance": "neutral" | "supportive" | "curious" | "uncertain" | "skeptical" | "concerned" | "frustrated",
      "alerts": [false, false, false]
    }}
  ],
  "recall_pairs": [
    {{
      "alias": "p5",
      "candidates": [
        {{"source_title": "Past Meeting or SOP Title", "excerpt": "...", "relevant": true}},
        {{"source_title": "Other Doc Title", "excerpt": "...", "relevant": false}},
        {{"source_title": "Another Meeting Title", "excerpt": "...", "relevant": false}}
      ]
    }}
  ]
}}"""

    raw = _chat_json(base_url, model, system, user, api_key=api_key, temperature=0.8, max_tokens=4096)
    data = _extract_json_block(raw)
    agenda = data["agenda"]
    passages = data["passages"]
    speaker_names: dict[str, str] = data.get("speaker_names") or {}
    recall_pairs: list[dict[str, Any]] = data.get("recall_pairs") or []
    meeting_id = f"synth-{lang}-{meeting_num:04d}"

    canonical = {
        "id": meeting_id,
        "language": lang,
        "type": mtype,
        "speakers": speaker_names,
        "agenda": agenda,
        "alert_rules": rules,
        "passages": [
            {
                "turn": idx + 1,
                "alias": p.get("alias") or f"p{idx + 1}",
                "start_s": round(2.0 + idx * 8.0, 1),
                "speaker": p.get("speaker", "Speaker 1"),
                "text": p["text"].strip(),
            }
            for idx, p in enumerate(passages)
            if p.get("text", "").strip()
        ],
        "recall_pairs": recall_pairs,
    }

    exported = export_for_meetings(
        [canonical],
        tasks=[
            "live_map_topic",
            "live_map_loop",
            "live_map_closes",
            "live_map_agenda",
            "live_map_outcomes",
            "live_alerts",
            "live_sentiment_stance",
            "live_sentiment_role",
            "live_speaker_names",
            "live_recall",
        ],
    )

    # Index synthetic gold annotations so we attach targets to Rust-exported requests.
    passages_clean = [p for p in passages if p.get("text", "").strip()]
    alias_to_recall: dict[str, list[bool]] = {}
    for rp in recall_pairs:
        rp_alias = str(rp.get("alias") or "")
        alias_to_recall[rp_alias] = [bool(c.get("relevant")) for c in (rp.get("candidates") or [])]
    # Map speaker_id ("s0", "s1", ...) -> true lowercase name
    speaker_id_to_name: dict[str, str] = {}
    for spk_label, nm in speaker_names.items():
        m = re.search(r"(\d+)$", spk_label)
        if m and str(nm).strip():
            speaker_id_to_name[f"s{int(m.group(1)) - 1}"] = str(nm).strip().lower()

    records: list[dict[str, Any]] = []
    for exp_rec in exported:
        task = exp_rec["task"]
        state = exp_rec["state"]
        meta = exp_rec.get("meta") or {}
        sha = exp_rec["prompt_sha256"]
        p_idx = meta.get("passage_index")
        p_ann = passages_clean[p_idx] if isinstance(p_idx, int) and 0 <= p_idx < len(passages_clean) else None
        p_alias = str(meta.get("passage") or (f"p{p_idx + 1}" if isinstance(p_idx, int) else "p1"))

        for qkey, question in exp_rec["questions"].items():
            prompt, option_keys, label_texts, qtype = render_systemone_prompt(state, question)
            want: str | None = None
            qkind = task

            if task == "live_map_topic" and p_ann is not None:
                act = str(p_ann.get("topic_action") or "none")
                if act in option_keys:
                    want = act
                elif act == "continue":
                    t_opts = [k for k in option_keys if k not in ("new", "none")]
                    want = t_opts[0] if t_opts else None
            elif task == "live_map_loop" and qkey == "loop" and p_ann is not None:
                want = str(p_ann.get("loop", "none"))
            elif task == "live_map_agenda" and p_ann is not None:
                if qkey == "agenda":
                    want = str(p_ann.get("agenda", "none"))
                elif qkey.startswith("done_"):
                    aid = qkey.removeprefix("done_")
                    want = "true" if aid in set(p_ann.get("agenda_done") or []) else "false"
            elif task == "live_map_outcomes" and p_ann is not None:
                if qkey == "decision":
                    want = "true" if p_ann.get("decision") else "false"
                elif qkey == "action":
                    want = "true" if p_ann.get("action") else "false"
                elif qkey == "wrap_up":
                    want = "true" if p_ann.get("wrap_up") else "false"
                elif qkey == "owner":
                    want = str(p_ann.get("owner") or "nobody")
            elif task == "live_alerts" and p_ann is not None and qkey.startswith("q"):
                r_idx = int(qkey[1:]) - 1
                alerts_arr = p_ann.get("alerts") or []
                want = "true" if (0 <= r_idx < len(alerts_arr) and alerts_arr[r_idx]) else "false"
                qkind = "alert_window"
            elif task == "live_sentiment_stance" and p_ann is not None:
                want = str(p_ann.get("stance") or "neutral").strip().lower()
            elif task == "live_speaker_names":
                cands = meta.get("candidates") or []
                m = re.match(r"^n(\d+)$", qkey)
                if m:
                    ci = int(m.group(1))
                    if 0 <= ci < len(cands):
                        cand_lower = cands[ci].lower()
                        matched_skey = next(
                            (sk for sk, nm in speaker_id_to_name.items() if nm == cand_lower),
                            "none",
                        )
                        want = matched_skey if matched_skey in option_keys else "none"
            elif task == "live_recall" and qkey.startswith("c"):
                rels = alias_to_recall.get(p_alias) or []
                ci = int(qkey[1:])
                if 0 <= ci < len(rels):
                    want = "true" if rels[ci] else "false"

            if want is None or want not in option_keys:
                continue
            records.append(
                {
                    "meeting_id": meeting_id,
                    "language": lang,
                    "meeting_type": mtype,
                    "passage": p_alias,
                    "question_key": qkey,
                    "question_kind": qkind,
                    "qtype": qtype,
                    "state": state,
                    "question": question,
                    "option_keys": option_keys,
                    "label_texts": label_texts,
                    "prompt": prompt,
                    "target_key": want,
                    "target_index": option_keys.index(want),
                    "prompt_sha256": sha,
                    "source": "synthetic",
                }
            )

    return records


def cmd_synth(args: argparse.Namespace) -> None:
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    rng = random.Random(args.seed)
    total = 0
    with open(out_path, "w", encoding="utf-8") as f:
        for i in range(args.count):
            group = SYNTH_SCENARIOS[i % len(SYNTH_SCENARIOS)]
            scenario = rng.choice(group["scenarios"])
            try:
                recs = _synth_one_meeting(
                    args.base_url, args.model, args.api_key, group, scenario, i + 1
                )
            except Exception as exc:
                print(f"[warn] meeting {i + 1} failed: {exc}", file=sys.stderr)
                continue
            for r in recs:
                f.write(json.dumps(r, ensure_ascii=False) + "\n")
            total += len(recs)
            print(f"[{i + 1}/{args.count}] synth-{group['language']}-{i + 1:04d}: {len(recs)} records")
    print(f"Wrote {total} synthetic records to {out_path}")


def cmd_teacher_label(args: argparse.Namespace) -> None:
    """Attaches calibrated soft probability distributions from a teacher LLM."""
    in_path = Path(args.input)
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    system = (
        "You are a calibrated probability estimator for meeting analysis. "
        "Given a meeting state, a question, and candidate options, assign a probability "
        "to every option key summing to 1.0. Output ONLY a JSON object mapping each option "
        "key to its probability (e.g. {\"true\": 0.85, \"false\": 0.15})."
    )
    n_ok = 0
    with open(in_path, encoding="utf-8") as fin, open(out_path, "w", encoding="utf-8") as fout:
        for line_no, line in enumerate(fin, 1):
            rec = json.loads(line)
            opt_keys = rec["option_keys"]
            user = (
                f"STATE:\n{rec['state']}\n\n"
                f"QUESTION: {rec['question'].get('instructions', '')}\n"
                f"OPTIONS: {json.dumps(rec['question'].get('criteria') or opt_keys, ensure_ascii=False)}\n"
                f"Return JSON probabilities for exactly these keys: {json.dumps(opt_keys)}"
            )
            try:
                raw = _chat_json(
                    args.base_url,
                    args.model,
                    system,
                    user,
                    api_key=args.api_key,
                    temperature=0.0,
                    max_tokens=256,
                )
                probs_map = _extract_json_block(raw)
                vec = [max(1e-4, float(probs_map.get(k, 0.0))) for k in opt_keys]
                s = sum(vec)
                vec = [v / s for v in vec]
                # Blend lightly with gold hard label if requested to avoid teacher drift.
                if args.gold_anchor > 0 and "target_index" in rec:
                    g = [0.0] * len(opt_keys)
                    g[rec["target_index"]] = 1.0
                    a = args.gold_anchor
                    vec = [(1.0 - a) * p + a * gv for p, gv in zip(vec, g)]
                rec["teacher_probs"] = [round(v, 6) for v in vec]
                n_ok += 1
            except Exception as exc:
                print(f"[warn] line {line_no} teacher failed ({exc}); keeping hard label only", file=sys.stderr)
            fout.write(json.dumps(rec, ensure_ascii=False) + "\n")
    print(f"Teacher-labeled {n_ok} records -> {out_path}")


def cmd_split(args: argparse.Namespace) -> None:
    """Splits one or more JSONL files into train.jsonl / val.jsonl by meeting_id."""
    recs: list[dict[str, Any]] = []
    for p in args.inputs:
        with open(p, encoding="utf-8") as f:
            recs.extend(json.loads(line) for line in f if line.strip())
    if not recs:
        raise SystemExit("No records found in input JSONL files.")

    meetings = sorted({r["meeting_id"] for r in recs})
    held_out = set(args.val_meetings or [])
    if not held_out and args.val_ratio > 0 and len(meetings) > 1:
        rng = random.Random(args.seed)
        shuffled = list(meetings)
        rng.shuffle(shuffled)
        held_out = set(shuffled[: max(1, int(round(len(shuffled) * args.val_ratio)))])

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    n_train = n_val = 0
    with (
        open(out_dir / "train.jsonl", "w", encoding="utf-8") as ft,
        open(out_dir / "val.jsonl", "w", encoding="utf-8") as fv,
    ):
        for r in recs:
            if r["meeting_id"] in held_out:
                fv.write(json.dumps(r, ensure_ascii=False) + "\n")
                n_val += 1
            else:
                ft.write(json.dumps(r, ensure_ascii=False) + "\n")
                n_train += 1
    print(
        f"Split {len(recs)} records -> train={n_train} ({len(meetings) - len(held_out)} meetings), "
        f"val={n_val} ({len(held_out)} meetings) in {out_dir}"
    )


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_flat = sub.add_parser("flatten", help="Flatten captured decision suites into train/val JSONL")
    p_flat.add_argument("suites", nargs="+", help="Captured suite JSON files")
    p_flat.add_argument("--out-dir", required=True, help="Output directory for train.jsonl / val.jsonl")
    p_flat.add_argument("--val-meetings", nargs="*", help="Meeting IDs to hold out for validation")
    p_flat.add_argument("--val-ratio", type=float, default=0.15, help="Fraction of meetings held out")
    p_flat.add_argument("--seed", type=int, default=42)
    p_flat.add_argument("--no-alert-windows", action="store_true")
    p_flat.set_defaults(func=cmd_flatten)

    p_synth = sub.add_parser("synth-meetings", help="Generate synthetic EN+DA meetings via a teacher LLM")
    p_synth.add_argument("--base-url", required=True, help="OpenAI-compatible API base URL (e.g. http://127.0.0.1:8000/v1)")
    p_synth.add_argument("--model", required=True, help="Teacher model name")
    p_synth.add_argument("--api-key", default=os.environ.get("OPENAI_API_KEY", "EMPTY"))
    p_synth.add_argument("--count", type=int, default=80, help="Number of synthetic meetings to generate")
    p_synth.add_argument("--out", required=True, help="Output JSONL path")
    p_synth.add_argument("--seed", type=int, default=42)
    p_synth.set_defaults(func=cmd_synth)

    p_lbl = sub.add_parser("teacher-label", help="Attach soft teacher_probs to a JSONL dataset")
    p_lbl.add_argument("input", help="Input JSONL path")
    p_lbl.add_argument("--out", required=True, help="Output JSONL path")
    p_lbl.add_argument("--base-url", required=True)
    p_lbl.add_argument("--model", required=True)
    p_lbl.add_argument("--api-key", default=os.environ.get("OPENAI_API_KEY", "EMPTY"))
    p_lbl.add_argument("--gold-anchor", type=float, default=0.15, help="Blend weight toward hard target label")
    p_lbl.set_defaults(func=cmd_teacher_label)

    p_spl = sub.add_parser("split", help="Split JSONL dataset(s) into train.jsonl / val.jsonl by meeting_id")
    p_spl.add_argument("inputs", nargs="+", help="Input JSONL file(s)")
    p_spl.add_argument("--out-dir", required=True, help="Output directory for train.jsonl / val.jsonl")
    p_spl.add_argument("--val-meetings", nargs="*", help="Meeting IDs to hold out for validation")
    p_spl.add_argument("--val-ratio", type=float, default=0.15)
    p_spl.add_argument("--seed", type=int, default=42)
    p_spl.set_defaults(func=cmd_split)

    args = ap.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
