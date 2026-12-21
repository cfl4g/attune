//! How a service thread hands its state to the UI: Hex's runtime publication
//! (`run_runtime` and `RuntimeHandle::published` in Hex's `src/macos_rune.rs`).
//! The owning thread builds an immutable snapshot after each change and
//! publishes it only when something a reader sees changed; then it wakes the
//! subscribers. Readers take the latest `Arc` and compare its revision with
//! the one they last drew, so an unchanged service costs the UI nothing.
//!
//! The session publishes [`SessionSnapshot`](crate::session::SessionSnapshot)s
//! and the meeting library [`LibrarySnapshot`](crate::library::LibrarySnapshot)s
//! this way.

use std::sync::{Arc, Mutex, MutexGuard};

/// What a publisher holds: a value with a revision that the publisher sets.
pub trait Snapshot: Default + Send + Sync + 'static {
    fn revision(&self) -> u64;
    fn set_revision(&mut self, revision: u64);
    /// Equal apart from the revision: nothing a reader can see changed.
    fn same_content(&self, other: &Self) -> bool;
}

type Wake = Arc<dyn Fn() + Send + Sync>;

struct Shared<T> {
    latest: Mutex<Arc<T>>,
    wakers: Mutex<Vec<Wake>>,
}

/// The latest snapshot and who to wake when it changes. Cloning shares it.
pub struct Publisher<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Clone for Publisher<T> {
    fn clone(&self) -> Self {
        Publisher {
            shared: self.shared.clone(),
        }
    }
}

impl<T: Snapshot> Default for Publisher<T> {
    fn default() -> Self {
        Publisher {
            shared: Arc::new(Shared {
                latest: Mutex::new(Arc::new(T::default())),
                wakers: Mutex::new(Vec::new()),
            }),
        }
    }
}

impl<T: Snapshot> std::fmt::Debug for Publisher<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Publisher")
            .field("revision", &self.latest().revision())
            .finish()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking subscriber must not take the publishing thread down with it.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl<T: Snapshot> Publisher<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// The latest published snapshot.
    pub fn latest(&self) -> Arc<T> {
        lock(&self.shared.latest).clone()
    }

    /// Calls `wake` after every publication, from the publishing thread.
    /// Keep it cheap: Rune's `Waker::wake` or Hex's `wake_pump`.
    pub fn subscribe(&self, wake: impl Fn() + Send + Sync + 'static) {
        lock(&self.shared.wakers).push(Arc::new(wake));
    }

    /// Publishes `next` when its content differs from the latest, with the
    /// next revision, and wakes the subscribers. Returns whether it did.
    pub fn publish(&self, mut next: T) -> bool {
        {
            let mut latest = lock(&self.shared.latest);
            if latest.same_content(&next) {
                return false;
            }
            next.set_revision(latest.revision() + 1);
            *latest = Arc::new(next);
        }
        let wakers: Vec<Wake> = lock(&self.shared.wakers).clone();
        for wake in wakers {
            wake();
        }
        true
    }
}
