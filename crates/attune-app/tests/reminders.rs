//! Send to Reminders through the window, on a real library thread over a
//! copy of the planning fixture, with a stand-in for Reminders: never the
//! person's Reminders. What the stand-in was given is what EventKit would
//! be given: each reminder's title, notes and due date.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_app::offscreen;
use attune_app::reminders::{Access, ReminderStore, Reminders};
use attune_app::scenes;
use attune_app::screen::{SIZE, Tab, Ui, keys};
use attune_core::clock;
use attune_core::date::Day;
use attune_core::export::Reminder;
use attune_core::library::{Library, Roots};
use attune_core::outcomes::{Outcome, Progress};
use attune_core::session::SessionSnapshot;
use attune_core::store::{self, MeetingStore};
use attune_core::transcript::MeetingId;
use common::{FRAME, click, settle, text_of, with_poll};
use rune::{Key, KeyEvent, Runtime};
use uuid::Uuid;

/// "Planning", 2 November 2026: one action item, "Draft the café opening
/// budget".
const PLANNING: &str = "0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a";

/// What the stand-in was asked and given.
#[derive(Default)]
struct Log {
    asked: usize,
    added: Vec<Reminder>,
}

struct StandIn {
    access: Access,
    log: Arc<Mutex<Log>>,
}

impl ReminderStore for StandIn {
    fn access(&mut self) -> Access {
        self.log.lock().unwrap().asked += 1;
        self.access.clone()
    }

    fn add(&mut self, reminder: &Reminder) -> Result<(), String> {
        self.log.lock().unwrap().added.push(reminder.clone());
        Ok(())
    }
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            copy_folder(&path, &to.join(path.file_name().unwrap()));
        } else if path.extension().is_some_and(|e| e == "json") {
            fs::copy(&path, to.join(path.file_name().unwrap())).unwrap();
        }
    }
}

fn until(rt: &mut Runtime<Ui>, what: &str, done: impl Fn(&Runtime<Ui>) -> bool) {
    for _ in 0..5_000 {
        if done(rt) {
            settle(rt);
            return;
        }
        rt.frame(FRAME);
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("waited for {what}");
}

/// The planning meeting's Outcomes tab, its action item due "by Friday",
/// with Reminders as the stand-in answers `access`.
fn planning(
    access: Access,
) -> (
    tempfile::TempDir,
    MeetingStore,
    Runtime<Ui>,
    Arc<Mutex<Log>>,
) {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let fixtures =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../attune-core/tests/fixtures/attune");
    copy_folder(&fixtures, &meetings);
    let outcomes = meetings.join(PLANNING).join("outcomes.json");
    let text = fs::read_to_string(&outcomes).unwrap();
    fs::write(
        &outcomes,
        text.replace("before the supplier call", "by Friday"),
    )
    .unwrap();
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: None,
        },
        Duration::from_millis(100),
        clock::system(),
    )
    .unwrap();
    let log = Arc::new(Mutex::new(Log::default()));
    let stand_in = StandIn {
        access,
        log: log.clone(),
    };
    let reminders = Reminders::spawn(move || Box::new(stand_in)).unwrap();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_library(library)
        .with_reminders(reminders);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });
    click(&mut rt, &format!("recent-{PLANNING}"));
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(&mut rt);
    click(&mut rt, Tab::Outcomes.key());
    (dir, MeetingStore::new(meetings), rt, log)
}

fn label_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.label)
}

fn action_item(store: &MeetingStore) -> Outcome {
    let id = MeetingId(Uuid::parse_str(PLANNING).unwrap());
    match store::read_outcomes(&store.folder(id)).unwrap().progress {
        Progress::Written(written) => written.outcomes[0].clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn send_to_reminders_adds_the_open_action_items_once_and_asks_before_sending_one_again() {
    let (_dir, store, mut rt, log) = planning(Access::Granted);
    assert_eq!(
        label_of(&rt, keys::SEND_REMINDERS).as_deref(),
        Some("Send the open action item to Reminders")
    );
    click(&mut rt, keys::SEND_REMINDERS);
    until(&mut rt, "the reminder added and marked", |rt| {
        text_of(rt, "outcome-detail-0").is_some_and(|detail| detail.ends_with("In Reminders"))
    });
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Sent to Reminders")
    );
    // The title, the owner and the meeting in the notes, and "by Friday"
    // as the Friday after the meeting's Monday.
    assert_eq!(
        log.lock().unwrap().added,
        [Reminder {
            title: "Draft the café opening budget".into(),
            notes: "Owner: Speaker 2\nFrom the meeting \u{201C}Planning\u{201D}, 2026-11-02".into(),
            due: Day::from_civil(2026, 11, 6),
        }]
    );
    assert_eq!(
        text_of(&rt, "outcome-detail-0").as_deref(),
        Some("Speaker 2 · by Friday (Fri 6 Nov) · In Reminders")
    );
    assert!(action_item(&store).sent_to_reminders.is_some(), "kept");

    // Nothing left to send: the header's button sends nothing.
    assert_eq!(
        label_of(&rt, keys::SEND_REMINDERS).as_deref(),
        Some("Every open action item is in Reminders")
    );
    click(&mut rt, keys::SEND_REMINDERS);
    settle(&mut rt);
    assert_eq!(log.lock().unwrap().added.len(), 1);

    // Once more from its card: asked first; Cancel sends nothing.
    click(&mut rt, "outcome-more-0");
    click(&mut rt, "outcome-menu-0-item1");
    assert!(rt.find(keys::REMINDER_AGAIN).is_some());
    click(&mut rt, keys::REMINDER_CANCEL);
    assert!(rt.find(keys::REMINDER_AGAIN).is_none());
    assert_eq!(log.lock().unwrap().added.len(), 1);
    click(&mut rt, "outcome-more-0");
    click(&mut rt, "outcome-menu-0-item1");
    click(&mut rt, keys::REMINDER_AGAIN);
    until(&mut rt, "the second reminder", |_| {
        log.lock().unwrap().added.len() == 2
    });
    // Only ever added: the stand-in was asked nothing else.
    assert_eq!(log.lock().unwrap().asked, 2);
}

#[test]
fn refused_access_says_how_to_allow_it_and_marks_nothing_sent() {
    let (_dir, store, mut rt, log) = planning(Access::Refused);
    click(&mut rt, keys::SEND_REMINDERS);
    until(&mut rt, "the refusal", |rt| {
        rt.find(keys::REMINDER_SETTINGS).is_some()
    });
    assert!(
        common::texts(&rt)
            .iter()
            .any(|t| t.contains("open Privacy & Security, then Reminders")),
    );
    assert!(log.lock().unwrap().added.is_empty());
    assert_eq!(action_item(&store).sent_to_reminders, None);
    assert!(rt.find(keys::REMINDERS_NOTICE).is_none(), "nothing sent");
    click(&mut rt, keys::REMINDER_CANCEL);
    assert!(rt.find(keys::REMINDER_SETTINGS).is_none());
    // Still to send.
    assert_eq!(
        label_of(&rt, keys::SEND_REMINDERS).as_deref(),
        Some("Send the open action item to Reminders")
    );
}
