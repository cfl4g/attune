# /// script
# requires-python = ">=3.11"
# dependencies = ["jiwer==3.1.0"]
# ///
"""Collect every run under RUNS_DIR into one table per dataset.

For each configuration name (e.g. fleurs-tcpp... file stem without the
round directory) it reports, across the rounds that ran it:
  WER/CER of each round (and whether the transcripts were identical),
  speed as times real time: median and range,
  first-text latency p50/p90 (streams): median of the per-round values,
  per-utterance compute p50/p90 (offline, short-form sets),
  load time, peak memory footprint and peak RSS (macOS /usr/bin/time -l).

Usage: uv run aggregate.py RUNS_DIR MANIFEST_FLEURS MANIFEST_FT MANIFEST_ALV > results.json
"""

import json
import re
import statistics as st
import sys
from collections import defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from score import load_jsonl, score  # noqa: E402


def time_stats(path: Path) -> dict:
    out = {}
    if not path.exists():
        return out
    text = path.read_text()
    for key, pattern in [("peak_footprint_mb", r"(\d+)\s+peak memory footprint"), ("max_rss_mb", r"(\d+)\s+maximum resident set size")]:
        m = re.search(pattern, text)
        if m:
            out[key] = round(int(m.group(1)) / 2**20)
    m = re.search(r"Maximum resident set size \(kbytes\): (\d+)", text)
    if m:
        out["max_rss_mb"] = round(int(m.group(1)) / 1024)
    return out


def pct(values: list[float], p: float) -> float | None:
    if not values:
        return None
    values = sorted(values)
    return round(values[round((len(values) - 1) * p)], 1)


def summarize(values: list[float]) -> dict | None:
    values = [v for v in values if v is not None]
    if not values:
        return None
    return {"median": round(st.median(values), 2), "min": round(min(values), 2), "max": round(max(values), 2), "n": len(values)}


def main() -> None:
    runs = Path(sys.argv[1])
    manifests = {"fleurs": load_jsonl(sys.argv[2]), "ft": load_jsonl(sys.argv[3]), "alv": load_jsonl(sys.argv[4])}
    by_name = defaultdict(list)
    for summary in sorted(runs.glob("*/*.summary.json")):
        if summary.parent.name in ("smoke", "stale", "diag", "linux"):
            continue
        name = summary.name.removesuffix(".summary.json")
        by_name[name].append(summary.parent)

    results = {}
    for name, dirs in sorted(by_name.items()):
        dataset = name.split("-")[0]
        manifest = manifests[dataset]
        rounds = []
        texts = []
        for d in dirs:
            lines = (d / f"{name}.summary.json").read_text().strip().splitlines()
            if not lines:
                rounds.append({"round": d.name, "failed": True})
                continue
            summary = json.loads(lines[-1])
            hyp_rows = load_jsonl(str(d / f"{name}.jsonl"))
            hyps = {r["id"]: r["text"] for r in hyp_rows}
            # Real-time runs cover only the first 25 files; score those alone.
            scored = [r for r in manifest if r["id"] in hyps] if name.endswith("-rt") else manifest
            s = score(scored, hyps)
            texts.append(tuple(sorted(hyps.items())))
            per_utt = [r["compute_ms"] for r in hyp_rows if "compute_ms" in r]
            rounds.append({
                "round": d.name, "wer": s["wer"], "cer": s["cer"], "empty_hyp": s["empty_hyp"], "utterances": s["utterances"],
                "x_realtime": summary.get("x_realtime"), "load_ms": summary.get("load_ms"),
                "latency_p50": (summary.get("latency_ms") or {}).get("p50"),
                "latency_p90": (summary.get("latency_ms") or {}).get("p90"),
                "utt_compute_p50": pct(per_utt, 0.5), "utt_compute_p90": pct(per_utt, 0.9),
                "errors": summary.get("errors", 0),
                **time_stats(d / f"{name}.time.txt"),
                "load_avg": (d / f"{name}.env.txt").read_text().split("load_start ")[1].split()[0],
            })
        ok = [r for r in rounds if not r.get("failed")]
        results[name] = {
            "rounds": rounds,
            "identical_transcripts": len(set(texts)) == 1 if texts else None,
            "wer": summarize([r["wer"] for r in ok]),
            "cer": summarize([r["cer"] for r in ok]),
            "x_realtime": summarize([r["x_realtime"] for r in ok]),
            "latency_p50": summarize([r["latency_p50"] for r in ok]),
            "latency_p90": summarize([r["latency_p90"] for r in ok]),
            "utt_compute_p50": summarize([r["utt_compute_p50"] for r in ok]),
            "utt_compute_p90": summarize([r["utt_compute_p90"] for r in ok]),
            "load_ms": summarize([r["load_ms"] for r in ok]),
            "peak_footprint_mb": summarize([r.get("peak_footprint_mb") for r in ok]),
            "max_rss_mb": summarize([r.get("max_rss_mb") for r in ok]),
        }
    json.dump(results, sys.stdout, indent=1, ensure_ascii=False)


if __name__ == "__main__":
    main()
