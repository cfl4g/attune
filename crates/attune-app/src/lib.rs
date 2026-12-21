//! Attune's window and desktop shell.
//!
//! - [`screen`]: the window: the sidebar, the live meeting, saved meetings
//!   and search; its state, `poll` and `view`.
//! - [`capture`]: which other apps' sound the next meeting records.
//! - [`engines`]: each meeting's engines: real capture and speech, and one
//!   speaker until the speaker engine is chosen.
//! - [`import`]: Import Recordings… and Load Transcript…, on their own
//!   thread.
//! - `files`: Import Recordings…'s Open panel for several files (macOS).
//! - [`meters`]: the input level meter and recording clock, as live values.
//! - [`mini`]: the mini window, above other apps during a call.
//! - [`notes`]: notes typed during a meeting, kept by the library's thread.
//! - [`icons`]: the icons the theme lacks (pause, play, stop, microphone).
//! - [`style`]: the kit, tokens and named springs the screen draws with.
//! - [`scenes`]: named states for headless renders, goldens and tests.
//! - [`offscreen`]: renders drawn as the window draws them.
//! - [`probe`]: the in-app frame-timing probe.
//! - [`shell`]: the macOS status item, the permissions a recording needs
//!   and the single-instance lock (`macos.rs` on macOS, data-dir lock elsewhere).
//! - [`permissions`]: what a recording needs from the OS, as plain values.
//! - [`instance`]: the lock that keeps one copy of the app running.
//! - [`reminders`]: Send to Reminders, on its own thread.
//! - [`events`]: the calendar events From Calendar reads, on its own thread.
//! - [`notify`]: notifications and the Dock icon's progress and badge when
//!   a meeting's final transcript or outcomes finish.
//! - [`updates`]: the daily check for a newer release, and installing it.
//!
//! `main.rs` wires them to the session: one process, with Rune and the status
//! item on the main thread and the session and engines on their own threads,
//! as Hex's `src/macos_rune.rs`.

pub mod biometrics;
pub mod call_prompt;
pub mod call_watch;
pub mod capture;
pub mod engine_choice;
pub mod engines;
pub mod events;
#[cfg(target_os = "macos")]
mod files;
pub mod formats_window;
pub mod icons;
pub mod import;
pub mod instance;
#[cfg(target_os = "macos")]
mod macos;
pub mod meeting_types;
pub mod meters;
pub mod mini;
pub mod models;
pub mod next;
pub mod notes;
pub mod notify;
pub mod offscreen;
pub mod permissions;
pub mod probe;
pub mod reminders;
pub mod rules;
pub mod scenes;
pub mod screen;
pub mod settings;
pub mod settings_window;
pub mod shell;
pub mod style;
pub mod summary_formats;
pub mod terms;
pub mod types_window;
pub mod updates;

use rune::AppSpec;

pub use crate::screen::TITLEBAR;
use crate::screen::{MIN_SIZE, SIZE, Ui};

/// The window's spec: its scenes, `setup` and `poll`.
pub fn spec() -> AppSpec<Ui> {
    AppSpec {
        scenes: scenes::SCENES,
        setup: Some(screen::setup),
        poll: Some(screen::poll),
        on_key: Some(screen::on_key),
        min_size: Some(MIN_SIZE),
        // OpenCode's faces, as Hex's window loads them.
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new("Attune", SIZE, scenes::initial, screen::view)
    }
}
