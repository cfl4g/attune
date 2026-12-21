#!/usr/bin/env python3
"""Writes the quality check's synthetic meetings: made-up conversations
spoken by macOS `say` voices. Nothing comes from a real meeting.

    bench/quality/make_meetings.py --out <dir> [--only NAME ...]

Three kinds, each a folder with `microphone.wav`, for a call also
`system.wav` and `mixed.wav` (their sum, as capture mixes them), and
`reference.tsv` (utterance, speaker, track, start, end, kind, text; times
in seconds, from the first to the last loud sample of each clip):

- `synth-<n>spk` (n = 2, 4, 6, 8; 5 minutes): everyone in one room, on the
  microphone. The speaker bake-off's meetings, made the same way and with
  the same seeds (its `bench/diar/make_meetings.py`), so the numbers compare.
- `room-<n>spk` (n = 3, 4, 5; 3 minutes): the same, other seeds: a meeting
  room with one microphone and no call.
- `call-<n>spk` (n = 2 to 5; 3 minutes): a call. One local person on the
  microphone; the other n - 1 are remote, on the system audio. The call
  plays through the computer's speakers, so the microphone also hears the
  remote voices 50 ms later, 18 dB down, with a short room tail (the bleed
  Hex's echo suppression handles, `src/meeting/echo.rs`).

The voices and the timeline (turns that start 0.3 to 1.2 s before the
previous one ends, short interjections) are the speaker bench's
(`bench/diar/make_meetings.py`, on `scripts/synthetic-meeting.py`); this
adds the in-room and call layouts. macOS only: `say` and `afconvert`.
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


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# The speaker bench's generator: its voices, names, interjections, gain and
# timeline (`place`), so the synth meetings are the same and nothing is
# copied twice.
DIAR = load(os.path.join("..", "diar", "make_meetings.py"), "diar_make_meetings")
# The call's bleed: the speakers' sound reaching the microphone.
BLEED_DELAY = 0.050
BLEED_GAIN = 0.125  # -18 dB
BLEED_TAIL = [(0.012, 0.5), (0.027, 0.3), (0.045, 0.18), (0.070, 0.1)]  # (delay after, share)
MIC_NOISE = 20  # about -64 dBFS of room noise on the microphone

MEETINGS = (
    [(f"synth-{n}spk", "room", n, 5, 100 + n) for n in (2, 4, 6, 8)]
    + [(f"room-{n}spk", "room", n, 3, 300 + n) for n in (3, 4, 5)]
    + [(f"call-{n}spk", "call", n, 3, 200 + n) for n in (2, 3, 4, 5)]
)


def build(gen, name, kind, speakers, minutes, seed, out, clips):
    rate = gen.RATE
    names = DIAR.NAMES[:speakers]
    gen.VOICES = dict(zip(names, DIAR.VOICE_ORDER[:speakers]))
    rng = random.Random(seed)
    # Speak every sentence the transcript can hold first; the same rng then
    # places them, so a meeting depends only on its seed.
    probe = random.Random(seed)
    lines = gen.transcript(probe, int(minutes * 60 / 3.2))
    wanted = sorted(set((gen.VOICES[s], t) for s, t in lines) |
                    set((v, t) for v in gen.VOICES.values() for t in DIAR.INTERJECTIONS))
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        spoken = dict(zip(wanted, pool.map(lambda c: gen.speak(clips, *c), wanted)))
    placed, cursor = DIAR.place(gen, rng, names, minutes, spoken)
    total = cursor + 2 * rate

    local = names[0] if kind == "call" else None
    microphone = [0.0] * total
    system = [0.0] * total
    for start, speaker, _, _, samples in placed:
        track = system if local is not None and speaker != local else microphone
        for i, value in enumerate(samples):
            track[start + i] += value * DIAR.GAIN
    if local is not None:
        bleed(system, microphone, rate)
        noise = random.Random(seed * 7919)
        for i in range(total):
            microphone[i] += noise.gauss(0.0, MIC_NOISE)
    # One scale for both tracks, so their sum (what capture mixes) never clips.
    peak = max(1.0, max(abs(m + s) for m, s in zip(microphone, system)))
    scale = min(1.0, 32000 / peak)
    folder = os.path.join(out, name)
    os.makedirs(folder, exist_ok=True)
    gen.write_wav(os.path.join(folder, "microphone.wav"), array.array("h", (int(v * scale) for v in microphone)))
    if local is not None:
        gen.write_wav(os.path.join(folder, "system.wav"), array.array("h", (int(v * scale) for v in system)))
        # What capture's mixer makes of the two (their sum), for engines
        # that read a file.
        gen.write_wav(os.path.join(folder, "mixed.wav"),
                      array.array("h", (int(m * scale) + int(v * scale) for m, v in zip(microphone, system))))
    placed.sort(key=lambda p: p[0])
    with open(os.path.join(folder, "reference.tsv"), "w") as f:
        f.write("utterance\tspeaker\ttrack\tstart\tend\tkind\ttext\n")
        for i, (start, speaker, kind_, text, samples) in enumerate(placed):
            track = "system" if local is not None and speaker != local else "microphone"
            f.write(f"{i}\t{speaker}\t{track}\t{start / rate:.3f}\t{(start + len(samples)) / rate:.3f}\t{kind_}\t{text}\n")
    print(f"{folder}: {speakers} speakers ({kind}), {len(placed)} utterances, {total / rate / 60:.2f} min")


def bleed(system, microphone, rate):
    """Adds the speakers' sound to the microphone: delayed, quieter, with a
    short decaying tail of reflections."""
    taps = [(BLEED_DELAY, BLEED_GAIN)] + [(BLEED_DELAY + d, BLEED_GAIN * s) for d, s in BLEED_TAIL]
    for delay, gain in taps:
        shift = int(round(delay * rate))
        for i in range(len(system) - shift):
            value = system[i]
            if value:
                microphone[i + shift] += value * gain


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True)
    parser.add_argument("--clips", help="cache of spoken clips (default <out>/clips)")
    parser.add_argument("--only", nargs="*", help="meeting names to write (default all)")
    args = parser.parse_args()
    gen = DIAR.load_generator()
    clips = args.clips or os.path.join(args.out, "clips")
    os.makedirs(clips, exist_ok=True)
    for name, kind, speakers, minutes, seed in MEETINGS:
        if args.only and name not in args.only:
            continue
        build(gen, name, kind, speakers, minutes, seed, args.out, clips)


if __name__ == "__main__":
    main()
