//! Integration tests for the floating call-detection prompt and its Settings
//! toggle.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test helpers sit outside #[test]"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use attune_app::call_prompt::{self, CallPromptUi, keys};
use attune_app::call_watch::{DetectedCall, OfferSnapshot, Setting};
use attune_app::capture::CaptureChoice;
use attune_app::offscreen;
use attune_app::settings::Settings;
use attune_app::settings_window::{self, SettingsUi, Tab};
use attune_audio::SystemAudio;
use attune_core::language::Language;
use attune_core::publish::Publisher;
use attune_core::session::{Command, SessionHandle};

fn click<T: 'static>(rt: &mut rune::Runtime<T>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("element {key:?} should exist"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
}

#[test]
fn record_switches_source_to_call_starts_session_and_dismisses() {
    let session_pub = Publisher::new();
    let (session, commands) = SessionHandle::detached(session_pub);
    let offers = Publisher::new();
    offers.publish(OfferSnapshot {
        revision: 0,
        offer: Some(DetectedCall {
            app: "us.zoom.xos",
            name: "Zoom".into(),
        }),
    });
    // Start in "In room" mode to verify Record switches to Call mode.
    let capture = CaptureChoice::new(SystemAudio::Off);
    let dismissed = Arc::new(AtomicUsize::new(0));
    let ui = CallPromptUi::new(offers, session, capture.clone(), {
        let dismissed = dismissed.clone();
        move || {
            dismissed.fetch_add(1, Ordering::Relaxed);
        }
    });
    let mut rt = offscreen::runtime_of(ui, call_prompt::view, call_prompt::SIZE, true);
    rt.frame(0.016);

    let title = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(keys::TITLE))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert_eq!(title, "Zoom call detected");

    click(&mut rt, keys::RECORD);
    assert_eq!(capture.get(), SystemAudio::AllApps);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(2)),
        Ok(Command::Start)
    );
    assert_eq!(dismissed.load(Ordering::Relaxed), 1);
}

#[test]
fn not_now_dismisses_without_starting_a_recording() {
    let session_pub = Publisher::new();
    let (session, commands) = SessionHandle::detached(session_pub);
    let offers = Publisher::new();
    offers.publish(OfferSnapshot {
        revision: 0,
        offer: Some(DetectedCall {
            app: "com.microsoft.teams2",
            name: "Microsoft Teams".into(),
        }),
    });
    let capture = CaptureChoice::new(SystemAudio::Off);
    let dismissed = Arc::new(AtomicUsize::new(0));
    let ui = CallPromptUi::new(offers, session, capture.clone(), {
        let dismissed = dismissed.clone();
        move || {
            dismissed.fetch_add(1, Ordering::Relaxed);
        }
    });
    let mut rt = offscreen::runtime_of(ui, call_prompt::view, call_prompt::SIZE, true);
    rt.frame(0.016);

    click(&mut rt, keys::NOT_NOW);
    assert_eq!(capture.get(), SystemAudio::Off);
    assert!(commands.try_recv().is_err());
    assert_eq!(dismissed.load(Ordering::Relaxed), 1);
}

#[test]
fn language_selector_sets_language_before_starting_recording() {
    let session_pub = Publisher::new();
    let (session, commands) = SessionHandle::detached(session_pub);
    let offers = Publisher::new();
    offers.publish(OfferSnapshot {
        revision: 0,
        offer: Some(DetectedCall {
            app: "us.zoom.xos",
            name: "Zoom".into(),
        }),
    });
    let capture = CaptureChoice::new(SystemAudio::AllApps);
    let ui = CallPromptUi::new(offers, session, capture, || {});
    let mut rt = offscreen::runtime_of(ui, call_prompt::view, call_prompt::SIZE, true);
    rt.frame(0.016);

    // Pick Danish (segment 1), then Record.
    click(&mut rt, &format!("{}/segment1", keys::LANGUAGE));
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(2)),
        Ok(Command::SetLanguage(Language::Danish))
    );
    click(&mut rt, keys::RECORD);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(2)),
        Ok(Command::Start)
    );
}

#[test]
fn general_settings_toggles_and_saves_call_detection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let setting = Setting::saved_in(path.clone());
    let initial = setting.on();

    let mut ui = SettingsUi::showing(None).with_detect_calls(setting.clone());
    ui.show_tab(Tab::General);
    let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, true);
    rt.frame(0.016);

    click(&mut rt, settings_window::keys::DETECT_CALLS);
    assert_eq!(setting.on(), !initial);
    assert_eq!(Settings::load(&path).detect_calls, Some(!initial));
}
