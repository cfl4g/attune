# Quality check helpers

The quality check itself is `crates/attune-quality` and `scripts/quality`. These scripts
make its meetings and its speaker events, and run its two real-recording checks.
Synthetic or public-dataset audio only.

Speaker work is judged on the real recordings in `bench/recordings` (which of them are a
fair test of which engine is in its README), at burst pace, with the app's speakers:

```sh
uv run --no-project --with soundfile python -I bench/recordings/fetch.py --fetch
ATTUNE_QUALITY_MEETINGS=target/recordings ATTUNE_QUALITY_PACE=burst \
    ATTUNE_QUALITY_DIARIZER=nemotron:stable scripts/quality 1
```

The synthetic meetings below stay the default of `scripts/quality` and check the
pipeline's speed at real-time pace; they do not decide anything about speakers.

## Keeping up beside the recognizers

```sh
python3 -I bench/quality/beside.py                              # the engines Automatic picks here
python3 -I bench/quality/beside.py --speakers sortformer:stable  # another speaker model
```

The engines are Automatic's for an English meeting: Parakeet Unified on each track and,
by default, Nemotron 3 on a Mac (the four-voice Sortformer elsewhere).

One process as the app runs a call: the real capture plays the `beside` pair (a public
AMI headset as the microphone, an independent seven-person NOTSOFAR meeting as the
system audio) at real-time pace into a recognizer per track and the app's speaker
worker. It prints the packets lost (any loss fails), each engine's longest lag behind
the audio, CPU seconds per audio minute, peak memory, the load average and whether the
keyboard and pointer stayed idle. One run, nothing else busy, report the load.

## Which event changed a shown name

```sh
bench/quality/name_trace.sh target/recordings/notsofar-32020                    # Sortformer
bench/quality/name_trace.sh target/recordings/notsofar-32020 nemotron:stable
```

Listens to one recording at burst pace, keeps the events, and replays them through the
real ledger with `examples/name-trace.rs`: every word whose text and times stayed but
whose speaker changed, with the event that changed it, and the scorer's relabelled
frames by the kind of event. Run again, it reuses the events, so a change to the ledger
is checked against the same pass. On NOTSOFAR MTG_32020 with Sortformer it showed issue
#64 (three shown words moving to another person on one speaker event); since the fix no
shown word moves there, and the frames that change follow one new word.

## The files

| File | What |
| --- | --- |
| `make_meetings.py` | The synthetic meetings (macOS `say`): `synth-2/4/6/8spk` (the speaker bake-off's, byte for byte), `room-3/4/5spk` (several people on one microphone), `call-2/3/4/5spk` (one local person on the microphone, the rest on the system audio, with speaker bleed into the microphone). |
| `ami_excerpt.py` | An AMI meeting excerpt (CC BY 4.0) with its manual word annotations as the reference. The bake-off's: ES2004a, 300 to 600 s. |
| `run_engines.sh` | Runs the speaker engines over the meetings, three runs each under `/usr/bin/time`: transcribe.cpp Sortformer (low latency, Metal) on the mix and on each track of a call, and FluidAudio's live path with and without its re-runs. The engines are the speaker bake-off's builds (`bench/diar`). |
| `speakers.py` | Turns those runs into recorded speaker event files for `attune-quality score`, with each run's cost. |
| `beside.py` | The beside-the-recognizers workload, above. |
| `name_trace.sh` | The name-change trace, above. |
| `summary.py` | Scores every run with each configuration and writes `scores.jsonl` and `summary.md`; `scripts/quality` calls it. The summary opens with how many meetings of each kind (synthetic calls and rooms, and each corpus of the real recordings) meet each agreed target (`TARGETS`); FluidAudio with its label rules is a reference line, not the pass mark. |

The configurations, in the order the summary lists them:

- `app`: what the app does, run live in the same pass when `scripts/quality` has
  `ATTUNE_QUALITY_DIARIZER=sortformer-low:stable`. A call's two tracks go through the app's
  speaker worker: "You" on the microphone and Sortformer on the system audio from the
  start. A room's microphone goes through Sortformer.
- `lead`: the quality report's lead on recorded Sortformer labels: on a call the
  microphone is "You" from the start and Sortformer labels the system audio; in a room
  Sortformer labels the microphone.
- `mixed/sortformer`, `tracks/sortformer×2`: Sortformer on the mixed stream, or on each
  track of a call.
- `mixed/fluid-rules`, `mixed/fluid-online`: FluidAudio on Core ML with and without its
  label rules (re-runs over the meeting so far, relabelling after 15 s, merges).
- `mixed/app-speakers`: the live diarizer over the mixed stream.

Every configuration goes through the app's transcript (`attune_core::tracks`): a word
shows its label once its speaker engine has reached it, and on a call a microphone word
over the other side waits for the echo check.
