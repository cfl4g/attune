//! Correcting a saved meeting's transcript by hand
//! ([`attune_core::correction`]).
//!
//! A passage's menu (the secondary press on its row) has Edit Text and
//! Move to, the meeting's other voices and New Speaker. Edit Text, or a
//! double-click on the passage, shows its words in a field in their place:
//! the raw words, fillers too, since the correction rewrites the words the
//! meeting keeps. Return or clicking away saves, Escape keeps the words as
//! they were. The library thread saves the correction and publishes the
//! meeting again; ⌘Z, outside a field, undoes the last correction (or
//! summary edit, [`super::outcomes`]) made on the meeting on screen. A correction that could not be saved shows in
//! the page's notice.
//!
//! Only an Attune meeting whose final transcript is made (or whose final
//! pass failed) is corrected, and not while it records, is continued, has
//! its final pass run or is mapped: then the menu opens with both items
//! greyed out and a double-click does nothing. A field open when that
//! starts closes without saving.

use attune_core::correction::TranscriptEdit;
use attune_core::meeting::Origin;
use attune_core::store::SavedTurn;
use attune_core::transcript::{PassageId, SpeakerId};
use rune::{PointerPress, PopupItem, PopupMenu, TextEdit, Tx};

use super::meeting::Undo;
use super::{MeetingPage, Ui};

/// The passage whose words are in the field, and its turns as the field
/// opened on them: what the correction replaces.
pub(super) struct Correcting {
    pub(super) passage: PassageId,
    seen: Vec<SavedTurn>,
}

impl Ui {
    /// Whether the saved meeting on screen can be corrected now.
    pub(super) fn corrects(&self) -> bool {
        let Some(meeting) = self.meeting().and_then(MeetingPage::saved) else {
            return false;
        };
        meeting.origin == Origin::Attune
            && self.in_use(meeting.id).is_none()
            && !self.maps(meeting.id)
    }

    /// The passage being corrected on the page on screen.
    pub(super) fn correcting(&self) -> Option<PassageId> {
        self.meeting()
            .and_then(|page| page.correcting.as_ref())
            .map(|c| c.passage)
    }

    /// Edit Text: passage `id`'s words in a field in their place, the
    /// caret at their end.
    pub fn start_correction(&mut self, id: PassageId) {
        if !self.corrects() {
            return;
        }
        let Some(page) = self.page_mut() else {
            return;
        };
        let Some(open) = page.open() else {
            return;
        };
        let Some(passage) = open.passages.iter().find(|p| p.id == id) else {
            return;
        };
        let seen = open.meeting.saved_turns(&passage.turns);
        let mut text = TextEdit::new(&passage.final_text);
        let end = text.text.len();
        text.set_selection(end, end);
        text.focused = true;
        page.correcting = Some(Correcting { passage: id, seen });
        self.passage_text = text;
    }

    /// Return, or a click away: saves the words in the field, if they say
    /// something else.
    pub fn finish_correction(&mut self) {
        self.passage_text.focused = false;
        let Some(correcting) = self.page_mut().and_then(|page| page.correcting.take()) else {
            return;
        };
        if let Some(edit) = TranscriptEdit::words(correcting.seen, &self.passage_text.text) {
            self.send_correction(edit, true);
        }
    }

    /// Escape: the field closes, the words as they were.
    pub fn cancel_correction(&mut self) {
        self.passage_text.focused = false;
        if let Some(page) = self.page_mut() {
            page.correcting = None;
        }
    }

    /// Move to: passage `id` was said by `speaker`.
    pub fn move_passage(&mut self, id: PassageId, speaker: SpeakerId) {
        if !self.corrects() {
            return;
        }
        let Some(open) = self.meeting().and_then(MeetingPage::open) else {
            return;
        };
        let Some(passage) = open.passages.iter().find(|p| p.id == id) else {
            return;
        };
        let seen = open.meeting.saved_turns(&passage.turns);
        if let Some(edit) = TranscriptEdit::speaker(seen, speaker) {
            self.send_correction(edit, true);
        }
    }

    /// ⌘Z outside a field: undoes the last correction or summary edit
    /// made on the meeting on screen. False when there is none to undo
    /// here.
    pub fn undo_edit(&mut self) -> bool {
        match self.meeting().and_then(|page| page.undo.as_ref()) {
            Some(Undo::Correction(_)) => self.undo_correction(),
            Some(Undo::Summary(_)) => self.undo_summary_edit(),
            None => false,
        }
    }

    /// Undoes the last correction made on the meeting on screen.
    fn undo_correction(&mut self) -> bool {
        if !self.corrects() {
            return false;
        }
        let Some(Undo::Correction(edit)) = self.page_mut().and_then(|page| page.undo.take()) else {
            return false;
        };
        self.send_correction(edit.undo(), false);
        true
    }

    /// Sends `edit` of the meeting on screen to the library; `undoable`
    /// keeps it for ⌘Z.
    fn send_correction(&mut self, edit: TranscriptEdit, undoable: bool) {
        let library = self.library.clone();
        let Some(page) = self.page_mut() else {
            return;
        };
        page.edit_title = "Transcript not corrected";
        if let Some(library) = library {
            library.correct(page.id, edit.clone());
        }
        page.undo = undoable.then_some(Undo::Correction(edit));
    }

    /// At each poll: a field that lost the keyboard (a click away) saves,
    /// and one whose meeting can no longer be corrected closes. True when
    /// the view must run again.
    pub(super) fn settle_correction(&mut self) -> bool {
        if self.correcting().is_none() {
            return false;
        }
        if !self.corrects() {
            self.cancel_correction();
            return true;
        }
        if !self.passage_text.focused {
            self.finish_correction();
            return true;
        }
        false
    }

    /// Passage `id`'s menu at `press`: Edit Text, and Move to the meeting's
    /// other voices or a new one; greyed out while it cannot be corrected.
    pub(super) fn passage_menu(&mut self, id: PassageId, press: PointerPress, tx: &mut Tx) {
        let Some(page) = self.meeting() else {
            return;
        };
        let Some(open) = page.open() else {
            return;
        };
        let Some(passage) = open.passages.iter().find(|p| p.id == id) else {
            return;
        };
        let can = self.corrects();
        let meeting = &open.meeting;
        let mut voices = PopupMenu::new();
        for voice in page.voices() {
            let theirs = passage.speaker == Some(*voice);
            voices = voices.item(
                PopupItem::new(
                    format!("move-{}", voice.0),
                    meeting.speaker_name(Some(*voice)),
                )
                .checked(theirs)
                .enabled(can && !theirs),
            );
        }
        let new_voice = meeting.new_voice();
        let voices = voices
            .separator()
            .item(PopupItem::new("move-new", "New Speaker").enabled(can));
        let menu = PopupMenu::new()
            .item(PopupItem::new("edit", "Edit Text").enabled(can))
            .submenu_enabled("Move to", voices, can);
        tx.popup_menu(menu, press, move |ui: &mut Ui, picked, _| match picked {
            Some("edit") => ui.start_correction(id),
            Some("move-new") => ui.move_passage(id, new_voice),
            Some(picked) => {
                if let Some(voice) = picked.strip_prefix("move-").and_then(|n| n.parse().ok()) {
                    ui.move_passage(id, SpeakerId(voice));
                }
            }
            None => {}
        });
    }

    /// Passage `n` of the saved meeting on screen in its field, for scenes
    /// and tests.
    pub fn correct_passage(&mut self, n: usize) {
        let id = self
            .meeting()
            .and_then(MeetingPage::open)
            .and_then(|open| open.passages.get(n))
            .map(|p| p.id);
        if let Some(id) = id {
            self.start_correction(id);
        }
    }
}
