//! The speech worker's engine and the final pass on transcribe.cpp, in the
//! meeting's language, with the models the person chose
//! ([`SpeechModel`]). Automatic is Parakeet Unified (live) and Parakeet v3
//! (final) for English; Nemotron 3.5 (live) and Whisper large-v3 turbo
//! (final) for Danish. Live words stream in 560 ms chunks with word
//! timings. Implements [`attune_core::engine::SpeechRecognizer`] and
//! [`attune_core::finish::FinalTranscriber`].
//!
//! Built the way Hex runs transcribe.cpp (anomalyco/hex@e8cbeb9):
//!
//! - [`SpeechEngine`]: one thread owns the model, loads and prewarms it on
//!   `prepare`, opens a new native session for each stream, and unloads it
//!   when idle (`src/transcription/engine.rs`, `gguf_session.rs`,
//!   `src/parakeet.rs`).
//! - [`LiveRecognizer`]: one meeting's recognizer, of its language's
//!   [`LiveModel`]. It cuts the audio into windows at pauses, streams each
//!   through the engine, and turns the stream's token rows into words with
//!   start and end times (`src/transcription/stream.rs`, `pause_segmenter.rs`).
//! - [`catalog`]: the models, pinned by revision and SHA-256, downloaded on
//!   first use into the app's support directory (`artifacts.rs`, `models.rs`,
//!   `src/net/download.rs`).
//! - [`FinalPass`]: the final transcript after Stop, from saved audio; the
//!   core's finisher runs it as a `FinalTranscriber`. Danish live words are
//!   refined with it too, utterance by utterance (`refine.rs`).
//!
//! transcribe.cpp is vendored with two patches of Attune's
//! (`vendor/patches/transcribe.cpp/`): Nemotron's forced language prefix, and word
//! timings for Whisper by cross-attention alignment.
//!
//! Wiring, at startup:
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use attune_asr::{EngineSettings, LiveModel, SpeechEngine, catalog};
//! # use attune_core::engine::SpeechRecognizer;
//! # use attune_core::language::Language;
//! # fn main() -> Result<(), attune_core::engine::EngineError> {
//! let config = attune_core::config::Config::from_env();
//! let models = catalog::models_dir(config.models_dir.as_deref())?;
//! let engine = SpeechEngine::spawn(EngineSettings::new(models), attune_core::clock::system())?;
//! // In the session's engine factory, for each meeting in its language:
//! let live = LiveModel::for_language(Language::Danish);
//! let speech: Box<dyn SpeechRecognizer> = Box::new(engine.recognizer(live, Default::default()));
//! # Ok(()) }
//! ```

#![forbid(unsafe_code)]

pub mod catalog;
mod engine;
mod final_pass;
mod recognizer;
mod refine;
mod segmenter;
mod speech_model;
mod vocabulary;
mod words;

pub use engine::{
    CHUNK_MS, EngineSettings, LiveModel, NEMOTRON_FORCED_PREFIX, NEMOTRON_LOOKAHEAD_FRAMES,
    SpeechEngine, UNLOAD_AFTER,
};
pub use final_pass::{FinalPass, read_wav};
pub use recognizer::LiveRecognizer;
pub use speech_model::SpeechModel;
pub use vocabulary::BOOST;

/// The rate every model here takes: 16 kHz mono.
pub const SAMPLE_RATE: u32 = 16_000;
