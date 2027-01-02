//! The Live Map against a scripted model server: passages published as the
//! session publishes a meeting's transcript, the fake `llama-server` answering
//! `/v1/systemone` requests with scripted probability answers, and what the
//! map ends with, saves, edits and hands over.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test helpers")]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use attune_agents::live_map::view::{self, AgendaState};
use attune_agents::live_map::{LiveMap, LoopEdit, LoopStatus};
use attune_agents::meeting::{AgendaItem, MeetingSetup};
use attune_agents::{
    BuiltInModel, DecisionModel, LiveMapper, MapSnapshot, Model, ModelServer, Synthesis, Timing,
};
use attune_core::clock::{Clock, SystemClock};
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::meeting_types::MeetingType;
use attune_core::outcomes::{Brief, LeftOpen, LoopKind, OutcomeKind, Progress};
use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::time::StreamTime;
use attune_core::topics::{self, AgendaProgress, ClosedLoop, MapDetails, Visit};
use attune_core::transcript::{MeetingId, Passage, PassageId, SpeakerId, TurnId};
use serde_json::{Map, Value, json};
use support::Fixture;

const MODEL: DecisionModel = DecisionModel::H2OLightning4B;

/// The sales call's turns, one passage each, numbered from 1 as the
/// fixture's `t1`, `t2`, ...
fn sales_call() -> (Vec<Passage>, Vec<AgendaItem>) {
    let call: Value = serde_json::from_str(include_str!("fixtures/sales-call.json")).unwrap();
    let passages = call["turns"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(index, turn)| {
            let speaker: u32 = turn["speaker"].as_str().unwrap()["Speaker ".len()..]
                .parse()
                .unwrap();
            let id = TurnId(index as u64 + 1);
            Passage {
                id: PassageId(id),
                speaker: Some(SpeakerId(speaker - 1)),
                start: StreamTime::from_secs_f64(turn["start"].as_f64().unwrap()),
                end: StreamTime::from_secs_f64(turn["end"].as_f64().unwrap()),
                turns: vec![id],
                final_text: turn["text"].as_str().unwrap().into(),
                draft_text: String::new(),
            }
        })
        .collect();
    let drafts: Vec<(String, String)> = call["agenda"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["topic"].as_str().unwrap().into(),
                item["done_when"].as_str().unwrap_or("").into(),
            )
        })
        .collect();
    (passages, AgendaItem::agenda(&drafts))
}

fn passage(n: u64) -> PassageId {
    PassageId(TurnId(n))
}

/// Builds a `/v1/systemone` answer object for one passage.
fn step_reply(topic: &str, loop_kind: &str, closes: &str, agenda: &str, wrap_up: bool) -> Value {
    let mut loop_probs = Map::new();
    for k in ["none", "question", "disagreement", "parked"] {
        loop_probs.insert(k.into(), json!(if k == loop_kind { 0.85 } else { 0.05 }));
    }
    json!({
        "answers": {
            "topic": {"probabilities": {topic: 0.9, "none": 0.1}},
            "loop": {"probabilities": loop_probs},
            "closes": {"probabilities": {closes: 0.85, "none": if closes == "none" { 0.85 } else { 0.15 }}},
            "agenda": {"probabilities": {agenda: 0.85, "none": if agenda == "none" { 0.85 } else { 0.15 }}},
            "decision": {"noul": 0.05},
            "action": {"noul": 0.05},
            "wrap_up": {"noul": if wrap_up { 0.9 } else { 0.05 }},
        }
    })
}

/// Publishes the meeting as the session's owner thread does, with its
/// package made in a meetings folder of its own as the session makes it.
struct Meeting {
    session: session::Publisher,
    id: MeetingId,
    revision: u64,
    store: MeetingStore,
}

impl Meeting {
    fn new(fixture: &Fixture) -> Meeting {
        let store = MeetingStore::new(fixture.dir.join("Meetings"));
        let id = MeetingId::new();
        drop(
            store
                .create(id, Timestamp::from_unix(1_762_610_592), Language::English)
                .unwrap(),
        );
        Meeting {
            session: session::Publisher::new(),
            id,
            revision: 0,
            store,
        }
    }

    fn saved_topics(&self) -> Vec<topics::Topic> {
        store::read_topics(&self.store.folder(self.id))
    }

    fn publish(&mut self, phase: Phase, passages: &[Passage]) {
        self.publish_with_names(phase, passages, BTreeMap::new(), BTreeMap::new());
    }

    fn publish_with_names(
        &mut self,
        phase: Phase,
        passages: &[Passage],
        speaker_names: BTreeMap<SpeakerId, String>,
        speaker_name_confidence: BTreeMap<SpeakerId, u8>,
    ) {
        self.revision += 1;
        self.session.publish(SessionSnapshot {
            meeting: Some(self.id),
            phase,
            passages: Arc::from(passages.to_vec()),
            transcript_revision: self.revision,
            speaker_names: Arc::new(speaker_names),
            speaker_name_confidence: Arc::new(speaker_name_confidence),
            ..SessionSnapshot::default()
        });
    }
}

fn mapper(fixture: &Fixture, meeting: &Meeting) -> (Arc<ModelServer>, LiveMapper) {
    let server = Arc::new(ModelServer::new(fixture.settings()));
    // Hands each meeting over at Stop; its document never reaches the final
    // stage here, so nothing more is asked of the model.
    let synthesis = Synthesis::spawn(
        Arc::clone(&server),
        BuiltInModel::Gemma4_26B,
        meeting.store.clone(),
        attune_core::clock::system(),
    )
    .unwrap();
    let mapper = LiveMapper::spawn(
        &meeting.session,
        Model {
            server: Arc::clone(&server),
            timing: Timing::default(),
        },
        Some(meeting.store.clone()),
        Some(synthesis),
    )
    .unwrap();
    (server, mapper)
}

fn latest(mapper: &LiveMapper) -> Arc<MapSnapshot> {
    mapper.publisher().latest()
}

fn wait(fixture: &Fixture, what: &str, mut condition: impl FnMut() -> bool) {
    assert!(
        fixture.eventually(Duration::from_secs(20), &mut condition),
        "timed out waiting for {what}"
    );
}

#[test]
fn the_sales_call_ends_with_its_loops_and_agenda_as_the_model_answered() {
    let fixture = Fixture::new("live-map-sales-call");
    // Subset of 6 passages from the sales call:
    // p1 (t4): invoicing today, A1 discussed (no done-when -> Done)
    // p2 (t10): accounting sync, A2 discussed, opens L1 question
    //   + follow-up for A2 done_A2 = 0.05 (not done yet)
    // p3 (t11): accounting sync, closes L1, done_A2 = 0.90 -> A2 Done
    // p4 (t16): pricing, A3 discussed (done_A3 follow-up = 0.10 -> Discussed)
    // p5 (t22): Dutch VAT, opens L2 question (2 sentences -> loop_sentence follow-up)
    // p6 (t24): pilot, opens L3 parked + wrap_up (t29)
    let (all, agenda) = sales_call();
    let passages = vec![
        all[3].clone(),  // t4: invoicing (1 sentence)
        all[9].clone(),  // t10: Tallybook question (1 sentence)
        all[10].clone(), // t11: Tallybook answer
        all[15].clone(), // t16: pricing question
        all[21].clone(), // t22: Dutch VAT question
        all[28].clone(), // t29: wrap up
    ];
    let mut t11 = step_reply("T2", "none", "L1", "A2", false);
    t11["answers"]["done_A2"] = json!({"noul": 0.92});

    fixture.script(
        MODEL,
        json!({"replies": [
            // p1 (t4): new T1, A1 discussed
            step_reply("new", "none", "none", "A1", false),
            // p2 (t10, 2 sentences): new T2, A2 discussed, opens L1 question -> loop_sentence + done_A2 follow-up
            step_reply("new", "question", "none", "A2", false),
            json!({"answers": {
                "loop_sentence": {"probabilities": {"s2": 0.9, "s1": 0.1}},
                "done_A2": {"noul": 0.1},
            }}),
            // p3 (t11): T2, closes L1, A2 done
            t11,
            // p4 (t16): new T3, A3 discussed (A3 has done_when -> done_A3 follow-up)
            step_reply("new", "none", "none", "A3", false),
            json!({"answers": {"done_A3": {"noul": 0.1}}}),
            // p5 (t22, 2 sentences): new T4, opens L2 parked -> loop_sentence follow-up
            step_reply("new", "parked", "none", "none", false),
            json!({"answers": {"loop_sentence": {"probabilities": {"s1": 0.9, "s2": 0.1}}}}),
            // p6 (t29): T4, wrap_up
            step_reply("T4", "none", "none", "none", true),
            // Stop's finish(): model-chosen topic names
            json!({"answers": {
                "name_0": {"probabilities": {"c1": 0.9, "c2": 0.1}},
                "name_1": {"probabilities": {"c1": 0.9, "c2": 0.1}},
                "name_2": {"probabilities": {"c1": 0.9, "c2": 0.1}},
                "name_3": {"probabilities": {"c1": 0.9, "c2": 0.1}},
            }}),
        ]}),
    );

    let mut meeting = Meeting::new(&fixture);
    let (_server, mapper) = mapper(&fixture, &meeting);
    mapper.set_next(MeetingSetup {
        meeting_type: MeetingType::from_id("sales-call"),
        agenda: agenda.clone(),
        ..MeetingSetup::default()
    });

    meeting.publish(Phase::Preparing, &[]);
    wait(&fixture, "the meeting", || {
        latest(&mapper).meeting == Some(meeting.id)
    });
    assert_eq!(latest(&mapper).map.agenda.len(), 4);

    // First 3 passages settle (4th is newest).
    meeting.publish(Phase::Recording, &passages[..4]);
    wait(&fixture, "the first topics saved", || {
        meeting.saved_topics().len() == 2
            && latest(&mapper)
                .map
                .loops
                .first()
                .is_some_and(|l| l.status == LoopStatus::Closed)
    });

    // Finish the meeting.
    meeting.publish(Phase::Finalizing, &passages);
    let outcomes = || store::read_outcomes(&meeting.store.folder(meeting.id));
    wait(&fixture, "the hand-over", || outcomes().is_some());

    let snapshot = latest(&mapper);
    let map = &snapshot.map;
    assert!(snapshot.ended);
    assert_eq!(snapshot.failure, None);

    let loops: Vec<(&str, LoopStatus)> = map
        .loops
        .iter()
        .map(|l| (l.id.as_str(), l.status))
        .collect();
    assert_eq!(
        loops,
        [("L1", LoopStatus::Closed), ("L2", LoopStatus::Parked)]
    );
    assert_eq!(map.loops[0].closing, [passages[2].id]);
    assert_eq!(map.wrap_up, Some(passages[5].id));

    let states: Vec<AgendaState> = agenda
        .iter()
        .map(|item| view::agenda_state(item, map))
        .collect();
    assert_eq!(
        states,
        [
            AgendaState::Done,
            AgendaState::Done,
            AgendaState::Discussed,
            AgendaState::Open
        ],
        "A1 has no done-when, so discussing it is enough; A2 met done-when"
    );
    let flagged: Vec<bool> = agenda
        .iter()
        .map(|item| view::flagged(item, map, snapshot.ended))
        .collect();
    assert_eq!(flagged, [false, false, true, true]);

    let shown = view::topics(map, &passages);
    assert_eq!(shown.len(), 4);
    assert_eq!(meeting.saved_topics(), shown);

    let details = store::read_map_details(&meeting.store.folder(meeting.id));
    assert_eq!(details.closed_loops.len(), 1);
    assert_eq!(details.closed_loops[0].id, "L1");
    assert_eq!(details.closed_loops[0].closed, vec![passages[2].start]);
    assert_eq!(details.agenda.len(), 3);

    // Outcomes brief keeps L2 (unresolved), not L1 (closed).
    let pending = outcomes().unwrap();
    assert_eq!(pending.progress, Progress::Pending);
    assert_eq!(pending.brief.open_loops.len(), 1);
    assert_eq!(pending.brief.open_loops[0].id, "L2");
    assert_eq!(pending.brief.open_loops[0].kind, LoopKind::Parked);
    assert_eq!(pending.brief.open_loops[0].raised, vec![passages[4].start]);
}

#[test]
fn the_persons_loop_edits_show_at_once_bind_the_model_and_reach_the_outcomes() {
    let fixture = Fixture::new("live-map-loop-edits");
    let (all, _) = sales_call();
    // 4 single-sentence passages so no loop_sentence follow-up is triggered.
    let passages = vec![
        all[15].clone(), // p1 (t16): opens L1 question
        all[23].clone(), // p2 (t24): opens L2 parked
        all[14].clone(), // p3 (t15): model would try to close L1, but user edited it
        all[26].clone(), // p4 (t27): opens L3 question
    ];
    fixture.script(
        MODEL,
        json!({"replies": [
            step_reply("new", "question", "none", "none", false),
            step_reply("T1", "parked", "none", "none", false),
            // Even if the model returns L1 in closes, L1 is excluded from the prompt and ignored.
            step_reply("T1", "none", "L1", "none", false),
            step_reply("T1", "question", "none", "none", false),
            // Stop finish()
            json!({"answers": {"name_0": {"probabilities": {"c1": 0.9, "c2": 0.1}}}}),
        ]}),
    );
    let mut meeting = Meeting::new(&fixture);
    let (_server, mapper) = mapper(&fixture, &meeting);
    meeting.publish(Phase::Preparing, &[]);
    meeting.publish(Phase::Recording, &passages[..3]);
    wait(&fixture, "the first two loops", || {
        latest(&mapper).map.loops.len() == 2 && !latest(&mapper).updating
    });

    // Each edit is published as it is made, without waiting for the model.
    mapper.edit_loop(meeting.id, "L1", LoopEdit::ActionItem);
    mapper.edit_loop(meeting.id, "L2", LoopEdit::Remove);
    let shown = latest(&mapper);
    let loops: Vec<(&str, LoopStatus, Option<&str>, bool)> = shown
        .map
        .loops
        .iter()
        .map(|l| (l.id.as_str(), l.status, l.outcome.as_deref(), l.edited))
        .collect();
    assert_eq!(
        loops,
        [
            (
                "L1",
                LoopStatus::Closed,
                Some("Became an action item"),
                true
            ),
            ("L2", LoopStatus::Removed, None, true),
        ]
    );
    // Another meeting's edit, or a loop the map does not have, changes nothing.
    mapper.edit_loop(MeetingId::new(), "L1", LoopEdit::Reopen);
    mapper.edit_loop(meeting.id, "L9", LoopEdit::Close);
    assert_eq!(latest(&mapper).map, shown.map);

    meeting.publish(Phase::Recording, &passages);
    wait(&fixture, "p3 mapped", || {
        fixture.requests(MODEL).len() == 3 && !latest(&mapper).updating
    });
    // The edited loops are left out of OPEN ITEMS and `closes` on p3's request.
    let req3 = &fixture.requests(MODEL)[2];
    let state3 = req3["state"].as_str().unwrap();
    assert!(!state3.contains("OPEN ITEMS:"), "{state3}");
    assert!(req3["questions"].get("closes").is_none());
    assert_eq!(latest(&mapper).map.loops[0].status, LoopStatus::Closed);

    meeting.publish(Phase::Finalizing, &passages);
    let outcomes = || store::read_outcomes(&meeting.store.folder(meeting.id));
    wait(&fixture, "the hand-over", || outcomes().is_some());
    // Too late once the meeting has stopped.
    mapper.edit_loop(meeting.id, "L3", LoopEdit::Close);
    assert_eq!(latest(&mapper).map.loops[2].status, LoopStatus::Open);

    let brief = outcomes().unwrap().brief;
    let open: Vec<&str> = brief.open_loops.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(open, ["L3"]);
    assert_eq!(brief.kept.len(), 1);
    assert_eq!(brief.kept[0].kind, OutcomeKind::ActionItem);
    assert!(brief.kept[0].edited);
    assert_eq!(brief.kept[0].evidence, vec![passages[0].start]);
}

#[test]
fn without_the_model_the_map_says_why_and_catches_up_once_it_is_downloaded() {
    let fixture = Fixture::new("live-map-not-installed");
    let (passages, _) = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let (_server, mapper) = mapper(&fixture, &meeting);
    meeting.publish(Phase::Recording, &passages[..3]);
    wait(&fixture, "the failure", || {
        latest(&mapper).failure.is_some()
    });
    let snapshot = latest(&mapper);
    assert_eq!(
        snapshot.failure.as_deref(),
        Some("Download Attune Lightning 4B v3.2 before using the built-in model")
    );
    assert_eq!(snapshot.map, LiveMap::default());
    assert!(!snapshot.updating);

    fixture.script(
        MODEL,
        json!({"replies": [
            step_reply("new", "none", "none", "none", false),
            step_reply("T1", "none", "none", "none", false),
            step_reply("T1", "none", "none", "none", false),
        ]}),
    );
    meeting.publish(Phase::Recording, &passages[..4]);
    wait(&fixture, "the map catches up", || {
        latest(&mapper)
            .map
            .topics
            .first()
            .is_some_and(|t| t.passages.len() == 3)
    });
    let snapshot = latest(&mapper);
    assert_eq!(snapshot.failure, None);
    assert_eq!(
        snapshot.map.topics[0].passages,
        [passage(1), passage(2), passage(3)]
    );
    let requests = fixture.requests(MODEL);
    let state0 = requests[0]["state"].as_str().unwrap();
    assert!(
        state0.contains("[p1] Speaker 1: Thanks"),
        "the passages the failed attempt held go with the next requests: {state0}"
    );
}

#[test]
fn a_failed_reply_leaves_the_map_and_its_passages_go_again() {
    let fixture = Fixture::new("live-map-failed-reply");
    fixture.script(
        MODEL,
        json!({"replies": [
            {"status": 500, "message": "out of memory"},
            step_reply("new", "none", "none", "none", false),
            step_reply("T1", "none", "none", "none", false),
            step_reply("T1", "none", "none", "none", false),
        ]}),
    );
    let (passages, _) = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let (_server, mapper) = mapper(&fixture, &meeting);
    meeting.publish(Phase::Recording, &passages[..3]);
    wait(&fixture, "the failure", || {
        latest(&mapper).failure.is_some()
    });
    assert!(
        latest(&mapper)
            .failure
            .as_deref()
            .unwrap()
            .contains("out of memory")
    );
    assert!(latest(&mapper).map.topics.is_empty());

    meeting.publish(Phase::Recording, &passages[..4]);
    wait(&fixture, "the map", || {
        latest(&mapper)
            .map
            .topics
            .first()
            .is_some_and(|t| t.passages.len() == 3)
    });
    assert_eq!(latest(&mapper).failure, None);
    let requests = fixture.requests(MODEL);
    let state1 = requests[1]["state"].as_str().unwrap();
    assert!(state1.contains("[p1] Speaker 1: Thanks"), "{state1}");
}

#[test]
fn a_slow_model_never_holds_up_the_transcript() {
    let fixture = Fixture::new("live-map-slow");
    fixture.script(
        MODEL,
        json!({"replies": [{
            "answers": {
                "topic": {"probabilities": {"new": 0.9, "none": 0.1}},
                "loop": {"probabilities": {"none": 0.95}},
                "decision": {"noul": 0.05},
                "action": {"noul": 0.05},
                "wrap_up": {"noul": 0.05},
            },
            "delay_ms": 3000
        }]}),
    );
    let (passages, _) = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let (server, mapper) = mapper(&fixture, &meeting);
    meeting.publish(Phase::Recording, &passages[..3]);
    wait(&fixture, "the request", || latest(&mapper).updating);

    let clock = SystemClock;
    let started = clock.now();
    for count in 4..=30 {
        meeting.publish(Phase::Recording, &passages[..count]);
    }
    let took = clock.now() - started;
    assert!(
        took < Duration::from_millis(500),
        "27 publications took {took:?} while the model wrote"
    );
    assert!(latest(&mapper).updating, "the request was still running");
    assert_eq!(meeting.session.latest().passages.len(), 30);

    // Ensure the fake server actually launched, then verify dropping the
    // mapper and server stops every child before the test returns.
    wait(&fixture, "the fake server to start", || {
        !fixture.start_ports(MODEL).is_empty()
    });
    drop(mapper);
    drop(server);
    let ports = fixture.start_ports(MODEL);
    assert!(!ports.is_empty(), "expected at least one server start");
    for port in ports {
        assert!(
            !support::listening(port),
            "fake-llama-server is still listening on port {port} after drop"
        );
    }
}

#[test]
fn a_continued_meeting_is_mapped_from_where_it_was_saved() {
    let fixture = Fixture::new("live-map-continued");
    let (passages, _) = sales_call();
    // t14 (passages[13], 2 sentences) opens L1 (kept as L3) -> loop_sentence follow-up
    // t15 (passages[14], 1 sentence) opens L2 (kept as L4) + A1 discussed (no done-when -> no follow-up)
    // t16 (passages[15], 1 sentence) closes L2
    // finish(): point_0
    fixture.script(
        MODEL,
        json!({"replies": [
            step_reply("new", "question", "none", "none", false),
            json!({"answers": {"loop_sentence": {"probabilities": {"s1": 0.9, "s2": 0.1}}}}),
            step_reply("T1", "question", "none", "A1", false),
            step_reply("T1", "none", "L2", "none", false),
            json!({"answers": {"name_0": {"probabilities": {"c1": 0.9, "c2": 0.1}}}}),
        ]}),
    );
    let mut meeting = Meeting::new(&fixture);
    let earlier_topic = topics::Topic {
        label: "Introductions".into(),
        summary: Some("Who is who.".into()),
        visits: vec![Visit {
            start: passages[0].start,
            end: passages[12].end,
        }],
    };
    let earlier_closed = ClosedLoop {
        id: "L2".into(),
        kind: LoopKind::Question,
        text: "Who pays for the pilot?".into(),
        raised: vec![passages[5].start],
        outcome: Some("They do".into()),
        closed: vec![passages[6].start],
        by_person: false,
    };
    let earlier_details = MapDetails {
        closed_loops: vec![earlier_closed.clone()],
        themes: vec![],
        agenda: vec![AgendaProgress {
            id: "A1".into(),
            discussed: vec![passages[2].start],
            done: vec![],
        }],
    };
    meeting
        .store
        .save_topics(
            meeting.id,
            std::slice::from_ref(&earlier_topic),
            &earlier_details,
        )
        .unwrap();
    let earlier_loop = LeftOpen {
        id: "L1".into(),
        kind: LoopKind::Question,
        text: "Who signs the contract?".into(),
        raised: vec![passages[4].start],
    };
    meeting
        .store
        .save_outcomes(
            meeting.id,
            &attune_core::outcomes::MeetingOutcomes {
                brief: Brief {
                    swift_package: None,
                    unmapped: false,
                    meeting_type: MeetingType::from_id("sales-call"),
                    agenda: vec!["Pricing".into()],
                    open_loops: vec![earlier_loop.clone()],
                    kept: Vec::new(),
                    prior_identities: Vec::new(),
                    summary_format: Default::default(),
                },
                progress: Progress::Pending,
                summaries: Vec::new(),
            },
        )
        .unwrap();
    meeting.publish(Phase::Saved, &passages[..13]);
    let (_server, mapper) = mapper(&fixture, &meeting);
    mapper.set_next(MeetingSetup {
        meeting_type: MeetingType::from_id("sales-call"),
        agenda: AgendaItem::agenda(&[("Pricing", "")]),
        ..MeetingSetup::default()
    });
    meeting.publish(Phase::Preparing, &passages[..13]);
    wait(&fixture, "the continued meeting", || {
        latest(&mapper).earlier_topics == [earlier_topic.clone()]
    });

    meeting.publish(Phase::Recording, &passages[..16]);
    wait(&fixture, "the new passages mapped", || {
        latest(&mapper).map.loops.len() == 2 && !latest(&mapper).updating
    });
    let requests = fixture.requests(MODEL);
    let state0 = requests[0]["state"].as_str().unwrap();
    assert!(
        state0.contains("My worry is timing") && !state0.contains("Thanks for making time"),
        "saved passages are not asked about: {state0}"
    );
    wait(&fixture, "the topics saved", || {
        meeting.saved_topics().len() == 2
    });
    assert_eq!(meeting.saved_topics()[0].label, "Introductions");

    meeting.publish(Phase::Finalizing, &passages[..16]);
    let brief = || {
        store::read_outcomes(&meeting.store.folder(meeting.id))
            .map(|o| o.brief)
            .filter(|b| b.open_loops.len() == 2)
    };
    wait(&fixture, "the hand-over", || brief().is_some());
    let brief = brief().unwrap();
    let loop_ids: Vec<&str> = brief.open_loops.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(
        loop_ids,
        ["L1", "L3"],
        "earlier open loop stays L1; new open loop numbered after every kept loop (L1, L2)"
    );
    assert_eq!(brief.agenda, ["Pricing"]);

    let details = store::read_map_details(&meeting.store.folder(meeting.id));
    assert_eq!(details.closed_loops.len(), 2);
    assert_eq!(details.closed_loops[0], earlier_closed);
    assert_eq!(details.closed_loops[1].id, "L4");
    assert_eq!(details.closed_loops[1].closed, vec![passages[15].start]);
    assert_eq!(
        details.agenda,
        [AgendaProgress {
            id: "A1".into(),
            discussed: vec![passages[2].start, passages[14].start],
            done: vec![],
        }]
    );
}

#[test]
fn with_the_live_map_off_nothing_is_asked_and_the_meeting_is_still_handed_over() {
    let fixture = Fixture::new("live-map-off");
    fixture.script(MODEL, json!({"replies": []}));
    let (passages, _) = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let (_server, mapper) = mapper(&fixture, &meeting);
    mapper.set_next(MeetingSetup {
        meeting_type: MeetingType::from_id("sales-call"),
        live_map: false,
        ..MeetingSetup::default()
    });
    meeting.publish(Phase::Preparing, &[]);
    meeting.publish(Phase::Recording, &passages[..20]);
    meeting.publish(Phase::Finalizing, &passages);
    let outcomes = || store::read_outcomes(&meeting.store.folder(meeting.id));
    wait(&fixture, "the hand-over", || outcomes().is_some());
    assert_eq!(
        outcomes().unwrap().brief.meeting_type,
        MeetingType::from_id("sales-call")
    );
    assert!(fixture.requests(MODEL).is_empty(), "nothing asked");
    assert!(latest(&mapper).map.topics.is_empty());
    assert!(meeting.saved_topics().is_empty());
}

#[test]
fn a_meeting_of_an_own_type_is_handed_over_with_the_type_whole() {
    let fixture = Fixture::new("live-map-own-type");
    fixture.script(MODEL, json!({"replies": []}));
    let (passages, _) = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let (_server, mapper) = mapper(&fixture, &meeting);
    let mut own = MeetingType::from_id("sales-call").duplicate();
    own.name = "Renewal call".into();
    own.summary_sections = vec!["Renewal".into()];
    mapper.set_next(MeetingSetup {
        meeting_type: own.clone(),
        live_map: false,
        ..MeetingSetup::default()
    });
    meeting.publish(Phase::Preparing, &[]);
    meeting.publish(Phase::Recording, &passages[..20]);
    meeting.publish(Phase::Finalizing, &passages);
    let folder = meeting.store.folder(meeting.id);
    wait(&fixture, "the hand-over", || {
        store::read_outcomes(&folder).is_some()
    });
    assert_eq!(
        store::read_outcomes(&folder).unwrap().brief.meeting_type,
        own
    );
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(folder.join("outcomes.json")).unwrap()).unwrap();
    assert_eq!(file["brief"]["meeting_type"]["name"], "Renewal call");
    assert_eq!(
        file["brief"]["meeting_type"]["summary_sections"],
        serde_json::json!(["Renewal"])
    );
}

#[test]
fn live_mapper_passes_only_confirmed_speaker_names_to_owner_without_reasking() {
    let fixture = Fixture::new("live-map-confirmed-speaker-names");
    let action_reply = |topic: &str| {
        json!({
            "answers": {
                "topic": {"probabilities": {topic: 0.9, "none": 0.1}},
                "loop": {"probabilities": {"none": 0.9, "question": 0.05, "disagreement": 0.03, "parked": 0.02}},
                "decision": {"noul": 0.05},
                "action": {"noul": 0.95},
                "wrap_up": {"noul": 0.01},
            }
        })
    };
    let owner_reply = |pick: &str| {
        json!({
            "answers": {
                "owner": {"probabilities": {pick: 0.95, "nobody": 0.05}}
            }
        })
    };
    fixture.script(
        MODEL,
        json!({
            "replies": [
                // p1 main + owner follow-up (auto-detected name only -> unnamed criteria)
                action_reply("new"),
                owner_reply("S1"),
                // p2 main + owner follow-up (confirmed names -> named criteria)
                action_reply("T1"),
                owner_reply("S2"),
            ]
        }),
    );

    let passages = vec![
        Passage {
            id: passage(1),
            speaker: Some(SpeakerId(0)),
            start: StreamTime::from_secs_f64(2.0),
            end: StreamTime::from_secs_f64(8.0),
            turns: vec![TurnId(1)],
            final_text: "I will send the draft pricing spreadsheet this afternoon.".into(),
            draft_text: String::new(),
        },
        Passage {
            id: passage(2),
            speaker: Some(SpeakerId(1)),
            start: StreamTime::from_secs_f64(10.0),
            end: StreamTime::from_secs_f64(16.0),
            turns: vec![TurnId(2)],
            final_text: "Marcus, can you email the revised contract by Friday?".into(),
            draft_text: String::new(),
        },
        Passage {
            id: passage(3),
            speaker: Some(SpeakerId(0)),
            start: StreamTime::from_secs_f64(18.0),
            end: StreamTime::from_secs_f64(20.0),
            turns: vec![TurnId(3)],
            final_text: "Still talking about the timeline.".into(),
            draft_text: String::new(),
        },
    ];

    let mut meeting = Meeting::new(&fixture);
    let (_server, mapper) = mapper(&fixture, &meeting);
    meeting.publish(Phase::Preparing, &[]);

    // Publish p1 settled (p2 is trailing/unsettled) with an UNCONFIRMED auto-detected
    // name on Speaker 1 (present in speaker_name_confidence).
    let auto_names = BTreeMap::from([(SpeakerId(0), "Marcus".into())]);
    let auto_conf = BTreeMap::from([(SpeakerId(0), 92)]);
    meeting.publish_with_names(Phase::Recording, &passages[..2], auto_names, auto_conf);
    wait(&fixture, "p1 mapped", || {
        latest(&mapper).last_mapped == Some(passage(1))
    });

    // Confirm Speaker 1 = Marcus and Speaker 2 = Elena (absent from speaker_name_confidence).
    // p1 is already mapped, so confirming names must NOT re-ask p1.
    let confirmed_names = BTreeMap::from([
        (SpeakerId(0), "Marcus".into()),
        (SpeakerId(1), "Elena".into()),
    ]);
    meeting.publish_with_names(
        Phase::Recording,
        &passages[..2],
        confirmed_names.clone(),
        BTreeMap::new(),
    );

    // Now settle p2 by publishing p3 as trailing.
    meeting.publish_with_names(
        Phase::Recording,
        &passages,
        confirmed_names,
        BTreeMap::new(),
    );
    wait(&fixture, "p2 mapped", || {
        latest(&mapper).last_mapped == Some(passage(2))
    });

    let reqs = fixture.requests(MODEL);
    assert_eq!(
        reqs.len(),
        4,
        "expected exactly 2 main + 2 owner follow-up requests (no re-ask of p1): {reqs:#?}"
    );

    // p1 owner follow-up saw NO auto-detected name (unconfirmed).
    assert_eq!(reqs[1]["questions"]["owner"]["criteria"]["S1"], "Speaker 1");
    assert_eq!(reqs[0]["state"], reqs[1]["state"]);

    // p2 state still uses default speaker labels (zero KV prefix churn), while
    // p2 owner follow-up includes confirmed names.
    assert!(
        reqs[2]["state"]
            .as_str()
            .unwrap()
            .contains("[p2] Speaker 2:")
    );
    assert_eq!(reqs[2]["state"], reqs[3]["state"]);
    assert_eq!(
        reqs[3]["questions"]["owner"]["criteria"]["S1"],
        "Marcus (Speaker 1)"
    );
    assert_eq!(
        reqs[3]["questions"]["owner"]["criteria"]["S2"],
        "Elena (Speaker 2)"
    );
}
