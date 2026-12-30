#!/usr/bin/env python3
"""Re-render v2 Lightning rows (`lightning-v2-synth-raw.jsonl`) through the current Rust exporter.

Per Stage B rules:
- Drops binary `speaker_name`, obsolete full-state `alert` and `stance`, placeholder
  `agenda_done` (`done_when` like `p10` / `none`), and old non-phrase `name` rows.
- Keeps v2 labels on tasks whose wording is unchanged (`action`, `decision`, `wrap_up`,
  `agenda`, valid prose `agenda_done`, `recall`, `stance_window`), re-rendered with the
  current Rust `export-prompts` binary where stateful live-map state applies.
- Re-renders changed tasks (`live_map_loop`, `live_map_closes`, `live_map_topic`,
  `live_alerts`) through the current Rust `export-prompts` binary and tags each row with
  its original `v2_target_key` so 31B can verify/relabel them and emit all disagreements
  to `v2_disagreements_*.jsonl` for review.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import re
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
COMMON_DIR = HERE / "common"
DECISIONS_FT_DIR = HERE.parent / "decisions" / "finetune"
for d in (str(HERE), str(COMMON_DIR), str(DECISIONS_FT_DIR)):
    if d not in sys.path:
        sys.path.insert(0, d)

from prompt import render_systemone_prompt  # noqa: E402
from score_teacher_dev import query_teacher_decision  # noqa: E402

PLACEHOLDER_DONE_WHEN = re.compile(r"^(?:p\d+|none|n/a|null|-|\s*)$", re.I)


def reconstruct_v2_meetings(v2_jsonl: Path) -> tuple[list[dict[str, Any]], dict[tuple[str, str, str, str], str], list[dict[str, Any]]]:
    """Reconstructs the 52 meetings from `lightning-v2-synth-raw.jsonl` plus a label lookup."""
    rows = [json.loads(l) for l in v2_jsonl.read_text(encoding="utf-8").splitlines() if l.strip()]
    by_m: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for r in rows:
        by_m[r["meeting_id"]].append(r)

    meetings: list[dict[str, Any]] = []
    # (meeting_id, passage_alias, kind, qkey) -> v2 target_key
    v2_labels: dict[tuple[str, str, str, str], str] = {}
    passthrough_unchanged: list[dict[str, Any]] = []

    for mid, mrows in sorted(by_m.items()):
        lang = mrows[0].get("language", "en")
        mtype = mrows[0].get("meeting_type", "General")

        # 1. Passages
        passages_map: dict[str, tuple[str, str]] = {}
        for r in mrows:
            if r["question_kind"] in ("topic", "alert_window", "loop"):
                for m in re.finditer(r"^\[(p\d+)\]\s+([^:\n]+):\s*(.+)$", r["state"], re.M):
                    alias, spk, txt = m.group(1), m.group(2).strip(), m.group(3).strip()
                    if alias not in passages_map or len(txt) > len(passages_map[alias][1]):
                        passages_map[alias] = (spk, txt)

        # 2. Agenda (from earliest topic state)
        t_rows = [r for r in mrows if r["question_kind"] == "topic"]
        agenda: list[dict[str, str]] = []
        valid_done_when_ids: set[str] = set()
        if t_rows:
            for m in re.finditer(r"^(A\d+):\s*(.+?)\s*\(done when:\s*(.+?)\)\s*\[", t_rows[0]["state"], re.M):
                aid, topic, dw = m.group(1), m.group(2).strip(), m.group(3).strip()
                agenda.append({"id": aid, "topic": topic, "done_when": dw})
                if not PLACEHOLDER_DONE_WHEN.match(dw):
                    valid_done_when_ids.add(aid)

        # 3. Alert rules (preserve alert_0, alert_1, ... order)
        rules_by_idx: dict[int, str] = {}
        for r in mrows:
            if r["question_kind"] == "alert_window":
                qk = r["question_key"]
                if qk.startswith("alert_"):
                    idx = int(qk.split("_", 1)[1])
                    if idx not in rules_by_idx:
                        m = re.search(r"meet this condition:\s*(.+?)\?\s*$", r["question"]["instructions"])
                        if m:
                            rules_by_idx[idx] = m.group(1).strip()
        alert_rules = [rules_by_idx[i] for i in sorted(rules_by_idx)]

        # 4. Per-passage structural labels from v2 rows (to drive stateful Rust export-prompts)
        by_p: dict[str, dict[str, Any]] = defaultdict(dict)
        # Track open loops as they are opened to map L1/L2/... closes back to passage aliases
        open_loop_aliases: dict[str, str] = {}
        next_l = 1
        for r in mrows:
            k = r["question_kind"]
            p = r.get("passage", "")
            qk = r.get("question_key", "")
            tgt = str(r["target_key"])
            v2_labels[(mid, p, k, qk)] = tgt
            if k == "topic":
                by_p[p]["topic_action"] = "new" if tgt == "new" else ("none" if tgt == "none" else "continue")
            elif k == "loop":
                by_p[p]["loop"] = tgt
            elif k == "closes" and tgt != "none":
                by_p[p]["closes_key"] = tgt
            elif k == "agenda":
                by_p[p]["agenda"] = tgt
            elif k == "agenda_done" and tgt == "true" and qk.startswith("done_"):
                aid = qk.removeprefix("done_")
                by_p[p].setdefault("agenda_done", []).append(aid)
            elif k in ("decision", "action", "wrap_up"):
                by_p[p][k] = (tgt == "true")
            elif k in ("recall", "stance_window"):
                # Unchanged prompt wording & schema: preserve directly with normalized metadata.
                rec_copy = dict(r)
                rec_copy["task"] = "live_recall" if k == "recall" else "live_sentiment_stance"
                rec_copy["source"] = "v2_unchanged"
                passthrough_unchanged.append(rec_copy)

        # Resolve closes_key (L1..L5) to the opening passage alias
        passages_out: list[dict[str, Any]] = []
        p_aliases = sorted(passages_map, key=lambda a: int(a[1:]))
        for alias in p_aliases:
            spk, txt = passages_map[alias]
            ann = by_p.get(alias, {})
            closes_alias = None
            ck = ann.get("closes_key")
            if ck and ck in open_loop_aliases:
                closes_alias = open_loop_aliases.pop(ck)
            lp = ann.get("loop", "none")
            if lp in ("question", "disagreement", "parked"):
                open_loop_aliases[f"L{next_l}"] = alias
                next_l += 1
            passages_out.append(
                {
                    "alias": alias,
                    "speaker": spk,
                    "text": txt,
                    "topic_action": ann.get("topic_action", "continue"),
                    "loop": lp,
                    "closes_alias": closes_alias,
                    "agenda": ann.get("agenda", "none"),
                    "agenda_done": ann.get("agenda_done", []),
                    "decision": bool(ann.get("decision", False)),
                    "action": bool(ann.get("action", False)),
                    "wrap_up": bool(ann.get("wrap_up", False)),
                }
            )

        meetings.append(
            {
                "id": mid,
                "language": lang,
                "meeting_type": mtype,
                "agenda": agenda,
                "valid_done_when_ids": sorted(valid_done_when_ids),
                "alert_rules": alert_rules,
                "passages": passages_out,
            }
        )

    return meetings, v2_labels, passthrough_unchanged


def cmd_export(args: argparse.Namespace) -> int:
    meetings, v2_labels, passthrough = reconstruct_v2_meetings(args.v2_raw_jsonl)
    valid_dw_by_m = {m["id"]: set(m["valid_done_when_ids"]) for m in meetings}
    lang_by_m = {m["id"]: m["language"] for m in meetings}

    export_tasks = "live_map_topic,live_map_loop,live_map_closes,live_map_agenda,live_map_outcomes,live_alerts"
    with tempfile.TemporaryDirectory() as td:
        in_json = Path(td) / "v2_reconstructed.json"
        out_reqs = Path(td) / "v2_rust_reqs.jsonl"
        in_json.write_text(json.dumps(meetings, ensure_ascii=False), encoding="utf-8")
        subprocess.run(
            [str(args.export_bin), str(in_json), f"--tasks={export_tasks}", f"--out={out_reqs}"],
            check=True,
        )
        rust_reqs = [json.loads(l) for l in out_reqs.read_text(encoding="utf-8").splitlines() if l.strip()]

    direct_keep: list[dict[str, Any]] = list(passthrough)
    relabel_31b: list[dict[str, Any]] = []
    dropped = Counter()

    for rec in rust_reqs:
        mid = rec["meeting_id"]
        task = rec["task"]
        lang = lang_by_m[mid]
        p_alias = (rec.get("meta") or {}).get("passage", "")

        for qk, qspec in rec["questions"].items():
            if task == "live_map_loop" and qk == "loop_sentence":
                continue
            if task == "live_map_outcomes" and qk == "owner":
                # v2 had no owner labels; Stage B fresh meetings supply owner rows.
                dropped["v2_no_owner_label"] += 1
                continue

            prompt, option_keys, _labels, qtype = render_systemone_prompt(rec["state"], qspec)
            inp_hash = hashlib.sha256(
                json.dumps([rec["prompt_sha256"], rec["state"], qspec], sort_keys=True).encode("utf-8")
            ).hexdigest()[:16]

            # Map Rust (task, qk) back to v2 (kind, qk)
            if task == "live_map_outcomes":
                v2_kind, v2_qk, qkind = qk, qk, qk
            elif task == "live_map_agenda":
                if qk.startswith("done_"):
                    aid = qk.removeprefix("done_")
                    if aid not in valid_dw_by_m[mid]:
                        dropped["placeholder_agenda_done"] += 1
                        continue
                    v2_kind, v2_qk, qkind = "agenda_done", qk, "agenda_done"
                else:
                    v2_kind, v2_qk, qkind = "agenda", "agenda", "agenda"
            elif task == "live_map_topic":
                v2_kind, v2_qk, qkind = "topic", "topic", "topic"
            elif task == "live_map_loop":
                v2_kind, v2_qk, qkind = "loop", "loop", "loop"
            elif task == "live_map_closes":
                v2_kind, v2_qk, qkind = "closes", "closes", "closes"
            elif task == "live_alerts":
                idx = int(qk[1:]) - 1
                v2_kind, v2_qk, qkind = "alert_window", f"alert_{idx}", "alert_window"
            else:
                continue

            v2_tgt = v2_labels.get((mid, p_alias, v2_kind, v2_qk))
            if v2_tgt is None:
                dropped[f"missing_v2_label:{task}:{qk}"] += 1
                continue
            if v2_tgt not in option_keys:
                # For closes/topic where option IDs may differ slightly if stateful state shifted,
                # still allow 31B relabelling on changed tasks.
                if task in ("live_map_loop", "live_map_closes", "live_map_topic", "live_alerts"):
                    v2_tgt_idx = None
                else:
                    dropped[f"option_mismatch:{task}:{qk}"] += 1
                    continue
            else:
                v2_tgt_idx = option_keys.index(v2_tgt)

            base_rec = {
                "meeting_id": mid,
                "item_id": f"{p_alias}:{qk}",
                "task": task,
                "question_key": qk,
                "question_kind": qkind,
                "prompt_sha256": rec["prompt_sha256"],
                "input_sha256": inp_hash,
                "language": lang,
                "state": rec["state"],
                "prompt": prompt,
                "option_keys": option_keys,
                "qtype": qtype,
            }

            if task in ("live_map_outcomes", "live_map_agenda"):
                base_rec["target_key"] = v2_tgt
                base_rec["target_index"] = v2_tgt_idx
                base_rec["source"] = "v2_rerendered_unchanged_wording"
                direct_keep.append(base_rec)
            else:
                # Changed wording tasks: queue for 31B verification / relabelling
                base_rec["v2_target_key"] = v2_tgt
                base_rec["qspec"] = qspec
                relabel_31b.append(base_rec)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    p_keep = args.out_dir / "v2_direct_keep.jsonl"
    p_relabel = args.out_dir / "v2_relabel_31b_queue.jsonl"
    p_keep.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in direct_keep) + "\n", encoding="utf-8")
    p_relabel.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in relabel_31b) + "\n", encoding="utf-8")

    summary = {
        "meetings_reconstructed": len(meetings),
        "direct_keep_total": len(direct_keep),
        "direct_keep_by_kind": dict(sorted(Counter(r["question_kind"] for r in direct_keep).items())),
        "relabel_31b_total": len(relabel_31b),
        "relabel_31b_by_kind": dict(sorted(Counter(r["question_kind"] for r in relabel_31b).items())),
        "dropped": dict(sorted(dropped.items())),
    }
    (args.out_dir / "v2_rerender_export_summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))
    return 0


def cmd_verify_31b(args: argparse.Namespace) -> int:
    queue = [json.loads(l) for l in args.queue.read_text(encoding="utf-8").splitlines() if l.strip()]
    args.out_dir.mkdir(parents=True, exist_ok=True)

    # Resume support
    seen: set[tuple[str, str, str]] = set()
    for p in args.out_dir.glob("v2_*.jsonl"):
        if p.name.endswith(".rejected.jsonl"):
            continue
        for ln in p.read_text(encoding="utf-8").splitlines():
            if not ln.strip():
                continue
            r = json.loads(ln)
            seen.add((r["task"], r["meeting_id"], r["item_id"]))

    todo = [w for w in queue if (w["task"], w["meeting_id"], w["item_id"]) not in seen]
    print(f"v2 31B verification: total={len(queue)} cached={len(queue) - len(todo)} todo={len(todo)}", flush=True)

    def _one(w: dict[str, Any]) -> tuple[str, dict[str, Any]]:
        try:
            ans, reason = query_teacher_decision(
                base_url=args.base_url,
                model=args.model,
                api_key=args.api_key,
                task=w["task"],
                qkey=w["question_key"],
                state=w["state"],
                qspec=w["qspec"],
                thinking=False,
            )
            out = {k: v for k, v in w.items() if k != "qspec"}
            out["teacher_model"] = args.teacher_name
            out["target_key"] = ans
            out["target_index"] = w["option_keys"].index(ans)
            out["reason"] = reason
            if ans == w["v2_target_key"]:
                out["source"] = "v2_rerendered_31b_agreed"
                return ("agree", out)
            out["source"] = "v2_rerendered_31b_disagreed"
            return ("disagree", out)
        except Exception as exc:
            return ("error", {"task": w["task"], "meeting_id": w["meeting_id"], "item_id": w["item_id"], "error": str(exc)})

    if todo:
        done = 0
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as ex:
            for status, rec in ex.map(_one, todo):
                done += 1
                task = rec["task"]
                if status == "agree":
                    dst = args.out_dir / f"v2_agreed_{task}.jsonl"
                elif status == "disagree":
                    dst = args.out_dir / f"v2_disagreements_{task}.jsonl"
                else:
                    dst = args.out_dir / f"v2_errors_{task}.rejected.jsonl"
                with dst.open("a", encoding="utf-8") as f:
                    f.write(json.dumps(rec, ensure_ascii=False) + "\n")
                if done % 200 == 0 or done == len(todo):
                    print(f"[v2-verify-31b] {done}/{len(todo)}", flush=True)

    stats: dict[str, Any] = {}
    for task in sorted({w["task"] for w in queue}):
        ag_p = args.out_dir / f"v2_agreed_{task}.jsonl"
        di_p = args.out_dir / f"v2_disagreements_{task}.jsonl"
        ag = [json.loads(l) for l in ag_p.read_text(encoding="utf-8").splitlines() if l.strip()] if ag_p.exists() else []
        di = [json.loads(l) for l in di_p.read_text(encoding="utf-8").splitlines() if l.strip()] if di_p.exists() else []
        tot = len(ag) + len(di)
        stats[task] = {
            "agreed": len(ag),
            "disagreed": len(di),
            "agreement_rate": round(len(ag) / tot, 4) if tot else None,
            "agreed_dist": dict(Counter(r["target_key"] for r in ag)),
            "disagree_transitions": dict(Counter(f"{r['v2_target_key']}->{r['target_key']}" for r in di).most_common(10)),
        }
    (args.out_dir / "v2_verify_31b_summary.json").write_text(json.dumps(stats, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(stats, indent=2))
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    pe = sub.add_parser("export")
    pe.add_argument("--v2-raw-jsonl", type=Path, required=True)
    pe.add_argument("--export-bin", type=Path, required=True)
    pe.add_argument("--out-dir", type=Path, required=True)
    pe.set_defaults(func=cmd_export)

    pv = sub.add_parser("verify-31b")
    pv.add_argument("--queue", type=Path, required=True)
    pv.add_argument("--out-dir", type=Path, required=True)
    pv.add_argument("--base-url", required=True)
    pv.add_argument("--model", required=True)
    pv.add_argument("--teacher-name", default="google/gemma-4-31B-it@Q8_0")
    pv.add_argument("--api-key", default="EMPTY")
    pv.add_argument("--concurrency", type=int, default=4)
    pv.set_defaults(func=cmd_verify_31b)

    args = ap.parse_args()
    return int(args.func(args))


if __name__ == "__main__":
    raise SystemExit(main())
