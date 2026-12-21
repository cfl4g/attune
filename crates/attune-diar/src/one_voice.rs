//! A backend for tests: all audio is one voice. It keeps the shape a real
//! backend's decisions take (closed spans as the audio passes), so the whole
//! speaker path, from the engine thread to the window and the final pass,
//! runs as it does with Sortformer, without its model.

use std::time::Duration;

use attune_core::engine::EngineError;
use attune_core::time::StreamTime;

use crate::SAMPLE_RATE;
use crate::model::{SpeakerModel, StreamUpdate, Voice, VoiceSpan};

/// How much audio each live span covers.
pub const STEP: Duration = Duration::from_secs(1);

/// The one voice.
pub const VOICE: Voice = Voice(0);

/// Everything heard is [`VOICE`]: one closed span per [`STEP`] live, and
/// one span over a whole recording offline.
#[derive(Debug, Default)]
pub struct OneVoice {
    /// Where the next live span starts.
    from: StreamTime,
    /// Where the live audio heard so far ends.
    heard: StreamTime,
}

impl OneVoice {
    fn span_to_heard(&mut self) -> StreamUpdate {
        let mut update = StreamUpdate::default();
        if self.heard > self.from {
            update.closed.push(VoiceSpan {
                voice: VOICE,
                start: self.from,
                end: self.heard,
            });
            self.from = self.heard;
        }
        update
    }
}

impl SpeakerModel for OneVoice {
    fn prepare(&mut self) -> Result<(), EngineError> {
        Ok(())
    }

    fn unload(&mut self) {}

    fn begin(&mut self, start: StreamTime) -> Result<(), EngineError> {
        self.from = start;
        self.heard = start;
        Ok(())
    }

    fn feed(&mut self, samples: &[f32]) -> Result<StreamUpdate, EngineError> {
        self.heard = self.heard.after_samples(samples.len(), SAMPLE_RATE);
        if self.heard.since(self.from) < STEP {
            return Ok(StreamUpdate::default());
        }
        Ok(self.span_to_heard())
    }

    fn finish(&mut self) -> Result<StreamUpdate, EngineError> {
        Ok(self.span_to_heard())
    }

    fn diarize(&mut self, samples: &[f32]) -> Result<Vec<VoiceSpan>, EngineError> {
        let end = StreamTime::ZERO.after_samples(samples.len(), SAMPLE_RATE);
        Ok((end > StreamTime::ZERO)
            .then_some(VoiceSpan {
                voice: VOICE,
                start: StreamTime::ZERO,
                end,
            })
            .into_iter()
            .collect())
    }
}
