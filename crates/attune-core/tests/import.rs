//! Meetings made from files: a transcript saved elsewhere becomes a final
//! meeting the library reads, and recordings made elsewhere become a
//! package the final pass picks up. Synthetic files only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::fs;
use std::path::{Path, PathBuf};

use attune_core::date::Timestamp;
use attune_core::import::{self, Setup};
use attune_core::language::Language;
use attune_core::meeting::{SavedMeeting, Status};
use attune_core::store::{MeetingEngines, MeetingStore, Stage};
use attune_core::terms::Terms;
use attune_core::transcript::MeetingId;

const NOW: Timestamp = Timestamp::from_unix(1_762_614_192);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn open(store: &MeetingStore, id: MeetingId) -> SavedMeeting {
    SavedMeeting::open(&store.folder(id)).unwrap().unwrap()
}

/// Each passage as the saved transcript shows it: its speaker's name and
/// its text.
fn lines(meeting: &SavedMeeting) -> Vec<String> {
    meeting
        .passages()
        .iter()
        .map(|p| format!("{}: {}", meeting.speaker_name(p.speaker), p.text()))
        .collect()
}

#[test]
fn import_transcript_makes_a_final_meeting_from_markdown() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let project = uuid::Uuid::new_v4();
    let setup = Setup {
        language: Language::Danish,
        terms: Terms::parse("Grace"),
        project: Some(project),
        ..Setup::default()
    };
    let transcript = import::read(&fixture("import/standup.md")).unwrap();
    let id = MeetingId::new();
    store
        .import_transcript(id, &transcript, &setup, NOW)
        .unwrap();

    let meeting = open(&store, id);
    assert_eq!(meeting.status, Status::Final);
    assert_eq!(meeting.title, "Platform standup");
    // The file says English; the card's Danish is for files that don't say.
    assert_eq!(meeting.language, Language::English);
    assert_eq!(meeting.project, Some(project));
    assert_eq!(
        lines(&meeting),
        [
            "Ada: Good morning. The release build is green again.",
            "Grace: Great. Can we move the launch to Thursday?",
            "Speaker 3: Thursday works if the docs land by Wednesday.",
            "Ada: I will send the docs tonight.",
        ]
    );
    assert_eq!(meeting.duration().as_secs_f64(), 24.0);
    // Nothing to transcribe again: no audio, no final pass.
    assert!(store.unfinished().is_empty());
    let document = store.read(id).unwrap().unwrap();
    assert_eq!(document.terms, Terms::parse("Grace"));
}

#[test]
fn import_transcript_reads_json_with_participants_and_the_cards_title() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path());
    let setup = Setup {
        title: "  Morning sync ".into(),
        ..Setup::default()
    };
    let transcript = import::read(&fixture("import/standup.json")).unwrap();
    let id = MeetingId::new();
    store
        .import_transcript(id, &transcript, &setup, NOW)
        .unwrap();

    let meeting = open(&store, id);
    assert_eq!(meeting.title, "Morning sync");
    assert_eq!(meeting.language, Language::Danish);
    assert_eq!(
        meeting.created_at,
        Timestamp::parse("2026-11-03T09:40:00Z").unwrap()
    );
    assert_eq!(lines(&meeting), ["Ada: God morgen.", "Speaker 2: Hej."]);
}

#[test]
fn import_transcript_reads_back_attune_exports() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("../attune-cli/tests/golden");
    for name in [
        "export.md",
        "export.json",
        "export-outcomes.md",
        "export-notes.json",
    ] {
        let transcript = import::read(&golden.join(name)).unwrap();
        assert!(!transcript.turns.is_empty(), "{name} has no turns");
        // The notes an export carries are not read as speech.
        assert!(
            transcript
                .turns
                .iter()
                .all(|t| !t.text.contains("floor plan")),
            "{name}: {:?}",
            transcript.turns
        );
    }
    let markdown = import::read(&golden.join("export.md")).unwrap();
    assert_eq!(markdown.title, "Launch sync");
    assert_eq!(
        markdown.created_at,
        Timestamp::parse("2026-10-21T09:00:00Z")
    );
    assert_eq!(markdown.turns[0].speaker, "Ada");
    assert_eq!(markdown.turns[0].text, "Good morning, everyone.");
}

#[test]
fn import_transcript_refuses_a_file_without_turns_or_of_another_kind() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("notes.md");
    fs::write(&empty, "# Notes\n\nNothing said.\n").unwrap();
    assert_eq!(
        import::read(&empty).unwrap_err(),
        "no transcript passages were found in notes.md"
    );
    let other = dir.path().join("notes.txt");
    fs::write(&other, "[00:00:00] Ada: hi\n").unwrap();
    assert!(import::read(&other).is_err());
}

#[test]
fn import_recordings_moves_the_audio_in_and_leaves_the_meeting_to_the_final_pass() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let audio = dir.path().join("decoded.wav");
    fs::write(&audio, b"RIFF....WAVE").unwrap();
    let setup = Setup {
        title: "Customer call".into(),
        language: Language::Danish,
        terms: Terms::parse("Attune"),
        project: None,
        engines: Some(MeetingEngines {
            final_speech: Some("parakeet-v3".into()),
            ..MeetingEngines::default()
        }),
        ..Setup::default()
    };
    let recorded = Timestamp::parse("2026-11-03T09:40:00Z").unwrap();
    let id = MeetingId::new();
    store
        .import_recordings(id, recorded, &audio, &setup, NOW)
        .unwrap();

    assert!(!audio.exists());
    assert_eq!(fs::read(store.audio_path(id)).unwrap(), b"RIFF....WAVE");
    let document = store.read(id).unwrap().unwrap();
    assert_eq!(document.stage, Stage::Live);
    assert!(document.turns.is_empty());
    assert_eq!(
        (document.created_at, document.language),
        (recorded, Language::Danish)
    );
    assert_eq!(document.title, "Customer call");
    assert_eq!(document.terms, Terms::parse("Attune"));
    // The final pass runs the engine the import named.
    assert_eq!(
        document.engines.and_then(|e| e.final_speech).as_deref(),
        Some("parakeet-v3")
    );
    // Nobody holds it now: the final pass (or recovery) takes it.
    assert_eq!(store.unfinished(), [id]);
}

#[test]
fn a_failed_import_leaves_no_package_behind() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let missing = dir.path().join("never-decoded.wav");
    let id = MeetingId::new();
    assert!(
        store
            .import_recordings(id, NOW, &missing, &Setup::default(), NOW)
            .is_err()
    );
    assert!(!store.folder(id).exists());
    assert!(store.unfinished().is_empty());
}
