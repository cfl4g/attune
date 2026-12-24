//! The macOS bridge: other apps' audio through a Core Audio process tap, and
//! the permission checks that turn a refused capture into a clear error.
//!
//! Two taps: every app but Attune ([`AllApps`]), or the processes of the app
//! a call runs in ([`CoreAudio`], for `crate::call_app`), as Hex's
//! `BrowserTap` hears only the browsers (`src/audio/browser_media.rs`), with
//! the process listing of Hex's `src/microphone_activity.rs`. Both need the
//! same "System Audio Recording" consent.
//!
//! Copied from Hex's `src/meeting/macos.rs` (anomalyco/hex@e8cbeb9; see
//! `THIRD_PARTY_NOTICES.md`): a private,
//! mono, whole-system tap that leaves out Attune's own sounds, on a private
//! aggregate device, read by an IO block; the "System Audio Recording"
//! consent read through the TCC framework as Hex does. Hex falls back to
//! ScreenCaptureKit when the tap is refused; Attune doesn't yet, and says
//! where to allow it instead. Asking for
//! permission (the prompts and usage strings) belongs to the app shell.

#![allow(
    unsafe_code,
    reason = "the macOS audio bridge calls Core Audio and TCC"
)]

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use attune_core::clock::Clock;
use attune_core::engine::{AudioKind, EngineError};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{AnyThread, msg_send};
use objc2_app_kit::NSRunningApplication;
use objc2_core_audio::{
    AudioDeviceCreateIOProcIDWithBlock, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID,
    AudioDeviceStart, AudioDeviceStop, AudioHardwareCreateAggregateDevice,
    AudioHardwareCreateProcessTap, AudioHardwareDestroyAggregateDevice,
    AudioHardwareDestroyProcessTap, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
    AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertySelector, CATapDescription,
    CATapMuteBehavior, kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceNameKey,
    kAudioAggregateDeviceTapAutoStartKey, kAudioAggregateDeviceTapListKey,
    kAudioAggregateDeviceUIDKey, kAudioHardwarePropertyProcessObjectList,
    kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject, kAudioProcessPropertyBundleID,
    kAudioProcessPropertyIsRunningInput, kAudioProcessPropertyPID,
    kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey, kAudioTapPropertyFormat,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved,
};
use objc2_core_foundation::{CFDictionary, CFRetained, CFString};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

use crate::call_app::AudioProcess;
use crate::capture::{Delivery, Input, Stream};

/// IO cycles held for the supervisor (Hex's `TAP_QUEUE_CAPACITY`).
const TAP_QUEUE: usize = 512;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: &'static NSString;
}

/// `AVAuthorizationStatus`: 2 is denied, 1 restricted.
const AV_DENIED: isize = 2;
const AV_RESTRICTED: isize = 1;

/// Fails when macOS has refused Attune the microphone. Undecided passes: the
/// capture APIs make macOS ask (Hex reads it the same way, in
/// `src/desktop/onboarding.rs`).
pub(crate) fn check_microphone_permission() -> Result<(), EngineError> {
    let Some(class) = AnyClass::get(c"AVCaptureDevice") else {
        return Ok(());
    };
    // SAFETY: `authorizationStatusForMediaType:` is a class method taking an
    // `AVMediaType` (an NSString) and returning an NSInteger.
    let status: isize =
        unsafe { msg_send![class, authorizationStatusForMediaType: AVMediaTypeAudio] };
    match status {
        AV_DENIED | AV_RESTRICTED => Err(EngineError(
            "Attune may not use the microphone. Allow it in System Settings › Privacy & \
             Security › Microphone, then record again."
                .into(),
        )),
        _ => Ok(()),
    }
}

/// macOS "System Audio Recording" consent (TCC `kTCCServiceAudioCapture`),
/// which process taps need. Screen Recording consent does not imply it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SystemAudioAuthorization {
    Granted,
    Denied,
    NotDetermined,
    /// The private TCC query is unavailable; try the tap and let macOS ask.
    Unknown,
}

type TccPreflight = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;

fn tcc_preflight() -> Option<TccPreflight> {
    static PREFLIGHT: OnceLock<Option<TccPreflight>> = OnceLock::new();
    *PREFLIGHT.get_or_init(|| {
        // SAFETY: dlopen and dlsym of a system framework; a missing symbol
        // is checked before it is used.
        unsafe {
            let handle = libc::dlopen(
                c"/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC".as_ptr(),
                libc::RTLD_NOW,
            );
            if handle.is_null() {
                return None;
            }
            let preflight = libc::dlsym(handle, c"TCCAccessPreflight".as_ptr());
            if preflight.is_null() {
                return None;
            }
            Some(std::mem::transmute::<*mut c_void, TccPreflight>(preflight))
        }
    })
}

fn system_audio_authorization() -> SystemAudioAuthorization {
    let Some(preflight) = tcc_preflight() else {
        return SystemAudioAuthorization::Unknown;
    };
    let service = CFString::from_static_str("kTCCServiceAudioCapture");
    // SAFETY: a CFString service name and no options, as TCC expects.
    let result = unsafe { preflight((&*service as *const CFString).cast(), std::ptr::null()) };
    match result {
        0 => SystemAudioAuthorization::Granted,
        1 => SystemAudioAuthorization::Denied,
        _ => SystemAudioAuthorization::NotDetermined,
    }
}

/// What every other app plays: the other side of a call.
pub struct AllApps {
    clock: Arc<dyn Clock>,
}

impl AllApps {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        AllApps { clock }
    }
}

impl Input for AllApps {
    fn kind(&self) -> AudioKind {
        AudioKind::System
    }

    fn open(&mut self) -> Result<Box<dyn Stream>, EngineError> {
        open_tap(&self.clock)
    }
}

/// Fails with where to allow it when macOS refused the consent taps need.
fn open_tap(clock: &Arc<dyn Clock>) -> Result<Box<dyn Stream>, EngineError> {
    if system_audio_authorization() == SystemAudioAuthorization::Denied {
        return Err(EngineError(
            "Attune may not record other apps' audio. Allow it in System Settings › \
             Privacy & Security › Screen & System Audio Recording, then record again."
                .into(),
        ));
    }
    ProcessTap::start(clock.clone())
        .map(|tap| Box::new(tap) as Box<dyn Stream>)
        .map_err(|error| EngineError(format!("Could not record system audio: {error}")))
}

/// Every Core Audio process with a bundle identifier but Attune's, wrapped in
/// an autorelease pool for background threads.
pub(crate) fn list_audio_processes() -> Result<Vec<AudioProcess>, String> {
    // AppKit returns its lookups autoreleased, and a background thread has no
    // pool to drain them (Hex's `active_microphone_applications`).
    objc2::rc::autoreleasepool(|_| audio_processes())
}

/// Every Core Audio process with a bundle identifier but Attune's (Hex's
/// `browser_process_objects`, for every app).
fn audio_processes() -> Result<Vec<AudioProcess>, String> {
    let own = std::process::id() as i32;
    let objects = property_vec::<AudioObjectID>(
        kAudioObjectSystemObject as AudioObjectID,
        kAudioHardwarePropertyProcessObjectList,
    )?;
    Ok(objects
        .into_iter()
        .filter_map(|object| {
            let pid = property_value::<i32>(object, kAudioProcessPropertyPID).ok()?;
            let bundle_id = property_cf_string(object, kAudioProcessPropertyBundleID)?;
            if pid == own {
                return None;
            }
            // Safari plays through a WebKit process told apart only by its name.
            let name = bundle_id
                .eq_ignore_ascii_case("com.apple.WebKit.GPU")
                .then(|| running_application_name(pid))
                .flatten();
            let running_input = property_value::<u32>(object, kAudioProcessPropertyIsRunningInput)
                .is_ok_and(|running| running != 0);
            Some(AudioProcess {
                object,
                bundle_id,
                name,
                running_input,
            })
        })
        .collect())
}

/// The name macOS shows for the app running as `pid` (Hex's
/// `running_application_info`).
fn running_application_name(pid: i32) -> Option<String> {
    let application = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    application.localizedName().map(|name| name.to_string())
}

/// Numbers each tap's aggregate device so two live devices get distinct UIDs.
static TAPS: AtomicU32 = AtomicU32::new(0);

/// Output from other apps through a private Core Audio process tap on a
/// private aggregate device.
struct ProcessTap {
    tap: AudioObjectID,
    aggregate: AudioObjectID,
    io_proc: AudioDeviceIOProcID,
    sample_rate: u32,
    buffers: Receiver<Option<(Vec<f32>, Instant)>>,
}

impl ProcessTap {
    fn start(clock: Arc<dyn Clock>) -> Result<Self, String> {
        let objects: Vec<_> = own_process_object()
            .into_iter()
            .map(NSNumber::new_u32)
            .collect();
        let objects = NSArray::from_retained_slice(&objects);
        // SAFETY: standard CATapDescription initialisation and setters.
        let description = unsafe {
            let description = CATapDescription::initMonoGlobalTapButExcludeProcesses(
                CATapDescription::alloc(),
                &objects,
            );
            description.setName(&NSString::from_str("Attune meeting system audio"));
            description.setPrivate(true);
            description.setMuteBehavior(CATapMuteBehavior::Unmuted);
            description
        };
        let mut tap: AudioObjectID = 0;
        check(
            // SAFETY: `description` is a valid tap description; `tap` is writable.
            unsafe { AudioHardwareCreateProcessTap(Some(&description), &mut tap) },
            "could not create the system audio tap",
        )?;
        let (sender, buffers) = mpsc::sync_channel(TAP_QUEUE);
        // From here on, Drop tears down whatever was created.
        let mut source = ProcessTap {
            tap,
            aggregate: 0,
            io_proc: None,
            sample_rate: 0,
            buffers,
        };
        let format = tap_format(tap)?;
        if format.mFormatFlags & kAudioFormatFlagIsFloat == 0 || format.mBitsPerChannel != 32 {
            return Err(format!(
                "unsupported system audio tap format (flags {:#x}, {} bits)",
                format.mFormatFlags, format.mBitsPerChannel
            ));
        }
        source.sample_rate = format.mSampleRate.round() as u32;
        // SAFETY: reading the UUID of a live description.
        let tap_uid = unsafe { description.UUID() }.UUIDString();
        source.aggregate = create_tap_aggregate(
            &tap_uid,
            "Attune Meeting System Audio",
            &format!(
                "attune.meeting-tap.{}.{}",
                std::process::id(),
                TAPS.fetch_add(1, Ordering::Relaxed)
            ),
        )?;
        let channels = format.mChannelsPerFrame.max(1) as usize;
        let non_interleaved = format.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
        let block = RcBlock::new(
            move |_now: NonNull<AudioTimeStamp>,
                  input: NonNull<AudioBufferList>,
                  _input_time: NonNull<AudioTimeStamp>,
                  _output: NonNull<AudioBufferList>,
                  _output_time: NonNull<AudioTimeStamp>| {
                let ended_at = clock.now();
                // SAFETY: Core Audio passes a valid buffer list of the tap's
                // 32-bit float format for this cycle.
                let samples = unsafe { mono_samples(input, channels, non_interleaved) };
                // Never wait on the audio thread: a full queue loses the
                // cycle, and `None` reports a buffer we can't read.
                sender
                    .try_send(samples.map(|samples| (samples, ended_at)))
                    .ok();
            },
        );
        let mut io_proc: AudioDeviceIOProcID = None;
        check(
            // SAFETY: the aggregate exists; Core Audio copies the block.
            unsafe {
                AudioDeviceCreateIOProcIDWithBlock(
                    NonNull::from(&mut io_proc),
                    source.aggregate,
                    None,
                    RcBlock::as_ptr(&block),
                )
            },
            "could not attach to the system audio tap",
        )?;
        source.io_proc = io_proc;
        check(
            // SAFETY: starting the IOProc created above.
            unsafe { AudioDeviceStart(source.aggregate, source.io_proc) },
            "could not start the system audio tap",
        )?;
        Ok(source)
    }
}

impl Stream for ProcessTap {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn next(&mut self, timeout: Duration) -> Delivery {
        match self.buffers.recv_timeout(timeout) {
            Ok(Some((samples, ended_at))) => Delivery::Audio { samples, ended_at },
            Ok(None) => Delivery::Failed("delivered a buffer it could not read".into()),
            Err(RecvTimeoutError::Timeout) => Delivery::Nothing,
            Err(RecvTimeoutError::Disconnected) => Delivery::Failed("disconnected".into()),
        }
    }
}

impl Drop for ProcessTap {
    fn drop(&mut self) {
        // SAFETY: each identifier was created by this tap and is torn down
        // once, in reverse order of creation.
        unsafe {
            if self.aggregate != 0 {
                if self.io_proc.is_some() {
                    AudioDeviceStop(self.aggregate, self.io_proc);
                    AudioDeviceDestroyIOProcID(self.aggregate, self.io_proc);
                }
                AudioHardwareDestroyAggregateDevice(self.aggregate);
            }
            if self.tap != 0 {
                AudioHardwareDestroyProcessTap(self.tap);
            }
        }
    }
}

fn check(status: i32, context: &str) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{context} (OSStatus {status})"))
    }
}

fn own_process_object() -> Option<AudioObjectID> {
    let pid = std::process::id() as i32;
    let mut object: AudioObjectID = 0;
    let mut size = size_of::<AudioObjectID>() as u32;
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyTranslatePIDToProcessObject,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    // SAFETY: the qualifier is a pid and the output is one AudioObjectID.
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&address),
            size_of::<i32>() as u32,
            (&pid as *const i32).cast(),
            NonNull::from(&mut size),
            NonNull::from(&mut object).cast(),
        )
    };
    (status == 0 && object != 0).then_some(object)
}

fn tap_format(tap: AudioObjectID) -> Result<AudioStreamBasicDescription, String> {
    let mut format = AudioStreamBasicDescription {
        mSampleRate: 0.0,
        mFormatID: 0,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        mFramesPerPacket: 0,
        mBytesPerFrame: 0,
        mChannelsPerFrame: 0,
        mBitsPerChannel: 0,
        mReserved: 0,
    };
    let mut size = size_of::<AudioStreamBasicDescription>() as u32;
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioTapPropertyFormat,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    check(
        // SAFETY: the output buffer is one AudioStreamBasicDescription.
        unsafe {
            AudioObjectGetPropertyData(
                tap,
                NonNull::from(&address),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut format).cast(),
            )
        },
        "could not read the system audio tap format",
    )?;
    if format.mSampleRate <= 0.0 {
        return Err("the system audio tap reported no sample rate".into());
    }
    Ok(format)
}

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// One fixed-size property (Hex's `property_value`).
fn property_value<T: Copy + Default>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> Result<T, String> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    let address = address(selector);
    // SAFETY: the output buffer is one `T`, and `size` says so.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    if status == 0 && size as usize == size_of::<T>() {
        Ok(value)
    } else {
        Err(format!(
            "Core Audio property {selector:#x} failed (OSStatus {status})"
        ))
    }
}

/// An array property (Hex's `property_vec`).
fn property_vec<T: Copy + Default>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> Result<Vec<T>, String> {
    let address = address(selector);
    let mut size = 0;
    check(
        // SAFETY: asks the size of a global property into a writable u32.
        unsafe {
            AudioObjectGetPropertyDataSize(
                object,
                NonNull::from(&address),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
            )
        },
        "could not list the processes playing audio",
    )?;
    let mut values = vec![T::default(); size as usize / size_of::<T>()];
    if values.is_empty() {
        return Ok(values);
    }
    let Some(buffer) = NonNull::new(values.as_mut_ptr()) else {
        return Ok(Vec::new());
    };
    check(
        // SAFETY: `values` holds `size` bytes of `T`s.
        unsafe {
            AudioObjectGetPropertyData(
                object,
                NonNull::from(&address),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                buffer.cast(),
            )
        },
        "could not list the processes playing audio",
    )?;
    values.truncate(size as usize / size_of::<T>());
    Ok(values)
}

/// A string property, which Core Audio hands over retained (Hex's
/// `property_cf_string`). `None` when absent or empty.
fn property_cf_string(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> Option<String> {
    let mut raw: *const CFString = std::ptr::null();
    let mut size = size_of::<*const CFString>() as u32;
    let address = address(selector);
    // SAFETY: the output is one CFStringRef, and `size` says so.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut raw).cast(),
        )
    };
    if status != 0 || size as usize != size_of::<*const CFString>() {
        return None;
    }
    let string = NonNull::new(raw.cast_mut())?;
    // SAFETY: a property getter returns the string retained (the Create
    // rule), so this takes ownership of that one reference.
    let string = unsafe { CFRetained::from_raw(string) };
    let value = string.to_string();
    (!value.is_empty()).then_some(value)
}

fn object<T: objc2::Message>(value: Retained<T>) -> Retained<AnyObject> {
    // SAFETY: every Objective-C object is an `AnyObject`.
    unsafe { Retained::cast_unchecked(value) }
}

/// A private aggregate device that reads one process tap. `uid` must differ
/// for each concurrent tap of this process.
fn create_tap_aggregate(
    tap_uid: &NSString,
    name: &str,
    uid: &str,
) -> Result<AudioObjectID, String> {
    fn key(name: &CStr) -> Retained<NSString> {
        NSString::from_str(name.to_str().unwrap_or_default())
    }
    let sub_tap: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_retained_objects(
        &[
            &*key(kAudioSubTapUIDKey),
            &*key(kAudioSubTapDriftCompensationKey),
        ],
        &[
            object(NSString::from_str(&tap_uid.to_string())),
            object(NSNumber::new_bool(true)),
        ],
    );
    let taps = NSArray::from_retained_slice(&[sub_tap]);
    let description: Retained<NSDictionary<NSString, AnyObject>> =
        NSDictionary::from_retained_objects(
            &[
                &*key(kAudioAggregateDeviceNameKey),
                &*key(kAudioAggregateDeviceUIDKey),
                &*key(kAudioAggregateDeviceIsPrivateKey),
                &*key(kAudioAggregateDeviceTapAutoStartKey),
                &*key(kAudioAggregateDeviceTapListKey),
            ],
            &[
                object(NSString::from_str(name)),
                object(NSString::from_str(uid)),
                object(NSNumber::new_bool(true)),
                object(NSNumber::new_bool(true)),
                object(taps),
            ],
        );
    let mut aggregate: AudioObjectID = 0;
    // SAFETY: NSDictionary is toll-free bridged to CFDictionary.
    let dictionary: &CFDictionary =
        unsafe { &*(Retained::as_ptr(&description) as *const CFDictionary) };
    check(
        // SAFETY: a valid aggregate description and a writable device ID.
        unsafe { AudioHardwareCreateAggregateDevice(dictionary, NonNull::from(&mut aggregate)) },
        "could not create the system audio device",
    )?;
    Ok(aggregate)
}

/// Mixes one IO cycle's float buffers to mono.
///
/// # Safety
/// `list` must point at a valid `AudioBufferList` of 32-bit float samples.
unsafe fn mono_samples(
    list: NonNull<AudioBufferList>,
    channels: usize,
    non_interleaved: bool,
) -> Option<Vec<f32>> {
    // SAFETY: the caller passes a valid buffer list.
    let list = unsafe { list.as_ref() };
    let count = list.mNumberBuffers as usize;
    // SAFETY: `mBuffers` holds `mNumberBuffers` buffers.
    let buffers: &[AudioBuffer] =
        unsafe { std::slice::from_raw_parts(list.mBuffers.as_ptr(), count) };
    let float_slice = |buffer: &AudioBuffer| -> &[f32] {
        if buffer.mData.is_null() {
            return &[];
        }
        let len = buffer.mDataByteSize as usize / size_of::<f32>();
        // SAFETY: a non-null buffer holds `mDataByteSize` bytes of f32s.
        unsafe { std::slice::from_raw_parts(buffer.mData.cast::<f32>(), len) }
    };
    match buffers {
        [] => Some(Vec::new()),
        [buffer] => {
            let interleaved = (buffer.mNumberChannels as usize).max(1);
            let samples = float_slice(buffer);
            Some(
                samples
                    .chunks_exact(interleaved)
                    .map(|frame| frame.iter().sum::<f32>() / interleaved as f32)
                    .collect(),
            )
        }
        many if non_interleaved || many.len() == channels => {
            let planes: Vec<&[f32]> = many.iter().map(float_slice).collect();
            let frames = planes.iter().map(|plane| plane.len()).min().unwrap_or(0);
            Some(
                (0..frames)
                    .map(|frame| {
                        planes.iter().map(|plane| plane[frame]).sum::<f32>() / planes.len() as f32
                    })
                    .collect(),
            )
        }
        _ => None,
    }
}
