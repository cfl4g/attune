#!/usr/bin/env python3
"""Picks sherpa-onnx's clustering threshold (offline) and speaker-memory
distance (live) on calibration fixtures that are not scored in the bake-off:
a synthetic meeting with another seed and an excerpt of another AMI meeting.

    calibrate_sherpa.py <models dir> <calibration fixture dir>...
"""
import sys

import sherpa_diar as sd
import score

models, fixtures = sys.argv[1], sys.argv[2:]
offline = [0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8]
live = [0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.6]
results = {"offline": {}, "live": {}}
for f in fixtures:
    audio = sd.read(f + "/meeting.wav")
    ref = score.load_reference(f + "/reference.tsv")
    for t in offline:
        d = sd.diarizer(models, 4, t)
        r = score.score(ref, sd.run_offline(d, audio), len(audio) / sd.RATE)
        results["offline"].setdefault(t, {})[f.rstrip("/").split("/")[-1]] = (r["agreement"], r["speakersFound"], r["referenceSpeakers"])
    d = sd.diarizer(models, 4, 0.5)
    ex = sd.embedder(models, 4)
    for t in live:
        final, _ = sd.run_live(d, ex, audio, t)
        r = score.score(ref, final, len(audio) / sd.RATE)
        results["live"].setdefault(t, {})[f.rstrip("/").split("/")[-1]] = (r["agreement"], r["speakersFound"], r["referenceSpeakers"])
for mode, rows in results.items():
    for t, per in rows.items():
        mean = sum(v[0] for v in per.values()) / len(per)
        print(mode, t, f"mean {mean:.3f}", {k: (round(a, 3), n, m) for k, (a, n, m) in per.items()})
