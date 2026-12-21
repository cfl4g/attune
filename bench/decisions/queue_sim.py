#!/usr/bin/env python3
"""Simulates settle-to-map-change delay from frozen passage times and measured request times.

Models three request designs matching the live mapper:
  - each:   one request per settled passage, FIFO queue
  - batch:  when the worker is free, every waiting passage goes in one request
  - newest: when the worker is free, only the newest waiting passage is asked about;
            earlier waiting passages are skipped

Examples:
    # From a measured run of bench/decisions/run.py
    python3 -I bench/decisions/queue_sim.py \\
        --run target/decision-runs/model.json \\
        bench/decisions/suite/en-sales-call.json

    # From a fixed per-request latency (what-if sweep)
    python3 -I bench/decisions/queue_sim.py \\
        --request-ms 800 \\
        bench/decisions/suite/en-sales-call.json
"""
import argparse
import json
import os
import statistics
import sys


def percentile(sorted_vals, q):
    if not sorted_vals:
        return 0.0
    idx = min(len(sorted_vals) - 1, int(q * (len(sorted_vals) - 1) + 0.999999))
    return sorted_vals[idx]


def fit_batch_slope_ms(run_records):
    """Estimates marginal ms per extra question from measured (questions, median_ms) pairs."""
    xs = [r["questions"] for r in run_records if r.get("questions", 0) > 0]
    ys = [r["median_ms"] for r in run_records if r.get("questions", 0) > 0]
    if len(xs) < 2:
        return 0.0
    mx, my = statistics.mean(xs), statistics.mean(ys)
    denom = sum((x - mx) ** 2 for x in xs)
    if denom <= 0:
        return 0.0
    slope = sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / denom
    return max(0.0, slope)


def simulate_meeting(passages, req_ms_by_index, mode, batch_extra_ms_per_passage=0.0, target_ms=3000.0):
    """Discrete-event queue simulation for one meeting."""
    if not passages:
        return {
            "passages": 0,
            "answered": 0,
            "skipped": 0,
            "requests": 0,
            "median_ms": 0.0,
            "p95_ms": 0.0,
            "max_ms": 0.0,
            "within_target": 0,
            "within_target_pct": 100.0,
        }

    # Events are passage settle times in milliseconds, ordered by settled_s.
    items = sorted(passages, key=lambda p: (p["settled_s"], p["index"]))
    n = len(items)
    delays_ms = []
    skipped = 0
    requests = 0

    free_at = 0.0
    i = 0
    while i < n:
        t_settle = items[i]["settled_s"] * 1000.0
        start = max(free_at, t_settle)

        if mode == "each":
            batch = [items[i]]
            i += 1
        else:
            # Grab every passage that has settled by `start`.
            batch = [items[i]]
            i += 1
            while i < n and items[i]["settled_s"] * 1000.0 <= start:
                batch.append(items[i])
                i += 1

        newest = batch[-1]
        base_ms = req_ms_by_index[newest["index"]]
        if mode == "batch":
            dur_ms = base_ms + batch_extra_ms_per_passage * (len(batch) - 1)
            finish = start + dur_ms
            for p in batch:
                delays_ms.append(finish - p["settled_s"] * 1000.0)
        elif mode == "newest":
            dur_ms = base_ms
            finish = start + dur_ms
            skipped += len(batch) - 1
            delays_ms.append(finish - newest["settled_s"] * 1000.0)
        else:
            dur_ms = base_ms
            finish = start + dur_ms
            delays_ms.append(finish - newest["settled_s"] * 1000.0)

        free_at = finish
        requests += 1

    delays_sorted = sorted(delays_ms)
    within = sum(1 for d in delays_sorted if d <= target_ms)
    # Under `newest`, skipped passages never get their own map update, so report
    # both answered-within-target and total-passages-within-target.
    answered = len(delays_sorted)
    return {
        "passages": n,
        "answered": answered,
        "skipped": skipped,
        "requests": requests,
        "median_ms": round(statistics.median(delays_sorted), 1),
        "p95_ms": round(percentile(delays_sorted, 0.95), 1),
        "max_ms": round(delays_sorted[-1], 1),
        "within_target": within,
        "within_target_pct": round(100.0 * within / answered, 1) if answered else 0.0,
        "delays_ms": [round(d, 1) for d in delays_ms],
    }


def main():
    p = argparse.ArgumentParser(description="Simulate settle-to-map-change queueing delays.")
    p.add_argument("suites", nargs="+", help="Frozen suite JSON files")
    p.add_argument("--run", help="Measured JSON output from bench/decisions/run.py")
    p.add_argument("--request-ms", type=float, help="Fixed request latency in ms (what-if mode)")
    p.add_argument(
        "--batch-extra-ms",
        type=float,
        default=None,
        help="Extra ms per additional passage in a batched request (default: estimated from --run or 0)",
    )
    p.add_argument(
        "--modes",
        default="each,batch,newest",
        help="Comma-separated modes to simulate (default: each,batch,newest)",
    )
    p.add_argument("--target-ms", type=float, default=3000.0, help="Target delay in ms (default 3000)")
    p.add_argument("--out", default="", help="Write simulation results JSON to FILE")
    args = p.parse_args()

    if bool(args.run) == (args.request_ms is not None):
        p.error("Provide exactly one of --run or --request-ms")

    run_data = json.load(open(args.run)) if args.run else None
    modes = [m.strip() for m in args.modes.split(",") if m.strip()]
    for m in modes:
        if m not in ("each", "batch", "newest"):
            p.error(f"Unknown mode {m!r}; expected each, batch, or newest")

    by_meeting_run = {}
    if run_data:
        for rec in run_data.get("records", []):
            by_meeting_run.setdefault(rec["meeting"], {})[rec["index"]] = rec

    all_results = {"target_ms": args.target_ms, "source": args.run or f"fixed:{args.request_ms}ms", "meetings": {}}

    print(f"\n# Queue simulation (target: >=95% within {args.target_ms / 1000.0:.1f} s)\n")
    print("| Meeting | Mode | Requests | Answered | Skipped | Median | p95 | Worst | <=Target | Pass |")
    print("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |")

    for path in args.suites:
        suite = json.load(open(path))
        mid = suite["meeting"]["id"]
        passages = suite["passages"]
        if run_data:
            rec_map = by_meeting_run.get(mid, {})
            if not rec_map:
                # Fall back to the run's overall median if this meeting was not in the run.
                fallback = run_data["timing"]["median_ms"]
                req_ms = {p["index"]: fallback for p in passages}
                extra_ms = args.batch_extra_ms if args.batch_extra_ms is not None else 0.0
            else:
                fallback = statistics.median(r["median_ms"] for r in rec_map.values())
                req_ms = {p["index"]: rec_map[p["index"]]["median_ms"] if p["index"] in rec_map else fallback for p in passages}
                if args.batch_extra_ms is not None:
                    extra_ms = args.batch_extra_ms
                else:
                    # Estimate marginal cost of one extra passage's questions (~mean question count).
                    slope = fit_batch_slope_ms(list(rec_map.values()))
                    mean_q = statistics.mean(r["questions"] for r in rec_map.values())
                    extra_ms = slope * mean_q
        else:
            req_ms = {p["index"]: args.request_ms for p in passages}
            extra_ms = args.batch_extra_ms if args.batch_extra_ms is not None else 0.0

        m_out = {}
        for mode in modes:
            sim = simulate_meeting(passages, req_ms, mode, extra_ms, args.target_ms)
            passed = sim["within_target_pct"] >= 95.0 and (mode != "newest" or sim["skipped"] == 0)
            m_out[mode] = {k: v for k, v in sim.items() if k != "delays_ms"}
            m_out[mode]["pass"] = passed
            print(
                f"| {mid} | {mode} | {sim['requests']} | {sim['answered']} | {sim['skipped']} "
                f"| {sim['median_ms'] / 1000.0:.2f} s | {sim['p95_ms'] / 1000.0:.2f} s "
                f"| {sim['max_ms'] / 1000.0:.2f} s | {sim['within_target_pct']:.1f}% "
                f"| {'PASS' if passed else 'MISS'} |"
            )
        all_results["meetings"][mid] = m_out

    if args.out:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "w") as f:
            json.dump(all_results, f, indent=2)


if __name__ == "__main__":
    main()
