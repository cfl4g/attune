#!/usr/bin/env python3
"""Record exact live_coach p_true for v3.1b and v2 across all coach dev & eval fixtures,
sweep cutoffs 0.30..0.90 (step 0.05) + 0.72, and run split-half cutoff validation."""
from __future__ import annotations

import argparse
import json
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path
from typing import Any


CUTOFFS = [0.30, 0.35, 0.40, 0.45, 0.50, 0.55, 0.60, 0.65, 0.70, 0.72, 0.75, 0.80, 0.85, 0.90]


def post_json(url: str, payload: dict[str, Any]) -> dict[str, Any]:
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        return json.loads(resp.read().decode("utf-8"))


def load_meetings(path: Path) -> list[dict[str, Any]]:
    raw = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(raw, list):
        return raw
    return [raw]


def export_coach_cases(export_bin: Path, fixture_path: Path, dataset_tag: str) -> list[dict[str, Any]]:
    meetings = load_meetings(fixture_path)
    # Build lookup of expected labels per (meeting_id, passage_alias)
    truth: dict[tuple[str, str], dict[str, Any]] = {}
    meta_by_mid: dict[str, dict[str, Any]] = {}
    for m in meetings:
        mid = m["id"]
        has_name = bool((m.get("user_name") or "").strip())
        meta_by_mid[mid] = {
            "language": m.get("language", "en"),
            "user_name": (m.get("user_name") or "").strip() or None,
            "has_name": has_name,
        }
        items = m.get("passages") or m.get("turns") or []
        for idx, p in enumerate(items, 1):
            alias = p.get("alias") or f"p{idx}"
            # Check explicit coach fields (support both flat asked_you/dateless_commitment and nested coach dict)
            coach_obj = p.get("coach") if isinstance(p.get("coach"), dict) else {}
            ay = p.get("asked_you", coach_obj.get("asked_you"))
            dl = p.get("dateless_commitment", coach_obj.get("dateless_commitment"))
            truth[(mid, alias)] = {
                "asked_you": ay,
                "dateless_commitment": dl,
                "speaker": p.get("speaker", ""),
                "text": p.get("text", ""),
            }

    proc = subprocess.run(
        [str(export_bin), str(fixture_path), "--tasks=live_coach"],
        capture_output=True,
        text=True,
        check=True,
    )
    cases: list[dict[str, Any]] = []
    for line in proc.stdout.splitlines():
        if not line.strip():
            continue
        rec = json.loads(line)
        mid = rec["meeting_id"]
        palias = rec["meta"]["passage"]
        tr = truth.get((mid, palias))
        if tr is None:
            continue
        mm = meta_by_mid[mid]
        for qkey in ("asked_you", "dateless_commitment"):
            if qkey not in rec["questions"]:
                continue
            exp = tr[qkey]
            # Respect null / None unscored markers (e.g. dev_en_da_v31_v2 p14)
            if exp is None:
                continue
            cases.append(
                {
                    "dataset": dataset_tag,
                    "meeting_id": mid,
                    "language": mm["language"],
                    "has_name": mm["has_name"],
                    "user_name": mm["user_name"],
                    "passage": palias,
                    "speaker": tr["speaker"],
                    "text": tr["text"],
                    "qkey": qkey,
                    "expected": bool(exp),
                    "state": rec["state"],
                    "question": rec["questions"][qkey],
                }
            )
    return cases


def score_model(server: Path, model: Path, cases: list[dict[str, Any]], port: int, tag: str) -> list[float]:
    cmd = [
        str(server),
        "--model", str(model),
        "--host", "127.0.0.1",
        "--port", str(port),
        "-c", "8192", "-b", "2048", "-ub", "2048", "-np", "2",
        "--kv-unified", "-fa", "on", "-ctk", "q8_0", "-ctv", "q8_0",
        "--jinja", "--reasoning-budget", "0",
    ]
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(120):
            try:
                if urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=1).status == 200:
                    break
            except Exception:
                time.sleep(0.25)
        else:
            raise RuntimeError(f"llama-server failed to start for {tag}")

        t0 = time.time()
        probs: list[float] = []
        for i, c in enumerate(cases, 1):
            resp = post_json(
                f"http://127.0.0.1:{port}/v1/systemone",
                {"state": c["state"], "questions": {c["qkey"]: c["question"]}},
            )
            ans = resp.get("answers", resp)[c["qkey"]]
            p_true = float(ans["noul"])
            probs.append(round(p_true, 6))
            if i % 50 == 0 or i == len(cases):
                print(f"[{tag}] {i}/{len(cases)} ({time.time() - t0:.1f}s)", flush=True)
        return probs
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()


def eval_at_cutoff(rows: list[dict[str, Any]], model_key: str, thr: float) -> dict[str, Any]:
    tp = fp = fn = tn = 0
    meetings = set()
    for r in rows:
        meetings.add((r["dataset"], r["meeting_id"]))
        fired = r[model_key] >= thr
        exp = r["expected"]
        if fired and exp:
            tp += 1
        elif fired and not exp:
            fp += 1
        elif not fired and exp:
            fn += 1
        else:
            tn += 1
    prec = tp / (tp + fp) if (tp + fp) else 1.0
    rec = tp / (tp + fn) if (tp + fn) else 0.0
    f1 = 2 * prec * rec / (prec + rec) if (prec + rec) else 0.0
    n_mtg = max(1, len(meetings))
    return {
        "cutoff": thr,
        "tp": tp,
        "fn": fn,
        "fp": fp,
        "tn": tn,
        "n_meetings": n_mtg,
        "fp_per_mtg": round(fp / n_mtg, 3),
        "precision": round(prec, 4),
        "recall": round(rec, 4),
        "f1": round(f1, 4),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--export-bin", type=Path, default=Path("target/export-prompts"))
    ap.add_argument("--server", type=Path, default=Path("/Applications/Attune.app/Contents/Helpers/llama/llama-server"))
    ap.add_argument("--v31b-model", type=Path, required=True)
    ap.add_argument("--v2-model", type=Path, required=True)
    ap.add_argument(
        "--coach-v1-fixture",
        type=Path,
        default=Path("bench/finetune/dev/dev_coach_en_da.json"),
        help="Base v1 coach dev fixture used to synthesize noname and withname A/B slices.",
    )
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()

    # Synthesize paired noname / withname slices from the repo's dev_coach_en_da.json
    # so the sweep runs cleanly in any checkout without external archive paths.
    v1_default_names = {
        "dev-coach-en-01-vet-clinic": "Sam",
        "dev-coach-da-02-arkitekt-tegnestue": "Kasper",
    }
    v1_meetings = json.loads(args.coach_v1_fixture.read_text(encoding="utf-8"))
    with tempfile.TemporaryDirectory(prefix="coach-v1-slices-") as v1_td:
        v1_dir = Path(v1_td)
        v1_noname = v1_dir / "dev_coach_en_da_noname.json"
        v1_withname = v1_dir / "dev_coach_en_da_withname.json"
        v1_noname.write_text(
            json.dumps([{k: v for k, v in m.items() if k != "user_name"} for m in v1_meetings], ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        v1_withname.write_text(
            json.dumps(
                [
                    {**m, "user_name": m["user_name"]}
                    if m.get("user_name")
                    else ({**m, "user_name": v1_default_names[m["id"]]} if m["id"] in v1_default_names else dict(m))
                    for m in v1_meetings
                ],
                ensure_ascii=False,
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )

        fixtures: list[tuple[str, Path]] = [
            ("dev_coach_v2", Path("bench/finetune/dev/dev_coach_en_da_v2.json")),
            ("dev_coach_v1_noname", v1_noname),
            ("dev_coach_v1_withname", v1_withname),
            ("dev_en_da_v31_v2", Path("bench/finetune/dev/dev_en_da_v31_v2.json")),
        ]
        # Add default eval_suite fixtures that carry coach annotations (en-4spk-names-coach, da-team-sync-names, etc.)
        for ep in sorted(Path("bench/finetune/eval").glob("*.json")):
            if "post_speaker_names" in ep.name or "eval_holdout" in ep.name:
                continue
            fixtures.append((f"eval_suite:{ep.stem}", ep))

        all_cases: list[dict[str, Any]] = []
        for tag, fp in fixtures:
            cs = export_coach_cases(args.export_bin, fp, tag)
            if cs:
                print(f"Exported {len(cs):3d} coach cases from {tag} ({fp.name})", flush=True)
                all_cases.extend(cs)

    print(f"Total coach cases to score per model: {len(all_cases)}", flush=True)
    p_v31b = score_model(args.server, args.v31b_model, all_cases, port=18950, tag="v3.1b")
    p_v2 = score_model(args.server, args.v2_model, all_cases, port=18951, tag="v2")

    records = []
    for c, pv31, pv2 in zip(all_cases, p_v31b, p_v2):
        records.append(
            {
                "dataset": c["dataset"],
                "meeting_id": c["meeting_id"],
                "language": c["language"],
                "has_name": c["has_name"],
                "user_name": c["user_name"],
                "passage": c["passage"],
                "speaker": c["speaker"],
                "text": c["text"],
                "qkey": c["qkey"],
                "expected": c["expected"],
                "p_v31b": pv31,
                "p_v2": pv2,
            }
        )

    # Compute sweep tables
    def sweep_slice(rows: list[dict[str, Any]]) -> dict[str, list[dict[str, Any]]]:
        return {
            "v31b": [eval_at_cutoff(rows, "p_v31b", t) for t in CUTOFFS],
            "v2": [eval_at_cutoff(rows, "p_v2", t) for t in CUTOFFS],
        }

    # Build slices
    slices: dict[str, list[dict[str, Any]]] = {}
    for qkey in ("asked_you", "dateless_commitment"):
        qrows = [r for r in records if r["qkey"] == qkey]
        slices[f"{qkey}:all"] = qrows
        slices[f"{qkey}:noname"] = [r for r in qrows if not r["has_name"]]
        slices[f"{qkey}:withname"] = [r for r in qrows if r["has_name"]]
        slices[f"{qkey}:dev_coach_v2:all"] = [r for r in qrows if r["dataset"] == "dev_coach_v2"]
        slices[f"{qkey}:dev_coach_v2:noname"] = [r for r in qrows if r["dataset"] == "dev_coach_v2" and not r["has_name"]]
        slices[f"{qkey}:dev_coach_v2:withname"] = [r for r in qrows if r["dataset"] == "dev_coach_v2" and r["has_name"]]
        slices[f"{qkey}:dev_coach_v1:noname"] = [r for r in qrows if r["dataset"] == "dev_coach_v1_noname"]
        slices[f"{qkey}:dev_coach_v1:withname"] = [r for r in qrows if r["dataset"] == "dev_coach_v1_withname"]
        slices[f"{qkey}:dev_en_da_v31_v2"] = [r for r in qrows if r["dataset"] == "dev_en_da_v31_v2"]
        slices[f"{qkey}:eval_suite"] = [r for r in qrows if r["dataset"].startswith("eval_suite:")]

        # Split-half across ALL unique meetings (Half A vs Half B, balanced EN/DA & named/unnamed):
        # dev_coach_v2: Half A = 01,02,03,04 (2 EN/2 DA, 2 noname/2 withname); Half B = 05,06,07,08
        half_a_v2 = {
            "dev-coach-v2-en-01-bakery-wholesale",
            "dev-coach-v2-da-02-sejlklub-havn",
            "dev-coach-v2-en-03-solar-coop",
            "dev-coach-v2-da-04-teater-program",
        }
        slices[f"{qkey}:split_dev_v2_halfA"] = [r for r in qrows if r["dataset"] == "dev_coach_v2" and r["meeting_id"] in half_a_v2]
        slices[f"{qkey}:split_dev_v2_halfB"] = [r for r in qrows if r["dataset"] == "dev_coach_v2" and r["meeting_id"] not in half_a_v2]

        # Full pooled split-half across all distinct meetings (deduping dev_coach_v1 by keeping noname for 01/02 and withname for 03/04, or splitting all meetings cleanly)
        half_a_all = half_a_v2 | {
            "dev-coach-en-01-vet-clinic",
            "dev-coach-da-02-arkitekt-tegnestue",
            "dev-en-01-warehouse-iot",
            "en-4spk-names-coach",
        }
        slices[f"{qkey}:split_all_halfA"] = [r for r in qrows if r["meeting_id"] in half_a_all]
        slices[f"{qkey}:split_all_halfB"] = [r for r in qrows if r["meeting_id"] not in half_a_all]

    sweeps = {k: sweep_slice(v) for k, v in slices.items() if v}
    out_obj = {
        "cutoffs": CUTOFFS,
        "counts": {k: len(v) for k, v in slices.items() if v},
        "sweeps": sweeps,
        "records": records,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(out_obj, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote full coach cutoff sweep to {args.out}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
