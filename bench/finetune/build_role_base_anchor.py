#!/usr/bin/env python3
"""Build frozen base-model (`h2o-lightning-4b`) soft-label anchor rows for `live_sentiment_role`.

Prevents LoRA shared-weight drift below base accuracy on `role` (where 31B scored below base on dev)
by recording frozen `h2o-lightning-4b-Q4_K_M.gguf` `/v1/systemone` probability distributions over
the Rust-exported `live_sentiment_role` requests from Stage B's 80 non-gate meetings.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
import time
import urllib.request
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
DECISIONS_FT_DIR = HERE.parent / "decisions" / "finetune"
if str(DECISIONS_FT_DIR) not in sys.path:
    sys.path.insert(0, str(DECISIONS_FT_DIR))

from prompt import render_systemone_prompt  # noqa: E402


def post_json(url: str, payload: dict) -> dict:
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        return json.loads(resp.read().decode("utf-8"))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--requests", type=Path, required=True)
    ap.add_argument("--corpus", type=Path, required=True)
    ap.add_argument("--model", type=Path, required=True)
    ap.add_argument("--server", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--task", default="live_sentiment_role", help="Task name to extract (e.g. live_sentiment_role, live_map_outcomes)")
    ap.add_argument("--qkey", default="role", help="Question key inside rec['questions'] (e.g. role, owner)")
    ap.add_argument("--port", type=int, default=18945)
    args = ap.parse_args()

    lang_by_m = {
        m["id"]: m.get("language", "en")
        for m in (json.loads(l) for l in args.corpus.read_text(encoding="utf-8").splitlines() if l.strip())
    }
    role_reqs = [
        r
        for r in (json.loads(l) for l in args.requests.read_text(encoding="utf-8").splitlines() if l.strip())
        if r.get("task") == args.task and args.qkey in (r.get("questions") or {})
    ]
    print(f"Found {len(role_reqs)} {args.task}:{args.qkey} requests across {len(lang_by_m)} meetings.", flush=True)

    cmd = [
        str(args.server),
        "--model", str(args.model),
        "--host", "127.0.0.1",
        "--port", str(args.port),
        "-c", "8192", "-b", "2048", "-ub", "2048", "-np", "2",
        "--kv-unified", "-fa", "on", "-ctk", "q8_0", "-ctv", "q8_0",
        "--jinja", "--reasoning-budget", "0",
    ]
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(120):
            try:
                if urllib.request.urlopen(f"http://127.0.0.1:{args.port}/health", timeout=1).status == 200:
                    break
            except Exception:
                time.sleep(0.25)
        else:
            raise RuntimeError("llama-server did not become healthy")

        t0 = time.time()
        out_rows = []
        dist = Counter()
        lang_dist = Counter()
        for i, rec in enumerate(role_reqs, 1):
            qspec = rec["questions"][args.qkey]
            prompt, option_keys, _labels, qtype = render_systemone_prompt(rec["state"], qspec)
            resp = post_json(
                f"http://127.0.0.1:{args.port}/v1/systemone",
                {"state": rec["state"], "questions": {args.qkey: qspec}},
            )
            ans = resp.get("answers", resp)[args.qkey]
            prob_dict = ans.get("probabilities") or {}
            probs = [float(prob_dict.get(k, 0.0)) for k in option_keys]
            s = sum(probs)
            if s > 0:
                probs = [round(p / s, 6) for p in probs]
            pred_idx = max(range(len(probs)), key=lambda j: probs[j])
            pred_key = option_keys[pred_idx]
            mid = rec["meeting_id"]
            lang = lang_by_m.get(mid, "da" if "-da-" in mid else "en")
            inp_hash = hashlib.sha256(
                json.dumps([rec["prompt_sha256"], rec["state"], qspec], sort_keys=True).encode("utf-8")
            ).hexdigest()[:16]
            out_rows.append(
                {
                    "meeting_id": mid,
                    "item_id": f"{(rec.get('meta') or {}).get('passage', f'p{i}')}:{args.qkey}",
                    "task": args.task,
                    "question_key": args.qkey,
                    "question_kind": args.qkey,
                    "prompt_sha256": rec["prompt_sha256"],
                    "input_sha256": inp_hash,
                    "teacher_model": "h2oai/h2o-lightning-4b@Q4_K_M-base-anchor",
                    "source": f"base_anchor_{args.qkey}",
                    "language": lang,
                    "state": rec["state"],
                    "prompt": prompt,
                    "option_keys": option_keys,
                    "target_index": pred_idx,
                    "target_key": pred_key,
                    "teacher_probs": probs,
                    "qtype": qtype,
                }
            )
            dist[pred_key] += 1
            lang_dist[lang] += 1
            if i % 200 == 0 or i == len(role_reqs):
                print(f"[{args.qkey}-anchor] {i}/{len(role_reqs)} ({time.time() - t0:.1f}s)", flush=True)

        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in out_rows) + "\n", encoding="utf-8")
        print(f"Wrote {len(out_rows)} {args.qkey} base-anchor rows to {args.out}")
        print(f"  langs={dict(lang_dist)} dist={dict(dist)}")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()


if __name__ == "__main__":
    raise SystemExit(main())
