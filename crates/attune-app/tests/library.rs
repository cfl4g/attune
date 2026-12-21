//! The sidebar, a saved meeting and search: element trees of the scenes,
//! and scripted input against a real library thread reading copies of the
//! synthetic meeting packages (`crates/attune-core/tests/fixtures`), so a
//! rename or a merge is saved to disk and comes back as the library
//! publishes it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::probe::PROBE_PASSAGES;
use attune_app::scenes::{self, meetings};
use attune_app::screen::{Found, Page, Recent, SIZE, Tab, Ui, keys};
use attune_core::clock::{self, Clock, SystemClock};
use attune_core::export::{self, Format};
use attune_core::library::{Library, LibrarySnapshot, Roots};
use attune_core::meeting::SavedMeeting;
use attune_core::session::{Command, Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::store::MeetingStore;
use attune_core::time::StreamTime;
use attune_core::topics::{Topic, Visit};
use attune_core::transcript::{MeetingId, SpeakerId};
use common::{FRAME, click, keyed, scene, settle, text_of, texts, with_poll};
use rune::{FileDialogKind, Key, KeyEvent, Runtime};
use uuid::Uuid;

/// The synthetic packages: "Planning" (final, two voices) and an untitled
/// live transcript, and the Swift "Launch sync".
const PLANNING: &str = "0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a";
const LIVE: &str = "7d4b2a90-6e1c-4f3d-8a5b-9c0d1e2f3a4b";
const LAUNCH: &str = "6f9619ff-8b86-4011-b42d-00c04fc964ff";

fn id(text: &str) -> MeetingId {
    MeetingId(Uuid::parse_str(text).unwrap())
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../attune-core/tests/fixtures")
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

/// The window on a library thread reading copies of the fixtures.
struct App {
    rt: Runtime<Ui>,
    store: MeetingStore,
    _dir: tempfile::TempDir,
}

fn app_with(session: Option<SessionHandle>) -> App {
    app_prepared(session, |_| {})
}

/// The same, with `prepare` run on the copies before the library reads them.
fn app_prepared(session: Option<SessionHandle>, prepare: impl FnOnce(&MeetingStore)) -> App {
    app_built(session, prepare, |ui, _| ui)
}

/// The same, with `build` given the window and the meetings to add to it.
fn app_built(
    session: Option<SessionHandle>,
    prepare: impl FnOnce(&MeetingStore),
    build: impl FnOnce(Ui, &MeetingStore) -> Ui,
) -> App {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let swift = dir.path().join("Sessions");
    copy_folder(&fixtures().join("attune"), &meetings);
    copy_folder(&fixtures().join("swift"), &swift);
    prepare(&MeetingStore::new(&meetings));
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: Some(swift),
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let ui = match session {
        Some(session) => Ui::new(session, Meters::new()),
        None => Ui::showing(SessionSnapshot::default()),
    };
    let ui = build(
        ui.with_calendar(scenes::calendar()).with_library(library),
        &MeetingStore::new(&meetings),
    );
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });
    App {
        rt,
        store: MeetingStore::new(&meetings),
        _dir: dir,
    }
}

fn app() -> App {
    app_with(None)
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

fn type_text(rt: &mut Runtime<Ui>, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Default::default(),
    });
    settle(rt);
}

fn press(rt: &mut Runtime<Ui>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Default::default(),
    });
    settle(rt);
}

fn voices(rt: &Runtime<Ui>) -> Vec<String> {
    rt.state.meeting().unwrap().voice_names()
}

/// The speaker of each transcript row on screen, top to bottom.
fn row_speakers(rt: &Runtime<Ui>) -> Vec<String> {
    let mut rows: Vec<(f32, String)> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("speaker-")))
        .map(|e| (e.rect[1], e.text.unwrap_or_default()))
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, speaker)| speaker).collect()
}

fn saved(app: &App, meeting: &str) -> SavedMeeting {
    let folder = app.store.folder(id(meeting));
    SavedMeeting::open(&folder).unwrap().unwrap()
}

fn open(app: &mut App, meeting: &str) {
    let recent_key = format!("recent-{meeting}");
    if app.rt.find(&recent_key).is_some() {
        click(&mut app.rt, &recent_key);
    } else if let Some(project) = app
        .rt
        .state
        .catalog
        .meeting(id(meeting))
        .and_then(|m| m.project)
        && app.rt.find(&format!("project-{project}")).is_some()
    {
        let in_project = format!("in-project-{meeting}");
        if app.rt.find(&in_project).is_none() {
            click(&mut app.rt, &format!("project-{project}"));
        }
        click(&mut app.rt, &in_project);
    } else {
        let collapsed: Vec<String> = app
            .rt
            .state
            .recents()
            .iter()
            .filter_map(|row| match row {
                Recent::Group {
                    label, open: false, ..
                } => Some(label.clone()),
                _ => None,
            })
            .collect();
        for label in collapsed {
            click(&mut app.rt, &format!("group-{label}"));
            if app.rt.find(&recent_key).is_some() {
                break;
            }
        }
        click(&mut app.rt, &recent_key);
    }
    assert_eq!(app.rt.state.page, Page::Meeting(id(meeting)));
}

// Element trees of the scenes.

#[test]
fn sidebar_lists_recents_newest_first_under_date_headers() {
    let rt = scene("idle");
    let rows: Vec<String> = rt
        .state
        .recents()
        .iter()
        .map(|row| match row {
            Recent::Section(title) => format!("## {title}"),
            Recent::Project {
                name,
                meetings,
                open,
                ..
            } => format!("[{}] {name} {meetings}", if *open { "-" } else { "+" }),
            Recent::Group { label, count, open } => {
                format!("#[{}] {label} {count}", if *open { "-" } else { "+" })
            }
            Recent::ArchivedHeader { count, open } => {
                format!("##[{}] Archived {count}", if *open { "-" } else { "+" })
            }
            Recent::Meeting { title, time, .. } => format!("{title} {time}"),
        })
        .collect();
    assert_eq!(
        rows,
        [
            "## Projects",
            "[+] Café opening 2",
            "## Recents",
            "#[-] Today 2",
            "Untitled meeting 14:05",
            "Untitled meeting 09:30",
            "#[-] Yesterday 1",
            "Untitled meeting 16:00",
            "#[-] Previous 7 Days 1",
            "Launch sync 10:00",
            "#[+] September 2026 1",
        ]
    );
    // The new meeting is the page on screen, and its row says so.
    let elements = rt.elements();
    let new = keyed(&elements, keys::NEW_MEETING)[0];
    assert_eq!(new.label.as_deref(), Some("New meeting"));
    assert!(keyed(&elements, &format!("recent-{}", meetings::LAUNCH.0)).len() == 1);
}

#[test]
fn sidebar_toggles_older_groups_pins_archives_and_hides_old_filed_meetings_from_recents() {
    let mut app = app();
    // Clicking a collapsed older date group expands its meetings.
    let old_group = app
        .rt
        .state
        .recents()
        .iter()
        .find_map(|row| match row {
            Recent::Group { label, open, .. } if !open => Some(label.clone()),
            _ => None,
        })
        .expect("at least one older group starts collapsed");
    let group_key = format!("group-{old_group}");
    click(&mut app.rt, &group_key);
    assert!(
        app.rt.state.recents().iter().any(|row| matches!(
            row,
            Recent::Group { label, open: true, .. } if label == &old_group
        )),
        "older group opens on click"
    );

    // Pinning an Attune meeting moves it into a Pinned section at the top.
    app.rt.state.pin_meeting(id(PLANNING), true);
    until(&mut app.rt, "meeting pinned", |rt| {
        rt.state
            .recents()
            .iter()
            .any(|row| matches!(row, Recent::Section("Pinned")))
    });
    assert!(
        matches!(
            app.rt.state.recents().first(),
            Some(Recent::Section("Pinned"))
        ),
        "Pinned comes first"
    );
    assert!(
        matches!(
            app.rt.state.recents().get(1),
            Some(Recent::Meeting { id: mid, .. }) if *mid == id(PLANNING)
        ),
        "pinned meeting is listed under Pinned"
    );

    // Archiving it unpins it, removes it from Recents, and reveals a collapsed
    // Archived footer at the bottom that expands on click.
    app.rt.state.archive_meeting(id(PLANNING), true);
    until(&mut app.rt, "meeting archived", |rt| {
        rt.state.recents().iter().any(|row| {
            matches!(
                row,
                Recent::ArchivedHeader {
                    count: 1,
                    open: false
                }
            )
        })
    });
    assert!(
        !app.rt
            .state
            .recents()
            .iter()
            .any(|row| matches!(row, Recent::Section("Pinned"))),
        "archiving unpins the meeting"
    );
    assert!(
        !app.rt
            .state
            .recents()
            .iter()
            .any(|row| matches!(row, Recent::Meeting { id: mid, .. } if *mid == id(PLANNING))),
        "archived meeting is hidden until Archived is expanded"
    );
    click(&mut app.rt, "section-archived");
    assert!(
        app.rt
            .state
            .recents()
            .iter()
            .any(|row| matches!(row, Recent::Meeting { id: mid, .. } if *mid == id(PLANNING))),
        "expanding Archived reveals the meeting"
    );
    // Unarchiving returns it to Recents and hides the Archived footer.
    app.rt.state.archive_meeting(id(PLANNING), false);
    until(&mut app.rt, "meeting unarchived", |rt| {
        !rt.state
            .recents()
            .iter()
            .any(|row| matches!(row, Recent::ArchivedHeader { .. }))
    });
}

#[test]
fn meeting_scene_shows_the_final_transcript_with_named_voices() {
    let rt = scene("meeting");
    assert_eq!(
        text_of(&rt, keys::MEETING_TITLE).as_deref(),
        Some("Untitled meeting")
    );
    assert_eq!(
        text_of(&rt, keys::MEETING_META).as_deref(),
        Some("Monday 9 November 2026, 14:05 · 4 min · Final transcript")
    );
    // Voices in the order they first speak; Speaker 2 has a name.
    assert_eq!(
        voices(&rt),
        ["Grace", "Speaker 4", "Speaker 1", "Speaker 3"]
    );
    let speakers = row_speakers(&rt);
    assert_eq!(speakers.first().map(String::as_str), Some("Grace"));
    assert!(speakers.iter().all(|s| s != "Speaker 2"), "{speakers:?}");
    // Its voices can be renamed and merged: each chip is a button.
    let elements = rt.elements();
    assert_eq!(keyed(&elements, "beam-1")[0].role, "button");
}

#[test]
fn swift_meeting_scene_is_read_only() {
    let rt = scene("swift-meeting");
    assert_eq!(
        text_of(&rt, keys::MEETING_TITLE).as_deref(),
        Some("Launch sync")
    );
    assert!(
        text_of(&rt, keys::MEETING_META)
            .unwrap()
            .ends_with("From the Swift Attune, read only")
    );
    assert_eq!(voices(&rt), ["Ada", "Grace", "Speaker 3"]);
    let elements = rt.elements();
    assert_eq!(
        keyed(&elements, "beam-0")[0].role,
        "listitem",
        "not a button"
    );
    // Copy and Export still work on it.
    assert!(rt.find(keys::COPY).is_some());
    assert!(rt.find("export-button").is_some());
}

#[test]
fn search_scene_lists_each_meeting_then_its_hits() {
    let rt = scene("search");
    let found = rt.state.found();
    let first = format!("result-{}", meetings::PLANNING.0);
    assert!(
        rt.find(&first).is_some(),
        "the newest meeting's result shows"
    );
    // Five hits at most per meeting.
    let planning_hits = found
        .iter()
        .filter(|f| matches!(f, Found::Hit { id, .. } if *id == meetings::PLANNING))
        .count();
    assert_eq!(planning_hits, 5);
    // A title hit says so.
    assert!(texts(&rt).contains(&"Budget review".to_string()));
}

// Scripted input on a real library.

#[test]
fn input_renaming_a_voice_saves_the_name_and_shows_it_everywhere() {
    let mut app = app();
    open(&mut app, PLANNING);
    assert_eq!(voices(&app.rt), ["Speaker 1", "Speaker 2"]);

    click(&mut app.rt, "beam-0");
    click(&mut app.rt, "voice-0-item0");
    assert!(
        app.rt.find(keys::RENAME_FIELD).is_some(),
        "Rename… shows the field"
    );
    assert!(app.rt.state.rename.focused, "and puts the caret in it");
    type_text(&mut app.rt, "  Ada ");
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the rename", |rt| voices(rt)[0] == "Ada");

    assert!(app.rt.find(keys::RENAME_FIELD).is_none());
    assert_eq!(voices(&app.rt), ["Ada", "Speaker 2"]);
    assert_eq!(row_speakers(&app.rt)[0], "Ada");
    let on_disk = saved(&app, PLANNING);
    assert_eq!(on_disk.speaker_name(Some(SpeakerId(0))), "Ada");

    // Reset name gives the voice its number back.
    click(&mut app.rt, "beam-0");
    click(&mut app.rt, "voice-0-item1");
    until(&mut app.rt, "the reset", |rt| voices(rt)[0] == "Speaker 1");
    assert!(saved(&app, PLANNING).speaker_names.is_empty());

    // Escape leaves the name as it was.
    click(&mut app.rt, "beam-1");
    click(&mut app.rt, "voice-1-item0");
    type_text(&mut app.rt, "Nobody");
    press(&mut app.rt, Key::Escape);
    assert!(app.rt.find(keys::RENAME_FIELD).is_none());
    assert_eq!(voices(&app.rt), ["Speaker 1", "Speaker 2"]);
}

#[test]
fn input_merging_a_voice_moves_its_words_and_keeps_the_target_name() {
    let mut app = app();
    open(&mut app, PLANNING);
    let words_before: Vec<String> = app
        .rt
        .state
        .meeting()
        .unwrap()
        .saved()
        .unwrap()
        .turns
        .iter()
        .map(|t| t.final_text())
        .collect();
    click(&mut app.rt, "beam-1");
    click(&mut app.rt, "voice-1-item0");
    type_text(&mut app.rt, "Grace");
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the rename", |rt| voices(rt)[1] == "Grace");

    // Speaker 1's menu: Rename…, Reset name, a separator, "Merge into",
    // then Grace.
    click(&mut app.rt, "beam-0");
    click(&mut app.rt, "voice-0-item4");
    until(&mut app.rt, "the merge", |rt| voices(rt).len() == 1);

    assert_eq!(voices(&app.rt), ["Grace"]);
    assert!(row_speakers(&app.rt).iter().all(|s| s == "Grace"));
    let on_disk = saved(&app, PLANNING);
    assert!(
        on_disk
            .turns
            .iter()
            .all(|t| t.speaker == Some(SpeakerId(1)))
    );
    let words_after: Vec<String> = on_disk.turns.iter().map(|t| t.final_text()).collect();
    assert_eq!(words_after, words_before, "every word kept, in order");
}

#[test]
fn input_live_transcripts_and_swift_meetings_take_no_speaker_edits() {
    let mut app = app();
    let before = fs::read(app.store.folder(id(LIVE)).join("meeting.json")).unwrap();

    open(&mut app, LIVE);
    assert!(
        text_of(&app.rt, keys::MEETING_META)
            .unwrap()
            .ends_with("Live transcript")
    );
    click(&mut app.rt, "beam-0");
    click(&mut app.rt, "voice-0-item0");
    assert!(
        app.rt.find(keys::RENAME_FIELD).is_none(),
        "Rename… is off until the final transcript is ready"
    );
    press(&mut app.rt, Key::Escape);

    open(&mut app, LAUNCH);
    click(&mut app.rt, "beam-0");
    assert!(
        app.rt.find("voice-0-item0").is_none(),
        "a Swift voice has no menu"
    );

    let after = fs::read(app.store.folder(id(LIVE)).join("meeting.json")).unwrap();
    assert_eq!(after, before);
}

#[test]
fn input_a_summary_hit_opens_the_meeting_on_its_summary_tab() {
    let mut app = app();
    click(&mut app.rt, keys::SEARCH);
    type_text(&mut app.rt, "supplier tuesday");
    click(&mut app.rt, &format!("hit-{PLANNING}-0"));
    assert_eq!(app.rt.state.page, Page::Meeting(id(PLANNING)));
    assert!(app.rt.state.side_panel);
    assert_eq!(app.rt.state.saved_tab(), Tab::Summary);
    assert_eq!(
        text_of(&app.rt, "summary-title-1").as_deref(),
        Some("Key takeaways")
    );
}

#[test]
fn input_search_opens_the_meeting_at_the_matching_passage() {
    let mut app = app();
    click(&mut app.rt, keys::SEARCH);
    assert_eq!(app.rt.state.page, Page::Search);
    assert!(
        app.rt.state.search_query().focused,
        "the field takes the caret"
    );
    type_text(&mut app.rt, "supplier tuesday");

    let found = app.rt.state.found().to_vec();
    // The summary says both words too: its hit comes before the passage's.
    let Some(Found::Hit { label, tab, .. }) = found.iter().find(|f| matches!(f, Found::Hit { .. }))
    else {
        panic!("a hit: {found:?}");
    };
    assert_eq!(
        (label.as_str(), *tab),
        ("Summary · Key takeaways", Some(Tab::Summary))
    );
    let Some(Found::Hit {
        at: Some(passage),
        n,
        ..
    }) = found
        .iter()
        .find(|f| matches!(f, Found::Hit { at: Some(_), .. }))
    else {
        panic!("a passage hit: {found:?}");
    };
    assert_eq!(
        found
            .iter()
            .filter(|f| matches!(f, Found::Meeting { .. }))
            .count(),
        1,
        "only Planning says both words"
    );

    click(&mut app.rt, &format!("hit-{PLANNING}-{n}"));
    assert_eq!(app.rt.state.page, Page::Meeting(id(PLANNING)));
    let page = app.rt.state.meeting().unwrap();
    assert_eq!(page.marked(), Some(*passage));
    let row = format!("passage-{passage}");
    let elements = app.rt.elements();
    let viewport = keyed(&elements, keys::MEETING_TRANSCRIPT)[0].rect;
    let shown = keyed(&elements, &row);
    assert_eq!(shown.len(), 1, "the passage's row is built");
    let (top, height) = (shown[0].rect[1], shown[0].rect[3]);
    assert!(
        top >= viewport[1] && top + height <= viewport[1] + viewport[3],
        "and in view"
    );
}

#[test]
fn input_copy_and_export_write_the_clis_formats() {
    let mut app = app();
    let clipboard = rune::clipboard::memory();
    app.rt.use_clipboard(&clipboard);
    open(&mut app, PLANNING);
    let meeting = app.rt.state.meeting().unwrap().saved().unwrap().clone();

    click(&mut app.rt, keys::COPY);
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some(export::export(&meeting, Format::Text).as_str())
    );

    let out = tempfile::tempdir().unwrap();
    for (item, format, name) in [
        ("export-item0", Format::Text, "Planning 2026-11-02.txt"),
        ("export-item1", Format::Markdown, "Planning 2026-11-02.md"),
    ] {
        click(&mut app.rt, "export-button");
        click(&mut app.rt, item);
        let (kind, options) = app.rt.file_dialog().expect("a Save dialog");
        assert_eq!(kind, FileDialogKind::Save);
        assert_eq!(options.file_name.as_deref(), Some(name));
        let path = out.path().join(name);
        app.rt.resolve_file_dialog(Some(path.clone())).unwrap();
        settle(&mut app.rt);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            export::export(&meeting, format)
        );
    }
    assert!(app.rt.state.meeting().unwrap().notice().is_none());

    // A folder that can't be written says why, until dismissed.
    click(&mut app.rt, "export-button");
    click(&mut app.rt, "export-item0");
    let nowhere = out.path().join("missing").join("Planning.txt");
    app.rt.resolve_file_dialog(Some(nowhere)).unwrap();
    settle(&mut app.rt);
    assert!(app.rt.find(keys::NOTICE).is_some());
    assert_eq!(
        text_of(&app.rt, "notice-title").as_deref(),
        Some("Transcript not exported")
    );
    click(&mut app.rt, "notice-dismiss");
    assert!(app.rt.find(keys::NOTICE).is_none());
}

#[test]
fn input_stop_opens_the_saved_meeting_and_new_meeting_empties_the_window() {
    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_with(Some(session));
    assert_eq!(app.rt.state.page, Page::Live);

    // The session saves Planning (as if it had just recorded it): the
    // window opens it once the library lists it.
    let recorded = scenes::replayed(&attune_core::fake::synthetic_meeting(6), true);
    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Saved,
        ..recorded.clone()
    });
    until(&mut app.rt, "the saved meeting to open", |rt| {
        rt.state.page == Page::Meeting(id(PLANNING))
    });

    // New meeting: an empty live page, ready to record, the language kept.
    click(&mut app.rt, keys::NEW_MEETING);
    assert_eq!(app.rt.state.page, Page::Live);
    assert_eq!(
        text_of(&app.rt, keys::TITLE).as_deref(),
        Some("New meeting")
    );
    assert_eq!(text_of(&app.rt, keys::PHASE).as_deref(), Some("Ready"));
    assert_eq!(text_of(&app.rt, keys::COUNT).as_deref(), Some("0 passages"));
    assert!(app.rt.find(keys::SETUP_RECORD).is_some());
    assert!(app.rt.find(keys::RECORD).is_none());
    // It stays empty while the session republishes the saved meeting…
    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Saved,
        language: attune_core::language::Language::Danish,
        ..recorded.clone()
    });
    settle(&mut app.rt);
    assert_eq!(text_of(&app.rt, keys::COUNT).as_deref(), Some("0 passages"));
    assert_eq!(
        app.rt.state.page,
        Page::Live,
        "and the meeting doesn't reopen"
    );
    // …and shows the next meeting once it starts.
    publisher.publish(SessionSnapshot {
        meeting: Some(MeetingId::new()),
        phase: Phase::Recording,
        ..recorded
    });
    settle(&mut app.rt);
    assert_eq!(text_of(&app.rt, keys::COUNT).as_deref(), Some("6 passages"));
    assert_eq!(
        app.rt.find(keys::NEW_MEETING).map(|_| ()),
        Some(()),
        "the row stays"
    );
    let elements = app.rt.elements();
    assert_eq!(
        keyed(&elements, keys::NEW_MEETING)[0].label.as_deref(),
        Some("Recording")
    );
}

// Nothing waits on a large meeting.

#[test]
fn meeting_shows_the_topics_its_live_map_saved_on_the_timeline_and_in_the_side_panel() {
    // The Live Map saved two topics of "Planning" by time; the final pass
    // left its times as they were.
    let topics = vec![
        Topic {
            label: "Café opening".into(),
            summary: Some("{P2} drafts the budget.".into()),
            visits: vec![Visit {
                start: StreamTime::from_millis(500),
                end: StreamTime::from_millis(14_000),
            }],
        },
        Topic {
            label: "Supplier call".into(),
            summary: None,
            visits: vec![Visit {
                start: StreamTime::from_millis(14_000),
                end: StreamTime::from_millis(16_600),
            }],
        },
    ];
    let saved_topics = topics.clone();
    let mut app = app_prepared(None, move |store| {
        store
            .save_topics(id(PLANNING), &saved_topics, &Default::default())
            .unwrap();
    });
    let rt = &mut app.rt;
    click(rt, &format!("recent-{PLANNING}"));
    assert_eq!(rt.state.meeting().unwrap().saved().unwrap().topics, topics);
    assert!(rt.find("lane-0").is_some() && rt.find("lane-1").is_some());
    assert!(rt.find(keys::SPEAKER_STRIP).is_some());
    assert!(rt.find(keys::SIDE_PANEL).is_none());

    // ⌘I opens the side panel on the saved meeting, with its topic cards.
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(rt);
    assert!(
        matches!(rt.state.page, Page::Meeting(_)),
        "it stays on the meeting"
    );
    click(rt, Tab::Map.key());
    assert_eq!(
        text_of(rt, "topic-label-1").as_deref(),
        Some("Supplier call")
    );
    assert_eq!(
        text_of(rt, "topic-summary-0").as_deref(),
        Some("Speaker 2 drafts the budget.")
    );
    assert_eq!(text_of(rt, "topic-visit-1-0").as_deref(), Some("00:14"));
    assert!(
        rt.find("topic-now-1").is_none(),
        "nothing is NOW once saved"
    );
}

#[test]
fn opening_a_long_meeting_builds_only_the_rows_in_view() {
    // A library of 500 meetings, one of them the probe's 2,000 passages.
    let long = scenes::saved_long();
    let mut library = vec![long.clone()];
    for n in 1..500u128 {
        let mut short = SavedMeeting {
            id: MeetingId(Uuid::from_u128(n)),
            ..long.clone()
        };
        short.turns.truncate(3);
        short.created_at = short.created_at.shifted(-(n as i64) * 3_600);
        library.push(short);
    }
    let mut ui = Ui::showing(SessionSnapshot::default()).with_calendar(scenes::calendar());
    ui.show_library(LibrarySnapshot::of(library));
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    let built = |rt: &Runtime<Ui>, prefix: &str| {
        rt.elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(prefix)))
            .count()
    };
    let sidebar = built(&rt, "recent-title-");
    assert!(
        sidebar > 0 && sidebar < 100,
        "the sidebar built {sidebar} rows of 500"
    );

    let row = format!("recent-{}", meetings::LONG.0);
    let (x, y) = rt.find(&row).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    let clock = SystemClock;
    let started = clock.now();
    rt.frame(FRAME);
    let opening = clock.now().duration_since(started);

    assert_eq!(rt.state.page, Page::Meeting(meetings::LONG));
    assert!(rt.state.meeting().unwrap().passages() >= PROBE_PASSAGES);
    let rows = built(&rt, "passage-");
    assert!(rows > 0 && rows < 200, "{rows} rows built");
    println!(
        "opening a {}-passage meeting: one frame, {:.1} ms CPU, {rows} rows built (headless, this build)",
        rt.state.meeting().unwrap().passages(),
        opening.as_secs_f64() * 1_000.0
    );
}

#[test]
fn input_a_project_opens_to_list_its_meetings() {
    let mut rt = scene("idle");
    let project = format!("project-{}", scenes::CAFE_OPENING);
    assert_eq!(
        text_of(&rt, &format!("project-name-{}", scenes::CAFE_OPENING)).as_deref(),
        Some("Café opening")
    );
    let launch = format!("in-project-{}", scenes::meetings::LAUNCH.0);
    assert!(rt.find(&launch).is_none(), "closed at first");
    click(&mut rt, &project);
    assert!(rt.find(&launch).is_some());
    assert!(
        rt.find(&format!("in-project-{}", scenes::meetings::BUDGET.0))
            .is_some()
    );
    click(&mut rt, &launch);
    assert_eq!(rt.state.page, Page::Meeting(scenes::meetings::LAUNCH));
    click(&mut rt, &project);
    assert!(rt.find(&launch).is_none());
}

// Projects, Continue and the new-meeting card, by scripted input.

#[test]
fn input_new_project_in_the_sidebar_then_a_meeting_filed_in_it_from_its_page() {
    let mut app = app();
    click(&mut app.rt, keys::NEW_PROJECT);
    assert!(app.rt.find(keys::NEW_PROJECT_FIELD).is_some());
    type_text(&mut app.rt, "Ledgerline pilot");
    press(&mut app.rt, Key::Enter);
    assert!(
        app.rt.find(keys::NEW_PROJECT_FIELD).is_none(),
        "the field closes"
    );
    until(&mut app.rt, "the new project", |rt| {
        rt.state
            .catalog
            .projects
            .iter()
            .any(|p| p.name == "Ledgerline pilot")
    });
    let project = app.rt.state.catalog.projects[0].id;
    assert!(
        app.rt.find(&format!("project-{project}")).is_some(),
        "in the sidebar"
    );
    assert_eq!(
        text_of(&app.rt, &format!("project-count-{project}")).as_deref(),
        Some("0")
    );

    open(&mut app, PLANNING);
    assert_eq!(
        label_of(&app.rt, "meeting-project-button").as_deref(),
        Some("No project")
    );
    click(&mut app.rt, "meeting-project-button");
    // The group label, None, the separator, then the projects.
    click(&mut app.rt, "meeting-project-item3");
    until(&mut app.rt, "the meeting filed", |rt| {
        rt.state
            .catalog
            .meeting(id(PLANNING))
            .is_some_and(|m| m.project == Some(project))
    });
    assert_eq!(saved(&app, PLANNING).project, Some(project), "saved");
    assert_eq!(
        label_of(&app.rt, "meeting-project-button").as_deref(),
        Some("Ledgerline pilot")
    );
    assert_eq!(
        text_of(&app.rt, &format!("project-count-{project}")).as_deref(),
        Some("1")
    );
    // A new project opens in the sidebar, listing what is filed in it.
    assert!(app.rt.find(&format!("in-project-{PLANNING}")).is_some());
}

#[test]
fn input_escape_in_new_project_makes_nothing() {
    let mut app = app();
    click(&mut app.rt, keys::NEW_PROJECT);
    type_text(&mut app.rt, "Not this one");
    press(&mut app.rt, Key::Escape);
    assert!(app.rt.find(keys::NEW_PROJECT_FIELD).is_none());
    assert!(!app.store.projects_folder().exists(), "nothing written");
}

/// Continue on the saved meeting on screen, then Continue on its sheet, in
/// `language` if given (else the meeting's own): the session hears the
/// language, then Continue.
fn continue_with(
    app: &mut App,
    folder: &str,
    commands: &std::sync::mpsc::Receiver<Command>,
    language: Option<attune_core::language::Language>,
) {
    let own = app
        .rt
        .state
        .catalog
        .open(id(folder))
        .unwrap()
        .meeting
        .language;
    click(&mut app.rt, keys::CONTINUE);
    if let Some(language) = language {
        let index = attune_core::language::Language::ALL
            .iter()
            .position(|l| *l == language)
            .unwrap();
        click(
            &mut app.rt,
            &format!("{}/segment{index}", keys::CONTINUE_LANGUAGE),
        );
    }
    assert_eq!(
        app.rt.find(keys::CONTINUE_RELANGUAGE).is_some(),
        language.is_some_and(|l| l != own),
        "a new language says the whole meeting is transcribed again"
    );
    click(&mut app.rt, keys::CONTINUE_CONFIRM);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::SetLanguage(language.unwrap_or(own)))
    );
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Continue(id(folder)))
    );
}

#[test]
fn input_continue_in_another_language_says_so_and_records_in_it() {
    use attune_core::language::Language;
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_with(Some(session));
    open(&mut app, PLANNING);
    let own = saved(&app, PLANNING).language;
    let other = Language::ALL.into_iter().find(|l| *l != own).unwrap();
    continue_with(&mut app, PLANNING, &commands, Some(other));
    assert_eq!(app.rt.state.page, Page::Live);
}

#[test]
fn input_continue_records_more_of_a_saved_meeting_and_only_of_one() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_with(Some(session));

    // A Swift meeting is read only: Record, no Continue.
    open(&mut app, LAUNCH);
    assert!(app.rt.find(keys::CONTINUE).is_none());
    assert!(app.rt.find(keys::RECORD).is_some());
    // A meeting whose final pass is still to run continues too: the session
    // takes it back from the final pass. Continue asks first; Cancel
    // continues nothing.
    open(&mut app, LIVE);
    click(&mut app.rt, keys::CONTINUE);
    let sheet = format!("{}-dialog", keys::CONTINUE_SHEET);
    assert!(app.rt.find(&sheet).is_some());
    click(&mut app.rt, keys::CONTINUE_CANCEL);
    assert!(app.rt.find(&sheet).is_none());
    assert!(commands.try_recv().is_err(), "nothing sent");
    continue_with(&mut app, LIVE, &commands, None);

    open(&mut app, PLANNING);
    continue_with(&mut app, PLANNING, &commands, None);
    assert_eq!(app.rt.state.page, Page::Live);
    // The session continues it: the live page shows its saved words
    // first, under its title.
    let saved_open = app.rt.state.catalog.open(id(PLANNING)).unwrap();
    let saved_passages = saved_open.passages;
    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Preparing,
        passages: saved_passages.clone(),
        transcript_revision: 1,
        details: saved_open.meeting.details(),
        ..SessionSnapshot::default()
    });
    until(&mut app.rt, "the continued meeting", |rt| {
        rt.state.snapshot.meeting == Some(id(PLANNING))
    });
    assert_eq!(text_of(&app.rt, keys::TITLE).as_deref(), Some("Planning"));
    assert_eq!(app.rt.state.shown().count(), saved_passages.len());
    // Pressing its row in the sidebar leads to the live page while it records.
    click(&mut app.rt, &format!("recent-{PLANNING}"));
    assert_eq!(app.rt.state.page, Page::Live);
}

#[test]
fn continue_after_stop_stays_on_live_page_while_session_still_reports_saved() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_with(Some(session));

    // The meeting just stopped: the session reports Phase::Saved and the window
    // opens the saved meeting automatically.
    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Saved,
        ..SessionSnapshot::default()
    });
    until(&mut app.rt, "saved meeting opened after stop", |rt| {
        rt.state.page == Page::Meeting(id(PLANNING))
    });

    // Continue the meeting that just stopped. Before the session thread
    // publishes Phase::Preparing, poll runs with the snapshot still at Saved:
    // the window must stay on Page::Live so live transcript updates show.
    continue_with(&mut app, PLANNING, &commands, None);
    for _ in 0..3 {
        app.rt.frame(0.016);
    }
    assert_eq!(
        app.rt.state.page,
        Page::Live,
        "must stay on Page::Live while Continue prepares"
    );

    // Once the session records and later stops again, open_after_stop must
    // still open the saved meeting after the second Stop.
    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Recording,
        ..SessionSnapshot::default()
    });
    until(&mut app.rt, "recording", |rt| {
        rt.state.snapshot.phase == Phase::Recording
    });
    assert_eq!(app.rt.state.page, Page::Live);

    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Saved,
        ..SessionSnapshot::default()
    });
    until(&mut app.rt, "reopened after second stop", |rt| {
        rt.state.page == Page::Meeting(id(PLANNING))
    });
}

#[test]
fn input_continue_runs_the_alert_rules_the_meeting_kept_not_todays() {
    use attune_agents::{Alerts, ModelServer, ServerSettings};
    use attune_app::rules::OwnRules;
    use attune_app::settings::OwnRule;
    use attune_core::alerts::{Level, MeetingAlerts, Rule};
    use attune_core::store;

    let kept = vec![Rule::new(
        "Budget",
        "someone mentions the budget or a price",
        Level::Fewer,
    )];
    let models = tempfile::tempdir().unwrap();
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_built(
        Some(session),
        // Planning ran with a rule of the person's that they changed since.
        |store| {
            let saved = MeetingAlerts {
                rules: kept.clone(),
                alerts: Vec::new(),
            };
            store.save_alerts(id(PLANNING), &saved).unwrap();
        },
        |ui, store| {
            // Nothing is asked of the model: no new passage settles.
            let server = std::sync::Arc::new(ModelServer::new(ServerSettings::new(
                PathBuf::from("/nonexistent/llama-server"),
                std::sync::Arc::new(attune_agents::Downloads {
                    directory: models.path().to_path_buf(),
                }),
                models.path().join("llama-server.log"),
            )));
            let alerts = Alerts::spawn(&publisher, server, Some(store.clone())).unwrap();
            ui.with_alerts(alerts)
                .with_alert_rules(OwnRules::new(vec![OwnRule {
                    rule: Rule::new("Competitor", "a competitor comes up", Level::Normal),
                    on: true,
                }]))
        },
    );
    assert_eq!(saved(&app, PLANNING).alert_rules, kept);

    let folder = app.store.folder(id(PLANNING));
    let written = || {
        std::fs::metadata(folder.join(store::ALERTS))
            .and_then(|m| m.modified())
            .unwrap()
    };
    let before = written();
    open(&mut app, PLANNING);
    continue_with(&mut app, PLANNING, &commands, None);
    let saved_passages = app.rt.state.catalog.open(id(PLANNING)).unwrap().passages;
    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Preparing,
        passages: saved_passages,
        transcript_revision: 1,
        ..SessionSnapshot::default()
    });
    // The alerts' thread saves the rules it runs with as the meeting
    // starts: the ones the meeting kept, not the person's today.
    until(&mut app.rt, "the rules saved again", |_| {
        written() != before
    });
    assert_eq!(store::read_alerts(&folder).rules, kept);
    // The card's next meeting still runs the person's own.
    let next: Vec<String> = app
        .rt
        .state
        .next_setup()
        .alert_rules
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(next, ["Competitor"]);
}

/// Continue runs the type a meeting ran with, as its brief keeps it, not
/// the type as the person has since edited it, nor General once they
/// deleted it.
#[test]
fn input_continue_runs_the_type_the_meeting_kept_after_it_is_edited_or_deleted() {
    use attune_app::meeting_types::MeetingTypes;
    use attune_core::meeting_types::MeetingType;
    use attune_core::outcomes::{Brief, MeetingOutcomes, Progress};

    let mut retro = MeetingType::from_id("one-on-one").duplicate();
    retro.name = "Retro".into();
    retro.summary_sections = vec!["What went well".into()];
    let mut board = MeetingType::from_id("sales-call").duplicate();
    board.name = "Board review".into();
    // Since then, Retro was renamed and given other sections, and Board
    // review deleted.
    let mut retro_now = retro.clone();
    retro_now.name = "Sprint retro".into();
    retro_now.summary_sections = vec!["Kudos".into()];
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let (kept_retro, kept_board) = (retro.clone(), board.clone());
    let types = MeetingTypes::new(vec![retro_now.clone()]);
    let mut app = app_built(
        Some(session),
        |store| {
            for (folder, kept) in [(PLANNING, kept_retro), (LIVE, kept_board)] {
                store
                    .update_outcomes(id(folder), None, |saved| {
                        let mut outcomes = saved.unwrap_or_else(|| {
                            MeetingOutcomes::new(Brief::default(), Progress::Pending)
                        });
                        outcomes.brief.meeting_type = kept;
                        Some(outcomes)
                    })
                    .unwrap();
            }
        },
        {
            let types = types.clone();
            move |ui, _| ui.with_meeting_types(types)
        },
    );

    open(&mut app, PLANNING);
    continue_with(&mut app, PLANNING, &commands, None);
    assert_eq!(app.rt.state.next_setup().meeting_type, retro);
    assert_eq!(
        label_of(&app.rt, "setup-type-button").as_deref(),
        Some("Retro")
    );
    // Edited again in the window: the card keeps the meeting's version.
    retro_now.summary_sections = vec!["Kudos".into(), "Actions".into()];
    types.set(vec![retro_now]);
    settle(&mut app.rt);
    assert_eq!(app.rt.state.next_setup().meeting_type, retro);

    open(&mut app, LIVE);
    continue_with(&mut app, LIVE, &commands, None);
    assert_eq!(app.rt.state.next_setup().meeting_type, board);
}

#[test]
fn input_the_new_meeting_card_sets_what_record_starts() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_with(Some(session));
    click(&mut app.rt, keys::NEW_PROJECT);
    type_text(&mut app.rt, "Ledgerline pilot");
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the new project", |rt| {
        !rt.state.catalog.projects.is_empty()
    });
    let project = app.rt.state.catalog.projects[0].id;

    click(&mut app.rt, keys::SETUP_TITLE);
    type_text(&mut app.rt, "Pricing call");
    click(&mut app.rt, "setup-project-button");
    // None, the separator, then the projects.
    click(&mut app.rt, "setup-project-item2");
    click(&mut app.rt, "setup-type-button");
    click(&mut app.rt, "setup-type-item3");
    // Under More.
    assert!(app.rt.find(keys::SETUP_LIVE_MAP).is_none());
    click(&mut app.rt, keys::SETUP_MORE);
    click(&mut app.rt, keys::SETUP_LIVE_MAP);
    assert_eq!(
        label_of(&app.rt, "setup-project-button").as_deref(),
        Some("Ledgerline pilot")
    );
    assert_eq!(
        label_of(&app.rt, "setup-type-button").as_deref(),
        Some("Sales call")
    );
    // The language: the card and the title bar set the same choice.
    click(&mut app.rt, &format!("{}/segment1", keys::SETUP_LANGUAGE));
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::SetLanguage(
            attune_core::language::Language::Danish
        ))
    );
    // Scroll the card so Record is inside the viewport with More expanded.
    let (x, y) = app.rt.find(keys::EMPTY).unwrap();
    app.rt.wheel(x, y, -300.0);
    settle(&mut app.rt);
    click(&mut app.rt, keys::SETUP_RECORD);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Start)
    );
    let plan = app.rt.state.next_plan();
    assert_eq!(plan.title, "Pricing call", "the engine factory's title");
    assert_eq!(plan.project, Some(project));
    assert!(!plan.live_map, "switched off");
    let setup = app.rt.state.next_setup();
    assert_eq!(
        setup.meeting_type,
        attune_core::meeting_types::MeetingType::from_id("sales-call")
    );
    assert!(!setup.live_map, "the Live Map is told");
    // The meeting starts: the title bar shows its title from the session
    // snapshot, and the card's title empties for the next one.
    publisher.publish(SessionSnapshot {
        meeting: Some(MeetingId::new()),
        phase: Phase::Preparing,
        details: attune_core::store::MeetingDetails::new(
            &plan.title,
            &plan.location,
            &plan.context,
        ),
        ..SessionSnapshot::default()
    });
    until(&mut app.rt, "the meeting's start", |rt| {
        rt.state.snapshot.phase == Phase::Preparing
    });
    assert_eq!(
        text_of(&app.rt, keys::TITLE).as_deref(),
        Some("Pricing call")
    );
}

// Managing projects from the sidebar, by scripted input.

/// Edit project… and Delete project…'s panel.
const DIALOG: &str = "project-dialog-dialog";

/// A secondary press (right-click) on the element keyed `key`: its menu,
/// native, waits to be answered.
fn secondary_click(rt: &mut Runtime<Ui>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key} to right-click"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(FRAME);
}

/// Answers the open native menu with `item`, as a person picking it.
fn pick(rt: &mut Runtime<Ui>, item: &str) {
    rt.resolve_popup(Some(item)).unwrap();
    settle(rt);
}

/// The open menu's item `id`: (enabled, checked).
fn menu_item(rt: &Runtime<Ui>, id: &str) -> (bool, bool) {
    let item = rt
        .popup_menu()
        .expect("a menu")
        .find(id)
        .unwrap_or_else(|| panic!("no item {id}"));
    (item.is_enabled(), item.is_checked())
}

fn select_all(rt: &mut Runtime<Ui>) {
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
}

/// A new project named `name`, made with New project.
fn new_project(app: &mut App, name: &str) -> Uuid {
    click(&mut app.rt, keys::NEW_PROJECT);
    type_text(&mut app.rt, name);
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the new project", |rt| {
        rt.state.catalog.projects.iter().any(|p| p.name == name)
    });
    let catalog = &app.rt.state.catalog;
    catalog.projects.iter().find(|p| p.name == name).unwrap().id
}

/// Moves `meeting` to `project` from its row's menu in Recents.
fn move_meeting(app: &mut App, meeting: &str, project: Uuid) {
    secondary_click(&mut app.rt, &format!("recent-{meeting}"));
    pick(&mut app.rt, &format!("move-{project}"));
    until(&mut app.rt, "the meeting moved", |rt| {
        rt.state
            .catalog
            .meeting(id(meeting))
            .is_some_and(|m| m.project == Some(project))
    });
}

/// A Swift Attune project, beside its sessions, with capture defaults.
const SWIFT_PROJECT: &str = "9b8a7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";

fn with_swift_project(store: &MeetingStore) {
    let projects = store.root().parent().unwrap().join("Projects");
    fs::create_dir_all(&projects).unwrap();
    fs::write(
        projects.join("9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D.json"),
        r#"{"id":"9B8A7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D","name":"Pricing","instructions":"Keep prices in DKK.","createdAt":"2026-11-01T09:00:00Z","captureDefaults":{"language":"da","audioSource":"microphone","diarization":false,"refinement":"balanced"},"usesEarlierMeetings":true}"#,
    )
    .unwrap();
}

/// Every file in `folder` with its bytes.
fn files_in(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn input_edit_project_renames_it_and_saves_its_instructions_and_the_cards_choices() {
    let mut app = app();
    let project = new_project(&mut app, "Ledgerline");
    // The card's choices: a sales call.
    click(&mut app.rt, "setup-type-button");
    click(&mut app.rt, "setup-type-item3");

    secondary_click(&mut app.rt, &format!("project-{project}"));
    assert_eq!(menu_item(&app.rt, "edit"), (true, false));
    assert_eq!(menu_item(&app.rt, "delete"), (true, false));
    pick(&mut app.rt, "edit");
    assert!(app.rt.find(DIALOG).is_some(), "Edit project");
    assert_eq!(
        text_of(&app.rt, keys::PROJECT_DEFAULTS).as_deref(),
        Some("None")
    );
    // The name field has the cursor: a new name in place of the old.
    select_all(&mut app.rt);
    type_text(&mut app.rt, "Ledgerline pilot");
    click(&mut app.rt, keys::PROJECT_INSTRUCTIONS);
    type_text(&mut app.rt, "Track the go-live date.");
    click(&mut app.rt, keys::PROJECT_USE_CARD);
    assert_eq!(
        text_of(&app.rt, keys::PROJECT_DEFAULTS).as_deref(),
        Some("English · Call · Sales call · Live Map on")
    );
    click(&mut app.rt, keys::PROJECT_SAVE);
    assert!(app.rt.find(DIALOG).is_none(), "closed");
    until(&mut app.rt, "the project saved", |rt| {
        rt.state
            .catalog
            .projects
            .iter()
            .any(|p| p.name == "Ledgerline pilot")
    });
    assert_eq!(
        text_of(&app.rt, &format!("project-name-{project}")).as_deref(),
        Some("Ledgerline pilot")
    );
    let file = app.store.projects_folder().join(format!("{project}.json"));
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(saved["name"], "Ledgerline pilot");
    assert_eq!(saved["instructions"], "Track the go-live date.");
    assert_eq!(
        saved["captureDefaults"],
        serde_json::json!({
            "language": "en",
            "audioSource": "systemAudioAndMicrophone",
            "diarization": true,
            "meetingType": "sales-call",
            "liveMap": true,
        })
    );
}

#[test]
fn input_escape_in_edit_project_saves_nothing() {
    let mut app = app();
    let project = new_project(&mut app, "Ledgerline");
    let file = app.store.projects_folder().join(format!("{project}.json"));
    let before = fs::read(&file).unwrap();
    secondary_click(&mut app.rt, &format!("project-{project}"));
    pick(&mut app.rt, "edit");
    // The name field has the cursor.
    type_text(&mut app.rt, " pilot");
    press(&mut app.rt, Key::Escape);
    assert!(app.rt.find(DIALOG).is_none(), "closed");
    app.rt.state.catalog.projects.iter().for_each(|p| {
        assert_eq!(p.name, "Ledgerline");
    });
    assert_eq!(fs::read(&file).unwrap(), before, "nothing written");
}

#[test]
fn input_picking_a_project_on_the_card_applies_its_capture_defaults() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher);
    let mut app = app_prepared(Some(session), with_swift_project);
    let project = new_project(&mut app, "Ledgerline");
    click(&mut app.rt, "setup-type-button");
    click(&mut app.rt, "setup-type-item3");
    click(&mut app.rt, keys::SETUP_MORE);
    click(&mut app.rt, keys::SETUP_LIVE_MAP);
    secondary_click(&mut app.rt, &format!("project-{project}"));
    pick(&mut app.rt, "edit");
    click(&mut app.rt, keys::PROJECT_USE_CARD);
    click(&mut app.rt, keys::PROJECT_SAVE);
    until(&mut app.rt, "the defaults saved", |rt| {
        rt.state
            .catalog
            .projects
            .iter()
            .any(|p| p.id == project && p.defaults.is_some())
    });
    // The card changes, then the project is picked: its defaults again.
    click(&mut app.rt, "setup-type-button");
    click(&mut app.rt, "setup-type-item0");
    click(&mut app.rt, keys::SETUP_LIVE_MAP);
    assert!(app.rt.state.next_plan().live_map);
    click(&mut app.rt, "setup-project-button");
    // None, the separator, Ledgerline, then the Swift Pricing.
    click(&mut app.rt, "setup-project-item2");
    assert_eq!(
        label_of(&app.rt, "setup-type-button").as_deref(),
        Some("Sales call")
    );
    let plan = app.rt.state.next_plan();
    assert_eq!(plan.project, Some(project));
    assert!(!plan.live_map);
    assert!(commands.try_recv().is_err(), "English already: no change");

    // The Swift project's: Danish, the card's type and Live Map kept.
    click(&mut app.rt, "setup-project-button");
    click(&mut app.rt, "setup-project-item3");
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::SetLanguage(
            attune_core::language::Language::Danish
        ))
    );
    let plan = app.rt.state.next_plan();
    assert_eq!(plan.project, Some(Uuid::parse_str(SWIFT_PROJECT).unwrap()));
    assert!(!plan.live_map);
    assert_eq!(
        label_of(&app.rt, "setup-type-button").as_deref(),
        Some("Sales call")
    );

    // New meeting in a project, from its menu, does the same.
    click(&mut app.rt, "setup-type-button");
    click(&mut app.rt, "setup-type-item0");
    secondary_click(&mut app.rt, &format!("project-{project}"));
    pick(&mut app.rt, "new-meeting");
    assert_eq!(app.rt.state.next_plan().project, Some(project));
    assert_eq!(
        label_of(&app.rt, "setup-type-button").as_deref(),
        Some("Sales call"),
        "its defaults"
    );
}

#[test]
fn input_delete_project_asks_then_keeps_its_meetings_in_none() {
    let mut app = app();
    let project = new_project(&mut app, "Ledgerline pilot");
    move_meeting(&mut app, PLANNING, project);
    let package = fs::read(app.store.folder(id(PLANNING)).join("meeting.json")).unwrap();

    // Cancel deletes nothing.
    secondary_click(&mut app.rt, &format!("project-{project}"));
    pick(&mut app.rt, "delete");
    assert!(
        texts(&app.rt).contains(&"Delete \u{201C}Ledgerline pilot\u{201D}?".to_string()),
        "it asks"
    );
    click(&mut app.rt, keys::PROJECT_CANCEL);
    assert!(app.rt.find(DIALOG).is_none());
    let file = app.store.projects_folder().join(format!("{project}.json"));
    assert!(file.exists());

    secondary_click(&mut app.rt, &format!("project-{project}"));
    pick(&mut app.rt, "delete");
    click(&mut app.rt, keys::PROJECT_DELETE);
    until(&mut app.rt, "the project deleted", |rt| {
        !rt.state.catalog.projects.iter().any(|p| p.id == project)
    });
    assert!(
        app.rt.find(&format!("project-{project}")).is_none(),
        "gone from the sidebar"
    );
    assert!(!file.exists());
    open(&mut app, PLANNING);
    assert_eq!(
        label_of(&app.rt, "meeting-project-button").as_deref(),
        Some("No project"),
        "its meeting stays, in none"
    );
    assert_eq!(
        fs::read(app.store.folder(id(PLANNING)).join("meeting.json")).unwrap(),
        package,
        "its package untouched"
    );
}

#[test]
fn input_move_to_project_from_a_meeting_row_in_the_sidebar() {
    let mut app = app();
    let project = new_project(&mut app, "Ledgerline pilot");
    secondary_click(&mut app.rt, &format!("recent-{PLANNING}"));
    assert_eq!(menu_item(&app.rt, "move-none"), (true, true), "in none now");
    assert_eq!(
        menu_item(&app.rt, &format!("move-{project}")),
        (true, false)
    );
    pick(&mut app.rt, &format!("move-{project}"));
    until(&mut app.rt, "the meeting moved", |rt| {
        rt.state
            .catalog
            .meeting(id(PLANNING))
            .is_some_and(|m| m.project == Some(project))
    });
    assert_eq!(saved(&app, PLANNING).project, Some(project), "saved");
    assert_eq!(
        text_of(&app.rt, &format!("project-count-{project}")).as_deref(),
        Some("1")
    );
    // And back to none, from its row under the project.
    secondary_click(&mut app.rt, &format!("in-project-{PLANNING}"));
    assert_eq!(menu_item(&app.rt, &format!("move-{project}")), (true, true));
    pick(&mut app.rt, "move-none");
    until(&mut app.rt, "the meeting out of it", |rt| {
        rt.state
            .catalog
            .meeting(id(PLANNING))
            .is_some_and(|m| m.project.is_none())
    });
    assert_eq!(saved(&app, PLANNING).project, None);
}

#[test]
fn input_the_swift_apps_projects_and_meetings_are_read_only_from_the_sidebar() {
    let mut app = app_built(None, with_swift_project, |ui, _| {
        ui.with_trash(std::sync::Arc::new(|_: &Path| {
            panic!("nothing goes to the Trash")
        }))
    });
    let swift_projects = app.store.root().parent().unwrap().join("Projects");
    let swift_sessions = app.store.root().parent().unwrap().join("Sessions");
    let before = (
        files_in(&swift_projects),
        files_in(&swift_sessions.join("Launch sync 21.10.2026 09.00")),
    );
    let swift = Uuid::parse_str(SWIFT_PROJECT).unwrap();

    secondary_click(&mut app.rt, &format!("project-{swift}"));
    assert_eq!(menu_item(&app.rt, "new-meeting"), (true, false));
    assert!(!menu_item(&app.rt, "edit").0, "read only");
    assert!(!menu_item(&app.rt, "delete").0, "read only");
    assert!(app.rt.resolve_popup(Some("delete")).is_err(), "disabled");
    app.rt.resolve_popup(None).unwrap();
    // Nor do its dialogs open any other way.
    app.rt.state.edit_project(swift);
    app.rt.state.ask_to_delete_project(swift);
    settle(&mut app.rt);
    assert!(app.rt.find(DIALOG).is_none());

    // A read-only meeting's Move to project is greyed out, and so are Rename,
    // Pin, Archive, New Project… and Move to Trash….
    click(&mut app.rt, "group-Previous 30 Days");
    secondary_click(&mut app.rt, &format!("recent-{LAUNCH}"));
    assert!(!menu_item(&app.rt, "move-none").0, "disabled");
    for item in ["rename", "pin", "archive", "move-new", "trash"] {
        assert!(!menu_item(&app.rt, item).0, "{item} disabled");
    }
    assert!(app.rt.resolve_popup(Some("move-none")).is_err());
    app.rt.resolve_popup(None).unwrap();
    settle(&mut app.rt);
    assert_eq!(
        (
            files_in(&swift_projects),
            files_in(&swift_sessions.join("Launch sync 21.10.2026 09.00"))
        ),
        before,
        "byte for byte unchanged"
    );
    assert!(
        !app.store.projects_folder().exists(),
        "nothing written for it"
    );
}

#[test]
fn input_carried_over_action_items_show_on_the_next_meeting_and_mark_done_there() {
    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_with(Some(session));
    let project = new_project(&mut app, "Café opening");
    move_meeting(&mut app, PLANNING, project);
    move_meeting(&mut app, LIVE, project);
    // The later meeting is under way, its Open tab shows carried-over action items.
    publisher.publish(SessionSnapshot {
        meeting: Some(id(LIVE)),
        phase: Phase::Recording,
        ..SessionSnapshot::default()
    });
    until(&mut app.rt, "the live meeting", |rt| {
        rt.state.snapshot.meeting == Some(id(LIVE))
    });
    click(&mut app.rt, keys::SIDE_PANEL_TOGGLE);
    assert_eq!(
        text_of(&app.rt, "carried-over-from").as_deref(),
        Some("From \u{201C}Planning\u{201D}")
    );
    assert_eq!(
        text_of(&app.rt, "carried-title-0").as_deref(),
        Some("Draft the café opening budget")
    );
    assert!(app.rt.find("carried-1").is_none(), "only the action item");

    click(&mut app.rt, "carried-done-0");
    until(&mut app.rt, "marked done", |rt| {
        rt.find(keys::CARRIED_OVER).is_none()
    });
    let Some(attune_core::outcomes::Progress::Written(written)) = saved(&app, PLANNING).progress
    else {
        panic!("Planning's outcomes")
    };
    assert!(written.outcomes[0].done, "saved in the earlier meeting");
}

#[test]
fn carried_over_scene_shows_the_launch_syncs_open_action_item() {
    let rt = scene("carried-over");
    assert_eq!(
        text_of(&rt, "carried-over-from").as_deref(),
        Some("From \u{201C}Launch sync\u{201D}")
    );
    assert_eq!(
        text_of(&rt, "carried-title-0").as_deref(),
        Some("Send the menu")
    );
    assert_eq!(text_of(&rt, "carried-owner-0").as_deref(), Some("Ada"));
    assert!(
        rt.find("carried-1").is_none(),
        "the decision is not carried"
    );
    assert!(
        rt.find(keys::PANEL_EMPTY).is_some(),
        "the outcomes still come after"
    );
}

#[test]
fn project_dialog_scenes_show_the_project_as_saved() {
    let rt = scene("project-editor");
    assert_eq!(
        text_of(&rt, keys::PROJECT_DEFAULTS).as_deref(),
        Some("Danish · Call · Sales call · Live Map on")
    );
    assert!(rt.find(keys::PROJECT_CLEAR_DEFAULTS).is_some());
    let rt = scene("delete-project");
    assert!(rt.find(keys::PROJECT_DELETE).is_some());
    assert!(texts(&rt).contains(&"Delete \u{201C}Ledgerline pilot\u{201D}?".to_string()));
}

/// A button's label (its text is a child's).
fn label_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.label)
}

#[test]
fn auto_title_sets_untitled_meeting_without_overwriting_existing_title() {
    use attune_core::date::Timestamp;
    let mut app = app_prepared(None, |store| {
        let now = Timestamp::from_unix(1_700_000_000);
        assert!(
            !store
                .set_title_if_empty(id(PLANNING), "Should not replace", now)
                .unwrap()
        );
        assert!(
            store
                .set_title_if_empty(id(LIVE), "Pilot pricing", now)
                .unwrap()
        );
    });
    open(&mut app, PLANNING);
    assert_eq!(
        text_of(&app.rt, keys::MEETING_TITLE).as_deref(),
        Some("Planning")
    );
    assert!(app.rt.find(keys::TITLE_SUGGESTION).is_none());

    open(&mut app, LIVE);
    assert_eq!(
        text_of(&app.rt, keys::MEETING_TITLE).as_deref(),
        Some("Pilot pricing")
    );
    assert!(app.rt.find(keys::TITLE_SUGGESTION).is_none());
}

// Rename, New Project… and Move to Trash… on a meeting row, by scripted
// input.

#[test]
fn input_rename_on_a_meeting_row_edits_its_title_in_place() {
    let mut app = app();
    secondary_click(&mut app.rt, &format!("recent-{PLANNING}"));
    assert_eq!(menu_item(&app.rt, "rename"), (true, false));
    pick(&mut app.rt, "rename");
    assert_eq!(
        app.rt.state.meeting_title.selected(),
        "Planning",
        "the title in the row's field, every word selected"
    );
    assert!(app.rt.find(keys::RENAME_MEETING).is_some());
    assert!(
        app.rt.find(&format!("recent-title-{PLANNING}")).is_none(),
        "in place of the title"
    );
    // Escape keeps the title it had.
    type_text(&mut app.rt, "Not this");
    press(&mut app.rt, Key::Escape);
    assert!(app.rt.find(keys::RENAME_MEETING).is_none());
    assert_eq!(saved(&app, PLANNING).title, "Planning");

    secondary_click(&mut app.rt, &format!("recent-{PLANNING}"));
    pick(&mut app.rt, "rename");
    type_text(&mut app.rt, "Café planning");
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the new title", |rt| {
        rt.state
            .catalog
            .meeting(id(PLANNING))
            .is_some_and(|m| m.title == "Café planning")
    });
    assert_eq!(saved(&app, PLANNING).title, "Café planning", "saved");
    assert_eq!(
        text_of(&app.rt, &format!("recent-title-{PLANNING}")).as_deref(),
        Some("Café planning")
    );
    assert_eq!(
        app.rt.state.catalog.search("café planning")[0].hits[0].field,
        attune_core::library::Field::Title
    );
}

#[test]
fn input_new_project_in_move_to_project_files_the_meeting_in_it() {
    let mut app = app();
    secondary_click(&mut app.rt, &format!("recent-{PLANNING}"));
    assert_eq!(menu_item(&app.rt, "move-new"), (true, false));
    pick(&mut app.rt, "move-new");
    assert!(app.rt.find(keys::NEW_PROJECT_FIELD).is_some());
    type_text(&mut app.rt, "Café opening");
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the meeting in its new project", |rt| {
        let catalog = &rt.state.catalog;
        let project = catalog.projects.iter().find(|p| p.name == "Café opening");
        project.is_some_and(|p| {
            catalog
                .meeting(id(PLANNING))
                .is_some_and(|m| m.project == Some(p.id))
        })
    });
    let project = app.rt.state.catalog.projects[0].id;
    assert_eq!(saved(&app, PLANNING).project, Some(project), "saved");
    assert_eq!(
        text_of(&app.rt, &format!("project-count-{project}")).as_deref(),
        Some("1")
    );

    // New project's own + files nothing, even after New Project… was
    // dismissed.
    secondary_click(&mut app.rt, &format!("recent-{LIVE}"));
    pick(&mut app.rt, "move-new");
    press(&mut app.rt, Key::Escape);
    click(&mut app.rt, keys::NEW_PROJECT);
    type_text(&mut app.rt, "Empty");
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the second project", |rt| {
        rt.state.catalog.projects.iter().any(|p| p.name == "Empty")
    });
    assert_eq!(saved(&app, LIVE).project, None);
}

/// The window on a library thread with a stand-in for the Trash: a folder
/// beside the meetings folder, `Trash`.
fn app_with_trash(session: Option<SessionHandle>) -> App {
    app_built(
        session,
        |_| {},
        |ui, store| {
            let bin = store.root().parent().unwrap().join("Trash");
            fs::create_dir(&bin).unwrap();
            ui.with_trash(std::sync::Arc::new(move |folder: &Path| {
                fs::rename(folder, bin.join(folder.file_name().unwrap()))
            }))
        },
    )
}

fn trash_bin(app: &App) -> PathBuf {
    app.store.root().parent().unwrap().join("Trash")
}

/// The Trash's panel.
const TRASH_DIALOG: &str = "trash-dialog-dialog";

#[test]
fn input_move_to_trash_asks_then_puts_the_meeting_in_the_trash() {
    let mut app = app_with_trash(None);
    let project = new_project(&mut app, "Café opening");
    move_meeting(&mut app, PLANNING, project);
    open(&mut app, PLANNING);
    let package = app.store.folder(id(PLANNING));
    let before = files_in(&package);

    // Cancel moves nothing.
    secondary_click(&mut app.rt, &format!("recent-{PLANNING}"));
    assert_eq!(menu_item(&app.rt, "trash"), (true, false));
    pick(&mut app.rt, "trash");
    assert!(
        texts(&app.rt).contains(&"Move \u{201C}Planning\u{201D} to the Trash?".to_string()),
        "it asks"
    );
    click(&mut app.rt, keys::PROJECT_CANCEL);
    assert!(app.rt.find(TRASH_DIALOG).is_none());
    assert_eq!(files_in(&package), before);

    secondary_click(&mut app.rt, &format!("in-project-{PLANNING}"));
    pick(&mut app.rt, "trash");
    click(&mut app.rt, keys::TRASH_CONFIRM);
    until(&mut app.rt, "the meeting gone", |rt| {
        rt.state.catalog.meeting(id(PLANNING)).is_none()
    });
    assert!(
        app.rt.find(&format!("recent-{PLANNING}")).is_none(),
        "out of Recents"
    );
    assert!(
        app.rt.find(&format!("in-project-{PLANNING}")).is_none(),
        "out of its project"
    );
    assert_eq!(
        text_of(&app.rt, &format!("project-count-{project}")).as_deref(),
        Some("0")
    );
    assert_eq!(app.rt.state.page, Page::Live, "its page closes");
    assert!(
        app.rt.state.catalog.search("planning").is_empty(),
        "out of search"
    );
    // In the Trash, every file as it was; nothing deleted.
    assert!(!package.exists());
    let trashed = trash_bin(&app).join(PLANNING);
    let moved: Vec<(String, Vec<u8>)> = files_in(&trashed)
        .into_iter()
        .map(|(path, bytes)| (path.file_name().unwrap().to_string_lossy().into(), bytes))
        .filter(|(name, _)| name != "active.lock")
        .collect();
    let kept: Vec<(String, Vec<u8>)> = before
        .into_iter()
        .map(|(path, bytes)| (path.file_name().unwrap().to_string_lossy().into(), bytes))
        .filter(|(name, _)| name != "active.lock")
        .collect();
    assert_eq!(moved, kept);
}

#[test]
fn input_a_meeting_in_use_stays_out_of_the_trash_and_says_why() {
    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let mut app = app_with_trash(Some(session));
    let refused = |app: &App| {
        let texts = texts(&app.rt);
        texts
            .iter()
            .find(|t| t.starts_with("It") || t.starts_with("Its"))
            .cloned()
            .unwrap_or_default()
    };

    // Saved at Stop, its final pass still to run.
    secondary_click(&mut app.rt, &format!("recent-{LIVE}"));
    assert!(!menu_item(&app.rt, "rename").0, "no title while in use");
    pick(&mut app.rt, "trash");
    assert_eq!(
        refused(&app),
        "Its final transcript is still being made. Move it to the Trash once it is done."
    );
    assert!(
        app.rt.find(keys::TRASH_CONFIRM).is_none(),
        "no way to go on"
    );
    click(&mut app.rt, keys::TRASH_OK);
    assert!(app.rt.find(TRASH_DIALOG).is_none());

    // Recording, or being continued: the session records it.
    publisher.publish(SessionSnapshot {
        meeting: Some(id(PLANNING)),
        phase: Phase::Recording,
        ..SessionSnapshot::default()
    });
    until(&mut app.rt, "the meeting recording", |rt| {
        rt.state.snapshot.meeting == Some(id(PLANNING))
    });
    secondary_click(&mut app.rt, &format!("recent-{PLANNING}"));
    pick(&mut app.rt, "trash");
    assert_eq!(
        refused(&app),
        "It is recording. Stop the recording, then move it to the Trash."
    );
    click(&mut app.rt, keys::TRASH_OK);
    publisher.publish(SessionSnapshot::default());
    until(&mut app.rt, "the session idle", |rt| {
        rt.state.snapshot.meeting.is_none()
    });

    // Another owner holds it as the person confirms: the library refuses,
    // and the window says why, once, though its page is open.
    open(&mut app, PLANNING);
    secondary_click(&mut app.rt, &format!("recent-{PLANNING}"));
    pick(&mut app.rt, "trash");
    let claim = app.store.claim(id(PLANNING)).unwrap();
    click(&mut app.rt, keys::TRASH_CONFIRM);
    until(&mut app.rt, "the refusal", |rt| {
        rt.find(keys::TRASH_OK).is_some()
    });
    assert_eq!(
        refused(&app),
        "It is recording or its final transcript is being made; try again once it is saved."
    );
    assert!(app.rt.find("notice-title").is_none(), "not on the page too");
    assert_eq!(
        app.rt.state.page,
        Page::Meeting(id(PLANNING)),
        "its page stays"
    );
    drop(claim);
    for meeting in [PLANNING, LIVE] {
        assert!(app.store.folder(id(meeting)).join("meeting.json").is_file());
        assert!(app.rt.state.catalog.meeting(id(meeting)).is_some());
    }
    assert_eq!(fs::read_dir(trash_bin(&app)).unwrap().count(), 0);
}

#[test]
fn rename_and_trash_scenes_show_the_field_and_the_dialogs() {
    let rt = scene("rename-meeting");
    assert_eq!(rt.state.meeting_title.text, "Pricing call");
    assert!(rt.find(keys::RENAME_MEETING).is_some());
    assert!(
        rt.find(&format!("recent-title-{}", meetings::CALL.0))
            .is_none()
    );
    let rt = scene("trash-meeting");
    assert!(rt.find(keys::TRASH_CONFIRM).is_some());
    assert!(
        texts(&rt).contains(&"Move \u{201C}Untitled meeting\u{201D} to the Trash?".to_string())
    );
    let rt = scene("trash-refused");
    assert!(rt.find(keys::TRASH_CONFIRM).is_none());
    assert!(rt.find(keys::TRASH_OK).is_some());
    assert_eq!(
        text_of(&rt, "trash-detail").as_deref(),
        Some("Its final transcript is still being made. Move it to the Trash once it is done.")
    );
}

/// Map Meeting on a language model that is not downloaded: the mapping
/// fails at once.
fn with_undownloaded_mapper(ui: Ui, store: &MeetingStore) -> Ui {
    let models = store.root().parent().unwrap().join("Models");
    let server = std::sync::Arc::new(attune_agents::ModelServer::new(
        attune_agents::ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            std::sync::Arc::new(attune_agents::Downloads {
                directory: models.clone(),
            }),
            models.join("llama-server.log"),
        ),
    ));
    ui.with_meeting_mapper(attune_agents::MeetingMapper::new(
        server,
        attune_agents::BuiltInModel::Gemma4E4B,
        store.clone(),
    ))
}

#[test]
fn map_meeting_is_not_offered_while_a_long_meetings_outcomes_are_read_in_parts() {
    let mut app = app_built(
        None,
        |store| {
            let writing = attune_core::outcomes::MeetingOutcomes {
                summaries: Vec::new(),
                brief: attune_core::outcomes::Brief::default(),
                progress: attune_core::outcomes::Progress::Writing {
                    parts_read: 1,
                    parts: 3,
                },
            };
            store.save_outcomes(id(PLANNING), &writing).unwrap();
        },
        with_undownloaded_mapper,
    );
    open(&mut app, PLANNING);
    // ⌘I: the side panel.
    app.rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(&mut app.rt);
    click(&mut app.rt, Tab::Map.key());
    assert!(app.rt.find(keys::MAP_MEETING_CARD).is_none());
}

#[test]
fn input_map_meeting_on_a_meeting_not_mapped_says_why_it_failed_and_keeps_it() {
    let mut app = app_built(None, |_| {}, with_undownloaded_mapper);
    let before = files_in(&app.store.folder(id(PLANNING)));
    open(&mut app, PLANNING);
    // ⌘I: the side panel.
    app.rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(&mut app.rt);
    click(&mut app.rt, Tab::Map.key());
    assert_eq!(
        text_of(&app.rt, "map-meeting-title").as_deref(),
        Some("Not mapped")
    );
    click(&mut app.rt, keys::MAP_MEETING);
    until(&mut app.rt, "the failure", |rt| {
        text_of(rt, "map-meeting-title").as_deref() == Some("The meeting could not be mapped")
    });
    let detail = text_of(&app.rt, "map-meeting-detail").unwrap();
    assert!(
        detail.starts_with("Download Attune Gemma 4 E4B v2")
            && detail.ends_with("The meeting is as it was."),
        "{detail}"
    );
    assert_eq!(
        label_of(&app.rt, keys::MAP_MEETING).as_deref(),
        Some("Try again")
    );
    assert_eq!(
        files_in(&app.store.folder(id(PLANNING))),
        before,
        "nothing written"
    );

    // A read-only meeting is not offered it: its package is never written.
    open(&mut app, LAUNCH);
    click(&mut app.rt, Tab::Map.key());
    assert!(app.rt.find(keys::MAP_MEETING_CARD).is_none());
}

#[test]
fn map_meeting_scenes_offer_it_show_its_progress_and_why_it_failed() {
    let rt = scene("map-meeting");
    assert_eq!(
        label_of(&rt, keys::MAP_MEETING).as_deref(),
        Some("Map Meeting")
    );
    let rt = scene("map-meeting-working");
    assert_eq!(
        text_of(&rt, "map-meeting-title").as_deref(),
        Some("Mapping the meeting · 42%")
    );
    assert!(rt.find(keys::MAP_MEETING_PROGRESS).is_some());
    assert!(rt.find(keys::MAP_MEETING_CANCEL).is_some());
    assert!(rt.find(keys::MAP_MEETING).is_none());
    let rt = scene("map-meeting-failed");
    assert_eq!(
        text_of(&rt, "map-meeting-detail").as_deref(),
        Some("llama-server exited. The meeting is as it was.")
    );
    assert_eq!(
        label_of(&rt, keys::MAP_MEETING).as_deref(),
        Some("Try again")
    );
    // A meeting its Live Map heard shows its topics, not the offer.
    let rt = scene("meeting-topics");
    assert!(rt.find(keys::MAP_MEETING_CARD).is_none());
}

#[test]
fn map_again_scenes_ask_first_and_show_its_progress_over_the_topics() {
    let rt = scene("map-again");
    assert!(
        rt.find(&format!("{}-dialog", keys::MAP_AGAIN_DIALOG))
            .is_some()
    );
    assert!(texts(&rt).contains(&"Map the meeting again?".to_string()));
    let rt = scene("map-again-working");
    assert_eq!(
        text_of(&rt, "map-meeting-title").as_deref(),
        Some("Mapping the meeting · 42%")
    );
    assert!(rt.find(keys::MAP_MEETING_CANCEL).is_some());
    assert!(rt.find("topic-label-0").is_some(), "the topics it has stay");
}

/// "Planning" as its Live Map saved it: two topics.
fn save_planning_topics(store: &MeetingStore) {
    let topic = |label: &str, from: u64, to: u64| Topic {
        label: label.into(),
        summary: None,
        visits: vec![Visit {
            start: StreamTime::from_millis(from),
            end: StreamTime::from_millis(to),
        }],
    };
    store
        .save_topics(
            id(PLANNING),
            &[
                topic("Café opening", 500, 14_000),
                topic("Supplier call", 14_000, 16_600),
            ],
            &Default::default(),
        )
        .unwrap();
}

/// ⌘I and the Map tab, on the saved meeting on screen.
fn show_map_tab(rt: &mut Runtime<Ui>) {
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(rt);
    click(rt, Tab::Map.key());
}

#[test]
fn input_map_again_on_a_mapped_meeting_asks_first_and_keeps_its_map_when_it_fails() {
    let mut app = app_built(None, save_planning_topics, with_undownloaded_mapper);
    let before = files_in(&app.store.folder(id(PLANNING)));
    open(&mut app, PLANNING);
    show_map_tab(&mut app.rt);
    assert_eq!(text_of(&app.rt, "topic-count").as_deref(), Some("2"));
    assert!(app.rt.find(keys::MAP_MEETING_CARD).is_none());

    // The Map tab's header asks first; Cancel maps nothing.
    let question = format!("{}-dialog", keys::MAP_AGAIN_DIALOG);
    click(&mut app.rt, keys::MAP_AGAIN);
    assert!(app.rt.find(&question).is_some(), "it asks first");
    assert_eq!(
        text_of(&app.rt, "map-again-detail").as_deref(),
        Some(
            "A new map replaces its topics and loops, loops you closed included. \
             Its outcomes, summary and notes stay."
        )
    );
    click(&mut app.rt, keys::MAP_AGAIN_CANCEL);
    assert!(app.rt.find(&question).is_none());
    assert!(
        app.rt.find(keys::MAP_MEETING_CARD).is_none(),
        "nothing started"
    );

    // The More menu offers it too: hide fillers, the timeline, the
    // separator, then Map Again (no Transcribe Again without a final pass).
    click(&mut app.rt, "more-button");
    let item = format!("{}-item3", keys::MORE);
    assert!(texts(&app.rt).iter().any(|t| t == "Map Again…"));
    click(&mut app.rt, &item);
    assert!(app.rt.find(&question).is_some(), "it asks first");
    click(&mut app.rt, keys::MAP_AGAIN_CONFIRM);
    assert!(app.rt.find(&question).is_none());

    // The model is not downloaded: the card above the topics says why,
    // with Try again, and the map stays as it was.
    until(&mut app.rt, "the failure", |rt| {
        text_of(rt, "map-meeting-title").as_deref() == Some("The meeting could not be mapped")
    });
    assert_eq!(
        label_of(&app.rt, keys::MAP_MEETING).as_deref(),
        Some("Try again")
    );
    assert_eq!(text_of(&app.rt, "topic-count").as_deref(), Some("2"));
    assert_eq!(
        text_of(&app.rt, "topic-label-0").as_deref(),
        Some("Café opening")
    );
    assert_eq!(
        files_in(&app.store.folder(id(PLANNING))),
        before,
        "nothing written"
    );
}

#[test]
fn map_again_is_not_offered_while_a_mapped_meetings_outcomes_are_written() {
    let mut app = app_built(
        None,
        |store| {
            save_planning_topics(store);
            let writing = attune_core::outcomes::MeetingOutcomes {
                summaries: Vec::new(),
                brief: attune_core::outcomes::Brief::default(),
                progress: attune_core::outcomes::Progress::Pending,
            };
            store.save_outcomes(id(PLANNING), &writing).unwrap();
        },
        with_undownloaded_mapper,
    );
    open(&mut app, PLANNING);
    show_map_tab(&mut app.rt);
    assert_eq!(text_of(&app.rt, "topic-count").as_deref(), Some("2"));
    assert!(app.rt.find(keys::MAP_AGAIN).is_none());
    click(&mut app.rt, "more-button");
    assert!(!texts(&app.rt).iter().any(|t| t == "Map Again…"));
}

/// Stands in for the final pass's speech model: says which language and
/// model each run was asked for, and hears one word.
struct NamedFinalPass(std::sync::mpsc::Sender<(attune_core::language::Language, Option<String>)>);

impl attune_core::finish::FinalTranscriber for NamedFinalPass {
    fn transcribe(
        &mut self,
        _audio: &Path,
        language: attune_core::language::Language,
        engine: Option<&str>,
        _terms: &attune_core::terms::Terms,
        _proceed: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<attune_core::transcript::Word>, attune_core::engine::EngineError> {
        self.0.send((language, engine.map(str::to_owned))).ok();
        Ok(vec![attune_core::transcript::Word {
            text: "Hej".into(),
            start: StreamTime::from_millis(100),
            end: StreamTime::from_millis(400),
            confidence: 1.0,
        }])
    }
}

#[test]
fn input_transcribe_again_in_danish_asks_then_runs_the_final_pass_in_danish() {
    use attune_app::engine_choice::EngineChoices;
    use attune_core::finish::{FinalPass, Finisher};
    use attune_core::language::Language;
    use attune_core::meeting::Status;

    let (asked, runs) = std::sync::mpsc::channel();
    let mut app = app_built(
        None,
        // Its recording; the stand-in never reads it.
        |store| fs::write(store.audio_path(id(PLANNING)), b"audio").unwrap(),
        |ui, store| {
            let finisher = Finisher::spawn(
                store.clone(),
                FinalPass {
                    words: Box::new(NamedFinalPass(asked)),
                    speakers: None,
                },
                clock::system(),
            )
            .unwrap();
            ui.with_finisher(&finisher)
                .with_transcribe_again(finisher, EngineChoices::default())
        },
    );
    assert_eq!(saved(&app, PLANNING).language, Language::English);
    open(&mut app, PLANNING);
    click(&mut app.rt, "more-button");
    // Hide fillers, the timeline, the separator, then Transcribe Again.
    let item = format!("{}-item3", keys::MORE);
    assert!(
        texts(&app.rt)
            .iter()
            .any(|t| t == "Transcribe Again in Danish…"),
        "{:?}",
        texts(&app.rt)
    );
    assert!(app.rt.find(&item).is_some());
    click(&mut app.rt, &item);
    let question = format!("{}-dialog", keys::AGAIN_DIALOG);
    assert!(app.rt.find(&question).is_some(), "it asks first");
    click(&mut app.rt, keys::AGAIN_CANCEL);
    assert!(app.rt.find(&question).is_none());
    assert!(runs.try_recv().is_err(), "Cancel runs nothing");

    click(&mut app.rt, "more-button");
    click(&mut app.rt, &item);
    click(&mut app.rt, keys::AGAIN_CONFIRM);
    let whisper = EngineChoices::default()
        .get()
        .for_meeting(Language::Danish, false)
        .final_speech;
    assert_eq!(
        runs.recv_timeout(Duration::from_secs(10)).unwrap(),
        (Language::Danish, whisper),
        "the whole recording, in Danish, with Danish's final model"
    );
    // Saved Danish and final, with the new words.
    let deadline = SystemClock.now() + Duration::from_secs(10);
    loop {
        let meeting = saved(&app, PLANNING);
        if meeting.status == Status::Final && meeting.language == Language::Danish {
            assert_eq!(meeting.passages()[0].text(), "Hej");
            break;
        }
        assert!(SystemClock.now() < deadline, "never saved in Danish");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Correcting a saved meeting's transcript, by scripted input.

/// Two presses on the element keyed `key`, as a double-click.
fn double_click(rt: &mut Runtime<Ui>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key} to double-click"));
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
    settle(rt);
}

fn command(rt: &mut Runtime<Ui>, key: char) {
    rt.key(KeyEvent {
        key: Key::Command(key),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(rt);
}

/// The words of Planning's passage `n` on screen ("p2": its second turn).
fn words_of(rt: &Runtime<Ui>, passage: &str) -> Option<String> {
    text_of(rt, &format!("text-{passage}"))
}

/// The words of Planning's turns on disk, joined.
fn saved_words(app: &App) -> Vec<String> {
    saved(app, PLANNING)
        .turns
        .iter()
        .map(|t| t.final_text())
        .collect()
}

#[test]
fn input_double_click_corrects_a_passage_in_place_and_undo_puts_it_back() {
    let mut app = app();
    open(&mut app, PLANNING);
    let before = saved(&app, PLANNING);
    let said = "Sounds good. I'll draft the budget.";
    assert_eq!(words_of(&app.rt, "p2").as_deref(), Some(said));

    double_click(&mut app.rt, "passage-p2");
    let field = app.rt.find(keys::PASSAGE_FIELD);
    assert!(field.is_some(), "the words show in a field");
    assert!(app.rt.state.passage_text.focused, "with the caret in it");
    assert_eq!(app.rt.state.passage_text.text, said);
    assert_eq!(words_of(&app.rt, "p2"), None, "in the words' place");

    select_all(&mut app.rt);
    type_text(&mut app.rt, "Sounds good. I'll draft the café budget.");
    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the correction", |rt| {
        words_of(rt, "p2").is_some_and(|w| w.contains("café"))
    });
    assert!(
        app.rt.find(keys::PASSAGE_FIELD).is_none(),
        "the field closed"
    );
    assert_eq!(
        words_of(&app.rt, "p2").as_deref(),
        Some("Sounds good. I'll draft the café budget.")
    );
    let after = saved(&app, PLANNING);
    assert_eq!(
        after.turns[1].final_text(),
        "Sounds good. I'll draft the café budget."
    );
    // Only that passage changed, and its words stay where it was said.
    assert_eq!(after.turns[0], before.turns[0]);
    assert_eq!(after.turns[2..], before.turns[2..]);
    assert_eq!(
        (after.turns[1].start(), after.turns[1].end()),
        (before.turns[1].start(), before.turns[1].end())
    );
    assert_eq!(after.corrections.len(), 1);

    // ⌘Z, outside the field, puts the words back.
    command(&mut app.rt, 'z');
    until(&mut app.rt, "the undo", |rt| {
        words_of(rt, "p2").as_deref() == Some(said)
    });
    let undone = saved(&app, PLANNING);
    assert_eq!(undone.turns, before.turns);
    assert!(undone.corrections.is_empty());
    assert!(app.rt.state.meeting().unwrap().notice().is_none());
}

#[test]
fn input_escape_keeps_the_words_and_a_click_away_saves_them() {
    let mut app = app();
    open(&mut app, PLANNING);
    let before = saved_words(&app);

    double_click(&mut app.rt, "passage-p2");
    type_text(&mut app.rt, " Tomorrow.");
    press(&mut app.rt, Key::Escape);
    assert!(app.rt.find(keys::PASSAGE_FIELD).is_none());
    assert_eq!(
        words_of(&app.rt, "p2").as_deref(),
        Some("Sounds good. I'll draft the budget.")
    );
    settle(&mut app.rt);
    assert_eq!(saved_words(&app), before, "nothing saved");

    double_click(&mut app.rt, "passage-p3");
    type_text(&mut app.rt, " See you.");
    click(&mut app.rt, keys::MEETING_TITLE);
    until(&mut app.rt, "the correction", |rt| {
        words_of(rt, "p3").as_deref() == Some("Great, thanks. See you.")
    });
    assert!(app.rt.find(keys::PASSAGE_FIELD).is_none());
    assert_eq!(saved_words(&app)[2], "Great, thanks. See you.");
}

#[test]
fn input_a_passages_menu_moves_it_to_another_voice_or_a_new_one() {
    let mut app = app();
    open(&mut app, PLANNING);
    assert_eq!(
        row_speakers(&app.rt),
        ["Speaker 1", "Speaker 2", "Speaker 1", "Speaker 2"]
    );

    secondary_click(&mut app.rt, "passage-p4");
    assert_eq!(menu_item(&app.rt, "edit"), (true, false));
    assert_eq!(menu_item(&app.rt, "move-1"), (false, true), "its own voice");
    assert_eq!(menu_item(&app.rt, "move-0"), (true, false));
    assert_eq!(menu_item(&app.rt, "move-new"), (true, false));
    pick(&mut app.rt, "move-0");
    until(&mut app.rt, "the move", |rt| {
        row_speakers(rt).last().is_some_and(|s| s == "Speaker 1")
    });
    assert_eq!(
        row_speakers(&app.rt),
        ["Speaker 1", "Speaker 2", "Speaker 1", "Speaker 1"],
        "no other passage moved"
    );

    secondary_click(&mut app.rt, "passage-p1");
    pick(&mut app.rt, "move-new");
    until(&mut app.rt, "the new voice", |rt| {
        row_speakers(rt)[0] == "Speaker 3"
    });
    assert_eq!(voices(&app.rt), ["Speaker 3", "Speaker 2", "Speaker 1"]);
    let on_disk = saved(&app, PLANNING);
    assert_eq!(on_disk.turns[0].speaker, Some(SpeakerId(2)));
    assert_eq!(on_disk.turns[3].speaker, Some(SpeakerId(0)));
    assert_eq!(on_disk.corrections.len(), 2);

    // Edit Text in the menu opens the field too.
    secondary_click(&mut app.rt, "passage-p2");
    pick(&mut app.rt, "edit");
    assert!(app.rt.find(keys::PASSAGE_FIELD).is_some());
}

#[test]
fn input_a_meeting_whose_final_pass_has_not_run_is_not_corrected() {
    let mut app = app();
    open(&mut app, LIVE);
    let first = app.rt.state.meeting().unwrap().saved().unwrap().passages()[0].id;
    let row = format!("passage-{first}");

    secondary_click(&mut app.rt, &row);
    assert_eq!(menu_item(&app.rt, "edit"), (false, false), "greyed out");
    assert_eq!(menu_item(&app.rt, "move-new"), (false, false));
    app.rt.resolve_popup(None).unwrap();
    settle(&mut app.rt);
    double_click(&mut app.rt, &row);
    assert!(
        app.rt.find(keys::PASSAGE_FIELD).is_none(),
        "a double-click does nothing"
    );
}

#[test]
fn input_a_correction_of_a_passage_changed_meanwhile_is_refused_and_says_why() {
    let mut app = app();
    open(&mut app, PLANNING);
    double_click(&mut app.rt, "passage-p2");
    type_text(&mut app.rt, " Mine.");

    // Meanwhile the passage changes on disk, as another edit would.
    let meeting = saved(&app, PLANNING);
    let elsewhere = attune_core::correction::TranscriptEdit::words(
        meeting.saved_turns(&[meeting.turns[1].id]),
        "Sounds great.",
    )
    .unwrap();
    let now = attune_core::date::Timestamp::from_unix(1_762_614_192);
    app.store
        .edit_transcript(id(PLANNING), &elsewhere, now)
        .unwrap();

    press(&mut app.rt, Key::Enter);
    until(&mut app.rt, "the refusal", |rt| {
        rt.state.meeting().unwrap().notice().is_some()
    });
    assert_eq!(
        text_of(&app.rt, "notice-title").as_deref(),
        Some("Transcript not corrected")
    );
    assert!(
        app.rt
            .state
            .meeting()
            .unwrap()
            .notice()
            .unwrap()
            .contains("passage changed")
    );
    assert_eq!(
        words_of(&app.rt, "p2").as_deref(),
        Some("Sounds great."),
        "the newer words are kept and shown"
    );
}

#[test]
fn scenes_show_a_passage_in_its_field_and_say_corrections_are_replaced() {
    let rt = scene("passage-correct");
    let field = keyed(&rt.elements(), keys::PASSAGE_FIELD).len();
    assert_eq!(field, 1, "one passage in a field");
    let page = rt.state.meeting().unwrap();
    let second = page.saved().unwrap().passages()[1].clone();
    assert_eq!(rt.state.passage_text.text, second.final_text);
    assert_eq!(text_of(&rt, &format!("text-{}", second.id)), None);
    assert!(text_of(&rt, &format!("speaker-{}", second.id)).is_some());

    let again = texts(&scene("transcribe-again-corrected"));
    assert!(
        again
            .iter()
            .any(|t| t.starts_with("Your corrections to the transcript are replaced.")),
        "{again:?}"
    );
    let plain = texts(&scene("transcribe-again"));
    assert!(!plain.iter().any(|t| t.contains("corrections")));
    let sheet = texts(&scene("continue-sheet-corrected"));
    assert!(
        sheet
            .iter()
            .any(|t| t.ends_with("replacing your corrections to the transcript.")),
        "{sheet:?}"
    );
}

/// A call's recording in meeting `id`'s package, as the audio writer keeps
/// it: `seconds` of the microphone at 0.25 beside the other side at -0.5.
fn record_call(store: &MeetingStore, id: MeetingId, seconds: usize) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut wav = hound::WavWriter::create(store.audio_path(id), spec).unwrap();
    for _ in 0..16_000 * seconds {
        wav.write_sample(0.25_f32).unwrap();
        wav.write_sample(-0.5_f32).unwrap();
    }
    wav.finalize().unwrap();
}

/// Export Audio… in the open meeting's Export menu.
const EXPORT_AUDIO: &str = "export-item4";

#[test]
fn input_export_audio_mixes_the_recording_into_the_file_the_panel_names() {
    let mut app = app_prepared(None, |store| record_call(store, id(PLANNING), 3));
    let package = app.store.audio_path(id(PLANNING));
    let recorded = fs::read(&package).unwrap();
    open(&mut app, PLANNING);

    click(&mut app.rt, "export-button");
    click(&mut app.rt, EXPORT_AUDIO);
    let (kind, options) = app.rt.file_dialog().expect("a Save dialog");
    assert_eq!(kind, FileDialogKind::Save);
    assert_eq!(
        options.file_name.as_deref(),
        Some("Planning 2026-11-02.m4a"),
        "M4A first"
    );
    assert_eq!(
        options.filters,
        [
            ("MPEG-4 audio".to_string(), vec!["m4a".to_string()]),
            ("WAV audio".to_string(), vec!["wav".to_string()]),
        ]
    );
    // Named .wav, it exports WAV.
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("Planning.wav");
    app.rt.resolve_file_dialog(Some(file.clone())).unwrap();
    until(&mut app.rt, "the export to end", |rt| {
        text_of(rt, keys::AUDIO_EXPORT_STATE).is_some_and(|s| !s.starts_with("Exporting"))
    });
    assert_eq!(
        text_of(&app.rt, keys::AUDIO_EXPORT_STATE).as_deref(),
        Some("Audio exported · Planning.wav")
    );

    let mut wav = hound::WavReader::open(&file).unwrap();
    assert_eq!((wav.spec().channels, wav.spec().sample_rate), (1, 16_000));
    let samples: Vec<i16> = wav.samples::<i16>().map(Result::unwrap).collect();
    assert_eq!(samples.len(), 3 * 16_000, "every frame");
    assert!(
        samples.iter().all(|&s| s == -8_192),
        "both tracks summed: 0.25 - 0.5"
    );
    assert_eq!(
        fs::read(&package).unwrap(),
        recorded,
        "the package is only read"
    );

    click(&mut app.rt, keys::AUDIO_EXPORT_DISMISS);
    assert!(app.rt.find(keys::AUDIO_EXPORT).is_none());
}

#[test]
fn input_cancel_stops_an_audio_export_and_leaves_no_file() {
    // Long enough that Cancel lands while it runs.
    let mut app = app_prepared(None, |store| record_call(store, id(PLANNING), 600));
    open(&mut app, PLANNING);
    click(&mut app.rt, "export-button");
    click(&mut app.rt, EXPORT_AUDIO);
    let out = tempfile::tempdir().unwrap();
    app.rt
        .resolve_file_dialog(Some(out.path().join("Planning.wav")))
        .unwrap();
    app.rt.frame(FRAME);
    assert!(
        text_of(&app.rt, keys::AUDIO_EXPORT_STATE)
            .is_some_and(|s| s.starts_with("Exporting audio")),
        "{:?}",
        text_of(&app.rt, keys::AUDIO_EXPORT_STATE)
    );
    // Another meeting's export waits for it.
    let reason = |rt: &Runtime<Ui>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("export-audio-why"))
            .and_then(|e| e.help)
    };
    click(&mut app.rt, "export-button");
    assert_eq!(
        reason(&app.rt).as_deref(),
        Some("Another recording is being exported.")
    );
    press(&mut app.rt, Key::Escape);

    click(&mut app.rt, keys::AUDIO_EXPORT_CANCEL);
    until(&mut app.rt, "the export to stop", |rt| {
        rt.find(keys::AUDIO_EXPORT).is_none()
    });
    assert!(
        fs::read_dir(out.path()).unwrap().next().is_none(),
        "nothing written"
    );
}

#[test]
fn export_audio_is_greyed_out_with_the_reason_as_its_tooltip() {
    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    // Planning has no recording; the live transcript's final pass is still
    // to run.
    let mut app = app_prepared(Some(session), |store| record_call(store, id(LIVE), 1));
    let tooltip = |app: &mut App| {
        click(&mut app.rt, "export-button");
        let (x, y) = app.rt.find(EXPORT_AUDIO).unwrap();
        app.rt.pointer_move(x, y);
        for _ in 0..120 {
            app.rt.frame(FRAME);
        }
        let shown = app.rt.help_tooltip().map(|(text, _)| text.to_string());
        // Greyed out: choosing it opens no panel.
        click(&mut app.rt, EXPORT_AUDIO);
        assert!(app.rt.file_dialog().is_none());
        press(&mut app.rt, Key::Escape);
        shown
    };

    open(&mut app, PLANNING);
    assert_eq!(tooltip(&mut app).as_deref(), Some("It has no recording."));

    open(&mut app, LIVE);
    assert_eq!(
        tooltip(&mut app).as_deref(),
        Some("Its final transcript is still being made. Export its audio once it is done.")
    );

    // Continued: it records again.
    publisher.publish(SessionSnapshot {
        meeting: Some(id(LIVE)),
        phase: Phase::Recording,
        ..SessionSnapshot::default()
    });
    settle(&mut app.rt);
    if app.rt.state.page != Page::Meeting(id(LIVE)) {
        open(&mut app, LIVE);
    }
    assert_eq!(
        tooltip(&mut app).as_deref(),
        Some("It is recording. Export its audio once it stops.")
    );
}

#[test]
fn saved_meeting_details_popover_edits_and_is_disabled_on_read_only_meetings() {
    use attune_core::store::MeetingDetails;
    let mut app = app();

    // Attune meeting: open Details popover, edit Title/Location/Context, save.
    open(&mut app, PLANNING);
    assert!(app.rt.find(keys::DETAILS_BUTTON).is_some());
    click(&mut app.rt, keys::DETAILS_BUTTON);
    assert!(
        app.rt
            .find(&format!("{}-content", keys::DETAILS_POPOVER))
            .is_some()
    );
    assert!(app.rt.find(keys::DETAILS_TITLE).is_some());
    assert!(app.rt.find(keys::DETAILS_LOCATION).is_some());
    assert!(app.rt.find(keys::DETAILS_CONTEXT).is_some());

    let replace = |rt: &mut Runtime<Ui>, key: &str, text: &str| {
        click(rt, key);
        rt.key(KeyEvent {
            key: Key::Command('a'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        settle(rt);
        press(rt, Key::Backspace);
        type_text(rt, text);
    };

    replace(&mut app.rt, keys::DETAILS_TITLE, "Q4 Planning");
    replace(&mut app.rt, keys::DETAILS_LOCATION, "Room 4B");
    replace(&mut app.rt, keys::DETAILS_CONTEXT, "Budget review");
    click(&mut app.rt, keys::DETAILS_SAVE);

    let expected = MeetingDetails::new("Q4 Planning", "Room 4B", "Budget review");
    until(&mut app.rt, "details saved in library", |rt| {
        rt.state
            .meeting()
            .and_then(|page| page.saved())
            .is_some_and(|m| m.details() == expected)
    });
    assert_eq!(
        text_of(&app.rt, keys::MEETING_TITLE).as_deref(),
        Some("Q4 Planning")
    );
    assert_eq!(
        app.store.read(id(PLANNING)).unwrap().unwrap().details(),
        expected
    );

    // Read-only meeting: Details button is disabled and never opens the popover.
    open(&mut app, LAUNCH);
    let elements = app.rt.elements();
    let button = common::keyed(&elements, keys::DETAILS_BUTTON)[0];
    assert_eq!(button.help.as_deref(), Some("Read only"));
    assert!(!button.focusable, "read-only meeting disables Details");
    click(&mut app.rt, keys::DETAILS_BUTTON);
    assert!(
        app.rt
            .find(&format!("{}-content", keys::DETAILS_POPOVER))
            .is_none()
    );
    app.rt.state.open_saved_details();
    settle(&mut app.rt);
    assert!(
        app.rt
            .find(&format!("{}-content", keys::DETAILS_POPOVER))
            .is_none()
    );
}
