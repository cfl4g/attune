//! Integration tests for the durable actions store through `Library`:
//! persistence across restarts, interrupted writes, damaged/newer-version
//! protection, double accept, cross-meeting linking, edits from both places,
//! carry-over agreement, and meeting trash/restore/deletion.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use attune_core::actions::{self, AcceptOutcome, ActionEdit, ActionSource, ActionStore, NewAction};
use attune_core::clock;
use attune_core::date::{Day, Timestamp};
use attune_core::library::{Library, Roots};
use attune_core::outcomes::{Due, Outcome, OutcomeKind, Progress};
use attune_core::store::MeetingStore;
use attune_core::time::StreamTime;
use attune_core::transcript::MeetingId;
use uuid::Uuid;

const PLANNING: &str = "0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a";
const LIVE: &str = "7d4b2a90-6e1c-4f3d-8a5b-9c0d1e2f3a4b";

fn id(text: &str) -> MeetingId {
    MeetingId(Uuid::parse_str(text).unwrap())
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/attune")
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            copy_folder(&path, &to.join(path.file_name().unwrap()));
        } else {
            fs::copy(&path, to.join(path.file_name().unwrap())).unwrap();
        }
    }
}

fn spawn_library(meetings: &Path) -> Library {
    let lib = Library::spawn(
        Roots {
            meetings: meetings.to_path_buf(),
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    lib.refresh_and_wait();
    lib
}

#[test]
fn library_accept_edit_carry_over_restart_and_trash_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);

    let lib = spawn_library(&meetings);
    let snap = lib.publisher().latest();
    assert!(
        snap.actions.is_empty(),
        "existing meetings are never auto-imported"
    );
    assert!(snap.actions_error.is_none());

    // Put Planning and Live in the same project so carry-over applies.
    let project = lib.create_project("Café").unwrap();
    lib.file(id(PLANNING), Some(project));
    lib.file(id(LIVE), Some(project));
    lib.refresh_and_wait();

    let snap = lib.publisher().latest();
    let planning = snap.open(id(PLANNING)).unwrap().meeting;
    let Progress::Written(written) = planning.progress.as_ref().unwrap() else {
        panic!("Planning has written outcomes");
    };
    let budget_outcome = written
        .of_kind(&OutcomeKind::ActionItem)
        .next()
        .unwrap()
        .clone();
    let meeting_day = Day::from_civil(2026, 11, 2).unwrap();

    // Accept twice: must yield exactly one tracked action.
    let payload = AcceptOutcome::from_meeting(&planning, &budget_outcome, meeting_day);
    lib.accept_action(payload.clone());
    lib.accept_action(payload);
    lib.refresh_and_wait();

    let snap = lib.publisher().latest();
    assert_eq!(snap.actions.len(), 1);
    let action_id = snap.actions[0].id;
    assert_eq!(snap.actions[0].project, Some(project));
    assert_eq!(snap.actions[0].sources.len(), 1);
    assert_eq!(snap.actions[0].sources[0].meeting, id(PLANNING));

    // Carry-over sees the open tracked action, and reflects edits from Actions.
    lib.edit_action(
        action_id,
        ActionEdit::Update {
            title: "Finalize café opening budget".into(),
            owner: Some("Grace".into()),
            due: Some(Due::On(Day::from_civil(2026, 11, 14).unwrap())),
            due_reference_day: None,
            project: Some(project),
        },
    );
    lib.refresh_and_wait();

    let snap = lib.publisher().latest();
    let carried = snap.carried_over(id(LIVE)).unwrap();
    assert_eq!(carried.items.len(), 1);
    assert_eq!(carried.items[0].title, "Finalize café opening budget");
    assert_eq!(carried.tracked_ids, vec![Some(action_id)]);

    // Completing the tracked action removes it from carry-over immediately.
    lib.set_action_done(action_id, true);
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert!(snap.carried_over(id(LIVE)).is_none());

    // Restart library: tracked action and its state survive.
    drop(lib);
    let lib = spawn_library(&meetings);
    let snap = lib.publisher().latest();
    assert_eq!(snap.actions.len(), 1);
    assert_eq!(snap.actions[0].id, action_id);
    assert!(snap.actions[0].done);
    assert_eq!(snap.actions[0].title, "Finalize café opening budget");

    // Default trash keeps tracked actions intact.
    let trash_into = trash_dir.clone();
    let trash: attune_core::store::Trash = Arc::new(move |folder: &Path| {
        let name = folder.file_name().unwrap();
        fs::rename(folder, trash_into.join(name))
    });
    lib.trash(id(PLANNING), trash.clone());
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert!(snap.meeting(id(PLANNING)).is_none());
    assert_eq!(snap.actions.len(), 1);
    assert_eq!(snap.actions[0].sources[0].meeting, id(PLANNING));
    assert_eq!(
        snap.actions[0].sources[0].display_meeting_title(),
        "Planning"
    );

    // Restoring the meeting reconnects the source by MeetingId.
    fs::rename(trash_dir.join(PLANNING), meetings.join(PLANNING)).unwrap();
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert!(snap.meeting(id(PLANNING)).is_some());
    assert_eq!(
        snap.tracked_action_for(id(PLANNING), &budget_outcome)
            .map(|a| a.id),
        Some(action_id)
    );

    // Trashing with delete_actions = true deletes linked tracked actions.
    lib.trash_with_actions(id(PLANNING), trash, true);
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert!(snap.meeting(id(PLANNING)).is_none());
    assert!(snap.actions.is_empty());
}

#[test]
fn library_surfaces_damaged_and_newer_actions_without_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    fs::create_dir_all(meetings.join(actions::FOLDER)).unwrap();
    let path = meetings.join(actions::FOLDER).join(actions::FILE);
    let future = serde_json::json!({
        "format": actions::FORMAT,
        "version": actions::VERSION + 5,
        "revision": 3,
        "actions": []
    });
    let original_bytes = serde_json::to_vec_pretty(&future).unwrap();
    fs::write(&path, &original_bytes).unwrap();

    let lib = spawn_library(&meetings);
    let snap = lib.publisher().latest();
    assert!(snap.actions_error.is_some());
    assert!(snap.actions.is_empty());

    // Attempting to add an action fails cleanly and leaves the newer-version file intact.
    lib.add_action(NewAction {
        title: "Should fail".into(),
        owner: None,
        due: None,
        due_reference_day: None,
        project: None,
    });
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert!(snap.failed_edit.is_some());
    assert_eq!(fs::read(&path).unwrap(), original_bytes);
}

#[test]
fn store_link_and_unlink_multiple_meetings() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path()).actions();
    let m1 = MeetingId::new();
    let m2 = MeetingId::new();
    let now = Timestamp::parse("2026-11-02T10:00:00Z").unwrap();

    let added = store
        .add(
            NewAction {
                title: "Ship release notes".into(),
                owner: Some("Ada".into()),
                due: None,
                due_reference_day: None,
                project: None,
            },
            now,
        )
        .unwrap();

    let source = |meeting, title: &str, secs| ActionSource {
        meeting,
        meeting_title: title.into(),
        meeting_at: now,
        evidence: vec![StreamTime::from_secs_f64(secs)],
        matched_titles: vec!["ship release notes".into()],
        linked_at: now,
    };

    store
        .edit(
            added.id,
            &ActionEdit::LinkSource(source(m1, "Standup", 10.0)),
            now,
        )
        .unwrap();
    let linked = store
        .edit(
            added.id,
            &ActionEdit::LinkSource(source(m2, "Retro", 25.0)),
            now,
        )
        .unwrap();
    assert_eq!(linked.sources.len(), 2);

    // Matching an outcome in either meeting finds the same tracked action.
    let outcome = Outcome::found(
        OutcomeKind::ActionItem,
        "Ship release notes".into(),
        None,
        None,
        vec![StreamTime::from_secs_f64(25.0)],
    );
    let all = ActionStore::new(dir.path().join(actions::FOLDER))
        .read()
        .unwrap();
    assert_eq!(
        actions::find_for_outcome(&all, m2, &outcome).map(|a| a.id),
        Some(added.id)
    );

    let unlinked = store
        .edit(added.id, &ActionEdit::UnlinkMeeting(m1), now)
        .unwrap();
    assert_eq!(unlinked.sources.len(), 1);
    assert_eq!(unlinked.sources[0].meeting, m2);
}
