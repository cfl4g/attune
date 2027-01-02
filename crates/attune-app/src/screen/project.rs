//! Managing projects and meetings from the sidebar: a project's menu (New
//! meeting in it, Edit project…, Delete project…) and a meeting's (Rename,
//! Move to project with New Project…, Export Audio… ([`super::audio`]),
//! Move to Trash…), and the dialogs they open.
//!
//! The menus are native (`tx.popup_menu` on the secondary press). Edit
//! project… opens rune-kit's dialog with the project's name and instructions
//! (a text area) and its capture
//! defaults: the new-meeting card's choices, taken with "Use the card's
//! choices", which picking the project on the card applies again. Delete
//! project… asks first; the meetings stay, in none.
//!
//! Rename turns the row's title into a field, as a Finder row does. New
//! Project… opens New project's field in the sidebar and files the meeting
//! in the project it makes. Move to Trash… asks first, then the library's
//! thread puts the meeting's package in the Trash (`Library::trash`), where
//! the person can get it back; while the meeting records, is continued or
//! is being finished, it says why it stays instead.
//!
//! Read-only projects offer New meeting only, and a read-only meeting is
//! not renamed, moved or trashed (ADR 0007).

use attune_audio::SystemAudio;
use attune_core::library::Project;
use attune_core::meeting::{Origin, Status};
use attune_core::projects::{CaptureDefaults, Source};
use attune_core::session::{Command, Phase};
use attune_core::store::Trash;
use attune_core::transcript::MeetingId;
use rune::{El, Key, PointerPress, PopupItem, PopupMenu, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Dialog, TextArea, TextInput};
use uuid::Uuid;

use super::{Page, Ui, keys};
use crate::style::{Paint, Pressable};

/// The dialog over the window, if one is open.
pub(super) enum ProjectDialog {
    /// Edit project…: its name, instructions and capture defaults as
    /// changed so far; Save saves them.
    Edit(Box<Editor>),
    /// Delete project…: asks before deleting it.
    Delete(Project),
    /// Move to Trash…: asks before the meeting goes, by its title, disclosing
    /// sole-source and shared tracked actions (all kept by default; only
    /// sole-source actions can be permanently deleted).
    Trash {
        id: MeetingId,
        title: String,
        sole_actions: usize,
        shared_actions: usize,
        delete_actions: bool,
    },
    /// Move to Trash… refused: the meeting's title and why it stays.
    Refused { title: String, reason: String },
    /// The meeting moved to Trash, but deleting its actions failed afterwards.
    TrashPartial { title: String, reason: String },
}

/// Why a meeting is in use: what keeps it out of the Trash, and greys out
/// Rename and Export Audio….
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InUse {
    /// It records, or is continued.
    Recording,
    /// Its final transcript is still to be made.
    Finishing,
}

impl InUse {
    /// Why it stays out of the Trash.
    fn trash_reason(self) -> &'static str {
        match self {
            InUse::Recording => "It is recording. Stop the recording, then move it to the Trash.",
            InUse::Finishing => {
                "Its final transcript is still being made. Move it to the Trash once it is done."
            }
        }
    }
}

pub(super) struct Editor {
    /// The project as it was when the dialog opened.
    project: Project,
    pub(super) name: TextEdit,
    pub(super) instructions: TextEdit,
    /// Its terms, typed separated by commas.
    pub(super) terms: TextEdit,
    defaults: Option<CaptureDefaults>,
}

impl Ui {
    /// A project row's menu, at the secondary press.
    pub(super) fn project_menu(&mut self, id: Uuid, press: PointerPress, tx: &mut Tx) {
        let Some(project) = self.catalog.projects.iter().find(|p| p.id == id) else {
            return;
        };
        let own = project.origin == Origin::Attune;
        let menu = PopupMenu::new()
            .item(PopupItem::new(
                "new-meeting",
                format!("New meeting in \u{201C}{}\u{201D}", project.name),
            ))
            .item(PopupItem::new("edit", "Edit project…").enabled(own))
            .separator()
            .item(PopupItem::new("delete", "Delete project…").enabled(own));
        tx.popup_menu(menu, press, move |ui: &mut Ui, picked, _| match picked {
            Some("new-meeting") => ui.new_meeting_in(id),
            Some("edit") => ui.edit_project(id),
            Some("delete") => ui.ask_to_delete_project(id),
            _ => {}
        });
    }

    /// A meeting row's menu, at the secondary press: Rename, Move to
    /// project (with New Project…), Export Audio… and Move to Trash…, for
    /// an Attune meeting; `in_project` when the row is the one under its
    /// project. A native menu shows no tooltips, so Export Audio… is only
    /// greyed out here; the Export menu's says why.
    pub(super) fn meeting_menu(
        &mut self,
        id: MeetingId,
        in_project: bool,
        press: PointerPress,
        tx: &mut Tx,
    ) {
        let Some(meeting) = self.catalog.meeting(id) else {
            return;
        };
        let current = meeting
            .project
            .filter(|p| self.catalog.projects.iter().any(|known| known.id == *p));
        // A Swift meeting's package is never written (ADR 0007): greyed out,
        // its items too.
        let own = meeting.origin == Origin::Attune;
        let mut projects = PopupMenu::new().item(
            PopupItem::new("move-none", "None")
                .checked(current.is_none())
                .enabled(own),
        );
        if !self.catalog.projects.is_empty() {
            projects = projects.separator();
        }
        for project in self.catalog.projects.iter() {
            projects = projects.item(
                PopupItem::new(format!("move-{}", project.id), project.name.clone())
                    .checked(current == Some(project.id))
                    .enabled(own),
            );
        }
        let projects = projects
            .separator()
            .item(PopupItem::new("move-new", "New Project…").enabled(own));
        // A title, pin or archive edit is not saved while another owner holds
        // the package.
        let editable = own && self.in_use(id).is_none();
        let pinned = meeting.pinned;
        let archived = meeting.archived;
        let menu = PopupMenu::new()
            .item(PopupItem::new("rename", "Rename").enabled(editable))
            .item(PopupItem::new("pin", if pinned { "Unpin" } else { "Pin" }).enabled(editable))
            .submenu_enabled("Move to project", projects, own)
            .item(
                PopupItem::new("export-audio", "Export Audio…")
                    .enabled(self.audio_unavailable(id).is_none()),
            )
            .separator()
            .item(
                PopupItem::new("archive", if archived { "Unarchive" } else { "Archive" })
                    .enabled(editable),
            )
            .item(PopupItem::new("trash", "Move to Trash…").enabled(own && self.trash.is_some()));
        tx.popup_menu(menu, press, move |ui: &mut Ui, picked, tx| match picked {
            Some("rename") => ui.start_retitle(id, in_project),
            Some("pin") => ui.pin_meeting(id, !pinned),
            Some("archive") => ui.archive_meeting(id, !archived),
            Some("move-new") => ui.new_project_for(id),
            Some("trash") => ui.ask_to_trash(id),
            Some("export-audio") => ui.export_audio(id, tx),
            Some(picked) => {
                if let (Some(library), Some(project)) = (&ui.library, picked.strip_prefix("move-"))
                {
                    library.file(id, Uuid::parse_str(project).ok());
                }
            }
            None => {}
        });
    }

    /// Moves meetings to the Trash with `trash`: the system's in the app,
    /// a folder of the test's own in tests. Without it, Move to Trash… is
    /// greyed out.
    pub fn with_trash(mut self, trash: Trash) -> Self {
        self.trash = Some(trash);
        self
    }

    /// Whether meeting `id` is in use now: it records (or is continued),
    /// or its final transcript is still to be made. `None` when it is not.
    pub(super) fn in_use(&self, id: MeetingId) -> Option<InUse> {
        if self.snapshot.meeting == Some(id) && self.snapshot.phase.is_active() {
            return Some(match self.snapshot.phase {
                Phase::Stopping | Phase::Finalizing => InUse::Finishing,
                _ => InUse::Recording,
            });
        }
        if self.finishing(id).is_some() {
            return Some(InUse::Finishing);
        }
        match self.catalog.meeting(id)?.status {
            Status::Recording => Some(InUse::Recording),
            Status::Live | Status::Interrupted => Some(InUse::Finishing),
            Status::Final | Status::Failed(_) => None,
        }
    }

    /// Rename: the row of meeting `id` (the one under its project when
    /// `in_project`) shows its title in a field, every word selected.
    pub fn start_retitle(&mut self, id: MeetingId, in_project: bool) {
        let Some(meeting) = self.catalog.meeting(id) else {
            return;
        };
        let mut title = TextEdit::new(&meeting.title);
        title.set_selection(0, title.text.len());
        title.focused = true;
        self.meeting_title = title;
        self.retitling = Some((id, in_project));
    }

    /// Return in the title's field: saves the title on the library's
    /// thread. An empty or unchanged one saves nothing.
    pub(super) fn finish_retitle(&mut self) {
        let Some((id, _)) = self.retitling.take() else {
            return;
        };
        if let Some(page) = self.meeting.as_mut().filter(|page| page.id == id) {
            page.edit_title = "Title not changed";
        }
        let title = self.meeting_title.text.trim();
        let unchanged = self.catalog.meeting(id).is_none_or(|m| m.title == title);
        if let Some(library) = self
            .library
            .as_ref()
            .filter(|_| !title.is_empty() && !unchanged)
        {
            library.set_title(id, title);
        }
    }

    pub(super) fn cancel_retitle(&mut self) {
        self.retitling = None;
    }

    /// New Project… in a meeting's Move to project: New project's field,
    /// and the project it makes takes the meeting.
    pub fn new_project_for(&mut self, id: MeetingId) {
        self.start_new_project();
        self.new_project_files = Some(id);
    }

    /// Move to Trash…: the dialog that asks first, or says why the meeting
    /// stays.
    pub fn ask_to_trash(&mut self, id: MeetingId) {
        let Some(meeting) = self
            .catalog
            .meeting(id)
            .filter(|m| m.origin == Origin::Attune)
        else {
            return;
        };
        let title = meeting.display_title().to_string();
        let linked = self.catalog.actions_for_meeting(id);
        let sole_actions = linked.iter().filter(|a| a.is_sole_source(id)).count();
        let shared_actions = linked.len() - sole_actions;
        self.project_dialog = Some(match self.in_use(id) {
            Some(in_use) => ProjectDialog::Refused {
                title,
                reason: in_use.trash_reason().to_string(),
            },
            None => ProjectDialog::Trash {
                id,
                title,
                sole_actions,
                shared_actions,
                delete_actions: false,
            },
        });
    }

    /// Toggles whether moving the meeting to Trash also deletes its tracked actions.
    fn toggle_trash_delete_actions(&mut self) {
        if let Some(ProjectDialog::Trash { delete_actions, .. }) = &mut self.project_dialog {
            *delete_actions = !*delete_actions;
        }
    }

    /// Move to Trash: the library's thread moves the package; the meeting
    /// leaves the sidebar, its project and search when it publishes.
    fn trash_meeting(&mut self) {
        let Some(ProjectDialog::Trash {
            id,
            title,
            sole_actions,
            delete_actions,
            ..
        }) = self.project_dialog.take()
        else {
            return;
        };
        if let Some(page) = self.meeting.as_mut().filter(|page| page.id == id) {
            page.edit_title = "Not moved to the Trash";
        }
        if let (Some(library), Some(trash)) = (&self.library, &self.trash) {
            let seen = self.catalog.failed_edit.as_ref().map_or(0, |f| f.edit);
            library.trash_with_actions(id, trash.clone(), delete_actions && sole_actions > 0);
            self.trashing = Some((id, title, seen));
        }
    }

    /// After the library publishes: a meeting sent to the Trash and gone
    /// leaves its page for New meeting (reporting if action deletion failed
    /// afterwards); one that stays says why.
    pub(super) fn trashed(&mut self) {
        let Some((id, title, seen)) = self.trashing.clone() else {
            return;
        };
        let failed = self
            .catalog
            .failed_edit
            .as_ref()
            .filter(|f| f.edit > seen && f.meeting == Some(id))
            .cloned();
        if self.catalog.meeting(id).is_none() {
            self.trashing = None;
            if self.page == Page::Meeting(id) {
                self.page = Page::Live;
                self.meeting = None;
            }
            if let Some(failed) = failed {
                self.project_dialog = Some(ProjectDialog::TrashPartial {
                    title,
                    reason: capitalize_sentence(&failed.reason),
                });
            }
        } else if let Some(failed) = failed {
            self.trashing = None;
            let title = self
                .catalog
                .meeting(id)
                .map_or(title, |m| m.display_title().to_string());
            self.project_dialog = Some(ProjectDialog::Refused {
                title,
                reason: capitalize_sentence(&failed.reason),
            });
            // Its dialog says why; the page need not say it again.
            if let Some(page) = self.meeting.as_mut().filter(|page| page.id == id) {
                page.notice = None;
            }
        }
    }

    /// New meeting in a project: the live page, its card filed in the
    /// project with the project's capture defaults.
    pub fn new_meeting_in(&mut self, id: Uuid) {
        self.new_meeting();
        self.choose_project(Some(id));
    }

    /// Edit project…: the dialog with Attune's project `id` as saved.
    pub fn edit_project(&mut self, id: Uuid) {
        let Some(project) = self.own_project(id) else {
            return;
        };
        let mut name = TextEdit::new(&project.name);
        name.focused = true;
        self.project_dialog = Some(ProjectDialog::Edit(Box::new(Editor {
            name,
            instructions: TextEdit::new(&project.instructions),
            terms: TextEdit::new(project.terms.to_string()),
            defaults: project.defaults.clone(),
            project,
        })));
    }

    /// Delete project…: the dialog that asks first.
    pub fn ask_to_delete_project(&mut self, id: Uuid) {
        self.project_dialog = self.own_project(id).map(ProjectDialog::Delete);
    }

    fn own_project(&self, id: Uuid) -> Option<Project> {
        self.catalog
            .projects
            .iter()
            .find(|p| p.id == id && p.origin == Origin::Attune)
            .cloned()
    }

    fn close_project_dialog(&mut self) {
        self.project_dialog = None;
    }

    /// Use the card's choices: the editor takes the new-meeting card's
    /// language, source, type and switches as the project's defaults.
    fn use_card_choices(&mut self) {
        let defaults = self.card_choices();
        if let Some(ProjectDialog::Edit(editor)) = &mut self.project_dialog {
            editor.defaults = Some(defaults);
        }
    }

    fn clear_defaults(&mut self) {
        if let Some(ProjectDialog::Edit(editor)) = &mut self.project_dialog {
            editor.defaults = None;
        }
    }

    /// What the new-meeting card would record with now.
    fn card_choices(&self) -> CaptureDefaults {
        let plan = self.next_plan();
        CaptureDefaults {
            language: self.snapshot.language,
            source: match self.capture().unwrap_or_default() {
                SystemAudio::Off => Source::Microphone,
                SystemAudio::AllApps => Source::AllApps,
                SystemAudio::AllAppsOnly => Source::AllAppsOnly,
            },
            meeting_type: Some(self.setup_type().id),
            live_map: Some(plan.live_map),
        }
    }

    /// Save: the project with its new name (an empty one saves nothing),
    /// instructions and defaults, on the library's thread.
    fn save_project_edit(&mut self) {
        let Some(ProjectDialog::Edit(editor)) = &self.project_dialog else {
            return;
        };
        let name = editor.name.text.trim();
        if name.is_empty() {
            return;
        }
        let project = Project {
            name: name.to_string(),
            instructions: editor.instructions.text.trim().to_string(),
            terms: attune_core::terms::Terms::parse(&editor.terms.text),
            defaults: editor.defaults.clone(),
            ..editor.project.clone()
        };
        if let Some(library) = &self.library {
            library.save_project(project);
        }
        self.project_dialog = None;
    }

    /// Delete: the project goes; its meetings stay, in none, and the next
    /// meeting is filed in none if it was to go in it.
    fn delete_project(&mut self) {
        let Some(ProjectDialog::Delete(project)) = self.project_dialog.take() else {
            return;
        };
        if let Some(library) = &self.library {
            library.delete_project(project.id);
        }
        if self.next_plan().project == Some(project.id) {
            self.choose_project(None);
        }
        self.open_projects.remove(&project.id);
    }

    /// The project's capture defaults on the new-meeting card, while no
    /// meeting is under way; a Swift
    /// project's keep the card's type and Live Map.
    pub(super) fn apply_capture_defaults(&mut self, id: Uuid) {
        if self.snapshot.phase.is_active() {
            return;
        }
        let Some(defaults) = self
            .catalog
            .projects
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.defaults.clone())
        else {
            return;
        };
        if defaults.language != self.snapshot.language {
            self.send(Command::SetLanguage(defaults.language));
        }
        self.choose_capture(match defaults.source {
            Source::Microphone => SystemAudio::Off,
            Source::AllApps => SystemAudio::AllApps,
            Source::AllAppsOnly => SystemAudio::AllAppsOnly,
        });
        if let Some(id) = &defaults.meeting_type {
            self.choose_meeting_type(self.meeting_type(id).unwrap_or_default());
        }
        if let Some(on) = defaults.live_map {
            self.set_live_map(on);
        }
    }
}

/// The capture defaults as the editor lists them.
fn describe(ui: &Ui, defaults: &CaptureDefaults) -> String {
    let source = match defaults.source {
        Source::Microphone => "In room",
        Source::AllApps => "Call",
        Source::AllAppsOnly => "Listen only",
    };
    let on = |on: bool| if on { "on" } else { "off" };
    let mut parts = vec![defaults.language.name().to_string(), source.to_string()];
    if let Some(meeting_type) = &defaults.meeting_type {
        let named = ui.meeting_type(meeting_type).unwrap_or_default();
        parts.push(named.name);
    }
    if let Some(live_map) = defaults.live_map {
        parts.push(format!("Live Map {}", on(live_map)));
    }
    parts.join(" · ")
}

/// The open dialog, mounted over the window.
pub(super) fn dialog(ui: &Ui, p: Paint, layer: &mut Vec<El>) {
    let before = layer.len();
    build_dialog(ui, p, layer);
    modal_motion(p, layer, before);
}

/// Gives a kit dialog pushed on `layer` after its first `before` entries
/// the modal's motion. The kit's dialog pushes its scrim, then the layer
/// holding its panel, and fades both; the panel also scales up from 0.96
/// and leaves quicker, and the scrim fades on the same springs.
pub(super) fn modal_motion(p: Paint, layer: &mut Vec<El>, before: usize) {
    let mut pushed = layer.split_off(before).into_iter();
    match (pushed.next(), pushed.next(), pushed.next()) {
        (Some(scrim), Some(panel), None) => {
            layer.push(scrim.transition(p.scrim_transition()));
            layer.push(panel.transition(p.modal_transition()));
        }
        (first, second, third) => layer.extend(first.into_iter().chain(second).chain(third)),
    }
}

fn build_dialog(ui: &Ui, p: Paint, layer: &mut Vec<El>) {
    match &ui.project_dialog {
        None => {}
        Some(ProjectDialog::Edit(editor)) => edit_dialog(ui, editor, p, layer),
        Some(ProjectDialog::Delete(project)) => Dialog::new(
            keys::PROJECT_DIALOG,
            format!("Delete \u{201C}{}\u{201D}?", project.name),
        )
        .open(true)
        .fit()
        .width(420.0)
        .on_close(|ui: &mut Ui| ui.close_project_dialog())
        // In the body, not the kit's description, which does not wrap.
        .child(
            text("Its meetings stay, in no project.")
                .key("project-delete-detail")
                .font(p.k.ty.ui)
                .color(p.muted())
                .wrap()
                .px(16.0),
        )
        .child(footer(
            p,
            Button::new("Delete project")
                .variant(ButtonVariant::Danger)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.delete_project())
                .build(p.k)
                .pressable()
                .key(keys::PROJECT_DELETE),
        ))
        .build(p.k, layer),
        Some(ProjectDialog::Trash {
            title,
            sole_actions,
            shared_actions,
            delete_actions,
            ..
        }) => {
            let sole = *sole_actions;
            let shared = *shared_actions;
            let delete_checked = *delete_actions;
            let mut body = col().w_full().px(16.0).gap(10.0).child(
                text("Its recording, transcript, notes and summary go to the Trash together.")
                    .key("trash-detail")
                    .font(p.k.ty.ui)
                    .color(p.muted())
                    .wrap(),
            );
            if sole > 0 || shared > 0 {
                let note = match (sole, shared) {
                    (0, 1) => {
                        "1 tracked action also links to another meeting and stays in Actions."
                            .to_string()
                    }
                    (0, s) => format!(
                        "{s} tracked actions also link to other meetings and stay in Actions."
                    ),
                    (1, 0) => {
                        "1 tracked action links only to this meeting and stays in Actions by default."
                            .to_string()
                    }
                    (n, 0) => format!(
                        "{n} tracked actions link only to this meeting and stay in Actions by default."
                    ),
                    (n, s) => {
                        let sole_part = if n == 1 {
                            "1 tracked action links only to this meeting".to_string()
                        } else {
                            format!("{n} tracked actions link only to this meeting")
                        };
                        let shared_part = if s == 1 {
                            "1 also links to another meeting".to_string()
                        } else {
                            format!("{s} also link to other meetings")
                        };
                        format!(
                            "{sole_part}; {shared_part}. All stay in Actions by default."
                        )
                    }
                };
                body = body.child(
                    text(note)
                        .key(keys::TRASH_ACTIONS_NOTE)
                        .font(p.k.ty.ui)
                        .color(p.text())
                        .wrap(),
                );
            }
            if sole > 0 {
                let checkbox_label = match (sole, shared) {
                    (1, 0) => {
                        "Also permanently delete 1 tracked action (can't be restored with the meeting)"
                            .to_string()
                    }
                    (n, 0) => format!(
                        "Also permanently delete {n} tracked actions (can't be restored with the meeting)"
                    ),
                    (1, _) => {
                        "Also permanently delete the 1 tracked action linked only to this meeting (can't be restored with the meeting)"
                            .to_string()
                    }
                    (n, _) => format!(
                        "Also permanently delete the {n} tracked actions linked only to this meeting (can't be restored with the meeting)"
                    ),
                };
                body = body.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            Checkbox::new(delete_checked)
                                .on_toggle(|ui: &mut Ui| ui.toggle_trash_delete_actions())
                                .build(p.k)
                                .label(checkbox_label.clone())
                                .key(keys::TRASH_DELETE_ACTIONS)
                                .mt(2.0),
                        )
                        .child(
                            text(checkbox_label)
                                .font(p.k.ty.ui)
                                .color(p.text())
                                .wrap()
                                .grow(1.0)
                                .shrink()
                                .a11y_hidden(),
                        ),
                );
            }
            Dialog::new(
                keys::TRASH_DIALOG,
                format!("Move \u{201C}{title}\u{201D} to the Trash?"),
            )
            .open(true)
            .fit()
            .width(420.0)
            .on_close(|ui: &mut Ui| ui.close_project_dialog())
            .child(body)
            .child(footer(
                p,
                Button::new("Move to Trash")
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .on_press(|ui: &mut Ui| ui.trash_meeting())
                    .build(p.k)
                    .pressable()
                    .key(keys::TRASH_CONFIRM),
            ))
            .build(p.k, layer);
        }
        Some(ProjectDialog::Refused { title, reason }) => Dialog::new(
            keys::TRASH_DIALOG,
            format!("\u{201C}{title}\u{201D} stays where it is"),
        )
        .open(true)
        .fit()
        .width(420.0)
        .on_close(|ui: &mut Ui| ui.close_project_dialog())
        .child(
            text(reason.clone())
                .key("trash-detail")
                .font(p.k.ty.ui)
                .color(p.muted())
                .wrap()
                .px(16.0),
        )
        .child(
            row()
                .w_full()
                .padding(16.0)
                .center_y()
                .child(el().grow(1.0))
                .child(
                    Button::new("OK")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.close_project_dialog())
                        .build(p.k)
                        .pressable()
                        .key(keys::TRASH_OK),
                ),
        )
        .build(p.k, layer),
        Some(ProjectDialog::TrashPartial { title, reason }) => Dialog::new(
            keys::TRASH_DIALOG,
            format!("\u{201C}{title}\u{201D} moved to the Trash"),
        )
        .open(true)
        .fit()
        .width(420.0)
        .on_close(|ui: &mut Ui| ui.close_project_dialog())
        .child(
            text(reason.clone())
                .key("trash-detail")
                .font(p.k.ty.ui)
                .color(p.muted())
                .wrap()
                .px(16.0),
        )
        .child(
            row()
                .w_full()
                .padding(16.0)
                .center_y()
                .child(el().grow(1.0))
                .child(
                    Button::new("OK")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.close_project_dialog())
                        .build(p.k)
                        .pressable()
                        .key(keys::TRASH_OK),
                ),
        )
        .build(p.k, layer),
    }
}

fn edit_dialog(ui: &Ui, editor: &Editor, p: Paint, layer: &mut Vec<El>) {
    let named = !editor.name.text.trim().is_empty();
    let defaults = match &editor.defaults {
        Some(defaults) => describe(ui, defaults),
        None => "None".to_string(),
    };
    let mut choices = row().gap(6.0).child(
        Button::new("Use the card's choices")
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .help("The new-meeting card's language, source, type and switches")
            .on_press(|ui: &mut Ui| ui.use_card_choices())
            .build(p.k)
            .pressable()
            .key(keys::PROJECT_USE_CARD),
    );
    if editor.defaults.is_some() {
        choices = choices.child(
            Button::new("Clear")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.clear_defaults())
                .build(p.k)
                .pressable()
                .key(keys::PROJECT_CLEAR_DEFAULTS),
        );
    }
    let body = col()
        .w_full()
        .px(16.0)
        .gap(12.0)
        .child(labelled(
            p,
            "Name",
            TextInput::new(&editor.name)
                .label("Name")
                .placeholder("Project name")
                .width(None)
                .on_edit(|ui: &mut Ui| match &mut ui.project_dialog {
                    Some(ProjectDialog::Edit(editor)) => &mut editor.name,
                    _ => &mut ui.spare_edit,
                })
                .on_key(|ui: &mut Ui, event, _| {
                    let enter = event.key == Key::Enter;
                    if enter {
                        ui.save_project_edit();
                    }
                    enter
                })
                .build(p.k)
                .key(keys::PROJECT_NAME),
            None,
        ))
        .child(labelled(
            p,
            "Instructions",
            TextArea::new(&editor.instructions)
                .label("Instructions")
                .placeholder("What the summary should keep in mind for this project")
                .rows(4)
                .width(None)
                .on_edit(|ui: &mut Ui| match &mut ui.project_dialog {
                    Some(ProjectDialog::Edit(editor)) => &mut editor.instructions,
                    _ => &mut ui.spare_edit,
                })
                .build(p.k)
                .key(keys::PROJECT_INSTRUCTIONS),
            Some(
                "Given to the local model with the project's earlier meetings when it \
                 writes a meeting's summary.",
            ),
        ))
        .child(labelled(
            p,
            "Terms",
            TextInput::new(&editor.terms)
                .label("Terms")
                .placeholder("Names, products and jargon, separated by commas")
                .width(None)
                .on_edit(|ui: &mut Ui| match &mut ui.project_dialog {
                    Some(ProjectDialog::Edit(editor)) => &mut editor.terms,
                    _ => &mut ui.spare_edit,
                })
                .build(p.k)
                .key(keys::PROJECT_TERMS),
            Some(
                "The speech engines listen for these in the project's meetings and spell \
                 them as written, before the terms in Settings.",
            ),
        ))
        .child(labelled(
            p,
            "Capture defaults",
            col()
                .w_full()
                .gap(8.0)
                .child(
                    text(defaults)
                        .key(keys::PROJECT_DEFAULTS)
                        .font(p.k.ty.ui)
                        .color(p.text())
                        .wrap(),
                )
                .child(choices),
            Some("Picking the project on the new-meeting card sets these."),
        ));
    Dialog::new(keys::PROJECT_DIALOG, "Edit project")
        .open(true)
        .fit()
        .width(460.0)
        .on_close(|ui: &mut Ui| ui.close_project_dialog())
        .child(body)
        .child(footer(
            p,
            Button::new("Save")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(!named)
                .on_press(|ui: &mut Ui| ui.save_project_edit())
                .build(p.k)
                .pressable()
                .key(keys::PROJECT_SAVE),
        ))
        .build(p.k, layer);
}

/// A label over its control, with `help` as the help of a button beside
/// the label.
fn labelled(p: Paint, title: &str, control: El, help: Option<&str>) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .gap(2.0)
                .min_h(22.0)
                .center_y()
                .child(
                    text(title.to_string())
                        .font(p.k.ty.small_medium)
                        .color(p.muted()),
                )
                .children(help.map(|help| {
                    let key = format!("project-{}-help", title.to_lowercase().replace(' ', "-"));
                    super::setup::help(p, help, &key)
                })),
        )
        .child(control)
}

/// Cancel and the dialog's action, at its foot.
fn footer(p: Paint, action: El) -> El {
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
                .on_press(|ui: &mut Ui| ui.close_project_dialog())
                .build(p.k)
                .pressable()
                .key(keys::PROJECT_CANCEL),
        )
        .child(action)
}

fn capitalize_sentence(text: &str) -> String {
    let mut reason = text.trim_end_matches('.').to_string();
    if let Some(first) = reason.get(..1) {
        reason = format!("{}{}.", first.to_uppercase(), &reason[1..]);
    }
    reason
}
