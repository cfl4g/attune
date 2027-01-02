//! A saved meeting's Outcomes and Summary tabs: element trees of the
//! scenes (what the synthesis wrote, the speakers' names in place of the
//! model's references, a time jumping to the transcript), the tabs before
//! the outcomes are written and after they failed, and Generate summary on
//! a real library thread and synthesis; an old Swift meeting with what the
//! Swift app wrote, its beam, its cleaned transcript and Generate summary.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use attune_agents::{BuiltInModel, ModelServer, ServerSettings, Synthesis};
use attune_app::offscreen;
use attune_app::scenes;
use attune_app::screen::{SIZE, Tab, Ui, keys};
use attune_core::clock;
use attune_core::date::Day;
use attune_core::library::{Library, Roots};
use attune_core::outcomes::{
    Brief, Due, Made, MeetingOutcomes, OutcomeKind, Progress, SectionBody, SummaryFormat,
    SummaryVersion, Written,
};
use attune_core::session::SessionSnapshot;
use attune_core::store::{self, MeetingStore};
use attune_core::transcript::{MeetingId, PassageId};
use common::{FRAME, click, scene, settle, text_of, texts, with_poll};
use rune::{Key, KeyEvent, Runtime, TextEdit};
use uuid::Uuid;

fn row(id: PassageId) -> String {
    format!("passage-{id}")
}

#[test]
fn outcomes_tab_lists_each_kind_with_names_owners_and_times() {
    let mut rt = scene("meeting-outcomes");
    assert_eq!(rt.state.saved_tab(), Tab::Outcomes);
    let shown = texts(&rt);
    for group in ["ACTION ITEMS", "DECISIONS", "OPEN QUESTIONS", "RISKS"] {
        assert!(shown.iter().any(|t| t == group), "{group} in {shown:?}");
    }
    assert_eq!(
        text_of(&rt, "outcome-title-0").as_deref(),
        Some("Take over the vendor contract")
    );
    assert_eq!(
        text_of(&rt, "outcome-detail-0").as_deref(),
        Some("Speaker 3 · before the March renewal"),
        "the owner's reference reads as the voice, the due date as said"
    );
    assert_eq!(text_of(&rt, "outcome-detail-1").as_deref(), Some("Grace"));
    assert!(
        rt.find("outcome-detail-2").is_none(),
        "a decision has no owner"
    );

    // A time jumps to the passage it came from.
    let target = rt.state.meeting().unwrap().saved().unwrap().passages()[30].id;
    let shown = |rt: &Runtime<Ui>| common::visible_rows_in(rt, keys::MEETING_TRANSCRIPT);
    assert!(
        !shown(&rt).contains(&row(target)),
        "the page opens at the top"
    );
    click(&mut rt, "outcome-at-1-0");
    assert!(shown(&rt).contains(&row(target)), "{:?}", shown(&rt));
}

#[test]
fn summary_tab_shows_the_types_sections_then_the_outcomes_they_list() {
    let rt = scene("meeting-summary");
    let titles: Vec<String> = (0..5)
        .filter_map(|n| text_of(&rt, &format!("summary-title-{n}")))
        .collect();
    assert_eq!(
        titles,
        [
            "Overview",
            "Key takeaways",
            "Decisions",
            "Action items",
            "Open questions"
        ]
    );
    assert!(
        text_of(&rt, "summary-line-0-0")
            .unwrap()
            .starts_with("Speaker 1 and Grace went through the quarter")
    );
    let shown = texts(&rt);
    for line in [
        "The budget is split into smaller pieces [00:12]",
        "Hire two engineers this quarter",
        "Take over the vendor contract — Speaker 3 · before the March renewal",
        "When can finance join the offsite planning?",
    ] {
        assert!(shown.iter().any(|t| t == line), "{line} in {shown:?}");
    }
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../attune-core/tests/fixtures/attune")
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

/// "Planning", final, and an untitled meeting still on its live transcript.
const PLANNING: &str = "0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a";
const LIVE: &str = "7d4b2a90-6e1c-4f3d-8a5b-9c0d1e2f3a4b";

fn id(text: &str) -> MeetingId {
    MeetingId(Uuid::parse_str(text).unwrap())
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

#[test]
fn outcomes_tab_says_they_are_coming_or_why_they_failed_and_tries_again() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let failed = MeetingOutcomes {
        summaries: Vec::new(),
        brief: Brief::default(),
        progress: Progress::Failed {
            reason: "llama-server exited".into(),
        },
    };
    store.save_outcomes(id(PLANNING), &failed).unwrap();
    let pending = MeetingOutcomes {
        summaries: Vec::new(),
        brief: Brief::default(),
        progress: Progress::Pending,
    };
    store.save_outcomes(id(LIVE), &pending).unwrap();
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    // A model that is not downloaded: Try again fails with that reason.
    let models = dir.path().join("Models");
    let server = Arc::new(ModelServer::new(ServerSettings::new(
        PathBuf::from("/nonexistent/llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: models.clone(),
        }),
        models.join("llama-server.log"),
    )));
    let synthesis = Synthesis::spawn(
        server,
        BuiltInModel::Gemma4E4B,
        store.clone(),
        attune_core::clock::system(),
    )
    .unwrap();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_library(library)
        .with_synthesis(synthesis);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });

    click(&mut rt, &format!("recent-{LIVE}"));
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(&mut rt);
    click(&mut rt, Tab::Outcomes.key());
    assert_eq!(rt.state.saved_tab(), Tab::Outcomes);
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Writing the outcomes and summary")
    );
    assert!(
        rt.find(keys::GENERATE).is_none(),
        "not while they are written"
    );

    click(&mut rt, &format!("recent-{PLANNING}"));
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("The outcomes could not be written")
    );
    assert_eq!(
        text_of(&rt, "map-notice-detail").as_deref(),
        Some("llama-server exited.")
    );
    // The Summary tab says the same, and offers to try again.
    click(&mut rt, Tab::Summary.key());
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("The outcomes could not be written")
    );
    assert!(
        texts(&rt).iter().any(|t| t == "Try again"),
        "Try again under the failure: {:?}",
        texts(&rt)
    );

    click(&mut rt, keys::GENERATE);
    let reason = || match store::read_outcomes(&store.folder(id(PLANNING))) {
        Some(MeetingOutcomes {
            progress: Progress::Failed { reason },
            ..
        }) => reason,
        _ => String::new(),
    };
    for _ in 0..2_000 {
        if reason().starts_with("Download Attune Gemma 4 E4B v2") {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        reason().starts_with("Download Attune Gemma 4 E4B v2"),
        "ran again: {}",
        reason()
    );
}

#[test]
fn a_long_meetings_outcomes_show_how_far_they_are_and_what_is_missing_with_try_again() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let writing = MeetingOutcomes {
        summaries: Vec::new(),
        brief: Brief::default(),
        progress: Progress::Writing {
            parts_read: 1,
            parts: 3,
        },
    };
    store.save_outcomes(id(LIVE), &writing).unwrap();
    let missing = "The model could not read the meeting from 01:10:00 to 02:20:00 (llama-server exited), so the outcomes and the summary leave that out.";
    let written = MeetingOutcomes {
        summaries: Vec::new(),
        brief: Brief::default(),
        progress: Progress::Written(Written {
            missing: Some(missing.into()),
            ..Written::default()
        }),
    };
    store.save_outcomes(id(PLANNING), &written).unwrap();
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    // A model that is not downloaded: Try again fails with that reason.
    let models = dir.path().join("Models");
    let server = Arc::new(ModelServer::new(ServerSettings::new(
        PathBuf::from("/nonexistent/llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: models.clone(),
        }),
        models.join("llama-server.log"),
    )));
    let synthesis = Synthesis::spawn(
        server,
        BuiltInModel::Gemma4E4B,
        store.clone(),
        attune_core::clock::system(),
    )
    .unwrap();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_library(library)
        .with_synthesis(synthesis);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });

    click(&mut rt, &format!("recent-{LIVE}"));
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(&mut rt);
    click(&mut rt, Tab::Outcomes.key());
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Writing the outcomes and summary")
    );
    assert_eq!(
        text_of(&rt, "map-notice-detail").as_deref(),
        Some("1 of 3 parts read")
    );
    assert!(
        rt.find(keys::GENERATE).is_none(),
        "not while they are written"
    );

    click(&mut rt, &format!("recent-{PLANNING}"));
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Part of this meeting is missing")
    );
    assert_eq!(text_of(&rt, "map-notice-detail").as_deref(), Some(missing));
    assert!(texts(&rt).iter().any(|t| t == "Try again"));
    // What the parts that were read found shows under it.
    assert!(texts(&rt).iter().any(|t| t == "No outcomes found"));
    click(&mut rt, keys::GENERATE);
    let reason = || match store::read_outcomes(&store.folder(id(PLANNING))) {
        Some(MeetingOutcomes {
            progress: Progress::Failed { reason },
            ..
        }) => reason,
        _ => String::new(),
    };
    for _ in 0..2_000 {
        if reason().starts_with("Download Attune Gemma 4 E4B v2") {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        reason().starts_with("Download Attune Gemma 4 E4B v2"),
        "ran again: {}",
        reason()
    );
}

/// The tooltip of the element keyed `key`.
fn help_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.help)
}

#[test]
fn outcome_edits_go_to_disk_and_back_and_copy_takes_them() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_library(library);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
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
    let saved = || store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    let written = || match saved().progress {
        Progress::Written(written) => written,
        other => panic!("{other:?}"),
    };

    // The action item's box marks it done.
    assert_eq!(
        help_of(&rt, "outcome-done-0").as_deref(),
        Some("Mark as done")
    );
    click(&mut rt, "outcome-done-0");
    until(&mut rt, "the done mark, saved and read", |rt| {
        help_of(rt, "outcome-done-0").as_deref() == Some("Mark as not done")
    });
    assert!(written().outcomes[0].done);

    // Edit… shows the title in a field; Save keeps what was typed.
    click(&mut rt, "outcome-more-1");
    click(&mut rt, "outcome-menu-1-item0");
    assert_eq!(
        rt.state.outcome_text.text, "Open the café next month",
        "the title as shown"
    );
    rt.state.outcome_text = rune::TextEdit::new("Open the café on the 1st");
    click(&mut rt, keys::OUTCOME_SAVE);
    until(&mut rt, "the new title", |rt| {
        text_of(rt, "outcome-title-1").as_deref() == Some("Open the café on the 1st")
    });
    assert!(rt.find(keys::OUTCOME_FIELD).is_none());
    let decision = written().outcomes[1].clone();
    assert_eq!(
        decision.suggested_title.as_deref(),
        Some("Open the café next month")
    );

    // Remove: gone from the tab and its count, kept on disk as removed.
    assert_eq!(text_of(&rt, "tab-outcomes-count").as_deref(), Some("3"));
    // An open question's menu: Edit…, Make action item…, Remove.
    click(&mut rt, "outcome-more-2");
    click(&mut rt, "outcome-menu-2-item2");
    until(&mut rt, "the outcome removed", |rt| {
        rt.find("outcome-title-2").is_none()
    });
    assert_eq!(text_of(&rt, "tab-outcomes-count").as_deref(), Some("2"));
    assert!(written().outcomes[2].removed);

    // Copy: the outcomes as the person left them, as Markdown and HTML.
    click(&mut rt, keys::COPY_OUTCOMES);
    let copied = clipboard.content().unwrap();
    assert_eq!(
        copied.text(),
        "**Planning — 2026-11-02**\n\nAction items\n- [x] Draft the café opening budget — Speaker 2 (before the supplier call)\n\nDecisions\n- Open the café on the 1st [00:00:00]\n"
    );
    let html = copied.html().unwrap();
    assert!(
        html.contains(
            "<li>☑ Draft the café opening budget — Speaker 2 (before the supplier call)</li>"
        ),
        "{html}"
    );
    assert!(!html.contains("supplier do we call"), "{html}");
}

const SWIFT_PRICING: &str = "Pricing call 04.11.2026 14.00";
const PRICING: &str = "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";

#[test]
fn swift_meeting_shows_what_the_swift_app_wrote_and_generates_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    let package = dir.path().join("Sessions").join(SWIFT_PRICING);
    fs::create_dir_all(&package).unwrap();
    let session = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../attune-core/tests/fixtures/swift")
        .join(SWIFT_PRICING)
        .join("session.json");
    fs::copy(&session, package.join("session.json")).unwrap();
    let before = fs::read(package.join("session.json")).unwrap();
    let store = MeetingStore::new(&meetings);
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: Some(dir.path().join("Sessions")),
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let models = dir.path().join("Models");
    let server = Arc::new(ModelServer::new(ServerSettings::new(
        PathBuf::from("/nonexistent/llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: models.clone(),
        }),
        models.join("llama-server.log"),
    )));
    let synthesis = Synthesis::spawn(
        server,
        BuiltInModel::Gemma4E4B,
        store.clone(),
        attune_core::clock::system(),
    )
    .unwrap();
    let rescan = library.clone();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_library(library)
        .with_synthesis(synthesis);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });
    click(&mut rt, &format!("recent-{PRICING}"));
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    settle(&mut rt);

    // The beam with each voice's share and talk; no chips.
    assert_eq!(text_of(&rt, "beam-name-0").as_deref(), Some("Ada"));
    assert_eq!(text_of(&rt, "beam-share-0").as_deref(), Some("50%"));
    assert_eq!(text_of(&rt, "beam-talk-0").as_deref(), Some("<1 min"));
    assert_eq!(text_of(&rt, "beam-name-1").as_deref(), Some("Grace"));
    assert!(
        rt.find("voice-0").is_none(),
        "a Swift meeting's voices have no menu"
    );

    // The transcript reads without fillers and repeats until the raw words
    // are asked for.
    let first = rt.state.meeting().unwrap().saved().unwrap().passages()[0].id;
    let words = |rt: &Runtime<Ui>| text_of(rt, &format!("text-{first}"));
    assert_eq!(
        words(&rt).as_deref(),
        Some("So the price is nine thousand a year.")
    );
    click(&mut rt, "more-button");
    click(&mut rt, &format!("{}-item0", keys::MORE));
    assert_eq!(
        words(&rt).as_deref(),
        Some("Um, so the the price is nine thousand a year.")
    );

    // The tabs count the Swift app's follow-up items and no alerts; the
    // summary opens first and there is no separate Loops tab on saved meetings.
    assert_eq!(rt.state.saved_tab(), Tab::Summary);
    assert_eq!(text_of(&rt, "tab-outcomes-count").as_deref(), Some("3"));
    assert!(rt.find("tab-loops").is_none());
    assert!(rt.find("tab-alerts-count").is_none());
    assert_eq!(text_of(&rt, "summary-title-1").as_deref(), Some("Overview"));
    assert_eq!(
        text_of(&rt, "summary-line-1-0").as_deref(),
        Some("Ada and Lin went through the price with Grace.")
    );
    // Its outcomes show what the person did in the Swift app: the action
    // item done, the removed risk left out. Undoing the done mark is saved
    // beside the meetings, never in the Swift package.
    click(&mut rt, Tab::Outcomes.key());
    assert_eq!(
        text_of(&rt, "outcome-title-0").as_deref(),
        Some("Send Grace the contract")
    );
    assert_eq!(
        help_of(&rt, "outcome-done-0").as_deref(),
        Some("Mark as not done")
    );
    assert!(!texts(&rt).iter().any(|t| t == "Removed by the person"));
    click(&mut rt, "outcome-done-0");
    until(&mut rt, "the edit, saved beside the meetings", |rt| {
        help_of(rt, "outcome-done-0").as_deref() == Some("Mark as done")
    });
    let beside = store::read_outcomes(&store.folder(id(PRICING))).unwrap();
    assert_eq!(beside.brief.swift_package, Some(package.clone()));
    assert_eq!(fs::read(package.join("session.json")).unwrap(), before);

    click(&mut rt, Tab::Map.key());
    assert_eq!(text_of(&rt, "topic-label-0").as_deref(), Some("Pricing"));

    // Generate summary writes Attune's own, beside the meetings, never
    // into the Swift package: here the model is missing, and it says so.
    click(&mut rt, Tab::Summary.key());
    click(&mut rt, keys::GENERATE);
    let reason = || match store::read_outcomes(&store.folder(id(PRICING))) {
        Some(MeetingOutcomes {
            progress: Progress::Failed { reason },
            ..
        }) => reason,
        _ => String::new(),
    };
    for _ in 0..2_000 {
        if !reason().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        reason().starts_with("Download Attune Gemma 4 E4B v2"),
        "{}",
        reason()
    );
    // The library reads it at its next scan.
    rescan.refresh();
    until(&mut rt, "the failure, shown", |rt| {
        text_of(rt, "map-notice-detail")
            .is_some_and(|d| d.starts_with("Download Attune Gemma 4 E4B v2"))
    });
    assert_eq!(fs::read(package.join("session.json")).unwrap(), before);
    assert_eq!(fs::read_dir(&package).unwrap().count(), 1);
    assert!(rt.find(keys::GENERATE).is_some(), "it can be asked again");
}

/// The planning fixture, copied, on a real library thread: the window as
/// `extra` makes it, the meeting open with its side panel on `tab`.
fn open_planning(
    tab: Tab,
    extra: impl FnOnce(Ui, &Path) -> Ui,
) -> (tempfile::TempDir, MeetingStore, Runtime<Ui>) {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    copy_folder(&fixtures(), &meetings);
    let store = MeetingStore::new(&meetings);
    // It rescans often, as the app's does, so what the synthesis writes
    // shows.
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: None,
        },
        Duration::from_millis(100),
        clock::system(),
    )
    .unwrap();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_library(library);
    let ui = extra(ui, dir.path());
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
    click(&mut rt, tab.key());
    (dir, store, rt)
}

fn return_key(rt: &mut Runtime<Ui>) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods::default(),
    });
    settle(rt);
}

fn written_in(store: &MeetingStore) -> Written {
    match store::read_outcomes(&store.folder(id(PLANNING)))
        .unwrap()
        .progress
    {
        Progress::Written(written) => written,
        other => panic!("{other:?}"),
    }
}

#[test]
fn outcome_fields_set_title_owner_due_and_kind_and_make_a_question_an_action_item() {
    let (_dir, store, mut rt) = open_planning(Tab::Outcomes, |ui, _| ui);

    // Edit…: the fields as the card shows them, the due date as said.
    click(&mut rt, "outcome-more-0");
    click(&mut rt, "outcome-menu-0-item0");
    assert_eq!(rt.state.outcome_text.text, "Draft the café opening budget");
    assert_eq!(rt.state.outcome_owner.text, "Speaker 2");
    assert_eq!(rt.state.outcome_due.text, "before the supplier call");
    assert_eq!(
        text_of(&rt, keys::OUTCOME_DUE_HINT).as_deref(),
        Some("As said in the meeting; it names no date")
    );
    // Only the title changed: the owner stays the voice, the due date the
    // words, though the fields showed a name.
    rt.state.outcome_text = TextEdit::new("Draft the opening budget");
    click(&mut rt, keys::OUTCOME_SAVE);
    until(&mut rt, "the new title", |rt| {
        text_of(rt, "outcome-title-0").as_deref() == Some("Draft the opening budget")
    });
    let item = written_in(&store).outcomes[0].clone();
    assert_eq!(item.owner.as_deref(), Some("{P2}"));
    assert_eq!(item.due, Some(Due::Said("before the supplier call".into())));

    // Words that name no date are refused, and nothing is saved.
    click(&mut rt, "outcome-more-0");
    click(&mut rt, "outcome-menu-0-item0");
    rt.state.outcome_due = TextEdit::new("soonish");
    rt.invalidate();
    settle(&mut rt);
    assert!(
        text_of(&rt, keys::OUTCOME_DUE_HINT)
            .unwrap()
            .starts_with("Not a date"),
    );
    click(&mut rt, keys::OUTCOME_SAVE);
    assert!(rt.find(keys::OUTCOME_FIELD).is_some(), "the fields stay");
    assert_eq!(written_in(&store).outcomes[0], item);
    // A date typed plainly, spelled out, and an owner.
    rt.state.outcome_due = TextEdit::new("14 Nov 2026");
    rt.state.outcome_owner = TextEdit::new("Ada");
    rt.invalidate();
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, keys::OUTCOME_DUE_HINT).as_deref(),
        Some("Saturday 14 November 2026")
    );
    click(&mut rt, keys::OUTCOME_SAVE);
    until(&mut rt, "the owner and the date", |rt| {
        text_of(rt, "outcome-detail-0").as_deref() == Some("Ada · Due Sat 14 Nov")
    });
    let item = written_in(&store).outcomes[0].clone();
    assert_eq!(item.owner.as_deref(), Some("Ada"));
    assert_eq!(
        item.due,
        Some(Due::On(Day::from_civil(2026, 11, 14).unwrap()))
    );

    // Make action item… on the open question: its fields, kind set.
    assert!(texts(&rt).iter().any(|t| t == "OPEN QUESTIONS"));
    click(&mut rt, "outcome-more-2");
    click(&mut rt, "outcome-menu-2-item1");
    assert!(rt.find(keys::OUTCOME_OWNER).is_some(), "an action item's");
    rt.state.outcome_owner = TextEdit::new("Grace");
    // Return in the title's field saves, as Save does (this card's Save is
    // below the panel's fold).
    return_key(&mut rt);
    until(&mut rt, "the question among the action items", |rt| {
        !texts(rt).iter().any(|t| t == "OPEN QUESTIONS")
    });
    let made = written_in(&store).outcomes[2].clone();
    assert_eq!(made.kind, OutcomeKind::ActionItem);
    assert_eq!(made.suggested_kind, Some(OutcomeKind::OpenQuestion));
    assert_eq!(made.owner.as_deref(), Some("Grace"));
    assert_eq!(
        text_of(&rt, "outcome-title-1").as_deref(),
        Some("Which supplier do we call first?")
    );

    // The kind from its menu: the decision, now card 2, made a risk.
    click(&mut rt, "outcome-more-2");
    click(&mut rt, "outcome-menu-2-item0");
    click(&mut rt, "outcome-kind-button");
    click(&mut rt, "outcome-kind-item3");
    assert!(
        rt.find(keys::OUTCOME_OWNER).is_none(),
        "a risk has no owner"
    );
    return_key(&mut rt);
    until(&mut rt, "the risk", |rt| {
        texts(rt).iter().any(|t| t == "RISKS")
    });
    assert_eq!(written_in(&store).outcomes[1].kind, OutcomeKind::Risk);
}

#[test]
fn choosing_a_summary_format_writes_it_again_says_why_it_failed_and_is_remembered() {
    let settings = std::sync::Mutex::new(PathBuf::new());
    let (_dir, store, mut rt) = open_planning(Tab::Summary, |ui, dir| {
        // No model: a format the model writes fails, one it does not
        // write needs none.
        let models = dir.join("Models");
        let server = Arc::new(ModelServer::new(ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            Arc::new(attune_agents::Downloads {
                directory: models.clone(),
            }),
            models.join("llama-server.log"),
        )));
        let synthesis = Synthesis::spawn(
            server,
            BuiltInModel::Gemma4E4B,
            MeetingStore::new(dir.join("Meetings")),
            attune_core::clock::system(),
        )
        .unwrap();
        let path = dir.join("settings.json");
        *settings.lock().unwrap() = path.clone();
        ui.with_synthesis(synthesis).with_settings(path)
    });
    let settings = settings.into_inner().unwrap();
    let remembered = || {
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        json["summary_format"].as_str().map(str::to_string)
    };
    assert!(texts(&rt).iter().any(|t| t == "Standard"));
    assert_eq!(text_of(&rt, "summary-title-0").as_deref(), Some("Overview"));

    // Brief: the model cannot write it, so the summary there was stays,
    // saying why, in its own format.
    click(&mut rt, "summary-format-button");
    click(&mut rt, "summary-format-item1");
    until(&mut rt, "the failure", |rt| {
        text_of(rt, "map-notice-title").as_deref() == Some("The summary was not written again")
    });
    assert!(
        text_of(&rt, "map-notice-detail")
            .unwrap()
            .starts_with("The summary could not be written as Brief: "),
    );
    assert_eq!(text_of(&rt, "summary-title-0").as_deref(), Some("Overview"));
    assert!(texts(&rt).iter().any(|t| t == "Standard"));
    let saved = store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    assert_eq!(saved.brief.summary_format, SummaryFormat::Standard);
    // Still the person's choice for new meetings.
    assert_eq!(remembered().as_deref(), Some("brief"));
    assert_eq!(rt.state.next_setup().summary_format, SummaryFormat::Brief);

    // Decisions and actions: no model needed; the outcomes as they are.
    click(&mut rt, "summary-format-button");
    click(&mut rt, "summary-format-item3");
    until(&mut rt, "the decisions and actions", |rt| {
        text_of(rt, "summary-title-0").as_deref() == Some("Decisions")
    });
    assert!(!texts(&rt).iter().any(|t| t == "Overview"));
    assert!(rt.find("map-notice-title").is_none(), "the failure is gone");
    assert!(texts(&rt).iter().any(|t| t == "Decisions and actions"));
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t == "Draft the café opening budget — Speaker 2 · before the supplier call"),
        "{:?}",
        texts(&rt)
    );
    assert_eq!(remembered().as_deref(), Some("decisions-and-actions"));
    assert_eq!(written_in(&store).outcomes.len(), 3);

    // The next launch starts new meetings in it.
    let again = Ui::showing(SessionSnapshot::default()).with_settings(settings);
    assert_eq!(
        again.next_setup().summary_format,
        SummaryFormat::DecisionsAndActions
    );
}

fn press(rt: &mut Runtime<Ui>, key: Key, mods: rune::Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn type_text(rt: &mut Runtime<Ui>, text: &str) {
    press(rt, Key::Text(text.into()), rune::Mods::default());
}

/// ⌘A, then the words: the field's words replaced.
fn retype(rt: &mut Runtime<Ui>, text: &str) {
    let cmd = rune::Mods {
        cmd: true,
        ..Default::default()
    };
    press(rt, Key::Command('a'), cmd);
    type_text(rt, text);
}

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

fn summaries_in(store: &MeetingStore) -> Vec<SummaryVersion> {
    store::read_outcomes(&store.folder(id(PLANNING)))
        .unwrap()
        .summaries
}

/// Edits a section in place (Return saves, Escape keeps, a click away
/// saves), ⌘Z undoes, and History lists, shows and restores versions:
/// each change a new version on disk, nothing lost.
#[test]
fn summary_sections_edit_in_place_undo_and_restore_from_history() {
    let (_dir, store, mut rt) = open_planning(Tab::Summary, |ui, _| ui);
    // The old file's one summary is the first version: no history yet.
    assert_eq!(summaries_in(&store).len(), 1);
    assert!(rt.find(keys::SUMMARY_HISTORY).is_none());
    assert!(rt.find("summary-edit-0").is_some());
    assert!(
        rt.find("summary-edit-2").is_none(),
        "Decisions lists the outcomes, edited in their tab"
    );
    let overview = text_of(&rt, "summary-line-0-0").unwrap();
    assert_eq!(
        overview,
        "Speaker 1 and Speaker 2 planned the café opening for next month."
    );

    // The pencil: the words in a field, voices named; Return saves.
    click(&mut rt, "summary-edit-0");
    assert!(rt.find(keys::SUMMARY_FIELD).is_some());
    assert!(rt.state.summary_text.focused);
    assert_eq!(rt.state.summary_text.text, overview);
    assert!(rt.find("summary-line-0-0").is_none(), "in the words' place");
    retype(&mut rt, "Ada and Grace planned the opening for 4 December.");
    press(&mut rt, Key::Enter, rune::Mods::default());
    until(&mut rt, "the edit", |rt| {
        text_of(rt, "summary-line-0-0").as_deref()
            == Some("Ada and Grace planned the opening for 4 December.")
    });
    assert!(rt.find(keys::SUMMARY_FIELD).is_none(), "the field closed");
    let saved = summaries_in(&store);
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].made, Made::Written);
    assert_eq!(saved[1].made, Made::Edited);
    assert!(saved[1].at.is_some());
    assert_eq!(
        saved[1].sections[1..],
        saved[0].sections[1..],
        "the rest as it was"
    );
    assert!(rt.find(keys::SUMMARY_HISTORY).is_some());

    // Escape keeps the words; nothing saved.
    double_click(&mut rt, "summary-line-1-0");
    assert!(
        rt.find(keys::SUMMARY_FIELD).is_some(),
        "a double-click edits"
    );
    type_text(&mut rt, " Gone.");
    press(&mut rt, Key::Escape, rune::Mods::default());
    assert!(rt.find(keys::SUMMARY_FIELD).is_none());
    settle(&mut rt);
    assert_eq!(summaries_in(&store).len(), 2);

    // A click away saves.
    click(&mut rt, "summary-edit-1");
    retype(&mut rt, "- The supplier call moved to Wednesday");
    click(&mut rt, keys::MEETING_TITLE);
    until(&mut rt, "the second edit", |rt| {
        texts(rt)
            .iter()
            .any(|t| t == "The supplier call moved to Wednesday")
    });
    assert_eq!(summaries_in(&store).len(), 3);

    // ⌘Z outside the field: the version before made current again.
    press(
        &mut rt,
        Key::Command('z'),
        rune::Mods {
            cmd: true,
            ..Default::default()
        },
    );
    until(&mut rt, "the undo", |rt| {
        texts(rt)
            .iter()
            .any(|t| t == "Speaker 2 drafts the budget [00:05]")
    });
    let saved = summaries_in(&store);
    assert_eq!(saved.len(), 4, "the undone edit is kept");
    assert_eq!(saved[3].made, Made::Restored { from: 1 });
    assert_eq!(saved[3].sections, saved[1].sections);

    // History, newest first, the current one marked.
    click(&mut rt, keys::SUMMARY_HISTORY);
    let made: Vec<String> = (0..4)
        .rev()
        .filter_map(|n| text_of(&rt, &format!("summary-version-made-{n}")))
        .collect();
    let restored_from = format!(
        "Restored from {}",
        text_of(&rt, "summary-version-when-1").unwrap()
    );
    assert_eq!(
        made,
        [
            restored_from.as_str(),
            "Edited by hand",
            "Edited by hand",
            "Written as Standard"
        ]
    );
    assert_eq!(
        text_of(&rt, "summary-version-when-0").as_deref(),
        Some("Before versions were kept")
    );
    assert!(rt.find("summary-version-current-3").is_some());
    assert!(rt.find("summary-version-current-0").is_none());
    assert!(rt.find(keys::GENERATE).is_none(), "the list alone");

    // The first, shown; Restore makes it current as a fifth version.
    click(&mut rt, "summary-version-0");
    assert_eq!(
        text_of(&rt, "summary-line-0-0").as_deref(),
        Some(overview.as_str())
    );
    assert!(
        rt.find("summary-edit-0").is_none(),
        "an earlier one is not edited"
    );
    click(&mut rt, keys::SUMMARY_RESTORE);
    until(&mut rt, "the restore", |rt| {
        text_of(rt, "summary-line-0-0").as_deref() == Some(overview.as_str())
            && rt.find("summary-edit-0").is_some()
    });
    let saved = summaries_in(&store);
    assert_eq!(saved.len(), 5);
    assert_eq!(saved[4].made, Made::Restored { from: 0 });
    assert_eq!(saved[4].sections, saved[0].sections);
    assert_eq!(
        saved[1].sections[0].body,
        SectionBody::Written("Ada and Grace planned the opening for 4 December.".into())
    );
}

/// Writing again over a summary the person edited asks first, saying it is
/// kept; Cancel writes nothing, and Write Again keeps the edited version
/// though the model cannot write a new one.
#[test]
fn writing_again_over_an_edited_summary_asks_and_keeps_it() {
    let (_dir, store, mut rt) = open_planning(Tab::Summary, |ui, dir| {
        // No model: what is written again fails.
        let models = dir.join("Models");
        let server = Arc::new(ModelServer::new(ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            Arc::new(attune_agents::Downloads {
                directory: models.clone(),
            }),
            models.join("llama-server.log"),
        )));
        let synthesis = Synthesis::spawn(
            server,
            BuiltInModel::Gemma4E4B,
            MeetingStore::new(dir.join("Meetings")),
            clock::system(),
        )
        .unwrap();
        ui.with_synthesis(synthesis)
    });
    // Model-written: no question.
    click(&mut rt, "summary-format-button");
    click(&mut rt, "summary-format-item1");
    assert!(
        rt.find(&format!("{}-dialog", keys::SUMMARY_AGAIN_DIALOG))
            .is_none()
    );
    until(&mut rt, "the failure", |rt| {
        text_of(rt, "map-notice-title").as_deref() == Some("The summary was not written again")
    });

    click(&mut rt, "summary-edit-0");
    retype(&mut rt, "Ada and Grace planned the opening.");
    press(&mut rt, Key::Enter, rune::Mods::default());
    until(&mut rt, "the edit", |rt| {
        text_of(rt, "summary-line-0-0").as_deref() == Some("Ada and Grace planned the opening.")
    });
    let edited = summaries_in(&store);
    assert_eq!(edited.len(), 2);

    // Another format: asked, and Cancel writes nothing.
    click(&mut rt, "summary-format-button");
    click(&mut rt, "summary-format-item2");
    assert!(
        rt.find(&format!("{}-dialog", keys::SUMMARY_AGAIN_DIALOG))
            .is_some()
    );
    assert_eq!(
        text_of(&rt, "summary-again-detail").as_deref(),
        Some("The summary you changed is replaced by a new one and kept as an earlier version.")
    );
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t == "Write the summary as Detailed?")
    );
    click(&mut rt, keys::SUMMARY_AGAIN_CANCEL);
    assert!(
        rt.find(&format!("{}-dialog", keys::SUMMARY_AGAIN_DIALOG))
            .is_none()
    );
    settle(&mut rt);
    let saved = store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    assert_eq!(saved.brief.summary_format, SummaryFormat::Standard);

    // Generate summary: asked; Write Again writes the outcomes again (the
    // model is missing, so it fails), the edited summary kept.
    // Generate summary sits under the summary: scrolled into view.
    let (x, y) = rt.find("summary-title-0").unwrap();
    rt.wheel(x, y, -600.0);
    settle(&mut rt);
    click(&mut rt, keys::GENERATE);
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t == "Write the outcomes and summary again?")
    );
    click(&mut rt, keys::SUMMARY_AGAIN_CONFIRM);
    until(&mut rt, "the outcomes failed", |rt| {
        text_of(rt, "map-notice-title").as_deref() == Some("The outcomes could not be written")
    });
    let saved = store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    assert!(matches!(saved.progress, Progress::Failed { .. }));
    assert_eq!(saved.summaries, edited, "every version kept");
}

#[test]
fn export_outcomes_as_csv_saves_a_row_per_outcome_a_spreadsheet_reads() {
    let (dir, _store, mut rt) = open_planning(Tab::Outcomes, |ui, _| ui);
    click(&mut rt, "export-button");
    click(&mut rt, "export-item2");
    let (kind, options) = rt.file_dialog().expect("a Save dialog");
    assert_eq!(kind, rune::FileDialogKind::Save);
    assert_eq!(
        options.file_name.as_deref(),
        Some("Planning 2026-11-02 outcomes.csv")
    );
    let path = dir.path().join("outcomes.csv");
    rt.resolve_file_dialog(Some(path.clone())).unwrap();
    settle(&mut rt);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "\u{FEFF}\"Kind\",\"Title\",\"Owner\",\"Due\",\"Done\",\"Said at\"\r\n\
         \"Action item\",\"Draft the café opening budget\",\"Speaker 2\",\"before the supplier call\",\"no\",\"00:00:05\"\r\n\
         \"Decision\",\"Open the café next month\",\"\",\"\",\"\",\"00:00:00\"\r\n\
         \"Open question\",\"Which supplier do we call first?\",\"\",\"\",\"\",\"00:00:14\"\r\n"
    );
}

#[test]
fn summary_copy_menu_copies_summary_and_recap_for_current_and_earlier_versions() {
    let (_dir, _store, mut rt) = open_planning(Tab::Summary, |ui, _| ui);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    let label_of = |rt: &Runtime<Ui>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.label)
    };

    // Even without synthesis (no format menu) and with only one version (no
    // History button), the Summary tab bar shows Copy.
    assert!(rt.find("summary-format-button").is_none());
    assert!(rt.find(keys::SUMMARY_HISTORY).is_none());
    assert_eq!(
        label_of(&rt, "copy-summary-button").as_deref(),
        Some("Copy summary")
    );

    // Mark the action item done and remove the open question so both
    // Summary and Recap prove they reflect live outcomes.
    click(&mut rt, Tab::Outcomes.key());
    click(&mut rt, "outcome-done-0");
    until(&mut rt, "the action item done", |rt| {
        help_of(rt, "outcome-done-0").as_deref() == Some("Mark as not done")
    });
    click(&mut rt, "outcome-more-2");
    click(&mut rt, "outcome-menu-2-item2");
    until(&mut rt, "the open question removed", |rt| {
        rt.find("outcome-title-2").is_none()
    });
    click(&mut rt, Tab::Summary.key());

    // Copy -> Summary (text and HTML flavours), with "Copied" feedback.
    click(&mut rt, "copy-summary-button");
    assert!(rt.find(&format!("{}-item0", keys::COPY_SUMMARY)).is_some());
    assert!(rt.find(&format!("{}-item1", keys::COPY_SUMMARY)).is_some());
    assert!(texts(&rt).iter().any(|t| t == "Summary"));
    assert!(texts(&rt).iter().any(|t| t == "Recap"));
    click(&mut rt, &format!("{}-item0", keys::COPY_SUMMARY));
    assert_eq!(
        label_of(&rt, "copy-summary-button").as_deref(),
        Some("Copied")
    );
    let copied = clipboard.content().expect("summary on clipboard");
    assert_eq!(
        copied.text(),
        "# Planning — 2026-11-02\n\n\
         ## Overview\n\n\
         Speaker 1 and Speaker 2 planned the café opening for next month.\n\n\
         ## Key takeaways\n\n\
         - Speaker 2 drafts the budget [00:05]\n\
         - The supplier call is on Tuesday [00:14]\n\n\
         ## Decisions\n\n\
         - Open the café next month [00:00:00]\n\n\
         ## Action items\n\n\
         - [x] Draft the café opening budget — Speaker 2 (before the supplier call)\n"
    );
    let html = copied.html().expect("summary HTML flavour");
    assert_eq!(
        html,
        "<h2>Planning — 2026-11-02</h2>\
         <h3>Overview</h3><p>Speaker 1 and Speaker 2 planned the café opening for next month.</p>\
         <h3>Key takeaways</h3><ul><li>Speaker 2 drafts the budget [00:05]</li><li>The supplier call is on Tuesday [00:14]</li></ul>\
         <h3>Decisions</h3><ul><li>Open the café next month [00:00:00]</li></ul>\
         <h3>Action items</h3><ul><li>☑ Draft the café opening budget — Speaker 2 (before the supplier call)</li></ul>"
    );
    assert!(
        !html.contains("Which supplier"),
        "removed outcome stays out: {html}"
    );

    // Copy -> Recap (text and HTML flavours).
    click(&mut rt, "copy-summary-button");
    click(&mut rt, &format!("{}-item1", keys::COPY_SUMMARY));
    let recap = clipboard.content().expect("recap on clipboard");
    assert_eq!(
        recap.text(),
        "# Planning — 2026-11-02\n\n\
         ## Summary\n\n\
         Speaker 1 and Speaker 2 planned the café opening for next month.\n\n\
         ## Action items\n\n\
         - [x] Draft the café opening budget — Speaker 2 (before the supplier call)\n\n\
         ## Decisions\n\n\
         - Open the café next month [00:00:00]\n"
    );
    let recap_html = recap.html().expect("recap HTML flavour");
    assert_eq!(
        recap_html,
        "<h2>Planning — 2026-11-02</h2>\
         <h3>Summary</h3><p>Speaker 1 and Speaker 2 planned the café opening for next month.</p>\
         <h3>Action items</h3><ul><li>☑ Draft the café opening budget — Speaker 2 (before the supplier call)</li></ul>\
         <h3>Decisions</h3><ul><li>Open the café next month [00:00:00]</li></ul>"
    );

    // Edit the current summary, then open version 0 from History: its Copy
    // menu copies version 0 itself, not the edited current version.
    click(&mut rt, "summary-edit-0");
    retype(&mut rt, "Edited overview for version one.");
    press(&mut rt, Key::Enter, rune::Mods::default());
    until(&mut rt, "the edited summary", |rt| {
        text_of(rt, "summary-line-0-0").as_deref() == Some("Edited overview for version one.")
    });

    click(&mut rt, keys::SUMMARY_HISTORY);
    click(&mut rt, "summary-version-0");
    assert_eq!(
        label_of(&rt, "copy-summary-button").as_deref(),
        Some("Copy summary"),
        "switching to an earlier version resets Copied feedback"
    );

    click(&mut rt, "copy-summary-button");
    click(&mut rt, &format!("{}-item0", keys::COPY_SUMMARY));
    assert_eq!(
        label_of(&rt, "copy-summary-button").as_deref(),
        Some("Copied")
    );
    let old_summary = clipboard.content().expect("old summary on clipboard");
    assert!(
        old_summary
            .text()
            .contains("Speaker 1 and Speaker 2 planned the café opening for next month."),
        "{}",
        old_summary.text()
    );
    assert!(
        !old_summary.text().contains("Edited overview"),
        "{}",
        old_summary.text()
    );
    assert!(
        old_summary
            .html()
            .unwrap()
            .contains("<p>Speaker 1 and Speaker 2 planned the café opening for next month.</p>")
    );

    click(&mut rt, "copy-summary-button");
    click(&mut rt, &format!("{}-item1", keys::COPY_SUMMARY));
    let old_recap = clipboard.content().expect("old recap on clipboard");
    assert!(
        old_recap.text().contains(
            "## Summary\n\nSpeaker 1 and Speaker 2 planned the café opening for next month."
        ),
        "{}",
        old_recap.text()
    );
    assert!(
        !old_recap.text().contains("Edited overview"),
        "{}",
        old_recap.text()
    );
}

#[test]
fn new_controls_scenes_show_what_they_say() {
    let rt = scene("reminders-sent");
    assert_eq!(
        text_of(&rt, "outcome-detail-0").as_deref(),
        Some("Speaker 3 · by Friday (Fri 13 Nov) · In Reminders")
    );
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Sent to Reminders")
    );
    let rt = scene("outcome-make-action");
    assert_eq!(
        text_of(&rt, keys::OUTCOME_DUE_HINT).as_deref(),
        Some("Friday 13 November 2026")
    );
    let rt = scene("summary-rewriting");
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Writing the summary as Brief")
    );
    let rt = scene("reminders-refused");
    assert!(rt.find(keys::REMINDER_SETTINGS).is_some());
    let rt = scene("reminders-again");
    assert!(rt.find(keys::REMINDER_AGAIN).is_some());
    let rt = scene("carried-over-edit");
    assert_eq!(rt.state.outcome_due.text, "by Tuesday");
    assert_eq!(
        text_of(&rt, keys::OUTCOME_DUE_HINT).as_deref(),
        Some("As said in the meeting: Tuesday 10 November 2026")
    );
}

#[test]
fn custom_summary_format_runs_reruns_when_edited_survives_deletion_and_picks_before_generate() {
    use attune_app::summary_formats::SummaryFormats;
    use attune_core::summary_formats::{CustomSummaryFormat, IncludedOutcomes, SummaryLength};

    let custom_id = "8a1c3e5f-2b4d-4f6a-9c8e-1d2f3a4b5c6d".to_string();
    let v1 = CustomSummaryFormat::new(
        custom_id.clone(),
        "Actions only",
        SummaryLength::Standard,
        "",
        Vec::new(),
        IncludedOutcomes {
            action_items: true,
            ..IncludedOutcomes::default()
        },
    );
    let formats = SummaryFormats::new(vec![v1.clone()]);
    let formats_for_ui = formats.clone();
    let settings = std::sync::Mutex::new(PathBuf::new());
    let (_dir, store, mut rt) = open_planning(Tab::Summary, move |ui, dir| {
        let models = dir.join("Models");
        let server = Arc::new(ModelServer::new(ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            Arc::new(attune_agents::Downloads {
                directory: models.clone(),
            }),
            models.join("llama-server.log"),
        )));
        let synthesis = Synthesis::spawn(
            server,
            BuiltInModel::Gemma4E4B,
            MeetingStore::new(dir.join("Meetings")),
            attune_core::clock::system(),
        )
        .unwrap();
        let path = dir.join("settings.json");
        *settings.lock().unwrap() = path.clone();
        ui.with_synthesis(synthesis)
            .with_summary_formats(formats_for_ui.clone())
            .with_settings(path)
    });

    // Pick custom outcomes-only format (item5: 4 built-ins, separator, custom).
    click(&mut rt, "summary-format-button");
    click(&mut rt, "summary-format-item5");
    until(&mut rt, "custom format written", |rt| {
        text_of(rt, "summary-title-0").as_deref() == Some("Action items")
    });
    assert!(rt.find("summary-title-1").is_none());
    assert!(texts(&rt).iter().any(|t| t == "Actions only"));

    // Edit the custom format (same ID, now includes Decisions + Action items),
    // poll so the UI refreshes, and re-pick it: value changed, so it rewrites.
    let v2 = CustomSummaryFormat::new(
        custom_id.clone(),
        "Decisions and actions custom",
        SummaryLength::Standard,
        "",
        Vec::new(),
        IncludedOutcomes {
            decisions: true,
            action_items: true,
            ..IncludedOutcomes::default()
        },
    );
    formats.set(vec![v2.clone()]);
    settle(&mut rt);
    click(&mut rt, "summary-format-button");
    click(&mut rt, "summary-format-item5");
    until(&mut rt, "edited custom format rewritten", |rt| {
        text_of(rt, "summary-title-0").as_deref() == Some("Decisions")
            && text_of(rt, "summary-title-1").as_deref() == Some("Action items")
    });
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t == "Decisions and actions custom")
    );

    // Delete the custom format from SummaryFormats: the saved meeting keeps
    // its snapshot name and version history intact.
    formats.set(Vec::new());
    settle(&mut rt);
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t == "Decisions and actions custom")
    );
    let saved = store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    assert_eq!(saved.summary_format(), SummaryFormat::Custom(v2.clone()));

    // On an unsummarized meeting (no outcomes.json), the Summary tab shows the
    // format picker beside Generate summary and passes the chosen format into
    // the generated brief.
    let v3 = CustomSummaryFormat::new(
        "7b2d4f6a-9c1e-4a3b-8d5f-0e1a2b3c4d5e".into(),
        "Board recap",
        SummaryLength::Brief,
        "Short recap.",
        Vec::new(),
        IncludedOutcomes {
            decisions: true,
            ..IncludedOutcomes::default()
        },
    );
    formats.set(vec![v3.clone()]);
    fs::remove_file(store.folder(id(PLANNING)).join(store::OUTCOMES)).unwrap();
    until(&mut rt, "unsummarized meeting shown", |rt| {
        texts(rt).iter().any(|t| t == "No summary yet")
    });
    assert!(rt.find("summary-format-button").is_some());
    assert!(rt.find(keys::GENERATE).is_some());
    click(&mut rt, "summary-format-button");
    click(&mut rt, "summary-format-item5");
    assert!(texts(&rt).iter().any(|t| t == "Board recap"));
    click(&mut rt, keys::GENERATE);
    until(&mut rt, "brief written with custom format", |_| {
        store::read_outcomes(&store.folder(id(PLANNING)))
            .is_some_and(|o| o.brief.summary_format == SummaryFormat::Custom(v3.clone()))
    });
}

#[test]
fn saved_meeting_type_picker_switches_type_asks_over_edited_summary_and_hides_when_ineligible() {
    use attune_app::meeting_types::MeetingTypes;
    use attune_core::meeting_types::MeetingType;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Ineligible meetings do not show the type picker:
    // 1. Swift meetings (read-only origin)
    let swift_rt = scene("swift-meeting");
    assert!(
        swift_rt.find("meeting-type-button").is_none(),
        "Swift meeting must not show saved meeting type picker"
    );
    // 2. Summary currently being rewritten
    let rewriting_rt = scene("summary-rewriting");
    assert!(
        rewriting_rt.find("meeting-type-button").is_none(),
        "meeting with running summary rewrite must not show type picker"
    );
    // 3. Outcomes currently being written
    let writing_rt = scene("long-outcomes-writing");
    assert!(
        writing_rt.find("meeting-type-button").is_none(),
        "meeting with running outcomes synthesis must not show type picker"
    );

    // Eligible Attune meeting: picker appears in both Summary and Outcomes
    // headers, includes Edit Meeting Types…, switches without dialog on an
    // unedited summary, and asks for confirmation over a user-edited summary.
    let opened_types = Arc::new(AtomicBool::new(false));
    let opened_flag = Arc::clone(&opened_types);
    let custom_type = MeetingType::new(
        "custom-board".into(),
        "Board review",
        Vec::new(),
        Vec::new(),
        vec!["Numbers".into()],
    );
    let types = MeetingTypes::new(vec![custom_type.clone()]);
    let types_for_ui = types.clone();
    let (_dir, store, mut rt) = open_planning(Tab::Summary, move |ui, dir| {
        let models = dir.join("Models");
        let server = Arc::new(ModelServer::new(ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            Arc::new(attune_agents::Downloads {
                directory: models.clone(),
            }),
            models.join("llama-server.log"),
        )));
        let synthesis = Synthesis::spawn(
            server,
            BuiltInModel::Gemma4E4B,
            MeetingStore::new(dir.join("Meetings")),
            clock::system(),
        )
        .unwrap();
        ui.with_synthesis(synthesis)
            .with_meeting_types(types_for_ui.clone())
            .with_types_window(move || opened_flag.store(true, Ordering::SeqCst))
    });

    // Visible in both Summary and Outcomes headers.
    assert!(rt.find("meeting-type-button").is_some());
    click(&mut rt, Tab::Outcomes.key());
    assert!(rt.find("meeting-type-button").is_some());

    // Edit Meeting Types… sits at the bottom of the menu (7 built-ins, sep, 1 custom, sep, Edit = item 10).
    click(&mut rt, "meeting-type-button");
    click(&mut rt, "meeting-type-item10");
    assert!(
        opened_types.load(Ordering::SeqCst),
        "Edit Meeting Types… opens the Meeting Types window"
    );

    // Edit the summary by hand, then try switching type to Interview (item 4):
    // must open confirmation dialog; Cancel leaves brief unchanged.
    click(&mut rt, Tab::Summary.key());
    click(&mut rt, "summary-edit-0");
    retype(&mut rt, "Hand-edited summary.");
    press(&mut rt, Key::Enter, rune::Mods::default());
    until(&mut rt, "edited summary saved", |rt| {
        text_of(rt, "summary-line-0-0").as_deref() == Some("Hand-edited summary.")
    });
    let before = store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    assert_eq!(before.summaries.len(), 2);

    click(&mut rt, "meeting-type-button");
    click(&mut rt, "meeting-type-item4");
    assert!(
        rt.find(&format!("{}-dialog", keys::SUMMARY_AGAIN_DIALOG))
            .is_some(),
        "switching type over edited summary asks for confirmation"
    );
    assert!(
        texts(&rt)
            .iter()
            .any(|t| t == "Switch meeting type to Interview?")
    );
    click(&mut rt, keys::SUMMARY_AGAIN_CANCEL);
    assert!(
        rt.find(&format!("{}-dialog", keys::SUMMARY_AGAIN_DIALOG))
            .is_none()
    );
    let after_cancel = store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    assert_eq!(after_cancel.brief.meeting_type, MeetingType::general());

    // Confirm switching type: triggers generate_with_type (fails because model
    // is absent, recording Interview in brief and keeping both summary versions).
    click(&mut rt, "meeting-type-button");
    click(&mut rt, "meeting-type-item4");
    click(&mut rt, keys::SUMMARY_AGAIN_CONFIRM);
    until(&mut rt, "brief updated to Interview", |_| {
        store::read_outcomes(&store.folder(id(PLANNING))).is_some_and(|o| {
            o.brief.meeting_type.id == "interview" && matches!(o.progress, Progress::Failed { .. })
        })
    });
    let after_confirm = store::read_outcomes(&store.folder(id(PLANNING))).unwrap();
    assert_eq!(after_confirm.brief.meeting_type.id, "interview");
    assert_eq!(
        after_confirm.summaries, before.summaries,
        "edited summary kept in History"
    );

    // Failed meeting still shows type picker and switches directly without
    // dialog (since progress is Failed, not Written).
    until(&mut rt, "failed view settled", |rt| {
        text_of(rt, "map-notice-title").as_deref() == Some("The outcomes could not be written")
            && rt.find("meeting-type-button").is_some()
    });
    click(&mut rt, "meeting-type-button");
    click(&mut rt, "meeting-type-item8"); // custom Board review
    assert!(
        rt.find(&format!("{}-dialog", keys::SUMMARY_AGAIN_DIALOG))
            .is_none()
    );
    until(&mut rt, "brief updated to custom type", |_| {
        store::read_outcomes(&store.folder(id(PLANNING)))
            .is_some_and(|o| o.brief.meeting_type == custom_type)
    });
}

#[test]
fn saved_meeting_type_picker_marks_waiting_while_worker_busy_and_clears_when_done_or_stopped() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    struct Release(Option<mpsc::Sender<()>>);
    impl Drop for Release {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                tx.send(()).ok();
            }
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let block_next = Arc::new(AtomicBool::new(true));
    let block_flag = Arc::clone(&block_next);
    let holder: Arc<Mutex<Option<Synthesis>>> = Arc::new(Mutex::new(None));
    let holder_for_setup = Arc::clone(&holder);

    let (_dir, store, mut rt) = open_planning(Tab::Summary, move |ui, dir| {
        let models = dir.join("Models");
        let server = Arc::new(ModelServer::new(ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            Arc::new(attune_agents::Downloads {
                directory: models.clone(),
            }),
            models.join("llama-server.log"),
        )));
        let synthesis = Synthesis::spawn(
            server,
            BuiltInModel::Gemma4E4B,
            MeetingStore::new(dir.join("Meetings")),
            clock::system(),
        )
        .unwrap()
        .with_missing_model(move |_| {
            if block_flag.swap(false, Ordering::SeqCst) {
                started_tx.send(()).ok();
                release_rx.lock().unwrap().recv().ok();
            }
        });
        *holder_for_setup.lock().unwrap() = Some(synthesis.clone());
        ui.with_synthesis(synthesis)
    });
    let synthesis = holder.lock().unwrap().clone().unwrap();
    let mut release = Release(Some(release_tx));

    // Create a second meeting to occupy the synthesis worker thread.
    let busy_id = MeetingId::new();
    let claim = store
        .create(
            busy_id,
            attune_core::date::Timestamp::from_unix(1_762_610_500),
            attune_core::language::Language::English,
        )
        .unwrap();
    let mut doc = claim.read().unwrap().unwrap();
    doc.stage = attune_core::store::Stage::Final;
    claim
        .save(
            &mut doc,
            attune_core::date::Timestamp::from_unix(1_762_610_550),
        )
        .unwrap();
    synthesis.mapped(busy_id, attune_core::outcomes::Brief::default());
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker started busy meeting");

    // Pick Interview on PLANNING while the worker is busy on busy_id.
    assert!(rt.find("meeting-type-button").is_some());
    click(&mut rt, "meeting-type-button");
    click(&mut rt, "meeting-type-item4");

    // Immediately hidden and showing the Pending waiting state, even while
    // outcomes.json on disk is still Written.
    assert!(
        matches!(
            store::read_outcomes(&store.folder(id(PLANNING)))
                .unwrap()
                .progress,
            Progress::Written(_)
        ),
        "PLANNING should still be Written on disk while busy_id holds the worker"
    );
    assert!(
        rt.find("meeting-type-button").is_none(),
        "type picker must hide immediately while queued"
    );
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Writing the outcomes and summary"),
        "waiting state must match Pending immediately"
    );
    // Switching to Outcomes tab also shows the waiting state and hides the picker.
    click(&mut rt, Tab::Outcomes.key());
    assert!(rt.find("meeting-type-button").is_none());
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Writing the outcomes and summary")
    );

    // Test the dropped-job path: start stopping synthesis while busy_id still
    // holds the worker so cancel is set before busy_id returns, then unblock
    // busy_id so the worker exits and drops PLANNING's queued job without
    // starting it. The waiting mark must clear and PLANNING stays Written.
    assert!(synthesis.is_waiting(id(PLANNING)));
    let synthesis_for_stop = synthesis.clone();
    let stopper = std::thread::spawn(move || synthesis_for_stop.stop());
    std::thread::sleep(Duration::from_millis(50));
    drop(release.0.take());
    stopper.join().unwrap();
    assert!(
        !synthesis.is_waiting(id(PLANNING)),
        "stopping synthesis must drop queued jobs and clear waiting mark"
    );
    assert!(
        matches!(
            store::read_outcomes(&store.folder(id(PLANNING)))
                .unwrap()
                .progress,
            Progress::Written(_)
        ),
        "dropped job must not have transitioned PLANNING to Pending"
    );
    until(&mut rt, "waiting mark cleared after synthesis stop", |rt| {
        rt.find("meeting-type-button").is_some()
    });
}

#[test]
fn saved_meeting_type_picker_clears_waiting_mark_after_queued_job_runs_and_fails() {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    struct Release(Option<mpsc::Sender<()>>);
    impl Drop for Release {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                tx.send(()).ok();
            }
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let block_next = Arc::new(AtomicBool::new(true));
    let block_flag = Arc::clone(&block_next);
    let holder: Arc<Mutex<Option<Synthesis>>> = Arc::new(Mutex::new(None));
    let holder_for_setup = Arc::clone(&holder);

    // Block the worker on busy_id via a one-shot BlockingModelStore so
    // PLANNING's type switch stays queued until released, then fails cleanly
    // (no model installed) and clears the waiting mark.
    let (_dir, store, mut rt) = open_planning(Tab::Summary, move |ui, dir| {
        let models = dir.join("Models");
        let server = Arc::new(ModelServer::new(ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            Arc::new(BlockingModelStore {
                dir: models.clone(),
                block_first: block_flag,
                started: started_tx,
                release: release_rx,
            }),
            models.join("llama-server.log"),
        )));
        let synthesis = Synthesis::spawn(
            server,
            BuiltInModel::Gemma4E4B,
            MeetingStore::new(dir.join("Meetings")),
            clock::system(),
        )
        .unwrap();
        *holder_for_setup.lock().unwrap() = Some(synthesis.clone());
        ui.with_synthesis(synthesis)
    });
    let synthesis = holder.lock().unwrap().clone().unwrap();
    let mut release = Release(Some(release_tx));

    let busy_id = MeetingId::new();
    let claim = store
        .create(
            busy_id,
            attune_core::date::Timestamp::from_unix(1_762_610_500),
            attune_core::language::Language::English,
        )
        .unwrap();
    let mut doc = claim.read().unwrap().unwrap();
    doc.stage = attune_core::store::Stage::Final;
    claim
        .save(
            &mut doc,
            attune_core::date::Timestamp::from_unix(1_762_610_550),
        )
        .unwrap();
    synthesis.mapped(busy_id, attune_core::outcomes::Brief::default());
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker started busy meeting");

    // Pick Interview on PLANNING while busy_id holds the worker.
    click(&mut rt, "meeting-type-button");
    click(&mut rt, "meeting-type-item4");
    assert!(rt.find("meeting-type-button").is_none());
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("Writing the outcomes and summary")
    );

    // Release busy_id so PLANNING's queued job runs and fails (no model),
    // clearing the waiting mark so the type picker returns.
    drop(release.0.take());
    until(&mut rt, "PLANNING ran, failed, and restored picker", |rt| {
        store::read_outcomes(&store.folder(id(PLANNING))).is_some_and(|o| {
            o.brief.meeting_type.id == "interview" && matches!(o.progress, Progress::Failed { .. })
        }) && !synthesis.is_waiting(id(PLANNING))
            && text_of(rt, "map-notice-title").as_deref()
                == Some("The outcomes could not be written")
            && rt.find("meeting-type-button").is_some()
    });
}

struct BlockingModelStore {
    dir: PathBuf,
    block_first: Arc<std::sync::atomic::AtomicBool>,
    started: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl attune_agents::ModelStore for BlockingModelStore {
    fn installed(&self, _model: attune_agents::ServedModel) -> Option<attune_agents::ModelFiles> {
        if self
            .block_first
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.started.send(()).ok();
            self.release.lock().unwrap().recv().ok();
        }
        None
    }

    fn download(
        &self,
        model: attune_agents::ServedModel,
    ) -> Result<attune_agents::ModelFiles, attune_agents::ModelError> {
        let _ = &self.dir;
        Err(attune_agents::ModelError::NotInstalled(model))
    }
}
