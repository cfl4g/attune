//! The shared Details popover: edits a meeting's title, location and context
//! from both the live page's title bar and a saved meeting's header.
//!
//! While a meeting records, Save sends `Command::Details` to the session,
//! which publishes the new details in its snapshot and saves them at Stop.
//! On a saved meeting, Save sends `Library::set_details` to the library
//! thread. Read-only meetings disable the button.

use attune_core::meeting::Origin;
use attune_core::session::{Command, Phase, SessionSnapshot};
use attune_core::store::MeetingDetails;
use attune_core::transcript::MeetingId;
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Placement, Popover, TextArea, TextInput};

use super::{MeetingPage, Ui, keys};
use crate::style::{Paint, Pressable};

/// Which meeting the open Details popover edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Live,
    Saved(MeetingId),
}

/// The Details popover's fields while it is open.
pub(super) struct DetailsEditor {
    target: Target,
    title: TextEdit,
    location: TextEdit,
    context: TextEdit,
}

impl DetailsEditor {
    fn open(target: Target, details: &MeetingDetails) -> Self {
        let mut title = TextEdit::new(&details.title);
        title.focused = true;
        DetailsEditor {
            target,
            title,
            location: TextEdit::new(&details.location),
            context: TextEdit::new(&details.context),
        }
    }
}

/// Whether the session accepts `Command::Details` in `snapshot`'s phase.
pub(super) fn can_edit_live(snapshot: &SessionSnapshot) -> bool {
    snapshot.meeting.is_some()
        && matches!(
            snapshot.phase,
            Phase::Preparing | Phase::Recording | Phase::Paused | Phase::Stopping
        )
}

impl Ui {
    /// Opens or closes the Details popover for the live meeting.
    pub fn open_live_details(&mut self) {
        if !can_edit_live(&self.snapshot) {
            self.details = None;
            return;
        }
        if self
            .details
            .as_ref()
            .is_some_and(|editor| editor.target == Target::Live)
        {
            self.details = None;
            return;
        }
        self.menu = None;
        self.details = Some(DetailsEditor::open(Target::Live, &self.snapshot.details));
    }

    /// Opens or closes the Details popover for the saved meeting on screen.
    pub fn open_saved_details(&mut self) {
        let Some(saved) = self.meeting().and_then(MeetingPage::saved) else {
            self.details = None;
            return;
        };
        if saved.origin != Origin::Attune {
            self.details = None;
            return;
        }
        let id = saved.id;
        if self
            .details
            .as_ref()
            .is_some_and(|editor| editor.target == Target::Saved(id))
        {
            self.details = None;
            return;
        }
        let details = saved.details();
        self.menu = None;
        self.details = Some(DetailsEditor::open(Target::Saved(id), &details));
    }

    /// Saves the Details popover's fields to the session (live) or library
    /// (saved), then closes it.
    pub fn save_details(&mut self) {
        let Some(editor) = self.details.take() else {
            return;
        };
        let details = MeetingDetails::new(
            &editor.title.text,
            &editor.location.text,
            &editor.context.text,
        );
        match editor.target {
            Target::Live => {
                if can_edit_live(&self.snapshot) && details != self.snapshot.details {
                    self.send(Command::Details(details));
                }
            }
            Target::Saved(id) => {
                if let Some(page) = self.meeting.as_mut().filter(|page| page.id == id) {
                    page.edit_title = "Details not changed";
                }
                let unchanged = self
                    .catalog
                    .open(id)
                    .is_some_and(|open| open.meeting.details() == details);
                if let Some(library) = self.library.as_ref().filter(|_| !unchanged) {
                    library.set_details(id, details);
                }
            }
        }
    }

    /// Closes the Details popover without saving.
    pub fn cancel_details(&mut self) {
        self.details = None;
    }

    /// Whether the Details popover is currently open.
    pub fn details_open(&self) -> bool {
        self.details.is_some()
    }

    fn details_title_edit(&mut self) -> &mut TextEdit {
        match &mut self.details {
            Some(editor) => &mut editor.title,
            None => &mut self.spare_edit,
        }
    }

    fn details_location_edit(&mut self) -> &mut TextEdit {
        match &mut self.details {
            Some(editor) => &mut editor.location,
            None => &mut self.spare_edit,
        }
    }

    fn details_context_edit(&mut self) -> &mut TextEdit {
        match &mut self.details {
            Some(editor) => &mut editor.context,
            None => &mut self.spare_edit,
        }
    }
}

/// The Details trigger button and its shared popover, used on both the live
/// page's title bar and a saved meeting's header.
pub(super) fn trigger(
    ui: &Ui,
    p: Paint,
    layer: &mut Vec<El>,
    placement: Placement,
    disabled: bool,
    help: &'static str,
    on_press: fn(&mut Ui),
) -> El {
    let open = !disabled && ui.details.is_some();
    let button = Button::new("Details")
        .variant(if open {
            ButtonVariant::Neutral
        } else {
            ButtonVariant::GhostMuted
        })
        .control_size(ControlSize::Small)
        .disabled(disabled)
        .help(help)
        .on_press(on_press)
        .build(p.k)
        .pressable()
        .key(keys::DETAILS_BUTTON);
    let mut popover = Popover::new(keys::DETAILS_POPOVER)
        .trigger(button)
        .title("Details")
        .placement(placement)
        .gutter(4.0)
        .padding(12.0)
        .open(open)
        .on_close(|ui: &mut Ui| ui.cancel_details());
    if let Some(editor) = &ui.details {
        popover = popover.child(form(editor, p));
    }
    popover.build(p.k, layer)
}

fn form(editor: &DetailsEditor, p: Paint) -> El {
    col()
        .key("details-form")
        .w(296.0)
        .gap(10.0)
        .child(field(
            p,
            "Title",
            TextInput::new(&editor.title)
                .label("Title")
                .placeholder("Untitled meeting")
                .width(None)
                .on_edit(Ui::details_title_edit)
                .on_submit(|ui: &mut Ui, _| ui.save_details())
                .on_key(escape_cancels)
                .build(p.k)
                .key(keys::DETAILS_TITLE),
        ))
        .child(field(
            p,
            "Location",
            TextInput::new(&editor.location)
                .label("Location")
                .placeholder("Location")
                .width(None)
                .on_edit(Ui::details_location_edit)
                .on_submit(|ui: &mut Ui, _| ui.save_details())
                .on_key(escape_cancels)
                .build(p.k)
                .key(keys::DETAILS_LOCATION),
        ))
        .child(field(
            p,
            "Context",
            TextArea::new(&editor.context)
                .label("Context")
                .placeholder("Context")
                .rows(4)
                .width(None)
                .on_edit(Ui::details_context_edit)
                .on_submit(|ui: &mut Ui, _| ui.save_details())
                .on_key(escape_cancels)
                .build(p.k)
                .key(keys::DETAILS_CONTEXT),
        ))
        .child(
            row()
                .w_full()
                .pt(2.0)
                .gap(6.0)
                .justify_end()
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.cancel_details())
                        .build(p.k)
                        .pressable()
                        .key(keys::DETAILS_CANCEL),
                )
                .child(
                    Button::new("Save")
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.save_details())
                        .build(p.k)
                        .pressable()
                        .key(keys::DETAILS_SAVE),
                ),
        )
}

fn field(p: Paint, title: &str, control: El) -> El {
    col()
        .w_full()
        .gap(4.0)
        .child(
            text(title.to_string())
                .font(p.k.ty.small_medium)
                .color(p.muted()),
        )
        .child(control)
}

fn escape_cancels(ui: &mut Ui, event: &KeyEvent, _tx: &mut Tx) -> bool {
    let escape = event.key == Key::Escape;
    if escape {
        ui.cancel_details();
    }
    escape
}
