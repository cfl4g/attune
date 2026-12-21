//! The Danish models on transcribe.cpp (Metal on macOS, the CPU elsewhere):
//! Nemotron 3.5 streaming live, and Whisper large-v3 turbo for the final
//! pass and for refining the live words, each driven through the interface
//! the app uses with a public FLEURS clip (`tests/fixtures/README.md`). And
//! one speech engine moving between English and Danish meetings without a
//! restart.
//!
//! The models are about 750 MB (Nemotron) and 890 MB (Whisper). Without
//! them these tests print why and skip, unless `ATTUNE_REQUIRE_MODEL` is
//! set: then they download them first, as CI does.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use attune_asr::catalog::{self, Artifact};
use attune_asr::{EngineSettings, FinalPass, LiveModel, SAMPLE_RATE, SpeechEngine, SpeechModel};
use attune_core::clock;
use attune_core::config::{self, Config, REQUIRE_MODEL, SKIP_METAL_TESTS};
use attune_core::engine::{AudioKind, AudioPacket, EngineEvent, SpeechEvent, SpeechRecognizer};
use attune_core::language::Language;
use attune_core::ledger::TranscriptLedger;
use attune_core::terms::Terms;
use attune_core::time::StreamTime;

/// What the Danish clip says (FLEURS test, `da_dk`, utterance 1676).
const SPOKEN_DA: &str = "Som i alle sydafrikanske nationalparker er der daglige bevarelses- og adgangsgebyrer til parken.";
/// What the English clip says (FLEURS test, `en_us`, utterance 1904).
const SPOKEN_EN: &str = "However, due to the slow communication channels, styles in the West could lag behind by 25 to 30 years.";
/// Where the Danish clip's speech starts (its first sample louder than
/// -40 dBFS) and where it ends, in seconds.
const ONSET_DA: f64 = 0.73;
const LENGTH_DA: f64 = 7.5;

/// The models folder, if every one of `artifacts` is installed or the
/// models are required (then they download); `None`, with a message, when
/// a test should skip.
fn models(artifacts: &[Artifact]) -> Option<(PathBuf, bool)> {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    let required = config::flag(REQUIRE_MODEL);
    if !required
        && let Some(missing) = artifacts
            .iter()
            .find(|artifact| catalog::installed(artifact, &directory).is_none())
    {
        eprintln!(
            "skipped: {} is not in {}; set {REQUIRE_MODEL}=1 to download it",
            missing.name,
            directory.display()
        );
        return None;
    }
    Some((directory, required))
}

fn engine(directory: PathBuf, download: bool) -> SpeechEngine {
    let mut settings = EngineSettings::new(directory);
    settings.download = download;
    SpeechEngine::spawn(settings, clock::system()).unwrap()
}

fn clip(name: &str) -> Vec<f32> {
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

/// Feeds `audio` in 10 ms packets from stream time zero, as capture
/// delivers it, then flushes; returns every event in order.
fn recognize(recognizer: &mut dyn SpeechRecognizer, audio: &[f32]) -> Vec<SpeechEvent> {
    let mut events = Vec::new();
    let mut at = StreamTime::ZERO;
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

/// The text the ledger builds from `events`, as the session would.
fn heard(events: &[SpeechEvent]) -> String {
    let mut ledger = TranscriptLedger::new();
    ledger.apply_all(
        &events
            .iter()
            .cloned()
            .map(EngineEvent::Speech)
            .collect::<Vec<_>>(),
    );
    ledger
        .turns()
        .iter()
        .map(|turn| turn.final_text())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Lowercase words without punctuation, hyphens as spaces: the
/// normalization the benchmark's word error rate uses.
fn normalized(text: &str) -> Vec<String> {
    text.replace('-', " ")
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// Word-level Levenshtein distance between two texts.
fn edits(a: &str, b: &str) -> usize {
    let (a, b) = (normalized(a), normalized(b));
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

/// Letters no Danish word has, and words only Swedish, Norwegian or German
/// has: the drift the forced language prefix holds off (the benchmark's
/// `drift.py`).
fn drifted(text: &str) -> bool {
    const FOREIGN: [&str; 13] = [
        "och", "inte", "är", "ikkje", "kva", "eg", "hvorleis", "und", "ist", "nicht", "die", "das",
        "wird",
    ];
    text.chars().any(|c| "äöüßÄÖÜ".contains(c))
        || normalized(text)
            .iter()
            .any(|word| FOREIGN.contains(&word.as_str()))
}

#[test]
fn danish_live_model_streams_the_clip_as_timed_danish_words() {
    let Some((directory, download)) = models(&[catalog::NEMOTRON_3_5]) else {
        return;
    };
    let engine = engine(directory, download);
    let mut recognizer = engine.recognizer(
        LiveModel::for_language(Language::Danish),
        Default::default(),
    );
    recognizer.prepare().unwrap();
    let events = recognize(&mut recognizer, &clip("fleurs-da.wav"));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, SpeechEvent::Partial(words) if !words.is_empty())),
        "the last word shows as a draft while it may still grow: {events:?}"
    );
    // The draft alone: with Whisper installed, the clip's one utterance may
    // be refined at the flush (the clip ends before its pause would end it),
    // after the draft's last words.
    let draft: Vec<SpeechEvent> = events
        .iter()
        .filter(|event| !matches!(event, SpeechEvent::Replace { .. }))
        .cloned()
        .collect();
    let text = heard(&draft);
    // Nemotron streams Danish at about 30 % word errors on FLEURS. This clip
    // comes out with 6 of 13 words wrong ("Som jød alle sydafrikanske
    // nationalparker er der daglig besvarelses og adgangsgebyelseparken."),
    // the benchmark harness's text word for word; English, or no speech,
    // would miss nearly all of them.
    assert!(edits(&text, SPOKEN_DA) <= 6, "{text:?}");
    assert!(!drifted(&text), "no Swedish, Norwegian or German: {text:?}");
    let words: Vec<_> = draft
        .iter()
        .flat_map(|event| match event {
            SpeechEvent::Final(words) => words.clone(),
            SpeechEvent::Partial(_) | SpeechEvent::Replace { .. } => Vec::new(),
        })
        .collect();
    let first = words.first().unwrap().start.as_secs_f64();
    assert!(
        (first - ONSET_DA).abs() < 0.3,
        "the first word starts where the speech does ({ONSET_DA} s), not at {first:.2} s"
    );
    for word in &words {
        assert!(word.end.as_secs_f64() <= LENGTH_DA, "{word:?}");
    }
}

#[test]
fn danish_final_pass_transcribes_the_clip_with_aligned_word_times() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!(
            "skipping danish_final_pass_transcribes_the_clip_with_aligned_word_times: {SKIP_METAL_TESTS} is set"
        );
        return;
    }
    let Some((directory, download)) = models(&[catalog::WHISPER_TURBO, catalog::SILERO_VAD]) else {
        return;
    };
    let mut pass = FinalPass::new(directory, download);
    let words = pass
        .transcribe_samples(
            &clip("fleurs-da.wav"),
            Language::Danish,
            SpeechModel::automatic_final(Language::Danish),
            &Default::default(),
        )
        .unwrap();
    let text: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    // Stock Whisper turbo makes about 14 % word errors on FLEURS Danish. This
    // clip comes out with 4 of 13 words wrong ("Som i alle sydafrikanske
    // nationalparker er der daglige besvarelser og adgangskabyr også i
    // parken."); English, or no speech, would miss nearly all of them.
    assert!(edits(&text.join(" "), SPOKEN_DA) <= 4, "{text:?}");
    // Each word has its own span, in order, inside the speech: the
    // alignment times words, where the segment timestamps Whisper decodes
    // with would give one span for the whole sentence.
    for pair in words.windows(2) {
        assert!(pair[0].end <= pair[1].start, "in order: {pair:?}");
    }
    let first = words.first().unwrap().start.as_secs_f64();
    let last = words.last().unwrap().end.as_secs_f64();
    assert!(
        (first - ONSET_DA).abs() < 0.3 && last <= LENGTH_DA && last > LENGTH_DA - 1.5,
        "the words span the speech, {ONSET_DA} s to about {LENGTH_DA} s: {first:.2} to {last:.2} s"
    );
    let spans = words.iter().filter(|word| word.end > word.start).count();
    assert!(spans >= words.len() - 1, "words have length: {words:?}");
    assert!(
        words
            .iter()
            .all(|word| word.confidence > 0.0 && word.confidence <= 1.0),
        "{words:?}"
    );
}

#[test]
fn danish_live_words_are_refined_by_whisper_once_the_utterance_ends() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!(
            "skipping danish_live_words_are_refined_by_whisper_once_the_utterance_ends: {SKIP_METAL_TESTS} is set"
        );
        return;
    }
    let Some((directory, download)) = models(&[
        catalog::NEMOTRON_3_5,
        catalog::WHISPER_TURBO,
        catalog::SILERO_VAD,
    ]) else {
        return;
    };
    let engine = engine(directory, download);
    let mut recognizer = engine.recognizer(
        LiveModel::for_language(Language::Danish),
        Default::default(),
    );
    recognizer.prepare().unwrap();
    let audio = clip("fleurs-da.wav");
    let mut events = Vec::new();
    let mut at = StreamTime::ZERO;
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
    // Then quiet at real-time pace, as a meeting goes on: the utterance ends
    // 1.65 s into it and its refined words come back in a later packet. Stop
    // would wait only seconds for them, too few on a GPU shared with other
    // work.
    let refined = |events: &[SpeechEvent]| {
        events
            .iter()
            .any(|event| matches!(event, SpeechEvent::Replace { .. }))
    };
    for _ in 0..3_000 {
        if refined(&events) {
            break;
        }
        let packet = AudioPacket {
            kind: AudioKind::Microphone,
            start: at,
            sample_rate: SAMPLE_RATE,
            samples: Arc::from(vec![0.0; 160]),
        };
        at = packet.end();
        events.extend(recognizer.feed(&packet).unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
    events.extend(recognizer.flush().unwrap());
    let replaced: Vec<(f64, f64)> = events
        .iter()
        .filter_map(|event| match event {
            SpeechEvent::Replace { from, to, .. } => Some((from.as_secs_f64(), to.as_secs_f64())),
            _ => None,
        })
        .collect();
    // One utterance, from just before its speech to 1.65 s of quiet after
    // it, which runs past the clip's end.
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert!(
        replaced[0].0 < ONSET_DA && (LENGTH_DA..LENGTH_DA + 1.65).contains(&replaced[0].1),
        "{replaced:?}"
    );
    // Whisper over the utterance's audio, which starts 450 ms before its
    // speech, so Silero cuts its window a little differently from the final
    // pass over the whole clip: "… daglige besvarelser og adgangskapyrer
    // til parken.", where the final pass hears "adgangskabyr også i parken"
    // and the draft has 6 of 13 words wrong.
    let draft: Vec<SpeechEvent> = events
        .iter()
        .filter(|event| !matches!(event, SpeechEvent::Replace { .. }))
        .cloned()
        .collect();
    let (refined, draft) = (heard(&events), heard(&draft));
    assert!(edits(&refined, SPOKEN_DA) <= 4, "{refined:?}");
    assert!(
        edits(&refined, SPOKEN_DA) < edits(&draft, SPOKEN_DA),
        "better than the draft {draft:?}: {refined:?}"
    );
}

#[test]
fn engine_moves_between_english_and_danish_meetings_without_a_restart() {
    let Some((directory, download)) =
        models(&[catalog::PARAKEET_UNIFIED_EN, catalog::NEMOTRON_3_5])
    else {
        return;
    };
    let engine = engine(directory, download);
    let mut texts = Vec::new();
    for (language, file) in [
        (Language::English, "fleurs-en.wav"),
        (Language::Danish, "fleurs-da.wav"),
        (Language::English, "fleurs-en.wav"),
    ] {
        // A new meeting's recognizer, as the session's engine factory makes it.
        let mut recognizer =
            engine.recognizer(LiveModel::for_language(language), Default::default());
        recognizer.prepare().unwrap();
        texts.push(heard(&recognize(&mut recognizer, &clip(file))));
    }
    assert!(edits(&texts[0], SPOKEN_EN) <= 2, "{texts:?}");
    assert!(edits(&texts[1], SPOKEN_DA) <= 6, "{texts:?}");
    assert_eq!(texts[2], texts[0], "English again, as the first time");
}

/// A synthetic Danish clip with invented names (macOS `say`, Sara): "Vi
/// flyttede fakturaerne til Ledgerline i sidste måned, og det
/// synkroniserer med Tallybook hver nat."
#[test]
fn danish_final_pass_hears_the_meetings_terms_through_whispers_prompt() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!(
            "skipping danish_final_pass_hears_the_meetings_terms_through_whispers_prompt: {SKIP_METAL_TESTS} is set"
        );
        return;
    }
    let Some((directory, download)) = models(&[catalog::WHISPER_TURBO, catalog::SILERO_VAD]) else {
        return;
    };
    let audio = clip("terms-da.wav");
    let mut pass = FinalPass::new(directory, download);
    let mut heard = |terms: &Terms| -> Vec<String> {
        let words = pass
            .transcribe_samples(
                &audio,
                Language::Danish,
                SpeechModel::automatic_final(Language::Danish),
                terms,
            )
            .unwrap();
        words.into_iter().map(|w| w.text).collect()
    };
    let says = |words: &[String], term: &str| {
        words
            .iter()
            .any(|w| w.trim_matches(|c: char| !c.is_alphanumeric()) == term)
    };
    let plain = heard(&Terms::default());
    let prompted = heard(&Terms::new(["Ledgerline", "Tallybook"]));
    eprintln!("without terms: {}", plain.join(" "));
    eprintln!("with terms:    {}", prompted.join(" "));
    // Whisper writes "talibåb" alone and the term with it. "Ledgerline"
    // it hears as another word either way.
    assert!(!says(&plain, "Tallybook") && says(&prompted, "Tallybook"));
}

/// 12 s of two Alvenir clips with a pause between (`alvenir-da.wav`), as
/// live refinement cut it: Whisper hears only the second's first words
/// ("I 1721 blev det Godopske dele"). Before the alignment read only the
/// real audio, it timed four of them 25 to 27 s in, in the padding of
/// Whisper's 30 s window, and refinement put them over the next
/// utterance's words.
#[test]
fn danish_final_pass_keeps_every_word_inside_audio_shorter_than_its_window() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!(
            "skipping danish_final_pass_keeps_every_word_inside_audio_shorter_than_its_window: {SKIP_METAL_TESTS} is set"
        );
        return;
    }
    let Some((directory, download)) = models(&[catalog::WHISPER_TURBO, catalog::SILERO_VAD]) else {
        return;
    };
    let audio = clip("alvenir-da.wav");
    let words = FinalPass::new(directory, download)
        .transcribe_samples(
            &audio,
            Language::Danish,
            SpeechModel::automatic_final(Language::Danish),
            &Default::default(),
        )
        .unwrap();
    let length = audio.len() as f64 / f64::from(SAMPLE_RATE);
    assert!(words.len() >= 4, "{words:?}");
    for word in &words {
        assert!(
            word.end.as_secs_f64() <= length,
            "{word:?} ends after {length:.2} s"
        );
    }
}

// The choices beyond Automatic (`SpeechModel`): each model in each role it
// can play for each language, once, on the same FLEURS clips.

#[test]
fn nemotron_streams_english_when_chosen_live_for_it() {
    let Some((directory, download)) = models(&[catalog::NEMOTRON_3_5]) else {
        return;
    };
    let engine = engine(directory, download);
    let live = LiveModel::of(SpeechModel::Nemotron, Language::English).unwrap();
    let mut recognizer = engine.recognizer(live, Default::default());
    recognizer.prepare().unwrap();
    let events = recognize(&mut recognizer, &clip("fleurs-en.wav"));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, SpeechEvent::Replace { .. })),
        "English is never refined"
    );
    let text = heard(&events);
    // It writes the numbers out ("by twenty five to thirty years"), three
    // edits from the reference, and hears every other word (2026-11-12).
    assert!(edits(&text, SPOKEN_EN) <= 4, "{text:?}");
}

#[test]
fn whisper_makes_an_english_final_transcript_when_chosen_for_it() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!(
            "skipping whisper_makes_an_english_final_transcript_when_chosen_for_it: {SKIP_METAL_TESTS} is set"
        );
        return;
    }
    let Some((directory, download)) = models(&[catalog::WHISPER_TURBO, catalog::SILERO_VAD]) else {
        return;
    };
    let words = FinalPass::new(directory, download)
        .transcribe_samples(
            &clip("fleurs-en.wav"),
            Language::English,
            SpeechModel::Whisper,
            &Default::default(),
        )
        .unwrap();
    let text: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    // Word for word the reference (2026-11-12).
    assert!(edits(&text.join(" "), SPOKEN_EN) <= 3, "{text:?}");
    for pair in words.windows(2) {
        assert!(pair[0].end <= pair[1].start, "timed in order: {pair:?}");
    }
}

#[test]
fn parakeet_v3_makes_a_danish_final_transcript_when_chosen_for_it() {
    let Some((directory, download)) = models(&[catalog::PARAKEET_V3]) else {
        return;
    };
    let words = FinalPass::new(directory, download)
        .transcribe_samples(
            &clip("fleurs-da.wav"),
            Language::Danish,
            SpeechModel::ParakeetV3,
            &Default::default(),
        )
        .unwrap();
    let text: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    // "Somet alle sydafrikanske nationalparker er der daglige besvarelses og
    // adgangsgebyr til parken.": 4 of 13 words wrong, as stock Whisper's
    // (2026-11-12); English, or no speech, would miss nearly all of them.
    assert!(edits(&text.join(" "), SPOKEN_DA) <= 6, "{text:?}");
    assert!(!drifted(&text.join(" ")), "Danish: {text:?}");
}

#[test]
fn a_model_that_cannot_play_a_role_is_refused_not_run() {
    // No model is loaded for this: it is refused before.
    let mut pass = FinalPass::new(std::env::temp_dir(), false);
    let error = pass
        .transcribe_samples(
            &clip("fleurs-en.wav"),
            Language::English,
            SpeechModel::Nemotron,
            &Default::default(),
        )
        .unwrap_err();
    assert!(
        error.0.contains("cannot make a final transcript"),
        "{error}"
    );
    assert_eq!(
        LiveModel::of(SpeechModel::ParakeetUnified, Language::Danish),
        None
    );
    assert_eq!(LiveModel::of(SpeechModel::Whisper, Language::English), None);
}
