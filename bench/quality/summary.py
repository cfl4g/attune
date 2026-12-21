#!/usr/bin/env python3
"""Scores every run of `scripts/quality` with each speaker configuration
whose labels are there, and writes scores.jsonl and summary.md.

    summary.py <attune-quality> <meetings dir> <out dir> <speakers dir or ""> <runs>

Configurations (a call is a meeting with system.wav):

- app                     what the app does, live in the same pass when
                          scripts/quality had ATTUNE_QUALITY_DIARIZER: a
                          call's two tracks through the app's speaker worker
                          ("You" on the microphone, the diarizer on the
                          system audio once it talks), microphone words held
                          for the echo check; a room's microphone through
                          the diarizer
- lead                    the quality report's lead configuration on
                          recorded Sortformer labels: a call's microphone is
                          "You" from the start, Sortformer on the system
                          audio; a room's microphone through Sortformer
- mixed/sortformer        one stream; Sortformer
- tracks/sortformer×2     a call: two tracks, Sortformer on each
- mixed/fluid-rules       the reference line: one stream, FluidAudio with
                          label rules (re-runs, merges)
- mixed/fluid-online      one stream; FluidAudio's online labels, no re-runs
- words                   one stream, no speaker labels: the words and
                          their delay, with or without speaker events
- mixed/app-speakers      the live diarizer over one mixed stream

Every configuration goes through the app's transcript: a word shows its
label once its speaker engine has reached it.

Speaker events are paired with the listen run of the same number. Costs:
the listen process (capture and speech: CPU seconds, peak memory) and the
speaker engine processes (engine seconds, CPU seconds, peak memory).
"""
import json
import os
import re
import statistics
import subprocess
import sys

CONFIGS = [
    ("words", "Words only: one stream, no speaker labels"),
    ("app", "The app: You + Sortformer on the other side (call), Sortformer on the microphone (room), live"),
    ("lead", "Lead: You + Sortformer on the system audio (call), Sortformer on the microphone (room)"),
    ("mixed/sortformer", "One stream, Sortformer"),
    ("tracks/sortformer×2", "Two tracks, Sortformer on each"),
    ("mixed/fluid-rules", "Reference: one stream, FluidAudio with label rules (re-runs, merges)"),
    ("mixed/fluid-online", "One stream, FluidAudio online labels, no re-runs"),
    ("mixed/app-speakers", "One stream, the live diarizer (attune-diar)"),
]


# Kinds of meeting, by name: the synthetic calls and rooms, the speaker
# bake-off's synthetic meetings, and the public recordings by corpus
# (bench/recordings), VoxConverse apart because Nemotron 3 trained on it.
KINDS = ("call", "room", "synth", "ami", "notsofar", "aishell", "vox")


def kind(meeting):
    for prefix in KINDS:
        if meeting.startswith(prefix):
            return prefix
    return "other"


def listen_cost(folder):
    text = open(os.path.join(folder, "time.txt")).read()
    def number(pattern):
        match = re.search(pattern, text)
        return float(match.group(1)) if match else None
    user, system = number(r"([\d.]+) user"), number(r"([\d.]+) sys")
    rss = number(r"(\d+)\s+maximum resident set size")
    footprint = number(r"(\d+)\s+peak memory footprint")
    if rss is None:  # GNU time -v, kilobytes
        rss = number(r"Maximum resident set size \(kbytes\): (\d+)")
        rss = rss * 1024 if rss else None
        user, system = number(r"User time \(seconds\): ([\d.]+)"), number(r"System time \(seconds\): ([\d.]+)")
    stats = json.load(open(os.path.join(folder, "stats.json")))
    return {
        "speech_cpu_s": round(user + system, 2) if user is not None else None,
        "speech_rss_mib": round(rss / 2**20, 1) if rss else None,
        "speech_footprint_mib": round(footprint / 2**20, 1) if footprint else None,
        "missed_packets": sum(t["missed_packets"] for t in stats.values()),
    }


def configurations(meetings, out, speakers, meeting, run):
    """(name, tracks [(name, speech, speakers)], echo, listen folder)."""
    call = os.path.exists(os.path.join(meetings, meeting, "system.wav"))
    mixed = os.path.join(out, meeting, f"mixed-{run}")
    tracks = os.path.join(out, meeting, f"tracks-{run}")
    spk = lambda engine, track: os.path.join(speakers, meeting, f"{engine}-{track}-{run}.jsonl")
    have = lambda path: path in ("one", None) or os.path.exists(path)
    found = [("words", [("mixed", f"{mixed}/speech-mixed.jsonl", None)], False, mixed)]
    if call:
        found.append(("app", [(t, f"{tracks}/speech-{t}.jsonl", f"{tracks}/speakers-{t}.jsonl")
                              for t in ("microphone", "system")], True, tracks))
    else:
        found.append(("app", [("microphone", f"{mixed}/speech-mixed.jsonl", f"{mixed}/speakers-mixed.jsonl")],
                      False, mixed))
    if call:
        lead = ([("microphone", f"{tracks}/speech-microphone.jsonl", "one"),
                 ("system", f"{tracks}/speech-system.jsonl", spk("sortformer", "system"))], True, tracks)
    else:
        lead = ([("microphone", f"{mixed}/speech-mixed.jsonl", spk("sortformer", "microphone"))], False, mixed)
    found.append(("lead", lead[0], lead[1], lead[2]))
    mix_input = "mixed" if call else "microphone"
    found.append(("mixed/sortformer", [("mixed", f"{mixed}/speech-mixed.jsonl", spk("sortformer", mix_input))],
                  False, mixed))
    if call:
        found.append(("tracks/sortformer×2",
                      [("microphone", f"{tracks}/speech-microphone.jsonl", spk("sortformer", "microphone")),
                       ("system", f"{tracks}/speech-system.jsonl", spk("sortformer", "system"))], True, tracks))
    for engine in ("fluid-rules", "fluid-online"):
        found.append((f"mixed/{engine}", [("mixed", f"{mixed}/speech-mixed.jsonl", spk(engine, mix_input))],
                      False, mixed))
    found.append(("mixed/app-speakers",
                  [("mixed", f"{mixed}/speech-mixed.jsonl", f"{mixed}/speakers-mixed.jsonl")], False, mixed))
    return [c for c in found
            if os.path.exists(os.path.join(c[3], "stats.json"))
            and all(os.path.exists(t[1]) and have(t[2]) for t in c[1])]


def score(quality, meetings, meeting, tracks, echo):
    command = [quality, "score", os.path.join(meetings, meeting)]
    for name, speech, speakers in tracks:
        command += ["--track", f"{name}={speech}" + (f",{speakers}" if speakers else "")]
    if echo:
        command.append("--echo")
    return json.loads(subprocess.run(command, check=True, capture_output=True, text=True).stdout)


def speaker_cost(tracks):
    costs = [json.load(open(t[2][:-len(".jsonl")] + ".cost.json")) for t in tracks
             if t[2] not in ("one", None) and os.path.exists(t[2][:-len(".jsonl")] + ".cost.json")]
    if not costs:
        return {}
    total = lambda key: round(sum(c[key] for c in costs if c.get(key) is not None), 2)
    return {
        "speaker_engine_s": total("engine_s"),
        "speaker_cpu_s": total("cpu_s"),
        "speaker_rss_mib": round(sum(c["max_rss_mib"] or 0 for c in costs), 1),
        "speaker_footprint_mib": round(sum(c["peak_footprint_mib"] or 0 for c in costs), 1),
    }


def median_range(values, scale=1.0, digits=1):
    values = [v * scale for v in values if v is not None]
    if not values:
        return "–"
    m = statistics.median(values)
    lo, hi = min(values), max(values)
    if round(lo, digits) == round(hi, digits):
        return f"{m:.{digits}f}"
    return f"{m:.{digits}f} ({lo:.{digits}f}–{hi:.{digits}f})"


COLUMNS = [
    ("WER %", lambda r: r["wer"], 100, 1),
    ("cpWER %", lambda r: r["cpwer"], 100, 1),
    ("first words s", lambda r: r["first_words"]["median"], 1, 2),
    ("first label s", lambda r: r["first_label"]["median"], 1, 2),
    ("label stable s (median)", lambda r: r["stable_label"]["median"], 1, 2),
    ("label stable s (p90)", lambda r: r["stable_label"]["p90"], 1, 2),
    ("relabelled %", lambda r: r["relabelled"], 100, 1),
    ("words right speaker %", lambda r: r["words_right_speaker"], 100, 1),
    ("label right %", lambda r: r["label_accuracy"], 100, 1),
    ("first label right %", lambda r: r["first_label_accuracy"], 100, 1),
    ("labels / speakers", lambda r: r["labels"], 1, 0),
    ("speech CPU s", lambda r: r.get("speech_cpu_s"), 1, 1),
    ("speech peak MiB", lambda r: r.get("speech_footprint_mib") or r.get("speech_rss_mib"), 1, 0),
    ("speaker engine s", lambda r: r.get("speaker_engine_s"), 1, 1),
    ("speaker CPU s", lambda r: r.get("speaker_cpu_s"), 1, 1),
    ("speaker peak MiB", lambda r: r.get("speaker_footprint_mib"), 1, 0),
]


# The pass marks agreed for Attune, whatever the engine. A meeting meets
# one when the median of its runs does. "Never jump" allows what rounds to
# 0.0 %: a few 10 ms frames where words and segments meet.
TARGETS = [
    ("WER < 10 %", lambda r: r["wer"], lambda v: v < 0.10),
    ("first words ≤ 1.5 s", lambda r: r["first_words"]["median"], lambda v: v <= 1.5),
    ("first label ≤ 2 s", lambda r: r["first_label"]["median"], lambda v: v <= 2.0),
    ("right speaker ≥ 90 % of words", lambda r: r["words_right_speaker"], lambda v: v >= 0.90),
    ("labels never jump", lambda r: r["relabelled"], lambda v: v < 0.0005),
]

# The targets a configuration without speaker labels can meet.
WORD_TARGETS = {"WER < 10 %", "first words ≤ 1.5 s"}


def targets(rows, names):
    """Per configuration and kind of meeting: how many meetings meet each target."""
    lines = ["## Targets: meetings that meet each one", "",
             "| Configuration | Kind | " + " | ".join(t[0] for t in TARGETS) + " |",
             "|---|---|" + "---:|" * len(TARGETS)]
    for config, _ in CONFIGS:
        for group in KINDS:
            mine = [r for r in rows if r["config"] == config and r["kind"] == group]
            if not mine:
                continue
            by_meeting = {}
            for r in mine:
                by_meeting.setdefault(r["meeting"], []).append(r)
            cells = []
            for target, get, ok in TARGETS:
                if config == "words" and target not in WORD_TARGETS:
                    cells.append("–")
                    continue
                medians = [statistics.median([get(r) for r in rs if get(r) is not None])
                           for rs in by_meeting.values() if any(get(r) is not None for r in rs)]
                cells.append(f"{sum(ok(m) for m in medians)}/{len(by_meeting)}")
            lines.append(f"| {names[config]} | {group} | " + " | ".join(cells) + " |")
    return lines + [""]


def main():
    quality, meetings, out, speakers, runs = sys.argv[1:6]
    runs = int(runs)
    rows = []
    for meeting in sorted(os.listdir(meetings)):
        if not os.path.exists(os.path.join(meetings, meeting, "reference.tsv")):
            continue
        for run in range(1, runs + 1):
            for name, tracks, echo, listened in configurations(meetings, out, speakers or "/nonexistent", meeting, run):
                result = score(quality, meetings, meeting, tracks, echo)
                result.update({"meeting": meeting, "kind": kind(meeting), "config": name, "run": run})
                result.update(listen_cost(listened))
                result.update(speaker_cost(tracks))
                rows.append(result)
    with open(os.path.join(out, "scores.jsonl"), "w") as f:
        for row in rows:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")

    lines = ["# Quality check", "",
             f"Median (range) over {runs} runs per meeting. Each meeting's runs were one after another.", ""]
    names = dict(CONFIGS)
    lines += targets(rows, names)
    # Overall: per kind, the median over meetings of each meeting's median.
    lines += ["## Overall: median over meetings of each meeting's median", ""]
    header = "| Configuration | Meetings | " + " | ".join(c[0] for c in COLUMNS) + " |"
    for group in KINDS:
        group_rows = [r for r in rows if r["kind"] == group]
        if not group_rows:
            continue
        lines += [f"### {group}", "", header, "|---|---:|" + "---:|" * len(COLUMNS)]
        for config, _ in CONFIGS:
            mine = [r for r in group_rows if r["config"] == config]
            if not mine:
                continue
            by_meeting = {}
            for r in mine:
                by_meeting.setdefault(r["meeting"], []).append(r)
            cells = []
            for _, get, scale, digits in COLUMNS:
                medians = [statistics.median([get(r) for r in rs if get(r) is not None])
                           for rs in by_meeting.values() if any(get(r) is not None for r in rs)]
                cells.append(median_range(medians, scale, digits))
            lines.append(f"| {names[config]} | {len(by_meeting)} | " + " | ".join(cells) + " |")
        lines.append("")
    lines += ["## Per meeting", ""]
    for meeting in sorted({r["meeting"] for r in rows}):
        mine = [r for r in rows if r["meeting"] == meeting]
        lines += [f"### {meeting} ({mine[0]['speakers']} speakers)", "",
                  "| Configuration | " + " | ".join(c[0] for c in COLUMNS) + " |",
                  "|---|" + "---:|" * len(COLUMNS)]
        for config, _ in CONFIGS:
            rs = [r for r in mine if r["config"] == config]
            if rs:
                lines.append(f"| {names[config]} | " + " | ".join(
                    median_range([get(r) for r in rs], scale, digits) for _, get, scale, digits in COLUMNS) + " |")
        lines.append("")
    with open(os.path.join(out, "summary.md"), "w") as f:
        f.write("\n".join(lines))
    print(f"{len(rows)} scores: {os.path.join(out, 'scores.jsonl')}, {os.path.join(out, 'summary.md')}")


if __name__ == "__main__":
    main()
