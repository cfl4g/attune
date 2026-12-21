#!/usr/bin/env bash
# measure.sh RUN_DIR NAME -- COMMAND...
#
# Runs COMMAND once and keeps, in RUN_DIR:
#   NAME.summary.json  the runner's summary line (its stdout)
#   NAME.time.txt      /usr/bin/time output: peak RSS and, on macOS, peak memory footprint
#   NAME.env.txt       start/end time and load average, so a noisy run can be spotted
# The runner's per-file JSONL goes wherever COMMAND's --out points.
set -euo pipefail
dir=$1 name=$2
shift 2
[ "$1" = "--" ] && shift
mkdir -p "$dir"
{
  echo "start $(date -u +%FT%TZ)"
  echo "load_start $(uptime | sed 's/.*load averages*: //')"
} > "$dir/$name.env.txt"
if [ "$(uname)" = Darwin ]; then
  /usr/bin/time -l "$@" > "$dir/$name.summary.json" 2> "$dir/$name.stderr.txt"
else
  /usr/bin/time -v "$@" > "$dir/$name.summary.json" 2> "$dir/$name.stderr.txt"
fi
grep -E "maximum resident set size|peak memory footprint|Maximum resident set size|Elapsed \(wall|real" \
  "$dir/$name.stderr.txt" > "$dir/$name.time.txt" || true
{
  echo "end $(date -u +%FT%TZ)"
  echo "load_end $(uptime | sed 's/.*load averages*: //')"
} >> "$dir/$name.env.txt"
tail -1 "$dir/$name.summary.json"
