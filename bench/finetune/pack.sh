#!/usr/bin/env bash
# Packs Attune's fine-tuning scripts, decision suites, prompt manifest,
# llama.cpp patches, and (optionally) pre-exported prompts JSONL into
# target/finetune.zip for Colab upload (no Rust toolchain needed on Colab).
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

rm -f target/finetune.zip
inputs=(
  bench/finetune
  bench/decisions
  crates/attune-agents/prompt_manifest.json
  vendor/patches/llama.cpp
  crates/attune-agents/tests/fixtures/sales-call.json
  crates/attune-agents/tests/fixtures/gitlab-key-review.json
)
if [ -n "${ATTUNE_PACK_PREEXPORTED:-}" ] && [ -e "$ATTUNE_PACK_PREEXPORTED" ]; then
  inputs+=("$ATTUNE_PACK_PREEXPORTED")
fi

zip -qr target/finetune.zip "${inputs[@]}" -x '*/__pycache__/*' '*.pyc'

ls -lh target/finetune.zip
