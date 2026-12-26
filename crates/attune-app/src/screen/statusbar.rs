//! The status bar along the window's bottom: a dot and what the meeting is
//! doing ("Listening" while it records), the passages on screen, an audio
//! export's progress ([`super::audio`]), and the keyboard's shortcuts on
//! the right.

use attune_core::session::Phase;
use rune::{Cursor, El, el, icon, row, text};

use super::{Page, Ui, keys};
use crate::biometrics::BluetoothState;
use crate::style::{Paint, Pressable, metrics};

/// The shortcuts the window answers to (`on_key`), as the hints read.
pub const HINTS: &str = "⇧⌘N meeting · ⌘K search · ⌘F find · ⌘I side panel";

/// What the meeting is doing, in a word: "Listening" while it records, the
/// phase's title otherwise.
pub fn state(phase: &Phase) -> &str {
    match phase {
        Phase::Recording => "Listening",
        phase => phase.title(),
    }
}

pub(super) fn statusbar(ui: &Ui, p: Paint) -> El {
    let phase = &ui.snapshot.phase;
    // Green while it listens, orange while it waits, red when it failed.
    let dot = match phase {
        Phase::Recording => p.k.c.success.fg,
        Phase::Preparing | Phase::Paused | Phase::Stopping | Phase::Finalizing => p.paused(),
        Phase::Failed(_) => p.k.c.danger.fg,
        Phase::Idle | Phase::Saved => p.faint(),
    };
    let mut left = row()
        .key("status")
        .gap(5.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .child(el().size(6.0, 6.0).radius(3.0).fill(dot).a11y_hidden())
        .child(
            text(state(phase))
                .key(keys::PHASE)
                .font(p.k.ty.small)
                .color(p.muted()),
        );
    if let Phase::Failed(reason) = phase {
        left = left.child(
            text(format!("· {reason}"))
                .key("failure")
                .font(p.k.ty.small)
                .color(p.muted())
                .truncate()
                .shrink(),
        );
    }
    let mut bar = row()
        .key(keys::STATUS_BAR)
        .role("status")
        .w_full()
        .h(metrics::STATUS_BAR_H)
        .px(14.0)
        .gap(14.0)
        .center_y()
        .child(left);
    if ui.page == Page::Live {
        bar = bar.child(
            text(count(ui))
                .key(keys::COUNT)
                .font(p.tabular(p.k.ty.small))
                .color(p.muted()),
        );
    }
    bar.children(super::audio::status(ui, p))
        .child(el().grow(1.0))
        .children(biometrics_status(ui, p))
        .child(
            text(HINTS)
                .key(keys::HINTS)
                .font(p.k.ty.small)
                .color(p.faint())
                .truncate()
                .shrink(),
        )
}

/// Live BLE heart-rate indicator in the bottom status bar whenever Labs ›
/// Biometrics is enabled and no meeting is actively recording (during a
/// meeting it lives on the You card and bottom timeline).
fn biometrics_status(ui: &Ui, p: Paint) -> Option<El> {
    if !ui.labs.biometrics() {
        return None;
    }
    if matches!(
        ui.snapshot.phase,
        Phase::Preparing | Phase::Recording | Phase::Paused
    ) {
        return None;
    }
    let snap = &ui.ble_snapshot;
    let (label, tint, tip) = if let Some(bpm) = snap.live_bpm {
        let name = snap
            .connected_name
            .as_deref()
            .unwrap_or("Heart rate sensor");
        let text_label = match snap.live_rmssd_ms {
            Some(hrv) => format!("{bpm} bpm · HRV {hrv:.0}"),
            None => format!("{bpm} bpm"),
        };
        (
            text_label,
            p.k.c.success.fg,
            format!("{name} streaming · Click to open Settings"),
        )
    } else if let Some(name) = &snap.connected_name {
        (
            format!("{name}…"),
            p.muted(),
            format!("Connected to {name}, waiting for heart rate · Click to open Settings"),
        )
    } else if snap.connecting_id.is_some() || snap.scanning {
        (
            "Sensor…".to_string(),
            p.muted(),
            "Searching for your Bluetooth heart rate sensor · Click to open Settings".to_string(),
        )
    } else {
        match snap.state {
            BluetoothState::PoweredOff => (
                "BT off".to_string(),
                p.k.c.warning.fg,
                "Bluetooth is off · Click to open Settings".to_string(),
            ),
            BluetoothState::Unauthorized => (
                "BT permission".to_string(),
                p.k.c.warning.fg,
                "Bluetooth permission needed · Click to open Settings".to_string(),
            ),
            BluetoothState::Ready => (
                "No sensor".to_string(),
                p.faint(),
                "Biometrics enabled · Click to connect a Bluetooth heart rate sensor".to_string(),
            ),
            _ => return None,
        }
    };

    let heart_color = if snap.live_bpm.is_some() && ui.heart_beat_on && !p.reduced {
        p.k.c.danger.fg
    } else {
        tint
    };

    Some(
        row()
            .key("status-biometrics")
            .gap(4.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .help(tip)
            .on_press(|ui: &mut Ui| ui.show_settings())
            .pressable()
            .child(
                icon(&crate::icons::HEART, 11.0)
                    .color(heart_color)
                    .a11y_hidden(),
            )
            .child(
                text(label)
                    .key("status-biometrics-text")
                    .font(p.tabular(p.k.ty.small))
                    .color(if snap.live_bpm.is_some() {
                        p.text()
                    } else {
                        tint
                    }),
            ),
    )
}

/// "8 passages", or "3 of 8 passages" while a search narrows them.
fn count(ui: &Ui) -> String {
    let filtering = !ui.applied_filter.trim().is_empty() || ui.speaker_filter.is_some();
    let total = ui.snapshot.passages.len();
    if !filtering {
        let shown = ui.shown.len();
        return if shown == 1 {
            "1 passage".to_string()
        } else {
            format!("{shown} passages")
        };
    }
    match (ui.shown.len(), total) {
        (1, 1) => "1 passage".to_string(),
        (shown, total) if shown == total => format!("{total} passages"),
        (shown, total) => format!("{shown} of {total} passages"),
    }
}
