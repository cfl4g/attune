# Architecture

## In plain English

Attune is one program. The window, the menu bar icon, audio capture, speech-to-text and
speaker detection each run on their own thread, so the window never waits for heavy work.

One part, the **session**, owns a meeting. It is a small state machine: it knows whether
the meeting is idle, preparing, recording, paused, stopping, finishing, saved or failed. It
takes three kinds of input: commands from the person (Record, Pause, Resume, Stop, the
language the next meeting is spoken in, and the names and merges of its voices),
decisions from the engines (new words, corrected words, who spoke when), and reports from
its workers (ready, finished, failed). After each input it builds a fresh, read-only picture
of the meeting, the **snapshot**, and hands it to the window only when something in it
changed. The window draws the latest snapshot and never edits it.

The engines sit behind three small interfaces: an **audio source** that produces
timestamped sound, a **speech recognizer** that turns sound into words with timings, and a
**diarizer** that says who spoke when and later corrects itself. The audio source is real:
the microphone and, on macOS, the other apps' sound, as two time-aligned tracks, which
the session keeps apart, or either one alone, as the person chooses (see "Capture"
below). The speech recognizer is real too, in the
meeting's language: unless the person picks another model in Settings ("Speech and
speakers", below), Parakeet for English and Nemotron for Danish, which turn the meeting's
sound into words as it is spoken, one recognizer per track (see "Speech" below). Nemotron's
Danish is a rough draft, so a Danish meeting hears each utterance again with the final
pass's Whisper once the speaker pauses, and those words replace the draft (**live
refinement**, always on for Danish, never for English). The
speaker worker is transcribe.cpp's streaming Sortformer: on a Mac the Nemotron 3
checkpoint, which tells up to eight voices apart, elsewhere the four-voice one. On a call
the microphone is one person, "You", and the speaker model tells apart the people on the
other side; in a room it tells apart the voices on the microphone, and with the other
apps' sound recorded alone, every voice in it. A name, once shown,
never changes, and a word shows without a name until the speaker model has reached it
(see "Speakers" below).

The transcript is built from **words** with start and end times. Words become **turns**
(one speaker, no long pause), and turns become **passages**, the rows the window shows. A
turn keeps its ID while its words are corrected or its speaker changes, and a passage's ID
is the ID of its first turn, so a row on screen keeps its place while its text changes.

When a meeting stops, the session saves it as a folder in the meetings folder: the
recording, the transcript, who spoke when, and a little about the meeting. A background
worker then listens to the whole recording again with a slower, more accurate model in the
meeting's language (the **final pass**: Parakeet v3 for English, Whisper large-v3 turbo for
Danish, unless the person picked another) and replaces the live transcript with what it
hears, without holding up
the next meeting. A meeting cut off by a crash is found at the next launch and transcribed
from its recording. A **meeting library** keeps a list of every saved meeting, including
the Swift Attune's old ones (read, never changed), and searches them. The window lists them
in a sidebar beside the live meeting: a person opens one to reread it, names its speakers or
merges two that are one person, copies or exports it, and searches across all of them.
A meeting's row in the sidebar renames it in place, files it in a project (a new one
too) or moves it to the Trash, where the person can get it back; a meeting that records
or is being finished stays, and the window says why.
**Projects** group meetings: the person makes one in the sidebar, renames, edits or deletes
it from its menu there, and files meetings in it (the Swift Attune's show too, read only).
A project keeps instructions for the summary and **capture defaults**, the new-meeting
card's choices that picking it applies. The summary of a meeting in a project is
written knowing what the project's earlier meetings decided (the **project brief**), and
the next meeting in it shows the action items the one before left open. A
saved meeting can be **continued**: Continue asks how it records on (its language, what
to record, the Live Map), then records more of it into the same
package, its saved words first, the new audio, words, speakers and topics after them on
one timeline, and Stop saves and finishes the whole meeting again, in the language it was
continued in. A finished meeting can also be **transcribed again** in another language:
its final pass runs over the whole recording again, and its outcomes and summary are
written again.

Before a meeting the person fills in the **new-meeting card**: an optional title, location
and context, a
project, the type, the summary format, the language and what else to record; under More, whether to tell
speakers apart and whether to run the Live Map, its alert rules and its agenda. The
**terms** are the names, products and jargon meetings use: the person's for every
meeting, set in Settings, and each project's own, set in the project, which come first
for its meetings. The speech engines lean toward those words and every word
that spells one is written the person's way, live and in the final pass; the language
model's outcomes and summary are told how the person spells them (the Live Map reads a
transcript already spelled that way). While the meeting records, the local language
model checks each settled passage
against the meeting's **alert rules**, and again when its words change: the type's own
("Price or terms": "the prospect asks about price…") and the person's, written in
Settings, each with a level (Fewer alerts, Normal, More alerts); the card lists them and
turns one off for the next meeting only. A toast names each new alert's rule at once, it
shows under the passage that raised it and in the side panel's Alerts tab, and the title
bar counts them.

Under the card, **Import Recordings…** makes a meeting from audio or video recorded
elsewhere: the files, chosen several at once, are joined in the order they were recorded
(or the order the person puts them in) into one recording, which the final pass
transcribes as it does a recorded meeting's, showing how far it has come. **Load Transcript…**
makes a finished meeting from a Markdown or JSON transcript. Either way the meeting
takes the card's choices, and its outcomes and summary follow; with the Live Map on, the
model first maps the transcript, so the meeting gets topics and open loops too. A saved
meeting no Live Map heard (the Live Map off, or before there was one) can be mapped later
from its Map tab: **Map Meeting** reads its saved passages the same way, with progress
and Cancel, and saves the map only whole, its transcript and outcomes untouched. A
meeting that has a map, from the Live Map or Map Meeting, can be mapped again the same
way (**Map Again** in its Map tab's header and its More menu, after a question): the
new map replaces the old one whole, and its outcomes, summary and notes stay.

**Models** in Settings discloses the local models Attune runs for the current platform
without exposing manual pickers: **Speech and speakers** (English live/final, Danish
live/final, and Speakers, reflecting the platform's Automatic models) and **Meeting
intelligence** (**H2O-Lightning-4B** for live meetings and **Gemma 4 E4B** for
post-meeting outcomes and summaries). Each row shows its download status or size, live
download progress when fetching, and a **Model card** link to its Hugging Face repository;
**Unused downloads** lists any older downloaded model files left on disk so they can be
removed.

Everything above the window is plain Rust that builds on macOS and Linux; only the menu bar
icon is macOS code.

## Crates

| Crate | What it holds | Platform code |
| --- | --- | --- |
| `attune-core` | Domain types, the transcript ledger and the merged view of a call's tracks, the session state machine, its owner thread and publisher, the engine traits, the echo check, fake engines, the clock and config modules; meeting packages (`store`), the topics and outcomes they keep (`topics`, `outcomes`), the final pass's thread (`finish`), saved meetings and old Swift ones (`meeting`, `swift`), the transcript without fillers (`cleanup`), exports (`export`, and the recording's,
`audio_export`) and the meeting library; a meeting's terms (`terms`), alerts (`alerts`), type (`meeting_types`) and summary formats (`summary_formats`); projects and the project brief (`projects`). | None; `unsafe` forbidden. |
| `attune-audio` | Capture: microphone (cpal) and system-audio supervisors, the timeline that lines the tracks up, the WAV fixture, the audio writer. | `src/macos.rs` only (process tap, permission checks). |
| `attune-asr` | The speech worker's engine and the final pass on transcribe.cpp (vendored with Attune's patches), and which model can play which role for which language (`SpeechModel`): by default Parakeet for English, Nemotron 3.5 and Whisper for Danish. Implements `SpeechRecognizer` and `FinalTranscriber`. | None expected. |
| `attune-diar` | The speaker engine threads, one per speaker model asked for (`SpeakerEngines`), swappable backends (`SpeakerModel`: Sortformer on transcribe.cpp, Nemotron 3 or four-voice, one voice for tests) and the label policy (`LabelPolicy`). Implements `Diarizer` and the final pass's `FinalDiarizer`. | None. |
| `attune-agents` | The local model runtime: the built-in language models, the `llama-server` child that serves them, and a client for its API on this machine; a meeting's setup and agenda (`meeting`), the Live Map, the alerts (`alerts`), and the outcomes and summary after a meeting (`synthesis`). | None. |
| `attune-app` | The Rune window (the sidebar, the live meeting, saved meetings, search), the macOS shell (status item, permissions, single instance), the frame probe. | `src/macos.rs` and its `src/macos/` modules only. |
| `attune-cli` | `attune`: the same core without a window (`list`, `show`, `export`, `export-audio`, `transcribe`, `replay`, `synth`). | None. |

`scripts/check` enforces that `attune-core`, `attune-asr`, `attune-diar`, `attune-agents`
and `attune-cli` never depend on Rune, winit, wgpu or objc2, and CI builds and tests every
crate on Linux, where the macOS module is compiled out.

## Threads

Each subsystem owns its own thread:

| Thread | Owns | Exists today |
| --- | --- | --- |
| main | Rune's event loop and window, the AppKit status item (macOS), native dialogs | yes |
| `attune-session` | One meeting's `Session`: state machine, ledger, revisions; publishes snapshots | yes |
| `attune-models` | The live app's model downloads (`models::Downloads`): the meeting language's models (as the person's choices name them) from launch, and a model picked in Settings, one at a time, each cancellable | yes |
| `attune-speech` | The microphone's `SpeechRecognizer` (or the one stream's, or the system audio's recorded alone); feeds it its track's packets in order | yes (`attune-asr`) |
| `attune-system-speech` | On a call recorded as two tracks, the system audio's `SpeechRecognizer` | yes (`attune-asr`) |
| `attune-speaker` | The `SpeakerWorker`: the `Diarizer` on the room, on the other side of a call, or on the system audio alone; "You" on a call; the tracks' levels | yes (`attune-diar`'s `LiveDiarizer`) |
| `attune-speaker-engine` | One per speaker model a meeting has asked for (`SpeakerEngines`): its loaded model, across meetings; runs live steps for `attune-speaker` and offline runs for the final pass | yes (`attune-diar`: Sortformer, by default Nemotron 3 on a Mac) |
| `attune-speech-engine` | The loaded live model, one language's at a time, across meetings; runs every inference for `attune-speech`. A second engine serves `attune-system-speech` | yes (`attune-asr`) |
| `attune-refine` | A Danish meeting's live refinement, one per recognizer: each finished utterance heard again by the final pass's Whisper, its words handed back to the recognizer | yes (`attune-asr`) |
| `attune-capture-microphone`, `attune-capture-system` | One supervisor per input: opens, resamples, reopens | yes |
| `attune-capture` | The pacer: lines the inputs up and offers 10 ms packets to the queues | yes |
| `attune-audio-writer` | Saves the captured stream as it arrives, so a crash loses nothing | yes |
| `attune-finisher` | The final pass: each saved meeting's recording in its language (Parakeet v3, or Whisper), one at a time, yielding to live work | yes (`attune_core::finish`) |
| `attune-library` | The meeting library: watches the meetings folders, keeps the catalog and search index, saves speaker edits, titles, projects (new, saved, deleted) and filing, moves meetings to the Trash, publishes | yes (`attune_core::library`) |
| `attune-model-server` | The `llama-server` child: stops it after 10 minutes idle | yes (`attune-agents`) |
| `attune-model-log` | Reads the child's output into its log, so it never blocks | yes, two per running server |
| `attune-model-prewarm` | Downloads a model if needed and starts the server ahead of a request | yes, while a prewarm runs |
| `attune-map-meeting` | Map Meeting: one saved meeting no Live Map heard, its passages to the built-in model in order, its map saved whole; one per mapping, on the person's press | yes, while one maps (`attune-agents`) |
| `attune-live-map` | The Live Map: reads the session's published transcript, asks the built-in model about new passages in the background, publishes the map, saves each meeting's topics in its package | yes (`attune-agents`) |
| `attune-alerts` | A meeting's alerts: reads the session's published transcript, asks the built-in model whether each settled passage meets one of the meeting's alert rules, the type's and the person's own (again when its words change), saves the rules and alerts in the package, publishes the alerts | yes (`attune-agents`) |
| `attune-updates` | The update check: the releases feed soon after launch and once a day, in a build that names its releases repository (`attune_app::updates`) | yes |
| `attune-update-install` | Installing a newer release: download, check, swap; then the app restarts | yes, while one installs |
| `attune-import` | Import Recordings… and Load Transcript…: decodes and joins recordings, makes the meeting's package, hands it to the final pass and the outcomes (`attune_app::import`) | yes |
| `attune-audio-export` | Export Audio…: mixes a saved meeting's recording into one M4A or WAV file, reporting the share done; Cancel or quitting stops it and removes what it wrote (`attune_core::audio_export`, `screen/audio.rs`) | yes |
| `attune-synthesis` | A meeting's outcomes and summary: after the Live Map has handed the meeting over at Stop and the final pass has saved it, two requests to the built-in model in the background (a third for a title, when the meeting has none), or for a meeting too long for one request a request per part, one that merges them and the summary, written in the package; the summary alone again when the person chooses another format | yes (`attune-agents`) |
| `attune-reminders` | Send to Reminders: asks macOS for Reminders access the first time (blocking only itself until the person answers), then adds one reminder per action item through EventKit; it never reads, changes or deletes one (`attune_app::reminders`, `macos/reminders.rs`) | yes, from the first send |
| `attune-calendar` | From Calendar: asks macOS for calendar access the first time it is pressed (blocking only itself until the person answers), then reads the events on now or starting in the next 15 minutes through EventKit, not all day, not cancelled or declined; it never adds, changes or deletes one (`attune_app::events`, `macos/calendar.rs`) | yes, from the first press |
| `attune-call-watch` | Background call detection (macOS): polls Core Audio while idle for call apps and browsers using a microphone, confirms over two polls, and opens the floating non-activating call banner (`attune_app::call_watch`, `attune_app::call_prompt`) offering to record in Call mode | yes, when enabled in Settings › General |

How data moves:

```text
  capture thread ──packets──▶ attune-speech        ──speech events (microphone)──▶ ┐
        │        (bounded,    attune-system-speech ──speech events (system)──────▶ │
        │         never waits) attune-speaker      ──speaker events, levels──────▶ ├─▶ attune-session ──snapshot──▶ main
        │                                          ──reports─────────────────────▶ ┘        ▲
        └─ packets missed when a queue is full are counted                                 └── commands
```

## The contracts

These are what other developers build against. They live in `attune-core`; the Rust
doc comments carry the details.

### Time — `attune_core::time::StreamTime`

Time since the start of the meeting's captured audio, in whole microseconds. Every packet,
word and speaker segment uses it. Paused stretches are not on the clock: capture stops while
paused and the next packet continues where the last ended. In JSON it is a number of seconds.

### Domain types — `attune_core::transcript`

- `MeetingId`: a UUID, durable across saves.
- `Language` (`attune_core::language`): what a meeting is spoken in, English or Danish.
  It picks the live and final models. Saved by its code
  (`"en"`, `"da"`); `Language::for_locale` reads a system locale (`da-DK` is Danish,
  anything else English).
- `TurnId`: a number the ledger hands out in order within a meeting. Numbers instead of
  UUIDs keep replays and screenshots deterministic. Reading an old Swift meeting, whose
  turns have UUIDs, numbers its turns by start, `TurnId(1)` first, and keeps the
  UUID of each (`SavedMeeting::turn_for_swift`, `swift_uuid`), so what a Swift note or
  claim cites can be found.
- `Word`: text, start, end, confidence.
- `Stability`: `Draft` (the recognizer may still change it) or `Final`.
- `Turn`: an ID, an optional `SpeakerId`, and its words, each with its stability. A turn is
  one speaker without a pause over 0.6 s. The speaker is `None` while the speaker engine
  has not reached
  the turn's words (the ledger's label hold, below).
- `SpeakerId` and `SpeakerRemap { from, into }`: stable voice IDs and the later finding that
  two are one voice. `SpeakerMap`
  resolves chains of remaps. `SpeakerId::YOU` is the person at this computer on a call,
  shown as "You"; never a diarizer's ID.
- `Passage`: consecutive turns by one speaker, split after a 3 s pause or at 30 s. Its ID
  is its first turn's ID. It carries final text and draft
  text separately, so the window can style the draft tail.

### Terms — `attune_core::terms::Terms`

A meeting's terms: at most 30, each at most 40 characters, 600 in all, each once whatever
its case. `Terms::parse` reads them as typed, separated by commas. `Terms::spell`: a word
that matches a term but for case, hyphens and other punctuation
becomes the term, and so does a run of up to four words that matches it word for word,
counting the parts of "TypeSafe" as words ("type safe," becomes one word "TypeSafe,"
from the first word's start to the last one's end); terms under three letters are left
alone. The speech engines apply it to their words (see "Speech"). Saved as a list of
strings.

### Alerts — `attune_core::alerts::{Rule, Level, Alert, MeetingAlerts}`

A `Rule` is a name, a condition in the person's or the meeting type's own words (`when`)
and a `Level`: how sure the model must be before it fires, Fewer alerts, Normal or More
alerts. An `Alert` is one rule a passage met: the rule's name (`rule`; empty in a file
written before rules were named, when the condition names it), its condition (`when`)
and where the passage starts (`at`, stream time). Kept by time, as topics are, so the
final pass leaves it true. `MeetingAlerts` is what a meeting keeps: the rules it ran
with and its alerts, so an alert still names its rule after the person edits or
deletes it. `alerts::under(alerts, passages, index)` gives
the alerts that show under a passage: each belongs to the last passage starting at or
before its time (one before every passage to the first).

### Meeting types — `attune_core::meeting_types::{MeetingType, LookFor, AgendaTemplate}`

A `MeetingType` is an ID, a name, and the slots the language-model passes read: look-for
kinds (`LookFor`, a name and what counts; outcome extraction and the summary's lists),
alert rules (`Rule`s with their levels; the alerts' thread), summary sections (the
summary's headings), an optional `default_summary_format` (a trimmed `SummaryFormat::id()`
applied when the user picks the type on the new-meeting card or via project capture defaults
with no project summary format), and optional `default_agenda` starter items
(`AgendaTemplate`: a `topic` up to 120 characters and an optional `done_when` up to 160
characters, capped at 12 items with blank topics dropped, pre-filled only when the card's
agenda is empty or still matches the previous type's unmodified starter agenda). It carries
no prompt text of its own and no terms. Seven types are built in and read only
(`MeetingType::built_in`: General, 1:1, HR conversation, Sales call, Interview, Team sync,
Project review; IDs `general`, `one-on-one`, `hr-conversation`, `sales-call`, `interview`,
`team-sync`, `project-review`). Users create custom types from scratch
(`MeetingType::new_blank`: fresh UUID, `"Untitled type"`, empty lists) or by duplicating an
existing type (`duplicate`: fresh UUID, `"… copy"`). `MeetingType::new` and deserialization
cut every field to its limits: at most 60 characters in a name, 8 look-for kinds (a name of
40, a description of 200), 8 rules (a `Rule`'s own limits), 8 sections of 60, and 12 starter
agenda items. A kind without a name, a rule with neither name nor condition, a blank agenda
topic, and an empty heading are dropped, as are repeated kinds and headings regardless of
case. A meeting keeps the type it ran with in its brief (`outcomes::Brief::meeting_type`,
`meeting_types::stored`): a built-in by its ID, and a custom type whole, so editing or
deleting the type never changes a meeting made with it.

### Summary formats — `attune_core::summary_formats::{SummaryFormat, CustomSummaryFormat, CustomSection, SummaryLength, IncludedOutcomes}`

A `SummaryFormat` is either one of four read-only built-ins (`Standard`, `Brief`,
`Detailed`, `DecisionsAndActions`) or `Custom(CustomSummaryFormat)`. A
`CustomSummaryFormat` has a UUID `id`, a `name` (at most 60 characters; fallback
"Untitled format"), a `length` (`Brief`, `Standard`, or `Detailed`), optional
`instructions` (at most 1,000 characters, multi-line), up to 8 `sections`
(`CustomSection`: single-line `title` up to 60 characters with leading `#` stripped and
case-insensitive deduplication, plus optional single-line `instructions` up to 200
characters), and `include` (`IncludedOutcomes`: switches for decisions, action items,
open questions, risks, and the meeting type's look-for kinds). `CustomSummaryFormat::new`
cuts and normalizes every field, and deserialization runs through it; `duplicate` creates
a fresh UUID with "… copy", and `new_blank` creates an empty custom format. Built-ins
serialize as string IDs and custom formats serialize whole, so a meeting's `outcomes.json`
still shows and preserves its format after the format is edited or deleted.

### Engine interfaces — `attune_core::engine`

- `AudioPacket`: mono `f32` samples (shared, not copied), sample rate, start time, and
  which track it belongs to (`AudioKind`): `Microphone`, `System`, or `Mixed` (the
  tracks summed, sent only by a capture asked to mix). The capture contract is in
  "Capture" below.
- `PacketSink`: a source's output. It offers each packet to one bounded queue per consumer
  and never waits; a full queue misses the packet and the miss is counted. Dropping every
  clone closes the queues, which tells the workers the audio ended.
- `AudioSource`: `start(sink)` and `stop()`. Delivers from its own thread. Stream time
  continues across stop and start.
- `SpeechRecognizer`: `prepare()` (load and warm the model before Record completes),
  `feed(packet)` returning `SpeechEvent`s, `flush()` at the end. It takes 16 kHz audio and
  refuses other rates; capture resamples before feeding the engine.
  - `SpeechEvent::Partial(words)`: the live hypothesis; replaces the previous partial whole.
  - `SpeechEvent::Final(words)`: committed words; each replaces every earlier word, draft or
    final, whose time it overlaps. A correction is a final over the same time.
  - `SpeechEvent::Replace { from, to, words }`: the audio from `from` to `to` heard again
    (Danish live refinement): every word, draft or final, whose middle lies in it goes, and
    `words` come in as a final, so a draft word the new words leave uncovered goes too
    Turns and their speakers stay, by the ledger's rules.
- `Diarizer`: `prepare()`, `feed(packet)` returning `SpeakerEvent`s, `flush()`. A `feed`
  after `flush` starts a new stream, whose voices get new IDs: the speaker worker ends the
  room's stream and starts one on the other side of a call that way. The three events:
  - `SpeakerEvent::Segments { closed, open }`: closed segments are added; open segments
    (speech still going on) replace the previous open ones.
  - `SpeakerEvent::Remap(remap)`: a proposed merge (`SpeakerMerge`), which the session
    accepts. The live speaker engine never sends one (labels never change, ADR 0006); the
    person's merges are remaps too (`Command::Speakers`). Should an engine propose them,
    the session would decide which to accept, and refuse to join two named people.
  - `SpeakerEvent::History { segments, until }`: speakers decided again for earlier audio
    (`SpeakerHistory`): they replace every segment before `until`, and a segment crossing
    it keeps its part after it. The final pass applies one
    over the whole meeting.
- `EngineEvent` and `TimedEvent`: any engine decision, and one line of a recorded event
  file (JSON Lines) with the stream time it was decided at. `parse_events` reads a file.
- Fakes (`attune_core::fake`): `FakeAudioSource` (silence, real-time or burst pace),
  `Scripted` (plays a recorded event file back as audio passes each event's time; can fail
  `prepare`), `synthetic_meeting(n)` (a deterministic invented meeting, one final per
  passage), and `live_meeting(length)` (an invented meeting as live engines report it:
  partials and open segments every 560 ms, finals, corrections, remaps; for long-meeting
  benchmarks and tests).

The traits are synchronous on purpose: a worker thread owns its engine and calls `feed` in
order, so an engine is a plain value tests drive directly.

### The ledger — `attune_core::ledger::TranscriptLedger`

Applies engine events and keeps the turns and the passages (`turns()`, `passages()`, both
slices it owns):

- **Incremental rebuild.** Each event works out the first word it can affect (a final's
  replaced and added words; a replace's removed and added words; a partial's drafts; for speaker segments, the first word ending
  after both the changed segments' start and the end of an earlier segment; for a remap,
  the first turn of the voice that moved). Turns are re-assembled only from the turn before
  that word, and passages regrouped only from the
  passage holding the first changed turn. The cost per event stays flat over a meeting:
  `cargo bench --locked -p attune-core --bench ledger` replays a 2-hour `live_meeting` and
  reports the first and last 10 minutes; `tests/ledger_cost.rs` guards it in CI.
- **Turn identity.** A rebuilt turn takes the ID of the earlier turn by the same (resolved)
  speaker it overlaps most, else of one with exactly its span, else a new ID, so corrections
  and speaker changes keep a turn's ID. A turn heard before any speaker was reported
  matches any speaker, so the first segments don't renumber the rows.
- **Speakers.** A word's speaker is the segment that overlaps it most, else the nearest one
  to its middle; ties go to the segment that starts earlier, then to the lower-numbered
  voice, whatever order the segments arrived or closed in. Found by binary search, then
  resolved through remaps. A history rebuilds the turns from the first segment it
  changes, as other speaker events do.
- **Label hold.** A word ending after the latest segment or history the speaker engine
  has sent has no speaker yet: the words from the first such word on form one last turn
  with no speaker, which the window shows without a name. So a name never shows on a word
  before the engine has decided it, and a new person's first words never show under the
  previous one (giving them the nearest speaker instead was the quality report's first
  cause of jumping labels). That turn takes the next
  unused ID without using it up, so numbering does not depend on how often the engines
  report, and a new speaker's row keeps the ID it had while waiting. A draft word that two
  speakers' segments overlap waits too, with the words after it, until its final word
  arrives: the final word's times can put most of it on the other speaker (the rooms'
  remaining jumps, ADR 0006). At Stop, and in a loaded ledger, every word is decided.
- **A shown name stays.** The first rebuild that shows a word under a speaker fixes it:
  later segments (an open one replaced or closed, a tie, a voice heard late over the
  word, a nearer segment) no longer move it, a draft that two voices come to overlap
  does not go back to waiting, and a word that replaces it with the same text and times
  (the draft repeated, made final, or heard again) keeps it. A word whose text or times
  change is a new word and takes its speaker afresh. Only the person's merges (remaps,
  through which the kept speaker resolves) and a history, the final pass deciding the
  speakers again, change it; a loaded ledger keeps each word's saved speaker.
  `apply_all` shows nothing until its end, so it decides each word once, from the
  segments then.
- **Drafts.** A partial replaces every draft; a draft word ending no later than 20 ms after
  the latest final word repeats committed audio and is dropped. `finalize_drafts` makes
  the rest final at stop.
- **Text.** Words are trimmed; closing punctuation (`.,!?;:%)]}»`) joins without a space.
  Stripping SentencePiece's `▁` is the speech
  engine's job.
- **Saving and loading.** `state()` is what a meeting package keeps (turns with their IDs,
  every speaker segment, the accepted remaps); `load(state)` rebuilds the same ledger from
  it, as one change. Applying further events to a finalized ledger loaded from it gives
  what the original would.
- **Two ledgers.** `numbering_after(id)` starts a ledger's turn IDs after `id`, so a
  call's two ledgers never share one; `changed_from()` says where the last change began,
  for the merged view below.
- **Promotion.** `promote(words)` is the final pass: every word is replaced by the final
  pass's words and the turns are assembled again with the speaker segments the ledger has.
  A rebuilt turn keeps the ID of the turn it continues, by the rule corrections follow, so
  what cites a live turn stays attached.

Replay tests of these cases, one synthetic event file each, are in
`crates/attune-core/tests/replay.rs`, with a cut of a public recording's events where two
voices tie over shown words (`notsofar-32020-tie.jsonl`).

### Tracks — `attune_core::tracks::TrackedTranscript`

What the session holds: the microphone's ledger and, from the system audio's first
decision on, the system audio's (turn IDs after `SYSTEM_TURNS`), merged into one list of
turns by start and grouped into passages as one ledger groups its own. A meeting with one
track shows exactly its ledger's turns.

- **Echo hold.** Every microphone turn passes the echo check (`attune_core::echo`) before
  it shows. While the system audio was
  quiet over it (no 20 ms frame above −55 dB from 0.2 s before it to its end), it shows at
  once. While the system audio was talking, it waits until both tracks' levels reach
  1.5 s past its end, then shows unless the check calls it echo: the signal says bleed,
  or, when the signal cannot tell, its words repeat the other side's within 1.5 s. This
  removes the quality report's second cause of jumping labels (the other side's voice,
  heard by the microphone, shown under "You" before its own words arrive); it costs up
  to about 1.5 s on the person's words only while the other side talks.
- **Shown stays shown.** A turn once shown never goes; words it gains later are judged
  on their own.
- **Levels.** The speaker worker measures both tracks in 20 ms frames
  (`echo::LevelMeter`) and sends them about every 100 ms (`Input::Levels`); the session's
  `EchoEnvelope` keeps them.
- **Saving.** `state()` saves the merged turns. On a call the microphone's "You" segment
  is saved as the spans of the turns that showed, so the final pass gives "You" only to
  what the person said. A loaded transcript has one list of turns, whatever its tracks.

### The session — `attune_core::session`

Phases (`Phase`): Idle, Preparing, Recording, Paused, Stopping, Finalizing, Saved,
Failed(reason).

| From | Input | To | Effect for the owner thread |
| --- | --- | --- | --- |
| Idle, Saved, Failed | Start | Preparing (new meeting) | PrepareEngines(meeting ID): make engines and workers in the session's language; each prepares |
| Idle, Saved, Failed | Continue(meeting ID) | Preparing (that meeting) | ContinueEngines(meeting ID): claim its package, report its saved transcript, then make engines and workers as for Start, in the session's language |
| Preparing | Earlier { transcript, names } | Preparing | — (a continued meeting's saved transcript comes first; it keeps its voices' names) |
| Idle, Saved, Failed | SetLanguage(language) | (same) | — (the next meeting's language) |
| Preparing, Recording, Paused, Stopping | Speakers(edit) | (same) | — (a voice renamed, or merged into another: shown at once, saved at Finalize) |
| Preparing | Workers(list) | Preparing | — (the meeting's workers, when not the default Speech and Speaker) |
| Preparing | every worker Ready | Recording | StartCapture |
| Recording | Pause | Paused | PauseCapture |
| Paused | Resume | Recording | ResumeCapture |
| Preparing, Recording, Paused | Stop | Stopping | StopCapture: stop the source, close the workers' queues; each flushes |
| Stopping | every worker Drained | Finalizing (drafts become final, every speaker decided, held turns judged) | Finalize: save the package, hand it to the final pass, then Finalized |
| Finalizing | Finalized | Saved | — |
| Saved | Promoted(transcript) | Saved | — (the final pass's transcript replaces the live one) |
| any active phase | Failed(reason) | Failed(reason) (finalized as at Stop) | Abort |

Rules:

- A command that already holds (Pause while Paused, Stop while Stopping, Start while
  Recording, Continue of the meeting under way, SetLanguage of the language it has)
  succeeds and does nothing, so a double click is harmless.
- **Continue**: any saved meeting of this app's not being recorded is continued, also
  one whose final pass waits or runs, or that a crash interrupted. The owner thread first
  takes it back from the final pass (`Finisher::take_back`: a queued pass is skipped, a
  running one stops before its next piece of audio without saving, and the owner waits
  up to 30 s for it to let go), then claims the package, sets it `recording`, and
  gives the session its saved transcript (`Report::Earlier`), which stays first and
  never changes (`TrackedTranscript::after`); the new capture's tracks number their
  turns after the saved ones of the same track, and the speaker worker numbers its
  voices after every saved voice (`SpeakerWorker::numbered_from`), so each capture has its
  own speakers. The engine factory is told the recording is
  `Recording::Continued`, so capture continues `audio.wav` and stream time where it
  ends. It records in the session's language, as Start does (the window sends the
  language chosen on Continue's sheet first): one other than the meeting's becomes the
  meeting's, so its live words go on in it and the engines named for it are the
  package's. Stop saves the whole transcript as `live` and the final pass runs over the
  whole recording, in that language. A continued meeting that never captured gets its earlier stage
  back, and its final pass is queued again if it had not run; a new one's package is
  removed.
- A meeting keeps the language it started in: SetLanguage to another language during one
  is rejected: capture options are locked while a meeting records.
- **Speakers** (`Command::Speakers(SpeakerEdit)`): while the
  meeting is under way, until it is saved, the person renames a voice or merges one into
  another, by the saved meeting's rules (`speakers::rename`; `into` keeps its name). A
  name is kept in the session (`speaker_names`, in the snapshot) and shown at once; a
  merge is the ledger's `Remap` on every track and on a continued meeting's saved turns
  (`TrackedTranscript::merge`), so the voice's words before and after it, and the speaker
  engine's later segments for it, are the other's, and turns keep their IDs. A merge
  that already holds, or of a voice that does not speak, does nothing. Finalize saves the
  names in the package with the transcript (whose remaps hold the merges); once Saved,
  the command is rejected and the saved meeting takes edits through the library.
- **Details** (`Command::Details(MeetingDetails)`): while the meeting is under way, until
  it is saved, the person edits the meeting's title, location (one line, at most
  `store::MAX_LOCATION` characters) and context (at most `store::MAX_CONTEXT` characters).
  The session normalizes and holds them (`SessionSnapshot::details`), and Finalize saves
  them in the package; once Saved, the command is rejected and the saved meeting takes
  edits through the library.
- A command that doesn't apply (Pause while Idle) returns `Rejected` and changes nothing.
- Engine events count only while Recording, Paused or Stopping; a late one is ignored.
  Each says which track it is about (`Input::Engine(track, event)`); a mixed stream counts
  as the microphone. `Input::Levels` carries both tracks' levels for the echo hold.
- `Engines` holds the audio source, a recognizer for each track it sends (`Recognizers`:
  the microphone's, or the one stream's, `Microphone`; the system audio's recorded without
  a microphone, `System`; or a call's two, `Call`, the system audio's on a second speech
  engine), the diarizer, and the terms the
  recognizers were made with (`terms`), which the owner thread saves in the package as
  the engines are made, so the final pass and a crash's recovery use them too; and
  what the person chose for a new meeting, which the package keeps: its `title`, `location`,
  `context` and `project`; and the names of the engines it
  chose (`made_with`, `MeetingEngines`), which the package keeps as they are made, so the
  final pass runs them (`None` keeps what the package had). A continued meeting keeps its own
  details and project. The owner thread
  starts a worker per recognizer and the speaker worker, tells the session which
  (`Report::Workers`), and gives every worker every packet; each keeps its track's. The
  speaker worker is `SpeakerWorker` (see "Speakers").
- `Session` is pure: `handle(input) -> Result<Vec<Effect>, Rejected>`. The owner thread
  (`session::spawn(engines, saving)`) carries out the effects. The `EngineFactory` it is
  given takes the meeting's ID, so an engine can name what it keeps for the meeting (the
  audio writer's file), its language, which picks the speech model, and whether the
  recording is new or continued (`Recording`). Workers and the final pass tag what they send with their meeting's
  ID, and the owner thread drops anything for another meeting than the session's: an
  earlier meeting's worker that is still preparing or flushing cannot count as the new
  meeting's, and an earlier meeting's final pass never lands on the meeting on screen.
  Tests drive `Session` directly; `Session::recording()`, `replay(events)` and `finish()`
  help replays.
- With `Saving` (the meetings folder, the finisher, a clock), the owner thread creates the
  meeting's package, recorded in the session's language, before it calls the engine
  factory, so the factory can record into
  `MeetingStore::audio_path(id)`; it holds live priority (`finish::Priority`) from Start
  until the meeting is saved; it saves the package at Finalize and queues the final pass.
  A failure after capture started saves what was recorded the same way; a meeting that
  never captured leaves no package. Without `Saving` nothing touches the disk (tests, the
  frame probe).

### Publication — `attune_core::publish::Publisher`

`Publisher<T>` holds any `Snapshot`; `session::Publisher` is the session's, and the meeting
library publishes `LibrarySnapshot`s the same way:

1. After each input the owner thread builds a `SessionSnapshot`: meeting ID, phase,
   passages (`Arc<[Passage]>`, shared, never edited), the ledger's transcript revision, the
   language (the meeting's, or between meetings the next one's), the names the person
   gave the voices (`speaker_names`; `speaker_name` gives "Speaker N" without one), the
   meeting's details (`details`: title, location and context), and,
   while it records, who speaks now (`speaking`, `TrackedTranscript::speaking`): of the
   voices the speaker engine hears (its open segments, which the ledger keeps) and the
   voice of a passage still being recognised, the one whose speech began last. The
   newest words wait for their voice until the speaker engine reaches them, so the
   draft alone rarely has one; "You"'s segment on a call is open all call and says
   nothing about when the person speaks, so only its draft words count.
2. `Publisher::publish` compares it with the latest. Only if it differs does it store it
   with the next `revision` and call every subscriber's wake.
3. The window subscribed Rune's `Waker` in `AppSpec::setup`. Its `poll` takes
   `publisher.latest()` and redraws only if the revision is new. An idle session costs the
   window nothing.

`SessionHandle` is what the window and menu bar hold: `send(command)` and `publisher()`.
`SessionHandle::detached` gives tests a handle whose commands arrive on a channel.

## Speech — `attune_asr`

transcribe.cpp (pinned revision `e5570b1e`, 0.6.0, with Attune's patches, vendored in `vendor/`),
Metal on macOS and the CPU elsewhere, with a model per language:

| Language | Live (`SpeechEngine`, `LiveRecognizer`) | Final pass (`FinalPass`) |
| --- | --- | --- |
| English | Parakeet Unified English: 5.6 s of history, 560 ms chunks, 560 ms of look-ahead (`[70, 7, 7]` in 80 ms encoder frames) | Parakeet v3, token timings |
| Danish | Nemotron 3.5: cache-aware, 560 ms chunks (look-ahead 6 frames), `da-DK` prompt; windows end at the first pause after 60 s | Whisper large-v3 turbo, Silero chunks of at most 30 s, aligned word timings |

`docs/danish.md` has the Danish models' measurements; ADR 0005 says why Danish uses stock
Whisper and how to bring back the Danish fine-tune.

The vendored transcribe.cpp (`vendor/README.md`) carries two patches for speech, besides
the speaker patch:

- **Forced language prefix** (Nemotron, opt-in, off in Attune): a stream with a language
  starts its decoder as if it had already emitted that language's tag, as FluidAudio's
  forced prefix does, so Danish holds instead of drifting into Swedish, Norwegian or
  German. It costs first-word time and word errors (`docs/danish.md`), so it is off.
- **Whisper word timings**: a window decoded without timestamp tokens is timed word by word
  by aligning its text with the audio through the decoder's cross-attention (openai-whisper's
  `find_alignment`, as WhisperKit and whisper.cpp do), over the real audio only, not the
  padding that fills a short window to 30 s. The text is unchanged.

- `SpeechEngine` is the `attune-speech-engine` thread. It owns the live model for the life
  of the app: it downloads the pinned model on first use (into
  `Attune/Models` in the data directory, or `ATTUNE_MODELS_DIR`), loads and prewarms it on
  `prepare` (eight seconds of silence through a stream), opens a new native session for each
  stream, and unloads the model after 15 minutes with nothing to do. It holds one language's
  model at a time (`LiveModel`): a meeting in the other language frees it and loads its own
  while that meeting prepares, so switching needs no restart.
- `LiveRecognizer` is one meeting's `SpeechRecognizer`, made by
  `SpeechEngine::recognizer(language)`. Both live models decode with greedy RNN-T, so
  what follows holds for either. It cuts the audio into windows, streams each window,
  and builds words with times from the stream's token rows. English windows end at pauses
  (`segmenter.rs`; at most 25 s). Danish windows end at the first pause after 60 s
  (at most 120 s): Nemotron's cache carries what it heard across pauses and a new stream
  starts cold, so cutting at every pause cost 2.6 points of word errors on FLEURS Danish.
  Every word followed by another is sent as `Final`; the last word,
  which the next chunk may still extend, is the `Partial`. Ending a window finalizes the
  rest. A packet that does not start where the last one ended (audio was missed) ends the
  window, so no word is placed across the hole.
- Word times are placed where the words were spoken. The model's own token times are the
  80 ms encoder frames that emitted them: on the synthetic meeting a sentence's first word
  started a median 0.53 s after its speech (0.31 to 0.61 s over 29 sentences), and words
  inside a sentence were 80 ms blips up to 0.8 s apart. The ledger then made 40 turns of the
  meeting's 12 (11 sentences split at a comma), and 16 of 29 rows would show another second
  than their speech. So the recognizer finds the runs of speech in the audio with the pause
  segmenter's own test (12 dB over the noise floor, dips under 100 ms inside a run) and moves
  each word's start back to where its run began, or to right after the word before when
  the speech went on, and its end on to where the run stops, unless the next word starts
  first; never more than 1 s. Now first words start 0.00 to 0.02 s early, last words end
  0.00 to 0.04 s late, the ledger makes the meeting's 12 turns, and no word overlaps the
  next (the model's tokens sometimes did, and the ledger dropped the earlier word).
- **Which model plays which role** (`SpeechModel`): live, Parakeet Unified English
  (English only) or Nemotron 3.5 (English or Danish, the language its prompt, `en-US` or
  `da-DK`); final, Parakeet v3 or Whisper large-v3 turbo (either language).
  Whisper does not stream, Parakeet v3 has no streaming shape here, and the final pass
  does not run the streaming models offline, so those are no choices. Automatic
  (`automatic_live`, `automatic_final`) is ADR 0005's: Parakeet Unified and Parakeet v3
  for English, Nemotron 3.5 and Whisper for Danish. `LiveModel::of(model, language)`
  is a live model in a language; `SpeechEngine::recognizer` and `prepare` take one.
- `FinalPass` runs over saved audio in the meeting's language, with the model its package
  names (`transcribe_samples` takes it; a model that cannot play the role is refused).
  Parakeet v3 (English's Automatic; it finds the language itself) cuts the audio at
  pauses into pieces of 15 to 30 s, each run offline with token timings. Whisper
  (Danish's Automatic; told the language): Silero
  finds the speech, its segments join into chunks of at most 30 s cut only at pauses, and
  each chunk is one Whisper window, decoded alone without timestamp tokens and timed by the
  alignment patch; transcribe.cpp's own 30 s windows cut through words (on a 20-minute
  debate, 13.6 % word errors against 10.5 % with the Danish fine-tune). It is the
  finisher's `FinalTranscriber`, which takes the language and the engine
  (`MeetingEngines::final_speech`; none, or one this build lacks, runs Automatic) from
  the meeting's package:
  before loading a model and before each piece it asks to proceed, telling the share of
  the recording done (the piece's start), which waits while a meeting is live, and it
  frees its models whenever nothing more is queued. It reads 16 kHz WAV files (the audio writer's);
  `attune transcribe WAV [--language en|da]` runs it on a file. Every `FinalPass` in the
  process loads its models through one cache, by file, while anyone holds them, so live
  refinement and the finisher share one Whisper.
- **Live refinement** (Danish, `refine.rs`): the Danish `LiveRecognizer` cuts its
  audio into utterances by the pause segmenter's speech test: one starts 450 ms before
  speech and ends after 1.65 s without it, or at 12 s (the next then starts with its last
  450 ms); less than 250 ms of speech is none. Each goes to the recognizer's
  `attune-refine` thread, which runs a `FinalPass` of its own over it (Silero, then Whisper
  with `da`, the meeting's terms and aligned word times) and hands the words back; the next
  `feed` sends them as `SpeechEvent::Replace` over the utterance's time. The live draft
  never waits for it, and neither does Stop: at most two utterances wait while one is
  heard, a newer one skips the oldest, and `flush` skips those waiting, hears the one under
  way and the last for at most 3 s once Whisper has loaded (a load cannot be cancelled, and
  the final pass would wait for the same file), then cancels the run (transcribe.cpp's abort callback)
  so the final pass has Whisper at once. Skipped utterances keep their draft. The live model's words in a
  refined stretch are not sent again: its last word turns final only when the next one
  comes, and a window's end may send the window's words again. Nothing heard (no speech
  for Silero, or no Whisper installed: refinement never downloads it mid-meeting) leaves
  the draft. `docs/danish.md` has the measurements; ADR 0005 the decision and how to bring
  back the Danish Whisper fine-tune.
- **Terms** (`vocabulary.rs`): `SpeechEngine::recognizer` and `FinalPass` take the
  meeting's `Terms`. A Parakeet model (Parakeet Unified, Nemotron, Parakeet v3) gets them
  as the run's vocabulary with Parakeet's vocabulary extension at a 2.5-nat boost per
  piece, so a term replaces heard words only where the audio supports it; Whisper gets as
  many as fit in 500 characters as its context prompt; a warm-up gets none. Then every
  word is spelled with
  `Terms::spell`. transcribe.cpp rescores a stream's words against its vocabulary only
  when the stream is finalized, at the window's end, and a two-word term needs both
  words, so the live recognizer spells each event's words as it sends them and, at the
  window's end, spells the window whole: if that or the rescoring changed any word sent,
  the window's words go again as one final, which replaces the earlier words over the
  same time. A term thus shows as heard at first and as the person spells it at the next
  pause. On a synthetic clip with invented names (`tests/fixtures/terms-en.wav`) live
  "Holomir" became "Hollowmere" and the final pass's "Talibook" and "Holomere" became
  "Tallybook" and "Hollowmere"; without terms neither changed (`tests/model.rs`). In
  Danish (`tests/danish.rs`, `terms-da.wav`) Whisper's prompt turned "talibåb" into
  "Tallybook" but also "fakturerne til" into "fra Turene til", and "Ledgerline" stayed
  another word; Nemotron heard the synthetic voice as German words with or without
  terms. One clip each, so no word error rate is claimed either way; if real Danish
  meetings read worse with terms, `vocabulary::Slot::of` returning `Slot::None` for
  Whisper leaves it the spelling only.
- `scripts/bench-speech` measures first words, inference time and memory on the synthetic
  meeting (`scripts/bench-speech 3 da` with a Danish `ATTUNE_AUDIO_FIXTURE` for Nemotron).

## Speakers — `attune_diar`

Single-threaded model ownership, matching `attune_asr::SpeechEngine`:

- `SpeakerEngine` is the `attune-speaker-engine` thread. It owns a `SpeakerModel` (the
  backend) for the life of the app. `SpeakerEngines` keeps one per speaker model asked
  for, started on first use, so the live meeting and the final pass each run the one
  chosen for them; with one model for both there is one engine. `prepare` loads and warms it while a meeting prepares,
  and it is freed after 15 minutes with nothing to do. It runs one command at a time: live
  stream steps first, then offline runs (the final pass) as background work. A run in
  progress is not interrupted.
- `LiveDiarizer` is one meeting's `Diarizer`. `feed` passes the packet to the engine
  without waiting and returns the decisions that came back since, so the speaker worker's
  queue never fills while the model runs; a missed packet reaches the model as silence, so
  its times stay the stream's. `flush` waits for the rest and ends the stream, at the
  meeting's end.
- A backend numbers voices its own way (`Voice`), per live stream and per offline run.
  The **label policy** (`LabelPolicy`) turns them into the meeting's `SpeakerId`s.
  `Stable`, the only one, numbers voices as they first speak and never relabels. Re-runs
  and relabelling rules were measured and dropped (ADR 0006 says how to bring them back).
- **The speaker worker** (`attune_core::session::SpeakerWorker`, on `attune-speaker`)
  decides whose voices the one diarizer separates, as the quality report recommends. What
  the person chose to record decides it from the first word: with system audio and the
  microphone (All apps or Call app) the meeting is a call (`SpeakerWorker::call`): the
  diarizer hears the system audio and the microphone is `SpeakerId::YOU` from the start
  (an open segment to the audio heard, sent with the levels). With Mic only it is a room
  (`SpeakerWorker::room`): the diarizer hears the microphone. With the other apps alone
  (All apps only) there is no microphone and no "You" (`SpeakerWorker::system_audio`):
  the diarizer hears every voice on the system audio, and the final pass finds them again
  over the recording, as in a room. The session picks one by the engines' `Recognizers`,
  which are the tracks capture sends.
- `SpeakerFinalPass` is the finisher's `FinalDiarizer`: the model the package names
  (`MeetingEngines::final_speakers`; none, or one this build lacks, runs
  `Checkpoint::automatic`) over the saved recording, on that model's engine, and
  `final_speakers`: each final voice takes the live speaker it shares the
  most speech with, one to one, at least 1 s; the rest take the lowest unused IDs. A run
  that hears one voice where the meeting showed two or more speakers (each with 1 s of
  speech) keeps the live speakers and says so on stderr: Nemotron 3's offline preset
  heard four synthetic voices as one, where live had shown two (ADR 0006). Fewer voices
  than live alone is no reason: a final pass that joins a person live had split is right. A call
  (live segments with "You") keeps its live speakers: a run over the recording's mix
  cannot tell the tracks apart. Its words are still transcribed again.
- Backends: `Sortformer` (below) on every system, and `OneVoice`, one voice for everyone,
  for tests. The choices are `Checkpoint::CHOICES`: Nemotron 3 (eight voices; live only
  with a GPU, so only on a Mac, `runs_live_here`) and the four-voice checkpoint.
  Automatic (`Checkpoint::automatic`, ADR 0006) is Nemotron 3 on a Mac and the four-voice
  checkpoint elsewhere, live and after. `ATTUNE_SPEAKER_MODEL` replaces every choice with
  the backend it names (`attune_diar::MODELS`) for testing (`app_model`); a meeting still
  records the choice. A backend with model files pins them by SHA-256 as the speech models are
  (`attune_asr::catalog`).
- **Sortformer** (`attune_diar::Sortformer`): transcribe.cpp's streaming Sortformer with
  one of two checkpoints (`attune_diar::Checkpoint`):
  - **Nemotron 3 Diarization** (`Checkpoint::Nemotron`, model name `nemotron`), the app's
    on a Mac: Streaming Sortformer v3, F16, 199 MB, up to eight voices, frames of 10 ms.
    Upstream 0.6.0 provides its `nemotron3_diar` family, and Attune carries a load-time
    compatibility patch (`0004-nemotron3-diar-legacy-gguf`, `vendor/README.md`) for the
    existing pinned GGUF. Live it runs NVIDIA's published low-latency preset, chunks of
    0.72 s with 0.32 s look-ahead, so a label shows about 1 s after speech. It has no
    published preset the CPU keeps up with, so it is not the default where there is no
    Metal.
  - **Sortformer 4-speaker v2.1** (`Checkpoint::FourVoices`, `sortformer`), the app's on
    Linux and Windows: Q8_0, 139 MB, at most four voices, frames of 80 ms. The preset
    follows the device: with a GPU (Metal, Vulkan) low latency, chunks of 0.48 s with
    0.56 s look-ahead; on the CPU
    only high latency, 9.92 s chunks, about 5 s after speech, because low latency needs
    about four cores there. The Linux build compiles transcribe.cpp for the CPU only, as
    the speech engine does, so Linux runs high latency until a Vulkan build lands.

  Upstream 0.6.0 provides the push-audio diarization stream, and Attune carries a small
  patch (`0003-diarize-stream-probs`) to expose raw per-frame probabilities and an owned
  stream handle: each frame gets each voice's
  activity once its chunk and the chunk's look-ahead have been fed, and never changes
  after; after the last audio the frames are those a whole-recording run gives. A voice
  speaks where its activity is above 0.5; each live update closes the spans that ended
  and reports the ongoing ones open. Its labels never change, so it runs with `Stable`.
  The final pass runs the very-high-latency preset (30.4 s look-ahead, the cheapest) over
  the recording on a second session, so it can run beside a live stream.
- **The bench** (`bench/diar`, `examples/diar-bench.rs`): any backend and policy over the
  real recordings of `bench/recordings` (public, pinned by SHA-256, fetched by its
  `fetch.py`), scored the bake-off's way, with the prefix probe. See its README.

## The live app — `attune_app::engines`

`main.rs` starts the speech and speaker engine threads at launch (no model loads yet) and
gives the session `engines::live`, which starts each meeting's engines: ask for the
permissions the source needs, open capture (the microphone, the
system audio, or both; or the WAV fixtures) writing `MeetingStore::audio_path(id)` in the
package the session has just made, a recognizer of the shared engine for the first track
(the microphone's, or the system audio's recorded alone) with the meeting language's chosen
live model wrapped in `meters::Metered`, for a call recorded as two tracks a recognizer of a
second engine for the system audio (by the tracks the capture has, `Capture::tracks`), and
a `LiveDiarizer` on the engine
of the chosen live speaker model; and the names of every engine it chose
(`Engines::made_with`), which the package keeps.

- **Engine choices** (`attune_app::engine_choice`): the one place that decides which
  engine plays each role, read by the engine factory as Record is pressed, by the
  downloads, by the importer and by Settings. Six roles (`Role::ALL`): English and
  Danish live and final speech, and speakers live and after the meeting; each is a
  person's pick (`Choices`) or Automatic. `Choices::for_meeting` gives the names a new
  meeting keeps (no speaker model after the meeting on a call, which keeps its live
  speakers), `for_import` an imported recording's,
  `files(language)` what a meeting needs. `settings.json` keeps the picks by name
  (`speech_engines` by language code, `speaker_engines`; `final` for the final pass,
  absent for Automatic). A name this build lacks, or whose model cannot play its role
  here, falls back to Automatic with a note Settings shows (`Fallback`).
  `EngineChoices`, shared, holds them: `choose` applies a pick at once when its files are
  on disk, else fetches them (`Downloads::fetch`) and applies it only when they are in
  (`settle`, on each download change); a failed download leaves the earlier choice with
  the reason (`failed`), `cancel` stops it with no failure. Since the factory reads the
  choices at Record and the final pass runs the names the package keeps, a choice made
  while a meeting records applies from the next one.

- **Language.** The new-meeting card and Continue's sheet send
  `Command::SetLanguage`; Settings has no
  language, since a meeting's is chosen where it is recorded. The session holds the
  choice and shows it in the snapshot. `main.rs` starts the session in the person's last
  choice, kept in `settings.json` in the app's support folder (`settings`, written whole
  and renamed into place), else in the system's language (`NSLocale.preferredLanguages` on
  macOS, the POSIX locale elsewhere), and saves each change.
- **The new meeting's choices** (`next::NextMeeting`): the title, the project and the
  Live Map, as the new-meeting card sets them; the factory reads them as Record is
  pressed, as it reads the capture choice: the title and project go to the package, and
  the Live Map's switch goes to the Live Map's thread with the setup. Speaker detection
  is always on. `main.rs` keeps the switch in `settings.json` (a `speaker_detection` key
  an older build wrote is ignored), and the window keeps the meeting type last picked from
  the card's menu (`meeting_type`, an ID; one no longer there is General; a project's
  defaults and Continue choose a type without changing it).
- **Meeting types** (`meeting_types::MeetingTypes`): the built-in types and the person's
  own, which the Meeting Types window edits and `settings.json` keeps (`meeting_types`,
  each cut to the types' limits as it is read; one with a built-in's ID or an ID already
  listed is left out). The card lists them all and takes an edit of the type it has
  chosen, or General once that type is deleted; a type taken from a meeting by Continue
  stays as the meeting kept it. A continued recording continues the package's `audio.wav`
  (`CaptureOptions::continues`).
- **Summary formats** (`summary_formats::SummaryFormats`): the four built-in formats and
  the person's own, which the Summary Formats window edits and `settings.json` keeps
  (`summary_formats`, each cut to the formats' limits as it is read; one with a built-in's
  ID or an ID already listed is left out). `settings.json` also remembers the last chosen
  format ID (`summary_format`, a built-in ID or a custom format's UUID; an unknown or
  deleted ID falls back to Standard). The new-meeting card and the Summary tab share the
  list and wake on edits; deleting a format falls back the setup card to Standard while
  existing meetings keep their own snapshot of the format.
- **Terms** (`terms::MeetingTerms`): the terms for every meeting, which Settings edits
  and `settings.json` keeps (`global_terms`; an older file's `terms`, each meeting type's,
  are folded into them as it is read and never written again), and each project's, which
  the library has (`projects::Project::terms`). `for_meeting(project)` gives the project's
  first, so they are kept when the two pass the terms' limits, then the rest; the factory
  reads them as Record is pressed, an import as it starts.
- **What to record.** On macOS the same menu's second group — Call, In room, and Listen
  only — says what the next meeting records (`attune_audio::SystemAudio`): Call records
  the microphone as "You" and other apps' sound separated by speaker; In room records the
  microphone only and separates everyone speaking in the room; Listen only records other
  apps' sound without opening or asking for the microphone. Older settings saved as
  `call-app` read as Call. It is the app's, not the session's: the window and the engine
  factory share it (`capture::CaptureChoice`), the factory reads it as Record is pressed,
  and `main.rs` keeps it in `settings.json` beside the language (each choice changes its
  own field). The default is Call.
- **Downloads.** From launch, `models::Downloads` downloads what meetings in the meeting
  language need with the choices in force and are not installed (`Choices::files`): the
  live model, the live speaker model, then the final pass's, one at a time through
  `catalog::ensure_reporting`. Choosing the other language queues its models. `cancel`
  stops a download after its next read, keeping its bytes for the next one, and records no
  failure; `remove` deletes a model, its receipt and any partial, refused while it
  downloads (`catalog::remove`). A
  band at the top of the live page shows the bytes on disk against the total, or why a download
  stopped, with Try again (`Downloads::want` again). An installed model never waits for
  the folder's download lock, so a meeting starts while another model downloads.
- **Preparing.** The speech worker's `prepare` downloads the model if it is still missing,
  then loads and prewarms it while the window shows Preparing; capture starts only when both workers
  are ready, so the first words come out without a stall. The model stays loaded between
  meetings (and unloads after 15 idle minutes).
- **Speakers.** `main.rs` makes the speaker engines at launch
  (`SpeakerEngines::new(attune_diar::app_model, ..)`, none started yet), and each meeting
  gets a `LiveDiarizer` on the engine of its chosen live model (Automatic: Nemotron 3 on
  macOS, the four-voice checkpoint elsewhere) with the `Stable` policy; the final pass
  gets a `SpeakerFinalPass` of the same engines. The speaker worker's `prepare` loads and warms
  the speaker model while the window shows Preparing. `ATTUNE_SPEAKER_MODEL` overrides
  it. The window's speaker colours and labels follow the speaker IDs, eight colours for
  the speaker model's eight voices; "You" reads in the page's text colour, and a row
  waiting for its speaker shows no name.
- **Two recognizers.** `main.rs` starts a second speech engine thread for the system
  audio's recognizer; it loads its model only when a meeting records a call, and quitting
  frees both.
- **Quitting** (the menu, ⌘Q, logout: Rune's `on_quit`) stops the meeting under way, so it
  is saved and its audio file complete, stops the final pass (recovery resumes it at the
  next launch), and frees the live models (`SpeechEngine::shut_down`,
  `SpeakerEngine::shut_down`) before the process exits: ggml's Metal device aborts at
  `exit` while a model is still loaded.
- `tests/live.rs` plays a 17 s piece of the synthetic meeting through all of it, headless
  but for the window, and checks the words on screen and the saved audio: the fixture's
  samples at their places, or silence where a starved machine made capture fall behind.

## The window

Rune's `App` runs on the main thread; on macOS the status item (`src/macos.rs`) lives on
the same AppKit run loop and is installed after the window's first frame. A status action
goes straight to `main.rs`, which sends the session a command or calls `AppHandle`.

The transcript is Rune's lazy `virtual_rows`: only rows near the viewport are built, laid
out and drawn. Each row is keyed `passage-<id>` and memoised on the whole passage. A memo
keyed on less (the text's length) showed stale words when a correction kept the length; the
replay test `replay_same_turn_alpha_to_bravo` guards it. The list follows its end with
Rune's `stick_bottom`; once the person scrolls more than 32 points up it holds still, and
Jump to latest (`Tx::scroll_to_bottom`) shows while the meeting records or is paused.

The window re-runs its view only when `poll` sees a new snapshot revision, a new filter, or
the person moving to or from the latest words. Values that change with every packet stay
out of the snapshot: the input level and the recording clock are Rune live values
(`meters::Meters`: `Live` rects for the meter's bars, a `LiveText` for the clock) that a
producer thread sets and the window repaints without running the view. The speaker beam's
shares are live values too (`screen::beam`): each new snapshot sets them, the bars glide
to them on a spring, and the cards are built again only when a voice joins or the one
speaking changes. Today the producer
is `meters::Metered`, a wrapper around the meeting's speech recognizer in `engines.rs`, whose
worker sees every packet in order; no engine contract changed for it.

The look comes from rune-kit and `rune-theme-opencode` (`style.rs`): kit tokens, named
springs with shorter exits, instant hover, light and dark.

What changes around the transcript moves with Rune's own motion, so the view never runs per
frame: transitions on what mounts and goes, layout springs on what moves, `Sequence`s and
rune-kit's `RollingText` for counts. The springs are named in `style::motion` and the
transitions are `Paint` methods, each a short fade under Reduce Motion. A new speaker's
card grows in, cards glide to new places, a merged card folds toward the one it joins (the
merge is remembered in `Ui::folding` until the snapshot drops the voice), and a new name
cross-fades with the old. The side panel and the sidebar slide in and out on
`motion::PANEL` as the page reflows beside them (`Tx::motion` in the handlers that toggle
them). A tab's content cross-fades, and pages cross-fade with a small rise, each keyed by
what it shows. The side panel's selected tab and the sidebar's selected rows are markers
placed where the view last saw the selection (`Cx::layout`, read into `Ui::marks`), so a
marker springs to its new place under the labels. The strip's badges and the title bar's
alert count roll their digits and swell once as they rise. Kit menus scale and fade in from
their trigger (`MenuMotion::build_moving`), and the project dialog scales in smoothly.

The transcript moves the same way. A new passage rises a few points and fades in while its
row grows open (`Paint::arrive_transition` on the live rows; the growth stack never replays
it for a row scrolled back into view). A draft tail draws in a copy of the row's words laid
over them, keyed by where the tail starts, so when words settle that copy fades off them in
place and the words underneath read upright without moving (Inter has no italic face, so
the slant is an oblique of the same glyphs). Every jump to a passage goes through
`Ui::show_passage`, which scrolls and flashes the row (`motion::FLASH`, a `Sequence`; the
flash ends with a poll after `motion::FLASH_SECONDS`, so a row built again later does not
replay it). Every control the window draws shrinks a little while pressed through one
helper, `style::Pressable` (Rune's `press_scale`), which never delays the press. The
transport's controls morph into the next set in place as the tray glides to its width, and
the final pass's bar beside "Transcribing · 42%" fills on `motion::PROGRESS`.
`tests/motion.rs` drives each movement through scripted input.

### The layout and the pages — `attune_app::screen`

The window has a title bar across the top, a 220 pt sidebar on the deep background beside
one page in a raised panel, and a status bar along the bottom.

- **Title bar** (`titlebar.rs`). The window draws its own (Rune's `App::titlebar`, 44 pt):
  on the empty live page (the new-meeting card), the title bar hides its own Record button
  so Record lives only on the card. On a saved meeting of this app's, Continue stands in
  place of Record (New meeting lives in the sidebar),
  Continue disabled only while another meeting runs or this one records. While a meeting is
  active, a quiet read-only badge (`EN · Call`) shows its language and recording mode. Continue opens
  its sheet (`resume.rs`, rune-kit's dialog): the language (the meeting's own to begin
  with), the source and the Live Map (the next meeting's), and, when
  the language is another, a line that the whole meeting is transcribed again in it when
  it stops; Continue there makes them the next meeting's choices, sends the language,
  then `Command::Continue`. A source other than the first recording's fits the new
  tracks to the recording's channels (`Capture::continue_recording`), and the new part
  numbers its voices after the saved ones. The live
  meeting's title is the one typed on the card (a continued meeting's own). On the live
  page the bar ends with an overflow menu holding the saved meeting's view choices
  (`live::more`).
  Rune keeps the window's buttons over it, the bar keeps clear of them
  (`Cx::chrome_insets`, or Rune's place for them where a render has no window), and
  pressing its background or its title moves the window (Rune's `.window_drag()`, as the
  mini window's background). Known issue: on macOS 27.2.1 the system call behind that
  drag, `-[NSWindow performWindowDragWithEvent:]`, returns without moving the window,
  in a bare AppKit window as in Rune's own example (the table in PR #52), so neither
  window can be dragged there; the app leaves that to the system (`scripts/post-input.swift`'s
  `drag` step prints the window's frame after a drag, to check a later release). In a
  narrow window the title, clock and badges give way, cut at their trailing edge, so the
  bar each side of the transport stays empty to grab. On it: the meeting's title and its clock with
  the recording dot (orange and "Paused" while paused), the count of the live meeting's
  alerts (pressing it shows the latest under its passage), a badge counting the library's own
  meetings whose final pass waits or failed, Record or Pause/Resume and Stop with the input
  level in the middle, then what the next meeting records (a menu: language, other apps),
  the mini window's button (⇧⌘M), and on the live page the transcript's search and the
  side panel's toggle. Record works from any page and opens the live page.
- **Status bar** (`statusbar.rs`): a dot and what the meeting does ("Listening" while it
  records), the passages on the live page, and the shortcuts the window answers to
  (`on_key`): ⇧⌘N New meeting, ⌘K Search, ⌘F the transcript's search (Escape closes it),
  ⌘I the side panel, ⌃⌘S the sidebar (also the title bar's first button). While the
  transcript's search is open, a menu beside its field shows
  one voice's passages or all; closing search shows all
  again, and a merge moves the choice to the voice merged into.

- **Sidebar** (`sidebar.rs`): New meeting,
  Search, Projects and Recents. Projects are Attune's and the Swift Attune's: a row
  per project with how many meetings it has, which a press opens to list them; the
  section's + (New project) shows a field over the list, Return makes the project
  (`Library::create_project`) and opens it, Escape does not. The secondary press opens
  a native menu (`project.rs`, `Tx::popup_menu`): on a
  project, New meeting in it, Edit project… and Delete project…
  (Attune's only); on a meeting, Rename, Move to project (None, a project, or New
  Project…) and Move to Trash…, all greyed out for a read-only meeting. Rename shows the
  title in a field in the row, every word selected; Return saves it
  (`Library::set_title`), Escape does not, and it is greyed out while the meeting
  records or is being finished. New Project… shows New project's field and files the
  meeting in the project it makes (`Library::create_project`, then `Library::file`; the
  library takes requests in order). Move to Trash… asks, then the library's thread
  moves the package (`Library::trash`, with the app's `shell::trash`: `/usr/bin/trash`);
  the meeting leaves Recents, its project and search
  with the next publication, and its page, if open, gives way to New meeting. While the
  meeting records, is continued (the session's meeting, active) or is being finished
  (its final pass runs or waits), the dialog says why it stays instead; a refusal the
  library makes (`StoreError::InUse`) is told the same way. Edit project… is rune-kit's dialog with the name, the instructions (a
  text area), the project's terms (typed separated by commas) and the capture
  defaults, each label with its help where it needs one, which Use the card's choices takes from the
  new-meeting card and Clear drops; Save saves them (`Library::save_project`), Escape or
  Cancel does not. Delete project… asks, then deletes only the project
  (`Library::delete_project`); its meetings stay, in none. Recents lists every
  meeting under date headers (Today, Yesterday, Previous 7 Days, Previous 30
  Days, then months), each by title and local start time. Rows select on the pointer's
  press. Projects and Recents are one lazy list, worked out when the
  library publishes, the day changes or a project opens. While a meeting records, New meeting reads
  Recording (or Paused, Saving) with the live dot and leads back to it.
- **Live meeting** (`live.rs`): the speaker beam (`beam.rs`: a card per voice with its
  initials, name, share of the talk so far as a bar and a percentage, the voice speaking
  now outlined and marked "speaking": it moves to the voice the snapshot's `speaking`
  names at once, and when that is nobody it stays `SPEAKING_HOLD` (1 s) on the window's
  clock, longer than the speaker engine's 0.72 s between decisions, so a pause between
  words that clears one decision does not blink it; talk time is each voice's passages, overlaps counted once; "quiet N min"
  and a ring on a voice silent for eight minutes or more of
  the meeting, measured from the latest words' end; from seven voices on,
  each card is its avatar and share). Each card opens the voice's menu, as
  on a saved meeting: Rename… (its name field in the card's place), Reset name, Merge
  into another voice, sent to the session (`Command::Speakers`), which shows the name on
  the beam, the transcript, the mini window and the side panel at once. While voices are
  still "Speaker N", "Name N speakers" after the cards opens the first one's field; its
  cross hides it for the meeting. Then the transcript (time and coloured name in fixed columns, the draft tail
  quieter and slanted, and under a passage's words each alert it raised: an eye, "Alert"
  and its rule's name in the kit's info colours), the side panel when open (`panel.rs`, below) or its strip when closed, and the topic
  timeline under both (`topics.rs`, below). Before a meeting, under "No transcript
  yet", the next meeting's type, its terms and agenda (`setup.rs`, below). After Stop, once the library lists the saved
  meeting, the window opens it. New meeting after a finished meeting empties the live
  page until the next one starts; the session keeps the language.
- **Side panel** (`panel.rs`): the same tabs on the
  live meeting and a saved one, in a bar drawn as rune-kit's segmented control with an
  icon and a count in each segment, the selected one by name: Outcomes (how many),
  Loops (how many are still open), Map, Summary, Alerts and Notes (how many). "Updating…"
  while the model works. Loops: the open and parked loops,
  then the closed ones with how they closed, each with who raised it and when (a time
  jumps there); once someone moves to wrap up while loops are open, "Before you wrap
  up: N loops are still open." While the meeting records, each live loop has a menu:
  Make action item, Mark resolved and Not a loop,
  or Reopen and Not a loop once closed; the edit goes to the Live Map
  (`LiveMapper::edit_loop`), which publishes it at once. A loop the person closed says
  "resolved by you"; one they removed is not shown. Map (`AgendaPanel`, `TopicMapPane`): the agenda, each
  item Open, Discussed or Done, and "Not done" or "Not discussed" once the meeting wraps
  up or stops; then the Topics section, a card per topic (below). Alerts: each alert
  named by its rule, with its condition under it, who spoke and when, the time jumping there. Notes: while the
  meeting runs, a field (⌘N opens the tab and focuses it) whose
  Return sends the note to the library's thread (`Library::add_note`), stamped at the
  end of the latest words; then the notes the library publishes for the meeting, newest
  first, each with its time, which jumps there. Each note's row has a menu: Edit… shows
  its words in a field in the row (Return or Save keeps them at the note's time, Escape
  or Cancel leaves it), Delete deletes it; both go to the library's thread
  (`Library::edit_note`), which finds the note as the row showed it. Live, Outcomes and
  Summary say they come after the meeting. The model's `{P1}` references read as
  speakers' labels. Above the live tabs, while
  the language model is not downloaded, what it is with Download (through the app's
  download thread, `models::Downloads::fetch`, with its progress), why the map cannot
  run here, or why the last update failed. Closed (⌘I, or the title bar's toggle), the
  panel is a 44 pt strip of its tabs, each opening the
  panel on its tab; Outcomes, Loops and Alerts carry a badge of what came since the tab
  last showed, counted per meeting (`poll` notes each tab's count while it shows).
- **An alert told at once** (`alert_notice.rs`): when the alerts' thread publishes more
  alerts of the same meeting, a rune-kit `Toast` in the window's corner names the newest
  alert's rule ("Alert: Price or terms") over its condition for eight seconds, timed in `poll` as the topic card's pulse is; Show rolls
  the live transcript to its passage, as the title bar's count does, and the close button
  dismisses it. A meeting's first publication (a continued meeting's saved alerts) is not
  told.
- **Jumps to the transcript** (`Ui::jump_to`): every time that jumps (a lane's visit, a
  card's visit time, the speaker strip, a loop's, an alert's, a note's, an outcome's,
  an agenda item's) scrolls inside its press with Rune's `Tx::scroll_center_in`: the
  transcript glides from the frame the press draws and lands with the passage centred,
  at once under Reduce Motion. A press only noting the passage for a later `poll` waited
  for the next frame, which a still window never draws (issue #42).
- **Meeting setup** (`setup.rs`):
  the new-meeting card on the empty live page, a raised card under "New meeting",
  putting the common choices first and the rarer settings under More: the title (optional), the project (a menu: None
  or a project), the type (a menu of the built-in types, then the person's own, then
  Edit Meeting Types…, which opens the Meeting Types window), the summary format (a menu
  of the built-in formats, then the person's own, then Edit Summary Formats…, which opens
  the Summary Formats window), the language (EN/DA) and
  the source (Call, In room, Listen only; macOS) as segmented controls, with a live
  one-line plain-English description under
  the toggle that updates with the chosen mode. More, folded or open as the person left it (`more_open` in `settings.json`),
  says when folded what it holds ("Live Map on · 2 of 3 alerts"); open, it
  has the Live Map as a switch, the alerts and the agenda: Add
  item, a topic and an optional "done when" per item, at most 12, and From Calendar
  (macOS), which fills the agenda from the calendar event on now or starting in the
  next 15 minutes (`attune_app::events`), its notes read by `attune_agents::invite`, in
  place of the items typed, and the title from the event's while the title is empty;
  with several such events a menu lists them by time to pick one. Its label says what
  the last press found: Calendar Access Off (the next press opens System Settings'
  Calendars list), No Event Now, No Agenda in Event, Calendar Not Read (the reason its
  help). The event's notes are read once and not kept; only the title and the agenda
  go into the setup (ADR 0004). Then a large Record,
  and under it Import Recordings… and Load Transcript… (`imports.rs`, below). No line
  under a control explains it: where one needs explaining, a help button or the
  control's help does. The terms are not here: they are the project's and the person's
  for every meeting (`terms::MeetingTerms`, above). Privacy mode is not here (ADR
  0007), nor a refinement setting: Danish meetings always refine (ADR
  0005). The window gives the setup to the Live
  Map's thread as it changes; the thread takes it on the session's thread as the session
  publishes the meeting's start, so Record and the menu bar's Start Recording both start
  with it. Picking a project with capture defaults (and New meeting in it) sets the
  language, the source, the type and the Live Map to them, while no
  meeting is under way (a Swift project's have no type nor Live Map, so those stay).
  The title and agenda empty once the meeting starts; the type, the project
  and the switches stay. Continue gives the Live Map and the alerts the continued
  meeting's own type, with no agenda (its brief keeps the saved one), and the alert
  rules it kept; until it starts, an edit on the card does not replace that setup.
  Under More, **Alerts**: the rules the meeting will run, the type's and then the
  person's own that are on (`attune_app::rules::OwnRules`), each its name (its
  condition its help) and a switch that turns it off for the next meeting only (the
  switches turn back on once it starts), and Edit Rules in Settings…, which opens
  Settings.
- **Imports** (`imports.rs`): two
  links under Record on the card. Import Recordings… opens the system's Open panel for several
  audio or video files at once in the app on macOS (`attune_app::files`: rfd's
  `pick_files` on a thread), and
  Rune's Open dialog for one at a time elsewhere and in headless runs, which scripts
  answer; the chosen recordings list under the card in recording order, in their place
  (`attune_audio::import::in_recording_order`: the date the file carries, else when the
  file was made, then by name) with when each was recorded, arrows that move it up or
  down and a button that removes it, Add Another…, Cancel and
  Import. Once one is moved by hand the order is the person's, and recordings added
  after go last. Load Transcript… takes a Markdown or JSON transcript at
  once. Each import goes to the `attune-import` thread (`attune_app::import::Importer`)
  with the card's title, language, terms and project, and its type
  and agenda as the outcomes' brief (`unmapped` with the Live Map on); the title and
  agenda then empty as after Record. While it works the card shows what and how far
  (the decode's share); a failure shows why, with a dismiss; the meeting it made opens
  once the library lists it, if the card is still on screen. The area is brought into
  view as it changes, since the card can fill the window. A saved meeting with no
  words yet says "Transcribing" (or why the final pass failed) in place of its
  transcript; while the final pass works on a meeting, recorded or imported, its header
  and that line say how far it has come ("Transcribing · 42%", the finisher's
  `Progress`).
- **Saved meeting** (`meeting.rs`): the title over its date, length and status; the
  project it is filed in, a menu that files an Attune meeting in another or none
  (`Library::file`; a Swift meeting's shows read only); the
  speaker beam as live, each voice's card with its share of the whole meeting and its
  minutes of talk, and a menu that renames it (inline, Return saves, Escape cancels),
  resets its name, or merges it into another voice; under its passages the alerts its
  `alerts.json` keeps; Copy (the text export), Export as text or Markdown (Rune's native
  Save dialog, `Tx::save_file`, which needs Rune's `native-file-dialog` feature) and
  Export Audio… (below, `audio.rs`), and an overflow menu with Hide fillers and repeats and
  Show topic timeline, the live page's too (`meeting::view_items`); on a saved meeting of
  this app's not being recorded, after a separator, Transcribe Again in each other
  language…, which asks first (its outcomes and summary are written again, the ones the
  person added or changed kept, and the person's corrections to the transcript replaced,
  when it has any) and then runs `Finisher::transcribe_again` with that
  language's final speech model (`resume.rs`). A passage of an Attune meeting whose
  final transcript is made is corrected in place (`correct.rs`): a double-click or its
  menu's Edit Text shows its raw words in a field (Return or a click away saves, Escape
  cancels), and its menu's Move to gives it to another of the meeting's voices or a new
  one; ⌘Z outside a field undoes the last correction of the meeting on screen. While
  the meeting records, is continued, has its final pass run or is mapped, the menu's
  items are greyed out and a double-click does nothing. Transcripts, live and
  saved, read without fillers and repeated words (`attune_core::cleanup`) until that is
  turned off; a live row cleans its final words and its draft tail apart
  (`transcript::cleaned`, `cleanup::readable_tail`), so the tail still reads as a draft.
  Both choices are kept in `settings.json` (`hide_fillers`, `timeline`; absent is on).
  A meeting without a title of its own whose outcomes pass suggested one shows "Suggested
  title" under its date line with Use, which titles it through the library
  (`Library::set_title`); nothing titles it without the press. A read-only meeting
  shows the same page with its voices read only. The transcript is the same lazy list as
  the live one, under its own scroll key, in the same denser rows (the kit's small text).
  Under it the topic timeline, and beside it (⌘I or the title bar's toggle) the side
  panel (above), Summary first: Map, the agenda as the meeting left it (from its brief
  and its package's `MapDetails`, every item not done flagged; an item it took up jumps
  to where it first did) and the topics its package keeps (below); Loops, those still
  open when it ended (its brief), then those it closed, latest first; Notes, those
  `notes.json` keeps, newest first, under the same field and with the same row menus as
  live (none for a meeting of the old app, which is never written): a note added
  now belongs to no moment, so it has no time and its row says "After the meeting";
  Outcomes and Summary (`outcomes.rs`). Outcomes lists them by kind
  (action items,
  decisions, open questions, risks, then the meeting type's own kinds), each card with
  its title, for an action item who takes it on and by when, and the times of the
  passages it came from, a time jumping the transcript there. Summary shows the
  sections the model wrote under the type's headings, then the sections that list
  outcomes of one kind. Speakers in either read as their names. On the Outcomes tab an
  action item has a box that marks it done (its title muted), and each card a menu:
  Edit… shows its fields in the card (`outcomes::OutcomeForm`: the kind's menu, the
  title, and for an action item the owner and the due date, the date spelled out under
  it; Return saves, Escape cancels); an open question's Make action item… shows the same
  fields with the kind set; an action item's Send to Reminders adds it to Reminders
  (Send to Reminders again… asks first); Remove takes it away. A due date shows as said,
  with the date it names counted from the meeting's day ("by Friday (Fri 13 Nov)"), or as
  set ("Due Sat 14 Nov"); its field holds the words as said, which stay if left so, and a
  date typed plainly (`Day::read`, counted from today) replaces them; words that name no
  date are refused. Each edit goes to the library (`Library::edit_outcome`) and a failure
  shows as the page's notice. The live Outcomes tab's carried-over action items take
  the same fields, saved in their meeting. Over the first kind, Send to Reminders adds
  every open action item not sent before (`attune_app::reminders`; a refusal says how to
  allow access in System Settings), and Copy puts the outcomes on the clipboard as
  Markdown with an HTML form (`export::outcomes_markdown`, `outcomes_html`). The
  meeting's Export menu saves them as CSV (`export::outcomes_csv`). The Summary tab's
  format menu lists the built-in formats (`Standard`, `Brief`, `Detailed`, `Decisions and
  actions`), then the person's custom formats, then `Edit Summary Formats…` (opening the
  Summary Formats window). Choosing a format writes the summary again in that format
  (`Synthesis::summarize`; choosing an edited version of the current custom format also
  writes it again), a note saying so while it is written or why it was not, and makes it
  the format new meetings are summed up in (`settings.json`'s `summary_format`, the next
  setup's). Before a summary is written, and after a failure, the Summary tab offers the
  same format picker beside `Generate summary` / `Try again`, passing the chosen format
  to `Synthesis::generate_with_format`. For Attune meetings whose transcript is `Final` or
  `Failed` and whose synthesis is not currently running, the Summary and Outcomes panel
  headers also show a meeting type picker with `Edit Meeting Types…` at the bottom.
  Selecting a different type runs `Synthesis::generate_with_type`. When the current summary
  was edited or restored by the user, Attune asks for confirmation first and keeps the
  edited summary as an earlier version in History. The Meeting Types editor window is also
  reachable from the app menu (`Meeting Types…`) and Settings › General. Its Copy menu (on the current
  summary and on each earlier version) puts the shown summary (`export::summary_markdown`,
  `summary_html`) or a short recap with every outcome group (`export::recap_markdown`,
  `recap_html`) on the clipboard as Markdown and HTML. The person edits the summary
  by its sections: a section the model wrote has a pencil (and a double-click) that shows
  its words in a field in their place, voices named; Return or a click away saves,
  Escape keeps the words, and ⌘Z outside a field undoes the last edit, as a transcript
  correction does. A section that lists outcomes has no field: it shows the Outcomes
  list, where they are edited, so the two cannot disagree. Each edit, and each restore,
  goes to the library (`Library::edit_summary`, `outcomes::SummaryEdit`) as a new
  version. History (the clock, once there is more than one version) lists every version
  newest first, with how and when it was made ("Written as Brief", "Edited by hand",
  "Restored from 11:05"), and shows one, with Restore unless it is current. Writing the
  summary again (another format, or Generate summary) over a summary the person edited
  or restored asks first, saying it is replaced and kept as an earlier version. A Swift
  meeting's outcomes and summary take the same edits, saved beside the meetings. Generate summary
  (`Synthesis::generate`) has the local model write them
  for any meeting whose transcript is final, a Swift one too: under the summary, before
  any are written, and after a failure with its reason. While they are written the tab
  says so.
- **Topics** (`topics.rs`). Live,
  the topics are the Live Map's, placed on the transcript by
  `attune_agents::live_map::view::topics` whenever the map or the transcript changes; on
  a saved meeting, its package's (`SavedMeeting::topics`). Both are
  `attune_core::topics::Topic`s: a label, the summary, and the visits as stream times.
  A card shows the label, the length in minutes, the summary (or that one follows), the
  loops raised on it (a loop's topic is the one whose visit holds its first passage;
  each jumps to where it was raised), who spoke on it (most talk first, three names and
  "+N"), and each visit's start time; a time jumps the transcript there, and NOW marks
  the topic with the latest visit while the meeting records. The Map follows that topic
  (Follow the Meeting): when it changes while its card was on screen (`El::on_visible`),
  `poll` rolls the panel to the new card; scrolled away, a Follow the Meeting button
  rolls back. The timeline, under the transcript row and the panel, has a row
  per topic: its colour, label and length (or "back N×" when the meeting is back on it
  a second time or more while one of its loops is open),
  then its visits on the meeting's length (each rolls the transcript to where it began
  and opens the panel on the topic's card, which pulses for 1.6 s, a Rune `Sequence`
  held still under Reduce Motion; a press on the label opens the card alone). It
  shows the four topics that came up last until "Show all N topics". Under the rows,
  the speaker strip: the meeting cut into 120 slots, each in the colour of whoever spoke
  most in it, a press jumps there. It shows once there are words, topics or not. The
  rows and the strip are memoised on their geometry in thousandths of the meeting, so a
  new word rebuilds them only when something on them moves; the strip has at most 120
  pieces however long the meeting. Where the reader is shows as a 1.5 pt line across
  the rows and the strip at the first row on screen, once the live transcript has left
  the latest words (on a saved meeting, from its start): the lists' `on_visible_rows`
  and the strip's `on_layout_tx` set a Rune `Live` rect bound in every bar, so scrolling
  moves the line without running the view.
- **Search** (`search.rs`): the library's search as the person types, each meeting with
  its hits; a hit opens the meeting centred on its passage, marked. A note's hit
  ("Note · 04:07", or "Note · After the meeting") opens it at the passage where the note
  was typed, if it has a time, with the side panel on Notes.
- **Mini window** (`mini.rs`): a third Rune window, 360 ×
  280 pt, for calls and screen sharing: the recording dot and clock (the same
  `meters::Meters` live text), the title, the activity button, Stop, Open Attune; then
  the last three passages at the bottom, each its speaker's name in their colour and its
  last words (the latest in full colour, its draft tail slanted); and while a meeting
  runs a note field (⌘N), which sends the note to the library as the Notes tab does.
  The activity button's icon says whether work runs, failed or is done; its popover
  (rune-kit's `Popover`) lists the meeting's work:
  the live transcript, the Live Map (updating, up to date, off or why it failed), and
  once it is saved the final transcript (waiting, transcribing with its share, done or
  failed) and the outcomes and summary. A
  borderless, rounded, non-activating panel (`MacWindowOptions::nonactivating_panel`):
  it floats on every Space and opening it never takes focus from the call app. The title
  bar's button and ⇧⌘M open it and minimise the main window, or close it when it is
  open, the button showing which (`Ui::mini_open`); the status item's Show Mini Window
  opens it through the main window, so the button agrees. Open Attune closes it and
  shows the main window, and the main window gaining focus again (back from the Dock,
  the status item's Show) closes it (`screen::on_focus`, given to `App::on_focus`). It
  reads the session's snapshot, the library, the final pass's progress and the Live
  Map's publication, and sends only Stop and notes.

The window holds the library's `LibrarySnapshot` beside the session's and sends edits back
with `Library::edit`; `poll` takes a new library revision as it takes a new session one.
Nothing in the window reads a meeting from disk or waits on a large one: the library has
read it, and the lists build only the rows in view. `--saved-probe` scrolls a saved meeting
of 2,000 passages as the frame probe scrolls the live one.

## The macOS shell

`shell` holds the parts of the app that sit around the window. It works on any OS; the
macOS side is `src/macos.rs`, `src/macos/permissions.rs`, `src/macos/update.rs`,
`src/macos/reminders.rs`, `src/macos/calendar.rs` and `src/macos/desktop.rs`.

- **Menu bar item.** `shell::menu(phase, permissions, update, app)` builds the menu as a
  plain list: the session's phase (a failure with its reason), Start Recording or Stop
  Recording, Show, Show Mini Window, Settings…, Check for Updates… in a build that
  checks; a newer release while no meeting runs, with its notes, Install, its page and
  Skip This Version;
  a line and a System Settings link for each refused permission, and Quit. Settings…
  opens the Settings window (`settings_window`), a second Rune window (`App::window`),
  hidden until then: four tabs (Models, Terms, Alert rules, General), each cards of
  one-line rows, with no line under a control (a help button
  where one needs explaining). **Models**: Speech and speakers folded to a row per kind
  of work (English, Danish, Speakers), "Automatic" or "Custom" with what it still needs
  to download; under Advanced a row per role with its menu (Automatic, naming what it
  resolves to, then each model that can play the role, each with its size, whether it
  is downloaded, its languages or speaker limit and whether it needs a GPU; a model that
  cannot run live here disabled with the reason; with one model no menu), and a pick's
  download with its bar and Cancel, a failed one's reason, or a fallback's note; a tag
  while a meeting records ("Applies from the next meeting"). The **language model**:
  Automatic (by memory, `models::automatic_model`) or Gemma 4 26B-A4B or E4B, each with
  its size, whether it is downloaded and the memory it needs (in the units macOS shows
  memory in), E4B marked less reliable for alerts, one this Mac lacks the memory for
  disabled; a pick downloads what is missing (`models::LanguageModels`, which saves it
  as `language_model` in `settings.json` and sets the `attune_agents::ChosenModel` the
  Live Map, the alerts, Map Meeting and the outcomes read as each meeting or job
  starts). Then the downloaded models nothing uses, each with Remove and its size,
  armed by the first press. **Terms**: the terms for every meeting, a row each with Add
  term and how many of the 30 there are, edited in place (typing saved once it pauses a
  quarter second, a removal at once). **Alert rules**:
  the person's own, a card each with its name, its condition, a switch and Fewer
  alerts, Normal or More alerts, Add rule and a remove button, edited the same way into
  `alert_rules` in `settings.json` through `attune_app::rules::OwnRules`, which the
  new-meeting card shares and is woken by. **General**: Notify when a transcript or
  summary finishes, a switch (`notifications` in `settings.json`, absent is on, through
  `attune_app::notify::Setting`, which the main window reads); on macOS, a
  notice when `NSStatusItem.isVisible` is false with how to re-enable it in
  System Settings › Menu Bar; in a build with a releases repository, Check for
  updates automatically, Check Now, a line that says this version or how the
  check went, and Install Update and Restart (disabled while a meeting runs)
  and What's New when a newer release waits. The
  status item builds it again each time it opens (`menuNeedsUpdate:`), so it
  always shows the latest phase and permissions. The item is the logo's mark, a
  template image AppKit tints for a light or dark menu bar (`crates/attune-app/assets`,
  cut from the app's icon); a symbol beside it, ● recording or ❚❚ paused,
  follows the publisher, even while the window is closed.
- **Meeting Types window** (`types_window`): a third Rune window, built as Settings is and
  hidden until the card's Edit Meeting Types… opens it. A picker of every type, then
  Duplicate and, for one of the person's own, Delete, armed by the first press. A
  built-in shows read only: its name, its look-for kinds, its alert rules with their
  levels and its summary sections, as text. One of the person's shows each as fields: the
  name (renaming is typing a new one), a card per kind (name, what counts), a card per
  rule (name, condition, Fewer alerts, Normal or More alerts), a row per section, each
  with Add and a remove button, Add off at the type's limit; typing is saved once it
  pauses a quarter second, an add, a removal or a level at once, through
  `meeting_types::MeetingTypes`, which the card shares and is woken by. A help button by
  each section's heading says what it is for; no line under a control.
- **Summary Formats window** (`formats_window`): a fourth Rune window, built as Settings
  and Meeting Types are and hidden until `Edit Summary Formats…` opens it (from the setup
  card or the Summary tab). A picker of every format, then `+ New`, `Duplicate`, and for
  one of the person's own `Delete`, armed by the first press. A built-in shows read only:
  its length, description, sections, and included outcome lists. One of the person's own
  shows Name, Length (`Brief`, `Standard`, `Detailed`), Instructions (multi-line),
  Sections (reorderable cards with title, optional per-section instructions, and remove,
  up to 8), and Outcome lists switches (Decisions, Action items, Open questions, Risks,
  Meeting type lists). Typing saves after a quarter-second pause; `+ New`, `Duplicate`,
  `Delete`, length, reorder, section add/remove, and switches save at once through
  `summary_formats::SummaryFormats`. Help buttons explain each area; no line under a
  control.
- **App menu.** The menu bar winit and Rune make (the app menu, Rune's Edit and Window).
  winit titles About, Hide and Quit with the process name, the bundle's executable
  (`attune-app`); at the window's first frame `shell::name_app_menu` retitles them with
  the bundle's name, as the Dock, the About panel and the menu's heading show it ("Attune
  RS"; "Attune" outside a bundle), by each item's action (`shell::app_menu_title`). The
  live app adds Settings… (⌘,) after About (`rune::MenuItem`), which opens the same
  Settings window as the status item's, through `Ui::show_settings`.
- **Dock.** Closing the window hides it and the app keeps running (`App::keep_running`).
  A click on the Dock icon, or opening the app again while it runs, always shows the main
  window, restored and in front, whatever else shows (`screen::on_reopen`, given to
  `App::on_reopen`, opening it with `Ui::with_window`); Settings stays as it was and
  comes forward only from its own Settings…. Rune's default reopen would do nothing while
  any window shows and else show the window hidden last, which left Settings the only
  window a Dock click brought back once it had opened.
  `tests/reopen.rs` runs both windows on Rune's headless desktop and sends the reopen.
- **Notifications and the Dock's signals** (`attune_app::notify`). The main window hands
  its `Notifier` the library's and the final pass's publications at each `poll`, with the
  meeting the person looks at: the one on screen while the window has focus
  (`screen::on_focus`). A meeting's final transcript done or failed (its status leaves
  recording, interrupted or live for final or failed) or its outcomes written or failed
  (they leave pending or being written) posts a notification titled with the meeting's
  title, saying which pass and, for a failure, why; only a change seen happen, so nothing
  for meetings already finished at launch, and never for the meeting looked at. The
  first notice due asks macOS for permission (never at launch); notices wait for the
  answer, posted if allowed and dropped if not, and each later notice asks again, which
  macOS answers without a prompt. A refusal changes nothing else. The Settings switch
  turns notifications off; the Dock goes on. A click opens the meeting (the meeting and
  the pass ride in the notification's user info, `notify::Opens`) at the Summary tab for
  the outcomes, or on its transcript for the final pass, and brings the window forward;
  a click that launched the app waits for the library's first read.
  The Dock icon shows a bar while a pass runs: the final pass's share transcribed (its
  "Transcribing · 42%"), and outcomes being written for a meeting whose final pass has
  ended, at their parts read, or none yet. Several at once show their mean, a share not
  known counting as none (`notify::progress`). The badge counts the meetings that
  finished or failed while not looked at and not looked at since, for the life of the
  app. Nothing takes focus, bounces the icon or plays a sound. It all goes through a
  `notify::Desktop`: in the app `macos/desktop.rs` asks with UserNotifications'
  `requestAuthorizationWithOptions:` (alerts only), posts and hears clicks through Rune's
  `rune-notify` (silent; only a bundled app posts), and draws the bar as the Dock tile's
  content view (the icon with an `NSProgressIndicator` along its foot) and the badge as
  its badge label. `tests/notify.rs` drives the window with a stand-in that records what
  was asked, posted and shown.
- **Permissions.** A recording needs the microphone unless it records the other apps
  alone, and system audio unless it records the microphone only. The call app's tap is a Core Audio process tap like the one of
  every app and needs the same System Audio Recording consent, nothing more. `permissions`
  models them as plain values. `macos/permissions.rs` reads and requests them via
  `AVCaptureDevice` for the microphone, and TCC's System Audio Recording consent,
  or Screen Recording for the ScreenCaptureKit fallback. Nothing is asked at launch.
  The engine factory calls `shell::ensure_recording_allowed` before it opens capture.
  That call asks macOS about any permission not yet decided. If a permission is missing,
  the call fails with what the person must do, and the session shows the reason as
  `Failed`. A WAV fixture needs no permission. Capture opens only after this check
  passes, so capture code need not ask again.
- **One copy at a time.** `shell::claim_single_instance` locks
  `~/Library/Application Support/<bundle id>/app.lock` before the window opens. A second
  launch brings the first copy
  forward and exits. The kernel releases the lock when the app exits, so a crash leaves
  no stale lock.
- **Updates** (`updates.rs`, `macos/update.rs`). A build names the
  GitHub repository whose releases it follows (`ATTUNE_RELEASES_REPO` in
  `scripts/app-identity.sh`, stamped by `build-app.sh` as `updates::RELEASES_REPO`);
  without one it never checks. The `attune-updates` thread reads the repository's
  releases ten seconds after launch and then once a day (a failure again within the
  hour), with a User-Agent of "Attune" and nothing else about the app, and takes the
  newest `vMAJOR.MINOR.PATCH` that is not a draft or a prerelease, with its disk image
  `attune-<version>-macos-<arch>.dmg`, and its notes (`body`). A newer one shows in
  Settings and in the status item's menu between meetings: Install Update and Restart,
  What's New… (opening the release page) and, in the menu, Skip This Version, which keeps it
  and older releases quiet (`skipped_version` in `settings.json`) until a newer one, or
  until the person checks. Check for Updates… (the menu) and Check Now (Settings) check
  at once whatever the setting; the menu opens Settings, whose line says "Checking…",
  then up to date, the release found (with Install Update and Restart and What's New), or why it could not check. Each answered check saves when it was and the release it found
  (`last_update_check`, `update_available`): the next launch offers that release at
  once and checks a day after the last answer, else ten seconds after launch. Installing
  downloads the DMG, copies its app beside the installed bundle, checks the copy's
  identifier, version and code signature against the running app's designated
  requirement (so the privacy grants carry over), asks again that no meeting runs, swaps
  the two bundles in one step (`renamex_np`), and restarts; the old copy is removed at
  the next launch. An ad-hoc copy, one outside an app bundle or a folder this user
  cannot write keeps the offer with the reason and the release page. Settings' switch
  turns the check off (`check_for_updates` in `settings.json`).
- **The bundle.** `scripts/build-app.sh` builds `Attune.app` (`com.g0nz.attune`),
  with its icon (`app/Attune.icns`,
  named by `CFBundleIconFile`; a binary run outside a bundle sets it on its Dock tile
  itself). It signs with the hardened runtime and
  `app/Attune.entitlements`, ad-hoc unless `ATTUNE_CODESIGN_IDENTITY` names a keychain
  identity. `scripts/package-app.sh` makes the DMG and notarizes it when
  `ATTUNE_NOTARY_PROFILE` is set. Both build with rustup's pinned toolchain and Apple's
  compilers and SDK, in an environment cut down to a few variables
  (`attune_build_environment` in `scripts/app-identity.sh`), so a Nix or Homebrew shell
  cannot link its libraries in. `scripts/validate-app.sh` refuses a bundle in which any
  Mach-O loads a library from outside `/usr/lib`, `/System` and the bundle, or whose
  icon is missing or unreadable, and
  `scripts/test-app-identity.sh` checks the bundle in `scripts/check` on macOS.

## Capture — `attune-audio`

- **Continuing a recording** (`Capture::continue_recording`, `AudioWriter::resume`): a
  continued meeting's `audio.wav` is opened for appending; new windows follow its
  samples and stream time continues where it ends. Windows of other tracks than its
  channels are fit to them: a one-channel file takes the tracks summed (the final pass
  mixes to mono anyway); in a two-channel file each track goes to its own channel and a
  channel without a track gets silence, so a call continued with the other apps alone
  keeps the system audio in channel 1. A new recording still
  refuses a window that does not fit.

- **Inputs.** Each when the source records it (`SystemAudio::microphone`,
  `SystemAudio::other_apps`); `attune_audio::open` returns the `Capture`, whose `tracks`
  the engine factory reads. The microphone through cpal: the saved device
  (`CaptureOptions::microphone`, by name) while it is connected, else the system default;
  never opened for All apps only. The system audio on macOS
  (`CaptureOptions::system_audio`) through a Core Audio process tap: of every app except
  Attune, or of the app the call runs in. Linux builds without system audio and says so if asked
  for it.
- **The call app** (`call_app`). Zoom, Teams, Webex, Slack, Discord, or a browser with a
  call in it, chosen so: an app with a
  process recording from an input is in a call (a call app before a browser); before
  anyone joins, the one call app open is assumed. The app stays while it has audio unless
  another app is in a call and it is not. Processes belong to apps by a bundle
  identifier table (helpers such as `com.google.Chrome.helper` and `us.zoom.caphost` are
  their app's; Safari's WebKit process is told apart by its name), and the tap is a mono
  mixdown of the app's processes. Once a second the supervisor
  asks whether the app or its processes changed (`Input::moved`) and opens the new tap
  before closing the old one. Until a call app is found, and while its tap delivers
  nothing, the track is silence, filled 100 ms behind the clock so the timeline never
  waits on it. The listing and the tap sit behind `call_app::Processes`, so tests run the
  real input and supervisor on a fake. FaceTime is not followed: its call audio runs in
  `avconferenced`; All apps records it.
- **Supervisors.** Each input runs on its own thread, resampled to 16 kHz there with
  rubato. A device that fails or delivers nothing for 3 s is reopened with backoff from 0.5 s
  to 5 s, for as long as capture runs; losing one input never stops the other. Once a
  second the supervisor asks whether the input would now choose another device (the
  default moved, the saved one came back) and opens it before dropping the old one.
- **The capture contract: a packet per track.** Capture keeps the microphone and the
  system audio apart as two tracks, so the speaker worker can treat the microphone as "you" and
  the echo check can tell the call's sound in the microphone from the person talking
  over it. What a consumer of `Capture` can rely on:
  - Every 10 ms window goes out as one packet per track the capture has (its inputs'
    kinds: `Microphone`, then `System`), in that order, back to back, each with the
    same start time and the same number of samples at 16 kHz. Consecutive windows
    follow each other without gaps, so each track is continuous in stream time.
  - A track is silence wherever its input gave nothing (a device reopening, an app not
    playing), so the other track never waits on it and both keep pace with the meeting.
  - A capture asked to mix (`Capture::mixed`, `CaptureOptions::mixed`) sends one
    `Mixed` packet per window instead, the tracks summed and clamped to [-1, 1].
    The app does not: its session runs a recognizer per track. The quality check mixes
    to compare; the recording keeps the tracks either way.
  - The recording holds exactly what was sent per track (below).

  Buffers are placed by when they were captured; a buffer within 50 ms of where its
  input's last one ended continues it exactly; a stretch an input did not cover is
  silence in its track. A window goes out once it is 250 ms old, so a late buffer from
  either input still lands in it. Packets are 10 ms (the worker queues are sized for
  10 ms).
- **Echo.** On a call without headphones the far side's voices reach the microphone too.
  `attune_core::echo` compares the two tracks' loudness
  over a stretch and says whether microphone speech there is the system audio's bleed
  or the person talking (`EchoEnvelope::hear` takes the packets as capture sends them).
  The session holds the microphone's words for it ("Tracks" above).
- **Start, pause, resume.** `start` waits for each input's first open and fails with the
  device's own reason (no microphone; permission refused in System Settings), so Record
  never records silence. The timeline starts once every input is open, at the moment the
  last open returned on its supervisor's thread. `stop` closes the
  devices and lets out what they delivered, the last window padded to 10 ms; the next
  `start` continues stream time where it ended.
- **The fixture.** `ATTUNE_AUDIO_FIXTURE` replaces every device with the WAV file, played
  through the same supervisor, resampler, timeline and writer, as the microphone track.
  `ATTUNE_SYSTEM_AUDIO_FIXTURE` adds a second file as the system-audio track
  (`Fixture::as_input`), so a call's two sides can be two fixtures. It stands in for the
  system audio as a device does: only when the source records other apps (Call or Listen
  only), so with In room the meeting is a room either way. With Listen only the
  microphone's file is not played: the system audio's is, or without one the first file as
  the system audio.
- **The audio writer.** `CaptureOptions::recording` (or `Capture::record_to`) saves every
  window to a new 32-bit float WAV with a channel per track (channel 0 the microphone,
  channel 1 the system audio; a recording of one track, either, is that one channel), on its own thread, readable only by its owner, placed by
  stream time (a missed window becomes silence). One stereo file rather than two separate
  files: the final pass's readers already average a file's channels to mono, so they
  read it unchanged, and a later per-track pass can take the channels apart. The header is
  brought up to date whenever the writer catches up, so the file is always a complete WAV;
  `stop` waits until everything sent is on disk, and dropping the capture finishes the
  file. It goes in the meeting's package, at `MeetingStore::audio_path(id)`.
- **Defaults.** `CaptureOptions::default()` records the microphone and, on macOS, every
  app's sound; the window's capture choice sets it per meeting.

## Meetings on disk — `attune_core::store`, `finish`, `library`

### The meeting package

One folder per meeting in the meetings folder (`ATTUNE_MEETINGS_DIR`, else
`~/Documents/Attune/Meetings`):

```text
<meetings folder>/                 0700
  <meeting id>/                    named by the meeting's UUID
    meeting.json                   the document, format "attune-rs meeting", version 7, 0600
    audio.wav                      the recording (the audio writer's: 16 kHz float, a
                                   channel per track, the microphone's first; the
                                   system audio alone is one channel)
    active.lock                    an flock held by whoever is changing the package
    topics.json                    what it was about, written by the Live Map
    outcomes.json                  what it came to, written after the final pass
    alerts.json                    its alert rules and alerts, written while it records
    notes.json                     the person's notes, written as they type them
  .projects/<project id>.json      a project (attune_core::projects)
  .actions/
    actions.json                   tracked actions and dismissed review items, format "attune-rs actions", version 2, 0600
    active.lock                    an flock held while changing actions.json
```

The format names ("attune-rs meeting", "attune-rs alerts", ...) keep the spelling every
package already on disk has: they name the file format, not the app, so a package moved
from another meetings folder reads as it did there.

- **The document** (`MeetingDocument`): ID, `created_at` and `updated_at` (RFC 3339 in UTC),
  a `revision` each save increments, a title, the
  `stage`, and the transcript as the ledger keeps it (turns of timed words with their IDs,
  speaker segments, remaps). A newer version is refused with a clear reason.
- **Language** (format version 2): what the meeting was recorded in, which picks its final
  pass's model and survives a crash. A version 1 document has none and reads as English;
  saving it writes the current version.
- **Speaker names** (format version 3): the names the person gave voices, by speaker ID
  (`speaker_names`, left out while empty). An older document has none; every voice reads
  as "Speaker N" (or "You").
- **Project** (format version 5): the project the meeting is filed in (`project`, a
  project's ID, left out while none). An older document has none. Version 5 also wrote
  `one_voice` when speaker detection was off; speaker detection is always on now, so the
  key is ignored on reading and not written again, and such a meeting's final pass finds
  its speakers.
- **Engines** (`engines`, `MeetingEngines`, added within version 5, left out while none):
  the names of the live and final speech models and the live and after-the-meeting
  speaker models it was made with, each left out when that role did not run (an
  import's live ones, speakers with detection off, speakers after a call). Saved as the
  engines are made, so the final pass and a crash's recovery run them; a continued
  meeting keeps its latest recording's. Kept in version 5 so a build from before reads
  the package (it passes over the field, and drops it if it saves the meeting). A
  document without it was made before; its final pass runs Automatic. The saved
  meeting's header shows them under its date line ("Live: …, … · Final: …, …").
  Rerunning a saved meeting's final pass with another engine is not built; the recorded
  names make it possible: a library command that sets `final_speech`/`final_speakers`
  and hands the meeting to `Finisher::finish` again, with the stage back to `live`.
- **Corrections** (format version 6, `corrections`, `correction::Correction`, left out
  while none): the stretches of the recording whose transcript the person corrected by
  hand, one per correction saved (from the first word of the passage corrected, before
  or after, to the end of its last). A final pass keeps the turns over them as the
  person left them, deletions included, and takes its own words elsewhere
  (`MeetingDocument::set_final_transcript`); a stretch rather than a mark on a turn,
  since a deleted word leaves no turn behind. A correction belongs to the meeting's
  language: changing it (`MeetingDocument::set_language`, as Transcribe Again and
  Continue in another language do) forgets them, so that pass replaces the corrected
  words too. An older document has none.
- **Details** (format version 7, `location` and `context`, `store::MeetingDetails`, left out
  while empty): where the meeting takes place (one line, at most `store::MAX_LOCATION`
  characters) and background context (at most `store::MAX_CONTEXT` characters). Both are
  normalized on save and read, and included in the outcomes and summary prompts as untrusted
  source material distinct from the agenda. An older document has neither.
- **Projects** (`attune_core::projects`): one JSON file per
  project, `<meetings folder>/.projects/<id>.json`, with `id`, `name`,
  `instructions`, `terms` (the project's meetings' terms, before the person's for every
  meeting; absent in older files and in a Swift project's), `createdAt` (kept when it is
  saved again) and `captureDefaults`
  (`language`, `audioSource`, `meetingType` and `liveMap`, the last two missing in a
  Swift project's; a `diarization` field is ignored on reading and written as `true`,
  which builds up to 0.0.4 need to read the file, and a `refinement` field is ignored),
  written atomically on the library thread; deleting one removes its file only, so its
  meetings name a project no longer there and every list shows them in none; the hidden
  folder is no package, so the library and recovery pass it by. The Swift app's, in
  `Projects` beside its sessions, are read and never written; one in both is Attune's.
- **Actions** (`attune_core::actions`, `<meetings folder>/.actions/actions.json`, format "attune-rs actions", version 2):
  durable tracked actions and dismissed review items stored separately from meeting
  summaries. Format version 2 adds `dismissed` (`DismissedOutcome` records for items
  dismissed from "To review"). Older version 1 files read with no dismissed items. Writes
  keep version 1 while `dismissed` is empty and switch to version 2 once any dismissal is
  stored, so older builds refuse to overwrite the file instead of dropping dismissals. Each
  `TrackedAction` has a stable `ActionId`, a title, a completion status, an optional owner,
  an optional `Due` date with the meeting day used as its reference, an optional project ID,
  an optional `sent_to_reminders` timestamp, and a list of `ActionSource` links back to
  meetings (each keeping the meeting ID, a title and timestamp snapshot, linked `OutcomeId`
  values, an owner snapshot, cited passage times, and normalized extracted titles). Every
  write acquires an exclusive lock on `.actions/active.lock`, reloads `actions.json` first,
  and writes atomically through a synced temporary file. A damaged file or a file saved by
  a newer version of Attune causes reads and writes to fail with `StoreError::Unreadable`
  and is never overwritten. The `attune-library` thread reads the store on scan, publishes
  `LibrarySnapshot::actions`, `dismissed`, `review_meetings` (precomputed open, unaccepted,
  non-dismissed action items across non-archived Attune and Swift meetings, newest meeting
  first, with pre-folded search text), `dismissed_reviews`, and `actions_error`, and
  handles manual additions, single and bulk acceptance from meetings (stamping a persistent
  `OutcomeId` on older writable meetings when an `OutcomeId` is absent), dismissing and
  restoring review items (stamping an `OutcomeId` on writable meetings when an `OutcomeId`
  is missing and pruning matching dismissals when review items are accepted or linked),
  linking sources across meetings, edits, completion toggles, and deletions. Once an
  extracted action item is accepted or linked, the Actions page, the meeting's Outcomes and
  Summary tabs, live carry-over, and Send to Reminders all read and update the same
  `TrackedAction`. On regeneration, extracted outcomes match existing tracked actions and
  dismissed items by persistent `OutcomeId` or by an unambiguous one-to-one passage match.
  Ambiguous overlaps (such as one passage yielding two actions, or only the title or part
  of the evidence agreeing) are shown as possible matches so the user can link each overlap
  to an existing action or add it as a new action, and Accept all skips those ambiguous
  items and reports the count. Tracked actions linked to a meeting stay visible even if
  regeneration omits them. Moving a meeting to the Trash keeps its tracked actions by
  default. The Trash dialog offers to permanently delete only actions whose sole source is
  that meeting, keeping actions shared with other meetings and stating that deleted
  actions cannot be restored with the meeting. Before moving a meeting when action deletion
  is requested, the library verifies that the Actions store is locked, readable, and
  writable. If action deletion still fails after the move, the library reports that the
  meeting moved to the Trash while the actions were kept and can be deleted from the
  Actions page. Removed meetings display as unavailable until they are restored.
- **Terms** (format version 4): the terms the meeting was recognized with (`terms`, left
  out while empty), saved as the engines are made, so the final pass, and recovery after
  a crash, take them too. An older document has none.
- **Alerts** (`alerts.json`, format "attune-rs alerts", version 1, beside the document):
  the alert rules the meeting ran with (`rules`) and the `attune_core::alerts::Alert`s
  they raised, each naming its rule, written whole by the alerts' thread as the meeting
  starts and after each new alert (`MeetingStore::save_alerts`), unclaimed as
  `topics.json` is and for the same reasons, citing by time. The rules and the alerts'
  names came later in the same version: a file from before reads with no rules and
  alerts named by their conditions, and a build from before reads a new file's alerts
  and passes over the rest. A missing or unreadable file reads as none;
  the library rereads a folder when it changes.
- **Notes** (`notes.json`, format "attune-rs notes", version 2, beside the document):
  the `attune_core::notes::Note`s the person typed, in the order kept: its words, and
  for one typed while the meeting recorded the stream time of the latest words then
  (`at`); one added to the saved meeting has none. Version 1, from before notes could be
  added later, reads as it is, every note with its time. The library's thread is
  its only writer (`MeetingStore::add_note` and `edit_note`, read, change and write
  whole, unclaimed as `topics.json` is), one request at a time: an edit names the note
  as the window showed it (`notes::NoteEdit`, rewrite or delete) and is refused when no
  note is that one any more, so two edits sent at once each find their note. It
  refuses a folder with no `meeting.json`, so a Swift meeting is
  never given one. A missing or unreadable file reads as none: a meeting saved before
  notes opens as before, and `meeting.json` keeps its format version.
- **Topics** (`topics.json`, format "attune-rs topics", version 1, beside the document):
  what the meeting was about, as `attune_core::topics::Topic`s (label, summary, visits in
  stream time), with the rest of its map beside them (`topics::MapDetails`: the loops
  closed while it recorded, the themes, each agenda item's progress by its ID, each
  citation as its passage's start), written whole by the Live Map that mapped the meeting
  (`MeetingStore::save_topics`) after each of its replies and once more after Stop. The
  lock does not cover it: the Live Map is its only writer, and a final pass holding the
  lock for minutes never makes it wait. It cites the meeting by stream time, so the final
  pass, which keeps the audio's times, leaves
  it true with no matcher to carry citations over. A missing or unreadable file (a newer
  version) reads as no topics; the meeting still opens. The rest of the map is in
  optional fields an older build passes over, so version 1 stayed: a file written before
  them reads as a map with none. A Swift meeting's come from its `liveMap` (closed
  loops, themes, `agenda`). The library rereads a folder when
  this file changes, as when its document does.
- **Outcomes** (`outcomes.json`, format "attune-rs outcomes", version 5, beside the
  document; version 1 reads with nothing done to any outcome, a version 1 or 2
  file's one summary reads as the first version, its time unknown, every version
  before 4 names its type by a built-in's ID, and every version before 5 names its
  summary format by a built-in's ID): what the meeting came
  to, as `attune_core::outcomes::MeetingOutcomes`: the
  brief (the type the meeting ran with: a built-in's ID, or one of the person's whole,
  its ID, name, look-for kinds, alert rules and summary sections; the agenda as typed, the Live Map's loops still open at
  Stop, each by the start times of the passages that raised it; for an old Swift
  meeting, `swift_package`, the package its transcript is read from; `kept`, the
  person's outcomes the passes must keep: action items made from live loops, and while
  the outcomes are written again those the person had changed; `prior_identities`, the
  identities of previously written outcomes while outcomes are regenerated so
  `outcomes::carry_over_ids` preserves an `OutcomeId` on unambiguous one-to-one matches and
  assigns fresh IDs to new or ambiguous extractions) and the progress:
  `pending` (written at Stop's hand-over, before the final pass), `written` (the
  outcomes, each with an optional persistent `OutcomeId` (`id`, absent in older saved
  meetings), its kind, title, owner, its due date as said (`due`) or as the
  person set it (`due_on`, `2026-11-14`; `outcomes::Due`), the start times
  of the passages it came from, and what the person did to it: `done`, `removed` (kept,
  never shown, so writing them again cannot bring it back), `edited`,
  `suggested_title` and `suggested_kind`, the model's title and kind once the person
  changed them, and `sent_to_reminders`, when it was last sent there; `summary_failed`, why
  the summary could not be written again in a format chosen since; `parts`, a long
  meeting's part summaries by where each starts, which another format is written from;
  `title`, the
  title suggested for a meeting that had none, absent in older files; and `missing`,
  for a long meeting, the parts the model could not read or the summary it could not
  write, as a sentence the window shows) or `failed` with
  the reason; while a long meeting is read in parts, `writing` with `parts_read` of its
  `parts` (`Progress::Writing`). Beside the progress, `summaries`: every summary the
  meeting has had, oldest first, the last the current one that the tab shows, the
  exports write and the search reads (`outcomes::SummaryVersion`): `at`, when it was
  made; `made`, `written` by the model, `edited` by hand, or `restored` `from` an
  earlier one by its place; `format`, the format its sections are in (absent is
  Standard); and the `sections`, each Markdown or the kind of outcome it lists. Writing
  the outcomes again starts from `pending` and keeps them, and nothing is pruned: a
  version is a few kilobytes. The brief's `summary_format` is the format the summary
  is written in next; while it differs from the current one's, the summary is being
  written again (`MeetingOutcomes::summary_writing`); restoring a version sets it to
  that version's. `missing`, `writing`, the due
  date set, the model's kind, `sent_to_reminders` and the formats came later in version
  2, each absent when unused: an
  older build passes over them and reads a file still `writing` as none;
  `MeetingStore::outcomes_due` lists one still `writing`, and one whose summary was being
  written again, with the pending ones. Two threads write it, unclaimed as `topics.json` is and for the same
  reasons: the synthesis (`MeetingStore::save_outcomes`) and the library with the
  person's edits (`MeetingStore::update_outcomes`, which reads, changes and saves under
  a lock that every save of outcomes in the process takes, so neither loses the other's
  change). It cites by time as topics do. Speakers in its text are the model's
  references (`{P1}`; `attune_core::speakers::with_names`), so a name given later shows.
  A missing or unreadable file reads as none. `MeetingStore::outcomes_due` lists the
  pending ones. A Swift meeting's outcomes that Attune writes go in a folder named by
  its ID in the meetings folder, holding only `outcomes.json` (made for it; it is no
  package, so the library and recovery pass it by), and never in the Swift package.
- **Stages** (`Stage`): `recording` (written at Start; on disk with nobody holding the
  lock, the recording was interrupted), `interrupted` (being recovered from its audio),
  `live` (saved at Stop; the final pass is to run), `final`, `failed {reason}` (the final
  pass could not run; the transcript stays as it was).
- **Writes**: a temporary file, synced, renamed over the
  document, and the folder synced, so after a crash the document is the old one or the new
  one, whole. Files and folders are readable only by their owner.
- **One writer, no lost edits**: only the holder of the package's lock (`Claim`) saves, and
  each save names the revision it was based on; a save based on an older revision is
  refused (`StoreError::Conflict`) and the newer document is kept. The folder is the
  meeting's ID, so a second save can only land in its own folder and a meeting is never
  made twice (`create` refuses a folder that has a document).
- **In progress**: a reader tries a shared lock on `active.lock` opened read only: held
  means recording or finishing; a lock file left behind by a
  finished owner does not count, and nothing is created. A claim made while a reader holds
  that shared lock waits the moment out; only an owner's lock refuses it (`StoreError::Busy`).

### The final pass — `attune_core::finish`

- `Finisher` is the `attune-finisher` thread. The session hands it each saved meeting; it
  claims the package, runs the `FinalPass` over `audio.wav`: a `FinalDiarizer` (the
  speaker engine in `attune-diar`), when there is one, and a `FinalTranscriber`
  (`attune-asr`'s, in the meeting's saved language, with its saved terms), each the model
  its package names (`engines`; Automatic without). It loads the saved transcript into a
  ledger, replaces its speakers with the final ones (a `History` over the whole meeting;
  none heard keeps the live ones), `promote`s the final words, saves the package as
  `final`, and tells the session, which shows the result if that meeting is still on
  screen (`Report::Promoted`). The diarizer is given the live speakers as the speaker
  engine labelled them, before the meeting's remaps, so each final voice keeps the ID it
  had live; the remaps then resolve the result, so two
  voices the person merged stay one even when the final pass tells them apart. Either failing fails
  the final pass.
- **Priority**: the session holds `Priority::live()` from Start until the meeting is
  saved; the final pass waits
  before loading its model and before each piece of audio while any live work holds it. A
  final pass delays the next meeting's live engine by at most one piece (15 to 30 s of
  audio, a fraction of a second on Metal).
- **Recovery** (`Finisher::recover`, at launch): every package nobody holds whose final
  pass is still to run — a `recording` document left by a crash, audio with no document at
  all, or a `live` meeting whose final pass was cut short — is queued. An interrupted
  meeting gets its transcript and its speakers from its audio. A failed final pass is not
  retried on its own.
- **Transcribe Again** (`Finisher::transcribe_again(id, Again { language, final_speech },
  done)`): a saved meeting's final pass runs again over its whole recording in another
  language, also one already final or whose pass failed. On the thread, before the
  pass, the package takes the language and the final speech model (`engines`) and goes
  back to `live`, so a quit before it finishes leaves it to recovery in the new
  language; its transcript stays until the pass replaces it. A meeting being recorded
  is refused (its package is in use) and `done` hears why. The window then has the
  outcomes and summary written again from the new transcript
  (`Synthesis::write_again`), which keeps the outcomes the person added or changed. Its
  other language forgets the person's corrections, so the pass replaces them; the
  window's question says so first when there are any. A final pass in the meeting's own
  language (Continue's at Stop) keeps them.
- `Finisher::stop` ends the thread after the current piece and waits until it freed its
  model; the app calls it before exit. A meeting cut short stays `live` and is recovered at
  the next launch.
- **Progress** (`Finisher::progress`, a `Publisher<Progress>`): the meeting being
  finished and the whole percent of its recording transcribed, from each `proceed` the
  transcriber makes; no share while the speakers are found; nothing between meetings.
  The window shows it on that meeting's page ("Transcribing · 42%").

### Imports — `attune_core::import`, `attune_audio::import`, `attune_app::import`

Imported audio is decoded on a worker thread, titled from the file when no title is given,
and run through the meeting's usual final pass.

- **When a recording was made** (`Recording::read`): a WAV's
  Broadcast Wave origination (`bext`), else the date in its tags, else a QuickTime or
  MP4 movie's creation time (`mvhd`), else when the file was created. A date needs a
  time of day; one without a zone is local time, at the offset in force then
  (`Calendar::utc_offset`). Symphonia reads the tags; `import/container.rs` reads `bext`
  and the `moov` box.
- **Recordings** (`attune_audio::import::decode`): each file's first audio track, decoded
  with symphonia (MPL-2.0, pure Rust), less
  an AAC encoder's priming and padding (the track's one edit, `elst`, else Apple's
  `iTunSMPB`; symphonia applies neither), mixed to mono and resampled to 16 kHz, joined in the order given into an owner-only float
  WAV in the meetings folder (`.import-<id>.wav`; a leftover is removed when the thread
  starts). Progress is the share of the files' frames read; quitting stops it between
  packets and removes the file. `MeetingStore::import_recordings` then makes the package
  (the file moved in as `audio.wav`, dated by the first recording, `live` with no turns,
  the card's title or the first file's name, terms and project) and
  the importer promises its outcomes (`Synthesis::mapped`) and queues its final pass
  (`Finisher::finish`), as Stop does; recovery finishes one a quit cut short. A failure
  removes the package.
- **Opus** (`decode`'s `Opus`): symphonia finds an Opus track in Ogg (`.ogg`, `.oga`,
  `.opus`), WebM (its `mkv` format) and MP4 but cannot decode it; opuscule does (MPL-2.0,
  pure Rust, already in the tree through Rune's Ogg and WebM audio, as Rune decodes it in
  `crates/rune/src/video/foreign.rs`): mono or stereo at 48 kHz, the header's output gain
  applied, its pre-skip left out, an Ogg stream cut at its last granule position
  (symphonia's gapless length), an MP4's edit list winning when it has one. A WebM's
  last frame stays whole (at most 20 ms more).
- **Transcripts** (`attune_core::import::read`): Attune Markdown (Attune's export is
  one: `# Title`, `- Language:`, `- Duration:`, `**Speaker** · HH:MM:SS`
  turns) and JSON (Attune JSON's `turns`, or Attune's export's
  `passages`). Words are spread over each turn's time; speakers are numbered in the
  order they first speak, "You" stays You, and names other than "Speaker N" are kept.
  `MeetingStore::import_transcript` saves it as `final` at once, in the file's language
  else the card's.
- **Mapping an import** (`Brief::unmapped`): no Live Map heard it, so with the Live Map
  on, `Synthesis` maps the saved transcript first (`mapper::map_saved`: the Live Map's
  requests over its passages in order, summaries every few and at the end, the topics
  saved after each reply), then writes the outcomes from the loops it left open. A
  failed request is tried once more, then the mapping stops and what was mapped stays;
  when nothing could be mapped (no model yet) the
  brief stays unmapped, so Try again maps it.
- **Tests.** `attune-core/tests/import.rs` (Markdown and JSON fixtures,
  Attune's own exports read back, packages made and removed on failure);
  `attune-audio/tests/import.rs` (synthetic `say` speech in M4A and MOV, trimmed to the
  sample, joined WAVs sample for sample, each date source); `attune-agents/tests/synthesis.rs` (mapped first, mapped
  when tried again); `attune-app/tests/import.rs` (scripted dialogs and clicks against
  the real importer, library and final pass with a fake transcriber: the order, moving
  and removing, the progress; and the decoded fixtures
  through the real Parakeet v3 when it is installed).

### Old Swift meetings — `attune_core::swift`, read only

A folder with a `session.json` (schema 3 or older) is a Swift Attune package. It is read as
the Swift app shows it: raw turns with the person's corrections applied, each speaker by
its participant's name (Swift `MeetingSessionSnapshot.project`), each Swift turn one
Attune turn holding its text. Nothing is written, its lock is never taken (only tested
read only, as above, on `.attune/session.lock`), and it is never marked interrupted. Turn
UUIDs map to `TurnId`s as described under Domain types.

What the Swift app wrote comes as Attune keeps it: the Live Map's topics placed on the
meeting by time (`topics::lanes`, as the live ones are), its loops still open or parked,
the outcomes with what the person did to them (done, rewritten with the model's title,
removed and so not shown), the latest summary split into sections as the
Swift `SummaryDocument.parts` does, the meeting type (a built-in one by its Swift ID,
else General), the agenda and the meeting's project. Citations go through the final
pass's `evidenceReplacements` to turns that exist, and become the turns' start times; a
citation of nothing left is dropped. Participant References (`{P3}`, numbered by Swift
participant) become Attune's (numbered by voice), or the name of a participant who
never spoke. Each part is read leniently: one this build cannot read is left out, and
the meeting still opens. The Swift app's projects are read from the `Projects` folder
beside its sessions (`ProjectStore`), read only.

### Saved meetings, exports and the library

- `SavedMeeting::open(folder)` reads either kind into one model: title, date, status
  (`Recording`, `Interrupted`, `Live`, `Final`, `Failed`), language, turns, speaker
  names, topics, alerts, the person's notes, its brief and the progress of its
  outcomes, and a Swift meeting's project. An Attune package also gives the terms it was recognized with
  (`terms`). `passages()` groups them as the window does.
- `cleanup::readable`: fillers ("uh", "øhm"; not
  "er", which is Danish) and words said twice in a row are dropped, nothing reworded.
  Transcripts on screen, live and saved, the text and Markdown exports, the passages the
  Live Map reads and the transcript the outcomes and summary are written from read
  cleaned; the saved document and JSON keep every word, and the alerts read the words as
  heard. `readable_tail` cleans words that go on from earlier ones (a draft tail) without
  capitalizing the first.
- `export` writes text, Markdown or JSON, one block per passage. Markdown puts the
  meeting's summary (the sections the model
  wrote) and its outcomes by kind (`- [ ] title — owner (due)` for action items, a date
  set as `(due 2026-11-14)`, `[x]`
  once done, the time it was said for the rest; removed ones left out) before the
  transcript, once written. Each carries the person's notes before the transcript,
  oldest first: Markdown's `## Notes` (`- text [00:01:05]`, or `(after the meeting)`),
  text's `Notes:` lines (`[00:01:05] text`), JSON's `notes` as `notes.json` keeps them
  (left out when there are none). Copy, which copies the text export, carries them too.
  Load Transcript reads such an export back without them: its turns start only at a
  speaker's line. `outcomes_csv` writes the outcomes alone for a spreadsheet: a row per
  outcome shown (kind, title, owner, due date as `2026-11-14` when one is set or the
  words name one, else the words; done for an action item; the time of its first
  evidence), RFC 4180 with every cell quoted and CRLF rows, a UTF-8 byte order mark so
  Excel reads it as UTF-8, and a cell starting with `=`, `+`, `-`, `@`, a tab or a
  carriage return prefixed with `'` so it reads as text, not a formula. `reminder`
  makes an action item a reminder: its title, the owner, the due words that name no one
  date and the meeting's title and day in the notes, and the due date.
- **Export Audio…** (`audio_export::export_audio`; the window's `screen/audio.rs` and
  `attune export-audio MEETING FILE` share it). A package's `audio.wav`
  (`SavedMeeting::recording`, `None` for a loaded transcript or a Swift meeting) becomes
  one mono 16 kHz track with every frame kept: M4A (AAC at 32 kbit/s constant, by
  `/usr/bin/afconvert`, macOS's encoder; 29 MB for two hours) or 16-bit WAV, as the
  file's extension says (`AudioFormat::of`). The tracks are summed, so a side heard
  alone keeps its level; a soft limiter passes samples up to 0.5 (−6 dBFS) unchanged
  and bends louder ones on a tanh curve that never reaches full scale, so where both
  sides talk at once nothing clips. One streaming pass a second of audio at a time, no
  second pass for a whole-file level. The file is written beside the destination under
  a hidden name and renamed over it when complete; Cancel (checked each second of
  audio, and the encoder killed) or a failure removes it, so nothing partial is left and
  an existing file is replaced only by a finished one. The package is only read. Progress
  is the mix's share of frames, then the encoded file's size against its constant bit
  rate's (a two-hour two-track recording: mix 1.4 s, encoder 3.5 s; WAV 1.3 s). Without
  `afconvert` (Linux) M4A says so and WAV still works. In the window it runs on the
  `attune-audio-export` thread, one at a time; the status bar shows how far it has come
  with Cancel, then that it was exported or why not, until dismissed; quitting cancels
  it. The item is greyed out while the meeting records or is continued, while its final
  transcript is made, without a recording, and during another export; in the Export
  menu its tooltip says which (a native popup, the sidebar row's, shows no tooltips).
  The CLI refuses a meeting still recording.
- `Catalog` reads both folders into a `LibrarySnapshot` (newest first), rereading a folder
  only when the sizes and times of its documents or its lock changed. Unreadable folders are listed as skipped, never repaired; two
  packages with one ID keep the Attune one. A Swift meeting's outcomes that Attune
  wrote (above) take the place of the Swift app's, and their file is in its
  fingerprint. The snapshot lists every project, Attune's and the Swift app's.
- **The project brief** (`LibrarySnapshot::project_brief`, `projects::brief`): for a
  meeting in a project, the project's instructions, then its
  meetings that started earlier, newest first, the three newest with their summary and
  outcomes and the rest by their decisions and the action items not done (each action
  item marked `[open]` or `[done]`, removed outcomes left out), until 12,000 characters,
  under a heading that marks it untrusted and not this meeting's. `None` when
  the project has neither instructions nor earlier meetings.
- **Carried-over action items** (`LibrarySnapshot::carried_over`): for a meeting in a
  project, the action items neither done
  nor removed of the latest of its meetings that started earlier; `None` when that one
  left none open (older ones are not looked at). The live Outcomes tab shows them, each
  with a box that marks it done in that meeting (`Library::edit_outcome`).
- **Search**: every query word must appear in one field (the
  title, the speakers, one of the person's notes, a section of the current summary, or
  one passage), ignoring case and accents; up to five hits per meeting,
  notes, then the summary, before passages, each with about 120 characters around the
  match. A note's hit (`Field::Note`) carries its time and the passage there (the first
  ending after it), or neither for a note added after the meeting; a summary's
  (`Field::Summary`) its section's title, and opens the Summary tab. Earlier versions
  of the summary are not searched.
- `Library` is the `attune-library` thread: it scans at once, when asked (`refresh`, which
  the app calls after each save) and every two seconds, and publishes through
  `publish::Publisher`. The core has no platform code to watch folders with, so it
  compares the stamps on a timer.
- **Meetings as read.** Each `LibrarySnapshot` holds every meeting it lists as read, with
  its passages grouped (`open(id)`, an `OpenMeeting` of shared `Arc`s replaced only when
  its folder changes). Opening, searching or exporting a meeting reads nothing from disk,
  for about 0.6 MB of memory per hour of meeting.
- **Projects and filing** (`Library::create_project`, `Library::save_project`,
  `Library::delete_project`, `Library::file`, `MeetingStore::file_in_project`): a new
  project gets its ID at once and is saved on the library thread; a saved one is
  written whole (a new name, instructions or defaults), a deleted one's file removed;
  a Swift project is refused (`StoreError::ReadOnly`) and its file never touched; filing an Attune meeting claims its package and saves its
  `project`, at any stage (the final pass keeps it), refused while it records or
  finishes. A Swift meeting is never written, so it is never filed here. A failure is
  published as `failed_edit`, as a speaker edit's is.
- **Titles and details** (`Library::set_title`, `MeetingStore::set_title`,
  `Library::set_details`, `MeetingStore::set_details`): the suggested title taken or Rename
  in the sidebar sets the title alone; Details sets title, location and context together.
  Both claim the package and are refused while it records or finishes. Read-only meetings
  disable editing.
- **The Trash** (`Library::trash`, `MeetingStore::trash`, `store::Trash`): the library's
  thread claims the package, refuses one held by another owner or whose final pass is
  still to run (`StoreError::InUse`), and moves the folder whole with the `Trash` it is
  given, holding the claim meanwhile so nothing starts on it; nothing is deleted. The
  app gives the system's Trash; tests give a folder of their own. A read-only meeting's
  folder is not Attune's to move: asking fails as for a meeting not there.
- **Speaker edits** (`Library::edit`, `MeetingStore::edit_speakers`, `SpeakerEdit`): a
  rename (trimmed; empty gives the voice its "Speaker N" back) or a merge of one voice into
  another, run on the library thread, which claims the package, saves it and publishes the
  meeting as saved. A merge is the ledger's `Remap` (the same as the speaker engine's), so
  turns keep their IDs; the target keeps its name. Only an Attune meeting whose final pass
  has run (`final` or `failed`) takes edits: the final pass would otherwise replace them,
  and Swift packages are never written. A refused or failed edit is published as
  `failed_edit`, numbered so that the same failure twice is news twice.
- **Transcript corrections** (`Library::correct`, `MeetingStore::edit_transcript`,
  `correction::TranscriptEdit`): a passage's words rewritten, or the passage moved to
  another voice, as the turns the window showed and the turns that take their place.
  The library thread claims the package, refuses a meeting whose final pass has not
  run (`StoreError::NotFinal`) and a correction whose turns are no longer in the meeting
  as shown (`StoreError::NoSuchPassage`, nothing written), records the stretch
  corrected, and saves through the revision check. Undo is the same edit the other way
  round, which takes the stretch's record back. The time rule (`correction`): words
  are compared as the transcript shows them, between spaces; an unchanged word keeps
  its times and confidence, a changed run that replaces as many words takes their
  times one for one, a run of another length shares the replaced words' span evenly,
  words added between two share the pause between them, and a changed word's
  confidence is 1. Search, jumps, playback and exports read the corrected words at
  those times. The outcomes, summary, title and map are not written again.
- **Outcome edits** (`Library::edit_outcome`, `OutcomeEdit`): done or not, remove, a
  revision of its kind, title, owner and due date in one (`Revision`; the model's title
  and kind kept beside the person's the first time each changes, so writing the
  outcomes again knows them), or sent to Reminders at a time, of the outcome the
  window showed (found by value; gone, as when they were
  written again, it fails with that reason). Saved without claiming the package, as the
  synthesis saves outcomes. A Swift meeting's are saved beside the meetings, starting
  from what the Swift app wrote.

## Local models — `attune_agents`

### In plain English

Features that ask a language model about the meeting (the Live Map, and after
the meeting its outcomes and summary; watches later) use one model. That model runs on this computer, never in
the cloud. Attune downloads it once, when the person asks in the side panel, and runs it in a
helper program, llama.cpp's `llama-server`, which ships inside the app. There
is one helper for the whole app. It starts when the first question comes (or a
little earlier, when a meeting that will need it starts) and stops after ten
quiet minutes and when Attune quits. It answers one question at a time; a
question someone is waiting for goes ahead of background work. If the helper
crashes, that question fails and the next one starts it again after a short
pause. Answers stream in word by word, a caller can stop one half-way, and
every failure comes back as a typed error with a message a person can read.
The client talks only to addresses on this computer.

While a meeting records, the Live Map reads each new stretch of the transcript in
the background (its passages without fillers and repeats, `cleanup::readable`) and asks
the model what it is about: the topics, the questions nobody
has answered yet, the items put off for later, the disagreements, and how far the
meeting has got with the agenda the person typed before pressing Record. The side
panel shows it. Nothing waits for it: when the model is slow, busy, missing or
failing, the transcript goes on as before and the panel says why.


### The models — `attune_agents::catalog`

- `DecisionModel::H2OLightning4B` (`h2o-lightning-4b`, Attune Lightning 4B v3.2 from
  `cfl4g/attune-lightning-4b-gguf`, Apache-2.0, one 2.74 GB Q4_K_M GGUF, no draft head,
  about 4.4 GB resident): fixed decision model for the Live Map, live alerts, live coach,
  and Map Meeting over `POST /v1/systemone`. When v3.2 is not yet downloaded, `ModelServer`
  accepts a verified local v2 file (`attune-lightning-4b-v2-Q4_K_M.gguf`) as an offline
  fallback while the UI offers v3.2 as an update; neither model is auto-downloaded or
  deleted, and v3.2 takes over on the next server start once verified.
- `BuiltInModel`: Gemma 4 26B-A4B (`gemma4-26B`, recommended, about 16.5 GB) and Gemma 4
  E4B (`gemma4-E4B`, about 7.3 GB), for post-meeting outcomes, summaries and titles. Each
  is two files from Hugging Face, the quantization-aware Q4_0 weights and the multi-token
  prediction draft head, pinned by repository revision, size and SHA-256. `suggested(memory)`:
  a model fits when the computer has its memory plus 8 GB.

`ServedModel` wraps either a `Chat(BuiltInModel)` or `Decision(DecisionModel)`.
`catalog::ensure` / `catalog::ensure_decision` / `catalog::ensure_served` download into the
speech models' folder (`Attune/Models`, or `ATTUNE_MODELS_DIR`) through
`attune_asr::catalog`'s resumable, verified download; `catalog::installed*` checks without
hashing. The `fetch-language-model` example runs `ensure_served` from the command line.

A request never downloads: a model that is not installed fails with
`ModelError::NotInstalled` ("Download Attune Lightning 4B v3.2 before using the built-in model")
rather than start a multi-gigabyte download in the middle of a meeting.
`ModelServer::prewarm` does download first.

### The server — `attune_agents::ModelServer`

One per app, shared as `Arc<ModelServer>`, keeping strictly one model resident at a time:

- **Start.** `perform(model, priority, cancel, body)` / `complete(...)` / `decide(...)`
  takes its turn, starts `llama-server` if needed, and runs on the caller's thread. Callers
  are background workers, never the session or capture threads. The server listens on a free
  loopback port:
  - For a `Chat` model (Gemma 4): `--ctx-size 32768 --parallel 1 --jinja --cache-reuse 256`,
    the draft head (`--model-draft`, `--spec-type draft-mtp`), and `--swa-full` for E4B only.
  - For a `Decision` model (H2O-Lightning-4B): `-c 16384 -b 8192 -ub 8192 -np <4|8>
    --kv-unified --jinja --cache-ram 1024 --ctx-checkpoints 32 --checkpoint-min-step 256`
    (8 slots on machines with 24 GB+ RAM, 4 on smaller machines; no draft head, no `--swa-full`).
  It counts as started when `/health` answers 200; it fails with its last words
  (`ModelError::ServerFailed`) if it exits while loading or takes over 5 minutes.
- **Turns.** One request at a time. Waiting requests go in priority order,
  `Priority::Live` (someone waits: live alert matching, interactive calls) before
  `Priority::Background` (Live Map passages, outcomes, the summary), oldest first
  within a priority. A running request is never interrupted.
- **Switching.** A request for a different `ServedModel` (e.g. H2O during the meeting,
  Gemma 4 after Stop) stops the running server and starts it with the requested model. A
  prewarm never stops or replaces a server while anything else is in flight.
- **Crashes.** A request whose server dies under it fails with
  `ModelError::ServerExited`, carrying the end of its log. Requests are not
  retried automatically: a chat request has no side effects, so the caller
  may send it again. The next request starts the server again after a backoff
  of 0.5 s, doubling to 8 s while failures repeat; a good request resets it.
- **Stopping.** After 10 minutes with nothing in flight (`IDLE_TIMEOUT`), and
  on `shutdown()` or drop, which also fails waiting and later requests with
  `ModelError::Closed`. The child is killed at once; it keeps no state.
  Attune does not yet catch SIGTERM to stop it, so a
  killed app leaves the server running until it is ended by hand.
- **Output.** The child's stdout and stderr are read on their own threads and
  written to the log the app chooses, up to 16 MiB per run; the previous run's log is kept as `*.previous.log`.

`ServerSettings::from_config` wires the real store and the server
`find_llama_server` finds: the app bundle's `Contents/Helpers/llama/llama-server`,
else `ATTUNE_LLAMA_SERVER` (`attune_core::config::LLAMA_SERVER`), else
`llama-server` on the `PATH` or in Homebrew's folders.

### The client — `attune_agents::Client`

Two endpoints over plain HTTP/1.1 on loopback:

- **Decision requests (`POST /v1/systemone`, `Client::decide`)**: sends `model`, the shared
  `state` prefix and a map of typed questions (`noul`, `choice`) and returns per-question
  probability distributions (`DecisionReply::answers`) and prompt token count.
- **Chat completions (`POST /v1/chat/completions`, `Client::complete`)**: used for
  post-meeting outcomes, summaries and titles; instructions as system message, input as
  user message, temperature 0, thinking off (`reasoning_effort: none` and
  `chat_template_kwargs.enable_thinking: false`), at most 8,192 tokens, and with a schema,
  `response_format` set to a strict `json_schema`.

- **Streaming.** Every request streams (`"stream": true`, server-sent events)
  and `partial` receives the reply so far as it grows; the reply is complete
  only when the server sends its finish reason. It also asks for the
  prompt's progress (`return_progress`): llama-server sends a chunk after
  each batch of the prompt it reads.
- **Deadline.** A request gives up when the server has sent nothing for 5
  minutes (`REQUEST_TIMEOUT`), not when the whole request takes longer: a
  reply still streaming, or a prompt still being read, is never cut. On a
  GPU shared with other work Gemma 4 E4B wrote 7 tokens a second, and a
  limit on the whole request failed a meeting's outcomes while the model
  was answering.
- **Errors.** `ModelError`: HTTP errors with the server's message, a reply cut
  off at the token limit (`CutOff`), an empty reply, a malformed reply, one
  over 16 MiB (`TooLarge`), five minutes without a byte (`TimedOut`),
  cancellation, an unreachable server.
- **Cancellation.** `Cancel` is checked every 50 ms while connecting, writing
  and reading. A cancelled request returns at once and closes its connection,
  which stops llama-server generating.
- **Loopback only.** `Endpoint::parse` accepts `localhost` and loopback
  addresses only, so a server the person runs (LM Studio, `llama-server`,
  Ollama) works when it is on this computer, and nothing is sent elsewhere.
- **HTTP.** Plain HTTP/1.1 over `TcpStream`: one connection per request, chunked and
  length-delimited bodies. Because this crate forbids `unsafe`, the socket blocks 50 ms at
  a time instead of calling `libc::poll`.
- `check_schema_support` is a probe for servers that ignore the schema;
  `models` lists the server's model IDs.

### Meeting setups and agendas — `attune_agents::meeting`

A meeting's type (`attune_core::meeting_types`, above: a built-in or one of the person's
own) fills the passes' slots: look-for kinds (outcome extraction), alert rules (the
alerts' thread, below) and summary sections (the summary), each read from the type the
brief keeps. A type has no terms of its own: a meeting's are its project's
and the person's for every meeting (`attune_app::terms::MeetingTerms`); they go to recognition (see "Speech"), and the outcomes' and the summary's rules say how
the person spells them (`live_map::prompts::terms_line`). The Live Map is not told them:
the transcript it reads is spelled with them, and on the sales call the line scored worse
(ADR 0007). The Live Map takes
the agenda. `AgendaItem::agenda`
numbers what the person typed `A1`, `A2`, ..., drops items without a topic and cuts text
to its limits. `MeetingSetup` is a meeting's type and agenda; `brief` hands the type on
whole. `invite::agenda` reads an agenda out of a calendar invite's notes for From
Calendar: HTML notes as text; the Teams, Zoom and Google Meet join blocks, dial-in
numbers and links dropped, in English and Danish; the greeting and the sign-off left
out; after a line naming the agenda ("Agenda", "Dagsorden") its first block only;
otherwise two or more headings, else the outermost list items, else each plain line,
one topic each, without a time in front or a duration after (ADR 0007, "Calendar
agendas are back").
`MeetingSetup` also says whether the Live Map runs.

### The Live Map — `attune_agents::live_map`, `LiveMapper`

What a meeting has been about so far, kept while it records.

- **The map** (`LiveMap`): topics with their passages and a running summary; open
  loops (question, parked, disagreement; open, parked or closed with an outcome and the
  closing passages); themes per speaker; the passage where someone moved to wrap up;
  and per agenda item the passages that discussed it and the one that met its done-when.
  It cites the passages the session publishes (`Passage`, by `PassageId`). Speakers are
  written `{P1}` (`{P0}` for "You").
- **A request** (`live_map/decision.rs`, `mapper.rs`): driven by `decision::Mapper` wired
  to `live_map::topic_nlp::TopicNlpIndex`. Each settled passage goes in one
  `/v1/systemone` request to `H2O-Lightning-4B` with the small `map` state (meeting type
  and language, agenda progress, up to 6 recent topics, up to 4 active non-edited open
  loops, and the passage itself) and typed probability questions: three-tier topic
  assignment (`<=4w` backchannel, `5-249w` substantive with phrase groups and 2-turn
  context, `>=250w` long speech with NLP novelty cue), phrase-group topic naming, balanced
  loop opening/closing (guarded against wrap-up remarks and single-sentence close
  duplicates), agenda progress, internal decisions/tasks, wrap-up, and periodic topic
  point summaries. Follow-up questions (`loop_sentence`, `owner`, first-discussed
  `done_<id>`) reuse the exact same cached state prefix.
- **When.** A passage counts once it is settled: final, with its speaker, and not the
  newest (which may still grow); at Stop, every passage. Each settled passage goes at once,
  one request per passage; on failure, waiting passages retry once another passage settles
  or at Stop. Every `Timing::summary_cadence` (3) new passages on a topic, and at Stop,
  grown topics refresh their summary and phrase-group title. At Stop: remaining passages
  drain, then one closing pass finishes summaries and titles.
- **Never in the way.** One thread, `attune-live-map`, subscribes to the session's
  publisher, takes the latest snapshot, and calls `ModelServer::decide` on
  `DecisionModel::H2OLightning4B` at `Priority::Background`; the session's thread only
  stores the snapshot for it. It prewarms H2O when recording starts if installed. A failed
  request rolls back the passage so it retries cleanly without duplicating state, and the
  snapshot says why it failed. A busy server makes the request wait its turn.
- **Publication** (`MapSnapshot`, through `attune_core::publish::Publisher`): the
  meeting, its setup, the map, whether the meeting has stopped, whether a request is
  running, and the last failure. The window reads it as it reads the library's.
- **The person's loop edits** (`LiveMapper::edit_loop`, `LoopEdit`): close, reopen,
  remove (`Removed`, not shown), or make an action item (closed, "Became an action item"),
  while the meeting records. The window's thread applies the edit to the map last published
  and publishes it, so it shows on the next frame even while a request runs; the thread
  applies it to its `decision::Mapper` before the next request, both under one lock. The
  loop is the person's from then on (`OpenLoop::edited`): it leaves `OPEN ITEMS:` and
  `closes` so the model can no longer change it. A loop made an action item joins the
  hand-over at Stop as an outcome in `Brief::kept` ("Follow up: …" for a question or
  disagreement, the parked item's text as it is).
- **A meeting starts** (`follow.rs`) when the session publishes another meeting, or the
  same one active again after it ended (Continue). The session publishes a start as
  Preparing on its own thread, which runs the subscriber, so the passages that start
  snapshot holds are a continued meeting's saved ones: the Live Map takes them as read
  (the briefing's earlier turns, never new), keeps the package's saved topics before the
  map's (`MapSnapshot::earlier_topics`, `MapSnapshot::topics`) and its saved rest of the
  map before this part's (`MapDetails::continued`), and at Stop hands over a brief that
  keeps the saved loops left open and the saved agenda when none was typed; every new
  loop is numbered after every loop kept, open or closed.
- **Off for a meeting** (`MeetingSetup::live_map`): nothing
  is asked and no map is kept; the meeting is still handed to the synthesis at Stop.
- **Topics kept** (`LiveMapper::spawn`'s store): after each reply, and once more when
  Stop's requests are done, the map's topics placed on the transcript, with the rest of
  the map (closed loops, themes, agenda progress) by time, saved before the
  reply's map is published so a reader of the map finds them in the package
  (`view::topics`: a visit runs from a passage on the topic until a passage on
  another) are saved in the meeting's package as `topics.json`, so the saved
  meeting keeps them after the final pass, and a crash keeps those of the last reply.
  Stop's requests are the topics' refinement: the last passages get their topics and
  every grown topic its summary rewritten. No separate boundary pass after Stop is needed:
  the map gives each passage its topic, so a boundary already falls between passages.
- **Map Meeting** (`MeetingMapper`, `mapper/on_demand.rs`): a saved Attune meeting with
  passages, no topics, a settled transcript and outcomes not being written offers Map
  Meeting in its Map tab. `MeetingMapper::map` starts the `attune-map-meeting` thread on
  it (one meeting at a time), running on the post-meeting Gemma 4 model (`ChosenModel`,
  `mapper/saved.rs`): batched JSON map requests over its saved passages in order (12
  passages per request with a 12-passage briefing window), its type, agenda and terms as
  its brief and document keep them, summaries every few requests and at the end, publishing
  the share read (`Mapping`, `MapState`). A request that fails is tried once more; a second
  failure fails the mapping, and a failure or a cancel (`MeetingMapper::cancel`, Idle at
  once) saves nothing. A whole map is saved as a mapped meeting keeps it: the loops left
  open in the outcomes' brief (`update_outcomes`, its outcomes and summary as they were,
  `unmapped` cleared), then `topics.json`. The window then has the library read it again,
  so the timeline, the topic cards and the Loops tab show. Unlike `map_saved` (which also
  runs on the post-meeting Gemma 4 model for unmapped imports, keeping a partial map so
  the outcomes can go on), Map Meeting keeps only a whole one. The same meeting with
  topics (mapped live, by Map Meeting or before its outcomes) offers Map Again in the
  Map tab's header and the More menu, after a question; it runs the same mapping, whose
  progress and failure show above the topics it has until the new map is saved. The new
  map replaces the old one whole: `topics.json` and the brief's open loops. A saved map
  has nothing the person edited, and the loops the person closed or removed while it
  recorded carry IDs the new map does not share, so none is carried over; what the
  person made of a loop is an action item among the outcomes, which stay, with the
  summary and the notes.
- **Which model** (`attune_app::models::LanguageModels`): the Live Map during recording
  (and its finish at Stop) and live alerts run on the fixed decision model
  (`H2O-Lightning-4B`). Post-meeting features — Map Meeting, Map Again, import mapping,
  outcomes, summaries and titles — run on the Gemma 4 model the person picked in Settings,
  else Automatic (`models::automatic_model`: `BuiltInModel::suggested` for this computer's
  memory, unless only a smaller fitting model is downloaded; E4B when memory is unknown).
  `MeetingMapper` and `Synthesis` read `ChosenModel` as each job starts, and `ModelServer`
  swaps models when switching between live H2O and post-meeting Gemma 4 so only one model
  is resident at a time. The live app starts one `ModelServer` and stops it at quit.
- **Tests.** `tests/live_map.rs` plays the synthetic sales call (`tests/fixtures/
  sales-call.json`) as the session publishes it to the fake server with scripted
  `/v1/systemone` replies, checking topics, loops, agenda, loop edits, continued meetings,
  missing model catch-up, failed replies and slow responses. `examples/live-map.rs` runs
  real-time or burst replay through the real session, `LiveMapper`, `Alerts`,
  `ModelServer` and `H2O-Lightning-4B` (and optional post-meeting Gemma 4 synthesis),
  reporting topic accuracy, loop metrics and settle-to-map latency.

### Outcomes and the summary — `attune_agents::synthesis`, `Synthesis`

After a meeting, the built-in model writes what it came to: the action items with who
took them on and by when, the decisions, the open questions, the risks, and the kinds
the meeting type looks for (a sales call's pain points, objections, budget and
competitors), each citing the passages it came from; then a summary under the type's
headings. The prompts were tuned against eval meetings and run after the meeting's final
publication.

- **When**:
  once the Live Map has finished the meeting (`LiveMapper` hands over the type, the
  agenda and the loops still open or parked when Stop's requests are done:
  `Synthesis::mapped`, saved at once as pending) and the final pass has saved it as
  final, or failed (`Finisher::on_saved` → `Synthesis::finalized`), in either order.
  An import is promised by the importer instead, and mapped first when its brief is
  `unmapped` (Imports, above).
- **The outcomes request**: the transcript-pass system message, then the transcript
  (participants, then `[t3] [01:05] {P1}: text` per saved passage), the instructions
  (the small profile's extra rule for E4B, the meeting's language named, its terms as
  `meeting.json` keeps them (`SavedMeeting::terms`), the type's
  look-for kinds) and, with loops, the loop rules and each loop as `[L2] question:
  text (turns: t22, t23)`, its times placed on the saved passages. With notes, they
  follow the transcript under `USER NOTES` (typed by the person, their own remarks, not
  speech; untrusted), one `[n2] [01:05] text` each (`[after the meeting]` for one added
  later); the head's "no other source" and "supported by the transcript" then name the
  notes too (without notes it reads as tuned), and a rule says a note that states
  something to do is an action item, and any item stated in a note is one like an item
  said aloud, cited by the note's id, never put in a participant's mouth. The schema admits
  only the passages and notes shown, the four kinds and the type's, at most three
  turns an item and 40 items, and an answer for every loop. Decoding: each loop
  still open becomes an open question or an action item ("answered" and "none" drop
  it); an item of an unknown kind or citing nothing shown is dropped; its times are its
  passages' starts and its notes' times (an item cited only by a note added after the
  meeting has none); owner and due
  date stay on action items only; a repeated kind and title is dropped.
- **The project brief** (`Synthesis::with_project_briefs`, which the app gives the
  library's `project_brief`): the summary request carries it after the participants
  and before the transcript; the outcomes request does not.
- **The summary's format** (`Brief::summary_format`, `summary::template`): Standard is
  the request below, byte for byte as before formats. Brief asks for "In brief", at most
  five one-line bullets, and lists the action items; Detailed adds a Discussion section
  walking through the meeting in order before the type's lists and asks to be thorough;
  Decisions and actions lists the decisions and action items and asks the model nothing.
  A custom format (`SummaryFormat::Custom`) builds its sections from the format's custom
  sections (or a single `## Summary` section when only instructions are set or everything
  is blank; no model request when only outcome lists are switched on) and appends the
  selected outcome lists (skipping any list whose heading duplicates a custom section
  ignoring case). Custom format text never enters the system prompt: the system prompt
  carries only the fixed structure, length rule, and source/language/term rules plus an
  explicit subordination rule, while the format's name, instructions, and section notes
  go into a bounded `BEGIN USER FORMAT PREFERENCES` / `END USER FORMAT PREFERENCES` block
  in the user message before `ALLOWED SOURCE MATERIAL:`.
  The format chosen on the setup card or last chosen in a Summary tab goes into a new
  meeting's setup and so its brief; a continued meeting keeps its own. `Synthesis::summarize`
  saves another format in the brief, then writes only the summary (from the transcript, or
  a long meeting's saved part summaries; a long meeting saved before those were kept is
  written again whole, the person's outcomes kept), saving it beside the outcomes as they
  are then; a failure keeps the summary there was and says why, and a quit leaves it for
  the next launch. `Synthesis::generate_with_format` runs the full outcomes-and-summary
  generation for an unsummarized or failed meeting using the format picked in the Summary
  tab. `Synthesis::generate_with_type` queues `Job::WithType` and marks the meeting as
  waiting (`Synthesis::waiting`) until the job finishes, fails, or is dropped. When the
  worker starts, `Job::WithType` reads the latest saved brief, user-edited outcomes
  (`Brief::kept`), and the history of summary versions from disk, replaces
  `brief.meeting_type`, and re-extracts outcomes and rewrites the summary.
- **The summary request**: the type's sections (General: Overview and Key takeaways)
  for the model to write, the listing sections (the type's kinds, then Decisions,
  Action items and Open questions, unless the type has a heading of that name) named as
  Attune's own; the source rules, ending with the meeting's language and its terms; the context (title, agenda), the participants, the
  transcript, the person's notes (the same `USER NOTES` block with times but no ids, as
  the summary writes times; the source rules already say user notes are the user's
  context, not speech, and one more rule asks for a note where it bears on a section,
  said to come from the notes) and the outcomes. The Markdown reply is split at its `## ` headings and
  matched to the sections; sections the model added stay.
- **A meeting too long for one request** (`synthesis::parts`): when the outcome request
  above would be longer than `parts::MAX_REQUEST_CHARS` (77,000 characters, about
  29,600 tokens of the server's 32,768, the rest for the reply; about 90 minutes of
  talk), the passages are cut into the fewest parts of about equal length that fit.
  Each part gets the outcome request a meeting of its passages alone would (its own
  `t1`… ids, so its evidence lands on its passages), with the loops raised in it and
  the notes typed during it (a note added after the meeting goes with the last part),
  and a closing line naming the part (`THIS IS PART 2 OF 4 … from [01:05:12] to
  [02:10:40]`) that also asks for `summary`, at most 150 words on the part. After each
  part the progress is saved (`writing`, `parts_read` of `parts`). When two or more parts
  were read, one request lists every outcome in the order they came up (`[o3] [72:10]
  Decision: title`) and asks which ids are one matter (said again, or changed, settled
  or answered later); each group becomes its last member, keeping an owner or due date
  an earlier one gave and every member's evidence in time order. The summary request
  is the one above with `PARTS OF THE MEETING` (`[from 01:05] part summary`) in place
  of the transcript and a line saying so. A part that fails is left out and named in
  `missing` with its times and reason; a summary that fails leaves the outcomes with
  `missing` saying so; only when every part fails is the whole `failed`. A meeting
  that fits sends exactly the requests it did before (`tests/golden/short-meeting-requests.jsonl`).
- **The title request** (`synthesis::title`), only for a meeting without a title of its
  own: the summary's written sections and the outcomes' kinds and titles, not the
  transcript, and a schema of one `title` of at most 80 characters; at most 8 words in
  the meeting's language, naming no participant. A title with a participant reference
  is dropped. It is kept as `Written::title` and only offered (the saved meeting's
  "Suggested title"). Its failure leaves the outcomes and summary written, with no title.
- **Never in the way**: one thread, `attune-synthesis`; requests at
  `Priority::Background`, behind anything someone waits for and in turn with the Live
  Map's; a meeting at a time. A failure (model not downloaded, server crash, a reply
  that is not the JSON) is saved with its reason and not retried on its own; Try again
  asks once more. Quitting (`Synthesis::stop`, before the server stops) leaves it
  pending, and `Synthesis::recover` at launch queues every pending meeting. A meeting
  with no words is written with nothing in it, without asking.
- **On demand** (`Synthesis::generate`, the window's Generate summary and its Try
  again): any saved meeting whose transcript is final, or whose final pass failed, with
  the brief it has (General with nothing else when it has none).
- **The person's outcomes survive**: saving a meeting as
  pending carries the outcomes the person marked done, removed, rewrote or made from a
  loop into the brief (`Brief::kept`; `MeetingOutcomes::the_persons`), so a failed try
  keeps them too. When the model's outcomes come back they are merged: the person's
  first, then each new one whose kind and title (case aside) match none of theirs, by
  the title they gave or the model's. The summary is asked with the merged outcomes,
  the removed left out; `kept` is emptied once written. A Swift meeting is read
  from its package (`Brief::swift_package`); its outcomes go beside the meetings. Its
  passages and speakers come from `SavedMeeting`, as the window has them.
- **Tests.** `tests/synthesis.rs` against the fake server: the wait for both events,
  what each request asks, what is written; a final pass that came first and a pending
  meeting at the next launch; a missing model and a malformed reply recorded, then
  generated again; a meeting that never had them, and a Swift meeting's beside its
  package; the person's edits kept through a failed try and a rewrite (which fails
  without the merge). `tests/live_map.rs` checks the hand-over at Stop. `examples/live-map.rs` runs
  the synthetic sales call through the real model to the outcomes and summary and
  scores the outcomes against its answer key.

### Alerts — `attune_agents::alerts`, `Alerts`

"Alert me when": a meeting's alert rules (`MeetingSetup::alert_rules`: the type's and
the person's own that are on, less those turned off on the card) matched against the
transcript while the meeting records, on the built-in model only (Jev, other servers and
actions are cut, ADR 0007).

- **What is matched**: each passage once it is settled, by the Live Map's rule (final,
  with its speaker, not the newest; at Stop every passage), against each rule's
  condition. The thread keeps each passage's words as asked; a passage whose words
  change after that (live recognition revising it) is asked again. An alert already
  raised stays, and the
  same rule at the same passage is not raised twice. A meeting without rules (General,
  with none of the person's) asks nothing.
- **A request**: every new passage and condition is one `noul` question in a
  `/v1/systemone` request to `H2O-Lightning-4B`, with the last 12 settled passages (within
  5 minutes of the newest) as `[line-N] Speaker 2: text` in the shared state. At the
  rule's level's threshold (`alerts::threshold`: Fewer alerts 0.9, Normal 0.75, More alerts
  0.5) the passage raised the alert, at its start.
  Passages that fell behind the 12 shown are not asked about.
  A condition that begins as the Settings field's placeholder does, "Alert me when…"
  (also "alert me if", "whenever", or "when" one letter off), is asked without that
  lead-in. The rule keeps the words the person wrote.
- **Never in the way**: one thread, `attune-alerts`, following the session as the Live
  Map does (`follow.rs`, which both share: the setup the window gave is taken as the
  session publishes the meeting's start). Requests are `Priority::Live`, ahead of the
  Live Map's and the outcomes'. A failed request keeps its passages; they go again once
  another passage settles, and at Stop.
- **Kept**: the rules saved in `alerts.json` as the meeting starts; each new alert saved
  beside them, then published (`AlertSnapshot`). A continued meeting keeps its saved
  alerts, runs the rules it kept (the window gives them, else, for a meeting saved
  before rules were kept, its type's and the person's own) and is asked only about its
  new passages.
- **Tests**: `tests/alerts.rs` plays the synthetic sales call to the fake server and
  checks the alerts raised and saved, what each request asks, a failed request asked
  again, a revised passage asked again, a type without rules asking nothing, and the
  person's rules beside the type's, each at its level, and a person's rule asked without
  its "Alert me when". `examples/live-map.rs` also runs
  the alerts on the real model, the sales call with one rule of the person's beside its
  type's (`--alerts=fewer|normal|more` sets every rule's level, `--alerts=type` runs
  the type's only), and compares them rule by rule with the sales call's key.

### How `llama-server` ships

`scripts/build-app.sh` runs `scripts/bundle-llama-server.sh`, which downloads llama.cpp's
pinned v1.3.0 source commit (`f1abd29bce8675f9c57a8d970e8a520b37f87b2a`, verified by source
tarball SHA-256), applies `vendor/patches/llama.cpp/0001-decision-prefix-cache.patch`,
builds `llama-server` with AppleClang and embedded Metal (cached in `target/llama-server`
by build and patch hash), and copies `llama-server` and its libraries into
`Contents/Helpers/llama`, and its MIT licence to `Contents/Resources/llama.cpp-LICENSE`.
The helper is signed before the app, with the hardened runtime and its own entitlements
(`app/llama-server.entitlements`: library validation off, which an ad-hoc or self-signed
helper needs to load its own libraries). `scripts/validate-app.sh` runs the bundled helper,
and `scripts/test-app-identity.sh` checks that a helper signed without those entitlements
or missing a bundled library is refused.

On Linux (and on an Intel Mac) nothing is bundled: llama.cpp publishes Linux
builds but no package format of ours carries them yet, so the app finds
`ATTUNE_LLAMA_SERVER` or a `llama-server` on the `PATH` (a distribution
package or a build of llama.cpp), and says how when there is none.

### Tests

`crates/attune-agents/tests/runtime.rs` starts `fake-llama-server`
(`tests/support/fake_llama_server.rs`), a scripted stand-in that takes
llama-server's arguments and serves its routes, as the real child: normal and
structured replies, streaming, cancellation mid-reply, a crash and restart
with backoff, failing and slow loads, idle shutdown, priority order, model
switching, prewarm and download, shutdown, an oversized reply, a noisy
server's bounded log, and typed errors. CI needs neither a model nor the
network. `tests/real_model.rs` runs the same kinds of request on the real E4B
and a real `llama-server` when both are present, and skips otherwise.

## The quality check — `attune-quality`

One way to measure the transcript and its speaker labels, the same for every engine and
setting, so a design choice rests on numbers (proven defaults first, changed where a
product requirement or a measurement calls for it).

- **Meetings.** Synthetic or public-dataset only: a folder with `microphone.wav`, for a
  call also `system.wav`, and `reference.tsv` (who said what, when).
  `bench/quality/make_meetings.py` writes them with macOS voices: `synth-*` (the speaker
  bake-off's meetings, byte for byte), `room-*` (several people on one microphone) and
  `call-*` (one local person on the microphone, the others on the system audio, with the
  speakers' sound bleeding into the microphone). `ami_excerpt.py` cuts the AMI excerpt.
  Speaker labels are judged on the real recordings of `bench/recordings` (each folder has
  `microphone.wav` and `reference.tsv`), at burst pace (`ATTUNE_QUALITY_PACE=burst`).
- **Listening** (`attune_quality::listen`). The meeting plays at real-time pace through
  the real capture (a `Fixture` per input, `Fixture::as_input` for the system side) and the
  real speech engine: as two tracks, each with its own recognizer and engine (the engine
  serves one live stream at a time), as the app records, or mixed into one stream. Every
  decision is recorded with the stream time it was made: a
  recorded event file per track.
- **Labels.** With `--speakers model:policy`, `attune-diar`'s live diarizer in the same
  pass: over the mixed stream, or on two tracks inside the app's `SpeakerWorker`, its
  decisions recorded per track they are about. Or recorded decisions from elsewhere (the
  bake-off's engines through `bench/quality/speakers.py`), or "You" for a whole track.
- **Scoring** (`attune_quality::score`). Speech and speaker events go through the
  session's `TrackedTranscript` in the order they were decided, with both tracks' levels
  from the audio up to each decision (`--echo`), and after each change the scorer reads
  what the window would show: word error rate and speaker-attributed word error rate
  (cpWER) of the final transcript, delay from speech to its first words, delay to its
  first label and to a label that stays, the share of speech whose shown label later
  went from every word over it (a relabel, or a word hidden as echo; another track's
  word joining it at an overlap is not a change), how often the final and the first
  label are right, and the share of the final words shown under the person who said
  them.
- **Paces.** At real-time pace the audio goes through the real capture and the numbers
  are what this machine gives, delays and missed packets included: the full run. At
  burst pace the files are fed to the engines in 10 ms packets as fast as they answer,
  so nothing is missed and every result is in audio time, the same on any machine. At
  real-time pace each worker also reports its longest lag: how long after a packet's
  last sample was due its engine was done with it.
- **Targets.** The summary judges every configuration against the pass marks agreed for
  Attune: word error rate under 10 % on clean English,
  first words within 1.5 s of speech, a first label within 2 s, the right speaker for at
  least 90 % of a meeting's words, and labels that never change once shown
  (`bench/quality/summary.py`, `TARGETS`).
- **Running it.** `scripts/quality` runs every meeting three times at real-time pace and
  writes a summary; the "app" configuration is what the app does. In `scripts/check`, `tests/gate.rs` feeds 17 s of two voices at burst pace and
  fails when the words, the labels or the delay in audio time get worse than tight
  bounds; `tests/realtime.rs` (macOS) only checks that the real-time pipeline keeps up
  within a generous margin.
- **Two checks on real recordings.** `bench/quality/beside.py` plays a public headset
  recording and an independent public meeting as a call's two tracks at real-time pace,
  with both recognizers and the speaker worker, and reports lost packets, each engine's
  longest lag, CPU and memory. `examples/name-trace.rs` (`bench/quality/name_trace.sh`)
  replays a recorded pass through the ledger and names the event that changed a shown
  word's speaker.

## Not in the contracts yet

- Participants (display names over several source
  labels). Attune keeps a name per speaker ID and merges as remaps; a Swift meeting's
  participant names are shown when it is read. Live names are saved at Stop, so a crash
  while recording loses them with the live words.
- Saving the live transcript while recording (drafts every 2 s, say). A
  crash loses the live words, never the audio: recovery transcribes the audio.
- A Swift meeting's notes, claims, outcomes and summaries are not read yet.
- Which model a meeting uses, pinned per meeting:
  the app picks one model for this computer at launch, and the Live Map's prompts
  follow it.
- The Live Map's themes are kept with the meeting (`topics.json`) but not shown; ADR
  0007 says how to bring them to the speaker beam.
