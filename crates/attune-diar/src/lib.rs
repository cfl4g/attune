//! The speaker worker: who spoke when, live and at the final pass.
//!
//! - [`SpeakerEngine`] is the `attune-speaker-engine` thread. It owns a
//!   [`SpeakerModel`] (the backend) for the life of the app and runs its
//!   work in order, live work first, as Hex's engine thread does.
//!   [`SpeakerEngines`] keeps one per speaker model a meeting has used, so
//!   the live meeting and the final pass can each run the one chosen for
//!   them ([`Checkpoint::automatic`] unless the person picks another).
//! - [`LiveDiarizer`] is one meeting's `attune_core::engine::Diarizer`: it
//!   feeds the engine without waiting and labels what comes back through a
//!   [`LabelPolicy`].
//! - [`SpeakerFinalPass`] is the finisher's `FinalDiarizer`: the model over
//!   a saved recording, its voices aligned to the live speakers.
//!
//! The backend and the label rules are both swappable, and the bench in
//! `bench/diar` runs any pair of them (`examples/diar-bench.rs`). The
//! backends are [`Sortformer`] (transcribe.cpp's streaming Sortformer: by
//! default the eight-voice Nemotron 3 checkpoint on a Mac, the four-voice
//! one elsewhere) and [`OneVoice`], which hears everyone as one voice, for
//! tests; the only policy is [`Stable`].

#![forbid(unsafe_code)]

mod diarizer;
mod engine;
mod final_pass;
mod model;
mod one_voice;
mod policy;
mod sortformer;

pub use diarizer::LiveDiarizer;
pub use engine::{SpeakerEngine, SpeakerEngines, UNLOAD_AFTER};
pub use final_pass::SpeakerFinalPass;
pub use model::{SpeakerModel, StreamUpdate, Voice, VoiceSpan};
pub use one_voice::OneVoice;
pub use policy::{LabelPolicy, MINIMUM_SHARED, Stable, final_speakers};
pub use sortformer::{Checkpoint, Latency, Sortformer, SortformerSettings};

use attune_core::config::Config;

/// The speaker engine's audio rate; capture resamples to it.
pub const SAMPLE_RATE: u32 = 16_000;

/// The backends by the names the bench and `ATTUNE_SPEAKER_MODEL` use:
/// `nemotron` is the eight-voice checkpoint; `sortformer` the four-voice
/// one, which picks its preset by device, and `sortformer-low` and
/// `sortformer-high` force one. `one-voice` is for tests: it needs no
/// model.
pub const MODELS: &[&str] = &[
    "one-voice",
    "nemotron",
    "sortformer",
    "sortformer-low",
    "sortformer-high",
];

/// The label policies by name.
pub const POLICIES: &[&str] = &["stable"];

/// The backend the app runs for `checkpoint`, the person's choice or
/// Automatic ([`Checkpoint::automatic`]). For testing,
/// `ATTUNE_SPEAKER_MODEL` replaces every choice with the backend it names
/// ([`MODELS`]); a meeting still records the choice. An unknown name is
/// reported and the choice used.
pub fn app_model(checkpoint: Checkpoint) -> Box<dyn SpeakerModel> {
    let named = Config::from_env().speaker_model;
    if let Some(name) = &named
        && let Some(model) = model_named(name)
    {
        return model;
    }
    if let Some(name) = named {
        eprintln!(
            "attune: no speaker model is called {name:?} (try one of {}); using {}",
            MODELS.join(", "),
            checkpoint.id()
        );
    }
    Box::new(Sortformer::new(SortformerSettings::app(checkpoint)))
}

/// The backend called `name` ([`MODELS`]).
pub fn model_named(name: &str) -> Option<Box<dyn SpeakerModel>> {
    let sortformer = |checkpoint| -> Box<dyn SpeakerModel> {
        Box::new(Sortformer::new(SortformerSettings::app(checkpoint)))
    };
    match name {
        "one-voice" => Some(Box::new(OneVoice::default())),
        "nemotron" => Some(sortformer(Checkpoint::Nemotron)),
        "sortformer" => Some(sortformer(Checkpoint::FourVoices(Latency::Auto))),
        "sortformer-low" => Some(sortformer(Checkpoint::FourVoices(Latency::Low))),
        "sortformer-high" => Some(sortformer(Checkpoint::FourVoices(Latency::High))),
        _ => None,
    }
}

/// The label policy called `name` ([`POLICIES`]).
pub fn policy_named(name: &str) -> Option<Box<dyn LabelPolicy>> {
    match name {
        "stable" => Some(Box::new(Stable::default())),
        _ => None,
    }
}
