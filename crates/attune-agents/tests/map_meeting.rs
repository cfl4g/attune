//! Map Meeting against a scripted model server: a saved meeting no Live Map
//! heard is mapped when asked, its map saved whole beside its outcomes,
//! which stay as written; a failure or a cancel leaves it as it was.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test helpers")]

mod support;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use attune_agents::{BuiltInModel, MapState, MeetingMapper, ModelServer};
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::meeting::SavedMeeting;
use attune_core::meeting_types::MeetingType;
use attune_core::outcomes::{
    Brief, LeftOpen, LoopKind, MeetingOutcomes, Outcome, OutcomeKind, Progress, Written,
};
use attune_core::store::{self, MeetingStore, SavedTurn, Stage};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, SpeakerId, TurnId, Word};
use serde_json::{Value, json};
use support::Fixture;

const MODEL: BuiltInModel = BuiltInModel::Gemma4_26B;

/// An invented meeting, one passage per line: (speaker, start, text).
const LINES: [(u32, f64, &str); 6] = [
    (0, 0.0, "Let's settle the launch date."),
    (1, 6.0, "I'll send the contract by Friday."),
    (0, 12.0, "We go with Thursday then."),
    (1, 18.0, "Does the venue take cards?"),
    (0, 24.0, "If the supplier is late, we miss the launch."),
    (1, 30.0, "Let's park the catering until next week."),
];

fn at(seconds: f64) -> StreamTime {
    StreamTime::from_secs_f64(seconds)
}

/// A final meeting recorded with the Live Map off: its passages, and its
/// outcomes written, with an agenda in their brief and no loops.
fn save(store: &MeetingStore) -> MeetingId {
    let id = MeetingId::new();
    let claim = store
        .create(id, Timestamp::from_unix(1_762_610_592), Language::English)
        .unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.turns = LINES
        .iter()
        .enumerate()
        .map(|(index, (speaker, start, text))| {
            let words: Vec<&str> = text.split(' ').collect();
            let step = 5.0 / words.len() as f64;
            SavedTurn {
                id: TurnId(index as u64 + 1),
                speaker: Some(SpeakerId(*speaker)),
                words: words
                    .iter()
                    .enumerate()
                    .map(|(n, word)| {
                        let from = start + n as f64 * step;
                        Word::new(*word, at(from), at(from + step))
                    })
                    .collect(),
            }
        })
        .collect();
    document.stage = Stage::Final;
    claim
        .save(&mut document, Timestamp::from_unix(1_762_610_700))
        .unwrap();
    drop(claim);
    store
        .save_outcomes(
            id,
            &MeetingOutcomes::new(
                Brief {
                    meeting_type: MeetingType::from_id("sales-call"),
                    agenda: vec!["Pricing — done when: a price is on the table".into()],
                    ..Brief::default()
                },
                Progress::Written(Written {
                    outcomes: vec![Outcome::found(
                        OutcomeKind::Decision,
                        "Launch on Thursday".into(),
                        None,
                        None,
                        vec![at(12.0)],
                    )],
                    title: None,
                    missing: None,
                    ..Written::default()
                }),
            ),
        )
        .unwrap();
    id
}

/// The Live Map's reply for every passage: two topics, a loop left open.
fn map_reply() -> Value {
    json!({
        "topics": [
            {"topic": "launch", "label": "Launch date", "summary": "Thursday it is."},
            {"topic": "venue", "label": "Venue", "summary": "Cards and catering."},
        ],
        "turn_topics": {"t1": "launch", "t2": "launch", "t3": "launch", "t4": "venue", "t5": "venue", "t6": "venue"},
        "ops": [
            {"op": "open_loop", "id": "L1", "kind": "question", "text": "Does the venue take cards?", "turns": ["t4"]},
        ],
        "agenda": {"A1": "no"},
    })
}

fn mapper(fixture: &Fixture, store: &MeetingStore) -> MeetingMapper {
    let server = Arc::new(ModelServer::new(fixture.settings()));
    MeetingMapper::new(server, MODEL, store.clone())
}

fn open(store: &MeetingStore, id: MeetingId) -> Arc<SavedMeeting> {
    Arc::new(SavedMeeting::open(&store.folder(id)).unwrap().unwrap())
}

fn state(mapper: &MeetingMapper) -> MapState {
    mapper.publisher().latest().state.clone()
}

fn wait(fixture: &Fixture, what: &str, mut condition: impl FnMut() -> bool) {
    assert!(
        fixture.eventually(Duration::from_secs(20), &mut condition),
        "timed out waiting for {what}"
    );
}

/// The package's files, by name, with their bytes.
fn package(store: &MeetingStore, id: MeetingId) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(store.folder(id))
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read(&path).unwrap())
        })
        .collect();
    files.sort();
    files
}

#[test]
fn map_meeting_saves_the_topics_and_loops_and_leaves_the_transcript_and_outcomes() {
    let fixture = Fixture::new("map-meeting");
    fixture.script(
        MODEL,
        json!({"replies": [{"text": [map_reply().to_string()]}]}),
    );
    let store = MeetingStore::new(fixture.dir.join("Meetings"));
    let id = save(&store);
    let document = fs::read(store.folder(id).join(store::DOCUMENT)).unwrap();
    let before = store::read_outcomes(&store.folder(id)).unwrap();
    let mapper = mapper(&fixture, &store);

    assert!(mapper.map(open(&store, id)));
    assert!(
        matches!(state(&mapper), MapState::Working { meeting, .. } if meeting == id),
        "working at once"
    );
    assert!(!mapper.map(open(&store, id)), "one meeting at a time");
    wait(&fixture, "the map", || {
        state(&mapper) == MapState::Mapped(id)
    });

    // One request over every passage, with the meeting's agenda.
    let requests = fixture.requests(MODEL);
    assert_eq!(requests.len(), 1);
    let instructions = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(instructions.contains("Pricing"), "{instructions}");
    // Its topics by time, as a mapped meeting keeps them.
    let topics = store::read_topics(&store.folder(id));
    let labels: Vec<(&str, f64)> = topics
        .iter()
        .map(|t| (t.label.as_str(), t.visits[0].start.as_secs_f64()))
        .collect();
    assert_eq!(labels, [("Launch date", 0.0), ("Venue", 18.0)]);
    // The loop left open joins the brief; the outcomes stay as written.
    let after = store::read_outcomes(&store.folder(id)).unwrap();
    assert_eq!(
        after.brief.open_loops,
        [LeftOpen {
            id: "L1".into(),
            kind: LoopKind::Question,
            text: "Does the venue take cards?".into(),
            raised: vec![at(18.0)],
        }]
    );
    assert_eq!(after.progress, before.progress);
    assert_eq!(after.brief.agenda, before.brief.agenda);
    assert_eq!(
        fs::read(store.folder(id).join(store::DOCUMENT)).unwrap(),
        document,
        "the transcript untouched"
    );
}

#[test]
fn map_meeting_asks_the_same_with_or_without_the_meetings_terms() {
    let fixture = Fixture::new("map-meeting-terms");
    let reply = json!({"text": [map_reply().to_string()]});
    fixture.script(MODEL, json!({"replies": [reply.clone(), reply]}));
    let store = MeetingStore::new(fixture.dir.join("Meetings"));
    let plain = save(&store);
    let with_terms = save(&store);
    // The second was recognized with terms: its document says so.
    let claim = store.claim(with_terms).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.terms = Terms::parse("Ledgerline, Tallybook");
    claim
        .save(&mut document, Timestamp::from_unix(1_762_610_750))
        .unwrap();
    drop(claim);
    assert_eq!(
        open(&store, with_terms).terms,
        Terms::new(["Ledgerline", "Tallybook"])
    );
    let mapper = mapper(&fixture, &store);

    for id in [plain, with_terms] {
        assert!(mapper.map(open(&store, id)));
        wait(&fixture, "the map", || {
            state(&mapper) == MapState::Mapped(id)
        });
    }

    // The Live Map is not told the terms: both requests are the same, byte
    // for byte.
    let requests = fixture.requests(MODEL);
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].to_string(), requests[0].to_string());
}

#[test]
fn map_meeting_that_fails_twice_keeps_the_meeting_as_it_was() {
    let fixture = Fixture::new("map-meeting-fails");
    let failed = json!({"status": 500, "message": "the model ran out of memory"});
    fixture.script(MODEL, json!({"replies": [failed, failed]}));
    let store = MeetingStore::new(fixture.dir.join("Meetings"));
    let id = save(&store);
    let before = package(&store, id);
    let mapper = mapper(&fixture, &store);

    assert!(mapper.map(open(&store, id)));
    wait(&fixture, "the failure", || {
        matches!(state(&mapper), MapState::Failed { .. })
    });
    let MapState::Failed { meeting, reason } = state(&mapper) else {
        unreachable!()
    };
    assert_eq!(meeting, id);
    assert!(reason.contains("ran out of memory"), "{reason}");
    assert_eq!(fixture.requests(MODEL).len(), 2, "tried once more");
    assert_eq!(package(&store, id), before, "nothing written");
}

#[test]
fn map_meeting_cancelled_saves_nothing_and_can_start_again() {
    let fixture = Fixture::new("map-meeting-cancel");
    let slow = json!({"text": ["{", "}"], "delay_ms": 3_000});
    fixture.script(
        MODEL,
        json!({"replies": [slow, {"text": [map_reply().to_string()]}]}),
    );
    let store = MeetingStore::new(fixture.dir.join("Meetings"));
    let id = save(&store);
    let before = package(&store, id);
    let mapper = mapper(&fixture, &store);

    assert!(mapper.map(open(&store, id)));
    wait(&fixture, "the request", || {
        !fixture.requests(MODEL).is_empty()
    });
    mapper.cancel();
    assert_eq!(state(&mapper), MapState::Idle, "at once");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(state(&mapper), MapState::Idle, "and it stays");
    assert_eq!(package(&store, id), before, "nothing written");

    assert!(mapper.map(open(&store, id)), "Map Meeting again");
    wait(&fixture, "the map", || {
        state(&mapper) == MapState::Mapped(id)
    });
    assert_eq!(store::read_topics(&store.folder(id)).len(), 2);
}

#[test]
fn dropping_meeting_mapper_mid_request_cancels_and_stops_the_child() {
    let fixture = Fixture::new("map-meeting-drop");
    let slow = json!({"text": ["{", "}"], "delay_ms": 10_000});
    fixture.script(MODEL, json!({"replies": [slow]}));
    let store = MeetingStore::new(fixture.dir.join("Meetings"));
    let id = save(&store);
    let mapper = mapper(&fixture, &store);

    assert!(mapper.map(open(&store, id)));
    wait(&fixture, "the request", || {
        !fixture.requests(MODEL).is_empty()
    });
    let port = fixture.start_ports(MODEL)[0];
    assert!(support::listening(port));

    drop(mapper);

    assert!(
        !support::listening(port),
        "child is still listening on port {port} after MeetingMapper was dropped"
    );
}

#[test]
fn map_again_replaces_a_live_maps_topics_and_loops_and_keeps_the_outcomes_and_notes() {
    use attune_core::notes::Note;
    use attune_core::topics::{ClosedLoop, MapDetails, Theme, Topic, Visit};

    let fixture = Fixture::new("map-again");
    fixture.script(
        MODEL,
        json!({"replies": [{"text": [map_reply().to_string()]}]}),
    );
    let store = MeetingStore::new(fixture.dir.join("Meetings"));
    let id = save(&store);
    // As its Live Map left it: one topic over the whole meeting, a theme, a
    // loop the person closed and one left open, and an action item the
    // person made of a loop among the outcomes; and a note.
    let one_topic = Topic {
        label: "Launch".into(),
        summary: Some("Everything.".into()),
        visits: vec![Visit {
            start: at(0.0),
            end: at(35.0),
        }],
    };
    let live_details = MapDetails {
        closed_loops: vec![ClosedLoop {
            id: "L1".into(),
            kind: LoopKind::Question,
            text: "Who books the venue?".into(),
            raised: vec![at(18.0)],
            outcome: Some("Became an action item".into()),
            closed: Vec::new(),
            by_person: true,
        }],
        themes: vec![Theme {
            id: "T1".into(),
            text: "Worried about the supplier".into(),
            said: vec![at(24.0)],
        }],
        agenda: Vec::new(),
    };
    store.save_topics(id, &[one_topic], &live_details).unwrap();
    let mut made = Outcome::found(
        OutcomeKind::ActionItem,
        "Book the venue".into(),
        None,
        None,
        vec![at(18.0)],
    );
    made.edited = true;
    store
        .update_outcomes(id, None, |outcomes| {
            let mut outcomes = outcomes?;
            outcomes.brief.open_loops = vec![LeftOpen {
                id: "L2".into(),
                kind: LoopKind::Parked,
                text: "Catering".into(),
                raised: vec![at(30.0)],
            }];
            if let Progress::Written(written) = &mut outcomes.progress {
                written.outcomes.push(made.clone());
            }
            Some(outcomes)
        })
        .unwrap();
    store
        .add_note(id, Note::new(Some(at(12.0)), "Thursday!").unwrap())
        .unwrap();
    let document = fs::read(store.folder(id).join(store::DOCUMENT)).unwrap();
    let notes = fs::read(store.folder(id).join(store::NOTES)).unwrap();
    let before = store::read_outcomes(&store.folder(id)).unwrap();
    let mapper = mapper(&fixture, &store);

    let meeting = open(&store, id);
    assert_eq!(meeting.topics.len(), 1, "mapped live");
    assert!(mapper.map(meeting));
    wait(&fixture, "the map", || {
        state(&mapper) == MapState::Mapped(id)
    });

    // The new map, whole: its topics, its open loop, and nothing of the
    // old one's closed loops or themes.
    let folder = store.folder(id);
    let labels: Vec<String> = store::read_topics(&folder)
        .into_iter()
        .map(|t| t.label)
        .collect();
    assert_eq!(labels, ["Launch date", "Venue"]);
    assert_eq!(store::read_map_details(&folder), MapDetails::default());
    let after = store::read_outcomes(&folder).unwrap();
    assert_eq!(
        after.brief.open_loops,
        [LeftOpen {
            id: "L1".into(),
            kind: LoopKind::Question,
            text: "Does the venue take cards?".into(),
            raised: vec![at(18.0)],
        }]
    );
    // The outcomes, the action item made of a loop among them, the notes
    // and the transcript stay.
    assert_eq!(after.progress, before.progress);
    let Progress::Written(written) = &after.progress else {
        unreachable!()
    };
    assert!(written.outcomes.contains(&made));
    assert_eq!(fs::read(folder.join(store::NOTES)).unwrap(), notes);
    assert_eq!(fs::read(folder.join(store::DOCUMENT)).unwrap(), document);
}

#[test]
fn saved_topics_substitute_speaker_names_in_label_and_summary() {
    let fixture = Fixture::new("map-meeting-speaker-names");
    let reply = json!({
        "topics": [
            {"topic": "launch", "label": "{P1} launch plan", "summary": "{P1} and {P2} agreed on Thursday."},
        ],
        "turn_topics": {"t1": "launch", "t2": "launch", "t3": "launch", "t4": "launch", "t5": "launch", "t6": "launch"},
        "ops": [],
        "agenda": {"A1": "no"},
    });
    fixture.script(MODEL, json!({"replies": [{"text": [reply.to_string()]}]}));
    let store = MeetingStore::new(fixture.dir.join("Meetings"));
    let id = save(&store);
    // Give Speaker 1 (SpeakerId(0)) a real name; leave Speaker 2 (SpeakerId(1)) unnamed.
    let claim = store.claim(id).unwrap();
    let mut doc = claim.read().unwrap().unwrap();
    doc.speaker_names.insert(SpeakerId(0), "Alice".into());
    claim
        .save(&mut doc, Timestamp::from_unix(1_762_610_900))
        .unwrap();
    drop(claim);

    let mapper = mapper(&fixture, &store);
    assert!(mapper.map(open(&store, id)));
    wait(&fixture, "the map", || {
        state(&mapper) == MapState::Mapped(id)
    });

    let topics = store::read_topics(&store.folder(id));
    assert_eq!(topics.len(), 1);
    assert_eq!(topics[0].label, "Alice launch plan");
    assert_eq!(
        topics[0].summary.as_deref(),
        Some("Alice and Speaker 2 agreed on Thursday.")
    );
    let raw = fs::read_to_string(store.folder(id).join("topics.json")).unwrap();
    assert!(
        !raw.contains("{P"),
        "no raw {{Pn}} placeholder saved: {raw}"
    );
}
