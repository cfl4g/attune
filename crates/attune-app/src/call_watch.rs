//! Background call detection: watches Core Audio's active microphone
//! processes when Attune is idle and offers to record when the person joins
//! a call in Zoom, Teams, Webex, Slack, Discord or a browser.
//!
//! Uses the same Core Audio process table as `attune_audio::call_app`
//! (after Hex's `src/microphone_activity.rs`, anomalyco/hex@e8cbeb9). Unlike
//! Hex, Attune does not keep the microphone open while idle; it only asks
//! Core Audio whether another app is using an input, every [`POLL_INTERVAL`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_audio::call_app::{self, AudioProcess};
use attune_core::publish::{Publisher, Snapshot};
use attune_core::session::SessionHandle;

use crate::settings::Settings;

/// How often the watcher polls Core Audio while enabled.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How many consecutive polls an app must be in a call before we offer to
/// record, so a brief microphone probe does not flash a prompt.
const CONFIRM_POLLS: u8 = 2;

/// A call detected in another app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedCall {
    /// Canonical bundle identifier (e.g. `"us.zoom.xos"`).
    pub app: &'static str,
    /// Human-readable app name (e.g. `"Zoom"`).
    pub name: String,
}

/// What the call-detection prompt should show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OfferSnapshot {
    pub revision: u64,
    pub offer: Option<DetectedCall>,
}

impl Snapshot for OfferSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.offer == other.offer
    }
}

/// Whether call detection is on: the Settings window's switch, which the
/// background watcher reads. Absent from `settings.json` is on on macOS and
/// off elsewhere.
#[derive(Clone)]
pub struct Setting {
    on: Arc<AtomicBool>,
    save: Option<Arc<dyn Fn(bool) + Send + Sync>>,
}

impl Default for Setting {
    fn default() -> Self {
        Setting::new(cfg!(target_os = "macos"))
    }
}

impl Setting {
    pub fn new(on: bool) -> Self {
        Setting {
            on: Arc::new(AtomicBool::new(on)),
            save: None,
        }
    }

    /// As `settings.json` at `path` keeps it, absent being on on macOS; each
    /// change is saved there.
    pub fn saved_in(path: PathBuf) -> Self {
        let on = Settings::load(&path)
            .detect_calls
            .unwrap_or(cfg!(target_os = "macos"));
        let save = move |on: bool| {
            if let Err(error) = Settings::update(&path, |s| s.detect_calls = Some(on)) {
                eprintln!("attune-app: could not save call detection setting: {error}");
            }
        };
        Setting {
            on: Arc::new(AtomicBool::new(on)),
            save: Some(Arc::new(save)),
        }
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    pub fn set(&self, on: bool) {
        if self.on.swap(on, Ordering::Relaxed) != on
            && let Some(save) = &self.save
        {
            save(on);
        }
    }
}

/// Pure call-detection state machine.
///
/// Tracks consecutive polls of an active call app, suppresses re-offering for
/// the same call after the person dismisses or records it, and resets once the
/// call ends so the next call offers again.
#[derive(Default)]
pub struct Detector {
    candidate: Option<(&'static str, u8)>,
    offered: Option<&'static str>,
    suppressed: Option<&'static str>,
}

impl Detector {
    /// Advances the detector by one poll and returns the call to offer, if any.
    pub fn step(
        &mut self,
        processes: &[AudioProcess],
        enabled: bool,
        session_active: bool,
    ) -> Option<DetectedCall> {
        let active = call_app::in_call(processes).into_iter().next();

        if !enabled {
            self.candidate = None;
            self.offered = None;
            if active.is_none() {
                self.suppressed = None;
            }
            return None;
        }

        let Some(app) = active else {
            self.candidate = None;
            self.offered = None;
            self.suppressed = None;
            return None;
        };

        if session_active {
            // Recording this call already: do not offer during or right after
            // until the call itself ends.
            self.candidate = None;
            self.offered = None;
            self.suppressed = Some(app);
            return None;
        }

        if self.suppressed == Some(app) {
            self.candidate = None;
            self.offered = None;
            return None;
        }

        // A different call started while the old one was suppressed.
        if self.suppressed.is_some() {
            self.suppressed = None;
        }

        if self.offered == Some(app) {
            return Some(DetectedCall {
                app,
                name: call_app::app_name(app).to_string(),
            });
        }

        let count = match self.candidate {
            Some((prev, n)) if prev == app => n.saturating_add(1),
            _ => 1,
        };
        self.candidate = Some((app, count));

        if count >= CONFIRM_POLLS {
            self.offered = Some(app);
            return Some(DetectedCall {
                app,
                name: call_app::app_name(app).to_string(),
            });
        }

        None
    }

    /// Suppresses the current offer until the call ends.
    pub fn dismiss(&mut self) {
        if let Some(app) = self.offered.take() {
            self.suppressed = Some(app);
            self.candidate = None;
        }
    }
}

/// Background thread polling Core Audio and publishing [`OfferSnapshot`]s.
pub struct CallWatcher {
    publisher: Publisher<OfferSnapshot>,
    detector: Arc<Mutex<Detector>>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl CallWatcher {
    /// Spawns `attune-call-watch`, polling `list` every [`POLL_INTERVAL`].
    pub fn spawn(
        setting: Setting,
        session: SessionHandle,
        list: impl Fn() -> Result<Vec<AudioProcess>, String> + Send + 'static,
    ) -> std::io::Result<Self> {
        let publisher = Publisher::new();
        let detector = Arc::new(Mutex::new(Detector::default()));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));

        let thread_pub = publisher.clone();
        let thread_det = detector.clone();
        let thread_stop = stop.clone();

        let thread = thread::Builder::new()
            .name("attune-call-watch".into())
            .spawn(move || {
                let (lock, cvar) = &*thread_stop;
                let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*stopped {
                    let enabled = setting.on();
                    let active = session.publisher().latest().phase.is_active();
                    let processes = if enabled && !active {
                        list().unwrap_or_default()
                    } else if enabled {
                        // Still check whether a call is active so we mark it
                        // suppressed while recording.
                        list().unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let offer = {
                        let mut det = thread_det.lock().unwrap_or_else(|e| e.into_inner());
                        det.step(&processes, enabled, active)
                    };
                    thread_pub.publish(OfferSnapshot { revision: 0, offer });
                    let (guard, _) = cvar
                        .wait_timeout(stopped, POLL_INTERVAL)
                        .unwrap_or_else(|e| e.into_inner());
                    stopped = guard;
                }
            })?;

        Ok(CallWatcher {
            publisher,
            detector,
            stop,
            thread: Some(thread),
        })
    }

    pub fn publisher(&self) -> Publisher<OfferSnapshot> {
        self.publisher.clone()
    }

    /// Dismisses the current offer for the remainder of this call.
    pub fn dismiss(&self) {
        {
            let mut det = self.detector.lock().unwrap_or_else(|e| e.into_inner());
            det.dismiss();
        }
        self.publisher.publish(OfferSnapshot {
            revision: 0,
            offer: None,
        });
    }

    /// Stops the background thread cleanly.
    pub fn stop(&mut self) {
        {
            let (lock, cvar) = &*self.stop;
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            handle.join().ok();
        }
    }
}

impl Drop for CallWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zoom(running_input: bool) -> AudioProcess {
        AudioProcess {
            object: 1,
            bundle_id: "us.zoom.xos".into(),
            name: None,
            running_input,
        }
    }

    fn chrome(running_input: bool) -> AudioProcess {
        AudioProcess {
            object: 2,
            bundle_id: "com.google.Chrome.helper".into(),
            name: None,
            running_input,
        }
    }

    #[test]
    fn detector_confirms_after_two_polls_and_resets_when_call_ends() {
        let mut det = Detector::default();
        let in_zoom = [zoom(true)];
        // First poll starts confirmation without flashing a prompt.
        assert_eq!(det.step(&in_zoom, true, false), None);
        // Second consecutive poll offers Zoom.
        let offer = det.step(&in_zoom, true, false).unwrap();
        assert_eq!(offer.app, "us.zoom.xos");
        assert_eq!(offer.name, "Zoom");
        // Staying in the call keeps the offer.
        assert_eq!(det.step(&in_zoom, true, false), Some(offer));
        // Ending the call clears the offer.
        assert_eq!(det.step(&[zoom(false)], true, false), None);
    }

    #[test]
    fn dismiss_suppresses_until_the_call_ends_then_next_call_offers() {
        let mut det = Detector::default();
        let in_zoom = [zoom(true)];
        assert_eq!(det.step(&in_zoom, true, false), None);
        assert!(det.step(&in_zoom, true, false).is_some());
        det.dismiss();
        assert_eq!(det.step(&in_zoom, true, false), None);
        assert_eq!(det.step(&in_zoom, true, false), None);
        // Call ends.
        assert_eq!(det.step(&[], true, false), None);
        // Next Zoom call offers again after confirmation.
        assert_eq!(det.step(&in_zoom, true, false), None);
        assert!(det.step(&in_zoom, true, false).is_some());
    }

    #[test]
    fn active_session_suppresses_current_call_even_after_recording_stops() {
        let mut det = Detector::default();
        let in_chrome = [chrome(true)];
        // Already recording when the call is seen.
        assert_eq!(det.step(&in_chrome, true, true), None);
        // User stops recording while still in the same call: no nag.
        assert_eq!(det.step(&in_chrome, true, false), None);
        assert_eq!(det.step(&in_chrome, true, false), None);
        // Call ends, then a new call starts.
        assert_eq!(det.step(&[], true, false), None);
        assert_eq!(det.step(&in_chrome, true, false), None);
        let offer = det.step(&in_chrome, true, false).unwrap();
        assert_eq!(offer.name, "Google Chrome");
    }

    #[test]
    fn disabling_setting_clears_active_offer() {
        let mut det = Detector::default();
        let in_zoom = [zoom(true)];
        det.step(&in_zoom, true, false);
        assert!(det.step(&in_zoom, true, false).is_some());
        assert_eq!(det.step(&in_zoom, false, false), None);
    }
}
