#!/usr/bin/env python3
"""The prefix probe: does a label, once shown, stay when more audio comes?

Reads a bench run made with `--cuts` (examples/diar-bench.rs). For each cut,
the live path ran on the file up to the cut; its labels for frames older
than `--horizon` seconds before the cut are compared with the whole run's.
A backend whose labels never change (transcribe.cpp's Sortformer in the
bake-off: 0 % over 49 cuts) scores 0; a policy that relabels history does
not. Copied from the bake-off's analyze.py `probe`.

    probe.py <bench.json> [--horizon 2.0]

Output: one JSON object on stdout.
"""
import argparse
import json

import numpy as np

FRAME = 0.01


def labels(spans, length):
    """One label per 10 ms frame: -1 none, 99 several."""
    a = np.full(length, -1)
    for s in spans:
        lo, hi = int(round(s["start"] / FRAME)), min(length, int(round(s["end"] / FRAME)))
        if hi > lo:
            a[lo:hi] = np.where(a[lo:hi] == -1, int(s["speaker"]), 99)
    return a


def probe(result, horizon):
    n = int(result["audioSeconds"] / FRAME) + 1
    full = labels(result["final"], n)
    cuts = []
    for prefix in result.get("prefixes", []):
        cut = int(prefix["cut"] / FRAME)
        older = cut - int(horizon / FRAME)
        if prefix["cut"] >= result["audioSeconds"] or older <= 0:
            continue
        shown = labels(prefix["final"], cut)
        cuts.append(dict(cut=prefix["cut"], changedShare=float((shown[:older] != full[:older]).mean())))
    return dict(horizonSeconds=horizon, cuts=cuts,
                worstChangedShare=max((c["changedShare"] for c in cuts), default=None))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("result")
    p.add_argument("--horizon", type=float, default=2.0)
    a = p.parse_args()
    print(json.dumps(probe(json.load(open(a.result)), a.horizon), indent=1))


if __name__ == "__main__":
    main()
