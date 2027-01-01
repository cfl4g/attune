//! Attune's core: what a meeting is, how live words become a transcript,
//! the session's state machine, and the contracts every engine implements.
//!
//! Plain Rust that builds on macOS, Linux and Windows: no platform code and
//! no UI. The one platform tool, macOS's `afconvert` for an M4A audio
//! export (`audio_export`), runs as a child process; where it is missing
//! that export says so. `docs/architecture.md` describes the contracts in
//! plain English.

#![forbid(unsafe_code)]

pub mod actions;
pub mod alerts;
pub mod audio_export;
pub mod biometrics;
pub mod cleanup;
pub mod clock;
pub mod coach;
pub mod config;
pub mod correction;
pub mod date;
pub mod echo;
pub mod engine;
pub mod export;
pub mod fake;
pub mod finish;
pub mod import;
pub mod language;
pub mod ledger;
pub mod library;
pub mod meeting;
pub mod meeting_types;
pub mod notes;
pub mod outcomes;
pub mod projects;
pub mod publish;
pub mod sentiment;
pub mod session;
pub mod speakers;
pub mod store;
pub mod summary_formats;
pub mod swift;
pub mod terms;
pub mod time;
pub mod topics;
pub mod tracks;
pub mod transcript;
