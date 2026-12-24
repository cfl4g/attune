# 0002. Proven defaults, changed by measurement

**In plain English.** Attune starts from proven, simple approaches for infrastructure and
defaults, and changes them only when a product requirement demands it or a measurement
shows a better result. Unmeasured parameters are starting points for testing, not fixed
rules.

## Status

Accepted, 2026-11-08. Updated 2026-11-11: Attune defines its own features, with no other app as a
specification or reference.

## Context

Each new piece of Attune met a choice, often for a parameter: a window length, a turn
rule, a label rule, or how to record a call. Most initial parameters were never measured
against an alternative. Adopting defaults blindly would miss what a meeting recorder needs,
while inventing custom parameters without measuring would carry untested choices into the
app.

## Decision

- **Start from proven defaults.** Use straightforward, established patterns for the engine
  thread, prewarm and idle unload, capture supervisors, model pins, the status item,
  publication, goldens and benchmarks ([`AGENTS.md`](../../AGENTS.md), "Purpose").
- **Change a default only where:**
  - it is a product requirement: multi-speaker detection, words with timings, and the live
    meeting before background work; or
  - it measured better.
- **Unmeasured parameters are starting points to test**: turn and passage rules,
  label settle and re-run rules, capture mixing, the package format, and the rule for
  replacing live words with the final pass.
- **A shared quality check decides** among candidate parameters using word error rate, word
  error rate with speakers, first-word delay, and label stability, on synthetic and
  public-dataset meetings.

## Evidence

These choices were measured against the engine defaults or driven by product requirements:

- **560 ms speech windows, against transcribe.cpp's default of 1,040 ms.** With the same
  model and engine, first text arrived 1,569 ms after speech started at 560 ms, against
  2,429 ms at 1,040 ms (median of 5 runs each, the 122.7 s synthetic meeting, real-time
  feed; FluidAudio's Core ML engine: 1,546 ms). The longer window was more accurate in a
  smaller check (9 word edits against 14 on 69.8 s of audio, 3 runs) and needs less
  compute. We chose 560 ms, because live words are the product. `attune-asr` measured first
  words at 1.50 s on the same meeting (PR #6).
- **Multi-speaker detection** is a product requirement. See
  [0006](0006-speaker-detection.md).
- **Word timings.** Streaming text alone is not enough. The transcript needs word times to
  place words, build turns and match speakers.
- **Live priority.** In Attune the live meeting comes first, so the final pass and the
  language models wait.

Everything else stays on its initial proven defaults until measured: the engine thread,
prewarm and idle unload, capture supervisors, model pins, the status item, publication,
goldens and benchmarks.

The first comparisons on the quality check are mixed capture against two-track capture with
echo suppression, and label settle and re-run rules (FluidAudio's, with a 15 s settle)
against labels that never change. Both are part of [0006](0006-speaker-detection.md).

## Consequences

- The quality check must exist and be trusted before a new parameter can win. Until a
  comparison reports, code that carries an unmeasured parameter marks it as a starting point.
- Dictation-oriented defaults can serve a meeting badly in a way no measure catches yet.
  Product requirements guard the known cases.
- Attune owns every pattern it adopts and evolves each one on its own measurements.

## Features the window leaves out

Added 2026-11-09, with the meeting library in the window. Each deferred feature below notes
how to restore it:

- **Projects** (a Projects section in the sidebar). Deferred from the initial library scope.
  A project ID in `meeting.json` (a new format version), a project list
  beside the meetings folder, and a sidebar section above Recents grouping by it.
- **Split a voice, and Reassign This Passage** (on a row's menu): the fix when Sortformer
  gives two people one label
  ([0006](0006-speaker-detection.md)). A `SpeakerEdit::Reassign { turn, speaker }` that
  `MeetingStore::edit_speakers` applies as a closed speaker segment over the turn's span
  (`SpeakerEvent::Segments`, which the ledger already takes), offered on a row's menu.
- **A row's speaker menu**: Rename and Merge can open from a speaker's name in any row,
  whereas here they sit on the voice chips above the transcript. Rows are lazy, so the
  menu would be one `rune_kit::Menu` built outside the list and opened at the pressed
  row's point (`Menu::at`), with `screen::Menu::Voice` as its state.
- **Shortcuts** (⇧⌘N New meeting, ⌘K Search). A window `on_key`
  on the root in `screen::view` matching those keys and calling `Ui::new_meeting` and
  `Ui::show_search`.
- **Unread dots** on meetings changed since they were last opened. A seen set kept beside
  `settings.json`, and a dot on Recents rows whose meeting changed since it was last
  opened.

## Revisit when

- The quality check shows a default losing on something people notice.
- A new product requirement conflicts with a current default.
- An upstream engine or framework change justifies re-measuring a default.
