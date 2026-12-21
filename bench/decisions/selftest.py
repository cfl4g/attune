#!/usr/bin/env python3
"""End-to-end self-test for the decision question suite and queue simulator.

Runs with zero models: captures the synthetic sales call, drives run.py against
a local fake /v1/systemone server that returns the suite's expected answers, and
verifies queue_sim.py against analytical expectations.
"""
import http.server
import json
import os
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
BENCH = os.path.join(ROOT, "bench", "decisions")
SALES = os.path.join(ROOT, "crates", "attune-agents", "tests", "fixtures", "sales-call.json")


def make_oracle_handler(cases_by_state, delay_s=0.002):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            pass

        def do_POST(self):
            if self.path != "/v1/systemone":
                self.send_response(404)
                self.end_headers()
                return
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length))
            time.sleep(delay_s)
            case = cases_by_state[body["state"]]
            expected = case["expected"]
            answers = {}
            for qid, spec in body["questions"].items():
                want = expected.get(qid, {}).get("want")
                if spec["type"] == "noul":
                    p = 0.95 if want == "true" else 0.05
                    answers[qid] = {"type": "noul", "noul": p}
                else:
                    opts = list(spec["criteria"].keys())
                    pick = want if want in opts else opts[0]
                    probs = {k: (0.9 if k == pick else 0.1 / max(1, len(opts) - 1)) for k in opts}
                    answers[qid] = {"type": "choice", "choice": pick, "probabilities": probs, "confidence": 0.9}
            payload = json.dumps(
                {"answers": answers, "usage": {"input_tokens": len(body["state"].split()) + 50, "output_tokens": 0}}
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    return Handler


def main():
    with tempfile.TemporaryDirectory() as tmp:
        # 1. Capture via capture.sh
        subprocess.check_call(
            ["bash", os.path.join(BENCH, "capture.sh"), "--out-dir", tmp, SALES],
            cwd=ROOT,
        )
        suite_path = os.path.join(tmp, "en-sales-call.json")
        suite = json.load(open(suite_path))
        assert suite["meeting"]["id"] == "en-sales-call"
        assert suite["meeting"]["language"] == "en"
        assert len(suite["passages"]) >= 25, f"expected >=25 passages, got {len(suite['passages'])}"
        assert len(suite["cases"]) == len(suite["passages"])
        # Verify expected positives exist for key question types.
        kinds = {}
        for c in suite["cases"]:
            for ev in c["expected"].values():
                kinds.setdefault(ev["kind"], []).append(ev["want"])
        assert "true" in kinds["decision"], "missing positive decision in suite"
        assert "true" in kinds["action"], "missing positive action in suite"
        assert "true" in kinds["alert"], "missing positive alert in suite"
        assert "true" in kinds["wrap_up"], "missing positive wrap_up in suite"
        assert "S1" in kinds["owner"] and "S2" in kinds["owner"], f"unexpected owners: {kinds['owner']}"

        # 2. Run run.py against a local fake oracle /v1/systemone server.
        cases_by_state = {c["state"]: c for c in suite["cases"]}
        server = http.server.HTTPServer(("127.0.0.1", 0), make_oracle_handler(cases_by_state))
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            run_out = os.path.join(tmp, "run.json")
            subprocess.check_call(
                [
                    sys.executable,
                    "-I",
                    os.path.join(BENCH, "run.py"),
                    "--url",
                    f"http://127.0.0.1:{port}/v1/systemone",
                    "--name",
                    "fake-oracle",
                    "--runs",
                    "3",
                    "--no-env-check",
                    "--out",
                    run_out,
                    suite_path,
                ],
                cwd=ROOT,
            )
            run_res = json.load(open(run_out))
            assert run_res["errors"] == 0
            all_st = run_res["by_kind"]["all"]
            assert all_st["right"] == all_st["total"] and all_st["total"] > 0
            assert run_res["by_lang"]["en"]["all"]["right"] == all_st["total"]
            assert run_res["alerts_by_level"]["normal"]["tp"] == 4
            assert run_res["alerts_by_level"]["normal"]["fp"] == 0
        finally:
            server.shutdown()
            server.server_close()

        # 3. Verify queue_sim.py on fast (500 ms -> pass) and slow (15000 ms -> backlog) regimes.
        sim_fast = os.path.join(tmp, "sim_fast.json")
        subprocess.check_call(
            [
                sys.executable,
                "-I",
                os.path.join(BENCH, "queue_sim.py"),
                "--request-ms",
                "500",
                "--out",
                sim_fast,
                suite_path,
            ],
            cwd=ROOT,
        )
        fast = json.load(open(sim_fast))["meetings"]["en-sales-call"]
        assert fast["each"]["pass"] is True
        assert fast["each"]["within_target_pct"] == 100.0

        sim_slow = os.path.join(tmp, "sim_slow.json")
        subprocess.check_call(
            [
                sys.executable,
                "-I",
                os.path.join(BENCH, "queue_sim.py"),
                "--request-ms",
                "15000",
                "--out",
                sim_slow,
                suite_path,
            ],
            cwd=ROOT,
        )
        slow = json.load(open(sim_slow))["meetings"]["en-sales-call"]
        assert slow["each"]["pass"] is False
        assert slow["each"]["max_ms"] > slow["batch"]["max_ms"]
        assert slow["newest"]["skipped"] > 0

    print("bench/decisions selftest OK")


if __name__ == "__main__":
    main()
