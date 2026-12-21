//! The live transcript's cost per engine event, early and late in a long
//! meeting.
//!
//!   cargo bench --locked -p attune-core --bench ledger
//!
//! Replays `fake::live_meeting` (2 hours of partials, open and closed speaker
//! segments, finals, corrections and remaps, as live engines report them)
//! and times each event in the first 10 minutes and in the last 10 minutes.
//! The two are timed alternately, one event from each in turn, so a busy
//! machine slows both alike. The late ledger is loaded with everything
//! before its window first.
//!
//! Two layers are timed: the ledger alone (`TranscriptLedger::apply`), and
//! what the session owner thread does per event (`Session::handle`, then
//! `Session::snapshot`, which publication needs).
//!
//! Hex has no in-process benchmark to copy: it benchmarks the whole app with
//! strobe (Hex `docs/perf.md`, anomalyco/hex@e8cbeb9). This is a plain
//! `harness = false` binary so it needs no benchmark crate.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a benchmark binary; a failure should stop it loudly"
)]

use std::time::Duration;

use attune_core::clock::{Clock, SystemClock};
use attune_core::engine::{AudioKind, EngineEvent, TimedEvent};
use attune_core::fake::live_meeting;
use attune_core::ledger::TranscriptLedger;
use attune_core::session::{Input, Session};
use attune_core::time::StreamTime;

const MEETING: Duration = Duration::from_secs(2 * 3_600);
const WINDOW: Duration = Duration::from_secs(10 * 60);
const ROUNDS: usize = 5;

fn main() {
    let events = live_meeting(MEETING);
    let late_from = StreamTime::ZERO + (MEETING - WINDOW);
    let early: Vec<&EngineEvent> = events
        .iter()
        .filter(|e| e.at < StreamTime::ZERO + WINDOW)
        .map(|e| &e.event)
        .collect();
    let before_late: Vec<&EngineEvent> = events
        .iter()
        .filter(|e| e.at < late_from)
        .map(|e| &e.event)
        .collect();
    let late: Vec<&EngineEvent> = events
        .iter()
        .filter(|e| e.at >= late_from)
        .map(|e| &e.event)
        .collect();
    describe(&events, early.len(), late.len());

    let mut whole = TranscriptLedger::new();
    whole.apply_all(events.iter().map(|e| &e.event));
    let mut changes = [0, 0];
    let clock = SystemClock;
    let mut ledger_rounds = Vec::new();
    let mut session_rounds = Vec::new();
    for _ in 0..ROUNDS {
        let mut early_ledger = TranscriptLedger::new();
        let mut late_ledger = TranscriptLedger::new();
        late_ledger.apply_all(before_late.iter().copied());
        let mut changed = [0, 0];
        ledger_rounds.push(alternate(&clock, &early, &late, |which, event| {
            let ledger = if which == 0 {
                &mut early_ledger
            } else {
                &mut late_ledger
            };
            changed[which] += usize::from(ledger.apply(event));
        }));
        // The timed work happened and gave the right transcript: the same
        // passages as applying the whole meeting at once.
        assert_eq!(late_ledger.passages(), whole.passages());
        changes = changed;

        let mut early_session = Session::recording();
        let mut late_session = Session::recording();
        late_session.replay(before_late.iter().copied());
        session_rounds.push(alternate(&clock, &early, &late, |which, event| {
            let session = if which == 0 {
                &mut early_session
            } else {
                &mut late_session
            };
            drop(session.handle(Input::Engine(AudioKind::Microphone, event.clone())));
            std::hint::black_box(session.snapshot());
        }));
    }
    println!(
        "events that changed the turns: {} of {} early, {} of {} late",
        changes[0],
        early.len(),
        changes[1],
        late.len()
    );
    report("ledger.apply", &ledger_rounds);
    report("session.handle + snapshot", &session_rounds);
}

fn describe(events: &[TimedEvent], early: usize, late: usize) {
    let mut ledger = TranscriptLedger::new();
    ledger.apply_all(events.iter().map(|e| &e.event));
    ledger.finalize_drafts();
    let words: usize = ledger.turns().iter().map(|t| t.words.len()).sum();
    println!(
        "meeting: {} events over {}, ending with {words} words, {} turns, {} passages",
        events.len(),
        events.last().map_or(StreamTime::ZERO, |e| e.at),
        ledger.turns().len(),
        ledger.passages().len(),
    );
    println!("timed: {early} events in the first 10 min, {late} in the last 10 min");
}

/// Per-event times in microseconds: (early, late).
type Round = (Vec<f64>, Vec<f64>);

/// Applies the early and the late events alternately, timing each.
fn alternate(
    clock: &dyn Clock,
    early: &[&EngineEvent],
    late: &[&EngineEvent],
    mut apply: impl FnMut(usize, &EngineEvent),
) -> Round {
    let mut times = (Vec::new(), Vec::new());
    for index in 0..early.len().max(late.len()) {
        for (which, events) in [early, late].into_iter().enumerate() {
            let Some(event) = events.get(index) else {
                continue;
            };
            let began = clock.now();
            apply(which, event);
            let micros = clock.now().duration_since(began).as_secs_f64() * 1e6;
            if which == 0 {
                times.0.push(micros);
            } else {
                times.1.push(micros);
            }
        }
    }
    times
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let index = ((sorted.len() - 1) as f64 * fraction).round() as usize;
    sorted[index]
}

fn summary(times: &[f64]) -> [f64; 4] {
    let mut sorted = times.to_vec();
    sorted.sort_by(f64::total_cmp);
    [
        percentile(&sorted, 0.5),
        percentile(&sorted, 0.9),
        percentile(&sorted, 0.99),
        percentile(&sorted, 1.0),
    ]
}

fn report(name: &str, rounds: &[Round]) {
    println!("\n{name}: microseconds per event, {} rounds", rounds.len());
    println!(
        "  round   early p50   p90    p99    max  |  late p50   p90    p99    max  | late/early p50"
    );
    let mut ratios = Vec::new();
    for (number, (early, late)) in rounds.iter().enumerate() {
        let (e, l) = (summary(early), summary(late));
        let ratio = l[0] / e[0];
        ratios.push(ratio);
        println!(
            "  {:>5}  {:>9.1} {:>6.1} {:>6.1} {:>6.0}  | {:>8.1} {:>6.1} {:>6.1} {:>6.0}  | {ratio:>5.2}",
            number + 1,
            e[0],
            e[1],
            e[2],
            e[3],
            l[0],
            l[1],
            l[2],
            l[3],
        );
    }
    ratios.sort_by(f64::total_cmp);
    println!(
        "  late/early p50: median {:.2}, range {:.2} to {:.2}",
        percentile(&ratios, 0.5),
        ratios[0],
        ratios[ratios.len() - 1]
    );
}
