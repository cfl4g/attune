#!/usr/bin/env python3
"""Canonical EN + DA meeting corpus builder shared across all Attune fine-tunes.

Canonical meeting JSONL record shape:
  {
    "id": "synth-en-0001",
    "language": "en" | "da",
    "type": "Sales call" | "Team sync" | "1:1" | "General" | ...,
    "context": "optional brief context",
    "speakers": {"P1": "Anna", "P2": "Mads", ...},
    "passages": [
      {"turn": 1, "start_s": 2.0, "speaker": "P1", "text": "..."},
      ...
    ],
    "notes": [{"at_s": 120.0, "text": "..."}],
    "open_loops": [{"id": "L1", "kind": "question", "text": "...", "turns": ["t4"]}]
  }

Subcommands:
  from-fixture  Import Attune keyed meeting fixtures (e.g. sales-call.json)
  generate      Generate diverse synthetic EN + DA meetings using a teacher LLM
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import re
import sys
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

from llm_client import chat_complete, extract_json

MEETING_ARCHETYPES: list[dict[str, Any]] = [
    {
        "language": "en",
        "language_name": "English",
        "type": "Sales call",
        "scenarios": [
            "B2B SaaS invoicing & ERP migration with multi-currency objections, pricing negotiation, and CFO sign-off",
            "Enterprise cloud security renewal with SOC2 questionnaire, volume discount ask, and 30-day pilot",
            "Logistics platform discovery call with SAP integration concerns and a parked data-residency question",
            "Analytics SaaS demo where ops lead pushes back on onboarding effort and asks for a reference customer",
            "HR payroll software call covering UK + Nordic entities, security review, and Q3 rollout deadline",
        ],
    },
    {
        "language": "da",
        "language_name": "Danish",
        "type": "Sales call",
        "scenarios": [
            "Salgsmøde om faktureringssystem til dansk produktionsvirksomhed med e-conomic integration og prisforhandling",
            "Opfølgning på it-sikkerhedspakke med NIS2-krav, godkendelse fra bestyrelsen og 30 dages pilot",
            "Demo af tidsregistrering til rådgivningsfirma med spørgsmål om GDPR, support-SLA og opstartstid",
            "Fornyelse af cloud-aftale med diskussion om bindingstid, rabat og dansk databehandleraftale",
            "Indledende møde om kundeserviceplatform hvor driftschefen bekymrer sig om oplæring af 40 medarbejdere",
        ],
    },
    {
        "language": "en",
        "language_name": "English",
        "type": "General",
        "scenarios": [
            "Weekly engineering sprint sync with a flaky CI blocker, scope cut for Friday release, and owner assignments",
            "Product + design review debating two onboarding flows and parking mobile layout for next week",
            "Incident postmortem assigning database migration, alerting rules, and customer follow-up",
            "Quarterly roadmap planning with disagreement on hiring vs contractor budget and Q4 risk review",
            "Architecture review for a new event pipeline with latency targets and security sign-off",
        ],
    },
    {
        "language": "da",
        "language_name": "Danish",
        "type": "General",
        "scenarios": [
            "Ugentligt udviklingsmøde om ny mobilapp, forsinket API-integration, testplan og fredagsrelease",
            "Projektmøde om lancering af dansk selvbetjeningsportal med uenighed om bemanding og deadline",
            "Arkitekturmøde om dataplatform hvor sikkerhedsgennemgang udskydes og budgetrisiko drøftes",
            "Statusmøde i ledelsesgruppen om Q4-budget, rekruttering og to forsinkede kundeleverancer",
            "Opfølgning på driftshændelse med fordeling af fejlretning, overvågning og kundekommunikation",
        ],
    },
    {
        "language": "en",
        "language_name": "English",
        "type": "1:1",
        "scenarios": [
            "Engineering manager 1:1 covering promotion readiness, cross-team friction, and next-quarter goals",
            "Product lead 1:1 reviewing stakeholder alignment, workload burnout risk, and delegating sprint triage",
        ],
    },
    {
        "language": "da",
        "language_name": "Danish",
        "type": "1:1",
        "scenarios": [
            "1:1 mellem teamleder og seniorudvikler om ansvarsområder, travlhed i projektet og efteruddannelse",
            "1:1 om samarbejde på tværs af salg og produkt, prioritering af kundeønsker og ferieplanlægning",
        ],
    },
]

MEETING_SCHEMA: dict[str, Any] = {
    "type": "object",
    "properties": {
        "context": {"type": "string"},
        "speakers": {
            "type": "object",
            "additionalProperties": {"type": "string"},
        },
        "passages": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "speaker": {"type": "string"},
                    "text": {"type": "string"},
                },
                "required": ["speaker", "text"],
                "additionalProperties": False,
            },
        },
        "notes": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                },
                "required": ["text"],
                "additionalProperties": False,
            },
        },
        "open_loops": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "kind": {"type": "string", "enum": ["question", "disagreement", "parked"]},
                    "text": {"type": "string"},
                    "turn": {"type": "integer"},
                },
                "required": ["id", "kind", "text", "turn"],
                "additionalProperties": False,
            },
        },
    },
    "required": ["context", "speakers", "passages", "notes", "open_loops"],
    "additionalProperties": False,
}


def from_attune_fixture(path: Path) -> dict[str, Any]:
    """Converts an Attune keyed fixture (like sales-call.json) to canonical shape."""
    raw = json.load(open(path, encoding="utf-8"))
    speakers_raw = raw.get("speakers", {})
    # Map "Speaker 1" -> "P1"
    speaker_map: dict[str, str] = {}
    speakers: dict[str, str] = {}
    for idx, (label, name) in enumerate(speakers_raw.items(), 1):
        pid = f"P{idx}"
        speaker_map[label] = pid
        speakers[pid] = name

    passages = []
    t_cursor = 2.0
    for idx, turn in enumerate(raw.get("turns", []), 1):
        spk_label = turn.get("speaker", "Speaker 1")
        if spk_label not in speaker_map:
            pid = f"P{len(speaker_map) + 1}"
            speaker_map[spk_label] = pid
            speakers[pid] = spk_label
        text = turn["text"].strip()
        start_s = float(turn.get("start_s", t_cursor))
        passages.append(
            {
                "turn": idx,
                "start_s": round(start_s, 1),
                "speaker": speaker_map[spk_label],
                "text": text,
            }
        )
        t_cursor = start_s + max(4.0, len(text.split()) * 0.45)

    return {
        "id": raw["id"],
        "language": raw.get("language", "en"),
        "type": raw.get("type", "General"),
        "context": raw.get("description", ""),
        "speakers": speakers,
        "passages": passages,
        "notes": [],
        "open_loops": [],
        "title_terms": raw.get("title_terms", []),
        "summary_points": raw.get("summary_points", []),
    }


def generate_one_meeting(
    base_url: str,
    model: str,
    api_key: str,
    group: dict[str, Any],
    scenario: str,
    idx: int,
    rng: random.Random,
) -> dict[str, Any]:
    lang = group["language"]
    lang_name = group["language_name"]
    mtype = group["type"]
    n_speakers = 2 if mtype == "1:1" else rng.choice([3, 4])
    speaker_keys = [f"P{i}" for i in range(1, n_speakers + 1)]
    include_notes = rng.random() < 0.35

    system = (
        "You generate realistic, natural multi-speaker meeting transcripts for training a "
        "local meeting assistant. Write authentic spoken dialogue with specific names, "
        "numbers, dates, concrete decisions, explicit action items with owners, risks, "
        "and 1-2 unresolved questions or parked items. Return valid JSON only."
    )
    user = f"""Generate a realistic {lang_name} {mtype} transcript about: {scenario}.

Requirements:
- Language: {lang_name} ONLY (natural spoken {lang_name}, not translated-sounding).
- Speakers: use keys {json.dumps(speaker_keys)} in `speakers` (mapping each key to a realistic first name).
- Write 18 to 26 natural passages in `passages`, using speaker keys from {json.dumps(speaker_keys)}.
- Include concrete numbers, dates, product/project names, at least 1 explicit decision, 2-3 explicit action items with clear owners, 1 risk or concern, and 1-2 open/parked questions.
- Include {"1-2 brief user notes in `notes` (typed by the recorder during the meeting)" if include_notes else "an empty `notes` array []"}.
- Put 1-2 open loops raised during the meeting in `open_loops` (with 1-based `turn` index)."""

    raw = chat_complete(
        base_url,
        model,
        system,
        user,
        api_key=api_key,
        temperature=0.85,
        max_tokens=3072,
        schema=MEETING_SCHEMA,
    )
    data = extract_json(raw)

    passages = []
    t_cursor = 2.0
    for turn_i, p in enumerate(data["passages"], 1):
        spk = p["speaker"]
        if spk not in data["speakers"]:
            spk = speaker_keys[0]
        text = p["text"].strip()
        if not text:
            continue
        passages.append(
            {
                "turn": len(passages) + 1,
                "start_s": round(t_cursor, 1),
                "speaker": spk,
                "text": text,
            }
        )
        t_cursor += max(4.0, len(text.split()) * 0.45)

    if len(passages) < 8:
        raise ValueError(f"too few passages generated ({len(passages)})")

    notes = []
    for n in data.get("notes", []):
        txt = (n.get("text") or "").strip()
        if txt:
            notes.append({"at_s": round(rng.uniform(20.0, max(30.0, t_cursor - 5.0)), 1), "text": txt})

    loops = []
    for lp in data.get("open_loops", [])[:3]:
        t = max(1, min(len(passages), int(lp.get("turn", 1))))
        loops.append(
            {
                "id": lp["id"],
                "kind": lp["kind"],
                "text": lp["text"].strip(),
                "turns": [f"t{t}"],
            }
        )

    return {
        "id": f"synth-{lang}-{idx:04d}",
        "language": lang,
        "type": mtype,
        "context": (data.get("context") or "").strip(),
        "speakers": data["speakers"],
        "passages": passages,
        "notes": notes,
        "open_loops": loops,
    }


def _fetch_hf_rows(dataset: str, config: str, split: str, limit: int) -> list[dict[str, Any]]:
    """Fetches rows from Hugging Face Datasets Server REST API (pure stdlib, no `datasets` pkg)."""
    rows: list[dict[str, Any]] = []
    offset = 0
    while len(rows) < limit:
        batch = min(100, limit - len(rows))
        qs = urllib.parse.urlencode(
            {"dataset": dataset, "config": config, "split": split, "offset": offset, "length": batch}
        )
        url = f"https://datasets-server.huggingface.co/rows?{qs}"
        with urllib.request.urlopen(url, timeout=30) as resp:
            data = json.load(resp)
        chunk = [r["row"] for r in data.get("rows", [])]
        if not chunk:
            break
        rows.extend(chunk)
        offset += len(chunk)
        if len(chunk) < batch:
            break
    return rows


def _import_qmsum(split: str, count: int, max_passages: int) -> list[dict[str, Any]]:
    """Imports real AMI/ICSI/Parliament multi-speaker meetings from pszemraj/qmsum-cleaned."""
    # QMSum has multiple queries per meeting, so fetch extra rows and deduplicate by transcript prefix.
    raw_rows = _fetch_hf_rows("pszemraj/qmsum-cleaned", "default", split, limit=min(500, count * 6))
    seen: set[str] = set()
    meetings: list[dict[str, Any]] = []
    turn_re = re.compile(r"^([A-Za-z0-9 _.\-]{1,40}):\s+(.+)$")

    for row in raw_rows:
        inp = str(row.get("input", "")).strip()
        lines = [ln.strip() for ln in inp.splitlines() if ln.strip()]
        if len(lines) < 5:
            continue
        # First line is the QMSum query; remaining lines are `Speaker: utterance`.
        body_lines = lines[1:]
        sig = hashlib.sha256("\n".join(body_lines[:6]).encode("utf-8")).hexdigest()[:12]
        if sig in seen:
            continue
        seen.add(sig)

        speaker_map: dict[str, str] = {}
        speakers: dict[str, str] = {}
        passages: list[dict[str, Any]] = []
        t_cursor = 2.0
        for ln in body_lines:
            m = turn_re.match(ln)
            if m:
                spk_name, text = m.group(1).strip(), m.group(2).strip()
            else:
                if not passages:
                    continue
                passages[-1]["text"] += " " + ln
                continue
            if spk_name not in speaker_map:
                pid = f"P{len(speaker_map) + 1}"
                speaker_map[spk_name] = pid
                speakers[pid] = spk_name
            passages.append(
                {
                    "turn": len(passages) + 1,
                    "start_s": round(t_cursor, 1),
                    "speaker": speaker_map[spk_name],
                    "text": text,
                }
            )
            t_cursor += max(3.5, len(text.split()) * 0.45)
            if len(passages) >= max_passages:
                break

        if len(passages) < 8:
            continue
        meetings.append(
            {
                "id": f"qmsum-{split}-{sig}",
                "language": "en",
                "type": "General",
                "context": "Real multi-speaker meeting excerpt (QMSum / AMI / ICSI).",
                "speakers": speakers,
                "passages": passages,
                "notes": [],
                "open_loops": [],
                "source": "pszemraj/qmsum-cleaned",
            }
        )
        if len(meetings) >= count:
            break
    return meetings


def _import_meetingbank(split: str, count: int, max_passages: int) -> list[dict[str, Any]]:
    """Imports real city-council meeting excerpts from huuuyeah/meetingbank."""
    raw_rows = _fetch_hf_rows("huuuyeah/meetingbank", "default", split, limit=min(300, count * 2))
    meetings: list[dict[str, Any]] = []
    for row in raw_rows:
        transcript = str(row.get("transcript", "")).strip()
        if len(transcript.split()) < 150:
            continue
        # Split long monologues/transcripts into ~40-word passages alternating P1/P2/P3 at sentence boundaries.
        sents = [s.strip() for s in re.split(r"(?<=[.!?])\s+", transcript) if s.strip()]
        passages: list[dict[str, Any]] = []
        buf: list[str] = []
        t_cursor = 2.0
        for s in sents:
            buf.append(s)
            if sum(len(x.split()) for x in buf) >= 35:
                text = " ".join(buf)
                pid = f"P{(len(passages) % 3) + 1}"
                passages.append(
                    {"turn": len(passages) + 1, "start_s": round(t_cursor, 1), "speaker": pid, "text": text}
                )
                t_cursor += max(4.0, len(text.split()) * 0.45)
                buf = []
                if len(passages) >= max_passages:
                    break
        if len(passages) < 8:
            continue
        uid = str(row.get("uid") or row.get("id") or len(meetings))
        meetings.append(
            {
                "id": f"meetingbank-{split}-{uid}",
                "language": "en",
                "type": "General",
                "context": "Real public council meeting excerpt (MeetingBank).",
                "speakers": {"P1": "Chair", "P2": "Council Member 1", "P3": "Council Member 2"},
                "passages": passages,
                "notes": [],
                "open_loops": [],
                "source": "huuuyeah/meetingbank",
            }
        )
        if len(meetings) >= count:
            break
    return meetings


def _import_folketinget(split: str, count: int, exchanges_per_meeting: int = 6) -> list[dict[str, Any]]:
    """Imports real spoken Danish parliamentary debates from kardosdrur/folketinget-discussions."""
    hf_split = "test" if split in ("test", "validation") else "train"
    raw_rows = _fetch_hf_rows(
        "kardosdrur/folketinget-discussions", "default", hf_split, limit=min(600, count * exchanges_per_meeting)
    )
    meetings: list[dict[str, Any]] = []
    for m_idx in range(0, len(raw_rows), exchanges_per_meeting):
        chunk = raw_rows[m_idx : m_idx + exchanges_per_meeting]
        if len(chunk) < 4:
            break
        passages: list[dict[str, Any]] = []
        t_cursor = 2.0
        for ex_i, row in enumerate(chunk):
            c_txt = str(row.get("comment", "")).strip()
            r_txt = str(row.get("response", "")).strip()
            spk_c = f"P{(ex_i % 2) + 1}"
            spk_r = "P3"
            if c_txt:
                passages.append(
                    {"turn": len(passages) + 1, "start_s": round(t_cursor, 1), "speaker": spk_c, "text": c_txt}
                )
                t_cursor += max(5.0, len(c_txt.split()) * 0.45)
            if r_txt:
                passages.append(
                    {"turn": len(passages) + 1, "start_s": round(t_cursor, 1), "speaker": spk_r, "text": r_txt}
                )
                t_cursor += max(5.0, len(r_txt.split()) * 0.45)
        meetings.append(
            {
                "id": f"folketinget-{hf_split}-{len(meetings) + 1:04d}",
                "language": "da",
                "type": "General",
                "context": "Dansk folketingsdebat (Folketinget).",
                "speakers": {"P1": "Ordfører 1", "P2": "Ordfører 2", "P3": "Minister"},
                "passages": passages,
                "notes": [],
                "open_loops": [],
                "source": "kardosdrur/folketinget-discussions",
            }
        )
        if len(meetings) >= count:
            break
    return meetings


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_fix = sub.add_parser("from-fixture", help="Convert Attune fixture JSON(s) to canonical meetings.jsonl")
    p_fix.add_argument("fixtures", nargs="+")
    p_fix.add_argument("--out", required=True)

    p_hf = sub.add_parser("from-hf", help="Import real public EN/DA meetings from Hugging Face Datasets Server")
    p_hf.add_argument("--source", required=True, choices=["qmsum", "meetingbank", "folketinget"])
    p_hf.add_argument("--split", default="train", choices=["train", "validation", "test"])
    p_hf.add_argument("--count", type=int, default=30)
    p_hf.add_argument("--max-passages", type=int, default=28)
    p_hf.add_argument("--out", required=True)

    p_gen = sub.add_parser("generate", help="Generate synthetic EN + DA meetings via a teacher LLM")
    p_gen.add_argument("--base-url", required=True)
    p_gen.add_argument("--model", required=True)
    p_gen.add_argument("--api-key", default=os.environ.get("OPENAI_API_KEY", "EMPTY"))
    p_gen.add_argument("--count", type=int, default=80)
    p_gen.add_argument("--out", required=True)
    p_gen.add_argument("--seed", type=int, default=42)
    p_gen.add_argument("--workers", type=int, default=1, help="Concurrent generation workers")

    args = ap.parse_args()
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    if args.cmd == "from-fixture":
        with open(out_path, "w", encoding="utf-8") as f:
            for p in args.fixtures:
                rec = from_attune_fixture(Path(p))
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")
                print(f"imported {rec['id']} ({len(rec['passages'])} passages)")
    elif args.cmd == "from-hf":
        if args.source == "qmsum":
            recs = _import_qmsum(args.split, args.count, args.max_passages)
        elif args.source == "meetingbank":
            recs = _import_meetingbank(args.split, args.count, args.max_passages)
        else:
            recs = _import_folketinget(args.split, args.count)
        with open(out_path, "w", encoding="utf-8") as f:
            for rec in recs:
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")
        print(f"Imported {len(recs)} real meetings ({args.source}/{args.split}) -> {out_path}")
    elif args.cmd == "generate":
        from concurrent.futures import ThreadPoolExecutor, as_completed

        rng = random.Random(args.seed)
        jobs = [
            (
                i,
                MEETING_ARCHETYPES[(i - 1) % len(MEETING_ARCHETYPES)],
                rng.choice(MEETING_ARCHETYPES[(i - 1) % len(MEETING_ARCHETYPES)]["scenarios"]),
                random.Random(args.seed + i * 1009),
            )
            for i in range(1, args.count + 1)
        ]

        def _run_job(job: tuple[int, dict[str, Any], str, random.Random]) -> tuple[int, dict[str, Any]]:
            i, group, scenario, job_rng = job
            return i, generate_one_meeting(
                args.base_url, args.model, args.api_key, group, scenario, i, job_rng
            )

        ok = 0
        with open(out_path, "w", encoding="utf-8") as f:
            if args.workers <= 1:
                for job in jobs:
                    try:
                        i, rec = _run_job(job)
                    except Exception as exc:
                        print(f"[warn] meeting {job[0]} failed: {exc}", file=sys.stderr, flush=True)
                        continue
                    f.write(json.dumps(rec, ensure_ascii=False) + "\n")
                    f.flush()
                    ok += 1
                    print(
                        f"[{i}/{args.count}] {rec['id']} ({rec['type']}, {len(rec['passages'])} passages)",
                        flush=True,
                    )
            else:
                with ThreadPoolExecutor(max_workers=args.workers) as pool:
                    futs = {pool.submit(_run_job, job): job[0] for job in jobs}
                    for fut in as_completed(futs):
                        idx = futs[fut]
                        try:
                            i, rec = fut.result()
                        except Exception as exc:
                            print(f"[warn] meeting {idx} failed: {exc}", file=sys.stderr, flush=True)
                            continue
                        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
                        f.flush()
                        ok += 1
                        print(
                            f"[{ok}/{args.count}] {rec['id']} ({rec['type']}, {len(rec['passages'])} passages)",
                            flush=True,
                        )
        print(f"Wrote {ok}/{args.count} meetings to {out_path}")


if __name__ == "__main__":
    main()
