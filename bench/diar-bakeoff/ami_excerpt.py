#!/usr/bin/env python3
"""Cuts an excerpt of an AMI meeting (public, CC BY 4.0) into the bake-off's
fixture layout: meeting.wav plus reference.tsv from the word-aligned RTTM of
pyannote/AMI-diarization-setup (only_words).

    ami_excerpt.py <Mix-Headset.wav> <meeting.rttm> <start s> <end s> <out dir>
"""
import os
import sys
import wave

src, rttm, start, end, out = sys.argv[1], sys.argv[2], float(sys.argv[3]), float(sys.argv[4]), sys.argv[5]
os.makedirs(out, exist_ok=True)
with wave.open(src, "rb") as w:
    assert w.getframerate() == 16000 and w.getnchannels() == 1 and w.getsampwidth() == 2
    w.setpos(int(start * 16000))
    frames = w.readframes(int((end - start) * 16000))
with wave.open(os.path.join(out, "meeting.wav"), "wb") as o:
    o.setnchannels(1)
    o.setsampwidth(2)
    o.setframerate(16000)
    o.writeframes(frames)
rows = []
for line in open(rttm):
    f = line.split()
    s, d, who = float(f[3]), float(f[4]), f[7]
    a, b = max(s, start), min(s + d, end)
    if b > a:
        rows.append((a - start, b - start, who))
rows.sort()
with open(os.path.join(out, "reference.tsv"), "w") as o:
    o.write("utterance\tspeaker\tstart\tend\tkind\ttext\n")
    for i, (a, b, who) in enumerate(rows):
        o.write(f"{i}\t{who}\t{a:.3f}\t{b:.3f}\tami\t\n")
print(f"{out}: {len(rows)} segments, {len(set(r[2] for r in rows))} speakers, {end - start:.0f} s")
