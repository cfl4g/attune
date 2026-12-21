//! Alert rules on the new-meeting card, by scripted input: the type's
//! rules and the person's own that are on, one turned off for the next
//! meeting only, and the rules the meeting starts with kept in its package
//! by the alerts' thread.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use attune_agents::{Alerts, ModelServer, ServerSettings};
use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::rules::OwnRules;
use attune_app::screen::{SIZE, Ui, keys};
use attune_app::settings::OwnRule;
use attune_core::alerts::{Level, Rule};
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::session::{Command, Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::transcript::MeetingId;
use common::{click, settle, text_of, with_poll};
use rune::Runtime;

fn own(name: &str, when: &str, on: bool) -> OwnRule {
    OwnRule {
        rule: Rule::new(name, when, Level::Normal),
        on,
    }
}

/// The names of the rules the card shows, in order.
fn card_rules(rt: &Runtime<Ui>) -> Vec<String> {
    (0..)
        .map_while(|n| text_of(rt, &format!("{}-name-{n}", keys::SETUP_ALERTS)))
        .collect()
}

fn names(rules: &[Rule]) -> Vec<&str> {
    rules.iter().map(|rule| rule.name.as_str()).collect()
}

#[test]
fn rules_on_the_card_are_the_types_and_the_persons_and_one_turned_off_skips_one_meeting() {
    let folder = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(folder.path().join("Meetings"));
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    // Nothing is asked of the model: no passage arrives.
    let server = Arc::new(ModelServer::new(ServerSettings::new(
        PathBuf::from("/nonexistent/llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: folder.path().to_path_buf(),
        }),
        folder.path().join("llama-server.log"),
    )));
    let alerts = Alerts::spawn(&publisher, server, Some(store.clone())).unwrap();
    let rules = OwnRules::new(vec![
        own(
            "Follow-up promised",
            "someone says they will check something and come back",
            true,
        ),
        own("Competitor", "a competitor comes up", false),
    ]);
    let ui = Ui::new(session, Meters::new())
        .with_alerts(alerts)
        .with_alert_rules(rules.clone());
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    // The alerts fold under More, which says how many run.
    assert!(card_rules(&rt).is_empty());
    assert_eq!(
        text_of(&rt, keys::SETUP_MORE_SUMMARY).as_deref(),
        Some("Live Map on · 1 alert")
    );
    click(&mut rt, keys::SETUP_MORE);

    // General has no rules of its own: only the person's that is on.
    assert_eq!(card_rules(&rt), ["Follow-up promised"]);
    click(&mut rt, "setup-type-button");
    click(&mut rt, "setup-type-item3");
    assert_eq!(
        card_rules(&rt),
        [
            "Price or terms",
            "Someone else decides",
            "Follow-up promised"
        ],
        "the sales call's, then the person's own"
    );

    // A rule turned on in Settings shows on the card at once.
    rules.set(vec![
        own(
            "Follow-up promised",
            "someone says they will check something and come back",
            true,
        ),
        own("Competitor", "a competitor comes up", true),
    ]);
    settle(&mut rt);
    assert_eq!(
        card_rules(&rt),
        [
            "Price or terms",
            "Someone else decides",
            "Follow-up promised",
            "Competitor"
        ]
    );

    // Price or terms off for this meeting.
    click(&mut rt, &format!("{}-switch-0", keys::SETUP_ALERTS));
    assert_eq!(
        names(&rt.state.next_setup().alert_rules),
        ["Someone else decides", "Follow-up promised", "Competitor"]
    );
    assert_eq!(card_rules(&rt).len(), 4, "still shown, switched off");

    let (x, y) = rt.find(keys::EMPTY).unwrap();
    rt.wheel(x, y, -300.0);
    settle(&mut rt);
    click(&mut rt, keys::SETUP_RECORD);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Start)
    );
    // The session makes the meeting's package and starts it.
    let meeting = MeetingId::new();
    drop(
        store
            .create(
                meeting,
                Timestamp::from_unix(1_762_610_592),
                Language::English,
            )
            .unwrap(),
    );
    publisher.publish(SessionSnapshot {
        meeting: Some(meeting),
        phase: Phase::Preparing,
        ..SessionSnapshot::default()
    });
    let mut kept = Vec::new();
    for _ in 0..200 {
        settle(&mut rt);
        kept = store::read_alerts(&store.folder(meeting)).rules;
        if !kept.is_empty() {
            break;
        }
    }
    assert_eq!(
        names(&kept),
        ["Someone else decides", "Follow-up promised", "Competitor"],
        "the meeting keeps the rules it runs with"
    );
    // The next meeting runs them all again.
    assert_eq!(
        names(&rt.state.next_setup().alert_rules),
        [
            "Price or terms",
            "Someone else decides",
            "Follow-up promised",
            "Competitor"
        ]
    );
}
