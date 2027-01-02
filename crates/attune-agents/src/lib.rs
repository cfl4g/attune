//! The local model runtime: the language models Attune runs on this machine
//! for its own passes (the Live Map, watches, outcomes, the summary), the
//! `llama-server` that serves them, and a client for its API. Nothing leaves
//! the machine: the client speaks only to loopback addresses.
//!
//! - [`catalog`]: the built-in models, pinned by checksum, and their download.
//! - [`ModelServer`]: one `llama-server` child for the whole app, started on
//!   demand, switched between models, stopped when idle and at quit, one
//!   request at a time with live work first.
//! - [`Client`]: chat completions over the server's OpenAI-compatible HTTP
//!   API, streamed, with JSON-schema replies, cancellation and deadlines.
//!
//! - [`meeting`]: the built-in meeting types and a typed agenda; [`invite`]:
//!   the agenda in a calendar invite's notes.
//! - [`live_map`] and [`LiveMapper`]: the Live Map of a meeting while it
//!   records (topics, open loops, the agenda), on a background thread;
//!   [`MeetingMapper`] maps a saved meeting no Live Map heard, when asked.
//! - [`synthesis`] and [`Synthesis`]: a meeting's outcomes and summary,
//!   written after its final pass, on another.
//! - [`alerts`] and [`Alerts`]: the meeting type's "Alert me when"
//!   conditions matched against the transcript while it records, on a third.
//! - [`prompt_export`]: single-source prompt exporter and `prompt_manifest.json`
//!   (refresh with `cargo run --locked -p attune-agents --example export-prompts -- --write-manifest`).
//!
//! See `docs/architecture.md`, "Local models".
//!
//! Platform process-supervision syscalls live in `process.rs`, each `unsafe`
//! block carrying a `// SAFETY:` comment; the rest of the crate stays safe
//! under the workspace `unsafe_code = "deny"` lint.

pub mod alerts;
pub mod ask;
pub mod batch;
mod cancel;
pub mod catalog;
mod client;
pub mod coach;
mod error;
mod first_names;
mod follow;
mod http;
pub mod invite;
pub mod live_map;
mod mapper;
pub mod meeting;
mod process;
pub mod prompt_export;
pub mod recall;
pub mod sentiment;
mod server;
pub mod speaker_names;
pub mod synthesis;

pub use alerts::{AlertSnapshot, Alerts};
pub use ask::{Ask, AskCitation, AskScope, AskSnapshot, AskTurn};
pub use batch::LiveBatcher;
pub use cancel::Cancel;
pub use catalog::{BuiltInModel, ChosenModel, DecisionModel, ModelFiles, ServedModel};
pub use client::{
    ChatReply, ChatRequest, Client, DecisionReply, DecisionRequest, Endpoint, MAX_REPLY_BYTES,
    MAX_REPLY_TOKENS, REQUEST_TIMEOUT, Timings, TokenLogprob,
};
pub use coach::{Coach, CoachSnapshot};
pub use error::ModelError;
pub use mapper::{LiveMapper, MapSnapshot, MapState, Mapping, MeetingMapper, Model, Timing};
pub use recall::{Recall, RecallItem, RecallSnapshot, RecallSource};
pub use sentiment::{
    STANCE_HISTORY_LEN, Sentiment, SentimentSnapshot, SpeakerRole, SpeakerStance, Stance,
};
pub use server::{
    CONTEXT_TOKENS, DECISION_BATCH_TOKENS, DECISION_CACHE_RAM_MIB, DECISION_CHECKPOINT_MIN_STEP,
    DECISION_CONTEXT_TOKENS, DECISION_CTX_CHECKPOINTS, DECISION_PARALLEL_MAX,
    DECISION_PARALLEL_MIN, DECISION_PARALLEL_RAM_THRESHOLD, Downloads, IDLE_TIMEOUT, LOG_LIMIT,
    ModelServer, ModelStore, Priority, RESTART_BACKOFF, RESTART_BACKOFF_MAX, START_TIMEOUT,
    ServerSettings, Status, decision_parallel_for_memory, find_llama_server,
};
pub use speaker_names::{NameSuggestion, SpeakerNames, SpeakerNamesSnapshot};
pub use synthesis::{Synthesis, SynthesisWaiting};
