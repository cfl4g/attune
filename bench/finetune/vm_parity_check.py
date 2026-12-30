#!/usr/bin/env python3
"""10-row HF (merged BF16) vs GGUF Q4_K_M parity check via llama-server /v1/systemone.

Matches the exact /v1/systemone inference path used by Attune (including
DEFAULT_TEMPERATURES per qtype), so it works on unpatched upstream
llama-server where h2o-lightning-4b exposes /v1/systemone rather than /completion.
"""
from __future__ import annotations

import argparse
import json
import math
import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "bench/decisions/finetune"))
from prompt import DEFAULT_TEMPERATURES, LABEL_TEXTS  # noqa: E402

TARGET_KINDS = [
    "asked_you",
    "asked_you",
    "dateless_commitment",
    "closes",
    "decision",
    "action",
    "loop",
    "alert_window",
    "agenda_done",
    "live_speaker_names",
]


def post_json(url: str, payload: dict) -> dict:
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        return json.loads(resp.read().decode("utf-8"))


def reconstruct_question(rec: dict) -> dict:
    prompt = rec["prompt"]
    q_m = re.search(r"\nquestion:\s*(.+?)\noptions:\n", prompt, re.S)
    if q_m is None:
        raise ValueError(f"Prompt missing question/options delimiter for {rec.get('question_kind')}")
    instructions = q_m.group(1).strip()
    if not instructions:
        raise ValueError(f"Prompt has empty question text for {rec.get('question_kind')}")
    if rec["qtype"] == "noul":
        return {"type": "noul", "instructions": instructions}
    opts_block = prompt.split("\noptions:\n", 1)[1].split("<|im_end|>", 1)[0]
    criteria = {}
    for line in opts_block.splitlines():
        m = re.match(r"^[A-Z]\)\s+(\S+):\s+(.+)$", line.strip())
        if m:
            criteria[m.group(1)] = m.group(2).strip()
    expected_keys = rec.get("option_keys")
    if expected_keys is not None and list(criteria.keys()) != list(expected_keys):
        raise ValueError(
            f"Parsed criteria keys {list(criteria.keys())} != option_keys {list(expected_keys)}"
        )
    return {"type": "choice", "instructions": instructions, "criteria": criteria}


def parse_systemone_answer(a: dict, keys: list[str], qtype: str) -> tuple[int, str, list[float]]:
    if not isinstance(a, dict):
        raise ValueError(f"Expected dict answer from /v1/systemone, got {type(a).__name__}")
    if qtype == "noul":
        if "noul" in a:
            p_true = float(a["noul"])
            probs = [p_true, 1.0 - p_true]
            pred_idx = 0 if p_true >= 0.5 else 1
            return pred_idx, keys[pred_idx], probs
        prob_dict = a.get("probabilities")
        if not isinstance(prob_dict, dict) or any(k not in prob_dict for k in keys):
            raise ValueError(f"Malformed noul answer from /v1/systemone: missing 'noul' and full 'probabilities' ({a!r})")
    else:
        prob_dict = a.get("probabilities")
        if not isinstance(prob_dict, dict) or any(k not in prob_dict for k in keys):
            raise ValueError(f"Malformed choice answer from /v1/systemone: missing keys {keys} in {a!r}")
    probs = [float(prob_dict[k]) for k in keys]
    pred_key = a.get("choice", a.get("answer"))
    if isinstance(pred_key, bool):
        pred_key = "true" if pred_key else "false"
    pred_idx = keys.index(pred_key) if pred_key in keys else max(range(len(probs)), key=lambda j: probs[j])
    return pred_idx, keys[pred_idx], probs


def pick_indices(rows: list[dict]) -> list[int]:
    picked: list[int] = []
    used: set[int] = set()
    for kind in TARGET_KINDS:
        cands = [i for i, r in enumerate(rows) if r.get("question_kind") == kind and i not in used]
        pos_cands = [i for i in cands if rows[i]["target_key"] not in ("none", "false", "nobody", "neutral")]
        # For the second asked_you slot, prefer a negative if first was positive
        if kind == "asked_you" and any(rows[p].get("question_kind") == "asked_you" for p in picked):
            neg_cands = [i for i in cands if rows[i]["target_key"] in ("none", "false")]
            choice = neg_cands[0] if neg_cands else (cands[0] if cands else None)
        else:
            choice = pos_cands[0] if pos_cands else (cands[0] if cands else None)
        if choice is not None:
            picked.append(choice)
            used.add(choice)
    return picked


DEFAULT_MIN_AGREEMENT = 0.90
DEFAULT_MAX_MEAN_PROB_DIFF = 0.05


def evaluate_parity(
    out_rows: list[dict],
    min_agreement: float = DEFAULT_MIN_AGREEMENT,
    max_mean_prob_diff: float = DEFAULT_MAX_MEAN_PROB_DIFF,
) -> dict:
    """Evaluate HF-vs-GGUF parity rows against acceptance thresholds.

    Fails when there are zero comparisons, any row is missing valid probability
    vectors, agreement falls below `min_agreement`, or the mean absolute
    probability difference exceeds `max_mean_prob_diff`.
    """
    n = len(out_rows)
    fail_reasons: list[str] = []
    if n == 0:
        fail_reasons.append("zero comparisons (expected at least 1)")
        return {
            "n": 0,
            "agree": 0,
            "agreement": 0.0,
            "mean_abs_prob_diff": None,
            "max_prob_diff": None,
            "min_agreement": min_agreement,
            "max_mean_prob_diff": max_mean_prob_diff,
            "passed": False,
            "fail_reasons": fail_reasons,
        }

    abs_diffs: list[float] = []
    agree = 0
    for idx, row in enumerate(out_rows):
        match_val = row.get("match")
        if not isinstance(match_val, bool):
            fail_reasons.append(f"row {idx} missing boolean 'match' field")
        elif match_val:
            agree += 1
        hp = row.get("hf_probs")
        gp = row.get("gguf_probs")
        if not isinstance(hp, list) or not isinstance(gp, list) or not hp or len(hp) != len(gp):
            fail_reasons.append(f"row {idx} missing valid hf_probs/gguf_probs comparison")
            continue
        row_valid = True
        row_diffs: list[float] = []
        for a, b in zip(hp, gp):
            try:
                fa, fb = float(a), float(b)
            except (TypeError, ValueError):
                row_valid = False
                break
            if not (math.isfinite(fa) and math.isfinite(fb)):
                row_valid = False
                break
            row_diffs.append(abs(fa - fb))
        if not row_valid:
            fail_reasons.append(f"row {idx} contains non-finite or non-numeric probabilities")
            continue
        abs_diffs.extend(row_diffs)

    agreement = agree / n
    if not abs_diffs:
        fail_reasons.append("no valid probability comparisons")
        mean_abs_prob_diff: float | None = None
        max_prob_diff: float | None = None
    else:
        mean_abs_prob_diff = sum(abs_diffs) / len(abs_diffs)
        max_prob_diff = max(abs_diffs)

    if agreement < min_agreement:
        fail_reasons.append(
            f"agreement {agree}/{n} ({agreement:.4f}) < min_agreement ({min_agreement:.4f})"
        )
    if mean_abs_prob_diff is not None and mean_abs_prob_diff > max_mean_prob_diff:
        fail_reasons.append(
            f"mean_abs_prob_diff {mean_abs_prob_diff:.4f} > max_mean_prob_diff ({max_mean_prob_diff:.4f})"
        )

    return {
        "n": n,
        "agree": agree,
        "agreement": round(agreement, 4),
        "mean_abs_prob_diff": round(mean_abs_prob_diff, 4) if mean_abs_prob_diff is not None else None,
        "max_prob_diff": round(max_prob_diff, 4) if max_prob_diff is not None else None,
        "min_agreement": min_agreement,
        "max_mean_prob_diff": max_mean_prob_diff,
        "passed": len(fail_reasons) == 0,
        "fail_reasons": fail_reasons,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--val-jsonl", type=Path, required=True)
    ap.add_argument("--merged-hf", type=Path, required=False, default=None)
    ap.add_argument("--gguf", type=Path, required=True)
    ap.add_argument("--llama-server", type=Path, required=True)
    ap.add_argument("--out-json", type=Path, required=True)
    ap.add_argument("--port", type=int, default=18089)
    ap.add_argument(
        "--min-agreement",
        type=float,
        default=DEFAULT_MIN_AGREEMENT,
        help=f"Minimum fraction of matching top-1 answers required to pass (default: {DEFAULT_MIN_AGREEMENT})",
    )
    ap.add_argument(
        "--max-mean-prob-diff",
        type=float,
        default=DEFAULT_MAX_MEAN_PROB_DIFF,
        help=f"Maximum allowed mean absolute probability difference (default: {DEFAULT_MAX_MEAN_PROB_DIFF})",
    )
    ap.add_argument("--gguf-only", action="store_true", help="Smoke-test /v1/systemone GGUF path without loading HF weights")
    args = ap.parse_args()

    if not math.isfinite(args.min_agreement) or not (0.0 < args.min_agreement <= 1.0):
        raise ValueError(f"--min-agreement must be a finite value in (0, 1], got {args.min_agreement}")
    if not math.isfinite(args.max_mean_prob_diff) or args.max_mean_prob_diff < 0.0:
        raise ValueError(f"--max-mean-prob-diff must be a finite value >= 0, got {args.max_mean_prob_diff}")

    rows = [json.loads(line) for line in args.val_jsonl.read_text(encoding="utf-8").splitlines() if line.strip()]
    sample_indices = pick_indices(rows)
    if len(sample_indices) == 0:
        args.out_json.parent.mkdir(parents=True, exist_ok=True)
        summary = evaluate_parity([], args.min_agreement, args.max_mean_prob_diff)
        report = {"device": None, "endpoint": "/v1/systemone", **summary, "rows": []}
        args.out_json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"VM_PARITY_FAIL: {'; '.join(summary['fail_reasons'])}", flush=True)
        return 1
    if len(sample_indices) != 10:
        raise ValueError(f"Expected 10 parity rows, got {len(sample_indices)}")

    # 1. Score GGUF via llama-server /v1/systemone
    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        str(args.llama_server),
        "--model", str(args.gguf),
        "--host", "127.0.0.1",
        "--port", str(args.port),
        "-ngl", "99",
        "-c", "8192", "-b", "2048", "-ub", "2048", "-np", "1",
        "--kv-unified", "-fa", "on", "-ctk", "q8_0", "-ctv", "q8_0",
        "--jinja", "--reasoning-budget", "0",
    ]
    srv_log = args.out_json.with_suffix(".llama_server.log")
    gguf_res: dict[int, dict] = {}
    with srv_log.open("w", encoding="utf-8") as log_f:
        proc = subprocess.Popen(cmd, stdout=log_f, stderr=subprocess.STDOUT)
        try:
            for _ in range(180):
                try:
                    if urllib.request.urlopen(f"http://127.0.0.1:{args.port}/health", timeout=2).status == 200:
                        break
                except Exception:
                    time.sleep(0.5)
            else:
                raise RuntimeError(f"llama-server did not become healthy; see {srv_log}")

            for idx in sample_indices:
                rec = rows[idx]
                q = reconstruct_question(rec)
                resp = post_json(
                    f"http://127.0.0.1:{args.port}/v1/systemone",
                    {"state": rec["state"], "questions": {"q0": q}},
                )
                a = resp.get("answers", resp)["q0"]
                pred_idx, pred_key, probs = parse_systemone_answer(a, rec["option_keys"], rec["qtype"])
                gguf_res[idx] = {"pred": pred_idx, "pred_key": pred_key, "probs": probs}
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()

    if args.gguf_only:
        print(f"GGUF_SYSTEMONE_SMOKE_OK: {len(gguf_res)}/10 rows scored cleanly via /v1/systemone", flush=True)
        for idx in sample_indices:
            rec = rows[idx]
            g = gguf_res[idx]
            print(f"  [{rec['question_kind']:20s} {rec['language']}] target={rec['target_key']:8s} GGUF={g['pred_key']:8s} probs={[round(p, 4) for p in g['probs']]}")
        return 0

    if args.merged_hf is None:
        raise ValueError("--merged-hf is required unless --gguf-only is set")

    # 2. Score merged HF BF16 on CUDA (or MPS/CPU)
    import torch
    import torch.nn.functional as F
    from transformers import AutoModelForCausalLM, AutoTokenizer

    device = "cuda" if torch.cuda.is_available() else ("mps" if torch.backends.mps.is_available() else "cpu")
    tok = AutoTokenizer.from_pretrained(str(args.merged_hf), trust_remote_code=True)
    label_ids = [tok.encode(t, add_special_tokens=False)[-1] for t in LABEL_TEXTS]
    model = AutoModelForCausalLM.from_pretrained(
        str(args.merged_hf),
        torch_dtype=torch.bfloat16,
        device_map=device if device == "cuda" else None,
        trust_remote_code=True,
    )
    if device != "cuda":
        model = model.to(device)
    model.eval()

    out_rows = []
    for idx in sample_indices:
        rec = rows[idx]
        g = gguf_res[idx]
        ids = tok(rec["prompt"], add_special_tokens=False)["input_ids"]
        input_ids = torch.tensor([ids], dtype=torch.long, device=device)
        with torch.no_grad():
            final_logits = model(input_ids=input_ids).logits[0, -1, :].float()
        n_opts = len(rec["option_keys"])
        cand = torch.tensor(label_ids[:n_opts], device=device, dtype=torch.long)
        temp = float(DEFAULT_TEMPERATURES.get(rec["qtype"], 0.75))
        probs = F.softmax(final_logits[cand] / temp, dim=-1).cpu().tolist()
        pred_idx = max(range(n_opts), key=lambda j: probs[j])
        pred_key = rec["option_keys"][pred_idx]
        matched = pred_key == g["pred_key"]
        dp = max(abs(a - b) for a, b in zip(probs, g["probs"]))
        out_rows.append(
            {
                "idx": idx,
                "kind": rec["question_kind"],
                "language": rec["language"],
                "meeting_id": rec["meeting_id"],
                "item_id": rec.get("item_id"),
                "target_key": rec["target_key"],
                "hf_pred_key": pred_key,
                "gguf_pred_key": g["pred_key"],
                "match": matched,
                "max_prob_diff": round(dp, 4),
                "hf_probs": [round(p, 4) for p in probs],
                "gguf_probs": [round(p, 4) for p in g["probs"]],
            }
        )
        print(
            f"  [{rec['question_kind']:20s} {rec['language']}] target={rec['target_key']:8s} "
            f"HF={pred_key:8s} GGUF={g['pred_key']:8s} match={matched} max_dp={dp:.4f}",
            flush=True,
        )

    del model
    if torch.cuda.is_available():
        torch.cuda.empty_cache()

    summary = evaluate_parity(
        out_rows,
        min_agreement=args.min_agreement,
        max_mean_prob_diff=args.max_mean_prob_diff,
    )
    report = {
        "device": f"{device}_vm" if device == "cuda" else device,
        "endpoint": "/v1/systemone",
        **summary,
        "rows": out_rows,
    }
    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    if summary["passed"]:
        print(
            f"VM_PARITY_OK: {summary['agree']}/{summary['n']} agree ({summary['agreement']:.1%}), "
            f"mean_abs_prob_diff={summary['mean_abs_prob_diff']:.4f}, "
            f"max_prob_diff={summary['max_prob_diff']:.4f}",
            flush=True,
        )
        return 0
    print(f"VM_PARITY_FAIL: {'; '.join(summary['fail_reasons'])}", flush=True)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
