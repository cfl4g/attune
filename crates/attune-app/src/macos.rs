//! The macOS shell: the menu bar status item on the main run loop beside
//! Rune's event loop, the app bundle's identity, the permissions
//! (`permissions.rs`), installing an update (`update.rs`), adding
//! reminders (`reminders.rs`), reading the calendar's events around now
//! (`calendar.rs`), and notifications and the Dock icon's
//! progress and badge (`desktop.rs`).
//!
//! The status item follows Hex's `src/macos_rune/status_item.rs`
//! (anomalyco/hex@e8cbeb9): an Objective-C target class whose methods
//! forward to Rust, the menu's delegate rebuilding it in `menuNeedsUpdate:`
//! just before it opens, and the controller kept in a main-thread
//! `thread_local` for the app's life. Hex keeps one fixed item per row and
//! hides or retitles them; Attune's menu is short, so it is rebuilt whole
//! from `shell::menu` each time, and each item's tag indexes the actions of
//! that build.
//!
//! Hex drains status actions from a channel on a main-loop pump timer
//! (`src/macos_rune/wake.rs`) because it also drives a HUD. Attune has no
//! HUD yet, so an action goes straight to `act`, which `main.rs` routes to
//! the session or to `AppHandle`.
//!
//! The item shows the logo's mark as an 18 point template image, which
//! AppKit tints for a light or dark menu bar, as Hex's `status_bar_icon`
//! does; a recording or paused meeting adds a symbol beside it. The mark is
//! the white speech bubble of the app's icon (`app/Attune.icns`), with its
//! blue square and bars cut out.

#![allow(
    unsafe_code,
    reason = "AppKit bridge; every unsafe block has a SAFETY comment"
)]

pub mod ble;
pub mod calendar;
pub mod desktop;
pub mod permissions;
pub mod reminders;
pub mod update;

use std::cell::RefCell;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSImage, NSMenu, NSMenuDelegate, NSMenuItem,
    NSRunningApplication, NSStatusBar, NSStatusItem,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSBundle, NSData, NSDate, NSFileManager, NSObject,
    NSSearchPathDirectory, NSSearchPathDomainMask, NSSize, NSString, NSTimeZone,
};

use crate::shell::{MenuEntry, StatusAction};

/// The menu bar mark, 36 pixels square: 18 points at 2x.
const MARK_PNG: &[u8] = include_bytes!("../assets/menubar-mark@2x.png");
const MARK_POINTS: f64 = 18.0;
/// The app icon, which the bundle names in its Info.plist. A binary run
/// outside a bundle sets it itself, or the Dock shows a generic one.
const APP_ICON_ICNS: &[u8] = include_bytes!("../../../app/Attune.icns");

struct TargetIvars {
    menu: Box<dyn Fn() -> Vec<MenuEntry>>,
    act: Box<dyn Fn(StatusAction)>,
    /// The actions of the menu's current build, indexed by item tag.
    actions: RefCell<Vec<StatusAction>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class adds no Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TargetIvars]
    struct StatusTarget;

    // SAFETY: NSObjectProtocol has no extra requirements.
    unsafe impl NSObjectProtocol for StatusTarget {}

    // SAFETY: the one method below matches the protocol's signature.
    unsafe impl NSMenuDelegate for StatusTarget {
        /// The menu is about to open: build it from the current state.
        // SAFETY: `menuNeedsUpdate:` takes the menu and returns nothing.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            self.rebuild(menu);
        }
    }

    impl StatusTarget {
        // SAFETY: the selector takes one menu item and returns nothing.
        #[unsafe(method(chooseItem:))]
        fn choose_item(&self, sender: &NSMenuItem) {
            let action = usize::try_from(sender.tag())
                .ok()
                .and_then(|index| self.ivars().actions.borrow().get(index).copied());
            if let Some(action) = action {
                (self.ivars().act)(action);
            }
        }
    }
);

impl StatusTarget {
    fn new(
        menu: Box<dyn Fn() -> Vec<MenuEntry>>,
        act: Box<dyn Fn(StatusAction)>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars {
            menu,
            act,
            actions: RefCell::new(Vec::new()),
        });
        // SAFETY: NSObject's designated initializer, called once on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }

    /// Replaces `menu`'s items with a fresh build of `shell::menu`.
    fn rebuild(&self, menu: &NSMenu) {
        let mtm = self.mtm();
        let entries = (self.ivars().menu)();
        let mut actions = Vec::new();
        menu.removeAllItems();
        for entry in entries {
            let item = match entry {
                MenuEntry::Separator => NSMenuItem::separatorItem(mtm),
                MenuEntry::Item { title, action } => {
                    let item = menu_item(&title, mtm);
                    // The menu doesn't enable items itself, so an item
                    // without an action is dimmed here.
                    item.setEnabled(action.is_some());
                    if let Some(action) = action {
                        // SAFETY: `chooseItem:` is the target's method with
                        // the `(id)sender` signature AppKit calls menu actions with.
                        unsafe { item.setAction(Some(sel!(chooseItem:))) };
                        // SAFETY: the target lives in STATUS for the app's
                        // life, outliving the item's weak reference to it.
                        unsafe { item.setTarget(Some(self)) };
                        item.setTag(actions.len() as isize);
                        actions.push(action);
                    }
                    item
                }
            };
            menu.addItem(&item);
        }
        *self.ivars().actions.borrow_mut() = actions;
    }
}

struct Controller {
    item: Retained<NSStatusItem>,
    _menu: Retained<NSMenu>,
    _target: Retained<StatusTarget>,
}

thread_local! {
    static STATUS: RefCell<Option<Controller>> = const { RefCell::new(None) };
}

/// Puts the status item in the menu bar. Must run on the main thread.
pub fn install(
    menu: Box<dyn Fn() -> Vec<MenuEntry>>,
    act: Box<dyn Fn(StatusAction)>,
) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("the status item needs the main thread")?;
    let target = StatusTarget::new(menu, act, mtm);
    let ns_menu = NSMenu::new(mtm);
    // `rebuild` enables each item by whether it has an action; AppKit's
    // automatic validation would also want `validateMenuItem:`.
    ns_menu.setAutoenablesItems(false);
    target.rebuild(&ns_menu);
    ns_menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));

    // -1: NSVariableStatusItemLength, so a recording's symbol fits.
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0);
    let button = item.button(mtm).ok_or("the status item has no button")?;
    let mark = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(MARK_PNG))
        .ok_or("the menu bar mark does not decode")?;
    mark.setSize(NSSize::new(MARK_POINTS, MARK_POINTS));
    mark.setTemplate(true);
    mark.setAccessibilityDescription(Some(&NSString::from_str("Attune")));
    button.setImage(Some(&mark));
    if NSBundle::mainBundle().bundleIdentifier().is_none()
        && let Some(icon) =
            NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(APP_ICON_ICNS))
    {
        // SAFETY: an NSImage is what the property takes; the main thread.
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&icon)) };
    }
    item.setMenu(Some(&ns_menu));
    STATUS.with(|status| {
        *status.borrow_mut() = Some(Controller {
            item,
            _menu: ns_menu,
            _target: target,
        });
    });
    Ok(())
}

/// Sets the text beside the status item's mark, when it differs.
pub fn set_title(title: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    STATUS.with(|status| {
        if let Some(button) = status.borrow().as_ref().and_then(|c| c.item.button(mtm))
            && button.title().to_string() != title
        {
            button.setTitle(&NSString::from_str(title));
        }
    });
}

fn menu_item(title: &str, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    // SAFETY: a plain item: no action yet, so nothing for AppKit to call.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            None,
            &NSString::new(),
        )
    }
}

/// Retitles the app menu's items that name the app (`shell::app_menu_title`)
/// with `app`. The app menu is the menu bar's first menu.
pub fn name_app_menu(app: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(menu) = NSApplication::sharedApplication(mtm)
        .mainMenu()
        .and_then(|bar| bar.itemAtIndex(0))
        .and_then(|item| item.submenu())
    else {
        return;
    };
    for item in (0..menu.numberOfItems()).filter_map(|index| menu.itemAtIndex(index)) {
        let title = item
            .action()
            .and_then(|action| crate::shell::app_menu_title(app, action.name().to_str().ok()?));
        if let Some(title) = title {
            item.setTitle(&NSString::from_str(&title));
        }
    }
}

/// The bundle's name (`CFBundleName`), when running from an app bundle.
pub fn bundle_name() -> Option<String> {
    let name =
        NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str("CFBundleName"))?;
    Some(name.downcast::<NSString>().ok()?.to_string())
}

/// `~/Library/Application Support/<bundle identifier>`, or `…/attune-app`
/// outside a bundle, so a development build never shares a lock or data
/// with the installed app.
pub fn support_dir() -> Option<PathBuf> {
    let base = NSFileManager::defaultManager()
        .URLsForDirectory_inDomains(
            NSSearchPathDirectory::ApplicationSupportDirectory,
            NSSearchPathDomainMask::UserDomainMask,
        )
        .firstObject()?
        .path()?
        .to_string();
    let name = NSBundle::mainBundle()
        .bundleIdentifier()
        .map_or_else(|| "attune-app".to_owned(), |id| id.to_string());
    Some(PathBuf::from(base).join(name))
}

/// The person's first preferred language as a full tag (`da-DK`): the first
/// entry of `NSLocale.preferredLanguages`, which apps opened from Finder see
/// without `LANG`. Hex's `macos_preferred_locale` (`src/desktop/i18n.rs`,
/// anomalyco/hex@e8cbeb9).
pub fn preferred_locale() -> Option<String> {
    let class = objc2::runtime::AnyClass::get(c"NSLocale")?;
    // SAFETY: `+[NSLocale preferredLanguages]` takes nothing and returns an
    // NSArray of NSString, never nil on a running system; a nil result
    // still decodes as `None`.
    let languages: Option<Retained<NSArray<NSString>>> =
        unsafe { msg_send![class, preferredLanguages] };
    Some(languages?.firstObject()?.to_string())
}

/// Seconds east of UTC at `unix` seconds in the system's time zone.
pub fn utc_offset(unix: i64) -> i64 {
    let date = NSDate::dateWithTimeIntervalSince1970(unix as f64);
    NSTimeZone::localTimeZone().secondsFromGMTForDate(&date) as i64
}

/// Brings the other running copy of this app forward. Outside a bundle
/// there is no
/// identifier to find it by, and nothing happens.
pub fn activate_other_instance() {
    let Some(id) = NSBundle::mainBundle().bundleIdentifier() else {
        return;
    };
    let own = std::process::id();
    for app in NSRunningApplication::runningApplicationsWithBundleIdentifier(&id) {
        // SAFETY: `processIdentifier` takes nothing and returns a pid_t (i32).
        let pid: i32 = unsafe { msg_send![&*app, processIdentifier] };
        if u32::try_from(pid).is_ok_and(|pid| pid != own) {
            app.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    }
}

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

/// Whether Attune is registered to launch at login (`SMAppService.mainAppService`).
pub fn launch_at_login_enabled() -> bool {
    let Some(class) = objc2::runtime::AnyClass::get(c"SMAppService") else {
        return false;
    };
    // SAFETY: `+[SMAppService mainAppService]` takes nothing and returns an
    // SMAppService singleton on macOS 13+.
    let service: Option<Retained<NSObject>> = unsafe { msg_send![class, mainAppService] };
    let Some(service) = service else {
        return false;
    };
    // SAFETY: `-[SMAppService status]` returns an NSInteger (`SMAppServiceStatus`:
    // 0 = NotRegistered, 1 = Enabled, 2 = RequiresApproval, 3 = NotFound).
    let status: isize = unsafe { msg_send![&*service, status] };
    status == 1
}

/// Registers or unregisters Attune as a login item via `SMAppService.mainAppService`.
pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    let class = objc2::runtime::AnyClass::get(c"SMAppService")
        .ok_or_else(|| "SMAppService is unavailable".to_string())?;
    // SAFETY: `+[SMAppService mainAppService]` takes nothing and returns an
    // SMAppService singleton on macOS 13+.
    let service: Option<Retained<NSObject>> = unsafe { msg_send![class, mainAppService] };
    let service = service.ok_or_else(|| "SMAppService.mainAppService returned nil".to_string())?;
    let mut error: *mut objc2_foundation::NSError = std::ptr::null_mut();
    // SAFETY: `registerAndReturnError:` and `unregisterAndReturnError:` take
    // an out-pointer to `NSError*` and return BOOL.
    let ok: bool = unsafe {
        if enabled {
            msg_send![&*service, registerAndReturnError: &mut error]
        } else {
            msg_send![&*service, unregisterAndReturnError: &mut error]
        }
    };
    if ok {
        Ok(())
    } else {
        // SAFETY: `error` was populated by Objective-C when `ok` is false, or left null.
        if let Some(err) = unsafe { error.as_ref() } {
            Err(err.localizedDescription().to_string())
        } else {
            Err("could not update login item".to_string())
        }
    }
}
