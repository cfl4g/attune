#!/usr/bin/env python3
"""Runs every bake-off configuration on every fixture, REPEATS times each,
one after another (never two at once), under `/usr/bin/time -l` for CPU
time and memory. Also runs one prefix probe per transcribe.cpp
configuration and fixture (not timed).

    run_bakeoff.py --audio <fixtures> --runs <out> --tcpp <tcpp-diar binary> \
        --attune-bench <diar-bench binary> --python <python with sherpa-onnx> \
        --sherpa-models <dir> --sortformer <gguf> --multitalker <gguf> \
        [--only config,...] [--fixtures name,...] [--repeats 3]

Each run writes <runs>/<fixture>/<config>-<n>.json (the engine's stdout)
and .time (time -l). Existing results are kept, so an interrupted series
resumes.
"""
import argparse
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))


def configs(a):
    tc = lambda mode, model: [a.tcpp, mode, model, "{wav}", a.tcpp_backend] + (
        ["--threads", str(a.tcpp_threads)] if a.tcpp_threads else [])
    return {
        "tcpp-sortformer-low": tc("sortformer-low", a.sortformer),
        "tcpp-sortformer-high": tc("sortformer-high", a.sortformer),
        "tcpp-sortformer-vhigh": tc("sortformer-vhigh", a.sortformer),
        "tcpp-multitalker": tc("multitalker", a.multitalker),
        "sherpa-offline": [a.python, "-I", os.path.join(HERE, "sherpa_diar.py"), "offline", a.sherpa_models, "{wav}",
                           "--threads", "4", "--threshold", str(a.sherpa_offline_threshold)],
        "sherpa-live": [a.python, "-I", os.path.join(HERE, "sherpa_diar.py"), "live", a.sherpa_models, "{wav}",
                        "--threads", "1", "--threshold", str(a.sherpa_live_distance)],
        # The thresholds the held-out AMI excerpt preferred (calibrate_sherpa.py).
        "sherpa-offline-real": [a.python, "-I", os.path.join(HERE, "sherpa_diar.py"), "offline", a.sherpa_models, "{wav}",
                                "--threads", "4", "--threshold", "0.6"],
        "sherpa-live-real": [a.python, "-I", os.path.join(HERE, "sherpa_diar.py"), "live", a.sherpa_models, "{wav}",
                             "--threads", "1", "--threshold", "0.25"],
        "attune-live": [a.attune_bench, "live", "{wav}"],
        "attune-final": [a.attune_bench, "final", "{wav}"],
        "fluid-sortformer": [a.attune_bench, "sortformer", "{wav}"],
    }


PROBE_CUTS = "30,60.3,90.7,121,150.5,181,210.2,241,270.9"


def main():
    p = argparse.ArgumentParser()
    for name in ("audio", "runs", "tcpp", "python", "sherpa-models", "sortformer", "multitalker"):
        p.add_argument("--" + name, required=True)
    p.add_argument("--attune-bench", default="", help="macOS only")
    p.add_argument("--sherpa-offline-threshold", type=float, required=True)
    p.add_argument("--sherpa-live-distance", type=float, required=True)
    p.add_argument("--tcpp-backend", default="metal")
    p.add_argument("--tcpp-threads", type=int, default=0)
    p.add_argument("--only", default="")
    p.add_argument("--fixtures", default="")
    p.add_argument("--repeats", type=int, default=3)
    p.add_argument("--probe", action="store_true", help="run the prefix probes instead of the timed series")
    a = p.parse_args()
    all_configs = configs(a)
    # Configurations whose program is not given (the Swift harness on Linux) are skipped.
    chosen = [c for c in all_configs if all_configs[c][0] and (not a.only or c in a.only.split(","))]
    time_flag = "-l" if sys.platform == "darwin" else "-v"
    fixtures = sorted(f for f in os.listdir(a.audio) if os.path.exists(os.path.join(a.audio, f, "meeting.wav")))
    if a.fixtures:
        fixtures = [f for f in fixtures if f in a.fixtures.split(",")]
    for fixture in fixtures:
        wav = os.path.join(a.audio, fixture, "meeting.wav")
        out = os.path.join(a.runs, fixture)
        os.makedirs(out, exist_ok=True)
        for config in chosen:
            command = [part.format(wav=wav) for part in all_configs[config]]
            if a.probe:
                if not config.startswith("tcpp-") or config.endswith("vhigh"):
                    continue
                target = os.path.join(out, f"{config}-probe.json")
                if os.path.exists(target):
                    continue
                print(f"probe {fixture} {config}", flush=True)
                with open(target + ".tmp", "w") as stdout:
                    subprocess.run(command + ["--cuts", PROBE_CUTS], stdout=stdout, check=True)
                os.rename(target + ".tmp", target)
                continue
            for n in range(1, a.repeats + 1):
                target = os.path.join(out, f"{config}-{n}.json")
                if os.path.exists(target):
                    continue
                print(f"{fixture} {config} run {n}", flush=True)
                with open(target + ".tmp", "w") as stdout, open(os.path.join(out, f"{config}-{n}.time"), "w") as stderr:
                    result = subprocess.run(["/usr/bin/time", time_flag] + command, stdout=stdout, stderr=stderr)
                if result.returncode != 0:
                    print(f"  failed with exit code {result.returncode}", file=sys.stderr, flush=True)
                    continue
                os.rename(target + ".tmp", target)


if __name__ == "__main__":
    main()
