//! The Settings window: its tabs, the update check, the alert rules, the
//! terms for every meeting, the language model, and speech and speakers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::time::Duration;

use attune_app::offscreen;
use attune_app::settings_window::{self, SettingsUi, Tab, keys};
use attune_core::session::{Publisher, SessionHandle};
use rune::Runtime;

fn frames(rt: &mut Runtime<SettingsUi>) {
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
    }
}

/// Presses tab `tab`.
fn show(rt: &mut Runtime<SettingsUi>, tab: Tab) {
    let index = Tab::ALL.iter().position(|t| *t == tab).unwrap();
    press(rt, &format!("{}/segment{index}", keys::TABS));
    assert_eq!(rt.state.tab(), tab);
}

fn texts(rt: &Runtime<SettingsUi>) -> Vec<String> {
    rt.elements().into_iter().filter_map(|e| e.text).collect()
}

#[test]
fn settings_show_one_tab_at_a_time_and_no_meeting_language() {
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_rules(attune_app::rules::OwnRules::default()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    assert_eq!(rt.state.tab(), Tab::General, "General first");
    let shown = texts(&rt);
    for gone in ["Meeting language", "English", "Danish"] {
        assert!(
            !shown.iter().any(|t| t == gone),
            "the meeting language is chosen where meetings are recorded: {shown:?}"
        );
    }
    assert!(rt.find(keys::RULE_ADD).is_none(), "another tab's");
    show(&mut rt, Tab::AlertRules);
    assert!(rt.find(keys::RULE_ADD).is_some());
    assert!(texts(&rt).iter().any(|t| t == "No rules of your own yet"));
    show(&mut rt, Tab::Terms);
    assert!(rt.find(keys::RULE_ADD).is_none());
    assert!(rt.find(keys::TERM_ADD).is_some());
}

#[test]
fn settings_general_opens_meeting_types_window() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let opened = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&opened);
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_types_window(move || flag.store(true, Ordering::SeqCst)),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    assert_eq!(rt.state.tab(), Tab::General);
    press(&mut rt, keys::MEETING_TYPES);
    assert!(
        opened.load(Ordering::SeqCst),
        "Settings > General Edit… opens Meeting Types window"
    );
}

#[test]
fn settings_terms_are_added_typed_and_removed_and_saved_for_every_meeting() {
    use attune_app::terms::MeetingTerms;
    use attune_core::terms::Terms;

    let saved = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = saved.clone();
    let terms = MeetingTerms::new(Terms::parse("Nordvik"))
        .saving(move |terms| log.lock().unwrap().push(terms.clone()));
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_terms(terms.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    show(&mut rt, Tab::Terms);
    let field = |n: usize| format!("{}-field-{n}", keys::TERM);
    let count = |rt: &Runtime<SettingsUi>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(keys::TERM_COUNT))
            .and_then(|e| e.text)
            .unwrap()
    };
    assert!(rt.find(&field(0)).is_some());
    assert_eq!(count(&rt), "1 of 30");

    // Add term puts the cursor in a new row; typing is saved once it
    // pauses.
    press(&mut rt, keys::TERM_ADD);
    type_text(&mut rt, "Ledgerline");
    frames(&mut rt);
    frames(&mut rt);
    assert_eq!(
        terms.for_meeting(None).as_slice(),
        ["Nordvik", "Ledgerline"],
        "what the next meeting is recognized with"
    );
    assert_eq!(
        saved.lock().unwrap().last().map(Terms::as_slice),
        Some(&["Nordvik".to_string(), "Ledgerline".to_string()][..])
    );
    assert_eq!(count(&rt), "2 of 30");

    // The first removed, saved at once.
    press(&mut rt, &format!("{}-remove-0", keys::TERM));
    assert_eq!(terms.for_meeting(None).as_slice(), ["Ledgerline"]);
    assert!(rt.find(&field(1)).is_none(), "one row left");
}

#[test]
fn settings_models_tab_discloses_converged_language_models_without_pickers() {
    use attune_agents::{BuiltInModel, DecisionModel};
    use attune_app::models::LanguageModels;

    let folder = tempfile::tempdir().unwrap();
    // Even on a 64 GB Mac with a legacy 26B pick, Attune converges on Gemma 4 E4B.
    let models = LanguageModels::new(
        folder.path().to_path_buf(),
        Some(64 << 30),
        Some("gemma4-26B"),
    );
    assert_eq!(models.chosen().get(), BuiltInModel::Gemma4E4B);
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_language_model(models, None),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    show(&mut rt, Tab::Models);

    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with(DecisionModel::LIVE.display_name())),
        "discloses live decision model: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with(BuiltInModel::Gemma4E4B.display_name())),
        "discloses post-meeting summary model: {texts:?}"
    );
    assert!(
        rt.find(&format!("{}-card", keys::LIVE_MODEL)).is_some(),
        "live model card link"
    );
    assert!(
        rt.find(&format!("{}-card", keys::LANGUAGE_MODEL)).is_some(),
        "summary model card link"
    );
    assert!(
        rt.find(&format!("{}-button", keys::LANGUAGE_MODEL))
            .is_none(),
        "no language model dropdown picker"
    );
}

#[test]
fn settings_switch_turns_the_update_check_off_and_saves_it() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    // A feed nobody serves: the worker's first check waits an hour.
    let updates = attune_app::updates::Updates::spawn(
        "http://127.0.0.1:9/releases".into(),
        attune_app::updates::Version::parse("0.0.1").unwrap(),
        Some(path.clone()),
        attune_app::updates::Schedule::DAILY,
        attune_core::clock::system(),
    )
    .unwrap();
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_updates(updates.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    frames(&mut rt);
    show(&mut rt, Tab::General);
    assert_eq!(rt.state.check_for_updates, Some(true), "on by default");

    let (x, y) = rt.find(keys::UPDATES).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(&mut rt);
    assert_eq!(rt.state.check_for_updates, Some(false));
    assert!(!updates.enabled());
    assert_eq!(
        attune_app::settings::Settings::load(&path).check_for_updates,
        Some(false)
    );
    updates.stop();
}

#[test]
fn settings_switch_turns_notifications_off_and_saves_it() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    // What the main window reads, shared with this window.
    let setting = attune_app::notify::Setting::saved_in(path.clone());
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_notifications(setting.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    frames(&mut rt);
    show(&mut rt, Tab::General);
    assert!(rt.state.notifications(), "on by default");
    assert!(texts(&rt).contains(&"When a transcript or summary finishes".to_string()));

    press(&mut rt, keys::NOTIFICATIONS);
    assert!(!setting.on(), "the main window reads it off");
    assert!(!rt.state.notifications());
    assert_eq!(
        attune_app::settings::Settings::load(&path).notifications,
        Some(false)
    );
    // The next launch reads it so.
    assert!(!attune_app::notify::Setting::saved_in(path.clone()).on());

    press(&mut rt, keys::NOTIFICATIONS);
    assert!(setting.on());
    assert_eq!(
        attune_app::settings::Settings::load(&path).notifications,
        Some(true)
    );
}

#[test]
fn settings_without_a_releases_feed_shows_no_update_switch() {
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let rt = offscreen::runtime_of(
        SettingsUi::new(session),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    assert!(rt.find(keys::UPDATES).is_none());
}

#[test]
fn settings_call_notice_toggle_and_text_save_after_draft_delay() {
    use attune_app::settings::{CallNoticePrefs, DEFAULT_CALL_NOTICE, FILE, Settings};

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    let prefs = CallNoticePrefs::saved_in(path.clone());
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_call_notice(prefs.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);

    // Off by default: switch and help icon show, text input is hidden.
    assert!(!rt.state.call_notice_enabled());
    assert!(rt.find(keys::CALL_NOTICE).is_some());
    assert!(rt.find("settings-call-notice-help").is_some());
    assert!(rt.find(keys::CALL_NOTICE_TEXT).is_none());
    assert!(
        texts(&rt).contains(&"Copy meeting notice when recording a call".to_string()),
        "switch row title"
    );

    // Turning it on saves immediately and reveals the editable notice field.
    press(&mut rt, keys::CALL_NOTICE);
    assert!(rt.state.call_notice_enabled());
    assert!(prefs.enabled());
    assert_eq!(Settings::load(&path).copy_call_notice, Some(true));
    assert!(rt.find(keys::CALL_NOTICE_TEXT).is_some());

    // Editing the notice text saves after DRAFT_DELAY (250 ms).
    press(&mut rt, keys::CALL_NOTICE_TEXT);
    rt.key(rune::KeyEvent {
        key: rune::Key::End,
        mods: Default::default(),
    });
    type_text(&mut rt, " Thanks!  ");
    // Advance past DRAFT_DELAY (30 frames at 1/120s = 250ms, run twice for margin).
    frames(&mut rt);
    frames(&mut rt);
    let expected = format!("{DEFAULT_CALL_NOTICE} Thanks!");
    assert_eq!(prefs.resolved_text(), expected);
    assert_eq!(
        Settings::load(&path).call_notice_text.as_deref(),
        Some(expected.as_str())
    );

    // Without with_call_notice (non-macOS), neither switch nor input shows.
    let (session2, _commands2) = SessionHandle::detached(Publisher::new());
    let rt2 = offscreen::runtime_of(
        SettingsUi::new(session2),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    assert!(rt2.find(keys::CALL_NOTICE).is_none());
    assert!(rt2.find(keys::CALL_NOTICE_TEXT).is_none());
    assert_eq!(
        CallNoticePrefs::default().resolved_text(),
        DEFAULT_CALL_NOTICE
    );
}

#[test]
fn settings_general_toggles_live_map_display_alerts_and_launch_at_login() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let alert_setting = attune_app::notify::Setting::alerts_saved_in(path.clone());
    let display = attune_app::settings::DisplayPrefs::saved_in(path.clone());
    let next = attune_app::next::NextMeeting::new(true);
    let login = attune_app::shell::LaunchAtLogin::fake(false);
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session)
            .with_alert_notifications(alert_setting.clone())
            .with_display(display.clone())
            .with_next(next.clone())
            .with_launch_at_login(login.clone())
            .with_meetings_dir(std::path::PathBuf::from(
                "/Users/alex/Documents/Attune/Meetings",
            )),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    frames(&mut rt);

    assert!(rt.state.live_map_default());
    assert!(rt.state.hide_fillers());
    assert!(rt.state.shows_timeline());
    assert!(rt.state.alert_notifications());
    assert_eq!(rt.state.launch_at_login(), Some(false));
    assert!(
        texts(&rt).contains(&"~/Documents/Attune/Meetings".to_string()),
        "meetings folder shown with ~ shorthand"
    );
    assert!(rt.find(keys::REVEAL_MEETINGS).is_some());

    press(&mut rt, keys::LIVE_MAP_DEFAULT);
    assert!(!next.get().live_map);

    press(&mut rt, keys::LAUNCH_AT_LOGIN);
    assert!(login.is_enabled());

    press(&mut rt, keys::HIDE_FILLERS);
    assert!(!display.hide_fillers());
    assert_eq!(
        attune_app::settings::Settings::load(&path).hide_fillers,
        Some(false)
    );

    press(&mut rt, keys::SHOW_TIMELINE);
    assert!(!display.shows_timeline());
    assert_eq!(
        attune_app::settings::Settings::load(&path).timeline,
        Some(false)
    );

    press(&mut rt, keys::ALERT_NOTIFICATIONS);
    assert!(!alert_setting.on());
    assert_eq!(
        attune_app::settings::Settings::load(&path).alert_notifications,
        Some(false)
    );
}

#[test]
fn settings_labs_toggles_recall_and_sentiment_and_saves_them() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let labs = attune_app::settings::LabsPrefs::saved_in(path.clone());
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_labs(labs.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    frames(&mut rt);
    show(&mut rt, Tab::Labs);

    assert!(!rt.state.labs_recall(), "off by default");
    assert!(!rt.state.labs_sentiment(), "off by default");
    assert!(!rt.state.labs_talk_balance(), "off by default");
    assert!(!rt.state.labs_speaker_names(), "off by default");
    assert!(rt.state.labs_context_folders().is_empty());

    press(&mut rt, keys::LABS_RECALL);
    assert!(labs.recall());
    assert_eq!(
        attune_app::settings::Settings::load(&path).labs_recall,
        Some(true)
    );

    press(&mut rt, keys::LABS_SENTIMENT);
    assert!(labs.sentiment());
    assert_eq!(
        attune_app::settings::Settings::load(&path).labs_sentiment,
        Some(true)
    );

    press(&mut rt, keys::LABS_TALK_BALANCE);
    assert!(labs.talk_balance());
    assert_eq!(
        attune_app::settings::Settings::load(&path).labs_talk_balance,
        Some(true)
    );

    press(&mut rt, keys::LABS_SPEAKER_NAMES);
    assert!(labs.speaker_names());
    assert_eq!(
        attune_app::settings::Settings::load(&path).labs_speaker_names,
        Some(true)
    );

    let notes = folder.path().join("notes");
    let specs = folder.path().join("specs");
    labs.add_context_folder(notes.clone());
    labs.add_context_folder(specs.clone());
    assert_eq!(
        attune_app::settings::Settings::load(&path).labs_context_folders,
        vec![notes, specs.clone()]
    );
    show(&mut rt, Tab::General);
    show(&mut rt, Tab::Labs);
    press(&mut rt, keys::TAB_LABS_CONTEXT);
    press(&mut rt, &format!("{}-0", keys::LABS_CONTEXT_REMOVE));
    assert_eq!(labs.context_folders(), vec![specs.clone()]);
    assert_eq!(
        attune_app::settings::Settings::load(&path).labs_context_folders,
        vec![specs]
    );
}

#[test]
fn settings_labs_coach_user_name_is_typed_saved_and_cleared() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let labs = attune_app::settings::LabsPrefs::saved_in(path.clone());
    let coach_handle = labs.coach_config_handle();
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_labs(labs.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);

    show(&mut rt, Tab::Labs);
    press(&mut rt, keys::LABS_COACH);
    press(&mut rt, keys::TAB_LABS_COACH);
    assert!(rt.find(keys::LABS_COACH_USER_NAME).is_some());

    press(&mut rt, keys::LABS_COACH_USER_NAME);
    type_text(&mut rt, "  Anna  ");
    frames(&mut rt);
    frames(&mut rt);

    assert_eq!(labs.user_name().as_deref(), Some("Anna"));
    assert_eq!(
        coach_handle.lock().unwrap().user_name.as_deref(),
        Some("Anna")
    );
    assert_eq!(
        attune_app::settings::Settings::load(&path)
            .user_name
            .as_deref(),
        Some("Anna")
    );
}

#[test]
fn settings_window_saves_pending_drafts_on_close_and_drop_before_draft_delay() {
    use attune_app::settings::{CallNoticePrefs, DEFAULT_CALL_NOTICE, FILE, LabsPrefs, Settings};
    use attune_app::terms::MeetingTerms;
    use attune_core::terms::Terms;

    let press_immediately = |rt: &mut Runtime<SettingsUi>, key: &str| {
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("nothing keyed {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 120.0);
    };

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    let call_notice = CallNoticePrefs::saved_in(path.clone());
    let labs = LabsPrefs::saved_in(path.clone());
    let terms_path = path.clone();
    let terms = MeetingTerms::new(Terms::default()).saving(move |t| {
        let t = t.clone();
        Settings::update(&terms_path, |s| s.global_terms = t).unwrap();
    });
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session)
            .with_call_notice(call_notice.clone())
            .with_labs(labs.clone())
            .with_terms(terms.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);

    // Enable call notice, edit text, then immediately switch to Terms and add
    // an unsaved term — all well under DRAFT_DELAY (0.25s).
    press(&mut rt, keys::CALL_NOTICE);
    press_immediately(&mut rt, keys::CALL_NOTICE_TEXT);
    rt.key(rune::KeyEvent {
        key: rune::Key::End,
        mods: Default::default(),
    });
    type_text(&mut rt, " Fast");
    rt.frame(1.0 / 120.0);
    assert_eq!(
        Settings::load(&path).call_notice_text,
        None,
        "call notice draft should still be unsaved before DRAFT_DELAY elapses"
    );

    let terms_tab = Tab::ALL.iter().position(|t| *t == Tab::Terms).unwrap();
    press_immediately(&mut rt, &format!("{}/segment{terms_tab}", keys::TABS));
    press_immediately(&mut rt, keys::TERM_ADD);
    type_text(&mut rt, "FastTerm");
    rt.frame(1.0 / 120.0);
    assert_eq!(
        Settings::load(&path).call_notice_text,
        None,
        "call notice draft should still be unsaved before drop"
    );
    assert!(
        Settings::load(&path).global_terms.as_slice().is_empty(),
        "term draft should still be unsaved before close"
    );

    // Window close / quit hook (`App::on_close` / `App::on_quit`) flushes immediately.
    rt.update_if(|ui, tx| {
        settings_window::on_close(ui, tx);
        true
    });
    let expected_notice = format!("{DEFAULT_CALL_NOTICE} Fast");
    assert_eq!(
        Settings::load(&path).call_notice_text.as_deref(),
        Some(expected_notice.as_str()),
        "App::on_close must flush pending call notice draft"
    );
    assert_eq!(
        Settings::load(&path).global_terms.as_slice(),
        ["FastTerm"],
        "App::on_close must flush pending terms draft"
    );

    // Typing a coach user name and dropping before DRAFT_DELAY also flushes.
    show(&mut rt, Tab::Labs);
    press(&mut rt, keys::LABS_COACH);
    press(&mut rt, keys::TAB_LABS_COACH);
    press_immediately(&mut rt, keys::LABS_COACH_USER_NAME);
    type_text(&mut rt, "DroppedName");
    rt.frame(1.0 / 120.0);
    assert_eq!(
        Settings::load(&path).user_name,
        None,
        "user name draft should still be unsaved before drop"
    );

    drop(rt);
    assert_eq!(
        Settings::load(&path).user_name.as_deref(),
        Some("DroppedName"),
        "dropping SettingsUi must flush pending user name draft"
    );
}

#[test]
fn settings_labs_coach_name_hint_appears_opens_setting_and_dismisses() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let labs = attune_app::settings::LabsPrefs::saved_in(path.clone());
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_labs(labs.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);

    show(&mut rt, Tab::Labs);
    assert!(
        rt.find(keys::LABS_COACH_NAME_HINT).is_none(),
        "hidden while You coach is off"
    );

    // Turning You coach on with an empty name shows the hint.
    press(&mut rt, keys::LABS_COACH);
    assert!(rt.find(keys::LABS_COACH_NAME_HINT).is_some());

    // Clicking "Set name" navigates directly to Labs › You coach where Your name lives.
    press(&mut rt, keys::LABS_COACH_NAME_HINT_OPEN);
    assert!(rt.find(keys::LABS_COACH_USER_NAME).is_some());

    // Setting a name via the input hides the hint back on Labs.
    press(&mut rt, keys::LABS_COACH_USER_NAME);
    type_text(&mut rt, "Anna");
    frames(&mut rt);
    frames(&mut rt);
    show(&mut rt, Tab::Labs);
    assert!(rt.find(keys::LABS_COACH_NAME_HINT).is_none());

    // Clearing the name brings it back until explicitly dismissed.
    press(&mut rt, keys::TAB_LABS_COACH);
    press(&mut rt, keys::LABS_COACH_USER_NAME);
    for _ in 0..4 {
        rt.key(rune::KeyEvent {
            key: rune::Key::Backspace,
            mods: Default::default(),
        });
    }
    frames(&mut rt);
    frames(&mut rt);
    show(&mut rt, Tab::Labs);
    assert!(rt.find(keys::LABS_COACH_NAME_HINT).is_some());
    press(&mut rt, keys::LABS_COACH_NAME_HINT_DISMISS);
    assert!(rt.find(keys::LABS_COACH_NAME_HINT).is_none());
    assert!(labs.coach_name_hint_dismissed());
    assert_eq!(
        attune_app::settings::Settings::load(&path).coach_name_hint_dismissed,
        Some(true)
    );
}

#[test]
fn settings_models_tab_offers_v32_update_when_only_v2_fallback_is_installed() {
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut ui = SettingsUi::new(session);
    let mut view = attune_app::scenes::language_model_settings();
    view.decision_installed = false;
    view.decision_fallback_installed = true;
    ui.show_language_model(view);
    let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, true);
    frames(&mut rt);

    show(&mut rt, Tab::Models);
    let status = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("settings-live-model-status"))
        .and_then(|e| e.text)
        .unwrap();
    assert!(
        status.starts_with("Update") && status.contains("2.7 GB"),
        "{status}"
    );
}

#[test]
fn settings_labs_coach_name_hint_hides_while_recording_and_returns_afterwards() {
    use attune_core::session::{Phase, SessionSnapshot};

    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let labs = attune_app::settings::LabsPrefs::default();
    labs.set_coach(true);
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_labs(labs),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);

    show(&mut rt, Tab::Labs);
    assert!(
        rt.find(keys::LABS_COACH_NAME_HINT).is_some(),
        "visible before recording starts"
    );

    publisher.publish(SessionSnapshot {
        phase: Phase::Recording,
        ..SessionSnapshot::default()
    });
    frames(&mut rt);
    assert!(
        rt.find(keys::LABS_COACH_NAME_HINT).is_none(),
        "must stay hidden while a meeting is recording"
    );

    publisher.publish(SessionSnapshot::default());
    frames(&mut rt);
    assert!(
        rt.find(keys::LABS_COACH_NAME_HINT).is_some(),
        "returns once recording ends"
    );
}

#[test]
fn settings_models_tab_shows_update_status_and_failure_text_after_failed_v32_download() {
    use attune_agents::DecisionModel;
    use attune_app::models::{DownloadStatus, Fetching};

    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut ui = SettingsUi::new(session);
    let mut view = attune_app::scenes::language_model_settings();
    view.decision_installed = false;
    view.decision_fallback_installed = true;
    view.decision_fetching = Some(Fetching {
        have: 0,
        total: DecisionModel::H2OLightning4B.download_bytes(),
        status: DownloadStatus::Idle,
        failure: Some("timed out".into()),
    });
    ui.show_language_model(view);
    let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, true);
    frames(&mut rt);

    show(&mut rt, Tab::Models);
    let elements = rt.elements();
    let status = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("settings-live-model-status"))
        .and_then(|e| e.text.as_deref())
        .unwrap();
    assert!(
        status.starts_with("Update") && status.contains("2.7 GB"),
        "failed v3.2 update must not say Downloading: {status}"
    );
    let failed = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("settings-live-model-failed"))
        .and_then(|e| e.text.as_deref())
        .unwrap();
    assert!(failed.contains("timed out"), "{failed}");
}

#[test]
fn settings_check_now_says_up_to_date_after_github_answers() {
    use std::io::{BufRead, BufReader, Write};
    // A releases feed on this machine listing only this version, which
    // answers once told to.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    let (answer, answering) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            // The request's head, to its blank line.
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                line.clear();
            }
            answering.recv().ok();
            let body = r#"[{"tag_name": "v0.0.1", "html_url": "https://example.invalid/v0.0.1"}]"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .ok();
        }
    });
    // The daily check is an hour away: only Check Now asks.
    let updates = attune_app::updates::Updates::spawn(
        url,
        attune_app::updates::Version::parse("0.0.1").unwrap(),
        None,
        attune_app::updates::Schedule::DAILY,
        attune_core::clock::system(),
    )
    .unwrap();
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_updates(updates.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    show(&mut rt, Tab::General);
    let status = |rt: &Runtime<SettingsUi>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(keys::UPDATE_STATUS))
            .and_then(|e| e.text)
            .unwrap()
    };
    assert_eq!(status(&rt), "Attune 0.0.1", "this version, before a check");

    let (x, y) = rt.find(keys::CHECK_NOW).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(&mut rt);
    assert_eq!(status(&rt), "Checking for updates…");
    answer.send(()).unwrap();
    for _ in 0..500 {
        if status(&rt).ends_with("up to date.") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        frames(&mut rt);
    }
    assert_eq!(status(&rt), "Attune 0.0.1 is up to date.");
    updates.stop();
}

#[test]
fn settings_displays_prerelease_version_and_reports_up_to_date_until_final() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let body = r#"[
        {"tag_name": "v0.0.13-rc.2", "prerelease": true, "html_url": "https://example.invalid/v0.0.13-rc.2"},
        {"tag_name": "v0.0.12", "prerelease": false, "html_url": "https://example.invalid/v0.0.12"}
    ]"#;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                line.clear();
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .ok();
        }
    });
    let rc = attune_app::updates::Version::parse("0.0.13-rc.1").unwrap();
    let updates = attune_app::updates::Updates::spawn(
        url,
        rc,
        None,
        attune_app::updates::Schedule::DAILY,
        attune_core::clock::system(),
    )
    .unwrap();
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_updates(updates.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    show(&mut rt, Tab::General);
    let status = |rt: &Runtime<SettingsUi>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(keys::UPDATE_STATUS))
            .and_then(|e| e.text)
            .unwrap()
    };
    assert_eq!(status(&rt), "Attune 0.0.13-rc.1");
    assert!(
        texts(&rt).iter().any(|t| t == "Attune 0.0.13-rc.1"),
        "sidebar shows full prerelease version"
    );

    let (x, y) = rt.find(keys::CHECK_NOW).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(&mut rt);
    for _ in 0..500 {
        if status(&rt).ends_with("up to date.") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        frames(&mut rt);
    }
    assert_eq!(status(&rt), "Attune 0.0.13-rc.1 is up to date.");
    updates.stop();
}

#[test]
fn settings_general_offers_install_and_whats_new_and_blocks_during_meeting() {
    use attune_app::updates::{ARCH, Asked, Install, Release, Status, Version};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let image = format!("attune-0.3.0-macos-{ARCH}.dmg");
    let body = serde_json::json!([{
        "tag_name": "v0.3.0",
        "html_url": "https://example.invalid/v0.3.0",
        "body": "Release notes.",
        "assets": [{
            "name": image,
            "browser_download_url": format!("https://example.invalid/{image}"),
        }]
    }])
    .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                line.clear();
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .ok();
        }
    });
    let updates = attune_app::updates::Updates::spawn(
        url,
        Version::parse("0.0.1").unwrap(),
        None,
        attune_app::updates::Schedule {
            first: Duration::ZERO,
            every: Duration::from_secs(3_600),
            retry: Duration::from_secs(3_600),
        },
        attune_core::clock::system(),
    )
    .unwrap();
    for _ in 0..500 {
        if updates.status().available.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(updates.status().available.is_some());

    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_updates(updates.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    show(&mut rt, Tab::General);
    rt.wheel(300.0, 300.0, -240.0);
    frames(&mut rt);

    let text_of = |rt: &Runtime<SettingsUi>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(
        text_of(&rt, keys::UPDATE_STATUS).as_deref(),
        Some("Attune 0.3.0 is available.")
    );
    assert!(rt.find(keys::INSTALL_UPDATE).is_some());
    assert!(rt.find(keys::WHATS_NEW).is_some());

    // During an active meeting, Install Update and Restart refuses to run.
    let active = attune_core::session::SessionSnapshot {
        phase: attune_core::session::Phase::Recording,
        ..Default::default()
    };
    publisher.publish(active);
    frames(&mut rt);
    press(&mut rt, keys::INSTALL_UPDATE);
    assert_eq!(
        updates.status().install,
        Install::Idle,
        "install must not start while recording"
    );
    assert!(rt.find(keys::WHATS_NEW).is_some());

    // Between meetings, pressing Install Update and Restart runs the real
    // install path (which fails cleanly outside an app bundle).
    let idle = attune_core::session::SessionSnapshot {
        phase: attune_core::session::Phase::Idle,
        ..Default::default()
    };
    publisher.publish(idle);
    frames(&mut rt);
    press(&mut rt, keys::INSTALL_UPDATE);
    for _ in 0..500 {
        if matches!(updates.status().install, Install::Failed(_)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        frames(&mut rt);
    }
    frames(&mut rt);
    assert!(
        text_of(&rt, keys::UPDATE_FAILED).is_some_and(|t| t.starts_with("Not installed: ")),
        "failure reason shown in Settings"
    );
    assert!(rt.find(keys::INSTALL_UPDATE).is_none());
    assert!(rt.find(keys::WHATS_NEW).is_some());
    updates.stop();

    // Without a disk image, only What's New shows; while working, progress shows.
    let mut ui = SettingsUi::showing(Some(true));
    ui.show_update(Status {
        available: Some(Release {
            version: Version::parse("0.3.0").unwrap(),
            page: "https://example.invalid/v0.3.0".into(),
            disk_image: None,
            notes: String::new(),
        }),
        install: Install::Idle,
        asked: Some(Asked::Answered),
    });
    let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, true);
    frames(&mut rt);
    assert!(rt.find(keys::INSTALL_UPDATE).is_none());
    assert!(rt.find(keys::WHATS_NEW).is_some());

    let mut ui = SettingsUi::showing(Some(true));
    ui.show_update(Status {
        available: Some(Release {
            version: Version::parse("0.3.0").unwrap(),
            page: "https://example.invalid/v0.3.0".into(),
            disk_image: Some("https://example.invalid/attune.dmg".into()),
            notes: String::new(),
        }),
        install: Install::Working("Downloading Attune 0.3.0…".into()),
        asked: None,
    });
    let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, true);
    frames(&mut rt);
    assert_eq!(
        text_of(&rt, keys::UPDATE_STATUS).as_deref(),
        Some("Downloading Attune 0.3.0…")
    );
    assert!(rt.find(keys::INSTALL_UPDATE).is_none());
    assert!(rt.find(keys::WHATS_NEW).is_some());
}

#[test]
fn settings_general_warns_when_menu_bar_icon_is_hidden() {
    use std::sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    };

    // 0 = hidden (Some(false)), 1 = visible (Some(true)), 2 = unavailable (None)
    let state = Arc::new(AtomicU8::new(0));
    let reader = state.clone();
    let ui = SettingsUi::showing(Some(true)).with_status_item_visible(move || {
        match reader.load(Ordering::Relaxed) {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    });
    let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, true);
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    assert!(
        rt.find(keys::MENU_BAR_HIDDEN).is_some(),
        "hidden notice shown when status item is not visible"
    );
    let texts: Vec<_> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("System Settings › Menu Bar")),
        "notice tells the user how to turn it on"
    );

    state.store(1, Ordering::Relaxed);
    frames(&mut rt);
    assert!(
        rt.find(keys::MENU_BAR_HIDDEN).is_none(),
        "notice clears once status item is visible"
    );

    state.store(2, Ordering::Relaxed);
    frames(&mut rt);
    assert!(
        rt.find(keys::MENU_BAR_HIDDEN).is_none(),
        "no notice when status item visibility is unavailable"
    );
}

/// Presses the element keyed `key`.
fn press(rt: &mut Runtime<SettingsUi>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(rt);
}

fn type_text(rt: &mut Runtime<SettingsUi>, text: &str) {
    rt.key(rune::KeyEvent {
        key: rune::Key::Text(text.into()),
        mods: Default::default(),
    });
}

#[test]
fn settings_rules_are_added_written_set_turned_off_and_removed_and_saved() {
    use attune_app::rules::OwnRules;
    use attune_app::settings::{OwnRule, Settings};
    use attune_core::alerts::{Level, Rule};

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let saving = path.clone();
    let rules = OwnRules::default().saving(move |rules| {
        let rules = rules.to_vec();
        Settings::update(&saving, |s| s.alert_rules = rules).unwrap();
    });
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut rt = offscreen::runtime_of(
        SettingsUi::new(session).with_rules(rules.clone()),
        settings_window::view,
        settings_window::SIZE,
        true,
    );
    rt.poll = settings_window::spec().poll;
    frames(&mut rt);
    show(&mut rt, Tab::AlertRules);
    let rule = |n: usize, part: &str| format!("{}-{part}-{n}", keys::RULE);
    assert!(rt.find(&rule(0, "name")).is_none(), "none yet");

    // Add rule puts the cursor in its name; typing is saved once it pauses.
    press(&mut rt, keys::RULE_ADD);
    type_text(&mut rt, "Competitor");
    press(&mut rt, &rule(0, "when"));
    type_text(&mut rt, "the prospect mentions another vendor");
    frames(&mut rt);
    frames(&mut rt);
    let competitor = Rule::new(
        "Competitor",
        "the prospect mentions another vendor",
        Level::Normal,
    );
    let saved = |path: &std::path::Path| Settings::load(path).alert_rules;
    assert_eq!(
        saved(&path),
        [OwnRule {
            rule: competitor.clone(),
            on: true
        }]
    );
    assert_eq!(
        rules.running(),
        std::slice::from_ref(&competitor),
        "what meetings run"
    );

    // More alerts, then off: each saved at once.
    press(&mut rt, &format!("{}/segment2", rule(0, "level")));
    assert_eq!(saved(&path)[0].rule.level, Level::More);
    press(&mut rt, &rule(0, "on"));
    assert!(!saved(&path)[0].on);
    assert!(rules.running().is_empty(), "off: no meeting runs it");

    // A second rule, then the first removed: the second stays.
    press(&mut rt, keys::RULE_ADD);
    type_text(&mut rt, "Deadline");
    press(&mut rt, &rule(1, "when"));
    type_text(&mut rt, "someone names a date");
    press(&mut rt, &rule(0, "remove"));
    assert_eq!(
        saved(&path),
        [OwnRule {
            rule: Rule::new("Deadline", "someone names a date", Level::Normal),
            on: true
        }]
    );
    let first: Vec<(String, String)> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.path
                .ends_with(&format!("{}/value/input", rule(0, "name")))
        })
        .filter_map(|e| Some((e.label?, e.text?)))
        .collect();
    assert_eq!(
        first,
        [("Deadline name".to_string(), "Deadline".to_string())],
        "the second rule is now the first"
    );
    assert!(rt.find(&rule(1, "name")).is_none());
}

mod engines {
    //! Speech and speakers: picks through scripted input, on a stand-in
    //! network and disk.

    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{self, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use attune_app::engine_choice::EngineChoices;
    use attune_app::models::Downloads;
    use attune_app::offscreen;
    use attune_app::settings_window::{self, SettingsUi, keys};
    use attune_asr::catalog::{self, Artifact, CANCELLED};
    use attune_core::engine::EngineError;
    use attune_core::session::{Publisher, SessionHandle};
    use rune::Runtime;

    use super::frames;

    /// A network that hands out half of each file, then waits to be told
    /// to finish (`Ok`) or fail; a disk that starts with `on_disk`.
    struct Net {
        downloads: Downloads,
        _release: Sender<Result<(), String>>,
        disk: Arc<Mutex<Vec<&'static str>>>,
    }

    fn net(choices: &EngineChoices, on_disk: &[&'static str]) -> Net {
        let (release, finish) = mpsc::channel::<Result<(), String>>();
        let finish = Mutex::new(finish);
        let disk = Arc::new(Mutex::new(on_disk.to_vec()));
        let (writing, reading, removing) = (disk.clone(), disk.clone(), disk.clone());
        let downloads = Downloads::with(
            choices.clone(),
            Box::new(move |artifact: &Artifact, canceled, progress| {
                progress(artifact.bytes / 2);
                loop {
                    if canceled.load(Ordering::Acquire) {
                        return Err(EngineError(CANCELLED.into()));
                    }
                    match finish
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_millis(5))
                    {
                        Ok(result) => {
                            result.map_err(EngineError)?;
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(EngineError("gone".into()));
                        }
                    }
                }
                progress(artifact.bytes);
                writing.lock().unwrap().push(artifact.name);
                Ok(())
            }),
            Box::new(move |artifact| reading.lock().unwrap().contains(&artifact.name)),
            Box::new(move |artifact| {
                removing
                    .lock()
                    .unwrap()
                    .retain(|name| *name != artifact.name);
                Ok(artifact.bytes)
            }),
        )
        .unwrap();
        let (settling, settled) = (choices.clone(), downloads.clone());
        downloads.subscribe(move || settling.settle(&settled));
        Net {
            downloads,
            _release: release,
            disk,
        }
    }

    /// Everything English's Automatic needs.
    fn english() -> Vec<&'static str> {
        vec![
            catalog::PARAKEET_UNIFIED_EN.name,
            catalog::PARAKEET_V3.name,
            attune_diar::Checkpoint::automatic().artifact().name,
        ]
    }

    fn window(choices: &EngineChoices, net: Option<&Net>) -> (Runtime<SettingsUi>, Publisher) {
        let publisher = Publisher::new();
        let (session, _commands) = SessionHandle::detached(publisher.clone());
        let mut ui = SettingsUi::new(session)
            .with_engines(choices.clone(), net.map(|n| n.downloads.clone()));
        ui.show_tab(super::Tab::Models);
        let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, true);
        rt.poll = settings_window::spec().poll;
        frames(&mut rt);
        (rt, publisher)
    }

    /// Presses `key`, scrolling the window until it is in view first.
    fn click(rt: &mut Runtime<SettingsUi>, key: &str) {
        let height = settings_window::SIZE.1;
        for _ in 0..40 {
            let (_, y) = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
            if (8.0..height - 8.0).contains(&y) {
                break;
            }
            rt.wheel(260.0, 300.0, if y < 8.0 { 120.0 } else { -120.0 });
            frames(rt);
        }
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(rt);
    }

    fn text(rt: &Runtime<SettingsUi>, key: &str) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.path.ends_with(key))
            .and_then(|e| e.text.or(e.label))
    }

    #[test]
    fn speech_and_speakers_disclose_platform_automatic_models_with_model_cards() {
        let choices = EngineChoices::default();
        let net = net(&choices, &english());
        let (rt, _) = window(&choices, Some(&net));
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        // Platform Automatic speech & speaker models are disclosed directly.
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with(catalog::PARAKEET_UNIFIED_EN.name))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with(catalog::PARAKEET_V3.name))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with(catalog::NEMOTRON_3_5.name))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with(catalog::WHISPER_TURBO.name))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with(attune_diar::Checkpoint::automatic().artifact().name))
        );
        // Every disclosed row has a Hugging Face model card link and no dropdown menu.
        for i in 0..5 {
            assert!(
                rt.find(&format!("{}-card-{i}", keys::ENGINE)).is_some(),
                "model card link for row {i}"
            );
            assert!(
                rt.find(&format!("{}-button-{i}", keys::ENGINE)).is_none(),
                "no dropdown picker for row {i}"
            );
        }
        // English is downloaded, Danish is still to download.
        assert_eq!(
            text(&rt, &format!("{}-status-0", keys::ENGINE)).as_deref(),
            Some("Downloaded")
        );
        assert!(
            text(&rt, &format!("{}-status-2", keys::ENGINE))
                .is_some_and(|t| t.ends_with(" to download")),
            "Danish live shows remaining download size"
        );
    }

    #[test]
    fn remove_frees_a_model_nothing_uses_on_the_second_press() {
        let choices = EngineChoices::default();
        // The speaker model Automatic does not run here.
        let other = attune_diar::Checkpoint::CHOICES
            .into_iter()
            .find(|c| *c != attune_diar::Checkpoint::automatic())
            .unwrap()
            .artifact();
        let mut on_disk = english();
        on_disk.push(other.name);
        let net = net(&choices, &on_disk);
        let (mut rt, _) = window(&choices, Some(&net));
        let remove = format!("{}-{}", keys::REMOVE, other.filename);
        let size = attune_app::engine_choice::size(other.bytes);
        assert_eq!(text(&rt, &remove), Some(format!("Remove · {size}")));
        click(&mut rt, &remove);
        assert_eq!(text(&rt, &remove), Some(format!("Remove {size}?")));
        assert!(net.disk.lock().unwrap().contains(&other.name), "armed only");
        click(&mut rt, &remove);
        assert!(!net.disk.lock().unwrap().contains(&other.name));
        assert!(rt.find(&remove).is_none());
        // What the choices use is never offered.
        let used = format!("{}-{}", keys::REMOVE, catalog::PARAKEET_V3.filename);
        assert!(rt.find(&used).is_none());
    }
}
