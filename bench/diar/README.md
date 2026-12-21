# The speaker bench

The shared quality check for speaker detection. It runs any speaker backend
with any label policy (`attune-diar`'s `MODELS` and `POLICIES`) over the same
meetings, the way the live app runs them, then the final pass, and scores
both against the truth. It came from the speaker-detection bake-off: the same
fixtures, the same scorer and the same prefix probe, so its numbers compare
with the bake-off's.

It judges on real recordings: the public set in `bench/recordings` (36 recordings, two
to ten people, pinned by SHA-256; its README says which are a fair test of which
engine). The synthetic meetings spoken by macOS voices stay for checking the harness
itself, not for deciding anything about speakers. Nothing is committed but the scripts.

## Run it

```sh
# The real recordings (bench/recordings): target/recordings, about 1.7 GB.
uv run --no-project --with soundfile python -I bench/recordings/fetch.py --fetch

# The runner, then every model over every recording, one run each.
cargo build --locked --release -p attune-diar --example diar-bench
uv run --no-project --with numpy --with scipy python -I bench/diar/run.py \
    --fixtures target/recordings --out target/diar-runs \
    --models nemotron,sortformer-low --policies stable --repeats 1 \
    --cuts 30,60.3,90.7,121,150.5,181,210.2,241,270.9
```

Report the NOTSOFAR, AMI and AISHELL-4 rows as the verdict and the VoxConverse rows
apart: Nemotron trained on them. The set is 7.6 hours of audio, so a model over all of it
takes a while; a recording runs as fast as the engine does, not at real-time pace.

The synthetic meetings, for checking the harness (macOS `say`, `afconvert`), and the
older AMI excerpt:

```sh
python3 -I bench/diar/make_meetings.py --out /tmp/diar-fixtures --speakers 2 4 6 8 --minutes 5
python3 -I bench/diar/ami_excerpt.py ES2004a.Mix-Headset.wav ES2004a.rttm 300 600 /tmp/diar-fixtures/ami-es2004a
```

`nemotron` is the eight-voice checkpoint the app runs on a Mac, at its low-latency preset
(it has no preset for the CPU). `sortformer` is the four-voice one and picks its preset by
device (low latency with a GPU, high on the CPU); `sortformer-low` and `sortformer-high`
force one. On arm64 Linux with GCC, ggml's native
CPU detection fails to build; build the runner with
`TRANSCRIBE_CMAKE_ARGS="-DGGML_NATIVE=OFF -DGGML_CPU_ARM_ARCH=armv8.2-a+dotprod+fp16"`.

`run.py` prints one Markdown table, one row per fixture and configuration
(medians over the runs). Runs already in `--out` are kept, so a series
resumes; delete a configuration's files to run it again.

One run by hand:

```sh
target/release/examples/diar-bench --model one-voice --policy stable meeting.wav > run.json
python3 bench/diar/score.py reference.tsv run.json                      # live
python3 bench/diar/score.py reference.tsv run.json --which final-pass   # final pass
python3 bench/diar/probe.py run.json      # needs a run made with --cuts
python3 bench/diar/selftest.py /tmp/diar-fixtures/synth-4spk            # checks the scorer (synthetic)
```

The scorer needs numpy and scipy.

## What the columns mean

- **Agreement**: the share of speech, in 10 ms steps, where exactly one
  label shows and it is the right person. Labels map to people one to one,
  once per meeting. **Assigned** labels the gaps as the transcript does (the
  overlapping label, else the nearest), so it is what a reader sees.
- **Voices**: people with at least half of their speech right.
- **First label**: median seconds from speech to its first label, live.
  **Relabelled**: the share of speech whose label changed after it showed.
- **Probe**: the worst share of labels older than 2 s that differ between a
  run cut short and the whole run. Zero means a shown label never changed.
- **Final pass**: the model over the whole recording, aligned to the live
  speakers as the app's final pass does; where it hears one voice and the live
  path showed several, the live speakers, as the app keeps them
  (`finalPassKeptLive` in the runner's JSON).
- **Cost**: model load and warm-up, the live run, the final pass, process
  CPU, and memory (`/usr/bin/time`; peak footprint on macOS includes Core
  ML and GPU memory).

`score.py`'s docstring has the exact method.

## How the live run is timed

`diar-bench` plays the file in 10 ms packets through a `LiveDiarizer`, as
the session's speaker worker does, and waits for the engine after each
packet. Each change is placed at the audio time of its packet plus the time
the engine took, so results do not depend on how busy the machine is. A run
measures quality and the engine's own cost; the app's smoothness at meeting
pace is measured with `scripts/meeting-probe`.

## Adding a backend or a policy

Implement `attune_diar::SpeakerModel` (a backend) or
`attune_diar::LabelPolicy` (the label rules), add it by name to
`model_named` / `policy_named` and `MODELS` / `POLICIES` in
`crates/attune-diar/src/lib.rs`, and run the bench with `--models` or
`--policies` naming it.
