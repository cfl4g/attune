//! Scripted input on the headless runtime: click, type, scroll.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::time::Duration;

use std::sync::{Arc, Mutex};

use attune_app::capture::CaptureChoice;
use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::scenes::{four_voices, live, recording, replayed};
#[cfg(target_os = "macos")]
use attune_app::screen::MIN_SIZE;
use attune_app::screen::{Page, SIZE, Ui, keys};
use attune_audio::SystemAudio;
use attune_core::fake::synthetic_meeting;
use attune_core::language::Language;
use attune_core::session::{Command, Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::store::SpeakerEdit;
use attune_core::transcript::SpeakerId;
use common::{FRAME, click, scene, settle, text_of, visible_rows, with_poll};
use rune::{Key, KeyEvent, Mods};

#[test]
fn input_clicking_record_and_stop_sends_the_commands() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));

    // On the New meeting card, Record lives on the card (not duplicated in the title bar).
    assert!(rt.find(keys::RECORD).is_none());
    click(&mut rt, keys::SETUP_RECORD);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Start)
    );

    // The session answers by publishing; the screen follows on its next poll.
    publisher.publish(live());
    settle(&mut rt);
    assert_eq!(text_of(&rt, keys::PHASE).as_deref(), Some("Listening"));
    click(&mut rt, keys::STOP);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Stop)
    );
}

#[test]
fn input_typing_in_the_filter_narrows_the_transcript() {
    let mut ui = Ui::showing(replayed(&synthetic_meeting(12), true));
    let needle = "budget";
    let expected = ui
        .shown()
        .filter(|p| p.text().to_lowercase().contains(needle))
        .count();
    assert!(
        expected > 0 && expected < 12,
        "the fixture has some and not all: {expected}"
    );
    ui.probe = None;
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));

    // Search opens the field, focused, in the title bar.
    click(&mut rt, keys::SEARCH_TOGGLE);
    assert!(rt.state.filter.focused);
    rt.key(KeyEvent {
        key: Key::Text(needle.into()),
        mods: Default::default(),
    });
    settle(&mut rt);

    assert_eq!(rt.state.filter.text, needle);
    assert_eq!(
        text_of(&rt, keys::COUNT),
        Some(format!("{expected} of 12 passages"))
    );
    assert!(
        rt.state
            .shown()
            .all(|p| p.text().to_lowercase().contains(needle))
    );
}

#[test]
fn input_scrolling_up_reveals_earlier_passages() {
    let mut rt = common::scene("long");
    let at_end = visible_rows(&rt);
    let (x, y) = rt.find(keys::TRANSCRIPT).unwrap();
    for _ in 0..40 {
        rt.wheel(x, y, 120.0); // positive dy scrolls toward the top
        rt.frame(FRAME);
    }
    settle(&mut rt);
    let scrolled = visible_rows(&rt);
    assert!(!scrolled.is_empty());
    assert!(
        scrolled.iter().all(|key| !at_end.contains(key)),
        "after scrolling up, none of the last rows show: {scrolled:?} vs {at_end:?}"
    );
}

/// The newest passage's row key.
fn newest(rt: &rune::Runtime<Ui>) -> String {
    format!("passage-{}", rt.state.shown().last().unwrap().id)
}

#[test]
fn input_jump_to_latest_returns_to_the_live_words_and_follows_them() {
    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    publisher.publish(recording(300));
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));
    settle(&mut rt);
    assert!(
        visible_rows(&rt).contains(&newest(&rt)),
        "opens on the latest words"
    );
    assert!(rt.find(keys::JUMP).is_none());

    // The person scrolls up: the view stops following and offers the jump.
    let (x, y) = rt.find(keys::TRANSCRIPT).unwrap();
    for _ in 0..30 {
        rt.wheel(x, y, 120.0);
        rt.frame(FRAME);
    }
    settle(&mut rt);
    assert!(rt.find(keys::JUMP).is_some(), "Jump to latest shows");
    let reading = visible_rows(&rt);
    assert!(!reading.contains(&newest(&rt)));

    // New words arrive meanwhile; the reader's place holds.
    publisher.publish(recording(302));
    settle(&mut rt);
    assert_eq!(rt.state.snapshot.passages.len(), 302);
    assert_eq!(
        visible_rows(&rt).first(),
        reading.first(),
        "the place holds"
    );
    assert!(!visible_rows(&rt).contains(&newest(&rt)));

    click(&mut rt, keys::JUMP);
    settle(&mut rt);
    assert!(
        visible_rows(&rt).contains(&newest(&rt)),
        "back at the latest words"
    );
    assert!(rt.find(keys::JUMP).is_none(), "the jump leaves");
    assert!(!rt.state.is_away());

    // And it follows them again.
    publisher.publish(recording(304));
    settle(&mut rt);
    assert!(
        visible_rows(&rt).contains(&newest(&rt)),
        "following the new words"
    );
}

#[test]
fn input_jump_to_latest_shows_only_while_a_meeting_captures() {
    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    publisher.publish(recording(300));
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));
    settle(&mut rt);
    let (x, y) = rt.find(keys::TRANSCRIPT).unwrap();
    for _ in 0..30 {
        rt.wheel(x, y, 120.0);
        rt.frame(FRAME);
    }
    settle(&mut rt);
    assert!(rt.find(keys::JUMP).is_some());
    // Saved: the meeting no longer moves, so there is nothing to jump to.
    publisher.publish(SessionSnapshot {
        phase: Phase::Saved,
        ..recording(300)
    });
    settle(&mut rt);
    assert!(rt.state.is_away());
    assert!(rt.find(keys::JUMP).is_none());
}

#[test]
fn input_pause_and_resume_send_their_commands() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    publisher.publish(live());
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));
    click(&mut rt, keys::PAUSE);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Pause)
    );
    publisher.publish(SessionSnapshot {
        phase: Phase::Paused,
        ..live()
    });
    settle(&mut rt);
    click(&mut rt, keys::RESUME);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Resume)
    );
}

/// The summary on what-to-record's button: "EN · All apps".
fn source_summary(rt: &rune::Runtime<Ui>) -> String {
    let texts = common::texts(rt);
    texts
        .into_iter()
        .find(|t| t.starts_with("EN") || t.starts_with("DA"))
        .unwrap_or_else(|| panic!("no language summary on screen"))
}

fn key(rt: &mut rune::Runtime<Ui>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn cmd(shift: bool) -> Mods {
    Mods {
        cmd: true,
        shift,
        ..Mods::default()
    }
}

#[test]
fn input_choosing_a_language_sends_it_and_shows_as_badge_while_recording() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let ui = Ui::new(session, Meters::new()).offering(CaptureChoice::new(SystemAudio::AllApps));
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    // Between meetings, the title bar does not duplicate the card's controls.
    assert!(rt.find("source-button").is_none());

    click(&mut rt, &format!("{}/segment1", keys::SETUP_LANGUAGE));
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::SetLanguage(Language::Danish))
    );
    // The session answers by publishing.
    publisher.publish(SessionSnapshot {
        language: Language::Danish,
        ..SessionSnapshot::default()
    });
    settle(&mut rt);
    assert!(rt.find("source-button").is_none());

    // During a meeting the title bar shows a read-only badge with language and mode.
    publisher.publish(SessionSnapshot {
        language: Language::Danish,
        ..live()
    });
    settle(&mut rt);
    assert_eq!(source_summary(&rt), "DA · Call");
    click(&mut rt, "source-button");
    assert!(rt.find("source-item1").is_none(), "no menu while recording");
    assert!(commands.try_recv().is_err());

    // Once saved, the badge hides again.
    publisher.publish(SessionSnapshot {
        phase: Phase::Saved,
        language: Language::Danish,
        ..live()
    });
    settle(&mut rt);
    assert!(rt.find("source-button").is_none());
}

#[test]
fn input_choosing_what_else_to_record_keeps_it_for_the_next_meeting_only() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let saved = Arc::new(Mutex::new(Vec::new()));
    let choice = CaptureChoice::new(SystemAudio::AllApps).saving({
        let saved = saved.clone();
        move |chosen| saved.lock().unwrap().push(chosen)
    });
    let ui = Ui::new(session, Meters::new()).offering(choice.clone());
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));

    click(&mut rt, &format!("{}/segment1", keys::SETUP_SOURCE));
    // The engine factory reads it at the next Record; it is saved once, and
    // it is no command to the session.
    assert_eq!(choice.get(), SystemAudio::Off);
    assert_eq!(*saved.lock().unwrap(), vec![SystemAudio::Off]);
    assert!(commands.try_recv().is_err());

    click(&mut rt, &format!("{}/segment2", keys::SETUP_SOURCE));
    assert_eq!(choice.get(), SystemAudio::AllAppsOnly);

    click(&mut rt, &format!("{}/segment0", keys::SETUP_SOURCE));
    assert_eq!(choice.get(), SystemAudio::AllApps);
    assert_eq!(
        *saved.lock().unwrap(),
        vec![
            SystemAudio::Off,
            SystemAudio::AllAppsOnly,
            SystemAudio::AllApps
        ]
    );
}

#[test]
fn input_without_a_capture_choice_only_the_language_is_offered() {
    // Off macOS nothing records other apps, so the card offers only language.
    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));
    assert!(rt.find(keys::SETUP_LANGUAGE).is_some(), "the languages");
    assert!(
        rt.find(keys::SETUP_SOURCE).is_none(),
        "and no source toggle"
    );
    publisher.publish(live());
    settle(&mut rt);
    assert_eq!(source_summary(&rt), "EN");
}

#[test]
fn input_search_toggle_opens_the_field_and_closing_it_shows_every_passage() {
    let ui = Ui::showing(replayed(&synthetic_meeting(12), true));
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    assert!(rt.find(keys::FILTER).is_none(), "closed to begin with");

    click(&mut rt, keys::SEARCH_TOGGLE);
    assert!(rt.find(keys::FILTER).is_some());
    rt.key(KeyEvent {
        key: Key::Text("budget".into()),
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert_ne!(text_of(&rt, keys::COUNT).as_deref(), Some("12 passages"));

    click(&mut rt, keys::SEARCH_TOGGLE);
    assert!(rt.find(keys::FILTER).is_none());
    assert_eq!(text_of(&rt, keys::COUNT).as_deref(), Some("12 passages"));
}

#[test]
fn input_side_panel_toggle_shows_and_hides_the_panel() {
    let ui = Ui::showing(replayed(&synthetic_meeting(12), true));
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    assert!(rt.find(keys::SIDE_PANEL).is_none());
    let width = |rt: &rune::Runtime<Ui>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(keys::TRANSCRIPT))
            .map(|e| e.rect[2])
            .unwrap()
    };
    let full = width(&rt);

    click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    assert!(rt.find(keys::SIDE_PANEL).is_some());
    assert!(width(&rt) < full, "the transcript makes room for it");

    click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    assert!(rt.find(keys::SIDE_PANEL).is_none());
    assert!((width(&rt) - full).abs() < 0.5, "and takes it back");
}

#[test]
fn input_shortcuts_do_what_the_status_bar_says() {
    let mut ui = Ui::showing(replayed(&synthetic_meeting(12), true));
    ui.show_library(attune_app::scenes::library());
    ui.open_meeting(attune_app::scenes::meetings::PLANNING, None);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));

    // ⌘K: search across meetings.
    key(&mut rt, Key::Command('k'), cmd(false));
    assert!(rt.find(keys::SEARCH_FIELD).is_some());
    // ⇧⌘N: back to the meeting being recorded, or a new one.
    key(&mut rt, Key::Command('n'), cmd(true));
    assert_eq!(rt.state.page, Page::Live);
    assert!(rt.find(keys::SEARCH_FIELD).is_none());
    rt.state.filter.focused = false;

    // ⌘I: the side panel, and again to hide it.
    key(&mut rt, Key::Command('i'), cmd(false));
    assert!(rt.find(keys::SIDE_PANEL).is_some());
    key(&mut rt, Key::Command('i'), cmd(false));
    assert!(rt.find(keys::SIDE_PANEL).is_none());

    // ⌘F: the transcript's search, focused; Escape in it closes it.
    key(&mut rt, Key::Command('f'), cmd(false));
    assert!(rt.find(keys::FILTER).is_some());
    assert!(rt.state.filter.focused);
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.find(keys::FILTER).is_none());
}

#[test]
fn input_new_meeting_from_a_saved_meeting_opens_the_card_and_record_starts_one() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut ui = Ui::new(session, Meters::new());
    ui.show_library(attune_app::scenes::library());
    ui.open_meeting(attune_app::scenes::meetings::PLANNING, None);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    assert!(rt.find(keys::MEETING_TITLE).is_some());
    // A saved meeting of this app's offers Continue in the title bar;
    // New meeting lives in the sidebar.
    assert!(rt.find(keys::RECORD).is_none());
    assert!(rt.find(keys::CONTINUE).is_some());

    click(&mut rt, keys::NEW_MEETING);
    assert!(rt.find(keys::SETUP_CARD).is_some(), "the new-meeting card");
    click(&mut rt, keys::SETUP_RECORD);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Start)
    );
    assert!(rt.find(keys::MEETING_TITLE).is_none());
    assert!(rt.find(keys::TITLE).is_some(), "the live meeting's title");
}

#[test]
fn input_the_cards_source_updates_choice_and_description() {
    let mut rt = scene("idle");
    let card = |rt: &rune::Runtime<Ui>, segment: usize| {
        rt.elements()
            .into_iter()
            .find(|e| {
                e.path
                    .ends_with(&format!("{}/segment{segment}", keys::SETUP_SOURCE))
                    && e.role == "radio"
            })
            .unwrap_or_else(|| panic!("the card's segment {segment}"))
    };
    let description = |rt: &rune::Runtime<Ui>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(keys::SETUP_SOURCE_DESCRIPTION))
            .and_then(|e| e.text)
            .unwrap_or_default()
    };
    assert!(
        description(&rt).contains("Your mic is You"),
        "Call description: {}",
        description(&rt)
    );
    click(&mut rt, &format!("{}/segment1", keys::SETUP_SOURCE));
    assert_eq!(rt.state.capture(), Some(SystemAudio::Off));
    assert_eq!(card(&rt, 1).label.as_deref(), Some("In room"));
    assert!(
        description(&rt).contains("voices in the room"),
        "In room description: {}",
        description(&rt)
    );
    // Listen only, from the card.
    click(&mut rt, &format!("{}/segment2", keys::SETUP_SOURCE));
    assert_eq!(rt.state.capture(), Some(SystemAudio::AllAppsOnly));
    assert_eq!(card(&rt, 2).label.as_deref(), Some("Listen only"));
    assert!(
        description(&rt).contains("no mic"),
        "Listen only description: {}",
        description(&rt)
    );
    // And back to Call.
    click(&mut rt, &format!("{}/segment0", keys::SETUP_SOURCE));
    assert_eq!(rt.state.capture(), Some(SystemAudio::AllApps));
    assert!(card(&rt, 0).item_selected);
    assert!(
        rt.find("setup-source-help").is_none(),
        "no help button beside the source"
    );
}

fn ctrl_cmd() -> Mods {
    Mods {
        cmd: true,
        ctrl: true,
        ..Mods::default()
    }
}

/// The live page of a detached session showing `four_voices`: Speaker 1,
/// Grace, Speaker 4 and Speaker 3 on the beam, in that order.
fn four_voices_live() -> (
    rune::Runtime<Ui>,
    Publisher,
    std::sync::mpsc::Receiver<Command>,
) {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));
    publisher.publish(four_voices());
    settle(&mut rt);
    (rt, publisher, commands)
}

#[test]
fn input_name_prompt_names_the_first_unnamed_voice_and_hides_for_the_meeting() {
    let (mut rt, publisher, commands) = four_voices_live();
    // ⌃⌘S hides the sidebar, and the beam has its room.
    key(&mut rt, Key::Command('s'), ctrl_cmd());
    assert!(rt.find(keys::SIDEBAR).is_none());
    assert!(
        common::texts(&rt).contains(&"Name 3 speakers".to_string()),
        "Grace is named; the other three are not"
    );

    click(&mut rt, keys::NAME_PROMPT_OPEN);
    assert!(rt.find(keys::RENAME_FIELD).is_some());
    assert!(rt.state.rename.focused && rt.state.rename.text.is_empty());
    rt.key(KeyEvent {
        key: Key::Text("Ada".into()),
        mods: Mods::default(),
    });
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Speakers(SpeakerEdit::Rename {
            speaker: SpeakerId(0),
            name: "Ada".into()
        })),
        "the first unnamed voice on the beam"
    );
    assert!(rt.find(keys::RENAME_FIELD).is_none());

    click(&mut rt, keys::NAME_PROMPT_DISMISS);
    assert!(rt.find(keys::NAME_PROMPT).is_none(), "dismissed");
    publisher.publish(four_voices());
    settle(&mut rt);
    assert!(
        rt.find(keys::NAME_PROMPT).is_some(),
        "the next meeting asks again"
    );

    key(&mut rt, Key::Command('s'), ctrl_cmd());
    assert!(rt.find(keys::SIDEBAR).is_some(), "⌃⌘S shows it again");
}

#[test]
fn input_speaker_filter_shows_one_voice_and_follows_it_into_a_merge() {
    let (mut rt, publisher, commands) = four_voices_live();
    click(&mut rt, keys::SEARCH_TOGGLE);
    click(&mut rt, "speaker-filter-button");
    // All speakers, a separator, then the voices in beam order.
    click(&mut rt, "speaker-filter-item3");
    assert_eq!(rt.state.speaker_filter(), Some(SpeakerId(1)));
    assert!(rt.state.shown().all(|p| p.speaker == Some(SpeakerId(1))));
    assert_eq!(
        text_of(&rt, keys::COUNT).as_deref(),
        Some("2 of 7 passages")
    );
    // Grace's menu: Merge into Speaker 1, the first other voice.
    click(&mut rt, "beam-1");
    click(&mut rt, "voice-1-item4");
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Speakers(SpeakerEdit::Merge {
            from: SpeakerId(1),
            into: SpeakerId(0)
        }))
    );
    assert_eq!(
        rt.state.speaker_filter(),
        Some(SpeakerId(0)),
        "the filter follows the voice"
    );

    // Closing search shows every passage again.
    click(&mut rt, keys::SEARCH_TOGGLE);
    assert_eq!(rt.state.speaker_filter(), None);
    assert_eq!(text_of(&rt, keys::COUNT).as_deref(), Some("7 passages"));

    // Once saved, the live beam takes no edits: the saved page does.
    publisher.publish(SessionSnapshot {
        phase: Phase::Saved,
        ..four_voices()
    });
    settle(&mut rt);
    assert!(rt.find(keys::NAME_PROMPT).is_none());
    click(&mut rt, "beam-0");
    click(&mut rt, "voice-0-item0");
    assert!(rt.find(keys::RENAME_FIELD).is_none(), "Rename… is disabled");
}

/// Whether a press at (`x`, `y`) asks Rune for a window drag, then releases
/// it. (On macOS 27.2.1 the system call that drag makes does not move the
/// window; docs/architecture.md, the title bar.)
#[cfg(target_os = "macos")]
fn press_asks_to_move_window(rt: &mut rune::Runtime<Ui>, (x, y): (f32, f32)) -> bool {
    rt.pointer_down(x, y);
    let action = rt.take_titlebar_action();
    rt.pointer_up(x, y);
    settle(rt);
    action == Some(rune::TitlebarAction::Drag)
}

/// The left, right and vertical middle of the element keyed `key`.
#[cfg(target_os = "macos")]
fn span(rt: &rune::Runtime<Ui>, key: &str) -> (f32, f32, f32) {
    let elements = rt.elements();
    let rect = common::keyed(&elements, key)
        .first()
        .unwrap_or_else(|| panic!("nothing keyed {key}"))
        .rect;
    (rect[0], rect[0] + rect[2], rect[1] + rect[3] / 2.0)
}

#[cfg(target_os = "macos")]
#[test]
fn input_pressing_the_title_bar_off_its_controls_asks_to_move_the_window() {
    // The title, at the window's usual size, while a meeting records.
    let mut rt = scene("recording-titled");
    let title = rt.find(keys::TITLE).unwrap();
    assert!(press_asks_to_move_window(&mut rt, title), "the title");
    // Two presses there zoom or minimise, as the system says.
    let mut rt = scene("recording-titled");
    rt.pointer_down(title.0, title.1);
    rt.pointer_up(title.0, title.1);
    rt.pointer_down(title.0, title.1);
    assert_eq!(
        rt.take_titlebar_action(),
        Some(rune::TitlebarAction::DoubleClick)
    );
    rt.pointer_up(title.0, title.1);
    settle(&mut rt);

    // The smallest window with every control showing: recording, an
    // alert and a waiting final pass, search open with its speaker filter.
    let mut rt = common::scene_sized("alerts", MIN_SIZE, true);
    click(&mut rt, keys::SEARCH_TOGGLE);
    assert!(rt.find(keys::FILTER).is_some() && rt.find("speaker-filter-button").is_some());
    let identity = span(&rt, "identity");
    let transport = span(&rt, "transport");
    let actions = span(&rt, "titlebar-actions");
    // Room to grab each side of the transport, at least 32 points wide.
    for (from, to) in [(identity.1, transport.0), (transport.1, actions.0)] {
        assert!(to - from >= 32.0, "a gap of {} points", to - from);
        let at = ((from + to) / 2.0, transport.2);
        // Empty: the title's badges are cut at its edge, not drawn here.
        let under = rt.element_at(at.0, at.1).unwrap();
        assert_eq!(
            under.key(),
            Some(keys::TITLEBAR),
            "{} at {at:?}",
            under.path()
        );
        assert!(
            press_asks_to_move_window(&mut rt, at),
            "the empty bar at {at:?}"
        );
    }
    // The band above the sidebar, beside the window's buttons.
    assert!(
        press_asks_to_move_window(&mut rt, (40.0, 22.0)),
        "beside the buttons"
    );

    // The controls keep their presses.
    let pause = rt.find(keys::PAUSE).unwrap();
    let under = rt.element_at(pause.0, pause.1).unwrap();
    assert!(
        under.path().contains("/transport/pause"),
        "Pause is under its own middle, not {}",
        under.path()
    );
    assert!(!press_asks_to_move_window(&mut rt, pause), "Pause");
}
