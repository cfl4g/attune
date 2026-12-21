# 0002. Hex by default

**In plain English.** When Hex already solves a problem, we copy how Hex does it. We take
another way only when it is something the product needs, or when a measurement shows it
is better. Settings and rules that are not Hex's are where we start testing, not facts we
must keep.

## Status

Accepted. "Copy Hex first" is in the plan of 2026-11-08. The user approved the full rule on
2026-11-09. Updated 2026-11-11: the user treats Attune as the app in its own right, so
no other app is a reference for what a feature does; this record's rule that took one as
the specification for features is withdrawn.

## Context

**Hex** ([anomalyco/hex](https://github.com/anomalyco/hex)) is the Rust and Rune app by the
Rune team. It ships on macOS, Linux and Windows. It is built for dictation first. Meetings
are two tracks, the microphone ("You") and the other side ("Them"), with no speaker
detection.

Each new piece of Attune met a choice, often for a parameter: a window length, a turn
rule, a label rule, how to record a call. Most of the parameters it started from were
never measured against an alternative. Copying them all would carry untested choices
into the app. Copying Hex everywhere would drop things the product needs.

## Decision

- **Hex by default.** Copy its approach, and cite the Hex file and commit in a comment (for
  example "after Hex's `src/transcription/engine.rs` (anomalyco/hex@e8cbeb9)"). Say where
  and why we differ ([`AGENTS.md`](../../AGENTS.md), "Purpose").
- **Another way only where:**
  - it is a product requirement: multi-speaker detection, words with timings, and the live
    meeting before background work; or
  - it measured better.
- **Parameters that are not Hex's are starting points to test**: turn and passage rules,
  label settle and re-run rules, capture mixing, the package format, and the rule for
  replacing live words with the final pass.
- **A shared quality check decides** between them: word error rate, word error rate with
  speakers, first-word delay, and label stability, on synthetic and public-dataset meetings.

## Evidence

Few choices against Hex were measured. These were:

- **560 ms speech windows, against Hex's default of 1,040 ms.** With the same model and
  engine, first text arrived 1,569 ms after speech started at 560 ms, against 2,429 ms at
  1,040 ms (median of 5 runs each, the 122.7 s synthetic meeting, real-time feed;
  FluidAudio's Core ML engine: 1,546 ms). The longer window was more accurate in a smaller
  check (9 word edits against 14 on 69.8 s of audio, 3 runs) and needs less compute. We
  chose 560 ms, because live words are the product. `attune-asr` measured first words at
  1.50 s on the same meeting (PR #6).
- **Multi-speaker detection** is a product requirement. Hex has none, so there was nothing
  to copy. See [0006](0006-speaker-detection.md).
- **Word timings.** Hex's stream wrapper returns text only. The transcript needs word
  times to place words, build turns and match speakers.
- **Live priority.** Hex runs dictation first and meeting chunks in the background. In
  Attune the live meeting comes first; the final pass and the language models wait.

Everything else follows Hex until measured: the engine thread, prewarm and idle unload,
capture supervisors, model pins, the status item, publication, goldens and benchmarks.

The first comparisons on the quality check are mixed capture against Hex's two tracks with
echo suppression, and label settle and re-run rules (FluidAudio's, with a 15 s settle)
against labels that never change. Both are part of [0006](0006-speaker-detection.md).

## Consequences

- The quality check must exist and be trusted before a parameter that is not Hex's can
  win. Until a comparison reports, code that carries one says that it is a starting point.
- Hex is optimised for dictation. A Hex default may serve a meeting badly in a way no
  measure catches yet. Product requirements guard the known cases.
- Hex takes no pull requests and moves fast. We copy approaches at a pinned commit and own
  the copy from then on.

## Features the window leaves out

Added 2026-11-09, with the meeting library in the window. Each of these is left out on
purpose, with the way back:

- **Projects** (a Projects section in the sidebar). Left out by
  the user's brief. A project ID in `meeting.json` (a new format version), a project list
  beside the meetings folder, and a sidebar section above Recents grouping by it.
- **Split a voice, and Reassign This Passage** (on a row's menu): the fix when Sortformer
  gives two people one label
  ([0006](0006-speaker-detection.md)). A `SpeakerEdit::Reassign { turn, speaker }` that
  `MeetingStore::edit_speakers` applies as a closed speaker segment over the turn's span
  (`SpeakerEvent::Segments`, which the ledger already takes), offered on a row's menu.
- **A row's speaker menu**: Rename and Merge from a speaker's name in any row; here they
  are on the voice chips above the transcript. Rows are lazy, so the
  menu would be one `rune_kit::Menu` built outside the list and opened at the pressed
  row's point (`Menu::at`), with `screen::Menu::Voice` as its state.
- **Shortcuts** (⇧⌘N New meeting, ⌘K Search). A window `on_key`
  on the root in `screen::view` matching those keys and calling `Ui::new_meeting` and
  `Ui::show_search`.
- **Unread dots** on meetings changed since they were last opened. A seen set kept beside
  `settings.json`, and a dot on Recents rows whose meeting changed since it was last
  opened.

## Revisit when

- The quality check shows a Hex default losing on something people notice.
- A new product requirement conflicts with a Hex approach.
- Hex changes an approach we copied for a reason that applies to Attune.
