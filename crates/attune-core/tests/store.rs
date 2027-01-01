//! Meeting packages on disk: round trips, owner-only files, revisions,
//! claims, which meetings are unfinished, and saves that survive a crash.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use attune_core::clock::{Clock, SystemClock};
use attune_core::correction::{Correction, TranscriptEdit};
use attune_core::date::Timestamp;
use attune_core::fake::synthetic_meeting;
use attune_core::language::Language;
use attune_core::ledger::{LedgerState, TranscriptLedger};
use attune_core::meeting::SavedMeeting;
use attune_core::notes::{Note, NoteEdit};
use attune_core::outcomes::{
    Brief, Due, Made, MeetingOutcomes, OutcomeKind, Progress, SectionBody, SummaryFormat,
    SummarySection, SummaryVersion, Written,
};
use attune_core::store::{
    self, DOCUMENT, MeetingDocument, MeetingEngines, MeetingStore, SavedTurn, Stage, StoreError,
};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::{LedgerWord, MeetingId, SpeakerId, Stability, Turn, TurnId, Word};

const CREATED: Timestamp = Timestamp::from_unix(1_762_610_592);
const LATER: Timestamp = Timestamp::from_unix(1_762_614_192);

fn ledger_of(passages: usize) -> TranscriptLedger {
    let mut ledger = TranscriptLedger::new();
    let events = synthetic_meeting(passages);
    ledger.apply_all(events.iter().map(|e| &e.event));
    ledger
}

fn folders(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn store_saves_a_meeting_and_reads_back_the_same_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();

    let first = store.read(id).unwrap().unwrap();
    assert_eq!(
        (first.revision, &first.stage, first.created_at),
        (1, &Stage::Recording, CREATED)
    );

    let ledger = ledger_of(25);
    let mut document = first;
    document.set_transcript(&ledger.state());
    document.stage = Stage::Live;
    claim.save(&mut document, LATER).unwrap();
    assert_eq!((document.revision, document.updated_at), (2, LATER));

    let saved = store.read(id).unwrap().unwrap();
    assert_eq!(saved, document);
    let mut reloaded = TranscriptLedger::new();
    reloaded.load(&saved.transcript());
    assert_eq!(reloaded.passages(), ledger.passages());
    assert_eq!(reloaded.turns(), ledger.turns());
    assert_eq!(saved.duration(), ledger.turns().last().unwrap().end());
}

#[cfg(unix)]
#[test]
fn store_files_and_folders_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Meetings");
    let store = MeetingStore::new(&root);
    let id = MeetingId::new();
    let _claim = store.create(id, CREATED, Language::English).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&store.folder(id)), 0o700);
    assert_eq!(mode(&store.folder(id).join(DOCUMENT)), 0o600);
}

#[test]
fn store_refuses_a_save_based_on_an_older_revision_and_keeps_the_newer() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    let mut newer = store.read(id).unwrap().unwrap();
    let mut stale = newer.clone();

    newer.title = "Planning".into();
    claim.save(&mut newer, LATER).unwrap();

    stale.title = "Old title".into();
    let error = claim.save(&mut stale, LATER).unwrap_err();
    assert!(
        matches!(
            error,
            StoreError::Conflict {
                expected: 1,
                found: 2
            }
        ),
        "{error}"
    );
    assert_eq!(
        stale.revision, 1,
        "a refused save leaves the document alone"
    );
    let saved = store.read(id).unwrap().unwrap();
    assert_eq!((saved.revision, saved.title.as_str()), (2, "Planning"));
}

#[test]
fn store_never_makes_a_meeting_twice() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    let mut document = store.read(id).unwrap().unwrap();
    let before = document.clone();
    document.stage = Stage::Live;
    claim.save(&mut document, LATER).unwrap();

    // Saving again from the same starting point is refused, not repeated.
    let mut again = before;
    again.stage = Stage::Live;
    assert!(matches!(
        claim.save(&mut again, LATER),
        Err(StoreError::Conflict { .. })
    ));
    drop(claim);
    // Creating the same meeting again is refused too.
    assert!(matches!(
        store.create(id, CREATED, Language::English),
        Err(StoreError::Exists(_))
    ));
    assert_eq!(folders(dir.path()), [id.0.to_string()]);
    assert_eq!(store.read(id).unwrap().unwrap().revision, 2);
}

#[test]
fn store_claim_is_exclusive_and_shows_the_meeting_in_progress() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    assert!(store::in_progress(&store.folder(id)));
    assert!(matches!(store.claim(id), Err(StoreError::Busy(_))));
    drop(claim);
    assert!(
        !store::in_progress(&store.folder(id)),
        "the lock file left behind does not count"
    );
    assert!(store.claim(id).is_ok());
}

#[test]
fn store_claim_waits_for_a_reader_looking_at_the_lock_instead_of_refusing() {
    // The library asks whether a meeting is in progress by taking a shared
    // lock on its lock file for a moment (`store::in_progress`). A claim made
    // in that moment, the final pass's after Stop, is not refused for it.
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    drop(store.create(id, CREATED, Language::English).unwrap());
    let reader = fs::File::open(store.folder(id).join(store::LOCK)).unwrap();
    reader.lock_shared().unwrap();
    let (claimed, outcome) = mpsc::channel();
    let claiming = store.clone();
    std::thread::spawn(move || claimed.send(claiming.claim(id).map(drop)));
    let early = outcome.recv_timeout(Duration::from_millis(100));
    assert!(
        matches!(early, Err(RecvTimeoutError::Timeout)),
        "the claim waits while the reader looks, but got {early:?}"
    );
    drop(reader);
    let claimed = outcome.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(
        claimed.is_ok(),
        "then the claim is taken, but got {claimed:?}"
    );
}

/// A stand-in for the system's Trash: moves a folder into `bin`.
fn into(bin: &Path) -> impl Fn(&Path) -> std::io::Result<()> + '_ {
    move |folder| fs::rename(folder, bin.join(folder.file_name().unwrap()))
}

/// Every file under `folder`, by its path inside it, with its bytes.
fn contents(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read(&path).unwrap())
        })
        .collect();
    files.sort();
    files
}

#[test]
fn store_trash_moves_a_saved_package_whole_and_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (meetings, bin) = (dir.path().join("Meetings"), dir.path().join("Trash"));
    fs::create_dir(&bin).unwrap();
    let store = MeetingStore::new(&meetings);
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    let mut document = store.read(id).unwrap().unwrap();
    document.stage = Stage::Final;
    claim.save(&mut document, LATER).unwrap();
    drop(claim);
    fs::write(store.audio_path(id), b"RIFF audio").unwrap();
    let before = contents(&store.folder(id));

    store.trash(id, &into(&bin)).unwrap();
    assert!(!store.folder(id).exists(), "out of the meetings folder");
    let trashed = bin.join(id.0.to_string());
    let after: Vec<_> = contents(&trashed)
        .into_iter()
        .filter(|(name, _)| name != store::LOCK)
        .collect();
    assert_eq!(
        after,
        before
            .into_iter()
            .filter(|(name, _)| name != store::LOCK)
            .collect::<Vec<_>>(),
        "every file in the Trash, byte for byte"
    );
    assert!(
        SavedMeeting::open(&trashed).unwrap().is_ok(),
        "put back, it opens"
    );
    assert!(
        store.trash(id, &into(&bin)).is_err(),
        "nothing left to move"
    );
}

#[test]
fn store_trash_refuses_a_meeting_in_use_and_moves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (meetings, bin) = (dir.path().join("Meetings"), dir.path().join("Trash"));
    fs::create_dir(&bin).unwrap();
    let store = MeetingStore::new(&meetings);
    // Recording (or continued, or in its final pass): another owner holds it.
    let recording = MeetingId::new();
    let held = store.create(recording, CREATED, Language::English).unwrap();
    // Saved at Stop, its final pass still to run.
    let waiting = MeetingId::new();
    let claim = store.create(waiting, CREATED, Language::English).unwrap();
    let mut document = store.read(waiting).unwrap().unwrap();
    document.stage = Stage::Live;
    claim.save(&mut document, LATER).unwrap();
    drop(claim);
    for id in [recording, waiting] {
        let refused = store.trash(id, &into(&bin));
        assert!(matches!(refused, Err(StoreError::InUse)), "{refused:?}");
        assert!(store.read(id).unwrap().is_some(), "still there");
    }
    assert!(folders(&bin).is_empty(), "nothing moved");
    drop(held);
}

#[test]
fn store_lists_meetings_whose_final_pass_is_still_to_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let with_stage = |stage: Stage| {
        let id = MeetingId::new();
        let claim = store.create(id, CREATED, Language::English).unwrap();
        let mut document = store.read(id).unwrap().unwrap();
        if document.stage != stage {
            document.stage = stage;
            claim.save(&mut document, LATER).unwrap();
        }
        id
    };
    let interrupted = with_stage(Stage::Recording);
    let live = with_stage(Stage::Live);
    let recovered = with_stage(Stage::Interrupted);
    with_stage(Stage::Final);
    with_stage(Stage::Failed {
        reason: "no audio".into(),
    });
    // A crash before the first document: audio and nothing else.
    let audio_only = MeetingId::new();
    fs::create_dir(store.folder(audio_only)).unwrap();
    fs::write(store.audio_path(audio_only), b"RIFF").unwrap();
    // Something else in the folder.
    fs::create_dir(dir.path().join("Notes")).unwrap();
    // Still being recorded.
    let recording = MeetingId::new();
    let _held = store.create(recording, CREATED, Language::English).unwrap();

    let mut expected = vec![interrupted, live, recovered, audio_only];
    expected.sort_by_key(|id| id.0);
    assert_eq!(store.unfinished(), expected);
}

#[test]
fn store_lists_meetings_whose_outcomes_are_still_to_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let with_progress = |progress: Option<Progress>| {
        let id = MeetingId::new();
        drop(store.create(id, CREATED, Language::English).unwrap());
        if let Some(progress) = progress {
            let outcomes = MeetingOutcomes::new(Brief::default(), progress);
            store.save_outcomes(id, &outcomes).unwrap();
            assert_eq!(store::read_outcomes(&store.folder(id)), Some(outcomes));
        }
        id
    };
    let pending = with_progress(Some(Progress::Pending));
    with_progress(Some(Progress::Written(Written::default())));
    with_progress(Some(Progress::Failed {
        reason: "no model".into(),
    }));
    with_progress(None);
    // A long meeting a quit cut short between its parts.
    let writing = with_progress(Some(Progress::Writing {
        parts_read: 2,
        parts: 4,
    }));
    // Written, its summary being written again in another format when a
    // quit came.
    let reformatting = MeetingId::new();
    drop(
        store
            .create(reformatting, CREATED, Language::English)
            .unwrap(),
    );
    let asked = MeetingOutcomes::new(
        Brief {
            summary_format: SummaryFormat::Brief,
            ..Brief::default()
        },
        Progress::Written(Written::default()),
    );
    store.save_outcomes(reformatting, &asked).unwrap();
    let mut due = vec![pending, writing, reformatting];
    due.sort_by_key(|id| id.0);
    assert_eq!(store.outcomes_due(), due);
    // Owner-only, as every file in a package.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(store.folder(pending).join(store::OUTCOMES))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn store_reads_the_last_whole_save_after_a_crash_left_a_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    let mut document = store.read(id).unwrap().unwrap();
    document.title = "Kept".into();
    claim.save(&mut document, LATER).unwrap();
    // A save that died while writing its temporary file.
    let folder = store.folder(id);
    fs::write(
        folder.join("meeting.json.tmp"),
        b"{\"format\": \"attune-rs mee",
    )
    .unwrap();
    drop(claim);

    let read = store.read(id).unwrap().unwrap();
    assert_eq!((read.revision, read.title.as_str()), (2, "Kept"));
    let claim = store.claim(id).unwrap();
    let mut next = read;
    next.title = "Next".into();
    claim.save(&mut next, LATER).unwrap();
    assert_eq!(store.read(id).unwrap().unwrap().title, "Next");
    assert_eq!(
        folders(&folder),
        ["active.lock", "meeting.json"],
        "the next save replaced the partial file"
    );
}

#[test]
fn store_keeps_the_meeting_language_and_reads_version_1_as_english() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let danish = MeetingId::new();
    drop(store.create(danish, CREATED, Language::Danish).unwrap());
    let saved = store.read(danish).unwrap().unwrap();
    assert_eq!(
        (saved.version, saved.language),
        (store::VERSION, Language::Danish)
    );

    // A version 1 package, from before languages: recorded in English.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/attune/7d4b2a90-6e1c-4f3d-8a5b-9c0d1e2f3a4b");
    let old: MeetingId = serde_json::from_str("\"7d4b2a90-6e1c-4f3d-8a5b-9c0d1e2f3a4b\"").unwrap();
    fs::create_dir(store.folder(old)).unwrap();
    fs::copy(fixture.join(DOCUMENT), store.folder(old).join(DOCUMENT)).unwrap();
    let mut document = store.read(old).unwrap().unwrap();
    assert_eq!(
        (document.version, document.language),
        (1, Language::English)
    );
    assert!(document.terms.is_empty(), "no terms before version 4");
    assert_eq!(document.project, None, "no project before version 5");
    assert_eq!(document.engines, None, "made before meetings named engines");
    assert!(document.corrections.is_empty(), "no corrections before 6");
    assert!(document.location.is_empty(), "no location before 7");
    assert!(document.context.is_empty(), "no context before 7");
    // Saved again, it is a current (version 7) document that says so.
    store
        .claim(old)
        .unwrap()
        .save(&mut document, LATER)
        .unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(store.folder(old).join(DOCUMENT)).unwrap()).unwrap();
    assert_eq!(
        (&raw["version"], &raw["language"]),
        (&store::VERSION.into(), &"en".into())
    );
    assert!(raw.get("terms").is_none(), "no terms, none written");
    assert!(raw.get("project").is_none(), "no project, none written");
    assert!(
        raw.get("engines").is_none(),
        "no engines named, none written"
    );
    assert!(
        raw.get("corrections").is_none(),
        "no corrections, none written"
    );
    assert!(raw.get("location").is_none(), "no location, none written");
    assert!(raw.get("context").is_none(), "no context, none written");
}

#[test]
fn store_keeps_a_meetings_engines_in_version_5_where_a_build_without_them_still_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.engines = Some(MeetingEngines {
        live_speech: Some("nemotron-3.5".into()),
        final_speech: Some("whisper-large-v3-turbo".into()),
        live_speakers: Some("sortformer".into()),
        final_speakers: None,
    });
    claim.save(&mut document, LATER).unwrap();
    drop(claim);
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(store.folder(id).join(DOCUMENT)).unwrap()).unwrap();
    // Engines came within version 5: a build from version 5 before them
    // read such a document.
    assert_eq!(raw["version"], store::VERSION);
    assert_eq!(
        raw["engines"],
        serde_json::json!({
            "live_speech": "nemotron-3.5",
            "final_speech": "whisper-large-v3-turbo",
            "live_speakers": "sortformer"
        })
    );
    assert_eq!(store.read(id).unwrap().unwrap().engines, document.engines);

    // A field a build does not know is passed over, not refused: what lets
    // a build from before engines read this package. Shown here with a
    // field this build does not know.
    let mut newer = raw.clone();
    newer["a_later_field"] = serde_json::json!({"anything": 1});
    fs::write(
        store.folder(id).join(DOCUMENT),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    assert_eq!(store.read(id).unwrap().unwrap().engines, document.engines);
}

#[test]
fn store_refuses_a_document_from_a_newer_version() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    fs::create_dir(store.folder(id)).unwrap();
    fs::write(
        store.folder(id).join(DOCUMENT),
        r#"{"format": "attune-rs meeting", "version": 99}"#,
    )
    .unwrap();
    let error = store.read(id).unwrap_err();
    assert!(error.to_string().contains("newer Attune"), "{error}");
}

/// Where the crash child saves; set only for the child process.
const CRASH_DIR: &str = "ATTUNE_TEST_CRASH_DIR";

/// A big document whose content says which revision it is, so a torn or
/// mixed file would show.
fn crash_document(document: &mut MeetingDocument) {
    let marker = document.revision + 1;
    document.title = format!("revision {marker}");
    document.turns = (0..500)
        .map(|index| SavedTurn {
            id: TurnId(index),
            speaker: Some(SpeakerId(0)),
            words: vec![Word::new(
                format!("word{marker}"),
                StreamTime::from_millis(index * 1_000),
                StreamTime::from_millis(index * 1_000 + 500),
            )],
        })
        .collect();
}

/// The child half of the crash test: saves one meeting over and over until
/// it is killed. Run only by `store_saves_survive_being_killed_mid_write`.
#[test]
#[ignore = "run as a child process by the crash test"]
fn crash_child_saves_until_killed() {
    #[allow(
        clippy::disallowed_methods,
        reason = "the child learns its folder from the parent test"
    )]
    let Some(root) = std::env::var_os(CRASH_DIR) else {
        return;
    };
    let store = MeetingStore::new(root);
    let id = store.unfinished()[0];
    let claim = store.claim(id).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    loop {
        crash_document(&mut document);
        claim.save(&mut document, LATER).unwrap();
    }
}

#[test]
fn store_saves_survive_being_killed_mid_write() {
    let mut killed_mid_write = 0;
    for round in 0..3_u64 {
        let dir = tempfile::tempdir().unwrap();
        let store = MeetingStore::new(dir.path());
        let id = MeetingId::new();
        drop(store.create(id, CREATED, Language::English).unwrap());
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["crash_child_saves_until_killed", "--exact", "--ignored"])
            .env(CRASH_DIR, dir.path())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Let it save a while, a different number of times each round.
        let target = 5 + round * 7;
        let deadline = SystemClock.now() + Duration::from_secs(60);
        while store
            .read(id)
            .ok()
            .flatten()
            .is_none_or(|d| d.revision < target)
        {
            assert!(SystemClock.now() < deadline, "the child never saved");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Kill it while it writes: once its temporary file exists.
        let temporary = store.folder(id).join("meeting.json.tmp");
        while !temporary.exists() {
            assert!(SystemClock.now() < deadline, "the child stopped saving");
        }
        child.kill().unwrap();
        child.wait().unwrap();
        killed_mid_write += usize::from(temporary.exists());

        let document = store.read(id).unwrap().expect("a whole document");
        assert!(document.revision >= target);
        let marker = format!("word{}", document.revision);
        assert_eq!(document.title, format!("revision {}", document.revision));
        assert!(
            document.turns.iter().all(|t| t.words[0].text == marker),
            "round {round}: every turn is from revision {}",
            document.revision
        );
        // The meeting can be claimed and saved again.
        let claim = store.claim(id).unwrap();
        let mut next = document;
        next.stage = Stage::Live;
        claim.save(&mut next, LATER).unwrap();
    }
    assert!(
        killed_mid_write > 0,
        "no round killed the child while its temporary file was there"
    );
}

#[test]
fn store_keeps_the_rest_of_the_map_beside_the_topics_and_reads_a_file_from_before() {
    use attune_core::meeting::SavedMeeting;
    use attune_core::outcomes::LoopKind;
    use attune_core::topics::{AgendaProgress, ClosedLoop, MapDetails, Theme, Topic, Visit};

    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    drop(store.create(id, CREATED, Language::English).unwrap());
    let folder = store.folder(id);
    let at = |s: u64| StreamTime::from_millis(s * 1_000);

    // A `topics.json` as Attune wrote it before the rest of the map was
    // kept: its topics read, and the rest is none.
    fs::write(
        folder.join(store::TOPICS),
        r#"{"format":"attune-rs topics","version":1,"topics":[{"label":"Budget","visits":[{"start":0.0,"end":60.0}]}]}"#,
    )
    .unwrap();
    let budget = Topic {
        label: "Budget".into(),
        summary: None,
        visits: vec![Visit {
            start: at(0),
            end: at(60),
        }],
    };
    assert_eq!(store::read_topics(&folder), std::slice::from_ref(&budget));
    assert_eq!(store::read_map_details(&folder), MapDetails::default());
    let opened = SavedMeeting::open(&folder).unwrap().unwrap();
    assert_eq!(opened.topics, std::slice::from_ref(&budget));
    assert!(opened.map.is_empty());

    // Saved with the rest of the map, both read back.
    let details = MapDetails {
        closed_loops: vec![ClosedLoop {
            id: "L1".into(),
            kind: LoopKind::Question,
            text: "Who pays?".into(),
            raised: vec![at(5)],
            outcome: Some("Finance".into()),
            closed: vec![at(20)],
            by_person: false,
        }],
        themes: vec![Theme {
            id: "T1".into(),
            text: "{P2} wants it cheaper".into(),
            said: vec![at(10)],
        }],
        agenda: vec![AgendaProgress {
            id: "A1".into(),
            discussed: vec![at(5)],
            done: vec![at(20)],
        }],
    };
    store
        .save_topics(id, std::slice::from_ref(&budget), &details)
        .unwrap();
    assert_eq!(store::read_topics(&folder), std::slice::from_ref(&budget));
    assert_eq!(store::read_map_details(&folder), details);
    assert_eq!(SavedMeeting::open(&folder).unwrap().unwrap().map, details);

    // The file a build from before reads: the same format and version, the
    // topics where they were (it passes over fields it does not know).
    #[derive(serde::Deserialize)]
    struct Before {
        format: String,
        version: u32,
        topics: Vec<Topic>,
    }
    let before: Before =
        serde_json::from_slice(&fs::read(folder.join(store::TOPICS)).unwrap()).unwrap();
    assert_eq!(
        (before.format.as_str(), before.version, before.topics),
        ("attune-rs topics", 1, vec![budget])
    );
}

#[test]
fn a_saved_meeting_opens_with_the_terms_it_was_recognized_with_and_an_old_one_with_none() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());

    // "Planning", saved in version 1 with its outcomes, before terms.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/attune/0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a");
    let old = dir.path().join("0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a");
    fs::create_dir(&old).unwrap();
    for file in ["meeting.json", "outcomes.json"] {
        fs::copy(fixture.join(file), old.join(file)).unwrap();
    }
    let before: Vec<Vec<u8>> = ["meeting.json", "outcomes.json"]
        .iter()
        .map(|f| fs::read(old.join(f)).unwrap())
        .collect();
    let planning = SavedMeeting::open(&old).unwrap().unwrap();
    assert_eq!(planning.title, "Planning");
    assert!(planning.terms.is_empty());
    assert!(matches!(planning.progress, Some(Progress::Written(_))));
    let after: Vec<Vec<u8>> = ["meeting.json", "outcomes.json"]
        .iter()
        .map(|f| fs::read(old.join(f)).unwrap())
        .collect();
    assert_eq!(after, before, "reading writes nothing");

    // A meeting recognized with terms opens with them.
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.terms = Terms::parse("Ledgerline, Tallybook");
    claim.save(&mut document, LATER).unwrap();
    drop(claim);
    let opened = SavedMeeting::open(&store.folder(id)).unwrap().unwrap();
    assert_eq!(opened.terms, Terms::new(["Ledgerline", "Tallybook"]));
}

#[test]
fn notes_written_in_version_1_read_and_an_edit_keeps_them_in_version_2() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    // "Planning" with the notes typed while it recorded, in version 1:
    // every note at its time.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/attune/0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a");
    let id: MeetingId = serde_json::from_str("\"0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a\"").unwrap();
    fs::create_dir(store.folder(id)).unwrap();
    for file in ["meeting.json", "notes.json"] {
        fs::copy(fixture.join(file), store.folder(id).join(file)).unwrap();
    }
    let at = |seconds: f64| Some(StreamTime::from_secs_f64(seconds));
    let budget = Note::new(at(7.6), "Budget draft due Friday").unwrap();
    let supplier = Note::new(at(16.6), "Ask the supplier about delivery dates").unwrap();
    assert_eq!(
        SavedMeeting::open(&store.folder(id))
            .unwrap()
            .unwrap()
            .notes,
        [budget.clone(), supplier.clone()]
    );

    store
        .edit_note(
            id,
            &budget,
            &NoteEdit::Rewrite("Budget draft due Monday".into()),
        )
        .unwrap();
    let after = Note::new(None, "Share the floor plan").unwrap();
    store.add_note(id, after.clone()).unwrap();
    assert_eq!(
        store::read_notes(&store.folder(id)),
        [
            Note::new(at(7.6), "Budget draft due Monday").unwrap(),
            supplier.clone(),
            after
        ]
    );
    let file: serde_json::Value =
        serde_json::from_slice(&fs::read(store.folder(id).join(store::NOTES)).unwrap()).unwrap();
    assert_eq!(file["version"], 2);
    assert!(
        file["notes"][2].get("at").is_none(),
        "no time after the meeting"
    );

    // A note no longer as shown is refused, and the file stays.
    assert!(matches!(
        store.edit_note(id, &budget, &NoteEdit::Delete),
        Err(StoreError::NoSuchNote)
    ));
    store.edit_note(id, &supplier, &NoteEdit::Delete).unwrap();
    assert_eq!(store::read_notes(&store.folder(id)).len(), 2);
}

#[test]
fn store_keeps_the_alert_rules_beside_the_alerts_and_reads_a_file_from_before() {
    use attune_core::alerts::{Alert, Level, MeetingAlerts, Rule};

    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    drop(store.create(id, CREATED, Language::English).unwrap());
    let folder = store.folder(id);
    let at = StreamTime::from_millis(119_400);

    // An `alerts.json` as Attune wrote it before rules were kept: its
    // alerts read, naming no rule, and the meeting kept no rules.
    fs::write(
        folder.join(store::ALERTS),
        r#"{"format":"attune-rs alerts","version":1,"alerts":[{"when":"the prospect asks about price, a discount or contract terms","at":119.4}]}"#,
    )
    .unwrap();
    let before = store::read_alerts(&folder);
    assert!(before.rules.is_empty());
    assert_eq!(before.alerts.len(), 1);
    assert_eq!(before.alerts[0].rule, "");
    assert_eq!(
        before.alerts[0].title(),
        "the prospect asks about price, a discount or contract terms"
    );
    assert_eq!(before.alerts[0].at, at);
    let opened = SavedMeeting::open(&folder).unwrap().unwrap();
    assert_eq!(
        (opened.alerts, opened.alert_rules),
        (before.alerts, Vec::new())
    );

    // Saved with the rules it ran with, each alert naming its rule.
    let follow_up = Rule::new(
        "Follow-up promised",
        "someone says they will check something and come back",
        Level::More,
    );
    let kept = MeetingAlerts {
        rules: vec![follow_up.clone()],
        alerts: vec![Alert::of(&follow_up, at)],
    };
    store.save_alerts(id, &kept).unwrap();
    assert_eq!(store::read_alerts(&folder), kept);
    let opened = SavedMeeting::open(&folder).unwrap().unwrap();
    assert_eq!(opened.alert_rules, kept.rules);
    assert_eq!(opened.alerts[0].title(), "Follow-up promised");

    // The file a build from before reads: the same format and version, the
    // alerts where they were, each with its condition and time.
    #[derive(serde::Deserialize)]
    struct BeforeAlert {
        when: String,
        at: StreamTime,
    }
    #[derive(serde::Deserialize)]
    struct Before {
        format: String,
        version: u32,
        alerts: Vec<BeforeAlert>,
    }
    let before: Before =
        serde_json::from_slice(&fs::read(folder.join(store::ALERTS)).unwrap()).unwrap();
    assert_eq!(
        (before.format.as_str(), before.version),
        ("attune-rs alerts", 1)
    );
    assert_eq!(
        (before.alerts[0].when.as_str(), before.alerts[0].at),
        (follow_up.when.as_str(), at)
    );
}

/// An `outcomes.json` as the build before due dates, Reminders, summary
/// formats and summary versions wrote it (version 2) reads as it did: due
/// dates as said, the summary Standard and not being written again, and
/// its one summary the first version; saved again (as version 4), it
/// keeps what it held.
#[test]
fn outcomes_written_before_due_dates_and_formats_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    drop(store.create(id, CREATED, Language::English).unwrap());
    let before = r#"{
  "format": "attune-rs outcomes",
  "version": 2,
  "brief": {
    "meeting_type": "sales-call",
    "agenda": ["Pricing"]
  },
  "progress": {
    "state": "written",
    "outcomes": [
      {"kind": "Action item", "title": "Send the contract", "owner": "{P2}", "due": "by Friday", "evidence": [6.0], "done": true},
      {"kind": "Decision", "title": "Launch on Thursday the 12th", "evidence": [12.0], "edited": true, "suggested_title": "Launch on Thursday"}
    ],
    "summary": [
      {"title": "Overview", "body": {"written": "We met."}},
      {"title": "Action items", "body": {"outcomes": "Action item"}}
    ],
    "title": "Launch"
  }
}
"#;
    fs::write(store.folder(id).join(store::OUTCOMES), before).unwrap();
    let read = store::read_outcomes(&store.folder(id)).unwrap();
    assert_eq!(read.brief.summary_format, SummaryFormat::Standard);
    assert_eq!(read.summary_writing(), None);
    let Progress::Written(written) = &read.progress else {
        panic!("{read:?}")
    };
    assert_eq!(written.outcomes[0].due, Some(Due::Said("by Friday".into())));
    assert!(written.outcomes[0].done);
    assert_eq!(written.outcomes[0].sent_to_reminders, None);
    assert_eq!(
        written.outcomes[1].suggested_title.as_deref(),
        Some("Launch on Thursday")
    );
    assert!(written.parts.is_empty());
    assert_eq!(written.title.as_deref(), Some("Launch"));
    assert_eq!(
        read.summaries,
        [SummaryVersion {
            at: None,
            made: Made::Written,
            format: SummaryFormat::Standard,
            sections: vec![
                SummarySection {
                    title: "Overview".into(),
                    body: SectionBody::Written("We met.".into()),
                },
                SummarySection {
                    title: "Action items".into(),
                    body: SectionBody::Outcomes(OutcomeKind::ActionItem),
                },
            ],
        }]
    );
    assert_eq!(read.summary_format(), SummaryFormat::Standard);
    assert!(store.outcomes_due().is_empty());
    // Saved again, it reads the same, the summary beside the progress.
    store.save_outcomes(id, &read).unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(store.folder(id).join(store::OUTCOMES)).unwrap()).unwrap();
    assert_eq!(saved["version"], 5);
    assert_eq!(
        saved["brief"]["meeting_type"], "sales-call",
        "a built-in by its ID"
    );
    assert!(saved["progress"].get("summary").is_none(), "{saved}");
    assert_eq!(saved["summaries"][0]["made"], "written");
    assert_eq!(store::read_outcomes(&store.folder(id)), Some(read));
}

/// A meeting of a type the person made keeps the type whole in its brief,
/// so it reads back the same whatever became of the type since; a file
/// from a newer build is passed over, as before.
#[test]
fn outcomes_keep_an_own_meeting_type_whole() {
    use attune_core::alerts::{Level, Rule};
    use attune_core::meeting_types::{LookFor, MeetingType};

    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    drop(store.create(id, CREATED, Language::English).unwrap());
    let board = MeetingType::new(
        "7d1f0c9e-2a4b-4c59-9e1d-3f6a8b2c4d10".into(),
        "Board review",
        vec![LookFor::new("Risk owner", "Who takes a risk on.")],
        vec![Rule::new("Budget", "the budget comes up", Level::More)],
        vec!["Numbers".into()],
    );
    let outcomes = MeetingOutcomes::new(
        Brief {
            meeting_type: board.clone(),
            ..Brief::default()
        },
        Progress::Pending,
    );
    store.save_outcomes(id, &outcomes).unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(store.folder(id).join(store::OUTCOMES)).unwrap()).unwrap();
    assert_eq!(saved["version"], 5);
    assert_eq!(saved["brief"]["meeting_type"]["name"], "Board review");
    assert_eq!(
        saved["brief"]["meeting_type"]["look_for"][0]["name"],
        "Risk owner"
    );
    let read = store::read_outcomes(&store.folder(id)).unwrap();
    assert_eq!(read.brief.meeting_type, board);
    let mut newer = saved.clone();
    newer["version"] = 6.into();
    fs::write(
        store.folder(id).join(store::OUTCOMES),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    assert_eq!(store::read_outcomes(&store.folder(id)), None);
}

/// Version 4 and 5 `outcomes.json` files written before meeting types gained
/// `default_summary_format` and `default_agenda` still deserialize cleanly,
/// and custom meeting types with those fields round-trip whole.
#[test]
fn outcomes_v4_and_v5_deserialize_meeting_types_with_and_without_templates() {
    use attune_core::meeting_types::{AgendaTemplate, MeetingType};

    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    drop(store.create(id, CREATED, Language::English).unwrap());

    for version in [4u32, 5u32] {
        let legacy = serde_json::json!({
            "format": "attune-rs outcomes",
            "version": version,
            "brief": {
                "meeting_type": {
                    "id": "custom-legacy",
                    "name": "Legacy review",
                    "look_for": [],
                    "alert_rules": [],
                    "summary_sections": ["Overview"]
                }
            },
            "progress": { "state": "pending" },
            "summaries": []
        });
        fs::write(
            store.folder(id).join(store::OUTCOMES),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        let read = store::read_outcomes(&store.folder(id)).unwrap();
        assert_eq!(read.brief.meeting_type.id, "custom-legacy");
        assert_eq!(read.brief.meeting_type.default_summary_format, None);
        assert!(read.brief.meeting_type.default_agenda.is_empty());
    }

    let templated = MeetingType::new(
        "custom-templated".into(),
        "Quarterly review",
        Vec::new(),
        Vec::new(),
        vec!["Highlights".into()],
    )
    .with_default_summary_format(Some("detailed"))
    .with_default_agenda(vec![AgendaTemplate::new("KPIs", Some("all reviewed"))]);
    let outcomes = MeetingOutcomes::new(
        Brief {
            meeting_type: templated.clone(),
            ..Brief::default()
        },
        Progress::Pending,
    );
    store.save_outcomes(id, &outcomes).unwrap();
    let read = store::read_outcomes(&store.folder(id)).unwrap();
    assert_eq!(read.brief.meeting_type, templated);
}

/// Custom summary formats save whole in `brief.summary_format` and each
/// version's `format` (version 5), so editing or deleting the format later
/// preserves existing meetings and version history while detecting when an
/// edited version of the same format is requested again.
#[test]
fn outcomes_keep_custom_summary_formats_whole_and_detect_edits() {
    use attune_core::summary_formats::{
        CustomSection, CustomSummaryFormat, IncludedOutcomes, SummaryLength,
    };

    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    drop(store.create(id, CREATED, Language::English).unwrap());

    let memo_v1 = SummaryFormat::Custom(CustomSummaryFormat::new(
        "9f3a1c2d-8b4e-4d7a-9c5f-1e2d3c4b5a6f".into(),
        "Board memo",
        SummaryLength::Detailed,
        "Lead with numbers.",
        vec![CustomSection::new("Executive summary", "Two sentences.")],
        IncludedOutcomes {
            decisions: true,
            action_items: true,
            ..IncludedOutcomes::default()
        },
    ));
    let mut outcomes = MeetingOutcomes::new(
        Brief {
            summary_format: memo_v1.clone(),
            ..Brief::default()
        },
        Progress::Written(attune_core::outcomes::Written::default()),
    );
    outcomes.add_summary(
        memo_v1.clone(),
        vec![SummarySection {
            title: "Executive summary".into(),
            body: SectionBody::Written("Numbers look solid.".into()),
        }],
        CREATED,
    );
    store.save_outcomes(id, &outcomes).unwrap();

    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(store.folder(id).join(store::OUTCOMES)).unwrap()).unwrap();
    assert_eq!(saved["version"], 5);
    assert_eq!(saved["brief"]["summary_format"]["name"], "Board memo");
    assert_eq!(saved["summaries"][0]["format"]["name"], "Board memo");

    let mut read = store::read_outcomes(&store.folder(id)).unwrap();
    assert_eq!(read, outcomes);
    assert_eq!(read.summary_writing(), None);

    // Same custom ID with edited content is detected as needing a rewrite.
    let memo_v2 = SummaryFormat::Custom(CustomSummaryFormat::new(
        "9f3a1c2d-8b4e-4d7a-9c5f-1e2d3c4b5a6f".into(),
        "Board memo",
        SummaryLength::Brief,
        "Three bullets.",
        vec![CustomSection::new("Executive summary", "One line.")],
        IncludedOutcomes {
            decisions: true,
            action_items: true,
            ..IncludedOutcomes::default()
        },
    ));
    read.brief.summary_format = memo_v2.clone();
    assert_eq!(read.summary_writing(), Some(memo_v2.clone()));

    // Adding the v2 summary and restoring v1 sets brief.summary_format back
    // to v1 without leaving a rewrite pending.
    read.add_summary(
        memo_v2,
        vec![SummarySection {
            title: "Executive summary".into(),
            body: SectionBody::Written("Brief.".into()),
        }],
        LATER,
    );
    assert!(read.edit_summary(1, &attune_core::outcomes::SummaryEdit::Restore(0), LATER));
    assert_eq!(read.brief.summary_format, memo_v1);
    assert_eq!(read.summary_writing(), None);
}

/// A version 2 file whose summary was being written again in Brief, and
/// one still pending: the first keeps its Standard summary as the version
/// being replaced, and is still due; the pending one has no summary.
#[test]
fn outcomes_from_before_versions_keep_their_summary_format_and_pending_state() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let rewriting = MeetingId::new();
    let pending = MeetingId::new();
    for id in [rewriting, pending] {
        drop(store.create(id, CREATED, Language::English).unwrap());
    }
    fs::write(
        store.folder(rewriting).join(store::OUTCOMES),
        r#"{"format": "attune-rs outcomes", "version": 2,
  "brief": {"meeting_type": "general", "summary_format": "brief"},
  "progress": {"state": "written", "outcomes": [], "summary_format": "detailed",
    "summary": [{"title": "Overview", "body": {"written": "Long."}}]}}"#,
    )
    .unwrap();
    fs::write(
        store.folder(pending).join(store::OUTCOMES),
        r#"{"format": "attune-rs outcomes", "version": 2,
  "brief": {"meeting_type": "general"}, "progress": {"state": "pending"}}"#,
    )
    .unwrap();
    let read = store::read_outcomes(&store.folder(rewriting)).unwrap();
    assert_eq!(read.summaries.len(), 1);
    assert_eq!(read.summary_format(), SummaryFormat::Detailed);
    assert_eq!(read.summary_writing(), Some(SummaryFormat::Brief));
    let waiting = store::read_outcomes(&store.folder(pending)).unwrap();
    assert!(waiting.summaries.is_empty());
    let mut due = vec![rewriting, pending];
    due.sort_by_key(|id| id.0);
    assert_eq!(store.outcomes_due(), due);
}

/// A final meeting of `passages` synthetic passages, saved.
fn final_meeting(store: &MeetingStore, passages: usize) -> MeetingId {
    let id = MeetingId::new();
    let claim = store.create(id, CREATED, Language::English).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.set_transcript(&ledger_of(passages).state());
    document.stage = Stage::Final;
    claim.save(&mut document, LATER).unwrap();
    id
}

/// The correction of meeting `id`'s passage `index` to `text`, as the
/// window makes it from the meeting it shows.
fn correction(store: &MeetingStore, id: MeetingId, index: usize, text: &str) -> TranscriptEdit {
    let meeting = SavedMeeting::open(&store.folder(id)).unwrap().unwrap();
    let passage = &meeting.passages()[index];
    TranscriptEdit::words(meeting.saved_turns(&passage.turns), text).unwrap()
}

fn passage_texts(store: &MeetingStore, id: MeetingId) -> Vec<String> {
    let meeting = SavedMeeting::open(&store.folder(id)).unwrap().unwrap();
    meeting.passages().iter().map(|p| p.text()).collect()
}

#[test]
fn store_saves_a_correction_in_version_6_and_its_undo_puts_the_words_back() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = final_meeting(&store, 3);
    let before = passage_texts(&store, id);
    let original = store.read(id).unwrap().unwrap();

    let edit = correction(&store, id, 1, "Corrected by hand.");
    store.edit_transcript(id, &edit, LATER).unwrap();
    let after = passage_texts(&store, id);
    assert_eq!(after[1], "Corrected by hand.");
    assert_eq!((&after[0], &after[2]), (&before[0], &before[2]));

    // On disk: current version, the stretch corrected, and it reads back whole.
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(store.folder(id).join(DOCUMENT)).unwrap()).unwrap();
    assert_eq!(raw["version"], store::VERSION);
    let span = edit.span().unwrap();
    assert_eq!(
        raw["corrections"],
        serde_json::json!([{"start": span.start, "end": span.end}])
    );
    let saved = store.read(id).unwrap().unwrap();
    assert_eq!(saved.corrections, [span]);
    assert_eq!(saved.revision, original.revision + 1);
    let reread: MeetingDocument = serde_json::from_value(raw).unwrap();
    assert_eq!(reread, saved);

    store.edit_transcript(id, &edit.undo(), LATER).unwrap();
    let undone = store.read(id).unwrap().unwrap();
    assert_eq!(undone.turns, original.turns, "the words as they were");
    assert!(undone.corrections.is_empty(), "nothing corrected any more");
}

#[test]
fn store_refuses_a_correction_of_a_passage_changed_since_it_was_shown() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = final_meeting(&store, 3);
    // Two corrections made from the same view of the meeting.
    let first = correction(&store, id, 1, "First correction.");
    let stale = correction(&store, id, 1, "Second correction.");
    let other = correction(&store, id, 2, "Another passage.");
    store.edit_transcript(id, &first, LATER).unwrap();
    let saved = store.read(id).unwrap().unwrap();

    let error = store.edit_transcript(id, &stale, LATER).unwrap_err();
    assert!(matches!(error, StoreError::NoSuchPassage), "{error}");
    assert_eq!(
        store.read(id).unwrap().unwrap(),
        saved,
        "nothing written: the newer correction is kept"
    );
    // Repeating a saved correction finds its passage gone too.
    assert!(matches!(
        store.edit_transcript(id, &first, LATER),
        Err(StoreError::NoSuchPassage)
    ));
    // A passage nobody changed since is still corrected.
    store.edit_transcript(id, &other, LATER).unwrap();
    let texts = passage_texts(&store, id);
    assert_eq!(
        (texts[1].as_str(), texts[2].as_str()),
        ("First correction.", "Another passage.")
    );
}

#[test]
fn store_corrects_only_a_final_transcript_and_not_while_it_is_in_use() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = final_meeting(&store, 2);
    let edit = correction(&store, id, 0, "Too early.");
    {
        let claim = store.claim(id).unwrap();
        assert!(matches!(
            store.edit_transcript(id, &edit, LATER),
            Err(StoreError::Busy(_))
        ));
        let mut document = claim.read().unwrap().unwrap();
        document.stage = Stage::Live;
        claim.save(&mut document, LATER).unwrap();
    }
    let saved = store.read(id).unwrap().unwrap();
    assert!(matches!(
        store.edit_transcript(id, &edit, LATER),
        Err(StoreError::NotFinal)
    ));
    assert_eq!(store.read(id).unwrap().unwrap(), saved);
}

fn ms(ms: u64) -> StreamTime {
    StreamTime::from_millis(ms)
}

fn final_turn(id: u64, speaker: u32, words: &[(&str, u64, u64)]) -> Turn {
    Turn {
        id: TurnId(id),
        speaker: Some(SpeakerId(speaker)),
        words: words
            .iter()
            .map(|(text, start, end)| LedgerWord {
                word: Word::new(*text, ms(*start), ms(*end)),
                stability: Stability::Final,
            })
            .collect(),
    }
}

fn rows(document: &MeetingDocument) -> Vec<(TurnId, Option<SpeakerId>, String)> {
    document
        .turns
        .iter()
        .map(|t| {
            let words: Vec<&str> = t.words.iter().map(|w| w.text.as_str()).collect();
            (t.id, t.speaker, words.join(" "))
        })
        .collect()
}

#[test]
fn final_transcript_keeps_corrected_stretches_deletions_included_and_takes_the_rest() {
    let mut document = MeetingDocument::new(MeetingId::new(), CREATED, Language::English);
    // As the person left it: turn 1 moved to voice 2 and corrected, a
    // deleted passage from 3.0 to 4.0 s, turn 3 untouched.
    document.set_transcript(&LedgerState {
        turns: vec![
            final_turn(1, 2, &[("Hello", 0, 400), ("Sam.", 500, 900)]),
            final_turn(3, 0, &[("Later", 6_000, 6_400)]),
        ],
        ..Default::default()
    });
    document.corrections = vec![
        Correction {
            start: ms(0),
            end: ms(900),
        },
        Correction {
            start: ms(3_000),
            end: ms(4_000),
        },
    ];
    // The final pass: one turn over everything, with the deleted words
    // heard again.
    document.set_final_transcript(&LedgerState {
        turns: vec![final_turn(
            1,
            0,
            &[
                ("Hello", 100, 400),
                ("there.", 500, 900),
                ("Before", 1_500, 2_000),
                ("Thank", 3_100, 3_500),
                ("you.", 3_500, 3_900),
                ("Between", 4_500, 5_000),
                ("Latest", 6_000, 6_500),
            ],
        )],
        ..Default::default()
    });
    assert_eq!(
        rows(&document),
        [
            (TurnId(1), Some(SpeakerId(2)), "Hello Sam.".into()),
            (TurnId(4), Some(SpeakerId(0)), "Before".into()),
            (TurnId(5), Some(SpeakerId(0)), "Between Latest".into()),
        ],
        "the corrected words and voice stay with their ID; the deleted \
         words stay deleted; the pass's turn is split around them, its \
         parts taking new IDs"
    );
    // Every word in time order across the turns, as a ledger loads them.
    let starts: Vec<StreamTime> = document
        .turns
        .iter()
        .flat_map(|t| t.words.iter().map(|w| w.start))
        .collect();
    assert!(starts.is_sorted());
    assert_eq!(document.corrections.len(), 2, "they stay corrected");
}

#[test]
fn store_reads_version_6_document_and_saves_details_in_version_7_within_limits() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let id = MeetingId::new();
    let folder = store.folder(id);
    fs::create_dir(&folder).unwrap();
    let v6 = serde_json::json!({
        "format": "attune-rs meeting",
        "version": 6,
        "id": id,
        "revision": 4,
        "created_at": CREATED,
        "updated_at": CREATED,
        "title": "Board review",
        "language": "en",
        "stage": { "state": "final" },
        "turns": [],
        "speakers": { "segments": [], "remaps": [] },
        "corrections": [{ "start": 0.0, "end": 1.0 }]
    });
    fs::write(
        folder.join(DOCUMENT),
        serde_json::to_vec_pretty(&v6).unwrap(),
    )
    .unwrap();

    let document = store.read(id).unwrap().unwrap();
    assert_eq!(document.version, 6);
    assert_eq!(document.title, "Board review");
    assert_eq!(document.location, "");
    assert_eq!(document.context, "");
    assert_eq!(document.corrections.len(), 1);
    let opened = SavedMeeting::open(&folder).unwrap().unwrap();
    assert_eq!(
        (opened.location.as_str(), opened.context.as_str()),
        ("", "")
    );

    // Saving details writes version 7, collapses location to one line within
    // MAX_LOCATION, preserves newlines in context within MAX_CONTEXT, and
    // keeps existing fields untouched.
    let long_location = format!("  Room   4B\n  {}  ", "x".repeat(store::MAX_LOCATION + 40));
    let long_context = format!(
        "  Line one\r\nLine two\n{}  ",
        "y".repeat(store::MAX_CONTEXT + 50)
    );
    let details = store::MeetingDetails::new("  Q4 Board Review  ", &long_location, &long_context);
    store.set_details(id, &details, LATER).unwrap();

    let saved = store.read(id).unwrap().unwrap();
    assert_eq!(saved.version, store::VERSION);
    assert_eq!(saved.revision, 5);
    assert_eq!(saved.title, "Q4 Board Review");
    assert!(!saved.location.contains('\n'));
    assert!(saved.location.starts_with("Room 4B "));
    assert_eq!(saved.location.chars().count(), store::MAX_LOCATION);
    assert!(saved.context.starts_with("Line one\nLine two\n"));
    assert!(!saved.context.contains('\r'));
    assert_eq!(saved.context.chars().count(), store::MAX_CONTEXT);
    assert_eq!(saved.corrections.len(), 1);

    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join(DOCUMENT)).unwrap()).unwrap();
    assert_eq!(raw["version"], store::VERSION);
    assert_eq!(raw["location"], saved.location);
    assert_eq!(raw["context"], saved.context);

    // Repeating the same details is a no-op and does not bump the revision.
    store.set_details(id, &details, LATER).unwrap();
    assert_eq!(store.read(id).unwrap().unwrap().revision, 5);

    // Claimed by another owner (recording or final pass): refused as Busy.
    let claim = store.claim(id).unwrap();
    let other = store::MeetingDetails::new("Changed", "Online", "Notes");
    assert!(matches!(
        store.set_details(id, &other, LATER),
        Err(StoreError::Busy(_))
    ));
    drop(claim);

    // Clearing location and context omits both keys on disk.
    let cleared = store::MeetingDetails::new("Q4 Board Review", "   ", "\n\t ");
    store.set_details(id, &cleared, LATER).unwrap();
    let raw_cleared: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join(DOCUMENT)).unwrap()).unwrap();
    assert!(raw_cleared.get("location").is_none());
    assert!(raw_cleared.get("context").is_none());

    // Pinning and archiving are mutually exclusive and persist in v8.
    store.set_pinned(id, true, LATER).unwrap();
    let doc = store.read(id).unwrap().unwrap();
    assert!(doc.pinned && !doc.archived);

    store.set_archived(id, true, LATER).unwrap();
    let doc = store.read(id).unwrap().unwrap();
    assert!(!doc.pinned && doc.archived);

    store.set_pinned(id, true, LATER).unwrap();
    let doc = store.read(id).unwrap().unwrap();
    assert!(doc.pinned && !doc.archived);

    store.set_pinned(id, false, LATER).unwrap();
    let raw_unpinned: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join(DOCUMENT)).unwrap()).unwrap();
    assert!(raw_unpinned.get("pinned").is_none());
    assert!(raw_unpinned.get("archived").is_none());

    // Hand-edited overlong values on disk are normalized on read.
    let mut hand = raw_cleared;
    hand["location"] = serde_json::json!(format!("A\nB {}", "z".repeat(store::MAX_LOCATION + 20)));
    hand["context"] = serde_json::json!(format!("  {}\r\nend  ", "w".repeat(store::MAX_CONTEXT)));
    fs::write(folder.join(DOCUMENT), serde_json::to_vec(&hand).unwrap()).unwrap();
    let reread = store.read(id).unwrap().unwrap();
    assert!(!reread.location.contains('\n'));
    assert_eq!(reread.location.chars().count(), store::MAX_LOCATION);
    assert_eq!(reread.context.chars().count(), store::MAX_CONTEXT);
}
