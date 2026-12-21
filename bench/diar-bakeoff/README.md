# The speaker-detection bake-off

The harness of the speaker-detection bake-off of 2026-11-08/09, which chose
transcribe.cpp's streaming Sortformer for Attune
([ADR 0006](../../docs/adr/0006-speaker-detection.md), "The speaker bake-off").
It ran these engines over the same meetings and scored them one way:

- **FluidAudio** on Core ML: a live path that re-runs over the meeting so far,
  relabels after a 15 s settle and proposes merges (`attune-live`), an offline
  final pass (`attune-final`), and FluidAudio's own Core ML Sortformer
  (`fluid-sortformer`), built inside an export of the earlier Swift app
  repository that held that pipeline;
- **transcribe.cpp Sortformer** at three latencies and **multitalker
  Parakeet** (`tcpp-*`);
- **sherpa-onnx** (pyannote segmentation 3.0 and a WeSpeaker embedding),
  offline and live over a sliding window with a running speaker memory
  (`sherpa-*`).

This is a record, not a gate. Its results were measured on 2026-11-08/09 on
the engines of those days and are summarised in ADR 0006; nothing here is
rerun by `scripts/check` and the numbers are not expected to reproduce on
today's engines. The shared speaker bench that grew out of it, which runs
Attune's own backends and label policies, is [`bench/diar`](../diar);
it started from copies of this harness's fixture generator, AMI excerpt and
scorer and has changed them since, so the bake-off keeps its own copies here.

No real meeting audio: the meetings are made up and spoken by macOS voices,
plus an excerpt of a public recorded meeting (AMI, CC BY 4.0). Fixtures,
models and runs are never committed.

## What it needs

- macOS with `say` and `afconvert` for the synthetic meetings; the FluidAudio
  configurations also need macOS and Xcode's Swift.
- A checkout of the earlier Swift app repository, read only:
  `make_meetings.py` imports its `Scripts/perf/synthetic-meeting.py`, and
  `swift/export.sh` builds the harness inside a `git archive` of it.
- Rust and CMake for `tcpp/`, a runner on the `transcribe-cpp` bindings at
  the revision Hex pinned then (its own `Cargo.lock`; not a workspace member).
- transcribe.cpp GGUF models: the Sortformer 4-speaker v2.1 file
  (`diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf`, the one
  `attune_asr::catalog` pins) and a multitalker Parakeet file.
- For sherpa-onnx: a Python with `sherpa-onnx`, `numpy` and `scipy`, and a
  models folder holding `sherpa-onnx-pyannote-segmentation-3-0/model.onnx`
  and `wespeaker_en_voxceleb_resnet34_LM.onnx`.
- The scorer and analysis need `numpy` and `scipy`; `/usr/bin/time` takes
  the CPU time and memory (`-l` on macOS, GNU `-v` on Linux).

## Run it

From the repository root:

```sh
# Fixtures: 5-minute meetings with 2, 4, 6 and 8 voices.
python3 -I bench/diar-bakeoff/make_meetings.py --attune <swift-app checkout> \
    --out <fixtures> --speakers 2 4 6 8 --minutes 5

# The real-speech fixture: AMI ES2004a Mix-Headset 300-600 s, with the
# word-aligned RTTM from pyannote/AMI-diarization-setup (only_words).
python3 -I bench/diar-bakeoff/ami_excerpt.py ES2004a.Mix-Headset.wav ES2004a.rttm 300 600 <fixtures>/ami-es2004a

# The runners.
(cd bench/diar-bakeoff/tcpp && cargo build --locked --release --features metal)   # no --features on Linux
bench/diar-bakeoff/swift/export.sh <swift-app checkout> <export dir>             # macOS

# Every configuration on every fixture, 3 runs each, one at a time, then
# the prefix probes (transcribe.cpp only).
python3 -I bench/diar-bakeoff/run_bakeoff.py --audio <fixtures> --runs <runs> \
    --tcpp bench/diar-bakeoff/tcpp/target/release/tcpp-diar \
    --attune-bench <export dir>/.build/release/diar-bench \
    --python <python with sherpa-onnx> --sherpa-models <models dir> \
    --sortformer <sortformer gguf> --multitalker <multitalker gguf> \
    --sherpa-offline-threshold 0.4 --sherpa-live-distance 0.15
python3 -I bench/diar-bakeoff/run_bakeoff.py ...the same... --probe

# Summary and tables.
python3 bench/diar-bakeoff/analyze.py <fixtures> <runs> > summary.json
python3 bench/diar-bakeoff/make_tables.py summary.json > tables.md
```

`run_bakeoff.py` keeps the runs already in `<runs>`, so a series resumes;
`--only` and `--fixtures` narrow it. Without `--attune-bench` (Linux) the
FluidAudio configurations are skipped; on Linux pass `--tcpp-backend cpu`.

The sherpa-onnx thresholds were picked on fixtures that are not scored, a
synthetic meeting with another seed and an excerpt of another AMI meeting:

```sh
python3 bench/diar-bakeoff/calibrate_sherpa.py <models dir> <calibration fixture>...
```

## The parts

| File | What it does |
| --- | --- |
| `make_meetings.py` | Synthetic meetings: `meeting.wav` (16 kHz mono) and `reference.tsv` |
| `ami_excerpt.py` | An AMI excerpt in the same layout |
| `tcpp/` | `tcpp-diar`: transcribe.cpp Sortformer or multitalker over one WAV, with `--cuts` for the prefix probe |
| `swift/` | `diar-bench`: the FluidAudio live path, final pass and Sortformer, built by `export.sh` |
| `sherpa_diar.py` | sherpa-onnx offline and live |
| `run_bakeoff.py` | Every configuration, timed under `/usr/bin/time` |
| `score.py` | Scores one run against `reference.tsv`; its docstring has the method |
| `analyze.py` | Quality from the first run, run-to-run agreement, median and range of cost, the prefix probes |
| `make_tables.py` | Markdown tables from `analyze.py`'s summary |
| `calibrate_sherpa.py` | The sherpa-onnx threshold sweep |
