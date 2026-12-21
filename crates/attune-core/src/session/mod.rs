//! A meeting's session: its state machine, the thread that owns it, and how
//! it publishes state to the UI. `docs/architecture.md` explains all three.

mod machine;
mod owner;
mod publish;

pub use machine::{
    Command, Effect, Input, Phase, Rejected, Report, Session, SessionSnapshot, Worker,
};
pub use owner::{
    EngineFactory, Engines, Recognizers, Recording, Saving, SessionGone, SessionHandle,
    SpeakerWorker, WORKER_QUEUE, spawn,
};
pub use publish::Publisher;
