//! What the meeting on screen was about: the topic cards in the side panel
//! and the topic timeline along the bottom of the page, for the live
//! meeting and a saved one alike.
//!
//! - **Cards**:
//!   each topic's name, how long it ran, the model's summary, the loops
//!   raised on it (a loop's topic is the one whose visit holds its first
//!   passage), who spoke on it (most talk first), and when each visit
//!   began; a time
//!   or a loop jumps the transcript there. The topic the meeting is on
//!   reads NOW while it records, and the Map follows it (Follow the
//!   Meeting): when the meeting moves to another topic while its card was
//!   on screen, the panel rolls to the new one; once the person scrolls it
//!   away, a button rolls back.
//! - **Timeline**: a row per topic with its visits on the
//!   meeting's length, the four that came up last unless the person shows
//!   all of them, and under them the speaker strip, who spoke when. A
//!   press on a visit, or on the strip, jumps the transcript there; a
//!   press on a topic's name shows its card. A topic the meeting is back
//!   on while one of its loops is open says "back N×". Where the reader
//!   is, once they have scrolled away
//!   from the latest words (on a saved meeting, from its start), shows as a line
//!   across the lanes and the strip: Rune live values the transcript's
//!   visible rows move, so scrolling never runs the view.
//!
//! Live, the topics come from the Live Map (`attune_agents::live_map::view::topics`,
//! worked out when the map or the transcript changes); for a saved meeting,
//! from its package (`SavedMeeting::topics`), placed on its final
//! transcript by time. Both are bounded for a long meeting: a lane has one
//! piece per visit, and the strip at most [`STRIP_SLOTS`] pieces however
//! many passages there are.

use attune_agents::live_map::{LoopStatus, view};
use attune_core::meeting::SavedMeeting;
use attune_core::session::{Phase, SessionSnapshot};
use attune_core::speakers::with_names;
use attune_core::time::StreamTime;
use attune_core::topics::{self, Topic};
use attune_core::transcript::{Passage, SpeakerId};
use std::time::Duration;

use rune::{Beat, Cursor, El, Live, Sequence, Tx, col, el, icon, memo, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize};
use rune_theme_opencode::icons;

use super::{Page, Ui, keys, panel};
use crate::style::{Paint, Pressable, metrics, row_time};

/// Lanes shown until the person asks for all.
pub const COLLAPSED_LANES: usize = 4;
/// The speaker strip's resolution: the meeting split into this many equal
/// slots, each painted for whoever spoke most in it.
pub const STRIP_SLOTS: usize = 120;
/// The timeline's name column.
const LABEL_W: f32 = 180.0;

/// A loop of the meeting on screen, live or saved, as its topic's card and
/// lane read it.
pub(super) struct ShownLoop {
    pub id: String,
    /// As the model wrote it, speakers by reference.
    pub text: String,
    pub closed: bool,
    /// Where it was raised: its first passage's start.
    pub at: StreamTime,
}

/// The topics of the meeting on screen and the transcript they lie on.
pub(super) struct Shown<'a> {
    pub topics: &'a [Topic],
    pub passages: &'a [Passage],
    /// Its loops, open and closed.
    pub loops: Vec<ShownLoop>,
    /// The meeting records now: the current topic reads NOW.
    pub live: bool,
    /// The saved meeting, whose voices may have names.
    saved: Option<&'a SavedMeeting>,
    /// The live meeting, whose voices may have names, when no saved one.
    session: &'a SessionSnapshot,
}

impl Shown<'_> {
    fn name(&self, speaker: SpeakerId) -> String {
        self.saved.map_or_else(
            || self.session.speaker_name(Some(speaker)),
            |m| m.speaker_name(Some(speaker)),
        )
    }

    /// Model text with each speaker's name in place of its reference.
    fn named(&self, text: &str) -> String {
        with_names(text, |speaker| self.name(speaker))
    }

    /// The loops raised on `topic`.
    fn loops_on<'s>(&'s self, topic: &'s Topic) -> impl Iterator<Item = &'s ShownLoop> {
        self.loops
            .iter()
            .filter(|l| topic.visits.iter().any(|v| v.holds(l.at)))
    }

    /// Whether the meeting is back on topic `index` while one of its loops
    /// is open: it is the current topic, visited more than once.
    fn circling(&self, index: usize) -> bool {
        let topic = &self.topics[index];
        topics::current(self.topics) == Some(index)
            && topic.visits.len() >= 2
            && self.loops_on(topic).any(|l| !l.closed)
    }

    /// Where the transcript ends: the timeline's full width.
    pub(super) fn length(&self) -> StreamTime {
        length(self.topics, self.passages)
    }
}

impl Ui {
    /// The meeting on screen's topics: the live one's while the live page
    /// shows, a saved one's on its page.
    pub(super) fn shown_topics(&self) -> Option<Shown<'_>> {
        match self.page {
            Page::Live => Some(Shown {
                topics: &self.live_topics,
                passages: &self.snapshot.passages,
                loops: self.live_loops(),
                live: matches!(
                    self.snapshot.phase,
                    Phase::Preparing | Phase::Recording | Phase::Paused
                ),
                saved: None,
                session: &self.snapshot,
            }),
            Page::Meeting(_) => {
                let open = self.meeting()?.open()?;
                let meeting = &open.meeting;
                let open_loops = meeting.brief.open_loops.iter().filter_map(|l| {
                    Some(ShownLoop {
                        id: l.id.clone(),
                        text: l.text.clone(),
                        closed: false,
                        at: *l.raised.first()?,
                    })
                });
                let closed_loops = meeting.map.closed_loops.iter().filter_map(|l| {
                    Some(ShownLoop {
                        id: l.id.clone(),
                        text: l.text.clone(),
                        closed: true,
                        at: *l.raised.first()?,
                    })
                });
                Some(Shown {
                    topics: &open.meeting.topics,
                    passages: &open.passages,
                    loops: open_loops.chain(closed_loops).collect(),
                    live: false,
                    saved: Some(&open.meeting),
                    session: &self.snapshot,
                })
            }
            Page::Search | Page::Actions => None,
        }
    }

    /// The live meeting's loops the person has not removed, by where they
    /// were raised.
    fn live_loops(&self) -> Vec<ShownLoop> {
        let Some(map) = self.shown_map() else {
            return Vec::new();
        };
        let passages = &self.snapshot.passages;
        map.map
            .loops
            .iter()
            .filter(|l| l.status != LoopStatus::Removed)
            .filter_map(|l| {
                let first = l.passages.first()?;
                let at = passages.iter().find(|p| p.id == *first)?.start;
                Some(ShownLoop {
                    id: l.id.clone(),
                    text: l.text.clone(),
                    closed: l.status == LoopStatus::Closed,
                    at,
                })
            })
            .collect()
    }

    /// The live meeting's topics follow the map and the transcript.
    pub(super) fn update_topics(&mut self) {
        let passages = &self.snapshot.passages;
        self.live_topics = if self.probe_topics {
            let history = &passages[..passages.len().min(crate::probe::PROBE_PASSAGES)];
            view::topics(&crate::scenes::topic_map(history), passages)
        } else {
            // A continued meeting's saved topics first.
            self.shown_map()
                .map(|m| m.topics(passages))
                .unwrap_or_default()
        };
    }

    /// For the frame and meeting probes, which run without a Live Map: the
    /// probe's history read as the scenes' six topics, worked out again
    /// with every snapshot as a mapped meeting's are, so the timeline is
    /// measured as it is drawn in a real meeting.
    pub fn probe_topics(&mut self) {
        self.probe_topics = true;
        self.update_topics();
    }

    /// The live meeting's topics, as the panel and the timeline show them.
    pub fn topics(&self) -> &[Topic] {
        &self.live_topics
    }

    /// Rolls the transcript on screen to the passage at `time`, centred,
    /// and flashes it ([`Ui::show_passage`]). The glide starts in the
    /// frame this press draws; asking a later `poll` to do it waited for
    /// the next frame, which a still window never draws (issue #42).
    pub(super) fn jump_to(&mut self, time: StreamTime, tx: &mut Tx) {
        let (list, passages) = match self.page {
            Page::Live => (keys::TRANSCRIPT, &self.snapshot.passages[..]),
            Page::Meeting(_) => match self.meeting().and_then(|m| m.open()) {
                Some(open) => (keys::MEETING_TRANSCRIPT, &open.passages[..]),
                None => return,
            },
            Page::Search | Page::Actions => return,
        };
        if let Some(id) = topics::passage_at(passages, time) {
            let row = match self.page {
                Page::Live => self
                    .shown
                    .iter()
                    .position(|&index| self.snapshot.passages[index].id == id),
                Page::Meeting(_) => self
                    .meeting()
                    .and_then(|m| m.open())
                    .and_then(|open| open.passages.iter().position(|p| p.id == id)),
                Page::Search | Page::Actions => None,
            };
            self.show_passage(list, id, true, tx);
            self.pending_jump = Some((list, id, None));
            tx.wake_after(Duration::from_millis(80));
            if let Some(row) = row {
                if self.page == Page::Live && row + 1 < self.shown.len() {
                    self.follow = super::Follow::Away;
                }
                self.jump_lock = Some((row, None));
                self.reader.row = row;
                self.place_reader();
            }
        }
    }

    /// Rolls the transcript to the passage at `share` of the meeting's
    /// length.
    fn jump_to_share(&mut self, share: f64, tx: &mut Tx) {
        if let Some(length) = self.shown_topics().map(|s| s.length()) {
            self.jump_to(StreamTime::from_secs_f64(length.as_secs_f64() * share), tx);
        }
    }

    /// Opens the side panel on the Map tab and rolls it to topic `index`'s
    /// card, which pulses.
    fn show_topic(&mut self, index: usize, tx: &mut Tx) {
        if !self.side_panel {
            tx.motion(crate::style::motion::PANEL);
        }
        self.side_panel = true;
        self.pick_tab(panel::Tab::Map);
        tx.scroll_center_in(keys::PANEL_BODY, card_key(index));
        let token = self.pulse.as_ref().map_or(0, |p| p.token + 1);
        self.pulse = Some(Pulse {
            card: index,
            token,
            until: None,
        });
        // The next poll starts the pulse's clock.
        tx.wake_after(Duration::ZERO);
    }

    /// The card pulse ends [`PULSE_SECONDS`] after it began. True when it
    /// ended now, so the card draws without it.
    pub(super) fn end_pulse(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let Some(pulse) = &mut self.pulse else {
            return false;
        };
        let until = *pulse.until.get_or_insert(clock + PULSE_SECONDS);
        if clock < until {
            tx.wake_after(Duration::from_secs_f64(until - clock));
            return false;
        }
        self.pulse = None;
        true
    }

    /// The topic card pulsing now, if any.
    pub fn pulsing(&self) -> Option<usize> {
        self.pulse.as_ref().map(|p| p.card)
    }

    /// The transcript on screen shows rows from `first` on: where the
    /// reader is. Moves the line only; the view does not run. Ignored while a
    /// `jump_to` glide is settling so unequal row heights around the target
    /// don't pull the line away from the clicked bar's start.
    pub(super) fn read_from(&mut self, first: usize) {
        if self.jump_lock.is_some() {
            return;
        }
        self.reader.row = first;
        self.place_reader();
    }

    /// The timeline's bars are `width` wide.
    fn bars_are(&mut self, width: f32) {
        self.reader.bar_w = width;
        self.place_reader();
    }

    /// Re-centres a pending timeline jump once virtual rows have measured and
    /// any side-panel reflow has settled, and releases `jump_lock` once the
    /// glide has finished.
    pub(super) fn settle_jump(&mut self, clock: f64, tx: &mut Tx) {
        if let Some((list, id, until)) = &mut self.pending_jump {
            let due = *until.get_or_insert(clock + 0.12);
            if clock < due {
                tx.wake_after(Duration::from_secs_f64(due - clock));
            } else {
                let (list, id) = (*list, *id);
                self.pending_jump = None;
                tx.scroll_center_in(list, super::transcript::row_key_of(id));
            }
        }
        if let Some((_, until)) = &mut self.jump_lock {
            let due = *until.get_or_insert(clock + 0.6);
            if clock < due {
                tx.wake_after(Duration::from_secs_f64(due - clock));
            } else {
                self.jump_lock = None;
            }
        }
    }

    /// Puts the reader's line at the share of the meeting where the first
    /// row on screen starts, or hides it: live while the transcript follows
    /// the latest words, on a saved meeting while it shows its start, and
    /// where there is no timeline.
    pub(super) fn place_reader(&self) {
        let (at, length) = match self.page {
            Page::Live if self.is_away() => (
                self.shown
                    .get(self.reader.row)
                    .map(|&index| self.snapshot.passages[index].start),
                length(&self.live_topics, &self.snapshot.passages),
            ),
            Page::Meeting(_) if self.reader.row > 0 => {
                match self.meeting().and_then(|m| m.open()) {
                    Some(open) => (
                        open.passages.get(self.reader.row).map(|p| p.start),
                        length(&open.meeting.topics, &open.passages),
                    ),
                    None => (None, StreamTime::ZERO),
                }
            }
            _ => (None, StreamTime::ZERO),
        };
        let length = length.as_secs_f64();
        let (rect, bio_rect) = match at {
            Some(at) if length > 0.0 && self.reader.bar_w > 0.0 => {
                let share = (at.as_secs_f64() / length).clamp(0.0, 1.0) as f32;
                let x = (share * self.reader.bar_w - READER_W / 2.0)
                    .clamp(0.0, (self.reader.bar_w - READER_W).max(0.0));
                ([x, -2.0, READER_W, 14.0], [x, 0.0, READER_W, 26.0])
            }
            _ => ([0.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0]),
        };
        self.reader.line.set(rect);
        self.reader.bio_line.set(bio_rect);
    }

    /// Where the reader's line is, as `[x, y, w, h]` in its bar; zero wide
    /// while hidden.
    pub fn reader_line(&self) -> [f32; 4] {
        self.reader.line.get()
    }

    /// The Map follows the meeting's topic: when the current topic changes
    /// while its card was on screen, the panel rolls to the new one. The
    /// first topic seen is only noted, so the Map opens where it is (the
    /// agenda above the cards). From `poll`.
    pub(super) fn follow_topic(&mut self, tx: &mut Tx) {
        let current = match self.page {
            Page::Live => topics::current(&self.live_topics),
            _ => None,
        };
        if current == self.followed {
            return;
        }
        let moved = std::mem::replace(&mut self.followed, current).is_some();
        let on_map = self.side_panel && self.panel_tab() == panel::Tab::Map;
        if let (Some(index), true, true, true) = (current, moved, self.following, on_map) {
            tx.scroll_center_in(keys::PANEL_BODY, card_key(index));
        }
    }

    /// Follow the Meeting: rolls the Map back to the current topic's card
    /// and follows it again.
    fn follow_meeting(&mut self, tx: &mut Tx) {
        self.following = true;
        if let Some(index) = topics::current(&self.live_topics) {
            tx.scroll_center_in(keys::PANEL_BODY, card_key(index));
        }
    }

    /// Whether the Map follows the meeting's topic.
    pub fn follows_meeting(&self) -> bool {
        self.following
    }

    /// Whether the timeline shows every topic.
    pub fn all_topics(&self) -> bool {
        self.all_topics
    }
}

/// The timeline's full width: where the last word or visit ends.
fn length(topics: &[Topic], passages: &[Passage]) -> StreamTime {
    let words = passages.last().map(|p| p.end);
    let visits = topics.iter().filter_map(|t| t.visits.last().map(|v| v.end));
    words
        .into_iter()
        .chain(visits)
        .max()
        .unwrap_or(StreamTime::ZERO)
}

/// The reader's line, in points.
const READER_W: f32 = 1.5;

/// Where the reader is on the timeline: the first row the transcript on
/// screen shows, the bars' width, and the line's place, a live value bound
/// in every bar.
#[derive(Clone)]
pub(super) struct Reader {
    row: usize,
    bar_w: f32,
    line: Live<[f32; 4]>,
    bio_line: Live<[f32; 4]>,
}

impl Default for Reader {
    fn default() -> Self {
        Reader {
            row: 0,
            bar_w: 0.0,
            line: Live::new([0.0; 4]),
            bio_line: Live::new([0.0; 4]),
        }
    }
}

/// The reader's line over a bar of the timeline.
fn reader_line(ui: &Ui, p: Paint, key: String) -> El {
    el().key(key)
        .absolute(0.0, 0.0)
        .size(0.0, 0.0)
        .radius(0.75)
        .fill(p.strong().alpha(0.7))
        .live_rect(&ui.reader.line)
        .a11y_hidden()
}

/// The reader's line over the 26 pt biometrics track.
fn bio_reader_line(ui: &Ui, p: Paint, key: String) -> El {
    el().key(key)
        .absolute(0.0, 0.0)
        .size(0.0, 0.0)
        .radius(0.75)
        .fill(p.strong().alpha(0.7))
        .live_rect(&ui.reader.bio_line)
        .a11y_hidden()
}

/// "Follow the Meeting", over the Map tab once the person has scrolled the
/// current topic's card away while the meeting records.
pub(super) fn follow_button(ui: &Ui, p: Paint) -> Option<El> {
    let shown = ui.shown_topics()?;
    (shown.live && !ui.following && topics::current(shown.topics).is_some()).then(|| {
        Button::new("Follow the Meeting")
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .help("Show the topic the meeting is on, and keep it in view")
            .on_press(|ui: &mut Ui, tx: &mut Tx| ui.follow_meeting(tx))
            .build(p.k)
            .pressable()
            .key(keys::FOLLOW_MEETING)
    })
}

/// How long a card pulses once a lane shows it.
pub const PULSE_SECONDS: f64 = 1.6;

/// The card's outline over that time: four soft beats, then gone (each
/// 0.3 s easing in and out, the outline coming and going).
/// Under Reduce Motion the outline holds still until the pulse ends.
const PULSE_BEATS: &[Beat] = &[
    Beat::new(0.0).opacity(0.15),
    Beat::new(0.3).opacity(1.0),
    Beat::new(0.6).opacity(0.15),
    Beat::new(0.9).opacity(1.0),
    Beat::new(1.2).opacity(0.15),
    Beat::new(1.5).opacity(1.0),
    Beat::new(PULSE_SECONDS).opacity(0.0),
];

/// A card pulsing because a lane showed it.
pub(super) struct Pulse {
    card: usize,
    /// Each pulse's own, so a second press replays the beats.
    token: u64,
    /// When it ends, on the poll's clock, once a poll has seen it.
    until: Option<f64>,
}

/// The key of topic `index`'s card.
pub(super) fn card_key(index: usize) -> String {
    format!("topic-{index}")
}

/// A topic card per topic, in the order they came up; `pulse` is the one
/// a lane just showed.
pub(super) fn cards(shown: &Shown, p: Paint, pulse: Option<&Pulse>) -> Vec<El> {
    let current = topics::current(shown.topics);
    shown
        .topics
        .iter()
        .enumerate()
        .map(|(index, topic)| {
            let pulse = pulse.filter(|pulse| pulse.card == index);
            card(shown, p, index, topic, current == Some(index), pulse)
        })
        .collect()
}

fn card(
    shown: &Shown,
    p: Paint,
    index: usize,
    topic: &Topic,
    current: bool,
    pulse: Option<&Pulse>,
) -> El {
    let color = p.topic(index);
    let label = shown.named(&topic.label);
    let mut heading = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(el().size(8.0, 8.0).radius(2.0).fill(color).a11y_hidden());
    if !label.is_empty() {
        heading = heading.child(
            text(label)
                .key(format!("topic-label-{index}"))
                .font(p.k.ty.ui_medium)
                .color(p.strong())
                .truncate()
                .shrink(),
        );
    }
    heading = heading.child(el().grow(1.0));
    if current && shown.live {
        heading = heading.child(
            text("NOW")
                .key(format!("topic-now-{index}"))
                .font(p.k.ty.text_xsmall_medium)
                .color(color),
        );
    }
    heading = heading.child(
        text(minutes(topic))
            .key(format!("topic-length-{index}"))
            .font(p.tabular(p.k.ty.small))
            .color(p.muted()),
    );
    let summary = match &topic.summary {
        Some(summary) => text(shown.named(summary)).font(p.k.ty.ui).color(p.text()),
        None => text(if shown.live {
            "A summary follows as the topic develops."
        } else {
            "No summary for this topic."
        })
        .font(p.k.ty.small)
        .color(p.faint()),
    };
    // The loops raised on it; each jumps to where it was raised.
    let mut raised = col().w_full().gap(3.0);
    for open in shown.loops_on(topic) {
        let at = open.at;
        let (glyph, ink) = if open.closed {
            (&icons::CIRCLE_CHECK, p.k.c.success.fg)
        } else {
            (&icons::HELP, p.k.c.warning.fg)
        };
        raised = raised.child(
            row()
                .key(format!("topic-loop-{index}-{}", open.id))
                .w_full()
                .gap(5.0)
                .cursor(Cursor::Pointer)
                .help(if open.closed {
                    "Resolved loop · show in transcript"
                } else {
                    "Open loop · show in transcript"
                })
                .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(at, tx))
                .pressable()
                .child(icon(glyph, 12.0).color(ink).mt(2.0).a11y_hidden())
                .child(
                    text(shown.named(&open.text))
                        .font(p.k.ty.small)
                        .color(if open.closed { p.muted() } else { p.text() })
                        .wrap()
                        .grow(1.0)
                        .shrink(),
                ),
        );
    }
    // Who carried it, then when each visit began: a time jumps there.
    let speakers = topic.speakers(shown.passages);
    let mut footer = row().w_full().gap(4.0).center_y().flex_wrap();
    if !speakers.is_empty() {
        let named = speakers.len().min(3);
        for (n, speaker) in speakers.iter().take(named).enumerate() {
            let comma = if n + 1 < named { "," } else { "" };
            footer = footer.child(
                text(format!("{}{comma}", shown.name(*speaker)))
                    .key(format!("topic-speaker-{index}-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(p.speaker(Some(*speaker))),
            );
        }
        if speakers.len() > named {
            footer = footer.child(
                text(format!("+{}", speakers.len() - named))
                    .font(p.k.ty.small)
                    .color(p.muted()),
            );
        }
        footer = footer.child(text("·").font(p.k.ty.small).color(p.faint()));
    }
    for (n, visit) in topic.visits.iter().enumerate() {
        let start = visit.start;
        footer = footer.child(
            text(row_time(start.as_secs_f64()))
                .key(format!("topic-visit-{index}-{n}"))
                .font(p.tabular(p.k.ty.small))
                .color(p.accent())
                .cursor(Cursor::Pointer)
                .help(if topic.visits.len() > 1 {
                    "Jump to this visit"
                } else {
                    "Jump to this topic"
                })
                .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(start, tx))
                .pressable(),
        );
    }
    // Over the card, its outline beating while it pulses.
    let pulse = pulse.map(|pulse| {
        let outline = el()
            .key(format!("topic-pulse-{index}-{}", pulse.token))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(p.k.radius.md)
            .border(2.5, color)
            .fill(color.alpha(0.08))
            .a11y_hidden();
        if p.reduced {
            outline
        } else {
            outline.sequence(Sequence::new(PULSE_BEATS))
        }
    });
    let mut card = col()
        .key(card_key(index))
        .w_full()
        .px(11.0)
        .py(9.0)
        .gap(5.0)
        .radius(p.k.radius.md)
        .fill(p.k.c.bg_base)
        .border(p.hair, if current { color } else { p.k.c.border_weak })
        .child(heading)
        .child(summary.key(format!("topic-summary-{index}")).wrap())
        .children(shown.loops_on(topic).next().is_some().then_some(raised))
        .child(footer)
        .children(pulse);
    // A press anywhere on it rolls the transcript to where the topic
    // begins, as its lane on the timeline does; its times and loops keep
    // their own.
    if let Some(begins) = topic.visits.first().map(|visit| visit.start) {
        card = card
            .cursor(Cursor::Pointer)
            .hover(p.k.c.hover)
            .press(p.k.c.pressed)
            .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(begins, tx))
            .pressable();
    }
    if current && shown.live {
        // The Map follows the meeting while this card is on screen.
        card = card.on_visible(|ui: &mut Ui, visible: bool, _: &mut Tx| ui.following = visible);
    }
    card
}

/// "4 min": a topic's length in whole minutes, at least one.
fn minutes(topic: &Topic) -> String {
    let minutes = (topic.length().as_secs_f64() / 60.0).round().max(1.0);
    format!("{minutes} min")
}

/// The topic timeline and the speaker strip, along the bottom of the page;
/// nothing before the first words.
pub(super) fn timeline(ui: &Ui, shown: &Shown, p: Paint) -> Option<El> {
    let length = shown.length().as_secs_f64();
    if shown.passages.is_empty() || length <= 0.0 {
        return None;
    }
    let mut timeline = col()
        .key(keys::TIMELINE)
        .role("navigation")
        .label("Topic timeline")
        .w_full()
        .px(metrics::GUTTER)
        .pt(8.0)
        .pb(8.0)
        .gap(4.0)
        .fill(p.k.c.layer_01);
    let count = shown.topics.len();
    let first = if ui.all_topics {
        0
    } else {
        count.saturating_sub(COLLAPSED_LANES)
    };
    for (index, topic) in shown.topics.iter().enumerate().skip(first) {
        timeline = timeline.child(lane(ui, shown, p, index, topic, length));
    }
    if count > COLLAPSED_LANES {
        let label = if ui.all_topics {
            "Show fewer topics".to_string()
        } else {
            format!("Show all {count} topics")
        };
        timeline = timeline.child(
            row().w_full().child(
                Button::new(label)
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press(|ui: &mut Ui| ui.all_topics = !ui.all_topics)
                    .build(p.k)
                    .pressable()
                    .key(keys::ALL_TOPICS),
            ),
        );
    }
    Some(
        timeline
            .child(strip(ui, shown, p, length))
            .children(biometrics_lane(ui, shown, p, length)),
    )
}

/// Shares of the meeting's length in the timeline's geometry: a lane or
/// the strip is built again only when a piece moves by one of these, not
/// with every word.
const SHARES: f64 = 1_000.0;

/// One topic's row: its name and length, then its visits on the meeting's
/// length. Memoised on what it draws, in [`SHARES`].
fn lane(ui: &Ui, shown: &Shown, p: Paint, index: usize, topic: &Topic, length: f64) -> El {
    let share = |t: StreamTime| (t.as_secs_f64() / length * SHARES).round() as u32;
    // Each visit: where it begins and ends, in shares, and the time a press
    // jumps to.
    let visits: Vec<(u32, u32, StreamTime)> = topic
        .visits
        .iter()
        .map(|v| (share(v.start), share(v.end), v.start))
        .collect();
    let label = shown.named(&topic.label);
    let help = match &topic.summary {
        Some(summary) if !label.is_empty() => format!("{label}: {}", shown.named(summary)),
        Some(summary) => shown.named(summary),
        None => label.clone(),
    };
    let circling = shown.circling(index);
    let length_text = if circling {
        format!("back {}×", topic.visits.len())
    } else {
        minutes(topic)
    };
    let version = (&label, &help, &length_text, &visits);
    memo(format!("lane-{index}"), version, || {
        let color = p.topic(index);
        let mut name = row()
            .key(format!("lane-label-{index}"))
            .w(LABEL_W)
            .h(16.0)
            .gap(6.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .help(if label.is_empty() {
                "Show topic in the side panel".to_string()
            } else {
                format!("Show {label} in the side panel")
            })
            .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.show_topic(index, tx))
            .pressable()
            .child(el().size(8.0, 8.0).radius(2.0).fill(color).a11y_hidden());
        if !label.is_empty() {
            name = name.child(
                text(label.clone())
                    .font(p.k.ty.small_medium)
                    .color(p.text())
                    .truncate()
                    .shrink(),
            );
        }
        let name = name.child(el().grow(1.0)).child(if circling {
            text(length_text.clone())
                .key(format!("lane-back-{index}"))
                .font(p.k.ty.small_medium)
                .color(p.k.c.warning.fg)
                .help("This topic is back while one of its loops is still open")
        } else {
            text(length_text.clone())
                .font(p.tabular(p.k.ty.small))
                .color(p.muted())
        });
        // The visits as shares of the meeting: a gap, a visit, a gap...
        let mut bar = row()
            .key(format!("lane-bar-{index}"))
            .grow(1.0)
            .min_w(0.0)
            .h(10.0)
            .radius(3.0)
            .fill(p.k.c.layer_02);
        let mut at = 0;
        for (n, &(start, end, jump)) in visits.iter().enumerate() {
            bar = bar.child(el().grow(start.saturating_sub(at) as f32)).child(
                el().key(format!("lane-visit-{index}-{n}"))
                    .grow(end.saturating_sub(start) as f32)
                    .min_w(3.0)
                    .h_full()
                    .radius(3.0)
                    .fill(color)
                    .hover(color.mix(p.strong(), 0.25))
                    .motion(rune::Spring::NONE)
                    .transition(rune::Transition::none())
                    .cursor(Cursor::Pointer)
                    .help(help.clone())
                    // The transcript rolls there, and the panel shows the
                    // topic's card.
                    .on_press(move |ui: &mut Ui, tx: &mut Tx| {
                        ui.show_topic(index, tx);
                        ui.jump_to(jump, tx);
                    })
                    .pressable(),
            );
            at = end.max(at);
        }
        bar = bar
            .child(el().grow((SHARES as u32).saturating_sub(at) as f32))
            .child(reader_line(ui, p, format!("reader-{index}")));
        row()
            .key(format!("lane-{index}"))
            .w_full()
            .gap(10.0)
            .center_y()
            .child(name)
            .child(bar)
    })
}

/// Number of equal time slots across the bottom biometrics sparkline.
const BIO_SLOTS: usize = 120;
/// Height of the bottom heart-rate + RMSSD sparkline track.
const BIO_BAR_H: f32 = 28.0;

/// Heart rate stepped sparkline + subtle area fill + baseline reference line,
/// with RMSSD HRV sparkline overlaid when RR-intervals are present.
fn biometrics_lane(ui: &Ui, shown: &Shown, p: Paint, length: f64) -> Option<El> {
    use attune_core::biometrics::{ELEVATED_DELTA_BPM, HIGH_DELTA_BPM};

    let (samples, baseline) = match shown.saved {
        Some(saved) => {
            let bio = saved.biometrics.as_ref()?;
            (&bio.samples[..], bio.baseline_bpm)
        }
        None => ui.live_biometric_samples(),
    };
    if samples.is_empty() || length <= 0.0 {
        return None;
    }

    let mut bpm_sums = [0u64; BIO_SLOTS];
    let mut bpm_counts = [0u32; BIO_SLOTS];
    let mut rmssd_sums = [0.0f64; BIO_SLOTS];
    let mut rmssd_counts = [0u32; BIO_SLOTS];

    let mut min_bpm = u16::MAX;
    let mut max_bpm = 0u16;
    let mut min_rmssd = f32::INFINITY;
    let mut max_rmssd = 0.0f32;
    let mut has_rmssd = false;

    for s in samples {
        let share = (s.at.as_secs_f64() / length).clamp(0.0, 0.999_999);
        let slot = (share * BIO_SLOTS as f64) as usize;
        bpm_sums[slot] += u64::from(s.bpm);
        bpm_counts[slot] += 1;
        if let Some(r) = s.rmssd_ms {
            rmssd_sums[slot] += f64::from(r);
            rmssd_counts[slot] += 1;
            has_rmssd = true;
        }
    }

    let mut buckets: Vec<Option<(u16, Option<u16>)>> = Vec::with_capacity(BIO_SLOTS);
    for i in 0..BIO_SLOTS {
        if bpm_counts[i] == 0 {
            buckets.push(None);
            continue;
        }
        let bpm = ((bpm_sums[i] + u64::from(bpm_counts[i]) / 2) / u64::from(bpm_counts[i])) as u16;
        min_bpm = min_bpm.min(bpm);
        max_bpm = max_bpm.max(bpm);
        let rmssd = if rmssd_counts[i] > 0 {
            let r = (rmssd_sums[i] / f64::from(rmssd_counts[i])) as f32;
            min_rmssd = min_rmssd.min(r);
            max_rmssd = max_rmssd.max(r);
            Some(r.round() as u16)
        } else {
            None
        };
        buckets.push(Some((bpm, rmssd)));
    }
    if min_bpm == u16::MAX {
        return None;
    }

    let display_bpm = if shown.live {
        samples.last().map_or(0, |s| s.bpm)
    } else {
        let total: u64 = samples.iter().map(|s| u64::from(s.bpm)).sum();
        ((total + samples.len() as u64 / 2) / samples.len() as u64) as u16
    };

    let lo_bpm = f32::from(min_bpm.saturating_sub(3));
    let hi_bpm = f32::from(max_bpm + 3).max(lo_bpm + 16.0);
    let lo_rmssd = if has_rmssd {
        (min_rmssd - 4.0).max(0.0)
    } else {
        0.0
    };
    let hi_rmssd = if has_rmssd {
        max_rmssd.max(lo_rmssd + 25.0)
    } else {
        1.0
    };

    let y_of_bpm = |bpm: u16| -> f32 {
        let norm = ((f32::from(bpm) - lo_bpm) / (hi_bpm - lo_bpm)).clamp(0.0, 1.0);
        (1.0 - norm) * (BIO_BAR_H - 6.0) + 2.0
    };
    let y_of_rmssd = |r: u16| -> f32 {
        let norm = ((f32::from(r) - lo_rmssd) / (hi_rmssd - lo_rmssd)).clamp(0.0, 1.0);
        (1.0 - norm) * (BIO_BAR_H - 6.0) + 2.0
    };

    let heart_beat = shown.live && ui.heart_beat_on && !p.reduced;
    let version = (
        buckets.clone(),
        baseline,
        display_bpm,
        has_rmssd,
        heart_beat,
    );
    Some(memo("biometrics-lane", version, || {
        let heart_color = if heart_beat {
            p.k.c.danger.fg
        } else {
            p.muted()
        };
        let mut label_row = row()
            .key("timeline-biometrics-label")
            .w(LABEL_W)
            .h(BIO_BAR_H)
            .gap(5.0)
            .center_y()
            .child(
                icon(&crate::icons::HEART, 11.0)
                    .color(heart_color)
                    .a11y_hidden(),
            )
            .child(
                text("Heart rate")
                    .font(p.k.ty.small_medium)
                    .color(p.text())
                    .shrink(),
            );
        if has_rmssd {
            label_row = label_row.child(
                text("· RMSSD")
                    .font(p.k.ty.small_medium)
                    .color(p.accent())
                    .help("Overlaid line shows RMSSD heart-rate variability (higher = calmer)"),
            );
        }
        let label_row = label_row.child(el().grow(1.0)).child(
            text(format!("{display_bpm} bpm"))
                .key("timeline-biometrics-bpm")
                .font(p.tabular(p.k.ty.small))
                .color(p.muted()),
        );

        let mut track = row()
            .key("timeline-biometrics-bar")
            .grow(1.0)
            .min_w(0.0)
            .h(BIO_BAR_H)
            .radius(3.0)
            .fill(p.k.c.layer_02);

        let mut prev_bpm_y: Option<f32> = None;
        let mut prev_rmssd_y: Option<f32> = None;

        for (slot, bucket) in buckets.iter().enumerate() {
            let share = (slot as f64 + 0.5) / BIO_SLOTS as f64;
            let at_secs = length * share;
            let Some((bpm, rmssd)) = *bucket else {
                prev_bpm_y = None;
                prev_rmssd_y = None;
                track = track.child(el().grow(1.0).h_full());
                continue;
            };
            let y = y_of_bpm(bpm);
            let delta = baseline.map(|b| i16::try_from(i32::from(bpm) - i32::from(b)).unwrap_or(0));
            let line_color = match delta {
                Some(d) if d >= HIGH_DELTA_BPM => p.k.c.danger.fg,
                Some(d) if d >= ELEVATED_DELTA_BPM => p.k.c.warning.fg,
                _ => p.k.c.success.fg,
            };
            let mut tip = match delta {
                Some(d) => format!("{} · {bpm} bpm ({d:+})", row_time(at_secs)),
                None => format!("{} · {bpm} bpm", row_time(at_secs)),
            };
            if let Some(r) = rmssd {
                tip.push_str(&format!(" · RMSSD {r} ms"));
            }

            let area_h = (BIO_BAR_H - y).max(1.0);
            let mut cell = el()
                .key(format!("bio-slot-{slot}"))
                .grow(1.0)
                .h_full()
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to_share(share, tx))
                // Subtle translucent area fill under the sparkline.
                .child(
                    el().absolute(0.0, y)
                        .w_full()
                        .h(area_h)
                        .fill(line_color.alpha(0.16))
                        .a11y_hidden(),
                )
                // Crisp 2 px sparkline stroke.
                .child(
                    el().absolute(0.0, y)
                        .w_full()
                        .h(2.0)
                        .fill(line_color)
                        .a11y_hidden(),
                );

            // Vertical connector to previous slot so steps form a continuous line.
            if let Some(py) = prev_bpm_y {
                let top = py.min(y);
                let span = (py - y).abs();
                if span > 1.0 {
                    cell = cell.child(
                        el().absolute(0.0, top)
                            .w(1.5)
                            .h(span + 1.5)
                            .fill(line_color)
                            .a11y_hidden(),
                    );
                }
            }
            prev_bpm_y = Some(y);

            // Overlaid RMSSD (HRV) sparkline when RR-intervals are available.
            if let Some(r) = rmssd {
                let ry = y_of_rmssd(r);
                cell = cell.child(
                    el().absolute(0.0, ry)
                        .w_full()
                        .h(2.0)
                        .fill(p.accent())
                        .a11y_hidden(),
                );
                if let Some(pry) = prev_rmssd_y {
                    let top = pry.min(ry);
                    let span = (pry - ry).abs();
                    if span > 1.0 {
                        cell = cell.child(
                            el().absolute(0.0, top)
                                .w(1.5)
                                .h(span + 1.5)
                                .fill(p.accent())
                                .a11y_hidden(),
                        );
                    }
                }
                prev_rmssd_y = Some(ry);
            } else {
                prev_rmssd_y = None;
            }

            track = track.child(cell);
        }

        // Subtle 1 px horizontal baseline reference line across the track.
        if let Some(base) = baseline {
            let by = y_of_bpm(base);
            track = track.child(
                el().absolute(0.0, by)
                    .w_full()
                    .h(1.0)
                    .fill(p.muted().alpha(0.35))
                    .a11y_hidden(),
            );
        }

        let track = track.child(bio_reader_line(ui, p, "reader-biometrics".into()));

        row()
            .key("timeline-biometrics")
            .w_full()
            .gap(10.0)
            .center_y()
            .child(label_row)
            .child(track)
    }))
}

/// Who spoke when, over the meeting's length: each slot in the colour of
/// whoever spoke most in
/// it, slots in a row with one voice drawn as one piece. A press jumps to
/// where its piece begins. Memoised on its pieces and their names.
fn strip(ui: &Ui, shown: &Shown, p: Paint, length: f64) -> El {
    let pieces = pieces(shown.passages, length);
    let names: Vec<String> = pieces
        .iter()
        .map(|(speaker, _, _)| speaker.map(|s| shown.name(s)).unwrap_or_default())
        .collect();
    memo("who-spoke-row", (&pieces, &names), || {
        let mut bar = row()
            .key(keys::SPEAKER_STRIP)
            .grow(1.0)
            .min_w(0.0)
            .h(8.0)
            .label("Who spoke when")
            // The lanes' bars are as wide: where the reader's line goes.
            .on_layout_tx(|ui: &mut Ui, [_, _, w, _], tx: &mut Tx| {
                ui.bars_are(w);
                tx.live_only();
            });
        for (n, (&(speaker, width, first), name)) in pieces.iter().zip(&names).enumerate() {
            let share = first as f64 / SHARES;
            let mut piece = el()
                .key(format!("who-spoke-{n}"))
                .grow(width as f32)
                .h_full()
                .motion(rune::Spring::NONE)
                .transition(rune::Transition::none())
                .cursor(Cursor::Pointer)
                .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to_share(share, tx))
                .pressable();
            if let Some(speaker) = speaker {
                piece = piece
                    .radius(1.0)
                    .fill(p.speaker(Some(speaker)).alpha(0.55))
                    .help(name.clone());
            }
            bar = bar.child(piece);
        }
        bar = bar.child(reader_line(ui, p, "reader-strip".into()));
        row()
            .key("who-spoke-row")
            .w_full()
            .gap(10.0)
            .center_y()
            .pt(2.0)
            .child(
                text("Speakers")
                    .font(p.k.ty.small)
                    .color(p.faint())
                    .w(LABEL_W),
            )
            .child(bar)
    })
}

/// The strip's pieces in [`SHARES`] (`0..=1000`, matching [`lane`]): who spoke
/// (`None` for silence), width in shares, and starting share.
///
/// Uses continuous passage spans (merged across brief pauses) so growing
/// `length` during live recording scales every bar smoothly instead of
/// aliasing across a coarse 120-slot grid. Falls back to the bounded
/// [`STRIP_SLOTS`] bucketer only when a very long meeting has more runs than
/// [`STRIP_SLOTS`].
fn pieces(passages: &[Passage], length: f64) -> Vec<(Option<SpeakerId>, usize, usize)> {
    const MERGE_GAP_S: f64 = 1.5;

    let mut spans: Vec<(SpeakerId, f64, f64)> = Vec::new();
    for passage in passages {
        let Some(speaker) = passage.speaker else {
            continue;
        };
        let start = passage.start.as_secs_f64().clamp(0.0, length);
        let end = passage.end.as_secs_f64().clamp(start, length);
        if end <= start {
            continue;
        }
        match spans.last_mut() {
            Some((last, _, last_end)) if *last == speaker && start <= *last_end + MERGE_GAP_S => {
                *last_end = (*last_end).max(end);
            }
            Some((_, _, last_end)) if start < *last_end => {
                // Trim overlap so spans stay monotonic in time.
                let s = *last_end;
                if end > s {
                    spans.push((speaker, s, end));
                }
            }
            _ => spans.push((speaker, start, end)),
        }
    }

    // Build continuous runs with silence gaps, projected onto `0..=SHARES`.
    let total = SHARES as usize;
    let mut continuous: Vec<(Option<SpeakerId>, usize, usize)> = Vec::new();
    let mut at = 0usize;
    let to_share = |t: f64| ((t / length).clamp(0.0, 1.0) * SHARES).round() as usize;
    for (speaker, start, end) in &spans {
        let s = to_share(*start).max(at);
        let e = to_share(*end).max(s);
        if s > at {
            continuous.push((None, s - at, at));
            at = s;
        }
        if e > at {
            match continuous.last_mut() {
                Some((Some(prev), w, _)) if prev == speaker => *w += e - at,
                _ => continuous.push((Some(*speaker), e - at, at)),
            }
            at = e;
        }
    }
    if at < total {
        continuous.push((None, total - at, at));
    }
    if continuous.len() <= STRIP_SLOTS && !continuous.is_empty() {
        return continuous;
    }

    // Bounded fallback for very long meetings (> STRIP_SLOTS speaker runs).
    let slot = length / STRIP_SLOTS as f64;
    let mut talk: Vec<Vec<(SpeakerId, f64)>> = vec![Vec::new(); STRIP_SLOTS];
    for passage in passages {
        let Some(speaker) = passage.speaker else {
            continue;
        };
        let (start, end) = (passage.start.as_secs_f64(), passage.end.as_secs_f64());
        let first = ((start / slot) as usize).min(STRIP_SLOTS - 1);
        let last = ((end / slot) as usize).min(STRIP_SLOTS - 1);
        for (n, slot_talk) in talk.iter_mut().enumerate().take(last + 1).skip(first) {
            let from = n as f64 * slot;
            let overlap = end.min(from + slot) - start.max(from);
            if overlap > 0.0 {
                match slot_talk.iter_mut().find(|(s, _)| *s == speaker) {
                    Some((_, seconds)) => *seconds += overlap,
                    None => slot_talk.push((speaker, overlap)),
                }
            }
        }
    }
    let mut runs: Vec<(Option<SpeakerId>, usize, usize)> = Vec::new();
    for (n, slot_talk) in talk.iter().enumerate() {
        let speaker = slot_talk
            .iter()
            .filter(|(_, seconds)| *seconds >= slot * 0.25)
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
            .map(|(speaker, _)| *speaker);
        match runs.last_mut() {
            Some((last, slots, _)) if *last == speaker => *slots += 1,
            _ => runs.push((speaker, 1, n)),
        }
    }
    let mut out = Vec::with_capacity(runs.len());
    let mut pos = 0usize;
    for (i, (speaker, slots, first)) in runs.iter().enumerate() {
        let end = if i + 1 == runs.len() {
            total
        } else {
            (((*first + *slots) as f64 / STRIP_SLOTS as f64) * SHARES).round() as usize
        };
        let w = end.saturating_sub(pos);
        if w > 0 {
            out.push((*speaker, w, pos));
            pos = end;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::transcript::{PassageId, TurnId};

    fn passage(id: u64, speaker: u32, start: f64, end: f64) -> Passage {
        Passage {
            id: PassageId(TurnId(id)),
            speaker: Some(SpeakerId(speaker)),
            start: StreamTime::from_secs_f64(start),
            end: StreamTime::from_secs_f64(end),
            turns: vec![TurnId(id)],
            final_text: "words".into(),
            draft_text: String::new(),
        }
    }

    #[test]
    fn strip_runs_each_voice_as_one_piece_and_silence_as_a_gap() {
        let passages = [
            passage(1, 0, 0.0, 30.0),
            passage(2, 1, 30.0, 60.0),
            passage(3, 0, 90.0, 120.0),
        ];
        let pieces = pieces(&passages, 120.0);
        assert_eq!(
            pieces,
            [
                (Some(SpeakerId(0)), 250, 0),
                (Some(SpeakerId(1)), 250, 250),
                (None, 250, 500),
                (Some(SpeakerId(0)), 250, 750),
            ]
        );
    }

    #[test]
    fn strip_stays_bounded_for_thousands_of_passages() {
        let passages: Vec<Passage> = (0..5_000)
            .map(|n| passage(n, (n % 3) as u32, n as f64, n as f64 + 0.9))
            .collect();
        let pieces = pieces(&passages, 5_000.0);
        assert!(pieces.len() <= STRIP_SLOTS);
        assert_eq!(
            pieces.iter().map(|(_, s, _)| s).sum::<usize>(),
            SHARES as usize
        );
    }
}
