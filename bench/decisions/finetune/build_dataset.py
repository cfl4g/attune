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

STANCE_CRITERIA: dict[str, str] = {
    "neutral": "Factual, procedural, or matter-of-fact update with no clear emotional or evaluative stance",
    "supportive": "Agrees, endorses, builds positively on an idea, or expresses enthusiasm or confidence",
    "curious": "Asks constructive questions, explores options, or seeks clarity without pushback",
    "uncertain": "Expresses hesitation, doubt, confusion, or reluctance",
    "skeptical": "Challenges assumptions, questions feasibility, or pushes back analytically",
    "concerned": "Flags risk, worry, blockers, or urgency without sharp tension",
    "frustrated": "Expresses frustration, impatience, sharp friction, or strong disagreement",
}


def _excerpt(text: str, max_chars: int = 120) -> str:
    trimmed = text.strip()
    if len(trimmed) <= max_chars:
        return trimmed
    return trimmed[: max_chars - 1] + "…"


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


def _build_alert_window_state(passages: list[dict[str, Any]], idx: int, mtype: str, lang: str) -> str:
    """Builds the compact 2-preceding-passage context window matching alerts.rs."""
    lo = max(0, idx - 2)
    lang_name = "Danish" if lang == "da" else "English"
    lines = [f"MEETING: {mtype}, held in {lang_name}.", "RECENT TRANSCRIPT:"]
    for p in passages[lo : idx + 1]:
        lines.append(f"[{p['alias']}] {p['speaker']}: {p['text']}")
    return "\n".join(lines)


def flatten_suite(suite_path: Path, add_alert_windows: bool = True) -> list[dict[str, Any]]:
    """Flattens one captured decision suite into per-question training records."""
    suite = json.load(open(suite_path, encoding="utf-8"))
    meeting = suite["meeting"]
    passages = suite.get("passages", [])
    records: list[dict[str, Any]] = []

    for case in suite["cases"]:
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

            # Also emit the compact alert-worker context window (matching alerts.rs)
            # so LoRA trains on both full map state and compact alert state.
            if add_alert_windows and exp.get("kind") == "alert" and passages:
                idx = case["index"]
                if 0 <= idx < len(passages):
                    compact_state = _build_alert_window_state(
                        passages, idx, meeting.get("type", "Meeting"), meeting.get("language", "en")
                    )
                    p2, keys2, labels2, qt2 = render_systemone_prompt(compact_state, question)
                    records.append(
                        {
                            **rec,
                            "state": compact_state,
                            "prompt": p2,
                            "option_keys": keys2,
                            "label_texts": labels2,
                            "qtype": qt2,
                            "question_kind": "alert_window",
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

    records: list[dict[str, Any]] = []
    open_loops: list[dict[str, str]] = []  # [{"id": "L1", "alias": "p4", "label": "..."}]
    topics: list[dict[str, Any]] = []  # [{"id": "T1", "title": "...", "opening": "...", "distractors": [...]}]
    agenda_status: dict[str, str] = {a["id"]: "not taken up yet" for a in agenda}
    history: list[dict[str, Any]] = []

    for idx, p in enumerate(passages):
        alias = p.get("alias") or f"p{idx + 1}"
        speaker = p.get("speaker", "Speaker 1")
        text = p["text"].strip()
        history.append({"alias": alias, "speaker": speaker, "text": text})

        # Build Attune-style state prefix (12-passage sliding window + agenda + topics + open loops).
        state_lines = [f"MEETING: {mtype}, held in {lang_name}.", "AGENDA:"]
        for a in agenda:
            dw = f" (done when: {a['done_when']})" if a.get("done_when") else ""
            state_lines.append(f"{a['id']}: {a['topic']}{dw} [{agenda_status[a['id']]}]")
        if topics:
            state_lines.append("TOPICS:")
            for tp in topics[-4:]:
                state_lines.append(f"{tp['id']}: {tp['title']}")
        if open_loops:
            state_lines.append("OPEN ITEMS:")
            for lp in open_loops[-4:]:
                state_lines.append(f"{lp['id']}: {lp['label']}")
        state_lines.append("TRANSCRIPT (most recent last):")
        for h in history[-12:]:
            state_lines.append(f"[{h['alias']}] {h['speaker']}: {h['text']}")
        state = "\n".join(state_lines)

        qa_pairs: list[tuple[str, str, dict[str, Any], str]] = []

        # 0. topic & name_current (matching crates/attune-agents/src/live_map/decision.rs)
        words_n = len(text.split())
        t_action = str(p.get("topic_action") or ("none" if words_n <= 4 else ("new" if not topics else "continue")))
        t_opts: dict[str, str] = {}
        if words_n <= 4:
            if topics:
                cur = topics[-1]
                t_opts[cur["id"]] = f"[CURRENT] {cur['title']}"
            t_opts["new"] = "New topic"
            t_opts["none"] = "Empty filler / backchannel"
            rule = f"Active: {topics[-1]['id']}. " if topics else ""
            t_instr = f"{rule}Topic of [{alias}]?"
        else:
            for tp in topics[-3:]:
                prefix = "[CURRENT] " if tp is topics[-1] else ""
                t_opts[tp["id"]] = f"{prefix}{tp['title']} | opened with: {' '.join(tp['opening'].split()[:12])}"
            t_opts["new"] = (
                "Starts a new topic, next agenda phase, or a new speaker opening a distinct main point "
                "whose focus differs from the listed topics"
                if topics
                else "Starts the meeting's first substantive topic"
            )
            t_opts["none"] = "Pure greeting, filler, or backchannel with no subject"
            rule = f"Active: {topics[-1]['id']}. " if topics else ""
            t_instr = f"{rule}Topic of [{alias}]?"

        if t_action == "continue" and topics:
            want_topic = topics[-1]["id"]
        elif t_action == "none":
            want_topic = "none"
        else:
            want_topic = "new"
        qa_pairs.append(
            ("topic", "topic", {"type": "choice", "instructions": t_instr, "criteria": t_opts}, want_topic)
        )

        # Advance topic list so naming question sees newly created or current topic.
        if want_topic == "new":
            t_title = (p.get("topic_title") or "").strip() or text[:40]
            t_dist = [str(d).strip() for d in (p.get("topic_distractors") or []) if str(d).strip()]
            topics.append({"id": f"T{len(topics) + 1}", "title": t_title, "opening": text, "distractors": t_dist})
        if topics and words_n > 4:
            cur = topics[-1]
            cands = [cur["title"]] + cur["distractors"][:3]
            if len(cands) >= 2:
                # Deterministic shuffle per passage so gold isn't always c1.
                perm = list(range(len(cands)))
                random.Random(f"{meeting_id}:{alias}").shuffle(perm)
                name_opts = {f"c{k + 1}": cands[perm[k]] for k in range(len(perm))}
                gold_c = f"c{perm.index(0) + 1}"
                ctx = f"{cur['id']} (opened with: {' '.join(cur['opening'].split()[:20])}). "
                qa_pairs.append(
                    (
                        "name_current",
                        "name",
                        {
                            "type": "choice",
                            "instructions": (
                                f"{ctx}Which title best captures the main subject of the passages on {cur['id']} "
                                "(prefer a clear descriptive title covering the core theme over a single narrow word)?"
                            ),
                            "criteria": name_opts,
                        },
                        gold_c,
                    )
                )

        # 1. loop
        qa_pairs.append(
            (
                "loop",
                "loop",
                {
                    "type": "choice",
                    "instructions": f"What does passage [{alias}] leave open?",
                    "criteria": {
                        "none": "It leaves nothing open",
                        "question": "It asks a question that it does not answer itself",
                        "disagreement": "Speakers disagree and it is not settled",
                        "parked": "Someone explicitly puts a subject off for later",
                    },
                },
                str(p.get("loop", "none")),
            )
        )

        # 2. closes (only if there are active open loops)
        if open_loops:
            active = open_loops[-4:]
            closes_criteria = {lp["id"]: lp["label"] for lp in active}
            closes_criteria["none"] = "It answers, settles or decides none of the open items"
            closed_alias = p.get("closes_alias")
            want_close = "none"
            for lp in active:
                if closed_alias and lp["alias"] == closed_alias:
                    want_close = lp["id"]
                    break
            qa_pairs.append(
                (
                    "closes",
                    "closes",
                    {
                        "type": "choice",
                        "instructions": f"Which open item does passage [{alias}] answer, settle or decide?",
                        "criteria": closes_criteria,
                    },
                    want_close,
                )
            )

        # 3. agenda
        ag_criteria = {a["id"]: a["topic"] for a in agenda}
        ag_criteria["none"] = "None of these agenda items"
        qa_pairs.append(
            (
                "agenda",
                "agenda",
                {
                    "type": "choice",
                    "instructions": (
                        f"Which agenda item does passage [{alias}] discuss? "
                        "Listing what the meeting will cover does not discuss an item."
                    ),
                    "criteria": ag_criteria,
                },
                str(p.get("agenda", "none")),
            )
        )

        # 4. agenda_done
        done_set = set(p.get("agenda_done") or [])
        for a in agenda:
            if agenda_status[a["id"]] == "done" or not a.get("done_when"):
                continue
            qa_pairs.append(
                (
                    f"done_{a['id']}",
                    "agenda_done",
                    {
                        "type": "noul",
                        "instructions": (
                            f"Agenda item {a['id']} ({a['topic']}) is done when: "
                            f"{a['done_when']}. Does passage [{alias}] meet that?"
                        ),
                    },
                    "true" if a["id"] in done_set else "false",
                )
            )

        # 5. decision, action, wrap_up
        qa_pairs.append(
            (
                "decision",
                "decision",
                {"type": "noul", "instructions": f"Does passage [{alias}] state a decision the meeting takes?"},
                "true" if p.get("decision") else "false",
            )
        )
        qa_pairs.append(
            (
                "action",
                "action",
                {"type": "noul", "instructions": f"In passage [{alias}], does someone take on a task to do after the meeting?"},
                "true" if p.get("action") else "false",
            )
        )
        qa_pairs.append(
            (
                "wrap_up",
                "wrap_up",
                {"type": "noul", "instructions": f"In passage [{alias}], does someone move to end the meeting?"},
                "true" if p.get("wrap_up") else "false",
            )
        )

        # 6. alerts (both full state and compact 2-preceding-passage window)
        alerts_arr = p.get("alerts") or [False] * len(rules)
        compact_state = _build_alert_window_state(history, len(history) - 1, mtype, lang)
        for r_idx, rule_text in enumerate(rules):
            want_alert = "true" if (r_idx < len(alerts_arr) and alerts_arr[r_idx]) else "false"
            q_alert = {
                "type": "noul",
                "instructions": f"Does passage [{alias}] meet this condition: {rule_text}?",
            }
            qa_pairs.append((f"alert_{r_idx}", "alert", q_alert, want_alert))
            p_win, keys_win, labels_win, qt_win = render_systemone_prompt(compact_state, q_alert)
            records.append(
                {
                    "meeting_id": meeting_id,
                    "language": lang,
                    "meeting_type": mtype,
                    "passage": alias,
                    "question_key": f"alert_{r_idx}",
                    "question_kind": "alert_window",
                    "qtype": qt_win,
                    "state": compact_state,
                    "question": q_alert,
                    "option_keys": keys_win,
                    "label_texts": labels_win,
                    "prompt": p_win,
                    "target_key": want_alert,
                    "target_index": keys_win.index(want_alert),
                    "source": "synthetic",
                }
            )

        # 7. 7-way participant stance (matching crates/attune-agents/src/sentiment.rs)
        stance_val = str(p.get("stance") or "neutral").strip().lower()
        if words_n >= 4 and stance_val in STANCE_CRITERIA:
            q_stance = {
                "type": "choice",
                "instructions": (
                    f"In the conversation above, what is {speaker}'s stance in their latest turn "
                    f"(\"{_excerpt(text, 120)}\") considering the preceding turns?"
                ),
                "criteria": STANCE_CRITERIA,
            }
            # Full LiveMap state (matching LiveBatcher shared prefill)
            qa_pairs.append(("stance", "stance", q_stance, stance_val))
            # Append-only fallback CONVERSATION state (matching sentiment.rs fallback_state)
            conv_lines = [f"{h['speaker']}: {h['text']}" for h in history]
            conv_state = "CONVERSATION:\n" + "\n".join(conv_lines)
            p_st, keys_st, labels_st, qt_st = render_systemone_prompt(conv_state, q_stance)
            if stance_val in keys_st:
                records.append(
                    {
                        "meeting_id": meeting_id,
                        "language": lang,
                        "meeting_type": mtype,
                        "passage": alias,
                        "question_key": "stance",
                        "question_kind": "stance_window",
                        "qtype": qt_st,
                        "state": conv_state,
                        "question": q_stance,
                        "option_keys": keys_st,
                        "label_texts": labels_st,
                        "prompt": p_st,
                        "target_key": stance_val,
                        "target_index": keys_st.index(stance_val),
                        "source": "synthetic",
                    }
                )

        for qkey, qkind, question, want in qa_pairs:
            prompt, option_keys, label_texts, qtype = render_systemone_prompt(state, question)
            if want not in option_keys:
                continue
            records.append(
                {
                    "meeting_id": meeting_id,
                    "language": lang,
                    "meeting_type": mtype,
                    "passage": alias,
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
                    "source": "synthetic",
                }
            )

        # Advance meeting state after this passage.
        ag_discussed = str(p.get("agenda", "none"))
        if ag_discussed in agenda_status and agenda_status[ag_discussed] == "not taken up yet":
            agenda_status[ag_discussed] = "discussed"
        for a_done in done_set:
            if a_done in agenda_status:
                agenda_status[a_done] = "done"
        if p.get("closes_alias"):
            open_loops = [lp for lp in open_loops if lp["alias"] != p["closes_alias"]]
        if p.get("loop") in ("question", "disagreement", "parked") and p.get("loop_label"):
            open_loops.append(
                {
                    "id": f"L{len(open_loops) + 1}",
                    "alias": alias,
                    "label": str(p["loop_label"]),
                }
            )

    # 8. Speaker name attribution (matching crates/attune-agents/src/speaker_names.rs)
    # Emitted after all passages are known so index+1 (next speaker's reply) is in the window.
    valid_speakers = [
        (sp, str(nm).strip())
        for sp, nm in speaker_names.items()
        if str(nm).strip() and len(str(nm).strip()) >= 2
    ]
    if valid_speakers and len(history) >= 2:
        for idx, h in enumerate(history):
            if idx + 1 >= len(history):
                continue
            text_lower = h["text"].lower()
            mentioned = [
                (sp, nm)
                for sp, nm in valid_speakers
                if re.search(rf"\b{re.escape(nm.lower())}\b", text_lower)
            ]
            if not mentioned:
                continue
            win_lo = max(0, idx - 3)
            win_hi = min(len(history), idx + 2)
            conv_state = "CONVERSATION:\n" + "\n".join(
                f"{item['speaker']}: {item['text']}" for item in history[win_lo:win_hi]
            )
            for true_speaker, cand_name in mentioned:
                for sp_idx, (sp_label, _) in enumerate(valid_speakers):
                    q_name = {
                        "type": "noul",
                        "instructions": f"Based on this conversation, is {sp_label} named {cand_name}?",
                    }
                    want_name = "true" if sp_label == true_speaker else "false"
                    p_nm, keys_nm, labels_nm, qt_nm = render_systemone_prompt(conv_state, q_name)
                    records.append(
                        {
                            "meeting_id": meeting_id,
                            "language": lang,
                            "meeting_type": mtype,
                            "passage": h["alias"],
                            "question_key": f"name_{sp_idx}_{cand_name.lower()}",
                            "question_kind": "speaker_name",
                            "qtype": qt_nm,
                            "state": conv_state,
                            "question": q_name,
                            "option_keys": keys_nm,
                            "label_texts": labels_nm,
                            "prompt": p_nm,
                            "target_key": want_name,
                            "target_index": keys_nm.index(want_name),
                            "source": "synthetic",
                        }
                    )

    # 9. Recall verification (matching crates/attune-agents/src/recall.rs)
    alias_to_text = {h["alias"]: h["text"] for h in history}
    for rp in recall_pairs:
        rp_alias = str(rp.get("alias") or "")
        p_text = alias_to_text.get(rp_alias)
        if not p_text:
            continue
        recall_state = f"LIVE PASSAGE:\n{p_text}"
        for c_idx, cand in enumerate(rp.get("candidates") or []):
            title = str(cand.get("source_title") or "").strip()
            exc = str(cand.get("excerpt") or "").strip()
            if not title or not exc:
                continue
            q_rec = {
                "type": "noul",
                "instructions": (
                    f'Does this excerpt from "{title}" — "{exc}" — directly answer a question '
                    "or provide relevant procedure or decision context for the live passage?"
                ),
            }
            want_rec = "true" if cand.get("relevant") else "false"
            p_rc, keys_rc, labels_rc, qt_rc = render_systemone_prompt(recall_state, q_rec)
            records.append(
                {
                    "meeting_id": meeting_id,
                    "language": lang,
                    "meeting_type": mtype,
                    "passage": rp_alias,
                    "question_key": f"recall_c{c_idx}",
                    "question_kind": "recall",
                    "qtype": qt_rc,
                    "state": recall_state,
                    "question": q_rec,
                    "option_keys": keys_rc,
                    "label_texts": labels_rc,
                    "prompt": p_rc,
                    "target_key": want_rec,
                    "target_index": keys_rc.index(want_rec),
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
