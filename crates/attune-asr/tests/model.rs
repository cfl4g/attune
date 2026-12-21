//! The real model: Parakeet Unified English on transcribe.cpp (Metal on
//! macOS, the CPU elsewhere), driven through `SpeechRecognizer` with a public
//! FLEURS clip (`tests/fixtures/README.md`).
//!
//! The model is about 700 MB. Without it these tests print why and skip,
//! unless `ATTUNE_REQUIRE_MODEL` is set: then they download it first (CI
//! does, into a cached `ATTUNE_MODELS_DIR`). Download it for local runs with
//! `ATTUNE_REQUIRE_MODEL=1 cargo test --locked -p attune-asr --test model`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use attune_asr::{
    EngineSettings, FinalPass, LiveModel, SAMPLE_RATE, SpeechEngine, SpeechModel, catalog,
};
use attune_core::clock;
use attune_core::config::{self, Config, REQUIRE_MODEL};
use attune_core::date::Timestamp;
use attune_core::engine::{
    AudioKind, AudioPacket, EngineEvent, SpeakerEvent, SpeechEvent, SpeechRecognizer,
};
use attune_core::finish::Finisher;
use attune_core::language::Language;
use attune_core::ledger::TranscriptLedger;
use attune_core::store::{MeetingStore, Stage};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, SpeakerId, SpeakerSegment, Word};

/// What the FLEURS clip says (test split, `en_us`, id 1904).
const SPOKEN: &str = "However, due to the slow communication channels, styles in the West could lag behind by 25 to 30 years.";
/// Where its speech starts and the clip ends, in seconds: the first sample
/// louder than -40 dBFS, and its length.
const ONSET: f64 = 1.08;
const LENGTH: f64 = 10.56;

/// The engine settings for the installed model, or `None` (with a message)
/// when it is not there and not required.
fn settings() -> Option<EngineSettings> {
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
    Some(settings)
}

fn clip() -> Vec<f32> {
    fixture("fleurs-en.wav")
}

fn fixture(name: &str) -> Vec<f32> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let mut reader = hound::WavReader::open(path).unwrap();
    assert_eq!(reader.spec().sample_rate, SAMPLE_RATE);
    reader
        .samples::<i16>()
        .map(|sample| f32::from(sample.unwrap()) / 32_768.0)
        .collect()
}

/// Feeds the clip in 10 ms packets from stream time `start`, as capture
/// delivers it, then flushes; returns every event in order.
fn recognize(recognizer: &mut dyn SpeechRecognizer, start: StreamTime) -> Vec<SpeechEvent> {
    stream(recognizer, &clip(), start)
}

fn stream(
    recognizer: &mut dyn SpeechRecognizer,
    audio: &[f32],
    start: StreamTime,
) -> Vec<SpeechEvent> {
    let mut events = Vec::new();
    let mut at = start;
    for chunk in audio.chunks(160) {
        let packet = AudioPacket {
            kind: AudioKind::Microphone,
            start: at,
            sample_rate: SAMPLE_RATE,
            samples: Arc::from(chunk),
        };
        at = packet.end();
        events.extend(recognizer.feed(&packet).unwrap());
    }
    events.extend(recognizer.flush().unwrap());
    events
}

/// The transcript the ledger builds from `events`, as the session would.
fn transcript(events: &[SpeechEvent]) -> TranscriptLedger {
    let mut ledger = TranscriptLedger::new();
    ledger.apply_all(
        &events
            .iter()
            .cloned()
            .map(EngineEvent::Speech)
            .collect::<Vec<_>>(),
    );
    ledger
}

/// Lowercase words without punctuation, hyphens as spaces: the
/// normalization the benchmark's word error rate uses.
fn normalized(text: &str) -> Vec<String> {
    text.replace('-', " ")
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| c.is_ascii_punctuation())
                .to_lowercase()
        })
        .collect()
}

#[test]
fn model_streams_the_clip_as_timed_words_partial_first_then_final() {
    let Some(settings) = settings() else { return };
    let engine = SpeechEngine::spawn(settings, clock::system()).unwrap();
    let mut recognizer = engine.recognizer(
        LiveModel::for_language(Language::English),
        Default::default(),
    );
    recognizer.prepare().unwrap();
    assert!(engine.is_loaded());

    // Thirty seconds into a meeting, so the words must land there.
    let start = StreamTime::from_millis(30_000);
    let events = recognize(&mut recognizer, start);
    let ledger = transcript(&events);
    let turns = ledger.turns();
    let text: Vec<String> = turns.iter().map(|turn| turn.final_text()).collect();
    assert_eq!(normalized(&text.join(" ")), normalized(SPOKEN), "{text:?}");
    assert!(
        turns.iter().all(|turn| turn.draft_text().is_empty()),
        "flush leaves no draft: {turns:?}"
    );

    // Every word lies inside the clip's speech, in order.
    let words: Vec<_> = turns.iter().flat_map(|turn| &turn.words).collect();
    let seconds = |time: StreamTime| time.since(start).as_secs_f64();
    for pair in words.windows(2) {
        assert!(pair[0].word.start <= pair[1].word.start, "{pair:?}");
    }
    for word in &words {
        let (from, to) = (seconds(word.word.start), seconds(word.word.end));
        assert!(
            from >= ONSET - 0.1 && from <= to && to <= LENGTH,
            "{} at {from:.2}-{to:.2} s",
            word.word.text
        );
        assert!(word.word.confidence > 0.0 && word.word.confidence <= 1.0);
    }

    // Words appear as a draft before they are final: the first word is a
    // partial before any final.
    let first_partial = events
        .iter()
        .position(|event| matches!(event, SpeechEvent::Partial(words) if !words.is_empty()));
    let first_final = events
        .iter()
        .position(|event| matches!(event, SpeechEvent::Final(_)));
    assert!(
        first_partial.is_some() && first_partial < first_final,
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, SpeechEvent::Replace { .. })),
        "English live words are never refined"
    );
}

#[test]
fn model_unloads_when_idle_and_reloads_for_the_next_meeting() {
    let Some(mut settings) = settings() else {
        return;
    };
    settings.unload_after = Duration::from_millis(300);
    let engine = SpeechEngine::spawn(settings, clock::system()).unwrap();
    engine
        .prepare(LiveModel::for_language(Language::English))
        .unwrap();
    assert!(engine.is_loaded());
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(!engine.is_loaded(), "unloaded after 300 ms with no work");

    // The next meeting loads it again and still hears the clip.
    let mut recognizer = engine.recognizer(
        LiveModel::for_language(Language::English),
        Default::default(),
    );
    recognizer.prepare().unwrap();
    assert!(engine.is_loaded());
    let ledger = transcript(&recognize(&mut recognizer, StreamTime::ZERO));
    let text: Vec<String> = ledger
        .turns()
        .iter()
        .map(|turn| turn.final_text())
        .collect();
    assert_eq!(normalized(&text.join(" ")), normalized(SPOKEN));
}

/// Parakeet v3 for the final pass, or `None` (with a message) when it is not
/// installed and not required. CI fetches it with the live model.
fn final_pass() -> Option<FinalPass> {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    let required = config::flag(REQUIRE_MODEL);
    if !required && catalog::installed(&catalog::PARAKEET_V3, &directory).is_none() {
        eprintln!(
            "skipped: {} is not in {}; set {REQUIRE_MODEL}=1 to download it",
            catalog::PARAKEET_V3.name,
            directory.display()
        );
        return None;
    }
    Some(FinalPass::new(directory, required))
}

#[test]
fn final_pass_transcribes_the_clip_with_word_times() {
    let Some(mut pass) = final_pass() else { return };
    let words = pass
        .transcribe_samples(
            &clip(),
            Language::English,
            SpeechModel::automatic_final(Language::English),
            &Default::default(),
        )
        .unwrap();
    let text: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    // v3 writes numbers its own way ("25 to 30" as "25-30"), so the text
    // may differ from the reference by a word or two, not more.
    let edits = edit_distance(&normalized(&text.join(" ")), &normalized(SPOKEN));
    assert!(edits <= 2, "{edits} word edits: {text:?}");
    for pair in words.windows(2) {
        assert!(pair[0].start <= pair[1].start, "{pair:?}");
    }
    // v3's TDT timings lead the audio: it starts "However," at 0.64 s,
    // 0.4 s before the speech, where Unified starts it 0.6 s after.
    for word in &words {
        let (from, to) = (word.start.as_secs_f64(), word.end.as_secs_f64());
        assert!(
            from >= ONSET - 0.5 && from <= to && to <= LENGTH,
            "{} at {from:.2}-{to:.2} s",
            word.text
        );
    }
}

#[test]
fn final_pass_transcribes_the_clip_imported_from_ogg_opus() {
    let Some(mut pass) = final_pass() else { return };
    // The clip as Ogg Opus (`tests/fixtures/README.md`), through Import
    // Recordings…'s decoder: as long as the WAV it was made from, and the
    // same words come out.
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("imported.wav");
    let opus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fleurs-en.opus");
    let length = attune_audio::import::decode(&[opus], &out, &mut |_| {}, &|| false).unwrap();
    assert!(
        (length.as_secs_f64() - LENGTH).abs() < 1e-3,
        "{} s",
        length.as_secs_f64()
    );
    let samples: Vec<f32> = hound::WavReader::open(&out)
        .unwrap()
        .samples::<f32>()
        .map(Result::unwrap)
        .collect();
    assert_eq!(samples.len(), clip().len());
    let words = pass
        .transcribe_samples(
            &samples,
            Language::English,
            SpeechModel::automatic_final(Language::English),
            &Default::default(),
        )
        .unwrap();
    let text: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    // As from the WAV: v3 may write "25 to 30" its own way.
    let edits = edit_distance(&normalized(&text.join(" ")), &normalized(SPOKEN));
    assert!(edits <= 2, "{edits} word edits: {text:?}");
}

/// Word-level Levenshtein distance.
fn edit_distance(a: &[String], b: &[String]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut previous = row.clone();
        std::mem::swap(&mut row, &mut previous);
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            row[j + 1] = (previous[j + 1] + 1)
                .min(row[j] + 1)
                .min(previous[j] + usize::from(x != y));
        }
    }
    row[b.len()]
}

#[test]
fn final_pass_promotes_a_saved_meeting_over_its_live_transcript() {
    let Some(pass) = final_pass() else { return };
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    let claim = store
        .create(id, Timestamp::from_unix(0), Language::English)
        .unwrap();

    // The clip, recorded as the audio writer records it: 16 kHz float WAV.
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut wav = hound::WavWriter::create(store.audio_path(id), spec).unwrap();
    for sample in clip() {
        wav.write_sample(sample).unwrap();
    }
    wav.finalize().unwrap();

    // A live transcript that misheard everything, by one speaker.
    let mut live = TranscriptLedger::new();
    live.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
        closed: vec![SpeakerSegment {
            speaker: SpeakerId(0),
            start: StreamTime::ZERO,
            end: StreamTime::from_millis(10_560),
        }],
        open: vec![],
    }));
    live.apply(&EngineEvent::Speech(SpeechEvent::Final(vec![Word::new(
        "mumble",
        StreamTime::from_millis(1_200),
        StreamTime::from_millis(9_000),
    )])));
    let live_turn = live.turns()[0].id;
    let mut document = claim.read().unwrap().unwrap();
    document.set_transcript(&live.state());
    document.stage = Stage::Live;
    claim.save(&mut document, Timestamp::from_unix(1)).unwrap();
    drop(claim);

    let pass = attune_core::finish::FinalPass {
        words: Box::new(pass),
        speakers: None,
    };
    let finisher = Finisher::spawn(store.clone(), pass, clock::system()).unwrap();
    let (done, outcome) = std::sync::mpsc::channel();
    finisher.finish(id, move |result| {
        done.send(result).ok();
    });
    let promoted = outcome
        .recv_timeout(Duration::from_secs(300))
        .unwrap()
        .unwrap();

    let saved = store.read(id).unwrap().unwrap();
    assert_eq!(saved.stage, Stage::Final);
    assert_eq!(saved.transcript(), promoted);
    let text: Vec<String> = promoted.turns.iter().map(|t| t.final_text()).collect();
    let edits = edit_distance(&normalized(&text.join(" ")), &normalized(SPOKEN));
    assert!(edits <= 2, "{edits} word edits: {text:?}");
    assert_eq!(promoted.turns[0].id, live_turn, "the turn keeps its ID");
    assert!(
        promoted
            .turns
            .iter()
            .all(|t| t.speaker == Some(SpeakerId(0))),
        "the live speakers label the final words"
    );
}

/// A synthetic clip with invented names (macOS `say`, Samantha):
/// "We moved our invoices to Ledgerline last month, and it syncs with
/// Tallybook every night. Hollowmere signed off on it."
const NAMES: [&str; 3] = ["Ledgerline", "Tallybook", "Hollowmere"];

fn says(words: &[String], term: &str) -> bool {
    words
        .iter()
        .any(|word| word.trim_matches(|c: char| !c.is_alphanumeric()) == term)
}

#[test]
fn model_hears_the_meetings_terms_where_it_heard_other_words_without_them() {
    let Some(settings) = settings() else { return };
    let audio = fixture("terms-en.wav");
    let terms = Terms::new(NAMES);
    let engine = SpeechEngine::spawn(settings, clock::system()).unwrap();
    let live = |terms: &Terms| -> Vec<String> {
        let mut recognizer =
            engine.recognizer(LiveModel::for_language(Language::English), terms.clone());
        recognizer.prepare().unwrap();
        let ledger = transcript(&stream(&mut recognizer, &audio, StreamTime::ZERO));
        assert!(ledger.turns().iter().all(|t| t.draft_text().is_empty()));
        ledger
            .turns()
            .iter()
            .flat_map(|t| t.words.iter().map(|w| w.word.text.clone()))
            .collect()
    };
    let (plain, biased) = (live(&Terms::default()), live(&terms));
    eprintln!("live without terms: {}", plain.join(" "));
    eprintln!("live with terms:    {}", biased.join(" "));
    // Parakeet Unified hears "Holomir" alone; the stream's rescoring at the
    // pause makes it the term.
    assert!(!says(&plain, "Hollowmere") && says(&biased, "Hollowmere"));

    let Some(mut pass) = final_pass() else { return };
    let mut final_words = |terms: &Terms| -> Vec<String> {
        let words = pass
            .transcribe_samples(
                &audio,
                Language::English,
                SpeechModel::automatic_final(Language::English),
                terms,
            )
            .unwrap();
        words.into_iter().map(|w| w.text).collect()
    };
    let (plain, biased) = (final_words(&Terms::default()), final_words(&terms));
    eprintln!("final without terms: {}", plain.join(" "));
    eprintln!("final with terms:    {}", biased.join(" "));
    for term in ["Tallybook", "Hollowmere"] {
        assert!(!says(&plain, term) && says(&biased, term), "{term}");
    }
    assert_eq!(plain.len(), biased.len(), "only the names changed");
}
