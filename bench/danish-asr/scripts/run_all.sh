#!/usr/bin/env bash
# run_all.sh DATA_DIR MODELS_DIR RUNS_DIR [ROUNDS...]
# The full measurement plan, one run after another (never in parallel).
# Round 1 runs every configuration on FLEURS (word error rate for all);
# rounds 2 and 3 repeat the reference and the contenders for timing.
# Then the long FTSpeech debate (3 rounds) and Alvenir (1 round).
set -uo pipefail
data=$1 models=$2 runs=$3
shift 3
rounds=("$@"); [ ${#rounds[@]} -eq 0 ] && rounds=(1 2 3 ft1 ft2 ft3 alv)
s=$(cd "$(dirname "$0")" && pwd)
fleurs=$data/fleurs/manifest_onsets.jsonl
ft=$data/ftspeech/20191_M021.jsonl
alv=$data/alvenir/manifest.jsonl
for r in "${rounds[@]}"; do
  echo "== round $r $(date -u +%T)"
  case $r in
    1)
      o=$runs/r1; mkdir -p "$o"
      "$s/run_reference.sh" "$fleurs" "$o" fleurs whisper-final whisper-refine nemotron-fast nemotron-rt
      "$s/run_tcpp.sh" "$models" "$fleurs" "$o" fleurs whisperda-q8 whisperda-bf16 whisper-turbo canary \
        parakeet-ultra nemotron-offline nemotron-r13-fast nemotron-r6-fast nemotron-r3-fast nemotron-r0-fast \
        nemotron-r13-rt nemotron-r6-rt nemotron-r3-rt ;;
    2|3)
      o=$runs/r$r; mkdir -p "$o"
      "$s/run_tcpp.sh" "$models" "$fleurs" "$o" fleurs whisperda-q8 canary parakeet-ultra nemotron-offline \
        nemotron-r13-fast nemotron-r6-fast nemotron-r13-rt nemotron-r6-rt
      "$s/run_reference.sh" "$fleurs" "$o" fleurs whisper-final whisper-refine nemotron-fast nemotron-rt ;;
    ft*)
      o=$runs/$r; mkdir -p "$o"
      "$s/run_reference.sh" "$ft" "$o" ft whisper-final nemotron-fast
      "$s/run_tcpp.sh" "$models" "$ft" "$o" ft whisperda-q8 whisperda-q8+vad canary+vad parakeet-ultra \
        nemotron-offline nemotron-r13-fast nemotron-r6-fast ;;
    alv)
      o=$runs/alv; mkdir -p "$o"
      "$s/run_reference.sh" "$alv" "$o" alv whisper-final nemotron-fast
      "$s/run_tcpp.sh" "$models" "$alv" "$o" alv whisperda-q8 whisper-turbo canary parakeet-ultra \
        nemotron-offline nemotron-r13-fast nemotron-r6-fast ;;
  esac
done
echo "== done $(date -u +%T)"
