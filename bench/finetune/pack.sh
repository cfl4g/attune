#!/usr/bin/env bash
# Packs all Attune fine-tuning scripts, notebooks, decision suites, and the
# sales-call fixture into target/finetune.zip for drag-and-drop Colab upload.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

rm -f target/finetune.zip
zip -qr target/finetune.zip \
  bench/finetune \
  bench/decisions \
  crates/attune-agents/prompt_manifest.json \
  crates/attune-agents/tests/fixtures/sales-call.json \
  -x '*/__pycache__/*' '*.pyc'

ls -lh target/finetune.zip
