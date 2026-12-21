//! What a speaker backend implements: the model the engine thread owns.
//!
//! A backend tells voices apart; it does not decide the labels a meeting
//! shows. It numbers voices its own way ([`Voice`]), per live stream and
//! per offline run, and the meeting's [`LabelPolicy`](crate::LabelPolicy)
//! turns those into the meeting's speaker IDs. So any backend (today
//! transcribe.cpp's Sortformer; FluidAudio could come back behind it, ADR
//! 0006) sits behind the same worker and label policy.

use attune_asr::catalog::Artifact;
use attune_core::engine::EngineError;
use attune_core::time::StreamTime;

/// A voice as a backend numbers it, within one live stream or one offline
/// run. Two runs may number the same person differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Voice(pub u32);

/// Speech by one voice, as a backend reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceSpan {
    pub voice: Voice,
    pub start: StreamTime,
    pub end: StreamTime,
}

/// What a live stream decided after some audio: speech that has ended, and
/// speech still going on, which the next update replaces (the shape of
/// `SpeakerEvent::Segments`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamUpdate {
    pub closed: Vec<VoiceSpan>,
    pub open: Vec<VoiceSpan>,
}

impl StreamUpdate {
    pub fn is_empty(&self) -> bool {
        self.closed.is_empty() && self.open.is_empty()
    }
}

/// A speaker model, owned by the [`SpeakerEngine`](crate::SpeakerEngine)
/// thread, which calls it in order and never from two threads at once.
///
/// Audio is 16 kHz mono. A backend with model files downloads them on
/// [`prepare`](Self::prepare), pinned by SHA-256 as the speech models are
/// (`attune_asr::catalog`).
pub trait SpeakerModel: Send {
    /// The model files [`prepare`](Self::prepare) downloads when they are
    /// missing, so the app can fetch them ahead, at launch, and show the
    /// download. None for a backend without files.
    fn files(&self) -> Vec<Artifact> {
        Vec::new()
    }

    /// Loads the model and warms it, so the first live step after Record
    /// does not stall: a diarizer loaded on the first step stalled it 4.4 s
    /// (FluidAudio on Core ML). Called when the engine has no model loaded.
    fn prepare(&mut self) -> Result<(), EngineError>;

    /// Frees the model; the next call to anything else follows a
    /// [`prepare`](Self::prepare).
    fn unload(&mut self);

    /// Starts a live stream at stream time `start`, forgetting the voices
    /// of any earlier stream.
    fn begin(&mut self, start: StreamTime) -> Result<(), EngineError>;

    /// The stream's next audio, starting where the last ended. Returns what
    /// the model decided, often nothing: a backend steps at its own pace.
    fn feed(&mut self, samples: &[f32]) -> Result<StreamUpdate, EngineError>;

    /// The stream's audio has ended: labels what is left. Everything
    /// returned is closed.
    fn finish(&mut self) -> Result<StreamUpdate, EngineError>;

    /// Who spoke when in a whole recording, starting at stream time zero,
    /// offline: the final pass. Its voices are numbered independently of
    /// the live stream's. A recording with no speech gives no spans, not an
    /// error.
    fn diarize(&mut self, samples: &[f32]) -> Result<Vec<VoiceSpan>, EngineError>;
}
