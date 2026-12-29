#!/usr/bin/env python3
"""Build the Lightning v3.2 surgical asked_you training & validation dataset.

Leaves every non-asked_you task byte-identical to v3.1b. For asked_you:
  1. Keeps all 311 train + 54 val v3.1b asked_you rows (0/67 closest negative
     rows audited in v3.1b were mislabelled; the failure was purely a 91.4%
     name-in-turn mix bias).
  2. Rescues 2 clear unnamed turn-order positives from Stage B's cached
     live_coach.conflicts.jsonl whose meetings are strictly in v3.1b train
     (`v31-en-013:p4:asked_you` [withname] and `v31-en-057:p14:asked_you`
     [noname]).
  3. Exports 20 fresh, hand-checked EN+DA meetings from
     `bench/finetune/data/v32_coach_supplement.json` (16 train, 4 val) through
     the real Rust `export-prompts --tasks=live_coach` binary on CPU (no
     teacher GPU required), verifying exact `prompt_sha256` match and zero
     meeting leakage.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import tempfile
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
EXPECTED_COACH_PROMPT_SHA = "c6d1750da53cb32747f64df80826138d43df0dacaab6de35a64a3340f81d126d"

RESCUED_CONFLICT_KEYS = {
    ("v31-en-013", "p4:asked_you"),
    ("v31-en-057", "p14:asked_you"),
}

SYSTEM_PROMPT = (
    "You are a decision engine. You read a record and answer one question about it "
    "by choosing exactly one option. Reply with a single letter."
)


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    with path.open(encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def write_jsonl(path: Path, rows: list[dict[str, Any]]) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as f:
        for r in rows:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def format_noul_prompt(state: str, instructions: str) -> str:
    return (
        f"<|im_start|>system\n{SYSTEM_PROMPT}<|im_end|>\n"
        f"<|im_start|>user\nrecord: {state}\n"
        f"question: {instructions}\n"
        f"options:\n"
        f"A) true: the statement holds\n"
        f"B) false: it does not<|im_end|>\n"
        f"<|im_start|>assistant\n<think>\n\n</think>\n\nAnswer:"
    )


def input_sha(state: str, instructions: str) -> str:
    return hashlib.sha256(f"{state}\n---\n{instructions}".encode("utf-8")).hexdigest()[:16]


def resolve_export_bin(explicit: str | None) -> Path:
    if explicit:
        p = Path(explicit)
        if not p.exists():
            raise FileNotFoundError(f"export-prompts binary not found: {p}")
        return p
    env = os.environ.get("ATTUNE_EXPORT_PROMPTS_BIN")
    if env and Path(env).exists():
        return Path(env)
    default = ROOT / "target/export-prompts"
    if default.exists():
        return default
    raise FileNotFoundError(
        "Could not locate target/export-prompts; pass --export-bin or set ATTUNE_EXPORT_PROMPTS_BIN."
    )


def export_supplement(
    supplement_path: Path,
    export_bin: Path,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    data = json.loads(supplement_path.read_text(encoding="utf-8"))
    meetings: list[dict[str, Any]] = data["meetings"]

    # Map meeting_id -> metadata & labels, and build exporter input JSONL.
    # For half the meetings (even index within each split), use resolved speaker
    # names if provided so v3.2 sees both `Speaker N` and resolved names.
    mtg_by_id: dict[str, dict[str, Any]] = {}
    export_inputs: list[dict[str, Any]] = []
    for idx, m in enumerate(meetings):
        mid = m["id"]
        if mid in mtg_by_id:
            raise ValueError(f"Duplicate meeting_id in supplement: {mid}")
        mtg_by_id[mid] = m

        spk_map = m.get("speakers") or {}
        use_named_speakers = bool(spk_map) and (idx % 2 == 1)
        passages_out = []
        for p in m["passages"]:
            spk = p["speaker"]
            if use_named_speakers and spk != "You" and spk in spk_map:
                spk = spk_map[spk]
            passages_out.append({"id": p["id"], "speaker": spk, "text": p["text"]})

        rec: dict[str, Any] = {
            "id": mid,
            "language": m["language"],
            "passages": passages_out,
        }
        if m.get("user_name"):
            rec["user_name"] = m["user_name"]
        export_inputs.append(rec)

    with tempfile.TemporaryDirectory(prefix="v32-export-") as td:
        in_p = Path(td) / "supplement_meetings.jsonl"
        out_p = Path(td) / "exported_coach.jsonl"
        with in_p.open("w", encoding="utf-8") as f:
            for rec in export_inputs:
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")

        res = subprocess.run(
            [str(export_bin), str(in_p), "--tasks=live_coach", f"--out={out_p}"],
            capture_output=True,
            text=True,
            check=False,
        )
        if res.returncode != 0:
            raise RuntimeError(f"export-prompts failed (rc={res.returncode}): {res.stderr}")
        exported = load_jsonl(out_p)

    # Index exported asked_you items by (meeting_id, passage_id)
    exp_map: dict[tuple[str, str], dict[str, Any]] = {}
    for item in exported:
        qs = item.get("questions") or {}
        if "asked_you" not in qs:
            continue
        sha = item.get("prompt_sha256", "")
        if sha != EXPECTED_COACH_PROMPT_SHA:
            raise ValueError(
                f"prompt_sha256 mismatch for {item.get('meeting_id')}: {sha} != {EXPECTED_COACH_PROMPT_SHA}"
            )
        pid = (item.get("meta") or {}).get("passage")
        if not pid:
            raise ValueError(f"Missing meta.passage in exported record: {item}")
        exp_map[(item["meeting_id"], pid)] = item

    train_rows: list[dict[str, Any]] = []
    val_rows: list[dict[str, Any]] = []
    for m in meetings:
        mid = m["id"]
        split = m["split"]
        lang = m["language"]
        labels = m["labels"]
        for pid, spec in labels.items():
            key = (mid, pid)
            if key not in exp_map:
                raise KeyError(
                    f"Labelled passage {mid}:{pid} was not exported as asked_you by Rust export-prompts"
                )
            item = exp_map[key]
            qobj = item["questions"]["asked_you"]
            instructions = qobj["instructions"]
            state = item["state"]
            is_true = bool(spec["asked_you"])
            target_key = "true" if is_true else "false"
            row = {
                "meeting_id": mid,
                "item_id": f"{pid}:asked_you",
                "task": "live_coach",
                "question_key": "asked_you",
                "question_kind": "asked_you",
                "prompt_sha256": item["prompt_sha256"],
                "input_sha256": input_sha(state, instructions),
                "teacher_model": "hand_checked_v32",
                "language": lang,
                "state": state,
                "prompt": format_noul_prompt(state, instructions),
                "option_keys": ["true", "false"],
                "target_index": 0 if is_true else 1,
                "target_key": target_key,
                "gen_target_key": target_key,
                "qtype": "noul",
                "reason": spec["reason"],
                "pattern": spec.get("pattern", ""),
                "source": "v32_coach_supplement",
            }
            if split == "train":
                train_rows.append(row)
            elif split == "val":
                val_rows.append(row)
            else:
                raise ValueError(f"Unknown split {split!r} for {mid}")

    return train_rows, val_rows


def rescue_conflicts(
    conflicts_path: Path,
    train_mids: set[str],
    val_mids: set[str],
    existing_train_keys: set[tuple[str, str]],
) -> list[dict[str, Any]]:
    rescued: list[dict[str, Any]] = []
    found_keys: set[tuple[str, str]] = set()
    for r in load_jsonl(conflicts_path):
        k = (r.get("meeting_id", ""), r.get("item_id", ""))
        if k not in RESCUED_CONFLICT_KEYS:
            continue
        mid, iid = k
        if mid in val_mids or mid not in train_mids:
            raise ValueError(f"Rescued conflict {k} does not belong strictly to v31b train split")
        if k in existing_train_keys:
            raise ValueError(f"Rescued conflict {k} already exists in v31b train split")
        fixed = dict(r)
        fixed["target_key"] = "true"
        fixed["target_index"] = 0
        fixed["gen_target_key"] = "true"
        fixed["source"] = "stage_b_31b_rescued"
        rescued.append(fixed)
        found_keys.add(k)
    missing = RESCUED_CONFLICT_KEYS - found_keys
    if missing:
        raise KeyError(f"Did not find rescued conflict keys in {conflicts_path}: {missing}")
    return rescued


def _name_match(turn_text: str, name: str) -> bool:
    if not name:
        return False
    first = name.split()[0].lower()
    if re.search(r"\b" + re.escape(first) + r"\b", turn_text.lower()):
        return True
    stop = {
        "the", "this", "that", "what", "when", "where", "while", "wait", "well", "with",
        "before", "could", "would", "should", "does", "have", "just", "hvad", "hvis",
        "hvordan", "hvorfor", "skal", "kan", "har", "men", "det", "den", "der", "vil",
        "måske", "altså", "godt", "fint", "super", "helt", "okay", "enige", "enig", "lad",
        "til", "for", "fra", "med", "som", "ikke", "også", "bare", "lige", "nu", "her",
        "så", "ja", "nej", "yes", "no", "sure", "right", "good", "great", "fair",
    }
    for w in re.findall(r"\b[A-ZÆØÅ][a-zæøå]+\b", turn_text):
        wl = w.lower()
        if wl in stop:
            continue
        dp = list(range(len(wl) + 1))
        for ch in first:
            ndp = [dp[0] + 1]
            for j, wc in enumerate(wl):
                ndp.append(min(dp[j] + (0 if ch == wc else 1), ndp[-1] + 1, dp[j + 1] + 1))
            dp = ndp
        dist = dp[-1]
        if (len(first) >= 4 and dist == 1) or (len(first) >= 6 and dist <= 2):
            return True
        # Known ASR 2-char swap for 5-char name Nanna -> Hannah
        if first == "nanna" and wl == "hannah":
            return True
    return False


def asked_you_breakdown(
    rows: list[dict[str, Any]],
    you_name_by_mid: dict[str, str],
    other_names_by_mid: dict[str, list[str]],
) -> dict[str, Any]:
    ay = [r for r in rows if r.get("question_kind") == "asked_you"]
    by_cell: dict[str, Counter[str]] = defaultdict(Counter)
    by_lang_cell: dict[str, Counter[str]] = defaultdict(Counter)
    for r in ay:
        prompt = r["prompt"]
        m_uname = re.search(r"You are ([^.\n]+)\.\s+In the conversation above, is ", prompt)
        uname = m_uname.group(1).strip() if m_uname else ""
        has_uname = "withname" if uname else "noname"
        lines = [ln.strip() for ln in r["state"].splitlines() if ln.strip()]
        last = lines[-1] if lines else ""
        body = last.split(":", 1)[1].strip() if ":" in last else last
        mid = r["meeting_id"]
        true_you = (you_name_by_mid.get(mid) or uname or "").strip()
        others = other_names_by_mid.get(mid) or []
        if _name_match(body, true_you):
            cat = "you_name"
        elif any(_name_match(body, on) for on in others):
            cat = "other_name"
        else:
            # Also catch explicit vocative names in supplement noname meetings
            cat = "other_name" if r.get("pattern") == "named_other" else "no_name"
        lbl = r["target_key"]
        by_cell[f"{has_uname}|{cat}"][lbl] += 1
        by_lang_cell[f"{has_uname}|{r['language']}|{cat}"][lbl] += 1

    total_t = sum(1 for r in ay if r["target_key"] == "true")
    total_f = len(ay) - total_t
    return {
        "total": len(ay),
        "true": total_t,
        "false": total_f,
        "pos_rate": round(total_t / len(ay), 4) if ay else 0.0,
        "by_cell": {k: dict(v) for k, v in sorted(by_cell.items())},
        "by_lang_cell": {k: dict(v) for k, v in sorted(by_lang_cell.items())},
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument(
        "--archive-stage-b",
        type=Path,
        required=True,
        help="Directory holding v31b-train.jsonl, v31b-val.jsonl, and labels/live_coach.conflicts.jsonl.",
    )
    ap.add_argument(
        "--supplement",
        type=Path,
        default=ROOT / "bench/finetune/data/v32_coach_supplement.json",
    )
    ap.add_argument("--export-bin", type=str, default=None)
    args = ap.parse_args()

    stage_b = args.archive_stage_b
    export_bin = resolve_export_bin(args.export_bin)

    v31b_train = load_jsonl(stage_b / "v31b-train.jsonl")
    v31b_val = load_jsonl(stage_b / "v31b-val.jsonl")

    train_mids = {r["meeting_id"] for r in v31b_train}
    val_mids = {r["meeting_id"] for r in v31b_val}
    assert not (train_mids & val_mids), "v31b train/val meeting leakage!"

    existing_train_keys = {(r["meeting_id"], r.get("item_id", "")) for r in v31b_train}
    rescued = rescue_conflicts(
        stage_b / "labels/live_coach.conflicts.jsonl",
        train_mids,
        val_mids,
        existing_train_keys,
    )

    supp_train, supp_val = export_supplement(args.supplement, export_bin)

    v32_train = list(v31b_train) + rescued + supp_train
    v32_val = list(v31b_val) + supp_val

    v32_train_mids = {r["meeting_id"] for r in v32_train}
    v32_val_mids = {r["meeting_id"] for r in v32_val}
    assert not (v32_train_mids & v32_val_mids), "v32 train/val meeting leakage!"

    # Assert non-asked_you tasks are 100% identical to v3.1b
    assert [r for r in v32_train if r.get("question_kind") != "asked_you"] == [
        r for r in v31b_train if r.get("question_kind") != "asked_you"
    ], "Non-asked_you train rows changed!"
    assert [r for r in v32_val if r.get("question_kind") != "asked_you"] == [
        r for r in v31b_val if r.get("question_kind") != "asked_you"
    ], "Non-asked_you val rows changed!"

    # Build true_you / other_names maps for clean breakdown reporting
    you_name_by_mid: dict[str, str] = {}
    other_names_by_mid: dict[str, list[str]] = {}
    corpus_p = stage_b / "v31-stateful-corpus.jsonl"
    if corpus_p.exists():
        for c in load_jsonl(corpus_p):
            mid = c["id"]
            yn = (c.get("you_name") or "").strip()
            you_name_by_mid[mid] = yn
            other_names_by_mid[mid] = [
                v for v in (c.get("speakers") or {}).values() if v and v.lower() != yn.lower()
            ]
    supp_data = json.loads(args.supplement.read_text(encoding="utf-8"))
    for m in supp_data["meetings"]:
        mid = m["id"]
        yn = (m.get("user_name") or "").split()[0] if m.get("user_name") else ""
        if not yn:
            # Extract self-introduced name from p2 for noname supplement meetings
            p2_txt = m["passages"][1]["text"]
            mm = re.search(r"(?:Hi [^,]+,\s*|Hej [^,]+,\s*|^)([A-ZÆØÅ][a-zæøå]+) here|([A-ZÆØÅ][a-zæøå]+) her", p2_txt)
            if mm:
                yn = mm.group(1) or mm.group(2) or ""
        you_name_by_mid[mid] = yn
        other_names_by_mid[mid] = [
            v for k, v in (m.get("speakers") or {}).items() if k != "You" and v
        ]

    supp_sha = write_jsonl(stage_b / "v32-coach-supplement-exported.jsonl", supp_train + supp_val)
    tr_sha = write_jsonl(stage_b / "v32-train.jsonl", v32_train)
    vl_sha = write_jsonl(stage_b / "v32-val.jsonl", v32_val)

    summary = {
        "schema_version": 1,
        "v31b_train_rows": len(v31b_train),
        "v31b_val_rows": len(v31b_val),
        "v32_train_rows": len(v32_train),
        "v32_val_rows": len(v32_val),
        "delta_train_rows": len(v32_train) - len(v31b_train),
        "delta_val_rows": len(v32_val) - len(v31b_val),
        "rescued_conflicts": [f"{r['meeting_id']}:{r['item_id']}" for r in rescued],
        "supplement_train_rows": len(supp_train),
        "supplement_val_rows": len(supp_val),
        "v32_train_meetings": len(v32_train_mids),
        "v32_val_meetings": len(v32_val_mids),
        "meeting_leakage": 0,
        "non_asked_you_unchanged": True,
        "files": {
            "v32-coach-supplement-exported.jsonl": {"rows": len(supp_train) + len(supp_val), "sha256": supp_sha},
            "v32-train.jsonl": {"rows": len(v32_train), "sha256": tr_sha},
            "v32-val.jsonl": {"rows": len(v32_val), "sha256": vl_sha},
        },
        "asked_you_before_train": asked_you_breakdown(v31b_train, you_name_by_mid, other_names_by_mid),
        "asked_you_after_train": asked_you_breakdown(v32_train, you_name_by_mid, other_names_by_mid),
        "asked_you_before_val": asked_you_breakdown(v31b_val, you_name_by_mid, other_names_by_mid),
        "asked_you_after_val": asked_you_breakdown(v32_val, you_name_by_mid, other_names_by_mid),
        "train_by_question_kind": dict(sorted(Counter(r.get("question_kind") for r in v32_train).items())),
        "val_by_question_kind": dict(sorted(Counter(r.get("question_kind") for r in v32_val).items())),
    }
    summary_p = stage_b / "v32-dataset-summary.json"
    summary_p.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
