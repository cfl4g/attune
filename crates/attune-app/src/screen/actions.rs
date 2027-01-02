//! The Actions page: one list of tracked actions across every meeting.
//!
//! Shows open actions by default, with a toggle to see completed ones, a
//! project filter, and quick text filtering. Each row shows its completion
//! checkbox, text, owner, due date, project and source meetings. Clicking a
//! source opens that meeting at the cited passage when known; a removed
//! meeting is labeled unavailable rather than shown as a dead link.
//!
//! Also renders the "Link to existing action" dialog opened from a meeting's
//! Outcomes tab so a later meeting can attach itself to an existing tracked
//! action.

use std::sync::Arc;

use attune_core::actions::{
    ActionEdit, ActionId, ActionSource, DismissId, DismissOutcome, NewAction, TrackedAction,
};
use attune_core::date::Day;
use attune_core::library::{DismissedReviewItem, ReviewItem, ReviewMeeting, fold};
use attune_core::meeting::SavedMeeting;
use attune_core::outcomes::{Due, Outcome};
use attune_core::time::StreamTime;
use attune_core::topics::passage_at;
use attune_core::transcript::MeetingId;
use rune::{Cursor, El, Key, ScrollSpec, TextEdit, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, Dialog, IconButton, IconButtonVariant,
    Menu as KitMenu, MenuItem, Placement, TextInput,
};
use rune_theme_opencode::icons;
use uuid::Uuid;

use super::{Menu, MenuMotion, Page, Ui, dates, keys, outcomes, panel};
use crate::style::{Paint, Pressable, metrics, row_time};

/// Starting point: render the newest 5 meetings with unaccepted action items
/// first, revealing 10 older meetings per press so libraries with many old
/// meetings stay fast and scannable.
const INITIAL_REVIEW_MEETINGS: usize = 5;
const REVIEW_MEETINGS_STEP: usize = 10;
/// Starting point for the collapsible Dismissed restore list.
const INITIAL_DISMISSED_ITEMS: usize = 10;
const DISMISSED_ITEMS_STEP: usize = 20;

/// Which completion state the Actions list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusFilter {
    #[default]
    Open,
    Completed,
}

/// Which project the Actions list filters by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectFilter {
    #[default]
    All,
    None,
    Project(Uuid),
}

pub(super) enum FormMode {
    Add,
    Edit {
        id: ActionId,
        due_shown: String,
        existing_due: Option<Due>,
        due_reference_day: Option<Day>,
    },
}

pub(super) struct ActionForm {
    pub mode: FormMode,
    pub title: TextEdit,
    pub owner: TextEdit,
    pub due: TextEdit,
    pub project: Option<Uuid>,
}

/// Dialog opened from a meeting's Outcomes tab to attach an extracted action
/// item to an existing tracked action.
pub(super) struct LinkDialog {
    pub meeting: Arc<SavedMeeting>,
    pub outcome: Outcome,
    pub search: TextEdit,
    /// Candidate tracked actions that ambiguously overlap this outcome, shown
    /// first and badged so the user can link directly without searching.
    pub suggested: Vec<ActionId>,
}

pub(super) struct ActionsPage {
    pub status: StatusFilter,
    pub project: ProjectFilter,
    pub query: TextEdit,
    pub form: Option<ActionForm>,
    pub link_dialog: Option<LinkDialog>,
    /// Whether the "To review" section is collapsed.
    pub review_collapsed: bool,
    /// Maximum number of meeting groups currently shown in "To review".
    pub review_limit: usize,
    /// Most recent dismissal for immediate 1-click Undo.
    pub last_dismissed: Option<(DismissId, String)>,
    /// Notice when Accept all on a review meeting skipped ambiguous items:
    /// `(meeting, added, skipped)`.
    pub review_skipped: Option<(MeetingId, usize, usize)>,
    /// Whether the collapsible "Dismissed" restore footer is expanded.
    pub dismissed_open: bool,
    /// Maximum number of dismissed items shown when expanded.
    pub dismissed_limit: usize,
}

impl Default for ActionsPage {
    fn default() -> Self {
        ActionsPage {
            status: StatusFilter::default(),
            project: ProjectFilter::default(),
            query: TextEdit::default(),
            form: None,
            link_dialog: None,
            review_collapsed: false,
            review_limit: INITIAL_REVIEW_MEETINGS,
            last_dismissed: None,
            review_skipped: None,
            dismissed_open: false,
            dismissed_limit: INITIAL_DISMISSED_ITEMS,
        }
    }
}

impl Ui {
    /// Opens the Actions page.
    pub fn show_actions(&mut self) {
        self.menu = None;
        self.details = None;
        if self.page != Page::Actions {
            self.actions.last_dismissed = None;
            self.actions.review_skipped = None;
        }
        self.page = Page::Actions;
    }

    /// Opens the Actions page focused on `action`'s status bucket (Open or Completed).
    pub fn show_action(&mut self, id: ActionId) {
        self.show_actions();
        if let Some(action) = self.catalog.action(id) {
            self.actions.status = if action.done {
                StatusFilter::Completed
            } else {
                StatusFilter::Open
            };
            self.actions.project = ProjectFilter::All;
            self.actions.query = TextEdit::new("");
        }
    }

    /// Sets the Actions page status filter (Open / Completed).
    pub fn set_actions_status(&mut self, status: StatusFilter) {
        self.menu = None;
        self.actions.status = status;
    }

    /// Sets the Actions page project filter.
    pub fn set_actions_project_filter(&mut self, filter: ProjectFilter) {
        self.menu = None;
        self.actions.project = filter;
        self.actions.review_limit = INITIAL_REVIEW_MEETINGS;
        self.actions.review_skipped = None;
    }

    /// Sets the Actions page filter text directly (for tests and scenes).
    pub fn set_actions_query(&mut self, query: &str) {
        self.actions.query = TextEdit::new(query);
    }

    /// Collapses or expands the "To review" section on the Actions page.
    pub fn toggle_actions_review(&mut self) {
        self.menu = None;
        self.actions.review_collapsed = !self.actions.review_collapsed;
    }

    /// Reveals the next page of older meetings in "To review".
    pub fn show_more_review_meetings(&mut self) {
        self.menu = None;
        self.actions.review_limit = self
            .actions
            .review_limit
            .saturating_add(REVIEW_MEETINGS_STEP);
    }

    /// Collapses or expands the "Dismissed" restore footer on the Actions page.
    pub fn toggle_actions_dismissed(&mut self) {
        self.menu = None;
        self.actions.dismissed_open = !self.actions.dismissed_open;
    }

    /// Reveals more dismissed items in the restore list.
    pub fn show_more_dismissed_reviews(&mut self) {
        self.menu = None;
        self.actions.dismissed_limit = self
            .actions
            .dismissed_limit
            .saturating_add(DISMISSED_ITEMS_STEP);
    }

    /// Opens a meeting referenced from "To review".
    pub fn open_review_meeting(&mut self, meeting: MeetingId) {
        self.open_meeting(meeting, None);
    }

    /// Accepts one action item from "To review" via the existing accept path.
    pub(super) fn accept_review_item(&mut self, meeting_id: MeetingId, outcome: Outcome) {
        let Some(open) = self.catalog.open(meeting_id) else {
            return;
        };
        self.actions.review_skipped = None;
        self.accept_outcome(&open.meeting, &outcome);
    }

    /// Accepts every clear unaccepted action item for one meeting in
    /// "To review", skipping ambiguous overlaps and recording any skip notice.
    pub(super) fn accept_all_review_meeting(
        &mut self,
        meeting_id: MeetingId,
        clear: Vec<Outcome>,
        skipped_ambiguous: usize,
    ) {
        let Some(open) = self.catalog.open(meeting_id) else {
            return;
        };
        self.actions.review_skipped =
            (skipped_ambiguous > 0).then_some((meeting_id, clear.len(), skipped_ambiguous));
        self.accept_all_outcomes(&open.meeting, clear, skipped_ambiguous);
    }

    /// Opens the existing "Link to existing action" dialog for an ambiguous
    /// item in "To review".
    pub(super) fn link_review_item(
        &mut self,
        meeting_id: MeetingId,
        outcome: Outcome,
        suggested: Vec<ActionId>,
    ) {
        let Some(open) = self.catalog.open(meeting_id) else {
            return;
        };
        self.actions.review_skipped = None;
        self.open_link_action_dialog_with_hints(open.meeting, outcome, suggested);
    }

    /// Dismisses an action item from "To review" and stores it for immediate Undo.
    pub(super) fn dismiss_review_item(&mut self, meeting_id: MeetingId, outcome: Outcome) {
        self.menu = None;
        let Some(open) = self.catalog.open(meeting_id) else {
            return;
        };
        let payload = DismissOutcome::from_meeting(&open.meeting, &outcome);
        self.actions.last_dismissed = Some((payload.id, payload.title.clone()));
        if let Some(library) = &self.library {
            library.dismiss_outcome(payload);
        }
    }

    /// Undoes the most recent dismissal from "To review".
    pub fn undo_dismiss_review(&mut self) {
        self.menu = None;
        let Some((id, _)) = self.actions.last_dismissed.take() else {
            return;
        };
        if let Some(library) = &self.library {
            library.undismiss_outcome(id);
        }
    }

    /// Clears the inline Undo banner without restoring the dismissed item.
    pub fn clear_dismiss_undo(&mut self) {
        self.actions.last_dismissed = None;
    }

    /// Restores a previously dismissed item from the Dismissed footer.
    pub fn restore_dismissed_review(&mut self, id: DismissId) {
        self.menu = None;
        if self
            .actions
            .last_dismissed
            .as_ref()
            .is_some_and(|(last, _)| *last == id)
        {
            self.actions.last_dismissed = None;
        }
        if let Some(library) = &self.library {
            library.undismiss_outcome(id);
        }
    }

    /// Opens the inline form to add a manual action on the Actions page.
    pub fn start_add_action(&mut self) {
        if self.catalog.actions_error.is_some() {
            return;
        }
        self.menu = None;
        let default_project = match self.actions.project {
            ProjectFilter::Project(id) => Some(id),
            ProjectFilter::All | ProjectFilter::None => None,
        };
        let mut title = TextEdit::new("");
        title.focused = true;
        self.actions.status = StatusFilter::Open;
        self.actions.form = Some(ActionForm {
            mode: FormMode::Add,
            title,
            owner: TextEdit::new(""),
            due: TextEdit::new(""),
            project: default_project,
        });
    }

    /// Opens the inline edit form for tracked action `id` on the Actions page.
    pub fn start_edit_action(&mut self, id: ActionId) {
        self.menu = None;
        let Some(action) = self.catalog.action(id).cloned() else {
            return;
        };
        let due_shown = match &action.due {
            Some(Due::Said(words)) => words.clone(),
            Some(Due::On(day)) => dates::field_day(*day),
            None => String::new(),
        };
        let mut title = TextEdit::new(action.title);
        title.focused = true;
        self.actions.form = Some(ActionForm {
            mode: FormMode::Edit {
                id,
                due_shown: due_shown.clone(),
                existing_due: action.due,
                due_reference_day: action.due_reference_day,
            },
            title,
            owner: TextEdit::new(action.owner.unwrap_or_default()),
            due: TextEdit::new(due_shown),
            project: action.project,
        });
    }

    pub(super) fn choose_action_form_project(&mut self, project: Option<Uuid>) {
        self.menu = None;
        if let Some(form) = self.actions.form.as_mut() {
            form.project = project;
        }
    }

    pub(super) fn cancel_action_form(&mut self) {
        self.actions.form = None;
        if self.menu == Some(Menu::ActionFormProject) {
            self.menu = None;
        }
    }

    fn parse_action_form_due(&self, form: &ActionForm) -> Result<(Option<Due>, Option<Day>), ()> {
        let typed = form.due.text.trim();
        if let FormMode::Edit {
            due_shown,
            existing_due,
            due_reference_day,
            ..
        } = &form.mode
            && typed == due_shown.trim()
        {
            return Ok((existing_due.clone(), *due_reference_day));
        }
        if typed.is_empty() {
            return Ok((None, None));
        }
        let today = Day::of(self.calendar.local(self.calendar.now()));
        Day::read(typed, today)
            .map(|day| (Some(Due::On(day)), None))
            .ok_or(())
    }

    pub(super) fn save_action_form(&mut self) {
        let Some(form) = self.actions.form.as_ref() else {
            return;
        };
        let title = form.title.text.trim().to_string();
        if title.is_empty() {
            return;
        }
        let Ok((due, due_reference_day)) = self.parse_action_form_due(form) else {
            return;
        };
        let owner = {
            let trimmed = form.owner.text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let project = form.project;
        let Some(form) = self.actions.form.take() else {
            return;
        };
        if self.menu == Some(Menu::ActionFormProject) {
            self.menu = None;
        }
        let Some(library) = &self.library else {
            return;
        };
        match form.mode {
            FormMode::Add => {
                library.add_action(NewAction {
                    title,
                    owner,
                    due,
                    due_reference_day,
                    project,
                });
            }
            FormMode::Edit { id, .. } => {
                library.edit_action(
                    id,
                    ActionEdit::Update {
                        title,
                        owner,
                        due,
                        due_reference_day,
                        project,
                    },
                );
            }
        }
    }

    /// Toggles completion of tracked action `id`.
    pub fn toggle_action_done(&mut self, id: ActionId, done: bool) {
        self.menu = None;
        if let Some(library) = &self.library {
            library.set_action_done(id, done);
        }
    }

    /// Deletes tracked action `id`.
    pub fn delete_action(&mut self, id: ActionId) {
        self.menu = None;
        if matches!(
            &self.actions.form,
            Some(ActionForm {
                mode: FormMode::Edit { id: editing, .. },
                ..
            }) if *editing == id
        ) {
            self.actions.form = None;
        }
        if let Some(library) = &self.library {
            library.delete_action(id);
        }
    }

    /// Unlinks `meeting` from tracked action `id`.
    pub fn unlink_action_meeting(&mut self, id: ActionId, meeting: MeetingId) {
        self.menu = None;
        if let Some(library) = &self.library {
            library.edit_action(id, ActionEdit::UnlinkMeeting(meeting));
        }
    }

    /// Opens the source meeting of a tracked action, jumping to the cited
    /// passage when known.
    pub fn open_action_source(&mut self, meeting: MeetingId, evidence: Option<StreamTime>) {
        let Some(open) = self.catalog.open(meeting) else {
            return;
        };
        let passage = evidence.and_then(|at| passage_at(&open.passages, at));
        self.open_meeting(meeting, passage);
    }

    /// Opens the "Link to existing action" dialog for `outcome` in `meeting`.
    pub(super) fn open_link_action_dialog(&mut self, meeting: Arc<SavedMeeting>, outcome: Outcome) {
        self.open_link_action_dialog_with_hints(meeting, outcome, Vec::new());
    }

    /// Opens the "Link to existing action" dialog with `suggested` candidates
    /// listed first.
    pub(super) fn open_link_action_dialog_with_hints(
        &mut self,
        meeting: Arc<SavedMeeting>,
        outcome: Outcome,
        suggested: Vec<ActionId>,
    ) {
        self.menu = None;
        let mut search = TextEdit::new("");
        search.focused = true;
        self.actions.link_dialog = Some(LinkDialog {
            meeting,
            outcome,
            search,
            suggested,
        });
    }

    /// Attaches the dialog's meeting outcome to existing tracked action `id`.
    pub(super) fn confirm_link_action(&mut self, id: ActionId) {
        let Some(dialog) = self.actions.link_dialog.take() else {
            return;
        };
        if let Some(page) = self.meeting.as_mut() {
            page.accept_skipped = None;
        }
        self.actions.review_skipped = None;
        let source =
            ActionSource::from_outcome(&dialog.meeting, &dialog.outcome, self.calendar.now());
        if let Some(library) = &self.library {
            library.link_action(id, source);
        }
    }

    pub(super) fn close_link_action_dialog(&mut self) {
        self.actions.link_dialog = None;
    }

    /// Count of currently open tracked actions (for the sidebar badge).
    pub(super) fn open_actions_count(&self) -> usize {
        self.catalog.actions.iter().filter(|a| !a.done).count()
    }
}

/// The Actions page mounted in the main raised panel.
pub(super) fn page(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let open_count = ui.catalog.actions.iter().filter(|a| !a.done).count();
    let done_count = ui.catalog.actions.len().saturating_sub(open_count);
    let unreadable = ui.catalog.actions_error.is_some();

    let header = row()
        .key("actions-header")
        .w_full()
        .h(metrics::PANE_HEADER_H)
        .px(metrics::GUTTER)
        .gap(10.0)
        .center_y()
        .child(
            text("Actions")
                .key("actions-title")
                .role("heading")
                .level(1)
                .font(p.k.ty.body_medium)
                .color(p.strong()),
        )
        .child(el().grow(1.0))
        .child(
            Button::new("Add action")
                .icon(&icons::PLUS)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(unreadable)
                .on_press(|ui: &mut Ui| ui.start_add_action())
                .build(p.k)
                .pressable()
                .key(keys::ACTIONS_ADD),
        );

    let open_label = if open_count > 0 {
        format!("Open ({open_count})")
    } else {
        "Open".into()
    };
    let done_label = if done_count > 0 {
        format!("Completed ({done_count})")
    } else {
        "Completed".into()
    };

    let status_controls = row()
        .gap(4.0)
        .center_y()
        .child(
            Button::new(open_label)
                .variant(if ui.actions.status == StatusFilter::Open {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::GhostMuted
                })
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.set_actions_status(StatusFilter::Open))
                .build(p.k)
                .pressable()
                .key(keys::ACTIONS_FILTER_OPEN),
        )
        .child(
            Button::new(done_label)
                .variant(if ui.actions.status == StatusFilter::Completed {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::GhostMuted
                })
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.set_actions_status(StatusFilter::Completed))
                .build(p.k)
                .pressable()
                .key(keys::ACTIONS_FILTER_COMPLETED),
        );

    let project_filter = project_filter_menu(ui, p, layer);
    let search_field = TextInput::new(&ui.actions.query)
        .label("Filter actions")
        .placeholder("Filter actions")
        .leading_icon(&icons::MAGNIFYING_GLASS)
        .width(Some(240.0))
        .on_edit(|ui: &mut Ui| &mut ui.actions.query)
        .build(p.k)
        .key(keys::ACTIONS_SEARCH);

    let controls = row()
        .key("actions-controls")
        .w_full()
        .px(metrics::GUTTER)
        .pb(12.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(status_controls)
        .child(project_filter)
        .child(el().grow(1.0))
        .child(search_field);

    col()
        .key(keys::ACTIONS_PAGE)
        .w_full()
        .h_full()
        .child(header)
        .child(controls)
        .child(el().h(p.hair).w_full().fill(p.k.c.border_weak))
        .child(body(ui, p, layer))
}

fn project_filter_menu(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let current = ui.actions.project;
    let label = match current {
        ProjectFilter::All => "All projects".to_string(),
        ProjectFilter::None => "No project".to_string(),
        ProjectFilter::Project(id) => ui
            .catalog
            .projects
            .iter()
            .find(|proj| proj.id == id)
            .map(|proj| proj.name.clone())
            .unwrap_or_else(|| "All projects".to_string()),
    };
    let mut menu = KitMenu::new(keys::ACTIONS_PROJECT_FILTER)
        .gutter(4.0)
        .min_width(180.0)
        .open(ui.menu == Some(Menu::ActionsProjectFilter))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(
            MenuItem::new("All projects")
                .checked(current == ProjectFilter::All)
                .on_select(|ui: &mut Ui| ui.set_actions_project_filter(ProjectFilter::All)),
        )
        .item(
            MenuItem::new("No project")
                .checked(current == ProjectFilter::None)
                .on_select(|ui: &mut Ui| ui.set_actions_project_filter(ProjectFilter::None)),
        );
    if !ui.catalog.projects.is_empty() {
        menu = menu.separator();
    }
    for project in ui.catalog.projects.iter() {
        let id = project.id;
        menu = menu.item(
            MenuItem::new(project.name.clone())
                .checked(current == ProjectFilter::Project(id))
                .on_select(move |ui: &mut Ui| {
                    ui.set_actions_project_filter(ProjectFilter::Project(id))
                }),
        );
    }
    menu.trigger(super::setup::trigger(
        p,
        label,
        "Filter by project",
        Menu::ActionsProjectFilter,
        keys::ACTIONS_PROJECT_FILTER,
    ))
    .build_moving(Placement::BottomStart, p, layer)
}

fn body(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let today = Day::of(ui.calendar.local(ui.calendar.now()));
    let (this_year, ..) = today.civil();
    let visible = filtered_actions(ui, today);
    let adding = matches!(
        ui.actions.form.as_ref().map(|f| &f.mode),
        Some(FormMode::Add)
    );
    let show_review_area =
        ui.actions.status == StatusFilter::Open && ui.catalog.actions_error.is_none();
    let review_groups = if show_review_area {
        filtered_review_meetings(ui)
    } else {
        Vec::new()
    };
    let review_item_count: usize = review_groups.iter().map(|g| g.items.len()).sum();
    let dismissed_items = if show_review_area {
        filtered_dismissed_reviews(ui)
    } else {
        Vec::new()
    };
    let has_undo = show_review_area && ui.actions.last_dismissed.is_some();
    let has_review_content = review_item_count > 0 || !dismissed_items.is_empty() || has_undo;

    let mut column = col().w_full().max_w(metrics::COLUMN_MAX).gap(8.0);

    if let Some(error) = &ui.catalog.actions_error {
        column = column.child(panel::note(
            p,
            keys::ACTIONS_ERROR,
            "Actions could not be read",
            &format!("{error}. Existing data was not overwritten."),
            Some(p.k.c.danger.fg),
        ));
    }

    if adding {
        column = column.child(action_form_card(ui, p, layer));
    }

    if visible.is_empty() && !adding {
        if ui.catalog.actions_error.is_none() {
            let empty_title = if !ui.catalog.loaded {
                "Loading…"
            } else if !ui.actions.query.text.trim().is_empty()
                || ui.actions.project != ProjectFilter::All
            {
                "No matching actions"
            } else if ui.actions.status == StatusFilter::Completed {
                "No completed actions"
            } else {
                "No open actions"
            };
            if !has_review_content {
                return col()
                    .key(keys::EMPTY)
                    .w_full()
                    .grow(1.0)
                    .center()
                    .pb(40.0)
                    .child(
                        text(empty_title)
                            .key("empty-title")
                            .font(p.k.ty.body_medium)
                            .color(p.muted()),
                    );
            }
            let mut empty_block = col()
                .key(keys::EMPTY)
                .w_full()
                .center()
                .py(18.0)
                .gap(4.0)
                .child(
                    text(empty_title)
                        .key("empty-title")
                        .font(p.k.ty.body_medium)
                        .color(p.muted()),
                );
            if review_item_count > 0 {
                let count_label = if review_item_count == 1 {
                    "1 action item waiting in To review".to_string()
                } else {
                    format!("{review_item_count} action items waiting in To review")
                };
                if ui.actions.review_collapsed {
                    empty_block = empty_block.child(
                        row()
                            .key(keys::ACTIONS_EMPTY_REVIEW_HINT)
                            .gap(6.0)
                            .center_y()
                            .child(text(count_label).font(p.k.ty.small).color(p.faint()))
                            .child(
                                Button::new("Show")
                                    .variant(ButtonVariant::Ghost)
                                    .control_size(ControlSize::Small)
                                    .on_press(|ui: &mut Ui| ui.toggle_actions_review())
                                    .build(p.k)
                                    .pressable()
                                    .key(keys::ACTIONS_EMPTY_REVIEW_SHOW),
                            ),
                    );
                } else {
                    empty_block = empty_block.child(
                        text(format!("{count_label} below"))
                            .key(keys::ACTIONS_EMPTY_REVIEW_HINT)
                            .font(p.k.ty.small)
                            .color(p.faint()),
                    );
                }
            }
            column = column.child(empty_block);
        }
    } else {
        for action in visible {
            let editing = matches!(
                ui.actions.form.as_ref().map(|f| &f.mode),
                Some(FormMode::Edit { id, .. }) if *id == action.id
            );
            if editing {
                column = column.child(action_form_card(ui, p, layer));
            } else {
                column = column.child(action_card(ui, action, today, this_year, p, layer));
            }
        }
    }

    if has_review_content {
        column = column.child(el().h(p.hair).w_full().fill(p.k.c.border_weak).my(6.0));
        column = column.child(review_section(
            ui,
            &review_groups,
            review_item_count,
            &dismissed_items,
            this_year,
            p,
        ));
    }

    col()
        .key(keys::ACTIONS_LIST)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .py(14.0)
        .child(
            row()
                .w_full()
                .px(metrics::GUTTER)
                .justify_center()
                .child(column),
        )
}

fn project_matches(ui: &Ui, project: Option<Uuid>) -> bool {
    match ui.actions.project {
        ProjectFilter::All => true,
        ProjectFilter::None => {
            project.is_none_or(|pid| !ui.catalog.projects.iter().any(|p| p.id == pid))
        }
        ProjectFilter::Project(pid) => project == Some(pid),
    }
}

struct FilteredReviewMeeting<'a> {
    meeting: &'a ReviewMeeting,
    items: Vec<&'a ReviewItem>,
}

fn filtered_review_meetings(ui: &Ui) -> Vec<FilteredReviewMeeting<'_>> {
    let query_folded = fold(&ui.actions.query.text);
    let words: Vec<&str> = query_folded.split_whitespace().collect();

    ui.catalog
        .review_meetings
        .iter()
        .filter(|m| project_matches(ui, m.project))
        .filter_map(|m| {
            if words.is_empty() {
                return Some(FilteredReviewMeeting {
                    meeting: m,
                    items: m.items.iter().collect(),
                });
            }
            let project_folded = m
                .project
                .and_then(|pid| ui.catalog.projects.iter().find(|p| p.id == pid))
                .map(|p| fold(&p.name))
                .unwrap_or_default();
            let items: Vec<&ReviewItem> = m
                .items
                .iter()
                .filter(|item| {
                    words.iter().all(|w| {
                        item.search_text.contains(w)
                            || m.search_title.contains(w)
                            || project_folded.contains(w)
                    })
                })
                .collect();
            (!items.is_empty()).then_some(FilteredReviewMeeting { meeting: m, items })
        })
        .collect()
}

fn filtered_dismissed_reviews(ui: &Ui) -> Vec<&DismissedReviewItem> {
    let query_folded = fold(&ui.actions.query.text);
    let words: Vec<&str> = query_folded.split_whitespace().collect();

    ui.catalog
        .dismissed_reviews
        .iter()
        .filter(|item| project_matches(ui, item.project))
        .filter(|item| {
            if words.is_empty() {
                return true;
            }
            let project_folded = item
                .project
                .and_then(|pid| ui.catalog.projects.iter().find(|p| p.id == pid))
                .map(|p| fold(&p.name))
                .unwrap_or_default();
            words
                .iter()
                .all(|w| item.search_text.contains(w) || project_folded.contains(w))
        })
        .collect()
}

fn review_section(
    ui: &Ui,
    groups: &[FilteredReviewMeeting<'_>],
    total_items: usize,
    dismissed: &[&DismissedReviewItem],
    this_year: i64,
    p: Paint,
) -> El {
    let mut section = col().key(keys::ACTIONS_REVIEW).w_full().gap(8.0);

    if total_items > 0 {
        let collapsed = ui.actions.review_collapsed;
        let chevron = if collapsed {
            &icons::CHEVRON_RIGHT
        } else {
            &icons::CHEVRON_DOWN
        };
        let meeting_count = groups.len();
        let meetings_label = if meeting_count == 1 {
            "1 meeting".to_string()
        } else {
            format!("{meeting_count} meetings")
        };
        let header = row()
            .key(keys::ACTIONS_REVIEW_TOGGLE)
            .role("button")
            .label(format!("To review, {total_items}"))
            .help(if collapsed {
                "Expand To review"
            } else {
                "Collapse To review"
            })
            .w_full()
            .py(2.0)
            .gap(6.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .focusable(true)
            .on_press(|ui: &mut Ui| ui.toggle_actions_review())
            .pressable()
            .child(icon(chevron, 13.0).color(p.muted()).a11y_hidden())
            .child(
                text("To review")
                    .role("heading")
                    .level(2)
                    .font(p.k.ty.ui_medium)
                    .color(p.strong()),
            )
            .child(
                text(total_items.to_string())
                    .font(p.tabular(p.k.ty.small_medium))
                    .color(p.muted())
                    .px(6.0)
                    .py(1.0)
                    .radius(p.k.radius.sm)
                    .fill(p.k.c.layer_02),
            )
            .child(text(meetings_label).font(p.k.ty.small).color(p.faint()));
        section = section.child(header);
    }

    if let Some((_, title)) = &ui.actions.last_dismissed {
        let undo_bar = row()
            .key(keys::ACTIONS_REVIEW_UNDO)
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(p.k.radius.sm)
            .fill(p.k.c.layer_02)
            .border(p.hair, p.k.c.border_weak)
            .child(
                text(format!("Dismissed \u{201C}{title}\u{201D}"))
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            )
            .child(
                Button::new("Undo")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|ui: &mut Ui| ui.undo_dismiss_review())
                    .build(p.k)
                    .pressable()
                    .key(keys::ACTIONS_REVIEW_UNDO_BUTTON),
            )
            .child(
                IconButton::new(&icons::CLOSE_SMALL)
                    .variant(IconButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .label("Close undo notice")
                    .on_press(|ui: &mut Ui| ui.clear_dismiss_undo())
                    .build(p.k)
                    .pressable()
                    .key(keys::ACTIONS_REVIEW_UNDO_CLOSE),
            );
        section = section.child(undo_bar);
    }

    if total_items > 0 && !ui.actions.review_collapsed {
        let shown = groups.len().min(ui.actions.review_limit);
        for group in &groups[..shown] {
            section = section.child(review_meeting_card(ui, group, this_year, p));
        }
        let remaining = groups.len().saturating_sub(shown);
        if remaining > 0 {
            let label = if remaining == 1 {
                "Show 1 older meeting".to_string()
            } else {
                format!("Show more meetings ({remaining} older)")
            };
            section = section.child(
                row().w_full().justify_center().pt(2.0).child(
                    Button::new(label)
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.show_more_review_meetings())
                        .build(p.k)
                        .pressable()
                        .key(keys::ACTIONS_REVIEW_MORE),
                ),
            );
        }
    }

    if !dismissed.is_empty() {
        section = section.child(dismissed_footer(ui, dismissed, p));
    }

    section
}

fn review_meeting_card(ui: &Ui, group: &FilteredReviewMeeting<'_>, this_year: i64, p: Paint) -> El {
    let mid = group.meeting.meeting;
    let meeting_day = Day::of(ui.calendar.local(group.meeting.created_at));
    let project_name = group.meeting.project.and_then(|pid| {
        ui.catalog
            .projects
            .iter()
            .find(|proj| proj.id == pid)
            .map(|proj| proj.name.clone())
    });

    let mut subtitle_parts = vec![dates::short_day(meeting_day, this_year)];
    if let Some(proj) = project_name {
        subtitle_parts.push(proj);
    }

    let clear_outcomes: Vec<Outcome> = group
        .items
        .iter()
        .filter(|item| item.possible_matches.is_empty())
        .map(|item| item.outcome.clone())
        .collect();
    let ambiguous_count = group.items.len().saturating_sub(clear_outcomes.len());
    let accept_all_help = if ambiguous_count == 0 {
        "Add every item from this meeting to Actions".to_string()
    } else if ambiguous_count == 1 {
        "Add clear items to Actions (skips 1 possible duplicate)".to_string()
    } else {
        format!("Add clear items to Actions (skips {ambiguous_count} possible duplicates)")
    };

    let mut header = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .child(
            text(group.meeting.display_title().to_string())
                .key(format!("review-meeting-open-{}", mid.0))
                .role("button")
                .font(p.k.ty.ui_medium)
                .color(p.accent())
                .truncate()
                .shrink()
                .cursor(Cursor::Pointer)
                .focusable(true)
                .help("Open meeting")
                .on_press(move |ui: &mut Ui| ui.open_review_meeting(mid))
                .pressable(),
        )
        .child(
            text(subtitle_parts.join(" · "))
                .font(p.k.ty.small)
                .color(p.muted())
                .truncate()
                .grow(1.0)
                .shrink(),
        );

    if !clear_outcomes.is_empty() {
        let batch = clear_outcomes;
        header = header.child(
            Button::new("Accept all")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help(accept_all_help)
                .on_press(move |ui: &mut Ui| {
                    ui.accept_all_review_meeting(mid, batch.clone(), ambiguous_count)
                })
                .build(p.k)
                .pressable()
                .key(format!("review-accept-all-{}", mid.0)),
        );
    }

    let mut card = col()
        .key(format!("review-meeting-{}", mid.0))
        .w_full()
        .radius(p.k.radius.md)
        .fill(p.card_fill())
        .border(p.hair, p.k.c.border_weak)
        .child(header);

    if ambiguous_count > 0
        && let Some((skipped_mid, added, skipped)) = ui.actions.review_skipped
        && skipped_mid == mid
    {
        let title = if added > 0 {
            format!("Added {added} to Actions, skipped {skipped}")
        } else if skipped == 1 {
            "Skipped 1 possible duplicate".to_string()
        } else {
            format!("Skipped {skipped} possible duplicates")
        };
        card = card.child(col().w_full().px(12.0).pb(8.0).child(panel::note(
            p,
            keys::ACTIONS_REVIEW_SKIPPED,
            &title,
            "Link each possible match to its existing action or add it as new.",
            Some(p.k.c.warning.fg),
        )));
    }

    for (i, item) in group.items.iter().enumerate() {
        card = card
            .child(el().h(p.hair).w_full().fill(p.k.c.border_weak))
            .child(review_item_row(ui, mid, meeting_day, i, item, p));
    }

    p.card_subtle(card)
}

fn review_item_row(
    ui: &Ui,
    mid: MeetingId,
    meeting_day: Day,
    i: usize,
    item: &ReviewItem,
    p: Paint,
) -> El {
    let mut left = col().grow(1.0).shrink().gap(3.0).child(
        text(item.title.clone())
            .key(format!("review-title-{}-{i}", mid.0))
            .font(p.k.ty.ui)
            .color(p.strong())
            .wrap(),
    );

    if !item.possible_matches.is_empty() {
        let label = if item.possible_matches.len() == 1 {
            let matched_title = ui
                .catalog
                .action(item.possible_matches[0])
                .map(|a| a.title.as_str())
                .unwrap_or("an existing action");
            format!("May be the same as \u{201C}{matched_title}\u{201D}")
        } else {
            format!(
                "May be the same as {} tracked actions",
                item.possible_matches.len()
            )
        };
        left = left.child(
            text(label)
                .key(format!("review-possible-dup-{}-{i}", mid.0))
                .font(p.k.ty.small_medium)
                .color(p.k.c.warning.fg)
                .wrap(),
        );
    }

    let mut meta_parts = Vec::new();
    if let Some(owner) = &item.owner {
        meta_parts.push(owner.clone());
    }
    if let Some(due) = outcomes::due_text(&item.outcome, meeting_day) {
        meta_parts.push(due);
    }
    let first_time = item.outcome.evidence.first().copied();
    if !meta_parts.is_empty() || first_time.is_some() {
        let mut meta_row = row().w_full().gap(6.0).center_y().flex_wrap();
        if !meta_parts.is_empty() {
            meta_row = meta_row.child(
                text(meta_parts.join(" · "))
                    .key(format!("review-meta-{}-{i}", mid.0))
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .wrap(),
            );
        }
        if let Some(at) = first_time {
            meta_row = meta_row.child(
                text(row_time(at.as_secs_f64()))
                    .key(format!("review-at-{}-{i}", mid.0))
                    .role("button")
                    .font(p.tabular(p.k.ty.small))
                    .color(p.accent())
                    .cursor(Cursor::Pointer)
                    .help("Open meeting at this passage")
                    .on_press(move |ui: &mut Ui| ui.open_action_source(mid, Some(at)))
                    .pressable(),
            );
        }
        left = left.child(meta_row);
    }

    let mut controls = row().gap(4.0).center_y();
    let dismiss_outcome = item.outcome.clone();
    if !item.possible_matches.is_empty() {
        let link_outcome = item.outcome.clone();
        let suggested = item.possible_matches.clone();
        let add_outcome = item.outcome.clone();
        controls = controls
            .child(
                Button::new("Link…")
                    .icon(&crate::icons::LINK)
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .help("Link to existing tracked action")
                    .on_press(move |ui: &mut Ui| {
                        ui.link_review_item(mid, link_outcome.clone(), suggested.clone())
                    })
                    .build(p.k)
                    .pressable()
                    .key(format!("review-link-{}-{i}", mid.0)),
            )
            .child(
                Button::new("Add as new")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .help("Add as a new tracked action")
                    .on_press(move |ui: &mut Ui| ui.accept_review_item(mid, add_outcome.clone()))
                    .build(p.k)
                    .pressable()
                    .key(format!("review-accept-{}-{i}", mid.0)),
            );
    } else {
        let accept_outcome = item.outcome.clone();
        controls = controls.child(
            Button::new("Accept")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .help("Add to Actions")
                .on_press(move |ui: &mut Ui| ui.accept_review_item(mid, accept_outcome.clone()))
                .build(p.k)
                .pressable()
                .key(format!("review-accept-{}-{i}", mid.0)),
        );
    }
    controls = controls.child(
        IconButton::new(&icons::CLOSE_SMALL)
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label("Dismiss")
            .help("Dismiss from To review")
            .on_press(move |ui: &mut Ui| ui.dismiss_review_item(mid, dismiss_outcome.clone()))
            .build(p.k)
            .pressable()
            .key(format!("review-dismiss-{}-{i}", mid.0)),
    );

    row()
        .key(format!("review-item-{}-{i}", mid.0))
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .child(left)
        .child(controls)
}

fn dismissed_footer(ui: &Ui, dismissed: &[&DismissedReviewItem], p: Paint) -> El {
    let open = ui.actions.dismissed_open;
    let chevron = if open {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    let toggle = row()
        .key(keys::ACTIONS_DISMISSED_TOGGLE)
        .role("button")
        .label(format!("Dismissed ({})", dismissed.len()))
        .help(if open {
            "Hide dismissed items"
        } else {
            "Show dismissed items to restore them"
        })
        .w_full()
        .py(4.0)
        .gap(6.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .focusable(true)
        .on_press(|ui: &mut Ui| ui.toggle_actions_dismissed())
        .pressable()
        .child(icon(chevron, 12.0).color(p.faint()).a11y_hidden())
        .child(
            text(format!("Dismissed ({})", dismissed.len()))
                .font(p.k.ty.small_medium)
                .color(p.muted()),
        );

    let mut block = col().w_full().pt(4.0).gap(4.0).child(toggle);
    if open {
        let shown = dismissed.len().min(ui.actions.dismissed_limit);
        let mut card = col()
            .w_full()
            .radius(p.k.radius.md)
            .fill(p.k.c.layer_02)
            .border(p.hair, p.k.c.border_weak);
        for (idx, item) in dismissed[..shown].iter().enumerate() {
            if idx > 0 {
                card = card.child(el().h(p.hair).w_full().fill(p.k.c.border_weak));
            }
            let id = item.id;
            let mut sub = item.meeting_title.clone();
            if let Some(owner) = &item.owner {
                sub.push_str(&format!(" · {owner}"));
            }
            card = card.child(
                row()
                    .key(format!("review-dismissed-{}", id.0))
                    .w_full()
                    .px(12.0)
                    .py(7.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .gap(1.0)
                            .child(
                                text(item.title.clone())
                                    .font(p.k.ty.ui)
                                    .color(p.muted())
                                    .wrap(),
                            )
                            .child(text(sub).font(p.k.ty.small).color(p.faint()).truncate()),
                    )
                    .child(
                        Button::new("Restore")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .help("Move back to To review")
                            .on_press(move |ui: &mut Ui| ui.restore_dismissed_review(id))
                            .build(p.k)
                            .pressable()
                            .key(format!("review-restore-{}", id.0)),
                    ),
            );
        }
        block = block.child(card);
        let remaining = dismissed.len().saturating_sub(shown);
        if remaining > 0 {
            block = block.child(
                row().w_full().justify_center().pt(2.0).child(
                    Button::new(format!("Show more dismissed ({remaining})"))
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.show_more_dismissed_reviews())
                        .build(p.k)
                        .pressable()
                        .key(keys::ACTIONS_DISMISSED_MORE),
                ),
            );
        }
    }
    block
}

fn filtered_actions(ui: &Ui, today: Day) -> Vec<&TrackedAction> {
    let want_done = ui.actions.status == StatusFilter::Completed;
    let query_folded = fold(&ui.actions.query.text);
    let words: Vec<&str> = query_folded.split_whitespace().collect();

    let mut list: Vec<&TrackedAction> = ui
        .catalog
        .actions
        .iter()
        .filter(|action| action.done == want_done)
        .filter(|action| project_matches(ui, action.project))
        .filter(|action| {
            if words.is_empty() {
                return true;
            }
            let mut hay = String::new();
            hay.push_str(&action.title);
            if let Some(owner) = &action.owner {
                hay.push(' ');
                hay.push_str(owner);
            }
            if let Some(pid) = action.project
                && let Some(proj) = ui.catalog.projects.iter().find(|p| p.id == pid)
            {
                hay.push(' ');
                hay.push_str(&proj.name);
            }
            for src in &action.sources {
                hay.push(' ');
                if let Some(m) = ui.catalog.meeting(src.meeting) {
                    hay.push_str(m.display_title());
                } else {
                    hay.push_str(src.display_meeting_title());
                }
            }
            let folded = fold(&hay);
            words.iter().all(|w| folded.contains(w))
        })
        .collect();

    if want_done {
        list.sort_by(|a, b| {
            let ta = a.completed_at.unwrap_or(a.updated_at);
            let tb = b.completed_at.unwrap_or(b.updated_at);
            tb.cmp(&ta).then_with(|| a.id.cmp(&b.id))
        });
    } else {
        list.sort_by(|a, b| {
            match (a.due_day(today), b.due_day(today)) {
                (Some(da), Some(db)) => da.cmp(&db),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
        });
    }
    list
}

fn action_card(
    ui: &Ui,
    action: &TrackedAction,
    today: Day,
    this_year: i64,
    p: Paint,
    layer: &mut Vec<El>,
) -> El {
    let id = action.id;
    let done = action.done;

    let menu = KitMenu::new(format!("action-menu-{}", id.0))
        .gutter(4.0)
        .min_width(170.0)
        .open(ui.menu == Some(Menu::Action(id)))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(MenuItem::new("Edit…").on_select(move |ui: &mut Ui| ui.start_edit_action(id)))
        .item(
            MenuItem::new(if done { "Reopen" } else { "Mark complete" })
                .on_select(move |ui: &mut Ui| ui.toggle_action_done(id, !done)),
        )
        .item(
            MenuItem::new("Delete")
                .danger(true)
                .on_select(move |ui: &mut Ui| ui.delete_action(id)),
        )
        .trigger(
            IconButton::new(&icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Edit or delete action")
                .on_press(move |ui: &mut Ui| ui.toggle_menu(Menu::Action(id)))
                .build(p.k)
                .pressable()
                .key(format!("action-more-{}", id.0)),
        )
        .build_moving(Placement::BottomEnd, p, layer);

    let top = row()
        .w_full()
        .gap(10.0)
        .child(
            Checkbox::new(done)
                .on_toggle(move |ui: &mut Ui| ui.toggle_action_done(id, !done))
                .build(p.k)
                .label("Done")
                .help(if done { "Reopen" } else { "Mark complete" })
                .key(format!("action-done-{}", id.0))
                .mt(2.0),
        )
        .child(
            text(action.title.clone())
                .key(format!("action-title-{}", id.0))
                .font(p.k.ty.ui_medium)
                .color(if done { p.muted() } else { p.strong() })
                .wrap()
                .grow(1.0)
                .shrink(),
        )
        .child(menu);

    let project_name = action.project.and_then(|pid| {
        ui.catalog
            .projects
            .iter()
            .find(|proj| proj.id == pid)
            .map(|proj| proj.name.clone())
    });
    let due_label = action_due_text(action, today, this_year);

    let mut meta_parts = Vec::new();
    if let Some(owner) = &action.owner {
        meta_parts.push(owner.clone());
    }
    if let Some(due) = due_label {
        meta_parts.push(due);
    }
    if let Some(proj) = project_name {
        meta_parts.push(proj);
    }
    if action.sent_to_reminders.is_some() {
        meta_parts.push("In Reminders".into());
    }

    let meta = (!meta_parts.is_empty()).then(|| {
        text(meta_parts.join(" · "))
            .key(format!("action-meta-{}", id.0))
            .font(p.k.ty.small_medium)
            .color(p.text())
            .pl(26.0)
            .wrap()
    });

    let sources = (!action.sources.is_empty()).then(|| {
        let mut links = row().w_full().pl(26.0).gap(6.0).center_y().flex_wrap();
        for (i, source) in action.sources.iter().enumerate() {
            let key = format!("action-source-{}-{i}", id.0);
            if let Some(meeting) = ui.catalog.meeting(source.meeting) {
                let mut label = meeting.display_title().to_string();
                let first_time = source.evidence.first().copied();
                if let Some(at) = first_time {
                    label.push_str(&format!(" · {}", row_time(at.as_secs_f64())));
                }
                let mid = source.meeting;
                links = links.child(
                    text(label)
                        .key(key)
                        .font(p.tabular(p.k.ty.small))
                        .color(p.accent())
                        .px(6.0)
                        .py(2.0)
                        .radius(p.k.radius.sm)
                        .fill(p.k.c.layer_02)
                        .hover(p.k.c.hover)
                        .cursor(Cursor::Pointer)
                        .help("Open source meeting")
                        .on_press(move |ui: &mut Ui| ui.open_action_source(mid, first_time))
                        .pressable(),
                );
            } else {
                let label = format!("{} (meeting removed)", source.display_meeting_title());
                links = links.child(
                    text(label)
                        .key(key)
                        .font(p.k.ty.small)
                        .color(p.faint())
                        .px(6.0)
                        .py(2.0)
                        .radius(p.k.radius.sm)
                        .fill(p.k.c.layer_02)
                        .help("This meeting is no longer in your library"),
                );
            }
        }
        links
    });

    p.card_subtle(
        col()
            .key(format!("action-{}", id.0))
            .w_full()
            .px(12.0)
            .py(10.0)
            .gap(5.0)
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak)
            .child(top)
            .children(meta)
            .children(sources),
    )
}

/// Formats a tracked action's due date for display.
pub(super) fn action_due_text(
    action: &TrackedAction,
    fallback_day: Day,
    this_year: i64,
) -> Option<String> {
    match action.due.as_ref()? {
        Due::On(day) => Some(format!("Due {}", dates::short_day(*day, this_year))),
        Due::Said(words) => {
            let anchor = action.due_reference_day.unwrap_or(fallback_day);
            Some(match Day::read(words, anchor) {
                Some(day) => format!("{words} ({})", dates::short_day(day, this_year)),
                None => words.clone(),
            })
        }
    }
}

fn action_form_card(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let Some(form) = ui.actions.form.as_ref() else {
        return el();
    };
    let is_add = matches!(form.mode, FormMode::Add);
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
            .on_submit(|ui: &mut Ui, _| ui.save_action_form())
            .on_key(|ui: &mut Ui, event, _| {
                let escape = event.key == Key::Escape;
                if escape {
                    ui.cancel_action_form();
                }
                escape
            })
            .build(p.k)
            .key(key)
    };
    let caption = |words: &str| {
        text(words.to_string())
            .font(p.k.ty.small_medium)
            .color(p.muted())
            .mt(2.0)
            .a11y_hidden()
    };

    let (due_hint_text, due_valid) = form_due_hint(ui, form);
    let can_save = !form.title.text.trim().is_empty() && due_valid;

    let project_label = form
        .project
        .and_then(|pid| {
            ui.catalog
                .projects
                .iter()
                .find(|proj| proj.id == pid)
                .map(|proj| proj.name.clone())
        })
        .unwrap_or_else(|| "None".to_string());
    let mut project_menu = KitMenu::new(keys::ACTION_PROJECT)
        .gutter(4.0)
        .min_width(180.0)
        .open(ui.menu == Some(Menu::ActionFormProject))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(
            MenuItem::new("None")
                .checked(form.project.is_none())
                .on_select(|ui: &mut Ui| ui.choose_action_form_project(None)),
        );
    if !ui.catalog.projects.is_empty() {
        project_menu = project_menu.separator();
    }
    for proj in ui.catalog.projects.iter() {
        let pid = proj.id;
        project_menu = project_menu.item(
            MenuItem::new(proj.name.clone())
                .checked(form.project == Some(pid))
                .on_select(move |ui: &mut Ui| ui.choose_action_form_project(Some(pid))),
        );
    }
    let project_picker = project_menu
        .trigger(super::setup::trigger(
            p,
            project_label,
            "Project",
            Menu::ActionFormProject,
            keys::ACTION_PROJECT,
        ))
        .build_moving(Placement::BottomStart, p, layer);

    let fields = col()
        .w_full()
        .gap(6.0)
        .child(caption("Action"))
        .child(field(
            &form.title,
            "Action",
            "What needs to happen",
            keys::ACTION_TITLE,
            |ui| {
                ui.actions
                    .form
                    .as_mut()
                    .map_or(&mut ui.spare_edit, |f| &mut f.title)
            },
        ))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(4.0)
                        .child(caption("Owner"))
                        .child(field(
                            &form.owner,
                            "Owner",
                            "Who takes it on",
                            keys::ACTION_OWNER,
                            |ui| {
                                ui.actions
                                    .form
                                    .as_mut()
                                    .map_or(&mut ui.spare_edit, |f| &mut f.owner)
                            },
                        )),
                )
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(4.0)
                        .child(caption("Due"))
                        .child(field(
                            &form.due,
                            "Due",
                            "14 Nov, Friday or 2026-11-14",
                            keys::ACTION_DUE,
                            |ui| {
                                ui.actions
                                    .form
                                    .as_mut()
                                    .map_or(&mut ui.spare_edit, |f| &mut f.due)
                            },
                        )),
                ),
        )
        .children((!due_hint_text.is_empty()).then(|| {
            text(due_hint_text)
                .key(keys::ACTION_DUE_HINT)
                .font(p.k.ty.small)
                .color(if due_valid {
                    p.muted()
                } else {
                    p.k.c.danger.fg
                })
                .wrap()
        }))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .mt(4.0)
                .center_y()
                .child(caption("Project").mt(0.0))
                .child(project_picker)
                .child(el().grow(1.0))
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.cancel_action_form())
                        .build(p.k)
                        .pressable()
                        .key(keys::ACTION_CANCEL),
                )
                .child(
                    Button::new(if is_add { "Add" } else { "Save" })
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .disabled(!can_save)
                        .on_press(|ui: &mut Ui| ui.save_action_form())
                        .build(p.k)
                        .pressable()
                        .key(keys::ACTION_SAVE),
                ),
        );

    p.card_subtle(
        col()
            .key(keys::ACTION_FORM)
            .w_full()
            .px(12.0)
            .py(10.0)
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_focus)
            .child(fields),
    )
}

fn form_due_hint(ui: &Ui, form: &ActionForm) -> (String, bool) {
    let typed = form.due.text.trim();
    if typed.is_empty() {
        return (String::new(), true);
    }
    if let FormMode::Edit {
        due_shown,
        existing_due,
        due_reference_day,
        ..
    } = &form.mode
        && typed == due_shown.trim()
    {
        return match existing_due {
            Some(Due::Said(words)) => {
                let anchor = due_reference_day
                    .unwrap_or_else(|| Day::of(ui.calendar.local(ui.calendar.now())));
                match Day::read(words, anchor) {
                    Some(day) => (dates::long_day(day), true),
                    None => (String::new(), true),
                }
            }
            Some(Due::On(day)) => (dates::long_day(*day), true),
            None => (String::new(), true),
        };
    }
    match ui.parse_action_form_due(form) {
        Ok((Some(Due::On(day)), _)) => (dates::long_day(day), true),
        Ok(_) => (String::new(), true),
        Err(()) => (
            "Not a date: type one as 14 Nov, Friday or 2026-11-14".into(),
            false,
        ),
    }
}

/// Renders the "Link to existing action" dialog over the window when open.
pub(super) fn link_dialog(ui: &Ui, p: Paint, layer: &mut Vec<El>) {
    let Some(dialog) = ui.actions.link_dialog.as_ref() else {
        return;
    };
    let before = layer.len();
    let today = Day::of(ui.calendar.local(ui.calendar.now()));
    let (this_year, ..) = today.civil();
    let query = fold(&dialog.search.text);
    let words: Vec<&str> = query.split_whitespace().collect();

    let mut matches: Vec<&TrackedAction> = ui
        .catalog
        .actions
        .iter()
        .filter(|action| {
            if words.is_empty() {
                return true;
            }
            let mut hay = action.title.clone();
            if let Some(owner) = &action.owner {
                hay.push(' ');
                hay.push_str(owner);
            }
            let folded = fold(&hay);
            words.iter().all(|w| folded.contains(w))
        })
        .collect();
    // Suggested possible matches first, then open actions, then newest updated.
    matches.sort_by(|a, b| {
        let a_hint = !dialog.suggested.contains(&a.id);
        let b_hint = !dialog.suggested.contains(&b.id);
        a_hint
            .cmp(&b_hint)
            .then_with(|| a.done.cmp(&b.done))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    let search_input = TextInput::new(&dialog.search)
        .label("Search actions")
        .placeholder("Search tracked actions")
        .leading_icon(&icons::MAGNIFYING_GLASS)
        .width(None)
        .on_edit(|ui: &mut Ui| {
            ui.actions
                .link_dialog
                .as_mut()
                .map_or(&mut ui.spare_edit, |d| &mut d.search)
        })
        .on_key(|ui: &mut Ui, event, _| {
            if event.key == Key::Escape {
                ui.close_link_action_dialog();
                return true;
            }
            false
        })
        .build(p.k)
        .key(keys::LINK_ACTION_SEARCH);

    let mut list = col().w_full().max_h(280.0).gap(4.0).scroll(ScrollSpec {
        stick_bottom: false,
    });
    if matches.is_empty() {
        let empty = if ui.catalog.actions.is_empty() {
            "No tracked actions yet"
        } else {
            "No matching actions"
        };
        list = list.child(
            text(empty)
                .key("link-action-empty")
                .font(p.k.ty.ui)
                .color(p.muted())
                .py(12.0),
        );
    } else {
        let c = &p.k.c;
        for action in matches {
            let id = action.id;
            let mut sub_parts = Vec::new();
            if dialog.suggested.contains(&id) {
                sub_parts.push("Possible match".to_string());
            }
            if action.done {
                sub_parts.push("Completed".to_string());
            }
            if let Some(owner) = &action.owner {
                sub_parts.push(owner.clone());
            }
            if let Some(due) = action_due_text(action, today, this_year) {
                sub_parts.push(due);
            }
            if !action.sources.is_empty() {
                let n = action.sources.len();
                sub_parts.push(if n == 1 {
                    action.sources[0].display_meeting_title().to_string()
                } else {
                    format!("{n} meetings")
                });
            }
            let detail = (!sub_parts.is_empty()).then(|| {
                text(sub_parts.join(" · "))
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .truncate()
                    .a11y_hidden()
            });
            list = list.child(
                col()
                    .key(format!("link-action-{}", id.0))
                    .role("button")
                    .label(action.title.clone())
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .gap(2.0)
                    .radius(p.k.radius.sm)
                    .hover(c.hover)
                    .press(c.pressed)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .on_press(move |ui: &mut Ui| ui.confirm_link_action(id))
                    .pressable()
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(
                                icon(&crate::icons::LINK, 13.0)
                                    .color(c.icon_muted)
                                    .a11y_hidden(),
                            )
                            .child(
                                text(action.title.clone())
                                    .font(p.k.ty.ui_medium)
                                    .color(if action.done { p.muted() } else { p.strong() })
                                    .truncate()
                                    .grow(1.0)
                                    .shrink()
                                    .a11y_hidden(),
                            ),
                    )
                    .children(detail),
            );
        }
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
                .on_press(|ui: &mut Ui| ui.close_link_action_dialog())
                .build(p.k)
                .pressable()
                .key(keys::LINK_ACTION_CANCEL),
        );

    Dialog::new(keys::LINK_ACTION_DIALOG, "Link to existing action")
        .open(true)
        .fit()
        .width(460.0)
        .on_close(|ui: &mut Ui| ui.close_link_action_dialog())
        .child(
            col()
                .w_full()
                .px(16.0)
                .gap(10.0)
                .child(search_input)
                .child(list),
        )
        .child(footer)
        .build(p.k, layer);
    super::project::modal_motion(p, layer, before);
}
