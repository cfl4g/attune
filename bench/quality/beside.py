#!/usr/bin/env python3
"""The beside-the-recognizers workload: does a speaker engine keep up while
both recognizers of a call run beside it, at real-time pace?

    beside.py [--speakers model:policy] [--recordings target/recordings]
              [--out target/beside/<model>]

It plays bench/recordings' `beside` pair once, as a call, through
`attune-quality listen --capture tracks --pace real-time --speakers ...`:
the real capture (the fixtures in place of the devices), a recognizer on
each track, and the app's speaker worker ("You" on the microphone, the
speaker engine on the system audio), in one process as the app runs them.
The microphone is a public headset recording (AMI), the system audio an
independent public meeting of seven people (NOTSOFAR): a load, not a
conversation, so nothing is scored.

The engines are the ones Automatic picks for an English meeting
(`attune_app::engine_choice`): Parakeet Unified live on each track (what
`attune-quality listen` runs, `LiveModel::for_language`), and by default the
speaker model `Checkpoint::automatic` picks: Nemotron 3 on a Mac, the
four-voice Sortformer elsewhere. `--speakers` names another
(`attune_diar::MODELS`).

It prints one JSON line and writes it to <out>/result.json:

- lost: packets a worker's queue was full for (the capture's one counter
  for every queue; any loss fails the keep-up check);
- longest lag of each recognizer and of the speaker engine: how long after
  a packet's last sample was due its engine was done with it;
- CPU seconds per audio minute and peak memory of the whole process
  (`/usr/bin/time`: peak footprint on macOS, which counts Metal buffers;
  maximum resident set on Linux);
- the load average before and after, and on macOS whether the keyboard and
  pointer stayed idle for the whole run.

One run is one observation of this machine as it is: run it with nothing
else busy and report the load. Fetch the pair first:
`python3 -I bench/recordings/fetch.py --fetch --only beside`.
"""
import argparse
import json
import os
import platform
import re
import subprocess
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))


def input_idle_seconds():
    """Seconds since the last keyboard or pointer input (macOS), else None."""
    if sys.platform != "darwin":
        return None
    out = subprocess.run(["ioreg", "-c", "IOHIDSystem", "-d", "4"], capture_output=True, text=True).stdout
    match = re.search(r'"HIDIdleTime" = (\d+)', out)
    return int(match.group(1)) / 1e9 if match else None


def process_cost(text):
    """CPU seconds and peak memory (MiB) from `/usr/bin/time -l` or `-v`."""
    number = lambda pattern: (m := re.search(pattern, text)) and float(m.group(1))
    if sys.platform == "darwin":
        cpu = number(r"([\d.]+) user") + number(r"([\d.]+) sys")
        return cpu, number(r"(\d+)\s+peak memory footprint") / 2**20, "peak footprint"
    cpu = number(r"User time \(seconds\): ([\d.]+)") + number(r"System time \(seconds\): ([\d.]+)")
    return cpu, number(r"Maximum resident set size \(kbytes\): (\d+)") / 1024, "max RSS"


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    # Checkpoint::automatic (crates/attune-diar/src/sortformer.rs).
    automatic = "nemotron" if sys.platform == "darwin" else "sortformer"
    p.add_argument("--speakers", default=f"{automatic}:stable",
                   help="attune_diar model:policy; default what Automatic picks here")
    p.add_argument("--recordings", default=os.path.join(ROOT, "target", "recordings"))
    p.add_argument("--out")
    a = p.parse_args()
    pair = os.path.join(a.recordings, "beside")
    for track in ("microphone.wav", "system.wav"):
        if not os.path.exists(os.path.join(pair, track)):
            raise SystemExit(f"{pair}/{track} is missing: python3 -I bench/recordings/fetch.py --fetch --only beside")
    out = a.out or os.path.join(ROOT, "target", "beside", a.speakers.split(":")[0])
    os.makedirs(out, exist_ok=True)
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "attune-quality"], cwd=ROOT, check=True,
                   stdout=sys.stderr)
    quality = os.path.join(ROOT, "target", "release", "attune-quality")

    time_flag = "-l" if sys.platform == "darwin" else "-v"
    command = ["/usr/bin/time", time_flag, quality, "listen", pair, "--capture", "tracks",
               "--pace", "real-time", "--speakers", a.speakers, "--out", out]
    load_before, idle_before = os.getloadavg(), input_idle_seconds()
    began = time.monotonic()
    with open(os.path.join(out, "stats.json"), "w") as stats, open(os.path.join(out, "time.txt"), "w") as cost:
        subprocess.run(command, stdout=stats, stderr=cost, check=True)
    wall = time.monotonic() - began
    load_after, idle_after = os.getloadavg(), input_idle_seconds()

    stats = json.load(open(os.path.join(out, "stats.json")))
    cpu, memory, memory_kind = process_cost(open(os.path.join(out, "time.txt")).read())
    audio_minutes = stats["microphone"]["audio_s"] / 60
    result = {
        "speech": "Parakeet Unified, one per track",
        "speakers": a.speakers,
        "machine": f"{platform.machine()} {platform.system()} {platform.release()}",
        "audioSeconds": stats["microphone"]["audio_s"],
        "wallSeconds": round(wall, 1),
        # One counter for every queue: the same number on each track.
        "lost": stats["microphone"]["missed_packets"],
        "longestLagMs": {
            "microphoneRecognizer": stats["microphone"]["max_lag_ms"],
            "systemRecognizer": stats["system"]["max_lag_ms"],
            "speakerEngine": stats["microphone"]["speaker_max_lag_ms"],
        },
        "cpuSecondsPerAudioMinute": round(cpu / audio_minutes, 2),
        "memoryMiB": round(memory, 1),
        "memoryKind": memory_kind,
        "loadBefore": [round(x, 2) for x in load_before],
        "loadAfter": [round(x, 2) for x in load_after],
        # Idle at the end for longer than the run lasted: nobody touched
        # the keyboard or pointer during it.
        "inputIdleThroughout": None if idle_after is None else idle_after >= wall,
        "inputIdleBeforeSeconds": idle_before and round(idle_before, 1),
    }
    with open(os.path.join(out, "result.json"), "w") as f:
        json.dump(result, f, indent=2)
    print(json.dumps(result))


if __name__ == "__main__":
    main()
