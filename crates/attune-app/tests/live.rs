//! The live app end to end: press Record, the synthetic meeting plays
//! through the real capture (the `ATTUNE_AUDIO_FIXTURE` path: supervisor,
//! timeline, audio writer), the real speech engine, the ledger and the
//! screen; press Stop; the meeting's audio is in its package. The engines are
//! the ones `main.rs` runs (`engines::live`); only the window is headless.
//!
//! The fixture is the first four sentences of `scripts/synthetic-meeting.py
//! --minutes 2 --seed 7`: invented text spoken by macOS voices
//! (`tests/fixtures/README.md`).
//!
//! macOS only, where the app runs and the model streams on Metal. Elsewhere
//! the model streams on the CPU, and a CI runner's CPU falls behind real
//! time: on GitHub's Linux runner only 55% of the words reached the screen,
//! the rest lost to a full speech queue. The model's own tests cover that
//! build at offline pace.
//!
//! It needs the speech model (about 700 MB). Without it the test prints why
//! and skips, unless `ATTUNE_REQUIRE_MODEL` is set: then it downloads it
//! first, as CI does.

#![cfg(target_os = "macos")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use attune_app::capture::CaptureChoice;
use attune_app::engine_choice::EngineChoices;
use attune_app::engines;
use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::screen::{SIZE, Ui, keys};
use attune_app::terms::MeetingTerms;
use attune_asr::{EngineSettings, SpeechEngine, catalog};
use attune_audio::SystemAudio;
use attune_core::clock;
use attune_core::config::{self, Config, REQUIRE_MODEL};
use attune_core::engine::{AudioPacket, EngineError, SpeechEvent, SpeechRecognizer};
use attune_core::finish::{FinalPass, Finisher};
use attune_core::language::Language;
use attune_core::session::{self, EngineFactory, Saving};
use attune_core::store::MeetingStore;
use attune_diar::{SpeakerEngines, SpeakerFinalPass};
use common::{FRAME, click, text_of, texts, with_poll};
use rune::Runtime;

/// The fixture: 17.2 s, 16 kHz mono 16-bit.
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/synthetic-meeting.wav"
);
/// What the fixture says (its manifest).
const SPOKEN: [&str; 4] = [
    "If I remember correctly, we still need a decision on the offsite agenda.",
    "My worry is that nobody owns the offsite agenda at the moment.",
    "Honestly, customers keep asking about the offsite agenda.",
    "We decided last time to keep the scope small.",
];

/// The meeting's speech recognizer, passing everything through, counting
/// the audio that never reached it: when the recognizer falls more than
/// the worker queue behind real time (`WORKER_QUEUE`, about 2.5 s), capture
/// skips packets for it, by design, and the words in them never show live
/// (the final pass has them, from the saved audio).
struct Heard {
    inner: Box<dyn SpeechRecognizer>,
    expected: Option<attune_core::time::StreamTime>,
    /// Microseconds of audio skipped between packets.
    missed: Arc<AtomicU64>,
}

impl SpeechRecognizer for Heard {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.inner.prepare()
    }

    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeechEvent>, EngineError> {
        if let Some(expected) = self.expected
            && packet.start > expected
        {
            let gap = packet.start.since(expected).as_micros() as u64;
            // Under a sample's length is rounding, not a hole.
            if gap > 100 {
                self.missed.fetch_add(gap, Ordering::Relaxed);
            }
        }
        self.expected = Some(packet.end());
        self.inner.feed(packet)
    }

    fn flush(&mut self) -> Result<Vec<SpeechEvent>, EngineError> {
        self.inner.flush()
    }
}

/// `factory`'s engines with the speech recognizer wrapped in [`Heard`].
fn hearing(mut factory: EngineFactory, missed: Arc<AtomicU64>) -> EngineFactory {
    Box::new(move |meeting, language, recording| {
        let mut engines = factory(meeting, language, recording)?;
        engines.speech = engines.speech.wrap_first(|inner| {
            Box::new(Heard {
                inner,
                expected: None,
                missed: missed.clone(),
            })
        });
        Ok(engines)
    })
}

/// What was said is on screen, in order. Words are lost live only where
/// the recognizer fell behind real time and audio never reached it
/// ([`Heard`]): on a starved machine, such as a CI runner's virtual GPU,
/// which once lost a phrase that way and showed 74% of the words. With
/// every packet heard, all of it shows (100% on an M-series Mac; 90% leaves
/// room for a misheard word on another GPU). With audio missed, the words
/// say how fast the machine is, not whether the pipeline works, so they need
/// only show it ran: a broken pipeline shows next to nothing.
fn assert_heard(expected: &[String], heard: &[String], missed: &AtomicU64) {
    let recall = recall(expected, heard);
    let missed = Duration::from_micros(missed.load(Ordering::Relaxed));
    let floor = if missed.is_zero() { 0.9 } else { 0.25 };
    if !missed.is_zero() {
        eprintln!(
            "the recognizer fell behind real time and missed {missed:?} of audio; \
             {:.0}% of the words showed",
            recall * 100.0
        );
    }
    assert!(
        recall >= floor,
        "{:.0}% of the spoken words on screen, {missed:?} of audio missed: {heard:?}",
        recall * 100.0
    );
}

/// The speech engine on the installed model, or `None` (with a message)
/// when the model is not there and not required.
fn speech_engine() -> Option<SpeechEngine> {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    let required = config::flag(REQUIRE_MODEL);
    if !required && catalog::installed(&catalog::PARAKEET_UNIFIED_EN, &directory).is_none() {
        eprintln!(
            "skipped: {} is not in {}; set {REQUIRE_MODEL}=1 to download it",
            catalog::PARAKEET_UNIFIED_EN.name,
            directory.display()
        );
        return None;
    }
    let mut settings = EngineSettings::new(directory);
    settings.download = required;
    Some(SpeechEngine::spawn(settings, clock::system()).unwrap())
}

/// Ends the session and waits until the speech and speaker engines have
/// freed their models: ggml's Metal device aborts at `exit` while a model
/// is still loaded, and `attune-session` runs detached so returning first
/// can race static destruction.
fn shut_down(
    rt: Runtime<Ui>,
    handle: Option<attune_core::session::SessionHandle>,
    speech: SpeechEngine,
    speaker: SpeakerEngines,
) {
    drop(rt);
    drop(handle);
    speech.shut_down();
    speaker.shut_down();
}

/// Runs frames until `done`, sleeping between them so the session's threads
/// work, and returns every phase the header showed on the way; fails after
/// `limit`.
fn frames_until(
    rt: &mut Runtime<Ui>,
    limit: Duration,
    done: impl Fn(&Runtime<Ui>) -> bool,
) -> Vec<String> {
    let mut phases: Vec<String> = Vec::new();
    let step = Duration::from_millis(10);
    for _ in 0..(limit.as_millis() / step.as_millis()) {
        rt.frame(FRAME);
        if let Some(phase) = text_of(rt, keys::PHASE)
            && phases.last() != Some(&phase)
        {
            phases.push(phase);
        }
        if done(rt) {
            return phases;
        }
        std::thread::sleep(step);
    }
    panic!(
        "timed out; phases {phases:?}, clock {}",
        rt.state.meters.clock_text()
    );
}

/// The recording clock's seconds.
fn clock_seconds(rt: &Runtime<Ui>) -> u64 {
    rt.state
        .meters
        .clock_text()
        .split(':')
        .fold(0, |total, part| total * 60 + part.parse::<u64>().unwrap())
}

/// Lower case words without punctuation: "Off-site," is "offsite".
fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// The transcript's text on screen: every row's words, top to bottom.
fn transcript_on_screen(rt: &Runtime<Ui>) -> String {
    let mut rows: Vec<(f32, String)> = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let text = e.text?;
            e.key?.starts_with("text-").then_some((e.rect[1], text))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join(" ")
}

/// How many of `expected`'s words `heard` holds, in order (the longest
/// common subsequence), over how many `expected` has.
fn recall(expected: &[String], heard: &[String]) -> f64 {
    let mut row = vec![0usize; heard.len() + 1];
    for word in expected {
        let mut diagonal = 0;
        for (index, said) in heard.iter().enumerate() {
            let above = row[index + 1];
            row[index + 1] = if word == said {
                diagonal + 1
            } else {
                above.max(row[index])
            };
            diagonal = above;
        }
    }
    row[heard.len()] as f64 / expected.len() as f64
}

fn read_fixture(path: &Path) -> Vec<f32> {
    let mut reader = hound::WavReader::open(path).unwrap();
    assert_eq!(
        (reader.spec().sample_rate, reader.spec().channels),
        (16_000, 1)
    );
    reader
        .samples::<i16>()
        .map(|sample| f32::from(sample.unwrap()) / 32_768.0)
        .collect()
}

#[test]
fn live_meeting_shows_the_spoken_words_and_saves_the_audio_it_heard() {
    let Some(speech) = speech_engine() else {
        return;
    };
    let meetings: PathBuf =
        std::env::temp_dir().join(format!("attune-live-{}", uuid::Uuid::new_v4()));
    let config = Config {
        audio_fixture: Some(FIXTURE.into()),
        ..Config::default()
    };
    let meters = Meters::new();
    let store = MeetingStore::new(&meetings);
    // Saved as the app saves, without the final pass: the live words stay.
    let saving = Saving {
        store: store.clone(),
        finisher: None,
        clock: clock::system(),
    };
    let speaker = SpeakerEngines::new(attune_diar::app_model, attune_diar::UNLOAD_AFTER);
    let missed = Arc::new(AtomicU64::new(0));
    let session = session::spawn(
        hearing(
            engines::live(
                config,
                clock::system(),
                // One track: the system audio's engine is never asked for.
                speech.clone(),
                speech.clone(),
                speaker.clone(),
                EngineChoices::default(),
                meters.clone(),
                Some(store.clone()),
                CaptureChoice::default(),
                MeetingTerms::default(),
                attune_app::next::NextMeeting::default(),
            ),
            missed.clone(),
        ),
        Some(saving),
    )
    .unwrap();
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, meters), SIZE));
    attune_app::screen::setup(&mut rt.state, Arc::new(|| {}));

    // Record: the window says Preparing while the model loads and warms,
    // and starts recording only once it is ready.
    click(&mut rt, keys::SETUP_RECORD);
    let phases = frames_until(&mut rt, Duration::from_secs(120), |rt| {
        text_of(rt, keys::PHASE).as_deref() == Some("Listening")
    });
    let phases: Vec<&str> = phases
        .iter()
        .map(String::as_str)
        .skip_while(|phase| *phase == "Ready")
        .collect();
    assert_eq!(phases, ["Preparing…", "Listening"]);

    // Play the whole fixture once, then Stop.
    let fixture = read_fixture(Path::new(FIXTURE));
    let length = fixture.len() as f64 / 16_000.0;
    frames_until(&mut rt, Duration::from_secs(60), |rt| {
        clock_seconds(rt) as f64 > length
    });
    click(&mut rt, keys::STOP);
    frames_until(&mut rt, Duration::from_secs(60), |rt| {
        text_of(rt, keys::PHASE).as_deref() == Some("Saved")
    });

    // What was said is on screen, in order, as one speaker.
    let screen = transcript_on_screen(&rt);
    let expected = words(&SPOKEN.join(" "));
    assert_heard(&expected, &words(&screen), &missed);
    assert!(
        texts(&rt).iter().any(|text| text == "Speaker 1"),
        "one speaker labels the rows"
    );

    // The meeting's package holds the audio the workers heard: the fixture,
    // looping, until Stop, on the stream's timeline. That timeline starts
    // when capture's does, a few milliseconds from the fixture's first
    // sample, so the fixture sits at one fixed offset, found from where the
    // speech starts. Where capture fell behind (a starved machine) the
    // writer keeps the timeline with silence; nothing else may differ.
    let meeting = rt.state.snapshot.meeting.unwrap();
    let audio = store.audio_path(meeting);
    let mut reader = hound::WavReader::open(&audio).unwrap();
    let spec = reader.spec();
    assert_eq!(
        (spec.sample_rate, spec.channels, spec.sample_format),
        (16_000, 1, hound::SampleFormat::Float)
    );
    let saved: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
    std::fs::remove_dir_all(&meetings).unwrap();
    assert!(
        saved.len() >= fixture.len(),
        "{} samples saved of the {} played",
        saved.len(),
        fixture.len()
    );
    let onset = |samples: &[f32]| samples.iter().position(|s| *s != 0.0).unwrap() as i64;
    let offset = onset(&saved) - onset(&fixture);
    // Capture holds audio back 250 ms; its timeline can't be further off.
    assert!(
        offset.abs() < 4_000,
        "the fixture starts {offset} samples off"
    );
    let mut silenced = 0;
    for (index, sample) in saved.iter().enumerate() {
        let played = fixture[(index as i64 - offset).rem_euclid(fixture.len() as i64) as usize];
        if (sample - played).abs() <= 1e-6 {
            continue;
        }
        assert_eq!(
            *sample,
            0.0,
            "sample {index} of {} (fixture offset {offset}) is neither the fixture's {played} nor silence",
            saved.len()
        );
        silenced += 1;
    }
    assert!(
        silenced * 20 <= saved.len(),
        "{silenced} of {} samples silenced",
        saved.len()
    );
    shut_down(rt, None, speech, speaker);
}

/// The Danish clip: FLEURS, public (`attune-asr`'s `tests/fixtures/README.md`).
const FIXTURE_DA: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../attune-asr/tests/fixtures/fleurs-da.wav"
);
const SPOKEN_DA: &str = "Som i alle sydafrikanske nationalparker er der daglige bevarelses- og adgangsgebyrer til parken.";

/// Records one meeting from Record to Saved, for `seconds` of audio, and
/// returns the words on screen.
fn record(rt: &mut Runtime<Ui>, seconds: f64) -> Vec<String> {
    click(rt, keys::SETUP_RECORD);
    frames_until(rt, Duration::from_secs(120), |rt| {
        text_of(rt, keys::PHASE).as_deref() == Some("Listening")
    });
    frames_until(rt, Duration::from_secs(60), |rt| {
        clock_seconds(rt) as f64 > seconds
    });
    click(rt, keys::STOP);
    frames_until(rt, Duration::from_secs(60), |rt| {
        text_of(rt, keys::PHASE).as_deref() == Some("Saved")
    });
    words(&transcript_on_screen(rt))
}

#[test]
fn live_meetings_switch_language_in_the_window_without_a_restart() {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    if !config::flag(REQUIRE_MODEL)
        && catalog::installed(&catalog::NEMOTRON_3_5, &directory).is_none()
    {
        eprintln!(
            "skipped: {} is not in {}",
            catalog::NEMOTRON_3_5.name,
            directory.display()
        );
        return;
    }
    let Some(speech) = speech_engine() else {
        return;
    };
    let meetings: PathBuf =
        std::env::temp_dir().join(format!("attune-live-{}", uuid::Uuid::new_v4()));
    let store = MeetingStore::new(&meetings);
    let meters = Meters::new();
    // The app's engines, each language playing its own fixture: what the
    // session asks for decides which runs, and which model hears it.
    let fixture = |path: &str| Config {
        audio_fixture: Some(path.into()),
        ..Config::default()
    };
    let speaker = SpeakerEngines::new(attune_diar::app_model, attune_diar::UNLOAD_AFTER);
    let missed = Arc::new(AtomicU64::new(0));
    let mut english = hearing(
        engines::live(
            fixture(FIXTURE),
            clock::system(),
            speech.clone(),
            speech.clone(),
            speaker.clone(),
            EngineChoices::default(),
            meters.clone(),
            Some(store.clone()),
            CaptureChoice::default(),
            MeetingTerms::default(),
            attune_app::next::NextMeeting::default(),
        ),
        missed.clone(),
    );
    let mut danish = engines::live(
        fixture(FIXTURE_DA),
        clock::system(),
        speech.clone(),
        speech.clone(),
        speaker.clone(),
        EngineChoices::default(),
        meters.clone(),
        Some(store.clone()),
        CaptureChoice::default(),
        MeetingTerms::default(),
        attune_app::next::NextMeeting::default(),
    );
    let factory: attune_core::session::EngineFactory =
        Box::new(move |meeting, language, recording| match language {
            Language::English => english(meeting, language, recording),
            Language::Danish => danish(meeting, language, recording),
        });
    let saving = Saving {
        store: store.clone(),
        finisher: None,
        clock: clock::system(),
    };
    let session = session::spawn(factory, Some(saving)).unwrap();
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, meters), SIZE));
    attune_app::screen::setup(&mut rt.state, Arc::new(|| {}));

    // DA from the new-meeting card, then a meeting: the Danish model hears
    // the Danish clip.
    click(&mut rt, &format!("{}/segment1", keys::SETUP_LANGUAGE));
    frames_until(&mut rt, Duration::from_secs(5), |rt| {
        rt.state.snapshot.language == Language::Danish
    });
    let danish_words = record(&mut rt, 7.5);
    let danish_meeting = rt.state.snapshot.meeting.unwrap();
    // Nemotron gets 7 of this clip's 13 words right ("Som jød alle
    // sydafrikanske nationalparker er der daglig besvarelses og
    // adgangsgebyelseparken."), as the benchmark harness does; the English
    // model, or no speech, gets about none.
    let expected = words(SPOKEN_DA);
    assert!(
        recall(&expected, &danish_words) >= 0.5,
        "Danish on screen: {danish_words:?}"
    );

    // EN, then another meeting in the same app: English again.
    click(&mut rt, keys::NEW_MEETING);
    click(&mut rt, &format!("{}/segment0", keys::SETUP_LANGUAGE));
    frames_until(&mut rt, Duration::from_secs(5), |rt| {
        rt.state.snapshot.language == Language::English
    });
    let english_words = record(&mut rt, 17.2);
    let english_meeting = rt.state.snapshot.meeting.unwrap();
    let expected = words(&SPOKEN.join(" "));
    assert_heard(&expected, &english_words, &missed);

    // Each meeting's package says what it was recorded in, for its final pass.
    let saved = |id| store.read(id).unwrap().unwrap().language;
    assert_eq!(
        (saved(danish_meeting), saved(english_meeting)),
        (Language::Danish, Language::English)
    );
    std::fs::remove_dir_all(&meetings).unwrap();
    shut_down(rt, None, speech, speaker);
}

#[test]
fn live_meeting_continued_appends_its_audio_words_and_speakers_on_one_timeline() {
    let Some(speech) = speech_engine() else {
        return;
    };
    let meetings: PathBuf =
        std::env::temp_dir().join(format!("attune-live-continued-{}", uuid::Uuid::new_v4()));
    let config = Config {
        audio_fixture: Some(FIXTURE.into()),
        ..Config::default()
    };
    let meters = Meters::new();
    let store = MeetingStore::new(&meetings);
    let speaker = SpeakerEngines::new(attune_diar::app_model, attune_diar::UNLOAD_AFTER);
    let missed = Arc::new(AtomicU64::new(0));
    let session = session::spawn(
        hearing(
            engines::live(
                config,
                clock::system(),
                speech.clone(),
                speech.clone(),
                speaker.clone(),
                EngineChoices::default(),
                meters.clone(),
                Some(store.clone()),
                CaptureChoice::default(),
                MeetingTerms::default(),
                attune_app::next::NextMeeting::default(),
            ),
            missed.clone(),
        ),
        Some(Saving {
            store: store.clone(),
            finisher: None,
            clock: clock::system(),
        }),
    )
    .unwrap();
    let handle = session.clone();
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, meters), SIZE));
    attune_app::screen::setup(&mut rt.state, Arc::new(|| {}));
    let fixture = read_fixture(Path::new(FIXTURE));
    let length = fixture.len() as f64 / 16_000.0;
    record(&mut rt, length);
    let meeting = rt.state.snapshot.meeting.unwrap();
    let first = store.read(meeting).unwrap().unwrap();
    let first_samples = hound::WavReader::open(store.audio_path(meeting))
        .unwrap()
        .duration() as usize;
    // As its final pass leaves it, so it can be continued.
    let claim = store.claim(meeting).unwrap();
    let mut document = first.clone();
    document.stage = attune_core::store::Stage::Final;
    claim
        .save(
            &mut document,
            attune_core::date::Timestamp::from_unix(1_762_610_592),
        )
        .unwrap();
    drop(claim);

    handle
        .send(attune_core::session::Command::Continue(meeting))
        .unwrap();
    frames_until(&mut rt, Duration::from_secs(120), |rt| {
        text_of(rt, keys::PHASE).as_deref() == Some("Listening")
    });
    // The clock goes on from where the recording ended: the fixture once
    // more, and a second for capture's holdback.
    frames_until(&mut rt, Duration::from_secs(60), |rt| {
        clock_seconds(rt) as f64 > first_samples as f64 / 16_000.0 + length + 1.0
    });
    click(&mut rt, keys::STOP);
    frames_until(&mut rt, Duration::from_secs(60), |rt| {
        text_of(rt, keys::PHASE).as_deref() == Some("Saved")
    });
    assert_eq!(rt.state.snapshot.meeting, Some(meeting), "the same meeting");

    let saved = store.read(meeting).unwrap().unwrap();
    let ended =
        attune_core::time::StreamTime::from_micros(first_samples as u64 * 1_000_000 / 16_000);
    let (before, after): (Vec<_>, Vec<_>) = saved
        .turns
        .iter()
        .partition(|turn| turn.words[0].start < ended);
    let text = |turns: &[&attune_core::store::SavedTurn]| {
        turns
            .iter()
            .flat_map(|t| t.words.iter().map(|w| w.text.clone()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let expected = words(&SPOKEN.join(" "));
    assert_eq!(
        before.len(),
        first.turns.len(),
        "the first part's turns stay as saved"
    );
    assert_heard(&expected, &words(&text(&after)), &missed);
    let last_before = before.iter().filter_map(|t| t.speaker).map(|s| s.0).max();
    let after_voices: Vec<u32> = after
        .iter()
        .filter_map(|t| t.speaker)
        .map(|s| s.0)
        .collect();
    assert!(
        !after_voices.is_empty()
            && after_voices
                .iter()
                .all(|v| last_before.is_none_or(|last| *v > last)),
        "the continued part's voices ({after_voices:?}) are numbered after the first part's (up to {last_before:?})"
    );
    // One recording: the first part, then the fixture played again.
    let mut reader = hound::WavReader::open(store.audio_path(meeting)).unwrap();
    assert_eq!(reader.spec().channels, 1);
    let all: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
    std::fs::remove_dir_all(&meetings).unwrap();
    assert!(
        all.len() >= first_samples + fixture.len(),
        "{} samples after {first_samples} and the {} played again",
        all.len(),
        fixture.len()
    );
    let onset = |samples: &[f32]| samples.iter().position(|s| *s != 0.0).unwrap();
    let again = first_samples + onset(&all[first_samples..]);
    let played = onset(&fixture);
    assert!(
        (again as i64 - first_samples as i64 - played as i64).abs() < 4_000,
        "the second part starts where the first ended"
    );
    assert_eq!(
        &all[again..again + 1_600],
        &fixture[played..played + 1_600],
        "the fixture's samples, as played"
    );
    shut_down(rt, Some(handle), speech, speaker);
}

/// A second voice for the call: one synthetic sentence by another macOS
/// voice (`attune-asr`'s `tests/fixtures/README.md`).
const OTHER_VOICE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../attune-asr/tests/fixtures/terms-en.wav"
);

/// Rows as a person sees them: each one's speaker as shown and its words.
type Rows = Vec<(String, String)>;

/// The rows on screen, top to bottom.
fn speakers_on_screen(rt: &Runtime<Ui>) -> Rows {
    let elements = rt.elements();
    let named = |prefix: &str, id: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&format!("{prefix}-{id}")))
            .and_then(|e| e.text.clone())
            .unwrap_or_default()
    };
    let mut rows: Vec<(f32, String, String)> = elements
        .iter()
        .filter_map(|e| {
            let id = e.key.as_deref()?.strip_prefix("text-")?;
            Some((e.rect[1], named("speaker", id), named("text", id)))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, s, t)| (s, t)).collect()
}

/// Records one meeting through the app's engines, as `main.rs` runs them,
/// with the source chosen on the new-meeting card (`segment`, in
/// `SystemAudio::ALL` order), the microphone playing `microphone` and the
/// other apps `system`, for `seconds`; then Stop and the final pass. Returns
/// the rows on screen as the meeting was saved and once the final pass
/// replaced them, and the recording's channels.
fn record_with_source(
    segment: usize,
    microphone: &str,
    system: &str,
    seconds: f64,
) -> Option<(Rows, Rows, u16)> {
    let speech = speech_engine()?;
    let config = Config::from_env();
    let models = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    if !config::flag(REQUIRE_MODEL) && catalog::installed(&catalog::PARAKEET_V3, &models).is_none()
    {
        eprintln!(
            "skipped: the final pass's model is not in {}",
            models.display()
        );
        return None;
    }
    let meetings: PathBuf =
        std::env::temp_dir().join(format!("attune-live-source-{}", uuid::Uuid::new_v4()));
    let config = Config {
        audio_fixture: Some(microphone.into()),
        system_audio_fixture: Some(system.into()),
        ..Config::default()
    };
    let meters = Meters::new();
    let store = MeetingStore::new(&meetings);
    let speaker = SpeakerEngines::new(attune_diar::app_model, attune_diar::UNLOAD_AFTER);
    let pass = FinalPass {
        words: Box::new(attune_asr::FinalPass::new(
            models,
            config::flag(REQUIRE_MODEL),
        )),
        speakers: Some(Box::new(SpeakerFinalPass::new(speaker.clone()))),
    };
    let finisher = Finisher::spawn(store.clone(), pass, clock::system()).unwrap();
    let (finished, finishes) = std::sync::mpsc::channel();
    finisher.on_saved(move |id| {
        finished.send(id).ok();
    });
    // The app's choice before the person changes it: every app.
    let capture = CaptureChoice::new(SystemAudio::AllApps);
    let session = session::spawn(
        engines::live(
            config,
            clock::system(),
            speech.clone(),
            speech.clone(),
            speaker.clone(),
            EngineChoices::default(),
            meters.clone(),
            Some(store.clone()),
            capture.clone(),
            MeetingTerms::default(),
            attune_app::next::NextMeeting::default(),
        ),
        Some(Saving {
            store: store.clone(),
            finisher: Some(finisher.clone()),
            clock: clock::system(),
        }),
    )
    .unwrap();
    let mut rt = with_poll(offscreen::runtime(
        Ui::new(session, meters).offering(capture),
        SIZE,
    ));
    attune_app::screen::setup(&mut rt.state, Arc::new(|| {}));
    click(&mut rt, &format!("{}/segment{segment}", keys::SETUP_SOURCE));
    record(&mut rt, seconds);
    let live = speakers_on_screen(&rt);

    // The final pass replaces the rows of the meeting still on screen.
    let meeting = rt.state.snapshot.meeting.unwrap();
    let saved = rt.state.snapshot.transcript_revision;
    assert_eq!(finishes.recv_timeout(Duration::from_secs(300)), Ok(meeting));
    frames_until(&mut rt, Duration::from_secs(30), |rt| {
        rt.state.snapshot.transcript_revision != saved
    });
    let after = speakers_on_screen(&rt);
    let document = store.read(meeting).unwrap().unwrap();
    assert_eq!(document.stage, attune_core::store::Stage::Final);
    let channels = hound::WavReader::open(store.audio_path(meeting))
        .unwrap()
        .spec()
        .channels;
    finisher.stop();
    shut_down(rt, None, speech, speaker);
    std::fs::remove_dir_all(&meetings).unwrap();
    Some((live, after, channels))
}

/// The speakers the rows show, each once, in order of first appearance.
fn voices(rows: &[(String, String)]) -> Vec<String> {
    let mut voices: Vec<String> = Vec::new();
    for (speaker, _) in rows {
        if !speaker.is_empty() && !voices.contains(speaker) {
            voices.push(speaker.clone());
        }
    }
    voices
}

#[test]
fn live_meeting_on_the_microphone_only_tells_its_voices_apart() {
    // Two people on the microphone, and sound playing in other apps that
    // "In room" leaves out.
    let length = read_fixture(Path::new(FIXTURE)).len() as f64 / 16_000.0;
    let Some((live, after, _)) = record_with_source(1, FIXTURE, OTHER_VOICE, length) else {
        return;
    };
    for (when, rows) in [("live", &live), ("after the final pass", &after)] {
        let voices = voices(rows);
        assert!(
            voices.len() >= 2 && !voices.contains(&"You".to_string()),
            "a room's two voices {when}, nobody \"You\": {rows:?}"
        );
        let heard = words(
            &rows
                .iter()
                .map(|(_, t)| t.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        );
        assert!(
            !heard.contains(&"ledgerline".to_string()) && !heard.contains(&"tallybook".to_string()),
            "the other apps' sound is not recorded {when}: {rows:?}"
        );
    }
}

#[test]
fn live_call_keeps_you_on_the_microphone() {
    // One person on the microphone, two on the call.
    let length = read_fixture(Path::new(FIXTURE)).len() as f64 / 16_000.0;
    let Some((live, after, _)) = record_with_source(0, OTHER_VOICE, FIXTURE, length) else {
        return;
    };
    for (when, rows) in [("live", &live), ("after the final pass", &after)] {
        let voices = voices(rows);
        assert!(
            voices.contains(&"You".to_string()),
            "the microphone is \"You\" {when}: {rows:?}"
        );
        assert!(
            voices.iter().any(|v| v.starts_with("Speaker")),
            "the call's other side are speakers {when}: {rows:?}"
        );
        let mine = rows
            .iter()
            .filter(|(speaker, _)| speaker == "You")
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            words(&mine).contains(&"ledgerline".to_string())
                || words(&mine).contains(&"invoices".to_string()),
            "the microphone's words are \"You\" {when}: {rows:?}"
        );
    }
}

#[test]
fn live_meeting_of_other_apps_only_tells_their_voices_apart_without_the_microphone() {
    // Two people in other apps, and a third voice on a microphone that
    // "Listen only" never opens.
    let length = read_fixture(Path::new(FIXTURE)).len() as f64 / 16_000.0;
    let Some((live, after, channels)) = record_with_source(2, OTHER_VOICE, FIXTURE, length) else {
        return;
    };
    assert_eq!(channels, 1, "the recording is the system audio alone");
    for (when, rows) in [("live", &live), ("after the final pass", &after)] {
        let voices = voices(rows);
        assert!(
            voices.len() >= 2 && !voices.contains(&"You".to_string()),
            "the other apps' two voices {when}, nobody \"You\": {rows:?}"
        );
        let heard = words(
            &rows
                .iter()
                .map(|(_, t)| t.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        );
        assert!(
            heard.contains(&"offsite".to_string()),
            "the other apps' words {when}: {rows:?}"
        );
        assert!(
            !heard.contains(&"ledgerline".to_string()) && !heard.contains(&"tallybook".to_string()),
            "the microphone is not recorded {when}: {rows:?}"
        );
    }
}
