# Danish

## In plain English

A meeting can be in English or Danish. The person picks EN or DA beside Record; the
first time, Attune picks the computer's language. The choice decides which speech
models hear the meeting, and the meeting remembers it, so its final transcript is made
in the same language even after a restart.

- **While recording**, Danish words come from Nemotron 3.5 on transcribe.cpp. First words
  show about 0.9 s after speech starts, inside the 1.5 s target. The live words
  are a draft: about 25 to 30 % of them are wrong, far from the 12 % target.
- **Then each utterance is refined**: once the speaker pauses (1.65 s) or has spoken for
  12 s, Whisper hears the utterance again and its words replace the draft, about 0.7 s
  after the cut. On 10 minutes of public speech that took the live text from 23.1 % of
  words wrong to 14.4 %, a point from the final pass on the same audio (13.4 %). Always on
  for Danish, never for English, with no setting (ADR 0005). When Whisper cannot keep up
  (its GPU busy with other work), it skips older utterances and refines what was just
  said; the skipped ones keep their draft.
- **Stop never waits for refinement** more than 3 s (after Whisper has loaded, which the
  final pass would wait for too): utterances still waiting are
  skipped, and the one being heard is cancelled, so the final pass starts at once and
  replaces every live word anyway.
- **After Stop**, the Danish transcript that is kept comes from OpenAI's Whisper large-v3
  turbo, the file Hex ships: 11.4 % of words wrong on Alvenir, inside the 12 % target,
  but 13.8 % on FLEURS and 16.2 % on a 20-minute debate. A Danish
  fine-tune of Whisper makes fewer errors but would need hosting; ADR 0005 says how to
  bring it back.
- **Two additions to transcribe.cpp.** Whisper now says when each word was spoken, which
  the transcript needs to tell speakers and pauses apart. And Nemotron can be held to
  Danish with a forced language prefix, so fewer words slip into Swedish, Norwegian or
  German; that is off, because it makes the first words late.
- **What would improve it most now**: the Danish fine-tune, for both refinement and the
  final pass (ADR 0005 says how to bring it back).

## The models

| Role | Model | Pinned file |
| --- | --- | --- |
| Live | NVIDIA Nemotron 3.5 ASR Streaming 0.6B, Q8_0 (OpenMDW-1.1) | Hex's pin: `handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf` at `53ce288`, 751,094,240 bytes, SHA-256 `b94545b3…d988089c` |
| Final pass | OpenAI Whisper large-v3 turbo, Q8_0 (MIT) | Hex's pin: `handy-computer/whisper-large-v3-turbo-gguf` at `d222c9f`, 886,381,824 bytes, SHA-256 `d5e65f2b…e6bd17448` |
| Speech finder for the final pass | Silero VAD v6.2 | Hex's pin: `handy-computer/silero-vad-v6.2-gguf` at `a9b2d61`, 1,241,056 bytes |

`attune-asr`'s `catalog` holds the pins; each file downloads on first use into the models
folder and is checked against its size and SHA-256.

The Danish fine-tune of Whisper, its conversion to
transcribe.cpp's format and its SHA-256 are in ADR 0005, with the steps to bring it back.

## How each model runs

**Live** (`LiveRecognizer` with `LiveModel::for_language(Danish)`): a cache-aware stream
with 6 frames (480 ms) of look-ahead, so 560 ms chunks, fed the audio the recognizer cuts
into long windows, with the language `da-DK` as the encoder's prompt. Words and their
times come from the stream's token rows, placed where the speech is, as for English.

- 560 ms chunks: 1,120 ms shows first words about 0.6 s
  later, past the 1.5 s target, and 320 ms makes more errors (30.9 % against 29.9 % on
  FLEURS) and slips into other languages more (53 sentences against 44), for 0.2 s.
  Hex never sets it and streams at transcribe.cpp's default.
- Long windows: a window ends at the first pause after 60 s, or at 120 s. Nemotron's
  cache carries what it heard across pauses, and every new stream starts cold. Cut at
  every pause, as the English model is, FLEURS came out at 32.5 % word errors and 60 of
  930 sentences with foreign words; streamed through, 29.9 % and 44. The limit keeps a
  stream's token list, which every
  update reads, from growing through a long meeting.
- Hex's stream guards (a language switch inside a clip, a dropped phrase, trailing
  silence) send a dictation clip to a whole-clip run instead. A meeting's live stream has
  no such fallback, and the final pass replaces the live words anyway, so they are not
  copied.

**Final pass** (`FinalPass`, Danish): Silero finds the speech; its segments join into
chunks of at most 30 s, cut only between segments; each chunk is one Whisper window,
decoded with `da` and without timestamp tokens, and timed word by word by the alignment
patch. Each word is then kept inside the speech it starts in.

- Chunks at pauses, not transcribe.cpp's own 30 s windows, which cut through words: on a
  20-minute debate 13.6 % word errors against 10.5 %.
- Without timestamp tokens: decoding with them cost the Danish fine-tune accuracy (11.3 %
  against 10.5 % on the debate), and the alignment patch times the words instead.

## The transcribe.cpp patches

`vendor/README.md` lists them; `vendor/transcribe.cpp` is transcribe.cpp with them
applied (`vendor/patches/transcribe.cpp/0002-…` and `0003-…`).

**Forced language prefix** (Nemotron, opt-in, off). A stream that asks for it starts its
RNN-T predictor as if it had just emitted the language's tag (`<da-DK>`), as FluidAudio
does (`StreamingNemotronMultilingualAsrManager.applyForcedPrefixIfNeeded`).
It trades words and time for language: fewer sentences slip into Swedish, Norwegian or
German, more words are dropped at the start of a stream, and the first words come later.

| Seeding (FLEURS Danish, 560 ms, one stream per sentence) | Sentences with foreign words | Word errors | Deletions |
| --- | ---: | ---: | ---: |
| None | 44 of 930 | 29.87 % | 881 |
| Start symbol, then the tag | 36 | 30.95 % | 1,186 |
| The tag, run once and kept as the last token (FluidAudio's; carried, off) | 21 | 32.34 % | 1,782 |
| The tag alone, from the reset state | 14 | 38.48 % | 3,529 |
| Nemotron on FluidAudio (Core ML, 1,120 ms) | 18 | 31.80 % | |

The patch implements FluidAudio's seeding; the other two were rejected on the numbers.
With it, the first words come later: by the audio position at which the first text
appeared, a median of 1,214 ms after the speech starts against 942 ms without, and
1,950 ms against 1,326 ms at the 90th percentile (929 sentences). That puts the slow
tenth past the 1.5 s target, so `NEMOTRON_FORCED_PREFIX` is off. The final pass
replaces the live words either way; live refinement (above) would fix the slips at
their source.

**Whisper word timings.** After each window is decoded, one more decoder pass over the
window's text, teacher-forced, reads the cross-attention of the alignment heads, and
dynamic time warping lines each token up with the encoder's 20 ms frames (openai-whisper's
`find_alignment`, which WhisperKit and whisper.cpp also
follow). The text is the same as without it: on Alvenir, with the fine-tune, Attune's final
pass and the benchmark's text-only run with the same Silero chunks gave the same words.

## Measurements

Public Danish audio only: FLEURS `da_dk` test (930 read sentences, 2.9 h; the fine-tune
trained on FLEURS train), the Alvenir eval `wiki` split (334 clips, 50 speakers, 0.95 h;
not in the fine-tune's training data), and one 20-minute Folketinget debate from FT Speech
(meeting 20191_M021, 18 turns by 5 speakers). Apple M5, macOS 27.2, Metal, shared with
other sessions (load average 2 to 15 during the runs below). Word errors are corpus-level,
after lower-casing and removing punctuation; greedy decoding gives the same words every
run. The FluidAudio and WhisperKit numbers are a reference line, not the pass mark.

**Word errors**, through Attune's own code (`LiveRecognizer` fed 10 ms packets;
`FinalPass`):

| | FLEURS | Alvenir | Debate | Target |
| --- | ---: | ---: | ---: | --- |
| Final pass (the kept transcript): stock Whisper turbo | 13.78 % | 11.43 % | 16.20 % | under about 12 %: met on Alvenir only |
| Live draft | 29.87 % | 28.01 % | 25.11 % | under about 12 %: missed |
| Final pass with the Danish fine-tune instead (ADR 0005) | 9.18 % | 7.74 % | 10.50 % | |
| Reference: final pass, fine-tune on WhisperKit (Core ML) | 8.76 % | 7.04 % | 10.14 % | |
| Reference: live draft, Nemotron on FluidAudio (Core ML, 1,120 ms, forced prefix) | 31.80 % | 29.56 % | 24.14 % | |

- The live draft's numbers are the benchmark's, word for word (29.87 % and 28.01 %), and
  44 of 930 FLEURS sentences and 23 of 334 Alvenir clips have a Swedish, Norwegian or
  German word in them (Nemotron on FluidAudio: 18 and 10).
- The final pass's numbers are one run each; greedy decoding gives the same words every
  run. The research harness, on whole clips without Silero's cut, gave stock Whisper
  13.58 % and 11.66 %: the cut makes no clear difference.
- The debate's reference spells numbers out and leaves out spoken fillers. Stock Whisper
  writes 21 numbers as digits, the fine-tune (trained on these debates) none; both insert
  fillers. No transcript repeated or invented passages, and none of 1,265 slipped into
  another language.
- **Live refinement** brings the live text near the final pass's quality; below.

**Live refinement**, on a test meeting of 56 Alvenir `wiki` clips (every 18th by file
name, 50 speakers, 1,002 words) joined with 1 s of silence, 10.0 min, played at
real-time pace through the real capture path (`speech-bench --language da`; the draft
with a models folder that has no Whisper); the final pass with `attune transcribe` on
the same file. One run each, load average 4 to 11:

| | WER | First words | Live model's compute for 10 min |
| --- | ---: | ---: | ---: |
| Draft alone | 23.05 % | 0.79 s | 43 s |
| Refined live text | 14.37 % | 0.78 s | 57 s |
| Final pass | 13.37 % | | |

The refined words came out a median 0.70 s after each of the 59 utterances was cut
(0.82 s at the 90th percentile, 3.27 s at most) and 2.26 s after its last word ended, in
the run with no packet missed. The live model's compute rose because Whisper shares the
GPU; no packet was missed for it. ADR 0005 has the details, including a run where
another session's load made the pipeline miss 6 s of audio.

**When refinement falls behind.** At most two utterances wait while one is heard; a newer
one skips the oldest. Whisper's cost is mostly per utterance (each, at most 12 s, is one
window), so the count bounds how long the newest waits: three runs. Two never skip while
Whisper keeps up: on the test meeting above refined words came out at most 3.27 s after
the cut, and utterances end at least 1.9 s apart (250 ms of speech, 1.65 s of quiet). At
Stop the waiting ones are skipped, the one being heard and the last get at most 3 s
together (two runs take about 1.6 s on a GPU of its own), and then the run is cancelled
between two of Whisper's decode steps. A Stop while Whisper is still loading waits for the
load first: it cannot be cancelled, and the final pass would wait for the same file. On a
shared GPU (87 % busy with other work), Whisper took 3.3 to 3.7 s for the 7.5 s FLEURS
clip, three runs, so Stop cancels that clip's refinement there; the real-model test lets
its utterance end by its pause during the meeting instead.

Stop used to wait for every queued utterance: a 65-minute Danish meeting with the GPU
shared with other work showed "Stopping…" for 27 minutes, all of it refinement the final
pass then redid. Measured with the real Whisper slowed to take three times each
utterance's length, over 114 s of the Danish fixtures (`fleurs-da`, `alvenir-da`,
`terms-da`, four times, 1 s apart) cut by the recognizer's segmenter at real-time pace
into 11 utterances and the last at Stop; one run each, load average 3:

| | Refined during the meeting | Stop took | Final pass after Stop |
| --- | ---: | ---: | --- |
| Before (every utterance queued) | 3 | 238 s (9 more heard) | 19.4 s, 180 words |
| After | 3 | 3.0 s (one run cancelled) | 19.1 s, 180 words |

The final pass's transcript is the same either way; Stop now waits only its bound.

**First words**, through the real capture path: the WAV fixture at real-time pace,
capture, the recognizer (`speech-bench --language da`), the first 25 FLEURS sentences,
three rounds:

| From | Median | 90th percentile | Target |
| --- | ---: | ---: | --- |
| Speech onset (Silero) | 0.91 s [0.90–0.91] | 1.32 s | within 1.5 s: met |
| First sample louder than −40 dBFS | 0.99 s [0.99–1.01] | 1.90 s | |

No packets were missed; the recognizer ran at 18 to 20 times real time. With the forced
prefix on, the median was 1.28 s and the 90th percentile 2.2 s (−40 dBFS onset), which
is why it is off. English is unchanged by this work: 1.49 s [1.49–1.50] against main's
1.50 s [1.49–1.50] on the synthetic meeting, three interleaved runs each, 337 words.

**Word timings** (measured with the fine-tune; the alignment and the fit to Silero's speech
do not depend on the weights; measured before the alignment was limited to the real audio
of a window shorter than 30 s, which can move word times in such windows; not re-measured) of the final pass on the debate, whose utterances were joined with
exactly 0.4 s of silence (172 gaps, 3,238 words): no word spans a gap, and 30 words
(0.9 %) have their middle inside one. Before words were kept inside Silero's speech, 85
words spanned a gap and 132 had their middle in one: the alignment ends a word where the
next begins, so the last word before a pause ran through it. The first word after a gap
starts a median 0.05 s before the sound does (−35 dBFS; 0.33 s median distance either
way, a loose reference).

**Cost of word timings** (fine-tune): the final pass over the debate took 39.8 s [39.7–40.0] with
them and 36.2 s [36.1–36.4] without (five interleaved runs each, same binary and
chunks), 30 against 33 times real time, with the same words. The extra time is one
decoder pass per 30 s chunk.

## Tests

- `crates/attune-asr/tests/danish.rs`: Nemotron streams a FLEURS Danish clip as timed
  Danish words without German, Swedish or Norwegian; the live words are refined by
  Whisper at the utterance's end, better than the draft; the final pass transcribes it
  with a span for each word inside the speech, and keeps every word inside audio shorter
  than Whisper's 30 s window (`alvenir-da.wav`); one speech engine moves English →
  Danish → English without a restart.
- `crates/attune-asr` unit tests: utterances end at 1.65 s of quiet or 12 s with their
  pre-roll; the recognizer replaces each finished utterance with what refinement heard
  and never sends the draft there again (a fake Whisper); with a fake Whisper four times
  slower than real time over 40 utterances, Stop returns within its 3 s bound with
  Whisper free and every utterance's draft kept; a refiner that falls behind refines the
  newest and skips the oldest; a Stop while Whisper loads still hears the last utterance. `attune-core`'s ledger: a
  replace swaps every word in its stretch and keeps turns and speakers.
- `crates/attune-app/tests/replay.rs`: a Danish row rewritten in place by refinement,
  keeping its key and speaker.
- `crates/attune-app/tests/live.rs`: in the window, DA, a meeting on the Danish clip
  through the real capture and engines, EN, a meeting on the English fixture; each shows
  its language's words and each package records its language.
- `crates/attune-app/tests/input.rs`: the title bar's language menu sends `SetLanguage`,
  follows the session, and opens only between meetings. The source-menu goldens show it.
- `crates/attune-core`: the session takes a language only between meetings, and the
  engines, the saved meeting and its final pass all get it (`tests/saving.rs`);
  `meeting.json` version 1 reads as English (`tests/store.rs`).

The model tests skip without the models; run them with `ATTUNE_REQUIRE_MODEL=1`.
