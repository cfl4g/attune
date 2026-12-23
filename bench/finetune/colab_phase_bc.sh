#!/usr/bin/env bash
# Phase B & C on Colab GPU (after Rust export-prompts requests are uploaded to /content/work/requests/requests.jsonl):
# 1. Fill teacher cache for all post-meeting Gemma 4 E4B tasks, live_topic_prose_*, and live Lightning tasks.
# 2. Push public Apache-2.0 synthetic dataset repo cfl4g/attune-finetune-data to Hugging Face.
# 3. Train Attune Lightning 4B v3 + export imatrix Q4_K_M & Q5_K_M GGUFs.
# 4. Train Attune Gemma 4 E4B v3 + export imatrix Q4_0 & Q4_K_M GGUFs.
set -euo pipefail

export ATTUNE_DIR="${ATTUNE_DIR:-/content/attune-rs}"
export WORK_DIR="${WORK_DIR:-/content/work}"
TEACHER_FILE=$(cat "$WORK_DIR/teacher_file.txt")
TEACHER_NAME=$(cat "$WORK_DIR/teacher_name.txt")
TEACHER_PARALLEL=$(cat "$WORK_DIR/teacher_parallel.txt")

if ! curl -sf http://127.0.0.1:8000/health >/dev/null; then
  pkill -9 llama-server || true
  sleep 1
  "$WORK_DIR/llama.cpp/build/bin/llama-server" \
    -m "$WORK_DIR/gguf/$TEACHER_FILE" \
    --port 8000 -ngl 99 -c 16384 --parallel "$TEACHER_PARALLEL" --flash-attn on --jinja \
    > "$WORK_DIR/teacher.log" 2>&1 &
  for i in $(seq 1 90); do
    curl -sf http://127.0.0.1:8000/health >/dev/null && break
    sleep 2
  done
fi

REQ_ALL="$WORK_DIR/requests/requests.jsonl"
test -f "$REQ_ALL"

echo "=== Attaching synthetic ground-truth guard metadata for zero-noise validation ==="
python3 - "$WORK_DIR/cache/corpus/meetings.jsonl" "$REQ_ALL" <<'PY'
import json, sys
from pathlib import Path

meetings = {
    rec["id"]: rec
    for rec in (json.loads(l) for l in Path(sys.argv[1]).read_text(encoding="utf-8").splitlines() if l.strip())
}
req_path = Path(sys.argv[2])
out_lines = []
for line in req_path.read_text(encoding="utf-8").splitlines():
    if not line.strip():
        continue
    rec = json.loads(line)
    m = meetings.get(rec.get("meeting_id"))
    if m is not None:
        meta = dict(rec.get("meta") or {})
        meta.setdefault("speakers", m.get("speakers") or {})
        meta.setdefault("third_party_names", m.get("third_party_names") or [])
        meta.setdefault("you_name", m.get("you_name") or "")
        if rec.get("task") == "synthesis_speaker_names":
            meta["expected_post_speakers"] = m.get("expected_post_speakers")
        rec["meta"] = meta
    out_lines.append(json.dumps(rec, ensure_ascii=False))
req_path.write_text("\n".join(out_lines) + "\n", encoding="utf-8")
print(f"Enriched {len(out_lines)} requests with corpus validation metadata")
PY

echo "=== Phase B1: Fill Gemma 4 E4B post-meeting teacher cache ==="
for task in synthesis_speaker_names synthesis_outcomes synthesis_summary_standard synthesis_summary_brief synthesis_summary_detailed synthesis_summary_custom synthesis_title synthesis_parts_merge map_meeting; do
  echo "--- Filling chat task: $task ---"
  EXTRA_FLAG=""
  if [[ "$task" == "synthesis_speaker_names" || "$task" == "synthesis_outcomes" || "$task" == "synthesis_parts_merge" ]]; then
    EXTRA_FLAG="--teacher-thinking"
  fi
  python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" fill-chat \
    --requests "$REQ_ALL" \
    --task-filter "$task" \
    --cache-file "$WORK_DIR/cache/gemma_e4b/${task}.jsonl" \
    --base-url http://127.0.0.1:8000/v1 \
    --model teacher \
    --teacher-name "$TEACHER_NAME" \
    --workers "$TEACHER_PARALLEL" \
    $EXTRA_FLAG
done

echo "=== Phase B2: Fill live_topic_prose_* teacher cache ==="
for task in live_topic_prose_title live_topic_prose_title_and_summary live_topic_prose_summary; do
  echo "--- Filling chat task: $task ---"
  python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" fill-chat \
    --requests "$REQ_ALL" \
    --task-filter "$task" \
    --cache-file "$WORK_DIR/cache/lightning/${task}.jsonl" \
    --base-url http://127.0.0.1:8000/v1 \
    --model teacher \
    --teacher-name "$TEACHER_NAME" \
    --workers "$TEACHER_PARALLEL"
done

echo "=== Phase B3: Fill Lightning /v1/systemone decision teacher cache ==="
for task in live_speaker_names live_sentiment_stance live_sentiment_role live_coach live_alerts live_recall live_map_topic live_map_loop live_map_closes live_map_agenda live_map_outcomes live_map_name; do
  echo "--- Filling decision task: $task ---"
  python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" fill-decision \
    --requests "$REQ_ALL" \
    --task-filter "$task" \
    --cache-file "$WORK_DIR/cache/lightning/${task}.jsonl" \
    --base-url http://127.0.0.1:8000/v1 \
    --model teacher \
    --teacher-name "$TEACHER_NAME" \
    --workers "$TEACHER_PARALLEL"
done

echo "=== Cache status summary ==="
cp "$ATTUNE_DIR/crates/attune-agents/prompt_manifest.json" "$WORK_DIR/cache/prompt_manifest.json"
cp "$ATTUNE_DIR/bench/finetune/eval/eval_holdout.json" "$WORK_DIR/cache/eval_holdout.json"
python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" status \
  --manifest "$WORK_DIR/cache/prompt_manifest.json" \
  --cache-dir "$WORK_DIR/cache"

cat > "$WORK_DIR/cache/README.md" <<'EOF'
---
license: apache-2.0
language:
- en
- da
task_categories:
- text-generation
- text-classification
tags:
- attune
- meetings
- synthetic
- distillation
---

# Attune Fine-Tune Data (`cfl4g/attune-finetune-data`)

Public, strictly synthetic English and Danish meeting corpus and prompt-hashed
teacher outputs for Attune's local models (`Attune Lightning 4B` and
`Attune Gemma 4 E4B`).

- **Zero real private meetings & zero third-party redistribution:** Every
  transcript in `corpus/` is synthetically generated; public corpora (AMI
  CC-BY-4.0, Folketinget Open Data, GitLab Key Review) are kept strictly for
  local evaluation and are not redistributed here.
- **Permissively licensed teachers only:** Generated and labeled with
  Apache-2.0 open-weight Gemma 4 models.
- **Versioned by Rust prompt contracts:** Every cached teacher record carries
  `prompt_sha256` matching `prompt_manifest.json` exported from
  `attune-agents --example export-prompts`.
- **Leak-checked:** Held-out eval IDs and transcript hashes in
  `eval_holdout.json` are excluded before caching and training.
EOF

echo "=== Pushing public Apache-2.0 cache to HF cfl4g/attune-finetune-data ==="
if [ -n "${HF_TOKEN:-}" ]; then
  python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" push \
    --repo cfl4g/attune-finetune-data \
    --cache-dir "$WORK_DIR/cache" \
    --message "Populate v3 EN+DA synthetic corpus and prompt-hashed teacher cache"
else
  echo "[warn] HF_TOKEN not set; skipping HF dataset push"
fi

echo "=== Stopping teacher server to free VRAM for LoRA training ==="
pkill -9 llama-server || true
sleep 2
nvidia-smi --query-gpu=memory.used,memory.free --format=csv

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
    mult = 2 if name in ("live_speaker_names", "live_coach") else 1
    for _ in range(mult):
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
  --epochs 3 --batch-size 4 --grad-accum 8 --lr 1e-4 \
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
  --epochs 3 --batch-size 2 --grad-accum 8 --lr 1.2e-4 \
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
echo "PHASE_BC_DONE"
