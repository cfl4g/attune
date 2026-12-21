//! Map Meeting, on a saved meeting no Live Map heard: in the side panel's
//! Map tab, where its topics would be, a button maps it from its saved
//! passages on the built-in language model (`attune_agents::MeetingMapper`).
//! While it maps, the tab shows how far it has come, with Cancel; if it
//! fails, why, with Try again, the meeting as it was. Once its map is
//! saved, the library reads it again, and the meeting has what a mapped
//! one has: the topic timeline, the topic cards and the Loops tab.
//!
//! Map Again does the same for a meeting that has a map, mapped live, by
//! Map Meeting or before its outcomes: from the Map tab's header or the
//! meeting's More menu, after a question. The new map replaces the old one
//! whole (topics, themes, the agenda's progress, the loops open and
//! closed). Nothing in a saved map is the person's to edit, and the loops
//! the person closed or removed while it recorded have IDs the new map does
//! not share, so none can be carried over; what the person made of a loop
//! is an action item among the outcomes, which stay, as do the summary and
//! the notes. While it maps, and if it fails, the card sits above the
//! current topics, which stay until the new map is saved.

use std::sync::Arc;

use attune_agents::{MapState, Mapping, MeetingMapper};
use attune_core::meeting::{Origin, SavedMeeting, Status};
use attune_core::outcomes::Progress as Outcomes;
use attune_core::transcript::MeetingId;
use rune::{El, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, IconButton, IconButtonVariant, Progress,
};
use rune_theme_opencode::icons;

use super::{Ui, keys};
use crate::style::{Paint, Pressable};

/// Map Meeting as the window holds it.
#[derive(Default)]
pub(super) struct MapMeeting {
    mapper: Option<MeetingMapper>,
    /// Its latest publication.
    mapping: Arc<Mapping>,
    /// Scenes offer it without a mapper.
    shown: bool,
    /// Map Again's question is open, for this meeting.
    question: Option<MeetingId>,
}

impl Ui {
    /// Offers Map Meeting on saved meetings no Live Map heard, mapping
    /// them with `mapper`.
    pub fn with_meeting_mapper(mut self, mapper: MeetingMapper) -> Self {
        self.map_meeting.mapping = mapper.publisher().latest();
        self.map_meeting.mapper = Some(mapper);
        self
    }

    /// Shows Map Meeting as `state`, for scenes without a mapper.
    pub fn show_mapping(&mut self, state: MapState) {
        let revision = self.map_meeting.mapping.revision + 1;
        self.map_meeting.mapping = Arc::new(Mapping { revision, state });
        self.map_meeting.shown = true;
    }

    /// Whether `meeting` can be mapped, with Map Meeting when it has no
    /// topics and Map Again when it has: an Attune meeting with
    /// passages, not recording, its transcript settled and its outcomes
    /// not being written (they map an import first, and a meeting the Live
    /// Map heard hands them its last loops).
    pub(super) fn can_map(&self, meeting: &SavedMeeting) -> bool {
        let able = self.map_meeting.mapper.is_some() || self.map_meeting.shown;
        let recording =
            self.snapshot.phase.is_active() && self.snapshot.meeting == Some(meeting.id);
        able && meeting.origin == Origin::Attune
            && !recording
            && !meeting.turns.is_empty()
            && matches!(meeting.status, Status::Final | Status::Failed(_))
            && !matches!(
                meeting.progress,
                Some(Outcomes::Pending | Outcomes::Writing { .. })
            )
    }

    /// Whether the saved meeting on screen offers Map Again: it can be
    /// mapped and has topics.
    pub(super) fn offers_map_again(&self) -> bool {
        self.meeting()
            .and_then(|page| page.saved())
            .is_some_and(|meeting| !meeting.topics.is_empty() && self.can_map(meeting))
    }

    /// Whether meeting `id` is being mapped: its transcript is not
    /// corrected meanwhile.
    pub(super) fn maps(&self, id: MeetingId) -> bool {
        matches!(
            self.map_meeting.mapping.state,
            MapState::Working { meeting, .. } if meeting == id
        )
    }

    /// Whether a meeting is being mapped: Map Again waits for it.
    pub(super) fn mapping_busy(&self) -> bool {
        matches!(self.map_meeting.mapping.state, MapState::Working { .. })
    }

    /// Map Again: the question first, for the saved meeting on screen.
    pub fn ask_map_again(&mut self) {
        self.menu = None;
        if !self.offers_map_again() || self.mapping_busy() {
            return;
        }
        self.map_meeting.question = self.meeting().and_then(|page| page.saved()).map(|m| m.id);
    }

    fn close_map_again(&mut self) {
        self.map_meeting.question = None;
    }

    /// Map Again, answered: maps the meeting asked about, if it is still
    /// the one on screen.
    pub fn confirm_map_again(&mut self) {
        let Some(id) = self.map_meeting.question.take() else {
            return;
        };
        if self.meeting().and_then(|page| page.saved()).map(|m| m.id) == Some(id) {
            self.map_meeting();
        }
    }

    /// Map Meeting, or Try again: maps the saved meeting on screen.
    pub(super) fn map_meeting(&mut self) {
        let Some(open) = self.meeting().and_then(super::MeetingPage::open) else {
            return;
        };
        if let Some(mapper) = &self.map_meeting.mapper {
            mapper.map(open.meeting.clone());
            self.refresh_mapping();
        }
    }

    fn cancel_mapping(&mut self) {
        if let Some(mapper) = &self.map_meeting.mapper {
            mapper.cancel();
            self.refresh_mapping();
        }
    }

    /// Takes Map Meeting's latest publication; a map saved has the library
    /// read the meeting again. True when it changed.
    pub(super) fn refresh_mapping(&mut self) -> bool {
        let Some(latest) = self
            .map_meeting
            .mapper
            .as_ref()
            .map(|m| m.publisher().latest())
            .filter(|l| l.revision != self.map_meeting.mapping.revision)
        else {
            return false;
        };
        if let (MapState::Mapped(_), Some(library)) = (&latest.state, &self.library) {
            library.refresh();
        }
        self.map_meeting.mapping = latest;
        true
    }
}

/// The card above a mapped meeting's topics while Map Again maps it (how
/// far it has come, with Cancel) or once it failed (why, with Try again).
pub(super) fn again_card(ui: &Ui, p: Paint, meeting: &SavedMeeting) -> Option<El> {
    match &ui.map_meeting.mapping.state {
        MapState::Working { meeting: id, .. } | MapState::Failed { meeting: id, .. }
            if *id == meeting.id =>
        {
            Some(card(ui, p, meeting).pt(8.0).pb(12.0))
        }
        _ => None,
    }
}

/// Map Again in the Map tab's header: asks first.
pub(super) fn again_button(ui: &Ui, p: Paint) -> El {
    IconButton::new(&icons::RESET)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .help("Map again")
        .disabled(ui.mapping_busy())
        .on_press(|ui: &mut Ui| ui.ask_map_again())
        .build(p.k)
        .pressable()
        .key(keys::MAP_AGAIN)
}

/// Map Again's question, when it is open.
pub(super) fn dialog(ui: &Ui, p: Paint, layer: &mut Vec<El>) {
    if ui.map_meeting.question.is_none() {
        return;
    }
    let footer = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.close_map_again())
                .build(p.k)
                .pressable()
                .key(keys::MAP_AGAIN_CANCEL),
        )
        .child(
            Button::new("Map Again")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.confirm_map_again())
                .build(p.k)
                .pressable()
                .key(keys::MAP_AGAIN_CONFIRM),
        );
    Dialog::new(keys::MAP_AGAIN_DIALOG, "Map the meeting again?")
        .open(true)
        .fit()
        .width(420.0)
        .on_close(|ui: &mut Ui| ui.close_map_again())
        // In the body, not the kit's description, which does not wrap.
        .child(
            text(
                "A new map replaces its topics and loops, loops you closed included. \
                 Its outcomes, summary and notes stay.",
            )
            .key("map-again-detail")
            .font(p.k.ty.ui)
            .color(p.muted())
            .wrap()
            .px(16.0),
        )
        .child(footer)
        .build(p.k, layer);
}

/// The Map tab of `meeting`, not mapped: Map Meeting, how far it has come
/// with Cancel, or why it failed with Try again.
pub(super) fn card(ui: &Ui, p: Paint, meeting: &SavedMeeting) -> El {
    let id = meeting.id;
    let (title, detail, action) = match &ui.map_meeting.mapping.state {
        MapState::Working { meeting, share } if *meeting == id => {
            return working(p, *share);
        }
        MapState::Working { .. } => (
            "Not mapped",
            "Another meeting is being mapped".to_string(),
            None,
        ),
        MapState::Failed { meeting, reason } if *meeting == id => (
            "The meeting could not be mapped",
            format!("{reason}. The meeting is as it was."),
            Some("Try again"),
        ),
        MapState::Mapped(meeting) if *meeting == id => (
            "No topics found",
            "The model found none in its transcript".to_string(),
            Some("Map again"),
        ),
        _ => (
            "Not mapped",
            "Topics, open loops and the agenda, from its transcript".to_string(),
            Some("Map Meeting"),
        ),
    };
    col()
        .key(keys::MAP_MEETING_CARD)
        .w_full()
        .pt(32.0)
        .px(12.0)
        .gap(6.0)
        .child(
            text(title)
                .key("map-meeting-title")
                .font(p.k.ty.ui_medium)
                .color(p.muted()),
        )
        .child(
            text(detail)
                .key("map-meeting-detail")
                .font(p.k.ty.small)
                .color(p.faint())
                .wrap(),
        )
        .children(action.map(|action| {
            Button::new(action)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .help("Map it on the built-in language model")
                .on_press(|ui: &mut Ui| ui.map_meeting())
                .build(p.k)
                .pressable()
                .key(keys::MAP_MEETING)
                .self_start()
                .mt(6.0)
        }))
}

/// How far the mapping has come, and Cancel.
fn working(p: Paint, share: f32) -> El {
    let percent = (share.clamp(0.0, 1.0) * 100.0).round();
    col()
        .key(keys::MAP_MEETING_CARD)
        .w_full()
        .pt(32.0)
        .px(12.0)
        .gap(8.0)
        .child(
            text(format!("Mapping the meeting · {percent:.0}%"))
                .key("map-meeting-title")
                .font(p.tabular(p.k.ty.ui_medium))
                .color(p.muted()),
        )
        .child(
            Progress::new(Some(share))
                .build(p.k)
                .key(keys::MAP_MEETING_PROGRESS)
                .w_full(),
        )
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.cancel_mapping())
                .build(p.k)
                .pressable()
                .key(keys::MAP_MEETING_CANCEL)
                .self_start(),
        )
}
