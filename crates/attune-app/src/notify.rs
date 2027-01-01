//! Signals outside the window when a meeting's work in the background
//! ends: a notification, the Dock icon's progress bar and its badge.
//!
//! **When a notification is posted.** A meeting's final transcript is done
//! or failed (its status leaves recording, interrupted or live for final or
//! failed), or its outcomes and summary are written or failed (they leave
//! pending or being written). Only a change the window saw happen counts:
//! a meeting already finished at launch, or first listed finished, posts
//! nothing. Nothing is posted for the meeting the person is looking at:
//! the main window focused and showing it. The Settings switch
//! ([`Setting`]) turns notifications off; the Dock goes on either way.
//!
//! **Permission.** Asked the first time a notification would be posted,
//! never at launch: the notices wait for the answer, posted if the person
//! allows them and dropped if not. macOS shows its prompt only the first
//! time it is asked; after that it answers at once, so each later notice
//! asks again, and a person who allows notifications in System Settings
//! later gets the next one. A refusal changes nothing else.
//!
//! **A click** opens the meeting: the Summary tab for its outcomes, its
//! transcript (the page itself, the side panel as it was) for the final
//! pass. The meeting and the pass travel in the notification's user info
//! ([`Opens::info`]). A click that launched the app waits for the
//! library's first read.
//!
//! **The Dock.** While a final pass or an outcomes pass runs, a bar over
//! the icon shows the share done: the final pass's share of the recording
//! transcribed (what "Transcribing · 42%" says), and the outcomes' parts
//! read for a meeting read in parts. Several at once (the final pass of
//! one meeting while another's outcomes are written, or outcomes waiting
//! their turn) show their mean, a share not known yet counting as none.
//! The badge counts the meetings that finished, or failed, while the
//! person was not looking at them and that they have not looked at since;
//! looking at one takes it off. It is kept for the life of the app.
//!
//! Neither ever takes focus, bounces the icon or plays a sound. All of it
//! goes through a [`Desktop`]: UserNotifications and the Dock tile in the
//! app (`macos/desktop.rs`), a stand-in in tests, so no test posts a
//! notification or touches the Dock. The notifications
//! are Rune's (`rune-notify`, which Rune's own apps post with).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use attune_core::finish;
use attune_core::library::LibrarySnapshot;
use attune_core::meeting::{SavedMeeting, Status};
use attune_core::outcomes::Progress;
use attune_core::transcript::MeetingId;
use rune::Waker;
use uuid::Uuid;

use crate::screen::Tab;
use crate::settings::{CallNoticePrefs, Settings};

/// Which of a meeting's passes ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pass {
    /// The final transcript.
    Transcript,
    /// The outcomes and summary.
    Outcomes,
    /// A live alert rule that fired while Attune was in the background.
    Alert,
    /// A call recording disclosure notice copied to the clipboard on Call start.
    CallNotice,
}

impl Pass {
    fn id(self) -> &'static str {
        match self {
            Pass::Transcript => "transcript",
            Pass::Outcomes => "outcomes",
            Pass::Alert => "alert",
            Pass::CallNotice => "call-notice",
        }
    }
}

/// What a click on a notification opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opens {
    pub meeting: MeetingId,
    pub pass: Pass,
}

impl Opens {
    /// The side panel's tab it shows: Summary for the outcomes, Alerts for
    /// a live alert, none for the transcript, which is the page itself.
    pub fn tab(self) -> Option<Tab> {
        match self.pass {
            Pass::Transcript | Pass::CallNotice => None,
            Pass::Outcomes => Some(Tab::Summary),
            Pass::Alert => Some(Tab::Alerts),
        }
    }

    /// What the notification carries, for its click.
    pub fn info(self) -> Vec<(String, String)> {
        vec![
            ("meeting".into(), self.meeting.0.to_string()),
            ("pass".into(), self.pass.id().into()),
        ]
    }

    /// What a click's user info opens; none for one this app did not post.
    pub fn from_info(info: &[(String, String)]) -> Option<Opens> {
        let get = |key: &str| info.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        let meeting = MeetingId(Uuid::parse_str(get("meeting")?).ok()?);
        let pass = match get("pass")? {
            "transcript" => Pass::Transcript,
            "outcomes" => Pass::Outcomes,
            "alert" => Pass::Alert,
            "call-notice" => Pass::CallNotice,
            _ => return None,
        };
        Some(Opens { meeting, pass })
    }
}

/// One notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// One per meeting and pass: a newer one replaces the one before.
    pub id: String,
    /// The meeting's title.
    pub title: String,
    /// What happened.
    pub body: String,
    pub opens: Opens,
}

impl Notice {
    fn of(meeting: &SavedMeeting, pass: Pass, ended: &Ended) -> Notice {
        let body = match (pass, ended) {
            (Pass::Transcript, Ended::Done) => "The final transcript is ready.".to_string(),
            (Pass::Transcript, Ended::Failed(reason)) => {
                format!("The final transcript could not be made: {reason}.")
            }
            (Pass::Outcomes, Ended::Done) => "The outcomes and summary are ready.".to_string(),
            (Pass::Outcomes, Ended::Failed(reason)) => {
                format!("The outcomes could not be written: {reason}.")
            }
            (Pass::Alert | Pass::CallNotice, _) => String::new(),
        };
        Notice {
            id: format!("{}-{}", meeting.id.0, pass.id()),
            title: meeting.display_title().to_string(),
            body,
            opens: Opens {
                meeting: meeting.id,
                pass,
            },
        }
    }
}

/// What the Dock icon shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dock {
    /// The share of the running passes done, 0 to 100; none while none
    /// runs.
    pub progress: Option<u8>,
    /// Meetings finished and not looked at since; none shows at 0.
    pub badge: usize,
}

/// Where notifications and the Dock's signals go.
pub trait Desktop {
    /// Asks whether the app may post notifications: macOS prompts the
    /// person the first time and answers at once after. `answer` hears,
    /// on any thread.
    fn ask(&mut self, answer: Box<dyn FnOnce(bool) + Send>);
    /// Posts `notice`, silent.
    fn post(&mut self, notice: &Notice);
    /// Calls `click` with what each click on one of the app's
    /// notifications opens, on any thread.
    fn on_click(&mut self, click: Box<dyn Fn(Opens) + Send + Sync>);
    /// Shows `dock` on the Dock icon.
    fn show(&mut self, dock: Dock);
    /// Copies `text` to the system clipboard without stealing focus.
    fn copy(&mut self, text: &str);
}

/// Whether notifications are on: the Settings window's switch, which the
/// main window reads. Absent from `settings.json` is on.
#[derive(Clone)]
pub struct Setting {
    on: Arc<AtomicBool>,
    save: Option<Arc<dyn Fn(bool) + Send + Sync>>,
}

impl Default for Setting {
    fn default() -> Self {
        Setting::new(true)
    }
}

impl Setting {
    pub fn new(on: bool) -> Self {
        Setting {
            on: Arc::new(AtomicBool::new(on)),
            save: None,
        }
    }

    /// As `settings.json` at `path` keeps it, absent being on; each change
    /// is saved there.
    pub fn saved_in(path: PathBuf) -> Self {
        let on = Settings::load(&path).notifications.unwrap_or(true);
        let save = move |on| {
            if let Err(error) = Settings::update(&path, |s| s.notifications = Some(on)) {
                eprintln!(
                    "attune-app: could not save the notifications choice in {}: {error}",
                    path.display()
                );
            }
        };
        Setting {
            save: Some(Arc::new(save)),
            ..Setting::new(on)
        }
    }

    /// As `settings.json` at `path` keeps live alert notifications, absent
    /// being on; each change is saved there.
    pub fn alerts_saved_in(path: PathBuf) -> Self {
        let on = Settings::load(&path).alert_notifications.unwrap_or(true);
        let save = move |on| {
            if let Err(error) = Settings::update(&path, |s| s.alert_notifications = Some(on)) {
                eprintln!(
                    "attune-app: could not save the alert notifications choice in {}: {error}",
                    path.display()
                );
            }
        };
        Setting {
            save: Some(Arc::new(save)),
            ..Setting::new(on)
        }
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Turns notifications on or off, and saves it.
    pub fn set(&self, on: bool) {
        if self.on.swap(on, Ordering::Relaxed) != on
            && let Some(save) = &self.save
        {
            save(on);
        }
    }
}

/// How a pass ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ended {
    Done,
    /// Why, as the window says it.
    Failed(String),
}

/// Where one of a meeting's passes is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    /// Not begun, and not waiting to: outcomes nobody asked for.
    Absent,
    Working,
    Ended(Ended),
}

fn transcript(meeting: &SavedMeeting) -> Stage {
    match &meeting.status {
        Status::Recording | Status::Interrupted | Status::Live => Stage::Working,
        Status::Final => Stage::Ended(Ended::Done),
        Status::Failed(reason) => Stage::Ended(Ended::Failed(reason.clone())),
    }
}

fn outcomes(meeting: &SavedMeeting) -> Stage {
    match &meeting.progress {
        None => Stage::Absent,
        Some(Progress::Pending | Progress::Writing { .. }) => Stage::Working,
        Some(Progress::Written(_)) => Stage::Ended(Ended::Done),
        Some(Progress::Failed { reason }) => Stage::Ended(Ended::Failed(reason.clone())),
    }
}

/// The Dock's bar: the mean share done of the passes running, or none.
/// A final pass runs while the finisher says so; outcomes run while they
/// are pending or being written once the meeting's final pass has ended
/// (before that they wait for it).
pub fn progress(catalog: &LibrarySnapshot, finishing: &finish::Progress) -> Option<u8> {
    let mut shares: Vec<u32> = Vec::new();
    if let Some((_, share)) = finishing.working {
        shares.push(share.map_or(0, u32::from));
    }
    for meeting in saved(catalog) {
        if transcript(&meeting) == Stage::Working {
            continue;
        }
        match &meeting.progress {
            Some(Progress::Pending) => shares.push(0),
            Some(Progress::Writing { parts_read, parts }) => {
                shares.push((parts_read.saturating_mul(100) / (*parts).max(1)).min(100));
            }
            _ => {}
        }
    }
    let count = u32::try_from(shares.len()).ok().filter(|n| *n > 0)?;
    u8::try_from(shares.iter().sum::<u32>() / count).ok()
}

/// Every meeting the library lists, as it read them.
fn saved(catalog: &LibrarySnapshot) -> impl Iterator<Item = Arc<SavedMeeting>> + '_ {
    catalog
        .meetings
        .iter()
        .filter_map(|summary| catalog.open(summary.id))
        .map(|open| open.meeting)
}

enum Message {
    Answer(bool),
    Click(Opens),
}

/// The signals for the main window: it hands over what it shows at each
/// `poll`, and opens what a click asks for.
pub struct Notifier {
    desktop: Box<dyn Desktop>,
    setting: Setting,
    alert_setting: Setting,
    call_notice: Option<CallNoticePrefs>,
    /// Each listed meeting's passes as last read.
    stages: HashMap<MeetingId, (Stage, Stage)>,
    /// What the last `poll` read: the library's and the final pass's
    /// revisions, and the meeting looked at.
    read: Option<(u64, u64, Option<MeetingId>)>,
    /// Finished, not looked at since.
    unseen: HashSet<MeetingId>,
    /// As shown on the Dock.
    dock: Dock,
    /// Notices waiting for permission, while it is asked.
    waiting: Vec<Notice>,
    asking: bool,
    inbox: Receiver<Message>,
    outbox: Sender<Message>,
    wake: Arc<Mutex<Option<Waker>>>,
}

impl Notifier {
    /// Signals through `desktop`, notifying while `setting` is on. Hears
    /// clicks from now: one that launched the app arrives too.
    pub fn new(mut desktop: Box<dyn Desktop>, setting: Setting) -> Notifier {
        let (outbox, inbox) = mpsc::channel();
        let wake: Arc<Mutex<Option<Waker>>> = Arc::default();
        let (clicks, waking) = (Mutex::new(outbox.clone()), wake.clone());
        desktop.on_click(Box::new(move |opens| {
            let sent = lock(&clicks).send(Message::Click(opens)).is_ok();
            if sent && let Some(wake) = lock(&waking).clone() {
                wake();
            }
        }));
        Notifier {
            desktop,
            setting,
            alert_setting: Setting::default(),
            call_notice: None,
            stages: HashMap::new(),
            read: None,
            unseen: HashSet::new(),
            dock: Dock::default(),
            waiting: Vec::new(),
            asking: false,
            inbox,
            outbox,
            wake,
        }
    }

    /// Uses `setting` to gate live alert notifications while unfocused.
    pub fn with_alert_setting(mut self, setting: Setting) -> Self {
        self.alert_setting = setting;
        self
    }

    /// Uses `prefs` to copy and notify on Call recording start.
    pub fn with_call_notice(mut self, prefs: CallNoticePrefs) -> Self {
        self.call_notice = Some(prefs);
        self
    }

    /// Wakes the window with `wake` when an answer or a click arrives.
    pub fn wake_with(&self, wake: Waker) {
        *lock(&self.wake) = Some(wake);
    }

    /// Reads the library and the final pass, with `looking_at` the meeting
    /// on screen in the focused main window: notifies, asks, and shows the
    /// Dock as they say. Returns what a click asked to open.
    pub fn poll(
        &mut self,
        catalog: &LibrarySnapshot,
        finishing: &finish::Progress,
        looking_at: Option<MeetingId>,
    ) -> Option<Opens> {
        let mut opens = None;
        while let Ok(message) = self.inbox.try_recv() {
            match message {
                Message::Answer(allowed) => {
                    self.asking = false;
                    let waiting = std::mem::take(&mut self.waiting);
                    for notice in waiting {
                        let allowed_here = match notice.opens.pass {
                            Pass::Alert => self.alert_setting.on(),
                            Pass::CallNotice => self
                                .call_notice
                                .as_ref()
                                .is_some_and(CallNoticePrefs::enabled),
                            Pass::Transcript | Pass::Outcomes => {
                                self.setting.on() && looking_at != Some(notice.opens.meeting)
                            }
                        };
                        if allowed && allowed_here {
                            self.desktop.post(&notice);
                        }
                    }
                }
                Message::Click(clicked) => opens = Some(clicked),
            }
        }
        let read = (catalog.revision, finishing.revision, looking_at);
        if self.read == Some(read) {
            return opens;
        }
        let library_changed = self
            .read
            .is_none_or(|(seen, _, _)| seen != catalog.revision);
        self.read = Some(read);
        if library_changed {
            self.read_library(catalog, looking_at);
        }
        if let Some(id) = looking_at {
            self.unseen.remove(&id);
        }
        let dock = Dock {
            progress: progress(catalog, finishing),
            badge: self.unseen.len(),
        };
        if dock != self.dock {
            self.dock = dock;
            self.desktop.show(dock);
        }
        opens
    }

    /// Notices the passes that ended since the last read.
    fn read_library(&mut self, catalog: &LibrarySnapshot, looking_at: Option<MeetingId>) {
        let before = std::mem::take(&mut self.stages);
        for meeting in saved(catalog) {
            let now = (transcript(&meeting), outcomes(&meeting));
            if let Some((transcript_was, outcomes_was)) = before.get(&meeting.id) {
                for (pass, was, is) in [
                    (Pass::Transcript, transcript_was, &now.0),
                    (Pass::Outcomes, outcomes_was, &now.1),
                ] {
                    if let (Stage::Working, Stage::Ended(ended)) = (was, is) {
                        self.ended(&meeting, pass, ended, looking_at);
                    }
                }
            }
            self.stages.insert(meeting.id, now);
        }
        self.unseen.retain(|id| catalog.meeting(*id).is_some());
    }

    fn ended(
        &mut self,
        meeting: &SavedMeeting,
        pass: Pass,
        ended: &Ended,
        looking_at: Option<MeetingId>,
    ) {
        if looking_at == Some(meeting.id) {
            return;
        }
        self.unseen.insert(meeting.id);
        if !self.setting.on() {
            return;
        }
        self.queue(Notice::of(meeting, pass, ended));
    }

    /// Posts a notification for a live alert when Attune is unfocused and
    /// live alert notifications are on.
    pub fn notify_alert(
        &mut self,
        meeting: MeetingId,
        title: &str,
        rule: &str,
        reason: &str,
        focused: bool,
    ) {
        if focused || !self.alert_setting.on() {
            return;
        }
        let body = if reason.trim().is_empty() {
            rule.to_string()
        } else {
            format!("{rule}: {reason}")
        };
        self.queue(Notice {
            id: format!("{}-alert-{rule}", meeting.0),
            title: title.to_string(),
            body,
            opens: Opens {
                meeting,
                pass: Pass::Alert,
            },
        });
    }

    /// Copies the call recording disclosure notice to the clipboard without
    /// stealing focus and posts a silent reminder notification, even when the
    /// main window is focused. Does nothing when the feature toggle is off.
    pub fn notify_call_notice(&mut self, meeting: MeetingId) {
        let Some(prefs) = &self.call_notice else {
            return;
        };
        if !prefs.enabled() {
            return;
        }
        let text = prefs.resolved_text();
        self.desktop.copy(&text);
        self.queue(Notice {
            id: format!("{}-{}", meeting.0, Pass::CallNotice.id()),
            title: "Meeting notice copied".to_string(),
            body: "Press ⌘V to paste it in the meeting chat.".to_string(),
            opens: Opens {
                meeting,
                pass: Pass::CallNotice,
            },
        });
    }

    fn queue(&mut self, notice: Notice) {
        self.waiting.push(notice);
        if self.asking {
            return;
        }
        self.asking = true;
        let (outbox, wake) = (self.outbox.clone(), self.wake.clone());
        self.desktop.ask(Box::new(move |allowed| {
            let sent = outbox.send(Message::Answer(allowed)).is_ok();
            if sent && let Some(wake) = lock(&wake).clone() {
                wake();
            }
        }));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
