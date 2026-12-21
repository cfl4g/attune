//! How the session hands its state to the UI: the shared
//! [`crate::publish::Publisher`] (Hex's runtime publication) holding
//! [`SessionSnapshot`]s. The owner thread builds a snapshot after each input
//! and publishes it only when something a reader sees changed.

use super::machine::SessionSnapshot;
use crate::publish::Snapshot;

/// The session's latest snapshot and who to wake when it changes.
pub type Publisher = crate::publish::Publisher<SessionSnapshot>;

impl Snapshot for SessionSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }
    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }
    fn same_content(&self, other: &Self) -> bool {
        SessionSnapshot::same_content(self, other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::machine::Phase;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn publisher_publishes_and_wakes_only_on_change() {
        let publisher = Publisher::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        publisher.subscribe(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        let recording = SessionSnapshot {
            phase: Phase::Recording,
            ..SessionSnapshot::default()
        };
        assert!(publisher.publish(recording.clone()));
        assert_eq!(publisher.latest().revision, 1);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        assert!(
            !publisher.publish(recording),
            "the same content is not news"
        );
        assert_eq!(publisher.latest().revision, 1);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        assert!(publisher.publish(SessionSnapshot {
            phase: Phase::Paused,
            ..SessionSnapshot::default()
        }));
        assert_eq!(publisher.latest().revision, 2);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn publisher_starts_idle_at_revision_zero() {
        let latest = Publisher::new().latest();
        assert_eq!((latest.revision, &latest.phase), (0, &Phase::Idle));
    }
}
