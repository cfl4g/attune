#!/usr/bin/env bash
# Phase A on Colab GPU:
# 1. Install Python deps & build patched llama.cpp (b12823) with CUDA.
# 2. Download the best Apache-2.0 Gemma 4 teacher for the attached GPU VRAM,
#    plus stock h2o-lightning-4b and stock gemma-4-E4B GGUFs.
# 3. Generate 64 synthetic EN+DA canonical meetings (build_corpus_v3.py) into
#    /content/work/cache/corpus/meetings.jsonl.
set -euo pipefail

export ATTUNE_DIR="${ATTUNE_DIR:-/content/attune-rs}"
export WORK_DIR="${WORK_DIR:-/content/work}"
mkdir -p "$WORK_DIR"/{gguf,runs,eval,cache/corpus,cache/gemma_e4b,cache/lightning,requests}

echo "=== GPU info ==="
VRAM_MIB=$(nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits | head -n1 | tr -d ' ')
GPU_NAME=$(nvidia-smi --query-gpu=name --format=csv,noheader | head -n1)
echo "GPU: $GPU_NAME (${VRAM_MIB} MiB)"

echo "=== Installing Python packages ==="
pip -q install -U transformers peft accelerate huggingface_hub gguf sentencepiece protobuf

echo "=== Building patched llama.cpp (b12823) with CUDA ==="
cd "$WORK_DIR"
LLAMA_COMMIT=3ab385146cad1a374dadc40e042dcc50edceb046
if [ ! -d llama.cpp ]; then
  curl -fsSL "https://github.com/ggml-org/llama.cpp/archive/${LLAMA_COMMIT}.tar.gz" -o llama.tar.gz
  mkdir llama.cpp && tar -xzf llama.tar.gz --strip-components=1 -C llama.cpp
  for p in "$ATTUNE_DIR"/vendor/patches/llama.cpp/*.patch; do
    if [ -f "$p" ]; then
      echo "Applying patch: $(basename "$p")"
      patch -d llama.cpp -p1 < "$p"
    fi
  done
fi

if [ ! -x "$WORK_DIR/llama.cpp/build/bin/llama-server" ]; then
  cmake -S llama.cpp -B llama.cpp/build \
    -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native \
    -DLLAMA_BUILD_SERVER=ON -DLLAMA_BUILD_TOOLS=ON \
    -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF
  cmake --build llama.cpp/build --target llama-server llama-quantize llama-imatrix -j "$(nproc)"
fi

echo "=== Selecting Apache-2.0 teacher for ${VRAM_MIB} MiB VRAM ==="
if [ "$VRAM_MIB" -ge 70000 ]; then
  TEACHER_REPO="ggml-org/gemma-4-31B-it-GGUF"
  TEACHER_FILE="gemma-4-31B-it-Q8_0.gguf"
  TEACHER_NAME="google/gemma-4-31B-it@Q8_0"
  TEACHER_PARALLEL=4
elif [ "$VRAM_MIB" -ge 36000 ]; then
  TEACHER_REPO="ggml-org/gemma-4-31B-it-GGUF"
  TEACHER_FILE="gemma-4-31B-it-Q4_K_M.gguf"
  TEACHER_NAME="google/gemma-4-31B-it@Q4_K_M"
  TEACHER_PARALLEL=2
else
  TEACHER_REPO="google/gemma-4-26B-A4B-it-qat-q4_0-gguf"
  TEACHER_FILE="gemma-4-26B_q4_0-it.gguf"
  TEACHER_NAME="google/gemma-4-26B-A4B-it@Q4_0"
  TEACHER_PARALLEL=2
fi

echo "$TEACHER_FILE" > "$WORK_DIR/teacher_file.txt"
echo "$TEACHER_NAME" > "$WORK_DIR/teacher_name.txt"
echo "$TEACHER_PARALLEL" > "$WORK_DIR/teacher_parallel.txt"
echo "Selected teacher: $TEACHER_NAME ($TEACHER_REPO / $TEACHER_FILE, parallel=$TEACHER_PARALLEL)"

python3 - "$TEACHER_REPO" "$TEACHER_FILE" "$WORK_DIR/gguf" <<'PY'
import sys
from huggingface_hub import hf_hub_download

repo, fname, out_dir = sys.argv[1], sys.argv[2], sys.argv[3]
print(f"Downloading teacher {repo}/{fname}...", flush=True)
hf_hub_download(repo_id=repo, filename=fname, local_dir=out_dir)

print("Downloading stock h2o-lightning-4b-Q4_K_M.gguf...", flush=True)
hf_hub_download(
    repo_id="h2oai/h2o-lightning-4b-gguf",
    filename="h2o-lightning-4b-Q4_K_M.gguf",
    revision="61f8d8b7a8c2d84426d0d143ca187f65d235934b",
    local_dir=out_dir,
)

print("Downloading stock gemma-4-E4B_q4_0-it.gguf...", flush=True)
hf_hub_download(
    repo_id="google/gemma-4-E4B-it-qat-q4_0-gguf",
    filename="gemma-4-E4B_q4_0-it.gguf",
    revision="4b4a2c1d584be7264f87aac328a1bc739ce81b6c",
    local_dir=out_dir,
)
PY

echo "=== Starting teacher llama-server ==="
pkill -9 llama-server || true
sleep 1
TEACHER_CTX=$((8192 * TEACHER_PARALLEL))
"$WORK_DIR/llama.cpp/build/bin/llama-server" \
  -m "$WORK_DIR/gguf/$TEACHER_FILE" \
  --port 8000 -ngl 99 -c "$TEACHER_CTX" --parallel "$TEACHER_PARALLEL" --kv-unified --flash-attn on -ctk q8_0 -ctv q8_0 --jinja \
  > "$WORK_DIR/teacher.log" 2>&1 &

for i in $(seq 1 90); do
  if curl -sf http://127.0.0.1:8000/health >/dev/null; then
    echo "Teacher server ready!"
    grep -E 'n_ctx_slot|kv_unified' "$WORK_DIR/teacher.log" | head -n 5 || true
    break
  fi
  sleep 2
done
curl -sf http://127.0.0.1:8000/health >/dev/null

echo "=== Generating ${CORPUS_COUNT:-112} canonical EN+DA v3 meetings ==="
python3 -u "$ATTUNE_DIR/bench/finetune/build_corpus_v3.py" \
  --base-url http://127.0.0.1:8000/v1 \
  --model teacher \
  --count "${CORPUS_COUNT:-112}" \
  --workers "$TEACHER_PARALLEL" \
  --out "$WORK_DIR/cache/corpus/meetings.jsonl"

echo "=== Checking zero holdout leaks ==="
python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" check-leaks \
  --corpus "$WORK_DIR/cache/corpus/meetings.jsonl" \
  --holdout "$ATTUNE_DIR/bench/finetune/eval/eval_holdout.json"

echo "PHASE_A_DONE"
