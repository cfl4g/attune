//! The quality check's regression gate, short enough for every `scripts/check`: the first
//! 17 s of the synthetic meeting (two invented voices, the live test's
//! fixture) goes through the real speech engine and the app's own speaker
//! worker at burst pace: fed in 10 ms packets as fast as the engines answer,
//! so nothing is missed and every result is in audio time. The words go
//! through the ledger with the speaker labels transcribe.cpp's Sortformer
//! gave the same audio (`tests/fixtures/two-voices/sortformer.jsonl`, made
//! with `bench/quality/speakers.py`). The bounds sit just past what it
//! measures on an Apple M5, so a change that costs words, labels or delay
//! fails it; how the pipeline keeps up in real time is the full run's
//! (`scripts/quality`) and the smoke test's (`tests/realtime.rs`).
//!
//! It needs the speech model (about 700 MB). Without it the test says why
//! and skips, unless `ATTUNE_REQUIRE_MODEL` is set.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::Path;

use attune_core::clock;
use attune_core::engine::{TimedEvent, parse_events};
use attune_quality::listen::{Capture, Pace, Speakers, listen};
use attune_quality::reference::Reference;
use attune_quality::score::{Score, Track, score};

fn scored(reference: &Reference, events: Vec<TimedEvent>) -> Score {
    let scored = score(
        reference,
        &[Track {
            name: "mixed".into(),
            events,
        }],
        None,
    );
    eprintln!("{}", serde_json::to_string(&scored).unwrap());
    scored
}

#[test]
fn quality_gate_two_voices_at_burst_pace() {
    let Some(settings) = common::settings() else {
        return;
    };
    let folder = common::meeting();
    let speakers = Speakers::parse("one-voice:stable").unwrap();
    let heard = listen(
        folder.path(),
        Capture::Mixed,
        Pace::Burst,
        settings,
        Some(&speakers),
        clock::system(),
    )
    .unwrap();
    assert_eq!(heard.len(), 1, "one mixed stream");
    let mixed = &heard[0];
    let reference = Reference::read(&Path::new(common::MEETING).join("reference.tsv")).unwrap();

    // With Sortformer's labels.
    let mut events = mixed.events.clone();
    let sortformer =
        std::fs::read_to_string(Path::new(common::MEETING).join("sortformer.jsonl")).unwrap();
    events.extend(parse_events(&sortformer).unwrap());
    let with_sortformer = scored(&reference, events);
    assert!(
        with_sortformer.wer <= 0.03,
        "word error rate {:.3}",
        with_sortformer.wer
    );
    assert!(
        with_sortformer.cpwer <= 0.03,
        "speaker-attributed word error rate {:.3}",
        with_sortformer.cpwer
    );
    assert_eq!(with_sortformer.utterances_missed, 0);
    let first_words = with_sortformer.first_words.median.unwrap();
    assert!(
        first_words <= FIRST_WORDS,
        "first words {first_words:.2} s after speech"
    );
    assert!(
        with_sortformer.relabelled <= 0.01,
        "{:.3} of speech relabelled",
        with_sortformer.relabelled
    );
    assert!(
        with_sortformer.label_accuracy >= 0.98,
        "label accuracy {:.3}",
        with_sortformer.label_accuracy
    );
    assert!(
        with_sortformer.words_right_speaker >= 0.98,
        "{:.3} of words under the right person",
        with_sortformer.words_right_speaker
    );
    assert_eq!(with_sortformer.labels, 2, "two voices");

    // With the live diarizer in the same pass, on the one-voice backend so
    // the gate needs no speaker model.
    let mut events = mixed.events.clone();
    events.extend(mixed.speakers.clone().unwrap());
    let with_app = scored(&reference, events);
    assert_eq!(with_app.wer, with_sortformer.wer, "the same words");
    assert_eq!(with_app.labels, 1, "one voice for everyone");
    assert!(
        with_app.labelled >= 0.95,
        "{:.3} of speech labelled",
        with_app.labelled
    );
}

/// The median delay from speech to its first words, in audio time: the
/// recognizer's windows and look-ahead: 1.34 s on an Apple M5.
const FIRST_WORDS: f64 = 1.5;
