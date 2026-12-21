#!/usr/bin/env bash
# Runs the speaker engines of the capture and label comparisons over the
# quality meetings, each run a fresh process under /usr/bin/time, one after
# another, and keeps their raw output for bench/quality/speakers.py.
#
#   bench/quality/run_engines.sh <meetings dir> <out dir> [runs]
#
# A bridge until the speaker backends are in attune-diar: then
# `scripts/quality` runs them live (ATTUNE_QUALITY_DIARIZER) and this is not
# needed. The engines are the speaker bake-off's harness builds (branch
# mlh/attune-rs-diar-bakeoff, bench/diar/tcpp and bench/diar/swift/export.sh,
# which were not brought into main); paths from the environment:
#   TCPP_DIAR, SORTFORMER_MODEL   transcribe.cpp streaming Sortformer v2.1
#                                 (low latency, Metal): on the mix, and on
#                                 each track of a call
#   DIAR_BENCH                    the Swift Attune's live path (online
#                                 labels, re-runs, merges), on the mix
#   DIAR_BENCH_ONLINE             the same with re-runs switched off
#                                 (StreamingDiarizer.minimumPeriod = infinity
#                                 in the export), on the mix
# An engine whose variable is unset is skipped.
set -euo pipefail
meetings="$1"
out="$2"
runs="${3:-3}"
mkdir -p "$out"

timed() { # <output stem> <command...>
    local stem="$1"
    shift
    if [[ -s "$stem.json" ]]; then return; fi
    /usr/bin/time -l "$@" > "$stem.partial" 2> "$stem.time"
    mv "$stem.partial" "$stem.json"
}

for dir in "$meetings"/*/; do
    meeting="$(basename "$dir")"
    [[ -f "$dir/reference.tsv" ]] || continue
    mkdir -p "$out/$meeting"
    if [[ -f "$dir/system.wav" ]]; then
        inputs=(mixed microphone system)
    else
        inputs=(microphone)
    fi
    for run in $(seq "$runs"); do
        for input in "${inputs[@]}"; do
            if [[ -n "${TCPP_DIAR:-}" ]]; then
                echo "$meeting sortformer $input run $run" >&2
                timed "$out/$meeting/sortformer-$input-$run" \
                    "$TCPP_DIAR" sortformer-low "$SORTFORMER_MODEL" "$dir/$input.wav" metal
            fi
        done
        mix="${inputs[0]}"
        if [[ -n "${DIAR_BENCH:-}" ]]; then
            echo "$meeting fluid-rules run $run" >&2
            timed "$out/$meeting/fluid-rules-$mix-$run" "$DIAR_BENCH" live "$dir/$mix.wav"
        fi
        if [[ -n "${DIAR_BENCH_ONLINE:-}" ]]; then
            echo "$meeting fluid-online run $run" >&2
            timed "$out/$meeting/fluid-online-$mix-$run" "$DIAR_BENCH_ONLINE" live "$dir/$mix.wav"
        fi
    done
done
