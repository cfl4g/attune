//! The mini window: a small window that stays above other apps during a
//! call or a screen share, with the meeting's title, its clock, Stop, the
//! last three passages of the transcript, a note field (⌘N) and what the
//! app is working on for the meeting. Fact checks and privacy mode are cut
//! (ADR 0007), so it shows neither.
//!
//! It is a third Rune window (`App::window`), as Settings is: hidden until
//! the status item's Mini Window or the title bar's button opens it, a
//! non-activating panel (`MacWindowOptions::nonactivating_panel`), so it
//! floats on every Space and showing it never takes focus from the call.
//! Hex opens its own floating panels the same way (`launcher_panel` in
//! Rune's `windows.rs`, which Hex's HUD builds on). Opening it minimises the
//! main window; Open Attune closes it and brings the main window back, and
//! so does the main
//! window coming back from the Dock (`screen::on_focus`).
//!
//! It reads the session's snapshot and the shared [`Meters`] clock, as the
//! main window does, and sends only Stop; its notes go to the library's
//! thread ([`crate::notes`]). The activity popover reads the library, the
//! final pass's progress and the Live Map.

use std::sync::Arc;

use attune_agents::{CoachSnapshot, MapSnapshot};
use attune_core::finish;
use attune_core::library::{Library, LibrarySnapshot};
use attune_core::meeting::Status;
use attune_core::outcomes::Progress;
use attune_core::publish::Publisher;
use attune_core::session::{Command, Phase, SessionHandle, SessionSnapshot};
use attune_core::transcript::Passage;
use rune::{AppSpec, Cx, El, KeyEvent, Span, TextEdit, Tx, Waker, col, el, icon, rich, row, text};
use rune_kit::{IconButton, IconButtonVariant, Placement, Popover, TextInput};
use rune_theme_opencode::icons as kit_icons;

use crate::icons;
use crate::meters::Meters;
use crate::style::{Paint, Pressable};

/// The window's size, fixed.
pub const SIZE: (f32, f32) = (360.0, 280.0);

/// The rounded corners of the borderless window.
pub const RADIUS: f32 = 12.0;

/// How many passages show.
const LINES: usize = 3;

/// Character budget (speaker name included) so the latest passage stays within
/// three lines and each older passage within two, fitting all three inside the
/// 360×280 window without clipping the top passage.
const LATEST_MAX_CHARS: usize = 96;
const OLDER_MAX_CHARS: usize = 74;

/// Reserved three-line height for the latest passage (`3 × 21 px` body line
/// height) so streaming words never shift the passages above it.
const LATEST_SLOT_HEIGHT: f32 = 63.0;

/// Keys tests address.
pub mod keys {
    pub const MINI: &str = "mini";
    pub const TITLE: &str = "mini-title";
    pub const CLOCK: &str = "mini-clock";
    pub const STOP: &str = "mini-stop";
    /// Open Attune: closes the mini window and shows the main one.
    pub const EXPAND: &str = "mini-expand";
    /// The last passages, oldest first: `mini-line-<i>`, each its speaker's
    /// name and its last words; or what the meeting does while there are
    /// none.
    pub const LINES: &str = "mini-lines";
    pub const EMPTY: &str = "mini-empty";
    /// The note field, while a meeting runs.
    pub const NOTE: &str = "mini-note";
    /// The activity button, and its popover's rows `mini-job-<i>`, each
    /// with `mini-job-title-<i>` and `mini-job-state-<i>`.
    pub const ACTIVITY: &str = "mini-activity";
    /// Labs: calm live coaching cue pill when active.
    pub const COACH: &str = "mini-coach-cue";

    /// The `i`th line shown, counting from the oldest.
    pub fn line(i: usize) -> String {
        format!("mini-line-{i}")
    }
}

/// How a piece of work stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Working,
    Waiting,
    Done,
    /// It failed, or cannot run; the state says why.
    Problem,
}

/// One piece of the meeting's work, as the activity popover lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub title: &'static str,
    pub state: String,
    pub tone: Tone,
}

/// The work behind the meeting `snapshot` shows, in the order it happens:
/// the live transcript, the Live Map (when one maps it), then once it is
/// saved the final transcript and the outcomes and summary. None before a
/// meeting.
pub fn jobs(
    snapshot: &SessionSnapshot,
    catalog: &LibrarySnapshot,
    finishing: &finish::Progress,
    map: Option<&MapSnapshot>,
) -> Vec<Job> {
    let Some(meeting) = snapshot.meeting else {
        return Vec::new();
    };
    let job = |title, state: &str, tone| Job {
        title,
        state: state.to_string(),
        tone,
    };
    let mut jobs = vec![match &snapshot.phase {
        Phase::Idle => return Vec::new(),
        Phase::Preparing => job("Live transcript", "Preparing…", Tone::Working),
        Phase::Recording => job("Live transcript", "Listening", Tone::Working),
        Phase::Paused => job("Live transcript", "Paused", Tone::Waiting),
        Phase::Stopping | Phase::Finalizing => job("Live transcript", "Finishing…", Tone::Working),
        Phase::Saved => job("Live transcript", "Saved", Tone::Done),
        Phase::Failed(reason) => job("Live transcript", reason, Tone::Problem),
    }];
    if let Some(map) = map.filter(|m| m.meeting == Some(meeting)) {
        jobs.push(match (&map.failure, map.updating) {
            _ if !map.setup.live_map => job("Live Map", "Off for this meeting", Tone::Done),
            (Some(failure), _) => job("Live Map", failure, Tone::Problem),
            (None, true) => job("Live Map", "Updating…", Tone::Working),
            (None, false) => job("Live Map", "Up to date", Tone::Done),
        });
    }
    if snapshot.phase != Phase::Saved {
        return jobs;
    }
    let saved = catalog.open(meeting).map(|open| open.meeting);
    let transcribing = finishing
        .working
        .filter(|(working, _)| *working == meeting)
        .map(|(_, share)| share);
    jobs.extend(match (transcribing, saved.as_ref().map(|m| &m.status)) {
        (Some(Some(share)), _) => Some(Job {
            title: "Final transcript",
            state: format!("Transcribing · {share}%"),
            tone: Tone::Working,
        }),
        (Some(None), _) => Some(job("Final transcript", "Transcribing", Tone::Working)),
        (None, Some(Status::Live | Status::Interrupted)) => {
            Some(job("Final transcript", "Waiting", Tone::Waiting))
        }
        (None, Some(Status::Final)) => Some(job("Final transcript", "Done", Tone::Done)),
        (None, Some(Status::Failed(reason))) => {
            Some(job("Final transcript", reason, Tone::Problem))
        }
        (None, Some(Status::Recording) | None) => None,
    });
    jobs.extend(
        saved
            .as_ref()
            .and_then(|m| m.progress.as_ref())
            .map(|progress| match progress {
                Progress::Pending => job("Outcomes and summary", "Waiting", Tone::Waiting),
                Progress::Writing { parts_read, parts } => job(
                    "Outcomes and summary",
                    &format!("{parts_read} of {parts} parts read"),
                    Tone::Waiting,
                ),
                Progress::Written(_) => job("Outcomes and summary", "Done", Tone::Done),
                Progress::Failed { reason } => job("Outcomes and summary", reason, Tone::Problem),
            }),
    );
    jobs
}

/// The window's state: the snapshot it shows and where its controls go.
pub struct MiniUi {
    pub snapshot: Arc<SessionSnapshot>,
    session: Option<SessionHandle>,
    meters: Meters,
    /// Shows the main window again.
    expand: Option<Box<dyn Fn()>>,
    /// The note being typed.
    pub note: TextEdit,
    /// Keeps the notes, and says how the saved meeting's passes stand.
    library: Option<Library>,
    catalog: Arc<LibrarySnapshot>,
    final_pass: Option<Publisher<finish::Progress>>,
    finishing: Arc<finish::Progress>,
    mapper: Option<Publisher<MapSnapshot>>,
    map: Option<Arc<MapSnapshot>>,
    coach: Option<Publisher<CoachSnapshot>>,
    coach_config: Option<Arc<std::sync::Mutex<attune_core::coach::CoachConfig>>>,
    coach_snapshot: Arc<CoachSnapshot>,
    coach_dismissed: Option<(
        Option<attune_core::transcript::MeetingId>,
        attune_core::coach::CueKind,
    )>,
    /// The activity popover shows.
    pub activity: bool,
}

impl MiniUi {
    /// The mini window of a running session, its clock bound to `meters`;
    /// Open Attune calls `expand`.
    pub fn new(session: SessionHandle, meters: Meters, expand: impl Fn() + 'static) -> Self {
        MiniUi {
            snapshot: session.publisher().latest(),
            session: Some(session),
            expand: Some(Box::new(expand)),
            ..Self::showing(SessionSnapshot::default(), meters)
        }
    }

    /// A still window of one snapshot, for goldens.
    pub fn showing(snapshot: SessionSnapshot, meters: Meters) -> Self {
        MiniUi {
            snapshot: Arc::new(snapshot),
            session: None,
            meters,
            expand: None,
            note: TextEdit::new(""),
            library: None,
            catalog: Arc::default(),
            final_pass: None,
            finishing: Arc::default(),
            mapper: None,
            map: None,
            coach: None,
            coach_config: None,
            coach_snapshot: Arc::default(),
            coach_dismissed: None,
            activity: false,
        }
    }

    /// Sends notes to `library`, and shows how the saved meeting's final
    /// pass and outcomes stand there.
    pub fn with_library(mut self, library: Library) -> Self {
        self.catalog = library.publisher().latest();
        self.library = Some(library);
        self
    }

    /// Shows how far the final pass has come, from what `progress`
    /// publishes.
    pub fn with_final_pass(mut self, progress: Publisher<finish::Progress>) -> Self {
        self.finishing = progress.latest();
        self.final_pass = Some(progress);
        self
    }

    /// Shows how the Live Map stands, from what `map` publishes.
    pub fn with_live_map(mut self, map: Publisher<MapSnapshot>) -> Self {
        self.map = Some(map.latest());
        self.mapper = Some(map);
        self
    }

    /// Shows `map` as the Live Map's, for goldens.
    pub fn show_map(&mut self, map: MapSnapshot) {
        self.map = Some(Arc::new(map));
    }

    /// Subscribes to live You-coach cues from `coach`.
    pub fn with_coach(
        mut self,
        coach: Publisher<CoachSnapshot>,
        config: Arc<std::sync::Mutex<attune_core::coach::CoachConfig>>,
    ) -> Self {
        self.coach_snapshot = coach.latest();
        self.coach = Some(coach);
        self.coach_config = Some(config);
        self
    }

    /// Shows `snapshot` as the coach's publication, for tests.
    pub fn show_coach(&mut self, snapshot: CoachSnapshot) {
        self.coach_snapshot = Arc::new(snapshot);
    }

    /// The work behind the meeting shown, as the popover lists it.
    pub fn jobs(&self) -> Vec<Job> {
        jobs(
            &self.snapshot,
            &self.catalog,
            &self.finishing,
            self.map.as_deref(),
        )
    }

    fn stop(&mut self) {
        if let Some(session) = &self.session {
            // A stopped session can't answer; the phase on screen stays.
            session.send(Command::Stop).ok();
        }
    }

    fn expand(&mut self, tx: &mut Tx) {
        if let Some(expand) = &self.expand {
            expand();
        }
        tx.close_window();
    }

    fn add_note(&mut self) {
        crate::notes::add_live(
            self.library.as_ref(),
            &self.snapshot,
            &self.meters,
            &mut self.note,
        );
    }
}

/// The window's spec.
pub fn spec() -> AppSpec<MiniUi> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        min_size: Some(SIZE),
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new(
            "Attune mini window",
            SIZE,
            || MiniUi::showing(SessionSnapshot::default(), Meters::new()),
            view,
        )
    }
}

/// The window's options: hidden until opened, borderless with rounded
/// corners, and on macOS a floating, non-activating panel on every Space.
pub fn window_options() -> rune::ConfiguredWindowOptions {
    rune::WindowOptions {
        visible: false,
        resizable: false,
        borderless: true,
        transparent: true,
        min_size: Some(SIZE),
        ..rune::WindowOptions::default()
    }
    .macos(
        rune::MacWindowOptions::default()
            .nonactivating_panel(true)
            .corner_radius(RADIUS),
    )
}

/// Each publication wakes the window.
pub fn setup(ui: &mut MiniUi, waker: Waker) {
    if let Some(session) = &ui.session {
        let waker = waker.clone();
        session.publisher().subscribe(move || waker());
    }
    if let Some(library) = &ui.library {
        let waker = waker.clone();
        library.publisher().subscribe(move || waker());
    }
    if let Some(final_pass) = &ui.final_pass {
        let waker = waker.clone();
        final_pass.subscribe(move || waker());
    }
    if let Some(mapper) = &ui.mapper {
        let waker = waker.clone();
        mapper.subscribe(move || waker());
    }
    if let Some(coach) = &ui.coach {
        coach.subscribe(move || waker());
    }
}

/// Takes the latest publications; true when one is new.
pub fn poll(ui: &mut MiniUi, _clock: f64, _tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(latest) = ui
        .session
        .as_ref()
        .map(|s| s.publisher().latest())
        .filter(|l| l.revision != ui.snapshot.revision)
    {
        ui.snapshot = latest;
        changed = true;
    }
    if let Some(latest) = ui
        .library
        .as_ref()
        .map(|l| l.publisher().latest())
        .filter(|l| l.revision != ui.catalog.revision)
    {
        ui.catalog = latest;
        changed = true;
    }
    if let Some(latest) = ui
        .final_pass
        .as_ref()
        .map(Publisher::latest)
        .filter(|l| l.revision != ui.finishing.revision)
    {
        ui.finishing = latest;
        changed = true;
    }
    if let Some(latest) = ui
        .mapper
        .as_ref()
        .map(Publisher::latest)
        .filter(|l| ui.map.as_ref().is_none_or(|map| map.revision != l.revision))
    {
        ui.map = Some(latest);
        changed = true;
    }
    if let Some(latest) = ui
        .coach
        .as_ref()
        .map(Publisher::latest)
        .filter(|l| l.revision != ui.coach_snapshot.revision)
    {
        ui.coach_snapshot = latest;
        changed = true;
    }
    changed
}

/// ⌘N: the note field, while a meeting runs.
pub fn on_key(ui: &mut MiniUi, event: &KeyEvent, _tx: &mut Tx) -> bool {
    if event.is_command('n') && !event.mods.shift && crate::notes::open(&ui.snapshot) {
        ui.note.focused = true;
        return true;
    }
    false
}

pub fn view(ui: &MiniUi, cx: &mut Cx<MiniUi>) -> El {
    let p = Paint::new(cx.system_dark(), cx.env().scale, cx.is_reduced_motion());
    let mut layer = Vec::new();
    let window = col()
        .key(keys::MINI)
        .w_full()
        .h_full()
        .radius(RADIUS)
        .fill(p.k.c.bg_base)
        .border(p.hair, p.k.c.border_weak)
        .child(header(ui, p, &mut layer))
        .child(
            el().w_full()
                .h(p.hair)
                .fill(p.k.c.border_weak)
                .a11y_hidden(),
        )
        .child(lines(ui, p))
        .children(coach_pill(ui, p))
        .children(crate::notes::open(&ui.snapshot).then(|| note_field(ui, p)))
        // Pressing anywhere but a control moves the window.
        .window_drag();
    rune_kit::root(window, layer)
}

/// The dot and the clock while the meeting records or pauses, the title,
/// the activity button, Stop, and Open Attune.
fn header(ui: &MiniUi, p: Paint, layer: &mut Vec<El>) -> El {
    let phase = &ui.snapshot.phase;
    let capturing = matches!(phase, Phase::Preparing | Phase::Recording | Phase::Paused);
    let title = match ui.snapshot.meeting {
        Some(_) => "Untitled meeting",
        None => "No meeting",
    };
    let mut header = row().w_full().h(40.0).pl(14.0).pr(6.0).gap(8.0).center_y();
    if capturing {
        let tint = if *phase == Phase::Paused {
            p.paused()
        } else {
            p.recording()
        };
        let dot = el().size(7.0, 7.0).radius(3.5).fill(tint).a11y_hidden();
        header = header
            .child(dot)
            .child(ui.meters.clock_el(p, keys::CLOCK, tint));
    }
    header = header.child(
        text(title)
            .key(keys::TITLE)
            .role("heading")
            .level(1)
            .font(p.k.ty.ui_medium)
            .color(p.strong())
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    header = header.children(activity(ui, p, layer));
    if capturing {
        header = header.child(
            IconButton::new(&icons::STOP)
                .variant(IconButtonVariant::Ghost)
                .label("Stop")
                .help("Stop recording")
                .on_press(|ui: &mut MiniUi| ui.stop())
                .build(p.k)
                .pressable()
                .key(keys::STOP),
        );
    }
    header.child(
        IconButton::new(&kit_icons::OUTLINE_EXPAND)
            .variant(IconButtonVariant::Ghost)
            .label("Open Attune")
            .help("Open the full window")
            .on_press_tx(|ui: &mut MiniUi, tx| ui.expand(tx))
            .build(p.k)
            .pressable()
            .key(keys::EXPAND),
    )
}

/// The activity button, its icon saying how the work stands (working, a
/// problem, or all done), and its popover listing the work; none before a
/// meeting.
fn activity(ui: &MiniUi, p: Paint, layer: &mut Vec<El>) -> Option<El> {
    let jobs = ui.jobs();
    if jobs.is_empty() {
        return None;
    }
    let glyph = if jobs.iter().any(|j| j.tone == Tone::Problem) {
        &kit_icons::WARNING
    } else if jobs.iter().any(|j| j.tone == Tone::Working) {
        &icons::ACTIVITY
    } else {
        &kit_icons::CIRCLE_CHECK
    };
    let trigger = IconButton::new(glyph)
        .variant(IconButtonVariant::Ghost)
        .label("Activity")
        .help("What Attune is working on")
        .on_press(|ui: &mut MiniUi| ui.activity = !ui.activity)
        .build(p.k)
        .pressable()
        .key(keys::ACTIVITY);
    let mut popover = Popover::new(format!("{}-popover", keys::ACTIVITY))
        .trigger(trigger)
        .label("Activity")
        .placement(Placement::BottomEnd)
        .padding(10.0)
        .open(ui.activity)
        .on_close(|ui: &mut MiniUi| ui.activity = false);
    for (i, job) in jobs.iter().enumerate() {
        let color = match job.tone {
            Tone::Working => p.accent(),
            Tone::Waiting => p.faint(),
            Tone::Done => p.k.c.success.fg,
            Tone::Problem => p.paused(),
        };
        let glyph = match job.tone {
            Tone::Working => &icons::ACTIVITY,
            Tone::Waiting => &icons::CLOCK,
            Tone::Done => &kit_icons::CIRCLE_CHECK,
            Tone::Problem => &kit_icons::WARNING,
        };
        popover = popover.child(
            row()
                .key(format!("mini-job-{i}"))
                .w_full()
                .py(3.0)
                .gap(8.0)
                .child(icon(glyph, 13.0).color(color).mt(1.0).a11y_hidden())
                .child(
                    text(job.title)
                        .key(format!("mini-job-title-{i}"))
                        .font(p.k.ty.small_medium)
                        .color(p.text()),
                )
                .child(el().grow(1.0).min_w(8.0))
                .child(
                    text(job.state.clone())
                        .key(format!("mini-job-state-{i}"))
                        .font(p.k.ty.small)
                        .color(if job.tone == Tone::Problem {
                            color
                        } else {
                            p.muted()
                        })
                        .wrap()
                        .shrink(),
                ),
        );
    }
    Some(popover.build(p.k, layer))
}

/// The last three passages, oldest first, at the bottom: each its
/// speaker's name in their colour and its last words, the latest in full
/// colour with its draft tail quieter and slanted as in the transcript;
/// or what the meeting does while it has none.
fn lines(ui: &MiniUi, p: Paint) -> El {
    let body = col()
        .key(keys::LINES)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(14.0)
        .py(10.0)
        .gap(6.0)
        .justify_end()
        .clip_soft(0.0);
    let passages = &ui.snapshot.passages;
    if passages.is_empty() {
        let note = match ui.snapshot.phase {
            Phase::Preparing => "Preparing…",
            Phase::Recording => "Listening for speech…",
            Phase::Paused => "Paused",
            _ => "No transcript yet",
        };
        return body.child(
            text(note)
                .key(keys::EMPTY)
                .font(p.k.ty.body)
                .color(p.muted()),
        );
    }
    let shown = &passages[passages.len().saturating_sub(LINES)..];
    body.children(shown.iter().enumerate().map(|(i, passage)| {
        let name = ui.snapshot.speaker_name(passage.speaker);
        line(passage, &name, i + 1 == shown.len(), p).key(keys::line(i))
    }))
}

/// A passage as one line: its speaker's `name`, then its last words. Words
/// whose speaker is not known yet show without a name, as in the
/// transcript.
fn line(passage: &Passage, name: &str, latest: bool, p: Paint) -> El {
    let words = passage.text();
    let prefix_chars = if passage.speaker.is_some() {
        name.chars().count() + 1
    } else {
        0
    };
    let budget = if latest {
        LATEST_MAX_CHARS
    } else {
        OLDER_MAX_CHARS
    };
    let limit = budget.saturating_sub(prefix_chars).max(24);
    let (start, mut shown) = tail(&words, limit);
    let mut spans = Vec::new();
    let mut from = 0;
    if let Some(speaker) = passage.speaker {
        from = name.len() + 1;
        spans.push(
            Span::new(0, name.len())
                .bold()
                .color(p.speaker(Some(speaker))),
        );
        shown = format!("{name} {shown}");
    }
    if latest && passage.is_draft() {
        let draft_from = words.len() - passage.draft_text.len();
        let at = draft_from.saturating_sub(start) + usize::from(start > 0) * '…'.len_utf8();
        spans.push(
            Span::new((from + at).min(shown.len()), shown.len())
                .color(p.muted())
                .italic(),
        );
    }
    let row = rich(shown, spans)
        .font(p.k.ty.body)
        .color(if latest { p.text() } else { p.muted() })
        .wrap()
        .w_full();
    if latest {
        row.min_h(LATEST_SLOT_HEIGHT)
    } else {
        row
    }
}

/// The note field under the lines: Return adds the note at the latest
/// words.
fn coach_pill(ui: &MiniUi, p: Paint) -> Option<El> {
    if !matches!(ui.snapshot.phase, Phase::Recording | Phase::Paused) {
        return None;
    }
    if let Some(config) = &ui.coach_config
        && !config.lock().unwrap_or_else(|e| e.into_inner()).mini_window
    {
        return None;
    }
    if ui.snapshot.meeting.is_none() || ui.coach_snapshot.meeting != ui.snapshot.meeting {
        return None;
    }
    let cue = ui.coach_snapshot.cue.as_ref()?;
    if ui.coach_dismissed == Some((ui.snapshot.meeting, cue.kind)) {
        return None;
    }
    let kind = cue.kind;
    let meeting = ui.snapshot.meeting;
    Some(
        row().key(keys::COACH).w_full().px(12.0).pb(4.0).child(
            row()
                .w_full()
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .center_y()
                .radius(p.k.radius.md)
                .fill(p.k.c.layer_01)
                .border(p.hair, p.k.c.border_weak)
                .help(cue.detail.clone())
                .child(
                    text(cue.label.clone())
                        .key("mini-coach-label")
                        .font(p.k.ty.small_medium)
                        .color(p.accent())
                        .truncate()
                        .grow(1.0),
                )
                .child(
                    IconButton::new(&kit_icons::CLOSE_SMALL)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(rune_kit::ControlSize::Small)
                        .label("Dismiss")
                        .on_press(move |ui: &mut MiniUi| {
                            ui.coach_dismissed = Some((meeting, kind));
                        })
                        .build(p.k)
                        .pressable()
                        .key("mini-coach-dismiss"),
                ),
        ),
    )
}

fn note_field(ui: &MiniUi, p: Paint) -> El {
    el().w_full().px(10.0).pb(10.0).child(
        TextInput::new(&ui.note)
            .label("Note")
            .placeholder(crate::notes::PLACEHOLDER)
            .width(None)
            .leading_icon(&kit_icons::PENCIL_LINE)
            .trailing(
                text(crate::notes::SHORTCUT)
                    .font(p.k.ty.small)
                    .color(p.faint())
                    .a11y_hidden(),
            )
            .on_edit(|ui: &mut MiniUi| &mut ui.note)
            .on_submit(|ui: &mut MiniUi, _| ui.add_note())
            .build(p.k)
            .key(keys::NOTE),
    )
}

/// The end of `words`, at most about `limit` characters from a word's
/// start, with "…" before it when something was cut; and the byte in
/// `words` it starts at.
fn tail(words: &str, limit: usize) -> (usize, String) {
    let count = words.chars().count();
    if count <= limit {
        return (0, words.to_owned());
    }
    let cut = words
        .char_indices()
        .nth(count - limit)
        .map_or(0, |(byte, _)| byte);
    // From the next word, so no word shows cut in half.
    let start = words[cut..].find(' ').map_or(cut, |space| cut + space + 1);
    (start, format!("…{}", &words[start..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_short_lines_and_cuts_long_ones_at_a_word() {
        assert_eq!(tail("one two", 20), (0, "one two".to_owned()));
        let (start, shown) = tail("alpha bravo charlie delta", 12);
        assert_eq!(shown, "…delta");
        assert_eq!(start, "alpha bravo charlie ".len());
        // Letters of more than one byte cut on a character, never inside one.
        let (_, shown) = tail("æble øl ål ærø", 6);
        assert_eq!(shown, "…ærø");
    }
}
