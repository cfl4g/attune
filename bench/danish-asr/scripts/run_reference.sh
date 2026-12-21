#!/usr/bin/env bash
# run_reference.sh MANIFEST RUNS_DIR NAME_PREFIX MODE...
# Runs today's Swift Attune Danish path (attune-ref) once per MODE, in order:
#   whisper-final    Danish Whisper turbo final pass (WhisperKit, VAD chunking)
#   whisper-refine   the same model per utterance, as live refinement runs it
#   nemotron-fast    FluidAudio Nemotron live draft, 80 ms feeds, as fast as possible
#   nemotron-rt      the same at real-time pace, first 25 files
# Needs Attune's Core ML Whisper folder (ATTUNE_MODELS, default
# ~/Library/Application Support/Attune/Models); FluidAudio fetches its
# Nemotron da-DK 1120 ms variant on first use.
set -euo pipefail
manifest=$1 out=$2 prefix=$3
shift 3
here=$(cd "$(dirname "$0")/.." && pwd)
ref=$here/ref-swift/.build/release/attune-ref
models=${ATTUNE_MODELS:-$HOME/Library/Application Support/Attune/Models}
whisper=(--model-folder "$models/thorhojhus_whisper-large-v3-turbo-danish" --tokenizer-folder "$models")
for mode in "$@"; do
  name=$prefix-ref-$mode
  common=(--manifest "$manifest" --out "$out/$name.jsonl" --label "$name")
  case $mode in
    whisper-final) "$here/scripts/measure.sh" "$out" "$name" -- "$ref" whisper --mode final "${common[@]}" "${whisper[@]}" ;;
    whisper-refine) "$here/scripts/measure.sh" "$out" "$name" -- "$ref" whisper --mode refine "${common[@]}" "${whisper[@]}" ;;
    nemotron-fast) "$here/scripts/measure.sh" "$out" "$name" -- "$ref" nemotron "${common[@]}" ;;
    nemotron-rt) "$here/scripts/measure.sh" "$out" "$name" -- "$ref" nemotron --realtime --limit 25 "${common[@]}" ;;
    *) echo "unknown mode $mode" >&2; exit 2 ;;
  esac
done
