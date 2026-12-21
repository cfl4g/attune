//! Replay tests: a recorded sequence of engine events drives the session
//! state machine, which publishes as the owner thread does, and the screen
//! follows; the test reads the element tree after each event.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::screen::{SIZE, SPEAKING_HOLD, Ui};
use attune_core::engine::{AudioKind, TimedEvent, parse_events};
use attune_core::session::{Input, Publisher, Session, SessionHandle};
use common::{settle, texts, with_poll};
use rune::Runtime;

const ALPHA_BRAVO: &str = include_str!("fixtures/alpha-bravo.jsonl");
const REFINE_DANISH: &str = include_str!("fixtures/refine-danish.jsonl");
const SYNTHETIC_LIVE: &str = include_str!("fixtures/synthetic-live.jsonl");

struct Replay {
    session: Session,
    publisher: Publisher,
    rt: Runtime<Ui>,
    events: std::vec::IntoIter<TimedEvent>,
}

impl Replay {
    fn new(recording: &str) -> Self {
        let session = Session::recording();
        let publisher = Publisher::new();
        publisher.publish(session.snapshot());
        let (handle, _commands) = SessionHandle::detached(publisher.clone());
        let rt = with_poll(offscreen::runtime(Ui::new(handle, Meters::new()), SIZE));
        let events = parse_events(recording).unwrap().into_iter();
        Replay {
            session,
            publisher,
            rt,
            events,
        }
    }

    /// Plays the next event through the session, publishes, and lets the
    /// screen take it.
    fn step(&mut self) -> TimedEvent {
        let event = self.events.next().unwrap();
        self.session
            .handle(Input::Engine(AudioKind::Microphone, event.event.clone()))
            .unwrap();
        self.publisher.publish(self.session.snapshot());
        settle(&mut self.rt);
        event
    }

    /// The transcript rows as (speaker, text), top to bottom.
    fn rows(&self) -> Vec<(String, String)> {
        self.rt
            .state
            .shown()
            .map(|p| {
                let speaker = common::text_of(&self.rt, &format!("speaker-{}", p.id)).unwrap();
                let text = common::text_of(&self.rt, &format!("text-{}", p.id)).unwrap();
                (speaker, text)
            })
            .collect()
    }
}

fn row(speaker: &str, text: &str) -> (String, String) {
    (speaker.to_string(), text.to_string())
}

#[test]
fn replay_same_turn_alpha_to_bravo() {
    let mut replay = Replay::new(ALPHA_BRAVO);
    replay.step(); // speaker 0 is talking
    replay.step(); // a draft
    assert_eq!(replay.rows(), [row("Speaker 1", "Status")]);
    assert!(replay.rt.state.shown().all(|p| p.is_draft()));

    replay.step(); // final: "Status ALPHA"
    assert_eq!(replay.rows(), [row("Speaker 1", "Status ALPHA")]);
    let row_key = replay.rt.state.shown().next().unwrap().id;

    replay.step(); // the segment closes
    replay.step(); // the correction: the same turn, the same length
    assert_eq!(replay.rows(), [row("Speaker 1", "Status BRAVO")]);
    assert_eq!(
        replay.rt.state.shown().next().unwrap().id,
        row_key,
        "the row keeps its key"
    );
    assert!(
        !texts(&replay.rt).iter().any(|text| text.contains("ALPHA")),
        "nothing on screen still says ALPHA"
    );
}

#[test]
fn replay_remap_joins_two_speakers_into_one_passage() {
    let mut replay = Replay::new(ALPHA_BRAVO);
    for _ in 0..7 {
        replay.step();
    }
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "Status BRAVO"),
            row("Speaker 2", "Copy that")
        ]
    );
    replay.step(); // speaker 1 was speaker 0 all along
    assert_eq!(replay.rows(), [row("Speaker 1", "Status BRAVO Copy that")]);
}

#[test]
fn replay_refinement_rewrites_the_danish_row_in_place() {
    let mut replay = Replay::new(REFINE_DANISH);
    for _ in 0..5 {
        replay.step();
    }
    // The row reads without the filler the draft heard.
    assert_eq!(replay.rows(), [row("Speaker 1", "Vi sær på talene")]);
    let row_key = replay.rt.state.shown().next().unwrap().id;

    replay.step(); // the utterance heard again
    assert_eq!(replay.rows(), [row("Speaker 1", "Vi ser på tallene.")]);
    assert_eq!(
        replay.rt.state.shown().next().unwrap().id,
        row_key,
        "the row keeps its key and its speaker"
    );
    assert!(replay.rt.state.shown().all(|p| !p.is_draft()));
    assert!(
        !texts(&replay.rt)
            .iter()
            .any(|text| text.contains("sær") || text.contains("øh")),
        "nothing on screen still shows the draft"
    );
}

/// The voices the speaking marker is on, by their cards' numbers.
fn marked(rt: &Runtime<Ui>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.key?.strip_prefix("beam-speaking-").map(str::to_owned))
        .collect()
}

#[test]
fn replay_speaking_marker_stays_with_a_steady_voice_and_moves_at_once() {
    // The real speech and speaker engines' decisions over the synthetic
    // meeting's first 37 s, at real-time pace (fixtures/README.md). The
    // speaker engine names its voices 0 and 1: 1 for Carla (6.1 to 13.2 s),
    // then 0 for Ben (14.0 to 16.8 s) and for Anna (22.3 to 35.8 s, three
    // sentences). It decides every 0.72 s; at 27.01 s it hears nobody, as
    // Anna's 0.3 s pause between sentences fell on a decision.
    let mut session = Session::recording();
    let publisher = Publisher::new();
    publisher.publish(session.snapshot());
    let (handle, _commands) = SessionHandle::detached(publisher.clone());
    let mut rt = with_poll(offscreen::runtime(Ui::new(handle, Meters::new()), SIZE));
    // The window's clock follows the stream's: frames 50 ms apart, each
    // decision published at the time it was made.
    const STEP: f64 = 0.05;
    let mut clock = 0.0;
    let mut seen: Vec<(f64, Vec<String>)> = Vec::new();
    let mut frames_until = |rt: &mut Runtime<Ui>, until: f64| {
        while clock + STEP <= until {
            rt.frame(STEP);
            clock += STEP;
            seen.push((clock, marked(rt)));
        }
    };
    for event in parse_events(SYNTHETIC_LIVE).unwrap() {
        frames_until(&mut rt, event.at.as_secs_f64());
        session
            .handle(Input::Engine(AudioKind::Microphone, event.event))
            .unwrap();
        publisher.publish(session.snapshot());
    }
    frames_until(&mut rt, 38.0);
    let at = |t: f64| &seen.iter().find(|(c, _)| *c >= t).unwrap().1;

    // While one voice talks, from when its card shows, the marker stays on it.
    for (from, to, voice) in [(9.0, 14.0, "1"), (24.0, 36.3, "0")] {
        let off: Vec<_> = seen
            .iter()
            .filter(|(c, m)| (from..to).contains(c) && m.as_slice() != [voice])
            .map(|(c, m)| format!("{c:.2} s: {m:?}"))
            .collect();
        assert!(
            off.is_empty(),
            "voice {voice} talks from {from} to {to} s; the marker was not on it at {off:?}"
        );
    }
    // Carla stopped at 13.2 s (decided at 14.04 s); Ben, heard at 14.76 s,
    // takes the marker at once instead of waiting out her hold.
    assert_eq!(at(14.8), &["0"]);
    // Anna stopped at 35.8 s, decided at 36.37 s: the marker goes one hold later.
    assert_eq!(at(36.37 + SPEAKING_HOLD - 0.1), &["0"]);
    assert!(at(36.37 + SPEAKING_HOLD + 0.1).is_empty());
}
