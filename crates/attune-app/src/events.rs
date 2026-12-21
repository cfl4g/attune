//! From Calendar: the calendar events on now, or starting in the next
//! [`AHEAD`], read on the `attune-calendar` thread so the new-meeting card
//! can fill its title and agenda from one (ADR 0007, "Calendar agendas are
//! back").
//!
//! The calendar is an [`EventStore`]: EventKit in the app
//! (`macos/calendar.rs`), a stand-in in tests and scenes, so no test reads
//! the person's calendar. It is opened on the thread the first time From
//! Calendar is pressed, which is when macOS asks for access, as Hex makes
//! its EventKit store only once calendar access is wanted
//! (`src/calendar.swift`, anomalyco/hex@a7548271); asking blocks this
//! thread, never the window's, until the person answers. Send to
//! Reminders' thread (`crate::reminders`) is built the same way.
//!
//! What it reads stays on this Mac: the events go to the window, which
//! keeps an event's title and the agenda read from its notes in the
//! meeting's setup and nothing else (ADR 0004).

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use attune_core::date::Timestamp;
use rune::Waker;

/// How far ahead From Calendar looks for a meeting that has not started:
/// people open the new-meeting card a few minutes early, and calendars
/// lay meetings out on quarter hours, so the next quarter hour finds the
/// meeting about to start without offering the one after it.
pub const AHEAD: i64 = 15 * 60;

/// System Settings' Calendars list, where the person allows the app to
/// read events (the anchor `reminders::SETTINGS_URL` uses for Reminders).
pub const SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Calendars";

/// Whether the app may read the calendar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    Granted,
    /// The person said no, now or before, or a profile forbids it: only
    /// System Settings can allow it.
    Refused,
    /// macOS could not be asked, and why.
    Failed(String),
}

/// One calendar event, as much of it as From Calendar uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub title: String,
    /// The invite's notes, where its agenda is written.
    pub notes: String,
    pub start: Timestamp,
    pub end: Timestamp,
    /// An all-day event (a holiday, a trip) is no meeting.
    pub all_day: bool,
}

/// Where events come from: the calendar through EventKit, or a stand-in.
pub trait EventStore {
    /// Whether events may be read, asking the person the first time;
    /// blocks until they answer.
    fn access(&mut self) -> Access;
    /// The events that overlap `from` to `to`, from every calendar,
    /// leaving out those cancelled or that the person declined; the
    /// reason when they could not be read.
    fn events(&mut self, from: Timestamp, to: Timestamp) -> Result<Vec<Event>, String>;
}

/// What a [`Events::read`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// The meetings on now or starting within [`AHEAD`], earliest first;
    /// none, one, or several to pick from.
    Found(Vec<Event>),
    /// Access is refused: nothing was read.
    Refused,
    /// Why the calendar could not be read.
    Failed(String),
}

/// The `attune-calendar` thread; it ends when this is dropped.
pub struct Events {
    asks: Sender<Timestamp>,
    replies: Receiver<Reply>,
    wake: Arc<Mutex<Option<Waker>>>,
}

impl Events {
    /// Starts the thread; `open` makes its store there, when From
    /// Calendar is first pressed.
    pub fn spawn(
        open: impl FnOnce() -> Box<dyn EventStore> + Send + 'static,
    ) -> std::io::Result<Events> {
        let (asks, inbox) = mpsc::channel::<Timestamp>();
        let (answer, replies) = mpsc::channel();
        let wake: Arc<Mutex<Option<Waker>>> = Arc::default();
        let waking = wake.clone();
        thread::Builder::new()
            .name("attune-calendar".into())
            .spawn(move || {
                let mut open = Some(open);
                let mut store: Option<Box<dyn EventStore>> = None;
                while let Ok(now) = inbox.recv() {
                    let store = match (&mut store, open.take()) {
                        (Some(store), _) => store,
                        (None, Some(open)) => store.insert(open()),
                        (None, None) => return,
                    };
                    let reply = match store.access() {
                        Access::Granted => meetings(store.as_mut(), now),
                        Access::Refused => Reply::Refused,
                        Access::Failed(reason) => Reply::Failed(reason),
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
        Ok(Events {
            asks,
            replies,
            wake,
        })
    }

    /// Wakes the window with `wake` when a reply arrives.
    pub fn wake_with(&self, wake: Waker) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
    }

    /// Reads the meetings around `now`, without waiting.
    pub fn read(&self, now: Timestamp) {
        // A stopped thread reads nothing, and the window hears nothing back.
        self.asks.send(now).ok();
    }

    /// The next reply, if one has come.
    pub fn poll(&self) -> Option<Reply> {
        self.replies.try_recv().ok()
    }
}

/// The meetings on at `now` or starting within [`AHEAD`]: not all day,
/// not over, earliest first.
fn meetings(store: &mut dyn EventStore, now: Timestamp) -> Reply {
    let until = now.shifted(AHEAD);
    match store.events(now, until) {
        Ok(mut events) => {
            events.retain(|e| !e.all_day && e.end > now && e.start < until);
            events.sort_by_key(|e| (e.start, e.end));
            Reply::Found(events)
        }
        Err(reason) => Reply::Failed(reason),
    }
}
