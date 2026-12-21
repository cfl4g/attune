#!/usr/bin/env bash
# linux_check.sh DATA_DIR MODELS_DIR OUT_DIR [N]
# Builds tcpp-bench on Linux (Docker, rust:1.90-slim-trixie, CPU backend: no
# Metal feature) and runs the recommended models on the first N FLEURS files:
# the Danish Whisper fine-tune offline and Nemotron streaming at R=6 and R=13.
# Docker on macOS (colima) shares only $HOME, so inputs are staged in a
# temporary directory under this checkout (git-ignored) and removed after.
set -euo pipefail
data=$1 models=$2 out=$3 n=${4:-50}
here=$(cd "$(dirname "$0")/.." && pwd)
stage=$here/.linux-stage
rm -rf "$stage"; mkdir -p "$stage/wav" "$stage/out"
trap 'rm -rf "$stage"' EXIT
cp "$models/whisper-large-v3-turbo-danish-Q8_0.gguf" "$models/nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf" "$stage/"
head -n "$n" "$data/fleurs/manifest_onsets.jsonl" | python3 -I -c '
import json, shutil, sys
stage = sys.argv[1]
for line in sys.stdin:
    row = json.loads(line)
    name = row["wav"].rsplit("/", 1)[1]
    shutil.copy(row["wav"], f"{stage}/wav/{name}")
    row["wav"] = f"/stage/wav/{name}"
    print(json.dumps(row, ensure_ascii=False))
' "$stage" > "$stage/manifest.jsonl"
docker run --rm \
  -v "$here/tcpp-bench:/src:ro" -v "$stage:/stage" \
  -v "$HOME/.cargo/git:/usr/local/cargo/git" -v "$HOME/.cargo/registry:/usr/local/cargo/registry" \
  rust:1.90-slim-trixie bash -c '
    set -e
    apt-get update -qq >/dev/null && apt-get install -y -qq cmake g++ git time >/dev/null 2>&1
    uname -srm > /stage/out/uname.txt; nproc >> /stage/out/uname.txt
    cp -r /src /build && cd /build && rm -rf target
    CARGO_TARGET_DIR=/target cargo build --release --no-default-features 2>&1 | tail -2
    b=/target/release/tcpp-bench
    /usr/bin/time -v $b offline --backend cpu --model /stage/whisper-large-v3-turbo-danish-Q8_0.gguf --language da \
      --manifest /stage/manifest.jsonl --out /stage/out/linux-whisperda-q8.jsonl > /stage/out/linux-whisperda-q8.summary.json 2> /stage/out/linux-whisperda-q8.stderr.txt
    for r in 13 6; do
      /usr/bin/time -v $b stream --backend cpu --att-right $r --model /stage/nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf --language da-DK \
        --manifest /stage/manifest.jsonl --out /stage/out/linux-nemotron-r$r.jsonl > /stage/out/linux-nemotron-r$r.summary.json 2> /stage/out/linux-nemotron-r$r.stderr.txt
    done
  '
mkdir -p "$out"; cp "$stage"/out/* "$out/"
