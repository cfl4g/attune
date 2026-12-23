#!/usr/bin/env bash
# Phase B on Colab GPU: Teacher labelling ONLY (stops before HF dataset push and training
# so samples can be spot-checked and secret/leak-scanned first!).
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
    "$ATTUNE_DIR/crates/attune-agents/tests/fixtures/sales-call.json" \
    "$ATTUNE_DIR/crates/attune-agents/tests/fixtures/gitlab-key-review.json"

echo "=== Tarballing cache for local spot-check ==="
tar -czf "$WORK_DIR/cache_for_review.tar.gz" -C "$WORK_DIR" cache
ls -lh "$WORK_DIR/cache_for_review.tar.gz"
pkill -9 llama-server || true
echo "PHASE_B_DONE"
