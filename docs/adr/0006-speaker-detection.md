# 0006. Speaker detection

**In plain English.** Attune tells speakers apart with transcribe.cpp's streaming
Sortformer, which never changes a name once it has shown it. On a Mac it runs NVIDIA's
Nemotron 3 Diarization model, which keeps up to eight voices apart; elsewhere the older
four-voice model, because Nemotron has no setting a computer without a GPU keeps up with
live. A call is
recorded as two tracks. The microphone is the person at this computer, "You", from the
first word, and the speaker model tells apart the people on the other side. In a room (Mic
only), it tells apart the voices on the microphone. A word shows without a name until Sortformer has reached it, and
on a call the microphone's words wait for the echo check while the other side is talking,
so a name, once shown, never jumps. FluidAudio is not
ported: on the measurements below it does not beat this, and it would cost a Swift bridge
and a second engine on the Mac.

## Status

Accepted, 2026-11-09. Was Proposed (PR #12's quality check decided it). Amended
2026-11-12: Nemotron 3 Diarization is the speaker model on a Mac ("Nemotron 3 for more
than four voices" below); the four-voice Sortformer stays elsewhere. Amended again
2026-11-12: the person can pick the speaker model in Settings, live and after the
meeting; the checkpoint this record chooses is **Automatic**, the default
(`attune_diar::Checkpoint::automatic`), live and after. Amended again 2026-11-12: a word
keeps the speaker it first showed under while its text and times stay ("A shown name
stays" below; issue #64). Amended 2026-11-16: a final pass that hears one voice
where the meeting showed several keeps the live speakers ("A final pass of one voice"
below).

## Context

Speaker detection is a product requirement that Hex does not meet ([0002](0002-hex-by-default.md)):
Hex records two tracks, "You" and "Them", and detects no speakers. The reference was
FluidAudio on Core ML: online labels every 2 s, re-runs over the whole meeting so far, and
rules that let a shown name change for 15 s. Core ML exists only
on Apple hardware ([0001](0001-rust-and-rune.md)).

## Decision

- **One engine, two checkpoints:** streaming Sortformer on transcribe.cpp
  (`attune_diar::Sortformer`), with the `Stable` label policy: voices are numbered as they
  first speak and never relabelled. On a Mac the checkpoint is Nemotron 3 Diarization
  (Streaming Sortformer v3, F16, eight voices) at NVIDIA's low-latency preset; elsewhere
  Sortformer v2.1 (four voices), low latency on a GPU, high latency on the CPU.
  (2026-11-12; until then v2.1 everywhere.)
- **Two tracks on a call, from the first word.** Capture keeps the microphone and the
  system audio apart; the session runs a recognizer per track. What the person chose to
  record decides call or room (`attune_core::session::SpeakerWorker`): with system audio
  (All apps or Call app) the meeting is a call from its start, with Sortformer on the
  system audio and the microphone "You"; with "Mic only" it is a room, with Sortformer on
  the microphone. (Until 2026-11-10 every meeting started as a room and became a call
  once the system audio carried speech; see "How to bring back what was cut".)
- **Labels held until decided.** The ledger shows a word without a name until the
  speaker engine has reached it (`TranscriptLedger`, "Label hold" in
  `docs/architecture.md`), and a draft word that the speaker changes inside waits for
  the recognizer's final word: its final times can put most of it on the other side.
- **Echo held until checked.** On a call, a microphone turn spoken while the system audio
  was talking waits until the echo check has both tracks' levels for 1.5 s past it, then
  shows unless it is echo (Hex's `src/meeting/echo.rs` and `suppress_echo`; "Tracks" in
  `docs/architecture.md`).
- **The final pass** transcribes the recording again and re-runs the speaker model over a
  room's recording (the very-high-latency preset, 30.4 s look-ahead), aligned to the live
  names. A call keeps its live speakers, and so does a room whose re-run hears one voice
  where the meeting showed two or more speakers (2026-11-16).
- Speaker detection stays behind the `Diarizer` contract; `bench/diar` and the quality
  check (`scripts/quality`, the "app" configuration) are the regression checks.
- **Rejected:** FluidAudio through a Swift bridge (below), its re-runs,
  15 s settle and merge proposals, transcribe.cpp's multitalker Parakeet, and
  sherpa-onnx's CPU embedding and clustering.

## Evidence

### A final pass of one voice (2026-11-16)

A release-build smoke test put every word of a meeting on one speaker after Stop. The
meeting was synthetic: four macOS voices, 121 s, 29 sentences (Anna 7, Ben 9, Carla 7,
Dev 6), recorded Mic only through the audio fixture. The live speakers were Nemotron 3's
two. Replayed through `diar-bench` and the app's `Finisher` (Parakeet v3, then the
speaker re-run aligned to the live speakers), Apple M5, one run:

| Speaker model | Live speakers | Final-pass voices | Words per speaker after Stop (337) |
| --- | ---: | ---: | --- |
| Nemotron 3 F16, before | 2 | 1 | 337 |
| Nemotron 3 F16, after | 2 | 1 (live kept) | 297 / 40 |
| Sortformer v2.1, before and after | 3 | 3 | 101 / 161 / 75 |

- **The model, not the alignment.** Nemotron 3 at the very-high-latency preset (30.4 s
  look-ahead) hears the four voices as one: 29 spans, all speaker 0. NVIDIA's own
  full-precision Transformers model with the same geometry hears the same one voice over
  106.1 s, so the port is faithful. The final pass took it without a word: one voice
  aligned to the live speaker 0, and every word moved there.
- **The rule.** A re-run that hears at most one voice (with 1 s of speech or more) where
  the meeting showed two or more speakers keeps the live speakers, and says so on stderr
  (`attune_diar::final_speakers`; `diar-bench` writes `finalPassKeptLive`).
- **Only that.** Over the 36 real recordings in `bench/recordings`, with either model, no
  final pass came down to one voice from two or more. Fewer voices than live is not a
  reason to keep the live speakers: on NOTSOFAR MTG_32040 (five people) Nemotron's
  re-run joined six live labels into five, and the share of speech under the right
  person rose from 98.6 % to 99.3 %. Keeping the live speakers whenever the re-run had
  fewer labels would have been worse on all four such Nemotron runs (MTG_32040, 32175,
  32250, VoxConverse hcyak) and better on Sortformer's one (MTG_32062, 88.2 % live,
  81.8 % after); keeping them whenever a live speaker had no speech left would have been
  better on two runs of six (Nemotron on VoxConverse clfcg, 87.9 % to 74.7 %; Sortformer
  on MTG_32062) and worse on four. Neither rule is clear enough to take; the one-voice
  rule never costs a real recording anything.
- **The real set, after** (`bench/diar`, Nemotron 3 and Sortformer v2.1 low latency,
  `Stable`, one run each, Apple M5, load average 7 to 16 from other work): the rule fired
  on none of the 72 runs. The 22 runs repeated from before the fix gave the same live and
  final-pass speakers, segment for segment.

Not chased: why Nemotron 3 hears synthetic voices as one at its long look-ahead. Real
recordings do not show it.

### Nemotron 3 for more than four voices (2026-11-12)

The speaker research for more than four voices (2026-11-12) is the evidence: 36 real
recordings (33 meetings, 7.6 hours, NOTSOFAR, AMI, AISHELL-4 and VoxConverse, two to ten
people), every engine on an Apple M5 and most on CPU-only arm64 Linux. On three NOTSOFAR
meetings at each count, the share of speech under the right person (assigned):

| People | Sortformer v2.1, low latency | Nemotron 3 F16, low latency |
| --- | ---: | ---: |
| 3 | 66.4–88.2 %, 2–3 found | 98.6–99.8 %, 3 found |
| 4 | 84.6–99.7 %, 3–4 found | 99.0–99.9 %, 4 found |
| 5 | 69.3–88.9 %, 4 found | 98.6–99.8 %, 5 found |
| 6 | 66.8–82.2 %, 4 found | 94.8–99.1 %, 6 found |
| 7 | 61.9–65.6 %, 3–4 found | 94.4–99.4 %, 7 found |

- **Precision decides.** On AMI ES2004a's distant microphone (four people) Nemotron's F16
  file put 95.4 % of speech under the right person, as the full-precision reference does
  (95.4 %); the same port's Q8_0 76.2 % and NVIDIA's own Q8 runtime 88.6 %. So the app
  pins the F16 file (199 MB). Sortformer had 97.5 % there: Nemotron is not better on
  every small meeting, which the person using it has said does not matter.
- **The route.** Glimpse's transcribe.cpp fork carries an MIT Nemotron family that made the
  published GGUFs; it is ported into Attune's transcribe.cpp patches (`0004`) on the
  diarize stream of `0001`, so the speech engine, the speaker engine and the final pass
  keep one runtime and the `SpeakerModel` contract is unchanged. NVIDIA's NeMo-Speech.cpp
  C API was the alternative: a second ggml runtime in the same process (symbol clashes
  untested), an unsafe binding outside `attune-diar`, and a library to bundle, for the
  same model.
- **Where it runs.** Live it needs a GPU: its published low-latency preset is the one
  measured on the Mac, and the CPU-only run needed a longer buffer the port does not
  have (about 6 s to a name), so Linux and Windows keep Sortformer v2.1.

One run through the app's own live path and final pass (`bench/diar`'s `diar-bench`:
10 ms packets through `LiveDiarizer` on the speaker engine with `Stable`, then the model
over the whole file aligned to the live speakers), on NOTSOFAR MTG_32100 (7 people,
478 s, one distant microphone, CC BY 4.0, from the pinned set in `bench/recordings`),
Apple M5, load average 4.7 to 8.4 (other work on the machine):

| Live / final pass | People found | Right person (assigned) | Relabelled | First label (median, p90) |
| --- | ---: | ---: | ---: | ---: |
| Nemotron 3 F16 | 7 of 7 / 7 of 7 | 99.3 % / 98.8 % | 0 | 0.71 s, 1.00 s |
| Sortformer v2.1, low latency | 3 of 7 / 4 of 7 | 61.9 % / 60.6 % | 0 | 0.85 s, 1.04 s |

Sortformer shows four labels, so three people have none of their own; Nemotron's
weakest person had 92.8 % live. The process peaked at 322 MiB with either model.

**Beside the recognizers** (2026-11-12, `bench/quality/beside.py`). One run each, in
one process as the app runs a call: the real capture plays AMI ES2004a's first headset
(478 s) as the microphone and NOTSOFAR MTG_32100 (seven people) as the system audio, at
real-time pace, into Parakeet Unified on each track (Automatic's English live model) and
the app's speaker worker with each model. Apple M5, 10 cores, 32 GB; other work on the
machine (a virus scanner at about 200 % CPU when each run started), and the keyboard or
pointer was used during both runs:

| Speaker model | Lost packets | Longest lag: microphone / system recognizer / speakers | CPU per audio minute | Peak footprint | Load average, start → end |
| --- | ---: | ---: | ---: | ---: | ---: |
| Sortformer v2.1, low latency | 0 | 131 / 168 / 20 ms | 6.35 s | 328.5 MiB | 6.6 → 4.9 |
| Nemotron 3 F16 (Automatic) | 0 | 900 / 955 / 242 ms | 4.81 s | 318.1 MiB | 4.9 → 13.7 |

Nemotron F16 kept up: no packet lost and the speaker engine never more than a quarter of
a second behind. The recognizers' worst lag rose to about 0.9 s in its run, while the
load climbed to 13.7 from other work; one run cannot tell that load from the GPU the
three engines share. A lag that size spends most of the 1.5 s first-words target when it
happens. (The research's Q8 port beside two recognizers had lost deliveries in one of
two runs.)

**Issue #64, traced** (`bench/quality/name_trace.sh`, burst pace, so the same on any
machine). Before the fix below, on NOTSOFAR MTG_32020 (five people) with Sortformer v2.1
low latency, three shown words ("professional environment. It's", 254.2 to 255.6 s)
moved from speaker 0 to speaker 3 on one speaker event, which closed a span of speaker 3
from 253.52 s and left one of speaker 0 open from the same start: both covered the words
equally and the ledger's tie went the other way. The scorer counted 56 of 21,086 frames
relabelled (0.27 %), 46 after speaker events and 10 after revised words, as the research
found. With the fix, on the same recorded events, no shown word changes speaker; the 10
frames left all follow one recognition event, the draft "me" becoming the new word
"mecause" under another voice. With Nemotron 3 on the same recording no shown word
changes speaker before or after; 10 frames change after that same new word.

**Open** (recorded, not chased): the beside run on a quiet machine with the input idle,
to tell the recognizers' 0.9 s lag from the load; meetings of an hour (its frames, 8 per
10 ms, are kept for the stream's life: about 11.5 MB an hour); more than eight people
(the model's ceiling; a call's microphone is "You" apart from it); unseen meetings of
8 to 10 people (the set's VoxConverse recordings were in Nemotron's training); Windows
and non-Apple GPUs; and Danish. (Issue #64, a shown name that could change on an overlap
tie in the ledger, is closed: "A shown name stays" below; `name_trace.sh` on MTG_32020
is its check on real events.)

### A shown name stays (2026-11-12, issue #64)

Replaying recorded recognizer and speaker events through the ledger showed names moving
with the ledger's own bookkeeping, whatever the speaker engine. On NOTSOFAR MTG_32020
(four-voice Sortformer, low latency) three words, "professional environment. It's", moved
from voice 0 to voice 3: both voices' open segments covered them equally, the tie went to
the segment first in arrival order, and when voice 3's segment closed it was re-inserted
ahead of voice 0's. Reading the ledger found four more ways, none seen in these recordings:
a later segment covering a shown word more (an open segment replaced), a nearer segment
for a word placed by the nearest one, a shown draft that two voices came to overlap going
back to waiting, and each of these after a revision that kept the word's text and times,
since every rebuild chose the speaker afresh.

The fix is in the ledger: segments sort by start, then voice, so a tie goes the same way
however they arrive; and each word keeps the speaker it first showed under, as does a word
that replaces it with the same text and times. The person's merges and the final pass's
history still change it. Replays of the recorded events, one run each, Apple M5, load
average about 10 (other work on the machine):

| Recording, speaker events | Changed frames, before → after | Words that moved | Right speaker | Right label, last shown |
| --- | ---: | ---: | ---: | ---: |
| NOTSOFAR MTG_32020, Sortformer v2.1 low latency | 56 → 10 of 21,086 | 3 → 0 | 65.2 % → 65.2 % | 70.28 % → 70.07 % |
| NOTSOFAR MTG_32178, Nemotron 3 F16 (main, burst pace) | 24 → 24 of 14,690 | 0 → 0 | 96.9 % → 96.9 % | 97.02 % → 97.02 % |

What still changes is a new word: on MTG_32020 the draft "me" (229.44 to 229.54 s) became
the final "mecause" (229.44 to 233.54 s) under another voice; on MTG_32178 the draft
"Good" (6.72 to 7.84 s) became "Good morning, everybody.", and "everybody." took
another voice when the speaker engine reached it. The frame score counts these; the rule
allows them, since the person sees new words. The cost is the last row's: on MTG_32020
voice 3 was right, and the jump to it had been a correction; a kept name keeps a mistake
too. To bring back corrections by later segments, drop the kept speaker in
`TranscriptLedger::assemble`; the tie order alone fixes the tie.

### The quality check (PR #12, 2026-11-09)

Calls of 2 to 5 people, rooms of 3 to 5 (synthetic voices), the bake-off's 2 to 8 person
rooms and an AMI excerpt, at real-time pace through the real capture and recognizer,
three runs each on an Apple M5. Sortformer's labels came from whole-recording runs placed
on a live timeline; FluidAudio's from its live path with those label rules, run as is.

| Calls (2–5 people) | Right speaker | Relabelled | First label |
| --- | ---: | ---: | ---: |
| Two tracks: You + Sortformer on the system audio | 99.6 % (98.8–99.7) | 1.1 % (0.8–1.7) | 0.50 s |
| One mixed stream, Sortformer | 95.3 % (68.0–100) | 1.0 % | 0.50 s |
| One mixed stream, FluidAudio with re-runs and the 15 s settle | 92.1 % (85.6–99.2) | 42.9 % (19.7–58.5) | 0.50 s |

In rooms of 3 to 5 Sortformer put 79.0 % (72.4–91.0) of words under the right person
against FluidAudio's 84.2 % (71.9–90.6), but FluidAudio rewrote 19.2 % (8.9–50.4) of what
was on screen; neither meets the 90 % target with 4 or more people. On AMI Sortformer had
98.0 % against 95.4 %. The report found two causes for Sortformer's remaining label
changes, both in the ledger: words shown under the nearest speaker before Sortformer
reached them, and on calls the other side's voice heard by the microphone shown under
"You" before its own words arrived.

### Calls from the first word, and the draft hold (2026-11-10)

One real-time run of each meeting with the app's configuration (`attune-quality listen
--speakers sortformer-low:stable`, calls as two tracks), Apple M5, load average 0.9 to 5.2
(other work on the machine); no packet missed. The room and AMI runs were scored before
and after the draft hold from the same recorded decisions.

| Meeting | Right speaker, 2026-11-09 → now | Labels for people | Relabelled | First label |
| --- | ---: | ---: | ---: | ---: |
| call-2 | 99.0 → 99.0 % | 2 for 2 | 0.013 % | 1.07 s |
| call-3 | 95.8 → 100 % | 4 → 3 for 3 | 0.0 % | 1.10 s |
| call-4 | 94.8 → 99.5 % | 5 → 4 for 4 | 0.0 % | 1.10 s |
| call-5 | 99.7 → 99.7 % | 5 for 5 | 0.0 % | 1.16 s |
| room-4 | 72.4 → 72.4 % | 3 for 4 | 0.106 → 0.0 % with the hold | 1.18 s |
| AMI | 98.0 → 98.0 % | 4 for 4 | 0.292 → 0.0 % with the hold | 1.22 → 1.23 s |

- **Calls** no longer give the person's first words a room label: the extra label on
  call-3 and call-4 is gone, and right speaker is 99.0 to 100 %. WER 4.3 to 7.0 %, first
  words 1.36 to 1.46 s, 30.9 to 32.2 s CPU and 307 to 312 MiB peak per 3-minute call
  (the whole quality process, `/usr/bin/time`; one run each, so not compared with the
  274 MiB above).
- **The rooms' relabels** had one cause, one event per meeting: a draft word across a
  speaker change ("I" over 2 → 1 on room-4, "little" over 0 → 1 on AMI) took the speaker
  covering most of it; the recognizer's final word for it ended elsewhere and went to the
  other speaker. Sortformer never took back a span it had shown (0 in 381 and 411
  updates). Holding such a draft word for its final word removed both, at no cost to
  right speaker or first label.
- **What still jumps:** call-2's 0.013 % (two 10 ms frames), at the meeting's end on the
  call's tracks, inside the 2026-11-09 range (0.0–0.013 %). A final word the recognizer corrects later across a speaker
  change could still jump; none did here.

### This decision's measurement (2026-11-09)

The app as built (the quality check's "app" configuration: `ATTUNE_QUALITY_DIARIZER=
sortformer-low:stable ATTUNE_QUALITY_CAPTURES=tracks scripts/quality`): live Sortformer
in the same process as the recognizers, the call/room rule, the label hold and, on calls,
the echo hold. Real-time pace, Apple M5. Calls, rooms, AMI and synth-2: 3 runs each;
synth-4, 6 and 8: 1 run each. Runs of a meeting gave the same labels every time. "Before"
is the report's lead design (two tracks on calls, Sortformer on the microphone in rooms),
labels shown at once. Never-jump counts a meeting as met when under 0.05 % of speech
changes label.

| Meetings | Right speaker, before → now | Relabelled, before → now | First label | Labels never jump |
| --- | ---: | ---: | ---: | ---: |
| Calls, 2–5 people | 99.6 % (98.8–99.7) → 97.4 % (94.8–99.7) | 1.1 % (0.8–1.7) → 0.0 % (0.0–0.013) | 1.11 s (1.06–1.16) | 4 of 4 |
| Rooms, 3–5 people | 79.0 % (72.4–91.0) → 79.0 % (72.4–91.0) | 2.1 % (1.3–4.5) → 0.0 % (0.0–0.11) | 1.19 s (1.18–1.21) | 2 of 3 |
| AMI, 4 people | 98.0 % → 98.0 % | 4.5 % → 0.29 % | 1.23 s | missed |
| synth-2 / 4 / 6 / 8 | 100 / 85.1 / 75.7 / 69.6 % → 100 / 85.1 / 75.8 / 63.5 % | 1.4 / 2.8 / 5.4 / 5.1 % → 0.0 / 0.03 / 0.05 / 0.04 % | 1.18–1.19 s | 4 of 4 |

- **Calls meet every target**, on all four: words right speaker 99.0, 95.8, 94.8 and 99.7 %;
  WER 4.3–7.0 %; first words 1.38–1.45 s; first label 1.06–1.16 s; all five people found
  on the 5-person call; no packet missed. Right speaker is a little lower than the
  report's because the report's two-track lead started as a call: here the person's
  words before the other side first speaks keep the room's name (call-3 and call-4 show
  one label more than there are people for that reason; 2026-11-10: calls start as calls,
  above).
- **Rooms of 4 or more people miss "right speaker"**, as the report found: Sortformer
  merges two similar synthetic voices in room-3, room-4 and synth-4, and holds at most four
  voices (synth-6 75.8 %, synth-8 63.5 %; the report's 69.6 % on synth-8 came from
  whole-recording runs placed on a live timeline, here Sortformer ran live). Room-5
  meets it (91.0 %).
- **What still jumps:** 0.11 % of speech on room-4 and 0.29 % on AMI, both rooms with
  overlapping speech on one microphone. The report's held-label replay had 0.1 % and
  0.0 %. (2026-11-10: traced to draft words across a speaker change and fixed; above.)
- **Cost** (speech process, live Sortformer included): 31.6 s CPU and 274 MiB peak per
  3-minute call with two recognizers; 22.8 s and 206 MiB per 3-minute room.

### The speaker bake-off (2026-11-08)

Synthetic meetings with 2, 4, 6 and 8 macOS voices (5 minutes each), and a 5-minute excerpt
of the public AMI meeting ES2004a (4 real speakers). 3 runs of each engine on an Apple M5;
Sortformer and sherpa-onnx also ran on Linux (arm64, CPU). Agreement is the share of
single-speaker speech, in 10 ms steps, where the engine shows exactly one name and it is
the right person. "Assigned" fills gaps the way the transcript gives each word a speaker.

| Agreement, % | 2 voices | 4 | 6 | 8 | AMI | AMI, assigned |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| FluidAudio, offline final pass | 99.6 | 95.6 | 77.8 | 85.5 | 77.9 | 88.0 |
| FluidAudio, live path with re-runs | 99.5 | 95.3 | 77.6 | 84.7 | 86.4 | 97.8 |
| Sortformer, low latency | 100.0 | 83.3 | 77.4 | 69.0 | 70.7 | 97.3 |
| Multitalker Parakeet | 46.8 | 29.4 | 33.1 | 23.4 | 21.3 | 48.5 |
| sherpa-onnx, offline | 89.7 | 80.2 | 84.1 | 95.3 | 44.7 | 51.5 |
| *Best possible for any 4-speaker model* | *100* | *100* | *78.0* | *69.3* | *100* | *100* |

| Live behaviour | Name shows after speech (median) | Speech whose name later changes |
| --- | ---: | ---: |
| FluidAudio, live path with re-runs | 1.35 s; final name 1.6 s, p90 33 s | 17.5 % |
| Sortformer, low latency (Metal) | 0.87 s | 0 % in 49 prefix checks |
| Sortformer, 10 s chunks (Linux CPU) | 5.2 s, p90 9.2 s | 0 % |

- **FluidAudio** found 6 of 8 voices; no cap. Only 67.5 % of its first-shown names were
  right. Its live path's peak memory grew to 5.9 to 6.7 GiB on a 5-minute meeting.
- **Sortformer** sits on the four-speaker ceiling with 6 and 8 people. On a CPU, low
  latency barely keeps up on about 4 cores, so the CPU uses 10 s chunks. It gave the same
  labels on Linux as on the Mac.
- **Multitalker Parakeet** lost about half of the words with speakers on and changed up to
  59 % of older labels. **sherpa-onnx** found 16 to 26 "people" for 4 on AMI.

## Consequences

- One engine on every system, no Swift bridge; on a Mac its model is Nemotron 3 (199 MB,
  F16), elsewhere Sortformer v2.1 (139 MB). (2026-11-12; until then one 139 MB model
  everywhere.)
- On a Mac a call's other side and a room hold up to eight voices (2026-11-12). The
  four-voice limits below still hold on Linux and Windows.
- A call costs a second recognizer: a second speech engine and model load, about twice
  the speech CPU (measured 4.2 s to 8.3 s per 3 minutes, +64 MiB), sharing the GPU with
  Sortformer and the window ([0003](0003-smooth-motion.md)).
- A call's other side holds at most four voices, so a call of five people is fine and a
  sixth remote voice merges. A room holds at most four in all.
- In rooms of 4 or more people Sortformer merges similar voices (the report's synthetic
  pair, not seen on AMI). Splitting and merging speakers by hand (milestone 2) is the
  remedy; a check that splits a label whose voice prints form two groups is the next step
  if real recordings show it. (2026-11-09: a saved meeting's voices can now be renamed
  and merged by hand. A merge joins two labels that are one person; it cannot part two
  people Sortformer gave one label. That needs a split, which was left out: see
  [0002](0002-hex-by-default.md), "Features the window leaves out".)
- A meeting recorded with system audio is a call even when everyone is in the room and
  nothing plays: the microphone is "You" for all of them. A meeting in a room needs "Mic
  only" in the title bar's source menu. macOS records All apps by default.
- Names show about a second after the words (the hold), and on a call the person's own
  words wait up to about 1.5 s while the other side talks.
- **Open:** meetings of an hour, energy, and Windows were not measured. (2026-11-12: the
  speaker research measured a public set with 2 to 10 speakers; its open points are under
  "Nemotron 3 for more than four voices".) Real in-room recordings with 3 to 5 people are the evidence the room
  merges need.

## Choosing the speaker model (Settings)

Settings, Speech and speakers, offers Automatic or either checkpoint for two roles: live
and after the meeting (`attune_app::engine_choice`). Automatic is the decision above:
Nemotron 3 on a Mac, the four-voice checkpoint elsewhere, for both. Nemotron 3 is not
offered live where it cannot keep up (no GPU: every build but the Mac's), with that
reason beside it; after the meeting either runs anywhere, at the offline preset. Each
speaker model gets its own engine thread on first use (`SpeakerEngines`), so live and
after can differ; a meeting records which ran (`meeting.json`'s `engines`), and its final
pass runs that one. A choice applies from the next meeting. Choosing a latency preset
(`sortformer-low`, `sortformer-high`) stays a testing switch (`ATTUNE_SPEAKER_MODEL`),
not a setting.

Not built: rerunning a saved meeting's speakers with another model. The recorded names
make it possible: set `final_speakers` in the package, put its stage back to `live` and
hand it to `Finisher::finish`.

## How to bring back what was cut

- **The research's harness beyond what `bench/` keeps** (2026-11-12). The speaker
  research for more than four voices also ran engines the app does not use (NVIDIA's
  NeMo-Speech.cpp runtime, Microsoft FASTDIAR, a voice-print clustering hybrid, speakrs,
  an offline clustering pipeline), a two-process version of the beside workload with
  thread caps per engine, a helper that gave each command a deadline and checked nothing
  was left running, Linux container scripts, and report generators. None was landed:
  `bench/recordings` serves every engine through `bench/diar`, and the beside workload
  runs in one process as the app does, which finishes on its own. To compare another
  engine, implement `attune_diar::SpeakerModel` for it (`bench/diar/README.md`); to cap
  threads, set them in that engine's settings, as the app would.

- **Sortformer v2.1 on the Mac.** It is a choice in Settings (above), live and after the
  meeting; `ATTUNE_SPEAKER_MODEL=sortformer` (or `sortformer-low`) forces it for testing,
  and `Checkpoint::automatic` in `crates/attune-diar/src/sortformer.rs` picks the default
  per system.
- **Nemotron's Q8_0 file** (106 MB, same repository and revision as the F16) is a
  one-line change to `catalog::NEMOTRON_DIAR`; its publisher reports parity with F32 on
  AMI headset audio, but the over-four report measured 76.2 % against F16's 95.4 % on
  AMI ES2004a's distant microphone, so it needs a measurement on distant rooms first.
- **Nemotron on the CPU.** The ported family runs only NVIDIA's published geometries
  (offline 30.4 s and low latency 1.04 s); the report ran a longer-buffer geometry on
  CPU-only Linux (`nemotron-cpu-high`, about 6 s to a name). Adding it is a preset in
  `vendor/patches/transcribe.cpp/0004-nemotron3-diarization.patch`
  (`resolve_stream_params`), a `Latency` for `Checkpoint::Nemotron`, and a parity check
  against the whole-recording run, as `tests/sortformer.rs` does for the others.
- **The donor's extras** left out of the patch: its `TRANSCRIBE_NEMOTRON3_DIAR_PRESET`
  override and `small` validation preset, the full-context parity dumps and the converter
  script (glimpse-hq/transcribe.cpp@2877ec0, `src/arch/nemotron3_diar/` and
  `scripts/convert-nemotron3_diar.py`).

- **FluidAudio on the Mac.** A Swift bridge (`attune-app`'s macOS modules, after Hex's
  bridges) that runs FluidAudio's diarizer behind `attune_diar::SpeakerModel`, chosen by
  `app_model` (a third `Checkpoint` choice) on macOS. Its re-runs need the re-run API this decision removed: the
  policy's `reruns`, `rerun_due` and `rediarized` with `Rerun`, `SpeakerModel::same_voice`,
  and the engine's `diarize_later`, all in `crates/attune-diar` at commit `49c95f6`. The
  quality check scores it with `--speakers`, and the "app" configuration is the bar.
- **Re-runs and label rules** (15 s settle, merge proposals) are a `LabelPolicy`
  on that API; the ledger already applies `History` and `Remap` events.
- **Telling a call from a room by the system audio.** Until 2026-11-10 `SpeakerWorker`
  started every meeting as a room and turned it into a call, for good, once the system
  audio carried remote speech for 1 s within 2 s (`CALL_SPEECH`, `CALL_WINDOW`), so a room
  recorded with All apps kept its voices apart; the cost was a room label on the person's
  words before the other side spoke. It needs the worker at commit `dae79f1`
  (`crates/attune-core/src/session/owner.rs`, with `LevelMeter::system_active_frames`
  in `echo.rs`) and `LabelPolicy::stream_ended`, which gave
  the second stream's voices new IDs (`crates/attune-diar/src/policy.rs` there).
- **Sortformer on both tracks** (99.9 % right speaker on calls in the report, for a second
  stream: +3.4 s CPU and +168 MiB per 3 minutes) covers a call with two people at this
  computer: the worker would keep the microphone stream instead of ending it.

## Revisit when

Real recordings of rooms with 3 to 5 people show merges or misses, a call with more than
four remote people matters, or a speaker engine without the four-voice cap appears on
transcribe.cpp. (2026-11-12: Nemotron 3 removed the cap on the Mac up to eight.) Revisit
the Mac's choice when Nemotron beside two recognizers (`bench/quality/beside.py`) loses
packets or lags the words past their target, an hour-long meeting, or a meeting of more
than eight people shows a problem, and Linux's when a
preset of Nemotron's keeps up on the CPU.
