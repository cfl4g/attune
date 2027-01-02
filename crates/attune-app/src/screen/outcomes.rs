//! A saved meeting's Outcomes and Summary tabs in the side panel: the
//! outcomes by
//! kind, each with who took it on, when it is due and the times of the
//! passages it came from, a time jumping there; and the summary under its
//! format's headings, its listing sections showing the outcomes of
//! their kind. Both come from `outcomes.json`, which the synthesis writes
//! after the final pass (`attune_agents::Synthesis`), or for an old Swift
//! meeting from what the Swift app wrote. Generate summary has the local
//! model write them, for a meeting
//! that has none or again; until they are written, or when that failed, the
//! tab says so.
//!
//! The person marks an action item done with its box, and from its card's
//! menu edits an outcome (its title, kind, owner and due date in fields in
//! the card, [`OutcomeForm`]), makes an open question an action item (the
//! same fields, the kind set), sends an action item to Reminders, or
//! removes it; the library saves each edit (`Library::edit_outcome`), and
//! the synthesis keeps them when it writes the outcomes again. The live
//! page's carried-over action items take the same fields.
//!
//! A due date shows as said ("by Friday"), with the date that names when
//! it names one, counted from the meeting's day ("by Friday (Fri 13
//! Nov)"). Its field holds the words as said; left so, they stay; a date
//! typed plainly ("14 Nov", "Friday", "2026-11-14", counted from today)
//! replaces them, and under the field the date it will be is spelled out.
//!
//! Send to Reminders adds one action item, or the header's button every
//! open one not sent before, to Reminders (`crate::reminders`); one sent
//! before is sent again only after asking, and refused access says how to
//! allow it. Copy puts the outcomes on the clipboard as Markdown, with an
//! HTML form for apps that paste formatting.
//!
//! The Summary tab's format menu writes the summary again in another
//! format (`Synthesis::summarize`), its outcomes as they are, and makes it
//! the format new meetings are summed up in. Its Copy menu (on the current
//! summary and on each earlier version) puts the shown summary or a short
//! recap with every outcome group on the clipboard as Markdown and HTML.
//!
//! The person edits the summary by its sections: a section the model wrote
//! shows its words in a field in their place, from the pencil beside its
//! heading or a double-click on it, with the voices named. Return or
//! clicking away saves, Escape keeps the words as they were, and ⌘Z
//! outside a field undoes the last edit, as a transcript correction does
//! (`super::correct`). A section that lists outcomes (decisions, action
//! items) has no field: it shows the Outcomes list, where they are edited,
//! so the two never disagree. Each edit is a new version of the summary
//! (`Library::edit_summary`); History lists every version, newest first,
//! with when and how it was made, and shows one, which Restore makes
//! current again as a new version. Writing the summary again, in another
//! format or with Generate summary, over one the person edited or restored
//! asks first: the new one replaces it, and it stays an earlier version.

use std::sync::Arc;

use attune_agents::Synthesis;
use attune_core::actions::{AcceptOutcome, ActionEdit, ActionId, OutcomeResolution, TrackedAction};
use attune_core::date::Day;
use attune_core::export;
use attune_core::meeting::{Origin, SavedMeeting, Status};
use attune_core::meeting_types::MeetingType;
use attune_core::outcomes::{
    Due, Made, Outcome, OutcomeEdit, OutcomeKind, Progress, Revision, SectionBody, SummaryEdit,
    SummaryFormat, SummaryVersion, Written,
};
use attune_core::speakers::with_names;
use rune::{ClipboardContent, Cursor, El, Key, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, Dialog, IconButton, IconButtonVariant,
    Menu as KitMenu, MenuItem, Placement, TextArea, TextInput,
};
use rune_theme_opencode::icons;

use super::meeting::Undo;
use super::{Menu, MenuMotion, Ui, dates, keys, panel};
use crate::reminders::{Reminders, Reply};
use crate::style::{Paint, Pressable, row_time};

/// Which of the two tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pane {
    Outcomes,
    Summary,
}

/// The card whose fields show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Card {
    /// The saved meeting's Outcomes tab, by its number there.
    Saved(usize),
    /// The live Outcomes tab's carried-over items, by number.
    Carried(usize),
}

/// An outcome's card while its fields show (Edit…, Make action item…):
/// the title, owner and due date are `Ui::outcome_text`, `outcome_owner`
/// and `outcome_due`.
pub(super) struct OutcomeForm {
    pub(super) card: Card,
    /// The meeting it is in, and the outcome as the card showed it.
    meeting: Arc<SavedMeeting>,
    seen: Outcome,
    /// When `Some`, edits the authoritative tracked action instead of `outcomes.json`.
    pub(super) tracked: Option<ActionId>,
    pub(super) kind: OutcomeKind,
    /// Each field as it opened: one left so keeps what it showed (a
    /// speaker's reference behind a name, a due date as said).
    title_shown: String,
    owner_shown: String,
    due_shown: String,
    /// The day of the meeting, which a due date as said counts from.
    meeting_day: Day,
}

impl OutcomeForm {
    /// The meeting the outcome is in.
    pub(super) fn meeting_id(&self) -> attune_core::transcript::MeetingId {
        self.meeting.id
    }
}

/// What the Summary tab shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SummaryView {
    /// The current summary.
    #[default]
    Current,
    /// Every version, newest first.
    History,
    /// One version, by its place among them, oldest first.
    Version(usize),
}

/// A section of the current summary while its words are in a field
/// (`Ui::summary_text`).
pub(super) struct SummaryEditing {
    /// The version current when the field opened, which the edit is made
    /// on.
    version: usize,
    pub(super) section: usize,
    /// The words as the field opened on them, voices named: left so, they
    /// save nothing.
    shown: String,
}

/// Writing the summary again over one the person edited or restored:
/// asked first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SummaryQuestion {
    /// Generate summary: the outcomes and the summary written again.
    Generate,
    /// Another format chosen.
    Format(SummaryFormat),
    /// Another meeting type chosen: re-extracts outcomes and rewrites summary.
    Type(MeetingType),
}

/// Send to Reminders on the open meeting's page.
pub(super) enum Sending {
    /// Waiting for Reminders: this many items.
    Waiting(usize),
    /// This many added.
    Added(usize),
    /// Why one could not be added, after this many were.
    Failed(usize, String),
}

/// Send to Reminders' questions.
pub(super) enum ReminderDialog {
    /// The action item was sent before: send it again?
    Again {
        meeting: Arc<SavedMeeting>,
        tracked: Option<ActionId>,
        outcome: Box<Outcome>,
    },
    /// macOS refused access: how to allow it.
    Refused,
}

impl Ui {
    /// Gives the window the synthesis, which Generate summary asks to write
    /// a meeting's outcomes and summary.
    pub fn with_synthesis(mut self, synthesis: Synthesis) -> Self {
        self.intelligence.synthesis_waiting = synthesis.waiting().latest();
        self.intelligence.synthesis = Some(synthesis);
        self
    }

    /// Takes the latest synthesis waiting set; true when it changed.
    /// When a meeting leaves the waiting set, asks the library to rescan so
    /// the updated outcomes show without waiting for the next poll interval.
    pub(super) fn refresh_synthesis(&mut self) -> bool {
        let Some(synthesis) = &self.intelligence.synthesis else {
            return false;
        };
        let latest = synthesis.waiting().latest();
        if latest.revision == self.intelligence.synthesis_waiting.revision {
            return false;
        }
        let finished = self
            .intelligence
            .synthesis_waiting
            .meetings
            .iter()
            .any(|id| !latest.meetings.contains(id))
            || latest.revision
                > self
                    .intelligence
                    .synthesis_waiting
                    .revision
                    .saturating_add(1);
        if finished && let Some(library) = &self.library {
            library.refresh();
        }
        self.intelligence.synthesis_waiting = latest;
        true
    }

    /// Whether `id` currently has a type-switch job queued or in flight.
    pub(super) fn is_synthesis_waiting(&self, id: attune_core::transcript::MeetingId) -> bool {
        self.intelligence.synthesis_waiting.meetings.contains(&id)
    }

    /// Gives the window Send to Reminders.
    pub fn with_reminders(mut self, reminders: Reminders) -> Self {
        self.reminders = Some(reminders);
        self
    }

    /// The local date `meeting` was held on.
    fn meeting_day(&self, meeting: &SavedMeeting) -> Day {
        Day::of(self.calendar.local(meeting.created_at))
    }

    /// Saves the person's `edit` of `seen`, an outcome of the open meeting
    /// as its card showed it, on the library's thread.
    fn edit_outcome(&mut self, seen: Outcome, edit: OutcomeEdit) {
        let meeting = self
            .meeting()
            .and_then(|m| m.open())
            .map(|o| o.meeting.clone());
        if let Some(meeting) = meeting {
            self.edit_outcome_in(&meeting, seen, edit);
        }
    }

    /// Saves `edit` of `seen`, one of `meeting`'s outcomes.
    fn edit_outcome_in(&mut self, meeting: &SavedMeeting, seen: Outcome, edit: OutcomeEdit) {
        self.menu = None;
        if let Some(page) = self.meeting.as_mut() {
            page.edit_title = "Outcome not changed";
        }
        if let Some(library) = &self.library {
            library.edit_outcome(meeting, seen, edit);
        }
    }

    /// Shows `seen`'s fields in `card`, the kind set to `kind` (an open
    /// question's Make action item… sets it), the title's words selected.
    pub(super) fn open_form(
        &mut self,
        card: Card,
        meeting: Arc<SavedMeeting>,
        seen: Outcome,
        kind: OutcomeKind,
        tracked: Option<ActionId>,
    ) {
        self.menu = None;
        let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
        let (effective, meeting_day) = match tracked.and_then(|id| self.catalog.action(id)) {
            Some(action) => (
                action.as_outcome_for(meeting.id),
                action
                    .due_reference_day
                    .unwrap_or_else(|| self.meeting_day(&meeting)),
            ),
            None => (seen.clone(), self.meeting_day(&meeting)),
        };
        let title_shown = named(&effective.title);
        let owner_shown = effective.owner.as_deref().map(named).unwrap_or_default();
        let due_shown = match &effective.due {
            Some(Due::Said(words)) => words.clone(),
            Some(Due::On(day)) => dates::field_day(*day),
            None => String::new(),
        };
        self.outcome_text = TextEdit::new(title_shown.clone());
        self.outcome_text.focused = true;
        self.outcome_owner = TextEdit::new(owner_shown.clone());
        self.outcome_due = TextEdit::new(due_shown.clone());
        self.outcome_form = Some(OutcomeForm {
            card,
            meeting,
            seen: effective,
            tracked,
            kind,
            title_shown,
            owner_shown,
            due_shown,
            meeting_day,
        });
    }

    /// Opens saved card `n`'s fields: Edit… on it, or with `kind` set.
    fn open_saved_form(
        &mut self,
        n: usize,
        seen: Outcome,
        kind: OutcomeKind,
        tracked: Option<ActionId>,
    ) {
        let meeting = self
            .meeting()
            .and_then(|m| m.open())
            .map(|o| o.meeting.clone());
        if let Some(meeting) = meeting {
            self.open_form(Card::Saved(n), meeting, seen, kind, tracked);
        }
    }

    /// The form's kind, from its menu; the title's field takes the keys
    /// again, so Return saves.
    fn choose_form_kind(&mut self, kind: OutcomeKind) {
        self.menu = None;
        if let Some(form) = self.outcome_form.as_mut() {
            form.kind = kind;
            self.outcome_text.focused = true;
        }
    }

    /// The due date the due field gives, or `Err` when it names no date.
    fn form_due(&self, form: &OutcomeForm) -> Result<Option<Due>, ()> {
        let typed = self.outcome_due.text.trim();
        if typed == form.due_shown.trim() {
            return Ok(form.seen.due.clone());
        }
        if typed.is_empty() {
            return Ok(None);
        }
        let today = Day::of(self.calendar.local(self.calendar.now()));
        Day::read(typed, today)
            .map(|day| Some(Due::On(day)))
            .ok_or(())
    }

    /// Saves the fields; a due date that names no date saves nothing, and
    /// the fields stay, saying so.
    fn save_form(&mut self) {
        let Some(form) = self.outcome_form.as_ref() else {
            return;
        };
        let Ok(due) = self.form_due(form) else {
            return;
        };
        let kept = |typed: &str, shown: &str, before: Option<&String>| {
            if typed.trim() == shown.trim() {
                before.cloned()
            } else {
                Some(typed.trim().to_string())
            }
        };
        let revision = Revision {
            kind: form.kind.clone(),
            title: kept(
                &self.outcome_text.text,
                &form.title_shown,
                Some(&form.seen.title),
            )
            .unwrap_or_default(),
            owner: kept(
                &self.outcome_owner.text,
                &form.owner_shown,
                form.seen.owner.as_ref(),
            ),
            due,
        };
        let Some(form) = self.outcome_form.take() else {
            return;
        };
        if let Some(action_id) = form.tracked {
            let due_reference_day = match &revision.due {
                Some(Due::Said(_)) => Some(form.meeting_day),
                _ => None,
            };
            if let Some(library) = &self.library {
                library.edit_action(
                    action_id,
                    ActionEdit::UpdateFromMeeting {
                        title: revision.title,
                        owner: revision.owner,
                        due: revision.due,
                        due_reference_day,
                    },
                );
            }
            return;
        }
        if revision != Revision::of(&form.seen) {
            self.edit_outcome_in(&form.meeting, form.seen, OutcomeEdit::Revise(revision));
        }
    }

    fn cancel_form(&mut self) {
        self.outcome_form = None;
        if self.menu == Some(Menu::OutcomeKind) {
            self.menu = None;
        }
    }

    /// Opens the menu of outcome card `n`, for scenes.
    pub(crate) fn open_outcome_menu(&mut self, n: usize) {
        self.menu = Some(Menu::Outcome(n));
    }

    /// Outcome card `n` of the open meeting, as shown.
    fn shown_outcome(&self, n: usize) -> Option<(Outcome, Option<ActionId>)> {
        let meeting = self.meeting().and_then(|m| m.saved())?;
        let Progress::Written(written) = meeting.progress.as_ref()? else {
            return None;
        };
        displayed_groups(self, meeting, written)
            .into_iter()
            .flat_map(|(_, items)| items)
            .nth(n)
            .map(|item| (item.outcome, item.tracked.map(|t| t.id)))
    }

    /// Shows outcome card `n`'s fields, for scenes.
    pub(crate) fn rewrite_outcome(&mut self, n: usize) {
        if let Some((seen, tracked)) = self.shown_outcome(n) {
            let kind = seen.kind.clone();
            self.open_saved_form(n, seen, kind, tracked);
        }
    }

    /// Shows open question `n`'s fields to make it an action item, for
    /// scenes.
    pub(crate) fn make_action_item(&mut self, n: usize) {
        if let Some((seen, tracked)) = self.shown_outcome(n) {
            self.open_saved_form(n, seen, OutcomeKind::ActionItem, tracked);
        }
    }

    /// Send to Reminders on outcome card `n`, for scenes.
    pub(crate) fn send_outcome(&mut self, n: usize) {
        if let Some((seen, tracked)) = self.shown_outcome(n) {
            self.send_one(tracked, seen);
        }
    }

    /// Accepts one clearly untracked action item from `meeting` into the
    /// durable Actions store. Because the UI already resolved the full meeting
    /// context and ruled out tracked and ambiguous overlaps, marks `force_new`
    /// so a distinct second item on a passage already claimed by another
    /// outcome is accepted while exact ID/field duplicates still deduplicate.
    pub(super) fn accept_outcome(&mut self, meeting: &SavedMeeting, outcome: &Outcome) {
        self.menu = None;
        if let Some(page) = self.meeting.as_mut() {
            page.accept_skipped = None;
        }
        if let Some(library) = &self.library {
            let payload =
                AcceptOutcome::from_meeting(meeting, outcome, self.meeting_day(meeting)).as_new();
            library.accept_action(payload);
        }
    }

    /// Explicitly adds an ambiguous extracted action item as a brand-new
    /// tracked action.
    pub(super) fn accept_outcome_as_new(&mut self, meeting: &SavedMeeting, outcome: &Outcome) {
        self.accept_outcome(meeting, outcome);
    }

    /// Accepts every clear unaccepted action item in `meeting`, skipping any
    /// ambiguous possible duplicates and noting how many were skipped.
    pub(super) fn accept_all_outcomes(
        &mut self,
        meeting: &SavedMeeting,
        outcomes: Vec<Outcome>,
        skipped_ambiguous: usize,
    ) {
        self.menu = None;
        let added = outcomes.len();
        if let Some(page) = self.meeting.as_mut() {
            page.accept_skipped = (skipped_ambiguous > 0).then_some((added, skipped_ambiguous));
        }
        if !outcomes.is_empty()
            && let Some(library) = &self.library
        {
            let day = self.meeting_day(meeting);
            let items = outcomes
                .iter()
                .map(|o| AcceptOutcome::from_meeting(meeting, o, day).as_new())
                .collect();
            library.accept_all_actions(items);
        }
    }

    /// Says `added` items were sent to Reminders, for scenes.
    pub(crate) fn show_sent_to_reminders(&mut self, added: usize) {
        if let Some(page) = self.meeting.as_mut() {
            page.sending = Some(Sending::Added(added));
        }
    }

    /// Shows that Reminders access is refused, for scenes.
    pub(crate) fn show_reminders_refused(&mut self) {
        self.reminder_dialog = Some(ReminderDialog::Refused);
    }

    /// Opens the Summary tab's format menu, with Edit Summary Formats… in it
    /// as the live app has it: for scenes.
    pub(crate) fn open_summary_format_menu(&mut self) {
        self.ensure_formats_window_for_scene();
        self.menu = Some(Menu::SummaryFormat);
    }

    /// Opens the saved meeting's type menu, with Edit Meeting Types… in it
    /// as the live app has it: for scenes.
    pub(crate) fn open_saved_meeting_type_menu(&mut self) {
        self.ensure_types_window_for_scene();
        self.menu = Some(Menu::SavedMeetingType);
    }

    /// Shows carried-over item `n`'s fields, for scenes.
    pub(crate) fn edit_carried(&mut self, n: usize) {
        let carried = self
            .snapshot
            .meeting
            .and_then(|id| self.catalog.carried_over(id));
        if let Some(carried) = carried
            && let Some(seen) = carried.items.get(n).cloned()
        {
            let kind = seen.kind.clone();
            let tracked = carried.tracked_ids.get(n).copied().flatten();
            self.open_form(Card::Carried(n), carried.meeting, seen, kind, tracked);
        }
    }

    /// Puts the open meeting's outcomes on the clipboard: Markdown, and
    /// HTML for apps that paste formatting.
    fn copy_outcomes(&mut self, tx: &mut Tx) {
        let Some(meeting) = self.meeting().and_then(|m| m.saved()) else {
            return;
        };
        let Some(Progress::Written(written)) = &meeting.progress else {
            return;
        };
        let (year, month, day, ..) = self.calendar.local(meeting.created_at).civil();
        let day = format!("{year:04}-{month:02}-{day:02}");
        let markdown = export::outcomes_markdown(meeting, written, &day);
        let html = export::outcomes_html(meeting, written, &day);
        tx.copy_rich(ClipboardContent::new(markdown).with_html(html));
        if let Some(page) = self.meeting.as_mut() {
            page.copied_outcomes = true;
        }
    }

    /// Puts `version` of the open meeting's summary (or the current one) on
    /// the clipboard as Markdown and HTML.
    fn copy_summary(&mut self, version: Option<usize>, tx: &mut Tx) {
        self.copy_summary_with(version, tx, export::summary_markdown, export::summary_html);
    }

    /// Puts a recap of `version` (or the current summary) and every outcome
    /// group on the clipboard as Markdown and HTML.
    fn copy_recap(&mut self, version: Option<usize>, tx: &mut Tx) {
        self.copy_summary_with(version, tx, export::recap_markdown, export::recap_html);
    }

    fn copy_summary_with(
        &mut self,
        version: Option<usize>,
        tx: &mut Tx,
        markdown: fn(&SavedMeeting, &SummaryVersion, Option<&Written>, &str) -> String,
        html: fn(&SavedMeeting, &SummaryVersion, Option<&Written>, &str) -> String,
    ) {
        self.menu = None;
        let Some(meeting) = self.meeting().and_then(|m| m.saved()) else {
            return;
        };
        let Some(summary) = version.map_or_else(|| meeting.summary(), |n| meeting.summaries.get(n))
        else {
            return;
        };
        let written = match &meeting.progress {
            Some(Progress::Written(written)) => Some(written),
            _ => None,
        };
        let (year, month, day, ..) = self.calendar.local(meeting.created_at).civil();
        let day = format!("{year:04}-{month:02}-{day:02}");
        let plain = markdown(meeting, summary, written, &day);
        let rich = html(meeting, summary, written, &day);
        tx.copy_rich(ClipboardContent::new(plain).with_html(rich));
        if let Some(page) = self.meeting.as_mut() {
            page.copied_summary = true;
        }
    }

    /// Has the open meeting's outcomes and summary written now; asks
    /// first over a summary the person edited or restored.
    pub(crate) fn generate_summary(&mut self) {
        if self.asks_before_writing() {
            self.summary_question = Some(SummaryQuestion::Generate);
            return;
        }
        self.write_outcomes_again();
    }

    fn write_outcomes_again(&mut self) {
        let pending = self.meeting().and_then(|page| page.pending_format.clone());
        let meeting = self.meeting().and_then(|m| m.saved()).cloned();
        if let (Some(synthesis), Some(meeting)) = (&self.intelligence.synthesis, meeting) {
            match (&meeting.progress, pending) {
                (None, chosen) => {
                    let format = chosen.unwrap_or_else(|| self.setup.summary_format.clone());
                    synthesis.generate_with_format(&meeting, format);
                }
                (Some(Progress::Failed { .. }), Some(format)) => {
                    synthesis.generate_with_format(&meeting, format);
                }
                _ => synthesis.generate(&meeting),
            }
            if let Some(page) = self.page_mut() {
                page.pending_format = None;
            }
        }
    }

    /// Whether the open meeting's current summary is the person's (edited
    /// or restored), which writing it again replaces: then it asks first.
    fn asks_before_writing(&self) -> bool {
        let Some(meeting) = self.meeting().and_then(|m| m.saved()) else {
            return false;
        };
        matches!(meeting.progress, Some(Progress::Written(_)))
            && meeting.summary().is_some_and(|s| s.made != Made::Written)
    }

    /// The question's Write Again: writes as asked.
    pub(crate) fn confirm_summary_question(&mut self) {
        match self.summary_question.take() {
            Some(SummaryQuestion::Generate) => self.write_outcomes_again(),
            Some(SummaryQuestion::Format(format)) => self.write_summary_as(format),
            Some(SummaryQuestion::Type(meeting_type)) => self.write_meeting_type_as(meeting_type),
            None => {}
        }
    }

    fn close_summary_question(&mut self) {
        self.summary_question = None;
    }

    /// Switches the open saved meeting's type to `meeting_type` and re-runs
    /// synthesis; asks first over a summary the person edited or restored.
    pub(crate) fn choose_saved_meeting_type(&mut self, meeting_type: MeetingType) {
        self.menu = None;
        if self
            .meeting()
            .and_then(|m| m.saved())
            .is_some_and(|m| self.is_synthesis_waiting(m.id))
        {
            return;
        }
        if self.asks_before_writing() {
            self.summary_question = Some(SummaryQuestion::Type(meeting_type));
            return;
        }
        self.write_meeting_type_as(meeting_type);
    }

    fn write_meeting_type_as(&mut self, meeting_type: MeetingType) {
        let meeting = self.meeting().and_then(|m| m.saved()).cloned();
        let synthesis = self.intelligence.synthesis.clone();
        if let (Some(synthesis), Some(meeting)) = (synthesis, meeting) {
            if self.is_synthesis_waiting(meeting.id) {
                return;
            }
            self.cancel_summary_edit();
            synthesis.generate_with_type(&meeting, meeting_type);
            self.refresh_synthesis();
            if let Some(page) = self.page_mut() {
                page.pending_format = None;
            }
        }
    }

    /// Writes the open meeting's summary again in `format`, and makes it
    /// the format new meetings are summed up in; asks first over a summary
    /// the person edited or restored.
    pub(crate) fn choose_summary_format(&mut self, format: SummaryFormat) {
        self.menu = None;
        if self.asks_before_writing() {
            self.summary_question = Some(SummaryQuestion::Format(format));
            return;
        }
        self.write_summary_as(format);
    }

    fn write_summary_as(&mut self, format: SummaryFormat) {
        let meeting = self.meeting().and_then(|m| m.saved());
        if let (Some(synthesis), Some(meeting)) = (&self.intelligence.synthesis, meeting) {
            synthesis.summarize(meeting, format.clone());
        }
        let id = format.id().to_string();
        self.setup.summary_format = format;
        self.setup.changed = true;
        self.remember("the summary format", |s| {
            s.summary_format = Some(id);
        });
    }

    /// Picks `format` on an unsummarized or failed meeting before pressing
    /// Generate summary or Try again, and remembers it as the default.
    fn choose_pending_summary_format(&mut self, format: SummaryFormat) {
        self.menu = None;
        if let Some(page) = self.page_mut() {
            page.pending_format = Some(format.clone());
        }
        let id = format.id().to_string();
        self.setup.summary_format = format;
        self.setup.changed = true;
        self.remember("the summary format", |s| {
            s.summary_format = Some(id);
        });
    }

    /// The format shown in the picker beside Generate summary / Try again on
    /// an unsummarized or failed meeting.
    fn pending_format(&self, meeting: &SavedMeeting) -> SummaryFormat {
        if let Some(chosen) = self.meeting().and_then(|p| p.pending_format.clone()) {
            return chosen;
        }
        if meeting.progress.is_none() {
            self.setup.summary_format.clone()
        } else {
            meeting.brief.summary_format.clone()
        }
    }

    /// The open meeting's current summary, as version `n` of its
    /// versions, while it can be edited: its outcomes written, the summary
    /// not being written again, and the tab showing it.
    fn editable_summary(&self) -> Option<(Arc<SavedMeeting>, usize)> {
        let page = self.meeting()?;
        let meeting = page.open()?.meeting.clone();
        let writing = meeting.brief.summary_format
            != meeting
                .summary()
                .map(|s| s.format.clone())
                .unwrap_or_default();
        let editable = matches!(meeting.progress, Some(Progress::Written(_)))
            && !writing
            && page.summary_view == SummaryView::Current;
        let n = meeting.summaries.len().checked_sub(1)?;
        editable.then_some((meeting, n))
    }

    /// Section `section` of the current summary's words in a field in
    /// their place, voices named, the caret at their end. Only a section
    /// the model wrote has one.
    pub fn start_summary_edit(&mut self, section: usize) {
        let Some((meeting, version)) = self.editable_summary() else {
            return;
        };
        let Some(SectionBody::Written(words)) = meeting
            .summary()
            .and_then(|s| s.sections.get(section))
            .map(|s| &s.body)
        else {
            return;
        };
        let shown = with_names(words, |s| meeting.speaker_name(Some(s)));
        let mut field = TextEdit::new(&shown);
        let end = field.text.len();
        field.set_selection(end, end);
        field.focused = true;
        self.summary_text = field;
        if let Some(page) = self.page_mut() {
            page.summary_editing = Some(SummaryEditing {
                version,
                section,
                shown,
            });
        }
    }

    /// Return, or a click away: saves the words in the field, if they say
    /// something else, as a new version.
    pub fn finish_summary_edit(&mut self) {
        self.summary_text.focused = false;
        let Some(editing) = self.page_mut().and_then(|page| page.summary_editing.take()) else {
            return;
        };
        let typed = self.summary_text.text.trim();
        if typed == editing.shown.trim() {
            return;
        }
        let edit = SummaryEdit::Section {
            section: editing.section,
            text: typed.to_string(),
        };
        self.send_summary_edit(editing.version, edit);
        if let Some(page) = self.page_mut() {
            page.undo = Some(Undo::Summary(editing.version + 1));
        }
    }

    /// Escape: the field closes, the words as they were.
    pub fn cancel_summary_edit(&mut self) {
        self.summary_text.focused = false;
        if let Some(page) = self.page_mut() {
            page.summary_editing = None;
        }
    }

    /// At each poll: a field that lost the keyboard (a click away) saves,
    /// and one whose summary can no longer be edited (written again, or
    /// the tab left for its history) closes. True when the view must run
    /// again.
    pub(super) fn settle_summary_edit(&mut self) -> bool {
        let Some(version) = self
            .meeting()
            .and_then(|page| page.summary_editing.as_ref())
            .map(|editing| editing.version)
        else {
            return false;
        };
        if self.editable_summary().map(|(_, n)| n) != Some(version) {
            self.cancel_summary_edit();
            return true;
        }
        if !self.summary_text.focused {
            self.finish_summary_edit();
            return true;
        }
        false
    }

    /// ⌘Z: the version before the last hand edit made current again, while
    /// that edit is the current summary. False when it is not.
    pub(super) fn undo_summary_edit(&mut self) -> bool {
        let Some(Undo::Summary(edited)) = self.page_mut().and_then(|page| page.undo.take()) else {
            return false;
        };
        let current = self
            .editable_summary()
            .filter(|(meeting, n)| {
                *n == edited && meeting.summary().is_some_and(|s| s.made == Made::Edited)
            })
            .is_some();
        if !current || edited == 0 {
            return false;
        }
        self.send_summary_edit(edited, SummaryEdit::Restore(edited - 1));
        true
    }

    /// Sends `edit`, made as version `seen` was current, to the library.
    fn send_summary_edit(&mut self, seen: usize, edit: SummaryEdit) {
        let library = self.library.clone();
        let Some(page) = self.page_mut() else {
            return;
        };
        page.edit_title = "Summary not changed";
        let Some(meeting) = page.open().map(|o| o.meeting.clone()) else {
            return;
        };
        if let Some(library) = library {
            library.edit_summary(&meeting, seen, edit);
        }
    }

    /// Shows the Summary tab's `view`: the summary, its versions, or one.
    pub fn show_summary(&mut self, view: SummaryView) {
        self.cancel_summary_edit();
        self.menu = None;
        if let Some(page) = self.page_mut() {
            page.summary_view = view;
            page.copied_summary = false;
        }
    }

    /// Restore: version `n` of the open meeting's summary made current
    /// again, as a new version; the tab shows the summary.
    pub fn restore_summary(&mut self, n: usize) {
        let Some(current) = self
            .meeting()
            .and_then(|m| m.saved())
            .and_then(|m| m.summaries.len().checked_sub(1))
        else {
            return;
        };
        if n != current {
            self.send_summary_edit(current, SummaryEdit::Restore(n));
        }
        self.show_summary(SummaryView::Current);
    }

    /// The open action items of the open meeting not yet in Reminders,
    /// agreeing with tracked state where an item is tracked.
    fn unsent(&self) -> Vec<(Option<ActionId>, Outcome)> {
        let Some(meeting) = self.meeting().and_then(|m| m.saved()) else {
            return Vec::new();
        };
        let Some(Progress::Written(written)) = meeting.progress.as_ref() else {
            return Vec::new();
        };
        displayed_action_items(self, meeting, written)
            .into_iter()
            .filter(|item| !item.outcome.done && item.outcome.sent_to_reminders.is_none())
            .map(|item| (item.tracked.map(|t| t.id), item.outcome))
            .collect()
    }

    /// Adds `items`, action items of the open meeting, to Reminders.
    fn send_to_reminders(&mut self, items: Vec<(Option<ActionId>, Outcome)>) {
        self.menu = None;
        let Some(meeting) = self
            .meeting()
            .and_then(|m| m.open())
            .map(|o| o.meeting.clone())
        else {
            return;
        };
        self.send_of(meeting, items);
    }

    fn send_of(&mut self, meeting: Arc<SavedMeeting>, items: Vec<(Option<ActionId>, Outcome)>) {
        let (Some(reminders), false) = (&self.reminders, items.is_empty()) else {
            return;
        };
        let meeting_day = self.meeting_day(&meeting);
        let count = items.len();
        let items = items
            .into_iter()
            .map(|(tracked, o)| {
                let day = tracked
                    .and_then(|id| self.catalog.action(id))
                    .and_then(|a| a.due_reference_day)
                    .unwrap_or(meeting_day);
                let reminder = export::reminder(&meeting, &o, day);
                (tracked, o, reminder)
            })
            .collect();
        reminders.send(meeting, items);
        if let Some(page) = self.meeting.as_mut() {
            page.sending = Some(Sending::Waiting(count));
        }
    }

    /// Send to Reminders on one card: at once, or after asking when it was
    /// sent before.
    fn send_one(&mut self, tracked: Option<ActionId>, outcome: Outcome) {
        self.menu = None;
        if outcome.sent_to_reminders.is_none() {
            return self.send_to_reminders(vec![(tracked, outcome)]);
        }
        let meeting = self
            .meeting()
            .and_then(|m| m.open())
            .map(|o| o.meeting.clone());
        if let Some(meeting) = meeting {
            self.reminder_dialog = Some(ReminderDialog::Again {
                meeting,
                tracked,
                outcome: Box::new(outcome),
            });
        }
    }

    /// The dialog's Send Again.
    fn send_again(&mut self) {
        if let Some(ReminderDialog::Again {
            meeting,
            tracked,
            outcome,
        }) = self.reminder_dialog.take()
        {
            self.send_of(meeting, vec![(tracked, *outcome)]);
        }
    }

    /// Takes what Reminders did: marks each item added as sent, says how
    /// many, or asks the person to allow access. True when the view must
    /// run again.
    pub(super) fn refresh_reminders(&mut self) -> bool {
        let Some(reply) = self.reminders.as_ref().and_then(Reminders::poll) else {
            return false;
        };
        match reply {
            Reply::Added {
                meeting,
                added,
                failed,
            } => {
                let now = self.calendar.now();
                let count = added.len();
                for (tracked, outcome) in added {
                    if let Some(action_id) = tracked {
                        if let Some(library) = &self.library {
                            library.edit_action(action_id, ActionEdit::SentToReminders(now));
                        }
                    } else {
                        self.edit_outcome_in(&meeting, outcome, OutcomeEdit::SentToReminders(now));
                    }
                }
                if let Some(page) = self.meeting.as_mut().filter(|p| p.id == meeting.id) {
                    page.sending = Some(match failed {
                        Some(reason) => Sending::Failed(count, reason),
                        None => Sending::Added(count),
                    });
                }
            }
            Reply::Refused => {
                if let Some(page) = self.meeting.as_mut() {
                    page.sending = None;
                }
                self.reminder_dialog = Some(ReminderDialog::Refused);
            }
        }
        true
    }

    /// Saves the open meeting's outcomes as CSV where the person says.
    pub(super) fn export_outcomes_csv(&mut self, tx: &mut Tx) {
        self.menu = None;
        let Some(meeting) = self
            .meeting()
            .and_then(|m| m.open())
            .map(|o| o.meeting.clone())
        else {
            return;
        };
        let Some(Progress::Written(written)) = meeting.progress.clone() else {
            return;
        };
        let day = self.meeting_day(&meeting);
        let name = format!(
            "{} {day} outcomes.csv",
            meeting.display_title().replace(['/', ':'], "-")
        );
        let options = rune::FileDialogOptions {
            title: "Export outcomes".into(),
            file_name: Some(name),
            ..rune::FileDialogOptions::default()
        }
        .filter("CSV", &["csv"]);
        tx.save_file(options, move |ui: &mut Ui, answer, _| {
            let failed = match answer {
                Ok(Some(path)) => {
                    std::fs::write(&path, export::outcomes_csv(&meeting, &written, day))
                        .err()
                        .map(|error| format!("{}: {error}", path.display()))
                }
                Ok(None) => None,
                Err(error) => Some(error.to_string()),
            };
            if let (Some(reason), Some(page)) = (failed, ui.page_mut()) {
                page.notice = Some(("Outcomes not exported".into(), reason));
            }
        });
    }
}

/// The tab's body; the outcomes' menus go in `layer`.
pub(super) fn pane(ui: &Ui, p: Paint, pane: Pane, layer: &mut Vec<El>) -> Vec<El> {
    let Some(open) = ui.meeting().and_then(|m| m.open()) else {
        return Vec::new();
    };
    let meeting = &*open.meeting;
    let generate = generate(ui, meeting, p, "Generate summary");
    let pending_note = || {
        vec![panel::working_note(
            p,
            keys::OUTCOMES_NOTICE,
            "Writing the outcomes and summary",
            "After the final transcript, on this Mac.",
        )]
    };
    let written = match &meeting.progress {
        Some(Progress::Pending) => return pending_note(),
        Some(Progress::Writing { parts_read, parts }) => {
            return vec![panel::working_note(
                p,
                keys::OUTCOMES_NOTICE,
                "Writing the outcomes and summary",
                &format!("{parts_read} of {parts} parts read"),
            )];
        }
        _ if ui.is_synthesis_waiting(meeting.id) => return pending_note(),
        None => {
            let mut out = vec![panel::empty(
                p,
                "No summary yet",
                "The built-in language model writes the outcomes and a summary from the final transcript, on this Mac.",
            )];
            out.extend(generate_controls(
                ui,
                meeting,
                pane,
                p,
                "Generate summary",
                layer,
            ));
            return out;
        }
        Some(Progress::Failed { reason }) => {
            let mut out = vec![panel::note(
                p,
                keys::OUTCOMES_NOTICE,
                "The outcomes could not be written",
                &format!("{reason}."),
                Some(p.k.c.danger.fg),
            )];
            out.extend(generate_controls(ui, meeting, pane, p, "Try again", layer));
            return out;
        }
        Some(Progress::Written(written)) => written,
    };
    // A long meeting's parts the model could not read, or its summary it
    // could not write: said first, with Try again.
    let mut out = Vec::new();
    if let Some(missing) = &written.missing {
        out.push(panel::note(
            p,
            keys::OUTCOMES_NOTICE,
            "Part of this meeting is missing",
            missing,
            Some(p.k.c.warning.fg),
        ));
        out.extend(self::generate(ui, meeting, p, "Try again"));
    }
    out.extend(match pane {
        Pane::Outcomes => outcomes(ui, &open.meeting, written, p, layer),
        Pane::Summary => summary(ui, meeting, written, p, layer),
    });
    // Written again on demand, under the summary.
    let current = ui
        .meeting()
        .is_none_or(|page| page.summary_view == SummaryView::Current);
    if pane == Pane::Summary && written.missing.is_none() && current {
        out.extend(generate.map(|button| button.mt(8.0)));
    }
    out
}

/// Generate summary (or Try again, `label`), where it can run: with the
/// built-in model, on a meeting whose transcript is final (or whose final
/// pass failed).
fn generate_button(ui: &Ui, meeting: &SavedMeeting, p: Paint, label: &str) -> Option<El> {
    ui.intelligence.synthesis.as_ref()?;
    let ready = matches!(meeting.status, Status::Final | Status::Failed(_));
    let mut button = Button::new(label)
        .variant(ButtonVariant::Neutral)
        .control_size(ControlSize::Small)
        .disabled(!ready);
    if ready {
        button = button.on_press(|ui: &mut Ui| ui.generate_summary());
    }
    Some(button.build(p.k).pressable().key(keys::GENERATE))
}

fn generate(ui: &Ui, meeting: &SavedMeeting, p: Paint, label: &str) -> Option<El> {
    Some(
        row()
            .w_full()
            .child(generate_button(ui, meeting, p, label)?),
    )
}

/// Whether the saved meeting's type picker should show in the Summary and
/// Outcomes panel headers: only for Attune meetings whose transcript is Final
/// or Failed and whose synthesis is not currently running.
fn can_switch_meeting_type(ui: &Ui, meeting: &SavedMeeting) -> bool {
    if ui.intelligence.synthesis.is_none()
        || ui.is_synthesis_waiting(meeting.id)
        || meeting.origin != Origin::Attune
        || !matches!(meeting.status, Status::Final | Status::Failed(_))
    {
        return false;
    }
    match &meeting.progress {
        Some(Progress::Pending | Progress::Writing { .. }) => false,
        Some(Progress::Written(_)) => {
            meeting.brief.summary_format
                == meeting
                    .summary()
                    .map(|s| s.format.clone())
                    .unwrap_or_default()
        }
        None | Some(Progress::Failed { .. }) => true,
    }
}

/// On an unsummarized or failed tab, pairs the meeting type picker (when
/// allowed), the format picker (on Summary), and Generate summary / Try again.
fn generate_controls(
    ui: &Ui,
    meeting: &SavedMeeting,
    pane: Pane,
    p: Paint,
    label: &str,
    layer: &mut Vec<El>,
) -> Option<El> {
    let button = generate_button(ui, meeting, p, label)?;
    let mut controls = row().w_full().gap(8.0).center_y().flex_wrap();
    if pane == Pane::Summary {
        let chosen = ui.pending_format(meeting);
        controls = controls.child(format_menu(ui, &chosen, true, p, layer));
    }
    if can_switch_meeting_type(ui, meeting) {
        controls = controls.child(meeting_type_menu(ui, meeting, p, layer));
    }
    Some(controls.child(button))
}

/// An outcome card ready to render: when `tracked` is `Some`, `outcome` holds
/// the authoritative tracked state rather than the stale meeting extraction.
/// When `possible_matches` is non-empty, the extraction ambiguously overlaps
/// existing tracked action(s) and prompts the user to link or add as new.
struct DisplayedOutcome {
    outcome: Outcome,
    tracked: Option<TrackedAction>,
    possible_matches: Vec<TrackedAction>,
}

/// Resolves all action items for `meeting`: extracted items matched via
/// persistent ID or unambiguous one-to-one evidence match, ambiguous overlaps
/// flagged for user choice, plus any tracked action linked to `meeting` whose
/// original extraction was omitted or reworded on regeneration.
fn displayed_action_items(
    ui: &Ui,
    meeting: &SavedMeeting,
    written: &Written,
) -> Vec<DisplayedOutcome> {
    let extracted: Vec<Outcome> = written.of_kind(&OutcomeKind::ActionItem).cloned().collect();
    let resolution = ui.catalog.resolve_meeting_actions(meeting, &extracted);
    let mut items = Vec::new();
    let mut seen_tracked = std::collections::HashSet::new();
    for (extracted, res) in extracted.into_iter().zip(resolution.outcomes) {
        match res {
            OutcomeResolution::Tracked(tracked) => {
                if seen_tracked.insert(tracked.id) {
                    let mut effective = tracked.as_outcome_for(meeting.id);
                    if effective.evidence.is_empty() {
                        effective.evidence = extracted.evidence;
                    }
                    items.push(DisplayedOutcome {
                        outcome: effective,
                        tracked: Some(tracked.clone()),
                        possible_matches: Vec::new(),
                    });
                }
            }
            OutcomeResolution::Ambiguous(candidates) => {
                items.push(DisplayedOutcome {
                    outcome: extracted,
                    tracked: None,
                    possible_matches: candidates.into_iter().cloned().collect(),
                });
            }
            OutcomeResolution::Untracked => {
                items.push(DisplayedOutcome {
                    outcome: extracted,
                    tracked: None,
                    possible_matches: Vec::new(),
                });
            }
        }
    }
    for tracked in resolution.unmatched_tracked {
        if seen_tracked.insert(tracked.id) {
            items.push(DisplayedOutcome {
                outcome: tracked.as_outcome_for(meeting.id),
                tracked: Some(tracked.clone()),
                possible_matches: Vec::new(),
            });
        }
    }
    items
}

/// Groups every outcome shown for `meeting`, resolving action items against
/// the durable tracked actions store.
fn displayed_groups(
    ui: &Ui,
    meeting: &SavedMeeting,
    written: &Written,
) -> Vec<(OutcomeKind, Vec<DisplayedOutcome>)> {
    let mut groups = Vec::new();
    let action_items = displayed_action_items(ui, meeting, written);
    if !action_items.is_empty() {
        groups.push((OutcomeKind::ActionItem, action_items));
    }
    for (kind, items) in written.groups() {
        if *kind == OutcomeKind::ActionItem {
            continue;
        }
        groups.push((
            kind.clone(),
            items
                .into_iter()
                .map(|o| DisplayedOutcome {
                    outcome: o.clone(),
                    tracked: None,
                    possible_matches: Vec::new(),
                })
                .collect(),
        ));
    }
    groups
}

/// Every outcome by kind: a section per kind, a card per outcome, under the
/// type picker (when allowed), Send to Reminders and Copy.
fn outcomes(
    ui: &Ui,
    meeting: &Arc<SavedMeeting>,
    written: &Written,
    p: Paint,
    layer: &mut Vec<El>,
) -> Vec<El> {
    let show_type = can_switch_meeting_type(ui, meeting);
    let groups = displayed_groups(ui, meeting, written);
    if groups.is_empty() {
        let mut out = Vec::new();
        if show_type {
            out.push(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(meeting_type_menu(ui, meeting, p, layer)),
            );
        }
        out.push(panel::empty(
            p,
            "No outcomes found",
            "The model found no action items, decisions, open questions or risks in this meeting.",
        ));
        return out;
    }
    let page = ui.meeting();
    let copied = page.is_some_and(|page| page.copied_outcomes);
    let copy = IconButton::new(if copied {
        &icons::CHECK_SMALL
    } else {
        &icons::OUTLINE_COPY
    })
    .variant(IconButtonVariant::Ghost)
    .control_size(ControlSize::Small)
    .label(if copied { "Copied" } else { "Copy outcomes" })
    .on_press(|ui: &mut Ui, tx: &mut Tx| ui.copy_outcomes(tx))
    .build(p.k)
    .pressable()
    .key(keys::COPY_OUTCOMES);
    let send = ui.reminders.as_ref().map(|_| {
        let unsent = ui.unsent();
        let sending = page.is_some_and(|page| matches!(page.sending, Some(Sending::Waiting(_))));
        let label = match unsent.len() {
            _ if sending => "Sending to Reminders".to_string(),
            0 => "Every open action item is in Reminders".to_string(),
            1 => "Send the open action item to Reminders".to_string(),
            n => format!("Send {n} open action items to Reminders"),
        };
        let mut button = IconButton::new(&icons::OUTLINE_SHARE)
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label(label)
            .disabled(unsent.is_empty() || sending);
        if !unsent.is_empty() && !sending {
            button = button.on_press(move |ui: &mut Ui| ui.send_to_reminders(unsent.clone()));
        }
        button.build(p.k).pressable().key(keys::SEND_REMINDERS)
    });
    let mut out = Vec::new();
    if show_type {
        out.push(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(meeting_type_menu(ui, meeting, p, layer))
                .child(el().grow(1.0))
                .children(send.clone())
                .child(copy.clone()),
        );
    }
    if let Some(sending) = page.and_then(|page| page.sending.as_ref()) {
        out.push(sending_note(p, sending));
    }
    let day = ui.meeting_day(meeting);
    let mut n = 0;
    for (g, (kind, items)) in groups.into_iter().enumerate() {
        let (unaccepted_clear, ambiguous_count): (Vec<Outcome>, usize) =
            if kind == OutcomeKind::ActionItem {
                let clear = items
                    .iter()
                    .filter(|item| item.tracked.is_none() && item.possible_matches.is_empty())
                    .map(|item| item.outcome.clone())
                    .collect();
                let ambiguous = items
                    .iter()
                    .filter(|item| item.tracked.is_none() && !item.possible_matches.is_empty())
                    .count();
                (clear, ambiguous)
            } else {
                (Vec::new(), 0)
            };
        let mut header = row()
            .key(format!("outcome-group-{g}"))
            .w_full()
            .gap(6.0)
            .center_y()
            .mt(if g == 0 { 0.0 } else { 6.0 })
            .child(panel::section(p, kind.group_title()).mt(0.0))
            .child(
                text(items.len().to_string())
                    .font(p.tabular(p.k.ty.small))
                    .color(p.muted()),
            )
            .child(el().grow(1.0));
        if kind == OutcomeKind::ActionItem && (!unaccepted_clear.is_empty() || ambiguous_count > 0)
        {
            let meeting_for_all = meeting.clone();
            let batch = unaccepted_clear;
            let help = if ambiguous_count == 0 {
                "Add every unaccepted action item to Actions".to_string()
            } else if ambiguous_count == 1 {
                "Add clear action items to Actions (skips 1 possible duplicate)".to_string()
            } else {
                format!(
                    "Add clear action items to Actions (skips {ambiguous_count} possible duplicates)"
                )
            };
            header = header.child(
                Button::new("Accept all")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .help(help)
                    .on_press(move |ui: &mut Ui| {
                        ui.accept_all_outcomes(&meeting_for_all, batch.clone(), ambiguous_count)
                    })
                    .build(p.k)
                    .pressable()
                    .key(keys::ACCEPT_ALL_ACTIONS),
            );
        }
        if g == 0 && !show_type {
            header = header.children(send.clone()).child(copy.clone());
        }
        out.push(header);
        if kind == OutcomeKind::ActionItem
            && ambiguous_count > 0
            && let Some((added, skipped)) = page.and_then(|page| page.accept_skipped)
        {
            let title = if added > 0 {
                format!("Added {added} to Actions, skipped {skipped}")
            } else if skipped == 1 {
                "Skipped 1 possible duplicate".to_string()
            } else {
                format!("Skipped {skipped} possible duplicates")
            };
            out.push(panel::note(
                p,
                keys::ACCEPT_SKIPPED_NOTICE,
                &title,
                "Link each possible match to its existing action or add it as new.",
                Some(p.k.c.warning.fg),
            ));
        }
        for item in items {
            let anchor = item
                .tracked
                .as_ref()
                .and_then(|t| t.due_reference_day)
                .unwrap_or(day);
            let parts = card(meeting, &item.outcome, n, anchor, p);
            let editing = ui
                .outcome_form
                .as_ref()
                .is_some_and(|form| form.card == Card::Saved(n) && form.meeting.id == meeting.id);
            out.push(if editing {
                let Parts { card, times, .. } = parts;
                card.child(form(ui, p, layer)).child(times)
            } else {
                with_menu(
                    ui,
                    meeting,
                    parts,
                    &item.outcome,
                    item.tracked.as_ref(),
                    &item.possible_matches,
                    n,
                    p,
                    layer,
                )
            });
            n += 1;
        }
    }
    out
}

/// What Send to Reminders did, over the outcomes.
fn sending_note(p: Paint, sending: &Sending) -> El {
    let items = |n: usize| {
        if n == 1 {
            "1 action item".to_string()
        } else {
            format!("{n} action items")
        }
    };
    match sending {
        Sending::Waiting(n) => panel::note(
            p,
            keys::REMINDERS_NOTICE,
            "Sending to Reminders",
            &format!("Adding {}…", items(*n)),
            None,
        ),
        Sending::Added(n) => panel::note(
            p,
            keys::REMINDERS_NOTICE,
            "Sent to Reminders",
            &format!("{} added to your default list in Reminders.", items(*n)),
            None,
        ),
        Sending::Failed(n, reason) => panel::note(
            p,
            keys::REMINDERS_NOTICE,
            "Not all sent to Reminders",
            &format!("{} added; the next could not be: {reason}.", items(*n)),
            Some(p.k.c.danger.fg),
        ),
    }
}

/// The card with its menu (Edit…, Make action item…, Send to Reminders,
/// Accept / Link / Tracked, Remove) and, for an action item, its done box in
/// front of the title.
#[allow(clippy::too_many_arguments)]
fn with_menu(
    ui: &Ui,
    meeting: &Arc<SavedMeeting>,
    parts: Parts,
    outcome: &Outcome,
    tracked: Option<&TrackedAction>,
    possible_matches: &[TrackedAction],
    n: usize,
    p: Paint,
    layer: &mut Vec<El>,
) -> El {
    let Parts {
        card,
        title,
        details,
        times,
    } = parts;
    let tracked_id = tracked.map(|t| t.id);
    let edit = outcome.clone();
    let mut menu = KitMenu::new(format!("outcome-menu-{n}"))
        .gutter(4.0)
        .min_width(196.0)
        .open(ui.menu == Some(Menu::Outcome(n)))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(MenuItem::new("Edit…").on_select(move |ui: &mut Ui| {
            let kind = edit.kind.clone();
            ui.open_saved_form(n, edit.clone(), kind, tracked_id)
        }));
    if outcome.kind == OutcomeKind::OpenQuestion {
        let question = outcome.clone();
        menu = menu.item(
            MenuItem::new("Make action item…").on_select(move |ui: &mut Ui| {
                ui.open_saved_form(n, question.clone(), OutcomeKind::ActionItem, None)
            }),
        );
    }
    if outcome.kind == OutcomeKind::ActionItem && ui.reminders.is_some() {
        let item = outcome.clone();
        let label = if outcome.sent_to_reminders.is_some() {
            "Send to Reminders again…"
        } else {
            "Send to Reminders"
        };
        menu = menu.item(
            MenuItem::new(label)
                .on_select(move |ui: &mut Ui| ui.send_one(tracked_id, item.clone())),
        );
    }
    if outcome.kind == OutcomeKind::ActionItem {
        if let Some(action) = tracked {
            let action_id = action.id;
            menu = menu.item(
                MenuItem::new("Show in Actions")
                    .on_select(move |ui: &mut Ui| ui.show_action(action_id)),
            );
            if action.sources.len() > 1 {
                let mid = meeting.id;
                menu = menu.item(
                    MenuItem::new("Unlink from meeting")
                        .on_select(move |ui: &mut Ui| ui.unlink_action_meeting(action_id, mid)),
                );
            }
            menu = menu.item(
                MenuItem::new("Delete action")
                    .danger(true)
                    .on_select(move |ui: &mut Ui| ui.delete_action(action_id)),
            );
        } else {
            let accept_meeting = meeting.clone();
            let accept_item = outcome.clone();
            let link_meeting = meeting.clone();
            let link_item = outcome.clone();
            let suggested_ids: Vec<ActionId> = possible_matches.iter().map(|a| a.id).collect();
            let remove = outcome.clone();
            let ambiguous = !possible_matches.is_empty();
            menu = menu
                .item(
                    MenuItem::new(if ambiguous { "Add as new" } else { "Accept" }).on_select(
                        move |ui: &mut Ui| {
                            if ambiguous {
                                ui.accept_outcome_as_new(&accept_meeting, &accept_item)
                            } else {
                                ui.accept_outcome(&accept_meeting, &accept_item)
                            }
                        },
                    ),
                )
                .item(
                    MenuItem::new("Link to existing action…").on_select(move |ui: &mut Ui| {
                        ui.open_link_action_dialog_with_hints(
                            link_meeting.clone(),
                            link_item.clone(),
                            suggested_ids.clone(),
                        )
                    }),
                )
                .item(
                    MenuItem::new("Remove")
                        .danger(true)
                        .on_select(move |ui: &mut Ui| {
                            ui.edit_outcome(remove.clone(), OutcomeEdit::Remove)
                        }),
                );
        }
    } else {
        let remove = outcome.clone();
        menu = menu.item(
            MenuItem::new("Remove")
                .danger(true)
                .on_select(move |ui: &mut Ui| ui.edit_outcome(remove.clone(), OutcomeEdit::Remove)),
        );
    }
    let menu = menu
        .trigger(
            IconButton::new(&icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Edit or remove")
                .on_press(move |ui: &mut Ui| ui.toggle_menu(Menu::Outcome(n)))
                .build(p.k)
                .pressable()
                .key(format!("outcome-more-{n}")),
        )
        .build_moving(Placement::BottomEnd, p, layer);
    let mut top = row().w_full().gap(8.0);
    if outcome.kind == OutcomeKind::ActionItem {
        let seen = outcome.clone();
        let done = outcome.done;
        top = top.child(
            // Named on the element: a kit label, even hidden, leaves its
            // column's gap before the title.
            Checkbox::new(done)
                .on_toggle(move |ui: &mut Ui| {
                    if let Some(action_id) = tracked_id {
                        ui.toggle_action_done(action_id, !done);
                    } else {
                        ui.edit_outcome(seen.clone(), OutcomeEdit::Done(!done));
                    }
                })
                .build(p.k)
                .label("Done")
                .help(if done {
                    "Mark as not done"
                } else {
                    "Mark as done"
                })
                .key(format!("outcome-done-{n}"))
                .mt(2.0),
        );
    }
    let footer = if outcome.kind == OutcomeKind::ActionItem {
        let mut bar = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(times.grow(1.0).shrink());
        if let Some(action) = tracked {
            let action_id = action.id;
            let label = if action.sources.len() > 1 {
                format!("Tracked · {} meetings", action.sources.len())
            } else {
                "Tracked".to_string()
            };
            bar = bar.child(
                row()
                    .key(format!("outcome-tracked-{n}"))
                    .role("button")
                    .label(label.clone())
                    .help("Show in Actions")
                    .gap(4.0)
                    .center_y()
                    .px(6.0)
                    .py(2.0)
                    .radius(p.k.radius.sm)
                    .fill(p.k.c.layer_02)
                    .cursor(Cursor::Pointer)
                    .on_press(move |ui: &mut Ui| ui.show_action(action_id))
                    .pressable()
                    .child(
                        icon(&icons::CHECK_SMALL, 12.0)
                            .color(p.accent())
                            .a11y_hidden(),
                    )
                    .child(
                        text(label)
                            .font(p.k.ty.small_medium)
                            .color(p.accent())
                            .a11y_hidden(),
                    ),
            );
        } else if !possible_matches.is_empty() {
            let accept_meeting = meeting.clone();
            let accept_item = outcome.clone();
            let link_meeting = meeting.clone();
            let link_item = outcome.clone();
            let suggested_ids: Vec<ActionId> = possible_matches.iter().map(|a| a.id).collect();
            bar = bar
                .child(
                    Button::new("Link…")
                        .icon(&crate::icons::LINK)
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Link to existing tracked action")
                        .on_press(move |ui: &mut Ui| {
                            ui.open_link_action_dialog_with_hints(
                                link_meeting.clone(),
                                link_item.clone(),
                                suggested_ids.clone(),
                            )
                        })
                        .build(p.k)
                        .pressable()
                        .key(format!("outcome-link-{n}")),
                )
                .child(
                    Button::new("Add as new")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Add as a new tracked action")
                        .on_press(move |ui: &mut Ui| {
                            ui.accept_outcome_as_new(&accept_meeting, &accept_item)
                        })
                        .build(p.k)
                        .pressable()
                        .key(format!("outcome-accept-{n}")),
                );
        } else {
            let accept_meeting = meeting.clone();
            let accept_item = outcome.clone();
            let link_meeting = meeting.clone();
            let link_item = outcome.clone();
            bar = bar
                .child(
                    IconButton::new(&crate::icons::LINK)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("Link to existing action")
                        .help("Link to existing action")
                        .on_press(move |ui: &mut Ui| {
                            ui.open_link_action_dialog(link_meeting.clone(), link_item.clone())
                        })
                        .build(p.k)
                        .pressable()
                        .key(format!("outcome-link-{n}")),
                )
                .child(
                    Button::new("Accept")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Add to Actions")
                        .on_press(move |ui: &mut Ui| {
                            ui.accept_outcome(&accept_meeting, &accept_item)
                        })
                        .build(p.k)
                        .pressable()
                        .key(format!("outcome-accept-{n}")),
                );
        }
        bar
    } else {
        times
    };
    let possible_note = (!possible_matches.is_empty()).then(|| {
        let label = if possible_matches.len() == 1 {
            format!(
                "May be the same as \u{201C}{}\u{201D}",
                possible_matches[0].title
            )
        } else {
            format!(
                "May be the same as {} tracked actions",
                possible_matches.len()
            )
        };
        text(label)
            .key(format!("outcome-possible-dup-{n}"))
            .font(p.k.ty.small_medium)
            .color(p.k.c.warning.fg)
            .wrap()
    });
    card.child(top.child(title.grow(1.0).shrink()).child(menu))
        .children(details)
        .children(possible_note)
        .child(footer)
}

/// The fields of the card being edited, in its title's place: the kind,
/// the title, and for an action item who takes it on and when it is due,
/// the due date spelled out under its field; Save and Cancel. Return
/// saves, Escape cancels.
pub(super) fn form(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let Some(form) = ui.outcome_form.as_ref() else {
        return el();
    };
    let field = |edit: &TextEdit,
                 label: &str,
                 placeholder: &str,
                 key: &str,
                 pick: fn(&mut Ui) -> &mut TextEdit| {
        TextInput::new(edit)
            .label(label)
            .placeholder(placeholder)
            .width(None)
            .on_edit(pick)
            .on_submit(|ui: &mut Ui, _| ui.save_form())
            .on_key(|ui: &mut Ui, event, _| {
                let escape = event.key == Key::Escape;
                if escape {
                    ui.cancel_form();
                }
                escape
            })
            .build(p.k)
            .key(key)
    };
    let mut kinds: Vec<OutcomeKind> = OutcomeKind::CORE.to_vec();
    for kind in [&form.seen.kind, &form.kind] {
        if !kinds.contains(kind) {
            kinds.push(kind.clone());
        }
    }
    let mut menu = KitMenu::new(keys::OUTCOME_KIND)
        .gutter(4.0)
        .min_width(180.0)
        .open(ui.menu == Some(Menu::OutcomeKind))
        .on_close(|ui: &mut Ui| ui.menu = None);
    for kind in kinds {
        let checked = kind == form.kind;
        menu = menu.item(
            MenuItem::new(kind.label())
                .checked(checked)
                .on_select(move |ui: &mut Ui| ui.choose_form_kind(kind.clone())),
        );
    }
    let kind = menu
        .trigger(super::setup::trigger(
            p,
            form.kind.label().to_string(),
            "What kind of outcome it is",
            Menu::OutcomeKind,
            keys::OUTCOME_KIND,
        ))
        .build_moving(Placement::BottomStart, p, layer);
    let mut fields = col().w_full().gap(6.0);
    if form.tracked.is_none() {
        fields = fields.child(row().w_full().child(kind));
    }
    fields = fields.child(field(
        &ui.outcome_text,
        "Outcome",
        "What the meeting came to",
        keys::OUTCOME_FIELD,
        |ui| &mut ui.outcome_text,
    ));
    if form.kind == OutcomeKind::ActionItem {
        let (hint, valid) = due_hint(ui, form);
        // The kit's labels are for assistive tech only; these two fields
        // say what they hold above them.
        let caption = |words: &str| {
            text(words.to_string())
                .font(p.k.ty.small_medium)
                .color(p.muted())
                .mt(2.0)
                .a11y_hidden()
        };
        fields = fields
            .child(caption("Owner"))
            .child(field(
                &ui.outcome_owner,
                "Owner",
                "Who takes it on",
                keys::OUTCOME_OWNER,
                |ui| &mut ui.outcome_owner,
            ))
            .child(caption("Due"))
            .child(field(
                &ui.outcome_due,
                "Due",
                "A date, as 14 Nov or Friday",
                keys::OUTCOME_DUE,
                |ui| &mut ui.outcome_due,
            ))
            .child(
                text(hint)
                    .key(keys::OUTCOME_DUE_HINT)
                    .font(p.k.ty.small)
                    .color(if valid { p.muted() } else { p.k.c.danger.fg })
                    .wrap(),
            );
    }
    fields.child(
        row()
            .gap(6.0)
            .child(
                Button::new("Save")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Small)
                    .on_press(|ui: &mut Ui| ui.save_form())
                    .build(p.k)
                    .pressable()
                    .key(keys::OUTCOME_SAVE),
            )
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|ui: &mut Ui| ui.cancel_form())
                    .build(p.k)
                    .pressable()
                    .key(keys::OUTCOME_CANCEL),
            ),
    )
}

/// What the due field will save, spelled out, and whether it can: the
/// words as said and the date they name, the date typed, no due date, or
/// that what is typed names no date.
fn due_hint(ui: &Ui, form: &OutcomeForm) -> (String, bool) {
    let typed = ui.outcome_due.text.trim();
    if typed.is_empty() {
        return ("No due date".into(), true);
    }
    if typed == form.due_shown.trim() {
        return match &form.seen.due {
            Some(Due::Said(words)) => match Day::read(words, form.meeting_day) {
                Some(day) => (
                    format!("As said in the meeting: {}", dates::long_day(day)),
                    true,
                ),
                None => ("As said in the meeting; it names no date".into(), true),
            },
            Some(Due::On(day)) => (dates::long_day(*day), true),
            None => (String::new(), true),
        };
    }
    match ui.form_due(form) {
        Ok(Some(Due::On(day))) => (dates::long_day(day), true),
        _ => (
            "Not a date: type one as 14 Nov, Friday or 2026-11-14".into(),
            false,
        ),
    }
}

/// An outcome's card in pieces: the card, its title (muted once done),
/// for an action item who and by when, and the times it was said, each
/// jumping there.
struct Parts {
    card: El,
    title: El,
    details: Option<El>,
    times: El,
}

fn card(meeting: &SavedMeeting, outcome: &Outcome, n: usize, day: Day, p: Paint) -> Parts {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let card = p.card_subtle(
        col()
            .key(format!("outcome-{n}"))
            .w_full()
            .px(11.0)
            .py(9.0)
            .gap(5.0)
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak),
    );
    let title = text(named(&outcome.title))
        .key(format!("outcome-title-{n}"))
        .font(p.k.ty.ui_medium)
        .color(if outcome.done { p.muted() } else { p.strong() })
        .wrap();
    let details: Vec<String> = [
        outcome.owner.as_deref().map(named),
        due_text(outcome, day),
        outcome
            .sent_to_reminders
            .is_some()
            .then(|| "In Reminders".to_string()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let details = (!details.is_empty()).then(|| {
        text(details.join(" · "))
            .key(format!("outcome-detail-{n}"))
            .font(p.k.ty.small_medium)
            .color(p.text())
            .wrap()
    });
    let mut times = row().w_full().gap(6.0).center_y().flex_wrap();
    let mut seen_times = std::collections::HashSet::new();
    for (i, start) in outcome.evidence.iter().copied().enumerate() {
        let label = row_time(start.as_secs_f64());
        if !seen_times.insert(label.clone()) {
            continue;
        }
        times = times.child(
            text(label)
                .key(format!("outcome-at-{n}-{i}"))
                .font(p.tabular(p.k.ty.small))
                .color(p.accent())
                .cursor(Cursor::Pointer)
                .help("Jump to where this was said")
                .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(start, tx))
                .pressable(),
        );
    }
    Parts {
        card,
        title,
        details,
        times,
    }
}

/// When an outcome is due, as its card and the summary show it: a date
/// set, "Due Fri 13 Nov"; words as said, with the date they name counted
/// from `meeting_day` when they name one, "by Friday (Fri 13 Nov)".
pub(super) fn due_text(outcome: &Outcome, meeting_day: Day) -> Option<String> {
    let (year, ..) = meeting_day.civil();
    match outcome.due.as_ref()? {
        Due::On(day) => Some(format!("Due {}", dates::short_day(*day, year))),
        Due::Said(words) => Some(match Day::read(words, meeting_day) {
            Some(day) => format!("{words} ({})", dates::short_day(day, year)),
            None => words.clone(),
        }),
    }
}

/// The Summary tab as its view says: the summary, every version of it,
/// or one of them.
fn summary(
    ui: &Ui,
    meeting: &SavedMeeting,
    written: &Written,
    p: Paint,
    layer: &mut Vec<El>,
) -> Vec<El> {
    let view = ui
        .meeting()
        .map_or(SummaryView::Current, |page| page.summary_view);
    match view {
        SummaryView::History => history(ui, meeting, p),
        SummaryView::Version(n) => match meeting.summaries.get(n) {
            Some(version) => {
                let mut out = vec![version_header(ui, meeting, n, p, layer)];
                out.extend(sections(ui, meeting, written, version, false, p));
                out
            }
            None => history(ui, meeting, p),
        },
        SummaryView::Current => current_summary(ui, meeting, written, p, layer),
    }
}

/// The format menu, History and Copy, then the current summary's sections in
/// order. While it is written again in another format, or after that
/// failed, a note says so over the summary there is.
fn current_summary(
    ui: &Ui,
    meeting: &SavedMeeting,
    written: &Written,
    p: Paint,
    layer: &mut Vec<El>,
) -> Vec<El> {
    let mut out = Vec::new();
    let asked = &meeting.brief.summary_format;
    let writing = *asked
        != meeting
            .summary()
            .map(|s| s.format.clone())
            .unwrap_or_default();
    let has_summary = meeting.summary().is_some();
    let show_type = can_switch_meeting_type(ui, meeting);
    let mut bar = row().w_full().gap(6.0).center_y();
    if ui.intelligence.synthesis.is_some() {
        bar = bar.child(format_menu(ui, asked, false, p, layer));
    }
    if show_type {
        bar = bar.child(meeting_type_menu(ui, meeting, p, layer));
    }
    bar = bar.child(el().grow(1.0));
    if meeting.summaries.len() > 1 {
        bar = bar.child(
            IconButton::new(&crate::icons::CLOCK)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Earlier versions")
                .on_press(|ui: &mut Ui| ui.show_summary(SummaryView::History))
                .build(p.k)
                .pressable()
                .key(keys::SUMMARY_HISTORY),
        );
    }
    if has_summary {
        bar = bar.child(copy_summary_menu(ui, None, p, layer));
    }
    if show_type
        || ui.intelligence.synthesis.is_some()
        || meeting.summaries.len() > 1
        || has_summary
    {
        out.push(bar);
    }
    if writing {
        out.push(panel::working_note(
            p,
            keys::SUMMARY_NOTICE,
            &format!("Writing the summary as {}", asked.name()),
            "The outcomes stay as they are.",
        ));
    } else if let Some(failed) = &written.summary_failed {
        out.push(panel::note(
            p,
            keys::SUMMARY_NOTICE,
            "The summary was not written again",
            failed,
            Some(p.k.c.danger.fg),
        ));
    }
    match meeting.summary() {
        Some(current) => out.extend(sections(ui, meeting, written, current, !writing, p)),
        None => out.push(panel::empty(
            p,
            "No summary",
            "The model wrote nothing under this format's sections.",
        )),
    }
    out
}

/// `version`'s sections in order; a listing section shows its kind's
/// outcomes as they are now and is left out when there are none. With
/// `editable`, a section the model wrote has its pencil, and a
/// double-click on it, to edit it; the one being edited is a field.
fn sections(
    ui: &Ui,
    meeting: &SavedMeeting,
    written: &Written,
    version: &SummaryVersion,
    editable: bool,
    p: Paint,
) -> Vec<El> {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let day = ui.meeting_day(meeting);
    let editing = ui
        .meeting()
        .and_then(|page| page.summary_editing.as_ref())
        .filter(|_| editable)
        .map(|editing| editing.section);
    let mut out = Vec::new();
    let mut shown = 0;
    for (n, section) in version.sections.iter().enumerate() {
        let lines: Vec<String> = match &section.body {
            SectionBody::Written(text) => text
                .lines()
                .map(|line| line.trim().replace("**", ""))
                .filter(|line| !line.is_empty())
                .map(|line| named(&line))
                .collect(),
            SectionBody::Outcomes(kind) => {
                if *kind == OutcomeKind::ActionItem {
                    displayed_action_items(ui, meeting, written)
                        .into_iter()
                        .map(|item| {
                            let anchor = item
                                .tracked
                                .as_ref()
                                .and_then(|t| t.due_reference_day)
                                .unwrap_or(day);
                            format!("- {}", listed(&item.outcome, kind, anchor, &named))
                        })
                        .collect()
                } else {
                    written
                        .of_kind(kind)
                        .map(|o| format!("- {}", listed(o, kind, day, &named)))
                        .collect()
                }
            }
        };
        let own = matches!(section.body, SectionBody::Written(_));
        let field = editing == Some(n);
        if lines.is_empty() && !field {
            continue;
        }
        let mut heading = row().w_full().gap(6.0).center_y();
        if !section.title.is_empty() {
            heading = heading.child(
                text(section.title.clone())
                    .key(format!("summary-title-{n}"))
                    .font(p.k.ty.ui_medium)
                    .color(p.strong())
                    .wrap()
                    .grow(1.0)
                    .shrink(),
            );
        } else {
            heading = heading.child(el().grow(1.0));
        }
        if editable && own && !field {
            heading = heading.child(
                IconButton::new(&icons::PENCIL_LINE)
                    .variant(IconButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .label(if section.title.is_empty() {
                        "Edit".to_string()
                    } else {
                        format!("Edit {}", section.title)
                    })
                    .on_press(move |ui: &mut Ui| ui.start_summary_edit(n))
                    .build(p.k)
                    .pressable()
                    .key(format!("summary-edit-{n}")),
            );
        }
        let mut block = col()
            .key(format!("summary-section-{n}"))
            .w_full()
            .gap(4.0)
            .child(heading.mt(if shown == 0 { 0.0 } else { 8.0 }));
        if field {
            block = block.child(summary_field(ui, p));
        } else {
            let mut body = col().w_full().gap(4.0);
            for (i, line) in lines.iter().enumerate() {
                body = body.child(markdown_line(line, p).key(format!("summary-line-{n}-{i}")));
            }
            if editable && own {
                body = body.on_double_press(move |ui: &mut Ui| ui.start_summary_edit(n));
            }
            block = block.child(body);
        }
        out.push(block);
        shown += 1;
    }
    if shown == 0 {
        out.push(panel::empty(
            p,
            "No summary",
            "The model wrote nothing under this format's sections.",
        ));
    }
    out
}

/// A section's words in a field: Return saves, Escape keeps them as they
/// were.
fn summary_field(ui: &Ui, p: Paint) -> El {
    TextArea::new(&ui.summary_text)
        .label("Summary section")
        .width(None)
        .auto_grow(2, 16)
        .spellcheck(true)
        .on_edit(|ui: &mut Ui| &mut ui.summary_text)
        .on_key(|ui: &mut Ui, event, _| match event.key {
            Key::Enter if !event.mods.shift => {
                ui.finish_summary_edit();
                true
            }
            Key::Escape => {
                ui.cancel_summary_edit();
                true
            }
            _ => false,
        })
        .build(p.k)
        .key(keys::SUMMARY_FIELD)
}

/// How `version` was made, as History names it: "Written as Brief",
/// "Edited by hand", "Restored from 14:02".
fn made(ui: &Ui, meeting: &SavedMeeting, version: &SummaryVersion) -> String {
    match version.made {
        Made::Written => format!("Written as {}", version.format.name()),
        Made::Edited => "Edited by hand".into(),
        Made::Restored { from } => match meeting.summaries.get(from) {
            Some(earlier) => format!("Restored from {}", when(ui, earlier)),
            None => "Restored".into(),
        },
    }
}

/// When `version` was made, local: "14:02" today, else "Fri 13 Nov,
/// 14:02"; "the first summary" for one from before versions were kept.
fn when(ui: &Ui, version: &SummaryVersion) -> String {
    let Some(at) = version.at else {
        return "the first summary".into();
    };
    let local = ui.calendar.local(at);
    if dates::day_of(local) == ui.calendar.today() {
        return dates::time_of_day(local);
    }
    let (year, ..) = local.civil();
    let day = attune_core::date::Day::of(local);
    format!(
        "{}, {}",
        dates::short_day(day, year),
        dates::time_of_day(local)
    )
}

/// Every version of the summary, newest first, each with how and when it
/// was made; the current one says so. One opens it.
fn history(ui: &Ui, meeting: &SavedMeeting, p: Paint) -> Vec<El> {
    let header = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            IconButton::new(&icons::ARROW_LEFT)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Back to the summary")
                .on_press(|ui: &mut Ui| ui.show_summary(SummaryView::Current))
                .build(p.k)
                .pressable()
                .key(keys::SUMMARY_BACK),
        )
        .child(
            text("Earlier versions")
                .key("summary-history-title")
                .font(p.k.ty.ui_medium)
                .color(p.strong()),
        );
    let current = meeting.summaries.len().saturating_sub(1);
    let c = p.k.c;
    let rows = meeting
        .summaries
        .iter()
        .enumerate()
        .rev()
        .map(|(n, version)| {
            let detail = match version.at {
                Some(_) => when(ui, version),
                None => "Before versions were kept".into(),
            };
            let mut line = row().w_full().gap(6.0).center_y().child(
                text(made(ui, meeting, version))
                    .key(format!("summary-version-made-{n}"))
                    .font(p.k.ty.ui)
                    .color(p.text())
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            );
            if n == current {
                line = line.child(
                    text("Current")
                        .key(format!("summary-version-current-{n}"))
                        .font(p.k.ty.small_medium)
                        .color(p.muted()),
                );
            }
            col()
                .key(format!("summary-version-{n}"))
                .role("button")
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(2.0)
                .radius(p.k.radius.md)
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .focus_ring(2.0, -2.0, c.border_focus)
                .cursor(Cursor::Pointer)
                .on_press(move |ui: &mut Ui| ui.show_summary(SummaryView::Version(n)))
                .pressable()
                .child(line)
                .child(
                    text(detail)
                        .key(format!("summary-version-when-{n}"))
                        .font(p.tabular(p.k.ty.small))
                        .color(p.muted()),
                )
        });
    std::iter::once(header).chain(rows).collect()
}

/// Over one version: back to the list, how and when it was made, Restore
/// unless it is the current one, and Copy.
fn version_header(ui: &Ui, meeting: &SavedMeeting, n: usize, p: Paint, layer: &mut Vec<El>) -> El {
    let Some(version) = meeting.summaries.get(n) else {
        return el();
    };
    let current = n + 1 == meeting.summaries.len();
    let title = col()
        .grow(1.0)
        .shrink()
        .gap(2.0)
        .child(
            text(made(ui, meeting, version))
                .key("summary-version-title")
                .font(p.k.ty.ui_medium)
                .color(p.strong())
                .truncate(),
        )
        .child(
            text(if current {
                "Current".to_string()
            } else {
                match version.at {
                    Some(_) => when(ui, version),
                    None => "Before versions were kept".into(),
                }
            })
            .key("summary-version-detail")
            .font(p.tabular(p.k.ty.small))
            .color(p.muted()),
        );
    let mut header = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .mb(4.0)
        .child(
            IconButton::new(&icons::ARROW_LEFT)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Back to earlier versions")
                .on_press(|ui: &mut Ui| ui.show_summary(SummaryView::History))
                .build(p.k)
                .pressable()
                .key(keys::SUMMARY_BACK),
        )
        .child(title);
    if !current {
        header = header.child(
            Button::new("Restore")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(move |ui: &mut Ui| ui.restore_summary(n))
                .build(p.k)
                .pressable()
                .key(keys::SUMMARY_RESTORE),
        );
    }
    header.child(copy_summary_menu(ui, Some(n), p, layer))
}

/// The Summary tab's Copy menu: copies `version` (or the current summary)
/// as a full summary or a short recap with every outcome group.
fn copy_summary_menu(ui: &Ui, version: Option<usize>, p: Paint, layer: &mut Vec<El>) -> El {
    let copied = ui.meeting().is_some_and(|page| page.copied_summary);
    KitMenu::new(keys::COPY_SUMMARY)
        .gutter(4.0)
        .min_width(160.0)
        .open(ui.menu == Some(Menu::SummaryCopy))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(
            MenuItem::new("Summary")
                .on_select_tx(move |ui: &mut Ui, tx: &mut Tx| ui.copy_summary(version, tx)),
        )
        .item(
            MenuItem::new("Recap")
                .on_select_tx(move |ui: &mut Ui, tx: &mut Tx| ui.copy_recap(version, tx)),
        )
        .trigger(
            IconButton::new(if copied {
                &icons::CHECK_SMALL
            } else {
                &icons::OUTLINE_COPY
            })
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label(if copied { "Copied" } else { "Copy summary" })
            .on_press(|ui: &mut Ui| ui.toggle_menu(Menu::SummaryCopy))
            .build(p.k)
            .pressable()
            .key("copy-summary-button"),
        )
        .build_moving(Placement::BottomEnd, p, layer)
}

/// A saved meeting's type menu: built-in types, then the person's own, then
/// Edit Meeting Types…. Picking a different type re-extracts outcomes and
/// rewrites the summary while keeping the meeting's summary format and edited
/// outcomes.
fn meeting_type_menu(ui: &Ui, meeting: &SavedMeeting, p: Paint, layer: &mut Vec<El>) -> El {
    let current = &meeting.brief.meeting_type;
    let mut menu = KitMenu::new(keys::MEETING_TYPE)
        .gutter(4.0)
        .min_width(188.0)
        .max_width(196.0)
        .open(ui.menu == Some(Menu::SavedMeetingType))
        .on_close(|ui: &mut Ui| ui.menu = None);
    let item = |choice: MeetingType| {
        let checked = choice.id == current.id;
        let same = choice == *current;
        MenuItem::new(choice.name.clone())
            .checked(checked)
            .on_select(move |ui: &mut Ui| {
                if !same {
                    ui.choose_saved_meeting_type(choice.clone());
                } else {
                    ui.menu = None;
                }
            })
    };
    for choice in MeetingType::built_in() {
        menu = menu.item(item(choice));
    }
    let own = ui.own_meeting_types();
    if !own.is_empty() {
        menu = menu.separator();
    }
    for choice in own {
        menu = menu.item(item(choice.clone()));
    }
    if ui.has_types_window() {
        menu = menu.separator().item(
            MenuItem::new("Edit Meeting Types…").on_select(|ui: &mut Ui| ui.show_meeting_types()),
        );
    }
    menu.trigger(
        super::setup::trigger(
            p,
            current.name.clone(),
            "Meeting type: switching re-extracts outcomes and rewrites the summary",
            Menu::SavedMeetingType,
            keys::MEETING_TYPE,
        )
        .shrink(),
    )
    .build_moving(Placement::BottomStart, p, layer)
}

/// The summary's format menu: built-in formats, then the person's custom
/// formats, then Edit Summary Formats…. When `pending` is true (unsummarized
/// or failed meeting), picking a format stores it for Generate summary / Try
/// again; otherwise picking one rewrites the summary in that format.
fn format_menu(ui: &Ui, asked: &SummaryFormat, pending: bool, p: Paint, layer: &mut Vec<El>) -> El {
    let mut menu = KitMenu::new(keys::SUMMARY_FORMAT)
        .gutter(4.0)
        .min_width(240.0)
        .max_width(240.0)
        .open(ui.menu == Some(Menu::SummaryFormat))
        .on_close(|ui: &mut Ui| ui.menu = None);
    let item = |choice: SummaryFormat| {
        let desc = choice.description();
        let checked = choice.id() == asked.id();
        let same = choice == *asked;
        let mut entry = MenuItem::new(choice.name().to_string())
            .checked(checked)
            .on_select(move |ui: &mut Ui| {
                if pending {
                    ui.choose_pending_summary_format(choice.clone());
                } else if !same {
                    ui.choose_summary_format(choice.clone());
                } else {
                    ui.menu = None;
                }
            });
        if !desc.is_empty() {
            entry = entry.description(desc);
        }
        entry
    };
    for format in SummaryFormat::BUILT_IN {
        menu = menu.item(item(format));
    }
    let own = ui.own_summary_formats();
    if !own.is_empty() {
        menu = menu.separator();
    }
    for format in own {
        menu = menu.item(item(SummaryFormat::Custom(format.clone())));
    }
    if ui.has_formats_window() {
        menu = menu.separator().item(
            MenuItem::new("Edit Summary Formats…")
                .on_select(|ui: &mut Ui| ui.show_summary_formats()),
        );
    }
    let help = if pending {
        "How the summary will be written"
    } else {
        "How the summary is written: choosing another writes it again, and new meetings are written so"
    };
    menu.trigger(
        super::setup::trigger(
            p,
            asked.name().to_string(),
            help,
            Menu::SummaryFormat,
            keys::SUMMARY_FORMAT,
        )
        .shrink(),
    )
    .build_moving(Placement::BottomStart, p, layer)
}

/// Writing the summary again over the person's: the question, while open.
pub(super) fn summary_dialog(ui: &Ui, p: Paint, layer: &mut Vec<El>) {
    let Some(question) = &ui.summary_question else {
        return;
    };
    let before = layer.len();
    let (title, detail) = match question {
        SummaryQuestion::Generate => (
            "Write the outcomes and summary again?".to_string(),
            "The summary you changed is replaced by a new one and kept as an earlier version. \
             The outcomes you changed stay.",
        ),
        SummaryQuestion::Format(format) => (
            format!("Write the summary as {}?", format.name()),
            "The summary you changed is replaced by a new one and kept as an earlier version.",
        ),
        SummaryQuestion::Type(meeting_type) => (
            format!("Switch meeting type to {}?", meeting_type.name),
            "The summary you changed is replaced by a new one and kept as an earlier version. \
             The outcomes you changed stay.",
        ),
    };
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
                .on_press(|ui: &mut Ui| ui.close_summary_question())
                .build(p.k)
                .pressable()
                .key(keys::SUMMARY_AGAIN_CANCEL),
        )
        .child(
            Button::new("Write Again")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.confirm_summary_question())
                .build(p.k)
                .pressable()
                .key(keys::SUMMARY_AGAIN_CONFIRM),
        );
    Dialog::new(keys::SUMMARY_AGAIN_DIALOG, title)
        .open(true)
        .fit()
        .width(420.0)
        .on_close(|ui: &mut Ui| ui.close_summary_question())
        // In the body, not the kit's description, which does not wrap.
        .child(
            text(detail)
                .key("summary-again-detail")
                .font(p.k.ty.ui)
                .color(p.muted())
                .wrap()
                .px(16.0),
        )
        .child(footer)
        .build(p.k, layer);
    super::project::modal_motion(p, layer, before);
}

/// An outcome in a summary's listing section: the title, and for an
/// action item who takes it on and by when, as its card says them.
fn listed(
    outcome: &Outcome,
    kind: &OutcomeKind,
    day: Day,
    named: &dyn Fn(&str) -> String,
) -> String {
    let mut line = named(&outcome.title);
    if *kind == OutcomeKind::ActionItem {
        if let Some(owner) = &outcome.owner {
            line.push_str(&format!(" — {}", named(owner)));
        }
        if let Some(due) = due_text(outcome, day) {
            line.push_str(&format!(" · {due}"));
        }
    }
    line
}

/// Send to Reminders' dialogs: send again, or how to allow access.
pub(super) fn dialog(ui: &Ui, p: Paint, layer: &mut Vec<El>) {
    let Some(dialog) = &ui.reminder_dialog else {
        return;
    };
    let before = layer.len();
    let close = |ui: &mut Ui| ui.reminder_dialog = None;
    let detail = |words: String| {
        text(words)
            .key("reminder-detail")
            .font(p.k.ty.ui)
            .color(p.muted())
            .wrap()
            .px(16.0)
    };
    let buttons = |primary: El| {
        row()
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .center_y()
            .child(el().grow(1.0))
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(close)
                    .build(p.k)
                    .pressable()
                    .key(keys::REMINDER_CANCEL),
            )
            .child(primary)
    };
    match dialog {
        ReminderDialog::Again {
            meeting, outcome, ..
        } => {
            let title = with_names(&outcome.title, |s| meeting.speaker_name(Some(s)));
            Dialog::new(keys::REMINDER_DIALOG, "Send to Reminders again?")
                .open(true)
                .fit()
                .width(420.0)
                .on_close(close)
                .child(detail(format!(
                    "\u{201C}{title}\u{201D} was sent to Reminders before. Sending it again adds a second reminder."
                )))
                .child(buttons(
                    Button::new("Send Again")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.send_again())
                        .build(p.k)
                        .pressable()
                        .key(keys::REMINDER_AGAIN),
                ))
                .build(p.k, layer);
        }
        ReminderDialog::Refused => {
            let app = crate::shell::app_name();
            Dialog::new(keys::REMINDER_DIALOG, "Reminders access is off")
                .open(true)
                .fit()
                .width(420.0)
                .on_close(close)
                .child(detail(format!(
                    "{app} can only add the action items once you allow it. In System Settings, open Privacy & Security, then Reminders, and turn on {app}. Then send them again."
                )))
                .child(buttons(
                    Button::new("Open System Settings")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| {
                            ui.reminder_dialog = None;
                            crate::shell::open_url(crate::reminders::SETTINGS_URL);
                        })
                        .build(p.k)
                        .pressable()
                        .key(keys::REMINDER_SETTINGS),
                ))
                .build(p.k, layer);
        }
    }
    super::project::modal_motion(p, layer, before);
}

/// One line of the model's Markdown: a bullet with its dot, a heading in
/// the body's weight, else a paragraph.
fn markdown_line(line: &str, p: Paint) -> El {
    let bullet = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("• "));
    if let Some(item) = bullet {
        return row()
            .w_full()
            .gap(6.0)
            .child(text("•").font(p.k.ty.ui).color(p.muted()).a11y_hidden())
            .child(
                text(item.to_string())
                    .font(p.k.ty.ui)
                    .color(p.text())
                    .wrap()
                    .shrink(),
            );
    }
    if let Some(heading) = line
        .starts_with('#')
        .then(|| line.trim_start_matches('#').trim_start())
    {
        return text(heading.to_string())
            .font(p.k.ty.small_medium)
            .color(p.strong())
            .wrap();
    }
    text(line.to_string())
        .font(p.k.ty.ui)
        .color(p.text())
        .wrap()
}
