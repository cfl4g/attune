//! Which other apps' sound the next meeting records beside the microphone:
//! none, every app, or the app the call runs in. The window chooses it, the
//! engine factory reads it as Record is pressed, and the app saves it.
//!
//! It is the app's, not the session's: it changes nothing in a meeting
//! under way and applies from the next Record.

use std::sync::{Arc, Mutex};

use attune_audio::SystemAudio;

/// The capture choice, shared by the window and the engine factory.
#[derive(Clone)]
pub struct CaptureChoice {
    current: Arc<Mutex<SystemAudio>>,
    on_change: Option<Arc<dyn Fn(SystemAudio) + Send + Sync>>,
}

impl CaptureChoice {
    pub fn new(initial: SystemAudio) -> Self {
        CaptureChoice {
            current: Arc::new(Mutex::new(initial)),
            on_change: None,
        }
    }

    /// Calls `save` with each new choice the person makes.
    pub fn saving(mut self, save: impl Fn(SystemAudio) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(save));
        self
    }

    pub fn get(&self) -> SystemAudio {
        *self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set(&self, choice: SystemAudio) {
        let changed = {
            let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *current, choice) != choice
        };
        if changed && let Some(save) = &self.on_change {
            save(choice);
        }
    }
}

/// The platform's default: every app on macOS, the microphone elsewhere.
impl Default for CaptureChoice {
    fn default() -> Self {
        CaptureChoice::new(attune_audio::CaptureOptions::default().system_audio)
    }
}
