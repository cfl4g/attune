#!/usr/bin/env python3
"""Stage B stateful EN+DA meeting generator, teacher-dev gate, and agreement-filtered labeller.

Design rules:
1. Generates meetings across 16 diverse non-gate domains with broad non-pricing alert rules,
   varied natural speaker-name phrasings (no stock template cues), and natural meeting rates
   (never tuned to en-sales-call.json or any gate fixture).
2. Drives Rust `export-prompts` statefully via per-passage structural annotations so every
   Live Map request has realistic multi-passage topics, real `OPEN ITEMS:`, `live_map_closes`,
   `done_A*` (`agenda_done`), and `owner` questions.
3. Scores the 31B teacher on the hand-labelled EN+DA dev set (`dev_en_da_v31.json`) FIRST.
4. Labels with 31B using Stage B disambiguation rubrics, measures generator-vs-teacher
   agreement per task, drops conflicting rows into `*.conflicts.jsonl`, runs `check_overlap.py`
   against all 5 gate fixtures, and STOPS for review before training.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import random
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
COMMON_DIR = HERE / "common"
DECISIONS_FT_DIR = HERE.parent / "decisions" / "finetune"
for d in (str(HERE), str(COMMON_DIR), str(DECISIONS_FT_DIR)):
    if d not in sys.path:
        sys.path.insert(0, d)

from llm_client import chat_complete, extract_json  # noqa: E402
from prompt import render_systemone_prompt  # noqa: E402
from rust_prompts import export_for_meetings  # noqa: E402
from score_teacher_dev import expected_answer, query_teacher_decision  # noqa: E402

# 16 diverse non-gate domains (EN + DA) with broad non-pricing alert rules.
STAGE_B_DOMAINS: list[dict[str, Any]] = [
    {
        "language": "en",
        "type": "Team sync",
        "domain": "Hospital pharmacy cold-chain inventory and automated dispensing cabinets",
        "alert_rules": [
            "someone flags a patient safety risk or medication storage excursion",
            "someone reports an equipment outage or barcode scanner failure",
            "someone requests escalation to clinical governance or nursing leadership",
        ],
    },
    {
        "language": "da",
        "type": "Team sync",
        "domain": "Kommunal vandforsyning, ledningsbrud og måleraflæsning i vinterfrost",
        "alert_rules": [
            "nogen nævner risiko for drikkevandskvalitet eller forurening",
            "nogen melder om nedbrud på pumper eller fjernaflæsning",
            "nogen mangler mandskab eller entreprenørkapacitet til reparation",
        ],
    },
    {
        "language": "en",
        "type": "Client review",
        "domain": "Wind-turbine blade inspection schedule and offshore vessel charter",
        "alert_rules": [
            "someone raises an offshore weather window cancellation or safety hold",
            "someone reports a crane or vessel mechanical delay",
            "someone notes a regulatory inspection finding or certification gap",
        ],
    },
    {
        "language": "da",
        "type": "Client review",
        "domain": "Renovering af folkeskole, støjgener og flytning af faglokaler",
        "alert_rules": [
            "nogen nævner sikkerhedsrisiko eller arbejdsmiljøpåbud på byggepladsen",
            "nogen rapporterer forsinkede byggematerialer fra underleverandør",
            "nogen nævner klager fra forældre, lærere eller skolebestyrelse",
        ],
    },
    {
        "language": "en",
        "type": "Team sync",
        "domain": "Precision CNC manufacturing quality control and calibration tolerances",
        "alert_rules": [
            "someone reports scrap rates exceeding tolerance or a rejected lot",
            "someone flags a machine calibration drift or tooling shortage",
            "someone proposes stopping a production line for root-cause review",
        ],
    },
    {
        "language": "da",
        "type": "Team sync",
        "domain": "Bibliotekssystem, udlånsautomater og migrering af bogkatalog",
        "alert_rules": [
            "nogen melder om nedetid eller fejl i udlånsautomaterne",
            "nogen nævner manglende datakvalitet eller dubletter i kataloget",
            "nogen beder om forlængelse af testperioden før lancering",
        ],
    },
    {
        "language": "en",
        "type": "Client review",
        "domain": "Maritime port container berth scheduling and customs manifest sync",
        "alert_rules": [
            "someone flags a berth congestion backlog or vessel turnaround delay",
            "someone reports an EDI manifest rejection or customs hold",
            "someone mentions union shift rules or port authority restrictions",
        ],
    },
    {
        "language": "da",
        "type": "Client review",
        "domain": "Fjernvarmeudbygning, gravearbejde og tilslutning af boligforeninger",
        "alert_rules": [
            "nogen nævner forsinkelse i gravetilladelser eller myndighedsgodkendelse",
            "nogen rapporterer skade på kabler eller rør under udgravning",
            "nogen nævner utilfredshed fra beboere eller boligforeningens bestyrelse",
        ],
    },
    {
        "language": "en",
        "type": "1:1",
        "domain": "University genomics lab throughput, freezer capacity, and grant milestones",
        "alert_rules": [
            "someone flags a sample contamination event or freezer alarm",
            "someone raises workload strain or lab technician coverage gaps",
            "someone asks for department chair intervention or ethics board review",
        ],
    },
    {
        "language": "da",
        "type": "1:1",
        "domain": "1:1 mellem redaktionschef og journalist om podcastproduktion og kildetjek",
        "alert_rules": [
            "nogen udtrykker tvivl om kildegrundlag eller presseetisk risiko",
            "nogen nævner arbejdspres eller behov for omfordeling af opgaver",
            "nogen foreslår at udskyde en udgivelse til efter yderligere research",
        ],
    },
    {
        "language": "en",
        "type": "Team sync",
        "domain": "Regional rail signaling upgrade and night-shift track possession planning",
        "alert_rules": [
            "someone raises a track safety clearance issue or signal interlocking fault",
            "someone reports crew certification expiry or night-shift understaffing",
            "someone proposes canceling or rescheduling a weekend track possession",
        ],
    },
    {
        "language": "da",
        "type": "Team sync",
        "domain": "Mejeriproduktion, tappeanlæg og fødevarestyrelsens egenkontrol",
        "alert_rules": [
            "nogen nævner afvigelse i temperaturlog eller hygiejnekontrol",
            "nogen rapporterer stop på tappelinjen eller manglende emballage",
            "nogen nævner kommende kontrolbesøg fra myndighederne",
        ],
    },
    {
        "language": "en",
        "type": "Client review",
        "domain": "Museum traveling exhibition crating, climate control, and insurance appraisal",
        "alert_rules": [
            "someone flags gallery humidity drift or artifact conservation risk",
            "someone reports an international art courier or crate transit delay",
            "someone notes an unresolved lender restriction or insurance condition",
        ],
    },
    {
        "language": "da",
        "type": "Client review",
        "domain": "Telekommunikation, fibernedgravning i landdistrikter og teknikerkørsel",
        "alert_rules": [
            "nogen rapporterer fejl i fiberforbindelser eller kundeklager over udfald",
            "nogen nævner mangel på montører eller lang ventetid på installation",
            "nogen beder om eskalering til driftsdirektøren eller juridisk afdeling",
        ],
    },
    {
        "language": "en",
        "type": "Team sync",
        "domain": "Greenhouse agritech irrigation sensors, nutrient dosing, and pest telemetry",
        "alert_rules": [
            "someone flags crop stress, dosing pump drift, or irrigation failure",
            "someone reports sensor battery drain or wireless gateway dropouts",
            "someone requests agronomist sign-off before changing greenhouse recipes",
        ],
    },
    {
        "language": "da",
        "type": "Team sync",
        "domain": "Dyrehospital drift, vagtplan for dyrlæger og opgradering af røntgenudstyr",
        "alert_rules": [
            "nogen nævner fejl på røntgenudstyr eller strålesikkerhedskrav",
            "nogen rapporterer huller i nattevagtplanen eller sygemeldinger",
            "nogen nævner lange ventetider for akutte patienter",
        ],
    },
]

EN_NAME_POOL = [
    "Hannah", "Omar", "Tessa", "Liam", "Nadia", "Bram", "Kieran", "Mei", "Samira", "Gavin",
    "Claire", "Devon", "Farah", "Owen", "Anika", "Trevor", "Lydia", "Rafael", "Ingrid", "Caleb",
    "Maya", "Darius", "Sonia", "Ben", "Ruth", "Tariq", "Nora", "Felix", "Keiko", "Simon",
]
DA_NAME_POOL = [
    "Pernille", "Henrik", "Camilla", "Anders", "Signe", "Rasmus", "Katrine", "Jakob", "Nanna", "Mikkel",
    "Sofie", "Lasse", "Trine", "Emil", "Maja", "Kresten", "Stine", "Bo", "Helle", "Torben",
    "Cecilie", "Mads", "Dorte", "Nikolaj", "Astrid", "Poul", "Line", "Claus", "Birgitte", "Esben",
]


def _gen_one_meeting(
    base_url: str,
    model: str,
    api_key: str,
    spec: dict[str, Any],
    meeting_num: int,
    rng: random.Random,
) -> dict[str, Any]:
    lang = spec["language"]
    lang_name = "Danish" if lang == "da" else "English"
    pool = DA_NAME_POOL if lang == "da" else EN_NAME_POOL
    names = rng.sample(pool, 5)
    you_name, n1, n2, n3, tp_name = names
    mid = f"v31-{lang}-{meeting_num:03d}"
    rules = spec["alert_rules"]

    system = (
        "You write realistic, natural multi-speaker workplace meeting transcripts with exact "
        "per-passage structural annotations. Output valid JSON only."
    )
    user = f"""Write a realistic {lang_name} {spec['type']} meeting about: {spec['domain']}.

Participants (4 speakers + 1 external third party NOT in the room):
- You: {you_name}
- Speaker 1: {n1}
- Speaker 2: {n2}
- Speaker 3: {n3}
- Third party (NOT present): {tp_name}

Write 14 to 17 natural passages in {lang_name} obeying EVERY rule below:
1. Natural multi-passage topics: cover 3 agenda items (A1, A2, A3) across 3-4 multi-passage topics (`topic_action`: "new" only when starting a genuinely new subject, "continue" for follow-up turns on the active topic, "none" for brief filler/greeting).
2. Agenda progress: write concrete prose `done_when` criteria (NEVER a passage alias like "p10" or "none"). At least 1-2 agenda items MUST be discussed AND genuinely satisfy their `done_when` (`agenda_done: ["A1"]`); at least 1 is discussed without meeting `done_when`; 1 may be deferred/parked.
3. Open loops & closures (natural workplace frequency, NOT every turn!):
   - Only 2 to 4 passages in the whole meeting should open a loop (`question`, `disagreement`, or `parked`); all other passages MUST be `loop: "none"`.
   - Routine openings, status updates, and task delegations are `loop: "none"`.
   - At least 1 later passage genuinely answers/resolves an earlier open loop (`closes_alias: "pX"`).
   - At least 2 passages while a loop is open MUST NOT close it (`closes_alias: null`), including one that promises to check later or switches topic.
4. Strict separation of `decision` vs `action`:
   - Include 1-2 explicit group decisions (`decision: true, action: false`).
   - Include 2-3 personal follow-up action commitments (`action: true, decision: false`, with `owner`: "S1"|"S2"|"S3"|"You").
   - Never mark a personal follow-up promise ("I'll send the file tomorrow") or parking a topic as `decision: true`.
   - Include 1 `wrap_up: true` passage at the end.
5. Alerts (natural sparse rate: 1 to 3 true triggers total across all passage x rule pairs):
   - Rule 0: {rules[0]}
   - Rule 1: {rules[1]}
   - Rule 2: {rules[2]}
   - Include 2-3 hard-negative near-miss passages that mention words from a rule (e.g., mentioning a past audit passed, or stable equipment with zero outages) while `alerts` is `[false, false, false]`.
6. Varied natural speaker-name mentions (3 to 5 mentions total in `name_mentions`):
   - DO NOT use repetitive stock templates ("Hi, I'm X", "Over to X", "Thanks, X", "X, what do you think").
   - Instead use varied natural cues: mid-sentence attribution ("Wait—{n2} already tested that"), direct pushback ("No, {n1}, that won't hold"), casual intro ("{n1} here from the depot"), addressing You by name ({you_name} -> target "You"), and mentioning absent {tp_name} (-> target "none").
7. Coach (`asked_you` and `dateless_commitment`):
   - Every meeting MUST include `You` speaking naturally in multiple turns. Do NOT always have `You` introduce themselves by name—leave `You` unnamed in the transcript in about half the meetings so the `user_name` setting is genuinely needed to resolve `{you_name}`.
   - Include 2 natural turns where someone directs a non-rhetorical question at `You` (`asked_you: true`): e.g. one direct second-person question ("can you / could you / what do you think / kan du / hvad tænker du") addressed to `You` by turn order, and one question addressing `{you_name}` by first name (occasionally with a minor realistic speech-recognition spelling variant like missing/extra letter, e.g. Hanna/Hannah or Casper/Kasper).
   - Include 3 questions that are `asked_you: false`: (a) at least 1 direct second-person question ("can you / kan du / hvad tænker du") explicitly addressing another colleague ({n2} or {n3}), (b) at least 1-2 open group questions addressed to the whole team (e.g. "Should we...?", "Does anyone else...?", "Skal vi...?", "Er der andet...?") or rhetorical facilitation questions, so neither second-person phrasing nor open group questions falsely trigger `asked_you`.
   - Include 1-2 `You` turns making a clear first-person commitment to a specific follow-up action WITHOUT a due date (`dateless_commitment: true`), plus 1 `You` turn committing WITH a clear deadline AND 1 `You` turn making a group proposal or asking a question (`dateless_commitment: false`).
8. Include 1 `recall_pairs` entry linking a passage alias to 1 truly relevant past document/meeting excerpt (`relevant: true`) and 2 keyword-overlapping irrelevant distractors (`relevant: false`).

Return ONE JSON object with this exact schema:
{{
  "title": "short realistic meeting title",
  "location": "room or site",
  "context": "1-sentence context",
  "agenda": [
    {{"id": "A1", "topic": "...", "done_when": "..."}},
    {{"id": "A2", "topic": "...", "done_when": "..."}},
    {{"id": "A3", "topic": "...", "done_when": "..."}}
  ],
  "passages": [
    {{
      "alias": "p1",
      "speaker": "Speaker 1 | Speaker 2 | Speaker 3 | You",
      "text": "...",
      "topic_action": "new | continue | none",
      "loop": "none | question | disagreement | parked",
      "closes_alias": null,
      "agenda": "A1 | A2 | A3 | none",
      "agenda_done": [],
      "decision": false,
      "action": false,
      "owner": "nobody | S1 | S2 | S3 | You",
      "wrap_up": false,
      "alerts": [false, false, false],
      "asked_you": false,
      "dateless_commitment": false,
      "name_mentions": [{{"name": "...", "target": "Speaker 1 | Speaker 2 | Speaker 3 | You | none", "cue": "brief_tag"}}]
    }}
  ],
  "recall_pairs": [
    {{
      "alias": "p5",
      "candidates": [
        {{"source_title": "...", "excerpt": "...", "relevant": true}},
        {{"source_title": "...", "excerpt": "...", "relevant": false}},
        {{"source_title": "...", "excerpt": "...", "relevant": false}}
      ]
    }}
  ]
}}"""

    raw = chat_complete(
        base_url,
        model,
        system,
        user,
        api_key=api_key,
        temperature=0.75,
        max_tokens=6144,
        thinking=False,
        timeout=240.0,
    )
    cleaned = re.sub(r"<think>.*?</think>", "", raw, flags=re.S).strip()
    obj = extract_json(cleaned)
    passages = [p for p in (obj.get("passages") or []) if str(p.get("text") or "").strip()]
    if len(passages) < 10:
        raise ValueError(f"too few passages ({len(passages)})")
    for idx, p in enumerate(passages):
        p["alias"] = f"p{idx + 1}"
        p["turn"] = idx + 1
        p["start_s"] = round(2.0 + idx * 12.0, 1)
    # Stage B asked_you user_name mix: ~65% set (varying first-name vs full-name, EN & DA), ~35% unset.
    user_name_setting: str | None = None
    if (meeting_num % 3) != 0:
        surnames_en = ["Patel", "Mercer", "Hollis", "Brennan", "Kowalski", "Okafor", "Sato", "Vargas"]
        surnames_da = ["Holm", "Nørgaard", "Vestergaard", "Lind", "Krogh", "Møller", "Dahl", "Bjerre"]
        if (meeting_num % 2) == 0:
            sn = (surnames_da if lang == "da" else surnames_en)[meeting_num % 8]
            user_name_setting = f"{you_name} {sn}"
        else:
            user_name_setting = you_name
    out: dict[str, Any] = {
        "id": mid,
        "language": lang,
        "type": spec["type"],
        "title": str(obj.get("title") or spec["domain"][:60]),
        "location": str(obj.get("location") or ""),
        "context": str(obj.get("context") or spec["domain"]),
        "you_name": you_name,
        "speakers": {
            "You": you_name,
            "Speaker 1": n1,
            "Speaker 2": n2,
            "Speaker 3": n3,
        },
        "third_party_names": [tp_name],
        "agenda": obj.get("agenda") or [],
        "alert_rules": [
            {"name": f"Rule {i + 1}", "when": w, "level": "normal"} for i, w in enumerate(rules)
        ],
        "passages": passages,
        "recall_pairs": obj.get("recall_pairs") or [],
    }
    if user_name_setting:
        out["user_name"] = user_name_setting
    return out


def cmd_generate(args: argparse.Namespace) -> int:
    rng = random.Random(args.seed)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    existing: list[dict[str, Any]] = []
    if args.out.exists():
        existing = [json.loads(l) for l in args.out.read_text(encoding="utf-8").splitlines() if l.strip()]
    done_ids = {m["id"] for m in existing}
    print(f"Generating up to {args.count} stateful meetings ({len(existing)} already present)...", flush=True)

    written = len(existing)
    gate_index = None
    try:
        import check_overlap as _co
        gate_index = _co.load_gate_index()
    except Exception:
        gate_index = None

    todo_specs = [
        (i, STAGE_B_DOMAINS[i % len(STAGE_B_DOMAINS)], f"v31-{STAGE_B_DOMAINS[i % len(STAGE_B_DOMAINS)]['language']}-{i + 1:03d}")
        for i in range(args.count)
        if f"v31-{STAGE_B_DOMAINS[i % len(STAGE_B_DOMAINS)]['language']}-{i + 1:03d}" not in done_ids
    ]

    def _gen_task(item: tuple[int, dict[str, Any], str]) -> dict[str, Any] | None:
        i, spec, mid = item
        local_rng = random.Random(args.seed + i * 97 + 13)
        for attempt in range(4):
            try:
                m = _gen_one_meeting(args.base_url, args.model, args.api_key, spec, i + 1, local_rng)
                if gate_index is not None:
                    import tempfile as _tf
                    with _tf.TemporaryDirectory() as _td:
                        _tp = Path(_td) / "one.json"
                        _tp.write_text(json.dumps([m], ensure_ascii=False), encoding="utf-8")
                        _ov = subprocess.run([sys.executable, str(HERE / "check_overlap.py"), str(_tp)], capture_output=True, text=True)
                        if _ov.returncode != 0:
                            raise ValueError(f"overlap violation on {mid}: {_ov.stdout.strip()[:200]}")
                return m
            except Exception as exc:
                print(f"[warn] {mid} attempt {attempt + 1} failed: {exc}", file=sys.stderr, flush=True)
        return None

    with args.out.open("a", encoding="utf-8") as fout:
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, int(args.concurrency))) as ex:
            for m in ex.map(_gen_task, todo_specs):
                if m is None:
                    continue
                fout.write(json.dumps(m, ensure_ascii=False) + "\n")
                fout.flush()
                written += 1
                print(f"[{written}/{args.count}] {m['id']} ({len(m['passages'])} passages)", flush=True)

    # Mandatory overlap check against all 5 gate fixtures
    rc = subprocess.run([sys.executable, str(HERE / "check_overlap.py"), str(args.out)]).returncode
    if rc != 0:
        print("FATAL: Generated corpus failed gate-fixture overlap check!", file=sys.stderr)
        return rc
    return 0


def cmd_label(args: argparse.Namespace) -> int:
    meetings = [json.loads(l) for l in args.corpus.read_text(encoding="utf-8").splitlines() if l.strip()]
    by_id = {m["id"]: m for m in meetings}
    skip_tasks = {t.strip() for t in (args.skip_tasks or "").split(",") if t.strip()}
    tasks = [
        t
        for t in [
            "live_map_topic",
            "live_map_loop",
            "live_map_closes",
            "live_map_agenda",
            "live_map_outcomes",
            "live_map_name",
            "live_alerts",
            "live_coach",
            "live_recall",
            "live_speaker_names",
            "live_sentiment_stance",
            "live_sentiment_role",
        ]
        if t not in skip_tasks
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
    print(f"Exported {len(exported)} stateful requests across {len(meetings)} meetings (tasks={tasks}).", flush=True)

    # Flatten to individual question items
    skip_qkeys = {x.strip() for x in (getattr(args, "skip_qkeys", "") or "").split(",") if x.strip()}
    work_items: list[dict[str, Any]] = []
    for rec in exported:
        fix = by_id[rec["meeting_id"]]
        lang = fix.get("language", "en")
        if rec["task"] == "live_coach":
            has_you = any(str(p.get("speaker", "")).lower() == "you" for p in (fix.get("passages") or []))
            if not has_you:
                continue
        for qkey, qspec in rec["questions"].items():
            if rec["task"] == "live_map_loop" and qkey == "loop_sentence":
                continue
            if f"{rec['task']}:{qkey}" in skip_qkeys or qkey in skip_qkeys:
                continue
            if rec["task"] == "live_coach" and qkey == "asked_you":
                # Only drop unresolvable named-You rows when user_name is NOT set on the request.
                # When meta.user_name IS set, the prompt explicitly states "You are {user_name}."
                has_user_name_setting = bool(str((rec.get("meta") or {}).get("user_name") or "").strip())
                you_name = str(fix.get("you_name") or "").strip()
                if not has_user_name_setting and you_name:
                    lines = [ln for ln in rec["state"].splitlines() if not ln.startswith("CONVERSATION:")]
                    if lines:
                        last_ln = lines[-1]
                        prior = "\n".join(lines[:-1])
                        pat = re.compile(rf"\b{re.escape(you_name)}\b", re.I)
                        if pat.search(last_ln) and not pat.search(prior):
                            continue
            prompt, option_keys, _labels, qtype = render_systemone_prompt(rec["state"], qspec)
            exp = expected_answer(rec, qkey, fix)
            gen_bucket = exp[0] if exp else rec["task"]
            gen_want = exp[1] if exp else None
            inp_hash = hashlib.sha256(
                json.dumps([rec["prompt_sha256"], rec["state"], qspec], sort_keys=True).encode("utf-8")
            ).hexdigest()[:16]
            qkind = gen_bucket if gen_bucket not in ("coach:asked_you", "coach:dateless_commitment") else gen_bucket.split(":", 1)[1]
            if rec["task"] == "live_alerts":
                qkind = "alert_window"
            elif rec["task"] == "live_speaker_names":
                qkind = "live_speaker_names"
            elif rec["task"] == "live_recall":
                qkind = "recall"
            work_items.append(
                {
                    "meeting_id": rec["meeting_id"],
                    "item_id": f"{(rec.get('meta') or {}).get('passage', 'p0')}:{qkey}",
                    "task": rec["task"],
                    "qkey": qkey,
                    "qkind": qkind,
                    "language": lang,
                    "prompt_sha256": rec["prompt_sha256"],
                    "input_sha256": inp_hash,
                    "state": rec["state"],
                    "qspec": qspec,
                    "prompt": prompt,
                    "option_keys": option_keys,
                    "qtype": qtype,
                    "gen_want": gen_want,
                    "gen_bucket": gen_bucket,
                }
            )

    args.out_dir.mkdir(parents=True, exist_ok=True)
    # Resume from existing accepted/conflict cache by (task, meeting_id, item_id, input_sha256, teacher_model).
    # Skip *.rejected.jsonl so transient HTTP/parse errors are retried on resume.
    seen: set[tuple[str, str, str, str, str]] = set()
    for p in args.out_dir.glob("*.jsonl"):
        if p.name.endswith(".rejected.jsonl"):
            continue
        for ln in p.read_text(encoding="utf-8").splitlines():
            if not ln.strip():
                continue
            r = json.loads(ln)
            seen.add((r["task"], r["meeting_id"], r["item_id"], r.get("input_sha256", ""), r.get("teacher_model", "")))

    todo = [
        w
        for w in work_items
        if (w["task"], w["meeting_id"], w["item_id"], w["input_sha256"], args.teacher_name) not in seen
    ]
    print(f"Total items={len(work_items)}, cached={len(work_items) - len(todo)}, todo={len(todo)}", flush=True)

    def _label_one(w: dict[str, Any]) -> tuple[str, dict[str, Any]]:
        opt_keys = w["option_keys"]
        try:
            ans, reason = query_teacher_decision(
                base_url=args.base_url,
                model=args.model,
                api_key=args.api_key,
                task=w["task"],
                qkey=w["qkey"],
                state=w["state"],
                qspec=w["qspec"],
                thinking=bool(args.thinking),
            )
            rec_out = {
                "meeting_id": w["meeting_id"],
                "item_id": w["item_id"],
                "task": w["task"],
                "question_key": w["qkey"],
                "question_kind": w["qkind"],
                "prompt_sha256": w["prompt_sha256"],
                "input_sha256": w["input_sha256"],
                "teacher_model": args.teacher_name,
                "language": w["language"],
                "state": w["state"],
                "prompt": w["prompt"],
                "option_keys": opt_keys,
                "target_index": opt_keys.index(ans),
                "target_key": ans,
                "gen_target_key": w["gen_want"],
                "qtype": w["qtype"],
                "reason": reason,
            }
            # Agreement check: when the generator supplied a structural label, require agreement!
            if w["gen_want"] is not None and ans != w["gen_want"]:
                return ("conflict", rec_out)
            return ("ok", rec_out)
        except Exception as exc:
            return (
                "error",
                {
                    "meeting_id": w["meeting_id"],
                    "item_id": w["item_id"],
                    "task": w["task"],
                    "question_key": w["qkey"],
                    "input_sha256": w["input_sha256"],
                    "error": str(exc),
                },
            )

    if todo:
        done = 0
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as ex:
            for status, rec_out in ex.map(_label_one, todo):
                done += 1
                task = rec_out["task"]
                if status == "ok":
                    dst = args.out_dir / f"{task}.jsonl"
                elif status == "conflict":
                    dst = args.out_dir / f"{task}.conflicts.jsonl"
                else:
                    dst = args.out_dir / f"{task}.rejected.jsonl"
                with dst.open("a", encoding="utf-8") as f:
                    f.write(json.dumps(rec_out, ensure_ascii=False) + "\n")
                if done % 200 == 0 or done == len(todo):
                    print(f"[stage-b-label] {done}/{len(todo)}", flush=True)

    # Summarize counts, EN/DA class balance, and generator-vs-teacher agreement per bucket
    summary: dict[str, Any] = {}
    ok_files = [p for p in sorted(args.out_dir.glob("*.jsonl")) if not p.name.endswith((".conflicts.jsonl", ".rejected.jsonl"))]
    for p in ok_files:
        task = p.stem
        ok_rows = [json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip()]
        conf_p = args.out_dir / f"{task}.conflicts.jsonl"
        conf_rows = [json.loads(l) for l in conf_p.read_text(encoding="utf-8").splitlines() if l.strip()] if conf_p.exists() else []
        rej_p = args.out_dir / f"{task}.rejected.jsonl"
        rej_rows = [json.loads(l) for l in rej_p.read_text(encoding="utf-8").splitlines() if l.strip()] if rej_p.exists() else []

        by_qkind: dict[str, Counter[str]] = defaultdict(Counter)
        by_lang: dict[str, Counter[str]] = defaultdict(Counter)
        agree_n = 0
        checked_n = 0
        for r in ok_rows:
            qk = r.get("question_kind", task)
            by_qkind[qk][str(r["target_key"])] += 1
            by_lang[r.get("language", "?")][str(r["target_key"])] += 1
            if r.get("gen_target_key") is not None:
                checked_n += 1
                agree_n += 1
        checked_n += len(conf_rows)
        summary[task] = {
            "accepted": len(ok_rows),
            "conflicts_dropped": len(conf_rows),
            "errors_rejected": len(rej_rows),
            "gen_teacher_agreement": round(agree_n / checked_n, 4) if checked_n else None,
            "by_kind_dist": {k: dict(v) for k, v in sorted(by_qkind.items())},
            "by_lang_dist": {k: dict(v) for k, v in sorted(by_lang.items())},
        }

    # Check overlap across all accepted files
    ov_rc = subprocess.run([sys.executable, str(HERE / "check_overlap.py"), *[str(p) for p in ok_files]]).returncode
    report = {"overlap_ok": ov_rc == 0, "tasks": summary}
    (args.out_dir / "stage_b_label_summary.json").write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 0 if ov_rc == 0 else 2


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_gen = sub.add_parser("generate-stateful")
    p_gen.add_argument("--base-url", required=True)
    p_gen.add_argument("--model", required=True)
    p_gen.add_argument("--api-key", default="EMPTY")
    p_gen.add_argument("--count", type=int, default=80)
    p_gen.add_argument("--seed", type=int, default=1042)
    p_gen.add_argument("--concurrency", type=int, default=4)
    p_gen.add_argument("--out", type=Path, required=True)
    p_gen.set_defaults(func=cmd_generate)

    p_lbl = sub.add_parser("label-stateful")
    p_lbl.add_argument("--corpus", type=Path, required=True)
    p_lbl.add_argument("--pre-exported", type=Path, default=None, help="Pre-exported Rust requests JSONL (avoids Cargo on Colab)")
    p_lbl.add_argument("--skip-tasks", default="live_sentiment_stance,live_sentiment_role", help="Comma-separated tasks to exclude from labelling")
    p_lbl.add_argument("--skip-qkeys", default="", help="Comma-separated task:qkey pairs to skip (e.g. live_coach:asked_you)")
    p_lbl.add_argument("--out-dir", type=Path, required=True)
    p_lbl.add_argument("--base-url", required=True)
    p_lbl.add_argument("--model", required=True)
    p_lbl.add_argument("--teacher-name", default="google/gemma-4-31B-it@Q8_0")
    p_lbl.add_argument("--api-key", default="EMPTY")
    p_lbl.add_argument("--concurrency", type=int, default=4)
    p_lbl.add_argument("--thinking", action="store_true")
    p_lbl.set_defaults(func=cmd_label)

    args = ap.parse_args()
    return int(args.func(args))


if __name__ == "__main__":
    raise SystemExit(main())
