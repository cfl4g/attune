# Decision model bench

Evaluates decision ("System One") models and request designs without replaying meetings in real time.

| File | Purpose |
| --- | --- |
| `capture.sh` | Builds `capture-decisions` and freezes keyed meetings into per-passage suites. |
| `run.py` | Runs frozen suites against any `/v1/systemone` server or adapter (no session, no pacing). |
| `queue_sim.py` | Simulates settle-to-map-change delay under `each`, `batch` and `newest` request designs. |
| `selftest.py` | End-to-end check against a local fake `/v1/systemone` server (no model needed). |
| `suite/en-sales-call.json` | Frozen suite for the synthetic sales call (`crates/attune-agents/tests/fixtures/sales-call.json`). |

## Capture

Recapture the synthetic sales call (one command):

```sh
bench/decisions/capture.sh
```

Capture external keyed meetings (AMI IS1009a, Danish Folketinget L 39) into `target/decision-suite/` so corpus text stays out of git:

```sh
bench/decisions/capture.sh --out-dir target/decision-suite \
    crates/attune-agents/tests/fixtures/sales-call.json \
    /path/to/ami-is1009a.json \
    /path/to/da-ft-l39.json
```

Pass `--state=map` to capture the small-state layout (current map plus only the new passage) instead of the 12-passage history window.

Recapture whenever the session, passage settling rules, or Live Map state shape changes.

## Run the question suite

```sh
python3 -I bench/decisions/run.py \
    --server /path/to/llama-server \
    --model /path/to/model.gguf \
    --out target/decision-runs/model.json \
    bench/decisions/suite/en-sales-call.json
```

Against an already running server (`--url`) or a non-`llama-server` runtime (`--adapter path/to/adapter.py`, where `Adapter(cfg).decide(state, questions)` returns `(elapsed_ms, reply)`):

```sh
python3 -I bench/decisions/run.py \
    --url http://127.0.0.1:18940/v1/systemone --name my-model \
    --out target/decision-runs/my-model.json \
    target/decision-suite/*.json
```

Timed runs require mains power (`pmset -g batt`), keep the Mac awake with `caffeinate -s`, and refuse to start if another `llama-server` or `omlx` process is active. Pass `--no-env-check` only for untimed correctness checks.

## Simulate queueing

```sh
python3 -I bench/decisions/queue_sim.py \
    --run target/decision-runs/model.json \
    target/decision-suite/*.json
```

Or sweep a hypothetical latency budget (`--request-ms 800`) against the target of 95% of passages updating within 3 s of settling.

## Self-test

```sh
python3 -I bench/decisions/selftest.py
```
