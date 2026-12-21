# 0001. Attune in Rust with Rune, rather than Swift and SwiftUI

**In plain English.** Attune is one Rust program with a Rune window. There
are two reasons. Attune must run on Windows and Linux, and the Core ML speech engines
(FluidAudio, WhisperKit) work only on Apple hardware. Rune also lets us test the interface
without a window on anyone's screen. Smoothness was not a reason: it is reachable in either
framework. On the Mac the choice costs speed: the portable speech engine is 2 to 4 times
slower than FluidAudio's Core ML engine, but it is still far faster than real time.

## Status

Accepted, 2026-11-08.

## Context

The alternative was a Swift core and a SwiftUI window on FluidAudio (Parakeet and pyannote
on Core ML and the Neural Engine), WhisperKit and Nemotron, all Apple-only. The question
was whether Rune should take SwiftUI's place, and whether the core should be Rust, as in
Hex, the Rust and Rune app by the Rune team.

Two independent research runs answered it, each with a working prototype. A cross-check
followed: each run judged the other's findings and reran its numbers. Their first verdict was
no on performance grounds, and a conditional yes for platform reasons. The user then said
that Attune must run on Windows and Linux. That is the platform reason. In the closing
conversation, the user also judged the testability case compelling.

## Decision

- One Rust program: domain core, capture, engines, and a Rune window, copying Hex (see
  [0002](0002-hex-by-default.md)).
- Speech runs on transcribe.cpp, Hex's engine, which runs on Metal, Vulkan, CUDA, ROCm and
  the CPU.
- The core is plain Rust. Only small platform bridges are macOS code ([`AGENTS.md`](../../AGENTS.md),
  "Rules the checks enforce"; [`docs/architecture.md`](../architecture.md), "Crates").
- macOS first, with Linux builds and tests in CI from the first day.

## Evidence

All measurements were made on an Apple M5 (32 GB, macOS 27.2) with the synthetic English
meeting (122.7 s, four `say` voices).

**The interface.** On a bounded transcript screen, rendered offscreen, one update from event
to pixels took 4.58 ms in Rune and 2.42 ms in SwiftUI (median of 5 runs). The cross-check
reran it: 4.57 ms and 3.24 ms. Rune used more memory: 45 against 30 MiB offscreen, and 37
against 24 MiB in a window. Idle CPU was negligible in both. Neither run measured a real
window at 120 Hz: screen capture saw about 98 distinct frames a second against 120
display-link ticks, so it cannot count frames. Smoothness was later measured in this
repository from inside the app ([0003](0003-smooth-motion.md)).

**Testability.** Rune renders a PNG, an element tree or a frame trace without a window,
from the same code the app runs. A unit test can feed it events and scripted input and ask
for one frame at a fixed time step. SwiftUI needs a window and a logged-in session to
render, and its UI tests need the running app. This repository uses Rune's tools for its
goldens, element-tree tests, scripted input and replays ([`AGENTS.md`](../../AGENTS.md), "Testing ground
rules").

**The engines.** Same file, 5 rounds of each variant in alternating order, a fresh process
per run, models prewarmed. Median values:

| | FluidAudio (Core ML) | transcribe.cpp (Metal) |
| --- | --- | --- |
| Live, 560 ms windows: first text after speech starts | 1,546 ms | 1,569 ms |
| Live: inference time for the 122.7 s | 8.1 s | 17.5 s |
| Offline, Parakeet Unified | 685 ms (179× real time) | 1,397 ms (88×) |
| Offline, Parakeet v3 (the final pass) | 325 ms (377×) | 1,247 ms (98×) |
| Peak resident memory | 81–139 MiB | 193–306 MiB |
| Speakers, whole file | 4 of 4 voices, 98.5 % agreement | Sortformer: 3 of 4, about 79 % |

The first words arrive at the same time because the model's look-ahead sets the delay, not
the engine. No interface can show words sooner: from the end of a sentence to the new
snapshot took 712 ms (median), 673 ms of it waiting for the recognizer.

**Portability.** Hex builds one command tree on macOS, Linux and Windows. Rune has macOS,
Win32, X11, Wayland and web backends. Only macOS was measured.

## Consequences

- **Slower on the Mac.** The portable engine is 2 to 4 times slower than Core ML and uses
  about three times the memory. It still runs 25 to 30 times faster than real time, so a
  meeting is not at risk. A Core ML fast path for the Mac stays possible, but it means two
  engines; we start with one.
- **The Neural Engine is lost.** transcribe.cpp runs models on the GPU, which the window
  also uses. On a busy machine, the window waits for the GPU while the model runs
  ([0003](0003-smooth-motion.md)).
- **FluidAudio's speaker detection is lost** unless we bridge to it. See
  [0006](0006-speaker-detection.md).
- **A new core to build** (the same features took about 21,000 lines of Swift, with tests
  and an evaluation suite), at an estimated four to six engineer-months for a Mac-only
  core. The UI and the per-OS work come on top. These are estimates, not measurements.
- **We did not take the staged path the research suggested** (the new engine behind a
  Swift core first, then a Rust core as a separate process, then the Rune UI). We build
  the whole program at once instead.
- **Rune is pre-release.** It changed fast, with about 50 commits in two days, and takes no
  pull requests. We pin one revision and bump it in its own PR ([`AGENTS.md`](../../AGENTS.md)). A fix we need
  waits on its maintainers or lives in a fork.
- **Gaps in Rune:** no macOS status item (we bridge AppKit, as Hex does), no web view, and a
  text selection drops when the selected text is rewritten.
- **Swift does not disappear.** Hex carries about 1,200 lines of Swift bridges. Attune needs
  bridges for permissions, the status item and system audio.
- **Open risk:** Vulkan speed on typical Windows laptops with integrated graphics is not
  measured. It decides whether live transcription keeps up off the Mac.
- **Each Apple-only engine needed a portable replacement:** for Danish
  ([0005](0005-danish-models.md)), for speakers ([0006](0006-speaker-detection.md)), and for
  the language models ([0004](0004-local-models-only.md)).

## Revisit when

- A Windows or Linux machine with typical graphics cannot run live transcription in real
  time.
- Rune stops being maintained, or a fix we need cannot be pinned or carried.
- Windows and Linux stop being requirements.
