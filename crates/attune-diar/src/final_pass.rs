//! The final pass's speakers: the speaker model the meeting recorded, over
//! its saved recording, with each voice given the ID it had live. A call
//! keeps its live speakers.

use std::path::Path;

use attune_core::engine::EngineError;
use attune_core::finish::FinalDiarizer;
use attune_core::transcript::{SpeakerId, SpeakerSegment};

use crate::engine::SpeakerEngines;
use crate::policy::final_speakers;
use crate::sortformer::Checkpoint;

/// The finisher's [`FinalDiarizer`]: reads the meeting's `audio.wav`, runs
/// the speaker model the meeting names over it offline on that model's
/// engine thread (background work), and aligns its voices to the live
/// speakers ([`final_speakers`]). A run that hears one voice where the
/// meeting showed two or more speakers keeps the live speakers, and says so
/// on stderr: the final pass never puts a meeting of several people under
/// one name.
///
/// A call recorded as two tracks keeps its live speakers: they came from
/// the tracks apart ("You" on the microphone, the engine on the other
/// side), which a run over the recording's mix cannot match. Its words are
/// still transcribed again.
pub struct SpeakerFinalPass {
    engines: SpeakerEngines,
}

impl SpeakerFinalPass {
    pub fn new(engines: SpeakerEngines) -> Self {
        SpeakerFinalPass { engines }
    }
}

impl FinalDiarizer for SpeakerFinalPass {
    /// Runs the model `engine` names ([`Checkpoint::id`]). A meeting from
    /// before meetings recorded their engines names none, and one naming
    /// a model this build does not have is reported; either way the
    /// Automatic one runs ([`Checkpoint::automatic`]).
    fn diarize(
        &mut self,
        audio: &Path,
        engine: Option<&str>,
        live: &[SpeakerSegment],
        proceed: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<SpeakerSegment>, EngineError> {
        if live.iter().any(|s| s.speaker == SpeakerId::YOU) {
            return Ok(Vec::new());
        }
        if !proceed() {
            return Err(EngineError("the final pass stopped".into()));
        }
        let checkpoint = match engine.map(|id| (id, Checkpoint::named(id))) {
            Some((_, Some(checkpoint))) => checkpoint,
            Some((id, None)) => {
                let automatic = Checkpoint::automatic();
                eprintln!(
                    "attune-diar: the meeting names the speaker model {id:?}, which this build does not have; using {}",
                    automatic.id()
                );
                automatic
            }
            None => Checkpoint::automatic(),
        };
        let samples = attune_asr::read_wav(audio)?;
        let spans = self.engines.get(checkpoint)?.diarize(samples)?;
        match final_speakers(&spans, live) {
            Some(speakers) => Ok(speakers),
            None => {
                eprintln!(
                    "attune-diar: {} heard one voice over the recording where the meeting showed several; keeping the live speakers",
                    checkpoint.id()
                );
                Ok(Vec::new())
            }
        }
    }
}
