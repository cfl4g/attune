#!/usr/bin/env bash
# Phase B on Colab GPU: Teacher labelling ONLY (stops before HF dataset push and training
# so samples can be spot-checked and secret/leak-scanned first!).
set -euo pipefail

export ATTUNE_DIR="${ATTUNE_DIR:-/content/attune-rs}"
export WORK_DIR="${WORK_DIR:-/content/work}"
mkdir -p "$WORK_DIR"/{gguf,runs,eval,cache/corpus,cache/gemma_e4b,cache/lightning,requests}

VRAM_MIB=$(nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits | head -n1 | tr -d ' ')
GPU_NAME=$(nvidia-smi --query-gpu=name --format=csv,noheader | head -n1)
echo "Phase B GPU: $GPU_NAME (${VRAM_MIB} MiB)"

# Teacher labelling MUST use Gemma 4 31B Q8_0 (30.39 GiB weights + ~1.9 GiB SWA/global Q8_0 KV at parallel=2
# + ~2.1 GiB compute = ~34.4 GiB -> fits A100-40GB with ~5.6 GiB headroom, and G4/H100/A100-80GB at parallel=4).
# Never silently downgrade published teacher labels to 26B-A4B or Q4 without explicit user opt-in.
if [ "${ALLOW_SMALL_TEACHER:-0}" != "1" ] && [ "$VRAM_MIB" -lt 38000 ]; then
  echo "ERROR: Phase B teacher labelling requires >= 38 GiB VRAM for google/gemma-4-31B-it@Q8_0 (found ${GPU_NAME} with ${VRAM_MIB} MiB)." >&2
  echo "Provision a G4, H100, or A100 (40/80 GB) GPU instead (or set ALLOW_SMALL_TEACHER=1 only with explicit approval)." >&2
  exit 2
fi

echo "=== Ensuring Python packages and patched llama.cpp (b12823) ==="
pip -q install -U transformers peft accelerate huggingface_hub gguf sentencepiece protobuf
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

TEACHER_REPO="${TEACHER_REPO:-ggml-org/gemma-4-31B-it-GGUF}"
TEACHER_FILE="${TEACHER_FILE:-gemma-4-31B-it-Q8_0.gguf}"
TEACHER_NAME="${TEACHER_NAME:-google/gemma-4-31B-it@Q8_0}"
TEACHER_PARALLEL="${TEACHER_PARALLEL:-4}"
if [ "$VRAM_MIB" -lt 70000 ]; then
  TEACHER_PARALLEL=2
fi
echo "$TEACHER_FILE" > "$WORK_DIR/teacher_file.txt"
echo "$TEACHER_NAME" > "$WORK_DIR/teacher_name.txt"
echo "$TEACHER_PARALLEL" > "$WORK_DIR/teacher_parallel.txt"

if [ ! -f "$WORK_DIR/gguf/$TEACHER_FILE" ]; then
  python3 - "$TEACHER_REPO" "$TEACHER_FILE" "$WORK_DIR/gguf" <<'PY'
import sys
from huggingface_hub import hf_hub_download
repo, fname, out_dir = sys.argv[1], sys.argv[2], sys.argv[3]
print(f"Downloading teacher {repo}/{fname}...", flush=True)
hf_hub_download(repo_id=repo, filename=fname, local_dir=out_dir)
PY
fi

if ! curl -sf http://127.0.0.1:8000/health >/dev/null; then
  pkill -9 llama-server || true
  sleep 1
  TEACHER_CTX=$((8192 * TEACHER_PARALLEL))
  # -lv 4 (LOG_LEVEL_TRACE) is required in llama.cpp b12823 so LLAMA_LOG_INFO lines
  # (including "offloaded X/Y layers to GPU") are emitted to teacher.log.
  "$WORK_DIR/llama.cpp/build/bin/llama-server" \
    -m "$WORK_DIR/gguf/$TEACHER_FILE" \
    --port 8000 -ngl 99 -c "$TEACHER_CTX" --parallel "$TEACHER_PARALLEL" --kv-unified --flash-attn on -ctk q8_0 -ctv q8_0 --jinja -lv 4 \
    > "$WORK_DIR/teacher.log" 2>&1 &
  for i in $(seq 1 90); do
    curl -sf http://127.0.0.1:8000/health >/dev/null && break
    sleep 2
  done
  curl -sf http://127.0.0.1:8000/health >/dev/null
  nvidia-smi --query-gpu=name,memory.used,memory.total --format=csv,noheader || true
  grep -E 'n_ctx_slot|kv_unified|offloaded .* layers to GPU' "$WORK_DIR/teacher.log" | head -n 10 || true
  # Verify 100% of model layers are offloaded to GPU (zero CPU fallback on 40 GB A100); fail fast otherwise.
  python3 - "$WORK_DIR/teacher.log" <<'PY'
import re, sys
from pathlib import Path
log = Path(sys.argv[1]).read_text(errors="replace")
m = re.findall(r"offloaded\s+(\d+)/(\d+)\s+layers to GPU", log)
if not m:
    print("ERROR: Could not confirm full GPU layer offload in teacher.log", file=sys.stderr)
    print("--- tail teacher.log ---", file=sys.stderr)
    print("\n".join(log.splitlines()[-40:]), file=sys.stderr)
    raise SystemExit(3)
off, tot = int(m[-1][0]), int(m[-1][1])
print(f"Verified GPU offload: {off}/{tot} layers on GPU")
if off != tot:
    print(f"ERROR: Partial GPU offload ({off}/{tot} layers); refusing CPU spillover", file=sys.stderr)
    raise SystemExit(3)
PY
fi

REQ_ALL="$WORK_DIR/requests/requests.jsonl"
test -f "$REQ_ALL"

echo "=== Attaching synthetic ground-truth guard metadata (provable under decode_verified) ==="
python3 - "$WORK_DIR/cache/corpus/meetings.jsonl" "$REQ_ALL" "$ATTUNE_DIR/bench/finetune" <<'PY'
import json, sys
from pathlib import Path

sys.path.insert(0, sys.argv[3])
from eval_suite import verify_speaker_evidence

meetings = {
    rec["id"]: rec
    for rec in (json.loads(l) for l in Path(sys.argv[1]).read_text(encoding="utf-8").splitlines() if l.strip())
}
req_path = Path(sys.argv[2])
out_lines = []
provable_kept = 0
provable_dropped = 0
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
        if rec.get("task") == "live_speaker_names":
            p_idx = meta.get("passage_index")
            passages = m.get("passages") or []
            if isinstance(p_idx, int) and 0 <= p_idx < len(passages):
                meta["passage_name_mentions"] = passages[p_idx].get("name_mentions") or []
        if rec.get("task") == "synthesis_speaker_names":
            raw_exp = m.get("expected_post_speakers") or {}
            passages = m.get("passages") or []
            provable = {}
            for lbl, nm in raw_exp.items():
                if any(verify_speaker_evidence(passages, str(p.get("text") or ""), lbl, nm) for p in passages):
                    provable[lbl] = nm
                    provable_kept += 1
                else:
                    provable_dropped += 1
            meta["expected_post_speakers"] = provable
        rec["meta"] = meta
    out_lines.append(json.dumps(rec, ensure_ascii=False))
req_path.write_text("\n".join(out_lines) + "\n", encoding="utf-8")
print(f"Enriched {len(out_lines)} requests (provable post speakers: kept={provable_kept}, unprovable_dropped={provable_dropped})")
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

cp "$ATTUNE_DIR/crates/attune-agents/prompt_manifest.json" "$WORK_DIR/cache/prompt_manifest.json"
cp "$ATTUNE_DIR/bench/finetune/eval/eval_holdout.json" "$WORK_DIR/cache/eval_holdout.json"

cat > "$WORK_DIR/cache/README.md" <<EOF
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

# Attune Fine-Tune Data (\`cfl4g/attune-finetune-data\`)

Public, strictly synthetic English and Danish meeting corpus and prompt-hashed
teacher outputs for Attune's local models (\`Attune Lightning 4B\` and
\`Attune Gemma 4 E4B\`).

- **Zero real private meetings & zero third-party redistribution:** Every
  transcript in \`corpus/\` is synthetically generated. Public evaluation
  datasets (AMI CC-BY-4.0, Folketinget Open Data, GitLab Key Review) are kept
  strictly for local evaluation and are never redistributed here.
- **Teacher model & license:** Generated and labeled with self-hosted
  \`${TEACHER_NAME}\` (upstream license: **Apache-2.0**,
  https://huggingface.co/google/gemma-4-31B-it).
- **Versioned by Rust prompt contracts:** Every cached teacher record carries
  \`prompt_sha256\` matching \`prompt_manifest.json\` exported from
  \`crates/attune-agents/examples/export-prompts.rs\`.
- **Leak-checked & scanned:** Verified against \`eval_holdout.json\` and scanned
  for secrets, local paths, and eval n-gram overlap before publishing.
EOF

echo "=== Cache status + reject summary ==="
python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" status \
  --manifest "$WORK_DIR/cache/prompt_manifest.json" \
  --cache-dir "$WORK_DIR/cache"

python3 - "$WORK_DIR/cache" <<'PY'
import json, sys
from pathlib import Path
root = Path(sys.argv[1])
print("\n=== Per-task cached vs rejected counts ===")
for sub in ("gemma_e4b", "lightning"):
    for p in sorted((root / sub).glob("*.jsonl")):
        if p.name.endswith(".rejected.jsonl"):
            continue
        ok = sum(1 for l in p.read_text(encoding="utf-8").splitlines() if l.strip())
        rej_p = p.with_suffix(".rejected.jsonl")
        rej = sum(1 for l in rej_p.read_text(encoding="utf-8").splitlines() if l.strip()) if rej_p.exists() else 0
        rate = (rej / (ok + rej) * 100.0) if (ok + rej) else 0.0
        print(f"  {sub}/{p.stem:<34} ok={ok:4d}  rejected={rej:4d}  reject_rate={rate:5.1f}%")
PY

echo "=== Scanning cache for secrets, local paths, and eval leaks ==="
python3 -u "$ATTUNE_DIR/bench/finetune/cache.py" scan \
  --cache-dir "$WORK_DIR/cache" \
  --holdout "$ATTUNE_DIR/bench/finetune/eval/eval_holdout.json" \
  --eval-fixtures \
    "$ATTUNE_DIR/bench/finetune/eval/en-4spk-names-coach.json" \
    "$ATTUNE_DIR/bench/finetune/eval/da-team-sync-names.json" \
    "$ATTUNE_DIR/bench/finetune/eval/post_speaker_names_16.json" \
    "$ATTUNE_DIR/crates/attune-agents/tests/fixtures/sales-call.json" \
    "$ATTUNE_DIR/crates/attune-agents/tests/fixtures/gitlab-key-review.json"

echo "=== Tarballing cache for local spot-check ==="
tar -czf "$WORK_DIR/cache_for_review.tar.gz" -C "$WORK_DIR" cache
ls -lh "$WORK_DIR/cache_for_review.tar.gz"
pkill -9 llama-server || true
echo "PHASE_B_DONE"
