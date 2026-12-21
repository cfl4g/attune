#!/usr/bin/env python3
"""Turns a speaker engine's output into a recorded speaker event file: one
`attune_core::engine::TimedEvent` per line, each at the stream time the
label would show live (`attune-quality score --track name=speech,speakers`).

    speakers.py sortformer <tcpp-diar output.json> <out.jsonl>
    speakers.py attune     <diar-bench live output.json> <out.jsonl>
    speakers.py all        <run_engines.sh output dir> <out dir>

`all` converts every run `run_engines.sh` kept (<meeting>/<engine>-<input>-
<run>.json) to <out>/<meeting>/<engine>-<input>-<run>.jsonl, and writes its
cost beside it (.cost.json: engine seconds, process CPU seconds, peak
memory, from the run and its /usr/bin/time -l output).

- `sortformer`: transcribe.cpp's streaming Sortformer, low latency (0.48 s
  chunks, 0.56 s look-ahead), from the speaker bake-off's `tcpp-diar`.
  transcribe.cpp offers only a whole-recording call, so the live timeline
  comes from the model's chunk geometry, as the bake-off derived it: chunk
  k's labels show once the chunk and its look-ahead have arrived, plus the
  run's compute per chunk. The bake-off's prefix probe found that earlier
  labels never change when more audio arrives (0 % of 49 cuts), which is
  what makes this valid. Each chunk sends its piece of every segment as
  closed segments; labels never change.
- `attune`: FluidAudio's live path with its label rules, from the
  bake-off's `diar-bench live`, unchanged: each 2 s online step's spans as
  closed segments, each re-run or accepted merge as a `history` that
  replaces the spans before its end, each shown at its audio time plus the
  time it
  took. Labels ("Speaker 3") become IDs in order of first appearance.
"""
import glob
import json
import math
import os
import re
import sys

CHUNK = 0.48
LOOK_AHEAD = 0.56
MIN_PIECE = 0.01


def segment(speaker, start, end):
    return {"speaker": speaker, "start": round(start, 6), "end": round(end, 6)}


def event(at, kind, **body):
    return {"at": round(at, 6), "speaker": {kind: body}}


def sortformer(run):
    audio = run["audioSeconds"]
    chunks = max(1, math.ceil(audio / CHUNK))
    compute = run["elapsedMs"] / 1000.0 / chunks
    segments = sorted(run["output"]["segments"], key=lambda s: s["start"])
    events = []
    for k in range(chunks):
        lo, hi = k * CHUNK, min(audio, (k + 1) * CHUNK)
        pieces = [segment(int(s["speaker"]), max(lo, s["start"]), min(hi, s["end"]))
                  for s in segments if s["start"] < hi and s["end"] > lo
                  and min(hi, s["end"]) - max(lo, s["start"]) >= MIN_PIECE]
        if pieces:
            events.append(event(hi + LOOK_AHEAD + compute, "segments", closed=pieces, open=[]))
    return events


def attune(run):
    ids = {}

    def spans(items):
        out = []
        for s in items:
            speaker = ids.setdefault(s["speaker"], len(ids))
            if s["end"] > s["start"]:
                out.append(segment(speaker, s["start"], s["end"]))
        return out

    events = []
    for update in run["updates"]:
        at = update["at"] + update["lagMs"] / 1000.0
        if update["kind"] in ("online", "finish"):
            closed = spans(update["spans"])
            if closed:
                events.append(event(at, "segments", closed=closed, open=[]))
        elif update["kind"] in ("history", "merge"):
            events.append(event(at, "history", until=round(update["to"], 6), segments=spans(update["spans"])))
        else:
            raise SystemExit(f"unknown update kind {update['kind']}")
    return events


def write(events, out):
    events.sort(key=lambda e: e["at"])
    with open(out, "w") as f:
        for e in events:
            f.write(json.dumps(e) + "\n")


def cost(run, time_file):
    """Engine time from the run; CPU and memory of the whole process
    (load, warm-up and run) from /usr/bin/time -l."""
    text = open(time_file).read()
    def number(pattern):
        match = re.search(pattern, text)
        return float(match.group(1)) if match else None
    user, system = number(r"([\d.]+) user"), number(r"([\d.]+) sys")
    rss, footprint = number(r"(\d+)\s+maximum resident set size"), number(r"(\d+)\s+peak memory footprint")
    return {
        "engine_s": round(run["elapsedMs"] / 1000.0, 3),
        "audio_s": run["audioSeconds"],
        "cpu_s": round(user + system, 3) if user is not None and system is not None else None,
        "max_rss_mib": round(rss / 2**20, 1) if rss else None,
        "peak_footprint_mib": round(footprint / 2**20, 1) if footprint else None,
    }


def main():
    kind, source, out = sys.argv[1:4]
    if kind != "all":
        write({"sortformer": sortformer, "attune": attune}[kind](json.load(open(source))), out)
        return
    for path in sorted(glob.glob(os.path.join(source, "*", "*-*-*.json"))):
        meeting = os.path.basename(os.path.dirname(path))
        stem = os.path.basename(path)[:-len(".json")]
        engine = "sortformer" if stem.startswith("sortformer-") else "attune"
        run = json.load(open(path))
        os.makedirs(os.path.join(out, meeting), exist_ok=True)
        write({"sortformer": sortformer, "attune": attune}[engine](run), os.path.join(out, meeting, stem + ".jsonl"))
        with open(os.path.join(out, meeting, stem + ".cost.json"), "w") as f:
            json.dump(cost(run, path[:-len(".json")] + ".time"), f)


if __name__ == "__main__":
    main()
