# 0005. Danish: Nemotron live, stock Whisper turbo for refinement and the final pass

**In plain English.** Attune transcribes Danish with transcribe.cpp, the engine it
already uses for English, on every system. Live words come from Nemotron, streamed in
560 ms chunks. They appear about 0.6 s sooner than Nemotron on FluidAudio at 1,120 ms and
make slightly fewer errors. The transcript that is kept comes from OpenAI's stock Whisper large-v3
turbo, which Hex already ships. On Alvenir, the one test set no model here trained on, it
gets 11.4 % of words wrong, inside the 12 % target. On FLEURS (13.8 %) and a parliament
debate (16.2 %) it misses the target. A Danish fine-tune of the same
model makes fewer errors (7.7 % on Alvenir, through the same code), but nobody hosts it in transcribe.cpp's
format, so it is left as a later upgrade. The last section says exactly how to bring it back.

**Live refinement.** Nemotron's live Danish is a rough draft (about a quarter of the words
wrong). So every Danish meeting hears each utterance again with the same Whisper once
the speaker pauses, and Whisper's words replace the draft on screen. It is automatic,
with no setting; English never refines. On 10 minutes of public
Danish speech, the live text went from 23.1 % of words wrong to 14.4 %, a point from the
final pass (13.4 %) on the same audio, and the correction showed 0.7 s after the utterance
ended (median; 0.8 s for 9 in 10).

## Status

Accepted, 2026-11-09. Changed the same day: stock Whisper turbo replaces the Danish
fine-tune, because it meets the target on the fair test set and needs no hosting.
Changed 2026-11-10: live refinement is built, always on for Danish, with no setting (the
user's decision). Amended 2026-11-12: the person can pick the speech models in Settings;
the models this record chooses, and English's Parakeet Unified and Parakeet v3, are
**Automatic**, the default (`attune_asr::SpeechModel::automatic_live` and
`automatic_final`). Refinement stays Whisper whichever final model is picked.

## Context

The reference Danish path was Nemotron on FluidAudio (Core ML), using 1,120 ms chunks and
a forced language prefix, with each utterance refined and the final pass run by a Danish
fine-tune of Whisper large-v3 turbo on WhisperKit (Core ML). Both are Apple-only
([0001](0001-rust-and-rune.md)). The question was whether transcribe.cpp could match them.
The agreed target for the kept transcript is under about 12 % word errors.

## Decision

| Role | Model | How |
| --- | --- | --- |
| Live draft | Nemotron 3.5 streaming 0.6B, Q8_0 (Hex's pin) | transcribe.cpp stream, `da-DK`, 560 ms chunks (`att_context_right = 6`), 80 ms feeds |
| Live refinement | Whisper large-v3 turbo, Q8_0 (Hex's pin, `handy-computer/whisper-large-v3-turbo-gguf`) | Each utterance once 1.65 s of quiet or 12 s closes it: the final pass's Danish path over it (Silero, `da`, word times by alignment), its words replacing the draft over the utterance's time |
| Final pass | The same Whisper | Silero VAD cuts the audio at pauses into chunks of at most 30 s; text only, `da`, word times by alignment |

One Whisper serves both refinement and the final pass: every final pass loads its models
through one cache, so the refinement and the finisher share the loaded model. Do not use
transcribe.cpp's built-in 30 s windows: they lose words at the cuts.

### Live refinement: automatic, no setting

Every Danish meeting refines its live words; English meetings never do. There is no
setting: of Off, Balanced and Every utterance, Danish always has Every utterance. How it
runs (`crates/attune-asr/src/refine.rs`):

- The Danish recognizer cuts utterances by the pause segmenter's speech test: one starts
  450 ms before speech and ends after 1.65 s without it, or at 12 s; less than 250 ms of
  speech is none.
- A thread of the recognizer's own runs the final pass's Danish path over each one, so
  Silero keeps silence and noise away from Whisper and the words get aligned times. It
  never delays the live draft: the draft's thread only hands the audio over.
- Its words come back as `SpeechEvent::Replace` over the utterance's time: the ledger
  removes every word whose middle lies there and adds Whisper's, so turns keep their IDs
  and their speakers. Live words in a refined stretch are
  not sent again. Nothing heard leaves the draft.
- It never holds up Stop. At most two utterances wait while one is heard; a newer one
  skips the oldest, so on a GPU too busy to keep up the words just said are the ones
  refined. At Stop those waiting are skipped, the one under way and the last are heard
  for at most 3 s once Whisper has loaded, and then that run is cancelled, so the final
  pass has Whisper at once.
  (Stop first waited for every queued utterance: on a 65-minute meeting with the GPU
  shared, 27 minutes of work the final pass then redid; `docs/danish.md`.)

## Evidence for live refinement

One test meeting: 56 clips of the Alvenir `wiki` set (every 18th by file name, 50
speakers, 1,002 words), joined with 1 s of silence, 10.0 min. The speech bench
(`speech-bench --language da`) played it through the real capture path at real-time
pace; the draft run used a models folder without Whisper; the final pass is `attune
transcribe` on the same file. One run each, Apple M5, load average 4 to 11:

| Live text | WER | Substitutions, deletions, insertions |
| --- | ---: | ---: |
| Draft (Nemotron) | 23.05 % | 159, 41, 31 |
| **Refined** | **14.37 %** | 101, 27, 16 |
| Final pass, same audio | 13.37 % | 90, 31, 13 |

- **Delay**, 59 utterances, the run with no packet missed (load 4 to 10): the refined words
  came out a median 0.70 s after the utterance was cut (0.82 s at the 90th percentile,
  3.27 s at most), and a median 2.26 s after the last refined word ended (the 1.65 s of
  quiet that cuts an utterance comes first). The slowest few were not explained; a rerun
  under more load had them at 3.7 to 4.5 s, where the pipeline also missed packets. The first utterance took no longer than the
  rest (a 30 s run: 0.74 s each).
- **Not under 12 %:** stock Whisper itself makes 13.4 % on this subset (11.4 % on the whole
  Alvenir set), so the refined text is as good as the final pass can make it, less a point.
  The fine-tune (last section) is the way under 12 %. Where the lost point goes was not
  analysed; utterances are shorter than the final pass's chunks of up to 30 s, and in one
  12 s utterance cut across two clips Whisper heard only "I 1721 blev det Godopske dele".
- **The draft's cost:** the first words came as fast with refinement (0.78 s) as without
  (0.79 s), and no packet was missed, but the live model's compute rose from 43 s to 57 s
  for the 10 minutes, still 10× faster than real time: Whisper shares the GPU. The rerun
  for the WER above lost 603 packets (6 s of audio) while another session drove the load
  to 11; the run before the alignment fix lost none and made 14.47 %.
- **A bug it found:** the word-timing patch aligned over the padding that fills a short
  window to 30 s, so words Whisper heard last were timed after the audio ended, and
  refinement put them over the next utterance. Fixed in the patch (`vendor/README.md`); the
  final pass's text is unchanged, its last words' times are now inside the audio.

Stock rather than the fine-tune: the fine-tune makes a third fewer word errors on the fair
set (7.74 % against 11.43 %), but it exists in transcribe.cpp's format only as a file we
converted, so shipping it means hosting an 886 MB model ourselves. Stock Whisper meets the
target on the fair set and downloads from the same public repository Hex pins. The FLEURS
number (13.58 % in the research) was in the report the decision was made from.

## Evidence

Apple M5, a shared machine with its load recorded per run. Public datasets only: FLEURS
Danish test (930 sentences, 2.94 h), the Alvenir evaluation set (334 clips, not in the
fine-tune's training data), and one 20-minute Folketinget debate from FT Speech. The
fine-tune trained on FLEURS and FT Speech, so Alvenir is the fair comparison.

**Final pass, word error rate**, through Attune's own `FinalPass` (Silero chunks, word
timings; one run each, greedy decoding gives the same words every run):

| | FLEURS | Alvenir | Debate |
| --- | ---: | ---: | ---: |
| **Stock Whisper large-v3 turbo, Q8_0 (chosen)** | 13.78 % | 11.43 % | 16.20 % |
| Danish fine-tune, converted, Q8_0 | 9.18 % | 7.74 % | 10.50 % |
| Fine-tune on WhisperKit (Core ML) | 8.76 % | 7.04 % | 10.14 % |

The fine-tune's FLEURS and debate numbers are in its own domain. The debate's reference spells numbers out and leaves out spoken fillers: stock
Whisper writes 21 numbers as digits, the fine-tune none, and both insert fillers (230 and
196 insertions). Neither repeated or invented passages. Stock Whisper slipped into another
language in none of the 1,265 transcripts. The research harness, decoding whole clips
without Silero, gave the stock model 13.58 % on FLEURS and 11.66 % on Alvenir, and the
fine-tune 8.84 % and 7.13 %. With transcribe.cpp's
built-in 30 s windows instead of Silero chunks, the fine-tune made 13.64 % on the debate.
The best other stock model, Canary 1B v2, made 11.37 %, 12.91 % and 16.62 %.

**Live draft, FLEURS:**

| | Chunk | WER | First words at real-time pace, p50 | Sentences with German or Swedish words |
| --- | ---: | ---: | ---: | ---: |
| FluidAudio (Core ML), forced prefix | 1,120 ms | 31.80 % | 1,614 ms | 18 of 930 |
| transcribe.cpp | 1,120 ms | 28.51 % | 1,550 ms | 28 |
| transcribe.cpp (chosen) | 560 ms | 29.87 % | 1,014 ms | 44 |

On the unseen Alvenir set the chosen setting made 28.01 % errors, against 29.56 % for
FluidAudio's.

**Linux.** The same code on Linux (arm64, CPU only) gave the same error rates as on the Mac.
Nemotron ran at 13× real time; the Whisper fine-tune at 1.5×, so a one-hour meeting's final
pass would take about 40 minutes. Stock Whisper has the same size and shape. Vulkan was not
tested.

## Consequences

- **Language slips.** Without FluidAudio's forced prefix, the draft slips more often (44 of
  930 sentences against 18). `docs/danish.md` has the measured patch, which is off because
  it delays first words. Refinement overwrites a slipped draft once the utterance ends.
- **Word timings** come from a transcribe.cpp patch that aligns Whisper's text with the
  audio (`vendor/README.md`). It uses openai's alignment heads for large-v3 turbo, which
  the fine-tune shares.
- **No spontaneous meeting speech was tested.** The conversation split of the CoRal dataset
  would be the right test.
- **Slow on a CPU-only computer**, as above.

## Choosing the speech models (Settings)

Settings, Speech and speakers, offers Automatic or each model that can play a role, per
language (`attune_app::engine_choice`, `attune_asr::SpeechModel`):

| Language | Live | Final transcript |
| --- | --- | --- |
| English | **Parakeet Unified English** (Automatic), Nemotron 3.5 (`en-US` prompt) | **Parakeet v3** (Automatic), Whisper large-v3 turbo (`en`) |
| Danish | **Nemotron 3.5** (Automatic; the only one, so no menu) | **Whisper large-v3 turbo** (Automatic), Parakeet v3 |

Whisper does not stream; Parakeet Unified knows no Danish; Parakeet v3 has no streaming
shape here; the final pass does not run the streaming models offline. A Danish meeting is
refined by Whisper whatever its final model, so Danish live needs Whisper too. Each
non-Automatic combination ran once on its FLEURS clip (2026-11-12, `tests/danish.rs`):
Nemotron 3.5 streamed the English clip with every word right but the numbers written
out; Whisper's English final pass gave the reference word for word; Parakeet v3's Danish
final pass got 4 of 13 words wrong, as stock Whisper does on that clip. None is measured
on a test set; a manual pick is the person's own choice. A meeting records the models it
was made with (`meeting.json`'s `engines`), and its final pass runs the recorded one.

Not built: rerunning a saved meeting's final pass with another model. The recorded names
make it possible: set `final_speech` in the package, put its stage back to `live` and hand
it to `Finisher::finish`. The Danish fine-tune (below) would become a third Danish final
choice by adding it to `SpeechModel`.

## Bringing back what live refinement leaves out

Cut to keep it small; each is a contained change in `refine.rs` or `segmenter.rs`:

- **The setting**: Off, and
  Balanced (only utterances ended by silence, at most one every 20 s, and only while the
  queue is short). Give `refine::hearing` the choice instead of the language alone.
- **Silero for the cuts**, to find utterance ends: run the speech test
  with Silero instead of the level test in `Utterances`.
- **Telling the person** when refinement cannot run: here a
  missing Whisper leaves the draft and logs once; send it as a warning the window shows.

## Bringing back the Danish fine-tune

`thorhojhus/whisper-large-v3-turbo-danish` at `297b4dddc9c897d7bad0da947649856ff207c5a1`
(MIT), converted with transcribe.cpp's own tools at the revision Attune vendors, unchanged:

```sh
git clone https://github.com/anomalyco/transcribe.cpp && cd transcribe.cpp
git checkout 2778ae4bf5ca5f394d129a39467f4ad9552dc34f
uv run --project scripts/envs/whisper scripts/convert-whisper.py \
  thorhojhus/whisper-large-v3-turbo-danish \
  --revision 297b4dddc9c897d7bad0da947649856ff207c5a1 \
  whisper-large-v3-turbo-danish-BF16.gguf --variant whisper-large-v3-turbo
cmake -B build -DCMAKE_BUILD_TYPE=Release -DTRANSCRIBE_BUILD_TOOLS=ON
cmake --build build --target transcribe-quantize
build/bin/transcribe-quantize whisper-large-v3-turbo-danish-BF16.gguf \
  whisper-large-v3-turbo-danish-Q8_0.gguf --quant Q8_0
```

This gives `whisper-large-v3-turbo-danish-Q8_0.gguf`, 886,381,920 bytes, SHA-256
`4b216b8e1bf6738b5c67ff5ebd68d712ce36604d70199d493981f10a578e48ac`, byte for byte (checked
2026-11-09). Hex converts its own fine-tunes the same way (`IVRIT_WHISPER_ARTIFACT`).

Then:

1. **Host it.** Nobody publishes this file. Upload it, with the fine-tune's MIT licence, to
   a Hugging Face repository (for example beside its Core ML copy,
   `cfl4g/attune-whisper-turbo-danish-coreml`). Publishing needs the owner's approval.
2. **Pin it.** In `crates/attune-asr/src/catalog.rs`, point `WHISPER_TURBO` (renamed) at
   that repository, the upload's commit as `revision`, the filename, size and SHA-256 above.
3. **Nothing else changes.** `FinalPass` already runs Whisper the fine-tune's way: Silero
   chunks, no timestamp tokens (they cost the fine-tune accuracy: 11.28 % against 10.50 %
   on the debate), word times by alignment.
4. **Re-measure** with `ATTUNE_REQUIRE_MODEL=1 cargo test --locked -p attune-asr --test
   danish` and the three sets above; expect the fine-tune row.

## Revisit when

- Someone hosts the fine-tune, or Danish errors in real meetings matter more than hosting.
- The forced-prefix patch is reconsidered: re-measure slips and first-word delay.
- A conversational Danish test set has been run.
- transcribe.cpp gains a better streaming Danish model.
- Real meetings show refinement falling behind or landing late (see the cuts above).
