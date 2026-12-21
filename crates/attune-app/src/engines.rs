//! The engines a meeting records with: the real capture (`attune-audio`:
//! the microphone, the system audio, or both as two tracks, or the WAV
//! fixtures),
//! the real speech recognizer in the meeting's language for each track
//! (`attune-asr`: by default Parakeet Unified for English, Nemotron 3.5 for
//! Danish, both at 560 ms), and the speaker worker (`attune-diar`: a
//! [`LiveDiarizer`] on the chosen speaker model's engine). Which models,
//! the person's choices decide as Record is pressed
//! ([`crate::engine_choice`]); the package keeps what they decided.
//!
//! As Hex's meeting runtime starts a recording (`record` in `src/meeting.rs`,
//! anomalyco/hex@e8cbeb9): check the permissions, then open capture writing
//! into the meeting's folder (here the session has already made its package,
//! `attune_core::store`). Hex's model is loaded on its engine thread
//! for the life of the app; so are Attune's ([`SpeechEngine`] and
//! [`SpeakerEngine`]), and each meeting gets a recognizer and a diarizer of
//! them. The session's workers call their `prepare` while the meeting is
//! Preparing, which loads and warms the models, so capture starts only once
//! the first words and speakers can come out at once.

use std::sync::Arc;

use attune_asr::SpeechEngine;
use attune_audio::CaptureOptions;
use attune_core::clock::Clock;
use attune_core::config::Config;
use attune_core::engine::{AudioKind, EngineError, SpeechRecognizer};
use attune_core::session::{EngineFactory, Engines, Recognizers, Recording};
use attune_core::store::MeetingStore;
use attune_diar::{LiveDiarizer, SpeakerEngines, Stable};

use crate::capture::CaptureChoice;
use crate::engine_choice::{EngineChoices, Pass};
use crate::meters::{Metered, Meters};
use crate::next::NextMeeting;
use crate::shell;
use crate::terms::MeetingTerms;

/// Each meeting's engines: capture of the microphone, the other apps'
/// sound, or both, as `capture` holds at Record (or the fixture), saved as it arrives to the meeting's `audio.wav` in `store`
/// (`MeetingStore::audio_path`; the session made the package before calling
/// this), a recognizer of `speech` in the meeting's language for the
/// microphone, or for the system audio recorded alone, that also drives
/// `meters`, one of `system_speech` for the system audio on a call, and a diarizer on the engine of
/// `speakers` running the chosen speaker model, whose labels never change
/// once shown ([`Stable`]). The models are those `choices`
/// name as Record is pressed, so a choice made while a meeting records
/// applies from the next; the package keeps their names, which its final
/// pass runs. The recognizers take the terms of the project the next
/// meeting is filed in, then those for every meeting (`terms`, read at
/// Record as the capture is), and the package the title and project the
/// person chose (`next`). A continued meeting's
/// recording is continued. Without a store nothing is saved.
#[allow(clippy::too_many_arguments, reason = "the app's engines, each named")]
pub fn live(
    config: Config,
    clock: Arc<dyn Clock>,
    speech: SpeechEngine,
    system_speech: SpeechEngine,
    speakers: SpeakerEngines,
    choices: EngineChoices,
    meters: Meters,
    store: Option<MeetingStore>,
    capture: CaptureChoice,
    terms: MeetingTerms,
    next: NextMeeting,
) -> EngineFactory {
    Box::new(
        move |meeting, language, recording| -> Result<Engines, EngineError> {
            let system_audio = capture.get();
            let plan = next.get();
            let terms = terms.for_meeting(plan.project);
            let chosen = choices.get();
            let live = chosen.live_model(language);
            // Asks macOS for what capture needs as the person presses Record,
            // and fails with what to do while a permission is missing.
            shell::ensure_recording_allowed(&config, system_audio).map_err(EngineError)?;
            let options = CaptureOptions {
                recording: store.as_ref().map(|store| store.audio_path(meeting)),
                continues: recording == Recording::Continued,
                system_audio,
                ..CaptureOptions::default()
            };
            let audio = attune_audio::open(&config, clock.clone(), &options)?;
            // The session keeps the tracks apart: a recognizer each, the
            // first driving the meters, and the speaker worker telling a
            // call from a room by them.
            let first: Box<dyn SpeechRecognizer> = Box::new(Metered::new(
                Box::new(speech.recognizer(live, terms.clone())),
                meters.clone(),
            ));
            let tracks = audio.tracks();
            let call =
                tracks.contains(&AudioKind::Microphone) && tracks.contains(&AudioKind::System);
            let recognizers = if call {
                Recognizers::Call {
                    microphone: first,
                    system: Box::new(system_speech.recognizer(live, terms.clone())),
                }
            } else if tracks == [AudioKind::System] {
                Recognizers::System(first)
            } else {
                Recognizers::Microphone(first)
            };
            Ok(Engines {
                audio: Box::new(audio),
                speech: recognizers,
                speaker: Box::new(LiveDiarizer::new(
                    speakers.get(chosen.speakers(Pass::Live))?,
                    Box::new(Stable::default()),
                )),
                terms,
                title: plan.title,
                location: plan.location,
                context: plan.context,
                project: plan.project,
                made_with: Some(chosen.for_meeting(language, call)),
            })
        },
    )
}
