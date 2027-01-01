//! Send to Reminders: action items added to the macOS Reminders app, on
//! the `attune-reminders` thread, which asks macOS for access the first
//! time and then adds one reminder per item (`attune_core::export::
//! reminder`: the title, the owner and the meeting in the notes, the due
//! date when there is one). It only adds: it never reads, changes or
//! deletes a reminder.
//!
//! The store is a [`ReminderStore`]: EventKit in the app
//! (`macos/reminders.rs`), a stand-in in tests, so no test reaches the
//! person's Reminders. It is opened on the thread, the first time it is
//! needed. Asking blocks
//! this thread, never the window's, until the person answers.
//!
//! The window learns what happened from [`Reminders::poll`] ([`Reply`]),
//! woken as the import thread wakes it, and marks each item added as sent
//! (`OutcomeEdit::SentToReminders`), so it never sends one twice without
//! asking.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use attune_core::actions::ActionId;
use attune_core::export::Reminder;
use attune_core::meeting::SavedMeeting;
use attune_core::outcomes::Outcome;
use rune::Waker;

/// System Settings' Reminders list, where the person allows the app to add
/// reminders (the anchor the permissions' lists use, `permissions.rs`).
pub const SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Reminders";

/// Whether the app may add reminders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    Granted,
    /// The person said no, now or before, or a profile forbids it: only
    /// System Settings can allow it.
    Refused,
    /// macOS could not be asked, and why.
    Failed(String),
}

/// Where reminders go: Reminders through EventKit, or a stand-in.
pub trait ReminderStore {
    /// Whether reminders may be added, asking the person the first time;
    /// blocks until they answer.
    fn access(&mut self) -> Access;
    /// Adds `reminder` to the default list; the reason when it could not.
    fn add(&mut self, reminder: &Reminder) -> Result<(), String>;
}

/// What became of a [`Reminders::send`].
#[derive(Clone, Debug)]
pub enum Reply {
    /// The items added, in order, and why the next was not, if one failed
    /// (those after it were not tried).
    Added {
        meeting: Arc<SavedMeeting>,
        added: Vec<(Option<ActionId>, Outcome)>,
        failed: Option<String>,
    },
    /// Access is refused: nothing was added.
    Refused,
}

struct Job {
    meeting: Arc<SavedMeeting>,
    items: Vec<(Option<ActionId>, Outcome, Reminder)>,
}

/// The `attune-reminders` thread; it ends when this is dropped.
pub struct Reminders {
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    wake: Arc<Mutex<Option<Waker>>>,
}

impl Reminders {
    /// Starts the thread; `open` makes its store there, when the first
    /// items are sent.
    pub fn spawn(
        open: impl FnOnce() -> Box<dyn ReminderStore> + Send + 'static,
    ) -> std::io::Result<Reminders> {
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (answer, replies) = mpsc::channel();
        let wake: Arc<Mutex<Option<Waker>>> = Arc::default();
        let waking = wake.clone();
        thread::Builder::new()
            .name("attune-reminders".into())
            .spawn(move || {
                let mut open = Some(open);
                let mut store: Option<Box<dyn ReminderStore>> = None;
                while let Ok(job) = inbox.recv() {
                    let store = match (&mut store, open.take()) {
                        (Some(store), _) => store,
                        (None, Some(open)) => store.insert(open()),
                        (None, None) => return,
                    };
                    let reply = match store.access() {
                        Access::Granted => {
                            let mut added = Vec::new();
                            let mut failed = None;
                            for (action_id, outcome, reminder) in job.items {
                                match store.add(&reminder) {
                                    Ok(()) => added.push((action_id, outcome)),
                                    Err(reason) => {
                                        failed = Some(reason);
                                        break;
                                    }
                                }
                            }
                            Reply::Added {
                                meeting: job.meeting,
                                added,
                                failed,
                            }
                        }
                        Access::Refused => Reply::Refused,
                        Access::Failed(reason) => Reply::Added {
                            meeting: job.meeting,
                            added: Vec::new(),
                            failed: Some(reason),
                        },
                    };
                    // The window may have gone; then nobody needs it.
                    if answer.send(reply).is_err() {
                        return;
                    }
                    let wake = waking.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    if let Some(wake) = wake {
                        wake();
                    }
                }
            })?;
        Ok(Reminders {
            jobs,
            replies,
            wake,
        })
    }

    /// Wakes the window with `wake` when a reply arrives.
    pub fn wake_with(&self, wake: Waker) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
    }

    /// Adds `items` of `meeting`, each an action item (and its tracked
    /// [`ActionId`], when tracked) with its reminder, in order, without waiting.
    pub fn send(
        &self,
        meeting: Arc<SavedMeeting>,
        items: Vec<(Option<ActionId>, Outcome, Reminder)>,
    ) {
        // A stopped thread adds nothing, and the window hears nothing back.
        self.jobs.send(Job { meeting, items }).ok();
    }

    /// The next reply, if one has come.
    pub fn poll(&self) -> Option<Reply> {
        self.replies.try_recv().ok()
    }
}
