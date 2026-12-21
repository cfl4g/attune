#!/usr/bin/env python3
"""Turns the runs into one summary: quality (score.py) from the first run,
whether the three runs gave the same labels, and the median and range of
engine time, CPU time and memory over the runs.

    analyze.py <fixtures dir> <runs dir> > summary.json

Streaming timelines: Attune live and sherpa live record what they show.
transcribe.cpp and FluidAudio Sortformer only have whole-run APIs, so their
timeline is derived from the model's chunk geometry: a chunk's labels show
once the chunk and its right context have arrived, plus the average compute
per chunk. The prefix probes check the premise, that labels before a cut
never change when more audio arrives (`probe` below).
"""
import json
import os
import re
import statistics
import sys

import score

# Chunk and right context in seconds (80 ms frames).
# transcribe.cpp src/arch/sortformer/stream.cpp k_presets via docs/porting/families/sortformer.md;
# multitalker: src/arch/parakeet/multitalker.cpp (14-frame chunks, no right context).
GEOMETRY = {
    "tcpp-sortformer-low": (6 * 0.08, 7 * 0.08),
    "tcpp-sortformer-high": (124 * 0.08, 1 * 0.08),
    "tcpp-sortformer-vhigh": (340 * 0.08, 40 * 0.08),
    "tcpp-multitalker": (14 * 0.08, 0.0),
}


def parse_time(path):
    text = open(path).read()
    if "Maximum resident set size (kbytes)" in text:  # GNU time -v (Linux)
        get = lambda label: re.search(re.escape(label) + r":\s*([\d.:]+)", text).group(1)
        wall = get("Elapsed (wall clock) time (h:mm:ss or m:ss)").split(":")
        return dict(wallSeconds=sum(float(x) * 60 ** i for i, x in enumerate(reversed(wall))),
                    cpuSeconds=float(get("User time (seconds)")) + float(get("System time (seconds)")),
                    maxRssMiB=int(get("Maximum resident set size (kbytes)")) / 1024, peakFootprintMiB=None)
    real, user, system = map(float, re.search(r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys", text).groups())
    rss = int(re.search(r"(\d+)\s+maximum resident set size", text).group(1))
    peak = re.search(r"(\d+)\s+peak memory footprint", text)
    return dict(wallSeconds=real, cpuSeconds=user + system, maxRssMiB=rss / 2**20,
                peakFootprintMiB=int(peak.group(1)) / 2**20 if peak else None)


def spans_of(config, j):
    """Final spans and the streaming updates, in score.py's format."""
    if config == "tcpp-multitalker":
        final = word_turns(j["output"]["words"])
        chunk, right = GEOMETRY[config]
        return final, derived_updates(final, j["audioSeconds"], chunk, right, j["elapsedMs"])
    if config.startswith("tcpp-"):
        out = j["output"]
        segs = [s for s in out["segments"] if s["speaker"] != 0]
        final = [dict(speaker=str(s["speaker"]), start=s["start"], end=s["end"]) for s in segs]
        chunk, right = GEOMETRY[config]
        return final, derived_updates(final, j["audioSeconds"], chunk, right, j["elapsedMs"])
    if config == "fluid-sortformer":
        final = j["segments"]
        return final, derived_updates(final, j["audioSeconds"], j["chunkSeconds"], j["rightSeconds"], j["elapsedMs"])
    if config in ("attune-live",):
        return score.shown_at_end(j["updates"]), j["updates"]
    if config in ("sherpa-live", "sherpa-live-real"):
        return j["final"], j["updates"]
    if config in ("sherpa-offline", "sherpa-offline-real"):
        return j["final"], None
    if config == "attune-final":
        return j["segments"], None
    raise ValueError(config)


def word_turns(words, gap=0.5):
    """Speaker-tagged words as turns: consecutive words of one speaker less
    than `gap` apart join, as a transcript row would show them."""
    turns = []
    for w in sorted((w for w in words if w["speaker"] != 0), key=lambda w: w["start"]):
        last = next((t for t in reversed(turns) if t["speaker"] == str(w["speaker"])), None)
        if last is not None and last is turns[-1] and w["start"] - last["end"] < gap:
            last["end"] = max(last["end"], w["end"])
        else:
            turns.append(dict(speaker=str(w["speaker"]), start=w["start"], end=max(w["end"], w["start"] + 0.01)))
    return turns


def word_error_rate(reference_tsv, words):
    """Plain WER of the time-ordered words against the scripted text (no
    speaker attribution); None when the fixture has no text."""
    import csv
    rows = list(csv.DictReader(open(reference_tsv), delimiter="\t"))
    if not all(r["text"] for r in rows):
        return None
    norm = lambda s: re.findall(r"[a-z0-9]+(?:'[a-z]+)?", s.lower())
    ref = norm(" ".join(r["text"] for r in sorted(rows, key=lambda r: float(r["start"]))))
    hyp = norm(" ".join(w["text"] for w in sorted(words, key=lambda w: w["start"])))
    row = list(range(len(hyp) + 1))
    for i, x in enumerate(ref, 1):
        nxt = [i]
        for k, y in enumerate(hyp, 1):
            nxt.append(min(row[k] + 1, nxt[-1] + 1, row[k - 1] + (x != y)))
        row = nxt
    return row[-1] / len(ref)


def derived_updates(final, duration, chunk, right, elapsed_ms):
    n = int(duration / chunk) + 1
    lag = elapsed_ms / n
    updates = []
    for k in range(n):
        a, b = k * chunk, min(duration, (k + 1) * chunk)
        spans = [dict(s, start=max(a, s["start"]), end=min(b, s["end"])) for s in final if s["start"] < b and s["end"] > a]
        updates.append(dict(kind="chunk", at=min(duration, b + right), lagMs=lag, to=b, spans=spans, **{"from": a}))
    return updates


def probe(config, j, frame=0.01):
    """Share of frames older than the chunk horizon whose label in a prefix
    run differs from the whole run, worst over the cuts."""
    import numpy as np
    chunk, right = GEOMETRY[config]
    horizon = chunk + right
    n = int(j["audioSeconds"] / frame) + 1

    def labels(segs, length):
        a = np.full(length, -1)
        for s in segs:
            if s["speaker"] == 0:
                continue
            lo, hi = int(round(s["start"] / frame)), min(length, int(round(s["end"] / frame)))
            a[lo:hi] = np.where(a[lo:hi] == -1, s["speaker"], 99)
        return a

    spans = (lambda out: [dict(t, speaker=int(t["speaker"])) for t in word_turns(out["words"])]) \
        if config == "tcpp-multitalker" else (lambda out: out["segments"])
    full = labels(spans(j["output"]), n)
    worst, cuts = 0.0, 0
    for p in j["prefixes"]:
        if p["cut"] >= j["audioSeconds"]:
            continue
        c = int(p["cut"] / frame)
        k = c - int(horizon / frame)
        if k <= 0:
            continue
        pre = labels(spans(p["output"]), c)
        worst = max(worst, float((pre[:k] != full[:k]).mean()))
        cuts += 1
    return dict(cuts=cuts, horizonSeconds=horizon, worstChangedShare=worst)


def dist(values):
    values = [v for v in values if v is not None]
    if not values:
        return None
    return dict(median=statistics.median(values), min=min(values), max=max(values), n=len(values))


def main():
    audio, runs = sys.argv[1], sys.argv[2]
    summary = {}
    for fixture in sorted(os.listdir(runs)):
        ref_path = os.path.join(audio, fixture, "reference.tsv")
        if not os.path.exists(ref_path):
            continue
        reference = score.load_reference(ref_path)
        folder = os.path.join(runs, fixture)
        configs = sorted({re.sub(r"-(\d+|probe)\.json$", "", f) for f in os.listdir(folder) if f.endswith(".json")})
        for config in configs:
            files = sorted(f for f in os.listdir(folder) if re.fullmatch(re.escape(config) + r"-\d+\.json", f))
            if not files:
                continue
            outputs = [json.load(open(os.path.join(folder, f))) for f in files]
            times = [parse_time(os.path.join(folder, f[:-5] + ".time")) for f in files]
            finals = [spans_of(config, j) for j in outputs]
            final, updates = finals[0]
            q = score.score(reference, final, outputs[0]["audioSeconds"], updates)
            same = all(json.dumps(f[0], sort_keys=True) == json.dumps(final, sort_keys=True) for f in finals)
            row = dict(quality=q, runs=len(outputs), sameLabelsEveryRun=same,
                       agreementPerRun=[score.score(reference, f[0], outputs[0]["audioSeconds"])["agreement"] for f in finals],
                       engineMs=dist([j["elapsedMs"] for j in outputs]),
                       realtimeMultiple=dist([j["audioSeconds"] * 1000 / j["elapsedMs"] for j in outputs]),
                       warmMs=dist([j.get("warmMs") for j in outputs]),
                       **{k: dist([t[k] for t in times]) for k in ("wallSeconds", "cpuSeconds", "maxRssMiB", "peakFootprintMiB")})
            if config == "tcpp-multitalker":
                row["wer"] = word_error_rate(ref_path, outputs[0]["output"]["words"])
            if config == "attune-live":
                row["rediarizationMs"] = outputs[0].get("rediarizationMs")
            probe_path = os.path.join(folder, f"{config}-probe.json")
            if os.path.exists(probe_path):
                row["probe"] = probe(config, json.load(open(probe_path)))
            summary.setdefault(fixture, {})[config] = row
    json.dump(summary, sys.stdout, indent=1)


if __name__ == "__main__":
    main()
