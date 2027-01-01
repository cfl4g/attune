//! Notifications and the Dock icon's signals through the window, with a
//! stand-in desktop: never a real notification, never the real Dock. The
//! library is the invented one the scenes show, changed as the final pass
//! and the outcomes pass would change it; the window reads it as it reads
//! the library thread's publications.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use attune_app::notify::{Desktop, Dock, Notice, Notifier, Opens, Pass, Setting};
use attune_app::offscreen;
use attune_app::scenes::{self, meetings};
use attune_app::screen::{self, Page, SIZE, Tab, Ui};
use attune_core::finish;
use attune_core::library::LibrarySnapshot;
use attune_core::meeting::{SavedMeeting, Status};
use attune_core::outcomes::Progress;
use attune_core::session::SessionSnapshot;
use attune_core::transcript::MeetingId;
use rune::Runtime;

type Answer = Box<dyn FnOnce(bool) + Send>;
type Click = Box<dyn Fn(Opens) + Send + Sync>;

/// What the stand-in was asked and shown.
#[derive(Default)]
struct Log {
    asked: usize,
    /// Questions not answered yet.
    answers: Vec<Answer>,
    posted: Vec<Notice>,
    /// Each change to the Dock, in order.
    docks: Vec<Dock>,
    /// Each text copied to the clipboard, in order.
    copied: Vec<String>,
    click: Option<Click>,
}

struct StandIn(Arc<Mutex<Log>>);

impl Desktop for StandIn {
    fn ask(&mut self, answer: Answer) {
        let mut log = self.0.lock().unwrap();
        log.asked += 1;
        log.answers.push(answer);
    }

    fn post(&mut self, notice: &Notice) {
        self.0.lock().unwrap().posted.push(notice.clone());
    }

    fn on_click(&mut self, click: Click) {
        self.0.lock().unwrap().click = Some(click);
    }

    fn show(&mut self, dock: Dock) {
        self.0.lock().unwrap().docks.push(dock);
    }

    fn copy(&mut self, text: &str) {
        self.0.lock().unwrap().copied.push(text.to_string());
    }
}

/// The window over the invented library: the planning meeting final with
/// its outcomes written, the stand-up waiting for its final pass, and the
/// rest final. Unfocused, on the live page.
struct Desk {
    rt: Runtime<Ui>,
    log: Arc<Mutex<Log>>,
    setting: Setting,
    library: Vec<SavedMeeting>,
    /// How often the window was brought forward.
    shown: Rc<Cell<usize>>,
    finishing: u64,
}

impl Desk {
    fn new() -> Desk {
        let mut desk = Desk::unread();
        desk.change(meetings::PLANNING, |_| {});
        desk
    }

    /// The window before the library's first read.
    fn unread() -> Desk {
        let log = Arc::new(Mutex::new(Log::default()));
        let setting = Setting::new(true);
        let notifier = Notifier::new(Box::new(StandIn(log.clone())), setting.clone());
        let shown = Rc::new(Cell::new(0));
        let shows = shown.clone();
        let library = every_meeting(&scenes::library());
        let ui = Ui::showing(SessionSnapshot::default())
            .with_notifier(notifier)
            .with_window(move || shows.set(shows.get() + 1));
        let rt = common::with_poll(offscreen::runtime(ui, SIZE));
        let mut desk = Desk {
            rt,
            log,
            setting,
            library,
            shown,
            finishing: 0,
        };
        desk.settle();
        desk
    }

    fn settle(&mut self) {
        self.rt.update_if(|_, _| true);
        common::settle(&mut self.rt);
    }

    /// The library publishes `id` as `change` makes it.
    fn change(&mut self, id: MeetingId, change: impl FnOnce(&mut SavedMeeting)) {
        let meeting = self.library.iter_mut().find(|m| m.id == id).unwrap();
        change(meeting);
        let library = LibrarySnapshot::of(self.library.clone());
        self.rt.update_if(move |ui, _| {
            ui.show_library(library);
            true
        });
        common::settle(&mut self.rt);
    }

    /// The final pass publishes `working`.
    fn finishing(&mut self, working: Option<(MeetingId, Option<u8>)>) {
        self.finishing += 1;
        let progress = finish::Progress {
            revision: self.finishing,
            working,
        };
        self.rt.update_if(move |ui, _| {
            ui.show_finishing(progress);
            true
        });
        common::settle(&mut self.rt);
    }

    /// The window gains or loses focus, as `App::on_focus` says.
    fn focus(&mut self, focused: bool) {
        self.rt.update_if(move |ui, tx| {
            screen::on_focus(ui, focused, tx);
            true
        });
        common::settle(&mut self.rt);
    }

    fn open(&mut self, id: MeetingId) {
        self.rt.update_if(move |ui, _| {
            ui.open_meeting(id, None);
            true
        });
        common::settle(&mut self.rt);
    }

    /// macOS answers every question asked so far.
    fn answer(&mut self, allowed: bool) {
        let answers = std::mem::take(&mut self.log.lock().unwrap().answers);
        for answer in answers {
            answer(allowed);
        }
        self.settle();
    }

    /// The person clicks `notice`, as macOS hands its user info back.
    fn click(&mut self, notice: &Notice) {
        let opens = Opens::from_info(&notice.opens.info()).unwrap();
        (self.log.lock().unwrap().click.as_ref().unwrap())(opens);
        self.settle();
    }

    fn asked(&self) -> usize {
        self.log.lock().unwrap().asked
    }

    fn posted(&self) -> Vec<Notice> {
        self.log.lock().unwrap().posted.clone()
    }

    /// The Dock as last shown; untouched is the plain icon.
    fn dock(&self) -> Dock {
        self.log
            .lock()
            .unwrap()
            .docks
            .last()
            .copied()
            .unwrap_or_default()
    }
}

fn every_meeting(library: &LibrarySnapshot) -> Vec<SavedMeeting> {
    library
        .meetings
        .iter()
        .map(|m| (*library.open(m.id).unwrap().meeting).clone())
        .collect()
}

fn titled(title: &str) -> impl FnOnce(&mut SavedMeeting) {
    let title = title.to_string();
    move |m| m.title = title
}

#[test]
fn notify_nothing_is_asked_or_posted_at_launch_for_meetings_already_finished() {
    let mut desk = Desk::new();
    // The library lists them again, unchanged but for a title.
    desk.change(meetings::PLANNING, titled("Planning"));
    assert_eq!(desk.asked(), 0, "no permission asked at launch");
    assert!(desk.posted().is_empty());
    assert_eq!(desk.dock(), Dock::default());
}

#[test]
fn notify_asks_at_the_first_notice_and_posts_it_once_allowed() {
    let mut desk = Desk::new();
    desk.change(meetings::STANDUP, titled("Stand-up"));
    assert_eq!(desk.asked(), 0);

    desk.change(meetings::STANDUP, |m| m.status = Status::Final);
    assert_eq!(desk.asked(), 1, "asked when the first notice is due");
    assert!(desk.posted().is_empty(), "nothing posted before the answer");

    desk.answer(true);
    let posted = desk.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].title, "Stand-up");
    assert_eq!(posted[0].body, "The final transcript is ready.");
    assert_eq!(
        posted[0].opens,
        Opens {
            meeting: meetings::STANDUP,
            pass: Pass::Transcript
        }
    );

    // Its outcomes, later: macOS answers at once now, and it posts.
    desk.change(meetings::STANDUP, |m| m.progress = Some(Progress::Pending));
    desk.change(meetings::STANDUP, |m| {
        m.progress = Some(Progress::Failed {
            reason: "the language model stopped".into(),
        })
    });
    assert_eq!(desk.asked(), 2);
    desk.answer(true);
    let posted = desk.posted();
    assert_eq!(posted.len(), 2);
    assert_eq!(posted[1].title, "Stand-up");
    assert_eq!(
        posted[1].body,
        "The outcomes could not be written: the language model stopped."
    );
    assert_ne!(posted[0].id, posted[1].id, "one notification per pass");
}

#[test]
fn notify_refused_posts_nothing_and_changes_nothing_else() {
    let mut desk = Desk::new();
    desk.change(meetings::STANDUP, |m| {
        m.status = Status::Failed("the recording is missing".into())
    });
    assert_eq!(desk.asked(), 1);
    desk.answer(false);
    assert!(desk.posted().is_empty());
    // The Dock counts it all the same, and the window says nothing.
    assert_eq!(desk.dock().badge, 1);
    assert_eq!(desk.rt.state.page, Page::Live);

    // A later notice asks again (macOS answers without a prompt) and is
    // dropped on the same answer.
    desk.change(meetings::STANDUP, |m| m.progress = Some(Progress::Pending));
    desk.change(meetings::STANDUP, |m| {
        m.progress = Some(Progress::Failed {
            reason: "no model".into(),
        })
    });
    assert_eq!(desk.asked(), 2);
    desk.answer(false);
    assert!(desk.posted().is_empty());
    assert_eq!(desk.dock().badge, 1, "one meeting");
}

#[test]
fn notify_failed_final_pass_names_the_meeting_and_the_reason() {
    let mut desk = Desk::new();
    desk.change(meetings::STANDUP, |m| {
        m.status = Status::Failed("the recording is missing".into())
    });
    desk.answer(true);
    let posted = desk.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].title, "Untitled meeting");
    assert_eq!(
        posted[0].body,
        "The final transcript could not be made: the recording is missing."
    );
}

#[test]
fn notify_never_for_the_meeting_the_person_is_looking_at() {
    let mut desk = Desk::new();
    desk.open(meetings::STANDUP);
    desk.focus(true);
    desk.change(meetings::STANDUP, |m| m.status = Status::Final);
    assert_eq!(desk.asked(), 0, "nothing to ask for");
    assert_eq!(desk.dock().badge, 0, "seen as it finished");

    // The same meeting on screen while the app is in the background.
    desk.focus(false);
    desk.change(meetings::STANDUP, |m| m.progress = Some(Progress::Pending));
    desk.change(meetings::STANDUP, |m| {
        m.progress = Some(Progress::Failed {
            reason: "no model".into(),
        })
    });
    desk.answer(true);
    assert_eq!(desk.posted().len(), 1, "posted while not in front");

    // In front, on another meeting.
    desk.focus(true);
    desk.open(meetings::CALL);
    desk.change(meetings::PLANNING, |m| m.status = Status::Live);
    desk.change(meetings::PLANNING, |m| m.status = Status::Final);
    desk.answer(true);
    let posted = desk.posted();
    assert_eq!(posted.len(), 2, "posted for the meeting not on screen");
    assert_eq!(posted[1].opens.meeting, meetings::PLANNING);
}

#[test]
fn notify_switch_off_posts_and_asks_nothing_but_the_dock_goes_on() {
    let mut desk = Desk::new();
    desk.setting.set(false);
    desk.change(meetings::STANDUP, |m| m.status = Status::Final);
    assert_eq!(desk.asked(), 0);
    assert!(desk.posted().is_empty());
    assert_eq!(desk.dock().badge, 1);

    desk.setting.set(true);
    desk.change(meetings::PLANNING, |m| m.progress = Some(Progress::Pending));
    desk.change(meetings::PLANNING, |m| {
        m.progress = Some(Progress::Failed {
            reason: "no model".into(),
        })
    });
    assert_eq!(desk.asked(), 1, "on again, it asks");
}

#[test]
fn notify_click_opens_the_meeting_at_the_matching_tab() {
    let mut desk = Desk::new();
    let written = desk
        .library
        .iter()
        .find(|m| m.id == meetings::PLANNING)
        .unwrap()
        .progress
        .clone();
    desk.change(meetings::PLANNING, |m| m.progress = Some(Progress::Pending));
    desk.change(meetings::PLANNING, |m| m.progress = written);
    desk.change(meetings::STANDUP, |m| m.status = Status::Final);
    desk.answer(true);
    let posted = desk.posted();
    assert_eq!(posted.len(), 2);
    let (outcomes, transcript) = (&posted[0], &posted[1]);
    assert_eq!(outcomes.body, "The outcomes and summary are ready.");
    assert_eq!(outcomes.opens.tab(), Some(Tab::Summary));

    // The person had the side panel shut on another tab.
    desk.rt.state.show_saved_tab(Tab::Notes);
    desk.rt.state.side_panel = false;
    desk.click(outcomes);
    assert_eq!(desk.rt.state.page, Page::Meeting(meetings::PLANNING));
    assert_eq!(desk.rt.state.saved_tab(), Tab::Summary);
    assert!(desk.rt.state.side_panel, "the Summary tab shows");
    assert_eq!(desk.shown.get(), 1, "the window comes forward");

    desk.click(transcript);
    assert_eq!(desk.rt.state.page, Page::Meeting(meetings::STANDUP));
    assert_eq!(desk.rt.state.saved_tab(), Tab::Summary, "the tab as it was");
    assert_eq!(desk.shown.get(), 2);
}

#[test]
fn notify_click_info_from_another_app_opens_nothing() {
    let info = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    assert_eq!(Opens::from_info(&[]), None);
    assert_eq!(
        Opens::from_info(&info(&[("meeting", "not a meeting"), ("pass", "outcomes")])),
        None
    );
    assert_eq!(
        Opens::from_info(&info(&[
            ("meeting", &meetings::CALL.0.to_string()),
            ("pass", "elsewhere")
        ])),
        None
    );
}

#[test]
fn notify_dock_badge_counts_finished_meetings_until_each_is_looked_at() {
    let mut desk = Desk::new();
    desk.change(meetings::STANDUP, |m| m.status = Status::Final);
    desk.change(meetings::PLANNING, |m| m.status = Status::Live);
    desk.change(meetings::PLANNING, |m| m.status = Status::Final);
    assert_eq!(desk.dock().badge, 2);
    // Both passes of one meeting count it once.
    desk.change(meetings::STANDUP, |m| m.progress = Some(Progress::Pending));
    desk.change(meetings::STANDUP, |m| {
        m.progress = Some(Progress::Failed {
            reason: "no model".into(),
        })
    });
    assert_eq!(desk.dock().badge, 2);

    // Opened while the app is in the background: not looked at yet.
    desk.open(meetings::STANDUP);
    assert_eq!(desk.dock().badge, 2);
    desk.focus(true);
    assert_eq!(desk.dock().badge, 1, "looked at");
    desk.open(meetings::PLANNING);
    assert_eq!(
        desk.dock(),
        Dock::default(),
        "all looked at: the plain icon"
    );
}

#[test]
fn notify_dock_progress_is_the_mean_share_of_the_passes_running() {
    let mut desk = Desk::new();
    // The stand-up's outcomes wait for its final pass: not running.
    desk.change(meetings::STANDUP, |m| m.progress = Some(Progress::Pending));
    assert_eq!(desk.dock().progress, None);

    desk.finishing(Some((meetings::STANDUP, None)));
    assert_eq!(desk.dock().progress, Some(0), "a share not known yet");
    desk.finishing(Some((meetings::STANDUP, Some(42))));
    assert_eq!(desk.dock().progress, Some(42), "as Transcribing · 42%");

    // The planning meeting's outcomes, written again in parts, beside it.
    desk.change(meetings::PLANNING, |m| {
        m.progress = Some(Progress::Writing {
            parts_read: 1,
            parts: 4,
        })
    });
    assert_eq!(desk.dock().progress, Some((42 + 25) / 2));

    // The stand-up's final pass ends; its outcomes are now under way.
    desk.finishing(None);
    desk.change(meetings::STANDUP, |m| m.status = Status::Final);
    assert_eq!(desk.dock().progress, Some(25 / 2), "the stand-up's at 0");

    desk.change(meetings::STANDUP, |m| {
        m.progress = Some(Progress::Failed {
            reason: "no model".into(),
        })
    });
    desk.change(meetings::PLANNING, |m| {
        m.progress = Some(Progress::Failed {
            reason: "no model".into(),
        })
    });
    assert_eq!(desk.dock().progress, None, "nothing runs: no bar");
}

#[test]
fn notify_click_that_launched_the_app_opens_its_meeting_once_the_library_lists_it() {
    let mut desk = Desk::unread();
    let opens = Opens {
        meeting: meetings::PLANNING,
        pass: Pass::Outcomes,
    };
    (desk.log.lock().unwrap().click.as_ref().unwrap())(opens);
    desk.settle();
    assert_eq!(desk.rt.state.page, Page::Live, "nothing listed yet");

    desk.change(meetings::PLANNING, |_| {});
    assert_eq!(desk.rt.state.page, Page::Meeting(meetings::PLANNING));
    assert_eq!(desk.rt.state.saved_tab(), Tab::Summary);
    assert_eq!(desk.shown.get(), 1);
}

#[test]
fn notify_live_alert_posts_only_while_unfocused_and_enabled() {
    let log = Arc::new(Mutex::new(Log::default()));
    let alert_setting = Setting::new(true);
    let mut notifier = Notifier::new(Box::new(StandIn(log.clone())), Setting::new(true))
        .with_alert_setting(alert_setting.clone());
    let catalog = LibrarySnapshot::default();
    let finishing = finish::Progress::default();

    // Focused window: no OS notification.
    notifier.notify_alert(
        meetings::STANDUP,
        "Standup",
        "Budget",
        "budget mentioned",
        true,
    );
    assert_eq!(log.lock().unwrap().asked, 0);

    // Unfocused and enabled: asks and posts.
    notifier.notify_alert(
        meetings::STANDUP,
        "Standup",
        "Budget",
        "budget mentioned",
        false,
    );
    let ask = log.lock().unwrap().answers.remove(0);
    ask(true);
    notifier.poll(&catalog, &finishing, None);
    let posted = log.lock().unwrap().posted.clone();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].title, "Standup");
    assert_eq!(posted[0].body, "Budget: budget mentioned");
    assert_eq!(posted[0].opens.pass, Pass::Alert);
    assert_eq!(posted[0].opens.tab(), Some(Tab::Alerts));

    // Disabled: no OS notification even while unfocused.
    alert_setting.set(false);
    notifier.notify_alert(
        meetings::STANDUP,
        "Standup",
        "Competitor",
        "rival named",
        false,
    );
    assert!(log.lock().unwrap().answers.is_empty());
}

#[test]
fn notify_call_notice_fires_once_on_call_start_and_skips_resume_and_other_modes() {
    use attune_app::capture::CaptureChoice;
    use attune_app::settings::{CallNoticePrefs, DEFAULT_CALL_NOTICE};
    use attune_audio::SystemAudio;
    use attune_core::session::Phase;

    let log = Arc::new(Mutex::new(Log::default()));
    let call_notice = CallNoticePrefs::default();
    let capture = CaptureChoice::new(SystemAudio::AllApps);
    let shown = Rc::new(Cell::new(0));
    let shows = shown.clone();
    let notifier = Notifier::new(Box::new(StandIn(log.clone())), Setting::new(true))
        .with_call_notice(call_notice.clone());
    let ui = Ui::showing(SessionSnapshot::default())
        .offering(capture.clone())
        .with_notifier(notifier)
        .with_window(move || shows.set(shows.get() + 1));
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));

    let push_phase = |rt: &mut Runtime<Ui>, meeting: Option<MeetingId>, phase: Phase| {
        rt.update_if(move |ui, _| {
            ui.show(SessionSnapshot {
                meeting,
                phase,
                ..SessionSnapshot::default()
            });
            true
        });
        common::settle(rt);
    };

    // 1. Off by default: Call start touches neither clipboard nor notifications.
    push_phase(&mut rt, Some(meetings::CALL), Phase::Preparing);
    push_phase(&mut rt, Some(meetings::CALL), Phase::Recording);
    assert!(
        log.lock().unwrap().copied.is_empty(),
        "clipboard untouched when off"
    );
    assert_eq!(log.lock().unwrap().asked, 0);
    assert!(log.lock().unwrap().posted.is_empty());
    push_phase(&mut rt, Some(meetings::CALL), Phase::Saved);

    // Enable the setting.
    call_notice.set_enabled(true);

    // 2. In room (SystemAudio::Off): never fires.
    capture.set(SystemAudio::Off);
    push_phase(&mut rt, Some(meetings::STANDUP), Phase::Preparing);
    push_phase(&mut rt, Some(meetings::STANDUP), Phase::Recording);
    assert!(log.lock().unwrap().copied.is_empty());
    assert_eq!(log.lock().unwrap().asked, 0);
    push_phase(&mut rt, Some(meetings::STANDUP), Phase::Saved);

    // 3. Listen only (SystemAudio::AllAppsOnly): never fires.
    capture.set(SystemAudio::AllAppsOnly);
    push_phase(&mut rt, Some(meetings::PLANNING), Phase::Preparing);
    push_phase(&mut rt, Some(meetings::PLANNING), Phase::Recording);
    assert!(log.lock().unwrap().copied.is_empty());
    assert_eq!(log.lock().unwrap().asked, 0);
    push_phase(&mut rt, Some(meetings::PLANNING), Phase::Saved);

    // 4. Call mode (SystemAudio::AllApps), even with the main window focused:
    //    fires once on Preparing -> Recording.
    capture.set(SystemAudio::AllApps);
    rt.update_if(|ui, tx| {
        screen::on_focus(ui, true, tx);
        true
    });
    common::settle(&mut rt);

    push_phase(&mut rt, Some(meetings::CALL), Phase::Preparing);
    assert!(
        log.lock().unwrap().copied.is_empty(),
        "does not fire during Preparing"
    );

    push_phase(&mut rt, Some(meetings::CALL), Phase::Recording);
    assert_eq!(
        log.lock().unwrap().copied,
        vec![DEFAULT_CALL_NOTICE.to_string()],
        "copies default notice once on Call start"
    );
    assert_eq!(log.lock().unwrap().asked, 1);
    let answer = log.lock().unwrap().answers.remove(0);
    answer(true);
    rt.update_if(|_, _| true);
    common::settle(&mut rt);
    let posted = log.lock().unwrap().posted.clone();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].title, "Meeting notice copied");
    assert_eq!(posted[0].body, "Press ⌘V to paste it in the meeting chat.");
    assert_eq!(posted[0].opens.pass, Pass::CallNotice);
    assert_eq!(posted[0].opens.meeting, meetings::CALL);

    // 5. Subsequent Recording snapshots do not re-fire.
    push_phase(&mut rt, Some(meetings::CALL), Phase::Recording);
    assert_eq!(log.lock().unwrap().copied.len(), 1);
    assert_eq!(log.lock().unwrap().asked, 1);

    // 6. Pause -> Resume (Paused -> Recording) must NEVER fire.
    push_phase(&mut rt, Some(meetings::CALL), Phase::Paused);
    push_phase(&mut rt, Some(meetings::CALL), Phase::Recording);
    assert_eq!(
        log.lock().unwrap().copied.len(),
        1,
        "never copies again on Resume"
    );
    assert_eq!(log.lock().unwrap().asked, 1);

    // 7. Clicking the notification switches to the live meeting page and brings
    //    the window forward, even if viewing a saved meeting.
    rt.update_if(|ui, _| {
        ui.page = Page::Meeting(meetings::PLANNING);
        true
    });
    common::settle(&mut rt);
    let opens = Opens::from_info(&posted[0].opens.info()).unwrap();
    (log.lock().unwrap().click.as_ref().unwrap())(opens);
    rt.update_if(|_, _| true);
    common::settle(&mut rt);
    assert_eq!(rt.state.page, Page::Live);
    assert_eq!(shown.get(), 1);

    // 8. Stopping and starting a second Call recording with custom text fires
    //    once with the custom text.
    push_phase(&mut rt, Some(meetings::CALL), Phase::Stopping);
    push_phase(&mut rt, Some(meetings::CALL), Phase::Saved);
    call_notice.set_text("Custom notice\nfor the call");
    push_phase(&mut rt, Some(meetings::STANDUP), Phase::Preparing);
    push_phase(&mut rt, Some(meetings::STANDUP), Phase::Recording);
    assert_eq!(
        log.lock().unwrap().copied,
        vec![
            DEFAULT_CALL_NOTICE.to_string(),
            "Custom notice for the call".to_string(),
        ]
    );
    assert_eq!(log.lock().unwrap().asked, 2);
}

#[test]
fn notify_call_notice_fires_for_new_meeting_when_intermediate_phases_are_skipped() {
    use attune_app::capture::CaptureChoice;
    use attune_app::settings::{CallNoticePrefs, DEFAULT_CALL_NOTICE};
    use attune_audio::SystemAudio;
    use attune_core::session::Phase;

    let log = Arc::new(Mutex::new(Log::default()));
    let call_notice = CallNoticePrefs::new(true, None);
    let capture = CaptureChoice::new(SystemAudio::AllApps);
    let notifier = Notifier::new(Box::new(StandIn(log.clone())), Setting::new(true))
        .with_call_notice(call_notice);
    let ui = Ui::showing(SessionSnapshot::default())
        .offering(capture)
        .with_notifier(notifier);
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));

    let push_phase = |rt: &mut Runtime<Ui>, meeting: Option<MeetingId>, phase: Phase| {
        rt.update_if(move |ui, _| {
            ui.show(SessionSnapshot {
                meeting,
                phase,
                ..SessionSnapshot::default()
            });
            true
        });
        common::settle(rt);
    };

    // Start recording A.
    push_phase(&mut rt, Some(meetings::CALL), Phase::Recording);
    assert_eq!(log.lock().unwrap().copied.len(), 1);

    // Jump directly from A recording -> B recording (no Stopping/Saved/Preparing seen).
    push_phase(&mut rt, Some(meetings::STANDUP), Phase::Recording);
    assert_eq!(
        log.lock().unwrap().copied.len(),
        2,
        "new meeting B reaching Recording must fire even when intermediate phases were skipped"
    );

    // Pause B, then jump directly from B paused -> C recording (no intermediate phases).
    push_phase(&mut rt, Some(meetings::STANDUP), Phase::Paused);
    push_phase(&mut rt, Some(meetings::PLANNING), Phase::Recording);
    assert_eq!(
        log.lock().unwrap().copied,
        vec![
            DEFAULT_CALL_NOTICE.to_string(),
            DEFAULT_CALL_NOTICE.to_string(),
            DEFAULT_CALL_NOTICE.to_string(),
        ],
        "new meeting C reaching Recording after B paused must fire"
    );

    // Continuing an earlier meeting (Saved -> Preparing -> Recording with same id) fires again.
    push_phase(&mut rt, Some(meetings::PLANNING), Phase::Saved);
    push_phase(&mut rt, Some(meetings::PLANNING), Phase::Preparing);
    push_phase(&mut rt, Some(meetings::PLANNING), Phase::Recording);
    assert_eq!(
        log.lock().unwrap().copied.len(),
        4,
        "continuing a saved meeting in Call mode fires once"
    );

    // A Recording snapshot without a meeting id does not fire.
    push_phase(&mut rt, None, Phase::Recording);
    assert_eq!(log.lock().unwrap().copied.len(), 4);
}

#[test]
fn notify_call_notice_does_not_fire_when_ui_starts_already_recording() {
    use attune_app::capture::CaptureChoice;
    use attune_app::settings::CallNoticePrefs;
    use attune_audio::SystemAudio;
    use attune_core::session::Phase;

    let log = Arc::new(Mutex::new(Log::default()));
    let call_notice = CallNoticePrefs::new(true, None);
    let capture = CaptureChoice::new(SystemAudio::AllApps);
    let notifier = Notifier::new(Box::new(StandIn(log.clone())), Setting::new(true))
        .with_call_notice(call_notice);
    let ui = Ui::showing(SessionSnapshot {
        meeting: Some(meetings::CALL),
        phase: Phase::Recording,
        ..SessionSnapshot::default()
    })
    .offering(capture)
    .with_notifier(notifier);
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));

    // Repeat Recording snapshot and Pause -> Resume for the already-running meeting do not fire.
    for phase in [Phase::Recording, Phase::Paused, Phase::Recording] {
        rt.update_if(move |ui, _| {
            ui.show(SessionSnapshot {
                meeting: Some(meetings::CALL),
                phase,
                ..SessionSnapshot::default()
            });
            true
        });
        common::settle(&mut rt);
    }
    assert!(log.lock().unwrap().copied.is_empty());
    assert_eq!(log.lock().unwrap().asked, 0);
}

#[test]
fn notify_call_notice_still_copies_when_notifications_are_denied() {
    use attune_app::capture::CaptureChoice;
    use attune_app::settings::{CallNoticePrefs, DEFAULT_CALL_NOTICE};
    use attune_audio::SystemAudio;
    use attune_core::session::Phase;

    let log = Arc::new(Mutex::new(Log::default()));
    let call_notice = CallNoticePrefs::new(true, None);
    let capture = CaptureChoice::new(SystemAudio::AllApps);
    let notifier = Notifier::new(Box::new(StandIn(log.clone())), Setting::new(true))
        .with_call_notice(call_notice);
    let ui = Ui::showing(SessionSnapshot::default())
        .offering(capture)
        .with_notifier(notifier);
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));

    rt.update_if(|ui, _| {
        ui.show(SessionSnapshot {
            meeting: Some(meetings::CALL),
            phase: Phase::Preparing,
            ..SessionSnapshot::default()
        });
        true
    });
    common::settle(&mut rt);
    rt.update_if(|ui, _| {
        ui.show(SessionSnapshot {
            meeting: Some(meetings::CALL),
            phase: Phase::Recording,
            ..SessionSnapshot::default()
        });
        true
    });
    common::settle(&mut rt);

    // macOS denies notification permission.
    let answer = log.lock().unwrap().answers.remove(0);
    answer(false);
    rt.update_if(|_, _| true);
    common::settle(&mut rt);

    assert_eq!(
        log.lock().unwrap().copied,
        vec![DEFAULT_CALL_NOTICE.to_string()],
        "notice is copied once even when notifications are denied"
    );
    assert!(
        log.lock().unwrap().posted.is_empty(),
        "no notification is posted when permission is denied"
    );
}
