#!/usr/bin/env python3
"""Runs speaker backends and label policies over the bench's fixtures and
prints one table: the shared quality check for speaker detection.

Each fixture is a folder holding meeting.wav (16 kHz) and reference.tsv
(make_meetings.py, ami_excerpt.py). Each model and policy runs `--repeats`
times per fixture, one run at a time, under `/usr/bin/time` for CPU time and
memory; runs already in `--out` are kept, so an interrupted series resumes.

    run.py --fixtures <dir> --out <runs dir> [--models one-voice] \\
        [--policies stable] [--repeats 3] [--cuts 30,60.3,90.7] \\
        [--bench target/release/examples/diar-bench]

Build the runner first:
    cargo build --locked --release -p attune-diar --example diar-bench

Agreement and the other columns are described in score.py; the probe
column is probe.py's worst share of older labels that changed at a cut.
"""
import argparse
import json
import os
import re
import statistics
import subprocess
import sys

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import probe  # noqa: E402
import score  # noqa: E402


def parse_time(path):
    """Process CPU and memory from `/usr/bin/time -l` (macOS) or `-v` (Linux)."""
    text = open(path).read()
    if "Maximum resident set size (kbytes)" in text:
        get = lambda label: re.search(re.escape(label) + r":\s*([\d.:]+)", text).group(1)
        return dict(cpuSeconds=float(get("User time (seconds)")) + float(get("System time (seconds)")),
                    maxRssMiB=int(get("Maximum resident set size (kbytes)")) / 1024, peakFootprintMiB=None)
    _, user, system = map(float, re.search(r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys", text).groups())
    rss = int(re.search(r"(\d+)\s+maximum resident set size", text).group(1))
    peak = re.search(r"(\d+)\s+peak memory footprint", text)
    return dict(cpuSeconds=user + system, maxRssMiB=rss / 2**20,
                peakFootprintMiB=int(peak.group(1)) / 2**20 if peak else None)


def median(values):
    values = [v for v in values if v is not None]
    return statistics.median(values) if values else None


def cell(value, scale=1.0, digits=1):
    return "–" if value is None else f"{value * scale:.{digits}f}"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--fixtures", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--models", default="one-voice")
    p.add_argument("--policies", default="stable")
    p.add_argument("--repeats", type=int, default=3)
    p.add_argument("--cuts", default="")
    p.add_argument("--bench", default=os.path.join(HERE, "..", "..", "target", "release", "examples", "diar-bench"))
    a = p.parse_args()
    time_flag = "-l" if sys.platform == "darwin" else "-v"
    fixtures = sorted(f for f in os.listdir(a.fixtures)
                      if os.path.exists(os.path.join(a.fixtures, f, "meeting.wav")))
    rows = []
    for fixture in fixtures:
        folder = os.path.join(a.fixtures, fixture)
        reference = os.path.join(folder, "reference.tsv")
        for model in a.models.split(","):
            for policy in a.policies.split(","):
                config = f"{model}+{policy}"
                out = os.path.join(a.out, fixture)
                os.makedirs(out, exist_ok=True)
                runs = []
                for n in range(1, a.repeats + 1):
                    target = os.path.join(out, f"{config}-{n}.json")
                    timing = os.path.join(out, f"{config}-{n}.time")
                    if not os.path.exists(target):
                        print(f"{fixture} {config} run {n}", file=sys.stderr, flush=True)
                        command = [a.bench, "--model", model, "--policy", policy]
                        if a.cuts and n == 1:
                            command += ["--cuts", a.cuts]
                        command.append(os.path.join(folder, "meeting.wav"))
                        with open(target + ".tmp", "w") as stdout, open(timing, "w") as stderr:
                            done = subprocess.run(["/usr/bin/time", time_flag] + command, stdout=stdout, stderr=stderr)
                        if done.returncode != 0:
                            print(f"  failed with exit code {done.returncode}; see {timing}", file=sys.stderr)
                            continue
                        os.rename(target + ".tmp", target)
                    result = json.load(open(target))
                    live = score.score_file(reference, target, "live")
                    final = score.score_file(reference, target, "final-pass")
                    streaming = live.get("streaming") or {}
                    runs.append(dict(
                        agreement=live["agreement"], assigned=live["assignedAgreement"],
                        voices=f"{live['voicesFound']}/{live['referenceSpeakers']}",
                        first=(streaming.get("firstDelay") or {}).get("median"),
                        relabelled=streaming.get("relabelled"),
                        finalAgreement=final["agreement"], finalAssigned=final["assignedAgreement"],
                        finalVoices=f"{final['voicesFound']}/{final['referenceSpeakers']}",
                        probe=probe.probe(result, 2.0)["worstChangedShare"] if result.get("prefixes") else None,
                        loadMs=result["loadMs"], liveMs=result["liveMs"], finalPassMs=result["finalPassMs"],
                        audioSeconds=result["audioSeconds"], **parse_time(timing)))
                if runs:
                    m = lambda key: median([r[key] for r in runs])
                    rows.append([fixture, config,
                                 cell(m("agreement"), 100), cell(m("assigned"), 100), runs[0]["voices"],
                                 cell(m("first"), 1, 2), cell(m("relabelled"), 100),
                                 cell(next((r["probe"] for r in runs if r["probe"] is not None), None), 100, 2),
                                 cell(m("finalAgreement"), 100), cell(m("finalAssigned"), 100), runs[0]["finalVoices"],
                                 cell(m("loadMs"), 1e-3, 2), cell(m("liveMs"), 1e-3, 2), cell(m("finalPassMs"), 1e-3, 2),
                                 cell(m("cpuSeconds"), 1, 1), cell(m("maxRssMiB"), 1, 0),
                                 cell(m("peakFootprintMiB"), 1, 0), str(len(runs))])
    header = ["fixture", "model+policy", "live agreement %", "live assigned %", "voices",
              "first label s", "relabelled %", "probe %", "final-pass agreement %", "final-pass assigned %",
              "final voices", "load s", "live run s", "final pass s", "CPU s", "max RSS MiB", "peak footprint MiB",
              "runs"]
    print("| " + " | ".join(header) + " |")
    print("|" + "---|" * len(header))
    for row in rows:
        print("| " + " | ".join(row) + " |")


if __name__ == "__main__":
    main()
