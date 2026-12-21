#!/usr/bin/env bash
# The name-change trace on one recording: which event changed a name that had
# been shown (crates/attune-quality/examples/name-trace.rs).
#
#   bench/quality/name_trace.sh <recording> [model:policy] [out]
#
# <recording> is a folder of bench/recordings (fetch.py), for example
# target/recordings/notsofar-32020. The pass is `attune-quality listen
# --capture mixed --pace burst --speakers <model:policy>` (default
# sortformer-low:stable): the real recognizer and speaker engine, every
# decision stamped with the audio time it was made at, so the pass is the
# same on any machine. Its events are kept in <out> (default
# target/name-trace/<recording>-<model>) and reused when the script runs
# again, so a change to the ledger is checked against the same events;
# delete <out> to listen again.
set -euo pipefail

recording="${1:?usage: name_trace.sh <recording> [model:policy] [out]}"
speakers="${2:-sortformer-low:stable}"
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
out="${3:-target/name-trace/$(basename "$recording")-${speakers%%:*}}"
mkdir -p "$out"

cargo build --locked --release -p attune-quality --bin attune-quality --example name-trace >&2
if [[ ! -f "$out/speakers-mixed.jsonl" ]]; then
    target/release/attune-quality listen "$recording" --capture mixed --pace burst \
        --speakers "$speakers" --out "$out" > "$out/stats.json"
else
    echo "reusing the events in $out" >&2
fi
target/release/examples/name-trace "$recording/reference.tsv" \
    "$out/speech-mixed.jsonl" "$out/speakers-mixed.jsonl" | tee "$out/trace.json"
