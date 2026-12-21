#!/usr/bin/env bash
# Captures frozen per-passage decision suites from answer-keyed meeting files.
#
#   bench/decisions/capture.sh [--out-dir DIR] [--state history|map] [MEETING.json ...]
#
# With no meeting files given, recaptures the synthetic sales call into
# bench/decisions/suite/en-sales-call.json. Pass extra keyed meeting files
# (such as AMI IS1009a and Folketinget L 39) with --out-dir target/decision-suite
# so external corpora stay out of git.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
out_dir="$root/bench/decisions/suite"
state_flag="--state=history"
meetings=()

while [[ $# -gt 0 ]]; do
    case "$1" in
        --out-dir)
            out_dir="$2"
            shift 2
            ;;
        --out-dir=*)
            out_dir="${1#*=}"
            shift
            ;;
        --state)
            state_flag="--state=$2"
            shift 2
            ;;
        --state=*)
            state_flag="$1"
            shift
            ;;
        -h|--help)
            sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            meetings+=("$1")
            shift
            ;;
    esac
done

if [[ ${#meetings[@]} -eq 0 ]]; then
    meetings=("$root/crates/attune-agents/tests/fixtures/sales-call.json")
fi

mkdir -p "$out_dir"
cargo build --locked -p attune-agents --example capture-decisions

bin="$root/target/debug/examples/capture-decisions"
for meeting in "${meetings[@]}"; do
    id=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["id"])' "$meeting")
    out="$out_dir/$id.json"
    "$bin" "$meeting" "$state_flag" --out="$out"
    printf 'captured %s -> %s\n' "$meeting" "$out"
done
