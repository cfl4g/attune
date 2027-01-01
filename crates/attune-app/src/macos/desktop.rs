//! The [`Desktop`] the app signals through: UserNotifications for the
//! notifications and the Dock tile for the bar and the badge.
//!
//! Notifications are Rune's (`rune-notify`, `crates/rune-notify/src/mac.rs`
//! at the pinned Rune rev): a silent banner with the meeting and pass in
//! its user info, and a click handed back from the notification centre's
//! delegate. Asking is here, with the same option Rune asks for (alerts
//! only: no sound, no badge from the notification centre), so the window
//! hears the answer. macOS only lets a bundled app ask or post
//! (`rune_notify::available`); elsewhere (`cargo run`) the answer is no.
//!
//! The bar is the Dock tile's content view while a pass runs: the app's
//! icon with a progress bar on a white track along its foot, redrawn only
//! when the share
//! changes (`NSDockTile::display`); without a pass the tile goes back to
//! the icon. The badge is the tile's badge label. AppKit's, on the main
//! thread, where the window's `poll` runs.

use std::sync::Mutex;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_app_kit::{
    NSApplication, NSBox, NSBoxType, NSColor, NSImageScaling, NSImageView, NSPasteboard,
    NSPasteboardTypeString, NSProgressIndicator, NSProgressIndicatorStyle, NSTitlePosition,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::notify::{Desktop, Dock, Notice, Opens};

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

/// `UNAuthorizationOptionAlert`: banners only, as Rune asks.
const ALERT: usize = 1 << 2;

/// The bar's place on the tile, as shares of its side: along the foot,
/// inside the icon's rounded square, on a white track, since the system's
/// blue bar alone barely shows on the icon's blue (seen in a render of the
/// view at 42%).
const BAR_INSET: f64 = 0.14;
const BAR_FOOT: f64 = 0.12;
const BAR_HEIGHT: f64 = 0.12;
/// The track's ends beside the bar, as a share of its height.
const TRACK_PAD: f64 = 0.25;

/// Notifications and the Dock in the app.
#[derive(Default)]
pub struct MacDesktop {
    /// The tile's view and its bar, made the first time a pass runs.
    tile: Option<(Retained<NSImageView>, Retained<NSProgressIndicator>)>,
}

impl MacDesktop {
    fn tile(
        &mut self,
        app: &NSApplication,
        mtm: MainThreadMarker,
    ) -> Option<&(Retained<NSImageView>, Retained<NSProgressIndicator>)> {
        if self.tile.is_none() {
            let icon = app.applicationIconImage()?;
            let size = app.dockTile().size();
            let view = NSImageView::imageViewWithImage(&icon, mtm);
            view.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), size));
            view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            let track_frame = NSRect::new(
                NSPoint::new(size.width * BAR_INSET, size.height * BAR_FOOT),
                NSSize::new(
                    size.width * (1.0 - 2.0 * BAR_INSET),
                    size.height * BAR_HEIGHT,
                ),
            );
            let track = NSBox::initWithFrame(mtm.alloc(), track_frame);
            track.setBoxType(NSBoxType::Custom);
            track.setTitlePosition(NSTitlePosition::NoTitle);
            track.setBorderWidth(0.0);
            track.setCornerRadius(track_frame.size.height / 2.0);
            track.setFillColor(&NSColor::colorWithWhite_alpha(1.0, 0.92));
            view.addSubview(&track);
            let pad = track_frame.size.height * TRACK_PAD;
            let bar_frame = NSRect::new(
                NSPoint::new(track_frame.origin.x + pad, track_frame.origin.y),
                NSSize::new(track_frame.size.width - 2.0 * pad, track_frame.size.height),
            );
            let bar = NSProgressIndicator::initWithFrame(mtm.alloc(), bar_frame);
            bar.setStyle(NSProgressIndicatorStyle::Bar);
            bar.setIndeterminate(false);
            bar.setMinValue(0.0);
            bar.setMaxValue(100.0);
            view.addSubview(&bar);
            self.tile = Some((view, bar));
        }
        self.tile.as_ref()
    }
}

impl Desktop for MacDesktop {
    fn ask(&mut self, answer: Box<dyn FnOnce(bool) + Send>) {
        let class = AnyClass::get(c"UNUserNotificationCenter");
        let Some(class) = class.filter(|_| rune_notify::available()) else {
            answer(false);
            return;
        };
        let answer = Mutex::new(Some(answer));
        let handler = RcBlock::new(move |allowed: Bool, _error: *mut AnyObject| {
            let answer = answer.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(answer) = answer {
                answer(allowed.as_bool());
            }
        });
        // SAFETY: `currentNotificationCenter` returns the process's
        // notification centre, which a bundled app has (checked above);
        // `requestAuthorizationWithOptions:completionHandler:` takes an
        // NSUInteger and a `void (^)(BOOL, NSError *)` block, which it
        // copies and calls once on a queue of its own; the block's state
        // is a Mutex of a Send closure.
        unsafe {
            let center: *mut AnyObject = msg_send![class, currentNotificationCenter];
            let _: () = msg_send![
                center,
                requestAuthorizationWithOptions: ALERT,
                completionHandler: &*handler
            ];
        }
    }

    fn post(&mut self, notice: &Notice) {
        let mut notification =
            rune_notify::Notification::new(&notice.id, &notice.title).body(&notice.body);
        for (key, value) in notice.opens.info() {
            notification = notification.info(key, value);
        }
        rune_notify::post(&notification);
    }

    fn on_click(&mut self, click: Box<dyn Fn(Opens) + Send + Sync>) {
        rune_notify::on_click(move |clicked| {
            if let Some(opens) = Opens::from_info(&clicked.info) {
                click(opens);
            }
        });
    }

    fn show(&mut self, dock: Dock) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let tile = app.dockTile();
        let badge = (dock.badge > 0).then(|| NSString::from_str(&dock.badge.to_string()));
        tile.setBadgeLabel(badge.as_deref());
        match dock.progress {
            Some(share) => {
                if let Some((view, bar)) = self.tile(&app, mtm) {
                    bar.setDoubleValue(f64::from(share));
                    tile.setContentView(Some(view));
                }
            }
            None => tile.setContentView(None),
        }
        tile.display();
    }

    fn copy(&mut self, text: &str) {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        let value = NSString::from_str(text);
        // SAFETY: `NSPasteboardTypeString` is an immutable AppKit string constant.
        let string_type = unsafe { NSPasteboardTypeString };
        pasteboard.setString_forType(&value, string_type);
    }
}
