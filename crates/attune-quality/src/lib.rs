//! The quality check: how good the transcript and its speaker labels are,
//! measured the same way for every engine and every setting, so a choice
//! between two designs rests on numbers.
//!
//! 1. [`listen`]: a test meeting plays at real-time pace through the real
//!    capture and speech engine, mixed into one stream or kept as two
//!    tracks; every decision is recorded with when it was made.
//! 2. A diarizer's decisions for the same audio, recorded the same way (a
//!    `TimedEvent` file), or one speaker per track.
//! 3. [`score`]: both go through the real transcript ledger in the order
//!    they were decided, and what the window would show is scored against
//!    the meeting's [`reference`]: word error rate, speaker-attributed word
//!    error rate (cpWER, [`wer`]), delay to the first words, delay to a
//!    label that stays, and how much speech changes label after it shows.
//!
//! `scripts/quality` runs it over the test meetings; `tests/gate.rs` runs a
//! short meeting in CI. Synthetic or public-dataset audio only.

#![forbid(unsafe_code)]

pub mod listen;
pub mod reference;
pub mod score;
pub mod text;
pub mod wer;
