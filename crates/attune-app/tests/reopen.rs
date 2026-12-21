//! A click on the Dock icon, after Settings has opened: the window and the
//! Settings window run together on Rune's headless desktop, built as
//! `main.rs` builds them, and the script's `{"reopen": true}` is the reopen
//! AppKit sends for the Dock click. Settings opens from the app menu's
//! Settings… (⌘,); the status item's Settings… opens it the same way.
//!
//! The desktop renders each window, so without a GPU adapter these skip,
//! as the goldens do, unless `ATTUNE_REQUIRE_GPU` is set.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::sync::Mutex;

use attune_app::offscreen;
use attune_app::screen::{self, Ui};
use attune_app::settings_window::{self, SettingsUi};
use attune_core::config::{self, REQUIRE_GPU};
use attune_core::session::{Publisher, SessionHandle};
use rune::{KeyEvent, Tx};

/// One headless desktop at a time: the run's record is the process's.
static DESKTOP: Mutex<()> = Mutex::new(());

/// ⌘W, which AppKit's Window menu sends as Close; the headless desktop has
/// no AppKit menu, so the window closes itself here, as Close does.
fn close_on_cmd_w(event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command('w') {
        tx.close_window();
        return true;
    }
    false
}

fn main_key(ui: &mut Ui, event: &KeyEvent, tx: &mut Tx) -> bool {
    close_on_cmd_w(event, tx) || screen::on_key(ui, event, tx)
}

fn settings_key(_: &mut SettingsUi, event: &KeyEvent, tx: &mut Tx) -> bool {
    close_on_cmd_w(event, tx)
}

/// Each window, by key, as it stands at time `t`: (shown, has the keyboard).
fn windows_at(t: f64) -> Vec<(String, bool, bool)> {
    let mut windows: Vec<_> = rune::tooling::headless_run()
        .expect("a desktop run")
        .windows_at(t)
        .into_iter()
        .map(|w| (w.key, w.visible, w.focused))
        .collect();
    windows.sort();
    windows
}

/// Runs the window and Settings, as `main.rs` builds them, on a headless
/// desktop with `script`; false when there is no GPU to run it on.
fn run(script: &str) -> bool {
    if offscreen::gpu().is_none() {
        assert!(
            !config::flag(REQUIRE_GPU),
            "no GPU adapter, and {REQUIRE_GPU} is set"
        );
        eprintln!("skipping: no GPU adapter");
        return false;
    }
    let dir = tempfile::tempdir().unwrap();
    let backdrop = dir.path().join("backdrop.png");
    let (width, height) = (1600, 1000);
    rune::render::write_png(
        &backdrop,
        width,
        height,
        &[128u8, 128, 128, 255].repeat((width * height) as usize),
    )
    .unwrap();
    let script_path = dir.path().join("script.json");
    std::fs::write(&script_path, script).unwrap();
    let tree = dir.path().join("tree.json");

    let mut spec = attune_app::spec();
    spec.on_key = Some(main_key);
    let mut app = rune::App::new(spec).titlebar(attune_app::TITLEBAR);
    let (session, _commands) = SessionHandle::detached(Publisher::new());
    let mut settings_spec = settings_window::spec();
    settings_spec.on_key = Some(settings_key);
    let settings = rune::App::new(settings_spec)
        .init(move || SettingsUi::new(session))
        .window_options(rune::WindowOptions {
            visible: false,
            resizable: false,
            ..rune::WindowOptions::default()
        });
    let (_, settings) = app.window(rune::WindowSpec::from_app("settings", settings));
    let main = app.handle();
    let ui = attune_app::scenes::initial()
        .with_settings_window(move || {
            settings.open();
            settings.focus();
        })
        .with_window(move || main.open());
    app.menu_item(screen::settings_menu_item())
        .init(move || ui)
        .on_reopen(screen::on_reopen)
        .keep_running()
        .args(
            [
                "attune-app",
                "--desktop",
                backdrop.to_str().unwrap(),
                "--script",
                script_path.to_str().unwrap(),
                "--scale",
                "1",
                "--fps",
                "10",
                "--tree",
                tree.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .run();
    true
}

/// The app's own window, which the desktop keys "main".
fn main_window(windows: &[(String, bool, bool)]) -> (bool, bool) {
    let (_, shown, keyed) = windows
        .iter()
        .find(|(key, ..)| key == "main")
        .expect("the app's window");
    (*shown, *keyed)
}

fn settings_window(windows: &[(String, bool, bool)]) -> (bool, bool) {
    let (_, shown, keyed) = windows
        .iter()
        .find(|(key, ..)| key == "settings")
        .expect("the Settings window");
    (*shown, *keyed)
}

#[test]
fn reopen_with_settings_open_and_the_window_closed_brings_the_window_back() {
    let _turn = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    // ⌘W closes the window; Settings… opens Settings, which stays open.
    let script = r#"[{"t": 0.1, "type": "key", "name": "w", "cmd": true},
        {"t": 0.2, "menu": "settings"}, {"t": 0.4, "reopen": true}]"#;
    if !run(script) {
        return;
    }
    let before = windows_at(0.3);
    assert_eq!(main_window(&before), (false, false), "closed: {before:?}");
    assert_eq!(settings_window(&before), (true, true), "open: {before:?}");
    let after = windows_at(0.4);
    assert_eq!(
        main_window(&after),
        (true, true),
        "the Dock brings the window back, in front: {after:?}"
    );
    assert_eq!(
        settings_window(&after),
        (true, false),
        "Settings stays open behind it: {after:?}"
    );
}

#[test]
fn reopen_after_settings_closed_last_brings_the_window_back_not_settings() {
    let _turn = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    // ⌘W closes the window, Settings… opens Settings, ⌘W closes it too.
    let script = r#"[{"t": 0.1, "type": "key", "name": "w", "cmd": true},
        {"t": 0.2, "menu": "settings"}, {"t": 0.3, "type": "key", "name": "w", "cmd": true},
        {"t": 0.5, "reopen": true}]"#;
    if !run(script) {
        return;
    }
    let before = windows_at(0.4);
    assert_eq!(main_window(&before), (false, false), "closed: {before:?}");
    assert_eq!(
        settings_window(&before),
        (false, false),
        "closed: {before:?}"
    );
    let after = windows_at(0.5);
    assert_eq!(main_window(&after), (true, true), "{after:?}");
    assert_eq!(
        settings_window(&after),
        (false, false),
        "Settings stays closed: {after:?}"
    );
}

#[test]
fn reopen_with_both_windows_open_brings_the_window_in_front_of_settings() {
    let _turn = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    let script = r#"[{"t": 0.1, "menu": "settings"}, {"t": 0.3, "reopen": true}]"#;
    if !run(script) {
        return;
    }
    let before = windows_at(0.2);
    assert_eq!(main_window(&before), (true, false), "{before:?}");
    assert_eq!(settings_window(&before), (true, true), "{before:?}");
    let after = windows_at(0.3);
    assert_eq!(main_window(&after), (true, true), "{after:?}");
    assert_eq!(settings_window(&after), (true, false), "{after:?}");
}
