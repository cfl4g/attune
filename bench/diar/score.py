#!/usr/bin/env python3
"""Scores one diarizer output against a fixture's reference.tsv.

Same method for every engine (not standard DER, though DER is reported too):

* 10 ms frames. A frame's reference is the set of speakers whose utterance
  covers its midpoint. Frames within COLLAR seconds of any reference
  utterance boundary are not scored, so clip-edge timing does not count.
* System labels map to reference speakers one to one, once per meeting, by
  the assignment that maximises co-labelled frames (Hungarian). A label
  cannot be renamed part-way through to hide a switch.
* agreement: share of scored single-speaker frames where the system shows
  exactly one label and it maps to the true speaker. Unlabelled frames and
  frames with two labels count as wrong.
* agreementWhenLabelled: the same, over frames where the system shows exactly
  one label (the panel's earlier method, which reported 98.5 % / 79 %).
* assignedAgreement: the same frames, labelled as Attune's transcript
  assembler labels a word: the label shown
  there, else the nearest label in time; with two labels, half credit
  each (a tie). Misses then cost little when speech sits next to its
  speaker's span.
* der: (missed + false alarm + confusion) / reference speech, over scored
  frames including overlap, with the same mapping.
* voicesFound: reference speakers with at least half of their scored
  single-speaker frames correct. speakersFound: system labels holding at
  least MIN_LABEL_SECONDS of speech; labelsTotal counts every label.

Streaming outputs also carry `updates`: what the engine shows, in order.
Each update replaces the labels on [from, to) at audio time `at` plus
`lagMs` of compute. From them, per scored single-speaker frame:

* firstDelay: when a label first shows, minus the frame's time.
* stableDelay: when the label it ends with shows for good, minus the
  frame's time.
* relabelled: the frame's shown label changed after it first showed
  (to another label or to none).
* agreementFirstShown: agreement of the first label shown, with the final
  mapping: what a reader saw live.

Input: the bench's JSON (examples/diar-bench.rs). `--which live` (the
default) scores what the live path shows at the end, with its `updates`;
`--which final-pass` scores the final pass's speakers.

    score.py <reference.tsv> <bench.json> [--which live|final-pass]

Output: one JSON object on stdout.
"""
import argparse
import csv
import json

import numpy as np
from scipy.optimize import linear_sum_assignment

FRAME = 0.01
COLLAR = 0.25
MIN_LABEL_SECONDS = 2.0


def load_reference(path):
    rows = list(csv.DictReader(open(path), delimiter="\t"))
    return [(r["speaker"], float(r["start"]), float(r["end"])) for r in rows]


def frames_of(spans, n, names):
    """Boolean matrix [len(names), n]: label active at frame midpoint."""
    m = np.zeros((len(names), n), dtype=bool)
    index = {name: i for i, name in enumerate(names)}
    for who, a, b in spans:
        lo = max(0, int(np.ceil(a / FRAME - 0.5)))
        hi = min(n, int(np.ceil(b / FRAME - 0.5)))
        if hi > lo:
            m[index[who], lo:hi] = True
    return m


def score(reference, system, duration, updates=None):
    n = int(np.ceil(duration / FRAME))
    ref_names = sorted({r[0] for r in reference})
    sys_spans = [(str(s["speaker"]), float(s["start"]), float(s["end"])) for s in system]
    sys_names = sorted({s[0] for s in sys_spans})
    R = frames_of(reference, n, ref_names)
    S = frames_of(sys_spans, n, sys_names)

    scored = np.ones(n, dtype=bool)
    c = int(round(COLLAR / FRAME))
    for _, a, b in reference:
        for t in (a, b):
            k = int(round(t / FRAME))
            scored[max(0, k - c):min(n, k + c)] = False

    nref = R.sum(0)
    nsys = S.sum(0)
    # Mapping over all scored reference speech.
    co = (S[:, scored].astype(np.int64) @ R[:, scored].T.astype(np.int64)) if sys_names else np.zeros((0, len(ref_names)))
    mapping = {}
    if sys_names:
        rows, cols = linear_sum_assignment(-co)
        mapping = {sys_names[r]: ref_names[cc] for r, cc in zip(rows, cols) if co[r, cc] > 0}
    # Mapped system matrix in reference speaker space.
    M = np.zeros_like(R)
    for i, name in enumerate(sys_names):
        if name in mapping:
            M[ref_names.index(mapping[name])] |= S[i]

    # DER over scored frames.
    sc = scored & ((nref > 0) | (nsys > 0))
    ref_total = nref[scored].sum()
    miss = np.maximum(0, nref - nsys)[sc].sum()
    fa = np.maximum(0, nsys - nref)[sc].sum()
    correct = (M & R).sum(0)
    conf = (np.minimum(nref, nsys) - correct)[sc].sum()

    single = scored & (nref == 1)
    true_idx = R[:, single].argmax(0)
    one_label = nsys[single] == 1
    hit = one_label & M[true_idx, np.flatnonzero(single)]
    per_speaker = {}
    for j, name in enumerate(ref_names):
        mine = true_idx == j
        per_speaker[name] = float(hit[mine].mean()) if mine.any() else None
    # Nearest-label fill for unlabelled frames, as the assembler does.
    labelled = np.flatnonzero(nsys > 0)
    assigned = np.zeros(int(single.sum()))
    if len(labelled):
        frames_single = np.flatnonzero(single)
        pos = np.searchsorted(labelled, frames_single)
        left = labelled[np.clip(pos - 1, 0, len(labelled) - 1)]
        right = labelled[np.clip(pos, 0, len(labelled) - 1)]
        nearest = np.where(np.abs(frames_single - left) <= np.abs(right - frames_single), left, right)
        source = np.where(nsys[frames_single] > 0, frames_single, nearest)
        k = nsys[source]
        assigned = M[true_idx, source] / np.maximum(k, 1)
    label_seconds = {name: float(S[i].sum() * FRAME) for i, name in enumerate(sys_names)}
    overlap = scored & (nref >= 2)

    out = dict(
        frames=int(n), scoredSingleFrames=int(single.sum()), overlapFrames=int(overlap.sum()),
        referenceSpeakers=len(ref_names), labelsTotal=len(sys_names),
        speakersFound=sum(1 for v in label_seconds.values() if v >= MIN_LABEL_SECONDS),
        voicesFound=sum(1 for v in per_speaker.values() if v is not None and v >= 0.5),
        agreement=float(hit.mean()) if single.any() else None,
        agreementWhenLabelled=float(hit.sum() / one_label.sum()) if one_label.any() else None,
        assignedAgreement=float(assigned.mean()) if single.any() else None,
        coverage=float((nsys[single] >= 1).mean()) if single.any() else None,
        der=float((miss + fa + conf) / ref_total) if ref_total else None,
        derParts=dict(miss=float(miss / ref_total), falseAlarm=float(fa / ref_total), confusion=float(conf / ref_total)),
        overlapBothFound=float(((M & R).sum(0)[overlap] >= 2).mean()) if overlap.any() else None,
        perSpeakerAgreement=per_speaker, mapping=mapping,
        labelSeconds=label_seconds,
    )
    if updates is not None:
        out["streaming"] = streaming(updates, n, single, true_idx, ref_names, mapping)
    return out


def streaming(updates, n, single, true_idx, ref_names, mapping):
    """Replays the shown labels frame by frame."""
    frames = np.flatnonzero(single)
    UNSET = -2
    names = sorted({str(s["speaker"]) for u in updates for s in u["spans"]})
    code = {name: i for i, name in enumerate(names)}
    shown = np.full(n, UNSET, dtype=np.int64)          # current label, -1 none
    first_at = np.full(n, np.nan)
    first_label = np.full(n, UNSET, dtype=np.int64)
    stable_at = np.full(n, np.nan)                     # time the current label last changed
    changed = np.zeros(n, dtype=bool)
    for u in sorted(updates, key=lambda u: u["at"] + u.get("lagMs", 0) / 1000):
        when = u["at"] + u.get("lagMs", 0) / 1000
        lo = max(0, int(np.ceil(u["from"] / FRAME - 0.5)))
        hi = min(n, int(np.ceil(u["to"] / FRAME - 0.5)))
        if hi <= lo:
            continue
        new = np.full(hi - lo, -1, dtype=np.int64)
        multi = np.zeros(hi - lo, dtype=bool)
        for s in u["spans"]:
            a = max(lo, int(np.ceil(s["start"] / FRAME - 0.5)))
            b = min(hi, int(np.ceil(s["end"] / FRAME - 0.5)))
            if b > a:
                seg = slice(a - lo, b - lo)
                multi[seg] |= new[seg] >= 0
                new[seg] = code[str(s["speaker"])]
        new[multi] = -3  # two labels at once: shown as "several"
        old = shown[lo:hi]
        diff = new != old
        was_shown = old >= 0
        changed[lo:hi] |= diff & was_shown
        stable_at[lo:hi][diff] = when
        firsts = np.isnan(first_at[lo:hi]) & (new >= 0)
        first_at[lo:hi][firsts] = when
        first_label[lo:hi][firsts] = new[firsts]
        shown[lo:hi] = new
    t = frames * FRAME + FRAME
    labelled = ~np.isnan(first_at[frames])
    ends_labelled = shown[frames] >= 0
    first_delay = first_at[frames][labelled] - t[labelled]
    stable_delay = stable_at[frames][ends_labelled] - t[ends_labelled]
    to_ref = {code[k]: ref_names.index(v) for k, v in mapping.items() if k in code}
    first_ok = np.array([to_ref.get(int(l), -9) == int(j) for l, j in zip(first_label[frames], true_idx)])

    def dist(x):
        if len(x) == 0:
            return None
        return dict(median=float(np.median(x)), p90=float(np.percentile(x, 90)), max=float(np.max(x)))

    return dict(
        updates=len(updates),
        firstDelay=dist(first_delay), stableDelay=dist(stable_delay),
        relabelled=float(changed[frames][labelled].mean()) if labelled.any() else None,
        agreementFirstShown=float(first_ok.mean()),
        everLabelled=float(labelled.mean()),
    )


def shown_at_end(updates):
    """The spans a streaming engine shows once every update has arrived."""
    shown = []
    for u in sorted(updates, key=lambda u: u["at"] + u.get("lagMs", 0) / 1000):
        a, b = u["from"], u["to"]
        kept = []
        for s in shown:
            if s["end"] <= a or s["start"] >= b:
                kept.append(s)
                continue
            if s["start"] < a:
                kept.append(dict(s, end=a))
            if s["end"] > b:
                kept.append(dict(s, start=b))
        shown = kept + [dict(speaker=s["speaker"], start=max(a, s["start"]), end=min(b, s["end"]))
                        for s in u["spans"] if min(b, s["end"]) > max(a, s["start"])]
    return shown


def score_file(reference_path, result_path, which="live"):
    reference = load_reference(reference_path)
    result = json.load(open(result_path))
    if which == "final-pass":
        return score(reference, result["finalPass"], result["audioSeconds"])
    return score(reference, result["final"], result["audioSeconds"], result.get("updates"))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("reference")
    p.add_argument("result")
    p.add_argument("--which", choices=["live", "final-pass"], default="live")
    a = p.parse_args()
    print(json.dumps(score_file(a.reference, a.result, a.which), indent=1))


if __name__ == "__main__":
    main()
