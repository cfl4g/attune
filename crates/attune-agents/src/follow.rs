//! How a background thread follows the session: the Live Map's
//! ([`crate::LiveMapper`]) and the alerts' ([`crate::Alerts`]). Each
//! publication wakes the thread with the latest snapshot, and a meeting's
//! start hands it the setup the window last gave for the next meeting. The
//! setup is taken on the session's thread as it publishes the start, so a
//! window that changes the setup for the meeting after cannot race the
//! start. A meeting starts when the session publishes another meeting, or
//! the same one active again after it ended: a saved meeting continued,
//! whose saved passages ([`Started::earlier`]) were read before.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::transcript::{MeetingId, Passage};

use crate::meeting::MeetingSetup;

/// A meeting that started.
pub(crate) struct Started {
    /// What the window gave for it.
    pub setup: MeetingSetup,
    /// The passages it had as it started: none for a new meeting, the saved
    /// ones of a continued meeting, which its own thread read before.
    pub earlier: Arc<[Passage]>,
}

pub(crate) struct Follow {
    inbox: Mutex<Inbox>,
    changed: Condvar,
}

struct Inbox {
    session: Arc<SessionSnapshot>,
    /// The setup the next meeting that starts is held with.
    next: MeetingSetup,
    /// The meeting the session published last, and whether it was active.
    seen: Option<MeetingId>,
    active: bool,
    /// A meeting started, with the setup it was started with.
    started: Option<Started>,
    fresh: bool,
    closed: bool,
}

impl Follow {
    /// Follows `session` from its latest snapshot.
    pub(crate) fn new(session: &session::Publisher) -> Arc<Follow> {
        let latest = session.latest();
        let follow = Arc::new(Follow {
            inbox: Mutex::new(Inbox {
                seen: latest.meeting,
                active: latest.phase.is_active(),
                session: latest,
                next: MeetingSetup::default(),
                started: None,
                fresh: true,
                closed: false,
            }),
            changed: Condvar::new(),
        });
        let listener = Arc::clone(&follow);
        let source = session.clone();
        session.subscribe(move || {
            let mut inbox = listener.lock();
            let latest = source.latest();
            let active = latest.phase.is_active();
            let again = active && !inbox.active;
            if latest.meeting.is_some() && (latest.meeting != inbox.seen || again) {
                // The session publishes a start as Preparing, a continued
                // meeting's with its saved passages; this runs on its thread
                // as it publishes, so it sees that snapshot.
                let earlier = match latest.phase {
                    Phase::Preparing => Arc::clone(&latest.passages),
                    _ => Arc::from([]),
                };
                inbox.started = Some(Started {
                    setup: inbox.next.clone(),
                    earlier,
                });
            }
            inbox.seen = latest.meeting;
            inbox.active = active;
            inbox.session = latest;
            inbox.fresh = true;
            drop(inbox);
            listener.changed.notify_all();
        });
        follow
    }

    /// The type and agenda the next meeting to start is held with, until
    /// set again.
    pub(crate) fn set_next(&self, setup: MeetingSetup) {
        self.lock().next = setup;
    }

    /// Ends [`wait`](Self::wait) for good.
    pub(crate) fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }

    /// Waits for the next publication, or `tick` with none, and returns the
    /// latest snapshot, with the setup of a meeting that started since the
    /// last call. `None` once closed.
    pub(crate) fn wait(&self, tick: Duration) -> Option<(Arc<SessionSnapshot>, Option<Started>)> {
        let mut inbox = self.lock();
        while !inbox.fresh && !inbox.closed {
            let (next, timeout) = self
                .changed
                .wait_timeout(inbox, tick)
                .unwrap_or_else(|e| e.into_inner());
            inbox = next;
            if timeout.timed_out() {
                break;
            }
        }
        if inbox.closed {
            return None;
        }
        inbox.fresh = false;
        Some((Arc::clone(&inbox.session), inbox.started.take()))
    }

    fn lock(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }
}
