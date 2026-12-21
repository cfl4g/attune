//! The title bar across the window's top, in place of the native one:
//!
//! - after the window's buttons, the meeting's title, its clock with a red
//!   dot while it records (orange and "Paused" while paused), the count of
//!   the live meeting's alerts, and badges for meetings whose final pass
//!   waits or failed;
//! - in the middle, Record, or Pause or Resume and Stop beside the input
//!   level; on a saved meeting of this app's, Continue (record more of it)
//!   and New meeting in place of Record;
//! - before the title, the sidebar's toggle (⌃⌘S);
//! - on the right, what the next meeting records (its language and the
//!   other apps' sound, a menu, locked while a meeting runs), the mini
//!   window's button, then on the live page the transcript's search, with
//!   its field and the speaker filter while
//!   open, and the side panel's toggle.
//!
//! Rune draws no title bar of its own here (`App::titlebar`): the window's
//! buttons sit over this one, and pressing its background moves the window
//! (Hex's `title_bar` in `src/rune_ui/sidebar.rs`, anomalyco/hex@7093b03f,
//! which does it for the sidebar and the pane header).

use attune_core::meeting::{Origin, Status};
use attune_core::session::{Command, Phase};
use rune::{ChromeInsets, Cursor, El, Key, Tx, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, MenuItem,
    Placement, TextInput,
};
use rune_theme_opencode::icons as kit_icons;

use super::{Menu, MenuMotion, Page, Ui, details, keys, live};
use crate::icons;
use crate::style::{Paint, Pressable, metrics, motion};

/// Where the window's buttons end, from the leading edge: Rune's place for
/// them in a 44 point bar (16 points in, three 14 point buttons on a 23
/// point pitch). A window reports its own (`Cx::chrome_insets`); a render
/// without one, a golden or a Linux window, keeps the same room, so the
/// bar looks the same in each.
const BUTTONS_END: f32 = 16.0 + 2.0 * 23.0 + 14.0;

/// The space before the title: past the window's buttons, or the page's
/// edge in full screen, where macOS hides them.
pub(super) fn leading(insets: ChromeInsets) -> f32 {
    let buttons = if insets.height > 0.0 {
        insets.leading
    } else {
        BUTTONS_END
    };
    if buttons > 0.0 { buttons + 14.0 } else { 16.0 }
}

/// The space after the right-hand actions: past the window's caption buttons
/// on Windows (`insets.trailing`), or 10 points elsewhere.
pub(super) fn trailing(insets: ChromeInsets) -> f32 {
    if insets.trailing > 0.0 {
        insets.trailing + 10.0
    } else {
        10.0
    }
}

pub(super) fn titlebar(ui: &Ui, p: Paint, insets: ChromeInsets, layer: &mut Vec<El>) -> El {
    let live = ui.page == Page::Live;
    let mut right = row().key("titlebar-actions").gap(4.0).center_y();
    right = right
        .children(source_badge(ui, p))
        .child(mini_button(ui, p));
    // The live page has the transcript's search and the side panel; a
    // saved meeting has the side panel, with its topics.
    let saved = matches!(ui.page, Page::Meeting(_));
    if live || saved {
        right = right.child(
            el().w(p.hair)
                .h(18.0)
                .mx(6.0)
                .fill(p.k.c.border_weak)
                .a11y_hidden(),
        );
    }
    if live {
        right = right
            .children(ui.searching.then(|| filter(ui, p)))
            .children(ui.searching.then(|| speaker_filter(ui, p, layer)))
            .child(search_toggle(ui, p));
    }
    if live || saved {
        right = right.child(side_panel_toggle(ui, p));
    }
    if live {
        right = right.child(live::more(ui, p, layer));
    }
    let bar = row()
        .key(keys::TITLEBAR)
        .role("toolbar")
        .w_full()
        .h(metrics::TITLEBAR_H)
        .pl(leading(insets))
        .pr(trailing(insets))
        .gap(10.0)
        .center_y()
        .child(sidebar_toggle(ui, p))
        .child(identity(ui, p, layer))
        .child(el().grow(1.0).min_w(12.0))
        .children(transport(ui, p))
        .child(el().grow(1.0).min_w(12.0))
        .child(right);
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        bar.window_drag()
    } else {
        bar
    }
}

/// The title, the recording's clock and the badges. Shown while a meeting
/// runs, whatever the page, and on the live page always. In a narrow window
/// it gives way first: the title truncates, then what does not fit is cut
/// at its trailing edge, so it never covers the transport or the empty bar
/// beside it, which moves the window.
fn identity(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let phase = &ui.snapshot.phase;
    let mut identity = row()
        .key("identity")
        .gap(10.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .clip_soft(0.0);
    if ui.page == Page::Live || phase.is_active() {
        // The meeting's title from the snapshot, else the untitled
        // placeholder.
        let (title, color) = match ui.snapshot.meeting {
            Some(_) => (ui.live_title(), p.strong()),
            None => ("New meeting", p.muted()),
        };
        identity = identity.child(
            text(title)
                .key(keys::TITLE)
                .role("heading")
                .level(1)
                .font(p.k.ty.ui_medium)
                .color(color)
                .truncate()
                .shrink(),
        );
        if ui.page == Page::Live && ui.snapshot.meeting.is_some() {
            let can_edit = details::can_edit_live(&ui.snapshot);
            identity = identity.child(details::trigger(
                ui,
                p,
                layer,
                Placement::BottomStart,
                !can_edit,
                "Meeting details",
                Ui::open_live_details,
            ));
        }
        identity = identity
            .children(recording_status(ui, p))
            .children(alert_badge(ui, p));
    }
    identity.children(queue_badge(ui, p, layer))
}

/// How many alerts the live meeting raised, in the alerts' info colours;
/// pressing it shows the latest under its passage.
fn alert_badge(ui: &Ui, p: Paint) -> Option<El> {
    let alerts = ui.live_alerts();
    let latest = alerts.last()?.at;
    let count = alerts.len();
    let info = p.k.c.info;
    let label = if count == 1 {
        "1 alert".to_string()
    } else {
        format!("{count} alerts")
    };
    Some(
        row()
            .key(keys::ALERTS)
            .label(label.clone())
            .help("Show the latest alert")
            .gap(5.0)
            .center_y()
            .h(22.0)
            .px(8.0)
            .cursor(Cursor::Pointer)
            .on_press_tx(move |ui: &mut Ui, tx: &mut Tx| ui.show_live_alert(latest, tx))
            .pressable()
            .child(super::pop(p, keys::ALERTS, count, 11.0, info.bg))
            .child(
                icon(&kit_icons::OUTLINE_EYE, 13.0)
                    .color(info.icon)
                    .a11y_hidden(),
            )
            .child(
                super::rolling("alerts-count", label, count)
                    .font(p.k.ty.small_medium)
                    .color(info.fg)
                    .build(p.k)
                    .key("alerts-count")
                    .a11y_hidden(),
            ),
    )
}

/// The clock while a meeting captures, with a red dot that breathes, or an
/// orange one and "Paused"; "Saving…" while it finishes.
fn recording_status(ui: &Ui, p: Paint) -> Option<El> {
    let phase = &ui.snapshot.phase;
    let tint = match phase {
        Phase::Recording | Phase::Preparing => p.recording(),
        Phase::Paused => p.paused(),
        Phase::Stopping | Phase::Finalizing => {
            return Some(
                text("Saving…")
                    .key("saving")
                    .font(p.k.ty.small_medium)
                    .color(p.muted()),
            );
        }
        Phase::Idle | Phase::Saved | Phase::Failed(_) => return None,
    };
    let dot = el()
        .key("dot")
        .size(7.0, 7.0)
        .radius(3.5)
        .fill(tint)
        .a11y_hidden();
    let mut status = row()
        .key("recording-status")
        .gap(5.0)
        .center_y()
        .label(if *phase == Phase::Paused {
            "Paused"
        } else {
            "Recording"
        })
        .child(dot)
        .child(ui.meters.clock_el(p, keys::CLOCK, tint));
    if *phase == Phase::Paused {
        status = status.child(text("Paused").font(p.k.ty.small_medium).color(tint));
    }
    Some(status)
}

/// Saved meetings whose final pass waits, and those whose final pass
/// failed: a clickable "1 queued" / warning-count capsule that opens a menu
/// listing each meeting and why it needs attention.
fn queue_badge(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> Option<El> {
    let queue = ui.queue;
    if queue.waiting == 0 && queue.failed == 0 {
        return None;
    }
    let help = match (queue.waiting, queue.failed) {
        (0, _) => "Meetings whose final pass failed — click to inspect",
        (_, 0) => "Meetings waiting for their final pass — click to inspect",
        _ => "Meetings waiting for or failed on their final pass — click to inspect",
    };
    let mut badge = row()
        .key("queue")
        .gap(5.0)
        .center_y()
        .h(22.0)
        .px(8.0)
        .radius(11.0)
        .fill(p.k.c.bg_base)
        .hover(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .cursor(Cursor::Pointer)
        .help(help)
        .on_press(|ui: &mut Ui| ui.toggle_menu(Menu::Queue))
        .pressable();
    if queue.waiting > 0 {
        badge = badge
            .child(
                icon(&icons::CLOCK, 13.0)
                    .color(p.k.c.icon_muted)
                    .a11y_hidden(),
            )
            .child(
                text(format!("{} queued", queue.waiting))
                    .key(keys::QUEUED)
                    .font(p.k.ty.small_medium)
                    .color(p.muted()),
            );
    }
    if queue.failed > 0 {
        let warning = p.paused();
        badge = badge
            .child(icon(&kit_icons::WARNING, 13.0).color(warning).a11y_hidden())
            .child(
                text(queue.failed.to_string())
                    .key(keys::ATTENTION)
                    .label(format!("{} need attention", queue.failed))
                    .font(p.k.ty.small_medium)
                    .color(warning),
            );
    }

    let mut failed = Vec::new();
    let mut waiting = Vec::new();
    for meeting in ui.catalog.meetings.iter() {
        if meeting.origin != Origin::Attune {
            continue;
        }
        let title = if meeting.title.trim().is_empty() {
            "Untitled meeting".to_string()
        } else {
            meeting.title.trim().to_string()
        };
        match &meeting.status {
            Status::Failed(reason) => {
                let desc = if reason.trim().is_empty() {
                    "Final pass failed".to_string()
                } else {
                    reason.trim().to_string()
                };
                failed.push((meeting.id, title, desc));
            }
            Status::Live => {
                let desc = match ui.finishing(meeting.id) {
                    Some(Some(pct)) => format!("Final pass running ({pct}%)"),
                    Some(None) => "Final pass running…".to_string(),
                    None => "Waiting for final pass".to_string(),
                };
                waiting.push((meeting.id, title, desc));
            }
            Status::Interrupted => {
                let desc = match ui.finishing(meeting.id) {
                    Some(Some(pct)) => format!("Final pass running ({pct}%)"),
                    Some(None) => "Final pass running…".to_string(),
                    None => "Interrupted — waiting for final pass".to_string(),
                };
                waiting.push((meeting.id, title, desc));
            }
            Status::Recording | Status::Final => {}
        }
    }

    let mut menu = KitMenu::new(keys::QUEUE_MENU)
        .gutter(4.0)
        .min_width(280.0)
        .open(ui.menu == Some(Menu::Queue))
        .on_close(|ui: &mut Ui| ui.menu = None);
    if !failed.is_empty() {
        menu = menu.group_label("Needs attention");
        for (id, title, reason) in &failed {
            let id = *id;
            menu = menu.item(
                MenuItem::new(title.clone())
                    .description(reason.clone())
                    .on_select(move |ui: &mut Ui| {
                        ui.menu = None;
                        ui.open_meeting(id, None);
                    }),
            );
        }
    }
    if !waiting.is_empty() {
        if !failed.is_empty() {
            menu = menu.separator();
        }
        menu = menu.group_label("Final pass queue");
        for (id, title, desc) in &waiting {
            let id = *id;
            menu = menu.item(
                MenuItem::new(title.clone())
                    .description(desc.clone())
                    .on_select(move |ui: &mut Ui| {
                        ui.menu = None;
                        ui.open_meeting(id, None);
                    }),
            );
        }
    }

    Some(
        menu.trigger(badge)
            .build_moving(Placement::BottomStart, p, layer),
    )
}

/// Record; or, while a meeting runs, Pause or Resume and Stop beside the
/// input level, in one tray. Record is the
/// screen's one accent (Hex's design system, rule 3). When one set of
/// controls replaces another, each morphs into the next in place while the
/// tray glides to its new width (`Paint::morph_transition`).
fn transport(ui: &Ui, p: Paint) -> Option<El> {
    let phase = &ui.snapshot.phase;
    // The New meeting card already has the screen's primary Record button.
    if ui.page == Page::Live && ui.shows_setup() {
        return None;
    }
    let tray = row()
        .key("transport")
        .gap(2.0)
        .padding(2.0)
        .center_y()
        .radius(p.k.radius.md)
        .fill(p.k.c.bg_base)
        .border(p.hair, p.k.c.border_weak);
    Some(match phase {
        Phase::Preparing | Phase::Recording | Phase::Paused => {
            let paused = *phase == Phase::Paused;
            let (key, glyph, label, command) = if paused {
                (keys::RESUME, &icons::PLAY, "Resume", Command::Resume)
            } else {
                (keys::PAUSE, &icons::PAUSE, "Pause", Command::Pause)
            };
            tray.child(
                IconButton::new(glyph)
                    .variant(IconButtonVariant::Ghost)
                    .label(label)
                    .help(label)
                    .disabled(*phase == Phase::Preparing)
                    .on_press(move |ui: &mut Ui| ui.send(command.clone()))
                    .build(p.k)
                    .pressable()
                    .key(key)
                    .transition(p.morph_transition()),
            )
            .child(
                IconButton::new(&icons::STOP)
                    .variant(IconButtonVariant::Ghost)
                    .label("Stop")
                    .help("Stop recording")
                    .on_press(|ui: &mut Ui| ui.send(Command::Stop))
                    .build(p.k)
                    .pressable()
                    .key(keys::STOP)
                    .transition(p.morph_transition()),
            )
            .child(
                ui.meters
                    .meter_el(
                        p,
                        keys::LEVEL,
                        *phase == Phase::Recording && !ui.backgrounded,
                    )
                    .ml(6.0)
                    .mr(8.0)
                    .transition(p.morph_transition()),
            )
        }
        Phase::Idle | Phase::Saved | Phase::Failed(_) | Phase::Stopping | Phase::Finalizing => {
            let red = p.recording();
            if let Some(continuable) = ui.continuable() {
                return Some(continue_controls(tray, continuable, p));
            }
            tray.child(
                Button::new("Record")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .label_with(move |font, ink| {
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(el().size(8.0, 8.0).radius(4.0).fill(red))
                            .child(text("Record").font(font).color(ink))
                    })
                    // Saving the last meeting: the next waits until it is saved.
                    .disabled(phase.is_active())
                    .help("Start recording")
                    .on_press(|ui: &mut Ui| ui.record())
                    .build(p.k)
                    .pressable()
                    .key(keys::RECORD)
                    .transition(p.morph_transition()),
            )
        }
    })
}

/// Continue, on a saved meeting of this app's: Continue is the accent, with
/// the recording dot. New meeting lives in the sidebar.
fn continue_controls(
    tray: El,
    continuable: Result<attune_core::transcript::MeetingId, &str>,
    p: Paint,
) -> El {
    let red = p.recording();
    let help = match continuable {
        Ok(_) => "Record more of this meeting",
        Err(why) => why,
    };
    tray.child(
        Button::new("Continue")
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .label_with(move |font, ink| {
                row()
                    .gap(6.0)
                    .center_y()
                    .child(el().size(8.0, 8.0).radius(4.0).fill(red))
                    .child(text("Continue").font(font).color(ink))
            })
            .disabled(continuable.is_err())
            .help(help)
            .on_press(|ui: &mut Ui| ui.ask_continue())
            .build(p.k)
            .pressable()
            .key(keys::CONTINUE)
            .transition(p.morph_transition()),
    )
}

/// Read-only badge showing what the active meeting is recording (e.g. "EN · Call").
/// Hidden while idle because Language and Source are configured on the New meeting card.
fn source_badge(ui: &Ui, p: Paint) -> Option<El> {
    if !ui.snapshot.phase.is_active() {
        return None;
    }
    let language = ui.snapshot.language;
    let capture = ui.capture();
    let mut summary = language.code().to_uppercase();
    if let Some(capture) = capture {
        summary.push_str(" · ");
        summary.push_str(super::setup::source_name(capture));
    }
    Some(
        row()
            .key("source-button")
            .label(summary.clone())
            .help("What this meeting records")
            .h(24.0)
            .px(8.0)
            .gap(5.0)
            .center_y()
            .child(icon(&icons::MIC, 13.0).color(p.muted()).a11y_hidden())
            .child(
                text(summary)
                    .font(p.k.ty.small_medium)
                    .color(p.muted())
                    .a11y_hidden(),
            ),
    )
}

/// The transcript's search field, while search is open ("Search
/// transcript"); Escape in it closes it.
fn filter(ui: &Ui, p: Paint) -> El {
    TextInput::new(&ui.filter)
        .label("Search transcript")
        .placeholder("Search transcript")
        .leading_icon(&kit_icons::MAGNIFYING_GLASS)
        .width(Some(180.0))
        .on_edit(|ui: &mut Ui| &mut ui.filter)
        .on_key(|ui: &mut Ui, event, _| {
            let escape = event.key == Key::Escape;
            if escape {
                ui.toggle_search();
            }
            escape
        })
        .build(p.k)
        .key(keys::FILTER)
}

/// An icon button that shows whether its thing is open: filled while on.
fn toggle(glyph: &'static rune::Icon, on: bool, label: &str, help: &str) -> IconButton {
    IconButton::new(glyph)
        .variant(if on {
            IconButtonVariant::Neutral
        } else {
            IconButtonVariant::Ghost
        })
        .expanded(on)
        .label(label)
        .help(help)
}

/// Opens the mini window, or closes it, and shows whether it is open.
fn mini_button(ui: &Ui, p: Paint) -> El {
    toggle(
        &icons::MINI_WINDOW,
        ui.mini_open,
        "Mini window",
        "Mini window (⇧⌘M)",
    )
    .on_press_tx(|ui: &mut Ui, tx| ui.toggle_mini(tx))
    .build(p.k)
    .pressable()
    .key(keys::MINI_WINDOW)
}

/// "All speakers" or one voice's name, a menu of the meeting's voices:
/// the transcript shows only the chosen one's passages.
fn speaker_filter(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let snapshot = &ui.snapshot;
    let chosen = ui.speaker_filter();
    let title = chosen.map_or_else(
        || "All speakers".to_string(),
        |s| snapshot.speaker_name(Some(s)),
    );
    let trigger = Button::new(title)
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .icon(&icons::PERSON)
        .help("Show one speaker")
        .on_press(|ui: &mut Ui| ui.toggle_menu(Menu::SpeakerFilter))
        .build(p.k)
        .pressable()
        .key("speaker-filter-button");
    let mut menu = KitMenu::new(keys::SPEAKER_FILTER)
        .gutter(4.0)
        .min_width(180.0)
        .open(ui.menu == Some(Menu::SpeakerFilter))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(
            MenuItem::new("All speakers")
                .checked(chosen.is_none())
                .on_select(|ui: &mut Ui| ui.filter_speaker(None)),
        )
        .separator();
    for voice in ui.beam.speakers() {
        menu = menu.item(
            MenuItem::new(snapshot.speaker_name(Some(voice)))
                .lead(
                    el().size(8.0, 8.0)
                        .radius(4.0)
                        .fill(p.speaker(Some(voice)))
                        .a11y_hidden(),
                )
                .checked(chosen == Some(voice))
                .on_select(move |ui: &mut Ui| ui.filter_speaker(Some(voice))),
        );
    }
    menu.trigger(trigger)
        .build_moving(Placement::BottomEnd, p, layer)
}

fn sidebar_toggle(ui: &Ui, p: Paint) -> El {
    let help = if ui.sidebar {
        "Hide sidebar (⌃⌘S)"
    } else {
        "Show sidebar (⌃⌘S)"
    };
    toggle(&kit_icons::LAYOUT_LEFT, ui.sidebar, "Sidebar", help)
        .on_press_tx(|ui: &mut Ui, tx: &mut Tx| {
            tx.motion(motion::PANEL);
            ui.toggle_sidebar();
        })
        .build(p.k)
        .pressable()
        .key(keys::SIDEBAR_TOGGLE)
}

fn search_toggle(ui: &Ui, p: Paint) -> El {
    toggle(
        &kit_icons::MAGNIFYING_GLASS,
        ui.searching,
        "Search transcript",
        "Search transcript (⌘F)",
    )
    .on_press(|ui: &mut Ui| ui.toggle_search())
    .build(p.k)
    .pressable()
    .key(keys::SEARCH_TOGGLE)
}

fn side_panel_toggle(ui: &Ui, p: Paint) -> El {
    let help = if ui.side_panel {
        "Hide side panel (⌘I)"
    } else {
        "Show side panel (⌘I)"
    };
    toggle(&kit_icons::LAYOUT_RIGHT, ui.side_panel, "Side panel", help)
        .on_press_tx(|ui: &mut Ui, tx: &mut Tx| {
            tx.motion(motion::PANEL);
            ui.side_panel = !ui.side_panel;
        })
        .build(p.k)
        .pressable()
        .key(keys::SIDE_PANEL_TOGGLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titlebar_insets_clear_platform_window_controls() {
        let mut mac = ChromeInsets::default();
        mac.leading = 76.0;
        mac.height = 44.0;
        assert_eq!(leading(mac), 90.0);
        assert_eq!(trailing(mac), 10.0);

        let mut windows = ChromeInsets::default();
        windows.trailing = 138.0;
        windows.height = 44.0;
        assert_eq!(leading(windows), 16.0);
        assert_eq!(trailing(windows), 148.0);

        let headless = ChromeInsets::default();
        assert_eq!(leading(headless), BUTTONS_END + 14.0);
        assert_eq!(trailing(headless), 10.0);
    }
}
