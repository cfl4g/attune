//! The frame probe, headless: the scripted scroll of a 2,000-passage
//! transcript while new words arrive and the level meter moves, with each
//! frame's CPU time measured. CI has no display, so this proves the probe
//! works and reports CPU per frame; display timing needs a real window
//! (AGENTS.md, "The frame probe").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::probe::{PROBE_PASSAGES, Report, ScrollProbe, probe_meeting};
use attune_app::screen::{SIZE, Ui};
use attune_core::clock::{Clock, SystemClock};
use attune_core::engine::{AudioKind, TimedEvent};
use attune_core::session::{Input, Publisher, Session, SessionHandle};
use attune_core::time::StreamTime;
use common::{FRAME, row_keys, visible_rows, with_poll};

#[test]
fn probe_scripted_scroll_while_words_arrive_reports_frame_times() {
    let events = probe_meeting(PROBE_PASSAGES, 10);
    let (before, live): (Vec<TimedEvent>, Vec<TimedEvent>) =
        events.into_iter().partition(|e| e.at == StreamTime::ZERO);
    assert!(!live.is_empty());
    // The session as its owner thread runs it, minus the thread: it takes
    // the engines' decisions and publishes; the window takes each revision.
    let mut session = Session::recording();
    session.replay(before.iter().map(|e| &e.event));
    let publisher = Publisher::new();
    publisher.publish(session.snapshot());
    let (handle, _commands) = SessionHandle::detached(publisher.clone());
    let meters = Meters::new();
    let mut ui = Ui::new(handle, meters.clone());
    // Six topics over the history, the timeline drawn as in a mapped meeting.
    ui.probe_topics();
    assert_eq!(ui.topics().len(), 6);
    let script = ScrollProbe::default().ready_at(PROBE_PASSAGES);
    let frames = (script.duration() / FRAME).ceil() as usize + 60;
    ui.probe = Some(script);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    // Grouping may split a long passage in two.
    assert!(rt.state.snapshot.passages.len() >= PROBE_PASSAGES);
    let at_end = visible_rows(&rt);
    let first_text = rt.state.snapshot.passages.last().unwrap().text();

    let clock = SystemClock;
    let mut cpu_ms = Vec::with_capacity(frames);
    let mut most_built = 0;
    let mut topmost_seen = usize::MAX;
    let mut revisions = 0;
    let mut pending = live.into_iter().peekable();
    let index_of = |key: &str, rt: &rune::Runtime<Ui>| {
        rt.state
            .shown()
            .position(|p| format!("passage-{}", p.id) == key)
    };
    for frame in 0..frames {
        // Off the window's clock, as the session's thread does it: the
        // decisions due by now, one publication, a level for the meter.
        let now = StreamTime::from_secs_f64(1.0 + frame as f64 * FRAME);
        let mut decided = false;
        while let Some(event) = pending.next_if(|e| e.at <= now) {
            session
                .handle(Input::Engine(AudioKind::Microphone, event.event))
                .unwrap();
            decided = true;
        }
        if decided && publisher.publish(session.snapshot()) {
            revisions += 1;
        }
        meters.show_level(0.5 + 0.4 * (frame as f32 * 0.37).sin());

        let started = clock.now();
        rt.frame(FRAME);
        cpu_ms.push(clock.now().duration_since(started).as_secs_f64() * 1_000.0);

        most_built = most_built.max(row_keys(&rt).len());
        if let Some(first) = visible_rows(&rt).first().and_then(|key| index_of(key, &rt)) {
            topmost_seen = topmost_seen.min(first);
        }
    }

    // Words arrived while it scrolled.
    assert!(revisions >= 10, "{revisions} revisions published");
    let last = rt.state.snapshot.passages.last().unwrap().text();
    assert_ne!(last, first_text, "the newest passage changed");
    // The scroll happened: it went far up the transcript and came back down.
    let end = PROBE_PASSAGES - at_end.len();
    assert!(
        topmost_seen + 100 < end,
        "scrolled up to passage {topmost_seen} of {PROBE_PASSAGES}"
    );
    let newest = format!("passage-{}", rt.state.shown().last().unwrap().id);
    assert!(
        visible_rows(&rt).contains(&newest),
        "and back down to the newest words"
    );
    // Only a window of rows was ever built.
    assert!(most_built < 200, "{most_built} rows built at once");

    let report = Report::from_cpu(&cpu_ms, 120.0);
    assert_eq!(report.frames, frames);
    println!("frame probe (headless, this build, {revisions} revisions): {report}");
}

#[test]
fn probe_scripted_scroll_of_a_long_saved_meeting_reports_frame_times() {
    let meeting = attune_app::scenes::saved_long();
    let last = meeting.passages().last().unwrap().id;
    let mut ui = attune_app::scenes::initial();
    ui.show_library(attune_core::library::LibrarySnapshot::of(vec![meeting]));
    // At its end, as `--saved-probe` opens it: the live probe's script.
    ui.open_meeting(attune_app::scenes::meetings::LONG, Some(last));
    let script = ScrollProbe::default()
        .scrolling(attune_app::screen::keys::MEETING_TRANSCRIPT)
        .ready_at(PROBE_PASSAGES);
    let frames = (script.duration() / FRAME).ceil() as usize + 60;
    ui.probe = Some(script);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    let start = rt.state.scroll_at();

    let clock = SystemClock;
    let mut cpu_ms = Vec::with_capacity(frames);
    let mut most_built = 0;
    let mut highest = start.offset;
    for _ in 0..frames {
        let started = clock.now();
        rt.frame(FRAME);
        cpu_ms.push(clock.now().duration_since(started).as_secs_f64() * 1_000.0);
        most_built = most_built.max(row_keys(&rt).len());
        highest = highest.min(rt.state.scroll_at().offset);
    }

    // It opened at the end, glided far up and came back down.
    assert!(
        start.max - start.offset < 1.0,
        "opened at the end: {start:?}"
    );
    assert!(
        highest < start.offset - 10.0 * start.viewport,
        "glided up to {highest} from {}",
        start.offset
    );
    let end = rt.state.scroll_at();
    assert!(end.max - end.offset < 1.0, "and back to the end: {end:?}");
    assert!(most_built < 200, "{most_built} rows built at once");
    let report = Report::from_cpu(&cpu_ms, 120.0);
    assert_eq!(report.frames, frames);
    println!("saved probe (headless, this build): {report}");
}
