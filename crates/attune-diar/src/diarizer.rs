//! One meeting's diarizer: the session's `attune-speaker` worker owns it and
//! feeds it the meeting's audio. It passes the audio to the shared
//! [`SpeakerEngine`] without waiting, and turns what comes back into the
//! meeting's speakers through its [`LabelPolicy`].

use std::sync::Arc;

use attune_core::engine::{AudioPacket, Diarizer, EngineError, SpeakerEvent};
use attune_core::time::StreamTime;

use crate::SAMPLE_RATE;
use crate::engine::{LiveStream, SpeakerEngine};
use crate::model::StreamUpdate;
use crate::policy::LabelPolicy;

/// A meeting's [`Diarizer`] on the shared [`SpeakerEngine`].
///
/// `feed` never waits for the model: it sends the audio on and returns the
/// decisions that have come back since, so the speaker worker keeps up with
/// capture however long a model step takes. `flush` waits for the rest,
/// at the meeting's end.
pub struct LiveDiarizer {
    engine: SpeakerEngine,
    policy: Box<dyn LabelPolicy>,
    stream: Option<LiveStream>,
    /// Where the audio sent so far ends.
    heard: StreamTime,
}

impl LiveDiarizer {
    pub fn new(engine: SpeakerEngine, policy: Box<dyn LabelPolicy>) -> Self {
        LiveDiarizer {
            engine,
            policy,
            stream: None,
            heard: StreamTime::ZERO,
        }
    }

    /// Waits until the engine has answered for every piece of audio sent,
    /// and returns what it decided. For the bench and the quality check's
    /// burst pace, whose results must not depend on how fast the machine
    /// runs the model.
    pub fn settle(&mut self) -> Result<Vec<SpeakerEvent>, EngineError> {
        let updates = match &mut self.stream {
            Some(stream) => stream.settle()?,
            None => Vec::new(),
        };
        Ok(self.label(updates))
    }

    fn label(&mut self, updates: Vec<StreamUpdate>) -> Vec<SpeakerEvent> {
        updates
            .into_iter()
            .flat_map(|update| self.policy.online(update))
            .collect()
    }
}

impl Diarizer for LiveDiarizer {
    /// Loads and warms the speaker model on the engine thread, if it is not
    /// loaded, while the meeting is Preparing.
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.engine.prepare()
    }

    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeakerEvent>, EngineError> {
        if packet.sample_rate != SAMPLE_RATE {
            return Err(EngineError(format!(
                "the speaker engine takes {SAMPLE_RATE} Hz audio, not {} Hz",
                packet.sample_rate
            )));
        }
        let stream = match &mut self.stream {
            Some(stream) => stream,
            None => {
                self.heard = packet.start;
                self.stream.insert(self.engine.begin(packet.start)?)
            }
        };
        // Audio the worker missed is silence to the model, so its times
        // stay the stream's.
        if packet.start > self.heard {
            let missing = samples_at(packet.start) - samples_at(self.heard);
            stream.feed(Arc::from(vec![0.0; missing]))?;
        }
        stream.feed(packet.samples.clone())?;
        self.heard = self.heard.max(packet.end());
        let updates = stream.ready()?;
        Ok(self.label(updates))
    }

    /// Waits for the engine to label the rest of the stream, and ends it.
    fn flush(&mut self) -> Result<Vec<SpeakerEvent>, EngineError> {
        let Some(mut stream) = self.stream.take() else {
            return Ok(Vec::new());
        };
        let updates = stream.finish()?;
        Ok(self.label(updates))
    }
}

/// The sample at stream time `time`, at 16 kHz.
fn samples_at(time: StreamTime) -> usize {
    (time.as_micros() * u64::from(SAMPLE_RATE) / 1_000_000) as usize
}
