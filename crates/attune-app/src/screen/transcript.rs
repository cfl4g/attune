//! The transcript: Rune's lazy `virtual_rows`, one row per passage, keyed
//! by the passage's ID and memoised on the passage's whole content, so only
//! rows near the viewport are built, laid out and drawn however long the
//! meeting. A memo keyed on less (the text's length, say) showed stale
//! words when a correction kept the length; the replay test
//! `replay_same_turn_alpha_to_bravo` guards it.
//!
//! An alert a rule raised shows under its passage's words: an eye,
//! "Alert", and the rule's name (an alert saved before rules were named,
//! its condition), in the kit's info colours.
//!
//! The rows read without fillers and repeated words unless the person shows
//! the raw words ([`Ui::raw_words`]): the final words and the draft tail
//! are cleaned apart, so the tail still reads as a draft.
//!
//! The list follows the latest words while it is at its end (Rune's
//! `stick_bottom`) and holds still once the person scrolls up; Jump to
//! latest brings it back.

use std::borrow::Cow;
use std::time::Duration;

use attune_core::alerts::{self, Alert};
use attune_core::cleanup::{readable, readable_tail};
use attune_core::transcript::{Passage, PassageId};
use rune::{
    Color, El, GrowthSpec, Key, ScrollPos, ScrollSpec, Sequence, Span, TextEdit, Tx, col, el, icon,
    memo, rich, row, text,
};
use rune_kit::{Button, ButtonVariant, ControlSize, TextArea};
use rune_theme_opencode::icons;

use super::{Ui, keys, setup};
use crate::style::{Paint, Pressable, metrics, motion, row_time};

/// Where the transcript is scrolled, as `on_scroll_offset` last reported:
/// points from the top, the most it can scroll, and the viewport's height.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollAt {
    pub offset: f32,
    pub max: f32,
    pub viewport: f32,
}

/// A row's height before it is measured.
const ESTIMATED_ROW_H: f32 = 44.0;
/// Maximum gap (seconds) between a speaker's row and a trailing undecided
/// (`speaker: None`) live passage to fold it inline onto that speaker's tail.
const FOLD_TAIL_GAP: Duration = Duration::from_secs(2);

pub(super) fn row_key_of(id: PassageId) -> String {
    format!("passage-{id}")
}

pub(super) fn body(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let content = if ui.shows_setup() {
        new_meeting(ui, p, layer)
    } else if ui.shown.is_empty() {
        empty(ui, p)
    } else {
        list(ui)
    };
    let mut body = el()
        .key("body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(content);
    if ui.shows_jump() {
        body = body.child(jump(p));
    }
    body
}

/// When a live meeting's newest passage has no speaker label yet (`speaker: None`)
/// right after a speaker's row, fold its words inline into that speaker's draft
/// tail instead of spawning a temporary orphan row at the bottom that jumps the
/// whole transcript up and down every ~0.7 s as diarization catches up.
fn folded_tail(ui: &Ui) -> Option<&Passage> {
    if !ui.snapshot.phase.is_active() || ui.shown.len() < 2 {
        return None;
    }
    let last = &ui.snapshot.passages[*ui.shown.last()?];
    let prev = &ui.snapshot.passages[ui.shown[ui.shown.len() - 2]];
    (last.speaker.is_none()
        && prev.speaker.is_some()
        && last.start.since(prev.end) <= FOLD_TAIL_GAP)
        .then_some(last)
}

fn list(ui: &Ui) -> El {
    let row_count = ui.shown.len() - usize::from(folded_tail(ui).is_some());
    let rows = col()
        .key("passages")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(row_count, ESTIMATED_ROW_H, row_key, passage_row)
        // Where the reader is moves the timeline's line, not the view.
        .on_visible_rows(|ui: &mut Ui, rows: std::ops::Range<usize>| {
            let focus = if rows.start == 0 {
                0
            } else {
                rows.start + rows.len() / 2
            };
            ui.read_from(focus);
            false
        })
        // Rows only move or change key when a new snapshot or filter
        // arrives, and only grow when an alert arrives.
        .virtual_rows_version((
            ui.snapshot.revision,
            ui.applied_filter.as_str(),
            ui.speaker_filter,
            ui.live_alerts().len(),
            ui.raw_words,
        ));
    let at = ui.scroll.clone();
    col()
        .key(keys::TRANSCRIPT)
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: true })
        // Bookkeeping only: it sets a cell and never re-runs the view; `poll`
        // reads it to tell whether the person left the latest words.
        .on_scroll_offset(move |pos: ScrollPos| {
            at.set(ScrollAt {
                offset: pos.offset[1],
                max: pos.max[1],
                viewport: pos.viewport[1],
            });
        })
        .child(rows)
}

fn empty(ui: &Ui, p: Paint) -> El {
    use attune_core::session::Phase;
    let (title, detail) = if !ui.snapshot.passages.is_empty() {
        ("No matches", "No passage matches the filter.")
    } else {
        match ui.snapshot.phase {
            Phase::Preparing => ("Preparing", "Loading the speech and speaker engines."),
            Phase::Recording => ("Listening for speech", "Live words will appear here."),
            Phase::Paused => ("Paused", "Resume to keep transcribing."),
            Phase::Failed(_) => ("The meeting stopped", "Press Record to start again."),
            _ => ("No transcript yet", "Press Record to start a meeting."),
        }
    };
    col()
        .key(keys::EMPTY)
        .w_full()
        .h_full()
        .center()
        .gap(6.0)
        .child(
            text(title)
                .key("empty-title")
                .font(p.k.ty.body_medium)
                .color(p.text()),
        )
        .child(
            text(detail)
                .key("empty-detail")
                .font(p.k.ty.ui)
                .color(p.muted()),
        )
}

/// The new-meeting card, centred, scrolling when the window is short.
fn new_meeting(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    col()
        .key(keys::EMPTY)
        .w_full()
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .items_center()
                .child(setup::setup(ui, p, layer)),
        )
}

/// Jump to latest, floating over the list's bottom edge. The screen's one
/// accent while it shows: the thing to do next (Hex's rule 3).
fn jump(p: Paint) -> El {
    let button = Button::new("Jump to latest")
        .variant(ButtonVariant::Contrast)
        .control_size(ControlSize::Large)
        .icon(&icons::ARROW_DOWN_TO_LINE)
        .on_press_tx(|ui: &mut Ui, tx| ui.jump_to_latest(tx))
        .build(p.k)
        .pressable()
        .key(keys::JUMP);
    row()
        .key("jump-dock")
        .pin(Some(0.0), None, Some(0.0), Some(16.0))
        .center()
        .child(p.k.elevate(button, &p.k.elevation.floating))
        .transition(p.jump_transition())
}

fn row_key(ui: &Ui, index: usize) -> Cow<'_, str> {
    row_key_of(ui.snapshot.passages[ui.shown[index]].id).into()
}

fn passage_row(ui: &Ui, index: usize) -> El {
    let at = ui.shown[index];
    let base = &ui.snapshot.passages[at];
    let folded: Option<Passage> = (index + 2 == ui.shown.len())
        .then(|| folded_tail(ui))
        .flatten()
        .map(|tail| {
            let mut merged = base.clone();
            let extra = tail.text();
            if !extra.is_empty() {
                if !merged.draft_text.is_empty() {
                    merged.draft_text.push(' ');
                }
                merged.draft_text.push_str(&extra);
            }
            merged.end = merged.end.max(tail.end);
            merged
        });
    let passage = folded.as_ref().unwrap_or(base);
    let raised = alerts::under(ui.live_alerts(), &ui.snapshot.passages, at);
    let p = ui.paint();
    // Words whose speaker the engine has not reached yet show without a
    // name, so a name never shows before it is known.
    let speaker = ui.snapshot.speaker_name(passage.speaker);
    let raw = ui.raw_words;
    let flash = ui.flash_on(keys::TRANSCRIPT, passage.id);
    // Memoised on the whole passage, its speaker's name, its alerts, the
    // raw words' choice and a jump's flash on it (Rune joins the
    // appearance in): any change to them rebuilds it.
    memo(
        format!("row-{}", passage.id),
        (passage, &speaker, &raised, raw, flash, p.reduced),
        || {
            let row = if raw {
                passage_el(passage, &speaker, false, flash, &raised, p)
            } else {
                passage_el(&cleaned(passage), &speaker, false, flash, &raised, p)
            };
            // Undecided live pending rows (`speaker: None`) appear and merge
            // back into the previous speaker's row every ~0.7 s: skip the
            // vertical arrive bounce so the bottom stays still.
            if passage.speaker.is_none() {
                row
            } else {
                row.transition(p.arrive_transition())
            }
        },
    )
}

/// `passage` without fillers and repeated words, its final words and its
/// draft tail cleaned apart.
pub(super) fn cleaned(passage: &Passage) -> Passage {
    Passage {
        final_text: readable(&passage.final_text),
        draft_text: readable_tail(&passage.draft_text),
        ..passage.clone()
    }
}

/// A transcript row: the time
/// and the speaker's name in its colour, each in a fixed column, then the
/// words, and under them the alerts it raised. `marked` fills it, for the
/// passage a search opened; `flash` is the token of a jump that landed on
/// it, whose highlight fades.
pub(super) fn passage_el(
    passage: &Passage,
    speaker: &str,
    marked: bool,
    flash: Option<u64>,
    raised: &[&Alert],
    p: Paint,
) -> El {
    let id = passage.id;
    let words = passage.text();
    // The recognizer may still change the draft tail: it reads quieter and
    // slanted until it settles. The words themselves draw only the settled
    // part; the tail draws in a copy of them laid over, keyed by where the
    // tail starts, so when words settle the old copy fades off them in
    // place instead of swapping.
    // Inter has no italic face, so the slant is an oblique of the same
    // glyphs: the settled words sit exactly where their draft did.
    let draft = passage.is_draft().then(|| {
        let draft_from = words.len() - passage.draft_text.len();
        draft_el(id, &words, draft_from, p)
    });
    let spans: Vec<Span> = draft
        .as_ref()
        .map(|(from, _)| vec![Span::new(*from, words.len()).color(Color::TRANSPARENT)])
        .unwrap_or_default();
    let line_h = metrics::READING_LINE_H;
    // Rows pad inside rather than spacing with gaps, as virtual rows need.
    let line = row()
        .w_full()
        .max_w(metrics::COLUMN_MAX)
        .px(metrics::GUTTER)
        .py(metrics::ROW_PAD)
        .gap(12.0)
        .items_start()
        // A jump's flash first, so it paints under the words.
        .children(flash.map(|token| flash_el(id, token, p)))
        .child(
            text(row_time(passage.start.as_secs_f64()))
                .key(format!("time-{id}"))
                .font(p.tabular(p.k.ty.small).lh(line_h))
                .color(p.faint())
                .w(metrics::TIME_W),
        )
        .child(
            text(speaker.to_string())
                .key(format!("speaker-{id}"))
                .font(p.k.ty.text_xsmall_medium.lh(line_h))
                .color(p.speaker(passage.speaker))
                .truncate()
                .w(metrics::SPEAKER_W),
        )
        .child({
            let words = rich(words, spans)
                .key(format!("text-{id}"))
                .font(p.reading())
                .color(p.text())
                .wrap();
            if raised.is_empty() {
                words.grow(1.0).min_w(0.0)
            } else {
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(5.0)
                    .items_start()
                    .child(words.w_full())
                    .children(
                        raised
                            .iter()
                            .enumerate()
                            .map(|(n, alert)| alert_el(id, n, alert, p)),
                    )
            }
        });
    let line = if marked {
        line.fill(p.k.c.layer_02).radius(p.k.radius.md)
    } else {
        line
    };
    let line = line.children(draft.map(|(_, el)| el));
    row().w_full().child(line)
}

/// A saved passage being corrected: its time and speaker as its row shows
/// them, and in the words' place a field holding them
/// ([`super::correct`]). Return saves, Escape keeps the words as they were.
pub(super) fn correction_el(passage: &Passage, speaker: &str, words: &TextEdit, p: Paint) -> El {
    let id = passage.id;
    let line_h = metrics::READING_LINE_H;
    let field = TextArea::new(words)
        .label("Passage")
        .width(None)
        .auto_grow(1, 12)
        .spellcheck(true)
        .on_edit(|ui: &mut Ui| &mut ui.passage_text)
        .on_key(|ui: &mut Ui, event, _| match event.key {
            Key::Enter if !event.mods.shift => {
                ui.finish_correction();
                true
            }
            Key::Escape => {
                ui.cancel_correction();
                true
            }
            _ => false,
        })
        .build(p.k)
        .key(keys::PASSAGE_FIELD)
        .grow(1.0)
        .min_w(0.0);
    let line = row()
        .w_full()
        .max_w(metrics::COLUMN_MAX)
        .px(metrics::GUTTER)
        .py(metrics::ROW_PAD)
        .gap(12.0)
        .items_start()
        .child(
            text(row_time(passage.start.as_secs_f64()))
                .key(format!("time-{id}"))
                .font(p.tabular(p.k.ty.small).lh(line_h))
                .color(p.faint())
                .w(metrics::TIME_W),
        )
        .child(
            text(speaker.to_string())
                .key(format!("speaker-{id}"))
                .font(p.k.ty.text_xsmall_medium.lh(line_h))
                .color(p.speaker(passage.speaker))
                .truncate()
                .w(metrics::SPEAKER_W),
        )
        .child(field);
    row().w_full().child(line)
}

/// Where the words start in a row, from its leading edge: past the gutter,
/// the time and the speaker, and the gaps between them.
const WORDS_LEFT: f32 = metrics::GUTTER + metrics::TIME_W + 12.0 + metrics::SPEAKER_W + 12.0;

/// The draft tail of `words` from byte `from`, slanted and quieter, in a
/// copy of the words laid exactly over them: the same text, font and
/// width wrap the same lines, and everything before the tail is clear.
fn draft_el(id: PassageId, words: &str, from: usize, p: Paint) -> (usize, El) {
    let spans = vec![
        Span::new(0, from).color(Color::TRANSPARENT),
        Span::new(from, words.len()).color(p.muted()).italic(),
    ];
    // No per-word settle spring: words finalize 2-4x/s during speech, so a
    // 300 ms transition keeps `step_motion` running at 120 Hz continuously.
    // Explicit `Transition::none()` opts out of Rune's default exit fade
    // (which would still animate on exit and ignore Reduce Motion).
    let el = rich(words.to_string(), spans)
        .key(format!("draft-{id}-{from}"))
        .font(p.reading())
        .color(p.text())
        .wrap()
        .pin(
            Some(WORDS_LEFT),
            Some(metrics::ROW_PAD),
            Some(metrics::GUTTER),
            None,
        )
        .transition(rune::Transition::none())
        .a11y_hidden();
    (from, el)
}

/// The highlight over a row a jump landed on: it comes up as the
/// transcript gets there and fades, so the eye finds the row. Keyed by the
/// jump's token, so jumping to it again replays it. Under Reduce Motion it
/// holds still until the flash ends.
fn flash_el(id: PassageId, token: u64, p: Paint) -> El {
    let flash = el()
        .key(format!("flash-{id}-{token}"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(p.k.radius.md)
        .fill(p.accent().alpha(0.14))
        .a11y_hidden();
    if p.reduced {
        flash
    } else {
        flash.sequence(Sequence::new(motion::FLASH))
    }
}

/// One alert under its passage: an eye, "Alert", and its rule's name, on
/// one line.
fn alert_el(id: PassageId, n: usize, alert: &Alert, p: Paint) -> El {
    let info = p.k.c.info;
    row()
        .key(format!("{}-{id}-{n}", keys::ALERTS))
        .label(format!("Alert: {}", alert.title()))
        .h(22.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .radius(p.k.radius.sm)
        .fill(info.bg)
        .child(
            icon(&icons::OUTLINE_EYE, 13.0)
                .color(info.icon)
                .a11y_hidden(),
        )
        .child(
            text("Alert")
                .font(p.k.ty.small_medium)
                .color(info.fg)
                .a11y_hidden(),
        )
        .child(
            text(alert.title().to_string())
                .font(p.k.ty.small)
                .color(info.fg)
                .truncate()
                .shrink()
                .a11y_hidden(),
        )
}

/// A jump's highlight on the row it landed on, in the list keyed `list`.
pub(super) struct Flash {
    list: &'static str,
    id: PassageId,
    /// Each jump's own, so jumping to the same row again replays it.
    token: u64,
    /// When it ends, on the poll's clock, once a poll has seen it.
    until: Option<f64>,
}

impl Ui {
    /// Brings passage `id` into view in the transcript keyed `list`,
    /// centred, and flashes its row so the eye lands on it: every jump to a
    /// passage comes here (the timeline, a topic card, a loop, an alert, a
    /// note, an outcome, a search). `glide` rolls there, starting in the
    /// frame this draws (Rune's `Tx::scroll_center_in`, which lands at once
    /// under Reduce Motion); otherwise it is there at once.
    pub(super) fn show_passage(
        &mut self,
        list: &'static str,
        id: PassageId,
        glide: bool,
        tx: &mut Tx,
    ) {
        if glide {
            tx.scroll_center_in(list, row_key_of(id));
        } else {
            tx.scroll_center_in_instant(list, row_key_of(id));
        }
        let token = self.flash.as_ref().map_or(0, |f| f.token + 1);
        self.flash = Some(Flash {
            list,
            id,
            token,
            until: None,
        });
        // The next poll starts the flash's clock.
        tx.wake_after(Duration::ZERO);
    }

    /// The token of the flash on passage `id` in the list keyed `list`.
    pub(super) fn flash_on(&self, list: &str, id: PassageId) -> Option<u64> {
        self.flash
            .as_ref()
            .filter(|f| f.list == list && f.id == id)
            .map(|f| f.token)
    }

    /// The flash ends [`motion::FLASH_SECONDS`] after it began, so a row
    /// built again later (scrolled back into view) does not replay it.
    /// True when it ended now.
    pub(super) fn end_flash(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let Some(flash) = &mut self.flash else {
            return false;
        };
        let until = *flash.until.get_or_insert(clock + motion::FLASH_SECONDS);
        if clock < until {
            tx.wake_after(Duration::from_secs_f64(until - clock));
            return false;
        }
        self.flash = None;
        true
    }
}
