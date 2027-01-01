//! The speaker beam: a card per voice above the live transcript, with the
//! voice's initials (a person for "You"), name, share of the talk so far as a bar and a
//! percentage, and the voice speaking now outlined in its colour, drawn
//! with the kit's tokens.
//!
//! Shares change with every new word. They are Rune live values, as the
//! level meter's bars are ([`crate::meters`]): a new share sets them, and the
//! bar glides to it and the percentage changes without running the view or
//! laying anything out. The cards are a few elements each, built with the
//! page when a snapshot arrives.
//!
//! Each card opens the voice's menu (rename, reset, merge into another
//! voice), live and on a saved
//! meeting, and the voice being renamed shows its name field in the card's
//! place. Live, the edit goes to the session, which shows it at once and
//! saves it with the meeting; on a saved meeting, to the library. A
//! voice's themes and action items stay out (ADR 0007).
//!
//! Live, the beam also asks for names ("Name 2 speakers", until named or
//! dismissed for the meeting), says who has been quiet for eight minutes
//! or more of the meeting (measured on the transcript: the latest words'
//! end less the voice's), and past seven voices shrinks each card to its
//! avatar and share.

use std::time::Duration;

use attune_core::session::{Command, Phase, SessionSnapshot};
use attune_core::store::SpeakerEdit;
use attune_core::time::StreamTime;
use attune_core::transcript::{Passage, SpeakerId};
use rune::{El, Key, Live, LiveText, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, MenuItem,
    Placement, Popover, TextInput,
};
use rune_theme_opencode::icons as kit_icons;

use super::{Menu, MenuMotion, Page, Ui, keys};
use crate::icons;
use crate::style::{Paint, Pressable, motion};

/// A card's width; the beam scrolls sideways once the cards are wider than
/// the panel.
const CARD_W: f32 = 184.0;
/// Between cards.
const CARD_GAP: f32 = 8.0;
const AVATAR: f32 = 28.0;
/// The person drawn in "You"'s avatar.
const AVATAR_ICON: f32 = 16.0;
/// The talk-share bar's track, and its height.
const TRACK_W: f32 = 98.0;
const TRACK_H: f32 = 5.0;
/// The narrowest a share's bar draws, so a voice with a moment's talk still
/// shows one.
const MIN_BAR: f32 = 2.0;
/// Wide enough for "100%".
const PERCENT_W: f32 = 34.0;
/// A saved meeting's card is this much wider, for its talk time.
const TALK_W: f32 = 44.0;
/// Live dashboard card width and its bottom-edge progress bar track.
const EXPANDED_W: f32 = 232.0;
const EXPANDED_TRACK_W: f32 = 208.0;
const EXPANDED_TRACK_H: f32 = 3.0;
/// Maximum beam height before vertical scrolling kicks in (fits two full rows
/// of compact cards, or two rows of expanded live dashboard cards).
const MAX_BEAM_H: f32 = 132.0;
const MAX_EXPANDED_BEAM_H: f32 = 280.0;
/// Consecutive speaking duration (seconds) before showing a monologue streak badge.
const MONOLOGUE_MIN_SECS: f64 = 120.0;
/// Minimum silence (seconds) before showing a subtle "Nm ago" recency cue.
const LAST_SPOKE_MIN_SECS: f64 = 120.0;
/// A voice counts as quiet once it has not spoken for this long while the
/// meeting records.
const QUIET: f64 = 8.0 * 60.0;
/// How long the speaking marker stays after the session stops hearing its
/// voice. The speaker engine decides every 0.72 s on a Mac (Nemotron's
/// low-latency chunk; 0.72 s median, 0.77 s at most between decisions over
/// the synthetic meeting at real-time pace), and a pause between words at
/// the end of a chunk clears its voice for one decision. Held this long, one
/// such decision does not show: changes inside one person's talk went from
/// 0.30 to 0.08 a second over the synthetic meeting, and from 0.44 to 0.13
/// over a NOTSOFAR meeting; 0.5 s, under the interval, removed almost none.
/// Another voice takes the marker at once, never after the hold.
pub const SPEAKING_HOLD: f64 = 1.0;

/// One voice's talk so far.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Talk {
    pub speaker: SpeakerId,
    pub seconds: f64,
    /// Of everyone's talk, 0 to 1; shares sum to 1.
    pub share: f64,
    /// Where the voice's latest passage ends.
    pub last: StreamTime,
}

/// Each voice's talk time in `passages`, in order of first appearance. A
/// voice's overlapping passages count once (`SpeakerTalk.mergedDuration`);
/// words with no voice yet count for nobody.
pub fn talk(passages: &[Passage]) -> Vec<Talk> {
    let mut spans: Vec<(SpeakerId, Vec<(StreamTime, StreamTime)>)> = Vec::new();
    for passage in passages {
        let Some(speaker) = passage.speaker else {
            continue;
        };
        let span = (passage.start, passage.end.max(passage.start));
        match spans.iter_mut().find(|(s, _)| *s == speaker) {
            Some((_, list)) => list.push(span),
            None => spans.push((speaker, vec![span])),
        }
    }
    let seconds: Vec<(SpeakerId, f64, StreamTime)> = spans
        .into_iter()
        .map(|(speaker, list)| {
            let last = list.iter().map(|&(_, end)| end).max().unwrap_or_default();
            (speaker, merged_seconds(list), last)
        })
        .collect();
    let total: f64 = seconds.iter().map(|(_, s, _)| s).sum();
    let count = seconds.len() as f64;
    seconds
        .into_iter()
        .map(|(speaker, seconds, last)| Talk {
            speaker,
            seconds,
            share: if total > 0.0 {
                seconds / total
            } else {
                1.0 / count
            },
            last,
        })
        .collect()
}

fn merged_seconds(mut spans: Vec<(StreamTime, StreamTime)>) -> f64 {
    spans.sort_by_key(|&(start, _)| start);
    let mut total = 0.0;
    let mut open: Option<(StreamTime, StreamTime)> = None;
    for (start, end) in spans {
        open = match open {
            Some((from, to)) if start <= to => Some((from, to.max(end))),
            Some((from, to)) => {
                total += to.since(from).as_secs_f64();
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    if let Some((from, to)) = open {
        total += to.since(from).as_secs_f64();
    }
    total
}

/// Each voice's whole minutes of quiet, for those quiet for [`QUIET`] or
/// more at `now`.
fn quiet(talk: &[Talk], now: StreamTime) -> Vec<(SpeakerId, u32)> {
    talk.iter()
        .filter_map(|t| {
            let silent = now.since(t.last).as_secs_f64();
            (silent >= QUIET).then(|| (t.speaker, (silent / 60.0) as u32))
        })
        .collect()
}

/// Where the meeting has got to while it records: the latest words' end.
/// Between and after meetings, nobody is quiet.
fn recording_until(snapshot: &SessionSnapshot) -> Option<StreamTime> {
    matches!(snapshot.phase, Phase::Recording | Phase::Paused)
        .then(|| snapshot.passages.iter().map(|p| p.end).max())
        .flatten()
}

/// Initials for an avatar: the
/// first letters of the first two words, else the first two letters.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let letters: String = if words.len() > 1 {
        words
            .iter()
            .take(2)
            .filter_map(|w| w.chars().next())
            .collect()
    } else {
        name.chars().take(2).collect()
    };
    letters.to_uppercase()
}

/// A voice's card: its share as live values the view binds once.
struct Card {
    speaker: SpeakerId,
    bar: Live<[f32; 4]>,
    expanded_bar: Live<[f32; 4]>,
    percent: LiveText,
}

impl Card {
    fn new(speaker: SpeakerId) -> Self {
        Card {
            speaker,
            bar: Live::new(bar_rect(0.0)),
            expanded_bar: Live::new(expanded_bar_rect(0.0)),
            percent: LiveText::new(percent(0.0)),
        }
    }

    fn show(&self, share: f64) {
        // All three ignore unchanged values, so a steady share wakes nothing.
        self.bar.set(bar_rect(share));
        self.expanded_bar.set(expanded_bar_rect(share));
        self.percent.set(percent(share));
    }
}

fn bar_rect(share: f64) -> [f32; 4] {
    let w = (TRACK_W * share.clamp(0.0, 1.0) as f32).max(MIN_BAR);
    [0.0, 0.0, w, TRACK_H]
}

fn expanded_bar_rect(share: f64) -> [f32; 4] {
    let w = (EXPANDED_TRACK_W * share.clamp(0.0, 1.0) as f32).max(MIN_BAR);
    [0.0, 0.0, w, EXPANDED_TRACK_H]
}

fn percent(share: f64) -> String {
    format!("{:.0}%", share.clamp(0.0, 1.0) * 100.0)
}

/// The beam's state: a card per voice, who speaks now, and who has been
/// quiet for a while.
#[derive(Default)]
pub struct Beam {
    cards: Vec<Card>,
    /// The voice the speaking marker is on.
    speaking: Option<SpeakerId>,
    /// Live Labs sentiment stances per speaker (empty when disabled).
    stances: std::collections::HashMap<SpeakerId, attune_agents::SpeakerStance>,
    /// Live Labs meeting roles per speaker (empty when disabled).
    roles: std::collections::HashMap<SpeakerId, attune_agents::SpeakerRole>,
    /// The session no longer hears [`speaking`](Self::speaking): the marker
    /// goes at `until`, which the next poll sets.
    letting_go: Option<LettingGo>,
    quiet: Vec<(SpeakerId, u32)>,
}

struct LettingGo {
    until: Option<f64>,
}

impl Beam {
    /// Takes `snapshot`'s talk: sets each card's share, adds cards for new
    /// voices and drops those no passage has any more. The marker moves to
    /// the voice the session hears at once; when it hears nobody, the
    /// marker stays [`SPEAKING_HOLD`] longer ([`let_go`](Self::let_go)),
    /// unless the meeting stopped recording.
    pub fn update(&mut self, snapshot: &SessionSnapshot) {
        self.show(&snapshot.passages, recording_until(snapshot));
        match snapshot.speaking {
            Some(speaker) => {
                self.speaking = Some(speaker);
                self.letting_go = None;
            }
            None if snapshot.phase != Phase::Recording => {
                self.speaking = None;
                self.letting_go = None;
            }
            None => {
                if self.speaking.is_some() && self.letting_go.is_none() {
                    self.letting_go = Some(LettingGo { until: None });
                }
            }
        }
    }

    /// The marker goes [`SPEAKING_HOLD`] after the session stopped hearing
    /// its voice (`clock` in seconds, the frame clock). True when it went
    /// now, so the view runs without it. From `poll`.
    pub fn let_go(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let Some(letting_go) = &mut self.letting_go else {
            return false;
        };
        let until = *letting_go.until.get_or_insert(clock + SPEAKING_HOLD);
        if clock < until {
            tx.wake_after(Duration::from_secs_f64(until - clock));
            return false;
        }
        self.letting_go = None;
        self.speaking = None;
        true
    }

    /// Takes the talk in `passages` and, while a meeting records, `now`
    /// where it has got to.
    pub fn show(&mut self, passages: &[Passage], now: Option<StreamTime>) {
        let talk = talk(passages);
        self.quiet = now.map_or_else(Vec::new, |now| quiet(&talk, now));
        let mut cards = Vec::with_capacity(talk.len());
        for t in &talk {
            let card = match self.cards.iter().position(|c| c.speaker == t.speaker) {
                Some(at) => self.cards.swap_remove(at),
                None => Card::new(t.speaker),
            };
            card.show(t.share);
            cards.push(card);
        }
        self.cards = cards;
    }

    /// The voices on the beam, in order.
    pub fn speakers(&self) -> Vec<SpeakerId> {
        self.cards.iter().map(|c| c.speaker).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// Updates per-speaker live sentiment stances and meeting roles from Labs.
    pub fn set_sentiment(
        &mut self,
        stances: std::collections::HashMap<SpeakerId, attune_agents::SpeakerStance>,
        roles: std::collections::HashMap<SpeakerId, attune_agents::SpeakerRole>,
    ) {
        self.stances = stances;
        self.roles = roles;
    }

    /// The beam with each voice's name and talk (minutes) from `about`,
    /// each card keyed `beam-<n>` and passed through `wrap`, which opens the
    /// voice's menu from it; `after` follows the cards (the name prompt).
    ///
    /// A new voice's card grows in, and cards glide to their new places
    /// when the order or the layout changes. `fold` is a merge on its way
    /// (from, into): when the merged voice's card goes, it folds into the
    /// other's.
    pub fn view_with(
        &self,
        p: Paint,
        about: impl Fn(SpeakerId) -> (String, Option<String>, Option<u8>),
        wrap: impl FnMut(SpeakerId, El) -> El,
        after: Option<El>,
        fold: Option<(SpeakerId, SpeakerId)>,
        wrap_rows: bool,
    ) -> El {
        self.view_with_bio(
            p, about, wrap, after, fold, wrap_rows, None, None, false, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn view_with_bio(
        &self,
        p: Paint,
        about: impl Fn(SpeakerId) -> (String, Option<String>, Option<u8>),
        mut wrap: impl FnMut(SpeakerId, El) -> El,
        after: Option<El>,
        fold: Option<(SpeakerId, SpeakerId)>,
        wrap_rows: bool,
        you_bio: Option<attune_core::biometrics::LiveBiometrics>,
        you_coach: Option<(
            attune_core::transcript::MeetingId,
            attune_core::coach::CoachCue,
        )>,
        heart_beat: bool,
        skip_speaker: Option<SpeakerId>,
    ) -> El {
        let mut cards = row()
            .key("beam-cards")
            .gap(CARD_GAP)
            .px(12.0)
            .py(9.0)
            .center_y()
            .motion(motion::GLIDE);
        if wrap_rows {
            cards = cards.w_full().flex_wrap();
        }
        let place = |speaker: SpeakerId| self.cards.iter().position(|c| c.speaker == speaker);
        for card in &self.cards {
            if skip_speaker == Some(card.speaker) {
                continue;
            }
            let (name, talk, confidence) = about(card.speaker);
            let is_you = card.speaker == SpeakerId::YOU || name.trim().eq_ignore_ascii_case("you");
            let bio = is_you.then(|| you_bio.clone()).flatten();
            let coach = is_you.then(|| you_coach.clone()).flatten();
            let pitch = CARD_GAP
                + if talk.is_some() {
                    CARD_W + TALK_W
                } else {
                    CARD_W
                };
            // How far along the beam the card it merges into will be once
            // this one has gone and the cards after it have closed up.
            let into = fold
                .filter(|(from, _)| *from == card.speaker)
                .and_then(|(from, into)| Some((place(from)?, place(into)?)))
                .map(|(from, into)| {
                    let after = if into > from { 1.0 } else { 0.0 };
                    (into as f32 - from as f32 - after) * pitch
                });
            let built = self.card(
                card,
                name,
                talk,
                confidence,
                bio.as_ref(),
                coach.as_ref(),
                heart_beat,
                p,
            );
            // On the menu's trigger, the element that mounts and goes.
            cards = cards.child(wrap(card.speaker, built).transition(p.card_transition(into)));
        }
        let beam = el()
            .key(super::keys::BEAM)
            .role("list")
            .label("Speakers")
            .w_full();
        if wrap_rows {
            beam.max_h(MAX_BEAM_H)
                .scroll(rune::ScrollSpec {
                    stick_bottom: false,
                })
                .child(cards.children(after))
        } else {
            beam.scroll_x().child(cards.children(after))
        }
    }

    /// Each voice's talk, as minutes: "12 min", "<1 min".
    pub fn minutes(&self, passages: &[Passage]) -> Vec<(SpeakerId, String)> {
        talk(passages)
            .into_iter()
            .map(|t| {
                let minutes = (t.seconds / 60.0).round();
                let said = if minutes < 1.0 {
                    "<1 min".to_string()
                } else {
                    format!("{minutes:.0} min")
                };
                (t.speaker, said)
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn card(
        &self,
        card: &Card,
        name: String,
        talk: Option<String>,
        confidence: Option<u8>,
        bio: Option<&attune_core::biometrics::LiveBiometrics>,
        coach: Option<&(
            attune_core::transcript::MeetingId,
            attune_core::coach::CoachCue,
        )>,
        heart_beat: bool,
        p: Paint,
    ) -> El {
        let c = &p.k.c;
        let speaker = card.speaker;
        let color = p.speaker(Some(speaker));
        let speaking = self.speaking == Some(speaker);
        let n = speaker.0;
        let mut name_el = text(name.clone())
            .key(format!("beam-name-{n}"))
            .font(p.k.ty.ui_medium)
            .color(p.strong())
            .truncate()
            .shrink();
        if let Some(pct) = confidence {
            name_el = name_el.help(format!("Automatically named ({pct}% confidence)"));
        }
        // Keyed by the name, so a new name cross-fades with the old.
        let mut title = row().gap(6.0).center_y().child(
            row()
                .key(format!("name-{name}"))
                .min_w(0.0)
                .shrink()
                .transition(p.swap_transition())
                .child(name_el),
        );
        let quiet = self.quiet_for(speaker);
        if speaking {
            title = title.child(
                text("speaking")
                    .key(format!("beam-speaking-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(color),
            );
        } else if let Some(minutes) = quiet {
            title = title.child(
                text(format!("quiet {minutes} min"))
                    .key(format!("beam-quiet-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(p.paused()),
            );
        } else if let Some(stance) = self.stances.get(&speaker) {
            let tone = match stance.stance {
                attune_agents::Stance::Supportive => p.k.c.success.fg,
                attune_agents::Stance::Curious => p.accent(),
                attune_agents::Stance::Uncertain | attune_agents::Stance::Skeptical => p.paused(),
                attune_agents::Stance::Concerned | attune_agents::Stance::Frustrated => {
                    p.k.c.danger.fg
                }
            };
            title = title.child(
                text(stance.stance.label().to_lowercase())
                    .key(format!("beam-stance-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(tone)
                    .help(stance.snippet.clone()),
            );
        }
        if let Some(bio) = bio {
            title = title.child(hr_badge(bio, true, heart_beat, p));
        }
        if let Some((meeting, cue)) = coach {
            title = title.child(coach_badge(*meeting, cue, p));
        }
        // Direct live rect without a continuous spring: talk-share updates
        // paint a single frame instead of spinning Metal at 120 Hz.
        let fill = el().live_rect(&card.bar);
        let bar = el()
            .key(format!("beam-bar-{n}"))
            .size(TRACK_W, TRACK_H)
            .radius(TRACK_H / 2.0)
            .fill(c.layer_02)
            .a11y_hidden()
            .child(
                fill.key(format!("beam-fill-{n}"))
                    .absolute(0.0, 0.0)
                    .size(TRACK_W, TRACK_H)
                    .radius(TRACK_H / 2.0)
                    .fill(color),
            );
        let mut share = row().gap(6.0).center_y().child(bar).child(
            text(percent(0.0))
                .key(format!("beam-share-{n}"))
                .font(p.tabular(p.k.ty.small))
                .color(p.muted())
                .w(PERCENT_W)
                .live_text(&card.percent),
        );
        // A saved meeting's talk time, after its share ("N min of talk").
        if let Some(talk) = &talk {
            share = share.child(
                text(talk.clone())
                    .key(format!("beam-talk-{n}"))
                    .font(p.tabular(p.k.ty.small))
                    .color(p.faint()),
            );
        }
        let avatar = self.avatar(speaker, &name, AVATAR, p);
        let (border_w, border) = self.border(speaker, p);
        let card_el = row()
            .key(format!("beam-{n}"))
            .role("listitem")
            .label(name)
            .a11y_value(self.status(speaker))
            .w(if talk.is_some() {
                CARD_W + TALK_W
            } else {
                CARD_W
            })
            .px(9.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(border_w, border)
            .child(avatar)
            .child(
                col()
                    .gap(4.0)
                    .min_w(0.0)
                    .grow(1.0)
                    .child(title)
                    .child(share),
            );
        p.card_subtle(card_el)
    }

    /// Expanded live dashboard card: avatar, name, share + talk time, always-on
    /// signals (speaking/quiet/monologue, stance with shift arrow, triggered
    /// alert), 1-line context (open loop, stance snippet, or last point), and a
    /// thin 3 px progress bar along the bottom edge.
    #[allow(clippy::too_many_arguments)]
    fn expanded_card(
        &self,
        card: &Card,
        name: String,
        confidence: Option<u8>,
        info: &LiveSpeakerInfo,
        open_questions: Option<SpeakerId>,
        p: Paint,
        layer: &mut Vec<El>,
    ) -> El {
        let c = &p.k.c;
        let speaker = card.speaker;
        let color = p.speaker(Some(speaker));
        let speaking = self.speaking == Some(speaker);
        let n = speaker.0;

        let mut name_el = text(name.clone())
            .key(format!("beam-name-{n}"))
            .font(p.k.ty.ui_medium)
            .color(p.strong())
            .truncate()
            .shrink();
        if let Some(pct) = confidence {
            name_el = name_el.help(format!("Automatically named ({pct}% confidence)"));
        }
        let mut metrics = row().gap(4.0).center_y().child(
            text(percent(0.0))
                .key(format!("beam-share-{n}"))
                .font(p.tabular(p.k.ty.small))
                .color(p.muted())
                .w(PERCENT_W)
                .align(rune::Align::End)
                .live_text(&card.percent),
        );
        if let Some(talk_time) = &info.talk_time {
            metrics = metrics.child(
                text(format!("· {talk_time}"))
                    .key(format!("beam-talk-{n}"))
                    .font(p.tabular(p.k.ty.small))
                    .color(p.faint()),
            );
        }
        let header = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(self.avatar(speaker, &name, 26.0, p))
            .child(
                row()
                    .key(format!("name-{name}"))
                    .min_w(0.0)
                    .grow(1.0)
                    .shrink()
                    .transition(p.swap_transition())
                    .child(name_el),
            )
            .child(metrics);

        // Signals row: speaking/quiet/monologue + role + stance (+ 5-dot trend) + alert.
        let mut signals = row().w_full().gap(6.0).center_y().flex_wrap();
        let mut has_signals = false;
        let quiet = self.quiet_for(speaker);
        if speaking {
            has_signals = true;
            signals = signals.child(
                text("speaking")
                    .key(format!("beam-speaking-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(color),
            );
        } else if let Some(minutes) = quiet {
            has_signals = true;
            signals = signals.child(
                text(format!("quiet {minutes} min"))
                    .key(format!("beam-quiet-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(p.paused()),
            );
        }
        if let Some(mins) = info.monologue_mins {
            has_signals = true;
            signals = signals.child(
                text(format!("{mins}m streak"))
                    .key(format!("beam-monologue-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(p.paused()),
            );
        }
        if let Some(bio) = &info.biometrics {
            has_signals = true;
            signals = signals.child(hr_badge(bio, false, info.heart_beat, p));
        }
        if let Some(role) = self.roles.get(&speaker) {
            has_signals = true;
            signals = signals.child(
                el().px(6.0)
                    .py(1.5)
                    .radius(p.k.radius.sm)
                    .fill(c.layer_02)
                    .child(
                        text(role.label().to_lowercase())
                            .key(format!("beam-role-{n}"))
                            .font(p.k.ty.small_medium)
                            .color(p.muted())
                            .help(format!("Meeting role: {}", role.label())),
                    ),
            );
        }
        let stance = self.stances.get(&speaker);
        if let Some(stance) = stance {
            has_signals = true;
            let tone = stance_color(stance.stance, p);
            let label = stance.stance.label().to_lowercase();
            let tip = if stance.history.len() >= 2 {
                let trail = stance
                    .history
                    .iter()
                    .map(|s| s.label().to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" \u{2192} ");
                if stance.snippet.is_empty() {
                    format!("Trend: {trail}")
                } else {
                    format!("Trend: {trail}\n{}", stance.snippet)
                }
            } else {
                stance.snippet.clone()
            };
            let mut pill_content = row().gap(5.0).center_y().child(
                text(label)
                    .key(format!("beam-stance-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(tone)
                    .help(tip.clone()),
            );
            if stance.history.len() >= 2 {
                let mut dots = row()
                    .key(format!("beam-stance-trend-{n}"))
                    .gap(2.5)
                    .center_y()
                    .help(tip);
                for &past in &stance.history {
                    dots = dots.child(
                        el().size(5.0, 5.0)
                            .radius(2.5)
                            .fill(stance_color(past, p))
                            .a11y_hidden(),
                    );
                }
                pill_content = pill_content.child(dots);
            }
            signals = signals.child(
                el().px(6.0)
                    .py(1.5)
                    .radius(p.k.radius.sm)
                    .fill(c.layer_02)
                    .child(pill_content),
            );
        }
        if let Some(alert) = &info.alert {
            has_signals = true;
            signals = signals.child(
                el().px(6.0)
                    .py(1.5)
                    .radius(p.k.radius.sm)
                    .fill(c.layer_02)
                    .child(
                        text(alert.clone())
                            .key(format!("beam-alert-{n}"))
                            .font(p.k.ty.small_medium)
                            .color(p.accent())
                            .truncate(),
                    ),
            );
        }

        // Actionable detail: only structured open loops tied to this speaker
        // (never raw transcript or stance passage fragments — stance.snippet
        // stays on the stance pill's hover tooltip).
        let detail_line = info.loop_line.as_deref().filter(|s| !s.trim().is_empty());

        // Subtle metadata line: recency ("3m ago", 2-7m) and clickable questions popover.
        let recency = (!speaking && quiet.is_none())
            .then_some(info.last_spoke_mins)
            .flatten()
            .map(|mins| format!("{mins}m ago"));
        let has_questions = info.questions > 0;

        let fill = el().live_rect(&card.expanded_bar);
        let bar = el()
            .key(format!("beam-bar-{n}"))
            .size(EXPANDED_TRACK_W, EXPANDED_TRACK_H)
            .radius(EXPANDED_TRACK_H / 2.0)
            .fill(c.layer_02)
            .a11y_hidden()
            .child(
                fill.key(format!("beam-fill-{n}"))
                    .absolute(0.0, 0.0)
                    .size(EXPANDED_TRACK_W, EXPANDED_TRACK_H)
                    .radius(EXPANDED_TRACK_H / 2.0)
                    .fill(color),
            );

        let (border_w, border) = self.border(speaker, p);
        let mut body = col()
            .key(format!("beam-{n}"))
            .role("listitem")
            .label(name)
            .a11y_value(self.status(speaker))
            .w(EXPANDED_W)
            .min_h(80.0)
            .px(12.0)
            .py(10.0)
            .gap(6.0)
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(border_w, border)
            .child(header);
        if has_signals {
            body = body.child(signals);
        }
        if let Some((meeting, cue)) = &info.coach_cue {
            body = body.child(coach_badge(*meeting, cue, p));
        }
        if let Some(line) = detail_line {
            body = body.child(
                text(line.to_string())
                    .key(format!("beam-context-{n}"))
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .wrap()
                    .max_lines(2),
            );
        }
        body = body.child(el().grow(1.0));
        if recency.is_some() || has_questions {
            let mut meta_row = row().key(format!("beam-meta-{n}")).gap(5.0).center_y();
            if let Some(rec) = recency {
                meta_row = meta_row.child(text(rec).font(p.k.ty.small).color(p.faint()));
                if has_questions {
                    meta_row = meta_row.child(text("·").font(p.k.ty.small).color(p.faint()));
                }
            }
            if has_questions {
                meta_row = meta_row.child(questions_popover(
                    speaker,
                    info.questions,
                    &info.question_items,
                    open_questions == Some(speaker),
                    p,
                    layer,
                ));
            }
            body = body.child(meta_row);
        }
        body = body.child(bar);
        p.card_subtle(body)
    }

    /// Expanded live dashboard layout: optional full-width "You" cockpit bar
    /// pinned across the top above the wrapping participant grid, with the
    /// expand/collapse toggle at the top right.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn view_expanded(
        &self,
        p: Paint,
        about: impl Fn(SpeakerId) -> (String, Option<u8>, LiveSpeakerInfo),
        mut wrap: impl FnMut(SpeakerId, El, &mut Vec<El>) -> El,
        after: Option<El>,
        fold: Option<(SpeakerId, SpeakerId)>,
        toggle: Option<El>,
        pinned_you: Option<(Option<SpeakerId>, El)>,
        open_questions: Option<SpeakerId>,
        layer: &mut Vec<El>,
    ) -> El {
        let skip_speaker = pinned_you.as_ref().and_then(|(id, _)| *id);
        let mut cards = row()
            .key("beam-cards")
            .w_full()
            .flex_wrap()
            .gap(CARD_GAP)
            .px(12.0)
            .py(9.0)
            .items_start();
        let place = |speaker: SpeakerId| self.cards.iter().position(|c| c.speaker == speaker);
        for card in &self.cards {
            if skip_speaker == Some(card.speaker) {
                continue;
            }
            let (name, confidence, info) = about(card.speaker);
            let pitch = CARD_GAP + EXPANDED_W;
            let into = fold
                .filter(|(from, _)| *from == card.speaker)
                .and_then(|(from, into)| Some((place(from)?, place(into)?)))
                .map(|(from, into)| {
                    let after = if into > from { 1.0 } else { 0.0 };
                    (into as f32 - from as f32 - after) * pitch
                });
            let built = self.expanded_card(card, name, confidence, &info, open_questions, p, layer);
            cards =
                cards.child(wrap(card.speaker, built, layer).transition(p.card_transition(into)));
        }
        let list = el()
            .key(super::keys::BEAM)
            .role("list")
            .label("Speakers")
            .min_w(0.0)
            .max_h(MAX_EXPANDED_BEAM_H)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .child(cards.children(after));
        if let Some((_, you_bar)) = pinned_you {
            let mut top = row()
                .w_full()
                .px(12.0)
                .pt(9.0)
                .gap(8.0)
                .center_y()
                .child(el().grow(1.0).min_w(0.0).child(you_bar));
            if let Some(btn) = toggle {
                top = top.child(btn);
            }
            return col().w_full().child(top).child(list.w_full());
        }
        let mut bar = row().w_full().items_start().child(list.grow(1.0));
        if let Some(btn) = toggle {
            bar = bar.child(el().pt(9.0).pr(10.0).child(btn));
        }
        bar
    }

    /// Stationary full-width "You" cockpit bar pinned across the top of the
    /// expanded live dashboard, giving You Coach cues, biometrics, and
    /// questions generous horizontal room.
    fn you_expanded_card(
        &self,
        card: Option<&Card>,
        name: String,
        info: &LiveSpeakerInfo,
        open_questions: Option<SpeakerId>,
        p: Paint,
        layer: &mut Vec<El>,
    ) -> El {
        let c = &p.k.c;
        let speaker = card.map_or(SpeakerId::YOU, |c| c.speaker);
        let color = p.speaker(Some(speaker));
        let speaking = self.speaking == Some(speaker);
        let n = speaker.0;

        let share_text = match card {
            Some(card) => text(percent(0.0))
                .key(format!("beam-share-{n}"))
                .font(p.tabular(p.k.ty.small))
                .color(p.muted())
                .w(PERCENT_W)
                .align(rune::Align::End)
                .live_text(&card.percent),
            None => text("0%")
                .key(format!("beam-share-{n}"))
                .font(p.tabular(p.k.ty.small))
                .color(p.muted())
                .w(PERCENT_W)
                .align(rune::Align::End),
        };
        let mut metrics = row().gap(4.0).center_y().child(share_text);
        if let Some(talk_time) = &info.talk_time {
            metrics = metrics.child(
                text(format!("· {talk_time}"))
                    .key(format!("beam-talk-{n}"))
                    .font(p.tabular(p.k.ty.small))
                    .color(p.faint()),
            );
        }
        let bar = {
            let mut track = el()
                .key(format!("beam-bar-{n}"))
                .size(TRACK_W, TRACK_H)
                .radius(TRACK_H / 2.0)
                .fill(c.layer_02)
                .a11y_hidden();
            if let Some(card) = card {
                track = track.child(
                    el().live_rect(&card.bar)
                        .key(format!("beam-fill-{n}"))
                        .absolute(0.0, 0.0)
                        .size(TRACK_W, TRACK_H)
                        .radius(TRACK_H / 2.0)
                        .fill(color),
                );
            }
            track
        };
        let identity = row()
            .gap(8.0)
            .center_y()
            .shrink()
            .child(self.avatar(speaker, &name, 26.0, p))
            .child(
                col()
                    .gap(3.0)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(name.clone())
                                    .key(format!("beam-name-{n}"))
                                    .font(p.k.ty.ui_medium)
                                    .color(p.strong()),
                            )
                            .child(metrics),
                    )
                    .child(bar),
            );

        let mut content = row()
            .w_full()
            .gap(12.0)
            .center_y()
            .flex_wrap()
            .child(identity);

        let mut signals = row().gap(6.0).center_y().flex_wrap();
        let mut has_signals = false;
        if speaking {
            has_signals = true;
            signals = signals.child(
                text("speaking")
                    .key(format!("beam-speaking-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(color),
            );
        }
        if let Some(mins) = info.monologue_mins {
            has_signals = true;
            signals = signals.child(
                text(format!("{mins}m streak"))
                    .key(format!("beam-monologue-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(p.paused()),
            );
        }
        if let Some(bio) = &info.biometrics {
            has_signals = true;
            signals = signals.child(hr_badge(bio, false, info.heart_beat, p));
        }
        if info.questions > 0 {
            has_signals = true;
            signals = signals.child(row().key(format!("beam-meta-{n}")).center_y().child(
                questions_popover(
                    speaker,
                    info.questions,
                    &info.question_items,
                    open_questions == Some(speaker),
                    p,
                    layer,
                ),
            ));
        }
        if has_signals {
            content = content.child(signals);
        }
        if let Some((meeting, cue)) = &info.coach_cue {
            content = content.child(
                el().grow(1.0)
                    .min_w(180.0)
                    .child(coach_banner(*meeting, cue, p)),
            );
        }

        let (border_w, border) = self.border(speaker, p);
        let key = if card.is_some() {
            format!("beam-{n}")
        } else {
            "beam-you".to_string()
        };
        let body = col()
            .key(key)
            .role("listitem")
            .label(name)
            .a11y_value(self.status(speaker))
            .w_full()
            .px(12.0)
            .py(8.0)
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(border_w, border)
            .child(content);
        p.card_subtle(body)
    }

    /// Stationary compact "You" chip for collapsed live mode.
    fn you_compact_card(
        &self,
        card: Option<&Card>,
        name: String,
        bio: Option<&attune_core::biometrics::LiveBiometrics>,
        coach: Option<&(
            attune_core::transcript::MeetingId,
            attune_core::coach::CoachCue,
        )>,
        heart_beat: bool,
        p: Paint,
    ) -> El {
        if let Some(card) = card {
            return self.card(card, name, None, None, bio, coach, heart_beat, p);
        }
        let speaker = SpeakerId::YOU;
        let n = speaker.0;
        let mut title = row().gap(6.0).center_y().child(
            text(name.clone())
                .key(format!("beam-name-{n}"))
                .font(p.k.ty.ui_medium)
                .color(p.strong())
                .truncate()
                .shrink(),
        );
        if let Some(bio) = bio {
            title = title.child(hr_badge(bio, true, heart_beat, p));
        }
        if let Some((meeting, cue)) = coach {
            title = title.child(coach_badge(*meeting, cue, p));
        }
        let share = row()
            .gap(6.0)
            .center_y()
            .child(
                el().key(format!("beam-bar-{n}"))
                    .size(TRACK_W, TRACK_H)
                    .radius(TRACK_H / 2.0)
                    .fill(p.k.c.layer_02)
                    .a11y_hidden(),
            )
            .child(
                text("0%")
                    .key(format!("beam-share-{n}"))
                    .font(p.tabular(p.k.ty.small))
                    .color(p.muted())
                    .w(PERCENT_W),
            );
        let (border_w, border) = self.border(speaker, p);
        p.card_subtle(
            row()
                .key(format!("beam-{n}"))
                .role("listitem")
                .label(name)
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .center_y()
                .radius(p.k.radius.md)
                .fill(p.card_fill())
                .border(border_w, border)
                .child(self.avatar(speaker, "You", AVATAR, p))
                .child(col().gap(3.0).child(title).child(share)),
        )
    }

    fn quiet_for(&self, speaker: SpeakerId) -> Option<u32> {
        self.quiet
            .iter()
            .find(|(s, _)| *s == speaker)
            .map(|&(_, minutes)| minutes)
    }

    /// What a screen reader hears after the name.
    fn status(&self, speaker: SpeakerId) -> String {
        if self.speaking == Some(speaker) {
            "Speaking".into()
        } else if let Some(minutes) = self.quiet_for(speaker) {
            format!("Quiet for {minutes} min")
        } else {
            String::new()
        }
    }

    /// The voice speaking now has its colour around the card; everyone
    /// else a hairline.
    fn border(&self, speaker: SpeakerId, p: Paint) -> (f32, rune::Color) {
        if self.speaking == Some(speaker) {
            (1.5, p.speaker(Some(speaker)))
        } else {
            (p.hair, p.k.c.border_weak)
        }
    }

    /// The voice's initials in its colour (a person for "You", not the
    /// initials "YO"), ringed in the paused colour while it is quiet.
    fn avatar(&self, speaker: SpeakerId, name: &str, size: f32, p: Paint) -> El {
        let c = &p.k.c;
        let n = speaker.0;
        let face = if speaker == SpeakerId::YOU {
            icon(&icons::PERSON, AVATAR_ICON)
                .key(format!("beam-you-{n}"))
                .color(c.bg_base)
        } else {
            text(initials(name))
                .font(p.k.ty.small_medium)
                .color(c.bg_base)
        };
        let avatar = row()
            .key(format!("beam-avatar-{n}"))
            .size(size, size)
            .radius(size / 2.0)
            .fill(p.speaker(Some(speaker)))
            .center()
            .a11y_hidden()
            .child(face);
        if self.quiet_for(speaker).is_some() {
            avatar.border(2.0, p.paused())
        } else {
            avatar
        }
    }
}

/// The voices a card's menu offers to rename and merge, as the page shows
/// them.
pub(super) struct Voices<'a> {
    /// Every voice that speaks, in the order it first does.
    pub voices: &'a [SpeakerId],
    pub name: &'a dyn Fn(SpeakerId) -> String,
    /// The person gave it a name.
    pub named: &'a dyn Fn(SpeakerId) -> bool,
    /// Why the voices cannot be changed now, if they cannot.
    pub locked: Option<&'static str>,
}

/// The voice's card as the trigger of its menu: rename, reset, merge into
/// another voice. The menu is `voice-<n>`.
pub(super) fn voice_menu(
    ui: &Ui,
    voices: &Voices,
    voice: SpeakerId,
    card: El,
    p: Paint,
    layer: &mut Vec<El>,
) -> El {
    let c = &p.k.c;
    let editable = voices.locked.is_none();
    let card = card
        .role("button")
        .description("Rename or merge")
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .on_press(move |ui: &mut Ui| ui.toggle_menu(Menu::Voice(voice)))
        .pressable();
    let mut rename = MenuItem::new("Rename…")
        .disabled(!editable)
        .on_select(move |ui: &mut Ui| ui.start_rename(voice));
    if let Some(why) = voices.locked {
        rename = rename.description(why);
    }
    let mut menu = KitMenu::new(format!("voice-{}", voice.0))
        .gutter(4.0)
        .min_width(200.0)
        .open(ui.menu == Some(Menu::Voice(voice)))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(rename)
        .item(
            MenuItem::new("Reset name")
                .disabled(!editable || !(voices.named)(voice))
                .on_select(move |ui: &mut Ui| {
                    ui.edit(SpeakerEdit::Rename {
                        speaker: voice,
                        name: String::new(),
                    })
                }),
        );
    let others: Vec<SpeakerId> = voices
        .voices
        .iter()
        .copied()
        .filter(|&v| v != voice)
        .collect();
    if !others.is_empty() {
        menu = menu.separator().group_label("Merge into");
        for into in others {
            menu = menu.item(
                MenuItem::new((voices.name)(into))
                    .lead(
                        el().size(8.0, 8.0)
                            .radius(4.0)
                            .fill(p.speaker(Some(into)))
                            .a11y_hidden(),
                    )
                    .disabled(!editable)
                    .on_select(move |ui: &mut Ui| {
                        ui.edit(SpeakerEdit::Merge { from: voice, into })
                    }),
            );
        }
    }
    menu.trigger(card)
        .build_moving(Placement::BottomStart, p, layer)
}

/// The name field with Save and Cancel, in the card's place: Return saves,
/// Escape cancels.
pub(super) fn rename_field(ui: &Ui, p: Paint) -> El {
    row()
        .key("rename")
        .gap(6.0)
        .center_y()
        .child(
            TextInput::new(&ui.rename)
                .label("Speaker name")
                .placeholder("Name")
                .width(Some(180.0))
                .on_edit(|ui: &mut Ui| &mut ui.rename)
                .on_submit(|ui: &mut Ui, _| ui.finish_rename())
                .on_key(|ui: &mut Ui, event, _| {
                    let escape = event.key == Key::Escape;
                    if escape {
                        ui.cancel_rename();
                    }
                    escape
                })
                .build(p.k)
                .key(keys::RENAME_FIELD),
        )
        .child(
            Button::new("Save")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.finish_rename())
                .build(p.k)
                .pressable()
                .key(keys::RENAME_SAVE),
        )
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.cancel_rename())
                .build(p.k)
                .pressable()
                .key(keys::RENAME_CANCEL),
        )
}

/// Finds which speaker in the beam represents "You" (`SpeakerId::YOU` or a
/// speaker explicitly named "You").
fn you_voice(ui: &Ui) -> Option<SpeakerId> {
    let voices = ui.beam.speakers();
    if voices.contains(&SpeakerId::YOU) {
        return Some(SpeakerId::YOU);
    }
    voices.into_iter().find(|&v| {
        ui.snapshot
            .speaker_name(Some(v))
            .trim()
            .eq_ignore_ascii_case("you")
    })
}

/// Whether the live beam should pin a stationary "You" cockpit card on the
/// left (from 00:00 on calls, or whenever "You" / Biometrics is present live).
pub(super) fn shows_pinned_you(ui: &Ui) -> bool {
    let is_live = matches!(ui.snapshot.phase, Phase::Recording | Phase::Paused);
    if !is_live {
        return false;
    }
    you_voice(ui).is_some()
        || ui.capture() == Some(attune_audio::SystemAudio::AllApps)
        || ui.current_biometrics().is_some()
}

/// The live meeting's beam: its voices by the names given them, each card
/// opening its menu while the session takes edits, then the name prompt.
pub(super) fn live(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let snapshot = &ui.snapshot;
    let voices = ui.beam.speakers();
    let name = |voice: SpeakerId| snapshot.speaker_name(Some(voice));
    let named = |voice: SpeakerId| snapshot.speaker_names.contains_key(&voice);
    let locked = (!takes_edits(&snapshot.phase)).then_some("While the meeting records");
    let menu = Voices {
        voices: &voices,
        name: &name,
        named: &named,
        locked,
    };
    let unnamed: Vec<SpeakerId> = voices
        .iter()
        .copied()
        .filter(|&v| v != SpeakerId::YOU && !named(v))
        .collect();
    let prompt =
        (locked.is_none() && !unnamed.is_empty() && ui.name_prompt_dismissed != snapshot.meeting)
            .then(|| name_prompt(&unnamed, p));
    let balance = talk_balance_nudge(ui, p);
    let pinned_you_active = shows_pinned_you(ui);
    let you_id = you_voice(ui);
    let has_you_card = pinned_you_active || you_id.is_some();
    let bio = (!has_you_card).then(|| biometrics_pill(ui, p)).flatten();
    let coach = (!has_you_card).then(|| coach_cue_pill(ui, p)).flatten();
    let mut extras = Vec::new();
    if let Some(el) = prompt {
        extras.push(el);
    }
    if let Some(el) = balance {
        extras.push(el);
    }
    if let Some(el) = bio {
        extras.push(el);
    }
    if let Some(el) = coach {
        extras.push(el);
    }
    let after = if extras.is_empty() {
        None
    } else if extras.len() == 1 {
        extras.into_iter().next()
    } else {
        Some(row().gap(8.0).center_y().children(extras))
    };
    let is_live = matches!(snapshot.phase, Phase::Recording | Phase::Paused);
    let expanded = is_live && ui.beam_expanded;
    let toggle = is_live.then(|| {
        let (icon_ref, tip) = if expanded {
            (&rune_kit::glyphs::CHEVRON_UP, "Compact speaker strip")
        } else {
            (
                &rune_kit::glyphs::CHEVRON_DOWN,
                "Expanded speaker dashboard",
            )
        };
        IconButton::new(icon_ref)
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label(tip)
            .on_press(|ui: &mut Ui| ui.toggle_beam_layout())
            .build(p.k)
            .help(tip)
            .pressable()
            .key(keys::BEAM_LAYOUT_TOGGLE)
    });

    let live_bio = ui.current_biometrics();
    let live_coach = takes_edits(&snapshot.phase)
        .then(|| Some((snapshot.meeting?, ui.live_coach_cue()?.clone())))
        .flatten();
    let beat = ui.heart_beat_on && !p.reduced;

    if expanded {
        let open_questions = match ui.menu {
            Some(Menu::Questions(v)) => Some(v),
            _ => None,
        };
        let mut live_info = collect_live_speaker_info(ui);
        let pinned_you = if pinned_you_active {
            let mut info = you_id
                .and_then(|v| live_info.get(&v).cloned())
                .unwrap_or_default();
            if let Some(bio) = &live_bio {
                info.biometrics = Some(bio.clone());
                info.heart_beat = beat;
            }
            if let Some(cue) = &live_coach {
                info.coach_cue = Some(cue.clone());
            }
            let card_ref = you_id.and_then(|v| ui.beam.cards.iter().find(|c| c.speaker == v));
            let label = you_id.map_or_else(|| "You".to_string(), name);
            let built = ui
                .beam
                .you_expanded_card(card_ref, label, &info, open_questions, p, layer);
            let wrapped = match you_id {
                Some(v) if ui.renaming == Some((Page::Live, v)) => rename_field(ui, p),
                Some(v) => voice_menu(ui, &menu, v, built, p, layer).w_full(),
                None => built,
            };
            Some((you_id, wrapped))
        } else {
            if live_bio.is_some() || live_coach.is_some() {
                for &v in &voices {
                    if v == SpeakerId::YOU || name(v).trim().eq_ignore_ascii_case("you") {
                        let entry = live_info.entry(v).or_default();
                        if let Some(bio) = &live_bio {
                            entry.biometrics = Some(bio.clone());
                            entry.heart_beat = beat;
                        }
                        if let Some(cue) = &live_coach {
                            entry.coach_cue = Some(cue.clone());
                        }
                    }
                }
            }
            None
        };
        return ui.beam.view_expanded(
            p,
            |voice| {
                (
                    name(voice),
                    snapshot.speaker_name_confidence.get(&voice).copied(),
                    live_info.get(&voice).cloned().unwrap_or_default(),
                )
            },
            |voice, card, layer| {
                if ui.renaming == Some((Page::Live, voice)) {
                    rename_field(ui, p)
                } else {
                    voice_menu(ui, &menu, voice, card, p, layer)
                }
            },
            after,
            ui.folding,
            toggle,
            pinned_you,
            open_questions,
            layer,
        );
    }

    let compact = ui.beam.view_with_bio(
        p,
        |voice| {
            (
                name(voice),
                None,
                snapshot.speaker_name_confidence.get(&voice).copied(),
            )
        },
        |voice, card| {
            if ui.renaming == Some((Page::Live, voice)) {
                rename_field(ui, p)
            } else {
                voice_menu(ui, &menu, voice, card, p, layer)
            }
        },
        after,
        ui.folding,
        true,
        if pinned_you_active {
            None
        } else {
            live_bio.clone()
        },
        if pinned_you_active {
            None
        } else {
            live_coach.clone()
        },
        beat,
        if pinned_you_active { you_id } else { None },
    );
    let mut bar = row().w_full().items_start();
    if pinned_you_active {
        let card_ref = you_id.and_then(|v| ui.beam.cards.iter().find(|c| c.speaker == v));
        let label = you_id.map_or_else(|| "You".to_string(), name);
        let built = ui.beam.you_compact_card(
            card_ref,
            label,
            live_bio.as_ref(),
            live_coach.as_ref(),
            beat,
            p,
        );
        let wrapped = match you_id {
            Some(v) if ui.renaming == Some((Page::Live, v)) => rename_field(ui, p),
            Some(v) => voice_menu(ui, &menu, v, built, p, layer),
            None => built,
        };
        bar = bar
            .child(el().pl(12.0).py(9.0).shrink().child(wrapped))
            .child(
                el().w(p.hair)
                    .h(42.0)
                    .my(9.0)
                    .ml(10.0)
                    .fill(p.k.c.border_weak)
                    .a11y_hidden(),
            );
    }
    bar = bar.child(el().grow(1.0).min_w(0.0).child(compact));
    if let Some(btn) = toggle {
        bar = bar.child(el().pt(9.0).pr(10.0).child(btn));
    }
    bar
}

#[derive(Clone)]
struct QuestionItem {
    at: StreamTime,
    snippet: String,
}

/// Live per-speaker dashboard info derived purely from already-published
/// transcript, Live Map, and Alerts snapshots (zero extra model calls).
#[derive(Clone, Default)]
pub(super) struct LiveSpeakerInfo {
    talk_time: Option<String>,
    monologue_mins: Option<u32>,
    last_spoke_mins: Option<u32>,
    questions: u32,
    question_items: Vec<QuestionItem>,
    alert: Option<String>,
    loop_line: Option<String>,
    biometrics: Option<attune_core::biometrics::LiveBiometrics>,
    heart_beat: bool,
    coach_cue: Option<(
        attune_core::transcript::MeetingId,
        attune_core::coach::CoachCue,
    )>,
}

fn first_question_snippet(text: &str) -> String {
    let Some(q_idx) = text.find('?') else {
        return String::new();
    };
    let up_to_q = &text[..=q_idx];
    let start = up_to_q.rfind(['.', '!', '\n']).map_or(0, |i| i + 1);
    let trimmed = up_to_q[start..].trim();
    const MAX_CHARS: usize = 110;
    if trimmed.chars().count() > MAX_CHARS {
        let mut s: String = trimmed.chars().take(MAX_CHARS - 1).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    }
}

/// Clickable "N questions" pill with a steady Rune popover listing each
/// timestamped question; clicking a question jumps straight to that line
/// in the transcript.
fn questions_popover(
    speaker: SpeakerId,
    count: u32,
    items: &[QuestionItem],
    open: bool,
    p: Paint,
    layer: &mut Vec<El>,
) -> El {
    let c = &p.k.c;
    let n = speaker.0;
    let label = if count == 1 {
        "1 question".to_string()
    } else {
        format!("{count} questions")
    };
    let trigger = el()
        .key(format!("beam-questions-{n}"))
        .role("button")
        .label(label.clone())
        .px(5.0)
        .py(1.5)
        .radius(p.k.radius.sm)
        .fill(if open { c.layer_02 } else { c.layer_01 })
        .hover(c.hover)
        .press(c.pressed)
        .on_press(move |ui: &mut Ui| ui.toggle_menu(Menu::Questions(speaker)))
        .pressable()
        .child(text(label).font(p.k.ty.small_medium).color(if open {
            p.strong()
        } else {
            p.muted()
        }));
    let mut popover = Popover::new(format!("questions-{n}"))
        .trigger(trigger)
        .title("Questions")
        .placement(Placement::BottomStart)
        .gutter(4.0)
        .padding(8.0)
        .open(open)
        .on_close(|ui: &mut Ui| ui.menu = None);
    if open {
        let mut list = col().w(300.0).gap(4.0);
        for (idx, item) in items.iter().enumerate() {
            let at = item.at;
            let time = crate::style::row_time(at.as_secs_f64());
            list = list.child(
                row()
                    .key(format!("questions-{n}-item-{idx}"))
                    .role("button")
                    .label(format!("{time} {}", item.snippet))
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(8.0)
                    .items_start()
                    .radius(p.k.radius.sm)
                    .hover(c.hover)
                    .press(c.pressed)
                    .on_press(move |ui: &mut Ui, tx: &mut Tx| {
                        ui.menu = None;
                        ui.jump_to(at, tx);
                    })
                    .pressable()
                    .child(
                        text(time)
                            .font(p.tabular(p.k.ty.small_medium))
                            .color(p.accent())
                            .shrink(),
                    )
                    .child(
                        text(item.snippet.clone())
                            .font(p.k.ty.small)
                            .color(p.strong())
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap()
                            .max_lines(3),
                    ),
            );
        }
        popover = popover.child(list);
    }
    popover.build(p.k, layer)
}

fn stance_color(stance: attune_agents::Stance, p: Paint) -> rune::Color {
    match stance {
        attune_agents::Stance::Supportive => p.k.c.success.fg,
        attune_agents::Stance::Curious => p.accent(),
        attune_agents::Stance::Uncertain | attune_agents::Stance::Skeptical => p.paused(),
        attune_agents::Stance::Concerned | attune_agents::Stance::Frustrated => p.k.c.danger.fg,
    }
}

/// Per-speaker info for an expanded speaker dashboard on a saved meeting.
pub(super) fn collect_saved_speaker_info(
    meeting: &attune_core::meeting::SavedMeeting,
    passages: &[Passage],
) -> std::collections::HashMap<SpeakerId, LiveSpeakerInfo> {
    use std::collections::HashMap;
    let mut out: HashMap<SpeakerId, LiveSpeakerInfo> = HashMap::new();
    for t in talk(passages) {
        let mins = (t.seconds / 60.0).round() as u32;
        let label = if mins == 0 {
            "<1m".to_string()
        } else {
            format!("{mins}m")
        };
        out.entry(t.speaker).or_default().talk_time = Some(label);
    }
    for p in passages {
        if let Some(speaker) = p.speaker
            && p.text().contains('?')
        {
            let entry = out.entry(speaker).or_default();
            entry.questions += 1;
            let snippet = first_question_snippet(&p.text());
            if !snippet.is_empty() {
                if entry.question_items.len() >= 8 {
                    entry.question_items.remove(0);
                }
                entry.question_items.push(QuestionItem {
                    at: p.start,
                    snippet,
                });
            }
        }
    }
    if let Some(sentiment) = &meeting.sentiment {
        for arc in attune_core::sentiment::summarize(sentiment) {
            if let Some(last) = arc.points.last() {
                let trail = arc
                    .points
                    .iter()
                    .map(|p| p.stance.as_str())
                    .collect::<Vec<_>>()
                    .join(" \u{2192} ");
                out.entry(arc.speaker).or_default().loop_line = Some(match &arc.role {
                    Some(role) => format!("{role} · {trail}"),
                    None => trail,
                });
                let _ = last;
            } else if let Some(role) = &arc.role {
                out.entry(arc.speaker).or_default().loop_line = Some(role.clone());
            }
        }
    }
    out
}

fn collect_live_speaker_info(ui: &Ui) -> std::collections::HashMap<SpeakerId, LiveSpeakerInfo> {
    use std::collections::HashMap;
    let snapshot = &ui.snapshot;
    let mut out: HashMap<SpeakerId, LiveSpeakerInfo> = HashMap::new();
    let now = recording_until(snapshot);

    // 1. Talk time ("3m", "<1m") and recency ("3m ago" for 2-7m quiet).
    for t in talk(&snapshot.passages) {
        let mins = (t.seconds / 60.0).round() as u32;
        let label = if mins == 0 {
            "<1m".to_string()
        } else {
            format!("{mins}m")
        };
        let entry = out.entry(t.speaker).or_default();
        entry.talk_time = Some(label);
        if let Some(now) = now {
            let silent = now.since(t.last).as_secs_f64();
            if (LAST_SPOKE_MIN_SECS..QUIET).contains(&silent) {
                entry.last_spoke_mins = Some((silent / 60.0).floor() as u32);
            }
        }
    }

    // 2. Passage -> speaker lookup, questions asked, and monologue streak.
    let mut passage_speaker: HashMap<attune_core::transcript::PassageId, SpeakerId> =
        HashMap::new();
    for p in snapshot.passages.iter() {
        if let Some(speaker) = p.speaker {
            passage_speaker.insert(p.id, speaker);
            if p.text().contains('?') {
                let entry = out.entry(speaker).or_default();
                entry.questions += 1;
                let snippet = first_question_snippet(&p.text());
                if !snippet.is_empty() {
                    if entry.question_items.len() >= 8 {
                        entry.question_items.remove(0);
                    }
                    entry.question_items.push(QuestionItem {
                        at: p.start,
                        snippet,
                    });
                }
            }
        }
    }
    if let Some(last) = snapshot.passages.last()
        && let Some(active) = last.speaker
    {
        let mut streak_start = last.start;
        for p in snapshot.passages.iter().rev().skip(1) {
            if p.speaker == Some(active) {
                streak_start = p.start;
            } else {
                break;
            }
        }
        let streak_secs = (last.end.as_secs_f64() - streak_start.as_secs_f64()).max(0.0);
        if streak_secs >= MONOLOGUE_MIN_SECS {
            out.entry(active).or_default().monologue_mins =
                Some((streak_secs / 60.0).floor() as u32);
        }
    }

    // 3. Latest alert triggered by each speaker.
    for alert in ui.live_alerts() {
        let speaker = snapshot
            .passages
            .iter()
            .find(|p| p.end > alert.at)
            .and_then(|p| p.speaker);
        if let Some(speaker) = speaker {
            let label = if alert.rule.trim().is_empty() {
                alert.when.clone()
            } else {
                alert.rule.clone()
            };
            out.entry(speaker).or_default().alert = Some(label);
        }
    }

    // 4. Latest unresolved open loop raised by each speaker (from Live Map).
    if ui.snapshot.meeting.is_some() && ui.intelligence.map.meeting == ui.snapshot.meeting {
        for open in ui
            .intelligence
            .map
            .map
            .loops
            .iter()
            .filter(|l| l.is_unresolved())
        {
            let speaker = open
                .passages
                .iter()
                .rev()
                .find_map(|id| passage_speaker.get(id).copied());
            if let Some(speaker) = speaker {
                let prefix = match open.kind {
                    attune_core::outcomes::LoopKind::Question
                    | attune_core::outcomes::LoopKind::Disagreement => "?",
                    attune_core::outcomes::LoopKind::Parked => "\u{2192}",
                };
                out.entry(speaker).or_default().loop_line = Some(format!("{prefix} {}", open.text));
            }
        }
    }

    out
}

/// Minimum total spoken seconds and top-speaker share before the talk-balance
/// nudge appears.
const TALK_BALANCE_MIN_SECONDS: f64 = 180.0;
const TALK_BALANCE_SHARE: f64 = 0.65;

/// Labs: quiet cue when one speaker holds over 65% of talk time across at
/// least 3 minutes of speech with 2+ participants. Pure diarization stats,
/// zero model calls.
fn talk_balance_nudge(ui: &Ui, p: Paint) -> Option<El> {
    let snapshot = &ui.snapshot;
    if !ui.labs.talk_balance()
        || !takes_edits(&snapshot.phase)
        || ui.talk_balance_dismissed == snapshot.meeting
    {
        return None;
    }
    let talks = talk(&snapshot.passages);
    if talks.len() < 2 {
        return None;
    }
    let total: f64 = talks.iter().map(|t| t.seconds).sum();
    if total < TALK_BALANCE_MIN_SECONDS {
        return None;
    }
    let top = talks
        .iter()
        .max_by(|a, b| a.share.total_cmp(&b.share))
        .filter(|t| t.share >= TALK_BALANCE_SHARE)?;
    let name = snapshot.speaker_name(Some(top.speaker));
    let pct = (top.share * 100.0).round() as u32;
    Some(
        row()
            .key("beam-talk-balance")
            .px(10.0)
            .py(6.0)
            .gap(6.0)
            .center_y()
            .radius(p.k.radius.md)
            .fill(p.k.c.layer_01)
            .border(p.hair, p.k.c.border_weak)
            .child(
                text(format!("{name} · {pct}% of talk time"))
                    .key("beam-talk-balance-text")
                    .font(p.k.ty.small_medium)
                    .color(p.paused()),
            )
            .child(
                IconButton::new(&kit_icons::CLOSE)
                    .variant(IconButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .label("Dismiss talk-balance nudge")
                    .on_press(|ui: &mut Ui| ui.dismiss_talk_balance())
                    .build(p.k)
                    .pressable()
                    .key("beam-talk-balance-dismiss"),
            ),
    )
}

/// Compact heart-rate pill shown directly on the "You" speaker card.
fn hr_badge(
    bio: &attune_core::biometrics::LiveBiometrics,
    compact: bool,
    heart_beat: bool,
    p: Paint,
) -> El {
    let label = if compact {
        format!("{} bpm", bio.bpm)
    } else {
        match bio.rmssd_ms {
            Some(hrv) => format!("{} bpm · HRV {:.0}", bio.bpm, hrv),
            None => format!("{} bpm", bio.bpm),
        }
    };
    let tip = match bio.baseline_bpm {
        Some(base) => format!(
            "{} · Baseline {base} bpm ({:+} bpm)",
            bio.device, bio.delta_bpm
        ),
        None => format!("{} · Learning meeting baseline…", bio.device),
    };
    let tint = match bio.stress {
        attune_core::biometrics::StressLevel::Calm => p.muted(),
        attune_core::biometrics::StressLevel::Elevated => p.k.c.warning.fg,
        attune_core::biometrics::StressLevel::High => p.k.c.danger.fg,
    };
    let heart_color = if heart_beat { p.k.c.danger.fg } else { tint };
    row()
        .key("beam-biometrics")
        .px(6.0)
        .py(1.5)
        .gap(4.0)
        .center_y()
        .radius(p.k.radius.sm)
        .fill(p.k.c.layer_02)
        .help(tip)
        .child(
            icon(&crate::icons::HEART, 11.0)
                .color(heart_color)
                .a11y_hidden(),
        )
        .child(
            text(label)
                .key("beam-biometrics-bpm")
                .font(p.k.ty.small_medium)
                .color(tint),
        )
}

/// Labs: live heart-rate pill on the speaker beam when a BLE sensor is connected
/// and no "You" card is visible yet.
fn biometrics_pill(ui: &Ui, p: Paint) -> Option<El> {
    if !takes_edits(&ui.snapshot.phase) {
        return None;
    }
    let bio = ui.current_biometrics()?;
    let label = match bio.rmssd_ms {
        Some(hrv) => format!("{} bpm · HRV {:.0}", bio.bpm, hrv),
        None => format!("{} bpm", bio.bpm),
    };
    let tip = match bio.baseline_bpm {
        Some(base) => format!(
            "{} · Baseline {base} bpm ({:+} bpm)",
            bio.device, bio.delta_bpm
        ),
        None => format!("{} · Learning meeting baseline…", bio.device),
    };
    let tint = match bio.stress {
        attune_core::biometrics::StressLevel::Calm => p.muted(),
        attune_core::biometrics::StressLevel::Elevated => p.k.c.warning.fg,
        attune_core::biometrics::StressLevel::High => p.k.c.danger.fg,
    };
    let heart_color = if ui.heart_beat_on && !p.reduced {
        p.k.c.danger.fg
    } else {
        tint
    };
    Some(
        row()
            .key("beam-biometrics")
            .px(8.0)
            .py(5.0)
            .gap(5.0)
            .center_y()
            .radius(p.k.radius.md)
            .fill(p.k.c.layer_01)
            .border(p.hair, p.k.c.border_weak)
            .help(tip)
            .child(
                icon(&crate::icons::HEART, 12.0)
                    .color(heart_color)
                    .a11y_hidden(),
            )
            .child(
                text(label)
                    .key("beam-biometrics-bpm")
                    .font(p.k.ty.small_medium)
                    .color(tint),
            ),
    )
}

/// Dismissible You-coach nudge pill seated inside the "You" speaker card.
/// Full-width coaching banner for the top "You" cockpit bar: shows both the
/// cue label and its detail text inline with a dismiss control.
fn coach_banner(
    meeting: attune_core::transcript::MeetingId,
    cue: &attune_core::coach::CoachCue,
    p: Paint,
) -> El {
    let kind = cue.kind;
    let mut copy = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(
            text(cue.label.clone())
                .key("beam-coach-cue-text")
                .font(p.k.ty.small_medium)
                .color(p.accent()),
        );
    if !cue.detail.trim().is_empty() {
        copy = copy.child(
            text(cue.detail.clone())
                .font(p.k.ty.small)
                .color(p.muted())
                .wrap()
                .max_lines(2),
        );
    }
    row()
        .key("beam-coach-cue")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(p.k.radius.sm)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .child(copy)
        .child(
            IconButton::new(&kit_icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Dismiss coaching cue")
                .on_press(move |ui: &mut Ui| {
                    ui.coach_dismissed = Some((meeting, kind));
                })
                .build(p.k)
                .pressable()
                .key("beam-coach-cue-dismiss"),
        )
}

fn coach_badge(
    meeting: attune_core::transcript::MeetingId,
    cue: &attune_core::coach::CoachCue,
    p: Paint,
) -> El {
    let kind = cue.kind;
    row()
        .key("beam-coach-cue")
        .px(7.0)
        .py(3.0)
        .gap(5.0)
        .center_y()
        .radius(p.k.radius.sm)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .help(cue.detail.clone())
        .child(
            text(cue.label.clone())
                .key("beam-coach-cue-text")
                .font(p.k.ty.small_medium)
                .color(p.accent())
                .truncate()
                .shrink(),
        )
        .child(
            IconButton::new(&kit_icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Dismiss coaching cue")
                .on_press(move |ui: &mut Ui| {
                    ui.coach_dismissed = Some((meeting, kind));
                })
                .build(p.k)
                .pressable()
                .key("beam-coach-cue-dismiss"),
        )
}

/// Labs: calm live "You" coaching cue pill on the speaker beam (fallback when
/// no "You" card is visible yet).
fn coach_cue_pill(ui: &Ui, p: Paint) -> Option<El> {
    if !takes_edits(&ui.snapshot.phase) {
        return None;
    }
    let cue = ui.live_coach_cue()?;
    let meeting = ui.snapshot.meeting?;
    let kind = cue.kind;
    Some(
        row()
            .key("beam-coach-cue")
            .px(10.0)
            .py(6.0)
            .gap(6.0)
            .center_y()
            .radius(p.k.radius.md)
            .fill(p.k.c.layer_01)
            .border(p.hair, p.k.c.border_weak)
            .help(cue.detail.clone())
            .child(
                text(cue.label.clone())
                    .key("beam-coach-cue-text")
                    .font(p.k.ty.small_medium)
                    .color(p.accent()),
            )
            .child(
                IconButton::new(&kit_icons::CLOSE)
                    .variant(IconButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .label("Dismiss coaching cue")
                    .on_press(move |ui: &mut Ui| {
                        ui.coach_dismissed = Some((meeting, kind));
                    })
                    .build(p.k)
                    .pressable()
                    .key("beam-coach-cue-dismiss"),
            ),
    )
}

/// The session takes speaker edits from Preparing until the meeting is
/// saved (`Command::Speakers`).
fn takes_edits(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Preparing | Phase::Recording | Phase::Paused | Phase::Stopping
    )
}

/// "Name 2 speakers": opens the first unnamed voice's name field; the
/// cross hides it for this meeting.
fn name_prompt(unnamed: &[SpeakerId], p: Paint) -> El {
    let first = unnamed[0];
    let label = match unnamed.len() {
        1 => "Name speaker".to_string(),
        n => format!("Name {n} speakers"),
    };
    row()
        .key(keys::NAME_PROMPT)
        .gap(2.0)
        .center_y()
        .child(
            Button::new(label)
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .icon(&kit_icons::PENCIL_LINE)
                .help("Name the speakers who are still Speaker N")
                .on_press(move |ui: &mut Ui| ui.start_rename(first))
                .build(p.k)
                .pressable()
                .key(keys::NAME_PROMPT_OPEN),
        )
        .child(
            IconButton::new(&kit_icons::CLOSE_SMALL)
                .variant(IconButtonVariant::Ghost)
                .label("Dismiss")
                .help("Dismiss for this meeting")
                .on_press(|ui: &mut Ui| ui.name_prompt_dismissed = ui.snapshot.meeting)
                .build(p.k)
                .pressable()
                .key(keys::NAME_PROMPT_DISMISS),
        )
}

impl Ui {
    /// Rename…: the voice's card becomes its name field, holding its name.
    pub(crate) fn start_rename(&mut self, voice: SpeakerId) {
        self.menu = None;
        let named = match self.page {
            Page::Live => self.snapshot.speaker_names.get(&voice).cloned(),
            Page::Meeting(_) => self
                .meeting()
                .and_then(super::MeetingPage::saved)
                .and_then(|meeting| meeting.speaker_names.get(&voice).cloned()),
            Page::Search | Page::Actions => return,
        };
        self.rename = TextEdit::new(named.unwrap_or_default());
        self.rename.focused = true;
        self.renaming = Some((self.page, voice));
    }

    /// Saves the typed name; an empty one gives the voice back its
    /// "Speaker N".
    pub(super) fn finish_rename(&mut self) {
        let Some((page, speaker)) = self.renaming.take() else {
            return;
        };
        if page != self.page {
            return;
        }
        let name = self.rename.text.trim().to_string();
        self.edit(SpeakerEdit::Rename { speaker, name });
    }

    pub(super) fn cancel_rename(&mut self) {
        self.renaming = None;
    }

    /// Sends a speaker edit: of the live meeting to the session, of a
    /// saved one to the library. A merge moves the transcript's speaker
    /// filter with the voice.
    pub(super) fn edit(&mut self, edit: SpeakerEdit) {
        self.menu = None;
        self.folding = match edit {
            SpeakerEdit::Merge { from, into } => Some((from, into)),
            _ => None,
        };
        match self.page {
            Page::Live => {
                if let SpeakerEdit::Rename { speaker, .. } = &edit
                    && let Some(meeting) = self.snapshot.meeting
                {
                    self.manual_speaker_edits.insert((meeting, *speaker));
                }
                if let SpeakerEdit::Merge { from, into } = edit
                    && self.speaker_filter == Some(from)
                {
                    self.speaker_filter = Some(into);
                }
                self.send(Command::Speakers(edit));
            }
            Page::Meeting(_) => self.edit_saved(edit),
            Page::Search | Page::Actions => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::transcript::{PassageId, TurnId};

    fn passage(n: u64, speaker: Option<u32>, from: f64, to: f64) -> Passage {
        Passage {
            id: PassageId(TurnId(n)),
            speaker: speaker.map(SpeakerId),
            start: StreamTime::from_millis((from * 1000.0) as u64),
            end: StreamTime::from_millis((to * 1000.0) as u64),
            turns: Vec::new(),
            final_text: "words".into(),
            draft_text: String::new(),
        }
    }

    #[test]
    fn talk_shares_time_in_order_of_first_appearance() {
        let passages = [
            passage(1, Some(1), 0.0, 6.0),
            passage(2, Some(0), 6.0, 8.0),
            passage(3, None, 8.0, 20.0),
            passage(4, Some(1), 20.0, 22.0),
        ];
        let talk = talk(&passages);
        let speakers: Vec<u32> = talk.iter().map(|t| t.speaker.0).collect();
        assert_eq!(
            speakers,
            [1, 0],
            "first heard first; nobody's words count for none"
        );
        assert_eq!(talk[0].seconds, 8.0);
        assert_eq!(talk[1].seconds, 2.0);
        assert!((talk[0].share - 0.8).abs() < 1e-9);
        assert!((talk[1].share - 0.2).abs() < 1e-9);
    }

    #[test]
    fn talk_counts_a_voices_overlapping_passages_once() {
        let passages = [
            passage(1, Some(0), 0.0, 10.0),
            passage(2, Some(0), 5.0, 12.0),
            passage(3, Some(1), 4.0, 6.0),
        ];
        let talk = talk(&passages);
        assert_eq!(talk[0].seconds, 12.0);
        assert_eq!(talk[1].seconds, 2.0, "another voice's overlap still counts");
    }

    #[test]
    fn talk_of_only_instants_shares_evenly() {
        let passages = [passage(1, Some(0), 1.0, 1.0), passage(2, Some(1), 2.0, 2.0)];
        let shares: Vec<f64> = talk(&passages).iter().map(|t| t.share).collect();
        assert_eq!(shares, [0.5, 0.5]);
    }

    #[test]
    fn initials_take_two_words_or_two_letters() {
        assert_eq!(initials("Speaker 3"), "S3");
        assert_eq!(initials("Wendeline"), "WE");
        assert_eq!(initials("Anne Marie Holm"), "AM");
    }

    #[test]
    fn beam_sets_each_cards_share_and_keeps_cards_across_updates() {
        let mut beam = Beam::default();
        let snapshot = SessionSnapshot {
            passages: vec![passage(1, Some(0), 0.0, 3.0), passage(2, Some(1), 3.0, 4.0)].into(),
            ..SessionSnapshot::default()
        };
        beam.update(&snapshot);
        assert_eq!(beam.speakers(), [SpeakerId(0), SpeakerId(1)]);
        assert_eq!(&*beam.cards[0].percent.get(), "75%");
        assert_eq!(beam.cards[0].bar.get()[2], TRACK_W * 0.75);
        let bar = beam.cards[1].bar.clone();
        let longer = SessionSnapshot {
            passages: vec![passage(1, Some(0), 0.0, 3.0), passage(2, Some(1), 3.0, 9.0)].into(),
            ..SessionSnapshot::default()
        };
        beam.update(&longer);
        assert_eq!(&*beam.cards[1].percent.get(), "67%");
        assert_eq!(bar.get()[2], TRACK_W * 6.0 / 9.0, "the bound value moved");
    }
}
