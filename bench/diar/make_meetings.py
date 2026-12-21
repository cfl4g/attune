#!/usr/bin/env python3
"""Writes synthetic meetings for the speaker bench (the bake-off's fixtures).

Reuses scripts/synthetic-meeting.py for its made-up transcript and its
macOS `say` clips, and adds what that
generator does not do: 2 to 8 speakers, short interjections ("Right.",
"Mm-hmm."), and turns that start before the previous speaker has finished.
Nothing comes from a real meeting. macOS only (`say`, `afconvert`).

    make_meetings.py --out <dir> [--speakers 2 4 6 8] [--minutes 5]

Writes <dir>/synth-<n>spk/meeting.wav (16 kHz mono) and reference.tsv
(utterance, speaker, start, end in seconds, kind, text). Reference times are
the first and last loud sample of each clip, as in the Attune generator.
"""
import argparse
import array
import concurrent.futures
import importlib.util
import os
import random
import sys

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
GENERATOR = os.path.join(HERE, "..", "..", "scripts", "synthetic-meeting.py")

# Distinct macOS voices, in the order speakers are added. 7 and 8 add a second
# and third Indian English voice, so the larger meetings include similar voices.
VOICE_ORDER = ["Samantha", "Rishi", "Karen", "Moira", "Daniel", "Tessa", "Aman", "Tara"]
NAMES = ["Anna", "Ben", "Carla", "Dev", "Emil", "Fiona", "Gita", "Hari"]
INTERJECTIONS = ["Right.", "Yeah.", "Mm-hmm.", "Okay.", "Sure.", "Exactly.", "Good point.", "Agreed.", "No.", "Hm."]
INTERJECTION_RATE = 0.25   # after a turn, someone else says a short word
INTERJECTION_OVERLAP = 0.5  # of which this share starts before the turn ends
OVERLAP_RATE = 0.15        # a new turn starts before the previous one ends
GAIN = 0.7                 # per clip, so overlapping speech rarely clips


def load_generator():
    spec = importlib.util.spec_from_file_location("attune_synthetic_meeting", GENERATOR)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def place(gen, rng, names, minutes, spoken):
    """Lays the transcript's utterances on a timeline: turns, overlaps and
    interjections. Returns (start_sample, speaker, kind, text, samples) per
    utterance and where the latest one ends, in samples. The quality
    check's meetings (bench/quality/make_meetings.py) are laid out with it
    too."""
    rate = gen.RATE
    lines = gen.transcript(rng, int(minutes * 60 / 3.2))
    placed = []  # (start_sample, speaker, kind, text, samples)
    cursor = 0   # end of the latest-ending utterance, in samples
    previous = None
    for speaker, text in lines:
        samples = spoken[(gen.VOICES[speaker], text)]
        if speaker == previous:
            start = cursor + int(gen.SENTENCE_GAP * rate)
            kind = "sentence"
        elif previous is not None and rng.random() < OVERLAP_RATE:
            start = max(0, cursor - int(rng.uniform(0.3, 1.2) * rate))
            kind = "overlap"
        else:
            start = cursor + int(gen.TURN_GAP * rate)
            kind = "sentence"
        placed.append((start, speaker, kind, text, samples))
        cursor = max(cursor, start + len(samples))
        # A short interjection by someone else, sometimes over the end of this sentence.
        if rng.random() < INTERJECTION_RATE:
            other = rng.choice([n for n in names if n != speaker])
            word = rng.choice(INTERJECTIONS)
            clip = spoken[(gen.VOICES[other], word)]
            if rng.random() < INTERJECTION_OVERLAP:
                at = max(start, start + len(samples) - int(rng.uniform(0.2, 0.6) * rate))
            else:
                at = start + len(samples) + int(0.3 * rate)
            placed.append((at, other, "interjection", word, clip))
            cursor = max(cursor, at + len(clip))
        previous = speaker
        if cursor / rate >= minutes * 60:
            break

    return placed, cursor


def build(gen, speakers, minutes, seed, out):
    rate = gen.RATE
    names = NAMES[:speakers]
    gen.VOICES = dict(zip(names, VOICE_ORDER[:speakers]))
    # The clips the transcript needs; `place` then draws the same transcript
    # again from a fresh generator, so a meeting depends only on its seed.
    lines = gen.transcript(random.Random(seed), int(minutes * 60 / 3.2))
    clips = os.path.join(out, "..", "clips")
    os.makedirs(clips, exist_ok=True)
    wanted = sorted(set((gen.VOICES[s], t) for s, t in lines) |
                    set((v, t) for v in gen.VOICES.values() for t in INTERJECTIONS))
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        spoken = dict(zip(wanted, pool.map(lambda c: gen.speak(clips, *c), wanted)))

    placed, cursor = place(gen, random.Random(seed), names, minutes, spoken)

    total = cursor + 2 * rate
    mix = [0.0] * total
    for start, _, _, _, samples in placed:
        for i, value in enumerate(samples):
            mix[start + i] += value * GAIN
    peak = max(1.0, max(abs(v) for v in mix))
    scale = min(1.0, 32000 / peak)
    output = array.array("h", (int(v * scale) for v in mix))
    os.makedirs(out, exist_ok=True)
    gen.write_wav(os.path.join(out, "meeting.wav"), output)
    placed.sort(key=lambda p: p[0])
    with open(os.path.join(out, "reference.tsv"), "w") as f:
        f.write("utterance\tspeaker\tstart\tend\tkind\ttext\n")
        for i, (start, speaker, kind, text, samples) in enumerate(placed):
            f.write(f"{i}\t{speaker}\t{start / rate:.3f}\t{(start + len(samples)) / rate:.3f}\t{kind}\t{text}\n")
    kinds = {k: sum(1 for p in placed if p[2] == k) for k in ("sentence", "overlap", "interjection")}
    print(f"{out}: {speakers} speakers, {len(placed)} utterances {kinds}, {total / rate / 60:.2f} min, scale {scale:.2f}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True)
    parser.add_argument("--speakers", type=int, nargs="+", default=[2, 4, 6, 8])
    parser.add_argument("--minutes", type=float, default=5)
    parser.add_argument("--seed", type=int, default=100, help="meeting n uses seed + n")
    parser.add_argument("--prefix", default="synth")
    args = parser.parse_args()
    gen = load_generator()
    for n in args.speakers:
        build(gen, n, args.minutes, seed=args.seed + n, out=os.path.join(args.out, f"{args.prefix}-{n}spk"))


if __name__ == "__main__":
    main()
