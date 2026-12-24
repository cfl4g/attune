//! Reads and asks for the microphone and system-audio permissions.
//!
//! Copied from Hex (anomalyco/hex@e8cbeb9; see `THIRD_PARTY_NOTICES.md`):
//! - the microphone through `AVCaptureDevice`, found at run time so
//!   AVFoundation needs no bindings crate (`microphone_state` and
//!   `request_microphone` in `src/desktop/onboarding.rs`);
//! - system audio through the System Audio Recording consent process taps
//!   need, read with the private TCC calls Hex uses, or Screen Recording for
//!   the ScreenCaptureKit fallback (`system_audio_authorization`,
//!   `request_system_audio_access` and `system_audio_permitted` in
//!   `src/meeting/macos.rs`). When TCC can't be read, Hex lets the tap try
//!   and macOS ask, and so does this.
//!
//! Hex loads TCC with the `libc` crate; Attune declares the two `dlfcn`
//! calls itself rather than add a dependency for them.

use std::ffi::{c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock};

use block2::RcBlock;
use objc2::msg_send;
use objc2::runtime::{AnyClass, Bool};
use objc2_foundation::NSString;

use crate::permissions::{Access, Permission, Permissions};

/// Reads every permission now. Any thread.
pub fn read() -> Permissions {
    Permissions {
        microphone: microphone(),
        system_audio: system_audio(),
    }
}

/// Shows macOS's prompt for each of `permissions` still undecided, one after
/// the other: the next is asked when the person answers the one before.
/// For system audio refused as a tap, asks for Screen Recording instead,
/// which macOS asks about at most once. Returns at once. Any thread.
pub fn request(permissions: &[Permission]) {
    let Some((first, rest)) = permissions.split_first() else {
        return;
    };
    let rest = rest.to_vec();
    match first {
        Permission::Microphone => request_microphone(move || request(&rest)),
        Permission::SystemAudio => {
            if !request_system_audio() {
                request_screen_recording();
            }
            request(&rest);
        }
    }
}

// --- Microphone -----------------------------------------------------------

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: &'static NSString;
}

fn capture_device() -> Option<&'static AnyClass> {
    AnyClass::get(c"AVCaptureDevice")
}

fn microphone() -> Access {
    let Some(class) = capture_device() else {
        return Access::NotAsked;
    };
    // SAFETY: a class method taking an AVMediaType (an NSString constant
    // AVFoundation exports) and returning AVAuthorizationStatus (NSInteger).
    let status: isize =
        unsafe { msg_send![class, authorizationStatusForMediaType: AVMediaTypeAudio] };
    // AVAuthorizationStatus: 0 not determined, 1 restricted, 2 denied, 3 authorized.
    match status {
        0 => Access::NotAsked,
        3 => Access::Granted,
        _ => Access::Denied,
    }
}

/// Asks for the microphone; `then` runs once the person answers.
fn request_microphone(then: impl FnOnce() + Send + 'static) {
    let Some(class) = capture_device() else {
        then();
        return;
    };
    let then = Mutex::new(Some(then));
    let handler = RcBlock::new(move |_granted: Bool| {
        if let Some(then) = then.lock().ok().and_then(|mut then| then.take()) {
            then();
        }
    });
    // SAFETY: a class method taking an AVMediaType and a `void (^)(BOOL)`
    // completion block, which AVFoundation copies before returning and may
    // call on any thread; the block's state is Send behind its Mutex.
    unsafe {
        let _: () = msg_send![
            class,
            requestAccessForMediaType: AVMediaTypeAudio,
            completionHandler: &*handler
        ];
    }
}

// --- System audio ---------------------------------------------------------

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// `<dlfcn.h>`'s RTLD_NOW on macOS.
const RTLD_NOW: c_int = 2;

type TccPreflight = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;
type TccRequest = unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void);

struct Tcc {
    preflight: TccPreflight,
    request: TccRequest,
}

/// The System Audio Recording consent, as TCC reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapConsent {
    Granted,
    Denied,
    NotDetermined,
    /// TCC's private calls are missing: let the tap try and macOS ask.
    Unknown,
}

fn tcc() -> Option<&'static Tcc> {
    static TCC: OnceLock<Option<Tcc>> = OnceLock::new();
    TCC.get_or_init(|| {
        // SAFETY: dlopen of a system framework by absolute path; the symbols
        // are checked for null before they are cast to the signatures Hex
        // calls them with.
        unsafe {
            let handle = dlopen(
                c"/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC".as_ptr(),
                RTLD_NOW,
            );
            if handle.is_null() {
                return None;
            }
            let preflight = dlsym(handle, c"TCCAccessPreflight".as_ptr());
            let request = dlsym(handle, c"TCCAccessRequest".as_ptr());
            if preflight.is_null() || request.is_null() {
                return None;
            }
            Some(Tcc {
                preflight: std::mem::transmute::<*mut c_void, TccPreflight>(preflight),
                request: std::mem::transmute::<*mut c_void, TccRequest>(request),
            })
        }
    })
    .as_ref()
}

/// TCC's name for System Audio Recording. NSString is toll-free bridged to
/// the CFString TCC takes.
fn audio_capture_service() -> objc2::rc::Retained<NSString> {
    NSString::from_str("kTCCServiceAudioCapture")
}

fn tap_consent() -> TapConsent {
    let Some(tcc) = tcc() else {
        return TapConsent::Unknown;
    };
    let service = audio_capture_service();
    // SAFETY: a CFString service name and no options; TCC reads both and
    // keeps neither.
    let result =
        unsafe { (tcc.preflight)((&*service as *const NSString).cast(), std::ptr::null()) };
    match result {
        0 => TapConsent::Granted,
        1 => TapConsent::Denied,
        _ => TapConsent::NotDetermined,
    }
}

fn screen_recording_permitted() -> bool {
    // SAFETY: a CoreGraphics query without arguments or side effects.
    unsafe { CGPreflightScreenCaptureAccess() }
}

fn system_audio() -> Access {
    match tap_consent() {
        TapConsent::Granted | TapConsent::Unknown => Access::Granted,
        _ if screen_recording_permitted() => Access::Granted,
        TapConsent::NotDetermined => Access::NotAsked,
        TapConsent::Denied => Access::Denied,
    }
}

/// Shows macOS's System Audio Recording prompt when undecided. Returns
/// whether it was shown.
fn request_system_audio() -> bool {
    if tap_consent() != TapConsent::NotDetermined {
        return false;
    }
    let Some(tcc) = tcc() else {
        return false;
    };
    let service = audio_capture_service();
    let completion = RcBlock::new(|_granted: Bool| {});
    // SAFETY: a CFString service name, no options, and a `void (^)(BOOL)`
    // block, which TCC copies before returning.
    unsafe {
        (tcc.request)(
            (&*service as *const NSString).cast(),
            std::ptr::null(),
            RcBlock::as_ptr(&completion).cast(),
        );
    }
    true
}

/// Asks macOS to list the app under Screen & System Audio Recording. The
/// system prompts at most once; later calls do nothing.
fn request_screen_recording() {
    // SAFETY: a CoreGraphics request without arguments.
    unsafe { CGRequestScreenCaptureAccess() };
}
