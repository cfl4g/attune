#!/usr/bin/env python3
"""Filter an untouched Phase B teacher cache into a clean training copy.

Leaves the input cache untouched and writes a filtered copy applying:
1. Optional meeting-ID exclusions per task (e.g., synthesis_speaker_names wrapper/ellipsis rows).
2. live_recall near-copy filter: drops rows where the lowercased longest common substring
   between the live passage and excerpt covers > 70% of the excerpt.
3. Language normalization: sets `language` from `meeting_id` (`-da-` / `da_` -> `da`, else `en`)
   so validation metrics grouped by language report Danish accurately.
"""
from __future__ import annotations

import argparse
import difflib
import json
import re
import shutil
import tarfile
from collections import Counter
from pathlib import Path


def filter_cache(
    src: Path,
    dst: Path,
    drop_speaker_names: set[str],
    recall_lcs_threshold: float,
    tar_out: Path | None = None,
) -> dict:
    if dst.exists():
        shutil.rmtree(dst)
    dst.mkdir(parents=True, exist_ok=True)
    for p in sorted(src.rglob("*")):
        if not p.is_file():
            continue
        if p.suffix in (".md", ".tsv") or p.name.endswith(".rejected.jsonl"):
            continue
        rel = p.relative_to(src)
        out_p = dst / rel
        out_p.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(p, out_p)

    stats: dict = {}

    # 1. Drop specified synthesis_speaker_names meetings
    sp_path = dst / "gemma_e4b" / "synthesis_speaker_names.jsonl"
    if sp_path.exists() and drop_speaker_names:
        sp_in = [json.loads(l) for l in sp_path.read_text(encoding="utf-8").splitlines() if l.strip()]
        sp_out = [r for r in sp_in if r.get("meeting_id") not in drop_speaker_names]
        sp_path.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in sp_out) + "\n", encoding="utf-8")
        stats["synthesis_speaker_names"] = {"before": len(sp_in), "after": len(sp_out), "dropped": sorted(drop_speaker_names)}

    # 2. Drop live_recall near-copy rows (LCS / len(excerpt) > threshold)
    rec_path = dst / "lightning" / "live_recall.jsonl"
    if rec_path.exists():
        rec_in = [json.loads(l) for l in rec_path.read_text(encoding="utf-8").splitlines() if l.strip()]
        rec_kept = []
        dropped_by_qkey: Counter = Counter()
        kept_lbl: Counter = Counter()
        for r in rec_in:
            prompt = str(r.get("prompt", ""))
            m_lp = re.search(r"LIVE PASSAGE:\s*(.+?)\nquestion:", prompt, re.S)
            live_txt = m_lp.group(1).strip().lower() if m_lp else ""
            m_ex = re.search(r'Does this excerpt from ".*?" — "(.*?)" — directly', prompt, re.S)
            exc_txt = m_ex.group(1).strip().lower() if m_ex else ""
            if not live_txt or not exc_txt:
                raise ValueError(f"Failed to parse live_recall prompt for {r.get('meeting_id')}")
            lcs = difflib.SequenceMatcher(None, live_txt, exc_txt, autojunk=False).find_longest_match(
                0, len(live_txt), 0, len(exc_txt)
            ).size
            if (lcs / len(exc_txt)) > recall_lcs_threshold:
                dropped_by_qkey[str(r.get("question_key", "?"))] += 1
            else:
                rec_kept.append(r)
                kept_lbl[str(r.get("target_key"))] += 1
        rec_path.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in rec_kept) + "\n", encoding="utf-8")
        stats["live_recall"] = {
            "before": len(rec_in),
            "after": len(rec_kept),
            "dropped": len(rec_in) - len(rec_kept),
            "dropped_by_qkey": dict(dropped_by_qkey),
            "kept_labels": dict(kept_lbl),
        }

    # 3. Normalize `language` from meeting_id across all JSONL files
    lang_fixed = 0
    for sub in ("gemma_e4b", "lightning"):
        sub_dir = dst / sub
        if not sub_dir.exists():
            continue
        for p in sorted(sub_dir.glob("*.jsonl")):
            if p.name.endswith(".rejected.jsonl"):
                continue
            rows = [json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip()]
            changed = False
            for r in rows:
                mid = str(r.get("meeting_id", ""))
                want = "da" if ("-da-" in mid or mid.startswith("da_")) else "en"
                if r.get("language") != want:
                    r["language"] = want
                    lang_fixed += 1
                    changed = True
            if changed:
                p.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in rows) + "\n", encoding="utf-8")
    stats["language_fields_fixed"] = lang_fixed

    if tar_out is not None:
        tar_out.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(tar_out, "w:gz") as tf:
            for p in sorted(dst.rglob("*")):
                if p.is_file():
                    tf.add(p, arcname=str(p.relative_to(dst)))
        stats["tarball"] = str(tar_out)

    return stats


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--src", type=Path, required=True, help="Untouched Phase B cache directory")
    ap.add_argument("--dst", type=Path, required=True, help="Output filtered cache directory")
    ap.add_argument("--drop-speaker-names", default="v3-da-038,v3-da-060", help="Comma-separated meeting IDs to drop from synthesis_speaker_names")
    ap.add_argument("--recall-lcs-threshold", type=float, default=0.70, help="Drop live_recall rows with LCS/len(excerpt) > threshold")
    ap.add_argument("--tar-out", type=Path, default=None, help="Optional .tar.gz path to pack filtered copy")
    args = ap.parse_args()

    drops = {x.strip() for x in args.drop_speaker_names.split(",") if x.strip()}
    stats = filter_cache(args.src, args.dst, drops, args.recall_lcs_threshold, args.tar_out)
    print(json.dumps(stats, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
