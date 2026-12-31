<p align="center">
  <img src="docs/assets/attune-logo.png" alt="Attune" width="380" />
</p>

<p align="center">
  <strong>Local macOS meeting recorder and live meeting intelligence, written in Rust with <a href="https://github.com/anomalyco/rune">Rune</a>.</strong>
</p>

Attune records your microphone and system audio, displays a live transcript with speaker labels in English or Danish, maps topics and alerts during the conversation, and writes summaries and action items when you stop. Speech recognition, speaker detection, and both language models all run locally on your Mac without cloud APIs. Attune is inspired by [Hex](https://github.com/anomalyco/hex).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/live-map-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/live-map-light.png">
  <img alt="Attune live recording with speaker cards, Live Map, agenda progress, and topic timeline" src="docs/assets/live-map-light.png" width="100%">
</picture>

## Features

### Recording and setup

- Record in **Call** mode (your microphone as "You" and remote participants from system audio), **In room** mode (microphone only, with multi-speaker detection), or **Listen only** mode (system audio only).
- Switch between English (`EN`) and Danish (`DA`) per meeting, with dedicated live and final-pass speech models.
- Set a title, location, context, project, meeting type, summary format, and agenda items, or pick an upcoming event **From Calendar** to pre-fill the title and agenda.
- Start, pause, and stop recordings from the menu bar, or respond to a prompt when a background call starts.
- Import audio files with **Import Recordings…** (decoded and joined automatically) or existing text with **Load Transcript…**.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/meeting-setup-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/meeting-setup-light.png">
  <img alt="New meeting setup with title, project, meeting type, summary format, language, and audio source" src="docs/assets/meeting-setup-light.png" width="100%">
</picture>

- Keep a compact, always-on-top floating mini window with the live transcript and a quick note box (`⌘N`) visible during calls or presentations.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/mini-window-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/mini-window-light.png">
    <img alt="Floating mini window showing live transcript and Add a note bar" src="docs/assets/mini-window-light.png" width="460">
  </picture>
</p>

### Live meeting intelligence

Powered locally by **Attune Lightning 4B v3.2** on a bundled `llama-server`:

- **Live Map** tracks topics as the conversation moves, summarizes each topic, lists open and closed loops, marks agenda items done, and plots topics and speakers on a live timeline.
- **Live Alerts** flags moments inline in the transcript and collects them in the Alerts tab using custom alert rules (such as pricing questions, blockers, or decision-maker handoffs).
- Detect up to eight speakers in real time, track each speaker's talk-time share, and rename or merge speakers in one click while you record.
- Take timestamped notes during a meeting and filter the live transcript without losing your place.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/live-alerts-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/live-alerts-light.png">
  <img alt="Live Alerts flagging moments inline in the transcript and in the Alerts side panel" src="docs/assets/live-alerts-light.png" width="100%">
</picture>

#### Labs

Optional live features you can toggle in **Settings → Labs**:

- **Recall from past meetings** surfaces relevant snippets from earlier meetings and any local **Context folders** you add.
- **Participant sentiment** tracks conversational stance across turns (`neutral`, `supportive`, `curious`, `uncertain`, `skeptical`, `concerned`, `frustrated`).
- **Talk-balance nudge** flags lopsided speaking time during a meeting.
- **Automatic speaker naming** detects spoken introductions in English and Danish and assigns names to speaker labels.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/settings-labs-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/settings-labs-light.png">
    <img alt="Settings Labs showing Recall, Participant sentiment, Talk-balance nudge, Automatic speaker naming, and Context folders" src="docs/assets/settings-labs-light.png" width="760">
  </picture>
</p>

### After the meeting

- A background final pass runs automatically after you stop recording for higher transcription and speaker accuracy, with Dock progress and optional completion notifications.
- **Attune Gemma 4 E4B v2** writes a local summary in any built-in or custom **Summary Format**, with timestamped links back to the transcript, editable sections, version history, and **Copy Summary / Recap**.
- The **Follow-up** tab extracts action items (with owners and due dates), decisions, and open questions. Open action items carry over to your next meeting and can be sent straight to **Apple Reminders**.
- Continue a saved meeting later, run the final pass again in another language, or hand-correct passages (corrections are preserved across re-transcriptions).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/meeting-summary-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/meeting-summary-light.png">
  <img alt="Saved meeting with final transcript, Summary tab, and topic timeline" src="docs/assets/meeting-summary-light.png" width="100%">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/meeting-outcomes-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/meeting-outcomes-light.png">
  <img alt="Saved meeting Follow-up tab showing action items with owners and due dates and decisions" src="docs/assets/meeting-outcomes-light.png" width="100%">
</picture>

### Library, projects, and exports

- Group related meetings into **Projects** with shared instructions, domain vocabulary terms, and capture defaults.
- Pin or archive meetings, and search across transcripts, notes, and summaries (`⌘K`).
- Configure custom **Meeting Types**, **Summary Formats**, **Terms** (recognition vocabulary), and **Alert Rules**.
- Export transcripts as Markdown, plain text, or JSON, or use **Export Audio…** to mix microphone and system audio into a single M4A (AAC) or WAV file.

## Local models

All models run locally on Apple silicon, download on first use into `~/Library/Application Support/Attune/Models`, and are verified by SHA-256. You can inspect, download, or remove unused models in **Settings → Models**.

| Role | Model | Notes |
| --- | --- | --- |
| English (live) | Parakeet Unified English | Streaming live transcription |
| English (final) | Parakeet v3 | Background final pass |
| Danish (live) | Nemotron 3.5 | Streaming live transcription |
| Danish (final) | Whisper large-v3 turbo + Silero VAD | Background final pass |
| Speakers | Nemotron speaker model | Up to 8 voices on Apple silicon |
| Live meeting | [Attune Lightning 4B v3.2](https://huggingface.co/cfl4g/attune-lightning-4b-gguf) | Fine-tuned for Live Map, Alerts, Recall, Sentiment, Live You coach, and speaker naming (`Q4_K_M`, 2.74 GB) |
| Post-meeting summary | [Attune Gemma 4 E4B v2](https://huggingface.co/cfl4g/attune-gemma4-e4b-gguf) | Fine-tuned for summaries and outcomes (`Q4_0`, 5.16 GB) |

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/settings-models-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/settings-models-light.png">
    <img alt="Settings Models listing speech, speaker, and meeting intelligence models" src="docs/assets/settings-models-light.png" width="760">
  </picture>
</p>

## Install

Requires an Apple silicon Mac running **macOS 15 or later**.

1. Download the latest DMG from [Releases](https://github.com/cfl4g/attune/releases), or build one locally:

   ```sh
   scripts/package-app.sh    # prints dist/attune-<version>-macos-arm64.dmg
   ```

2. Open the DMG and drag **Attune** to Applications. Its bundle identifier is `com.g0nz.attune`.
3. Releases are not notarized by Apple. On first install from a downloaded DMG, clear the quarantine flag once:

   ```sh
   xattr -dr com.apple.quarantine "/Applications/Attune.app"
   ```

4. Open Attune. The first time you use a language, Attune downloads its speech and speaker models (about 1.6 GB for English, plus about 1.6 GB for Danish). Language models for Live Map and post-meeting summaries download on demand.
5. Press **Record** and grant microphone and system-audio permissions when macOS prompts. Calendar and Reminders permissions are requested only if you use those features.

Meetings are stored as packages in `~/Documents/Attune/Meetings` and models in `~/Library/Application Support/Attune/Models`.

## Build and develop

You need a Mac or Linux machine with [rustup](https://rustup.rs) (the Rust toolchain in `rust-toolchain.toml` installs automatically). On macOS, the app scripts also need Xcode Command Line Tools (`xcode-select --install`) and `cmake` (for bundling `llama-server`).

```sh
cargo build --locked
```

On Debian or Ubuntu Linux, install the native build tools and libraries first:

```sh
sudo apt-get install -y \
  build-essential cmake pkg-config \
  libasound2-dev libfontconfig1-dev libssl-dev libwayland-dev libxkbcommon-dev
```

To build the Linux `x86_64` release tarball with a bundled Vulkan `llama-server` (`scripts/package-linux.sh`), also install:

```sh
sudo apt-get install -y ca-certificates curl git glslc patch libvulkan-dev spirv-headers
```

### Run

```sh
cargo run --locked -p attune-app
```

To drive the real capture pipeline from a WAV file at real-time pace (synthetic or public-dataset audio only):

```sh
ATTUNE_AUDIO_FIXTURE=/path/to/file.wav cargo run --locked -p attune-app
```

Build the macOS app bundle or DMG:

```sh
scripts/build-app.sh      # target/app/Attune.app (ad-hoc unless ATTUNE_CODESIGN_IDENTITY is set)
scripts/package-app.sh    # dist/attune-<version>-macos-arm64.dmg
```

Set `ATTUNE_CODESIGN_IDENTITY` to a keychain signing identity and `ATTUNE_NOTARY_PROFILE` to a `notarytool` profile for signed or notarized builds.

### CLI and headless tools

```sh
cargo run --locked -p attune-cli -- list
cargo run --locked -p attune-cli -- synth 20 > meeting.jsonl   # synthetic meeting events
cargo run --locked -p attune-cli -- replay meeting.jsonl       # replay through the session
cargo run --locked -p attune-cli -- export-audio <id> out.m4a  # mixed recording (or out.wav)
```

Render scenes headlessly:

```sh
cargo run --locked -p attune-app -- --list-scenes
cargo run --locked -p attune-app -- --snap recording.png --scene recording --theme light
cargo run --locked -p attune-app -- --tree tree.json --scene recording
```

### Test and checks

```sh
scripts/check
```

This script runs `cargo fmt`, crate-boundary checks, `clippy -D warnings`, the test suite (under `cargo-nextest` if installed), `cargo-deny`, and the macOS app bundle check. Pass test filters to run a subset, such as `scripts/check replay`. Install optional tools with `brew install cargo-nextest cargo-deny`.

Regenerate golden screenshots after UI changes and inspect every changed PNG before committing:

```sh
ATTUNE_UPDATE_GOLDENS=1 cargo test --locked -p attune-app --test golden
```

### Frame probe

Attune measures its own frame pacing at 120/144 Hz:

```sh
cargo build --locked --profile perf -p attune-app
target/perf/attune-app --frame-probe frames.jsonl --native --trace trace.jsonl
target/perf/frame-report trace.jsonl
```

Add `--gate` to fail if any frame drops. CI runs the headless equivalent in `crates/attune-app/tests/probe.rs`.

## Further reading

- [`docs/architecture.md`](docs/architecture.md): crate responsibilities, data flow, and contracts.
- [`docs/danish.md`](docs/danish.md): Danish speech recognition measurements.
- [`AGENTS.md`](AGENTS.md): engineering rules, checks, and testing conventions.

## Licence

Attune's own source code is released under the [MIT License](LICENSE). Bundled third-party components, fonts, helpers, and crates keep their own licences, listed in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md). Downloaded AI models are distributed under their own licences and are not covered by Attune's licence.
