//! The alerts against a scripted model server: the synthetic sales call
//! (`tests/fixtures/sales-call.json`) published as the session publishes a
//! meeting's transcript, the fake `llama-server` answering each `/v1/systemone`
//! request with `noul` probabilities, and what is raised, saved and asked.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test helpers")]

mod support;

use std::sync::Arc;
use std::time::Duration;

use attune_agents::meeting::MeetingSetup;
use attune_agents::{AlertSnapshot, Alerts, DecisionModel, ModelServer};
use attune_core::alerts::{Alert, Level, MeetingAlerts, Rule};
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::meeting_types::MeetingType;
use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, Passage, PassageId, SpeakerId, TurnId};
use serde_json::{Map, Value, json};
use support::Fixture;

const MODEL: DecisionModel = DecisionModel::H2OLightning4B;
const PRICE: &str = "the prospect asks about price, a discount or contract terms";
const SOMEONE_ELSE: &str = "the prospect says they need to involve someone else to decide";

/// The sales call's own rules: price or terms, and someone else decides.
fn sales_rules() -> [Rule; 2] {
    let rules = MeetingType::from_id("sales-call").alert_rules;
    assert_eq!(
        (rules[0].when.as_str(), rules[1].when.as_str()),
        (PRICE, SOMEONE_ELSE)
    );
    [rules[0].clone(), rules[1].clone()]
}

/// The sales call's turns, one passage each, `t1` as passage 1.
fn sales_call() -> Vec<Passage> {
    let call: Value = serde_json::from_str(include_str!("fixtures/sales-call.json")).unwrap();
    call["turns"]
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
        .collect()
}

/// A `/v1/systemone` reply answering `answers` in order (`q1` first) at 0.78
/// for `true` and 0.05 for `false` (above Normal 0.75 and More 0.5, below
/// Fewer 0.9).
fn answer(answers: &[bool]) -> Value {
    let mut map = Map::new();
    for (index, yes) in answers.iter().enumerate() {
        let p = if *yes { 0.78 } else { 0.05 };
        map.insert(format!("q{}", index + 1), json!({"noul": p}));
    }
    json!({"answers": map, "input_tokens": 200})
}

/// Publishes the meeting as the session's owner thread does, with its
/// package made as the session makes it.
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

    fn publish(&mut self, phase: Phase, passages: &[Passage]) {
        self.revision += 1;
        self.session.publish(SessionSnapshot {
            meeting: Some(self.id),
            phase,
            passages: Arc::from(passages.to_vec()),
            transcript_revision: self.revision,
            ..SessionSnapshot::default()
        });
    }
}

/// Watches `meeting` with its type's rules.
fn watch(fixture: &Fixture, meeting: &Meeting, meeting_type: MeetingType) -> Alerts {
    let rules = meeting_type.alert_rules.clone();
    watch_with(fixture, meeting, meeting_type, rules)
}

fn watch_with(
    fixture: &Fixture,
    meeting: &Meeting,
    meeting_type: MeetingType,
    alert_rules: Vec<Rule>,
) -> Alerts {
    let server = Arc::new(ModelServer::new(fixture.settings()));
    let alerts = Alerts::spawn(&meeting.session, server, Some(meeting.store.clone())).unwrap();
    alerts.set_next(MeetingSetup {
        meeting_type,
        agenda: Vec::new(),
        alert_rules,
        ..MeetingSetup::default()
    });
    alerts
}

fn latest(alerts: &Alerts) -> Arc<AlertSnapshot> {
    alerts.publisher().latest()
}

fn wait(fixture: &Fixture, what: &str, mut condition: impl FnMut() -> bool) {
    assert!(
        fixture.eventually(Duration::from_secs(20), &mut condition),
        "timed out waiting for {what}"
    );
}

/// A `/v1/systemone` request's state and its questions map.
fn asked(request: &Value) -> (String, Map<String, Value>) {
    let state = request["state"].as_str().unwrap().to_string();
    let questions = request["questions"].as_object().unwrap().clone();
    (state, questions)
}

fn at(seconds: f64) -> StreamTime {
    StreamTime::from_secs_f64(seconds)
}

#[test]
fn alerts_raise_a_sales_calls_conditions_at_the_passages_that_met_them() {
    let fixture = Fixture::new("alerts-sales-call");
    // One request per settled passage (30 passages total), 2 rules each:
    // t16 (index 15) meets price, t20 (index 19) meets someone_else.
    let mut replies: Vec<Value> = (0..30).map(|_| answer(&[false, false])).collect();
    replies[15] = answer(&[true, false]);
    replies[19] = answer(&[false, true]);
    fixture.script(MODEL, json!({"replies": replies}));
    let passages = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let alerts = watch(&fixture, &meeting, MeetingType::from_id("sales-call"));

    meeting.publish(Phase::Preparing, &[]);
    wait(&fixture, "the meeting", || {
        latest(&alerts).meeting == Some(meeting.id)
    });
    // The 16th passage is the newest, which may still grow: 15 settle.
    meeting.publish(Phase::Recording, &passages[..16]);
    wait(&fixture, "the first 15 requests", || {
        fixture.requests(MODEL).len() == 15
    });
    meeting.publish(Phase::Recording, &passages[..17]);
    wait(&fixture, "the price alert", || {
        latest(&alerts).alerts.len() == 1
    });
    meeting.publish(Phase::Recording, &passages[..21]);
    wait(&fixture, "the sign-off alert", || {
        latest(&alerts).alerts.len() == 2
    });
    meeting.publish(Phase::Saved, &passages);
    wait(&fixture, "Stop's requests", || {
        fixture.requests(MODEL).len() == 30
    });

    let [price, someone_else] = sales_rules();
    let expected = [
        Alert::of(&price, at(119.4)),
        Alert::of(&someone_else, at(145.8)),
    ];
    assert_eq!(
        (expected[0].title(), expected[1].title()),
        ("Price or terms", "Someone else decides"),
        "each names its rule"
    );
    wait(&fixture, "every alert", || {
        latest(&alerts).alerts == expected
    });
    assert_eq!(
        store::read_alerts(&meeting.store.folder(meeting.id)),
        MeetingAlerts {
            rules: vec![price, someone_else],
            alerts: expected.to_vec(),
        },
        "the package keeps them, and the rules they ran with"
    );

    let requests = fixture.requests(MODEL);
    assert_eq!(requests.len(), 30, "one request per passage, none dropped");
    // The first passage has no preceding context.
    let (state0, _) = asked(&requests[0]);
    assert!(
        state0.starts_with("NEW PASSAGE:\nSpeaker 1: Thanks for making time"),
        "{state0}"
    );
    assert!(!state0.contains("PRECEDING CONTEXT"), "{state0}");
    // t16 (index 15) shows only the 2 preceding lines (t14, t15) as context,
    // not 12 passages, and puts t16's text inline in each rule question.
    let (state15, questions15) = asked(&requests[15]);
    assert!(state15.contains("PRECEDING CONTEXT"), "{state15}");
    assert!(
        state15.contains("My worry is timing"),
        "t14 in context: {state15}"
    );
    assert!(
        state15.contains("Setup is usually a day"),
        "t15 in context: {state15}"
    );
    assert!(
        !state15.contains("Let me show you the reminders"),
        "t13 outside 2-line context: {state15}"
    );
    assert!(
        state15.contains("NEW PASSAGE:\nSpeaker 2: What does it cost for a company our size?"),
        "{state15}"
    );
    assert_eq!(questions15.len(), 2);
    assert_eq!(questions15["q1"]["type"], "noul");
    let q1 = questions15["q1"]["instructions"].as_str().unwrap();
    let q2 = questions15["q2"]["instructions"].as_str().unwrap();
    assert!(
        q1.contains("Speaker 2: What does it cost for a company our size?"),
        "{q1}"
    );
    assert!(q1.contains(PRICE), "{q1}");
    assert!(
        q2.contains("Speaker 2: What does it cost for a company our size?"),
        "{q2}"
    );
    assert!(q2.contains(SOMEONE_ELSE), "{q2}");
}

#[test]
fn alerts_ask_again_about_passages_a_failed_request_left() {
    let fixture = Fixture::new("alerts-failure");
    fixture.script(
        MODEL,
        json!({"replies": [
            {"status": 500, "message": "the model fell over"},
            // t14, then t15 once t15 settles: yes to t15's first question.
            answer(&[false, false]),
            answer(&[true, false]),
        ]}),
    );
    // From t14 on: the call is already under way.
    let passages = &sales_call()[13..17];
    let mut meeting = Meeting::new(&fixture);
    let alerts = watch(&fixture, &meeting, MeetingType::from_id("sales-call"));
    meeting.publish(Phase::Recording, &passages[..2]);
    wait(&fixture, "the failed request", || {
        fixture.requests(MODEL).len() == 1
    });
    // Nothing new settles: nothing is asked again.
    meeting.publish(Phase::Recording, &passages[..2]);
    meeting.publish(Phase::Recording, &passages[..3]);
    wait(&fixture, "the alert", || latest(&alerts).alerts.len() == 1);
    let requests = fixture.requests(MODEL);
    assert_eq!(requests.len(), 3);
    let (state1, questions1) = asked(&requests[1]);
    assert_eq!(questions1.len(), 2, "t14 retried, both conditions");
    assert!(state1.contains("Speaker 3: My worry is timing"), "{state1}");
    let (state2, questions2) = asked(&requests[2]);
    assert_eq!(questions2.len(), 2, "t15 next, both conditions");
    assert!(
        state2.contains("Speaker 3: My worry is timing"),
        "t14 in context: {state2}"
    );
    assert!(
        state2.contains("NEW PASSAGE:\nSpeaker 1: Setup is usually a day"),
        "{state2}"
    );
    assert_eq!(
        latest(&alerts).alerts[..],
        [Alert::of(&sales_rules()[0], at(113.7))],
    );
}

#[test]
fn alerts_ask_nothing_of_a_type_without_conditions() {
    let fixture = Fixture::new("alerts-general");
    fixture.script(MODEL, json!({"replies": [answer(&[true, true])]}));
    let passages = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let alerts = watch(&fixture, &meeting, MeetingType::general());
    meeting.publish(Phase::Recording, &passages[..10]);
    meeting.publish(Phase::Saved, &passages);
    wait(&fixture, "the meeting", || {
        latest(&alerts).meeting == Some(meeting.id)
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(fixture.requests(MODEL).is_empty());
    assert!(latest(&alerts).alerts.is_empty());
    assert_eq!(
        store::read_alerts(&meeting.store.folder(meeting.id)),
        MeetingAlerts::default(),
        "no rules: no alerts.json"
    );
}

#[test]
fn alerts_of_a_continued_meeting_keep_its_saved_ones_and_ask_only_about_new_passages() {
    let fixture = Fixture::new("alerts-continued");
    fixture.script(MODEL, json!({"replies": [answer(&[true, false])]}));
    let passages = sales_call();
    let mut meeting = Meeting::new(&fixture);
    let [price, someone_else] = sales_rules();
    let saved = Alert::of(&someone_else, passages[3].start);
    meeting
        .store
        .save_alerts(
            meeting.id,
            &MeetingAlerts {
                rules: vec![price.clone(), someone_else],
                alerts: vec![saved.clone()],
            },
        )
        .unwrap();
    meeting.publish(Phase::Saved, &passages[..15]);
    let alerts = watch(&fixture, &meeting, MeetingType::from_id("sales-call"));
    // Continued: the session publishes it Preparing with its saved passages.
    meeting.publish(Phase::Preparing, &passages[..15]);
    wait(&fixture, "the continued meeting", || {
        latest(&alerts).alerts == [saved.clone()]
    });
    // t16 settles once t17 follows it.
    meeting.publish(Phase::Recording, &passages[..17]);
    wait(&fixture, "the new alert", || {
        latest(&alerts).alerts.len() == 2
    });
    let requests = fixture.requests(MODEL);
    assert_eq!(requests.len(), 1);
    let (_, questions) = asked(&requests[0]);
    assert_eq!(
        questions.len(),
        2,
        "one passage, two conditions: {questions:?}"
    );
    assert_eq!(
        latest(&alerts).alerts[1],
        Alert::of(&price, passages[15].start)
    );
    assert_eq!(
        store::read_alerts(&meeting.store.folder(meeting.id))
            .alerts
            .len(),
        2,
        "both kept"
    );
}

#[test]
fn alerts_ask_again_about_a_passage_whose_words_changed_after_it_settled() {
    let fixture = Fixture::new("alerts-revised");
    fixture.script(
        MODEL,
        json!({"replies": [
            // t14 and t15 settle: no.
            answer(&[false, false]),
            answer(&[false, false]),
            // t15 revised (asks the price), then t16 settled (no).
            answer(&[true, false]),
            answer(&[false, false]),
        ]}),
    );
    let passages = &sales_call()[13..17];
    let mut meeting = Meeting::new(&fixture);
    let alerts = watch(&fixture, &meeting, MeetingType::from_id("sales-call"));
    meeting.publish(Phase::Recording, &passages[..3]);
    wait(&fixture, "the first two requests", || {
        fixture.requests(MODEL).len() == 2
    });
    // Live recognition rewrites t15 after it settled.
    let mut revised = passages.to_vec();
    revised[1].final_text =
        "Setup is a day with our onboarding team. And what would the price be?".into();
    meeting.publish(Phase::Recording, &revised);
    wait(&fixture, "the alert", || {
        latest(&alerts).alerts.len() == 1 && fixture.requests(MODEL).len() == 4
    });

    let requests = fixture.requests(MODEL);
    assert_eq!(requests.len(), 4);
    let (state, questions) = asked(&requests[2]);
    assert_eq!(
        questions.len(),
        2,
        "the revised t15, not t14: {questions:?}"
    );
    assert!(state.contains(
        "NEW PASSAGE:\nSpeaker 1: Setup is a day with our onboarding team. And what would the price be?"
    ));
    let q1 = questions["q1"]["instructions"].as_str().unwrap();
    assert!(
        q1.contains("Setup is a day with our onboarding team. And what would the price be?"),
        "{q1}"
    );
    assert_eq!(
        latest(&alerts).alerts[..],
        [Alert::of(&sales_rules()[0], passages[1].start)]
    );
}

#[test]
fn alerts_run_the_persons_rules_beside_the_types_each_at_its_level() {
    let fixture = Fixture::new("alerts-own-rules");
    // t14 and t15 settle, three rules each: 0.78 on every question.
    fixture.script(
        MODEL,
        json!({"replies": [answer(&[true; 3]), answer(&[true; 3])]}),
    );
    let passages = &sales_call()[13..16];
    let mut meeting = Meeting::new(&fixture);
    let [price, _] = sales_rules();
    let fewer = Rule::new(
        "Follow-up promised",
        "someone says they will check something and come back",
        Level::Fewer,
    );
    let more = Rule::new(
        "Deadline",
        "someone names a deadline or a date",
        Level::More,
    );
    let rules = vec![price.clone(), fewer.clone(), more.clone()];
    let alerts = watch_with(
        &fixture,
        &meeting,
        MeetingType::from_id("sales-call"),
        rules.clone(),
    );

    // The meeting keeps the rules it runs with as it starts, before any
    // alert.
    meeting.publish(Phase::Preparing, &[]);
    wait(&fixture, "the rules kept", || {
        store::read_alerts(&meeting.store.folder(meeting.id)).rules == rules
    });
    meeting.publish(Phase::Recording, passages);
    wait(&fixture, "the alerts", || latest(&alerts).alerts.len() == 4);
    let (_, questions) = asked(&fixture.requests(MODEL)[0]);
    assert_eq!(questions.len(), 3, "one passage, three rules");
    let q2 = questions["q2"]["instructions"].as_str().unwrap();
    assert!(
        q2.contains("someone says they will check something and come back"),
        "{q2}"
    );
    // 0.78 is above Normal's and More's thresholds, not Fewer's.
    let found = latest(&alerts);
    let raised: Vec<(&str, StreamTime)> = found.alerts.iter().map(|a| (a.title(), a.at)).collect();
    assert_eq!(
        raised,
        [
            ("Price or terms", passages[0].start),
            ("Deadline", passages[0].start),
            ("Price or terms", passages[1].start),
            ("Deadline", passages[1].start),
        ]
    );
    let kept = store::read_alerts(&meeting.store.folder(meeting.id));
    assert_eq!(kept.rules, rules, "Fewer's rule ran too");
    assert_eq!(kept.alerts, latest(&alerts).alerts);
}

#[test]
fn alerts_ask_a_persons_rule_without_its_alert_me_when() {
    let fixture = Fixture::new("alerts-lead-in");
    // t14 and t15 settle, two rules each: "true" to t15's first.
    fixture.script(
        MODEL,
        json!({"replies": [answer(&[false, false]), answer(&[true, false])]}),
    );
    let passages = &sales_call()[13..16];
    let mut meeting = Meeting::new(&fixture);
    // As people write them under the Settings field's "Alert me when…":
    // the lead-in typed out, once with a typo.
    let typo = Rule::new(
        "Ledgerline",
        "alert me whe someone mentions Ledgerline",
        Level::More,
    );
    let placeholder = Rule::new(
        "Budget",
        "Alert me when… the budget comes up",
        Level::Normal,
    );
    let rules = vec![typo.clone(), placeholder.clone()];
    let alerts = watch_with(&fixture, &meeting, MeetingType::general(), rules.clone());
    meeting.publish(Phase::Recording, passages);
    wait(&fixture, "the alert", || latest(&alerts).alerts.len() == 1);

    let (_, questions) = asked(&fixture.requests(MODEL)[0]);
    assert_eq!(questions.len(), 2, "one passage, two rules");
    let q1 = questions["q1"]["instructions"].as_str().unwrap();
    let q2 = questions["q2"]["instructions"].as_str().unwrap();
    assert!(q1.contains("someone mentions Ledgerline"), "{q1}");
    assert!(q2.contains("the budget comes up"), "{q2}");
    let all = serde_json::to_string(&questions).unwrap();
    assert!(!all.to_lowercase().contains("alert me"), "{all}");
    // The alert names the rule as the person wrote it.
    assert_eq!(
        latest(&alerts).alerts[..],
        [Alert::of(&typo, passages[1].start)]
    );
    assert_eq!(
        store::read_alerts(&meeting.store.folder(meeting.id)).rules,
        rules
    );
}
