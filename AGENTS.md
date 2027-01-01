# Attune Agent Guide

## Purpose

Attune is a macOS meeting recorder with a live transcript and speaker
detection, as one Rust program with a [Rune](https://github.com/anomalyco/rune) interface.

One rule decides most questions:

- **Start from proven defaults.** Reuse established patterns in this codebase (threads,
  capture, model ownership, the status item, publication, goldens, benchmarks) unless a
  product requirement or a measurement calls for another design. When a parameter is not yet
  measured against an alternative, mark it as a starting point.

Comments say what the code does and why in its own terms: a rule, a number and the
measurement that chose it.

Standing rules:

- **No helper sentences.** Put no explanatory sentence under a control, a field or a
  section. Where something needs explaining, use a tooltip or a help control. Exception:
  the live one-line mode description under the recording Source toggle.
- **The earlier Swift app is not a spec.** Do not cite it as a spec or reference in
  comments, docs, UI text or file formats; describe the wanted behaviour directly. The
  reader for old saved meetings (`swift`) stays as it is.
- **Build the smallest thing that meets the target.** When you cut or defer something,
  add a short note to the relevant ADR on how to bring it back.
- **Judge quality on real recordings.** Speech and speaker quality is judged on open
  real recordings whose licence is checked and that no model under test was trained on.
  Do not tune against synthetic results.
- **Local models only.** Intelligence features run on the built-in local model runtime
  (`attune-agents`). Add no hosted models and no network services.
- **Coalesce live decision calls through `LiveBatcher`.** Every live worker that calls
  `/v1/systemone` on `Attune Lightning 4B v2` (`LiveMapper`, `Alerts`, `Sentiment`,
  `Recall`, `SpeakerNames`, and any new live feature) must go through the shared
  `attune_agents::LiveBatcher` so sibling workers share one prefill per settled passage
  instead of competing for parallel slots on the GPU.

`docs/adr/` explains past decisions; it does not bind new ones. Do not read it as part of
normal work: open only the one record for an area, and only when your change would alter a
decision recorded there. A Proposed record decides nothing, and the user's current
instructions override any record. If evidence contradicts a record, say so in the PR and
update the record in the same PR.

Work in the open: no real meeting audio or transcripts anywhere, only synthetic or
public-dataset audio. A plain-English summary goes first in every PR description.

## Architecture map

`docs/architecture.md` describes the contracts in plain English. In short:

| Crate | Holds | Thread it runs on |
| --- | --- | --- |
| `attune-core` | Domain types (`transcript`), stream time (`time`), meeting types (`meeting_types`), summary formats (`summary_formats`), the transcript ledger (`ledger`), a call's tracks merged (`tracks`), the session state machine and owner thread (`session`), publication (`publish`), engine traits (`engine`), the echo check (`echo`), fakes (`fake`), the clock (`clock`) and environment (`config`); meeting packages (`store`), their topics, outcomes and alerts (`topics`, `outcomes`, `alerts`), a meeting's terms (`terms`), projects and the project brief (`projects`), the final pass's thread (`finish`), saved and old Swift meetings (`meeting`, `swift`), meetings made from imported recordings and transcripts (`import`), the transcript without fillers (`cleanup`), exports (`export`; the recording mixed to M4A or WAV, `audio_export`) and the meeting library (`library`), a transcript corrected by hand (`correction`) | `attune-session` and the worker threads it starts, `attune-finisher`, `attune-library` |
| `attune-audio` | Capture: microphone and system audio (macOS: every app, or the call app), together or alone, the timeline that lines their tracks up, the WAV fixture, the audio writer; imported recordings decoded and joined (`import`) | `attune-capture-*` supervisors, `attune-capture`, `attune-audio-writer` |
| `attune-asr` | The speech engine: Parakeet Unified on transcribe.cpp, the model download, the final pass, Danish live refinement (`refine`) | `attune-speech-engine`, fed from `attune-speech`; `attune-refine` |
| `attune-diar` | The speaker engine thread, swappable backends and the label policy, the final pass's speakers (the speaker worker that routes the tracks is `attune_core::session::SpeakerWorker`) | `attune-speaker`, `attune-speaker-engine` |
| `attune-agents` | The local model runtime: built-in language models, the `llama-server` child, its client; a meeting's setup and agenda (`meeting`), the Live Map (`live_map`, `LiveMapper`), Map Meeting (`MeetingMapper`), the alerts (`alerts`, `Alerts`), the outcomes and summary after a meeting (`synthesis`, `Synthesis`) | `attune-live-map`, `attune-map-meeting`, `attune-alerts`, `attune-synthesis`, `attune-model-server` |
| `attune-app` | The Rune window (the sidebar, the live meeting and its side panel, saved meetings, search), the Settings, Meeting Types and Summary Formats windows, Import Recordings… and Load Transcript… (`import`), the macOS shell (status item, permissions, single instance), the frame probe | main, `attune-import` |
| `attune-cli` | `attune list`, `show`, `export`, `export-audio`, `transcribe`, `replay` and `synth`: the core without a window | main |
| `attune-quality` | The quality check: test meetings through the real capture, speech engine and ledger, scored (WER, cpWER, delays, label changes) | its own threads, outside the app |

Data flows one way: capture → engine workers → session → snapshot → window. The window
sends commands back; it never edits a snapshot. The session publishes a new snapshot only
when something in it changed.

## Contracts other crates build against

All in `attune-core`; change them only with a PR that updates every caller and
`docs/architecture.md`.

- `engine::{AudioSource, SpeechRecognizer, Diarizer}`, their events, `AudioPacket` and
  `PacketSink`; `finish::{FinalTranscriber, FinalDiarizer, FinalPass}` (each told the
  engine the meeting names), and
  `Finisher::take_back`, which Continue calls before it claims a meeting, and
  `Finisher::transcribe_again` (`finish::Again`), which runs a saved meeting's final pass
  again in another language.
- `transcript::{Word, Stability, Turn, TurnId, Passage, PassageId, SpeakerId, SpeakerRemap}`.
- `session::{Phase, Command, Session, SessionSnapshot, Publisher, SessionHandle, Saving,
  EngineFactory, Engines, Recognizers, Recording}` (`Recognizers` says which tracks a
  meeting has: the microphone, the system audio alone, or a call's two) (`Command::Continue` records more of a saved
  meeting, in the session's language, which becomes the meeting's; the factory is told whether a recording is new or continued;
  `Command::Speakers` renames and merges voices while one records, and the snapshot's
  `speaker_names` shows them; `Command::Details` sets a recording meeting's title, location
  and context (`store::MeetingDetails`), published in `SessionSnapshot::details` and saved
  at Stop),
  `finish::FinalTranscriber`, `language::Language` and
  `terms::Terms`, which the engine factory and the final pass take.
- The recorded event file format (`engine::TimedEvent`, JSON Lines): replay tests and the
  fake engines read it.
- The meeting package (`store`: `meeting.json` format version 8, with the engines it was
  made with, `store::MeetingEngines`, which the final pass runs, the stretches the
  person corrected, `correction::Correction`, which a final pass in its language keeps, and
  optional `location` and `context` (`store::MeetingDetails`, `MAX_LOCATION`, `MAX_CONTEXT`),
  `audio.wav`,
  `active.lock`, `topics.json`, `outcomes.json`, `alerts.json`, `notes.json`) and `MeetingStore::audio_path(id)`, where the engine
  factory records a meeting; `topics::Topic`, what `topics.json` keeps, by stream time, with `topics::MapDetails`
  (the loops closed, the themes, the agenda's progress) beside it;
  `outcomes::MeetingOutcomes`, what `outcomes.json` keeps (its `Brief::unmapped` asks
  the outcomes to map an imported meeting first, its `Brief::summary_format` holds the
  `summary_formats::SummaryFormat` (re-exported as `outcomes::SummaryFormat`) the summary
  is written in, which `Synthesis::summarize` and `Synthesis::generate_with_format`
  change; an outcome's due date is `outcomes::Due`, as said or set; `MeetingOutcomes::summaries`
  keeps every summary as an `outcomes::SummaryVersion`, the last the current one, which
  `Library::edit_summary` (`outcomes::SummaryEdit`) edits or restores as a new version;
  version 3 of the file; version 4 keeps in `Brief::meeting_type` the type the meeting ran
  with, a built-in by its ID and one of the person's whole; version 5 keeps custom
  summary formats whole in `Brief::summary_format` and `SummaryVersion::format`, while
  built-ins remain string IDs), and `alerts::MeetingAlerts`, what
  `alerts.json` keeps: the alert rules (`alerts::Rule`, with its `Level`) the meeting
  ran with and each `alerts::Alert` naming its rule, by stream time, and `notes::Note`, what `notes.json` keeps
  (version 2: a note added after the meeting has no time; version 1 still reads), which
  `Library::add_note` and `Library::edit_note` (`notes::NoteEdit`) write. A change to the document is a new format version that still reads version 1
  (`crates/attune-core/tests/fixtures/attune`); version 2 added the meeting's language,
  version 3 the names the person gave speakers, version 4 the terms it was recognized with,
  version 5 its project and whether speaker detection was off, version 6 its corrections,
  version 7 its location and context, version 8 whether it is pinned or archived.
- Meeting types (`meeting_types::MeetingType`, `LookFor`): the built-in ones, read only,
  and the person's own, in `settings.json` (`meeting_types`), each field cut to its limit
  by `MeetingType::new`, which the passes read from the brief.
- Summary formats (`summary_formats::{SummaryFormat, CustomSummaryFormat, CustomSection,
  SummaryLength, IncludedOutcomes}`): four built-in formats, read only, and the person's
  own, in `settings.json` (`summary_formats`), each field cut to its limit by
  `CustomSummaryFormat::new`; a meeting keeps a custom format whole in its outcomes brief
  and summary versions.
- Projects (`projects::Project`, one file each in the meetings folder's `.projects`: `id`,
  `name`, `instructions`, `terms`, `createdAt` and `captureDefaults`) and the project brief (`projects::brief`), which the summary takes.
- The library (`library::{Library, LibrarySnapshot, OpenMeeting, Project}`), its speaker
  edits (`store::SpeakerEdit`), transcript corrections (`Library::correct`,
  `correction::TranscriptEdit`), outcome edits (`Library::edit_outcome`,
  `outcomes::OutcomeEdit`), summary edits and restores (`Library::edit_summary`), note
  edits (`Library::edit_note`), search hits in notes and the current summary
  (`library::Field::Note`, `library::Field::Summary`), projects and filing (`Library::create_project`,
  `Library::save_project`, `Library::delete_project`, `Library::file`), a title set
  (`Library::set_title`: a suggested one from `outcomes::Written::title`, or Rename),
  details set (`Library::set_details`, `store::MeetingDetails`: title, location and context
  together), a
  meeting moved to the Trash (`Library::trash` with a `store::Trash`, refused with
  `StoreError::InUse` while in use), and the action
  items carried over to the next meeting (`LibrarySnapshot::carried_over`), which the
  window reads and sends.

## Rules the checks enforce

`scripts/check` runs them all locally (and through `scripts/signoff` on macOS).
`.github/workflows/ci.yml` runs the Linux, Windows, and hosted macOS checks on GitHub.

- **Formatting:** `cargo fmt` (rustfmt.toml).
- **Lints** (`[workspace.lints]` in `Cargo.toml`; every crate has `[lints] workspace = true`):
  - `unsafe_op_in_unsafe_fn`, `unused_must_use`: deny.
  - `unsafe_code`: deny. Pure crates also say `#![forbid(unsafe_code)]`. A platform bridge
    (`attune-app/src/macos.rs` and its `macos/` modules, `attune-audio/src/macos.rs`) allows
    it on its own module, and every unsafe block there has a `// SAFETY:` comment
    (`clippy::undocumented_unsafe_blocks`).
  - `clippy::unwrap_used` and `clippy::expect_used`: fail outside tests. Return an error or
    handle the case. Tests may unwrap (`clippy.toml`); an integration test file allows it at
    its top, because its helpers sit outside `#[test]`.
  - `clippy::disallowed_methods` (`clippy.toml`): read the environment only in
    `attune_core::config`, and the time only through `attune_core::clock::Clock`, so timing
    code runs under `ManualClock` in tests.
  - Clippy runs with `-D warnings`: a warning fails the check.
- **Crate boundaries:** `attune-core`, `attune-asr`, `attune-diar`, `attune-agents` and
  `attune-cli` may not depend on Rune, winit, wgpu or objc2.
- **Dependencies** (`deny.toml`, cargo-deny): permissive licences only (plus MPL-2.0); no
  known vulnerability; crates only from crates.io and the pinned Rune repository.
- **Pinning:** the toolchain in `rust-toolchain.toml` (Rune's), git dependencies by `rev`,
  `Cargo.lock` committed and every cargo command `--locked`, GitHub Actions by commit SHA.

## Running the checks

```sh
scripts/check                 # fmt, crate boundaries, clippy, every test, cargo-deny
scripts/check replay golden   # fmt and boundaries, then only tests matching the filters
NEXTEST_PROFILE=ci scripts/check   # CI's longer timeouts
```

Exit codes: 10 fmt, 11 clippy, 12 tests, 13 cargo-deny, 14 crate boundaries, 15 app
bundle (macOS only: `scripts/test-app-identity.sh`), 16 third-party notices
(`scripts/third-party-notices --check`). Tests run
under cargo-nextest (`.config/nextest.toml`); a hung test is killed and named. Without
nextest the script falls back to `cargo test` and says so. Install the tools with
`brew install cargo-nextest cargo-deny`.

## Before a change is merged

A merge requires a passing `signoff/macos` status on Forgejo (`scripts/signoff` on
that exact commit). Branch pushes run `Quick checks (Linux)` on GitHub as early
information, and a merge does not wait for GitHub.

- Finish your edits, commit them, push the branch once, and run `scripts/signoff` on
  that pushed commit as the last step. `scripts/signoff` runs `scripts/check` itself,
  so do not run `scripts/check` separately on the same commit right before it.
- `scripts/signoff` takes several minutes. Run it in the background, and run only one
  signoff at a time on a Mac (`scripts/signoff` refuses a second concurrent run).
- A signoff applies to one exact commit. Any new commit, amend, or rebase needs a new
  signoff. When several waiting changes are stacked, test and sign off the top branch
  of the stack once.
- If `scripts/signoff` fails, fix the cause and re-run it. Never post the commit status
  by hand, skip tests (or set `ATTUNE_SKIP_*`) to pass it, or report a change as signed
  off without checking the status:
  ```sh
  scripts/signoff --check            # check HEAD
  scripts/signoff --check <commit>   # check a specific commit
  ```
- After merging, the full Linux and Windows jobs (`Quick checks (Linux)`,
  `Linux GPU and goldens`, `Linux speech and speaker models`, and `Windows`) run on
  `main`. A newer push cancels an in-progress push run on `main` so back-to-back
  merges test together. Whoever merges checks the `main` run afterwards and fixes or
  reverts any failure before merging anything else.
- Do not wait for the hosted macOS job on GitHub, and do not dispatch extra CI runs
  by default. For a change likely to break Linux or Windows (platform code, build
  scripts, native dependencies, or packaging), you may dispatch `ci.yml` on the branch
  once before merging.
- Docs-only changes (touching only documentation such as `README.md`, `AGENTS.md`, or
  files under `docs/`, and no file compiled in, packaged, or read by a test) do not
  need a macOS signoff.
- On a machine that is not a Mac, or without Forgejo credentials (`tea` login or
  `FORGEJO_TOKEN`), leave `scripts/signoff` to someone with a Mac and say so in the
  handoff.

## Testing ground rules

- Every screen has a golden screenshot and an element-tree test; every live behaviour has a
  replay test. Test through public interfaces and assert what a person would see.
- **Element-tree tests** (`crates/attune-app/tests/screen.rs`): build the screen in a
  headless `rune::Runtime` and read `rt.elements()` by key. Keys are listed in
  `screen::keys`; rows are `passage-<id>`, their text `text-<id>`. The sidebar, saved
  meetings and search (`tests/library.rs`) run on a real library thread reading copies
  of the synthetic packages, so an edit goes to disk and back.
- **Scripted input** (`tests/input.rs`): `rt.pointer_down/up`, `rt.key`, `rt.wheel` on the
  headless runtime. The same events work as Rune scripts:
  `attune-app --script s.json --tree out.json`.
- **Replays** (`tests/replay.rs`): a recorded event file (`tests/fixtures/*.jsonl`) drives
  the `Session`, which publishes as the owner thread does; assert the element tree after
  each event. Make fixtures by hand or with `attune synth N`.
- **Golden screenshots** (`tests/golden.rs`, references in `tests/golden/`): each scene
  renders offscreen and is compared with its PNG, allowing the last-bit differences GPU
  drivers make. **Any change to what the window draws updates the goldens in the same PR,
  and every changed image is looked at before it is committed.** Regenerate with
  `ATTUNE_UPDATE_GOLDENS=1 cargo test --locked -p attune-app --test golden`. A mismatch
  writes `<name>.actual.png` beside the reference; CI uploads them as an artifact. Without
  a GPU adapter goldens skip, unless `ATTUNE_REQUIRE_GPU` is set (CI sets it).
- **New scenes** go in `crates/attune-app/src/scenes.rs`; `attune-app --snap out.png
  --scene NAME` renders one, and `--list-scenes` lists them.
- A regression test must fail before the fix: check that it does, and that it fails for the
  reason you expect.

## The audio fixture

`ATTUNE_AUDIO_FIXTURE=/path/to/file.wav attune-app` plays the WAV at real-time pace in
10 ms chunks, looping, instead of opening any device. It goes through the real capture path (supervisor, resampler,
timeline, writer), so tests and benchmarks drive the real pipeline without recording anyone.
It is the microphone track; `ATTUNE_SYSTEM_AUDIO_FIXTURE` adds a second WAV as the
system-audio track when the source records other apps, so a call's two sides can be two
files, and Mic only stays a room. All apps only plays no microphone file: the system
audio's, or without one the first file as the system audio.
Use synthetic or public-dataset audio only. A fixture drives tests and timing, never a
quality judgement (see Standing rules). Capture tests that need a device failing or
moving use a scripted fake `Input` (`crates/attune-audio/tests/capture.rs`).

## Meetings on disk

The live app saves each meeting at Stop as a package in `ATTUNE_MEETINGS_DIR` (else
`~/Documents/Attune/Meetings`), runs the final pass in the meeting's language
(Parakeet v3, or Whisper for Danish; downloaded on first use) in the background, and recovers interrupted meetings at launch. It reads the Swift
Attune's meetings from `ATTUNE_SWIFT_MEETINGS_DIR` (else `~/Documents/Attune/Sessions`)
and never writes there. Tests and manual runs point both at temporary folders holding the
synthetic packages in `crates/attune-core/tests/fixtures`; never at real meetings.

```sh
ATTUNE_MEETINGS_DIR=/tmp/m ATTUNE_SWIFT_MEETINGS_DIR=/tmp/s cargo run --locked -p attune-cli -- list
```

The CLI's outputs have goldens in `crates/attune-cli/tests/golden`; regenerate with
`ATTUNE_UPDATE_GOLDENS=1 cargo test --locked -p attune-cli --test cli` and read every
changed file before committing it.

## The app bundle

```sh
scripts/build-app.sh          # target/app/Attune.app, ad-hoc signed, hardened runtime
scripts/package-app.sh        # dist/attune-<version>-macos-<arch>.dmg
scripts/test-app-identity.sh  # build, check, and check that the checks refuse defects
```

The bundle is `Attune` (`com.g0nz.attune`); macOS keys its privacy grants, preferences
and Application Support folder to that identifier, and the bundle check refuses any other
name or identifier. Its identity is in
`scripts/app-identity.sh`, its Info.plist, icon and entitlements in `app/`. Signing reads
`ATTUNE_CODESIGN_IDENTITY` and notarization reads `ATTUNE_NOTARY_PROFILE` (a notarytool
keychain profile) from the environment. Without them the build is ad-hoc and runs only on
this Mac. Never commit an identity, a key or a profile. The scripts stop at a local file
and publish nothing. `ATTUNE_RELEASES_REPO` (`owner/name`, in `scripts/app-identity.sh`)
names the GitHub repository whose releases the app offers as updates; unset, it never
checks (`crates/attune-app/tests/updates.rs` runs the check against a fake feed).

### Cutting a release

Forgejo (`https://git.g0nz.com/cfl4g/attune`) is the source of truth for PRs and merges
and push-mirrors to GitHub (`cfl4g/attune`). `.github/workflows/ci.yml` runs
`Quick checks (Linux)` on mirrored branch pushes, runs all four Linux and Windows jobs
on `main` pushes (a newer push replaces an in-progress push run), runs the hosted
`macOS` job nightly when `main` changed since the last passing hosted macOS run
(`scripts/ci-decide.py --mode nightly-macos`), and runs the full matrix on manual
`workflow_dispatch` (or `macos_only=true`). Pushing a tag `v<version>` mirrors to
GitHub and runs `.github/workflows/release.yml`, which verifies that the exact release
commit passed all four Linux and Windows jobs in `ci.yml` (`scripts/ci-decide.py
--mode release-gate`), runs hosted `macOS tests` unless that exact commit already
passed hosted macOS CI, builds and packages the macOS DMG (`scripts/package-app.sh`),
Linux x86_64 tarball (`scripts/package-linux.sh`), and Windows x86_64 MSI
(`scripts/package-windows.ps1`), and publishes the release only once all checks and
builds succeed. Dispatching `release.yml` manually (`workflow_dispatch`) builds
downloadable artifacts without running the release CI check or pre-release macOS
tests, and without publishing a release.

1. Set `version` in `[workspace.package]` in `Cargo.toml`, run `cargo update --workspace`
   so `Cargo.lock` follows, push the PR branch, run `scripts/signoff` on a Mac
   (GitHub's `macos-15` runner skips hardware Metal tests via
   `ATTUNE_SKIP_METAL_TESTS=1`), and merge it to `main`.
2. Wait for `main`'s Linux and Windows CI to pass on that exact commit (`main` must be
   green before a release), and then tag that commit and push the tag:
   `git tag v0.2.0 && git push origin v0.2.0`. A tag with a `-` (`v0.2.0-rc.1`) is
   published as a prerelease, which the update check skips. If you want the hosted
   macOS test pass finished before tagging, run `ci.yml` via `workflow_dispatch` with
   `macos_only=true` on that commit first.

The run stops before it builds when the tag does not name the version in `Cargo.toml`:
the app reports that version, and the update check refuses a DMG whose app has another.
Rerunning a release publishes only what is missing and leaves already-published assets
untouched. `.github/workflows/retry-hosted-runner.yml` (`scripts/retry-hosted-runner.py`)
checks every 15 minutes and re-runs failed jobs when GitHub cancels a hosted runner
before any step starts due to arm64 capacity limits (up to 8 attempts on `main` CI
pushes, nightly schedules, and manual dispatches, and 24 on Release, with a 10-minute
cooldown).

GitHub repository secrets and variables (Settings > Secrets and variables > Actions):

- `SIGNING_CERT_P12` (the `.p12`, base64) and `SIGNING_CERT_PASSWORD`: sign the macOS app
  and DMG from a temporary per-run keychain that the job deletes on exit while restoring
  the user's default keychain and keychain search list. A self-signed identity works: it
  keeps the signature's requirement stable, so updates install and privacy grants carry
  over. Without them the app is ad hoc, and an ad-hoc copy cannot install updates.
- `APPLE_ID`, `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD` (an app-specific password):
  notarize the macOS app and DMG. They need a Developer ID Application identity in
  `SIGNING_CERT_P12`; the run fails when they are set without one.
- `ATTUNE_ALLOW_UNSIGNED_RELEASE` (optional variable, `true`): opt in to publishing an
  unsigned or unnotarized macOS release. Without it, missing signing or notarization
  secrets fail the run before building.
- `ATTUNE_MACOS_RELEASE_BUILD` (optional variable, `local`): skip the hosted `macos` job
  in `release.yml`. When `linux` and `windows` succeed on a tag push, `publish` creates or
  updates a **draft** GitHub release with the Linux and Windows artifacts and stops (it
  never publishes without a macOS DMG, and fails clearly if a separate
  `ATTUNE_RELEASES_REPO` is configured). Unset the variable to switch back to hosted
  `macos-15` builds publishing all three platforms together.
- `RELEASES_REPO_TOKEN` (optional secret, a fine-grained GitHub token with Contents read
  and write on that repository alone), with the optional repository variable
  `ATTUNE_RELEASES_REPO` (`owner/name`), also publishes the release there and stamps it
  into the macOS app for in-app update checks. When `ATTUNE_RELEASES_REPO` is unset,
  the public GitHub repository itself is stamped into the macOS app.

#### Releasing in local macOS mode

When `ATTUNE_MACOS_RELEASE_BUILD=local` is set on GitHub:

1. Tag and push the release commit as usual (`git tag v0.2.0 && git push origin v0.2.0`),
   and confirm the tag reached GitHub through the mirror (`gh api repos/cfl4g/attune/git/ref/tags/v0.2.0`)
   before waiting for the GitHub `Release` workflow to finish `linux`, `windows`, and
   `publish`, which creates a draft release containing the Linux and Windows assets.
2. On a Mac with `rustup`, `cmake`, `gh` authentication (`GH_TOKEN`), and the
   `"Attune Release Signing"` identity in the keychain, check out the tag cleanly and run:
   ```sh
   scripts/release-macos-local --repo cfl4g/attune v0.2.0
   ```
   The script verifies that `HEAD` and the GitHub tag point to the same commit, the tree
   is clean, the version matches `Cargo.toml`, and the draft release has all Linux and
   Windows assets; builds and signs the DMG from a fresh temporary checkout of the tag
   commit via `scripts/package-app.sh` (scrubbing inherited `ATTUNE_*` variables,
   stamping `ATTUNE_RELEASES_REPO`, and using the `Release` workflow's run number as
   `CFBundleVersion` to match hosted builds); validates the app bundle and codesign
   signatures; uploads the DMG to the draft; prompts for an explicit typed confirmation
   (`publish <tag>`); and re-verifies the remote tag, draft state, Linux/Windows assets,
   and uploaded DMG SHA-256 immediately before publishing. Pass `--dry-run` to check
   preconditions without building or changing anything remote, or `--draft-only` to
   upload the DMG and leave the release as a draft.
3. To continue and publish an existing draft that already has the macOS DMG (after
   `--draft-only`, a declined confirmation, or a failed publish) without rebuilding or
   replacing any asset:
   ```sh
   scripts/release-macos-local --publish-draft --repo cfl4g/attune --expect-sha256 <sha256> v0.2.0
   ```
   This downloads the draft's DMG, verifies its SHA-256, codesign signature, signing
   identity, bundle version, and architecture, prompts for `publish <tag>`, re-verifies
   everything immediately before publishing, and publishes the draft.
4. To switch back to hosted macOS releases, delete or unset the
   `ATTUNE_MACOS_RELEASE_BUILD` repository variable on GitHub.

## The speech models

Meetings are English or Danish (the title bar's language menu; `attune transcribe
--language`). `attune-asr` downloads each language's models, pinned by SHA-256, on first
use into `~/Library/Application Support/Attune/Models`, or `ATTUNE_MODELS_DIR`: Parakeet
Unified English (live) and Parakeet v3 (final pass), Nemotron 3.5 (live Danish), Whisper
large-v3 turbo and Silero VAD (Danish final pass); 700 to 900 MB each except Silero. All
are pinned by repository, revision, size, and SHA-256 in `attune_asr::catalog`.
`docs/danish.md` has the Danish measurements; ADR 0005 says how to bring back
the Danish Whisper fine-tune.
Its real-model tests (`crates/attune-asr/tests/model.rs` and `danish.rs`, and `attune
transcribe` in `crates/attune-cli/tests/cli.rs`) skip with a message when a model is
absent, and a skipped test counts as passed: when a change touches speech, run them with
`ATTUNE_REQUIRE_MODEL=1`, which downloads what is missing and makes them fail instead.
`cargo run --locked -p attune-asr --example fetch-model` fetches every model, the speaker
model below included.

transcribe.cpp is vendored with Attune's patches in `vendor/` (`vendor/README.md`): never
edit `vendor/transcribe.cpp` by hand; change a patch in `vendor/patches/transcribe.cpp`
and run `scripts/vendor-transcribe-cpp --write` (`--check` says whether the copy matches).
When dependencies, Rune, transcribe.cpp, or llama.cpp change, regenerate
`THIRD_PARTY_NOTICES.md` with `scripts/third-party-notices --write` (`--check` verifies it
is up to date and runs in CI).

```sh
ATTUNE_REQUIRE_MODEL=1 cargo test --locked -p attune-asr --test model --test danish
scripts/bench-speech          # 3 runs: first words, inference time, memory (macOS)
```

The benchmark plays the synthetic meeting (`scripts/synthetic-meeting.py`, macOS `say`) at
real-time pace through `ATTUNE_AUDIO_FIXTURE` and the live recognizer. Rerun it after any
change to the speech path, with nothing else busy, and report the median and range.

## The speaker model and bench

The speaker backend is transcribe.cpp's streaming Sortformer (`attune_diar::Sortformer`,
pinned in `attune_asr::catalog`), with labels that never change (ADR 0006): on a Mac the
Nemotron 3 Diarization checkpoint (199 MB, F16, up to eight voices; upstream
`nemotron3_diar` with `0004-nemotron3-diar-legacy-gguf.patch` for the pinned GGUF), elsewhere the
four-voice one (139 MB). On a call the microphone is "You" and the speaker model hears
the other side; in a room it hears the microphone (`attune_core::session::SpeakerWorker`).
`ATTUNE_SPEAKER_MODEL=nemotron` (or `sortformer`, `sortformer-low`, `sortformer-high`,
`one-voice`) picks one for testing. Its real-model tests, both checkpoints, skip without
the model like the speech model's:

```sh
ATTUNE_REQUIRE_MODEL=1 cargo test --locked -p attune-diar --test sortformer
```

`bench/diar` is the shared quality check for speaker detection: any backend and label
policy of `attune-diar` over the real recordings in `bench/recordings` (36 public
recordings, two to ten people, pinned by SHA-256; its README says which are a fair test
of which engine), scored the bake-off's way, with the prefix probe. Rerun it after any
change to the speaker path and report the table; its README has the commands. The
synthetic meetings only check the harness; do not tune against them. `bench/quality/beside.py` checks that a
speaker engine keeps up beside a call's two recognizers at real-time pace, and
`bench/quality/name_trace.sh` shows which event changed a shown name.

## The language models

`attune-agents` runs on llama.cpp's `llama-server` (built from pinned `v1.3.0` with
`vendor/patches/llama.cpp/0001-decision-prefix-cache.patch`), which the app bundle
carries on Apple silicon (`scripts/bundle-llama-server.sh`). Elsewhere, and in
`cargo run`, it uses `ATTUNE_LLAMA_SERVER` or `llama-server` on the `PATH`. One model is
resident at a time: `H2O-Lightning-4B` (`h2o-lightning-4b`, `POST /v1/systemone`) runs
the Live Map during recording (and its finish at Stop) and live alerts; Gemma 4
(`gemma4-26B` or `gemma4-E4B`, picked in Settings) runs post-meeting work: Map Meeting,
Map Again, import mapping, outcomes, summaries and titles. Its tests start a scripted
fake server; the real-model test skips unless the model and a server are present:

```sh
cargo run --locked --release -p attune-agents --example fetch-language-model -- h2o-lightning-4b
cargo run --locked --release -p attune-agents --example fetch-language-model -- gemma4-E4B
ATTUNE_LLAMA_SERVER=/path/to/llama-server cargo test --locked -p attune-agents --test real_model
```

The Live Map (`live_map::decision::Mapper`, wired to `live_map::topic_nlp::TopicNlpIndex`,
driven by the `attune-live-map` thread) is tested against the fake server with recorded
`/v1/systemone` replies (`tests/live_map.rs`). Evaluation runs at three levels:

1. **Question suite (`bench/decisions/run.py`)**: answer-keyed meetings frozen once per
   settled passage (`bench/decisions/capture.sh` via `examples/capture-decisions.rs`),
   holding the exact state, questions and expected answers from the key. Sends every case
   to any `/v1/systemone` server or adapter with no session and no pacing, reporting
   accuracy by question type and by language plus time per request (median and range of
   three runs).
2. **Queue simulation (`bench/decisions/queue_sim.py`)**: combines each meeting's passage
   settle times with measured request times to compute settle-to-map-change delay under
   `each` (one request per passage), `batch` (waiting passages combined) and `newest`
   (skip older waiting passages), and the share within the 3 s target (95%).
3. **Real-time replay (`examples/live-map.rs`)**: run for the chosen design only, not for
   sweeping models or prompts:

```sh
ATTUNE_LLAMA_SERVER=/path/to/llama-server cargo run --locked --release -p attune-agents \
    --example live-map -- crates/attune-agents/tests/fixtures/sales-call.json gemma4-E4B
```

Conditions for a timed run: mains power (`pmset -g batt`), awake (`caffeinate -s`), and no
other model server or heavy job running. Recapture the frozen suite with
`bench/decisions/capture.sh` whenever the session, passage settling rules or Live Map
state shape changes.

A meeting too long for one outcome request is read in parts (`synthesis::parts`). After a
change to the outcome or summary passes, run the long public meeting in
`bench/long-meetings` through `examples/outcomes` and report its score against the key.

## The frame probe

Screen capture undercounts frames at 120 Hz, so smoothness is measured inside the app.

```sh
cargo build --locked --profile perf -p attune-app
target/perf/attune-app --frame-probe frames.jsonl --native --trace trace.jsonl
target/perf/frame-report trace.jsonl      # presented intervals (macOS)
target/perf/frame-report frames.jsonl     # display-link target intervals
```

It opens a window recording a fake meeting that starts with 2,000 passages and keeps adding
words one at a time (`probe::probe_meeting`, through the real session thread), glides up 15
screens and back twice while they arrive, logs every frame, prints a report and quits. Run it on a real display with nothing else
busy; CI has no display. The headless version (`tests/probe.rs`) runs in CI and reports CPU
time per frame. The plan's gate for UI changes: no dropped frames and the worst frame inside
the refresh budget; `frame-report --gate` exits 1 when a run misses it.

`target/perf/attune-app --saved-probe frames.jsonl --native --trace trace.jsonl` runs the
same script over a saved meeting of 2,000 passages (the `saved-long` scene), with no
session; `tests/probe.rs` has its headless version.

The meeting probe measures at meeting pace, the user's bar for smoothness: the real capture
and speech engine play the synthetic meeting behind 2,000 passages of history
(`attune-app --meeting-probe`), and `scripts/post-input.swift` scrolls and clicks Jump to
latest as a person would, posting only while the app's window is under the pointer.

```sh
scripts/meeting-probe 5    # missed refreshes while scrolling, gliding and following;
                           # input to first movement; speech onset to words on screen
```

Run it on a real display with nothing else busy and without touching the mouse; it reports
the load average, which bounds what a run can show.

## The quality check

How good the transcript and its speaker labels are, measured one way for every engine and
setting (`crates/attune-quality`, `docs/architecture.md`). A new parameter or design stays
only where it is a product requirement or this check measures it better.

```sh
scripts/quality               # every test meeting, 3 runs, real-time pace: target/quality/summary.md
ATTUNE_QUALITY_DIARIZER=sortformer-low:stable scripts/quality   # with the app's speakers, live ("app")
ATTUNE_QUALITY_SPEAKERS=dir scripts/quality   # with recorded speaker events (bench/quality/)
cargo test --locked -p attune-quality --test gate   # the gate in scripts/check: burst pace, deterministic (model)
```

The meetings come from `bench/quality/make_meetings.py` (macOS voices) and
`ami_excerpt.py` (public AMI audio). Rerun it after a change to capture, speech, the
speaker engine or the ledger, with nothing else busy, and report the median and range.
Speech and speaker labels are judged on real recordings at burst pace:
`ATTUNE_QUALITY_MEETINGS=target/recordings ATTUNE_QUALITY_PACE=burst
ATTUNE_QUALITY_DIARIZER=nemotron:stable scripts/quality 1` (`bench/quality/README.md`).

## Pull requests

- One task, one branch, one PR. A plain-English summary first, then details.
- Follow "Before a change is merged": commit, push once, and run `scripts/signoff` on a
  Mac instead of running `scripts/check` separately on the same commit. Include what
  you ran, what you saw, and the `scripts/signoff --check` result (or note that signoff
  was left to someone with a Mac).
- Changing a contract in `attune-core` changes its callers and `docs/architecture.md` in the
  same PR.
- Bump the Rune rev in its own PR, with the goldens and the frame probe rerun.
