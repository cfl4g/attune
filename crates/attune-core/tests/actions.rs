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

use attune_core::actions::{
    self, AcceptOutcome, ActionEdit, ActionSource, ActionStore, DismissOutcome, NewAction,
};
use attune_core::clock;
use attune_core::date::{Day, Timestamp};
use attune_core::library::{Catalog, Library, Roots};
use attune_core::outcomes::{
    Brief, Due, MeetingOutcomes, Outcome, OutcomeKind, Progress, SummaryFormat, Written,
};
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
        outcome_ids: Vec::new(),
        owner: None,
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

#[test]
fn finding1_same_title_different_owner_and_disjoint_evidence_stay_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let store = ActionStore::new(dir.path().join(actions::FOLDER));
    let m1 = MeetingId::new();
    let now = Timestamp::parse("2026-11-02T10:30:00Z").unwrap();
    let day = Day::from_civil(2026, 11, 2).unwrap();

    let make_item = |owner: &str, secs: f64| AcceptOutcome {
        meeting: m1,
        meeting_title: "Weekly sync".into(),
        meeting_at: now,
        meeting_day: day,
        project: None,
        outcome_id: None,
        title: "Send the report".into(),
        owner: Some(owner.into()),
        due: None,
        done: false,
        sent_to_reminders: None,
        evidence: vec![StreamTime::from_secs_f64(secs)],
        matched_titles: vec![actions::normalize_title("Send the report")],
        force_new: false,
    };

    let (first, created1) = store.accept(make_item("Ada", 10.0), now).unwrap();
    let (second, created2) = store.accept(make_item("Ben", 90.0), now).unwrap();
    assert!(created1);
    assert!(
        created2,
        "distinct owner and disjoint evidence must create a second action"
    );
    assert_ne!(first.id, second.id);
    assert_eq!(store.read().unwrap().len(), 2);

    // Completing the first leaves the second open.
    store
        .edit(first.id, &ActionEdit::SetDone(true), now)
        .unwrap();
    let all = store.read().unwrap();
    assert!(all.iter().find(|a| a.id == first.id).unwrap().done);
    assert!(!all.iter().find(|a| a.id == second.id).unwrap().done);
}

#[test]
fn finding2_reworded_regeneration_with_same_evidence_does_not_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let store = ActionStore::new(dir.path().join(actions::FOLDER));
    let m1 = MeetingId::new();
    let now = Timestamp::parse("2026-11-02T10:30:00Z").unwrap();
    let day = Day::from_civil(2026, 11, 2).unwrap();

    let first_item = AcceptOutcome {
        meeting: m1,
        meeting_title: "Planning".into(),
        meeting_at: now,
        meeting_day: day,
        project: None,
        outcome_id: None,
        title: "Draft budget".into(),
        owner: Some("Ada".into()),
        due: None,
        done: false,
        sent_to_reminders: None,
        evidence: vec![StreamTime::from_secs_f64(10.0)],
        matched_titles: vec![actions::normalize_title("Draft budget")],
        force_new: false,
    };
    let (first, created1) = store.accept(first_item, now).unwrap();
    assert!(created1);
    store
        .edit(first.id, &ActionEdit::SetDone(true), now)
        .unwrap();

    // Regenerated with reworded title and identical evidence.
    let reworded_outcome = Outcome::found(
        OutcomeKind::ActionItem,
        "Prepare the budget".into(),
        Some("Ada".into()),
        None,
        vec![StreamTime::from_secs_f64(10.0)],
    );
    let all = store.read().unwrap();
    assert_eq!(
        actions::find_for_outcome(&all, m1, &reworded_outcome).map(|a| a.id),
        Some(first.id),
        "same evidence on 1-to-1 regeneration must resolve to the completed tracked action"
    );

    let reworded_accept = AcceptOutcome {
        meeting: m1,
        meeting_title: "Planning".into(),
        meeting_at: now,
        meeting_day: day,
        project: None,
        outcome_id: None,
        title: "Prepare the budget".into(),
        owner: Some("Ada".into()),
        due: None,
        done: false,
        sent_to_reminders: None,
        evidence: vec![StreamTime::from_secs_f64(10.0)],
        matched_titles: vec![actions::normalize_title("Prepare the budget")],
        force_new: false,
    };
    let (again, created2) = store.accept(reworded_accept, now).unwrap();
    assert!(
        !created2,
        "reworded same-evidence outcome must not duplicate"
    );
    assert_eq!(again.id, first.id);
    assert!(again.done);
}

#[test]
fn finding3_delete_for_meeting_keeps_shared_actions_and_deletes_sole_source_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = ActionStore::new(dir.path().join(actions::FOLDER));
    let m1 = MeetingId::new();
    let m2 = MeetingId::new();
    let now = Timestamp::parse("2026-11-02T10:30:00Z").unwrap();
    let day = Day::from_civil(2026, 11, 2).unwrap();

    let accept_in = |meeting: MeetingId, title: &str, secs: f64| AcceptOutcome {
        meeting,
        meeting_title: "Meeting".into(),
        meeting_at: now,
        meeting_day: day,
        project: None,
        outcome_id: None,
        title: title.into(),
        owner: None,
        due: None,
        done: false,
        sent_to_reminders: None,
        evidence: vec![StreamTime::from_secs_f64(secs)],
        matched_titles: vec![actions::normalize_title(title)],
        force_new: false,
    };

    let (sole, _) = store
        .accept(accept_in(m1, "Sole action", 5.0), now)
        .unwrap();
    let (shared, _) = store
        .accept(accept_in(m1, "Shared action", 15.0), now)
        .unwrap();
    store
        .edit(
            shared.id,
            &ActionEdit::LinkSource(ActionSource {
                meeting: m2,
                meeting_title: "Follow-up".into(),
                meeting_at: now,
                outcome_ids: Vec::new(),
                owner: None,
                evidence: vec![StreamTime::from_secs_f64(20.0)],
                matched_titles: vec!["shared action".into()],
                linked_at: now,
            }),
            now,
        )
        .unwrap();

    let removed = store.delete_for_meeting(m1).unwrap();
    assert_eq!(removed, 1, "only the sole-source action should be deleted");
    let remaining = store.read().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, shared.id);
    assert_ne!(remaining[0].id, sole.id);
}

#[test]
fn finding4_trash_checks_actions_store_first_and_reports_post_trash_failure_clearly() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);

    let lib = spawn_library(&meetings);
    let snap = lib.publisher().latest();
    let planning = snap.open(id(PLANNING)).unwrap().meeting;
    let Progress::Written(written) = planning.progress.as_ref().unwrap() else {
        panic!("Planning has written outcomes");
    };
    let outcome = written
        .of_kind(&OutcomeKind::ActionItem)
        .next()
        .unwrap()
        .clone();
    let payload =
        AcceptOutcome::from_meeting(&planning, &outcome, Day::from_civil(2026, 11, 2).unwrap());
    lib.accept_action(payload);
    lib.refresh_and_wait();
    assert_eq!(lib.publisher().latest().actions.len(), 1);

    // Part A: if actions.json is already unreadable, trashing with delete_actions=true
    // must refuse BEFORE moving the meeting.
    let actions_path = meetings.join(actions::FOLDER).join(actions::FILE);
    let saved_actions = fs::read(&actions_path).unwrap();
    fs::write(&actions_path, b"{damaged").unwrap();

    let trash_into = trash_dir.clone();
    let trash_normal: attune_core::store::Trash = Arc::new(move |folder: &Path| {
        let name = folder.file_name().unwrap();
        fs::rename(folder, trash_into.join(name))
    });
    lib.trash_with_actions(id(PLANNING), trash_normal, true);
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert!(
        snap.meeting(id(PLANNING)).is_some(),
        "meeting must NOT be moved to Trash when Actions store is already unusable"
    );
    assert!(snap.failed_edit.is_some());

    // Restore valid actions.json for Part B.
    fs::write(&actions_path, &saved_actions).unwrap();
    lib.refresh_and_wait();

    // Part B: failure AFTER a successful trash move (simulate store becoming unreadable
    // right as the trash move completes).
    let trash_into_b = trash_dir.clone();
    let actions_path_b = actions_path.clone();
    let trash_then_break: attune_core::store::Trash = Arc::new(move |folder: &Path| {
        let name = folder.file_name().unwrap();
        fs::rename(folder, trash_into_b.join(name))?;
        fs::write(&actions_path_b, b"{broken after trash")?;
        Ok(())
    });
    lib.trash_with_actions(id(PLANNING), trash_then_break, true);
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert!(snap.meeting(id(PLANNING)).is_none(), "meeting was trashed");
    let failed = snap
        .failed_edit
        .as_ref()
        .expect("partial failure must be reported");
    assert!(
        failed.reason.contains("moved to the Trash") && failed.reason.contains("Actions page"),
        "partial failure must explain meeting moved to Trash, actions kept, and can be deleted from Actions page; got: {}",
        failed.reason
    );
}

fn swift_fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/swift")
}

#[test]
fn review_index_includes_old_and_swift_meetings_excludes_archived_trashed_and_caches_scans() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let swift_dir = dir.path().join("Swift");
    let trash_dir = dir.path().join("Trash");
    fs::create_dir_all(&trash_dir).unwrap();
    copy_folder(&fixtures(), &meetings);
    copy_folder(&swift_fixtures(), &swift_dir);

    // Make the Swift Pricing call's action item open (`isDone: false`) so it
    // appears in To review, and verify its session.json is never modified.
    let pricing_session = swift_dir
        .join("Pricing call 04.11.2026 14.00")
        .join("session.json");
    let original_swift = fs::read_to_string(&pricing_session)
        .unwrap()
        .replace("\"isDone\" : true", "\"isDone\" : false");
    fs::write(&pricing_session, &original_swift).unwrap();

    // Verify Catalog::scan caches `review_meetings` across unchanged scans (Arc::ptr_eq).
    let mut catalog = Catalog::new(Roots {
        meetings: meetings.clone(),
        swift: Some(swift_dir.clone()),
    });
    let first_scan = catalog.scan();
    let second_scan = catalog.scan();
    assert!(
        Arc::ptr_eq(&first_scan.review_meetings, &second_scan.review_meetings),
        "idle rescans must reuse the precomputed review index without rebuilding"
    );
    // Pricing call (2026-11-04) is newer than Planning (2026-11-02).
    assert_eq!(first_scan.review_meetings.len(), 2);
    assert_eq!(
        first_scan.review_meetings[0].display_title(),
        "Pricing call"
    );
    assert_eq!(
        first_scan.review_meetings[0].items[0].title,
        "Send Grace the contract"
    );
    assert_eq!(
        first_scan.review_meetings[0].items[0].owner.as_deref(),
        Some("Ada")
    );
    assert_eq!(first_scan.review_meetings[1].display_title(), "Planning");

    // Now test through Library: dismiss the Swift item -> survives restart, Swift file untouched.
    let lib = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: Some(swift_dir.clone()),
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    let pricing_id = snap.review_meetings[0].meeting;
    let pricing_meeting = snap.open(pricing_id).unwrap().meeting;
    let swift_outcome = snap.review_meetings[0].items[0].outcome.clone();

    let dismiss_payload = DismissOutcome::from_meeting(&pricing_meeting, &swift_outcome);
    let dismiss_id = dismiss_payload.id;
    lib.dismiss_outcome(dismiss_payload);
    lib.refresh_and_wait();

    let snap = lib.publisher().latest();
    assert_eq!(
        snap.review_meetings.len(),
        1,
        "dismissed Swift item disappears from To review"
    );
    assert_eq!(snap.dismissed_reviews.len(), 1);
    assert_eq!(snap.dismissed_reviews[0].id, dismiss_id);
    assert_eq!(
        fs::read_to_string(&pricing_session).unwrap(),
        original_swift,
        "read-only Swift session.json must never be modified on dismiss"
    );

    // Restart: Swift dismissal stays hidden.
    drop(lib);
    let lib = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: Some(swift_dir.clone()),
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    lib.refresh_and_wait();
    let snap = lib.publisher().latest();
    assert_eq!(snap.review_meetings.len(), 1);
    assert_eq!(snap.dismissed_reviews.len(), 1);

    // Undismiss restores the Swift item to To review.
    lib.undismiss_outcome(dismiss_id);
    lib.refresh_and_wait();
    assert_eq!(lib.publisher().latest().review_meetings.len(), 2);

    // Archiving Planning hides it from To review; unarchiving brings it back.
    lib.set_archived(id(PLANNING), true);
    lib.refresh_and_wait();
    assert!(
        !lib.publisher()
            .latest()
            .review_meetings
            .iter()
            .any(|m| m.meeting == id(PLANNING))
    );
    lib.set_archived(id(PLANNING), false);
    lib.refresh_and_wait();
    assert!(
        lib.publisher()
            .latest()
            .review_meetings
            .iter()
            .any(|m| m.meeting == id(PLANNING))
    );

    // Dismissing Planning's item stamps its OutcomeId and survives unambiguous regeneration.
    let snap = lib.publisher().latest();
    let planning_meeting = snap.open(id(PLANNING)).unwrap().meeting;
    let planning_outcome = snap
        .review_meetings
        .iter()
        .find(|m| m.meeting == id(PLANNING))
        .unwrap()
        .items[0]
        .outcome
        .clone();
    lib.dismiss_outcome(DismissOutcome::from_meeting(
        &planning_meeting,
        &planning_outcome,
    ));
    lib.refresh_and_wait();
    assert!(
        !lib.publisher()
            .latest()
            .review_meetings
            .iter()
            .any(|m| m.meeting == id(PLANNING))
    );

    // Regenerate Planning with reworded title on the same single passage [5.0s].
    let store = MeetingStore::new(&meetings);
    let mut regen = MeetingOutcomes::new(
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
    regen.add_summary(
        SummaryFormat::Standard,
        vec![],
        Timestamp::parse("2026-11-06T10:00:00Z").unwrap(),
    );
    store.save_outcomes(id(PLANNING), &regen).unwrap();
    lib.refresh_and_wait();
    assert!(
        !lib.publisher()
            .latest()
            .review_meetings
            .iter()
            .any(|m| m.meeting == id(PLANNING)),
        "dismissed single-passage item stays hidden after unambiguous regeneration"
    );

    // Trashing Planning removes it cleanly (and never re-surfaces it).
    let trash_into = trash_dir.clone();
    let trash: attune_core::store::Trash = Arc::new(move |folder: &Path| {
        let name = folder.file_name().unwrap();
        fs::rename(folder, trash_into.join(name))
    });
    lib.trash(id(PLANNING), trash);
    lib.refresh_and_wait();
    assert!(
        !lib.publisher()
            .latest()
            .dismissed_reviews
            .iter()
            .any(|d| d.meeting == id(PLANNING)),
        "trashed meeting leaves Dismissed restore list too"
    );
}
