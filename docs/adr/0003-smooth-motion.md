# 0003. How Hex gets smooth motion, and the UI rules we adopt

**In plain English.** Hex feels smooth because its view code almost never runs while
something moves or scrolls, and when its data changes, the screen changes in one frame.
Rune does the first part for every app; Hex adds the discipline. We copy that discipline
and measure it the way the user experiences it: at the pace of a real meeting, with the
real engines running, from inside the app.

## Status

Accepted, 2026-11-08. The user reset the bar the same day: "No transcripts will ever be that
fast. The important aspect is just buttery smooth animations that do not lag."

## Context

The user's goal for the window is "buttery smooth animations that do not lag". The first
probe drove the window with bursts of updates far faster than any meeting. That is not
what people see, so the bar moved to meeting pace: a replayed meeting, new words about
every half second, and the real engines running.

Two independent research runs read Hex's source (at anomalyco/hex@24eb49c and @534b342)
and Rune's, and one ran Hex's signed 3.3.0 release. Neither measured how much each
mechanism contributes.

## What Hex does

**Rune gives every app the base:**

- One frame per display refresh, paced by a display link.
- At most two frames in flight.
- Nothing is drawn while the window is covered.
- Animations are retained springs, so the view does not run during motion.
- Scrolling moves what is already built and does not run the view.
- One draw call per frame.

**Hex adds discipline:**

- Named springs per gesture, with shorter exits.
- Hover is instant everywhere. A list row selects on the press.
- State that arrives late lands at once instead of fading in.
- Meters and other fast values are Rune `Live` values, so they never run the view.
- `poll` reports a change only when something visible changed. Wakes are scheduled
  (`wake_after`), not polled every frame.
- All real work runs on named threads. The runtime publishes state only when it changed.
- Reduced Motion is respected.
- Benchmarks drive the real window through its accessibility tree and record p50 and p95,
  dropped frames, CPU and GPU per gesture.

## Decision

The window follows these rules ([`docs/architecture.md`](../architecture.md), "The window"):

1. **The view runs only on a visible change**: a new snapshot revision, a new filter, or the
   person moving to or from the latest words. The session publishes only when the snapshot
   changed.
2. **Per-packet values stay out of the snapshot.** The level meter and the recording clock
   are Rune live values that a worker thread sets.
3. **The transcript is lazy.** Rune's `virtual_rows` builds only rows near the viewport.
   Each row is keyed by passage and memoised on the whole passage.
4. **Motion follows Hex's design system**: named springs, shorter exits, instant hover,
   action on press, and Reduce Motion respected.
5. **Heavy work never runs on the main thread.** Models are prewarmed before recording
   starts.
6. **Smoothness is measured inside the app**, from display-link targets and Metal's
   presented times, at meeting pace with the real engines. A change to what the window
   draws, or a Rune bump, reruns the probes ([`AGENTS.md`](../../AGENTS.md), "The frame probe").

**The bar:** no visible hitch during any animation (scrolling, the Jump to latest glide,
rows appearing, drafts settling, panels, the meter), and movement starts on the next frame
after input. Dropped-frame counts under bursts are not the gate.

## Evidence

- **Screen capture cannot judge 120 Hz.** It saw about 98 distinct frames a second against
  120 display-link ticks on a smooth test layer. So the app measures its own frames.
- **Hex at rest** used 1.5 % of one core and 296 MB with its settings window open.
- **A memo keyed on less than the passage shows stale words.** A row memoised on text length
  kept the old word when a correction had the same length. `replay_same_turn_alpha_to_bravo`
  guards it.
- **Burst probe, busy Mac** (PR #5): 2,000 passages, words arriving one at a time, a load
  average of 20 to 27, 144 Hz. Median 11 dropped frames per run, and a worst frame of 25 ms.
  The app's own encode time per frame stayed small (p99 1.2 to 1.7 ms). This result led to
  the new bar.
- **Meeting probe, quiet Mac** (PR #10, `scripts/meeting-probe`): the real capture and
  speech engine play the synthetic meeting behind 2,000 passages. A script scrolls and
  clicks as a person would. 5 runs, load average 2 to 3:

| | Missed refreshes per run |
| --- | --- |
| Jump to latest glide | 0 in every run |
| Scrolling | median 0 (0 to 3) of about 1,170 |
| Following new words | median 0 (0 to 1) of about 4,520 |

In the same runs, 504 of 505 inputs moved the transcript in the first frame after them.
Input to that frame's refresh: p50 18.9 ms, worst 36 ms. Words appeared 1.80 s after their
speech began (median); the session and window add about 50 ms of that.

- **Busy Mac, same probe:** missed refreshes recur at the speech model's 560 ms chunk
  period. The main thread is waiting for a drawable while the model uses the GPU. With the
  model on the CPU, following got far worse (median 266 missed per run). So the model stays
  on Metal, and the remaining stall is GPU sharing.

## Consequences

- **The window shares the GPU with the speech model** ([0001](0001-rust-and-rune.md)). On a
  loaded machine, or with two speech streams (one per capture track,
  [0006](0006-speaker-detection.md)), refreshes can be missed. This is the main open risk.
- The rules are habits, not lints. Tests guard some of them: the element-tree tests check
  that the meter repaints without running the view, and the replay test guards the memo.
  Review guards the rest.
- Every new animated surface (panels, speaker views, the Live Map) needs the same rules and a
  probe run.
- Only macOS was measured. Rune's pacing on Windows and Linux is untested.
- **Deferred: one selection glide across the whole sidebar.** The sidebar's selection is a
  marker in each of its two lists (New meeting and Search, then the scrolling Recents), so
  it glides between rows of one list and fades from one list to the other. To bring back
  one glide across both, put a single marker in the sidebar's column placed with
  `Cx::window_layout` of the selected row; that read runs the view again on every frame the
  sidebar scrolls, so measure a sidebar scroll first. A shared-element flight
  (`El::matched`) draws above the rows while it flies and hides their labels, so it does
  not fit.

- **Deferred: a draft's slant easing upright.** Rune bakes a synthetic oblique into each
  glyph's raster (a boolean `Span::italic`), so a slant cannot spring. A settling draft
  instead fades its slanted copy off the upright words in place (`transcript::draft_el`).
  To bring the ease back, once Rune can animate a span's skew, draw the tail with that
  skew and spring it to zero, and drop the copy.

## Revisit when

- The meeting probe misses refreshes on a quiet machine.
- A Rune bump changes pacing or animation.
- A new screen or animation lands, or two capture tracks run two speech models at once.
