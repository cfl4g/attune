#!/usr/bin/env python3
"""Markdown tables from analyze.py's summary.

    make_tables.py summary.json > tables.md
"""
import json
import statistics
import sys

ORDER = ["attune-final", "attune-live", "fluid-sortformer", "tcpp-sortformer-vhigh", "tcpp-sortformer-high",
         "tcpp-sortformer-low", "tcpp-multitalker", "sherpa-offline", "sherpa-live", "sherpa-offline-real", "sherpa-live-real"]
NAMES = {
    "attune-final": "Attune final pass (FluidAudio offline, Core ML)",
    "attune-live": "Attune live path (FluidAudio online + re-runs)",
    "fluid-sortformer": "FluidAudio Sortformer v2.1 (Core ML, 1.04 s)",
    "tcpp-sortformer-vhigh": "transcribe.cpp Sortformer, very high latency (30 s)",
    "tcpp-sortformer-high": "transcribe.cpp Sortformer, high latency (10 s)",
    "tcpp-sortformer-low": "transcribe.cpp Sortformer, low latency (1.04 s)",
    "tcpp-multitalker": "transcribe.cpp multitalker Parakeet (words)",
    "sherpa-offline": "sherpa-onnx offline (CPU), threshold 0.4",
    "sherpa-live": "sherpa-onnx live, Attune-style (CPU), distance 0.15",
    "sherpa-offline-real": "sherpa-onnx offline, real-speech threshold 0.6",
    "sherpa-live-real": "sherpa-onnx live, real-speech distance 0.25",
}
FIXTURES = ["synth-2spk", "synth-4spk", "synth-6spk", "synth-8spk", "panel-4spk", "ami-es2004a"]


def pct(x):
    return "–" if x is None else f"{100 * x:.1f}"


def rng(d, fmt="{:.0f}"):
    if not d:
        return "–"
    return f"{fmt.format(d['median'])} ({fmt.format(d['min'])}–{fmt.format(d['max'])})"


def main():
    s = json.load(open(sys.argv[1]))
    fixtures = [f for f in FIXTURES if f in s]
    configs = [c for c in ORDER if any(c in s[f] for f in fixtures)]

    print("### Agreement with the true speaker, % (voices found / speakers; labels with ≥ 2 s)\n")
    print("| Configuration | " + " | ".join(fixtures) + " |")
    print("|---|" + "---:|" * len(fixtures))
    for c in configs:
        cells = []
        for f in fixtures:
            r = s[f].get(c)
            if not r:
                cells.append("–")
                continue
            q = r["quality"]
            flag = "" if r["sameLabelsEveryRun"] else "†"
            cells.append(f"{pct(q['agreement'])} ({q['voicesFound']}/{q['referenceSpeakers']}; {q['speakersFound']}){flag}")
        print(f"| {NAMES[c]} | " + " | ".join(cells) + " |")
    print("\n† labels differed between the three runs; the first run is shown.\n")

    print("### Agreement with words assigned as Attune's assembler does (nearest span fills gaps), %\n")
    print("| Configuration | " + " | ".join(fixtures) + " |")
    print("|---|" + "---:|" * len(fixtures))
    for c in configs:
        cells = ["–" if not s[f].get(c) else pct(s[f][c]["quality"]["assignedAgreement"]) for f in fixtures]
        print(f"| {NAMES[c]} | " + " | ".join(cells) + " |")

    print("\n### Agreement where the engine shows one label, % / DER, %\n")
    print("| Configuration | " + " | ".join(fixtures) + " |")
    print("|---|" + "---:|" * len(fixtures))
    for c in configs:
        cells = []
        for f in fixtures:
            r = s[f].get(c)
            cells.append("–" if not r else f"{pct(r['quality']['agreementWhenLabelled'])} / {pct(r['quality']['der'])}")
        print(f"| {NAMES[c]} | " + " | ".join(cells) + " |")

    print("\n### Live behaviour (median over fixtures)\n")
    print("| Configuration | First label, s (median / p90) | Stable label, s (median / p90) | Speech relabelled after showing, % | Agreement of first label shown, % | Prefix probe: frames older than the chunk horizon that changed |")
    print("|---|---:|---:|---:|---:|---|")
    for c in configs:
        rows = [s[f][c] for f in fixtures if c in s[f] and s[f][c]["quality"].get("streaming")]
        if not rows:
            continue
        st = [r["quality"]["streaming"] for r in rows]
        med = lambda xs: statistics.median([x for x in xs if x is not None]) if any(x is not None for x in xs) else None
        fd = f"{med([x['firstDelay']['median'] for x in st]):.2f} / {med([x['firstDelay']['p90'] for x in st]):.2f}"
        sd = f"{med([x['stableDelay']['median'] for x in st]):.2f} / {med([x['stableDelay']['p90'] for x in st]):.2f}"
        probes = [r["probe"] for r in rows if "probe" in r]
        probe = "–" if not probes else (f"{sum(p['cuts'] for p in probes)} cuts, worst {100 * max(p['worstChangedShare'] for p in probes):.2f} % changed" )
        print(f"| {NAMES[c]} | {fd} | {sd} | {pct(med([x['relabelled'] for x in st]))} | {pct(med([x['agreementFirstShown'] for x in st]))} | {probe} |")

    print("\n### Cost on the five 5-minute meetings (median of the per-meeting medians of 3 runs; range across meetings)\n")
    print("| Configuration | Engine time, s | × real time | Process CPU, s | Max RSS, MiB | Peak footprint, MiB |")
    print("|---|---:|---:|---:|---:|---:|")
    five = [f for f in fixtures if f != "panel-4spk"]
    for c in configs:
        rows = [s[f][c] for f in five if c in s[f]]
        if not rows:
            continue

        def pool(key, scale=1.0):
            vals = []
            for r in rows:
                d = r.get(key)
                if d:
                    vals += [d["median"] * scale]
            return dict(median=statistics.median(vals), min=min(vals), max=max(vals)) if vals else None
        print(f"| {NAMES[c]} | {rng(pool('engineMs', 0.001), '{:.2f}')} | {rng(pool('realtimeMultiple'), '{:.0f}')} | "
              f"{rng(pool('cpuSeconds'), '{:.2f}')} | {rng(pool('maxRssMiB'))} | {rng(pool('peakFootprintMiB'))} |")
    mt = [(f, s[f]["tcpp-multitalker"].get("wer")) for f in fixtures if "tcpp-multitalker" in s[f]]
    if mt:
        print("\nMultitalker word error rate (time-ordered words vs script, speakers ignored): " +
              ", ".join(f"{f} {pct(w)} %" for f, w in mt if w is not None))


if __name__ == "__main__":
    main()
