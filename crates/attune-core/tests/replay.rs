//! Replay tests for the live transcript: a recorded sequence of engine events
//! (in `tests/fixtures`: synthetic, and one cut from a public recording)
//! drives a recording `Session` one event at a time, as the owner thread
//! does, and each test reads the passages a window would show after each
//! event, with their IDs.
//!
//! The cases are the ones the live ledger handles: words corrected,
//! speakers decided late, turns grouped into passages. The window's own
//! replay of
//! the ALPHA to BRAVO correction is `attune-app/tests/replay.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::collections::BTreeMap;

use attune_core::engine::{AudioKind, TimedEvent, parse_events};
use attune_core::session::{Command, Input, Phase, Report, Session, Worker};
use attune_core::time::StreamTime;
use attune_core::transcript::{PassageId, SpeakerId, TurnId};

struct Replay {
    session: Session,
    events: std::vec::IntoIter<TimedEvent>,
}

impl Replay {
    fn new(recording: &str) -> Self {
        Replay {
            session: Session::recording(),
            events: parse_events(recording).unwrap().into_iter(),
        }
    }

    /// Plays the next event through the session.
    fn step(&mut self) {
        let event = self.events.next().expect("the recording has another event");
        self.session
            .handle(Input::Engine(AudioKind::Microphone, event.event))
            .unwrap();
    }

    fn steps(&mut self, count: usize) {
        for _ in 0..count {
            self.step();
        }
    }

    fn rest(&mut self) {
        while self.events.len() > 0 {
            self.step();
        }
    }

    /// The rows a window shows: (speaker label, text), oldest first.
    fn rows(&self) -> Vec<(String, String)> {
        self.session
            .snapshot()
            .passages
            .iter()
            .map(|p| {
                let speaker = p.speaker.map_or("Unknown".into(), |s| s.to_string());
                (speaker, p.text())
            })
            .collect()
    }

    fn ids(&self) -> Vec<PassageId> {
        self.session
            .snapshot()
            .passages
            .iter()
            .map(|p| p.id)
            .collect()
    }

    fn turn_ids(&self) -> Vec<TurnId> {
        self.session
            .transcript()
            .turns()
            .iter()
            .map(|t| t.id)
            .collect()
    }

    /// Every word shown under a speaker, by its text and times.
    fn shown(&self) -> Vec<((String, StreamTime, StreamTime), SpeakerId)> {
        self.session
            .transcript()
            .turns()
            .iter()
            .filter_map(|t| Some((t.speaker?, t)))
            .flat_map(|(speaker, t)| {
                t.words.iter().map(move |w| {
                    let word = &w.word;
                    ((word.text.clone(), word.start, word.end), speaker)
                })
            })
            .collect()
    }

    /// Plays every remaining event. Returns the speaker each word showed
    /// under last, by its text and times, and every change of a shown
    /// word's speaker.
    fn watch_speakers(&mut self) -> (Shown, Vec<String>) {
        let mut last: Shown = BTreeMap::new();
        let mut changes = Vec::new();
        while self.events.len() > 0 {
            self.step();
            for (word, speaker) in self.shown() {
                if let Some(before) = last.insert(word.clone(), speaker)
                    && before != speaker
                {
                    changes.push(format!("{word:?}: {before} became {speaker}"));
                }
            }
        }
        (last, changes)
    }

    fn drafts(&self) -> Vec<bool> {
        self.session
            .snapshot()
            .passages
            .iter()
            .map(|p| p.is_draft())
            .collect()
    }
}

type Shown = BTreeMap<(String, StreamTime, StreamTime), SpeakerId>;

fn row(speaker: &str, text: &str) -> (String, String) {
    (speaker.to_string(), text.to_string())
}

#[test]
fn replay_corrections_of_any_length_keep_the_row_and_its_turn() {
    let mut replay = Replay::new(include_str!("fixtures/corrections.jsonl"));
    replay.steps(2);
    assert_eq!(replay.rows(), [row("Speaker 1", "Status")]);
    assert_eq!(replay.drafts(), [true]);
    let (ids, turns) = (replay.ids(), replay.turn_ids());

    replay.step(); // final
    assert_eq!(
        replay.rows(),
        [row("Speaker 1", "Status"), row("Unknown", "ALPHA ready.")],
        "words past the speaker engine's reach wait for their speaker"
    );
    replay.step(); // the segment closes over them
    assert_eq!(replay.rows(), [row("Speaker 1", "Status ALPHA ready.")]);
    replay.step(); // ALPHA becomes BRAVO, the same length
    assert_eq!(replay.rows(), [row("Speaker 1", "Status BRAVO ready.")]);
    replay.step(); // two words over the same time
    assert_eq!(
        replay.rows(),
        [row("Speaker 1", "Status BRAVO CHARLIE ready.")]
    );
    replay.step(); // one word over both
    assert_eq!(replay.rows(), [row("Speaker 1", "Status DELTA ready.")]);
    replay.step(); // a correction over a longer span
    assert_eq!(replay.rows(), [row("Speaker 1", "Status DELTA done.")]);

    assert_eq!(
        replay.ids(),
        ids,
        "the row keeps its ID through every correction"
    );
    assert_eq!(replay.turn_ids(), turns, "and so does its turn");
    assert_eq!(replay.drafts(), [false]);
}

#[test]
fn replay_speaker_history_relabels_earlier_speech_and_keeps_turn_ids() {
    let mut replay = Replay::new(include_str!("fixtures/history.jsonl"));
    replay.steps(4);
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "Good morning. Morning all."),
            row("Speaker 2", "Thanks for joining. Shall we?"),
        ]
    );
    let turns = replay.turn_ids();

    replay.step(); // the re-run hears the second voice from 2 s
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "Good morning."),
            row("Speaker 2", "Morning all. Thanks for joining. Shall we?"),
        ]
    );
    assert_eq!(
        replay.turn_ids()[0],
        turns[0],
        "the opening turn keeps its ID though it lost words"
    );
}

#[test]
fn replay_speaker_remap_mid_meeting_joins_rows_and_keeps_turn_ids() {
    let mut replay = Replay::new(include_str!("fixtures/remap.jsonl"));
    replay.steps(6);
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "Good morning everyone."),
            row("Speaker 2", "Thanks for joining."),
            row("Speaker 1", "Let's start."),
        ]
    );
    let (ids, turns) = (replay.ids(), replay.turn_ids());

    replay.step(); // speaker 2 was speaker 1's voice all along
    assert_eq!(
        replay.rows(),
        [row(
            "Speaker 1",
            "Good morning everyone. Thanks for joining. Let's start."
        )]
    );
    assert_eq!(
        replay.ids(),
        [ids[0]],
        "the joined row keeps the first row's ID"
    );
    assert_eq!(replay.turn_ids(), turns, "every turn keeps its ID");

    replay.steps(2); // a third voice
    assert_eq!(replay.rows()[1], row("Speaker 3", "First item."));
    replay.step(); // the third voice was the second, which is now the first
    assert_eq!(
        replay.rows(),
        [row(
            "Speaker 1",
            "Good morning everyone. Thanks for joining. Let's start. First item."
        )]
    );
    assert_eq!(replay.ids(), [ids[0]]);
}

#[test]
fn replay_overlapping_speech_goes_to_the_speaker_covering_more_of_each_word() {
    let mut replay = Replay::new(include_str!("fixtures/overlap.jsonl"));
    replay.steps(2);
    assert_eq!(
        replay.rows(),
        [row("Speaker 1", "We ship on"), row("Unknown", "Friday")],
        "a word past the speaker engine's reach waits for its speaker"
    );

    replay.steps(2); // open segments overlap; drafts over the handover
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "We ship on Friday"),
            row("Unknown", "right so")
        ],
        "a draft word both speakers cover waits for its final word"
    );
    assert_eq!(replay.drafts(), [false, true]);

    replay.step(); // final words, two past the speaker engine's reach
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "We ship on Friday right"),
            row("Speaker 2", "so"),
            row("Unknown", "does Monday?"),
        ],
        "the open segments label the new speaker while they speak"
    );
    let ids = &replay.ids()[..2];
    replay.step(); // closed segments, the later one listed first
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "We ship on Friday right"),
            row("Speaker 2", "so does Monday?"),
        ],
        "the order segments arrive in doesn't matter"
    );
    assert_eq!(
        replay.ids(),
        ids,
        "both rows keep their IDs from open to closed segments"
    );
    assert_eq!(replay.drafts(), [false, false]);
}

#[test]
fn replay_long_monologue_splits_into_passages_of_at_most_30_seconds() {
    let mut replay = Replay::new(include_str!("fixtures/monologue.jsonl"));
    replay.steps(1 + 2 * 5); // five sentences, 0 s to 29 s
    assert_eq!(replay.ids().len(), 1);
    assert_eq!(
        replay.turn_ids().len(),
        5,
        "each pause over 0.6 s starts a turn"
    );
    let first = replay.ids()[0];

    replay.step(); // the sixth sentence would make the passage 35 s long
    assert_eq!(replay.ids().len(), 2);
    assert_eq!(replay.ids()[0], first, "the first row keeps its ID");
    assert_eq!(replay.ids()[1], PassageId(replay.turn_ids()[5]));

    replay.rest();
    assert_eq!(
        replay.rows(),
        [
            row(
                "Speaker 1",
                "Point one. Point two. Point three. Point four. Point five."
            ),
            row(
                "Speaker 1",
                "Point six. Point seven. Point eight. Point nine. Point ten."
            ),
        ]
    );
    let passages = replay.session.snapshot().passages;
    assert!(
        passages
            .iter()
            .all(|p| p.end.since(p.start).as_secs() <= 30)
    );
}

#[test]
fn replay_pause_over_three_seconds_starts_a_new_passage() {
    let mut replay = Replay::new(include_str!("fixtures/pause.jsonl"));
    replay.steps(3); // a pause of exactly 3 s
    assert_eq!(
        replay.rows(),
        [row("Speaker 1", "First point. Second point.")]
    );
    let first = replay.ids()[0];
    replay.step(); // a pause of 3.5 s
    assert_eq!(
        replay.rows(),
        [
            row("Speaker 1", "First point. Second point."),
            row("Speaker 1", "Third point."),
        ]
    );
    assert_eq!(replay.ids()[0], first);
}

#[test]
fn replay_draft_words_are_finalized_at_stop() {
    let mut replay = Replay::new(include_str!("fixtures/drafts-at-stop.jsonl"));
    replay.rest();
    let passage = replay.session.snapshot().passages[0].clone();
    assert_eq!(
        (passage.final_text.as_str(), passage.draft_text.as_str()),
        ("We agreed", "to"),
        "the draft's copy of a final word is dropped"
    );
    assert_eq!(
        replay.rows(),
        [row("Speaker 1", "We agreed to"), row("Unknown", "ship")],
        "a word past the speaker engine's reach waits for its speaker"
    );
    let (ids, turns) = (replay.ids(), replay.turn_ids());

    let session = &mut replay.session;
    session.handle(Input::Command(Command::Stop)).unwrap();
    session
        .handle(Input::Report(Report::Drained(Worker::Speech)))
        .unwrap();
    assert!(replay.session.snapshot().passages[0].is_draft(), "not yet");
    let session = &mut replay.session;
    session
        .handle(Input::Report(Report::Drained(Worker::Speaker)))
        .unwrap();
    assert_eq!(session.phase(), &Phase::Finalizing);

    assert_eq!(replay.rows(), [row("Speaker 1", "We agreed to ship")]);
    assert_eq!(replay.drafts(), [false]);
    assert_eq!(
        replay.ids(),
        [ids[0]],
        "the held word joins its speaker's row"
    );
    assert_eq!(replay.turn_ids(), [turns[0]]);
}

#[test]
fn replay_real_tie_between_two_voices_never_moves_a_shown_word() {
    let mut replay = Replay::new(include_str!("fixtures/notsofar-32020-tie.jsonl"));
    let (shown, changes) = replay.watch_speakers();
    let speaker_of = |text: &str| {
        shown
            .iter()
            .find(|((t, _, _), _)| t == text)
            .map(|(_, speaker)| *speaker)
    };
    assert_eq!(
        speaker_of("professional"),
        Some(SpeakerId(0)),
        "the tied word showed under the lower-numbered voice"
    );
    assert_eq!(changes, Vec::<String>::new());
}
