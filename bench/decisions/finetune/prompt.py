#!/usr/bin/env python3
"""Exact prompt formatter for H2O-Lightning-4B on llama.cpp /v1/systemone.

Mirrors `server-decision.cpp` (`render_h2o`, `prepare_state`, and
`tokenizer.chat_template.systemone`) from llama.cpp b12823 so PyTorch LoRA
training sees the exact same prompt text and answer-label tokens (`" A"`,
`" B"`, ...) that `llama-server` evaluates at runtime.
"""
from __future__ import annotations

import json
import string
from typing import Any

# Exact temperatures stored in h2o-lightning-4b-Q4_K_M.gguf metadata.
DEFAULT_TEMPERATURES: dict[str, float] = {
    "choice": 0.75,
    "noul": 0.80,
    "score": 0.65,
}

# Leading-space single-token labels from qwen35.decision.labels (A..Z cover all
# Attune questions, which have at most ~8 options).
LABEL_TEXTS: list[str] = [f" {c}" for c in string.ascii_uppercase]

SYSTEM_PROMPT = (
    "You are a decision engine. You read a record and answer one question "
    "about it by choosing exactly one option. Reply with a single letter."
)

DEFAULT_INSTRUCTIONS = "Answer the question below."


def _format_state(state: Any) -> str:
    if isinstance(state, str):
        return state
    return json.dumps(state, ensure_ascii=False, separators=(",", ":"))


def _format_instructions(instructions: Any) -> str:
    if instructions is None:
        return ""
    if isinstance(instructions, str):
        return instructions.lstrip()
    return json.dumps(instructions, ensure_ascii=False, indent=1).lstrip()


def _format_description(desc: Any, qtype: str) -> str | None:
    if desc is None:
        return "null" if qtype == "score" else None
    if isinstance(desc, str):
        return desc
    return json.dumps(desc, ensure_ascii=False)


def normalize_options(question: dict[str, Any]) -> tuple[str, list[dict[str, Any]]]:
    """Returns `(qtype, options)` in the exact order `llama-server` uses.

    For `h2o-lightning`, `noul_true_first = true`:
    - `noul` always puts `"true"` at index 0 (`A`) and `"false"` at index 1 (`B`).
    - `choice` preserves the insertion order of `criteria`.
    """
    qtype = question.get("type") or "choice"
    criteria = question.get("criteria")

    raw_opts: list[tuple[str, Any]] = []
    if qtype == "noul":
        desc_true = None
        desc_false = None
        if isinstance(criteria, dict):
            desc_true = criteria.get("true", criteria.get("yes"))
            desc_false = criteria.get("false", criteria.get("no"))
        raw_opts = [("true", desc_true), ("false", desc_false)]
    elif qtype == "choice":
        if isinstance(criteria, dict):
            raw_opts = [(str(k), v) for k, v in criteria.items()]
        elif isinstance(criteria, list):
            raw_opts = [(str(k), None) for k in criteria]
        else:
            raise ValueError(f"choice question missing criteria: {question!r}")
    else:
        raise ValueError(f"unsupported question type for Attune: {qtype!r}")

    if len(raw_opts) > len(LABEL_TEXTS):
        raise ValueError(f"too many options ({len(raw_opts)} > {len(LABEL_TEXTS)})")

    options: list[dict[str, Any]] = []
    for i, (key, raw_desc) in enumerate(raw_opts):
        desc = _format_description(raw_desc, qtype)
        # Match server-decision.cpp rstrip on the final option of the user turn.
        if i + 1 == len(raw_opts):
            is_key = qtype == "choice" and desc is None
            text = key if is_key else desc
            if isinstance(text, str):
                stripped = text.rstrip()
                if stripped != text:
                    desc = " " if not stripped else stripped
        options.append(
            {
                "label": LABEL_TEXTS[i],
                "key": key,
                "description": desc,
            }
        )
    return qtype, options


def render_systemone_prompt(state: Any, question: dict[str, Any]) -> tuple[str, list[str], list[str], str]:
    """Renders the exact H2O-Lightning-4B `/v1/systemone` prompt string.

    Returns:
        prompt: full formatted text ending at `Answer:` (no trailing space)
        option_keys: ordered option keys matching `label_texts` (e.g. `["true", "false"]`)
        label_texts: ordered single-token label strings (e.g. `[" A", " B"]`)
        qtype: `"noul"` or `"choice"`
    """
    qtype, options = normalize_options(question)
    state_str = _format_state(state)
    instr = _format_instructions(question.get("instructions")) or DEFAULT_INSTRUCTIONS

    lines = [
        f"record: {state_str}",
        f"question: {instr}",
        "options:",
    ]
    for opt in options:
        lbl = opt["label"].strip()
        key = opt["key"]
        desc = opt["description"]
        if qtype == "noul":
            if desc:
                rendered_desc = desc
            elif key == "true":
                rendered_desc = "the statement holds"
            else:
                rendered_desc = "it does not"
        elif desc is None:
            rendered_desc = key
        else:
            rendered_desc = desc
        lines.append(f"{lbl}) {key}: {rendered_desc}")

    user_body = "\n".join(lines).strip()
    prompt = (
        f"<|im_start|>system\n{SYSTEM_PROMPT}<|im_end|>\n"
        f"<|im_start|>user\n{user_body}<|im_end|>\n"
        f"<|im_start|>assistant\n<think>\n\n</think>\n\nAnswer:"
    )
    option_keys = [opt["key"] for opt in options]
    label_texts = [opt["label"] for opt in options]
    return prompt, option_keys, label_texts, qtype


def main() -> None:
    """Smoke check: render sample questions from en-sales-call.json."""
    import argparse

    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("suite", help="Path to a captured decision suite JSON")
    ap.add_argument("--case", type=int, default=3, help="Case index to inspect")
    ap.add_argument("--question", default="loop", help="Question key to render")
    args = ap.parse_args()

    suite = json.load(open(args.suite, encoding="utf-8"))
    case = suite["cases"][args.case]
    q = case["questions"][args.question]
    prompt, keys, labels, qtype = render_systemone_prompt(case["state"], q)
    print(f"type={qtype} keys={keys} labels={labels}\n{'-' * 60}\n{prompt}")


if __name__ == "__main__":
    main()
