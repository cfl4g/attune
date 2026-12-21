# Danish speech-to-text benchmark

Compares Danish transcription for Attune: transcribe.cpp models (the engine Hex uses, at the revision Hex pinned then) against a reference Danish path (FluidAudio Nemotron live draft, WhisperKit with a Danish Whisper fine-tune for refinement and the final pass).

This is a record, not a gate. It ran on 2026-11-08/09 and its conclusions are in [ADR 0005](../../docs/adr/0005-danish-models.md) and [`docs/danish.md`](../../docs/danish.md); nothing here runs in `scripts/check`, and the numbers in `results/` are not expected to reproduce on today's engines. `tcpp-bench` keeps its own `Cargo.lock` and is not a workspace member.

Public audio only: FLEURS da_dk test, the Alvenir Danish eval set, and one Folketinget debate from FT Speech. No meeting recordings.

`results/summary.json` holds every measured run (word error rate, speed, delay to first words, load time, memory, machine load at start). `results/linux/` and `results/diag/` hold the Linux check and the real-time diagnosis.

## Parts

| Path | What it does |
| --- | --- |
| `tcpp-bench/` | Rust runner on the `transcribe-cpp` bindings: `offline` (final pass, optional Silero VAD chunking, `--timestamps none\|segment`), `stream` (80 ms feeds, `--att-right` for Nemotron's latency setting, `--realtime` pacing, per-feed timing), `onsets` (Silero speech onsets) |
| `ref-swift/` | Swift runner with FluidAudio 0.15.7 and WhisperKit 1.1.0 and the reference path's settings: `nemotron` (live draft), `whisper --mode final\|refine` |
| `scripts/prep_fleurs.py`, `prep_alvenir.py`, `prep_ftspeech.py` | Build manifests (JSONL: `id`, `wav`, `text`, `seconds`) and 16 kHz mono WAV files |
| `scripts/score.py` | WER and CER with the one normalization used for everything |
| `scripts/drift.py` | Counts transcripts with Swedish, Norwegian or German words |
| `scripts/measure.sh` | Runs one command under `/usr/bin/time` and keeps its summary, memory and machine load |
| `scripts/run_tcpp.sh`, `run_reference.sh`, `run_all.sh` | One configuration per run, one run after another |
| `scripts/aggregate.py` | Collects all runs into `results/summary.json` |
| `scripts/linux_check.sh` | Builds and runs `tcpp-bench` in a Linux container (CPU backend) |

## Reproduce

Run the commands below from `bench/danish-asr/`. Needs: Rust, CMake, `uv`, `ffmpeg`, Xcode command line tools (for `ref-swift`), Docker (Linux check), about 8 GB of disk.

```sh
# Models (transcribe.cpp GGUF from handy-computer on Hugging Face)
#   nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf, canary-1b-v2-Q8_0.gguf, parakeet-ultra-Q8_0.gguf,
#   whisper-large-v3-turbo-Q8_0.gguf, silero-vad-v6.2-F32.gguf
# The Danish fine-tune, converted with transcribe.cpp at 2778ae4:
uv run --project scripts/envs/whisper scripts/convert-whisper.py \
  thorhojhus/whisper-large-v3-turbo-danish --revision 297b4dddc9c897d7bad0da947649856ff207c5a1 \
  whisper-large-v3-turbo-danish-BF16.gguf --variant whisper-large-v3-turbo   # run inside a transcribe.cpp checkout
build/bin/transcribe-quantize whisper-large-v3-turbo-danish-BF16.gguf whisper-large-v3-turbo-danish-Q8_0.gguf --quant Q8_0
#   expected sha256 of the Q8_0 file: 4b216b8e1bf6738b5c67ff5ebd68d712ce36604d70199d493981f10a578e48ac

# Data
uv run scripts/prep_fleurs.py test.tsv test.tar.gz DATA/fleurs          # google/fleurs data/da_dk/
tcpp-bench/target/release/tcpp-bench onsets --vad MODELS/silero-vad-v6.2-F32.gguf \
  --manifest DATA/fleurs/manifest.jsonl --out DATA/fleurs/manifest_onsets.jsonl
uv run scripts/prep_alvenir.py wiki-test.parquet DATA/alvenir 3          # Alvenir/alvenir_asr_da_eval wiki/
uv run scripts/prep_ftspeech.py scan DATA/ftspeech && uv run scripts/prep_ftspeech.py build DATA/ftspeech 20191_M021 20

# Build and run
(cd tcpp-bench && cargo build --locked --release) && (cd ref-swift && swift build -c release)
scripts/run_all.sh DATA MODELS RUNS              # about 7 hours on an M5, one run at a time
uv run scripts/aggregate.py RUNS DATA/fleurs/manifest.jsonl DATA/ftspeech/20191_M021.jsonl DATA/alvenir/manifest.jsonl
```

The reference runner builds from its own packages and settings. It reads a Core ML Danish Whisper fine-tune from `~/Library/Application Support/Attune/Models` (set `ATTUNE_MODELS` to change it); FluidAudio downloads its Nemotron variant on first use.
