//! An alert told at once: when the alerts' thread raises a new alert while
//! the meeting records, a toast in the window's corner names the rule that
//! fired, with its condition, for eight seconds. Show rolls the live transcript to the passage
//! that met it, as the title bar's count does; the close button dismisses
//! it. A newer alert takes its place and starts the eight seconds again.
//!
//! The toast is rune-kit's `Toast` in its `ToastRegion`, mounted as an
//! overlay. Hex's window has no toast; it is the kit's notification.

use std::sync::Arc;
use std::time::Duration;

use attune_agents::AlertSnapshot;
use attune_core::alerts::Alert;
use attune_core::time::StreamTime;
use rune::{El, Tx, icon};
use rune_kit::{Toast, ToastRegion};
use rune_theme_opencode::icons;

use super::{Page, Ui, keys};
use crate::style::Paint;

/// How long the toast shows.
pub const NOTICE_SECONDS: f64 = 8.0;

/// The alert being told.
pub(super) struct AlertNotice {
    alert: Alert,
    /// When it goes; set by the first `poll` that sees it.
    until: Option<f64>,
}

impl Ui {
    /// Takes `latest` as the alerts' publication. When it holds more alerts
    /// of the same meeting than the last did, the newest is told; a
    /// meeting's first publication (a continued meeting's saved alerts) is
    /// not.
    pub(super) fn take_alerts(&mut self, latest: Arc<AlertSnapshot>) {
        let before = &self.intelligence.alert_snapshot;
        let grew = latest.meeting.is_some()
            && latest.meeting == before.meeting
            && latest.alerts.len() > before.alerts.len();
        if let Some(alert) = latest.alerts.last().filter(|_| grew) {
            self.alert_notice = Some(AlertNotice {
                alert: alert.clone(),
                until: None,
            });
            if let Some(meeting) = latest.meeting {
                self.notify_live_alert(meeting, alert);
            }
        }
        self.intelligence.alert_snapshot = latest;
    }

    /// The toast goes [`NOTICE_SECONDS`] after it first showed. True when
    /// it went now, so the view runs without it. From `poll`.
    pub(super) fn end_alert_notice(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let Some(notice) = &mut self.alert_notice else {
            return false;
        };
        let until = *notice.until.get_or_insert(clock + NOTICE_SECONDS);
        if clock < until {
            tx.wake_after(Duration::from_secs_f64(until - clock));
            return false;
        }
        self.alert_notice = None;
        true
    }

    /// Rolls the live transcript to the passage an alert raised at `at`.
    pub(super) fn show_live_alert(&mut self, at: StreamTime, tx: &mut Tx) {
        self.page = Page::Live;
        self.jump_to(at, tx);
    }
}

/// The toast while an alert is told, in its region.
pub(super) fn toast(ui: &Ui, p: Paint) -> Option<El> {
    let notice = ui.alert_notice.as_ref()?;
    let at = notice.alert.at;
    let info = p.k.c.info;
    let mut toast = Toast::new(
        keys::ALERT_NOTICE,
        format!("Alert: {}", notice.alert.title()),
    );
    if let Some(when) = notice.alert.detail() {
        toast = toast.description(when.to_string());
    }
    let toast = toast
        .lead(icon(&icons::OUTLINE_EYE, 16.0).color(info.icon))
        .action(p.k, "Show", true, move |ui: &mut Ui, tx: &mut Tx| {
            ui.alert_notice = None;
            ui.show_live_alert(at, tx);
        })
        .on_close(|ui: &mut Ui| ui.alert_notice = None)
        .build(p.k);
    Some(ToastRegion::new().toast(toast).build(p.k))
}
