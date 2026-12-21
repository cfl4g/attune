#!/usr/bin/env python3
"""Writes a synthetic English meeting as speech: a transcript made up here,
spoken by four macOS `say` voices, as one 16 kHz mono WAV plus a manifest of
when each sentence's speech ends. Nothing comes from a real meeting.

    scripts/synthetic-meeting.py --minutes 2 --out <dir>

Writes <dir>/meeting.wav and <dir>/manifest.tsv (sentence, speaker, start,
end in seconds, text). Spoken clips are cached in <dir>/clips.

The speech benchmark (scripts/bench-speech) plays it. macOS only: it needs
`say` and `afconvert`.
"""
import argparse
import array
import concurrent.futures
import hashlib
import os
import random
import subprocess
import wave

VOICES = {"Anna": "Samantha", "Ben": "Rishi", "Carla": "Karen", "Dev": "Moira"}
RATE = 16_000
SENTENCE_GAP = 0.35
TURN_GAP = 0.8

TOPICS = ["the onboarding flow", "the billing migration", "next quarter's budget", "the hiring plan",
          "the customer pilot", "the release checklist", "the data retention policy", "the support backlog",
          "the pricing page", "the vendor contract", "the offsite agenda", "the security review",
          "the mobile beta", "the analytics dashboard", "the partner integration", "the roadmap review",
          "the incident follow-up", "the design system", "the sales handbook", "the accessibility audit"]
OPENERS = ["I think", "Honestly,", "From what I saw,", "To be fair,", "As far as I know,", "Just to add,",
           "My worry is that", "The good news is", "If I remember correctly,", "Looking at the numbers,"]
CLAIMS = ["{topic} is running about two weeks behind", "we still need a decision on {topic}",
          "{topic} needs one more round of review", "the team is happy with how {topic} is going",
          "we should split {topic} into smaller pieces", "{topic} depends on the legal sign-off",
          "nobody owns {topic} at the moment", "the cost of {topic} went up by ten percent",
          "customers keep asking about {topic}", "we could ship {topic} before the end of the month",
          "{topic} has three open questions left", "the estimate for {topic} was too optimistic"]
ASKS = ["Can someone take an action to follow up on {topic}?", "Who is going to own {topic} from here?",
        "Should we park {topic} until next week?", "Do we have the numbers for {topic} yet?",
        "What would it take to finish {topic} this sprint?", "Is anyone blocked on {topic}?"]
ANSWERS = ["I can take that one and report back on Friday.", "Let's agree to revisit it on Monday.",
           "I'll send a short summary to the group after this call.", "That sounds right to me, let's go with it.",
           "I'm not sure yet, I need to check with finance first.", "We decided last time to keep the scope small."]


def transcript(rng, sentences):
    speakers = list(VOICES)
    topic = rng.choice(TOPICS)
    speaker = rng.choice(speakers)
    lines = []
    while len(lines) < sentences:
        if rng.random() < 0.15:
            topic = rng.choice(TOPICS)
        for _ in range(rng.randint(1, 4)):
            kind = rng.random()
            if kind < 0.6:
                text = f"{rng.choice(OPENERS)} {rng.choice(CLAIMS).format(topic=topic)}."
            elif kind < 0.8:
                text = rng.choice(ASKS).format(topic=topic)
            else:
                text = rng.choice(ANSWERS)
            lines.append((speaker, text[0].upper() + text[1:]))
        speaker = rng.choice([s for s in speakers if s != speaker])
    return lines[:sentences]


def speak(clips, voice, text, rate=None):
    key = hashlib.sha1(f"{voice}\n{rate}\n{text}".encode()).hexdigest()[:16]
    wav = os.path.join(clips, f"{key}.wav")
    if not os.path.exists(wav):
        aiff = os.path.join(clips, f"{key}.aiff")
        subprocess.run(["say", "-v", voice, "-o", aiff] + (["-r", str(rate)] if rate else []) + [text], check=True)
        subprocess.run(["afconvert", "-f", "WAVE", "-d", f"LEI16@{RATE}", "-c", "1", aiff, wav], check=True)
        os.remove(aiff)
    with wave.open(wav, "rb") as clip:
        assert clip.getframerate() == RATE and clip.getnchannels() == 1 and clip.getsampwidth() == 2
        samples = array.array("h", clip.readframes(clip.getnframes()))
    # Trim the voice's own leading and trailing silence, so a sentence's
    # recorded end is when its last word stops.
    loud = [i for i, value in enumerate(samples) if abs(value) > 300]
    return samples[loud[0]:loud[-1] + 1] if loud else samples


def write_wav(path, samples):
    with wave.open(path, "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(RATE)
        out.writeframes(samples.tobytes())


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--minutes", type=float, default=62)
    parser.add_argument("--out", required=True)
    parser.add_argument("--seed", type=int, default=7)
    args = parser.parse_args()
    clips = os.path.join(args.out, "clips")
    os.makedirs(clips, exist_ok=True)
    rng = random.Random(args.seed)
    # About 4 s per sentence with its gap; trimmed below to the length asked for.
    lines = transcript(rng, int(args.minutes * 60 / 3.2))
    unique = sorted(set((VOICES[speaker], text) for speaker, text in lines))
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        spoken = dict(zip(unique, pool.map(lambda clip: speak(clips, *clip), unique)))
    audio = [spoken[(VOICES[speaker], text)] for speaker, text in lines]

    output = array.array("h")
    manifest = []
    previous = None
    for index, ((speaker, text), samples) in enumerate(zip(lines, audio)):
        gap = SENTENCE_GAP if speaker == previous else TURN_GAP
        output.extend([0] * int(gap * RATE))
        start = len(output) / RATE
        output.extend(samples)
        manifest.append((index, speaker, start, len(output) / RATE, text))
        previous = speaker
        if len(output) / RATE >= args.minutes * 60:
            break
    output.extend([0] * int(2 * RATE))
    write_wav(os.path.join(args.out, "meeting.wav"), output)
    with open(os.path.join(args.out, "manifest.tsv"), "w") as out:
        out.write("sentence\tspeaker\tstart\tend\ttext\n")
        for index, speaker, start, end, text in manifest:
            out.write(f"{index}\t{speaker}\t{start:.3f}\t{end:.3f}\t{text}\n")
    print(f"{len(manifest)} sentences, {len(output) / RATE / 60:.1f} min -> {args.out}/meeting.wav")


if __name__ == "__main__":
    main()
