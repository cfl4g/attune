#!/usr/bin/env python3
"""Builds the canonical EN + DA v3 training meeting corpus for cfl4g/attune-finetune-data.

Every generated meeting is strictly synthetic (zero real private meetings) and
includes rich coverage of all Attune live and post-meeting tasks:
  - 2-5 speakers including `You` + unnamed `Speaker 1..N` with natural EN/DA
    attribution cues (self-intro, greeting, handoff, vocative, gratitude) and
    non-speaking third-party hard negatives
  - alert rules (with preceding-context traps), stance & role diversity,
    `asked_you` + `dateless_commitment` positives and hard negatives,
    recall verification with lexical distractors
  - location, background context, terms, notes, agenda, open loops,
    custom summary formats, Ask Q&A (answerable + unanswerable), and
    multi-part outcome merge pairs
"""
from __future__ import annotations

import argparse
import json
import random
import re
import sys
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import Any

COMMON_DIR = Path(__file__).resolve().parent / "common"
if str(COMMON_DIR) not in sys.path:
    sys.path.insert(0, str(COMMON_DIR))

from llm_client import chat_complete, extract_json  # noqa: E402

CUSTOM_SUMMARY_TEMPLATES: list[dict[str, Any]] = [
    {
        "id": "exec-brief",
        "name": "Executive Brief",
        "length": "brief",
        "instructions": "Lead with commercial impact, headline decisions, and blockers in crisp bullets.",
        "sections": [
            {"title": "Bottom line", "instructions": "2-3 sentence executive summary."},
            {"title": "Key risks", "instructions": "Top timeline, budget, or legal blockers."},
        ],
        "outcomes": {"decisions": True, "action_items": True, "open_questions": False, "risks": True, "meeting_type": False},
    },
    {
        "id": "eng-handoff",
        "name": "Engineering Handoff",
        "length": "standard",
        "instructions": "Focus on technical constraints, metrics, architecture choices, and rollout safety.",
        "sections": [
            {"title": "Technical status", "instructions": "System metrics, findings, and trade-offs."},
            {"title": "Rollout plan", "instructions": "Deployment sequence, owners, and safeguards."},
        ],
        "outcomes": {"decisions": True, "action_items": True, "open_questions": True, "risks": True, "meeting_type": False},
    },
    {
        "id": "da-referat",
        "name": "Kort ledelsesreferat",
        "length": "brief",
        "instructions": "Skriv kort, præcist og handlingsorienteret med fokus på beslutninger og frister.",
        "sections": [
            {"title": "Status", "instructions": "Kort opsummering af hovedpunkter."},
            {"title": "Næste skridt", "instructions": "Aftalte opfølgninger og blokeringer."},
        ],
        "outcomes": {"decisions": True, "action_items": True, "open_questions": True, "risks": False, "meeting_type": False},
    },
    {
        "id": "client-recap",
        "name": "Client Recap",
        "length": "standard",
        "instructions": "Keep tone clear and collaborative; summarize customer priorities and agreed milestones.",
        "sections": [
            {"title": "Customer priorities", "instructions": "What the client needs and cares about."},
            {"title": "Agreed path forward", "instructions": "Scope, timeline, and open dependencies."},
        ],
        "outcomes": {"decisions": True, "action_items": True, "open_questions": True, "risks": False, "meeting_type": True},
    },
    {
        "id": "detailed-audit",
        "name": "Compliance & Audit Log",
        "length": "detailed",
        "instructions": "Preserve exact dates, figures, regulatory requirements, and explicit owners.",
        "sections": [
            {"title": "Compliance findings", "instructions": "Detailed review of requirements and gaps."},
            {"title": "Mitigation commitments", "instructions": "Concrete controls and deadlines agreed."},
        ],
        "outcomes": {"decisions": True, "action_items": True, "open_questions": True, "risks": True, "meeting_type": False},
    },
]

SCENARIOS_EN: list[dict[str, Any]] = [
    {"language": "en", "type": "General", "topic": "API latency reduction, database failover drill, and Friday deployment freeze"},
    {"language": "en", "type": "General", "topic": "Q3 product roadmap prioritization, mobile offline sync scope, and design staffing"},
    {"language": "en", "type": "General", "topic": "Post-incident review for webhook outage, retry queue limits, and customer SLA credits"},
    {"language": "en", "type": "General", "topic": "Data warehouse migration from legacy cluster, cost ceiling, and BI dashboard parity"},
    {"language": "en", "type": "General", "topic": "Security audit prep for SOC2 Type II, access logging gaps, and vendor DPA renewals"},
    {"language": "en", "type": "General", "topic": "Design system v3 rollout, accessibility audit blockers, and component deprecation timeline"},
    {"language": "en", "type": "Sales call", "topic": "Enterprise SaaS billing platform evaluation, SSO add-on pricing, and CFO procurement approval"},
    {"language": "en", "type": "Sales call", "topic": "Logistics fleet analytics renewal, volume discount tier, and SAP connector pilot scope"},
    {"language": "en", "type": "Sales call", "topic": "Healthcare compliance software discovery, HIPAA BAA terms, and 60-day onboarding plan"},
    {"language": "en", "type": "Sales call", "topic": "Cloud observability expansion call, log retention budget cap, and competitor benchmark"},
    {"language": "en", "type": "1:1", "topic": "Engineering manager 1:1 on staff promotion packet, on-call burnout, and Q4 tech lead ownership"},
    {"language": "en", "type": "1:1", "topic": "Product lead 1:1 on cross-team friction with marketing, roadmap delegation, and hiring requisition"},
    {"language": "en", "type": "HR conversation", "topic": "Performance expectations check-in covering missed sprint handoffs, support plan, and 30-day milestones"},
    {"language": "en", "type": "General", "topic": "Customer onboarding automation launch, churn metrics review, and support escalation runbook"},
    {"language": "en", "type": "Sales call", "topic": "Multi-region payroll platform demo, UK and Nordic tax rules, and legal redlines"},
    {"language": "en", "type": "General", "topic": "AI search relevance tuning, latency budget on edge nodes, and evaluation dataset freeze"},
    {"language": "en", "type": "General", "topic": "Quarterly cloud infrastructure spend review, reserved instance commitment, and GPU quota limits"},
    {"language": "en", "type": "General", "topic": "Mobile checkout conversion drop on iOS 19, Apple Pay retry bugs, and release hotfix window"},
    {"language": "en", "type": "General", "topic": "Customer support ticket backlog spike, self-serve knowledge base refresh, and tier-2 staffing"},
    {"language": "en", "type": "General", "topic": "Partner API v2 breaking changes, deprecation notices, and sandbox testing schedule"},
    {"language": "en", "type": "Sales call", "topic": "Manufacturing ERP modernization discovery, multi-warehouse inventory sync, and Q1 implementation budget"},
    {"language": "en", "type": "Sales call", "topic": "Financial risk reporting renewal, custom audit export add-on, and multi-year price lock"},
    {"language": "en", "type": "Sales call", "topic": "Enterprise identity provider rollout call, SCIM provisioning gaps, and security questionnaire sign-off"},
    {"language": "en", "type": "1:1", "topic": "Senior designer 1:1 on design critique cadence, portfolio mentorship, and Q2 conference travel"},
    {"language": "en", "type": "1:1", "topic": "Account executive 1:1 on enterprise pipeline coverage, stalled legal reviews, and demo prep"},
    {"language": "en", "type": "HR conversation", "topic": "Mid-year career progression review covering cross-functional leadership, coaching goals, and salary band"},
    {"language": "en", "type": "General", "topic": "Data retention policy update for EU customers, cold archive migration, and deletion SLA testing"},
    {"language": "en", "type": "General", "topic": "Annual user conference launch sync, keynote demo stability, and sponsor booth logistics"},
]

SCENARIOS_DA: list[dict[str, Any]] = [
    {"language": "da", "type": "General", "topic": "Ugentligt driftsmøde om kundeportal, e-conomic fakturasynk og NIS2-logaudit"},
    {"language": "da", "type": "General", "topic": "Projektmøde om ny mobilapp, forsinket MitID-integration og brugerafprøvning"},
    {"language": "da", "type": "General", "topic": "Arkitekturmøde om dataplatform, GDPR-sletningsregler og budgetloft i Q4"},
    {"language": "da", "type": "General", "topic": "Opfølgning på nedbrud i betalingsgateway, overvågningsalarmer og kundekommunikation"},
    {"language": "da", "type": "General", "topic": "Kvartalsplanlægning i produktteamet om selvbetjening, teknisk gæld og rekruttering"},
    {"language": "da", "type": "General", "topic": "Sikkerhedsgennemgang før ISO 27001-audit, adgangsstyring og backup-test"},
    {"language": "da", "type": "Sales call", "topic": "Salgsmøde om tidsregistrering til rådgivningshus, pristrin og databehandleraftale"},
    {"language": "da", "type": "Sales call", "topic": "Fornyelse af cloud-aftale med produktionsvirksomhed, mængderabat og bindingsperiode"},
    {"language": "da", "type": "Sales call", "topic": "Demo af kundeserviceplatform til energiselskab, SLA-krav og oplæring af 50 medarbejdere"},
    {"language": "da", "type": "Sales call", "topic": "Indledende salgsmøde om ERP-integration til logistikfirma, pilotforløb og økonomichefens godkendelse"},
    {"language": "da", "type": "1:1", "topic": "1:1 mellem teamleder og seniorudvikler om arbejdspres, ansvarsfordeling og efteruddannelse"},
    {"language": "da", "type": "1:1", "topic": "1:1 med produktchef om samarbejde med salg, prioritering og ferieplanlægning"},
    {"language": "da", "type": "HR conversation", "topic": "Opfølgningssamtale om samarbejde i teamet, tydelige forventninger og konkret handleplan"},
    {"language": "da", "type": "General", "topic": "Lancering af grøn rapporteringsmodul, datakvalitet fra leverandører og kundepilot"},
    {"language": "da", "type": "Sales call", "topic": "Kontraktforhandling med offentlig kommune om udbudskrav, tilgængelighed og supportvindue"},
    {"language": "da", "type": "General", "topic": "Driftsgennemgang for lagerstyring, stregkodescannere og skift til ny cloud-region"},
    {"language": "da", "type": "General", "topic": "Budgetopfølgning på cloud-omkostninger, skaleringsregler i spidsbelastning og licensoprydning"},
    {"language": "da", "type": "General", "topic": "Gennemgang af kundeonboarding i B2B-portal, supporteskaleringsproces og frafaldstal"},
    {"language": "da", "type": "General", "topic": "Teknisk møde om NemKonto-udbetalinger, fejlhåndtering i batchjob og testmiljø"},
    {"language": "da", "type": "General", "topic": "Redesign af webshop-checkout, MobilePay-fejlrate på mobil og A/B-test før kampagne"},
    {"language": "da", "type": "Sales call", "topic": "Tilbudsgennemgang med revisionsfirma om dokumenthåndtering, brugerlicenser og implementeringsplan"},
    {"language": "da", "type": "Sales call", "topic": "Opfølgende salgsmøde med medicinalvirksomhed om kvalitetssikring, sporbarhed og pilotkontrakt"},
    {"language": "da", "type": "Sales call", "topic": "Forhandling om rammeaftale for IT-drift med mellemstor handelsvirksomhed og responstider"},
    {"language": "da", "type": "1:1", "topic": "1:1 med UX-designer om brugerinterviews, designsystem og tværfagligt samarbejde"},
    {"language": "da", "type": "1:1", "topic": "1:1 med salgskonsulent om pipeline i Q1, tabte udbud og forberedelse til kundemøder"},
    {"language": "da", "type": "HR conversation", "topic": "Udviklingssamtale om faglig udvikling, trivsel i hybridarbejde og mål for næste halvår"},
    {"language": "da", "type": "General", "topic": "Forberedelse til kundekonference i Aarhus, live-demo på scenen og opfølgning med partnere"},
    {"language": "da", "type": "General", "topic": "Datamigrering fra gammelt CRM-system, dubletrensning og plan for skift i weekenden"},
]

# Interleave EN and DA 1:1 so any corpus size is evenly balanced across languages.
SCENARIOS: list[dict[str, Any]] = [
    sc for pair in zip(SCENARIOS_EN, SCENARIOS_DA) for sc in pair
]

BAD_PLACEHOLDER_RE = re.compile(
    r"\bSpeaker\s+\d+\b|\[[^\]]{1,24}\]|\b(?:Tak|Thanks|Hej|Hi|Hey|Over\s+to|Over\s+til),?\s+You\b",
    re.IGNORECASE,
)
SELF_INTRO_CUE_PATTERN = r"\b(?:i'm|i am|my name is|jeg hedder|mit navn er)\s+"

EN_NAME_POOLS = [
    ["Rachel", "Liam", "Nadia", "Owen", "Tessa", "Victor"],
    ["Hannah", "Daniel", "Mei", "Samir", "Claire", "Ben"],
    ["Olivia", "Noah", "Aisha", "Lucas", "Grace", "Mateo"],
    ["Chloe", "Ethan", "Zara", "Kieran", "Maya", "Leo"],
    ["Laura", "Caleb", "Ananya", "Jordan", "Nina", "Felix"],
    ["Sofia", "Declan", "Rina", "Miles", "Emma", "Gavin"],
]

DA_NAME_POOLS = [
    ["Anders", "Camilla", "Mikkel", "Signe", "Henrik", "Katrine"],
    ["Thomas", "Lise", "Jonas", "Astrid", "Mads", "Sofie"],
    ["Jesper", "Nanna", "Rasmus", "Ida", "Kristian", "Julie"],
    ["Peter", "Line", "Emil", "Pernille", "Nikolaj", "Stine"],
    ["Martin", "Anne", "Frederik", "Maria", "Jakob", "Maja"],
    ["Lasse", "Louise", "Simon", "Cecilie", "Rune", "Trine"],
]

MEETING_SCHEMA: dict[str, Any] = {
    "type": "object",
    "properties": {
        "title": {"type": "string", "maxLength": 80},
        "location": {"type": "string", "maxLength": 60},
        "context": {"type": "string", "maxLength": 240},
        "terms": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 5},
        "agenda": {
            "type": "array",
            "minItems": 2,
            "maxItems": 3,
            "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "topic": {"type": "string"},
                    "done_when": {"type": "string"},
                },
                "required": ["id", "topic", "done_when"],
                "additionalProperties": False,
            },
        },
        "alert_rules": {
            "type": "array",
            "minItems": 2,
            "maxItems": 3,
            "items": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "when": {"type": "string"},
                    "level": {"type": "string", "enum": ["normal"]},
                },
                "required": ["name", "when", "level"],
                "additionalProperties": False,
            },
        },
        "notes": {
            "type": "array",
            "minItems": 1,
            "maxItems": 2,
            "items": {
                "type": "object",
                "properties": {
                    "at_s": {"type": "number"},
                    "text": {"type": "string"},
                },
                "required": ["at_s", "text"],
                "additionalProperties": False,
            },
        },
        "open_loops": {
            "type": "array",
            "minItems": 1,
            "maxItems": 2,
            "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "kind": {"type": "string", "enum": ["question", "parked", "disagreement"]},
                    "text": {"type": "string"},
                    "turns": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                },
                "required": ["id", "kind", "text", "turns"],
                "additionalProperties": False,
            },
        },
        "passages": {
            "type": "array",
            "minItems": 11,
            "maxItems": 16,
            "items": {
                "type": "object",
                "properties": {
                    "turn": {"type": "integer"},
                    "start_s": {"type": "number"},
                    "speaker": {"type": "string"},
                    "text": {"type": "string"},
                    "name_mentions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                                "target": {"type": "string"},
                                "cue": {
                                    "type": "string",
                                    "enum": ["self_intro", "greeting", "handoff", "vocative", "gratitude", "third_party"],
                                },
                            },
                            "required": ["name", "target", "cue"],
                            "additionalProperties": False,
                        },
                    },
                },
                "required": ["turn", "start_s", "speaker", "text", "name_mentions"],
                "additionalProperties": False,
            },
        },
        "recall_cases": {
            "type": "array",
            "minItems": 1,
            "maxItems": 2,
            "items": {
                "type": "object",
                "properties": {
                    "passage_turn": {"type": "integer"},
                    "candidates": {
                        "type": "array",
                        "minItems": 3,
                        "maxItems": 3,
                        "items": {
                            "type": "object",
                            "properties": {
                                "source_title": {"type": "string"},
                                "excerpt": {"type": "string"},
                                "relevant": {"type": "boolean"},
                            },
                            "required": ["source_title", "excerpt", "relevant"],
                            "additionalProperties": False,
                        },
                    },
                },
                "required": ["passage_turn", "candidates"],
                "additionalProperties": False,
            },
        },
        "ask_cases": {
            "type": "array",
            "minItems": 2,
            "maxItems": 3,
            "items": {
                "type": "object",
                "properties": {
                    "question": {"type": "string"},
                    "answerable": {"type": "boolean"},
                    "must_cite": {"type": "boolean"},
                },
                "required": ["question", "answerable", "must_cite"],
                "additionalProperties": False,
            },
        },
        "merge_outcomes": {
            "type": "array",
            "minItems": 4,
            "maxItems": 7,
            "items": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["action_item", "decision", "open_question", "risk"]},
                    "title": {"type": "string"},
                    "at_s": {"type": "number"},
                },
                "required": ["kind", "title", "at_s"],
                "additionalProperties": False,
            },
        },
    },
    "required": [
        "title",
        "location",
        "context",
        "terms",
        "agenda",
        "alert_rules",
        "notes",
        "open_loops",
        "passages",
        "recall_cases",
        "ask_cases",
        "merge_outcomes",
    ],
    "additionalProperties": False,
}


def generate_one(
    idx: int,
    scenario: dict[str, Any],
    base_url: str,
    model: str,
    api_key: str,
    seed: int,
) -> dict[str, Any] | None:
    rng = random.Random(seed + idx * 131)
    lang = scenario["language"]
    lang_name = "Danish" if lang == "da" else "English"
    mtype = scenario["type"]
    pool = rng.choice(DA_NAME_POOLS if lang == "da" else EN_NAME_POOLS)
    names = list(pool)
    rng.shuffle(names)

    n_other = 2 if mtype in ("1:1", "HR conversation") else rng.choice([2, 3, 4])
    speaker_map: dict[str, str] = {"You": "You"}
    for s_idx in range(1, n_other + 1):
        speaker_map[f"Speaker {s_idx}"] = names[s_idx - 1]
    third_party = names[n_other]
    you_name = names[(n_other + 1) % len(names)]
    if you_name in speaker_map.values() or you_name == third_party:
        you_name = "Alex" if lang == "en" else "Emil"

    # Balance archetypes independently per language (idx // 2) since EN/DA are interleaved.
    archetype_cycle = (
        "standard_mixed",
        "no_self_intro",
        "addressing_you_trap",
        "no_name_only",
        "standard_mixed",
        "no_self_intro",
        "addressing_you_trap",
        "standard_mixed",
    )
    naming_mode = archetype_cycle[(idx // 2) % len(archetype_cycle)]

    allowed_speakers = list(speaker_map.keys())
    speaker_desc = ", ".join(
        f"You (local user, name is {you_name})" if k == "You" else f"{k} = {v}"
        for k, v in speaker_map.items()
    )

    if naming_mode == "no_self_intro":
        naming_rules = (
            f"1. Naming rule (NO SELF-INTRODUCTIONS): NEVER have any speaker say \"I'm X\" or \"Jeg hedder X\". "
            f"Identify EVERY `Speaker 1..{n_other}` ONLY through greetings/handoffs (\"Over to X\" / \"Over til X\" where the NEXT turn is spoken by X), "
            f"vocatives (\"X, what do you think?\" where the NEXT turn is spoken by X), and gratitude (\"Thanks, X\" / \"Tak, X\" right AFTER X spoke). "
            f"Also mention non-speaking third party `{third_party}` once (target='none', cue='third_party')."
        )
        expected_post = {k: v for k, v in speaker_map.items() if k != "You"}
    elif naming_mode == "addressing_you_trap":
        # Only Speaker 1 is named; other speakers stay unnamed; You is addressed by `you_name` twice!
        naming_rules = (
            f"1. Naming rule (ADDRESSING-YOU TRAP): The local user `You` is named `{you_name}`. "
            f"Have other speakers address `You` directly by name `{you_name}` at least twice (e.g. \"Hi {you_name}, can you...\" before `You` replies, and \"Thanks, {you_name}\" after `You` speaks — record target='You'). "
            f"Also reveal ONLY `Speaker 1`'s name (`{speaker_map['Speaker 1']}`) via direct address or thanks (NO self-intro). "
            f"Do NOT reveal the names of any other `Speaker 2..{n_other}`. "
            f"Also mention non-speaking third party `{third_party}` once (target='none', cue='third_party')."
        )
        expected_post = {"Speaker 1": speaker_map["Speaker 1"]}
    elif naming_mode == "no_name_only":
        naming_rules = (
            f"1. Naming rule (NO ELIGIBLE SPEAKER NAMED): NEVER mention the real names of ANY `Speaker 1..{n_other}` anywhere in the transcript. "
            f"DO address `You` by name `{you_name}` (with `You` replying right after, record target='You'), AND mention non-speaking third party `{third_party}` at least twice (e.g. \"{third_party} from finance\" / \"{third_party} fra økonomi\", record target='none', cue='third_party'). "
            "No eligible speaker (`Speaker 1..N`) should be identifiable."
        )
        expected_post = {}
    else:
        naming_rules = (
            f"1. Naturally weave in speaker name cues so EVERY `Speaker 1..{n_other}` can be identified from the transcript:\n"
            "   - Include one self-introduction (\"I'm X\" / \"Jeg hedder X\"), one handoff/greeting "
            "(\"Over to X\" / \"Over til X\" / \"Hi X\" where the NEXT turn is spoken by X), one vocative question "
            "(\"X, what do you think?\" where the NEXT turn is spoken by X), and one gratitude cue "
            "(\"Thanks, X\" / \"Tak, X\" right AFTER X spoke).\n"
            f"   - Mention non-speaking third party `{third_party}` once in a turn (record target='none', cue='third_party')."
        )
        expected_post = {k: v for k, v in speaker_map.items() if k != "You"}

    sys_p = (
        f"You generate realistic, natural {lang_name} business meeting transcripts for synthetic training data. "
        "Reply with strict JSON matching the schema. Write ALL spoken lines, notes, titles, rules, and questions "
        f"in natural {lang_name}. Keep turns realistic (1 to 3 sentences each) with concrete numbers, dates, "
        "decisions, commitments, risks, and disagreements."
    )
    usr_p = (
        f"Create a {mtype} meeting in {lang_name} about: {scenario['topic']}.\n"
        f"Participants: {speaker_desc}.\n"
        f"Non-speaking third party (mentioned by name, NEVER speaks): {third_party}.\n\n"
        "Strict requirements for `passages` (12 to 15 turns, speaker labels MUST be strictly from "
        f"{allowed_speakers}, numbered 1..N, start_s increasing by ~12s):\n"
        "0. NATURAL DIALOGUE ONLY: NEVER write literal labels like \"Speaker 1\", \"Speaker 2\", \"You\", \"[Name]\", or \"[Navn]\" inside any spoken `text`! "
        f"If anyone addresses `You` by name, use `{you_name}` — NEVER say \"Tak, You\" or \"Thanks, You\". If a speaker's name must stay hidden, simply omit any name when addressing them.\n"
        f"{naming_rules}\n"
        "   - Record every name mention accurately in `name_mentions` with `target` set to the speaker label (`Speaker 1`, ..., `You`, or `none`).\n"
        "2. Include varied stances (supportive, curious, skeptical, concerned, frustrated, neutral) and roles "
        "(driving, facilitating, proposing, questioning, challenging, deciding).\n"
        "3. Include BOTH a direct question addressed to `You` (so `You` answers in the next turn) AND a question "
        "addressed to another speaker (not `You`).\n"
        "4. Include at least one `You` turn making a dateless commitment (e.g. \"I'll follow up and send the doc\" / "
        "\"Jeg sender opdateringen\") AND (if natural) a dated commitment by someone else.\n"
        "5. Include 1-2 explicit decisions, 2-3 action items, 1 parked/open question, and 1-2 turns matching `alert_rules`.\n"
        "6. In `recall_cases`, pick a turn with a question/topic and provide 1 genuinely relevant excerpt and 2 plausible "
        "but irrelevant distractors that share a keyword.\n"
        "7. In `ask_cases`, include 2 answerable factual questions (must_cite=true) and 1 unanswerable question (answerable=false, must_cite=false).\n"
        "8. In `merge_outcomes`, list 5-6 candidate outcomes where 1-2 pairs refer to the exact same decision/task from different parts of the meeting, "
        "and the remaining items are distinct.\n"
    )

    last_reject = ""
    for attempt in range(3):
        try:
            cur_usr = usr_p if attempt == 0 else (
                f"{usr_p}\n\nPREVIOUS DRAFT WAS REJECTED ({last_reject}). Fix that exact issue strictly."
            )
            raw = chat_complete(
                base_url,
                model,
                sys_p,
                cur_usr,
                api_key=api_key,
                temperature=0.7 if attempt == 0 else 0.35,
                max_tokens=4096,
                schema=MEETING_SCHEMA,
                thinking=False,
                timeout=240,
            )
            cleaned = re.sub(r"<think>.*?</think>", "", raw, flags=re.S).strip()
            obj = extract_json(cleaned)
            if not isinstance(obj, dict):
                last_reject = "invalid_json"
                continue
            passages = obj.get("passages") or []
            if len(passages) < 10:
                last_reject = "too_few_passages"
                continue
            # Normalize speaker labels & verify every passage speaker is valid and clean of placeholders.
            valid = True
            for p_idx, p in enumerate(passages):
                p["turn"] = p_idx + 1
                if p.get("speaker") not in speaker_map:
                    last_reject = f"bad_speaker:{p.get('speaker')}"
                    valid = False
                    break
                if BAD_PLACEHOLDER_RE.search(str(p.get("text") or "")):
                    last_reject = f"placeholder_in_text:turn_{p_idx + 1}"
                    valid = False
                    break
            if not valid:
                continue

            full_text = "\n".join(str(p.get("text") or "") for p in passages)
            actual_named = {
                lbl: nm
                for lbl, nm in speaker_map.items()
                if lbl != "You" and re.search(rf"\b{re.escape(nm)}\b", full_text)
            }
            if naming_mode == "no_name_only":
                if actual_named:
                    last_reject = f"no_name_only_leaked:{list(actual_named.values())}"
                    continue
                if not re.search(rf"\b{re.escape(third_party)}\b", full_text):
                    last_reject = "missing_third_party"
                    continue
                expected_post = {}
            elif naming_mode == "addressing_you_trap":
                if "Speaker 1" not in actual_named or len(actual_named) > 1:
                    last_reject = f"addressing_you_trap_named:{list(actual_named.keys())}"
                    continue
                if not re.search(rf"\b{re.escape(you_name)}\b", full_text):
                    last_reject = "missing_you_name"
                    continue
                expected_post = {"Speaker 1": speaker_map["Speaker 1"]}
            elif naming_mode == "no_self_intro":
                name_alt = "|".join(re.escape(nm) for lbl, nm in speaker_map.items() if lbl != "You")
                if re.search(rf"{SELF_INTRO_CUE_PATTERN}(?:{name_alt})\b", full_text, re.IGNORECASE):
                    last_reject = "no_self_intro_had_self_intro"
                    continue
                if len(actual_named) < 2:
                    last_reject = f"too_few_named:{len(actual_named)}"
                    continue
                expected_post = actual_named
            else:
                if len(actual_named) < 2:
                    last_reject = f"too_few_named:{len(actual_named)}"
                    continue
                expected_post = actual_named

            custom_fmt = rng.choice(
                [t for t in CUSTOM_SUMMARY_TEMPLATES if (lang == "da" and t["id"] == "da-referat") or lang == "en" or t["id"] != "da-referat"]
            )
            mid = f"v3-{lang}-{idx + 1:03d}"
            # Convert recall_cases -> recall_pairs, ask_cases -> ask_questions (with sources),
            # merge_outcomes -> outcomes, and terms -> comma-separated string for Rust export-prompts.
            recall_pairs = [
                {
                    "alias": f"p{int(rc['passage_turn'])}",
                    "candidates": rc["candidates"],
                }
                for rc in (obj.get("recall_cases") or [])
            ]
            ask_sources = [
                {
                    "index": p_i + 1,
                    "source_title": obj["title"],
                    "at_s": p["start_s"],
                    "speaker": speaker_map.get(p["speaker"], p["speaker"]),
                    "excerpt": p["text"],
                }
                for p_i, p in enumerate(passages[:8])
            ]
            ask_questions = [
                {
                    "question": ac["question"],
                    "sources": ask_sources,
                    "answerable": ac["answerable"],
                    "must_cite": ac["must_cite"],
                }
                for ac in (obj.get("ask_cases") or [])
            ]
            outcomes_for_merge = [
                {
                    "kind": mo["kind"],
                    "title": mo["title"],
                    "turns": ["t1"],
                }
                for mo in (obj.get("merge_outcomes") or [])
            ]
            return {
                "id": mid,
                "language": lang,
                "type": mtype,
                "title": obj["title"],
                "location": obj["location"],
                "context": obj["context"],
                "terms": ", ".join(obj["terms"]),
                "speakers": speaker_map,
                "you_name": you_name,
                "naming_mode": naming_mode,
                "third_party_names": [third_party],
                "expected_post_speakers": expected_post,
                "agenda": obj["agenda"],
                "alert_rules": obj["alert_rules"],
                "notes": obj["notes"],
                "open_loops": obj["open_loops"],
                "passages": passages,
                "recall_pairs": recall_pairs,
                "ask_questions": ask_questions,
                "outcomes": outcomes_for_merge,
                "custom_summary_format": custom_fmt,
            }
        except Exception as exc:
            print(f"[warn] meeting {idx + 1} attempt {attempt + 1} failed: {exc}", file=sys.stderr, flush=True)
    print(f"[drop] meeting {idx + 1} ({lang}/{naming_mode}) dropped after 3 attempts: {last_reject}", file=sys.stderr, flush=True)
    return None


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--model", default="teacher")
    ap.add_argument("--api-key", default="EMPTY")
    ap.add_argument("--count", type=int, default=112)
    ap.add_argument("--workers", type=int, default=2)
    ap.add_argument("--seed", type=int, default=2026)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    existing: dict[str, dict[str, Any]] = {}
    if out_path.exists():
        for line in out_path.read_text(encoding="utf-8").splitlines():
            if line.strip():
                rec = json.loads(line)
                existing[rec["id"]] = rec
    print(f"Corpus {out_path}: {len(existing)} existing, target {args.count}", flush=True)

    todo = []
    for idx in range(args.count):
        sc = SCENARIOS[idx % len(SCENARIOS)]
        mid = f"v3-{sc['language']}-{idx + 1:03d}"
        if mid not in existing:
            todo.append((idx, sc))

    if not todo:
        print("Corpus already complete.")
        return

    added = 0
    with open(out_path, "a", encoding="utf-8") as fout:
        with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
            futs = [
                pool.submit(generate_one, idx, sc, args.base_url, args.model, args.api_key, args.seed)
                for idx, sc in todo
            ]
            for done_i, fut in enumerate(as_completed(futs), 1):
                rec = fut.result()
                if rec is not None:
                    fout.write(json.dumps(rec, ensure_ascii=False) + "\n")
                    fout.flush()
                    added += 1
                if done_i % 5 == 0 or done_i == len(todo):
                    print(f"[{done_i}/{len(todo)}] +{added} meetings generated", flush=True)
    print(f"Done: total {len(existing) + added} meetings in {out_path}")


if __name__ == "__main__":
    main()
