//! The meeting library: reading old Swift packages read only, the catalog
//! of both apps' meetings, search, and the library thread's publication.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use attune_core::clock;
use attune_core::correction::TranscriptEdit;
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::ledger::TranscriptLedger;
use attune_core::library::{Catalog, Field, Library, LibrarySnapshot, Roots};
use attune_core::meeting::{Origin, SavedMeeting, Status};
use attune_core::notes::{Note, NoteEdit};
use attune_core::outcomes::{
    Brief, Due, LoopKind, Made, MeetingOutcomes, Outcome, OutcomeEdit, OutcomeKind, Progress,
    SectionBody, SummaryEdit, SummaryFormat, SummarySection, SummaryVersion, Written,
};
use attune_core::projects::{CaptureDefaults, Source};
use attune_core::store::{self, MeetingStore, SpeakerEdit, Stage};
use attune_core::time::StreamTime;
use attune_core::topics::{AgendaProgress, ClosedLoop, MapDetails, Theme, Topic, Visit};
use attune_core::transcript::{MeetingId, SpeakerId, TurnId, Word};
use uuid::Uuid;

const SWIFT_PACKAGE: &str = "Launch sync 21.10.2026 09.00";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/swift")
}

/// A copy of the synthetic Swift sessions folder, so a test can prove it
/// changed nothing.
fn swift_root(dir: &Path) -> PathBuf {
    let root = dir.join("Sessions");
    let package = root.join(SWIFT_PACKAGE);
    fs::create_dir_all(&package).unwrap();
    fs::copy(
        fixtures().join(SWIFT_PACKAGE).join("session.json"),
        package.join("session.json"),
    )
    .unwrap();
    root
}

/// Every file under `root` with its bytes.
fn snapshot_files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).unwrap()
}

/// Saves an Attune meeting with `sentences` (one speaker each, a second
/// apart per word), created at `created`, in stage `stage`.
fn save_meeting(
    store: &MeetingStore,
    created: &str,
    title: &str,
    sentences: &[(u32, &str)],
    stage: Stage,
) -> MeetingId {
    let id = MeetingId::new();
    let claim = store
        .create(id, Timestamp::parse(created).unwrap(), Language::English)
        .unwrap();
    let mut ledger = TranscriptLedger::new();
    let mut words = Vec::new();
    let mut segments = Vec::new();
    let mut at = 0;
    for (speaker, sentence) in sentences {
        let from = at;
        for text in sentence.split_whitespace() {
            words.push(Word::new(
                text,
                StreamTime::from_millis(at),
                StreamTime::from_millis(at + 400),
            ));
            at += 500;
        }
        segments.push(attune_core::transcript::SpeakerSegment {
            speaker: SpeakerId(*speaker),
            start: StreamTime::from_millis(from),
            end: StreamTime::from_millis(at),
        });
        at += 4_000;
    }
    ledger.apply(&attune_core::engine::EngineEvent::Speaker(
        attune_core::engine::SpeakerEvent::Segments {
            closed: segments,
            open: vec![],
        },
    ));
    ledger.promote(&words);
    let mut document = claim.read().unwrap().unwrap();
    document.title = title.into();
    document.set_transcript(&ledger.state());
    document.stage = stage;
    claim
        .save(&mut document, Timestamp::parse(created).unwrap())
        .unwrap();
    id
}

#[test]
fn swift_meeting_reads_as_the_swift_app_shows_it_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = swift_root(dir.path());
    let before = snapshot_files(&root);

    let meeting = SavedMeeting::open(&root.join(SWIFT_PACKAGE))
        .expect("a meeting")
        .unwrap();
    assert_eq!(meeting.origin, Origin::Swift);
    assert_eq!(meeting.id.0, uuid("6F9619FF-8B86-4011-B42D-00C04FC964FF"));
    assert_eq!(meeting.title, "Launch sync");
    assert_eq!(
        meeting.created_at,
        Timestamp::parse("2026-10-21T09:00:00Z").unwrap()
    );
    assert_eq!(meeting.status, Status::Final, "lifecycle ready");

    // Sorted by start, corrections applied, speakers by participant.
    let shown: Vec<(TurnId, String, String)> = meeting
        .turns
        .iter()
        .map(|t| (t.id, meeting.speaker_name(t.speaker), t.final_text()))
        .collect();
    let expected = [
        (1, "Ada", "Good morning, everyone."),
        (2, "Grace", "Can we move the launch to Thursday?"),
        (3, "Speaker 3", "Thursday works for the café team."),
        (4, "Grace", "Agreed."),
    ];
    assert_eq!(
        shown,
        expected
            .iter()
            .map(|(id, who, text)| (TurnId(*id), who.to_string(), text.to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(meeting.turns[1].start(), StreamTime::from_millis(5_000));
    assert_eq!(meeting.turns[1].end(), StreamTime::from_millis(9_000));
    assert_eq!(meeting.turns[1].speaker, meeting.turns[3].speaker);
    assert_eq!(meeting.passages().len(), 4);

    // Swift turn UUIDs map to Attune turn IDs and back.
    let corrected = uuid("B3E1A6F2-5C4D-4B8A-9E7F-1D2C3B4A5E60");
    assert_eq!(meeting.turn_for_swift(corrected), Some(TurnId(2)));
    assert_eq!(meeting.swift_uuid(TurnId(2)), Some(corrected));
    assert_eq!(meeting.swift_uuid(TurnId(4)), None, "that turn had no UUID");
    assert_eq!(meeting.turn_for_swift(Uuid::nil()), None);

    assert_eq!(snapshot_files(&root), before, "nothing written or created");
}

#[test]
fn swift_meeting_from_a_newer_app_is_listed_as_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Sessions");
    let package = root.join("Future meeting");
    fs::create_dir_all(&package).unwrap();
    let text = fs::read_to_string(fixtures().join(SWIFT_PACKAGE).join("session.json"))
        .unwrap()
        .replace("\"schemaVersion\" : 3", "\"schemaVersion\" : 4");
    fs::write(package.join("session.json"), text).unwrap();

    let snapshot = Catalog::new(Roots {
        meetings: dir.path().join("Meetings"),
        swift: Some(root),
    })
    .scan();
    assert!(snapshot.meetings.is_empty());
    assert_eq!(snapshot.skipped.len(), 1);
    assert!(
        snapshot.skipped[0].reason.contains("newer Swift Attune"),
        "{:?}",
        snapshot.skipped
    );
}

struct Folders {
    _dir: tempfile::TempDir,
    store: MeetingStore,
    roots: Roots,
    planning: MeetingId,
    review: MeetingId,
}

fn folders() -> Folders {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let planning = save_meeting(
        &store,
        "2026-11-02T10:00:00Z",
        "Planning",
        &[
            (0, "Let us plan the café opening."),
            (1, "The budget review is next week."),
        ],
        Stage::Final,
    );
    let review = save_meeting(
        &store,
        "2026-11-05T15:30:00Z",
        "",
        &[(0, "Budget review notes. The budget is fine.")],
        Stage::Live,
    );
    let roots = Roots {
        meetings: store.root().to_path_buf(),
        swift: Some(swift_root(dir.path())),
    };
    Folders {
        _dir: dir,
        store,
        roots,
        planning,
        review,
    }
}

#[test]
fn catalog_lists_both_apps_meetings_newest_first() {
    let folders = folders();
    let snapshot = Catalog::new(folders.roots.clone()).scan();
    let listed: Vec<(&str, Origin, &Status, Vec<String>)> = snapshot
        .meetings
        .iter()
        .map(|m| (m.display_title(), m.origin, &m.status, m.speakers.clone()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                "Untitled meeting",
                Origin::Attune,
                &Status::Live,
                vec!["Speaker 1".to_string()]
            ),
            (
                "Planning",
                Origin::Attune,
                &Status::Final,
                vec!["Speaker 1".to_string(), "Speaker 2".to_string()]
            ),
            (
                "Launch sync",
                Origin::Swift,
                &Status::Final,
                vec![
                    "Ada".to_string(),
                    "Grace".to_string(),
                    "Speaker 3".to_string()
                ]
            ),
        ]
    );
    assert_eq!(snapshot.meetings[0].id, folders.review);
    assert_eq!(
        snapshot.meetings[2].duration,
        StreamTime::from_millis(21_000)
    );
    assert!(snapshot.skipped.is_empty());

    let prefix = &folders.planning.0.to_string()[..8];
    assert_eq!(snapshot.find(prefix).unwrap().id, folders.planning);
    assert!(snapshot.find("abc").is_err(), "too short to be a prefix");
}

#[test]
fn search_matches_every_word_in_one_field_ignoring_case_and_accents() {
    let folders = folders();
    let snapshot = Catalog::new(folders.roots.clone()).scan();

    let results = snapshot.search("CAFE");
    let found: Vec<MeetingId> = results.iter().map(|r| r.meeting).collect();
    let swift = MeetingId(uuid("6F9619FF-8B86-4011-B42D-00C04FC964FF"));
    assert_eq!(found, [folders.planning, swift], "newest first");
    assert_eq!(
        results[1].hits[0].field,
        Field::Passage {
            id: attune_core::transcript::PassageId(TurnId(3)),
            start: StreamTime::from_millis(12_000),
            speaker: "Speaker 3".into(),
        }
    );
    assert_eq!(
        results[1].hits[0].snippet,
        "Thursday works for the café team."
    );

    // Both words in one passage, not spread over two.
    let both = snapshot.search("budget fine");
    assert_eq!(
        both.iter().map(|r| r.meeting).collect::<Vec<_>>(),
        [folders.review]
    );
    assert!(snapshot.search("plan thursday").is_empty());

    // Titles and speakers are fields too.
    let title = snapshot.search("planning");
    assert_eq!(title[0].hits[0].field, Field::Title);
    let speaker = snapshot.search("grace");
    assert_eq!(speaker[0].meeting, swift);
    assert_eq!(speaker[0].hits[0].field, Field::Speakers);
    assert!(snapshot.search("   ").is_empty());
}

#[test]
fn search_shows_a_snippet_around_the_match_in_a_long_passage() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let long = format!(
        "{} the quarterly forecast {}",
        "words before ".repeat(12),
        "words after ".repeat(12)
    );
    save_meeting(
        &store,
        "2026-11-01T08:00:00Z",
        "",
        &[(0, &long)],
        Stage::Final,
    );
    let snapshot = Catalog::new(Roots {
        meetings: dir.path().to_path_buf(),
        swift: None,
    })
    .scan();
    let snippet = &snapshot.search("forecast")[0].hits[0].snippet;
    assert!(
        snippet.starts_with('…') && snippet.ends_with('…'),
        "{snippet}"
    );
    assert!(snippet.contains("the quarterly forecast"), "{snippet}");
    assert!(snippet.chars().count() <= 132, "{snippet}");
}

fn wait_for(library: &Library, done: impl Fn(&LibrarySnapshot) -> bool) -> Arc<LibrarySnapshot> {
    let (woke, wakes) = mpsc::channel();
    library.publisher().subscribe(move || {
        woke.send(()).ok();
    });
    loop {
        let latest = library.publisher().latest();
        if done(&latest) {
            return latest;
        }
        assert!(
            wakes.recv_timeout(Duration::from_secs(10)).is_ok(),
            "timed out at revision {}",
            library.publisher().latest().revision
        );
    }
}

#[test]
fn library_thread_publishes_changes_on_refresh_and_nothing_otherwise() {
    let folders = folders();
    // A long interval: only refreshes rescan during the test.
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let first = wait_for(&library, |s| s.loaded);
    assert_eq!(first.meetings.len(), 3);

    // Nothing changed: a refresh finishes its scan and publishes nothing new.
    library.refresh_and_wait();
    assert_eq!(
        library.publisher().latest().revision,
        first.revision,
        "the unchanged refresh published nothing"
    );
    let added = save_meeting(
        &folders.store,
        "2026-11-07T12:00:00Z",
        "Retro",
        &[(0, "What went well.")],
        Stage::Final,
    );
    library.refresh();
    let next = wait_for(&library, |s| s.meeting(added).is_some());
    assert_eq!(
        next.revision,
        first.revision + 1,
        "one publication: the unchanged refresh published nothing"
    );
    assert_eq!(next.meetings[0].display_title(), "Retro");
    assert_eq!(next.search("went well")[0].meeting, added);

    // A changed meeting is read again.
    let claim = folders.store.claim(folders.review).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.title = "Budget review".into();
    claim.save(&mut document, Timestamp::from_unix(1)).unwrap();
    drop(claim);
    library.refresh();
    let renamed = wait_for(&library, |s| {
        s.meeting(folders.review)
            .is_some_and(|m| m.title == "Budget review")
    });
    assert_eq!(
        renamed.search("budget review")[0].hits[0].field,
        Field::Title
    );
}

#[test]
fn library_thread_trashes_a_saved_meeting_and_refuses_one_being_finished() {
    let folders = folders();
    let bin = folders._dir.path().join("Trash");
    fs::create_dir(&bin).unwrap();
    let into = bin.clone();
    let trash: store::Trash =
        Arc::new(move |folder: &Path| fs::rename(folder, into.join(folder.file_name().unwrap())));
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);

    library.trash(folders.planning, trash.clone());
    let gone = wait_for(&library, |s| s.meeting(folders.planning).is_none());
    assert!(
        gone.search("café opening")
            .iter()
            .all(|hit| hit.meeting != folders.planning),
        "out of search"
    );
    assert!(gone.open(folders.planning).is_none());
    assert!(
        bin.join(folders.planning.0.to_string())
            .join("meeting.json")
            .is_file()
    );
    assert_eq!(gone.failed_edit, None);

    // Saved at Stop, its final pass still to run: it stays, and says why.
    library.trash(folders.review, trash.clone());
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    let failed = refused.failed_edit.as_ref().unwrap();
    assert_eq!(failed.meeting, Some(folders.review));
    assert!(
        failed
            .reason
            .starts_with("it is recording or its final transcript is being made"),
        "{}",
        failed.reason
    );
    assert!(refused.meeting(folders.review).is_some());

    // A read-only meeting is never moved.
    let read_only = refused
        .meetings
        .iter()
        .find(|m| m.origin != Origin::Attune)
        .unwrap()
        .clone();
    library.trash(read_only.id, trash);
    let kept = wait_for(&library, |s| {
        s.failed_edit
            .as_ref()
            .is_some_and(|f| f.meeting == Some(read_only.id))
    });
    assert!(kept.meeting(read_only.id).is_some());
    assert!(read_only.folder.is_dir());
    assert_eq!(
        fs::read_dir(&bin).unwrap().count(),
        1,
        "only the first moved"
    );
}

#[test]
fn catalog_reads_the_topics_a_live_map_saves_while_the_final_pass_holds_the_meeting() {
    let folders = folders();
    let mut catalog = Catalog::new(folders.roots.clone());
    let before = catalog.scan().open(folders.review).unwrap();
    assert!(before.meeting.topics.is_empty(), "nothing mapped yet");

    let topics = vec![Topic {
        label: "Budget review".into(),
        summary: Some("{P1} says the budget is fine.".into()),
        visits: vec![Visit {
            start: StreamTime::ZERO,
            end: StreamTime::from_millis(4_000),
        }],
    }];
    // The final pass holds the package; the Live Map's topics never wait.
    let final_pass = folders.store.claim(folders.review).unwrap();
    folders
        .store
        .save_topics(folders.review, &topics, &Default::default())
        .unwrap();
    let after = catalog.scan().open(folders.review).unwrap();
    assert_eq!(after.meeting.topics, topics);
    drop(final_pass);

    // A package that does not exist is not made for its topics.
    let missing = MeetingId::new();
    assert!(
        folders
            .store
            .save_topics(missing, &topics, &Default::default())
            .is_err()
    );
    assert!(!folders.store.folder(missing).exists());

    // A topics file this build cannot read leaves the meeting readable.
    fs::write(
        folders.store.folder(folders.review).join("topics.json"),
        r#"{"format":"attune-rs topics","version":99,"topics":[]}"#,
    )
    .unwrap();
    let newer = catalog.scan().open(folders.review).unwrap();
    assert!(newer.meeting.topics.is_empty());
    assert_eq!(newer.meeting.title, "");
}

#[test]
fn catalog_reads_a_meetings_outcomes_from_pending_to_written() {
    let folders = folders();
    let mut catalog = Catalog::new(folders.roots.clone());
    assert_eq!(
        catalog
            .scan()
            .open(folders.review)
            .unwrap()
            .meeting
            .progress,
        None
    );

    let brief = Brief {
        meeting_type: attune_core::meeting_types::MeetingType::general(),
        ..Brief::default()
    };
    let mut outcomes = MeetingOutcomes {
        summaries: Vec::new(),
        brief,
        progress: Progress::Pending,
    };
    folders
        .store
        .save_outcomes(folders.review, &outcomes)
        .unwrap();
    let pending = catalog.scan().open(folders.review).unwrap();
    assert_eq!(pending.meeting.brief, outcomes.brief);
    assert_eq!(pending.meeting.progress, Some(Progress::Pending));

    outcomes.progress = Progress::Written(Written {
        outcomes: vec![Outcome {
            id: None,
            kind: OutcomeKind::ActionItem,
            title: "Send {P2} the budget".into(),
            owner: Some("{P1}".into()),
            due: Some("by Friday".into()),
            evidence: vec![StreamTime::from_millis(2_000)],
            done: false,
            removed: false,
            edited: false,
            suggested_title: None,
            suggested_kind: None,
            sent_to_reminders: None,
        }],
        title: None,
        missing: None,
        ..Written::default()
    });
    outcomes.summaries = first_summary(vec![SummarySection {
        title: "Overview".into(),
        body: SectionBody::Written("The budget is fine.".into()),
    }]);
    // Written beside a final pass that holds the package, as topics are.
    let final_pass = folders.store.claim(folders.review).unwrap();
    folders
        .store
        .save_outcomes(folders.review, &outcomes)
        .unwrap();
    drop(final_pass);
    let written = catalog.scan().open(folders.review).unwrap();
    assert_eq!(written.meeting.progress.as_ref(), Some(&outcomes.progress));

    // A file this build cannot read leaves the meeting readable without them.
    fs::write(
        folders.store.folder(folders.review).join("outcomes.json"),
        r#"{"format":"attune-rs outcomes","version":99}"#,
    )
    .unwrap();
    let newer = catalog.scan().open(folders.review).unwrap();
    assert_eq!(newer.meeting.progress, None);
    assert!(!newer.meeting.turns.is_empty());
}

#[test]
fn library_shows_a_meeting_being_recorded_and_an_interrupted_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let recording = MeetingId::new();
    let _held = store
        .create(
            recording,
            Timestamp::from_unix(2_000_000_000),
            Language::English,
        )
        .unwrap();
    let interrupted = MeetingId::new();
    drop(
        store
            .create(
                interrupted,
                Timestamp::from_unix(1_900_000_000),
                Language::English,
            )
            .unwrap(),
    );
    let snapshot = Catalog::new(Roots {
        meetings: dir.path().to_path_buf(),
        swift: None,
    })
    .scan();
    assert_eq!(
        snapshot
            .meetings
            .iter()
            .map(|m| (m.id, m.status.clone()))
            .collect::<Vec<_>>(),
        [
            (recording, Status::Recording),
            (interrupted, Status::Interrupted)
        ]
    );
}

/// Who speaks each passage of `meeting` in the library, by name.
fn voices(snapshot: &LibrarySnapshot, meeting: MeetingId) -> Vec<String> {
    let open = snapshot.open(meeting).unwrap();
    open.passages
        .iter()
        .map(|p| open.meeting.speaker_name(p.speaker))
        .collect()
}

#[test]
fn library_renames_and_merges_a_final_meetings_voices_and_publishes_them() {
    let folders = folders();
    let standup = save_meeting(
        &folders.store,
        "2026-11-06T09:00:00Z",
        "Standup",
        &[
            (0, "Morning all."),
            (1, "I fixed the build."),
            (2, "I am on the release."),
            (1, "Then I will review it."),
        ],
        Stage::Final,
    );
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let first = wait_for(&library, |s| s.loaded);
    assert_eq!(
        voices(&first, standup),
        ["Speaker 1", "Speaker 2", "Speaker 3", "Speaker 2"]
    );
    let turn_ids: Vec<TurnId> = first
        .open(standup)
        .unwrap()
        .meeting
        .turns
        .iter()
        .map(|t| t.id)
        .collect();

    library.edit(
        standup,
        SpeakerEdit::Rename {
            speaker: SpeakerId(1),
            name: "  Grace ".into(),
        },
    );
    let renamed = wait_for(&library, |s| {
        voices(s, standup)
            .get(1)
            .is_some_and(|name| name == "Grace")
    });
    assert_eq!(
        voices(&renamed, standup),
        ["Speaker 1", "Grace", "Speaker 3", "Grace"]
    );
    assert_eq!(renamed.failed_edit, None);
    // Search finds the voice by its new name.
    let found = renamed.search("grace");
    assert_eq!(found[0].meeting, standup);
    assert_eq!(found[0].hits[0].field, Field::Speakers);

    // Speaker 3 was Grace too: merged, the voice is gone and its words are
    // Grace's, in turns that keep their IDs.
    library.edit(
        standup,
        SpeakerEdit::Merge {
            from: SpeakerId(2),
            into: SpeakerId(1),
        },
    );
    let merged = wait_for(&library, |s| {
        !voices(s, standup).contains(&"Speaker 3".to_string())
    });
    assert_eq!(
        voices(&merged, standup),
        ["Speaker 1", "Grace", "Grace", "Grace"]
    );
    let open = merged.open(standup).unwrap();
    assert_eq!(
        open.meeting.turns.iter().map(|t| t.id).collect::<Vec<_>>(),
        turn_ids
    );
    assert_eq!(
        open.passages.iter().map(|p| p.text()).collect::<Vec<_>>(),
        [
            "Morning all.",
            "I fixed the build.",
            "I am on the release.",
            "Then I will review it."
        ]
    );
    assert_eq!(
        merged.meeting(standup).unwrap().speakers,
        ["Speaker 1", "Grace"]
    );

    // Both edits are saved: a fresh read of the folder shows them.
    let reread = SavedMeeting::open(&folders.store.folder(standup))
        .unwrap()
        .unwrap();
    assert_eq!(reread.speaker_name(Some(SpeakerId(1))), "Grace");
    assert!(reread.turns.iter().all(|t| t.speaker != Some(SpeakerId(2))));
    let document = folders.store.read(standup).unwrap().unwrap();
    assert_eq!(document.version, store::VERSION);
    assert!(
        document
            .speakers
            .remaps
            .iter()
            .any(|r| (r.from, r.into) == (SpeakerId(2), SpeakerId(1))),
        "the merge is kept as a remap, so the ledger assembles it again the same way"
    );

    // An empty name takes the name away.
    library.edit(
        standup,
        SpeakerEdit::Rename {
            speaker: SpeakerId(1),
            name: " ".into(),
        },
    );
    let cleared = wait_for(&library, |s| voices(s, standup)[1] == "Speaker 2");
    assert_eq!(cleared.failed_edit, None);
}

#[test]
fn library_refuses_to_edit_a_meeting_whose_final_pass_is_still_to_run() {
    let folders = folders();
    let before = folders.store.read(folders.review).unwrap().unwrap();
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);
    library.edit(
        folders.review,
        SpeakerEdit::Rename {
            speaker: SpeakerId(0),
            name: "Ada".into(),
        },
    );
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    let failed = refused.failed_edit.clone().unwrap();
    assert_eq!(failed.meeting, Some(folders.review));
    assert!(failed.reason.contains("not ready"), "{}", failed.reason);
    assert_eq!(folders.store.read(folders.review).unwrap().unwrap(), before);

    // The same edit refused again is published again, as a new failure.
    library.edit(
        folders.review,
        SpeakerEdit::Rename {
            speaker: SpeakerId(0),
            name: "Ada".into(),
        },
    );
    let again = wait_for(&library, |s| {
        s.failed_edit.as_ref().is_some_and(|f| f.edit == 2)
    });
    assert_eq!(again.failed_edit.clone().unwrap().reason, failed.reason);

    // Merging a voice into itself, or one that does not speak, is refused too.
    for (from, into) in [(0, 0), (5, 0)] {
        library.edit(
            folders.planning,
            SpeakerEdit::Merge {
                from: SpeakerId(from),
                into: SpeakerId(into),
            },
        );
    }
    let refused = wait_for(&library, |s| {
        s.failed_edit
            .as_ref()
            .is_some_and(|f| f.meeting == Some(folders.planning))
    });
    assert!(
        refused
            .failed_edit
            .clone()
            .unwrap()
            .reason
            .contains("can't be merged")
    );
}

#[test]
fn library_never_writes_to_a_swift_meeting_it_is_asked_to_edit() {
    let folders = folders();
    let swift = folders.roots.swift.clone().unwrap();
    let before = snapshot_files(&swift);
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let first = wait_for(&library, |s| s.loaded);
    let launch = first
        .meetings
        .iter()
        .find(|m| m.origin == Origin::Swift)
        .unwrap()
        .id;
    library.edit(
        launch,
        SpeakerEdit::Rename {
            speaker: SpeakerId(0),
            name: "Someone".into(),
        },
    );
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    assert_eq!(refused.failed_edit.clone().unwrap().meeting, Some(launch));
    assert_eq!(snapshot_files(&swift), before, "nothing written or created");
    assert_eq!(voices(&refused, launch)[0], "Ada");
}

/// A note at `seconds` saying `text`.
fn note(seconds: u64, text: &str) -> Note {
    Note::new(Some(StreamTime::from_millis(seconds * 1_000)), text).unwrap()
}

#[test]
fn library_adds_notes_to_the_meeting_being_recorded_and_reads_meetings_from_before_notes() {
    let folders = folders();
    // The meeting the session records: its package exists and is held.
    let recording = MeetingId::new();
    let _held = folders
        .store
        .create(
            recording,
            Timestamp::parse("2026-11-11T09:00:00Z").unwrap(),
            Language::English,
        )
        .unwrap();
    // A package from before notes: format version 1, no notes.json.
    let old = "7d4b2a90-6e1c-4f3d-8a5b-9c0d1e2f3a4b";
    let old_folder = folders.store.root().join(old);
    fs::create_dir_all(&old_folder).unwrap();
    let old_document = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/attune")
        .join(old)
        .join("meeting.json");
    fs::copy(&old_document, old_folder.join("meeting.json")).unwrap();
    let swift = folders.roots.swift.clone().unwrap();
    let swift_before = snapshot_files(&swift);

    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let first = wait_for(&library, |s| s.loaded);
    let old_id = MeetingId(uuid(old));
    let read = first.open(old_id).expect("the old package is listed");
    assert!(read.meeting.notes.is_empty(), "no notes before notes");
    assert!(!read.passages.is_empty(), "and its transcript reads");
    assert!(first.open(recording).unwrap().meeting.notes.is_empty());

    library.add_note(recording, note(12, "Ask about the pilot price"));
    library.add_note(recording, note(40, "Send the deck"));
    let added = wait_for(&library, |s| {
        s.open(recording)
            .is_some_and(|m| m.meeting.notes.len() == 2)
    });
    let expected = [
        note(12, "Ask about the pilot price"),
        note(40, "Send the deck"),
    ];
    assert_eq!(added.open(recording).unwrap().meeting.notes, expected);
    assert_eq!(added.failed_edit, None);
    // Kept in the package, where a later launch reads them.
    let folder = folders.store.folder(recording);
    assert_eq!(store::read_notes(&folder), expected);
    let file: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join(store::NOTES)).unwrap()).unwrap();
    assert_eq!(file["format"], "attune-rs notes");
    assert_eq!(file["version"], 2);
    assert_eq!(file["notes"][1]["text"], "Send the deck");
    assert_eq!(
        fs::read(old_folder.join("meeting.json")).unwrap(),
        fs::read(&old_document).unwrap(),
        "the old package is not rewritten"
    );

    // A Swift meeting is never written: the note is refused, and nothing is
    // made for it in either folder.
    let launch = added
        .meetings
        .iter()
        .find(|m| m.origin == Origin::Swift)
        .unwrap()
        .id;
    library.add_note(launch, note(1, "Not kept"));
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    assert_eq!(refused.failed_edit.clone().unwrap().meeting, Some(launch));
    assert_eq!(snapshot_files(&swift), swift_before);
    assert!(!folders.store.folder(launch).exists());
}

#[test]
fn library_rewrites_and_deletes_notes_in_order_while_the_meeting_records() {
    let folders = folders();
    // Held as the session holds the meeting it records.
    let recording = MeetingId::new();
    let _held = folders
        .store
        .create(
            recording,
            Timestamp::parse("2026-11-11T09:00:00Z").unwrap(),
            Language::English,
        )
        .unwrap();
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);
    let price = note(12, "Ask about the pilot price");
    let deck = note(40, "Send the deck");
    let follow_up = note(55, "Follow up on the contract");
    for added in [&price, &deck, &follow_up] {
        library.add_note(recording, added.clone());
    }
    wait_for(&library, |s| {
        s.open(recording)
            .is_some_and(|m| m.meeting.notes.len() == 3)
    });

    // Edits in a row, each sent before the one before is published, and a
    // note typed between them: each finds its note, though the first
    // delete moves the last note's place.
    library.edit_note(
        recording,
        deck.clone(),
        NoteEdit::Rewrite("Send the deck by Friday".into()),
    );
    library.add_note(recording, note(61, "Book the room"));
    library.edit_note(recording, price.clone(), NoteEdit::Delete);
    library.edit_note(recording, follow_up.clone(), NoteEdit::Delete);
    let expected = [
        note(40, "Send the deck by Friday"),
        note(61, "Book the room"),
    ];
    let edited = wait_for(&library, |s| {
        s.open(recording)
            .is_some_and(|m| m.meeting.notes == expected)
    });
    assert_eq!(edited.failed_edit, None);
    assert_eq!(
        store::read_notes(&folders.store.folder(recording)),
        expected,
        "kept in the package as published"
    );

    // An edit of a note as it was shown before it changed is refused, and
    // nothing changes.
    library.edit_note(recording, deck, NoteEdit::Delete);
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    let failed = refused.failed_edit.clone().unwrap();
    assert_eq!(failed.meeting, Some(recording));
    assert!(
        failed.reason.contains("the note changed"),
        "{}",
        failed.reason
    );
    assert_eq!(refused.open(recording).unwrap().meeting.notes, expected);
}

#[test]
fn library_adds_a_note_to_a_saved_meeting_with_no_time_and_search_finds_notes() {
    let folders = folders();
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);
    let typed = note(5, "Pricing sheet for the café");
    let after = Note::new(None, "Ask Grace about the café lease").unwrap();
    library.add_note(folders.planning, typed.clone());
    library.add_note(folders.planning, after.clone());
    let added = wait_for(&library, |s| {
        s.open(folders.planning)
            .is_some_and(|m| m.meeting.notes.len() == 2)
    });
    assert_eq!(
        added.open(folders.planning).unwrap().meeting.notes,
        [typed, after.clone()]
    );

    // Found by its notes: the note at a time names the passage there; the
    // one added after the meeting, none. Notes come before the passages.
    let open = added.open(folders.planning).unwrap();
    let results = added.search("cafe");
    let planning = results
        .iter()
        .find(|r| r.meeting == folders.planning)
        .unwrap();
    let fields: Vec<(&Field, &str)> = planning
        .hits
        .iter()
        .map(|h| (&h.field, h.snippet.as_str()))
        .collect();
    assert_eq!(
        fields,
        [
            (
                &Field::Note {
                    at: Some(StreamTime::from_millis(5_000)),
                    passage: Some(open.passages[1].id),
                },
                "Pricing sheet for the café"
            ),
            (
                &Field::Note {
                    at: None,
                    passage: None
                },
                "Ask Grace about the café lease"
            ),
            (
                &Field::Passage {
                    id: open.passages[0].id,
                    start: open.passages[0].start,
                    speaker: "Speaker 1".into(),
                },
                "Let us plan the café opening."
            ),
        ]
    );
    // Every word in one note.
    assert!(
        added
            .search("lease grace")
            .iter()
            .any(|r| r.meeting == folders.planning)
    );
    assert!(
        !added
            .search("lease pricing")
            .iter()
            .any(|r| r.meeting == folders.planning)
    );
}

const SWIFT_PRICING: &str = "Pricing call 04.11.2026 14.00";

/// A sessions folder holding a copy of the synthetic Swift package `name`.
fn swift_copy(dir: &Path, name: &str) -> PathBuf {
    let root = dir.join("Sessions");
    let package = root.join(name);
    fs::create_dir_all(&package).unwrap();
    fs::copy(
        fixtures().join(name).join("session.json"),
        package.join("session.json"),
    )
    .unwrap();
    root
}

fn at(seconds: u64) -> StreamTime {
    StreamTime::from_millis(seconds * 1_000)
}

#[test]
fn swift_meeting_brings_what_the_swift_app_wrote_about_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = swift_copy(dir.path(), SWIFT_PRICING);
    let before = snapshot_files(&root);
    let meeting = SavedMeeting::open(&root.join(SWIFT_PRICING))
        .unwrap()
        .unwrap();
    let ada = meeting.turns[0].speaker.unwrap();
    let grace = meeting.turns[1].speaker.unwrap();
    assert_eq!(meeting.speaker_name(Some(ada)), "Ada");
    assert_eq!(meeting.speaker_name(Some(grace)), "Grace");
    let reference = |speaker| attune_core::speakers::reference(Some(speaker));

    // Topics on the final transcript by time: a live turn the final pass
    // replaced counts for the turn it became; a visit runs until another
    // topic's turn.
    assert_eq!(
        meeting.topics,
        [
            Topic {
                label: "Pricing".into(),
                summary: Some(format!(
                    "{} quoted nine thousand; {} found it high.",
                    reference(ada),
                    reference(grace),
                )),
                visits: vec![
                    Visit {
                        start: at(0),
                        end: at(12)
                    },
                    Visit {
                        start: at(33),
                        end: at(40)
                    },
                ],
            },
            Topic {
                label: "Pilot".into(),
                summary: None,
                visits: vec![Visit {
                    start: at(12),
                    end: at(33)
                }],
            },
        ]
    );

    // The type, the agenda as the Live Map hands it over, the loops still
    // open or parked; the Swift merged reference {P4} is Grace.
    let brief = &meeting.brief;
    assert_eq!(brief.meeting_type.id, "sales-call");
    assert_eq!(brief.agenda, ["Price — done when: a price is agreed"]);
    let loops: Vec<(&str, LoopKind, &str, &[StreamTime])> = brief
        .open_loops
        .iter()
        .map(|l| (l.id.as_str(), l.kind, l.text.as_str(), l.raised.as_slice()))
        .collect();
    let budget = format!("Who signs off on the budget for {}?", reference(grace));
    assert_eq!(
        loops,
        [
            ("L1", LoopKind::Question, budget.as_str(), &[at(6)][..]),
            ("L2", LoopKind::Parked, "Security review", &[at(33)][..]),
        ]
    );
    assert_eq!(brief.swift_package, None);
    // The rest of the map by time: the loop it closed (a turn L3 cited is
    // the final turn a live one became), the theme, the agenda's progress.
    assert_eq!(
        meeting.map,
        MapDetails {
            closed_loops: vec![ClosedLoop {
                id: "L3".into(),
                kind: LoopKind::Question,
                text: "Who sends the contract?".into(),
                raised: vec![at(20)],
                outcome: Some("Ada sends it".into()),
                closed: vec![at(27)],
                by_person: false,
            }],
            themes: vec![Theme {
                id: "T1".into(),
                text: format!("{} wants the price under budget", reference(grace)),
                said: vec![at(6)],
            }],
            agenda: vec![AgendaProgress {
                id: "A1".into(),
                discussed: vec![at(0), at(6)],
                done: vec![],
            }],
        }
    );

    // The outcomes with what the person did to them (done, rewritten, and
    // removed: kept, not shown), by kind and time; the latest summary in
    // its layout's order, a section the model added last; a participant
    // who never spoke by name.
    let Some(Progress::Written(written)) = &meeting.progress else {
        panic!("written: {:?}", meeting.progress);
    };
    assert_eq!(
        written.outcomes,
        [
            Outcome {
                id: None,
                kind: OutcomeKind::ActionItem,
                title: format!("Send {} the contract", reference(grace)),
                owner: Some(reference(ada)),
                due: Some("by Friday".into()),
                evidence: vec![at(27)],
                done: true,
                removed: false,
                edited: false,
                suggested_title: None,
                suggested_kind: None,
                sent_to_reminders: None,
            },
            Outcome {
                id: None,
                kind: OutcomeKind::Decision,
                title: "Start with a pilot for one team".into(),
                owner: None,
                due: None,
                evidence: vec![at(12)],
                done: false,
                removed: false,
                edited: true,
                suggested_title: Some("Start with a pilot".into()),
                suggested_kind: None,
                sent_to_reminders: None,
            },
            Outcome {
                id: None,
                kind: OutcomeKind::Risk,
                title: "Removed by the person".into(),
                owner: None,
                due: None,
                evidence: vec![at(33)],
                done: false,
                removed: true,
                edited: false,
                suggested_title: None,
                suggested_kind: None,
                sent_to_reminders: None,
            },
            Outcome {
                id: None,
                kind: OutcomeKind::Custom("Objection".into()),
                title: "Security review first".into(),
                owner: None,
                due: None,
                evidence: vec![at(33)],
                done: false,
                removed: false,
                edited: false,
                suggested_title: None,
                suggested_kind: None,
                sent_to_reminders: None,
            },
        ]
    );
    let section = |title: &str, body: SectionBody| SummarySection {
        title: title.into(),
        body,
    };
    let written_body = |text: &str| SectionBody::Written(text.into());
    assert_eq!(
        meeting.summary().unwrap().sections,
        [
            section("", written_body("A short call about price.")),
            section(
                "Overview",
                written_body(&format!(
                    "{} and Lin went through the price with {}.",
                    reference(ada),
                    reference(grace)
                ))
            ),
            section("2. Key takeaways:", written_body("- Start with a pilot")),
            section(
                "Action items",
                SectionBody::Outcomes(OutcomeKind::ActionItem)
            ),
            section("Extra", written_body("Added by the model.")),
        ]
    );
    assert_eq!(
        meeting.project,
        Some(uuid("9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D"))
    );
    assert_eq!(snapshot_files(&root), before, "nothing written or created");
}

#[test]
fn swift_meeting_whose_live_map_cannot_be_read_still_opens() {
    let dir = tempfile::tempdir().unwrap();
    let root = swift_copy(dir.path(), SWIFT_PRICING);
    let path = root.join(SWIFT_PRICING).join("session.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["liveMap"] = serde_json::json!({ "topics": 7 });
    record["meetingType"] = serde_json::json!(3);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let meeting = SavedMeeting::open(&root.join(SWIFT_PRICING))
        .unwrap()
        .unwrap();
    assert!(meeting.topics.is_empty());
    assert!(meeting.brief.open_loops.is_empty());
    assert_eq!(meeting.brief.meeting_type.id, "general");
    assert_eq!(meeting.turns.len(), 6);
    assert!(matches!(meeting.progress, Some(Progress::Written(_))));
}

#[test]
fn catalog_shows_the_outcomes_attune_wrote_for_a_swift_meeting_and_never_writes_its_package() {
    let dir = tempfile::tempdir().unwrap();
    let swift = swift_copy(dir.path(), SWIFT_PRICING);
    let before = snapshot_files(&swift);
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let mut catalog = Catalog::new(Roots {
        meetings: store.root().to_path_buf(),
        swift: Some(swift.clone()),
    });
    let id = MeetingId(uuid("7A1B2C3D-4E5F-4A6B-8C7D-9E0F1A2B3C4D"));
    let swift_written = catalog.scan().open(id).unwrap();
    assert!(matches!(
        swift_written.meeting.progress,
        Some(Progress::Written(_))
    ));

    let brief = swift_written.meeting.brief_for_passes();
    assert_eq!(brief.swift_package, Some(swift.join(SWIFT_PRICING)));
    let pending = MeetingOutcomes {
        summaries: Vec::new(),
        brief: brief.clone(),
        progress: Progress::Pending,
    };
    store.save_outcomes(id, &pending).unwrap();
    let shown = catalog.scan();
    assert_eq!(
        shown.open(id).unwrap().meeting.progress,
        Some(Progress::Pending),
        "Attune's take the Swift app's place"
    );
    assert_eq!(
        shown.meetings.len(),
        1,
        "the outcomes' folder is no meeting"
    );
    assert!(shown.skipped.is_empty());
    assert!(store.unfinished().is_empty(), "nothing to recover");
    assert_eq!(store.outcomes_due(), [id]);

    let written = MeetingOutcomes {
        summaries: Vec::new(),
        brief,
        progress: Progress::Written(Written::default()),
    };
    store.save_outcomes(id, &written).unwrap();
    assert_eq!(
        catalog.scan().open(id).unwrap().meeting.progress,
        Some(Progress::Written(Written::default())),
        "a change to them is read again"
    );
    assert_eq!(
        snapshot_files(&swift),
        before,
        "the Swift package is untouched"
    );

    // An Attune meeting's package is still never made for its outcomes.
    let missing = MeetingId::new();
    let attune = MeetingOutcomes {
        summaries: Vec::new(),
        brief: Brief::default(),
        progress: Progress::Pending,
    };
    assert!(store.save_outcomes(missing, &attune).is_err());
    assert!(!store.folder(missing).exists());
}

#[test]
fn catalog_reads_the_swift_apps_projects_beside_its_sessions_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let swift = swift_copy(dir.path(), SWIFT_PRICING);
    let projects = dir.path().join("Projects");
    fs::create_dir_all(&projects).unwrap();
    let write = |name: &str, text: &str| fs::write(projects.join(name), text).unwrap();
    write(
        "9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D.json",
        r#"{"id":"9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D","name":"Pricing","instructions":"","createdAt":"2026-11-01T09:00:00Z","usesEarlierMeetings":true}"#,
    );
    write(
        "1B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D.json",
        r#"{"id":"1B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D","name":"café opening"}"#,
    );
    write(
        "2B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D.json",
        r#"{"id":"2B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D","name":"Teams calls","captureDefaults":{"language":"da","audioSource":"microsoftTeamsAndMicrophone","diarization":false,"refinement":"balanced"}}"#,
    );
    write(
        "3B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D.json",
        r#"{"id":"3B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D","name":"Webinars","captureDefaults":{"language":"en","audioSource":"systemAudio","diarization":true}}"#,
    );
    write("broken.json", "{");
    write("notes.txt", "not a project");
    let before = snapshot_files(dir.path());
    let snapshot = Catalog::new(Roots {
        meetings: dir.path().join("Meetings"),
        swift: Some(swift),
    })
    .scan();
    let names: Vec<&str> = snapshot.projects.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        ["café opening", "Pricing", "Teams calls", "Webinars"],
        "by name, ignoring case"
    );
    assert!(snapshot.projects.iter().all(|p| p.origin == Origin::Swift));
    // The Swift capture defaults, in Attune's terms: no type nor Live
    // Map switch of its own, and its old Teams source reads as Call.
    assert_eq!(
        snapshot.projects[2].defaults,
        Some(CaptureDefaults {
            language: Language::Danish,
            source: Source::AllApps,
            meeting_type: None,
            live_map: None,
        })
    );
    // Its system audio without the microphone is the other apps alone.
    assert_eq!(
        snapshot.projects[3].defaults.as_ref().map(|d| d.source),
        Some(Source::AllAppsOnly)
    );
    assert_eq!(snapshot.projects[0].defaults, None);
    assert_eq!(
        snapshot.meetings[0].project,
        Some(uuid("9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D"))
    );
    assert_eq!(snapshot_files(dir.path()), before, "nothing written");
}

#[test]
fn text_and_markdown_exports_read_without_fillers_and_json_keeps_every_word() {
    use attune_core::export::{Format, export};
    let dir = tempfile::tempdir().unwrap();
    let root = swift_copy(dir.path(), SWIFT_PRICING);
    let meeting = SavedMeeting::open(&root.join(SWIFT_PRICING))
        .unwrap()
        .unwrap();
    let text = export(&meeting, Format::Text);
    assert!(
        text.contains("[00:00:00] Ada: So the price is nine thousand a year.\n"),
        "{text}"
    );
    assert!(text.contains("[00:00:06] Grace: That is more than we budgeted, for this year.\n"));
    let markdown = export(&meeting, Format::Markdown);
    assert!(
        markdown.contains("\nSo the price is nine thousand a year.\n"),
        "{markdown}"
    );
    let json = export(&meeting, Format::Json);
    assert!(
        json.contains("Um, so the the price is nine thousand a year."),
        "{json}"
    );
}

/// A summary edited and restored on the library's thread: each a new
/// version on disk; the Markdown export and the search read the current
/// one only; an edit made on a summary no longer current is refused.
#[test]
fn summary_edits_and_restores_are_versions_and_export_and_search_read_the_current_one() {
    use attune_core::export::{Format, export};
    let folders = folders();
    let id = folders.planning;
    folders
        .store
        .save_outcomes(
            id,
            &MeetingOutcomes {
                summaries: first_summary(vec![
                    SummarySection {
                        title: "Overview".into(),
                        body: SectionBody::Written("{P1} opened the bakery files.".into()),
                    },
                    SummarySection {
                        title: "Decisions".into(),
                        body: SectionBody::Outcomes(OutcomeKind::Decision),
                    },
                ]),
                brief: Brief::default(),
                progress: Progress::Written(Written::default()),
            },
        )
        .unwrap();
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let loaded = wait_for(&library, |s| s.loaded);
    let hits = loaded.search("bakery");
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].hits[0].field,
        Field::Summary {
            section: "Overview".into()
        }
    );
    assert_eq!(
        hits[0].hits[0].snippet,
        "Speaker 1 opened the bakery files."
    );
    let meeting = loaded.open(id).unwrap().meeting;

    library.edit_summary(
        &meeting,
        0,
        SummaryEdit::Section {
            section: 0,
            text: "Ada opened the patisserie files.".into(),
        },
    );
    let edited = wait_for(&library, |s| {
        s.open(id).is_some_and(|o| o.meeting.summaries.len() == 2)
    });
    assert_eq!(edited.failed_edit, None);
    assert!(
        edited.search("bakery").is_empty(),
        "an earlier version is not searched"
    );
    assert_eq!(edited.search("patisserie")[0].meeting, id);
    let open = edited.open(id).unwrap().meeting;
    assert_eq!(open.summary().unwrap().made, Made::Edited);
    let markdown = export(&open, Format::Markdown);
    assert!(
        markdown.contains("## Summary\n\n### Overview\n\nAda opened the patisserie files.\n"),
        "{markdown}"
    );
    assert!(!markdown.contains("bakery"), "{markdown}");

    // Made on the first version, no longer current: refused, saying why.
    library.edit_summary(
        &meeting,
        0,
        SummaryEdit::Section {
            section: 0,
            text: "Late words.".into(),
        },
    );
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    assert_eq!(
        refused.failed_edit.as_ref().unwrap().reason,
        "the summary changed before the edit was saved; edit it as it is now"
    );

    // The first restored: a third version, the second kept.
    library.edit_summary(&open, 1, SummaryEdit::Restore(0));
    let restored = wait_for(&library, |s| {
        s.open(id).is_some_and(|o| o.meeting.summaries.len() == 3)
    });
    let summaries = &restored.open(id).unwrap().meeting.summaries;
    assert_eq!(summaries[2].made, Made::Restored { from: 0 });
    assert_eq!(summaries[2].sections, summaries[0].sections);
    assert_eq!(restored.search("bakery")[0].meeting, id);
    assert!(restored.search("patisserie").is_empty());
    let saved = store::read_outcomes(&folders.store.folder(id)).unwrap();
    assert_eq!(&saved.summaries, summaries);
}

#[test]
fn markdown_export_says_what_a_long_meetings_outcomes_leave_out_before_the_summary() {
    use attune_core::export::{Format, export};
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let id = save_meeting(
        &store,
        "2026-11-02T10:00:00Z",
        "Pricing",
        &[(0, "We set the price.")],
        Stage::Final,
    );
    let missing = "The model could not read the meeting from 01:10:00 to 02:20:00 (llama-server exited), so the outcomes and the summary leave that out.";
    let meeting = SavedMeeting::open(&store.folder(id))
        .unwrap()
        .unwrap()
        .with_outcomes(Some(MeetingOutcomes {
            summaries: first_summary(vec![SummarySection {
                title: "Overview".into(),
                body: SectionBody::Written("The price was set.".into()),
            }]),
            brief: Brief::default(),
            progress: Progress::Written(Written {
                missing: Some(missing.into()),
                ..Written::default()
            }),
        }));
    let markdown = export(&meeting, Format::Markdown);
    assert!(
        markdown.contains(&format!(
            "\n> {missing}\n\n## Summary\n\n### Overview\n\nThe price was set.\n"
        )),
        "{markdown}"
    );
}

#[test]
fn outcomes_csv_quotes_every_cell_guards_formulas_and_opens_with_a_byte_order_mark() {
    use attune_core::date::Day;
    use attune_core::export::outcomes_csv;
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let id = save_meeting(
        &store,
        "2026-11-02T10:00:00Z",
        "Pricing",
        &[(0, "We set the price.")],
        Stage::Final,
    );
    let at = |seconds: u64| vec![StreamTime::from_millis(seconds * 1_000)];
    let outcome = |kind, title: &str, owner: Option<&str>, due: Option<Due>, evidence| {
        let mut o = Outcome::found(kind, title.into(), owner.map(Into::into), None, evidence);
        o.due = due;
        o
    };
    let mut done = outcome(
        OutcomeKind::ActionItem,
        "Send {P2} the \"final\" price, today",
        Some("{P1}"),
        Some("by Friday".into()),
        at(65),
    );
    done.done = true;
    let outcomes = vec![
        done,
        outcome(
            OutcomeKind::ActionItem,
            "=HYPERLINK(\"http://example.invalid\",\"x\")",
            Some("@ops"),
            Some(Due::On(Day::from_civil(2026, 12, 1).unwrap())),
            // Typed as a note after the meeting: no time.
            Vec::new(),
        ),
        outcome(
            OutcomeKind::ActionItem,
            "Chase the quote",
            None,
            Some("next sprint".into()),
            at(3_725),
        ),
        outcome(OutcomeKind::Decision, "-5% on travel", None, None, at(12)),
        outcome(
            OutcomeKind::Risk,
            "+1 week if the vendor slips",
            None,
            None,
            at(40),
        ),
    ];
    let meeting = SavedMeeting::open(&store.folder(id))
        .unwrap()
        .unwrap()
        .with_outcomes(Some(MeetingOutcomes {
            summaries: Vec::new(),
            brief: Brief::default(),
            progress: Progress::Written(Written {
                outcomes,
                ..Written::default()
            }),
        }));
    let Some(Progress::Written(written)) = &meeting.progress else {
        panic!()
    };
    // The meeting was on Monday 2 November.
    let csv = outcomes_csv(&meeting, written, Day::from_civil(2026, 11, 2).unwrap());
    assert_eq!(
        csv,
        "\u{FEFF}\"Kind\",\"Title\",\"Owner\",\"Due\",\"Done\",\"Said at\"\r\n\
         \"Action item\",\"Send Speaker 2 the \"\"final\"\" price, today\",\"Speaker 1\",\"2026-11-06\",\"yes\",\"00:01:05\"\r\n\
         \"Action item\",\"'=HYPERLINK(\"\"http://example.invalid\"\",\"\"x\"\")\",\"'@ops\",\"2026-12-01\",\"no\",\"\"\r\n\
         \"Action item\",\"Chase the quote\",\"\",\"next sprint\",\"no\",\"01:02:05\"\r\n\
         \"Decision\",\"'-5% on travel\",\"\",\"\",\"\",\"00:00:12\"\r\n\
         \"Risk / blocker\",\"'+1 week if the vendor slips\",\"\",\"\",\"\",\"00:00:40\"\r\n"
    );

    // An action item as a reminder: the due date it names, else the words
    // in the notes.
    let reminder = attune_core::export::reminder(
        &meeting,
        &written.outcomes[2],
        Day::from_civil(2026, 11, 2).unwrap(),
    );
    assert_eq!(reminder.title, "Chase the quote");
    assert_eq!(reminder.due, None);
    assert_eq!(
        reminder.notes,
        "Due: next sprint\nFrom the meeting \u{201C}Pricing\u{201D}, 2026-11-02"
    );
}

#[test]
fn library_makes_a_project_files_meetings_in_it_and_briefs_the_next_meeting() {
    let folders = folders();
    let planning_outcomes = Written {
        outcomes: vec![
            Outcome {
                id: None,
                kind: OutcomeKind::Decision,
                title: "Open the café in March".into(),
                owner: None,
                due: None,
                evidence: vec![StreamTime::ZERO],
                done: false,
                removed: false,
                edited: false,
                suggested_title: None,
                suggested_kind: None,
                sent_to_reminders: None,
            },
            Outcome {
                id: None,
                kind: OutcomeKind::ActionItem,
                title: "Book the venue".into(),
                owner: Some("Ada".into()),
                due: Some("Friday".into()),
                evidence: vec![StreamTime::ZERO],
                done: false,
                removed: false,
                edited: false,
                suggested_title: None,
                suggested_kind: None,
                sent_to_reminders: None,
            },
        ],
        title: None,
        missing: None,
        ..Written::default()
    };
    folders
        .store
        .save_outcomes(
            folders.planning,
            &MeetingOutcomes {
                summaries: first_summary(vec![
                    SummarySection {
                        title: "Overview".into(),
                        body: SectionBody::Written("The team planned the opening.".into()),
                    },
                    SummarySection {
                        title: "Decisions".into(),
                        body: SectionBody::Outcomes(OutcomeKind::Decision),
                    },
                ]),
                brief: Brief::default(),
                progress: Progress::Written(planning_outcomes),
            },
        )
        .unwrap();
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);
    assert_eq!(
        library.create_project("   "),
        None,
        "a project needs a name"
    );
    let project = library.create_project("  Café opening ").unwrap();
    let made = wait_for(&library, |s| s.projects.iter().any(|p| p.id == project));
    let names: Vec<&str> = made.projects.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&"Café opening"), "trimmed: {names:?}");
    assert_eq!(made.project_brief(folders.review), None, "not filed yet");

    library.file(folders.planning, Some(project));
    library.file(folders.review, Some(project));
    let filed = wait_for(&library, |s| {
        [folders.planning, folders.review]
            .iter()
            .all(|id| s.meeting(*id).is_some_and(|m| m.project == Some(project)))
    });
    assert_eq!(filed.failed_edit, None);
    assert_eq!(
        folders.store.read(folders.review).unwrap().unwrap().project,
        Some(project),
        "saved in the meeting's package"
    );
    // A fresh catalog of the folders reads the project and its meetings.
    let reread = Catalog::new(folders.roots.clone()).scan();
    assert!(reread.projects.iter().any(|p| p.id == project));
    assert_eq!(
        reread.meeting(folders.planning).unwrap().project,
        Some(project)
    );

    let brief = filed.project_brief(folders.review).expect("a brief");
    assert!(
        brief.starts_with(attune_core::projects::BRIEF_HEADING),
        "{brief}"
    );
    for line in [
        "Project: Café opening",
        "## Planning · 2026-11-02",
        "Summary:\nOverview:\nThe team planned the opening.",
        "Outcomes:\n- Decision: Open the café in March\n- Action item: Book the venue (owner: Ada)",
    ] {
        assert!(brief.contains(line), "{line:?} in\n{brief}");
    }
    assert_eq!(
        filed.project_brief(folders.planning),
        None,
        "nothing in the project came before the first meeting"
    );

    library.file(folders.review, None);
    let out = wait_for(&library, |s| {
        s.meeting(folders.review)
            .is_some_and(|m| m.project.is_none())
    });
    assert_eq!(out.project_brief(folders.review), None);
}

#[test]
fn library_renames_a_project_gives_it_instructions_terms_and_defaults_and_keeps_its_date() {
    let folders = folders();
    let clock = Arc::new(clock::ManualClock::new());
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock.clone(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);
    let id = library.create_project("Café opening").unwrap();
    let made = wait_for(&library, |s| s.projects.iter().any(|p| p.id == id));
    let file = folders.store.projects_folder().join(format!("{id}.json"));
    let created: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    library.file(folders.review, Some(id));
    clock.advance(Duration::from_secs(86_400));

    let mut project = made.projects.iter().find(|p| p.id == id).unwrap().clone();
    assert_eq!(project.origin, Origin::Attune);
    project.name = "  Café launch ".into();
    project.instructions = "Track the opening date.".into();
    project.terms = attune_core::terms::Terms::parse("Ledgerline, Tallybook");
    project.defaults = Some(CaptureDefaults {
        language: Language::Danish,
        source: Source::AllApps,
        meeting_type: Some("sales-call".into()),
        live_map: Some(false),
    });
    library.save_project(project.clone());
    let saved = wait_for(&library, |s| {
        s.projects.iter().any(|p| p.name == "Café launch")
            && s.meeting(folders.review)
                .is_some_and(|m| m.project == Some(id))
    });
    assert_eq!(saved.failed_edit, None);
    assert_eq!(saved.projects.len(), 1, "renamed, not a second project");
    let shown = &saved.projects[0];
    assert_eq!(shown.instructions, "Track the opening date.");
    assert_eq!(shown.terms.as_slice(), ["Ledgerline", "Tallybook"]);
    assert_eq!(shown.defaults, project.defaults);

    // On disk: the project file's fields, and the date it was made.
    let written: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(written["name"], "Café launch");
    assert_eq!(
        written["terms"],
        serde_json::json!(["Ledgerline", "Tallybook"])
    );
    assert_eq!(
        written["createdAt"], created["createdAt"],
        "the date it was made"
    );
    assert_eq!(
        written["captureDefaults"],
        serde_json::json!({
            "language": "da",
            "audioSource": "systemAudioAndMicrophone",
            "diarization": true,
            "meetingType": "sales-call",
            "liveMap": false,
        })
    );
    // A fresh catalog reads it back the same.
    let reread = Catalog::new(folders.roots.clone()).scan();
    assert_eq!(reread.projects[0], *shown);

    // The brief reads the instructions.
    let brief = saved.project_brief(folders.review).expect("a brief");
    assert!(
        brief.contains("Project: Café launch\n\nProject instructions:\nTrack the opening date."),
        "{brief}"
    );
}

#[test]
fn library_deletes_only_the_project_and_its_meetings_stay_in_none() {
    let folders = folders();
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);
    let id = library.create_project("Café opening").unwrap();
    library.file(folders.planning, Some(id));
    wait_for(&library, |s| {
        s.meeting(folders.planning)
            .is_some_and(|m| m.project == Some(id))
    });
    let meetings = snapshot_files(&folders.store.folder(folders.planning));

    library.delete_project(id);
    let deleted = wait_for(&library, |s| s.projects.is_empty());
    assert_eq!(deleted.failed_edit, None);
    assert!(
        !folders
            .store
            .projects_folder()
            .join(format!("{id}.json"))
            .exists(),
        "its file is gone"
    );
    assert!(
        deleted.meeting(folders.planning).is_some(),
        "its meeting stays"
    );
    assert_eq!(
        snapshot_files(&folders.store.folder(folders.planning)),
        meetings,
        "and is not rewritten"
    );
    assert_eq!(
        deleted.project_brief(folders.planning),
        None,
        "in no project"
    );
    assert!(deleted.carried_over(folders.planning).is_none());

    // Deleting it again is a failed edit that changes nothing.
    library.delete_project(id);
    let again = wait_for(&library, |s| s.failed_edit.is_some());
    assert!(again.meeting(folders.planning).is_some());
}

#[test]
fn library_never_writes_or_deletes_a_swift_project() {
    let dir = tempfile::tempdir().unwrap();
    let swift = swift_copy(dir.path(), SWIFT_PRICING);
    let projects = dir.path().join("Projects");
    fs::create_dir_all(&projects).unwrap();
    let id = uuid("9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D");
    fs::write(
        projects.join("9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D.json"),
        r#"{"id":"9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D","name":"Pricing","instructions":"","createdAt":"2026-11-01T09:00:00Z","usesEarlierMeetings":true}"#,
    )
    .unwrap();
    let meetings = dir.path().join("Meetings");
    let before = snapshot_files(dir.path());
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: Some(swift),
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let loaded = wait_for(&library, |s| s.loaded);
    let mut theirs = loaded.projects[0].clone();
    assert_eq!((theirs.id, theirs.origin), (id, Origin::Swift));

    theirs.name = "Renamed".into();
    theirs.instructions = "New instructions".into();
    library.save_project(theirs);
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    assert_eq!(refused.projects[0].name, "Pricing");
    library.delete_project(id);
    let refused = wait_for(&library, |s| {
        s.failed_edit.as_ref().is_some_and(|f| f.edit == 2)
    });
    assert_eq!(refused.projects[0].name, "Pricing", "still there");
    assert_eq!(
        snapshot_files(dir.path()),
        before,
        "byte for byte, nothing written"
    );
    assert!(!meetings.join(".projects").exists());
}

#[test]
fn carried_over_is_what_the_meeting_before_in_the_project_left_open() {
    let folders = folders();
    let item = |title: &str, done: bool, removed: bool| Outcome {
        id: None,
        kind: OutcomeKind::ActionItem,
        title: title.into(),
        owner: Some("Ada".into()),
        due: None,
        evidence: vec![StreamTime::ZERO],
        done,
        removed,
        edited: false,
        suggested_title: None,
        suggested_kind: None,
        sent_to_reminders: None,
    };
    let decision = Outcome {
        kind: OutcomeKind::Decision,
        ..item("Open in March", false, false)
    };
    folders
        .store
        .save_outcomes(
            folders.planning,
            &MeetingOutcomes {
                summaries: Vec::new(),
                brief: Brief::default(),
                progress: Progress::Written(Written {
                    outcomes: vec![
                        decision,
                        item("Book the venue", false, false),
                        item("Order the sign", true, false),
                        item("Hire a chef", false, true),
                        item("Print the menu", false, false),
                    ],
                    title: None,
                    missing: None,
                    ..Written::default()
                }),
            },
        )
        .unwrap();
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);
    let project = library.create_project("Café opening").unwrap();
    wait_for(&library, |s| !s.projects.is_empty());
    assert!(
        library
            .publisher()
            .latest()
            .carried_over(folders.review)
            .is_none(),
        "in no project yet"
    );
    library.file(folders.planning, Some(project));
    library.file(folders.review, Some(project));
    let filed = wait_for(&library, |s| {
        s.meeting(folders.review)
            .is_some_and(|m| m.project == Some(project))
            && s.meeting(folders.planning)
                .is_some_and(|m| m.project == Some(project))
    });
    let carried = filed.carried_over(folders.review).expect("carried over");
    assert_eq!(carried.meeting.id, folders.planning);
    let titles: Vec<&str> = carried.items.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Book the venue", "Print the menu"],
        "open action items only, in order"
    );
    assert!(
        filed.carried_over(folders.planning).is_none(),
        "nothing came before the first"
    );

    // Marking one done in the earlier meeting takes it off the next.
    library.edit_outcome(
        &carried.meeting,
        carried.items[0].clone(),
        OutcomeEdit::Done(true),
    );
    let marked = wait_for(&library, |s| {
        s.carried_over(folders.review)
            .is_some_and(|c| c.items.len() == 1)
    });
    assert_eq!(
        marked.carried_over(folders.review).unwrap().items[0].title,
        "Print the menu"
    );
    library.edit_outcome(
        &carried.meeting,
        carried.items[1].clone(),
        OutcomeEdit::Done(true),
    );
    wait_for(&library, |s| s.carried_over(folders.review).is_none());
}

#[test]
fn project_brief_gives_the_three_newest_earlier_meetings_in_full_and_the_rest_by_decisions() {
    use attune_core::projects::{Project, brief};
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let project = Project {
        id: Uuid::new_v4(),
        name: "Roadmap".into(),
        instructions: "  Track the launch.  ".into(),
        terms: Default::default(),
        defaults: None,
        origin: Origin::Attune,
    };
    // Twenty earlier meetings, a day apart, each with a decision, an open
    // question and a long summary.
    let mut meetings = Vec::new();
    for day in 1..=20 {
        let id = save_meeting(
            &store,
            &format!("2026-10-{day:02}T09:00:00Z"),
            &format!("Sync {day}"),
            &[(0, "We talked.")],
            Stage::Final,
        );
        let outcome = |kind: OutcomeKind, title: String| Outcome {
            id: None,
            kind,
            title,
            owner: None,
            due: None,
            evidence: vec![StreamTime::ZERO],
            done: false,
            removed: false,
            edited: false,
            suggested_title: None,
            suggested_kind: None,
            sent_to_reminders: None,
        };
        store
            .save_outcomes(
                id,
                &MeetingOutcomes {
                    summaries: first_summary(vec![SummarySection {
                        title: "Overview".into(),
                        body: SectionBody::Written("Long notes. ".repeat(60)),
                    }]),
                    brief: Brief::default(),
                    progress: Progress::Written(Written {
                        outcomes: vec![
                            outcome(OutcomeKind::Decision, format!("Decision {day}")),
                            outcome(OutcomeKind::OpenQuestion, format!("Question {day}")),
                        ],
                        title: None,
                        missing: None,
                        ..Written::default()
                    }),
                },
            )
            .unwrap();
        meetings.push(SavedMeeting::open(&store.folder(id)).unwrap().unwrap());
    }
    let members: Vec<&SavedMeeting> = meetings.iter().collect();
    let text = brief(
        &project,
        &members,
        Timestamp::parse("2026-10-15T12:00:00Z").unwrap(),
    )
    .unwrap();
    assert!(text.contains("Project instructions:\nTrack the launch."));
    assert!(!text.contains("Sync 16"), "only meetings before it");
    let newest = text.find("## Sync 15").unwrap();
    assert!(newest < text.find("## Sync 14").unwrap(), "newest first");
    assert!(text.contains("Question 13"), "the three newest in full");
    assert!(
        text.contains("Decision 12") && !text.contains("Question 12"),
        "older ones by their decisions and action items"
    );
    assert!(text.contains("## Sync 1 ·"), "small enough for all of them");
    // A project with no instructions and nothing before has no brief.
    let quiet = Project {
        instructions: String::new(),
        ..project
    };
    assert_eq!(
        brief(
            &quiet,
            &members,
            Timestamp::parse("2026-10-01T08:00:00Z").unwrap()
        ),
        None
    );
}

fn rows(snapshot: &LibrarySnapshot, meeting: MeetingId) -> Vec<(String, String)> {
    let open = snapshot.open(meeting).unwrap();
    open.passages
        .iter()
        .map(|p| (open.meeting.speaker_name(p.speaker), p.text()))
        .collect()
}

#[test]
fn library_corrects_and_moves_a_passage_then_search_and_exports_read_the_correction() {
    use attune_core::export::{Format, export};
    let folders = folders();
    let standup = save_meeting(
        &folders.store,
        "2026-11-06T09:00:00Z",
        "Standup",
        &[(0, "Morning all."), (1, "I fixed the bild for Jon.")],
        Stage::Final,
    );
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let first = wait_for(&library, |s| s.loaded);
    let open = first.open(standup).unwrap();
    let passage = &open.passages[1];
    let edit = TranscriptEdit::words(
        open.meeting.saved_turns(&passage.turns),
        "I fixed the build for John.",
    )
    .unwrap();
    library.correct(standup, edit.clone());
    let corrected = wait_for(&library, |s| rows(s, standup)[1].1.contains("John"));
    assert_eq!(
        rows(&corrected, standup),
        [
            ("Speaker 1".to_string(), "Morning all.".to_string()),
            (
                "Speaker 2".to_string(),
                "I fixed the build for John.".to_string()
            ),
        ]
    );
    assert_eq!(corrected.failed_edit, None);
    // Search finds the corrected words, not the old ones.
    assert_eq!(corrected.search("john")[0].meeting, standup);
    assert!(corrected.search("bild").is_empty());
    // Exports read the correction, at the passage's time.
    let meeting = &corrected.open(standup).unwrap().meeting;
    let text = export(meeting, Format::Text);
    assert!(
        text.contains("Speaker 2: I fixed the build for John.\n"),
        "{text}"
    );
    assert!(export(meeting, Format::Json).contains("John."));

    // The passage moves to the first voice; the other passage stays.
    let open = corrected.open(standup).unwrap();
    let moved = TranscriptEdit::speaker(
        open.meeting.saved_turns(&open.passages[1].turns),
        SpeakerId(0),
    )
    .unwrap();
    library.correct(standup, moved);
    let after = wait_for(&library, |s| {
        rows(s, standup).iter().all(|(name, _)| name == "Speaker 1")
    });
    assert_eq!(after.open(standup).unwrap().meeting.corrections.len(), 2);

    // A correction based on the meeting before either is refused, and
    // says why.
    library.correct(standup, edit);
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    let failed = refused.failed_edit.as_ref().unwrap();
    assert_eq!(failed.meeting, Some(standup));
    assert!(
        failed.reason.contains("passage changed"),
        "{}",
        failed.reason
    );
    assert_eq!(rows(&refused, standup), rows(&after, standup));
}

#[test]
fn library_sets_details_keeps_them_on_title_rename_and_refuses_while_busy() {
    use attune_core::store::MeetingDetails;
    let folders = folders();
    let standup = save_meeting(
        &folders.store,
        "2026-11-06T09:00:00Z",
        "Standup",
        &[(0, "Morning all.")],
        Stage::Final,
    );
    let library = Library::spawn(
        folders.roots.clone(),
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    wait_for(&library, |s| s.loaded);

    let details = MeetingDetails::new(
        "Weekly Standup",
        "Copenhagen HQ · Room 3",
        "Release readiness\nCheck blockers",
    );
    library.set_details(standup, details.clone());
    let updated = wait_for(&library, |s| {
        s.open(standup)
            .is_some_and(|open| open.meeting.details() == details)
    });
    assert_eq!(updated.failed_edit, None);
    assert_eq!(updated.meeting(standup).unwrap().title, "Weekly Standup");

    // Renaming title alone preserves location and context.
    library.set_title(standup, "Platform Standup");
    let renamed = wait_for(&library, |s| {
        s.open(standup)
            .is_some_and(|open| open.meeting.title == "Platform Standup")
    });
    let meeting = &renamed.open(standup).unwrap().meeting;
    assert_eq!(meeting.location, "Copenhagen HQ · Room 3");
    assert_eq!(meeting.context, "Release readiness\nCheck blockers");

    // While claimed (recording/finishing), set_details is refused and reported.
    let claim = folders.store.claim(standup).unwrap();
    library.set_details(
        standup,
        MeetingDetails::new("Blocked", "Elsewhere", "Should not save"),
    );
    let refused = wait_for(&library, |s| s.failed_edit.is_some());
    assert_eq!(refused.failed_edit.as_ref().unwrap().meeting, Some(standup));
    drop(claim);
    assert_eq!(
        folders.store.read(standup).unwrap().unwrap().location,
        "Copenhagen HQ · Room 3"
    );
}

/// `sections` as a meeting's one summary, written by the model.
fn first_summary(sections: Vec<SummarySection>) -> Vec<SummaryVersion> {
    vec![SummaryVersion {
        at: None,
        made: Made::Written,
        format: SummaryFormat::Standard,
        sections,
    }]
}

/// A saved meeting "Pricing" (2026-11-02) with a summary of three sections
/// (a written overview, the decisions it lists, an empty written one) and
/// outcomes: a done and an open action item, a decision and a removed one.
fn copy_fixture(dir: &Path) -> SavedMeeting {
    let store = MeetingStore::new(dir.join("Meetings"));
    let id = save_meeting(
        &store,
        "2026-11-02T10:00:00Z",
        "Pricing",
        &[(0, "We set the price.")],
        Stage::Final,
    );
    let item = |kind, title: &str, owner: Option<&str>, due: Option<Due>| {
        let mut o = Outcome::found(
            kind,
            title.into(),
            owner.map(Into::into),
            None,
            vec![StreamTime::from_millis(65_000)],
        );
        o.due = due;
        o
    };
    let mut done = item(
        OutcomeKind::ActionItem,
        "Send {P1} the <price> & terms",
        Some("{P2}"),
        Some("by Friday".into()),
    );
    done.done = true;
    let mut removed = item(OutcomeKind::Decision, "Drop the pilot", None, None);
    removed.removed = true;
    let outcomes = vec![
        done,
        item(OutcomeKind::ActionItem, "Chase the quote", None, None),
        item(OutcomeKind::Decision, "Price at 9k", None, None),
        removed,
        item(OutcomeKind::Risk, "Vendor slips", None, None),
    ];
    let section = |title: &str, body| SummarySection {
        title: title.into(),
        body,
    };
    let version = SummaryVersion {
        at: None,
        made: Made::Written,
        format: SummaryFormat::default(),
        sections: vec![
            section(
                "Overview",
                SectionBody::Written(
                    "We met. **Price** set at 9k. Terms agreed. Nothing else. More text.\n".into(),
                ),
            ),
            section("Decisions", SectionBody::Outcomes(OutcomeKind::Decision)),
            section("Notes", SectionBody::Written("  \n".into())),
            section(
                "Next steps",
                SectionBody::Written("- one <b>\n* two\n• three\n- four\n".into()),
            ),
        ],
    };
    SavedMeeting::open(&store.folder(id))
        .unwrap()
        .unwrap()
        .with_outcomes(Some(MeetingOutcomes {
            summaries: vec![version],
            brief: Brief::default(),
            progress: Progress::Written(Written {
                outcomes,
                ..Written::default()
            }),
        }))
}

#[test]
fn summary_copy_lists_each_section_under_its_title_with_the_live_outcomes() {
    use attune_core::export::{summary_html, summary_markdown};
    let dir = tempfile::tempdir().unwrap();
    let meeting = copy_fixture(dir.path());
    let version = meeting.summary().unwrap();
    let Some(Progress::Written(written)) = &meeting.progress else {
        panic!()
    };
    assert_eq!(
        summary_markdown(&meeting, version, Some(written), "2026-11-02"),
        "# Pricing — 2026-11-02\n\n## Overview\n\nWe met. **Price** set at 9k. Terms agreed. Nothing else. More text.\n\n\
         ## Decisions\n\n- Price at 9k [00:01:05]\n\n\
         ## Next steps\n\n- one <b>\n* two\n• three\n- four\n"
    );
    assert_eq!(
        summary_html(&meeting, version, Some(written), "2026-11-02"),
        "<h2>Pricing — 2026-11-02</h2><h3>Overview</h3>\
         <p>We met. <b>Price</b> set at 9k. Terms agreed. Nothing else. More text.</p>\
         <h3>Decisions</h3><ul><li>Price at 9k [00:01:05]</li></ul>\
         <h3>Next steps</h3><ul><li>one &lt;b&gt;</li><li>two</li><li>three</li><li>four</li></ul>"
    );
    // Without written outcomes the sections that list them are left out
    // and the written ones still copy.
    let bare = summary_markdown(&meeting, version, None, "2026-11-02");
    assert!(!bare.contains("Decisions"), "{bare}");
    assert!(bare.contains("## Overview"), "{bare}");

    // Headings, separate paragraphs, non-heading `#1` and unpaired `**`
    // convert to escaped HTML.
    let mut rich = version.clone();
    rich.sections = vec![SummarySection {
        title: "Details".into(),
        body: SectionBody::Written(
            "### Subtopic\n\nFirst para with **unpaired.\n\n#1 priority & done.\n".into(),
        ),
    }];
    assert_eq!(
        summary_html(&meeting, &rich, None, "2026-11-02"),
        "<h2>Pricing — 2026-11-02</h2><h3>Details</h3>\
         <h4>Subtopic</h4>\
         <p>First para with **unpaired.</p>\
         <p>#1 priority &amp; done.</p>"
    );
}

#[test]
fn recap_copy_cuts_the_summary_and_lists_every_outcome_group_done_items_marked() {
    use attune_core::export::{recap_html, recap_markdown};
    let dir = tempfile::tempdir().unwrap();
    let meeting = copy_fixture(dir.path());
    let version = meeting.summary().unwrap();
    let Some(Progress::Written(written)) = &meeting.progress else {
        panic!()
    };
    assert_eq!(
        recap_markdown(&meeting, version, Some(written), "2026-11-02"),
        "# Pricing — 2026-11-02\n\n## Summary\n\nWe met. **Price** set at 9k. Terms agreed.\n\n\
         ## Action items\n\n- [x] Send Speaker 1 the <price> & terms — Speaker 2 (by Friday)\n- [ ] Chase the quote\n\n\
         ## Decisions\n\n- Price at 9k [00:01:05]\n\n\
         ## Risks\n\n- Vendor slips [00:01:05]\n"
    );
    let html = recap_html(&meeting, version, Some(written), "2026-11-02");
    assert!(
        html.contains(
            "<li>☑ Send Speaker 1 the &lt;price&gt; &amp; terms — Speaker 2 (by Friday)</li><li>☐ Chase the quote</li>"
        ),
        "{html}"
    );
    assert!(!html.contains("Drop the pilot"), "{html}");
    assert!(
        html.contains("<p>We met. <b>Price</b> set at 9k. Terms agreed.</p>"),
        "{html}"
    );

    // A bulleted first section is cut to three bullets, not sentences.
    let mut listed = version.clone();
    listed.sections[0].body = SectionBody::Written("### Highlights\n- a\n- b\n- c\n- d\n".into());
    let markdown = recap_markdown(&meeting, &listed, None, "2026-11-02");
    assert_eq!(
        markdown,
        "# Pricing — 2026-11-02\n\n## Summary\n\n- a\n- b\n- c\n"
    );

    // Bold sentence endings stay balanced and count toward the three
    // sentences; custom outcome kinds and fixed due dates copy too.
    let mut bold_end = version.clone();
    bold_end.sections[0].body =
        SectionBody::Written("We met. **Price set at 9.5k.** Terms agreed. Extra sentence.".into());
    let mut extra_written = written.clone();
    let mut fixed_due = Outcome::found(
        OutcomeKind::ActionItem,
        "Sign the order".into(),
        Some("{P1}".into()),
        None,
        vec![],
    );
    fixed_due.due = Some(Due::On(
        attune_core::date::Day::from_civil(2026, 11, 14).unwrap(),
    ));
    extra_written.outcomes.push(fixed_due);
    extra_written.outcomes.push(Outcome::found(
        OutcomeKind::Custom("Follow-ups".into()),
        "Check legal".into(),
        None,
        None,
        vec![],
    ));
    let recap_md = recap_markdown(&meeting, &bold_end, Some(&extra_written), "2026-11-02");
    assert!(
        recap_md.contains("## Summary\n\nWe met. **Price set at 9.5k.** Terms agreed.\n"),
        "{recap_md}"
    );
    assert!(
        recap_md.contains("- [ ] Sign the order — Speaker 1 (due 2026-11-14)"),
        "{recap_md}"
    );
    assert!(
        recap_md.contains("## Follow-ups\n\n- Check legal\n"),
        "{recap_md}"
    );
    let recap_h = recap_html(&meeting, &bold_end, Some(&extra_written), "2026-11-02");
    assert!(
        recap_h.contains("<p>We met. <b>Price set at 9.5k.</b> Terms agreed.</p>"),
        "{recap_h}"
    );

    // A summary with no written sections still copies all outcome groups.
    let mut outcomes_only = version.clone();
    outcomes_only.sections = vec![SummarySection {
        title: "Decisions".into(),
        body: SectionBody::Outcomes(OutcomeKind::Decision),
    }];
    let only_md = recap_markdown(&meeting, &outcomes_only, Some(written), "2026-11-02");
    assert!(!only_md.contains("## Summary"), "{only_md}");
    assert!(only_md.contains("## Action items"), "{only_md}");
    assert!(only_md.contains("## Decisions"), "{only_md}");
}
