//! The mini window: what it shows of the meeting the session records, its
//! Stop, Open Attune, note field and activity popover, and the main
//! window's ways to open and close it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use attune_agents::MapSnapshot;
use attune_app::meters::Meters;
use attune_app::mini::{self, MiniUi, keys};
use attune_app::offscreen;
use attune_app::scenes;
use attune_app::screen::{self, SIZE, Ui};
use attune_core::clock;
use attune_core::date::Timestamp;
use attune_core::finish;
use attune_core::language::Language;
use attune_core::library::{Library, Roots};
use attune_core::notes::Note;
use attune_core::publish::Publisher as Feed;
use attune_core::session::{Command, Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::transcript::MeetingId;
use rune::{Key, KeyEvent, Mods, Runtime};

fn settle(rt: &mut Runtime<MiniUi>) {
    for _ in 0..30 {
        rt.frame(common::FRAME);
    }
}

fn text(rt: &Runtime<MiniUi>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .and_then(|e| e.text)
}

fn press(rt: &mut Runtime<MiniUi>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn key(rt: &mut Runtime<MiniUi>, key: Key, cmd: bool) {
    rt.key(KeyEvent {
        key,
        mods: Mods {
            cmd,
            ..Mods::default()
        },
    });
    settle(rt);
}

/// The mini window in a runtime, with its poll and keys.
fn runtime(ui: MiniUi) -> Runtime<MiniUi> {
    let mut rt = offscreen::runtime_of(ui, mini::view, mini::SIZE, true);
    rt.poll = mini::spec().poll;
    rt.on_key = mini::spec().on_key;
    settle(&mut rt);
    rt
}

/// The mini window of a detached session publishing through `publisher`,
/// counting its Open Attune presses.
fn mini_window(
    publisher: &Publisher,
) -> (
    Runtime<MiniUi>,
    Rc<Cell<u32>>,
    std::sync::mpsc::Receiver<Command>,
) {
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let expanded = Rc::new(Cell::new(0));
    let count = expanded.clone();
    let meters = Meters::new();
    meters.show_seconds(75);
    let ui = MiniUi::new(session, meters, move || count.set(count.get() + 1));
    (runtime(ui), expanded, commands)
}

/// The lines shown, top to bottom.
fn lines(rt: &Runtime<MiniUi>) -> Vec<String> {
    (0..)
        .map_while(|i| text(rt, &keys::line(i)))
        .collect::<Vec<_>>()
}

#[test]
fn mini_window_shows_the_clock_and_the_last_three_passages_by_speaker() {
    let publisher = Publisher::new();
    let snapshot = scenes::recording(8);
    let passages = snapshot.passages.clone();
    publisher.publish(snapshot);
    let (rt, _, _) = mini_window(&publisher);

    assert_eq!(text(&rt, keys::TITLE).as_deref(), Some("Untitled meeting"));
    assert_eq!(text(&rt, keys::CLOCK).as_deref(), Some("00:01:15"));
    let shown = lines(&rt);
    assert_eq!(shown.len(), 3, "{shown:?}");
    for (line, passage) in shown.iter().zip(&passages[passages.len() - 3..]) {
        // The speaker's name, then the passage's last words, cut at a word
        // with "…" before them when long.
        let name = passage.speaker.map(|s| s.to_string()).unwrap();
        let words = line
            .strip_prefix(&format!("{name} "))
            .unwrap_or_else(|| panic!("{line:?} does not start with its speaker {name:?}"));
        let tail = words.trim_start_matches('…');
        assert!(
            passage.text().ends_with(tail) && tail.len() > 20,
            "{line:?} is not the end of {:?}",
            passage.text()
        );
    }
    let latest = rt.find(&keys::line(2)).unwrap();
    let oldest = rt.find(&keys::line(0)).unwrap();
    assert!(
        oldest.1 < latest.1,
        "oldest first, the latest at the bottom"
    );
    assert!(rt.find(keys::STOP).is_some(), "Stop while it records");
}

#[test]
fn mini_window_follows_the_session_and_sends_stop() {
    let publisher = Publisher::new();
    publisher.publish(SessionSnapshot {
        phase: Phase::Recording,
        ..scenes::recording(0)
    });
    let (mut rt, expanded, commands) = mini_window(&publisher);
    assert_eq!(
        text(&rt, keys::EMPTY).as_deref(),
        Some("Listening for speech…"),
        "no words yet"
    );

    press(&mut rt, keys::STOP);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Stop)
    );

    // The session saved the meeting: no clock, Stop or note field; the
    // last words stay.
    publisher.publish(SessionSnapshot {
        phase: Phase::Saved,
        ..scenes::recording(2)
    });
    settle(&mut rt);
    assert!(rt.find(keys::STOP).is_none(), "nothing to stop");
    assert!(rt.find(keys::CLOCK).is_none());
    assert!(
        rt.find(keys::NOTE).is_none(),
        "notes are typed while it runs"
    );
    assert_eq!(
        lines(&rt).len(),
        2,
        "fewer than three passages: all of them"
    );

    press(&mut rt, keys::EXPAND);
    assert_eq!(expanded.get(), 1, "Open Attune shows the main window");
}

/// A meetings folder with the package of a meeting being recorded, and the
/// library thread reading it.
struct Recorded {
    _dir: tempfile::TempDir,
    store: MeetingStore,
    library: Library,
    id: MeetingId,
    _held: store::Claim,
}

fn recorded() -> Recorded {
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
    Recorded {
        _dir: dir,
        store,
        library,
        id,
        _held: held,
    }
}

/// Runs frames until `done`, as the library thread works alongside.
fn until(rt: &mut Runtime<MiniUi>, what: &str, done: impl Fn(&Runtime<MiniUi>) -> bool) {
    for _ in 0..5_000 {
        if done(rt) {
            return;
        }
        rt.frame(common::FRAME);
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("waited for {what}");
}

#[test]
fn mini_window_note_field_keeps_a_note_with_the_meeting_at_the_latest_words() {
    let meeting = recorded();
    let publisher = Publisher::new();
    let snapshot = SessionSnapshot {
        meeting: Some(meeting.id),
        ..scenes::recording(4)
    };
    let latest_words = snapshot.passages.last().unwrap().end;
    publisher.publish(snapshot);
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let ui = MiniUi::new(session, Meters::new(), || {}).with_library(meeting.library.clone());
    let mut rt = runtime(ui);

    // ⌘N puts the caret in the field.
    assert!(!rt.state.note.focused);
    key(&mut rt, Key::Command('n'), true);
    assert!(rt.state.note.focused, "⌘N focuses the note field");
    key(
        &mut rt,
        Key::Text("Ask about the pilot price".into()),
        false,
    );
    key(&mut rt, Key::Enter, false);
    assert_eq!(
        rt.state.note.text, "",
        "the field empties for the next note"
    );
    until(&mut rt, "the note kept", |_| {
        !store::read_notes(&meeting.store.folder(meeting.id)).is_empty()
    });
    assert_eq!(
        store::read_notes(&meeting.store.folder(meeting.id)),
        [Note::new(Some(latest_words), "Ask about the pilot price").unwrap()]
    );

    // A blank note is no note.
    key(&mut rt, Key::Text("   ".into()), false);
    key(&mut rt, Key::Enter, false);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        store::read_notes(&meeting.store.folder(meeting.id)).len(),
        1
    );
}

/// The popover's rows: title and state.
fn job_rows(rt: &Runtime<MiniUi>) -> Vec<(String, String)> {
    (0..)
        .map_while(|i| {
            Some((
                text(rt, &format!("mini-job-title-{i}"))?,
                text(rt, &format!("mini-job-state-{i}"))?,
            ))
        })
        .collect()
}

#[test]
fn mini_window_activity_lists_the_meetings_work_as_it_goes() {
    let meeting = recorded();
    let publisher = Publisher::new();
    let recording = SessionSnapshot {
        meeting: Some(meeting.id),
        ..scenes::recording(4)
    };
    publisher.publish(recording.clone());
    let map = Feed::<MapSnapshot>::new();
    map.publish(MapSnapshot {
        meeting: Some(meeting.id),
        updating: true,
        ..MapSnapshot::default()
    });
    let final_pass = Feed::<finish::Progress>::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let ui = MiniUi::new(session, Meters::new(), || {})
        .with_library(meeting.library.clone())
        .with_final_pass(final_pass.clone())
        .with_live_map(map.clone());
    let mut rt = runtime(ui);

    assert!(job_rows(&rt).is_empty(), "the popover is closed");
    press(&mut rt, keys::ACTIVITY);
    assert_eq!(
        job_rows(&rt),
        [
            ("Live transcript".into(), "Listening".into()),
            ("Live Map".into(), "Updating…".into()),
        ]
    );
    map.publish(MapSnapshot {
        meeting: Some(meeting.id),
        failure: Some("The model stopped".into()),
        ..MapSnapshot::default()
    });
    settle(&mut rt);
    assert_eq!(
        job_rows(&rt)[1],
        ("Live Map".into(), "The model stopped".into())
    );

    // Saved: the final pass transcribes it.
    publisher.publish(SessionSnapshot {
        phase: Phase::Saved,
        ..recording
    });
    final_pass.publish(finish::Progress {
        working: Some((meeting.id, Some(42))),
        ..finish::Progress::default()
    });
    settle(&mut rt);
    assert_eq!(
        job_rows(&rt)[2],
        ("Final transcript".into(), "Transcribing · 42%".into())
    );

    // A press outside it (on its button too) closes it.
    press(&mut rt, keys::ACTIVITY);
    assert!(job_rows(&rt).is_empty());
}

#[test]
fn mini_window_shows_no_activity_before_a_meeting() {
    let rt = runtime(MiniUi::showing(SessionSnapshot::default(), Meters::new()));
    assert!(rt.find(keys::ACTIVITY).is_none());
    assert!(rt.find(keys::NOTE).is_none());
    assert_eq!(text(&rt, keys::TITLE).as_deref(), Some("No meeting"));
}

/// The activity popover scales up from its button and fades in, on the
/// kit's own overlay motion; under Reduce Motion it does not scale.
#[test]
fn mini_window_activity_popover_scales_in_from_its_button() {
    for reduce in [false, true] {
        let mut rt = runtime(MiniUi::showing(scenes::recording(4), Meters::new()));
        rt.set_system_reduced_motion(reduce);
        settle(&mut rt);
        let (x, y) = rt.find(keys::ACTIVITY).expect("the activity button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(common::FRAME);
        rt.frame(common::FRAME);
        let scaling = rt.elements().iter().any(|e| e.scale < 0.999);
        assert_eq!(
            scaling, !reduce,
            "scaling in: {scaling}, Reduce Motion {reduce}"
        );
        settle(&mut rt);
        assert!(rt.elements().iter().all(|e| (e.scale - 1.0).abs() < 1e-3));
        assert!(
            rt.find(&format!("{}-popover-trigger", keys::ACTIVITY))
                .is_some()
        );
    }
}

/// The title bar's mini window button as it reads: on or off.
fn button_on(rt: &Runtime<Ui>) -> bool {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(screen::keys::MINI_WINDOW))
        .and_then(|e| e.expanded)
        .unwrap_or(false)
}

#[test]
fn title_bar_button_and_shortcut_open_and_close_the_mini_window() {
    let opened = Rc::new(Cell::new(0));
    let closed = Rc::new(Cell::new(0));
    let (opens, closes) = (opened.clone(), closed.clone());
    let ui = Ui::showing(scenes::recording(8)).with_mini_window(
        move || opens.set(opens.get() + 1),
        move || closes.set(closes.get() + 1),
    );
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));
    assert!(!button_on(&rt));
    common::click(&mut rt, screen::keys::MINI_WINDOW);
    assert_eq!(opened.get(), 1);
    assert!(button_on(&rt), "the button shows the mini window open");

    common::click(&mut rt, screen::keys::MINI_WINDOW);
    assert_eq!(closed.get(), 1, "pressed again, it closes it");
    assert!(!button_on(&rt));

    let shift_cmd_m = KeyEvent {
        key: Key::Command('m'),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    };
    rt.key(shift_cmd_m.clone());
    common::settle(&mut rt);
    assert_eq!(opened.get(), 2, "⇧⌘M");
    rt.key(shift_cmd_m);
    common::settle(&mut rt);
    assert_eq!(closed.get(), 2, "⇧⌘M again");
}

#[test]
fn main_window_coming_back_closes_the_mini_window() {
    let closed = Rc::new(Cell::new(0));
    let closes = closed.clone();
    let ui = Ui::showing(scenes::recording(8))
        .with_mini_window(|| {}, move || closes.set(closes.get() + 1));
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));
    // What `App::on_focus` calls as the window gains or loses focus.
    let focus = |rt: &mut Runtime<Ui>, focused: bool| {
        rt.update_if(|ui, tx| {
            screen::on_focus(ui, focused, tx);
            true
        });
        common::settle(rt);
    };
    focus(&mut rt, true);
    assert_eq!(
        closed.get(),
        0,
        "focus with the mini window shut closes nothing"
    );

    common::click(&mut rt, screen::keys::MINI_WINDOW);
    // The window minimises as the mini window opens, then comes back from
    // the Dock.
    focus(&mut rt, false);
    assert_eq!(closed.get(), 0, "minimised, the mini window stays");
    focus(&mut rt, true);
    assert_eq!(
        closed.get(),
        1,
        "back from the Dock, the mini window closes"
    );
    assert!(!button_on(&rt));
}

#[test]
fn mini_window_keeps_older_lines_steady_and_inside_bounds_as_live_passage_grows() {
    use attune_core::time::StreamTime;
    use attune_core::transcript::{Passage, PassageId, SpeakerId, TurnId};

    let make_passage = |id: u64, speaker: u32, final_text: &str, draft_text: &str| Passage {
        id: PassageId(TurnId(id)),
        turns: vec![TurnId(id)],
        speaker: Some(SpeakerId(speaker)),
        start: StreamTime::from_millis(id * 1000),
        end: StreamTime::from_millis((id + 1) * 1000),
        final_text: final_text.to_string(),
        draft_text: draft_text.to_string(),
    };

    let older_1 = make_passage(1, 0, "Yeah", "");
    let older_2 = make_passage(
        2,
        1,
        "We should bring this up, Thomas. So in the hallway, from the development staff meeting that I copied and pasted the notes from yesterday.",
        "",
    );
    let live_stages: &[(&str, &str)] = &[
        ("So, this is", "the"),
        (
            "So, this is the new approval rules on segregation of duties.",
            "So",
        ),
        (
            "So, this is the new approval rules on segregation of duties. So, I ask this group. Not that everybody's here, but in the group, and",
            "they",
        ),
        (
            "So, this is the new approval rules on segregation of duties. So, I ask this group. Not that everybody's here, but in the group, and they shouldn't be because all meetings are",
            "optional",
        ),
        (
            "So, this is the new approval rules on segregation of duties. So, I ask this group. Not that everybody's here, but in the group, and they shouldn't be because all meetings are optional, but has this had an",
            "impact",
        ),
        (
            "So, this is the new approval rules on segregation of duties. So, I ask this group. Not that everybody's here, but in the group, and they shouldn't be because all meetings are optional, but has this had an impact, these new approval rules",
            "",
        ),
    ];

    let publisher = Publisher::new();
    let base = scenes::recording(0);
    let mut rev = 1u64;
    let publish_stage = |final_text: &str, draft_text: &str, rev: &mut u64| {
        *rev += 1;
        publisher.publish(SessionSnapshot {
            transcript_revision: *rev,
            passages: vec![
                older_1.clone(),
                older_2.clone(),
                make_passage(3, 1, final_text, draft_text),
            ]
            .into(),
            ..base.clone()
        });
    };

    publish_stage(live_stages[0].0, live_stages[0].1, &mut rev);
    let (mut rt, _, _) = mini_window(&publisher);

    let rect = |rt: &Runtime<MiniUi>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .unwrap_or_else(|| panic!("missing {key}"))
            .rect
    };

    let container = rect(&rt, keys::LINES);
    let initial_y0 = rect(&rt, &keys::line(0))[1];
    let initial_y1 = rect(&rt, &keys::line(1))[1];
    let initial_y2 = rect(&rt, &keys::line(2))[1];

    for (stage, (final_text, draft_text)) in live_stages.iter().enumerate() {
        publish_stage(final_text, draft_text, &mut rev);
        settle(&mut rt);

        let r0 = rect(&rt, &keys::line(0));
        let r1 = rect(&rt, &keys::line(1));
        let r2 = rect(&rt, &keys::line(2));

        assert!(
            r0[1] >= container[1],
            "stage {stage}: oldest line clipped above top ({} < {})",
            r0[1],
            container[1]
        );
        assert!(
            r2[1] + r2[3] <= container[1] + container[3] + 1.0,
            "stage {stage}: latest line overflows bottom ({} > {})",
            r2[1] + r2[3],
            container[1] + container[3]
        );
        assert!(
            (r0[1] - initial_y0).abs() < 1.0
                && (r1[1] - initial_y1).abs() < 1.0
                && (r2[1] - initial_y2).abs() < 1.0,
            "stage {stage}: lines jumped vertically: y0={:.1} (was {:.1}), y1={:.1} (was {:.1}), y2={:.1} (was {:.1})",
            r0[1],
            initial_y0,
            r1[1],
            initial_y1,
            r2[1],
            initial_y2
        );
    }
}

#[test]
fn mini_window_shows_live_coach_cue_and_dismisses() {
    use attune_agents::CoachSnapshot;
    use attune_core::coach::{CoachCue, CueKind};
    use attune_core::time::StreamTime;

    let snapshot = scenes::recording(3);
    let meeting = snapshot.meeting;
    let mut ui = MiniUi::showing(snapshot, Meters::new());
    ui.show_coach(CoachSnapshot {
        revision: 1,
        meeting,
        cue: Some(CoachCue {
            kind: CueKind::Monologue,
            label: "2m straight — check in?".into(),
            detail: "You have been speaking continuously for 2 min.".into(),
            at: StreamTime::from_secs_f64(125.0),
        }),
    });
    let mut rt = runtime(ui);
    let label = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("mini-coach-label"))
        .and_then(|e| e.text);
    assert_eq!(label.as_deref(), Some("2m straight — check in?"));
    press(&mut rt, "mini-coach-dismiss");
    assert!(rt.find(keys::COACH).is_none());
}
