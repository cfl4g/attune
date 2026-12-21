#!/usr/bin/env bash
# run_tcpp.sh MODELS_DIR MANIFEST RUNS_DIR NAME_PREFIX CONFIG...
# Runs each named transcribe.cpp configuration once, in order, through measure.sh.
# Configs (model files expected in MODELS_DIR):
#   whisperda-q8 | whisperda-bf16 | whisper-turbo | canary | parakeet-ultra | nemotron-offline
#                         offline final pass, library long-form
#   <same>+vad            offline, split at Silero pauses into <= 30 s chunks
#   nemotron-rR-fast      stream, att_context_right R, 80 ms feeds, as fast as possible
#   nemotron-rR-rt        stream, real-time pace, first 25 files
set -euo pipefail
models=$1 manifest=$2 out=$3 prefix=$4
shift 4
here=$(cd "$(dirname "$0")/.." && pwd)
bin=${TCPP_BENCH:-$here/tcpp-bench/target/release/tcpp-bench}
vad=$models/silero-vad-v6.2-F32.gguf
backend=${BACKEND:-auto}
file_for() {
  case $1 in
    whisperda-q8) echo "$models/whisper-large-v3-turbo-danish-Q8_0.gguf da" ;;
    whisperda-bf16) echo "$models/whisper-large-v3-turbo-danish-BF16.gguf da" ;;
    whisper-turbo) echo "$models/whisper-large-v3-turbo-Q8_0.gguf da" ;;
    canary) echo "$models/canary-1b-v2-Q8_0.gguf da" ;;
    parakeet-ultra) echo "$models/parakeet-ultra-Q8_0.gguf da" ;;
    nemotron*) echo "$models/nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf da-DK" ;;
    *) echo "unknown config $1" >&2; exit 2 ;;
  esac
}
for config in "$@"; do
  name=$prefix-$config
  base=${config%+vad}
  read -r model lang < <(file_for "$base")
  common=(--model "$model" --language "$lang" --manifest "$manifest" --out "$out/$name.jsonl" --backend "$backend" --label "$name")
  case $config in
    *-fast) r=${config#nemotron-r}; r=${r%-fast}
      "$here/scripts/measure.sh" "$out" "$name" -- "$bin" stream "${common[@]}" --att-right "$r" ;;
    *-rt) r=${config#nemotron-r}; r=${r%-rt}
      "$here/scripts/measure.sh" "$out" "$name" -- "$bin" stream "${common[@]}" --att-right "$r" --realtime --limit 25 ;;
    *+vad) "$here/scripts/measure.sh" "$out" "$name" -- "$bin" offline "${common[@]}" --vad "$vad" ;;
    *) "$here/scripts/measure.sh" "$out" "$name" -- "$bin" offline "${common[@]}" ;;
  esac
done
