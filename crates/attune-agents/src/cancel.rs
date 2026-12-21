//! Cancelling a model request from another thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A flag the caller sets to stop a request: while it waits for its turn,
/// while the server starts, and while the reply streams in. Clones share the
/// flag. A cancelled request returns `ModelError::Cancelled` within about
/// 50 ms and closes its connection, which tells llama-server to stop
/// generating.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Cancel::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}
