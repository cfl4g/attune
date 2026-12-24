//! The window's look: rune-kit components on OpenCode's tokens
//! (`rune-theme-opencode`). Views take colours, type, radii, elevation and
//! motion from the kit through [`Paint`]; the numbers left in views are
//! layout metrics. Light and dark follow the system.

use attune_core::transcript::SpeakerId;
use rune::{Color, El, Shadow, Spring, SpringPair, TextStyle, Transition, Vec2};
use rune_kit::{Kit, Placement};

/// Everything a view needs to paint itself, for one appearance.
#[derive(Clone, Copy)]
pub struct Paint {
    pub k: &'static Kit,
    pub dark: bool,
    /// One device pixel, for hairlines.
    pub hair: f32,
    /// The system asks for less motion: transitions fade instead of travel.
    pub reduced: bool,
}

impl Paint {
    pub fn new(dark: bool, scale: f32, reduced: bool) -> Self {
        Paint {
            k: rune_theme_opencode::kit(dark),
            dark,
            hair: 1.0 / scale.max(1.0),
            reduced,
        }
    }

    pub fn text(self) -> Color {
        self.k.c.text_base
    }

    pub fn strong(self) -> Color {
        self.k.c.text_strong
    }

    pub fn muted(self) -> Color {
        self.k.c.text_muted
    }

    pub fn faint(self) -> Color {
        self.k.c.text_faint
    }

    pub fn accent(self) -> Color {
        self.k.c.text_accent
    }

    /// Recording: the kit's danger red.
    pub fn recording(self) -> Color {
        self.k.c.danger.fg
    }

    /// Paused: the kit's warning colour, orange.
    pub fn paused(self) -> Color {
        self.k.c.warning.fg
    }

    /// A speaker's colour, from their ID, until names and chosen colours
    /// arrive with participants (milestone 2). Steps of the theme's own
    /// scales, readable on the page in both appearances.
    pub fn speaker(self, speaker: Option<SpeakerId>) -> Color {
        // Eight, for the speaker model's eight voices: the last two are the
        // theme's gold and olive, apart from the six before them.
        const SCALES: [&str; 8] = [
            "cobalt", "mint", "lilac", "ember", "amber", "coral", "solaris", "yuzu",
        ];
        match speaker {
            // The person at this computer reads as the page's own text.
            Some(SpeakerId::YOU) => self.strong(),
            Some(SpeakerId(n)) => {
                let step = 11;
                rune_theme_opencode::scale(SCALES[n as usize % SCALES.len()], self.dark, step)
            }
            None => self.muted(),
        }
    }

    /// A topic's colour on its card and its timeline row, by the order
    /// topics came up: blue, amber, green, pink, olive, gray, as steps of
    /// the theme's own scales.
    pub fn topic(self, index: usize) -> Color {
        const SCALES: [&str; 6] = ["cobalt", "amber", "mint", "lilac", "ember", "gray"];
        rune_theme_opencode::scale(SCALES[index % SCALES.len()], self.dark, 9)
    }

    /// The transcript's words: the kit's small text, with a little more
    /// room between lines, dense enough to take in a meeting at a glance.
    pub fn reading(self) -> TextStyle {
        self.k.ty.text_small.lh(metrics::READING_LINE_H)
    }

    /// Digits that keep their width as they change, for clocks.
    pub fn tabular(self, style: TextStyle) -> TextStyle {
        style.features("tnum")
    }

    /// Raised card surface: pure white lifting off the recessed canvas in
    /// light mode, and the kit's raised slate in dark mode.
    pub fn card_fill(self) -> Color {
        if self.dark {
            self.k.c.surface_raised_base
        } else {
            Color::WHITE
        }
    }

    /// Recessed canvas behind raised cards so cards physically lift off the
    /// page in both light and dark appearances.
    pub fn canvas_fill(self) -> Color {
        if self.dark {
            self.k.c.bg_base
        } else {
            self.k.c.layer_01
        }
    }

    /// Physical elevation for full-sized raised cards: a tight contact shadow,
    /// a soft ambient drop shadow, and a crisp 1px top specular highlight.
    pub fn card_depth(self, el: El) -> El {
        if self.dark {
            el.box_shadow(Shadow {
                x: 0.0,
                y: 6.0,
                blur: 16.0,
                spread: -2.0,
                color: Color::BLACK.alpha(0.42),
                inset: false,
            })
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 2.0,
                spread: 0.0,
                color: Color::BLACK.alpha(0.35),
                inset: false,
            })
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: Color::WHITE.alpha(0.08),
                inset: true,
            })
        } else {
            el.box_shadow(Shadow {
                x: 0.0,
                y: 4.0,
                blur: 12.0,
                spread: -2.0,
                color: Color::BLACK.alpha(0.06),
                inset: false,
            })
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 2.0,
                spread: 0.0,
                color: Color::BLACK.alpha(0.07),
                inset: false,
            })
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: Color::WHITE.alpha(0.9),
                inset: true,
            })
        }
    }

    /// Lighter elevation for compact stacked cards (side panel items, speaker
    /// tiles): crisp contact shadow + gentle top highlight without muddy overlap.
    pub fn card_subtle(self, el: El) -> El {
        if self.dark {
            el.box_shadow(Shadow {
                x: 0.0,
                y: 2.0,
                blur: 6.0,
                spread: -1.0,
                color: Color::BLACK.alpha(0.32),
                inset: false,
            })
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: Color::WHITE.alpha(0.07),
                inset: true,
            })
        } else {
            el.box_shadow(Shadow {
                x: 0.0,
                y: 1.5,
                blur: 4.0,
                spread: -1.0,
                color: Color::BLACK.alpha(0.06),
                inset: false,
            })
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: Color::WHITE.alpha(0.85),
                inset: true,
            })
        }
    }

    /// Lifted pill treatment for selected navigation items and active tab
    /// markers: subtle top-down light gradient, contact shadow, and 1px top highlight.
    pub fn pill_depth(self, el: El) -> El {
        let top = if self.dark {
            Color::WHITE.alpha(0.04)
        } else {
            Color::WHITE.alpha(0.6)
        };
        let bottom = if self.dark {
            Color::BLACK.alpha(0.06)
        } else {
            Color::BLACK.alpha(0.015)
        };
        el.gradient(top, bottom)
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 3.0,
                spread: 0.0,
                color: Color::BLACK.alpha(if self.dark { 0.32 } else { 0.08 }),
                inset: false,
            })
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: Color::WHITE.alpha(if self.dark { 0.08 } else { 0.9 }),
                inset: true,
            })
    }

    /// How Jump to latest comes and goes: up from below with a fade, on a
    /// quicker spring out than in; under Reduce Motion it only fades.
    pub fn jump_transition(self) -> Transition {
        if self.reduced {
            Transition::opacity().springs(SpringPair::new(motion::REDUCED, motion::REDUCED))
        } else {
            Transition::offset(0.0, 12.0)
                .combined(Transition::scale(0.94))
                .springs(SpringPair::new(motion::JUMP_IN, motion::JUMP_OUT))
        }
    }
}

impl Paint {
    /// A short fade in place of travel, for every transition below under
    /// Reduce Motion.
    fn reduced_fade(self) -> Transition {
        Transition::opacity().springs(SpringPair::new(motion::REDUCED, motion::REDUCED))
    }

    /// A menu or popover opening from its trigger: scaled up from the
    /// trigger's side and faded in on the kit's overlay spring, leaving
    /// quicker (the kit's popover entrance, `anchor_at` in rune-kit's
    /// `overlay.rs`, on its menus too).
    pub fn overlay_transition(self, placement: Placement) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        let x = match placement {
            Placement::TopStart
            | Placement::BottomStart
            | Placement::Right
            | Placement::RightStart
            | Placement::RightEnd => 0.0,
            Placement::TopEnd
            | Placement::BottomEnd
            | Placement::Left
            | Placement::LeftStart
            | Placement::LeftEnd => 1.0,
            Placement::Top | Placement::Bottom => 0.5,
        };
        let y = match placement {
            Placement::Top
            | Placement::TopStart
            | Placement::TopEnd
            | Placement::LeftEnd
            | Placement::RightEnd => 1.0,
            Placement::Left | Placement::Right => 0.5,
            Placement::Bottom
            | Placement::BottomStart
            | Placement::BottomEnd
            | Placement::LeftStart
            | Placement::RightStart => 0.0,
        };
        Transition::scale_anchor(0.96, Vec2::new(x, y))
            .springs(SpringPair::new(self.k.motion.overlay, motion::OVERLAY_OUT))
    }

    /// A dialog's panel: scaled up from 0.96 and faded on the overlay
    /// spring, leaving quicker.
    pub fn modal_transition(self) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        Transition::scale(0.96).springs(SpringPair::new(self.k.motion.overlay, motion::OVERLAY_OUT))
    }

    /// The scrim behind a dialog: fading on the dialog's springs.
    pub fn scrim_transition(self) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        Transition::opacity().springs(SpringPair::new(self.k.motion.overlay, motion::OVERLAY_OUT))
    }

    /// A page of the panel coming in: up a few points and faded; the page
    /// it replaces fades out in place, quicker.
    pub fn page_transition(self) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        Transition::asymmetric(
            Transition::offset(0.0, 6.0).combined(Transition::opacity()),
            Transition::opacity(),
        )
        .springs(SpringPair::new(motion::PAGE_IN, motion::PAGE_OUT))
    }

    /// One content in place of another (a tab's, a name): a quick
    /// cross-fade.
    pub fn swap_transition(self) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        Transition::opacity().springs(SpringPair::new(motion::SWAP_IN, motion::SWAP_OUT))
    }

    /// A side panel or the sidebar sliding in from, and out to, `dx`
    /// points beside where it rests, fading, as the page beside it reflows
    /// on [`motion::PANEL`].
    pub fn panel_transition(self, dx: f32) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        Transition::offset(dx, 0.0)
            .combined(Transition::opacity())
            .springs(SpringPair::new(motion::PANEL, motion::PANEL_OUT))
    }

    /// A new speaker's card growing in where it lands; when its voice is
    /// merged into another, `fold` points along the beam to that card, it
    /// shrinks toward it as it leaves.
    pub fn card_transition(self, fold: Option<f32>) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        let enter = Transition::scale(0.9);
        let exit = match fold {
            Some(dx) => Transition::offset(dx, 0.0).combined(Transition::scale(0.9)),
            None => Transition::scale(0.9),
        };
        Transition::asymmetric(enter, exit)
            .springs(SpringPair::new(motion::CARD_IN, motion::CARD_OUT))
    }

    /// A new passage arriving in the live transcript: up a few points and
    /// faded in while the row grows open below the rows already there
    /// (Rune's growth stack, which never replays it for a row scrolled
    /// back into view); a row leaving fades.
    pub fn arrive_transition(self) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        Transition::asymmetric(
            Transition::offset(0.0, 6.0).combined(Transition::opacity()),
            Transition::opacity(),
        )
        .springs(SpringPair::new(motion::ARRIVE, motion::ARRIVE_OUT))
    }

    /// One control in place of another in the same spot (Record and
    /// Continue, Pause and Stop, Pause and Resume): the old one shrinks a
    /// little as it fades and the new one grows into its place, while the
    /// tray around them glides to its new width.
    pub fn morph_transition(self) -> Transition {
        if self.reduced {
            return self.reduced_fade();
        }
        Transition::scale(0.8)
            .allow_small_scale()
            .springs(SpringPair::new(motion::SWAP_IN, motion::SWAP_OUT))
    }
}

/// Press feedback, the same on every control the window draws: buttons,
/// cards, tabs, the timeline's bars, the sidebar's rows. Held, the control
/// shrinks to [`motion::PRESS`] about its centre and springs back on
/// release (Rune's `press_scale`, which keeps layout and hit testing at
/// rest and is off under Reduce Motion). The press itself acts as before:
/// the scale never delays it.
pub trait Pressable {
    fn pressable(self) -> Self;
}

impl Pressable for El {
    fn pressable(self) -> El {
        self.press_scale(motion::PRESS)
    }
}

/// Named springs, one per gesture, each exit shorter than its entrance.
/// Hover and press are instant: the root sets
/// `hover_motion_within(Anim::INSTANT, Anim::INSTANT)`.
pub mod motion {
    use super::Spring;
    use rune::{Beat, Easing};

    /// Jump to latest rising into view: the kit's overlay spring.
    pub const JUMP_IN: Spring = Spring::new(0.24, 0.0);
    /// Jump to latest leaving: quicker than it came.
    pub const JUMP_OUT: Spring = Spring::new(0.16, 0.0);
    /// The level meter's bars rising with the voice.
    pub const LEVEL_RISE: Spring = Spring::new(0.08, 0.0);
    /// The bars falling back: slower than they rise, as meters do, so a
    /// word reads as one movement rather than a flicker.
    pub const LEVEL_FALL: Spring = Spring::new(0.2, 0.0);
    /// A talk-share bar gliding to its new share.
    pub const SHARE: Spring = Spring::new(0.4, 0.0);
    /// A menu, popover or dialog leaving: quicker than the kit's overlay
    /// spring brings it in.
    pub const OVERLAY_OUT: Spring = Spring::new(0.16, 0.0);
    /// A page of the panel coming in, and the one it replaces fading out.
    pub const PAGE_IN: Spring = Spring::new(0.22, 0.0);
    pub const PAGE_OUT: Spring = Spring::new(0.14, 0.0);
    /// One content cross-fading into another: a tab's, a speaker's name.
    pub const SWAP_IN: Spring = Spring::new(0.16, 0.0);
    pub const SWAP_OUT: Spring = Spring::new(0.12, 0.0);
    /// The side panel and the sidebar sliding open, with the page
    /// reflowing beside them, and closing.
    pub const PANEL: Spring = Spring::new(0.28, 0.0);
    pub const PANEL_OUT: Spring = Spring::new(0.22, 0.0);
    /// A speaker's card growing in, and folding away into another's.
    pub const CARD_IN: Spring = Spring::new(0.26, 0.0);
    pub const CARD_OUT: Spring = Spring::new(0.2, 0.0);
    /// Something that moves to a new place: speaker cards to their new
    /// order, the side panel's tab marker, the sidebar's selection.
    pub const GLIDE: Spring = Spring::new(0.24, 0.0);
    /// A count's digits rolling to its new value.
    pub const ROLL: Spring = Spring::new(0.28, 0.0);
    /// A count going up: its badge swells a little and settles, a quarter
    /// second in all (a finite `Sequence`, which Reduce Motion lands at
    /// once).
    pub const POP: &[Beat] = &[
        Beat::new(0.0),
        Beat::new(0.09).scale(1.18).easing(Easing::EASE_OUT),
        Beat::new(0.24).scale(1.0).easing(Easing::EASE_IN_OUT),
    ];
    /// A new passage rising into the transcript, and a row leaving it.
    pub const ARRIVE: Spring = Spring::new(0.22, 0.0);
    pub const ARRIVE_OUT: Spring = Spring::new(0.14, 0.0);
    /// How far a control shrinks while it is pressed.
    pub const PRESS: f32 = 0.97;
    /// The progress bar of a meeting's final pass filling to its new share.
    pub const PROGRESS: Spring = SHARE;
    /// How long the passage a jump lands on stays highlighted.
    pub const FLASH_SECONDS: f64 = 0.9;
    /// The highlight on the passage a jump lands on: up at once, held
    /// while the transcript glides there, then faded away (a finite
    /// `Sequence`; under Reduce Motion it holds still until it ends).
    pub const FLASH: &[Beat] = &[
        Beat::new(0.0).opacity(0.0),
        Beat::new(0.08).opacity(1.0).easing(Easing::EASE_OUT),
        Beat::new(0.35).opacity(1.0),
        Beat::new(FLASH_SECONDS)
            .opacity(0.0)
            .easing(Easing::EASE_IN_OUT),
    ];
    /// Under Reduce Motion: a short fade in place of travel.
    pub const REDUCED: Spring = Spring::new(0.12, 0.0);
}

/// Layout metrics: the raw numbers views may use.
pub mod metrics {
    /// The page's text edge.
    pub const GUTTER: f32 = 24.0;
    /// The window's title bar.
    pub const TITLEBAR_H: f32 = 44.0;
    /// The status bar along the window's bottom
    /// (`WindowChrome.statusBarHeight`).
    pub const STATUS_BAR_H: f32 = 26.0;
    /// The side panel beside the live transcript, and the strip of its
    /// tabs in its place while it is closed.
    pub const SIDE_PANEL_W: f32 = 300.0;
    pub const SIDE_PANEL_MIN_W: f32 = 240.0;
    pub const SIDE_PANEL_MAX_W: f32 = 620.0;
    pub const STRIP_W: f32 = 44.0;
    /// The transcript's widest reading column.
    pub const COLUMN_MAX: f32 = 960.0;
    /// The time column, wide enough for "125:59".
    pub const TIME_W: f32 = 40.0;
    /// The speaker column, wide enough for "Speaker 12".
    pub const SPEAKER_W: f32 = 72.0;
    /// A transcript line: the time, the speaker and the words share it.
    pub const READING_LINE_H: f32 = 20.0;
    /// Above and below a transcript row.
    pub const ROW_PAD: f32 = 5.0;
    /// The sidebar's width.
    pub const SIDEBAR_W: f32 = 220.0;
    pub const SIDEBAR_MIN_W: f32 = 160.0;
    pub const SIDEBAR_MAX_W: f32 = 380.0;
    /// A sidebar row, and the gap between rows: OpenCode Desktop's settings
    /// navigation.
    pub const NAV_ROW_H: f32 = 28.0;
    pub const NAV_ROW_GAP: f32 = 4.0;
    /// A page's title bar inside the panel.
    pub const PANE_HEADER_H: f32 = 52.0;
}

/// Minutes and seconds into the meeting, as a transcript row shows its
/// start: "04:07", "125:03".
pub fn row_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

/// The recording's length, as the title bar shows it: "01:02:03".
pub fn clock(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_time_counts_minutes_past_the_hour() {
        assert_eq!(row_time(0.0), "00:00");
        assert_eq!(row_time(247.9), "04:07");
        assert_eq!(row_time(7_503.0), "125:03");
    }

    #[test]
    fn clock_shows_hours_minutes_and_seconds() {
        assert_eq!(clock(0), "00:00:00");
        assert_eq!(clock(3_723), "01:02:03");
    }

    #[test]
    fn eight_speakers_get_distinct_colours_and_unknown_is_muted() {
        // Up to eight voices: the speaker model's.
        for dark in [true, false] {
            let p = Paint::new(dark, 2.0, false);
            let colours: Vec<Color> = (0..8).map(|n| p.speaker(Some(SpeakerId(n)))).collect();
            for (i, a) in colours.iter().enumerate() {
                for (j, b) in colours.iter().enumerate().skip(i + 1) {
                    assert_ne!(a, b, "Speaker {} and Speaker {}", i + 1, j + 1);
                }
            }
            assert!(!colours.contains(&p.speaker(Some(SpeakerId::YOU))));
            assert_eq!(p.speaker(None), p.muted());
        }
    }
}
