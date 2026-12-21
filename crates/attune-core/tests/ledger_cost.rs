//! The ledger's cost per engine event must not grow with the meeting: an
//! event two hours in costs about what one does in the first minutes.
//!
//! A timing test, so it compares within one run: it applies an event from
//! the first 10 minutes and one from the last 10 minutes of a synthetic
//! 2-hour meeting in turn, so a busy machine slows both alike, and compares
//! the medians. A ledger that rebuilt every turn on each change measured 28
//! times slower late than early; this one measures about 1.15 times in a
//! release build (`cargo bench -p attune-core --bench ledger` reports both
//! layers in detail). The bound leaves room for a noisy CI runner.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::time::Duration;

use attune_core::clock::{Clock, SystemClock};
use attune_core::engine::EngineEvent;
use attune_core::fake::live_meeting;
use attune_core::ledger::TranscriptLedger;
use attune_core::time::StreamTime;

const MEETING: Duration = Duration::from_secs(2 * 3_600);
const WINDOW: Duration = Duration::from_secs(10 * 60);

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

#[test]
fn ledger_cost_per_event_does_not_grow_over_a_two_hour_meeting() {
    let events = live_meeting(MEETING);
    let late_from = StreamTime::ZERO + (MEETING - WINDOW);
    let in_window = |from: StreamTime, to: StreamTime| -> Vec<&EngineEvent> {
        events
            .iter()
            .filter(|e| e.at >= from && e.at < to)
            .map(|e| &e.event)
            .collect()
    };
    let early = in_window(StreamTime::ZERO, StreamTime::ZERO + WINDOW);
    let late = in_window(late_from, StreamTime::ZERO + MEETING + WINDOW);
    assert!(
        early.len() > 1_000 && late.len() > 1_000,
        "enough events to time"
    );

    let mut ledgers = [TranscriptLedger::new(), TranscriptLedger::new()];
    ledgers[1].apply_all(in_window(StreamTime::ZERO, late_from));
    let words_before = ledgers[1]
        .turns()
        .iter()
        .map(|t| t.words.len())
        .sum::<usize>();

    let clock = SystemClock;
    let mut times = [Vec::new(), Vec::new()];
    for index in 0..early.len().max(late.len()) {
        for (which, events) in [&early, &late].into_iter().enumerate() {
            if let Some(event) = events.get(index) {
                let began = clock.now();
                ledgers[which].apply(event);
                times[which].push(clock.now().duration_since(began));
            }
        }
    }
    let [early_times, late_times] = times;
    let (early_median, late_median) = (median(early_times), median(late_times));

    assert!(
        late_median < early_median * 3,
        "an event 2 hours in took {late_median:?} (median), one in the first 10 minutes {early_median:?}"
    );

    // The late ledger held a long meeting and did real work on it.
    assert!(
        words_before > 10_000,
        "{words_before} words before the late window"
    );
    let mut whole = TranscriptLedger::new();
    whole.apply_all(events.iter().map(|e| &e.event));
    assert_eq!(ledgers[1].passages(), whole.passages());
}
