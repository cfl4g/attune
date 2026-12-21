//! Notes in the main window: typed in the live meeting's Notes tab (⌘N),
//! kept with the meeting by a real library thread, and shown again on the
//! saved meeting; added to a saved meeting with no time; rewritten and
//! deleted from a note's row, live and saved; found by search, which opens
//! the meeting at the note. A meeting saved before notes shows none.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::PathBuf;
use std::time::Duration;

use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::scenes;
use attune_app::screen::{Page, SIZE, Tab, Ui, keys};
use attune_core::clock;
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::library::{Library, Roots};
use attune_core::notes::Note;
use attune_core::session::{Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::transcript::MeetingId;
use common::{FRAME, click, settle, text_of, with_poll};
use rune::{Key, KeyEvent, Mods, Runtime};
use uuid::Uuid;

fn key(rt: &mut Runtime<Ui>, key: Key, cmd: bool) {
    rt.key(KeyEvent {
        key,
        mods: Mods {
            cmd,
            ..Mods::default()
        },
    });
    settle(rt);
}

/// Runs frames until `done`, as the library thread works alongside.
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

/// The notes shown, top to bottom: time and words.
fn notes_shown(rt: &Runtime<Ui>) -> Vec<(String, String)> {
    let mut cards: Vec<(f32, usize)> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| {
            let n = e.key?.strip_prefix("note-text-")?.parse().ok()?;
            Some((e.rect[1], n))
        })
        .collect();
    cards.sort_by(|a, b| a.0.total_cmp(&b.0));
    cards
        .into_iter()
        .map(|(_, n)| {
            (
                text_of(rt, &format!("note-at-{n}")).unwrap(),
                text_of(rt, &format!("note-text-{n}")).unwrap(),
            )
        })
        .collect()
}

#[test]
fn notes_typed_in_the_live_meeting_are_kept_and_show_on_the_saved_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let id = MeetingId::new();
    let held = store
        .create(id, Timestamp::from_unix(2_000_000_000), Language::English)
        .unwrap();
    let library = Library::spawn(
        Roots {
            meetings: store.root().to_path_buf(),
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let publisher = Publisher::new();
    let recording = SessionSnapshot {
        meeting: Some(id),
        ..scenes::recording(4)
    };
    let latest_words = recording.passages.last().unwrap().end;
    publisher.publish(recording.clone());
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let ui = Ui::new(session, Meters::new()).with_library(library);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });

    // ⌘N: the side panel opens on Notes, its field ready to type in.
    key(&mut rt, Key::Command('n'), true);
    assert!(rt.state.side_panel);
    assert_eq!(rt.state.panel_tab(), Tab::Notes);
    assert!(rt.state.note.focused);
    assert_eq!(
        text_of(&rt, "panel-empty-title").as_deref(),
        Some("No notes yet")
    );
    key(
        &mut rt,
        Key::Text("Ask about the pilot price".into()),
        false,
    );
    key(&mut rt, Key::Enter, false);
    assert_eq!(rt.state.note.text, "");
    key(&mut rt, Key::Text("Send the deck".into()), false);
    key(&mut rt, Key::Enter, false);
    until(&mut rt, "both notes shown", |rt| notes_shown(rt).len() == 2);
    let at = attune_app::style::row_time(latest_words.as_secs_f64());
    assert_eq!(
        notes_shown(&rt),
        [
            (at.clone(), "Send the deck".to_owned()),
            (at, "Ask about the pilot price".to_owned()),
        ],
        "newest first, at the latest words"
    );
    assert_eq!(text_of(&rt, "tab-notes-count").as_deref(), Some("2"));
    // Kept in the meeting's package.
    assert_eq!(
        store::read_notes(&store.folder(id)),
        [
            Note::new(Some(latest_words), "Ask about the pilot price").unwrap(),
            Note::new(Some(latest_words), "Send the deck").unwrap(),
        ]
    );

    // While it records: a note rewritten from its row, and another
    // deleted at once after, before the library has published the first.
    click(&mut rt, "note-more-1");
    click(&mut rt, "note-menu-1-item0");
    assert_eq!(
        rt.state.note_text.text, "Send the deck",
        "the words as shown"
    );
    assert!(rt.state.note_text.focused);
    rt.state.note_text = rune::TextEdit::new("Send the deck by Friday");
    rt.state.note_text.focused = true;
    key(&mut rt, Key::Enter, false);
    assert!(rt.find(keys::NOTE_EDIT_FIELD).is_none());
    click(&mut rt, "note-more-0");
    click(&mut rt, "note-menu-0-item1");
    until(&mut rt, "the rewrite and the delete", |rt| {
        notes_shown(rt).len() == 1
    });
    assert_eq!(
        notes_shown(&rt),
        [(
            attune_app::style::row_time(latest_words.as_secs_f64()),
            "Send the deck by Friday".to_owned()
        )],
        "rewritten at its time; the other gone"
    );
    assert_eq!(
        store::read_notes(&store.folder(id)),
        [Note::new(Some(latest_words), "Send the deck by Friday").unwrap()]
    );
    assert_eq!(rt.state.catalog.failed_edit, None);

    // The meeting is saved: no field; its page shows the notes it keeps.
    drop(held);
    publisher.publish(SessionSnapshot {
        phase: Phase::Saved,
        ..recording
    });
    settle(&mut rt);
    assert!(
        rt.find(keys::NOTE_FIELD).is_none(),
        "notes are typed while it runs"
    );
    rt.update_if(|ui, _| {
        ui.open_meeting(id, None);
        ui.show_saved_tab(Tab::Notes);
        true
    });
    until(&mut rt, "the saved meeting's notes", |rt| {
        notes_shown(rt).len() == 1
    });
    assert_eq!(notes_shown(&rt)[0].1, "Send the deck by Friday");
}

/// A library thread reading a copy of the synthetic Attune packages:
/// "Planning" keeps two notes typed while it recorded (`notes.json`
/// version 1, from before notes could be edited).
fn planning_library(dir: &std::path::Path) -> (MeetingStore, Library, MeetingId) {
    let meetings = dir.join("Meetings");
    let planning = "0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a";
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../attune-core/tests/fixtures/attune")
        .join(planning);
    std::fs::create_dir_all(meetings.join(planning)).unwrap();
    for file in ["meeting.json", "outcomes.json", "notes.json"] {
        std::fs::copy(fixture.join(file), meetings.join(planning).join(file)).unwrap();
    }
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    (
        MeetingStore::new(meetings),
        library,
        MeetingId(Uuid::parse_str(planning).unwrap()),
    )
}

#[test]
fn input_adds_rewrites_and_deletes_a_saved_meetings_notes() {
    let dir = tempfile::tempdir().unwrap();
    let (store, library, planning) = planning_library(dir.path());
    let ui = Ui::showing(SessionSnapshot::default()).with_library(library);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });
    rt.update_if(|ui, _| {
        ui.open_meeting(planning, None);
        true
    });
    settle(&mut rt);
    // The notes typed while it recorded read as they were kept.
    key(&mut rt, Key::Command('n'), true);
    assert_eq!(rt.state.saved_tab(), Tab::Notes);
    assert!(rt.state.note.focused, "⌘N: the saved meeting's field");
    assert_eq!(
        notes_shown(&rt),
        [
            (
                "00:16".to_owned(),
                "Ask the supplier about delivery dates".to_owned()
            ),
            ("00:07".to_owned(), "Budget draft due Friday".to_owned()),
        ]
    );

    // A note added now belongs to no moment.
    key(&mut rt, Key::Text("Share the floor plan".into()), false);
    key(&mut rt, Key::Enter, false);
    until(&mut rt, "the note added", |rt| notes_shown(rt).len() == 3);
    assert_eq!(
        notes_shown(&rt)[0],
        (
            "After the meeting".to_owned(),
            "Share the floor plan".to_owned()
        )
    );
    assert!(
        !rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("note-at-2") && e.help.is_some()),
        "no moment to jump to"
    );
    let folder = store.folder(planning);
    assert_eq!(
        store::read_notes(&folder)[2],
        Note::new(None, "Share the floor plan").unwrap()
    );

    // Edit…, then Escape: nothing changes.
    click(&mut rt, "note-more-0");
    click(&mut rt, "note-menu-0-item0");
    assert_eq!(rt.state.note_text.text, "Budget draft due Friday");
    key(&mut rt, Key::Escape, false);
    assert!(rt.find(keys::NOTE_EDIT_FIELD).is_none());
    // Edit…, new words, Save: rewritten at its time.
    click(&mut rt, "note-more-0");
    click(&mut rt, "note-menu-0-item0");
    rt.state.note_text = rune::TextEdit::new("Budget draft due Monday");
    click(&mut rt, keys::NOTE_SAVE);
    until(&mut rt, "the rewrite", |rt| {
        text_of(rt, "note-text-0").as_deref() == Some("Budget draft due Monday")
    });
    assert_eq!(text_of(&rt, "note-at-0").as_deref(), Some("00:07"));

    // Delete: gone from the tab, its count and the package.
    assert_eq!(text_of(&rt, "tab-notes-count").as_deref(), Some("3"));
    click(&mut rt, "note-more-1");
    click(&mut rt, "note-menu-1-item1");
    until(&mut rt, "the note deleted", |rt| notes_shown(rt).len() == 2);
    assert_eq!(text_of(&rt, "tab-notes-count").as_deref(), Some("2"));
    assert_eq!(
        store::read_notes(&folder),
        [
            Note::new(
                Some(attune_core::time::StreamTime::from_secs_f64(7.6)),
                "Budget draft due Monday"
            )
            .unwrap(),
            Note::new(None, "Share the floor plan").unwrap(),
        ]
    );
    assert!(rt.state.meeting().unwrap().notice().is_none(), "no failure");
}

#[test]
fn input_search_finds_a_meeting_by_its_note_and_opens_it_at_the_note() {
    let dir = tempfile::tempdir().unwrap();
    let (_store, library, planning) = planning_library(dir.path());
    let ui = Ui::showing(SessionSnapshot::default()).with_library(library);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });
    key(&mut rt, Key::Command('k'), true);
    key(&mut rt, Key::Text("delivery dates".into()), false);
    let hit = format!("hit-{}-0", planning.0);
    until(&mut rt, "the note's hit", |rt| rt.find(&hit).is_some());
    let texts = common::texts(&rt);
    assert!(texts.iter().any(|t| t == "Note · 00:16"), "{texts:?}");
    assert!(
        texts
            .iter()
            .any(|t| t == "Ask the supplier about delivery dates"),
        "{texts:?}"
    );

    click(&mut rt, &hit);
    assert_eq!(rt.state.page, Page::Meeting(planning));
    assert!(rt.state.side_panel);
    assert_eq!(rt.state.saved_tab(), Tab::Notes);
    assert_eq!(
        notes_shown(&rt)[0].1,
        "Ask the supplier about delivery dates",
        "the note shows"
    );
    // At the passage where the note was typed: the last, which ends at
    // 16.6 s.
    let last = rt
        .state
        .catalog
        .open(planning)
        .unwrap()
        .passages
        .last()
        .unwrap()
        .id;
    assert_eq!(rt.state.meeting().unwrap().marked(), Some(last));
}

#[test]
fn a_meeting_saved_before_notes_opens_with_none() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let planning = "0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a";
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../attune-core/tests/fixtures/attune")
        .join(planning);
    std::fs::create_dir_all(meetings.join(planning)).unwrap();
    for file in ["meeting.json", "outcomes.json"] {
        std::fs::copy(fixture.join(file), meetings.join(planning).join(file)).unwrap();
    }
    let library = Library::spawn(
        Roots {
            meetings,
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let ui = Ui::showing(SessionSnapshot::default()).with_library(library);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });
    rt.update_if(|ui, _| {
        ui.open_meeting(MeetingId(Uuid::parse_str(planning).unwrap()), None);
        ui.side_panel = true;
        true
    });
    settle(&mut rt);
    click(&mut rt, Tab::Notes.key());
    assert_eq!(
        text_of(&rt, "panel-empty-title").as_deref(),
        Some("No notes")
    );
    assert!(text_of(&rt, "tab-notes-count").is_none());
    assert!(
        rt.find(keys::NOTE_FIELD).is_some(),
        "and takes notes from now on"
    );
    assert_eq!(
        text_of(&rt, keys::MEETING_TITLE).as_deref(),
        Some("Planning"),
        "and the rest of it reads as before"
    );
}
