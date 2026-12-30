#!/usr/bin/env python3
"""Shared OpenAI-compatible HTTP client for local llama-server / vLLM teachers.

Always disables thinking tokens (`reasoning_effort: "none"` and
`chat_template_kwargs.enable_thinking: false`), matching Attune's
`crates/attune-agents/src/client.rs`, and supports strict `json_schema`
grammar constraints when the server supports them.
"""
from __future__ import annotations

import json
import re
import time
import urllib.error
import urllib.request
from typing import Any


def wait_for_health(base_url: str, timeout_s: float = 120.0) -> None:
    """Polls `<origin>/health` until HTTP 200 or timeout."""
    origin = base_url.rstrip("/")
    if origin.endswith("/v1"):
        origin = origin[:-3]
    health_url = origin + "/health"
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(health_url, timeout=3) as resp:
                if resp.status == 200:
                    return
        except Exception:
            pass
        time.sleep(2.0)
    raise RuntimeError(f"Server did not become healthy at {health_url} within {timeout_s}s")


def chat_complete(
    base_url: str,
    model: str,
    system: str,
    user: str,
    *,
    api_key: str = "EMPTY",
    temperature: float = 0.0,
    max_tokens: int = 2048,
    schema: dict[str, Any] | None = None,
    thinking: bool = False,
    timeout: int = 300,
    retries: int = 2,
) -> str:
    """Sends one `/chat/completions` request.

    By default disables thinking tokens (matching Attune's runtime `client.rs`).
    Pass `thinking=True` for reasoning-to-direct distillation where a large
    teacher reasons internally and we strip `<think>...</think>` before SFT.
    """
    url = base_url.rstrip("/") + "/chat/completions"
    payload: dict[str, Any] = {
        "model": model,
        "temperature": temperature,
        "max_tokens": max_tokens,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    }
    if thinking:
        payload["chat_template_kwargs"] = {"enable_thinking": True}
    else:
        payload["reasoning_effort"] = "none"
        payload["chat_template_kwargs"] = {"enable_thinking": False}
    if schema is not None:
        payload["response_format"] = {
            "type": "json_schema",
            "json_schema": {"name": "reply", "strict": True, "schema": schema},
        }

    data = json.dumps(payload).encode("utf-8")
    headers = {
        "Content-Type": "application/json",
        "Authorization": f"Bearer {api_key}",
    }

    last_err: Exception | None = None
    for attempt in range(retries + 1):
        try:
            req = urllib.request.Request(url, data=data, headers=headers)
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                body = json.load(resp)
            choice = body["choices"][0]
            if choice.get("finish_reason") == "length":
                raise RuntimeError(f"truncated reply (finish_reason=length, max_tokens={max_tokens})")
            content = choice["message"].get("content") or ""
            return content.strip()
        except (urllib.error.URLError, TimeoutError, KeyError, json.JSONDecodeError, RuntimeError) as exc:
            last_err = exc
            if attempt < retries:
                time.sleep(2.0 * (attempt + 1))
    raise RuntimeError(f"chat_complete failed after {retries + 1} attempts: {last_err}")


def extract_json(text: str) -> Any:
    """Parses JSON from a model reply, stripping optional `<think>` or code fences."""
    cleaned = re.sub(r"<think>.*?</think>", "", text, flags=re.S).strip()
    fence = re.search(r"```(?:json)?\s*(\{.*?\}|\[.*?\])\s*```", cleaned, flags=re.S)
    if fence:
        return json.loads(fence.group(1))
    start = min((i for i in (cleaned.find("{"), cleaned.find("[")) if i != -1), default=-1)
    if start == -1:
        raise ValueError(f"no JSON object found in reply: {cleaned[:200]!r}")
    return json.loads(cleaned[start:])
