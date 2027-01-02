//! End-to-end tests for the Actions page, accepting and linking meeting
//! actions, one-authority edits across meeting view and Actions page,
//! regeneration survival, carry-over and Reminders agreement, restarts,
//! trash/restore/permanent deletion, and damaged/newer-version protection.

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

use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::reminders::{Access, ReminderStore, Reminders};
use attune_app::scenes;
use attune_app::screen::{Page, ProjectFilter, SIZE, Tab, Ui, keys};
use attune_core::actions;
use attune_core::clock;
use attune_core::date::{Day, Timestamp};
use attune_core::export::Reminder;
use attune_core::language::Language;
use attune_core::library::{Library, Roots};
use attune_core::outcomes::{
    Brief, MeetingOutcomes, Outcome, OutcomeKind, Progress, SectionBody, SummaryFormat,
    SummarySection, Written,
};
use attune_core::session::{Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::store::{MeetingStore, SavedTurn, Stage};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, SpeakerId, TurnId, Word};
use common::{FRAME, click, settle, text_of, texts, with_poll};
use rune::{Key, KeyEvent, Mods, Runtime, TextEdit};
use uuid::Uuid;

fn help_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.help)
}

fn label_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.label)
}

fn type_text(rt: &mut Runtime<Ui>, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Mods::default(),
    });
    settle(rt);
}

const PLANNING: &str = "0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a";
const LIVE: &str = "7d4b2a90-6e1c-4f3d-8a5b-9c0d1e2f3a4b";

fn id(text: &str) -> MeetingId {
    MeetingId(Uuid::parse_str(text).unwrap())
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../attune-core/tests/fixtures/attune")
}

fn swift_fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../attune-core/tests/fixtures/swift")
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

fn until(rt: &mut Runtime<Ui>, what: &str, check: impl Fn(&Runtime<Ui>) -> bool) {
    for _ in 0..150 {
        rt.frame(FRAME);
        if check(rt) {
            settle(rt);
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// Creates a synthetic saved meeting B ("Follow-up") with two passages and an
/// extracted action item citing the second passage at 00:12.
fn create_follow_up_meeting(store: &MeetingStore, project: Option<Uuid>) -> MeetingId {
    let meeting_id = MeetingId(Uuid::parse_str("a1b2c3d4-1111-4222-8333-444455556666").unwrap());
    let created = Timestamp::parse("2026-11-05T14:00:00Z").unwrap();
    let claim = store
        .create(meeting_id, created, Language::English)
        .unwrap();
    let mut doc = claim.read().unwrap().unwrap();
    doc.title = "Follow-up".into();
    doc.project = project;
    doc.stage = Stage::Final;
    doc.turns = vec![
        SavedTurn {
            id: TurnId(1),
            speaker: Some(SpeakerId(1)),
            words: vec![Word::new(
                "Quick check-in on the café launch.",
                StreamTime::from_secs_f64(1.0),
                StreamTime::from_secs_f64(4.0),
            )],
        },
        SavedTurn {
            id: TurnId(2),
            speaker: Some(SpeakerId(2)),
            words: vec![Word::new(
                "Let's check the café budget status before next week.",
                StreamTime::from_secs_f64(12.0),
                StreamTime::from_secs_f64(16.0),
            )],
        },
    ];
    doc.speaker_names.insert(SpeakerId(1), "Ada".into());
    doc.speaker_names.insert(SpeakerId(2), "Grace".into());
    claim.save(&mut doc, created).unwrap();

    let mut outcomes = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![Outcome::found(
                OutcomeKind::ActionItem,
                "Check café budget status".into(),
                Some("{P2}".into()),
                Some("next week".into()),
                vec![StreamTime::from_secs_f64(12.0)],
            )],
            ..Written::default()
        }),
    );
    outcomes.add_summary(
        SummaryFormat::Standard,
        vec![SummarySection {
            title: "Action items".into(),
            body: SectionBody::Outcomes(OutcomeKind::ActionItem),
        }],
        created,
    );
    store.save_outcomes(meeting_id, &outcomes).unwrap();
    meeting_id
}

fn spawn_app(
    meetings: &Path,
    trash_dir: &Path,
    session: Option<SessionHandle>,
    reminders: Option<Reminders>,
) -> (Runtime<Ui>, Library) {
    spawn_app_with_swift(meetings, None, trash_dir, session, reminders)
}

fn spawn_app_with_swift(
    meetings: &Path,
    swift: Option<&Path>,
    trash_dir: &Path,
    session: Option<SessionHandle>,
    reminders: Option<Reminders>,
) -> (Runtime<Ui>, Library) {
    let trash_into = trash_dir.to_path_buf();
    let trash: attune_core::store::Trash = Arc::new(move |folder: &Path| {
        let name = folder.file_name().unwrap();
        fs::rename(folder, trash_into.join(name))
    });
    spawn_app_with_trash_and_swift(meetings, swift, trash, session, reminders)
}

fn spawn_app_with_trash(
    meetings: &Path,
    trash: attune_core::store::Trash,
    session: Option<SessionHandle>,
    reminders: Option<Reminders>,
) -> (Runtime<Ui>, Library) {
    spawn_app_with_trash_and_swift(meetings, None, trash, session, reminders)
}

fn spawn_app_with_trash_and_swift(
    meetings: &Path,
    swift: Option<&Path>,
    trash: attune_core::store::Trash,
    session: Option<SessionHandle>,
    reminders: Option<Reminders>,
) -> (Runtime<Ui>, Library) {
    let library = Library::spawn(
        Roots {
            meetings: meetings.to_path_buf(),
            swift: swift.map(Path::to_path_buf),
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let mut ui = match session {
        Some(session) => Ui::new(session, Meters::new()),
        None => Ui::showing(SessionSnapshot::default()),
    }
    .with_calendar(scenes::calendar())
    .with_library(library.clone())
    .with_trash(trash);
    if let Some(reminders) = reminders {
        ui = ui.with_reminders(reminders);
    }
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "library loaded", |rt| rt.state.catalog.loaded);
    (rt, library)
}

#[test]
fn accept_link_edit_regenerate_complete_restart_and_delete_source_meeting() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);

    let (mut rt, library) = spawn_app(&meetings, &trash_dir, None, None);

    // Create a project and file Planning (A) and Follow-up (B) into it.
    let project = library.create_project("Café").unwrap();
    let meeting_a = id(PLANNING);
    library.file(meeting_a, Some(project));
    let meeting_b = create_follow_up_meeting(&store, Some(project));
    library.refresh();
    until(&mut rt, "meeting B listed", |rt| {
        rt.state.catalog.meeting(meeting_b).is_some()
            && rt.state.catalog.meeting(meeting_a).and_then(|m| m.project) == Some(project)
    });

    // Existing meetings are never auto-imported into Actions.
    click(&mut rt, keys::ACTIONS);
    assert_eq!(rt.state.page, Page::Actions);
    assert!(rt.state.catalog.actions.is_empty());
    assert_eq!(
        text_of(&rt, "empty-title").as_deref(),
        Some("No open actions")
    );

    // 1. Accept an action in Meeting A.
    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);
    assert!(rt.find("outcome-accept-0").is_some());
    assert!(rt.find(keys::ACCEPT_ALL_ACTIONS).is_some());
    click(&mut rt, "outcome-accept-0");
    until(&mut rt, "action accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    let action_id = rt.state.catalog.actions[0].id;
    assert!(rt.find("outcome-tracked-0").is_some());
    assert!(rt.find("outcome-accept-0").is_none());

    // Actions page shows the tracked action with project and clickable source passage.
    click(&mut rt, keys::ACTIONS);
    assert_eq!(
        text_of(&rt, &format!("action-title-{}", action_id.0)).as_deref(),
        Some("Draft the café opening budget")
    );
    assert!(
        text_of(&rt, &format!("action-meta-{}", action_id.0))
            .unwrap()
            .contains("Café")
    );
    assert_eq!(
        text_of(&rt, &format!("action-source-{}-0", action_id.0)).as_deref(),
        Some("Planning · 00:05")
    );

    // Clicking the source opens Meeting A at the cited passage.
    click(&mut rt, &format!("action-source-{}-0", action_id.0));
    assert_eq!(rt.state.page, Page::Meeting(meeting_a));
    assert!(rt.state.meeting().unwrap().marked().is_some());

    // 2. Link the same action from Meeting B.
    rt.update(|ui, _| {
        ui.open_meeting(meeting_b, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);
    click(&mut rt, "outcome-link-0");
    assert!(rt.find(keys::LINK_ACTION_SEARCH).is_some());
    click(&mut rt, &format!("link-action-{}", action_id.0));
    until(&mut rt, "meeting B linked", |rt| {
        rt.state.catalog.actions.len() == 1 && rt.state.catalog.actions[0].sources.len() == 2
    });
    assert_eq!(
        text_of(&rt, "outcome-title-0").as_deref(),
        Some("Draft the café opening budget"),
        "meeting B shows the authoritative tracked action title"
    );
    assert_eq!(
        label_of(&rt, "outcome-tracked-0").as_deref(),
        Some("Tracked · 2 meetings")
    );

    // 3. Edit the due date from Meeting B (one authority across A, B and Actions).
    click(&mut rt, "outcome-more-0");
    click(&mut rt, "outcome-menu-0-item0");
    rt.update(|ui, _| {
        ui.outcome_due = TextEdit::new("20 Nov 2026");
    });
    settle(&mut rt);
    click(&mut rt, keys::OUTCOME_SAVE);
    until(&mut rt, "due date updated", |rt| {
        rt.state.catalog.actions[0].due
            == Some(attune_core::outcomes::Due::On(
                Day::from_civil(2026, 11, 20).unwrap(),
            ))
    });
    assert!(
        text_of(&rt, "outcome-detail-0")
            .unwrap()
            .contains("Due Fri 20 Nov")
    );

    // 4. Generate Meeting A's outcomes again (fresh extraction with old wording/date + new item).
    let mut regenerated = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Draft the café opening budget".into(),
                    Some("{P2}".into()),
                    Some("before the supplier call".into()),
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Order espresso cups".into(),
                    Some("{P1}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(9.0)],
                ),
            ],
            ..Written::default()
        }),
    );
    regenerated.add_summary(
        SummaryFormat::Standard,
        vec![SummarySection {
            title: "Action items".into(),
            body: SectionBody::Outcomes(OutcomeKind::ActionItem),
        }],
        Timestamp::parse("2026-11-06T09:00:00Z").unwrap(),
    );
    store.save_outcomes(meeting_a, &regenerated).unwrap();
    library.refresh();
    until(&mut rt, "regenerated meeting A loaded", |rt| {
        rt.state
            .catalog
            .open(meeting_a)
            .and_then(|o| match o.meeting.progress.as_ref()? {
                Progress::Written(w) => Some(w.outcomes.len()),
                _ => None,
            })
            == Some(2)
    });

    // Meeting A keeps tracked state (Due Fri 20 Nov) and does not auto-import or duplicate.
    assert_eq!(rt.state.catalog.actions.len(), 1);
    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);
    assert!(rt.find("outcome-tracked-0").is_some());
    assert!(
        text_of(&rt, "outcome-detail-0")
            .unwrap()
            .contains("Due Fri 20 Nov")
    );
    assert!(
        rt.find("outcome-accept-1").is_some(),
        "new extracted action remains unaccepted"
    );

    // 5. Complete the action from the Actions page.
    click(&mut rt, keys::ACTIONS);
    assert_eq!(
        text_of(&rt, &format!("action-source-{}-0", action_id.0)).as_deref(),
        Some("Planning · 00:05")
    );
    assert_eq!(
        text_of(&rt, &format!("action-source-{}-1", action_id.0)).as_deref(),
        Some("Follow-up · 00:12")
    );
    click(&mut rt, &format!("action-done-{}", action_id.0));
    until(&mut rt, "action completed", |rt| {
        rt.state.catalog.actions[0].done
    });
    assert_eq!(
        text_of(&rt, "empty-title").as_deref(),
        Some("No open actions")
    );
    click(&mut rt, keys::ACTIONS_FILTER_COMPLETED);
    assert!(rt.find(&format!("action-{}", action_id.0)).is_some());

    // Meeting B reflects completion immediately too.
    rt.update(|ui, _| {
        ui.open_meeting(meeting_b, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);
    assert_eq!(
        help_of(&rt, "outcome-done-0").as_deref(),
        Some("Mark as not done")
    );

    // 6. Restart: drop Runtime and Library, launch fresh instances on the same folder.
    drop(rt);
    drop(library);
    let (mut rt, library) = spawn_app(&meetings, &trash_dir, None, None);
    assert_eq!(rt.state.catalog.actions.len(), 1);
    assert_eq!(rt.state.catalog.actions[0].id, action_id);
    assert!(rt.state.catalog.actions[0].done);
    assert_eq!(rt.state.catalog.actions[0].sources.len(), 2);

    // 7. Delete Meeting A (shared action stays in Actions; no delete checkbox is offered).
    rt.update(|ui, _| ui.ask_to_trash(meeting_a));
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, keys::TRASH_ACTIONS_NOTE).as_deref(),
        Some("1 tracked action also links to another meeting and stays in Actions.")
    );
    assert!(rt.find(keys::TRASH_DELETE_ACTIONS).is_none());
    click(&mut rt, keys::TRASH_CONFIRM);
    until(&mut rt, "meeting A trashed", |rt| {
        rt.state.catalog.meeting(meeting_a).is_none()
    });

    // Still 1 action, with Meeting A shown as removed and Meeting B still a live link.
    assert_eq!(rt.state.catalog.actions.len(), 1);
    click(&mut rt, keys::ACTIONS);
    click(&mut rt, keys::ACTIONS_FILTER_COMPLETED);
    assert_eq!(
        text_of(&rt, &format!("action-source-{}-0", action_id.0)).as_deref(),
        Some("Planning (meeting removed)")
    );
    assert_eq!(
        text_of(&rt, &format!("action-source-{}-1", action_id.0)).as_deref(),
        Some("Follow-up · 00:12")
    );

    // Clicking Meeting B still opens Meeting B at its passage!
    click(&mut rt, &format!("action-source-{}-1", action_id.0));
    assert_eq!(rt.state.page, Page::Meeting(meeting_b));
    assert!(rt.state.meeting().unwrap().marked().is_some());

    // Restoring Meeting A reconnects its link automatically.
    fs::rename(trash_dir.join(PLANNING), meetings.join(PLANNING)).unwrap();
    library.refresh();
    until(&mut rt, "meeting A restored", |rt| {
        rt.state.catalog.meeting(meeting_a).is_some()
    });
    click(&mut rt, keys::ACTIONS);
    click(&mut rt, keys::ACTIONS_FILTER_COMPLETED);
    assert_eq!(
        text_of(&rt, &format!("action-source-{}-0", action_id.0)).as_deref(),
        Some("Planning · 00:05")
    );

    // Permanently deleting Meeting A leaves the action intact with no dead link.
    fs::remove_dir_all(meetings.join(PLANNING)).unwrap();
    library.refresh();
    until(&mut rt, "meeting A permanently deleted", |rt| {
        rt.state.catalog.meeting(meeting_a).is_none()
    });
    assert_eq!(rt.state.catalog.actions.len(), 1);
    assert_eq!(
        text_of(&rt, &format!("action-source-{}-0", action_id.0)).as_deref(),
        Some("Planning (meeting removed)")
    );
}

#[test]
fn manual_add_edit_complete_reopen_and_delete_on_actions_page() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);

    let (mut rt, library) = spawn_app(&meetings, &trash_dir, None, None);
    let project = library.create_project("Operations").unwrap();
    until(&mut rt, "project saved", |rt| {
        rt.state.catalog.projects.iter().any(|p| p.id == project)
    });

    click(&mut rt, keys::ACTIONS);
    click(&mut rt, keys::ACTIONS_ADD);
    assert!(rt.find(keys::ACTION_FORM).is_some());

    // Fill manual action fields and add.
    click(&mut rt, "action-project-button");
    click(&mut rt, "action-project-item2");
    click(&mut rt, keys::ACTION_TITLE);
    type_text(&mut rt, "Renew domain certificates");
    click(&mut rt, keys::ACTION_OWNER);
    type_text(&mut rt, "Ada");
    click(&mut rt, keys::ACTION_DUE);
    type_text(&mut rt, "18 Nov 2026");
    click(&mut rt, keys::ACTION_SAVE);
    until(&mut rt, "manual action added", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    let action_id = rt.state.catalog.actions[0].id;
    assert_eq!(
        text_of(&rt, &format!("action-title-{}", action_id.0)).as_deref(),
        Some("Renew domain certificates")
    );
    assert_eq!(
        text_of(&rt, &format!("action-meta-{}", action_id.0)).as_deref(),
        Some("Ada · Due Wed 18 Nov · Operations")
    );

    // Edit action inline.
    click(&mut rt, &format!("action-more-{}", action_id.0));
    click(&mut rt, &format!("action-menu-{}-item0", action_id.0));
    assert!(rt.find(keys::ACTION_FORM).is_some());
    click(&mut rt, keys::ACTION_OWNER);
    type_text(&mut rt, " Lovelace");
    click(&mut rt, keys::ACTION_SAVE);
    until(&mut rt, "action edited", |rt| {
        rt.state.catalog.actions[0].owner.as_deref() == Some("Ada Lovelace")
    });

    // Complete and then reopen.
    click(&mut rt, &format!("action-done-{}", action_id.0));
    until(&mut rt, "action completed", |rt| {
        rt.state.catalog.actions[0].done
    });
    click(&mut rt, keys::ACTIONS_FILTER_COMPLETED);
    click(&mut rt, &format!("action-done-{}", action_id.0));
    until(&mut rt, "action reopened", |rt| {
        !rt.state.catalog.actions[0].done
    });
    click(&mut rt, keys::ACTIONS_FILTER_OPEN);
    assert!(rt.find(&format!("action-{}", action_id.0)).is_some());

    // Delete action from its menu.
    click(&mut rt, &format!("action-more-{}", action_id.0));
    click(&mut rt, &format!("action-menu-{}-item2", action_id.0));
    until(&mut rt, "action deleted", |rt| {
        rt.state.catalog.actions.is_empty()
    });
}

#[test]
fn accept_all_and_trash_with_delete_actions_option() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let meeting_a = id(PLANNING);

    // Give Meeting A two action items.
    let mut two = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Draft the café opening budget".into(),
                    Some("{P2}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Book contractor walkthrough".into(),
                    Some("{P1}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(8.0)],
                ),
            ],
            ..Written::default()
        }),
    );
    two.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-02T10:30:00Z").unwrap(),
    );
    store.save_outcomes(meeting_a, &two).unwrap();

    let (mut rt, _library) = spawn_app(&meetings, &trash_dir, None, None);
    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);

    // Accept one first, then Accept all: should yield 2 actions total (no duplicate).
    click(&mut rt, "outcome-accept-0");
    until(&mut rt, "first accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    click(&mut rt, keys::ACCEPT_ALL_ACTIONS);
    until(&mut rt, "all accepted", |rt| {
        rt.state.catalog.actions.len() == 2
    });
    assert!(rt.find(keys::ACCEPT_ALL_ACTIONS).is_none());

    // Open Trash dialog, opt in to delete tracked actions, confirm.
    rt.update(|ui, _| ui.ask_to_trash(meeting_a));
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, keys::TRASH_ACTIONS_NOTE).as_deref(),
        Some("2 tracked actions link only to this meeting and stay in Actions by default.")
    );
    let checkbox_label = label_of(&rt, keys::TRASH_DELETE_ACTIONS).unwrap();
    assert!(
        checkbox_label.contains("permanently delete 2 tracked actions")
            && checkbox_label.contains("can't be restored"),
        "{checkbox_label}"
    );
    click(&mut rt, keys::TRASH_DELETE_ACTIONS);
    click(&mut rt, keys::TRASH_CONFIRM);
    until(&mut rt, "meeting trashed and actions deleted", |rt| {
        rt.state.catalog.meeting(meeting_a).is_none() && rt.state.catalog.actions.is_empty()
    });
}

#[derive(Default)]
struct Log {
    added: Vec<Reminder>,
}

struct StandIn(Arc<Mutex<Log>>);

impl ReminderStore for StandIn {
    fn access(&mut self) -> Access {
        Access::Granted
    }
    fn add(&mut self, reminder: &Reminder) -> Result<(), String> {
        self.0.lock().unwrap().added.push(reminder.clone());
        Ok(())
    }
}

#[test]
fn tracked_actions_agree_with_carry_over_and_send_to_reminders() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);

    let log = Arc::new(Mutex::new(Log::default()));
    let log_for_store = log.clone();
    let reminders = Reminders::spawn(move || Box::new(StandIn(log_for_store))).unwrap();
    let publisher = Publisher::new();
    let (session, _cmds) = SessionHandle::detached(publisher.clone());

    let (mut rt, library) = spawn_app(&meetings, &trash_dir, Some(session), Some(reminders));
    let project = library.create_project("Café").unwrap();
    let meeting_a = id(PLANNING);
    let meeting_live = id(LIVE);
    library.file(meeting_a, Some(project));
    library.file(meeting_live, Some(project));
    until(&mut rt, "filed", |rt| {
        rt.state.catalog.meeting(meeting_a).and_then(|m| m.project) == Some(project)
            && rt
                .state
                .catalog
                .meeting(meeting_live)
                .and_then(|m| m.project)
                == Some(project)
    });

    // Accept action in Meeting A, edit title from Actions page, then Send to Reminders.
    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);
    click(&mut rt, "outcome-accept-0");
    until(&mut rt, "accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    let action_id = rt.state.catalog.actions[0].id;

    library.edit_action(
        action_id,
        actions::ActionEdit::Update {
            title: "Finalize café budget".into(),
            owner: Some("Grace".into()),
            due: Some(attune_core::outcomes::Due::On(
                Day::from_civil(2026, 11, 12).unwrap(),
            )),
            due_reference_day: None,
            project: Some(project),
        },
    );
    until(&mut rt, "edited", |rt| {
        rt.state.catalog.actions[0].title == "Finalize café budget"
    });

    // Send to Reminders sends the authoritative tracked title/owner/due and marks tracked state!
    click(&mut rt, keys::SEND_REMINDERS);
    until(&mut rt, "reminder recorded on tracked action", |rt| {
        rt.state.catalog.actions[0].sent_to_reminders.is_some()
    });
    let added = log.lock().unwrap().added.clone();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].title, "Finalize café budget");
    assert_eq!(added[0].due, Day::from_civil(2026, 11, 12));
    assert!(
        text_of(&rt, "outcome-detail-0")
            .unwrap()
            .contains("In Reminders")
    );

    // Carry-over in the live meeting shows the authoritative tracked action and completes it.
    publisher.publish(SessionSnapshot {
        meeting: Some(meeting_live),
        phase: Phase::Recording,
        ..SessionSnapshot::default()
    });
    rt.update(|ui, _| {
        ui.page = Page::Live;
        ui.side_panel = true;
    });
    until(&mut rt, "carried over shows tracked title", |rt| {
        text_of(rt, "carried-title-0").as_deref() == Some("Finalize café budget")
    });
    click(&mut rt, "carried-done-0");
    until(&mut rt, "tracked action completed via carry-over", |rt| {
        rt.state.catalog.actions[0].done && rt.find(keys::CARRIED_OVER).is_none()
    });
}

#[test]
fn newer_version_actions_file_shows_error_banner_and_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    fs::create_dir_all(meetings.join(actions::FOLDER)).unwrap();
    let path = meetings.join(actions::FOLDER).join(actions::FILE);
    let future = serde_json::json!({
        "format": actions::FORMAT,
        "version": actions::VERSION + 2,
        "revision": 9,
        "actions": []
    });
    let bytes = serde_json::to_vec_pretty(&future).unwrap();
    fs::write(&path, &bytes).unwrap();

    let (mut rt, _library) = spawn_app(&meetings, &trash_dir, None, None);
    click(&mut rt, keys::ACTIONS);
    assert!(rt.find(keys::ACTIONS_ERROR).is_some());
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t.contains("Actions could not be read"))
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn finding1_same_title_different_owners_disjoint_evidence_stay_visible_and_independent() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let meeting_a = id(PLANNING);

    let mut two = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Send the report".into(),
                    Some("{P1}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Send the report".into(),
                    Some("{P2}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(8.0)],
                ),
            ],
            ..Written::default()
        }),
    );
    two.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-02T10:30:00Z").unwrap(),
    );
    store.save_outcomes(meeting_a, &two).unwrap();

    let (mut rt, _library) = spawn_app(&meetings, &trash_dir, None, None);
    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);

    // Accept the first "Send the report": the second card MUST stay visible and unaccepted.
    click(&mut rt, "outcome-accept-0");
    until(&mut rt, "first accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    assert!(rt.find("outcome-0").is_some());
    assert!(
        rt.find("outcome-1").is_some(),
        "second card must stay visible"
    );
    assert!(rt.find("outcome-tracked-0").is_some());
    assert!(
        rt.find("outcome-accept-1").is_some(),
        "second card must remain independently acceptable"
    );

    // Accept the second "Send the report": must create a second distinct action.
    click(&mut rt, "outcome-accept-1");
    until(&mut rt, "second accepted", |rt| {
        rt.state.catalog.actions.len() == 2
    });
    assert!(rt.find("outcome-tracked-0").is_some());
    assert!(rt.find("outcome-tracked-1").is_some());

    // Completing the first leaves the second open and both cards visible.
    click(&mut rt, "outcome-done-0");
    until(&mut rt, "first completed", |rt| {
        rt.state.catalog.actions.iter().filter(|a| a.done).count() == 1
    });
    assert_eq!(rt.state.catalog.actions.len(), 2);
    assert!(rt.find("outcome-0").is_some());
    assert!(rt.find("outcome-1").is_some());
    assert_eq!(
        rt.state.catalog.actions.iter().filter(|a| !a.done).count(),
        1
    );
}

#[test]
fn finding2_reworded_regeneration_reuses_completed_action_and_ambiguous_prompts_user() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let meeting_a = id(PLANNING);

    let (mut rt, library) = spawn_app(&meetings, &trash_dir, None, None);
    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);

    // Accept and complete the original action ("Draft the café opening budget" at 5.0s).
    click(&mut rt, "outcome-accept-0");
    until(&mut rt, "accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    let tracked_id = rt.state.catalog.actions[0].id;
    click(&mut rt, "outcome-done-0");
    until(&mut rt, "completed", |rt| rt.state.catalog.actions[0].done);

    // Part A: regenerate with a reworded title and identical evidence [5.0s].
    let mut reworded = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![Outcome::found(
                OutcomeKind::ActionItem,
                "Prepare the café opening budget".into(),
                Some("{P2}".into()),
                None,
                vec![StreamTime::from_secs_f64(5.0)],
            )],
            ..Written::default()
        }),
    );
    reworded.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-02T11:00:00Z").unwrap(),
    );
    store.save_outcomes(meeting_a, &reworded).unwrap();
    library.refresh();
    until(&mut rt, "reworded regeneration loaded", |rt| {
        rt.state
            .catalog
            .open(meeting_a)
            .and_then(|o| match &o.meeting.progress {
                Some(Progress::Written(w)) => w.outcomes.first().map(|item| item.title.clone()),
                _ => None,
            })
            .as_deref()
            == Some("Prepare the café opening budget")
    });
    // Must show ONLY the 1 completed tracked action, never a duplicate Accept card.
    assert_eq!(rt.state.catalog.actions.len(), 1);
    assert!(rt.find("outcome-tracked-0").is_some());
    assert!(rt.find("outcome-1").is_none());
    assert!(rt.find("outcome-accept-0").is_none());
    assert!(rt.find(keys::ACCEPT_ALL_ACTIONS).is_none());

    // Part B: regenerate with ONE passage [5.0s] yielding TWO actions (ambiguous)
    // plus one unrelated clear action at [8.0s].
    let mut ambiguous = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Prepare the café budget spreadsheet".into(),
                    Some("{P2}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Share draft budget with finance".into(),
                    Some("{P2}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Order café signage".into(),
                    Some("{P1}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(8.0)],
                ),
            ],
            ..Written::default()
        }),
    );
    ambiguous.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-02T11:10:00Z").unwrap(),
    );
    store.save_outcomes(meeting_a, &ambiguous).unwrap();
    library.refresh();
    until(&mut rt, "ambiguous regeneration loaded", |rt| {
        rt.find("outcome-possible-dup-0").is_some()
    });
    // Both ambiguous cards say they may match the existing tracked action,
    // and the existing tracked action itself is still visible (never dropped).
    assert!(
        text_of(&rt, "outcome-possible-dup-0")
            .unwrap()
            .contains("May be the same as")
    );
    assert!(
        text_of(&rt, "outcome-possible-dup-1")
            .unwrap()
            .contains("May be the same as")
    );
    assert!(
        rt.find("outcome-tracked-3").is_some(),
        "existing tracked action must remain visible"
    );

    // "Accept all" accepts ONLY the clear action ("Order café signage"),
    // skips the 2 ambiguous ones, and shows a notice saying so.
    click(&mut rt, keys::ACCEPT_ALL_ACTIONS);
    until(&mut rt, "clear action accepted, ambiguous skipped", |rt| {
        rt.state.catalog.actions.len() == 2 && rt.find(keys::ACCEPT_SKIPPED_NOTICE).is_some()
    });
    assert!(
        rt.state
            .catalog
            .actions
            .iter()
            .any(|a| a.title == "Order café signage")
    );
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t.contains("Added 1 to Actions, skipped 2"))
    );

    // User can link the first ambiguous card to the existing tracked action.
    click(&mut rt, "outcome-link-0");
    assert!(rt.find(keys::LINK_ACTION_SEARCH).is_some());
    assert!(texts(&rt).iter().any(|t| t.contains("Possible match")));
    click(&mut rt, &format!("link-action-{}", tracked_id.0));
    until(&mut rt, "ambiguous item linked to tracked action", |rt| {
        rt.find("outcome-possible-dup-0").is_none()
    });
    assert_eq!(rt.state.catalog.actions.len(), 2);

    // Remaining item on [5.0s] is now cleanly untracked (since tracked_id is matched)
    // and can be accepted as a new action without duplicate.
    click(&mut rt, "outcome-accept-1");
    until(&mut rt, "second item accepted as new", |rt| {
        rt.state.catalog.actions.len() == 3
    });
}

#[test]
fn finding3_trash_dialog_deletes_only_sole_source_actions_and_keeps_shared() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let meeting_a = id(PLANNING);
    let meeting_b = create_follow_up_meeting(&store, None);

    // Meeting A has two distinct action items.
    let mut two = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Draft the café opening budget".into(),
                    Some("{P2}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Book contractor walkthrough".into(),
                    Some("{P1}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(8.0)],
                ),
            ],
            ..Written::default()
        }),
    );
    two.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-02T10:30:00Z").unwrap(),
    );
    store.save_outcomes(meeting_a, &two).unwrap();

    let (mut rt, _library) = spawn_app(&meetings, &trash_dir, None, None);
    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);

    // Accept both actions in Meeting A.
    click(&mut rt, keys::ACCEPT_ALL_ACTIONS);
    until(&mut rt, "both accepted", |rt| {
        rt.state.catalog.actions.len() == 2
    });
    let shared_id = rt
        .state
        .catalog
        .actions
        .iter()
        .find(|a| a.title == "Draft the café opening budget")
        .unwrap()
        .id;

    // Link Meeting B to the first action so it is shared across A and B,
    // while the second action's sole source is Meeting A.
    rt.update(|ui, _| {
        ui.open_meeting(meeting_b, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);
    click(&mut rt, "outcome-link-0");
    click(&mut rt, &format!("link-action-{}", shared_id.0));
    until(&mut rt, "shared across A and B", |rt| {
        rt.state
            .catalog
            .action(shared_id)
            .is_some_and(|a| a.sources.len() == 2)
    });

    // Open Trash dialog on Meeting A: count must reflect ONLY the 1 sole-source action,
    // disclose the 1 shared action stays, and state permanence clearly.
    rt.update(|ui, _| ui.ask_to_trash(meeting_a));
    settle(&mut rt);
    let note = text_of(&rt, keys::TRASH_ACTIONS_NOTE).unwrap();
    assert!(
        note.contains("1 tracked action links only to this meeting")
            && note.contains("1 also links to another meeting"),
        "{note}"
    );
    let checkbox_label = label_of(&rt, keys::TRASH_DELETE_ACTIONS).unwrap();
    assert!(
        checkbox_label.contains("permanently delete the 1 tracked action")
            && checkbox_label.contains("can't be restored with the meeting"),
        "{checkbox_label}"
    );

    click(&mut rt, keys::TRASH_DELETE_ACTIONS);
    click(&mut rt, keys::TRASH_CONFIRM);
    until(&mut rt, "meeting A trashed and sole action deleted", |rt| {
        rt.state.catalog.meeting(meeting_a).is_none() && rt.state.catalog.actions.len() == 1
    });
    assert_eq!(rt.state.catalog.actions[0].id, shared_id);
}

#[test]
fn finding4_trash_reports_post_trash_action_delete_failure_to_user() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    let meeting_a = id(PLANNING);

    let actions_path = meetings.join(actions::FOLDER).join(actions::FILE);
    let trash_into = trash_dir.clone();
    let actions_path_for_trash = actions_path.clone();
    let trash_then_break: attune_core::store::Trash = Arc::new(move |folder: &Path| {
        let name = folder.file_name().unwrap();
        fs::rename(folder, trash_into.join(name))?;
        // Simulate the Actions store becoming damaged right after the trash move succeeds.
        fs::write(&actions_path_for_trash, b"{damaged after trash")?;
        Ok(())
    });

    let (mut rt, _library) = spawn_app_with_trash(&meetings, trash_then_break, None, None);

    rt.update(|ui, _| {
        ui.open_meeting(meeting_a, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    });
    settle(&mut rt);
    click(&mut rt, "outcome-accept-0");
    until(&mut rt, "accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });

    // Move to Trash with delete checkbox ticked: trash succeeds, action delete fails after.
    rt.update(|ui, _| ui.ask_to_trash(meeting_a));
    settle(&mut rt);
    click(&mut rt, keys::TRASH_DELETE_ACTIONS);
    click(&mut rt, keys::TRASH_CONFIRM);
    until(&mut rt, "partial failure dialog shown", |rt| {
        rt.state.catalog.meeting(meeting_a).is_none() && rt.find("trash-detail").is_some()
    });
    let detail = text_of(&rt, "trash-detail").unwrap();
    assert!(
        detail.contains("moved to the Trash")
            && detail.contains("actions were kept")
            && detail.contains("Actions page"),
        "expected explicit partial-failure guidance, got: {detail}"
    );
}

/// Creates a synthetic meeting at `created` with the given action items.
fn create_review_meeting(
    store: &MeetingStore,
    meeting_id: MeetingId,
    title: &str,
    created: &str,
    project: Option<Uuid>,
    outcomes_list: Vec<Outcome>,
) {
    let ts = Timestamp::parse(created).unwrap();
    let claim = store.create(meeting_id, ts, Language::English).unwrap();
    let mut doc = claim.read().unwrap().unwrap();
    doc.title = title.into();
    doc.project = project;
    doc.stage = Stage::Final;
    doc.turns = vec![
        SavedTurn {
            id: TurnId(1),
            speaker: Some(SpeakerId(1)),
            words: vec![Word::new(
                "Reviewing next steps for the launch.",
                StreamTime::from_secs_f64(5.0),
                StreamTime::from_secs_f64(8.0),
            )],
        },
        SavedTurn {
            id: TurnId(2),
            speaker: Some(SpeakerId(2)),
            words: vec![Word::new(
                "We will follow up on those items this week.",
                StreamTime::from_secs_f64(15.0),
                StreamTime::from_secs_f64(19.0),
            )],
        },
    ];
    doc.speaker_names.insert(SpeakerId(1), "Ada".into());
    doc.speaker_names.insert(SpeakerId(2), "Grace".into());
    claim.save(&mut doc, ts).unwrap();

    let mut outcomes = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: outcomes_list,
            ..Written::default()
        }),
    );
    outcomes.add_summary(SummaryFormat::Standard, vec![], ts);
    store.save_outcomes(meeting_id, &outcomes).unwrap();
}

#[test]
fn to_review_lists_old_and_swift_meetings_newest_first_filters_and_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let swift_dir = dir.path().join("Swift");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    copy_folder(&swift_fixtures(), &swift_dir);

    // Open the Swift Pricing call's action item (`isDone: false`) and keep a copy
    // to prove the read-only Swift file is never modified.
    let pricing_session = swift_dir
        .join("Pricing call 04.11.2026 14.00")
        .join("session.json");
    let original_swift = fs::read_to_string(&pricing_session)
        .unwrap()
        .replace("\"isDone\" : true", "\"isDone\" : false");
    fs::write(&pricing_session, &original_swift).unwrap();

    let store = MeetingStore::new(&meetings);
    let newest_id = MeetingId(Uuid::from_u128(0xfeed_0001));
    let mut done_item = Outcome::found(
        OutcomeKind::ActionItem,
        "Already finished task".into(),
        Some("{P1}".into()),
        None,
        vec![StreamTime::from_secs_f64(15.0)],
    );
    done_item.done = true;
    create_review_meeting(
        &store,
        newest_id,
        "Launch check-in",
        "2026-11-06T10:00:00Z",
        None,
        vec![
            Outcome::found(
                OutcomeKind::ActionItem,
                "Confirm coffee roaster delivery".into(),
                Some("{P1}".into()),
                Some("by Friday".into()),
                vec![StreamTime::from_secs_f64(5.0)],
            ),
            Outcome::found(
                OutcomeKind::ActionItem,
                "Finalize window signage".into(),
                Some("{P2}".into()),
                None,
                vec![StreamTime::from_secs_f64(15.0)],
            ),
            done_item,
        ],
    );

    let (mut rt, library) =
        spawn_app_with_swift(&meetings, Some(&swift_dir), &trash_dir, None, None);
    let project = library.create_project("Café").unwrap();
    library.file(newest_id, Some(project));
    until(&mut rt, "project filed", |rt| {
        rt.state.catalog.meeting(newest_id).and_then(|m| m.project) == Some(project)
    });

    click(&mut rt, keys::ACTIONS);
    assert_eq!(rt.state.page, Page::Actions);
    // Main list is still empty (nothing auto-accepted) and points to "To review".
    assert!(rt.state.catalog.actions.is_empty());
    assert_eq!(
        text_of(&rt, "empty-title").as_deref(),
        Some("No open actions")
    );
    let hint = text_of(&rt, keys::ACTIONS_EMPTY_REVIEW_HINT).unwrap();
    assert!(
        hint.contains("4 action items waiting in To review"),
        "{hint}"
    );

    // Meetings appear newest first: Launch check-in (Nov 6) -> Pricing call Swift (Nov 4) -> Planning (Nov 2).
    let pricing_id = rt
        .state
        .catalog
        .review_meetings
        .iter()
        .find(|m| m.display_title() == "Pricing call")
        .unwrap()
        .meeting;
    let planning_id = id(PLANNING);
    let y_of = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap()
            .rect[1]
    };
    assert!(
        y_of(&format!("review-meeting-{}", newest_id.0))
            < y_of(&format!("review-meeting-{}", pricing_id.0))
    );
    assert!(
        y_of(&format!("review-meeting-{}", pricing_id.0))
            < y_of(&format!("review-meeting-{}", planning_id.0))
    );
    // Done item is excluded from To review.
    assert!(
        !texts(&rt)
            .iter()
            .any(|t| t.contains("Already finished task"))
    );

    // Clicking a meeting link opens that meeting.
    click(&mut rt, &format!("review-meeting-open-{}", pricing_id.0));
    assert_eq!(rt.state.page, Page::Meeting(pricing_id));
    click(&mut rt, keys::ACTIONS);

    // Clicking a timestamp opens the meeting at the cited passage.
    click(&mut rt, &format!("review-at-{}-0", newest_id.0));
    assert_eq!(rt.state.page, Page::Meeting(newest_id));
    assert!(rt.state.meeting().unwrap().marked().is_some());
    click(&mut rt, keys::ACTIONS);

    // Project filter applies to To review.
    rt.update(|ui, _| ui.set_actions_project_filter(ProjectFilter::Project(project)));
    settle(&mut rt);
    assert!(
        rt.find(&format!("review-meeting-{}", newest_id.0))
            .is_some()
    );
    assert!(
        rt.find(&format!("review-meeting-{}", pricing_id.0))
            .is_none()
    );
    assert!(
        rt.find(&format!("review-meeting-{}", planning_id.0))
            .is_none()
    );
    rt.update(|ui, _| ui.set_actions_project_filter(ProjectFilter::All));
    settle(&mut rt);

    // Text filter applies to To review (matches item title, owner, or meeting title).
    rt.update(|ui, _| ui.set_actions_query("roaster"));
    settle(&mut rt);
    assert!(rt.find(&format!("review-item-{}-0", newest_id.0)).is_some());
    assert!(rt.find(&format!("review-item-{}-1", newest_id.0)).is_none());
    assert!(
        rt.find(&format!("review-meeting-{}", planning_id.0))
            .is_none()
    );
    rt.update(|ui, _| ui.set_actions_query(""));
    settle(&mut rt);

    // Accept one item from the read-only Swift meeting: moves to main list, leaves To review,
    // and never touches the Swift session.json.
    click(&mut rt, &format!("review-accept-{}-0", pricing_id.0));
    until(&mut rt, "swift item accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    let swift_action_id = rt.state.catalog.actions[0].id;
    assert_eq!(
        text_of(&rt, &format!("action-title-{}", swift_action_id.0)).as_deref(),
        Some("Send Grace the contract")
    );
    assert!(
        rt.find(&format!("review-meeting-{}", pricing_id.0))
            .is_none(),
        "accepted item must never show in both places"
    );
    assert_eq!(
        fs::read_to_string(&pricing_session).unwrap(),
        original_swift,
        "read-only Swift session.json must stay untouched"
    );

    // Accept all items of one meeting ("Launch check-in").
    click(&mut rt, &format!("review-accept-all-{}", newest_id.0));
    until(&mut rt, "launch check-in items accepted", |rt| {
        rt.state.catalog.actions.len() == 3
    });
    assert!(
        rt.find(&format!("review-meeting-{}", newest_id.0))
            .is_none()
    );
    assert!(
        rt.find(&format!("review-meeting-{}", planning_id.0))
            .is_some()
    );
}

#[test]
fn to_review_dismiss_undo_restore_restart_regeneration_and_ambiguous_handling() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let planning_id = id(PLANNING);

    let (mut rt, library) = spawn_app(&meetings, &trash_dir, None, None);
    click(&mut rt, keys::ACTIONS);
    assert!(
        rt.find(&format!("review-item-{}-0", planning_id.0))
            .is_some()
    );

    // 1. Dismiss an item and immediately undo via the inline Undo bar.
    click(&mut rt, &format!("review-dismiss-{}-0", planning_id.0));
    until(&mut rt, "item dismissed", |rt| {
        rt.state.catalog.review_meetings.is_empty() && rt.find(keys::ACTIONS_REVIEW_UNDO).is_some()
    });
    click(&mut rt, keys::ACTIONS_REVIEW_UNDO_BUTTON);
    until(&mut rt, "dismiss undone", |rt| {
        rt.state.catalog.review_meetings.len() == 1 && rt.find(keys::ACTIONS_REVIEW_UNDO).is_none()
    });

    // 2. Dismiss again and restart: stays hidden after restart.
    click(&mut rt, &format!("review-dismiss-{}-0", planning_id.0));
    until(&mut rt, "item dismissed again", |rt| {
        rt.state.catalog.dismissed_reviews.len() == 1
    });
    let dismiss_id = rt.state.catalog.dismissed_reviews[0].id;
    drop(rt);
    drop(library);

    let (mut rt, library) = spawn_app(&meetings, &trash_dir, None, None);
    click(&mut rt, keys::ACTIONS);
    assert!(rt.state.catalog.review_meetings.is_empty());
    assert!(rt.find(keys::ACTIONS_DISMISSED_TOGGLE).is_some());

    // 3. Regenerate Planning with reworded title on the same single passage [5.0s]:
    //    dismissed item stays hidden.
    let mut reworded = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![Outcome::found(
                OutcomeKind::ActionItem,
                "Prepare the café opening budget".into(),
                Some("{P2}".into()),
                None,
                vec![StreamTime::from_secs_f64(5.0)],
            )],
            ..Written::default()
        }),
    );
    reworded.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-06T09:00:00Z").unwrap(),
    );
    store.save_outcomes(planning_id, &reworded).unwrap();
    library.refresh();
    until(&mut rt, "regenerated outcomes loaded", |rt| {
        rt.state
            .catalog
            .open(planning_id)
            .and_then(|o| match &o.meeting.progress {
                Some(Progress::Written(w)) => w.outcomes.first().map(|x| x.title.clone()),
                _ => None,
            })
            .as_deref()
            == Some("Prepare the café opening budget")
    });
    assert!(
        rt.state.catalog.review_meetings.is_empty(),
        "definitely same item stays hidden after summary regeneration"
    );

    // 4. Expand Dismissed footer and click Restore to bring it back.
    click(&mut rt, keys::ACTIONS_DISMISSED_TOGGLE);
    assert!(
        rt.find(&format!("review-restore-{}", dismiss_id.0))
            .is_some()
    );
    click(&mut rt, &format!("review-restore-{}", dismiss_id.0));
    until(&mut rt, "dismissed item restored", |rt| {
        rt.state.catalog.review_meetings.len() == 1 && rt.state.catalog.dismissed_reviews.is_empty()
    });

    // 5. Accept the item, then regenerate with 2 ambiguous items on [5.0s] + 1 clear item on [8.0s].
    click(&mut rt, &format!("review-accept-{}-0", planning_id.0));
    until(&mut rt, "accepted", |rt| {
        rt.state.catalog.actions.len() == 1
    });
    let tracked_id = rt.state.catalog.actions[0].id;

    let mut ambiguous = MeetingOutcomes::new(
        Brief::default(),
        Progress::Written(Written {
            outcomes: vec![
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Prepare budget spreadsheet".into(),
                    Some("{P2}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Share draft budget with finance".into(),
                    Some("{P2}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(5.0)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Order café signage".into(),
                    Some("{P1}".into()),
                    None,
                    vec![StreamTime::from_secs_f64(8.0)],
                ),
            ],
            ..Written::default()
        }),
    );
    ambiguous.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-06T10:00:00Z").unwrap(),
    );
    store.save_outcomes(planning_id, &ambiguous).unwrap();
    library.refresh();
    until(&mut rt, "ambiguous review items shown", |rt| {
        rt.find(&format!("review-possible-dup-{}-0", planning_id.0))
            .is_some()
    });

    // Ambiguous items keep Link… and Add as new; Accept all skips them and accepts only the clear one.
    assert!(
        rt.find(&format!("review-link-{}-0", planning_id.0))
            .is_some()
    );
    assert!(
        rt.find(&format!("review-link-{}-1", planning_id.0))
            .is_some()
    );
    click(&mut rt, &format!("review-accept-all-{}", planning_id.0));
    until(&mut rt, "clear accepted, ambiguous skipped", |rt| {
        rt.state.catalog.actions.len() == 2 && rt.find(keys::ACTIONS_REVIEW_SKIPPED).is_some()
    });
    assert!(
        rt.state
            .catalog
            .actions
            .iter()
            .any(|a| a.title == "Order café signage")
    );
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t.contains("Added 1 to Actions, skipped 2"))
    );

    // Link the first ambiguous item to the existing tracked action.
    click(&mut rt, &format!("review-link-{}-0", planning_id.0));
    assert!(rt.find(keys::LINK_ACTION_SEARCH).is_some());
    assert!(texts(&rt).iter().any(|t| t.contains("Possible match")));
    click(&mut rt, &format!("link-action-{}", tracked_id.0));
    until(&mut rt, "linked ambiguous item", |rt| {
        rt.state.catalog.review_meetings.len() == 1
            && rt.state.catalog.review_meetings[0].items.len() == 1
    });
    assert_eq!(rt.state.catalog.actions.len(), 2);
}

#[test]
fn to_review_archived_trashed_and_many_meetings_collapse_and_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    let store = MeetingStore::new(&meetings);

    let mut ids = Vec::new();
    for i in 1..=12u32 {
        let mid = MeetingId(Uuid::from_u128(0xbeef_0000 + u128::from(i)));
        let created = format!("2026-11-{i:02}T10:00:00Z");
        create_review_meeting(
            &store,
            mid,
            &format!("Weekly sync {i}"),
            &created,
            None,
            vec![Outcome::found(
                OutcomeKind::ActionItem,
                format!("Follow up on item {i}"),
                Some("{P1}".into()),
                None,
                vec![StreamTime::from_secs_f64(5.0)],
            )],
        );
        ids.push(mid);
    }

    let (mut rt, library) = spawn_app(&meetings, &trash_dir, None, None);
    click(&mut rt, keys::ACTIONS);

    // Initially renders only the newest 5 meetings (12 down to 8) + Show more button.
    let newest = ids[11];
    let sixth = ids[6];
    assert!(rt.find(&format!("review-meeting-{}", newest.0)).is_some());
    assert!(rt.find(&format!("review-meeting-{}", sixth.0)).is_none());
    assert!(rt.find(keys::ACTIONS_REVIEW_MORE).is_some());

    // Scroll down to bring Show more into the viewport, then click it to reveal older meetings.
    let (lx, ly) = rt.find(keys::ACTIONS_LIST).unwrap();
    rt.wheel(lx, ly, -600.0);
    settle(&mut rt);
    click(&mut rt, keys::ACTIONS_REVIEW_MORE);
    assert!(rt.find(&format!("review-meeting-{}", sixth.0)).is_some());
    assert!(rt.find(keys::ACTIONS_REVIEW_MORE).is_none());

    // Scroll back to the top and collapse To review; empty-state hint offers Show.
    rt.wheel(lx, ly, 1000.0);
    settle(&mut rt);
    click(&mut rt, keys::ACTIONS_REVIEW_TOGGLE);
    assert!(rt.find(&format!("review-meeting-{}", newest.0)).is_none());
    assert!(rt.find(keys::ACTIONS_EMPTY_REVIEW_SHOW).is_some());
    click(&mut rt, keys::ACTIONS_EMPTY_REVIEW_SHOW);
    assert!(rt.find(&format!("review-meeting-{}", newest.0)).is_some());

    // Archiving a meeting removes it from To review; unarchiving brings it back.
    library.set_archived(newest, true);
    until(&mut rt, "archived hidden", |rt| {
        !rt.state
            .catalog
            .review_meetings
            .iter()
            .any(|m| m.meeting == newest)
    });
    library.set_archived(newest, false);
    until(&mut rt, "unarchived restored", |rt| {
        rt.state
            .catalog
            .review_meetings
            .iter()
            .any(|m| m.meeting == newest)
    });

    // Trashing a meeting removes it from To review.
    rt.update(|ui, _| ui.ask_to_trash(newest));
    settle(&mut rt);
    click(&mut rt, keys::TRASH_CONFIRM);
    until(&mut rt, "trashed removed", |rt| {
        rt.state.catalog.meeting(newest).is_none()
            && !rt
                .state
                .catalog
                .review_meetings
                .iter()
                .any(|m| m.meeting == newest)
    });
}
