//! The microphone, through cpal: the saved device when it is connected, else
//! the system default, following either as it changes.
//!
//! After Hex's input handling (`src/audio.rs` and `src/audio/input_format.rs`,
//! anomalyco/hex@e8cbeb9): devices are known by name (cpal's `Display` can
//! fail, so the description is read directly), the device's default format
//! is opened in whichever sample type it delivers, and each callback's
//! channels are averaged to mono. Hex also tries alternative formats and
//! buffer sizes, follows the input a call app records from, and works around
//! lid and Bluetooth routes; Attune leaves those for later.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use attune_core::clock::Clock;
use attune_core::engine::{AudioKind, EngineError};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, SizedSample, StreamConfig};

use crate::capture::{Delivery, Input, Stream};

/// Callback buffers held for the supervisor: a few seconds at any period.
const CALLBACK_QUEUE: usize = 512;

/// The device to open: `saved` while it is connected, else the system
/// default, else the first one listed.
pub fn choose(saved: Option<&str>, listed: &[String], default: Option<&str>) -> Option<String> {
    saved
        .filter(|saved| listed.iter().any(|name| name == saved))
        .or(default)
        .or(listed.first().map(String::as_str))
        .map(str::to_owned)
}

/// The names of the connected microphones, for a picker.
pub fn microphones() -> Result<Vec<String>, EngineError> {
    let host = cpal::default_host();
    Ok(host
        .input_devices()
        .map_err(|error| EngineError(format!("could not list the microphones: {error}")))?
        .filter_map(|device| device_name(&device))
        .collect())
}

fn device_name(device: &Device) -> Option<String> {
    device
        .description()
        .ok()
        .map(|description| description.name().to_owned())
}

/// The microphone as a capture input.
pub struct Microphone {
    saved: Option<String>,
    clock: Arc<dyn Clock>,
    /// The device the last open chose.
    opened: Option<String>,
}

impl Microphone {
    /// Records from `saved` (a device name) while it is connected, else from
    /// the system default.
    pub fn new(saved: Option<String>, clock: Arc<dyn Clock>) -> Self {
        Microphone {
            saved,
            clock,
            opened: None,
        }
    }

    /// The device `open` would choose now, and the host's handle to it.
    fn target(&self) -> Option<(String, Device)> {
        let host = cpal::default_host();
        let devices: Vec<(String, Device)> = host
            .input_devices()
            .map(|devices| {
                devices
                    .filter_map(|device| device_name(&device).map(|name| (name, device)))
                    .collect()
            })
            .unwrap_or_default();
        let listed: Vec<String> = devices.iter().map(|(name, _)| name.clone()).collect();
        let default = host.default_input_device().and_then(|d| device_name(&d));
        let chosen = choose(self.saved.as_deref(), &listed, default.as_deref())?;
        devices.into_iter().find(|(name, _)| *name == chosen)
    }
}

impl Input for Microphone {
    fn kind(&self) -> AudioKind {
        AudioKind::Microphone
    }

    fn open(&mut self) -> Result<Box<dyn Stream>, EngineError> {
        #[cfg(target_os = "macos")]
        crate::macos::check_microphone_permission()?;
        let (name, device) = self
            .target()
            .ok_or_else(|| EngineError("No microphone is connected.".into()))?;
        let stream = open_stream(&device, &name, self.clock.clone())?;
        self.opened = Some(name);
        Ok(Box::new(stream))
    }

    fn moved(&mut self) -> bool {
        let now = self.target().map(|(name, _)| name);
        now.is_some() && now != self.opened
    }
}

struct Live {
    /// Keeps the device running; dropping it stops the callbacks.
    _stream: cpal::Stream,
    sample_rate: u32,
    buffers: Receiver<(Vec<f32>, Instant)>,
    errors: Receiver<String>,
}

impl Stream for Live {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn next(&mut self, timeout: Duration) -> Delivery {
        if let Ok(error) = self.errors.try_recv() {
            return Delivery::Failed(error);
        }
        match self.buffers.recv_timeout(timeout) {
            Ok((samples, ended_at)) => Delivery::Audio { samples, ended_at },
            Err(RecvTimeoutError::Timeout) => Delivery::Nothing,
            Err(RecvTimeoutError::Disconnected) => Delivery::Failed("closed".into()),
        }
    }
}

fn open_stream(device: &Device, name: &str, clock: Arc<dyn Clock>) -> Result<Live, EngineError> {
    let fail = |error: &dyn std::fmt::Display| {
        EngineError(format!("Could not open the microphone \"{name}\": {error}"))
    };
    let supported = device.default_input_config().map_err(|e| fail(&e))?;
    let config: StreamConfig = supported.config();
    let (buffers, received) = mpsc::sync_channel(CALLBACK_QUEUE);
    let (errors, reported) = mpsc::sync_channel(1);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build(device, &config, buffers, errors, clock, |s: f32| s),
        SampleFormat::I16 => build(device, &config, buffers, errors, clock, |s: i16| {
            f32::from(s) / 32_768.0
        }),
        SampleFormat::U16 => build(device, &config, buffers, errors, clock, |s: u16| {
            f32::from(s) / 32_768.0 - 1.0
        }),
        SampleFormat::I32 => build(device, &config, buffers, errors, clock, |s: i32| {
            s as f32 / 2_147_483_648.0
        }),
        format => return Err(fail(&format!("unsupported sample format {format:?}"))),
    }
    .map_err(|e| fail(&e))?;
    stream.play().map_err(|e| fail(&e))?;
    Ok(Live {
        _stream: stream,
        sample_rate: config.sample_rate,
        buffers: received,
        errors: reported,
    })
}

fn build<T: SizedSample>(
    device: &Device,
    config: &StreamConfig,
    buffers: SyncSender<(Vec<f32>, Instant)>,
    errors: SyncSender<String>,
    clock: Arc<dyn Clock>,
    convert: impl Fn(T) -> f32 + Send + 'static,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels.max(1));
    device.build_input_stream(
        *config,
        move |data: &[T], _info| {
            // The callback runs as its buffer completes: now is when its
            // last sample was captured.
            let ended_at = clock.now();
            let mono = data
                .chunks(channels)
                .map(|frame| frame.iter().map(|s| convert(*s)).sum::<f32>() / channels as f32)
                .collect();
            // Never wait on the audio thread; a full queue loses the buffer,
            // and the timeline turns the loss into silence.
            buffers.try_send((mono, ended_at)).ok();
        },
        move |error: cpal::Error| {
            // Overloads (common as a cold device starts) don't stop the
            // stream; Hex carries on through them too.
            if !matches!(
                error.kind(),
                cpal::ErrorKind::Xrun
                    | cpal::ErrorKind::RealtimeDenied
                    | cpal::ErrorKind::DeviceChanged
            ) {
                errors.try_send(error.to_string()).ok();
            }
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn choose_takes_the_saved_microphone_while_it_is_connected() {
        let listed = names(&["MacBook Pro Microphone", "USB Mic"]);
        assert_eq!(
            choose(Some("USB Mic"), &listed, Some("MacBook Pro Microphone")),
            Some("USB Mic".into())
        );
    }

    #[test]
    fn choose_falls_back_to_the_system_default_without_the_saved_one() {
        let listed = names(&["MacBook Pro Microphone"]);
        assert_eq!(
            choose(Some("USB Mic"), &listed, Some("MacBook Pro Microphone")),
            Some("MacBook Pro Microphone".into())
        );
        assert_eq!(
            choose(None, &listed, Some("MacBook Pro Microphone")),
            Some("MacBook Pro Microphone".into())
        );
    }

    #[test]
    fn choose_takes_any_microphone_without_a_default_and_none_without_one() {
        let listed = names(&["USB Mic"]);
        assert_eq!(choose(None, &listed, None), Some("USB Mic".into()));
        assert_eq!(choose(Some("USB Mic"), &[], None), None);
    }
}
