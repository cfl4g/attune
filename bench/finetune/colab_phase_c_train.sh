#!/usr/bin/env bash
# Phase C on Colab GPU (run ONLY after spot-check & scan pass):
# 1. Optionally push clean cache (excluding *.rejected.jsonl) to cfl4g/attune-finetune-data.
# 2. Train Attune Lightning 4B v3 + export imatrix Q4_K_M & Q5_K_M GGUFs.
# 3. Train Attune Gemma 4 E4B v3 + export imatrix Q4_0 & Q4_K_M GGUFs.
set -euo pipefail

export ATTUNE_DIR="${ATTUNE_DIR:-/content/attune-rs}"
export WORK_DIR="${WORK_DIR:-/content/work}"

pkill -9 llama-server || true
sleep 1
VRAM_MIB=$(nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits | head -n1 | tr -d ' ')
nvidia-smi --query-gpu=name,memory.total,memory.used,memory.free --format=csv

if [ "$VRAM_MIB" -lt 36000 ]; then
  LIGHTNING_BS=1; LIGHTNING_GA=32
  GEMMA_BS=1; GEMMA_GA=16
else
  LIGHTNING_BS=4; LIGHTNING_GA=8
  GEMMA_BS=2; GEMMA_GA=8
fi

python3 - "$WORK_DIR/gguf" <<'PY'
import sys
from pathlib import Path
from huggingface_hub import hf_hub_download

out_dir = Path(sys.argv[1])
out_dir.mkdir(parents=True, exist_ok=True)
if not (out_dir / "h2o-lightning-4b-Q4_K_M.gguf").exists():
    hf_hub_download(
        repo_id="h2oai/h2o-lightning-4b-gguf",
        filename="h2o-lightning-4b-Q4_K_M.gguf",
        revision="61f8d8b7a8c2d84426d0d143ca187f65d235934b",
        local_dir=str(out_dir),
    )
PY

if [ -n "${HF_TOKEN:-}" ] && [ "${PUSH_DATASET:-0}" = "1" ]; then
  echo "=== Staging clean dataset (excluding *.rejected.jsonl) and pushing to HF ==="
  rm -rf "$WORK_DIR/cache_clean"
  cp -r "$WORK_DIR/cache" "$WORK_DIR/cache_clean"
  find "$WORK_DIR/cache_clean" -name '*.rejected.jsonl' -delete
  python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" scan \
    --cache-dir "$WORK_DIR/cache_clean" \
    --holdout "$ATTUNE_DIR/bench/finetune/eval/eval_holdout.json" \
    --eval-fixtures \
      "$ATTUNE_DIR/bench/finetune/eval/en-4spk-names-coach.json" \
      "$ATTUNE_DIR/bench/finetune/eval/da-team-sync-names.json" \
      "$ATTUNE_DIR/bench/finetune/eval/post_speaker_names_16.json" \
      "$ATTUNE_DIR/crates/attune-agents/tests/fixtures/sales-call.json" \
      "$ATTUNE_DIR/crates/attune-agents/tests/fixtures/gitlab-key-review.json"
  python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" push \
    --repo cfl4g/attune-finetune-data \
    --cache-dir "$WORK_DIR/cache_clean" \
    --message "Populate v3 synthetic EN+DA corpus and spot-checked prompt-hashed teacher cache"
fi

echo "=== Phase C1: Train Attune Lightning 4B v3 ==="
mkdir -p "$WORK_DIR/train_lightning" "$WORK_DIR/train_gemma"
python3 - "$WORK_DIR/cache/lightning" "$WORK_DIR/train_lightning" <<'PY'
import json, random, sys
from pathlib import Path

src = Path(sys.argv[1])
dst = Path(sys.argv[2])

all_recs = []
for name in (
    "live_speaker_names", "live_sentiment_stance", "live_sentiment_role",
    "live_coach", "live_alerts", "live_recall",
    "live_map_topic", "live_map_loop", "live_map_closes",
    "live_map_agenda", "live_map_outcomes", "live_map_name",
):
    p = src / f"{name}.jsonl"
    if not p.exists():
        continue
    recs = [json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip()]
    # Keep live_speaker_names and live_coach at 1x (do not duplicate or upweight) to avoid inflating wrong names / FP.
    all_recs.extend(recs)

prose_recs = []
for name in ("live_topic_prose_title", "live_topic_prose_title_and_summary", "live_topic_prose_summary"):
    p = src / f"{name}.jsonl"
    if p.exists():
        prose_recs.extend(json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip())

meetings = sorted({r["meeting_id"] for r in all_recs})
rng = random.Random(42)
rng.shuffle(meetings)
val_m = set(meetings[: max(1, int(round(len(meetings) * 0.12)))])
train = [r for r in all_recs if r["meeting_id"] not in val_m]
val = [r for r in all_recs if r["meeting_id"] in val_m]

(dst / "train.jsonl").write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in train) + "\n", encoding="utf-8")
(dst / "val.jsonl").write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in val) + "\n", encoding="utf-8")
(dst / "prose_train.jsonl").write_text(
    "\n".join(json.dumps(r, ensure_ascii=False) for r in prose_recs if r["meeting_id"] not in val_m) + "\n",
    encoding="utf-8",
)
print(f"Lightning split: train={len(train)}, val={len(val)}, prose={len(prose_recs)} ({len(meetings)} meetings)")
PY

PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True python3 -u "$ATTUNE_DIR/bench/decisions/finetune/train_lora.py" \
  --base-model h2oai/h2o-lightning-4b \
  --train "$WORK_DIR/train_lightning/train.jsonl" \
  --val "$WORK_DIR/train_lightning/val.jsonl" \
  --prose-train "$WORK_DIR/train_lightning/prose_train.jsonl" \
  --prose-weight 0.6 \
  --out-dir "$WORK_DIR/runs/lightning_v3" \
  --epochs 3 --batch-size "$LIGHTNING_BS" --grad-accum "$LIGHTNING_GA" --lr 1e-4 \
  --lora-r 16 --lora-alpha 32 --pos-weight 2.0 --max-length 3072 \
  --merge

python3 -u "$ATTUNE_DIR/bench/decisions/finetune/export_gguf.py" \
  --merged-hf "$WORK_DIR/runs/lightning_v3/merged_hf" \
  --ref-gguf "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/train_lightning/train.jsonl" \
  --quants Q4_K_M Q5_K_M \
  --name attune-lightning-4b-v3 \
  --out-dir "$WORK_DIR/gguf"

rm -rf "$WORK_DIR/runs/lightning_v3/merged_hf" "$WORK_DIR/gguf/attune-lightning-4b-v3-f16.gguf"

echo "=== Phase C2: Train Attune Gemma 4 E4B v3 ==="
python3 - "$WORK_DIR/cache/gemma_e4b" "$WORK_DIR/train_gemma" <<'PY'
import json, random, sys
from pathlib import Path

src = Path(sys.argv[1])
dst = Path(sys.argv[2])
all_recs = []
for p in sorted(src.glob("*.jsonl")):
    if p.name.endswith(".rejected.jsonl"):
        continue
    recs = [json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip()]
    mult = 2 if p.stem == "synthesis_speaker_names" else 1
    for _ in range(mult):
        all_recs.extend(recs)

meetings = sorted({r["meeting_id"] for r in all_recs})
rng = random.Random(42)
rng.shuffle(meetings)
val_m = set(meetings[: max(1, int(round(len(meetings) * 0.12)))])
train = [r for r in all_recs if r["meeting_id"] not in val_m]
val = [r for r in all_recs if r["meeting_id"] in val_m]

(dst / "train.jsonl").write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in train) + "\n", encoding="utf-8")
(dst / "val.jsonl").write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in val) + "\n", encoding="utf-8")
print(f"Gemma E4B split: train={len(train)}, val={len(val)} ({len(meetings)} meetings)")
PY

PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True python3 -u "$ATTUNE_DIR/bench/finetune/gemma_e4b/train_sft_lora.py" \
  --base-model google/gemma-4-E4B-it \
  --train "$WORK_DIR/train_gemma/train.jsonl" \
  --val "$WORK_DIR/train_gemma/val.jsonl" \
  --out-dir "$WORK_DIR/runs/gemma_e4b_v3" \
  --epochs 3 --batch-size "$GEMMA_BS" --grad-accum "$GEMMA_GA" --lr 1.2e-4 \
  --lora-r 16 --lora-alpha 32 --max-length 4096 \
  --merge

python3 -u "$ATTUNE_DIR/bench/finetune/common/gguf_export.py" \
  --merged-hf "$WORK_DIR/runs/gemma_e4b_v3/merged_hf" \
  --llama-cpp "$WORK_DIR/llama.cpp" \
  --llama-bin "$WORK_DIR/llama.cpp/build/bin" \
  --calib-jsonl "$WORK_DIR/train_gemma/train.jsonl" \
  --outtype bf16 --quants Q4_0 Q4_K_M \
  --name attune-gemma4-e4b-v3 \
  --out-dir "$WORK_DIR/gguf"

rm -rf "$WORK_DIR/runs/gemma_e4b_v3/merged_hf" "$WORK_DIR/gguf/attune-gemma4-e4b-v3-bf16.gguf"

echo "=== Quick Colab GPU smoke eval: stock vs v3 on en-sales-call ==="
python3 -u "$ATTUNE_DIR/bench/decisions/run.py" \
  --no-env-check --runs 1 --state map \
  --server "$WORK_DIR/llama.cpp/build/bin/llama-server" \
  --model "$WORK_DIR/gguf/h2o-lightning-4b-Q4_K_M.gguf" \
  --out "$WORK_DIR/eval/sales_lightning_stock.json" \
  "$ATTUNE_DIR/bench/decisions/suite/en-sales-call.json" || true

python3 -u "$ATTUNE_DIR/bench/decisions/run.py" \
  --no-env-check --runs 1 --state map \
  --server "$WORK_DIR/llama.cpp/build/bin/llama-server" \
  --model "$WORK_DIR/gguf/attune-lightning-4b-v3-Q4_K_M.gguf" \
  --out "$WORK_DIR/eval/sales_lightning_v3.json" \
  "$ATTUNE_DIR/bench/decisions/suite/en-sales-call.json" || true

ls -lh "$WORK_DIR/gguf/"
echo "PHASE_C_DONE"
