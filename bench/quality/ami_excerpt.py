#!/usr/bin/env python3
"""Cuts an excerpt of an AMI meeting (public, CC BY 4.0) into the quality
check's meeting layout: `microphone.wav` (the Mix-Headset recording, all
headsets summed, as one microphone would hear the room) and `reference.tsv`,
whose text and times come from AMI's manual word annotations.

    ami_excerpt.py <Mix-Headset.wav> <ami_public_manual folder> <meeting> \
        <start s> <end s> <out dir>

The annotations are `ami_public_manual_1.6.2.zip` from the AMI corpus
(groups.inf.ed.ac.uk/ami), unpacked: `words/<meeting>.<A-D>.words.xml` and
`corpusResources/meetings.xml` (which headset is which speaker). A speaker's
words with less than 0.5 s between them make one utterance. Punctuation is
dropped; words without times are skipped. The speaker bake-off used
ES2004a, 300 to 600 s.
"""
import os
import sys
import wave
import xml.etree.ElementTree as ET

NITE = "{http://nite.sourceforge.net/}"
GAP = 0.5

src, annotations, meeting, start, end, out = sys.argv[1:7]
start, end = float(start), float(end)

speakers = {}
for element in ET.parse(os.path.join(annotations, "corpusResources", "meetings.xml")).iter("meeting"):
    if element.get("observation") == meeting:
        for speaker in element.iter("speaker"):
            speakers[speaker.get("nxt_agent")] = speaker.get("global_name")

words = []
for agent, name in speakers.items():
    path = os.path.join(annotations, "words", f"{meeting}.{agent}.words.xml")
    for w in ET.parse(path).getroot().iter("w"):
        if w.get("punc") == "true" or w.get("starttime") is None or w.get("endtime") is None:
            continue
        a, b = float(w.get("starttime")), float(w.get("endtime"))
        if a >= start and b <= end and (w.text or "").strip():
            words.append((name, a - start, b - start, w.text.strip()))

utterances = []
for name in sorted(set(w[0] for w in words)):
    mine = sorted((w for w in words if w[0] == name), key=lambda w: w[1])
    current = None
    for _, a, b, text in mine:
        if current and a - current[2] < GAP:
            current[2] = max(current[2], b)
            current[3].append(text)
        else:
            current = [name, a, b, [text]]
            utterances.append(current)
utterances.sort(key=lambda u: u[1])

os.makedirs(out, exist_ok=True)
with wave.open(src, "rb") as w:
    assert w.getframerate() == 16000 and w.getnchannels() == 1 and w.getsampwidth() == 2
    w.setpos(int(start * 16000))
    frames = w.readframes(int((end - start) * 16000))
with wave.open(os.path.join(out, "microphone.wav"), "wb") as o:
    o.setnchannels(1)
    o.setsampwidth(2)
    o.setframerate(16000)
    o.writeframes(frames)
with open(os.path.join(out, "reference.tsv"), "w") as o:
    o.write("utterance\tspeaker\ttrack\tstart\tend\tkind\ttext\n")
    for i, (name, a, b, text) in enumerate(utterances):
        o.write(f"{i}\t{name}\tmicrophone\t{a:.3f}\t{b:.3f}\tami\t{' '.join(text)}\n")
print(f"{out}: {len(utterances)} utterances, {len(words)} words, {len(speakers)} speakers, {end - start:.0f} s")
