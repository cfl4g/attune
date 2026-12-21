//! Where Attune's audio comes from: the microphone, the system audio (macOS),
//! or WAV fixtures standing in for them, captured at 16 kHz as one track per
//! input, lined up window by window.
//!
//! - [`capture`]: the [`Capture`] source. One supervisor thread per input
//!   opens it, reopens it when it fails or the device changes, and resamples
//!   it; a pacer thread lines the inputs up and sends each 10 ms window as a
//!   packet per track. After Hex's `src/meeting/capture.rs`.
//! - `timeline`: lines the tracks up by capture time and cuts the windows;
//!   mixes them into one stream for a consumer that takes one.
//! - [`microphone`]: cpal; the saved device, else the system default.
//! - `macos`: the system audio through a Core Audio process tap, of every
//!   app or of a call app's processes, and the permission checks. Linux
//!   builds without it.
//!
//! What a meeting records is a [`SystemAudio`] choice: the microphone, the
//! other apps' sound, or both.
//! - [`call_app`]: which app a call runs in, followed while recording.
//! - [`fixture`]: the WAV files named by `ATTUNE_AUDIO_FIXTURE` and
//!   `ATTUNE_SYSTEM_AUDIO_FIXTURE`.
//! - [`writer`]: the audio writer thread.
//! - [`import`]: recordings made elsewhere, decoded and joined into one
//!   meeting's recording.
//!
//! Platform bridges in this crate may use `unsafe` in their own module, each
//! block with a `// SAFETY:` comment; the rest of the crate stays safe.

pub mod call_app;
pub mod capture;
pub mod fixture;
pub mod import;
#[cfg(target_os = "macos")]
mod macos;
pub mod microphone;
mod resample;
mod timeline;
pub mod writer;

use std::path::PathBuf;
use std::sync::Arc;

use attune_core::clock::Clock;
use attune_core::config::Config;
use attune_core::engine::{AudioKind, EngineError};

pub use capture::{Capture, Delivery, Input, Stream};
pub use writer::AudioWriter;

/// The rate every packet comes at: what the speech worker takes.
pub const SAMPLE_RATE: u32 = 16_000;

/// What a meeting records. By default the microphone and, on macOS, the
/// system audio, so what Record captures matches the
/// permissions it asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureOptions {
    /// The microphone the person chose, by name; `None` follows the system
    /// default. A chosen microphone that isn't connected is stood in for by
    /// the default until it returns. Unused when `system_audio` records the
    /// other apps alone.
    pub microphone: Option<String>,
    /// Which sound to record: the microphone, what other apps play (the
    /// other side of a call), or both as two tracks. macOS only for the
    /// other apps; every app beside the microphone by default there.
    pub system_audio: SystemAudio,
    /// Save the captured tracks to this new WAV file as they arrive, a
    /// channel per track (the microphone's first).
    pub recording: Option<PathBuf>,
    /// The recording exists, a saved meeting's: continue it, and stream
    /// time where it ends ([`Capture::continue_recording`]).
    pub continues: bool,
    /// Deliver each window as one packet, the tracks summed
    /// ([`Capture::mixed`]), for a consumer that takes a single stream.
    pub mixed: bool,
}

// Off macOS this is what `derive` would give; on macOS it isn't.
#[allow(
    clippy::derivable_impls,
    reason = "system_audio is on by default on macOS only"
)]
impl Default for CaptureOptions {
    fn default() -> Self {
        CaptureOptions {
            microphone: None,
            system_audio: if cfg!(target_os = "macos") {
                SystemAudio::AllApps
            } else {
                SystemAudio::Off
            },
            recording: None,
            continues: false,
            mixed: false,
        }
    }
}

/// Which sound a meeting records: the microphone, other apps' sound, or
/// both, each a track of its own.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum SystemAudio {
    /// Every app but Attune, and the microphone (`systemAudioAndMicrophone`).
    /// Older settings saved with `call-app` read as this.
    #[serde(alias = "call-app")]
    AllApps,
    /// The microphone only: a room, every voice told apart.
    #[default]
    Off,
    /// Every app but Attune, without the microphone, which is never opened
    /// (`systemAudio`): a call or talk only listened to.
    AllAppsOnly,
}

impl SystemAudio {
    /// Every choice, in the order the window offers them: Call, In room,
    /// Listen only.
    pub const ALL: [SystemAudio; 3] = [
        SystemAudio::AllApps,
        SystemAudio::Off,
        SystemAudio::AllAppsOnly,
    ];

    /// Whether it records the microphone.
    pub fn microphone(self) -> bool {
        self != SystemAudio::AllAppsOnly
    }

    /// Whether it records other apps' sound.
    pub fn other_apps(self) -> bool {
        self != SystemAudio::Off
    }
}

/// The audio source a meeting records from: a track for the microphone and
/// one for the other apps' sound, each when `options` ask for it
/// ([`SystemAudio`]); [`Capture::tracks`] says which it has. The WAV
/// fixture stands in for every device when `ATTUNE_AUDIO_FIXTURE` names
/// one: it is the microphone, and the system audio is
/// `ATTUNE_SYSTEM_AUDIO_FIXTURE`, else nothing beside the microphone, so
/// one file plays a room with any source that records the microphone.
/// Without the microphone the system audio's file plays, else the one
/// fixture as the system audio.
pub fn open(
    config: &Config,
    clock: Arc<dyn Clock>,
    options: &CaptureOptions,
) -> Result<Capture, EngineError> {
    let which = options.system_audio;
    let inputs: Vec<Box<dyn Input>> = match &config.audio_fixture {
        Some(path) => {
            let mut inputs: Vec<Box<dyn Input>> = Vec::new();
            if which.microphone() {
                inputs.push(Box::new(fixture::Fixture::open(path, clock.clone())?));
            }
            let system = match (&config.system_audio_fixture, which.microphone()) {
                (Some(system), _) => Some(system),
                (None, false) => Some(path),
                (None, true) => None,
            };
            if let Some(system) = system
                && which.other_apps()
            {
                inputs.push(Box::new(
                    fixture::Fixture::open(system, clock.clone())?.as_input(AudioKind::System),
                ));
            }
            inputs
        }
        None => {
            let mut inputs: Vec<Box<dyn Input>> = Vec::new();
            if which.microphone() {
                inputs.push(Box::new(microphone::Microphone::new(
                    options.microphone.clone(),
                    clock.clone(),
                )));
            }
            if which.other_apps() {
                inputs.push(system_audio(which, clock.clone())?);
            }
            inputs
        }
    };
    let mut capture = Capture::new(inputs, clock);
    if options.mixed {
        capture = capture.mixed();
    }
    match &options.recording {
        Some(path) if options.continues => capture = capture.continue_recording(path)?,
        Some(path) => capture = capture.record_to(path)?,
        None => {}
    }
    Ok(capture)
}

#[cfg(target_os = "macos")]
fn system_audio(_which: SystemAudio, clock: Arc<dyn Clock>) -> Result<Box<dyn Input>, EngineError> {
    Ok(Box::new(macos::AllApps::new(clock)))
}

#[cfg(not(target_os = "macos"))]
fn system_audio(
    _which: SystemAudio,
    _clock: Arc<dyn Clock>,
) -> Result<Box<dyn Input>, EngineError> {
    Err(EngineError(
        "Recording system audio needs macOS; this build records the microphone only.".into(),
    ))
}

/// Every other app's Core Audio processes with audio activity (macOS); empty
/// elsewhere. Used by call detection to notice when a call app or browser
/// opens a microphone input.
pub fn audio_processes() -> Result<Vec<call_app::AudioProcess>, String> {
    #[cfg(target_os = "macos")]
    {
        macos::list_audio_processes()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(Vec::new())
    }
}
