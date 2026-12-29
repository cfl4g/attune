#!/usr/bin/env python3
"""Build the Stage B (`lightning-v3.1b`) training & validation dataset.

Implements Director-approved Stage B data rules:
  1. Combine `v2_direct_keep` (unchanged Rust prompt wording) + `v2_agreed`
     (dual-teacher consensus on changed wording) + Stage B clean rows (after
     stripping 19 defective `live_speaker_names` rows and normalizing 39
     `gen=None` `question_kind` keys) + frozen-base soft-label anchors for
     `role` (1,279) and `owner` (223; fallback triggered because Rust's
     `live_map::decision::Mapper::speaker_label` only emits `Speaker N`/`You`,
     yielding <40 deterministically solvable non-self rows).
  2. Archive the unsampled full clean pool (`v31b-full-clean.jsonl`) so future
     rounds can re-sample without re-labelling.
  3. Downsample negatives (seed 42, stratified by `(language, source)`, ~50%
     hard / ~50% random) on rare-positive tasks while keeping 100% of positives:
       - `closes`      -> 20% positive
       - `decision`    -> 15% positive
       - `agenda_done` -> 15% positive
       - `wrap_up`     -> 12% positive
  4. Group-split strictly by `meeting_id` (stratified by language & source
     family) into `train` (85%) and `val` (15%), asserting zero leakage.
"""
from __future__ import annotations

import argparse
import glob
import hashlib
import json
import math
import os
import random
import re
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any


RARE_POSITIVE_TARGETS: dict[str, float] = {
    "closes": 0.20,
    "decision": 0.15,
    "agenda_done": 0.15,
    "wrap_up": 0.12,
}

DROPPED_SPEAKER_NAME_ITEMS = {
    ("v31-en-023", "p15:n0"),
    ("v31-en-067", "p15:n0"),
    ("v31-en-067", "p16:n0"),
}

CLOSES_HARD_RE = re.compile(
    r"\b(park|parker|later|senere|tomorrow|i morgen|next week|næste uge|"
    r"check|tjek|follow up|følge op|vender tilbage|get back|undersøg|"
    r"udskyd|defer|wait|vent|afvent|confirm|bekræft|email|mail|send|sender)\b",
    re.I,
)

DECISION_HARD_RE = re.compile(
    r"\b(i'll|i will|i can|propose|suggest|should we|could we|what if|maybe|"
    r"jeg kan|jeg tager|jeg sender|jeg tjekker|jeg undersøger|foreslår|"
    r"skal vi|kan vi|hvad med|lad os|måske)\b",
    re.I,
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


def norm_qk(r: dict[str, Any]) -> str:
    qk = r.get("question_kind") or r.get("task") or ""
    if qk in ("live_coach", "live_map_agenda", "live_map_closes", "live_map_outcomes"):
        qk = r.get("question_key") or qk
    return qk


def extract_passage_text(state: str) -> str:
    idx = state.rfind("[p")
    if idx >= 0:
        return state[idx:].split("\n", 1)[0]
    return state[-300:]


def extract_passage_num(r: dict[str, Any]) -> int:
    for field in ("item_id", "passage"):
        val = str(r.get(field) or "")
        m = re.search(r"p(\d+)", val)
        if m:
            return int(m.group(1))
    m = re.search(r"\[p(\d+)\]", extract_passage_text(r.get("state", "")))
    return int(m.group(1)) if m else 0


def content_words(text: str) -> set[str]:
    return {w.lower() for w in re.findall(r"[A-Za-zÆØÅæøå]{5,}", text)}


def is_positive(r: dict[str, Any]) -> bool:
    return r["target_key"] not in ("none", "false", "nobody", "neutral")


def is_hard_negative(
    r: dict[str, Any],
    qk: str,
    action_true_keys: set[tuple[str, int]],
    agenda_map: dict[tuple[str, int], str],
    max_passage_by_meeting: dict[str, int],
) -> bool:
    mid = r["meeting_id"]
    pnum = extract_passage_num(r)
    state = r.get("state", "")
    ptext = extract_passage_text(state)

    if qk == "closes":
        if CLOSES_HARD_RE.search(ptext):
            return True
        # Shares >=2 content words with any listed OPEN ITEM
        open_idx = state.find("OPEN ITEMS:")
        new_idx = state.find("NEW PASSAGES")
        if open_idx >= 0 and new_idx > open_idx:
            open_block = state[open_idx:new_idx]
            if len(content_words(ptext) & content_words(open_block)) >= 2:
                return True
        return False

    if qk == "decision":
        if (mid, pnum) in action_true_keys:
            return True
        return bool(DECISION_HARD_RE.search(ptext))

    if qk == "agenda_done":
        # Check if passage is discussing the exact agenda item being tested (done_A1 -> A1)
        qkey = str(r.get("question_key") or "")
        m = re.match(r"done_(A\d+)", qkey)
        if m:
            item_id = m.group(1)
            if agenda_map.get((mid, pnum)) == item_id:
                return True
            # Also check topic/agenda overlap in the prompt question line
            qm = re.search(r"Agenda item A\d+ \(([^)]+)\) is done when: ([^.]+)\.", r.get("prompt", ""))
            if qm and len(content_words(ptext) & content_words(qm.group(1) + " " + qm.group(2))) >= 2:
                return True
        return False

    if qk == "wrap_up":
        max_p = max_passage_by_meeting.get(mid, 16)
        return pnum >= max(1, max_p - 5)

    return False


def source_bucket(r: dict[str, Any]) -> str:
    src = str(r.get("source") or "")
    if src.startswith("v2") or r["meeting_id"].startswith("synth-"):
        return "v2"
    if src.startswith("base_anchor"):
        return src
    return "stage_b"


def downsample_negatives(
    rows: list[dict[str, Any]],
    qk: str,
    target_pos_rate: float,
    seed: int,
    action_true_keys: set[tuple[str, int]],
    agenda_map: dict[tuple[str, int], str],
    max_passage_by_meeting: dict[str, int],
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    rng = random.Random(seed)
    pos_rows = [r for r in rows if is_positive(r)]
    neg_rows = [r for r in rows if not is_positive(r)]

    target_neg_total = round(len(pos_rows) * (1.0 - target_pos_rate) / target_pos_rate)
    if target_neg_total >= len(neg_rows):
        return list(rows), {
            "kept_pos": len(pos_rows),
            "kept_neg": len(neg_rows),
            "hard_neg": 0,
            "rand_neg": len(neg_rows),
            "orig_neg": len(neg_rows),
        }

    # Stratify negatives by (language, source_bucket) proportionally to original pool
    strata: dict[tuple[str, str], list[dict[str, Any]]] = defaultdict(list)
    for r in neg_rows:
        strata[(r["language"], source_bucket(r))].append(r)

    # Allocate quota per stratum using largest-remainder method
    raw_quotas = {k: target_neg_total * len(v) / len(neg_rows) for k, v in strata.items()}
    quotas = {k: min(len(strata[k]), int(math.floor(q))) for k, q in raw_quotas.items()}
    rem = target_neg_total - sum(quotas.values())
    for k in sorted(strata.keys(), key=lambda x: -(raw_quotas[x] - quotas[x])):
        if rem <= 0:
            break
        if quotas[k] < len(strata[k]):
            quotas[k] += 1
            rem -= 1

    sampled_negs: list[dict[str, Any]] = []
    hard_count = 0
    rand_count = 0
    for k in sorted(strata.keys()):
        q = quotas[k]
        pool = list(strata[k])
        hard_pool = [
            r
            for r in pool
            if is_hard_negative(r, qk, action_true_keys, agenda_map, max_passage_by_meeting)
        ]
        easy_pool = [
            r
            for r in pool
            if not is_hard_negative(r, qk, action_true_keys, agenda_map, max_passage_by_meeting)
        ]
        rng.shuffle(hard_pool)
        rng.shuffle(easy_pool)

        # Target ~50% hard negatives, ~50% random from the remaining pool
        want_hard = min(len(hard_pool), (q + 1) // 2)
        picked_hard = hard_pool[:want_hard]
        leftover = hard_pool[want_hard:] + easy_pool
        rng.shuffle(leftover)
        want_rand = q - len(picked_hard)
        picked_rand = leftover[:want_rand]

        sampled_negs.extend(picked_hard)
        sampled_negs.extend(picked_rand)
        hard_count += len(picked_hard)
        rand_count += len(picked_rand)

    combined = pos_rows + sampled_negs
    return combined, {
        "kept_pos": len(pos_rows),
        "kept_neg": len(sampled_negs),
        "hard_neg": hard_count,
        "rand_neg": rand_count,
        "orig_neg": len(neg_rows),
        "pos_rate": round(len(pos_rows) / len(combined), 4),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument(
        "--stage-b-dir",
        type=Path,
        default=Path("/Users/mlh/code/director_t3/data/attune-rs-evals-finetunes/v3-archive/stage-b-labels"),
    )
    ap.add_argument("--val-ratio", type=float, default=0.15)
    ap.add_argument("--seed", type=int, default=42)
    args = ap.parse_args()

    sdir = args.stage_b_dir
    all_clean: list[dict[str, Any]] = []
    hygiene_drops: Counter[str] = Counter()
    qkind_normalized = 0

    # 1. v2_direct_keep (unchanged Rust prompt wording)
    for r in load_jsonl(sdir / "v2-rerendered" / "v2_direct_keep.jsonl"):
        r = dict(r)
        r["question_kind"] = norm_qk(r)
        r.setdefault("source", "v2_direct_keep")
        all_clean.append(r)

    # 2. v2_agreed (dual-teacher consensus on changed wording)
    for p in sorted(glob.glob(str(sdir / "v2-verified" / "v2_agreed_*.jsonl"))):
        for r in load_jsonl(Path(p)):
            r = dict(r)
            r["question_kind"] = norm_qk(r)
            r.setdefault("source", "v2_agreed")
            all_clean.append(r)

    # 3. Stage B accepted labels (drop 19 defective live_speaker_names + all 195 CE owner rows)
    for p in sorted(glob.glob(str(sdir / "labels" / "*.jsonl"))):
        if ".conflicts." in p:
            continue
        for r in load_jsonl(Path(p)):
            r = dict(r)
            orig_qk = r.get("question_kind")
            qk = norm_qk(r)
            if qk == "owner":
                hygiene_drops["owner_replaced_by_base_anchor"] += 1
                continue
            if qk == "live_speaker_names":
                cm = re.search(r"which speaker is named ([^?]+)\?", r["prompt"])
                cand = cm.group(1).strip() if cm else ""
                if re.match(r"^(You|Speaker\s*\d+)$", cand, re.I):
                    hygiene_drops["live_speaker_names_bad_cand"] += 1
                    continue
                if (r["meeting_id"], r.get("item_id")) in DROPPED_SPEAKER_NAME_ITEMS:
                    hygiene_drops["live_speaker_names_wrong_spk"] += 1
                    continue
            if orig_qk != qk:
                qkind_normalized += 1
            r["question_kind"] = qk
            r.setdefault("source", "stage_b_31b")
            all_clean.append(r)

    # 4. Frozen-base soft-label anchors: role + owner
    for anchor_fn in ("role_base_anchor.jsonl", "owner_base_anchor.jsonl"):
        ap_path = sdir / anchor_fn
        if not ap_path.exists():
            raise FileNotFoundError(f"Missing required base anchor file: {ap_path}")
        for r in load_jsonl(ap_path):
            r = dict(r)
            r["question_kind"] = norm_qk(r)
            assert r.get("teacher_probs") and len(r["teacher_probs"]) == len(r["option_keys"]), (
                f"Invalid teacher_probs in {anchor_fn}"
            )
            all_clean.append(r)

    # Build auxiliary maps for hard-negative identification
    action_true_keys: set[tuple[str, int]] = set()
    agenda_map: dict[tuple[str, int], str] = {}
    max_passage_by_meeting: dict[str, int] = defaultdict(int)
    for r in all_clean:
        mid = r["meeting_id"]
        qk = r["question_kind"]
        if qk in ("action", "agenda", "wrap_up"):
            pnum = extract_passage_num(r)
            if qk == "wrap_up" and pnum > max_passage_by_meeting[mid]:
                max_passage_by_meeting[mid] = pnum
            if qk == "action" and r["target_key"] == "true":
                action_true_keys.add((mid, pnum))
            elif qk == "agenda" and r["target_key"] != "none":
                agenda_map[(mid, pnum)] = r["target_key"]

    # Write unsampled full clean set first (for future re-sampling)
    full_path = sdir / "v31b-full-clean.jsonl"
    full_sha = write_jsonl(full_path, all_clean)

    # Group by question_kind and downsample rare-positive negatives
    by_qk: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for r in all_clean:
        by_qk[r["question_kind"]].append(r)

    sampled_all: list[dict[str, Any]] = []
    sampling_report: dict[str, Any] = {}
    for qk in sorted(by_qk.keys()):
        rows = by_qk[qk]
        if qk in RARE_POSITIVE_TARGETS:
            kept, rep = downsample_negatives(
                rows,
                qk,
                RARE_POSITIVE_TARGETS[qk],
                args.seed,
                action_true_keys,
                agenda_map,
                max_passage_by_meeting,
            )
            sampled_all.extend(kept)
            sampling_report[qk] = rep
        else:
            sampled_all.extend(rows)

    # Deterministic meeting-grouped train/val split, stratified by (source_family, language)
    meeting_strata: dict[tuple[str, str], list[str]] = defaultdict(list)
    seen_meetings: dict[str, tuple[str, str]] = {}
    for r in sampled_all:
        mid = r["meeting_id"]
        if mid not in seen_meetings:
            fam = "v2" if mid.startswith("synth-") else "v31"
            seen_meetings[mid] = (fam, r["language"])
            meeting_strata[(fam, r["language"])].append(mid)

    rng_split = random.Random(args.seed)
    val_meetings: set[str] = set()
    for key in sorted(meeting_strata.keys()):
        mids = sorted(meeting_strata[key])
        rng_split.shuffle(mids)
        n_val = max(1, round(len(mids) * args.val_ratio))
        val_meetings.update(mids[:n_val])

    train_rows = [r for r in sampled_all if r["meeting_id"] not in val_meetings]
    val_rows = [r for r in sampled_all if r["meeting_id"] in val_meetings]

    train_mids = {r["meeting_id"] for r in train_rows}
    val_mids = {r["meeting_id"] for r in val_rows}
    assert not (train_mids & val_mids), f"Meeting leakage detected: {train_mids & val_mids}"

    rng_shuffle = random.Random(args.seed)
    rng_shuffle.shuffle(train_rows)

    sampled_path = sdir / "v31b-sampled.jsonl"
    train_path = sdir / "v31b-train.jsonl"
    val_path = sdir / "v31b-val.jsonl"
    sampled_sha = write_jsonl(sampled_path, sampled_all)
    train_sha = write_jsonl(train_path, train_rows)
    val_sha = write_jsonl(val_path, val_rows)

    # Per-kind summary table
    per_kind: dict[str, Any] = {}
    for qk in sorted(by_qk.keys()):
        s_rows = [r for r in sampled_all if r["question_kind"] == qk]
        t_rows = [r for r in train_rows if r["question_kind"] == qk]
        v_rows = [r for r in val_rows if r["question_kind"] == qk]
        dist = Counter(r["target_key"] for r in s_rows)
        en = sum(1 for r in s_rows if r["language"] == "en")
        da = sum(1 for r in s_rows if r["language"] == "da")
        pos = sum(1 for r in s_rows if is_positive(r))
        soft_kl = sum(1 for r in s_rows if r.get("teacher_probs") is not None)
        per_kind[qk] = {
            "total": len(s_rows),
            "train": len(t_rows),
            "val": len(v_rows),
            "en": en,
            "da": da,
            "pos_or_non_none": pos,
            "pos_rate": round(pos / len(s_rows), 4) if s_rows else 0.0,
            "soft_kl_rows": soft_kl,
            "dist": dict(dist),
        }

    # Check optimizer steps for batch=2, accum=16 (eff=32) at 2 and 3 epochs
    steps_per_ep_32 = math.ceil(math.ceil(len(train_rows) / 2) / 16)
    steps_per_ep_36 = math.ceil(math.ceil(len(train_rows) / 2) / 18)
    summary = {
        "seed": args.seed,
        "val_ratio": args.val_ratio,
        "hygiene_drops": dict(hygiene_drops),
        "qkind_normalized": qkind_normalized,
        "unsampled_full_clean": {"rows": len(all_clean), "path": str(full_path), "sha256": full_sha},
        "sampled_combined": {"rows": len(sampled_all), "path": str(sampled_path), "sha256": sampled_sha},
        "train": {"rows": len(train_rows), "meetings": len(train_mids), "path": str(train_path), "sha256": train_sha},
        "val": {"rows": len(val_rows), "meetings": len(val_mids), "path": str(val_path), "sha256": val_sha},
        "meeting_leakage": 0,
        "sampling_report": sampling_report,
        "optimizer_steps": {
            "eff_bs_32_x2ep": steps_per_ep_32 * 2,
            "eff_bs_32_x3ep": steps_per_ep_32 * 3,
            "eff_bs_36_x3ep": steps_per_ep_36 * 3,
        },
        "per_kind": per_kind,
    }
    summary_path = sdir / "v31b-dataset-summary.json"
    summary_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

    print(f"Full clean: {len(all_clean)} rows (sha256={full_sha[:16]}...)")
    print(f"Sampled:    {len(sampled_all)} rows -> train={len(train_rows)} ({len(train_mids)} mtgs) / val={len(val_rows)} ({len(val_mids)} mtgs), leakage=0")
    print(f"Steps: eff32 x2={steps_per_ep_32*2}, eff32 x3={steps_per_ep_32*3}, eff36 x3={steps_per_ep_36*3}")
    print("\nSampling report:")
    for qk, rep in sampling_report.items():
        print(f"  {qk:14s}: {rep}")
    print(f"\n{'question_kind':20s} | {'Tot':>5s} | {'Tr':>5s} | {'Val':>4s} | {'EN':>4s} | {'DA':>4s} | {'Pos':>5s} | {'Rate':>6s} | SoftKL")
    print("-" * 82)
    for qk, st in per_kind.items():
        print(
            f"{qk:20s} | {st['total']:5d} | {st['train']:5d} | {st['val']:4d} | "
            f"{st['en']:4d} | {st['da']:4d} | {st['pos_or_non_none']:5d} | "
            f"{100*st['pos_rate']:5.1f}% | {st['soft_kl_rows']}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
