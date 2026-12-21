#!/usr/bin/env python3
"""Shared meeting-level train/val splitter for any JSONL dataset with `meeting_id`."""
from __future__ import annotations

import argparse
import json
import random
from pathlib import Path
from typing import Any


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("inputs", nargs="+", help="Input JSONL file(s)")
    ap.add_argument("--out-dir", required=True, help="Output dir for train.jsonl and val.jsonl")
    ap.add_argument("--id-field", default="meeting_id", help="Field name identifying the meeting")
    ap.add_argument("--val-meetings", nargs="*", help="Explicit meeting IDs to hold out")
    ap.add_argument("--val-ratio", type=float, default=0.15)
    ap.add_argument("--seed", type=int, default=42)
    args = ap.parse_args()

    recs: list[dict[str, Any]] = []
    for p in args.inputs:
        with open(p, encoding="utf-8") as f:
            recs.extend(json.loads(line) for line in f if line.strip())
    if not recs:
        raise SystemExit("No records found.")

    meetings = sorted({str(r[args.id_field]) for r in recs})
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
            if str(r[args.id_field]) in held_out:
                fv.write(json.dumps(r, ensure_ascii=False) + "\n")
                n_val += 1
            else:
                ft.write(json.dumps(r, ensure_ascii=False) + "\n")
                n_train += 1

    print(
        f"Split {len(recs)} records -> train={n_train} ({len(meetings) - len(held_out)} meetings), "
        f"val={n_val} ({len(held_out)} meetings) in {out_dir}"
    )


if __name__ == "__main__":
    main()
