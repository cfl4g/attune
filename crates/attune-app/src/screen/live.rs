//! The live page in the panel: the models' download while they are
//! missing, the speaker beam, the transcript, and the side panel
//! ([`panel`]) beside it when open: beam over transcript, side panel on
//! the right. The topic timeline ([`topics::timeline`]) goes under the
//! transcript row, inside the panel.

use rune::{El, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, Placement,
    Progress,
};
use rune_theme_opencode::icons;

use super::{Menu, MenuMotion, Ui, beam, keys, meeting, panel, topics, transcript};
use crate::models::DownloadStatus;
use crate::style::{Paint, Pressable, metrics};

pub(super) fn page(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let mut middle = row()
        .key("live-middle")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(
            col()
                .key("transcript-column")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .child(transcript::body(ui, p, layer)),
        );
    middle = middle.child(el().w(p.hair).h_full().fill(p.k.c.border_weak));
    middle = if ui.side_panel {
        // In from the strip's edge, the page reflowing beside it.
        middle.child(
            panel::side_panel(ui, p, layer)
                .transition(p.panel_transition(ui.side_panel_w - metrics::STRIP_W)),
        )
    } else {
        middle.child(panel::strip(ui, p))
    };
    let mut page = col()
        .key("live")
        .w_full()
        .h_full()
        .children(download(ui, p));
    if !ui.beam.is_empty() || beam::shows_pinned_you(ui) {
        page = page
            .child(beam::live(ui, p, layer))
            .child(el().h(p.hair).w_full().fill(p.k.c.border_weak));
    }
    page = page.child(middle);
    if let Some(timeline) = ui
        .shows_timeline
        .then(|| ui.shown_topics())
        .flatten()
        .and_then(|s| topics::timeline(ui, &s, p))
    {
        page = page
            .child(el().h(p.hair).w_full().fill(p.k.c.border_weak))
            .child(timeline);
    }
    page
}

/// The live page's overflow menu, at the title bar's end: how the
/// transcript reads, as a saved meeting's overflow menu has it.
pub(super) fn more(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let menu = KitMenu::new(keys::LIVE_MORE)
        .gutter(4.0)
        .min_width(220.0)
        .open(ui.menu == Some(Menu::More))
        .on_close(|ui: &mut Ui| ui.menu = None);
    meeting::view_items(menu, ui)
        .trigger(
            IconButton::new(&icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("More")
                .on_press(|ui: &mut Ui| ui.toggle_menu(Menu::More))
                .build(p.k)
                .pressable()
                .key("live-more-button"),
        )
        .build_moving(Placement::BottomEnd, p, layer)
}

/// The band at the page's top while the meeting language's models are
/// missing: how far their download has come, queued state, or why it stopped,
/// with Try again. The first launch opens on this window, so it shows where the
/// person looks.
fn download(ui: &Ui, p: Paint) -> Option<El> {
    let progress = ui.download.as_ref()?;
    let language = progress.language.name();
    let mut band = row()
        .key(keys::DOWNLOAD)
        .w_full()
        .px(metrics::GUTTER)
        .py(10.0)
        .gap(16.0)
        .center_y()
        .fill(p.k.c.layer_01);
    match (&progress.status, &progress.failure) {
        (DownloadStatus::Downloading, _) => {
            band = band
                .child(
                    text(format!(
                        "Downloading the models for {language} meetings: {} of {}",
                        size(progress.have),
                        size(progress.total)
                    ))
                    .key("download-status")
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .truncate(),
                )
                .child(el().grow(1.0))
                .child(
                    Progress::new(Some(progress.fraction()))
                        .build(p.k)
                        .key("download-progress")
                        .w(200.0),
                );
        }
        (DownloadStatus::Queued { waiting_for }, _) => {
            band = band
                .child(
                    text(format!("Models for {language} meetings"))
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .truncate(),
                )
                .child(el().grow(1.0))
                .child(
                    text("Queued")
                        .key("download-status")
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .help(format!("Waiting for {waiting_for}")),
                );
        }
        (DownloadStatus::Idle, Some(reason)) => {
            band = band
                .child(
                    text(format!(
                        "The models for {language} meetings did not download: {reason}"
                    ))
                    .key("download-status")
                    .font(p.k.ty.small)
                    .color(p.k.c.danger.fg)
                    .truncate()
                    .shrink(),
                )
                .child(el().grow(1.0))
                .child(
                    Button::new("Try again")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|ui: &mut Ui| ui.retry_download())
                        .build(p.k)
                        .pressable()
                        .key(keys::DOWNLOAD_RETRY),
                );
        }
        (DownloadStatus::Idle, None) => {
            band = band
                .child(
                    text(format!(
                        "The models for {language} meetings are not downloaded"
                    ))
                    .key("download-status")
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .truncate()
                    .shrink(),
                )
                .child(el().grow(1.0))
                .child(
                    Button::new("Download")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|ui: &mut Ui| ui.retry_download())
                        .build(p.k)
                        .pressable()
                        .key(keys::DOWNLOAD_RETRY),
                );
        }
    }
    Some(band)
}

/// Bytes as a person reads a download: "312 MB", "1.6 GB".
fn size(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    let mb = bytes as f64 / MB;
    if mb < 1_000.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{:.1} GB", mb / 1_000.0)
    }
}
