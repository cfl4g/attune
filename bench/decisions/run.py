#!/usr/bin/env python3
"""Runs frozen per-passage decision suites against any /v1/systemone server or adapter.

Evaluates accuracy by question type and by language plus per-request latency
(median and min-max range across N runs, default 3), with no session and no
real-time pacing.

Examples:
    # Against a llama-server managed by this script
    python3 -I bench/decisions/run.py \\
        --server /path/to/llama-server --model /path/to/model.gguf \\
        --out target/decision-runs/model.json \\
        bench/decisions/suite/en-sales-call.json

    # Against an already running /v1/systemone endpoint
    python3 -I bench/decisions/run.py \\
        --url http://127.0.0.1:18940/v1/systemone --name my-server \\
        --out target/decision-runs/run.json \\
        target/decision-suite/*.json

    # Through a custom runtime adapter (Python module exposing Adapter)
    python3 -I bench/decisions/run.py \\
        --adapter path/to/adapter.py --adapter-arg model=/path/to/weights \\
        bench/decisions/suite/en-sales-call.json
"""
import argparse
import importlib.util
import json
import os
import platform
import statistics
import subprocess
import sys
import time
import urllib.request

ALERT_THRESHOLDS = (("fewer", 0.9), ("normal", 0.75), ("more", 0.5))
YES_THRESHOLD = 0.5


def check_timed_environment(own_pid=None):
    """Checks mains power and absence of competing model servers on macOS."""
    if platform.system() == "Darwin":
        batt = subprocess.check_output(["pmset", "-g", "batt"], text=True)
        if "AC Power" not in batt:
            raise RuntimeError(
                "Timed run requires mains power (AC Power); pmset reports:\n" + batt.strip()
            )
    ps = subprocess.check_output(["ps", "-eo", "pid,comm"], text=True)
    for line in ps.splitlines()[1:]:
        parts = line.strip().split(None, 1)
        if len(parts) != 2:
            continue
        pid, comm = int(parts[0]), parts[1]
        if pid == own_pid:
            continue
        base = os.path.basename(comm)
        if base in ("llama-server", "omlx"):
            raise RuntimeError(
                f"Another model server is running (PID {pid}: {comm}); wait for it to finish."
            )


def sample_memory_mb(pid):
    """Returns (rss_mb, phys_footprint_mb_or_none) for a child process."""
    rss_mb = 0.0
    try:
        kb = int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], text=True).strip())
        rss_mb = kb / 1024.0
    except Exception:
        pass
    foot_mb = None
    if platform.system() == "Darwin":
        try:
            out = subprocess.check_output(
                ["footprint", "-p", str(pid)], text=True, stderr=subprocess.DEVNULL, timeout=5
            )
            for line in out.splitlines():
                if "phys_footprint:" in line:
                    tokens = line.split("phys_footprint:")[1].strip().split()
                    val, unit = float(tokens[0]), tokens[1].upper()
                    if unit.startswith("G"):
                        foot_mb = val * 1024.0
                    elif unit.startswith("K"):
                        foot_mb = val / 1024.0
                    else:
                        foot_mb = val
                    break
        except Exception:
            pass
    return rss_mb, foot_mb


class HttpClient:
    def __init__(self, url, model_name, timeout=300):
        self.url = url
        self.model_name = model_name
        self.timeout = timeout

    def decide(self, state, questions):
        body = json.dumps(
            {"model": self.model_name, "state": state, "questions": questions}
        ).encode()
        req = urllib.request.Request(
            self.url, data=body, headers={"Content-Type": "application/json"}
        )
        t0 = time.perf_counter()
        with urllib.request.urlopen(req, timeout=self.timeout) as resp:
            reply = json.load(resp)
        return (time.perf_counter() - t0) * 1000.0, reply


def load_adapter(path, kv_args):
    spec = importlib.util.spec_from_file_location("decision_adapter", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Could not load adapter module from {path}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    cfg = {}
    for item in kv_args:
        if "=" not in item:
            raise ValueError(f"--adapter-arg expects KEY=VALUE, got {item!r}")
        k, v = item.split("=", 1)
        cfg[k] = v
    return mod.Adapter(cfg)


def start_llama_server(args):
    extra = args.extra_args.split() if args.extra_args else []
    cmd = [
        args.server,
        "-m",
        args.model,
        "--host",
        "127.0.0.1",
        "--port",
        str(args.port),
        "-c",
        str(args.ctx),
        "-b",
        str(args.batch),
        "-ub",
        str(args.ubatch),
        "--parallel",
        str(args.parallel),
    ] + extra
    log_handle = open(args.log, "w") if args.log else subprocess.DEVNULL
    t0 = time.perf_counter()
    proc = subprocess.Popen(cmd, stdout=log_handle, stderr=subprocess.STDOUT)
    deadline = time.perf_counter() + 180.0
    load_ms = None
    while time.perf_counter() < deadline:
        if proc.poll() is not None:
            if log_handle != subprocess.DEVNULL:
                log_handle.close()
            raise RuntimeError(f"llama-server exited early with status {proc.returncode}")
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{args.port}/health", timeout=2) as r:
                if r.status == 200:
                    load_ms = (time.perf_counter() - t0) * 1000.0
                    break
        except Exception:
            pass
        time.sleep(0.05)
    if load_ms is None:
        proc.kill()
        proc.wait()
        if log_handle != subprocess.DEVNULL:
            log_handle.close()
        raise RuntimeError("llama-server did not become healthy within 180 s")
    return proc, log_handle, load_ms


def pick_answer(answer):
    if not isinstance(answer, dict):
        return None, None
    if answer.get("type") == "noul" or "noul" in answer:
        p = answer.get("noul")
        if not isinstance(p, (int, float)):
            return None, None
        return ("true" if p >= YES_THRESHOLD else "false"), float(p)
    probs = answer.get("probabilities")
    if isinstance(probs, dict) and probs:
        best = max(probs.items(), key=lambda kv: kv[1])
        return str(best[0]), float(best[1])
    if "choice" in answer:
        return str(answer["choice"]), None
    return None, None


def is_positive_label(kind, label):
    if kind in ("decision", "action", "agenda_done", "wrap_up", "alert"):
        return label == "true"
    if kind in ("loop", "closes", "agenda"):
        return label != "none"
    return None


def summarize_scores(records):
    by_kind = {}
    by_lang = {}
    alerts_by_thresh = {name: {"tp": 0, "fp": 0, "fn": 0} for name, _ in ALERT_THRESHOLDS}

    def add_bucket(bucket, ok, kind, want, got):
        b = bucket.setdefault("all", {"right": 0, "total": 0})
        b["total"] += 1
        b["right"] += int(ok)
        k = bucket.setdefault(kind, {"right": 0, "total": 0, "tp": 0, "fp": 0, "fn": 0})
        k["total"] += 1
        k["right"] += int(ok)
        w_pos = is_positive_label(kind, want)
        g_pos = is_positive_label(kind, got)
        if w_pos is not None and g_pos is not None:
            if w_pos and g_pos:
                k["tp"] += 1
            elif (not w_pos) and g_pos:
                k["fp"] += 1
            elif w_pos and (not g_pos):
                k["fn"] += 1

    for rec in records:
        lang = rec["language"]
        lang_bucket = by_lang.setdefault(lang, {})
        for qid, ev in rec["eval"].items():
            kind = ev["kind"]
            want = ev["want"]
            got = ev["got"]
            ok = got == want
            add_bucket(by_kind, ok, kind, want, got)
            add_bucket(lang_bucket, ok, kind, want, got)
            if kind == "alert" and ev.get("p") is not None:
                p = ev["p"]
                w_pos = want == "true"
                for name, thr in ALERT_THRESHOLDS:
                    g_pos = p >= thr
                    t = alerts_by_thresh[name]
                    if w_pos and g_pos:
                        t["tp"] += 1
                    elif (not w_pos) and g_pos:
                        t["fp"] += 1
                    elif w_pos and (not g_pos):
                        t["fn"] += 1

    return by_kind, by_lang, alerts_by_thresh


def format_f1(stats):
    tp, fp, fn = stats.get("tp", 0), stats.get("fp", 0), stats.get("fn", 0)
    if tp + fp + fn == 0:
        return "-"
    prec = tp / (tp + fp) if (tp + fp) else 0.0
    rec = tp / (tp + fn) if (tp + fn) else 0.0
    f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) else 0.0
    return f"F1 {f1:.2f} (P {prec:.2f}, R {rec:.2f}, tp={tp} fp={fp} fn={fn})"


def print_summary(result):
    name = result["name"]
    runs = result["runs"]
    print(f"\n# Decision suite: {name} ({runs} runs)\n")
    if result.get("load_ms") is not None:
        rss = result.get("peak_rss_mb")
        foot = result.get("peak_foot_mb")
        mem_str = f"RSS {rss:.0f} MB" if rss is not None else ""
        if foot is not None:
            mem_str += f", footprint {foot:.0f} MB"
        print(f"- Load: {result['load_ms']:.0f} ms | Peak memory: {mem_str}")

    t = result["timing"]
    print(
        f"- Request time (all cases, per-case medians): median {t['median_ms']:.0f} ms "
        f"(p95 {t['p95_ms']:.0f} ms, range {t['min_ms']:.0f}-{t['max_ms']:.0f} ms)"
    )
    print(
        f"- Run-median spread ({runs} runs): {t['run_median_ms']:.0f} ms "
        f"({t['run_min_ms']:.0f}-{t['run_max_ms']:.0f} ms) | "
        f"Input tokens median {t['tokens_median']:.0f} ({t['tokens_min']}-{t['tokens_max']})\n"
    )

    print("## Accuracy by question type\n")
    print("| Type | Correct | Accuracy | Positives |")
    print("| --- | ---: | ---: | --- |")
    for kind, st in sorted(result["by_kind"].items()):
        if kind == "all":
            continue
        acc = 100.0 * st["right"] / st["total"] if st["total"] else 0.0
        print(f"| {kind} | {st['right']}/{st['total']} | {acc:.1f}% | {format_f1(st)} |")
    all_st = result["by_kind"].get("all", {"right": 0, "total": 0})
    all_acc = 100.0 * all_st["right"] / all_st["total"] if all_st["total"] else 0.0
    print(f"| **total** | **{all_st['right']}/{all_st['total']}** | **{all_acc:.1f}%** | - |\n")

    print("## Accuracy by language\n")
    print("| Language | Correct | Accuracy |")
    print("| --- | ---: | ---: |")
    for lang, buckets in sorted(result["by_lang"].items()):
        st = buckets["all"]
        acc = 100.0 * st["right"] / st["total"] if st["total"] else 0.0
        print(f"| {lang} | {st['right']}/{st['total']} | {acc:.1f}% |")

    alert_levels = result.get("alerts_by_level", {})
    if any(v["tp"] + v["fn"] > 0 for v in alert_levels.values()):
        print("\n## Alerts by threshold\n")
        print("| Level | Caught | False alarms |")
        print("| --- | ---: | ---: |")
        for level, thr in ALERT_THRESHOLDS:
            v = alert_levels[level]
            print(f"| {level} ({thr}) | {v['tp']}/{v['tp'] + v['fn']} | {v['fp']} |")


def main():
    p = argparse.ArgumentParser(description="Run frozen decision suites and score results.")
    p.add_argument("suites", nargs="+", help="Frozen suite JSON files from capture.sh")
    p.add_argument("--url", help="Existing /v1/systemone URL")
    p.add_argument("--server", help="Path to llama-server binary")
    p.add_argument("--model", help="Path to GGUF model (required with --server)")
    p.add_argument("--adapter", help="Path to custom Python adapter module")
    p.add_argument("--adapter-arg", action="append", default=[], help="KEY=VALUE passed to Adapter")
    p.add_argument("--name", default="", help="Label for this run")
    p.add_argument("--port", type=int, default=18940)
    p.add_argument("--ctx", type=int, default=8192)
    p.add_argument("--batch", type=int, default=8192)
    p.add_argument("--ubatch", type=int, default=8192)
    p.add_argument("--parallel", type=int, default=1)
    p.add_argument("--extra-args", default="", help="Extra flags passed to llama-server")
    p.add_argument("--runs", type=int, default=3, help="Timed runs per case (default 3)")
    p.add_argument("--limit", type=int, default=0, help="Optional cap on cases per meeting")
    p.add_argument("--no-env-check", action="store_true", help="Skip AC power and process checks")
    p.add_argument("--log", default="", help="Log file for spawned llama-server")
    p.add_argument("--out", default="", help="Write full JSON results to FILE")
    args = p.parse_args()

    modes = sum(bool(x) for x in (args.url, args.server, args.adapter))
    if modes != 1:
        p.error("Provide exactly one of --url, --server, or --adapter")
    if args.server and not args.model:
        p.error("--server requires --model")

    suites = [json.load(open(path)) for path in args.suites]
    name = args.name or (
        os.path.splitext(os.path.basename(args.model))[0]
        if args.model
        else (os.path.splitext(os.path.basename(args.adapter))[0] if args.adapter else "endpoint")
    )

    if not args.no_env_check:
        check_timed_environment()

    caffeinate = None
    proc = None
    log_handle = subprocess.DEVNULL
    adapter = None
    load_ms = None
    peak_rss = None
    peak_foot = None

    try:
        if platform.system() == "Darwin" and not args.no_env_check:
            caffeinate = subprocess.Popen(["caffeinate", "-s", "-w", str(os.getpid())])

        if args.server:
            proc, log_handle, load_ms = start_llama_server(args)
            client = HttpClient(f"http://127.0.0.1:{args.port}/v1/systemone", name)
            peak_rss, peak_foot = sample_memory_mb(proc.pid)
        elif args.url:
            client = HttpClient(args.url, name)
        else:
            t0 = time.perf_counter()
            adapter = load_adapter(args.adapter, args.adapter_arg)
            load_ms = getattr(adapter, "load_ms", (time.perf_counter() - t0) * 1000.0)
            client = adapter

        # Warmup on the first case.
        first_case = suites[0]["cases"][0]
        client.decide(first_case["state"], first_case["questions"])

        per_run_case_ms = [[] for _ in range(args.runs)]
        records = []
        errors = 0

        for suite in suites:
            meeting = suite["meeting"]
            cases = suite["cases"][: args.limit] if args.limit > 0 else suite["cases"]
            for case in cases:
                times = []
                first_reply = None
                input_tokens = 0
                for r in range(args.runs):
                    dt_ms, reply = client.decide(case["state"], case["questions"])
                    times.append(round(dt_ms, 2))
                    per_run_case_ms[r].append(dt_ms)
                    if r == 0:
                        first_reply = reply
                        input_tokens = int(reply.get("usage", {}).get("input_tokens", 0))
                if proc is not None:
                    rss, foot = sample_memory_mb(proc.pid)
                    peak_rss = max(peak_rss or 0.0, rss)
                    if foot is not None:
                        peak_foot = max(peak_foot or 0.0, foot)

                answers = (first_reply or {}).get("answers", {})
                ev_map = {}
                for qid, exp in case.get("expected", {}).items():
                    got, prob = pick_answer(answers.get(qid))
                    if got is None:
                        errors += 1
                    ev_map[qid] = {
                        "kind": exp["kind"],
                        "want": exp["want"],
                        "got": got,
                        "p": prob,
                    }

                records.append(
                    {
                        "meeting": meeting["id"],
                        "language": meeting["language"],
                        "index": case["index"],
                        "passage": case["passage"],
                        "turns": case["turns"],
                        "settled_s": case["settled_s"],
                        "questions": len(case["questions"]),
                        "input_tokens": input_tokens,
                        "runs_ms": times,
                        "median_ms": round(statistics.median(times), 2),
                        "min_ms": min(times),
                        "max_ms": max(times),
                        "eval": ev_map,
                    }
                )

        if adapter is not None:
            peak_rss = getattr(adapter, "peak_rss_mb", peak_rss)
            peak_foot = getattr(adapter, "peak_foot_mb", peak_foot)

        by_kind, by_lang, alerts_by_level = summarize_scores(records)
        medians = sorted(r["median_ms"] for r in records)
        run_medians = [statistics.median(xs) for xs in per_run_case_ms if xs]
        tokens = [r["input_tokens"] for r in records]
        p95_idx = min(len(medians) - 1, int(0.95 * len(medians))) if medians else 0

        result = {
            "schema_version": 1,
            "name": name,
            "runs": args.runs,
            "errors": errors,
            "load_ms": round(load_ms, 1) if load_ms is not None else None,
            "peak_rss_mb": round(peak_rss, 1) if peak_rss is not None else None,
            "peak_foot_mb": round(peak_foot, 1) if peak_foot is not None else None,
            "timing": {
                "median_ms": round(statistics.median(medians), 1) if medians else 0.0,
                "p95_ms": round(medians[p95_idx], 1) if medians else 0.0,
                "min_ms": round(min(medians), 1) if medians else 0.0,
                "max_ms": round(max(medians), 1) if medians else 0.0,
                "run_median_ms": round(statistics.median(run_medians), 1) if run_medians else 0.0,
                "run_min_ms": round(min(run_medians), 1) if run_medians else 0.0,
                "run_max_ms": round(max(run_medians), 1) if run_medians else 0.0,
                "tokens_median": round(statistics.median(tokens), 1) if tokens else 0.0,
                "tokens_min": min(tokens) if tokens else 0,
                "tokens_max": max(tokens) if tokens else 0,
            },
            "by_kind": by_kind,
            "by_lang": by_lang,
            "alerts_by_level": alerts_by_level,
            "records": records,
        }

        print_summary(result)
        if args.out:
            os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
            with open(args.out, "w") as f:
                json.dump(result, f, indent=2)
    finally:
        if adapter is not None and hasattr(adapter, "close"):
            adapter.close()
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        if log_handle != subprocess.DEVNULL:
            log_handle.close()
        if caffeinate is not None:
            caffeinate.terminate()
            try:
                caffeinate.wait(timeout=5)
            except subprocess.TimeoutExpired:
                caffeinate.kill()


if __name__ == "__main__":
    main()
