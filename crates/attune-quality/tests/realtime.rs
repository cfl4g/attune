//! A smoke test of the real-time pipeline: the gate's 17 s of two voices
//! played at real-time pace through the real capture (the fixture in place
//! of the microphone) and the real speech engine. It asserts only that the
//! pipeline keeps up within a generous margin and words come out; quality
//! is the gate's (`tests/gate.rs`), and real-time delays are the full run's
//! (`scripts/quality`), on a quiet machine.
//!
//! macOS only, as the live end-to-end test: on a CI runner's CPU the model
//! falls behind real time.

#![cfg(target_os = "macos")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::Path;

use attune_core::clock;
use attune_core::config::{self, SKIP_METAL_TESTS};
use attune_quality::listen::{Capture, Pace, listen};
use attune_quality::reference::Reference;
use attune_quality::score::{Track, score};

#[test]
fn realtime_smoke_the_pipeline_keeps_up_with_two_voices() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!(
            "skipping realtime_smoke_the_pipeline_keeps_up_with_two_voices: {SKIP_METAL_TESTS} is set"
        );
        return;
    }
    let Some(settings) = common::settings() else {
        return;
    };
    let folder = common::meeting();
    let heard = listen(
        folder.path(),
        Capture::Mixed,
        Pace::RealTime,
        settings,
        None,
        clock::system(),
    )
    .unwrap();
    let mixed = &heard[0];
    // 17.2 s is 1,720 packets; a slow runner may lose some, a stalled
    // pipeline loses most.
    let missed = mixed.stats.missed_packets;
    assert!(missed <= 344, "{missed} of 1,720 packets missed");
    // The recognizer answers each packet after it is due, and a pipeline
    // that keeps up is never seconds behind (a stall is the whole meeting).
    let lag = mixed.stats.max_lag_ms.unwrap();
    assert!(lag > 0.0 && lag < 5_000.0, "longest lag {lag:.1} ms");
    assert_eq!(
        mixed.stats.speaker_max_lag_ms, None,
        "no speaker engine ran"
    );
    let reference = Reference::read(&Path::new(common::MEETING).join("reference.tsv")).unwrap();
    let scored = score(
        &reference,
        &[Track {
            name: "mixed".into(),
            events: mixed.events.clone(),
        }],
        None,
    );
    eprintln!(
        "missed {missed}: {}",
        serde_json::to_string(&scored).unwrap()
    );
    assert!(scored.wer <= 0.5, "word error rate {:.3}", scored.wer);
    let first_words = scored.first_words.median.unwrap();
    assert!(
        first_words <= 6.0,
        "first words {first_words:.2} s after speech"
    );
}
