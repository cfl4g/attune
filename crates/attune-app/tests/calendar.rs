//! From Calendar on the new-meeting card, pressed as a person would, on
//! the real `attune-calendar` thread with a stand-in calendar: never the
//! person's. The stand-in records when it was opened, what it was asked
//! and for which hours, so the tests see what EventKit would be asked.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_app::events::{AHEAD, Access, Event, EventStore, Events};
use attune_app::offscreen;
use attune_app::scenes::{self, TODAY, calendar_event, launch_review};
use attune_app::screen::{SIZE, Ui, keys};
use attune_core::date::Timestamp;
use attune_core::session::SessionSnapshot;
use common::{FRAME, click, settle, with_poll};
use rune::{Key, KeyEvent, Runtime};

/// What the stand-in calendar was asked.
#[derive(Default)]
struct Log {
    opened: usize,
    asked: usize,
    ranges: Vec<(Timestamp, Timestamp)>,
}

struct StandIn {
    access: Access,
    events: Vec<Event>,
    log: Arc<Mutex<Log>>,
}

impl EventStore for StandIn {
    fn access(&mut self) -> Access {
        self.log.lock().unwrap().asked += 1;
        self.access.clone()
    }

    fn events(&mut self, from: Timestamp, to: Timestamp) -> Result<Vec<Event>, String> {
        self.log.lock().unwrap().ranges.push((from, to));
        Ok(self.events.clone())
    }
}

/// The new-meeting card with More open, its calendar answering `access`
/// and holding `events`, the clock at [`TODAY`].
fn card(access: Access, events: Vec<Event>) -> (Runtime<Ui>, Arc<Mutex<Log>>) {
    let log = Arc::new(Mutex::new(Log::default()));
    let opening = log.clone();
    let calendar = Events::spawn(move || {
        opening.lock().unwrap().opened += 1;
        Box::new(StandIn {
            access,
            events,
            log: opening,
        })
    })
    .unwrap();
    let mut ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_events(calendar);
    ui.open_more();
    // Tall enough to reach the agenda fields under More without scrolling.
    let mut rt = with_poll(offscreen::runtime(ui, (SIZE.0, 900.0)));
    settle(&mut rt);
    (rt, log)
}

/// What the From Calendar button says.
fn button(rt: &Runtime<Ui>) -> String {
    let found = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(keys::SETUP_FROM_CALENDAR))
        .expect("From Calendar is on the card");
    found.label.or(found.text).unwrap_or_default()
}

/// Presses From Calendar and waits for its answer.
fn press(rt: &mut Runtime<Ui>) {
    click(rt, keys::SETUP_FROM_CALENDAR);
    for _ in 0..5_000 {
        if button(rt) != "Reading Calendar" {
            settle(rt);
            return;
        }
        rt.frame(FRAME);
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("waited for the calendar");
}

fn type_text(rt: &mut Runtime<Ui>, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: rune::Mods::default(),
    });
    settle(rt);
}

fn topics(rt: &Runtime<Ui>) -> Vec<String> {
    rt.state
        .next_setup()
        .agenda
        .into_iter()
        .map(|item| item.topic)
        .collect()
}

fn now() -> Timestamp {
    Timestamp::parse(TODAY).unwrap()
}

#[test]
fn one_event_fills_the_title_and_the_agenda_from_its_invite() {
    let (mut rt, log) = card(Access::Granted, vec![launch_review()]);
    assert_eq!(button(&rt), "From Calendar");
    assert_eq!(log.lock().unwrap().opened, 0, "no calendar before a press");

    press(&mut rt);
    assert_eq!(topics(&rt), ["Open bugs", "Support rota", "Go or no-go"]);
    assert_eq!(rt.state.next_plan().title, "Launch readiness review");
    assert!(
        rt.find("agenda-topic-field-2").is_some(),
        "three drafts shown"
    );
    assert_eq!(button(&rt), "From Calendar");
    // The hours asked for: now to a quarter hour ahead.
    let log = log.lock().unwrap();
    assert_eq!(log.ranges, [(now(), now().shifted(AHEAD))]);
    assert_eq!((log.opened, log.asked), (1, 1));
}

#[test]
fn a_title_typed_stays_and_the_agenda_typed_is_replaced() {
    let (mut rt, _log) = card(Access::Granted, vec![launch_review()]);
    click(&mut rt, keys::SETUP_TITLE);
    type_text(&mut rt, "Go-live check");
    click(&mut rt, keys::AGENDA_ADD);
    click(&mut rt, "agenda-topic-field-0");
    type_text(&mut rt, "Something typed");
    assert_eq!(topics(&rt), ["Something typed"]);
    press(&mut rt);
    assert_eq!(rt.state.next_plan().title, "Go-live check");
    assert_eq!(topics(&rt), ["Open bugs", "Support rota", "Go or no-go"]);
}

#[test]
fn several_events_open_a_menu_and_the_one_picked_fills_the_card() {
    let crit = calendar_event(
        "Design crit",
        "2026-11-09T16:10:00Z",
        "2026-11-09T16:40:00Z",
        "- New onboarding\n- Empty states",
    );
    // Out of order, as a calendar may give them: the menu is earliest first.
    let (mut rt, _log) = card(Access::Granted, vec![crit, launch_review()]);
    press(&mut rt);
    assert!(topics(&rt).is_empty(), "nothing filled before a pick");
    let items: Vec<String> = (0..2)
        .map(|i| {
            let key = format!("{}-item{i}", keys::SETUP_EVENTS);
            rt.elements()
                .into_iter()
                .filter(|e| e.key.as_deref() == Some(key.as_str()))
                .find_map(|e| e.label.or(e.text))
                .unwrap_or_else(|| panic!("no {key}"))
        })
        .collect();
    assert_eq!(
        items,
        [
            "16:00\u{2013}16:45  Launch readiness review",
            "16:10\u{2013}16:40  Design crit"
        ]
    );
    click(&mut rt, &format!("{}-item1", keys::SETUP_EVENTS));
    assert_eq!(topics(&rt), ["New onboarding", "Empty states"]);
    assert_eq!(rt.state.next_plan().title, "Design crit");
    assert!(rt.find(&format!("{}-item0", keys::SETUP_EVENTS)).is_none());
}

#[test]
fn no_meeting_near_says_so_and_leaves_the_card_as_it_was() {
    // All day, over before now, and starting after the quarter hour: none
    // is the meeting about to be recorded.
    let mut holiday = calendar_event("Office closed", TODAY, "2026-11-10T00:00:00Z", "");
    holiday.all_day = true;
    let events = vec![
        holiday,
        calendar_event("Standup", "2026-11-09T15:30:00Z", TODAY, "- Yesterday"),
        calendar_event(
            "Later",
            "2026-11-09T16:15:00Z",
            "2026-11-09T17:00:00Z",
            "- Later",
        ),
    ];
    let (mut rt, _log) = card(Access::Granted, events);
    press(&mut rt);
    assert_eq!(button(&rt), "No Event Now");
    assert!(topics(&rt).is_empty());
    assert_eq!(rt.state.next_plan().title, "");
}

#[test]
fn an_event_without_an_agenda_gives_its_title_and_says_so() {
    let teams_only = calendar_event(
        "1:1",
        TODAY,
        "2026-11-09T16:30:00Z",
        "Microsoft Teams Need help?<https://aka.ms/JoinTeamsMeeting>\nMeeting ID: 312 845 991 027",
    );
    let (mut rt, _log) = card(Access::Granted, vec![teams_only]);
    press(&mut rt);
    assert_eq!(button(&rt), "No Agenda in Event");
    assert_eq!(rt.state.next_plan().title, "1:1");
    assert!(topics(&rt).is_empty());
}

#[test]
fn access_refused_says_so_and_the_agenda_is_typed_as_before() {
    let (mut rt, log) = card(Access::Refused, vec![launch_review()]);
    press(&mut rt);
    assert_eq!(button(&rt), "Calendar Access Off");
    assert!(log.lock().unwrap().ranges.is_empty(), "nothing read");
    // Typing an agenda works as without a calendar. (Pressing the button
    // again opens System Settings, so no test presses it.)
    click(&mut rt, keys::AGENDA_ADD);
    click(&mut rt, "agenda-topic-field-0");
    type_text(&mut rt, "Budget");
    assert_eq!(topics(&rt), ["Budget"]);
}

#[test]
fn without_a_calendar_the_card_has_no_from_calendar() {
    let mut ui = Ui::showing(SessionSnapshot::default()).with_calendar(scenes::calendar());
    ui.open_more();
    // Tall enough to reach the agenda fields under More without scrolling.
    let mut rt = with_poll(offscreen::runtime(ui, (SIZE.0, 900.0)));
    settle(&mut rt);
    assert!(rt.find(keys::AGENDA_ADD).is_some());
    assert!(rt.find(keys::SETUP_FROM_CALENDAR).is_none());
}
