#!/usr/bin/env python3
"""Simple EN+DA eval suite for Attune's live and post-meeting models.

Uses `bench/finetune/common/rust_prompts.py` (backed by Rust `export-prompts`
and `crates/attune-agents/prompt_manifest.json`) so every evaluated prompt and
JSON schema is byte-for-byte identical to what Attune sends at runtime.
Supports `--pre-exported <jsonl>` for environments without Cargo (e.g. Colab).
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from collections import defaultdict
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
COMMON_DIR = Path(__file__).resolve().parent / "common"
if str(COMMON_DIR) not in sys.path:
    sys.path.insert(0, str(COMMON_DIR))

from rust_prompts import export_for_meetings  # noqa: E402

DEFAULT_FIXTURES = [
    ROOT / "bench/finetune/eval/en-4spk-names-coach.json",
    ROOT / "bench/finetune/eval/da-team-sync-names.json",
]
DEFAULT_LLAMA_SERVER = Path("/Applications/Attune.app/Contents/Helpers/llama/llama-server")


def find_llama_server(explicit: str | None) -> str:
    if explicit:
        return explicit
    env = os.environ.get("LLAMA_SERVER")
    if env and Path(env).exists():
        return env
    if DEFAULT_LLAMA_SERVER.exists():
        return str(DEFAULT_LLAMA_SERVER)
    found = shutil.which("llama-server")
    if found:
        return found
    raise SystemExit("llama-server not found (set --llama-server or LLAMA_SERVER)")


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def wait_server(base_url: str, proc: subprocess.Popen[bytes], timeout_s: float = 120.0) -> None:
    deadline = time.monotonic() + timeout_s
    health_url = base_url.rstrip("/").removesuffix("/v1") + "/health"
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"llama-server exited early with code {proc.returncode}")
        try:
            with urllib.request.urlopen(health_url, timeout=2.0) as resp:
                if resp.status == 200:
                    return
        except Exception:
            pass
        time.sleep(0.5)
    raise RuntimeError(f"llama-server did not become healthy within {timeout_s}s")


def start_server(
    llama_server: str,
    model_path: str,
    *,
    mode: str,
    port: int,
    log_path: Path,
) -> subprocess.Popen[bytes]:
    cmd = [
        llama_server,
        "-m",
        model_path,
        "--host",
        "127.0.0.1",
        "--port",
        str(port),
        "--flash-attn",
        "on",
        "--jinja",
    ]
    if mode == "lightning":
        cmd += ["--ctx-size", "16384", "--parallel", "4", "--cache-ram", "512", "--reasoning-budget", "0"]
    else:
        cmd += ["--ctx-size", "32768", "--parallel", "1", "-ctk", "q8_0", "-ctv", "q8_0"]
    logf = open(log_path, "wb")
    proc = subprocess.Popen(cmd, stdout=logf, stderr=subprocess.STDOUT)
    wait_server(f"http://127.0.0.1:{port}/v1", proc)
    return proc


def post_json(url: str, body: dict[str, Any], timeout: float = 300.0) -> dict[str, Any]:
    data = json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def call_systemone(base_url: str, rec: dict[str, Any]) -> tuple[dict[str, Any], float]:
    url = base_url.rstrip("/") + "/systemone"
    t0 = time.perf_counter()
    reply = post_json(url, {"state": rec["state"], "questions": rec["questions"]})
    return reply, (time.perf_counter() - t0) * 1000.0


def call_chat(
    base_url: str,
    rec: dict[str, Any],
    *,
    force_no_think: bool = False,
    zero_reasoning_budget: bool = False,
) -> tuple[str, float]:
    url = base_url.rstrip("/") + "/chat/completions"
    thinking = False if force_no_think else bool(rec.get("thinking", False))
    messages = []
    if rec.get("system"):
        messages.append({"role": "system", "content": rec["system"]})
    messages.append({"role": "user", "content": rec["user"]})
    body: dict[str, Any] = {
        "model": "local",
        "messages": messages,
        "temperature": 0,
        "repeat_penalty": 1.15,
        "max_tokens": int(rec.get("max_tokens", 2048)),
        "reasoning_effort": "low" if thinking else "none",
        "chat_template_kwargs": {"enable_thinking": thinking},
    }
    if not thinking and zero_reasoning_budget:
        body["reasoning_budget_tokens"] = 0
    if rec.get("schema") is not None:
        body["response_format"] = {
            "type": "json_schema",
            "json_schema": {"name": "reply", "strict": True, "schema": rec["schema"]},
        }
    t0 = time.perf_counter()
    reply = post_json(url, body)
    dt_ms = (time.perf_counter() - t0) * 1000.0
    msg = reply["choices"][0]["message"]
    content = (msg.get("content") or "").strip()
    content = re.sub(r"<think>.*?</think>", "", content, flags=re.S).strip()
    return content, dt_ms


def _f1(tp: int, fp: int, fn: int) -> dict[str, Any]:
    prec = tp / (tp + fp) if (tp + fp) else 1.0
    rec_v = tp / (tp + fn) if (tp + fn) else 1.0
    f1 = (2 * prec * rec_v / (prec + rec_v)) if (prec + rec_v) else 0.0
    return {"tp": tp, "fp": fp, "fn": fn, "precision": round(prec, 3), "recall": round(rec_v, 3), "f1": round(f1, 3)}


def _median(vals: list[float]) -> float:
    s = sorted(vals)
    return round(s[len(s) // 2], 1) if s else 0.0


def eval_lightning(
    base_url: str,
    records: list[dict[str, Any]],
    fixtures_by_id: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    results: dict[str, Any] = {}
    latencies: dict[str, list[float]] = defaultdict(list)

    names_total = names_correct = names_swapped = names_tp_fp = 0
    names_details: list[dict[str, Any]] = []

    stance_total = stance_ok = stance_nn_total = stance_nn_ok = 0
    role_total = role_ok = role_nn_total = role_nn_ok = 0
    alert_tp = alert_fp = alert_fn = alert_tn = 0
    alert_levels: dict[str, dict[str, int]] = {
        "more": {"tp": 0, "fp": 0, "fn": 0},
        "normal": {"tp": 0, "fp": 0, "fn": 0},
        "fewer": {"tp": 0, "fp": 0, "fn": 0},
    }
    ask_you_tp = ask_you_fp = ask_you_fn = ask_you_tn = 0
    commit_tp = commit_fp = commit_fn = commit_tn = 0
    recall_tp = recall_fp = recall_fn = recall_tn = 0

    # Optional Live Map scoring when fixtures carry per-passage gold annotations.
    lm_counts: dict[str, dict[str, int]] = defaultdict(
        lambda: {"right": 0, "total": 0, "tp": 0, "fp": 0, "fn": 0, "swap": 0}
    )

    def _record_lm(kind: str, want: str, got: str) -> None:
        c = lm_counts[kind]
        c["total"] += 1
        if got == want:
            c["right"] += 1
            if want not in ("none", "false", "nobody"):
                c["tp"] += 1
        else:
            neg = ("none", "false", "nobody")
            if want in neg and got not in neg:
                c["fp"] += 1
            elif want not in neg and got in neg:
                c["fn"] += 1
            else:
                c["swap"] += 1

    prose_total = prose_valid_json = prose_title_ok = prose_summary_ok = 0
    prose_samples: list[dict[str, Any]] = []

    LIVE_MAP_GOLD_KEYS = ("topic_action", "loop", "closes_alias", "agenda", "agenda_done", "decision", "action", "owner", "wrap_up")

    for rec in records:
        if rec.get("phase") != "live":
            continue
        task = rec["task"]
        mid = rec["meeting_id"]
        meta = rec.get("meta") or {}
        fix = fixtures_by_id.get(mid) or {}
        passages = fix.get("passages") or []
        p_idx = meta.get("passage_index")
        p_ann = passages[p_idx] if isinstance(p_idx, int) and 0 <= p_idx < len(passages) else None

        if rec["kind"] == "decision":
            if task.startswith("live_map_"):
                if p_ann is None or not any(k in p_ann for k in LIVE_MAP_GOLD_KEYS):
                    continue
                if task == "live_map_name":
                    continue
            reply, dt_ms = call_systemone(base_url, rec)
            latencies[task].append(dt_ms)
            answers = reply.get("answers", reply)

            if task == "live_map_topic" and p_ann is not None and "topic_action" in p_ann:
                probs = (answers.get("topic") or {}).get("probabilities") or {}
                pred = max(probs.items(), key=lambda kv: kv[1])[0] if probs else "none"
                want_raw = str(p_ann["topic_action"])
                criteria = (rec.get("questions", {}).get("topic") or {}).get("criteria") or {}
                if want_raw == "continue":
                    want = next((k for k, d in criteria.items() if k.startswith("T") and str(d).startswith("[CURRENT]")), None)
                    if want is None:
                        want = next((k for k in criteria if k.startswith("T")), "new")
                else:
                    want = want_raw
                if want in criteria:
                    _record_lm("topic", want, pred)

            elif task == "live_map_loop" and p_ann is not None and "loop" in p_ann and "loop" in answers:
                probs = (answers.get("loop") or {}).get("probabilities") or {}
                pred = max(probs.items(), key=lambda kv: kv[1])[0] if probs else "none"
                _record_lm("loop", str(p_ann["loop"]), pred)

            elif task == "live_map_closes" and p_ann is not None and "closes" in answers:
                probs = (answers.get("closes") or {}).get("probabilities") or {}
                pred = max(probs.items(), key=lambda kv: kv[1])[0] if probs else "none"
                alias_map = meta.get("open_loop_aliases") or {}
                rev_map = {v: k for k, v in alias_map.items()}
                raw_c = p_ann.get("closes_alias")
                criteria = (rec.get("questions", {}).get("closes") or {}).get("criteria") or {}
                want: str | None = None
                if raw_c is None or str(raw_c).strip() in ("", "none"):
                    want = "none"
                elif raw_c in criteria:
                    want = str(raw_c)
                elif rev_map.get(str(raw_c)) in criteria:
                    want = rev_map[str(raw_c)]
                if want is not None:
                    _record_lm("closes", want, pred)

            elif task == "live_map_agenda" and p_ann is not None:
                if "agenda" in answers and "agenda" in p_ann:
                    probs = (answers["agenda"] or {}).get("probabilities") or {}
                    pred = max(probs.items(), key=lambda kv: kv[1])[0] if probs else "none"
                    want = str(p_ann["agenda"])
                    criteria = (rec.get("questions", {}).get("agenda") or {}).get("criteria") or {}
                    if want in criteria:
                        _record_lm("agenda", want, pred)
                done_set = set(p_ann.get("agenda_done") or [])
                for qk, qans in answers.items():
                    if qk.startswith("done_") and "agenda_done" in p_ann:
                        aid = qk.removeprefix("done_")
                        pred = "true" if float((qans or {}).get("noul", 0.0)) >= 0.5 else "false"
                        want = "true" if aid in done_set else "false"
                        _record_lm("agenda_done", want, pred)

            elif task == "live_map_outcomes" and p_ann is not None:
                for bk in ("decision", "action", "wrap_up"):
                    if bk in answers and bk in p_ann and p_ann[bk] is not None:
                        pred = "true" if float((answers[bk] or {}).get("noul", 0.0)) >= 0.5 else "false"
                        want = "true" if bool(p_ann[bk]) else "false"
                        _record_lm(bk, want, pred)
                if "owner" in answers and p_ann.get("owner") is not None:
                    probs = (answers["owner"] or {}).get("probabilities") or {}
                    pred = max(probs.items(), key=lambda kv: kv[1])[0] if probs else "nobody"
                    want = str(p_ann["owner"])
                    criteria = (rec.get("questions", {}).get("owner") or {}).get("criteria") or {}
                    if want == "You" and "You" not in criteria:
                        if "S0" in criteria:
                            want = "S0"
                        else:
                            # Map "You" to whichever option key has description "You" or "<Name> (You)".
                            want = next(
                                (
                                    k
                                    for k, d in criteria.items()
                                    if str(d).strip().lower() == "you"
                                    or str(d).strip().endswith(" (You)")
                                ),
                                want,
                            )
                    if want in criteria:
                        _record_lm("owner", want, pred)

            elif task == "live_speaker_names" and p_ann is not None:
                unnamed = meta.get("unnamed") or []
                unnamed_keys = {u["key"]: u["label"] for u in unnamed}
                mentions = p_ann.get("name_mentions") or []
                cands = meta.get("candidates") or []
                for idx, cand in enumerate(cands):
                    exp_m = next((m for m in mentions if m["name"] == cand), None)
                    if exp_m is None:
                        continue
                    exp_target = exp_m["target"]
                    exp_key = "none"
                    if exp_target.lower() == "you":
                        exp_key = "you"
                    else:
                        for uk, ul in unnamed_keys.items():
                            if ul.lower() == exp_target.lower():
                                exp_key = uk
                    probs = (answers.get(f"n{idx}") or {}).get("probabilities") or {}
                    ranked = sorted(probs.items(), key=lambda kv: kv[1], reverse=True)
                    pred_key = ranked[0][0] if ranked else "none"
                    pred_p = ranked[0][1] if ranked else 0.0
                    second_p = ranked[1][1] if len(ranked) > 1 else 0.0
                    valid_keys = set(unnamed_keys) | ({"you"} if exp_key == "you" else set())
                    accepted = pred_key in valid_keys and pred_p >= 0.80 and (pred_p - second_p) >= 0.25
                    eff_pred = pred_key if accepted else "none"
                    names_total += 1
                    ok = eff_pred == exp_key
                    if ok:
                        names_correct += 1
                    if pred_key in unnamed_keys and pred_p >= 0.80 and (pred_p - second_p) >= 0.25:
                        if exp_key == "none":
                            names_tp_fp += 1
                        elif pred_key != exp_key:
                            names_swapped += 1
                    names_details.append(
                        {
                            "meeting": mid,
                            "passage": meta.get("passage"),
                            "name": cand,
                            "cue": exp_m.get("cue"),
                            "expected": exp_key,
                            "predicted": eff_pred,
                            "top": f"{pred_key}:{pred_p:.2f}",
                            "second": f"{ranked[1][0]}:{second_p:.2f}" if len(ranked) > 1 else "",
                            "ok": ok,
                        }
                    )

            elif task == "live_sentiment_stance" and p_ann is not None:
                exp = p_ann.get("stance")
                if exp and "stance" in answers:
                    probs = answers["stance"].get("probabilities") or {}
                    pred = max(probs.items(), key=lambda kv: kv[1])[0] if probs else "neutral"
                    stance_total += 1
                    if pred == exp:
                        stance_ok += 1
                    if exp != "neutral":
                        stance_nn_total += 1
                        if pred == exp:
                            stance_nn_ok += 1

            elif task == "live_sentiment_role" and p_ann is not None:
                exp = p_ann.get("role")
                if exp and "role" in answers:
                    probs = answers["role"].get("probabilities") or {}
                    pred = max(probs.items(), key=lambda kv: kv[1])[0] if probs else "neutral"
                    role_total += 1
                    if pred == exp:
                        role_ok += 1
                    if exp != "neutral":
                        role_nn_total += 1
                        if pred == exp:
                            role_nn_ok += 1

            elif task == "live_alerts" and p_ann is not None:
                for idx, exp in enumerate(p_ann.get("alerts") or []):
                    p = float((answers.get(f"q{idx + 1}") or {}).get("noul", 0.0))
                    pred = p >= 0.75
                    if pred and exp:
                        alert_tp += 1
                    elif pred and not exp:
                        alert_fp += 1
                    elif not pred and exp:
                        alert_fn += 1
                    else:
                        alert_tn += 1
                    for lvl, thr in (("more", 0.50), ("normal", 0.75), ("fewer", 0.90)):
                        pr = p >= thr
                        if pr and exp:
                            alert_levels[lvl]["tp"] += 1
                        elif pr and not exp:
                            alert_levels[lvl]["fp"] += 1
                        elif not pr and exp:
                            alert_levels[lvl]["fn"] += 1

            elif task == "live_coach" and p_ann is not None:
                if "asked_you" in answers and p_ann.get("asked_you") is not None:
                    pred = float(answers["asked_you"].get("noul", 0.0)) >= 0.72
                    exp = bool(p_ann["asked_you"])
                    if pred and exp:
                        ask_you_tp += 1
                    elif pred and not exp:
                        ask_you_fp += 1
                    elif not pred and exp:
                        ask_you_fn += 1
                    else:
                        ask_you_tn += 1
                if "dateless_commitment" in answers and p_ann.get("dateless_commitment") is not None:
                    pred = float(answers["dateless_commitment"].get("noul", 0.0)) >= 0.72
                    exp = bool(p_ann["dateless_commitment"])
                    if pred and exp:
                        commit_tp += 1
                    elif pred and not exp:
                        commit_fp += 1
                    elif not pred and exp:
                        commit_fn += 1
                    else:
                        commit_tn += 1

            elif task == "live_recall":
                alias = meta.get("passage")
                rp = next((r for r in (fix.get("recall_pairs") or []) if r.get("alias") == alias), None)
                if rp is not None:
                    for idx, cand in enumerate(rp.get("candidates") or []):
                        pred = float((answers.get(f"c{idx}") or {}).get("noul", 0.0)) >= 0.75
                        exp = bool(cand.get("relevant"))
                        if pred and exp:
                            recall_tp += 1
                        elif pred and not exp:
                            recall_fp += 1
                        elif not pred and exp:
                            recall_fn += 1
                        else:
                            recall_tn += 1

        elif rec["kind"] == "chat" and task.startswith("live_topic_prose"):
            raw, dt_ms = call_chat(base_url, rec, force_no_think=True)
            latencies["live_topic_prose"].append(dt_ms)
            prose_total += 1
            mode = meta.get("mode", "")
            ok_json = False
            parsed = None
            try:
                parsed = json.loads(raw)
                ok_json = isinstance(parsed, dict)
            except Exception:
                pass
            if ok_json and isinstance(parsed, dict):
                prose_valid_json += 1
                if mode in ("title_only", "title_and_summary"):
                    t = str(parsed.get("title") or "").strip()
                    if t and "&" not in t and 1 <= len(t.split()) <= 5 and not t.endswith((".", ":", ";")):
                        prose_title_ok += 1
                if mode in ("title_and_summary", "summary_only"):
                    s = str(parsed.get("summary") or "").strip()
                    if s and len(s.split()) <= 30 and s.endswith((".", "!", "?")):
                        prose_summary_ok += 1
            prose_samples.append({"meeting": mid, "task": task, "raw": raw[:200], "ok_json": ok_json})

    if names_total:
        results["live_speaker_names"] = {
            "accuracy": round(names_correct / names_total, 3),
            "correct": names_correct,
            "total": names_total,
            "swapped_errors": names_swapped,
            "third_party_fp": names_tp_fp,
            "median_ms": _median(latencies["live_speaker_names"]),
            "details": names_details,
        }
    if stance_total:
        results["live_sentiment_stance"] = {
            "acc": round(stance_ok / stance_total, 3),
            "non_neutral_acc": round(stance_nn_ok / stance_nn_total, 3) if stance_nn_total else None,
            "n_turns": stance_total,
            "median_ms": _median(latencies["live_sentiment_stance"]),
        }
    if role_total:
        results["live_sentiment_role"] = {
            "acc": round(role_ok / role_total, 3),
            "non_neutral_acc": round(role_nn_ok / role_nn_total, 3) if role_nn_total else None,
            "n_turns": role_total,
            "median_ms": _median(latencies["live_sentiment_role"]),
        }
    if alert_tp + alert_fp + alert_fn + alert_tn:
        results["live_alerts"] = {
            **_f1(alert_tp, alert_fp, alert_fn),
            "tn": alert_tn,
            "by_level": {lvl: _f1(v["tp"], v["fp"], v["fn"]) for lvl, v in alert_levels.items()},
            "median_ms": _median(latencies["live_alerts"]),
        }
    if lm_counts:
        results["live_map"] = {
            k: {
                "right": v["right"],
                "total": v["total"],
                "accuracy": round(v["right"] / v["total"], 3) if v["total"] else 0.0,
                "tp": v["tp"],
                "fp": v["fp"],
                "fn": v["fn"],
                "swap": v["swap"],
                "precision": _f1(v["tp"], v["fp"] + v["swap"], v["fn"] + v["swap"])["precision"],
                "recall": _f1(v["tp"], v["fp"] + v["swap"], v["fn"] + v["swap"])["recall"],
                "f1": _f1(v["tp"], v["fp"] + v["swap"], v["fn"] + v["swap"])["f1"],
            }
            for k, v in sorted(lm_counts.items())
        }
    if ask_you_tp + ask_you_fp + ask_you_fn + ask_you_tn + commit_tp + commit_fp + commit_fn + commit_tn:
        results["live_coach"] = {
            "asked_you": _f1(ask_you_tp, ask_you_fp, ask_you_fn),
            "dateless_commitment": _f1(commit_tp, commit_fp, commit_fn),
            "median_ms": _median(latencies["live_coach"]),
        }
    if recall_tp + recall_fp + recall_fn + recall_tn:
        results["live_recall"] = {**_f1(recall_tp, recall_fp, recall_fn), "tn": recall_tn, "median_ms": _median(latencies["live_recall"])}
    if prose_total:
        results["live_topic_prose"] = {
            "total": prose_total,
            "valid_json": prose_valid_json,
            "title_ok": prose_title_ok,
            "summary_ok": prose_summary_ok,
            "median_ms": _median(latencies["live_topic_prose"]),
            "samples": prose_samples,
        }
    return results


def _collapse_ws(text: str) -> str:
    return " ".join(text.split())


def _normalize_quote(raw: str) -> str | None:
    strip_chars = ' \t\r\n"\'“”…. '
    s = raw.strip()
    while True:
        trimmed = s.strip(strip_chars)
        if len(trimmed) == len(s):
            break
        s = trimmed
    if ":" in s:
        prefix, rest = s.split(":", 1)
        p = prefix.strip()
        looks_like_label = (
            p.lower() == "you"
            or p.lower().startswith("speaker ")
            or (len(p.split()) == 1 and bool(p) and p[0].isupper())
        )
        if looks_like_label and rest.strip():
            s = rest.strip().strip(strip_chars)
    collapsed = _collapse_ws(s).lower()
    if len(collapsed) < 6 or len(collapsed.split()) < 2:
        return None
    return collapsed


def _find_word_positions(text: str, word: str) -> list[int]:
    out: list[int] = []
    offset = 0
    while True:
        pos = text.find(word, offset)
        if pos == -1:
            break
        end = pos + len(word)
        offset = end
        left_ok = pos == 0 or not text[pos - 1].isalpha()
        right_ok = end == len(text) or not text[end].isalpha()
        if left_ok and right_ok:
            out.append(pos)
    return out


_STRICT_SELF_INTRO_CUES = ("i'm", "i am", "my name is", "jeg hedder", "mit navn er")
_CLAUSE_START_SELF_INTRO_CUES = ("this is", "det er")
_PREV_CUES = ("thanks", "thank you", "appreciate", "good catch", "good point", "nice work", "will do", "tak", "velkommen til")
_NEXT_CUES = ("over to", "passing it to", "go ahead", "videre til", "over til", "ordet til", "værsgo")
_GREETING_CUES = ("hey", "hi", "hej", "good morning", "godmorgen", "back to you")


def _is_self_intro(norm_text: str, first_lower: str) -> bool:
    for pos in _find_word_positions(norm_text, first_lower):
        end = pos + len(first_lower)
        before = norm_text[:pos].rstrip(" \t\r\n,")
        for cue in _STRICT_SELF_INTRO_CUES:
            if before.endswith(cue):
                prefix = before[: -len(cue)]
                if not prefix or not prefix[-1].isalnum():
                    return True
        clause_start = 0
        for ch in ".!?\n—;":
            i = norm_text.rfind(ch, 0, pos)
            if i != -1:
                clause_start = max(clause_start, i + 1)
        clause_end = len(norm_text)
        for ch in ".!?\n;":
            i = norm_text.find(ch, end)
            if i != -1:
                clause_end = min(clause_end, i + 1)
        before_in_clause = norm_text[clause_start:pos].strip()
        if before_in_clause in _CLAUSE_START_SELF_INTRO_CUES:
            after_raw = norm_text[end:clause_end]
            if after_raw.startswith(("'", "’")):
                continue
            words = after_raw.lstrip(" \t\r\n,").split()
            next_word = words[0].strip(".,!?;:\"'()[]") if words else ""
            if next_word in ("der", "som", "who", "he", "she", "han", "hun", "he's", "she's"):
                continue
            return True
    return False


def _has_recent_cue(before: str, cues: tuple[str, ...]) -> bool:
    cleaned = before.rstrip(" \t\r\n,")
    for cue in cues:
        pos = cleaned.rfind(cue)
        if pos == -1:
            continue
        left_ok = pos == 0 or not cleaned[pos - 1].isalnum()
        after_cue = cleaned[pos + len(cue) :]
        right_ok = not after_cue or not after_cue[0].isalnum()
        if left_ok and right_ok and len(after_cue.split()) <= 4:
            return True
    return False


def _cue_direction(norm_text: str, first_lower: str) -> str:
    best = "unclear"
    for pos in _find_word_positions(norm_text, first_lower):
        end = pos + len(first_lower)
        clause_start = 0
        for ch in ".!?\n—;":
            i = norm_text.rfind(ch, 0, pos)
            if i != -1:
                clause_start = max(clause_start, i + 1)
        clause_end = len(norm_text)
        for ch in ".!?\n;":
            i = norm_text.find(ch, end)
            if i != -1:
                clause_end = min(clause_end, i + 1)
        clause = norm_text[clause_start:clause_end].strip()
        before = norm_text[clause_start:pos].strip()
        after = norm_text[end:clause_end].strip()
        if _has_recent_cue(before, _PREV_CUES):
            d = "prev"
        elif _has_recent_cue(before, _NEXT_CUES):
            d = "next"
        elif clause.endswith("?") and (after.startswith(",") or before.endswith(",")):
            d = "next"
        elif _has_recent_cue(before, _GREETING_CUES):
            d = "prev_or_next"
        elif not before and after.startswith(","):
            d = "next"
        elif before.endswith(",") and after in ("", ".", "!"):
            d = "prev"
        else:
            d = "unclear"
        if best == "unclear":
            best = d
        elif best == "prev_or_next" and d in ("prev", "next"):
            best = d
    return best


def verify_speaker_evidence(passages: list[dict[str, Any]], evidence: str, target_label: str, name: str) -> bool:
    """1:1 mirror of Rust `synthesis::speaker_names::evidence_supports`."""
    quote = _normalize_quote(evidence)
    if quote is None:
        return False
    parts = name.split()
    if not parts:
        return False
    first_lower = parts[0].lower()
    turns = [(str(p.get("speaker") or ""), _collapse_ws(str(p.get("text") or "")).lower()) for p in passages]
    for idx, (spk, norm_text) in enumerate(turns):
        if quote not in norm_text:
            continue
        prev_spk = turns[idx - 1][0] if idx > 0 else None
        next_spk = turns[idx + 1][0] if idx + 1 < len(turns) else None
        if _find_word_positions(norm_text, first_lower):
            if spk == target_label:
                if _is_self_intro(norm_text, first_lower):
                    return True
                continue
            d = _cue_direction(norm_text, first_lower)
            if d == "prev" and prev_spk == target_label:
                return True
            if d == "next" and next_spk == target_label:
                return True
            if d == "prev_or_next":
                if prev_spk == "You" or next_spk == "You":
                    continue
                if prev_spk == target_label or next_spk == target_label:
                    return True
        else:
            if spk != target_label:
                continue
            if idx > 0 and turns[idx - 1][0] != target_label:
                pnorm = turns[idx - 1][1]
                if _find_word_positions(pnorm, first_lower) and _cue_direction(pnorm, first_lower) in ("next", "prev_or_next"):
                    return True
            if idx + 1 < len(turns) and turns[idx + 1][0] != target_label:
                nnorm = turns[idx + 1][1]
                if _find_word_positions(nnorm, first_lower) and _cue_direction(nnorm, first_lower) in ("prev", "prev_or_next"):
                    return True
    return False


def eval_gemma(
    base_url: str,
    records: list[dict[str, Any]],
    fixtures_by_id: dict[str, dict[str, Any]],
    *,
    force_no_think_ask: bool = False,
) -> dict[str, Any]:
    results: dict[str, Any] = {}
    latencies: dict[str, list[float]] = defaultdict(list)

    spk_tp = spk_fp = spk_fn = spk_swapped = spk_tp_halluc = spk_dup = spk_ev_ok = spk_entries = 0
    spk_ver_tp = spk_ver_fp = spk_ver_fn = 0
    spk_split: dict[str, dict[str, int]] = {
        "orig_raw": {"correct": 0, "wrong": 0, "missing": 0, "expected": 0, "cases": 0},
        "orig_verified": {"correct": 0, "wrong": 0, "missing": 0, "expected": 0, "cases": 0},
        "heldout_raw": {"correct": 0, "wrong": 0, "missing": 0, "expected": 0, "cases": 0},
        "heldout_verified": {"correct": 0, "wrong": 0, "missing": 0, "expected": 0, "cases": 0},
    }
    spk_details: list[dict[str, Any]] = []
    out_total = out_valid = out_cite_ok = out_no_leak = out_items_total = 0
    sum_stats: dict[str, list[dict[str, Any]]] = defaultdict(list)
    title_total = title_ok = 0
    title_samples: list[dict[str, Any]] = []
    map_total = map_ok = 0
    ask_total = ask_ans_ok = ask_ans_total = ask_cite_ok = ask_cite_total = ask_abstain_ok = ask_abstain_total = 0
    ask_samples: list[dict[str, Any]] = []
    ask_idx_by_meeting: dict[str, int] = defaultdict(int)

    for rec in records:
        if rec.get("phase") != "post_meeting" or rec["task"] in ("map_meeting_26b", "synthesis_parts_extract"):
            continue
        task = rec["task"]
        mid = rec["meeting_id"]
        meta = rec.get("meta") or {}
        fix = fixtures_by_id.get(mid) or {}
        no_think = force_no_think_ask if task == "ask" else False
        if task == "synthesis_speaker_names":
            manual_names = fix.get("manual_names") or {}
            if manual_names:
                rec = json.loads(json.dumps(rec))
                user_txt = rec.get("user") or ""
                for m_lbl, m_nm in manual_names.items():
                    user_txt = re.sub(rf"(?m)^{re.escape(m_lbl)}:", f"{m_nm}:", user_txt)
                    user_txt = re.sub(rf"\b{re.escape(m_lbl)}\b,?\s*", "", user_txt)
                user_txt = re.sub(r",\s*$", "", user_txt, flags=re.M)
                rec["user"] = user_txt
                lbl_enum = (
                    (rec.get("schema") or {})
                    .get("properties", {})
                    .get("speakers", {})
                    .get("items", {})
                    .get("properties", {})
                    .get("label", {})
                    .get("enum")
                )
                if isinstance(lbl_enum, list):
                    rec["schema"]["properties"]["speakers"]["items"]["properties"]["label"]["enum"] = [
                        x for x in lbl_enum if x not in manual_names
                    ]
        raw, dt_ms = call_chat(base_url, rec, force_no_think=no_think, zero_reasoning_budget=True)
        latencies[task].append(dt_ms)

        if task == "synthesis_speaker_names":
            manual_names = fix.get("manual_names") or {}
            expected = fix.get("expected_post_speakers") or {}
            third_parties = {n.lower() for n in (fix.get("third_party_names") or [])}
            try:
                obj = json.loads(raw)
                entries = obj.get("speakers") if isinstance(obj, dict) else []
            except Exception:
                entries = []
            assigned: dict[str, str] = {}
            verified: dict[str, str] = {}
            seen_names: set[str] = set()
            seen_ver_names: set[str] = set()
            passages = [
                {**p, "speaker": manual_names.get(str(p.get("speaker") or ""), p.get("speaker"))}
                for p in (fix.get("passages") or [])
            ]
            for e in entries or []:
                if not isinstance(e, dict):
                    continue
                spk_entries += 1
                lbl = str(e.get("label") or "").strip()
                nm = str(e.get("name") or "").strip()
                ev = str(e.get("evidence") or "").strip()
                conf = int(e.get("confidence") or 0)
                if lbl in manual_names:
                    continue
                if ev:
                    spk_ev_ok += 1
                if conf < 75:
                    continue
                if nm.lower() in seen_names:
                    spk_dup += 1
                seen_names.add(nm.lower())
                if nm.lower() in third_parties:
                    spk_tp_halluc += 1
                assigned[lbl] = nm
                if lbl not in verified and nm.lower() not in seen_ver_names and verify_speaker_evidence(passages, ev, lbl, nm):
                    verified[lbl] = nm
                    seen_ver_names.add(nm.lower())
            exp_names_lower = {v.lower(): k for k, v in expected.items()}
            c_raw_tp = c_raw_fp = c_raw_fn = 0
            for lbl, nm in assigned.items():
                if expected.get(lbl, "").lower() == nm.lower():
                    spk_tp += 1
                    c_raw_tp += 1
                else:
                    spk_fp += 1
                    c_raw_fp += 1
                    if nm.lower() in exp_names_lower and exp_names_lower[nm.lower()] != lbl:
                        spk_swapped += 1
            for lbl, nm in expected.items():
                if assigned.get(lbl, "").lower() != nm.lower():
                    spk_fn += 1
                    c_raw_fn += 1
            c_ver_tp = c_ver_fp = c_ver_fn = 0
            for lbl, nm in verified.items():
                if expected.get(lbl, "").lower() == nm.lower():
                    spk_ver_tp += 1
                    c_ver_tp += 1
                else:
                    spk_ver_fp += 1
                    c_ver_fp += 1
            for lbl, nm in expected.items():
                if verified.get(lbl, "").lower() != nm.lower():
                    spk_ver_fn += 1
                    c_ver_fn += 1
            bucket = "heldout" if fix.get("heldout") else "orig"
            for mode_name, (tp_v, fp_v, fn_v) in (("raw", (c_raw_tp, c_raw_fp, c_raw_fn)), ("verified", (c_ver_tp, c_ver_fp, c_ver_fn))):
                b = spk_split[f"{bucket}_{mode_name}"]
                b["correct"] += tp_v
                b["wrong"] += fp_v
                b["missing"] += fn_v
                b["expected"] += len(expected)
                b["cases"] += 1
            spk_details.append({"meeting": mid, "heldout": bool(fix.get("heldout")), "expected": expected, "assigned_raw": assigned, "assigned_verified": verified, "raw": raw[:400]})

        elif task == "synthesis_outcomes":
            out_total += 1
            try:
                obj = json.loads(raw)
                items = obj.get("outcomes") if isinstance(obj, dict) else None
            except Exception:
                items = None
            if isinstance(items, list):
                out_valid += 1
                out_items_total += len(items)
                max_turn = len(fix.get("passages") or [])
                max_note = len(fix.get("notes") or [])
                valid_ids = {f"t{i}" for i in range(1, max_turn + 1)} | {f"n{i}" for i in range(1, max_note + 1)}
                if all(
                    isinstance(it, dict) and bool(it.get("turns")) and all(t in valid_ids for t in (it.get("turns") or []))
                    for it in items
                ):
                    out_cite_ok += 1
                speakers = fix.get("speakers") or {}
                if not any(re.search(rf"\b{re.escape(nm)}\b", raw) for nm in speakers.values() if nm and nm.lower() != "you"):
                    out_no_leak += 1

        elif task.startswith("synthesis_summary_"):
            headings = meta.get("headings") or []
            headings_ok = all(f"## {h}" in raw for h in headings)
            speakers = fix.get("speakers") or {}
            leaked = any(re.search(rf"\b{re.escape(nm)}\b", raw) for nm in speakers.values() if nm and nm.lower() != "you")
            pts = fix.get("summary_points") or []
            low = raw.lower()
            pts_hit = sum(
                1 for pt in pts if all(any(term.lower() in low for term in grp) for grp in (pt.get("terms") or []))
            )
            sum_stats[task].append(
                {
                    "meeting": mid,
                    "headings_ok": headings_ok,
                    "no_name_leak": not leaked,
                    "points_hit": pts_hit,
                    "points_total": len(pts),
                    "words": len(raw.split()),
                    "ms": round(dt_ms, 1),
                }
            )

        elif task == "synthesis_title":
            title_total += 1
            ok = False
            t = ""
            try:
                obj = json.loads(raw)
                t = str(obj.get("title") or "").strip()
                ok = bool(t) and len(t) <= 80 and "{" not in t and len(t.split()) <= 8 and not t.endswith(".")
            except Exception:
                pass
            if ok:
                title_ok += 1
            title_samples.append({"meeting": mid, "title": t, "ok": ok})

        elif task == "map_meeting":
            map_total += 1
            try:
                obj = json.loads(raw)
                if isinstance(obj, dict) and all(k in obj for k in ("topics", "turn_topics", "ops")):
                    if len(obj["turn_topics"]) >= min(12, len(fix.get("passages") or [])):
                        map_ok += 1
            except Exception:
                pass

        elif task == "ask":
            q_idx = ask_idx_by_meeting[mid]
            ask_idx_by_meeting[mid] += 1
            aq = (fix.get("ask_questions") or [{}])[q_idx] if q_idx < len(fix.get("ask_questions") or []) else {}
            ask_total += 1
            answerable = aq.get("answerable")
            must_cite = bool(aq.get("must_cite"))
            exp_terms = aq.get("expected_terms") or []
            low = raw.lower()
            has_cite = bool(re.search(r"\[\d+\]", raw))
            if answerable is True:
                ask_ans_total += 1
                if all(any(t.lower() in low for t in grp) for grp in exp_terms):
                    ask_ans_ok += 1
                if must_cite:
                    ask_cite_total += 1
                    if has_cite:
                        ask_cite_ok += 1
            elif answerable is False:
                ask_abstain_total += 1
                abstain_cues = [
                    "not", "doesn't", "does not", "no mention", "not stated", "not specified",
                    "ikke", "fremgår ikke", "nævner ikke", "ingen oplysninger", "indeholder ingen", "ingen omtale",
                ]
                if any(c in low for c in abstain_cues):
                    ask_abstain_ok += 1
            ask_samples.append(
                {"meeting": mid, "q_idx": q_idx, "answerable": answerable, "has_cite": has_cite, "ms": round(dt_ms, 1), "reply": raw[:220]}
            )

    if spk_tp + spk_fp + spk_fn or spk_details:
        results["synthesis_speaker_names"] = {
            "correct": spk_tp,
            "wrong": spk_fp,
            "missing": spk_fn,
            **_f1(spk_tp, spk_fp, spk_fn),
            "verified": {
                "correct": spk_ver_tp,
                "wrong": spk_ver_fp,
                "missing": spk_ver_fn,
                **_f1(spk_ver_tp, spk_ver_fp, spk_ver_fn),
            },
            "split": spk_split,
            "swapped_errors": spk_swapped,
            "third_party_hallucinations": spk_tp_halluc,
            "duplicate_names": spk_dup,
            "evidence_rate": round(spk_ev_ok / spk_entries, 3) if spk_entries else 1.0,
            "median_ms": _median(latencies["synthesis_speaker_names"]),
            "details": spk_details,
        }
    if out_total:
        results["synthesis_outcomes"] = {
            "total": out_total,
            "valid_json": out_valid,
            "valid_citations": out_cite_ok,
            "no_name_leak": out_no_leak,
            "avg_items": round(out_items_total / max(1, out_valid), 1),
            "median_ms": _median(latencies["synthesis_outcomes"]),
        }
    for task, rows in sum_stats.items():
        results[task] = {
            "total": len(rows),
            "headings_ok": sum(1 for r in rows if r["headings_ok"]),
            "no_name_leak": sum(1 for r in rows if r["no_name_leak"]),
            "points_hit": sum(r["points_hit"] for r in rows),
            "points_total": sum(r["points_total"] for r in rows),
            "median_ms": _median(latencies[task]),
            "rows": rows,
        }
    if title_total:
        results["synthesis_title"] = {
            "ok": title_ok,
            "total": title_total,
            "median_ms": _median(latencies["synthesis_title"]),
            "samples": title_samples,
        }
    if map_total:
        results["map_meeting"] = {"ok": map_ok, "total": map_total, "median_ms": _median(latencies["map_meeting"])}
    if ask_total:
        results["ask"] = {
            "thinking": not force_no_think_ask,
            "answerable_ok": f"{ask_ans_ok}/{ask_ans_total}",
            "citations_ok": f"{ask_cite_ok}/{ask_cite_total}",
            "abstain_ok": f"{ask_abstain_ok}/{ask_abstain_total}",
            "median_ms": _median(latencies["ask"]),
            "samples": ask_samples,
        }
    return results


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--fixtures", nargs="*", default=[str(p) for p in DEFAULT_FIXTURES])
    ap.add_argument("--tasks", default="", help="Comma-separated subset of canonical manifest tasks")
    ap.add_argument("--pre-exported", default="", help="Use pre-exported requests JSONL (for environments without Cargo)")
    ap.add_argument("--lightning-model", default="", help="Path to Lightning GGUF")
    ap.add_argument("--gemma-model", default="", help="Path to Gemma 4 E4B GGUF")
    ap.add_argument("--base-url", default="", help="Already-running llama-server base URL")
    ap.add_argument("--mode", choices=["lightning", "gemma"], default="lightning")
    ap.add_argument("--llama-server", default="")
    ap.add_argument("--ask-no-think", action="store_true")
    ap.add_argument("--out", default="")
    args = ap.parse_args()

    fixtures = [Path(p) for p in args.fixtures]
    meetings: list[dict[str, Any]] = []
    for p in fixtures:
        loaded = json.loads(p.read_text(encoding="utf-8"))
        if isinstance(loaded, list):
            meetings.extend(loaded)
        else:
            meetings.append(loaded)
    fixtures_by_id = {m["id"]: m for m in meetings}
    tasks_list = [t.strip() for t in args.tasks.split(",") if t.strip()] if args.tasks else None

    if args.pre_exported:
        records = [json.loads(l) for l in Path(args.pre_exported).read_text(encoding="utf-8").splitlines() if l.strip()]
        if tasks_list:
            tset = set(tasks_list)
            records = [r for r in records if r["task"] in tset]
    else:
        records = export_for_meetings(meetings, tasks=tasks_list, model="e4b")

    report: dict[str, Any] = {"fixtures": [str(p) for p in fixtures], "results": {}}
    with tempfile.TemporaryDirectory(prefix="attune-eval-") as tmp:
        tmp_dir = Path(tmp)
        if args.base_url:
            if args.mode == "lightning":
                report["results"] = eval_lightning(args.base_url, records, fixtures_by_id)
            else:
                report["results"] = eval_gemma(args.base_url, records, fixtures_by_id, force_no_think_ask=args.ask_no_think)
        else:
            llama_bin = find_llama_server(args.llama_server or None)
            if args.lightning_model:
                port = free_port()
                proc = start_server(llama_bin, args.lightning_model, mode="lightning", port=port, log_path=tmp_dir / "lightning.log")
                try:
                    report["lightning_model"] = Path(args.lightning_model).name
                    report["results"].update(eval_lightning(f"http://127.0.0.1:{port}/v1", records, fixtures_by_id))
                finally:
                    proc.terminate()
                    proc.wait(timeout=15)
            if args.gemma_model:
                port = free_port()
                proc = start_server(llama_bin, args.gemma_model, mode="gemma", port=port, log_path=tmp_dir / "gemma.log")
                try:
                    report["gemma_model"] = Path(args.gemma_model).name
                    report["results"].update(eval_gemma(f"http://127.0.0.1:{port}/v1", records, fixtures_by_id, force_no_think_ask=args.ask_no_think))
                finally:
                    proc.terminate()
                    proc.wait(timeout=15)

    summary_view = {
        k: {sk: sv for sk, sv in v.items() if sk not in ("details", "samples", "rows")}
        for k, v in report["results"].items()
    }
    print(json.dumps(summary_view, indent=2, ensure_ascii=False))
    if args.out:
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"\nFull report written to {out_path}", file=sys.stderr)


if __name__ == "__main__":
    main()
