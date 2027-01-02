//! The Summary Formats window: create, duplicate, edit and delete custom
//! summary formats beside the four built-in ones, which it shows read only
//! ([`crate::summary_formats`]). Built as the Meeting Types and Settings
//! windows are ([`crate::types_window`], [`crate::settings_window`]): a fixed
//! window of sections with help buttons and raised cards, typing saved once it
//! pauses for a quarter second, and button, toggle, segment and reorder
//! actions saved at once.
//!
//! At the top: the format picker, the Built in tag for built-ins, New,
//! Duplicate, and Delete for custom formats (armed by the first press). Below:
//! Name, Length, Instructions (custom only), Sections (add, edit, reorder,
//! remove) and Outcome lists.

use std::time::Duration;

use attune_core::summary_formats::{
    CustomSection, CustomSummaryFormat, IncludedOutcomes, SummaryFormat, SummaryLength,
};
use rune::{AppSpec, Cx, El, ScrollSpec, TextEdit, Tx, Waker, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, MenuItem,
    Placement, SegmentedControl, Switch, TextArea, TextInput, glyphs,
};
use rune_theme_opencode::icons;

use crate::screen::MenuMotion;
use crate::settings_window::{DRAFT_DELAY, card, help, line, section, tag};
use crate::style::{Paint, Pressable, metrics};
use crate::summary_formats::SummaryFormats;

/// The window's size, fixed as Settings' and Meeting Types' are; the body
/// scrolls once it outgrows it.
pub const SIZE: (f32, f32) = (560.0, 620.0);

/// Keys tests address.
pub mod keys {
    /// The format picker (`formats-picker-button`, items
    /// `formats-picker-item<i>`: built-in formats, then custom formats),
    /// the built-in tag, New, Duplicate and Delete.
    pub const PICKER: &str = "formats-picker";
    pub const BUILT_IN: &str = "formats-built-in";
    pub const NEW: &str = "formats-new";
    pub const DUPLICATE: &str = "formats-duplicate";
    pub const DELETE: &str = "formats-delete";
    /// The format's name: a field for a custom format, text for a built-in.
    pub const NAME: &str = "formats-name";
    /// Length: a segmented control (`formats-length/segment<i>`) for a custom
    /// format, text for a built-in.
    pub const LENGTH: &str = "formats-length";
    /// Overall style and focus instructions (`TextArea`, custom only).
    pub const INSTRUCTIONS: &str = "formats-instructions";
    /// Sections: Add section, and per section `formats-section-<i>` with
    /// `-title-<i>`, `-instructions-<i>`, `-up-<i>`, `-down-<i>`, `-remove-<i>`.
    pub const SECTION_ADD: &str = "formats-section-add";
    pub const SECTION: &str = "formats-section";
    /// Outcome list switches (custom only).
    pub const OUTCOME_DECISIONS: &str = "formats-outcome-decisions";
    pub const OUTCOME_ACTION_ITEMS: &str = "formats-outcome-action-items";
    pub const OUTCOME_OPEN_QUESTIONS: &str = "formats-outcome-open-questions";
    pub const OUTCOME_RISKS: &str = "formats-outcome-risks";
    pub const OUTCOME_MEETING_TYPE: &str = "formats-outcome-meeting-type";
}

/// One section row as edited, with a stable ID so callbacks never target the
/// wrong row after removals or reorders.
struct SectionRow {
    id: u64,
    title: TextEdit,
    instructions: TextEdit,
}

/// Which text field an edit goes to.
#[derive(Clone, Copy)]
enum Field {
    Name,
    Instructions,
    SectionTitle(u64),
    SectionInstructions(u64),
}

/// Which outcome list switch was toggled.
#[derive(Clone, Copy)]
enum OutcomeToggle {
    Decisions,
    ActionItems,
    OpenQuestions,
    Risks,
    MeetingType,
}

/// One of the person's custom formats as edited.
struct FormatEditor {
    id: String,
    name: TextEdit,
    length: SummaryLength,
    instructions: TextEdit,
    sections: Vec<SectionRow>,
    outcomes: IncludedOutcomes,
    next_row: u64,
    /// Where an edit for a removed row lands; never saved.
    detached: TextEdit,
    /// The section row added last: only it arrives with motion.
    added: Option<u64>,
    /// When the typed text first differed from what is saved.
    typed_since: Option<f64>,
}

impl FormatEditor {
    fn of(format: &CustomSummaryFormat) -> FormatEditor {
        let mut editor = FormatEditor {
            id: format.id.clone(),
            name: TextEdit::new(format.name.clone()),
            length: format.length,
            instructions: TextEdit::new(format.instructions.clone()),
            sections: Vec::new(),
            outcomes: format.outcomes.clone(),
            next_row: 0,
            detached: TextEdit::default(),
            added: None,
            typed_since: None,
        };
        for section in &format.sections {
            editor.push_section(section);
        }
        editor
    }

    fn row_id(&mut self) -> u64 {
        self.next_row += 1;
        self.next_row
    }

    fn push_section(&mut self, section: &CustomSection) -> u64 {
        let id = self.row_id();
        self.sections.push(SectionRow {
            id,
            title: TextEdit::new(section.title.clone()),
            instructions: TextEdit::new(section.instructions.clone()),
        });
        id
    }

    fn field(&mut self, field: Field) -> &mut TextEdit {
        let found = match field {
            Field::Name => Some(&mut self.name),
            Field::Instructions => Some(&mut self.instructions),
            Field::SectionTitle(id) => self
                .sections
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.title),
            Field::SectionInstructions(id) => self
                .sections
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.instructions),
        };
        match found {
            Some(edit) => edit,
            None => {
                self.detached = TextEdit::default();
                &mut self.detached
            }
        }
    }

    fn blur(&mut self) {
        self.name.focused = false;
        self.instructions.focused = false;
        for row in &mut self.sections {
            row.title.focused = false;
            row.instructions.focused = false;
        }
    }

    fn project(&self) -> CustomSummaryFormat {
        CustomSummaryFormat::new(
            self.id.clone(),
            &self.name.text,
            self.length,
            &self.instructions.text,
            self.sections
                .iter()
                .map(|r| CustomSection::new(&r.title.text, &r.instructions.text))
                .collect(),
            self.outcomes.clone(),
        )
    }
}

/// The Summary Formats window's state.
pub struct FormatsUi {
    formats: SummaryFormats,
    seen: u64,
    selected: String,
    editor: Option<FormatEditor>,
    picker: bool,
    armed: bool,
    detached: TextEdit,
}

impl FormatsUi {
    /// The window over `formats`, showing Standard.
    pub fn new(formats: SummaryFormats) -> Self {
        let seen = formats.own().0;
        FormatsUi {
            formats,
            seen,
            selected: SummaryFormat::Standard.id().to_string(),
            editor: None,
            picker: false,
            armed: false,
            detached: TextEdit::default(),
        }
    }

    fn shown(&self) -> SummaryFormat {
        self.formats.find(&self.selected).unwrap_or_default()
    }

    /// Shows the format `id` names.
    pub fn select(&mut self, id: &str) {
        self.save_now();
        self.picker = false;
        self.armed = false;
        let format = self.formats.find(id).unwrap_or_default();
        self.editor = format.as_custom().map(FormatEditor::of);
        self.selected = format.id().to_string();
    }

    /// Opens the format picker: for goldens.
    pub fn open_picker(&mut self) {
        self.picker = true;
    }

    /// Creates a new blank custom format and focuses its name field.
    pub fn create_new(&mut self) {
        self.add_custom(CustomSummaryFormat::new_blank());
    }

    /// Duplicates the shown format into a new custom format and focuses its
    /// name field.
    pub fn duplicate(&mut self) {
        self.save_now();
        let copy = self.shown().duplicate();
        self.add_custom(copy);
    }

    fn add_custom(&mut self, created: CustomSummaryFormat) {
        self.save_now();
        let (_, mut own) = self.formats.own();
        own.push(created.clone());
        self.formats.set(own);
        self.seen = self.formats.own().0;
        self.select(&created.id);
        if let Some(editor) = &mut self.editor {
            editor.name.focused = true;
        }
    }

    /// Delete: the first press arms it, the second deletes the custom format
    /// and selects Standard.
    pub fn delete(&mut self) {
        if self.editor.is_none() {
            return;
        }
        if !self.armed {
            self.armed = true;
            return;
        }
        let (_, mut own) = self.formats.own();
        own.retain(|f| f.id != self.selected);
        self.editor = None;
        self.formats.set(own);
        self.seen = self.formats.own().0;
        self.select(SummaryFormat::Standard.id());
    }

    fn save_now(&mut self) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.typed_since = None;
        let edited = editor.project();
        let (_, mut own) = self.formats.own();
        if let Some(slot) = own.iter_mut().find(|f| f.id == edited.id) {
            if *slot == edited {
                return;
            }
            *slot = edited;
            self.formats.set(own);
            self.seen = self.formats.own().0;
        }
    }

    fn save_typing(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let saved = self
            .formats
            .find(&self.selected)
            .and_then(|f| f.as_custom().cloned());
        let Some(editor) = &mut self.editor else {
            return false;
        };
        if Some(editor.project()) == saved {
            editor.typed_since = None;
            return false;
        }
        let since = *editor.typed_since.get_or_insert(clock);
        if clock - since >= DRAFT_DELAY {
            self.save_now();
            true
        } else {
            tx.wake_after(Duration::from_secs_f64(DRAFT_DELAY - (clock - since)));
            false
        }
    }

    fn edit(&mut self, field: Field) -> &mut TextEdit {
        match &mut self.editor {
            Some(editor) => editor.field(field),
            None => {
                self.detached = TextEdit::default();
                &mut self.detached
            }
        }
    }

    /// Adds an empty section card, focused on its heading.
    pub fn add_section(&mut self) {
        self.armed = false;
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.sections.len() >= CustomSummaryFormat::MAX_SECTIONS {
            return;
        }
        editor.blur();
        let id = editor.push_section(&CustomSection::new("", ""));
        editor.field(Field::SectionTitle(id)).focused = true;
        editor.added = Some(id);
    }

    fn remove_section(&mut self, id: u64) {
        self.armed = false;
        if let Some(editor) = &mut self.editor {
            editor.sections.retain(|r| r.id != id);
        }
        self.save_now();
    }

    fn move_section(&mut self, id: u64, delta: isize) {
        self.armed = false;
        if let Some(editor) = &mut self.editor
            && let Some(pos) = editor.sections.iter().position(|r| r.id == id)
        {
            let target = pos.checked_add_signed(delta);
            if let Some(target) = target.filter(|&t| t < editor.sections.len()) {
                editor.sections.swap(pos, target);
            }
        }
        self.save_now();
    }

    fn set_length(&mut self, length: SummaryLength) {
        self.armed = false;
        if let Some(editor) = &mut self.editor {
            editor.length = length;
        }
        self.save_now();
    }

    fn toggle_outcome(&mut self, which: OutcomeToggle) {
        self.armed = false;
        if let Some(editor) = &mut self.editor {
            let slot = match which {
                OutcomeToggle::Decisions => &mut editor.outcomes.decisions,
                OutcomeToggle::ActionItems => &mut editor.outcomes.action_items,
                OutcomeToggle::OpenQuestions => &mut editor.outcomes.open_questions,
                OutcomeToggle::Risks => &mut editor.outcomes.risks,
                OutcomeToggle::MeetingType => &mut editor.outcomes.meeting_type,
            };
            *slot = !*slot;
        }
        self.save_now();
    }
}

impl Drop for FormatsUi {
    fn drop(&mut self) {
        self.save_now();
    }
}

/// `App::on_close` / `App::on_quit`: flushes any typed draft before the window
/// hides or the app exits, so closing right after typing never loses the last
/// edit.
pub fn on_close(ui: &mut FormatsUi, _tx: &mut Tx) {
    ui.save_now();
}

/// The window's spec.
pub fn spec() -> AppSpec<FormatsUi> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some(SIZE),
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new(
            "Summary Formats",
            SIZE,
            || FormatsUi::new(SummaryFormats::default()),
            view,
        )
    }
}

fn setup(ui: &mut FormatsUi, waker: Waker) {
    ui.formats.subscribe(move || waker());
}

fn poll(ui: &mut FormatsUi, clock: f64, tx: &mut Tx) -> bool {
    let saved = ui.save_typing(clock, tx);
    let (revision, _) = ui.formats.own();
    let typing = ui.editor.as_ref().is_some_and(|e| e.typed_since.is_some());
    if revision == ui.seen || typing {
        return saved;
    }
    ui.seen = revision;
    let selected = ui.selected.clone();
    ui.select(&selected);
    true
}

pub fn view(ui: &FormatsUi, cx: &mut Cx<FormatsUi>) -> El {
    let p = Paint::new(cx.system_dark(), cx.env().scale, cx.is_reduced_motion());
    let mut layer = Vec::new();
    let shown = ui.shown();
    let page = match &ui.editor {
        Some(editor) => editing(editor, p),
        None => built_in(&shown, p),
    };
    let body = col()
        .key("formats")
        .w_full()
        .h_full()
        .fill(p.canvas_fill())
        .child(bar(ui, &shown, p, &mut layer))
        .child(
            col()
                .key("formats-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .px(metrics::GUTTER)
                .pt(14.0)
                .pb(metrics::GUTTER)
                .gap(20.0)
                .children(page),
        );
    rune_kit::root(body, layer)
}

/// Top bar: format picker, Built in tag, New, Duplicate, and Delete.
fn bar(ui: &FormatsUi, shown: &SummaryFormat, p: Paint, layer: &mut Vec<El>) -> El {
    let mut menu = KitMenu::new(keys::PICKER)
        .gutter(4.0)
        .min_width(240.0)
        .open(ui.picker)
        .on_close(|ui: &mut FormatsUi| ui.picker = false);
    let (_, own) = ui.formats.own();
    let item = |id: String, name: String| {
        let checked = id == shown.id();
        MenuItem::new(name)
            .checked(checked)
            .on_select(move |ui: &mut FormatsUi| ui.select(&id))
    };
    for format in SummaryFormat::BUILT_IN {
        menu = menu.item(item(format.id().to_string(), format.name().to_string()));
    }
    if !own.is_empty() {
        menu = menu.separator();
    }
    for format in &own {
        menu = menu.item(item(format.id.clone(), format.name.clone()));
    }
    let title = shown.name().to_string();
    let trigger = Button::new(title.clone())
        .variant(ButtonVariant::Neutral)
        .control_size(ControlSize::Small)
        .label_with(move |font, ink| {
            row()
                .gap(6.0)
                .center_y()
                .child(text(title).font(font).color(ink).truncate().shrink())
                .child(
                    rune::icon(&icons::CHEVRON_DOWN, 12.0)
                        .color(ink)
                        .a11y_hidden(),
                )
        })
        .expanded(ui.picker)
        .help("The summary format shown")
        .on_press(|ui: &mut FormatsUi| ui.picker = !ui.picker)
        .build(p.k)
        .pressable()
        .key(format!("{}-button", keys::PICKER));
    let mut bar = row()
        .w_full()
        .gap(8.0)
        .px(metrics::GUTTER)
        .pt(14.0)
        .pb(4.0)
        .center_y()
        .child(
            menu.trigger(trigger)
                .build_moving(Placement::BottomStart, p, layer),
        );
    if shown.is_built_in() {
        bar = bar.child(tag(p, "Built in".into(), keys::BUILT_IN.into()));
    }
    bar = bar
        .child(el().grow(1.0))
        .child(
            Button::new("New")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .icon(&icons::PLUS)
                .help("Create a new custom summary format")
                .on_press(|ui: &mut FormatsUi| ui.create_new())
                .build(p.k)
                .pressable()
                .key(keys::NEW),
        )
        .child(
            Button::new("Duplicate")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .help("Make an editable copy of this format")
                .on_press(|ui: &mut FormatsUi| ui.duplicate())
                .build(p.k)
                .pressable()
                .key(keys::DUPLICATE),
        );
    if ui.editor.is_some() {
        bar = bar.child(
            Button::new(if ui.armed { "Delete?" } else { "Delete" })
                .variant(if ui.armed {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::GhostMuted
                })
                .control_size(ControlSize::Small)
                .help("Delete this format; existing meetings keep their summaries")
                .on_press(|ui: &mut FormatsUi| ui.delete())
                .build(p.k)
                .pressable()
                .key(keys::DELETE),
        );
    }
    bar
}

const LENGTH_HELP: &str = "How thorough the written sections should be: Brief aims for a one-minute \
     read; Standard is concise and complete; Detailed walks through the meeting for someone who missed it.";
const INSTRUCTIONS_HELP: &str = "Optional style, audience, or focus preferences for the summary. \
     Source, grounding, speaker-reference, and language rules still apply.";
const SECTIONS_HELP: &str = "The Markdown headings the model writes in order, with an optional \
     focus note for each. Without sections or instructions, only the checked outcome lists appear.";
const OUTCOMES_HELP: &str = "Extracted outcome lists Attune appends from the Outcomes tab after \
     the model's written sections, skipping any heading already listed above.";

/// A built-in format shown read only.
fn built_in(format: &SummaryFormat, p: Paint) -> Vec<El> {
    let muted =
        |s: String, key: String| text(s).key(key).font(p.k.ty.small).color(p.muted()).wrap();
    let name = section(
        p,
        "Name",
        Vec::new(),
        card(p, vec![line_text(p, format.name(), Some(keys::NAME))]),
    );
    let length_label = match format {
        SummaryFormat::Standard => "Standard",
        SummaryFormat::Brief => "Brief",
        SummaryFormat::Detailed => "Detailed",
        SummaryFormat::DecisionsAndActions => "Outcomes only",
        SummaryFormat::Custom(c) => c.length.name(),
    };
    let length = section(
        p,
        "Length",
        vec![help(p, LENGTH_HELP, "formats-length-help")],
        card(p, vec![line_text(p, length_label, Some(keys::LENGTH))]),
    );
    let sections_card = match format {
        SummaryFormat::Standard => card(p, vec![line_text(p, "The meeting type's sections", None)]),
        SummaryFormat::Detailed => card(
            p,
            vec![line_text(
                p,
                "The meeting type's sections, plus Discussion",
                None,
            )],
        ),
        SummaryFormat::Brief => card(
            p,
            vec![
                col()
                    .key(format!("{}-0", keys::SECTION))
                    .w_full()
                    .px(14.0)
                    .py(10.0)
                    .gap(2.0)
                    .child(
                        text("In brief")
                            .key(format!("{}-title-0", keys::SECTION))
                            .font(p.k.ty.ui_medium)
                            .color(p.strong()),
                    )
                    .child(muted(
                        "At most five bullet points, one line each: what the meeting was for, what it settled, and what happens next.".into(),
                        format!("{}-instructions-0", keys::SECTION),
                    )),
            ],
        ),
        SummaryFormat::DecisionsAndActions => card(p, vec![line_text(p, "None", None)]),
        SummaryFormat::Custom(_) => card(p, vec![line_text(p, "None", None)]),
    };
    let outcome_names: &[&str] = match format {
        SummaryFormat::Standard | SummaryFormat::Detailed => &[
            "Decisions",
            "Action items",
            "Open questions",
            "Meeting type's outcomes",
        ],
        SummaryFormat::Brief => &["Action items"],
        SummaryFormat::DecisionsAndActions => &["Decisions", "Action items"],
        SummaryFormat::Custom(_) => &[],
    };
    let outcomes_card = card(
        p,
        outcome_names
            .iter()
            .map(|label| line_text(p, label, None))
            .collect(),
    );
    vec![
        name,
        length,
        section(
            p,
            "Sections",
            vec![help(p, SECTIONS_HELP, "formats-sections-help")],
            sections_card,
        ),
        section(
            p,
            "Outcome lists",
            vec![help(p, OUTCOMES_HELP, "formats-outcomes-help")],
            outcomes_card,
        ),
    ]
}

fn line_text(p: Paint, title: &str, key: Option<&str>) -> El {
    let line_el = line(p, title, Vec::new());
    match key {
        Some(key) => line_el.key(key),
        None => line_el,
    }
}

fn input(
    edit: &TextEdit,
    label: String,
    placeholder: &str,
    field: Field,
    key: String,
    p: Paint,
) -> El {
    TextInput::new(edit)
        .label(label)
        .placeholder(placeholder)
        .width(None)
        .on_edit(move |ui: &mut FormatsUi| ui.edit(field))
        .build(p.k)
        .key(key)
}

fn row_card(p: Paint, key: String) -> El {
    p.card_depth(
        col()
            .key(key)
            .w_full()
            .gap(8.0)
            .padding(12.0)
            .radius(p.k.radius.lg)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak),
    )
}

fn empty(p: Paint, what: &str, key: &str) -> El {
    card(
        p,
        vec![
            row().w_full().min_h(42.0).px(14.0).center_y().child(
                text(what.to_string())
                    .key(key)
                    .font(p.k.ty.ui)
                    .color(p.muted()),
            ),
        ],
    )
}

/// One of the person's custom formats: every field editable.
fn editing(editor: &FormatEditor, p: Paint) -> Vec<El> {
    let arrive = |id: u64, el: El| {
        if editor.added == Some(id) {
            el.transition(p.arrive_transition())
        } else {
            el
        }
    };

    let name = section(
        p,
        "Name",
        Vec::new(),
        card(
            p,
            vec![
                row().w_full().min_h(42.0).px(8.0).center_y().child(
                    input(
                        &editor.name,
                        "Name".into(),
                        "Name of the summary format",
                        Field::Name,
                        keys::NAME.into(),
                        p,
                    )
                    .grow(1.0)
                    .shrink(),
                ),
            ],
        ),
    );

    let lengths: Vec<&str> = SummaryLength::ALL.iter().map(|l| l.name()).collect();
    let selected = SummaryLength::ALL.iter().position(|l| *l == editor.length);
    let length = section(
        p,
        "Length",
        vec![help(p, LENGTH_HELP, "formats-length-help")],
        card(
            p,
            vec![
                row()
                    .w_full()
                    .min_h(42.0)
                    .px(12.0)
                    .py(6.0)
                    .center_y()
                    .child(
                        SegmentedControl::new(&lengths, selected)
                            .label("Length")
                            .fit()
                            .on_pick(|ui: &mut FormatsUi, index, _| {
                                if let Some(&choice) = SummaryLength::ALL.get(index) {
                                    ui.set_length(choice);
                                }
                            })
                            .build(p.k)
                            .key(keys::LENGTH),
                    ),
            ],
        ),
    );

    let instructions = section(
        p,
        "Instructions",
        vec![help(p, INSTRUCTIONS_HELP, "formats-instructions-help")],
        card(
            p,
            vec![
                row().w_full().padding(8.0).child(
                    TextArea::new(&editor.instructions)
                        .label("Instructions")
                        .placeholder("Tone, audience, or focus (optional)")
                        .rows(4)
                        .width(None)
                        .on_edit(|ui: &mut FormatsUi| ui.edit(Field::Instructions))
                        .build(p.k)
                        .key(keys::INSTRUCTIONS)
                        .grow(1.0)
                        .shrink(),
                ),
            ],
        ),
    );

    let mut sections_col = col().w_full().gap(10.0);
    if editor.sections.is_empty() {
        sections_col = sections_col.child(empty(p, "None yet", "formats-sections-empty"));
    }
    let count = editor.sections.len();
    for (n, row_data) in editor.sections.iter().enumerate() {
        let id = row_data.id;
        let title = match row_data.title.text.trim() {
            "" => format!("Section {}", n + 1),
            named => named.to_string(),
        };
        let card_el = row_card(p, format!("{}-{n}", keys::SECTION))
            .child(
                row()
                    .w_full()
                    .gap(4.0)
                    .center_y()
                    .child(
                        input(
                            &row_data.title,
                            format!("{title} heading"),
                            "Heading (Executive summary)",
                            Field::SectionTitle(id),
                            format!("{}-title-{n}", keys::SECTION),
                            p,
                        )
                        .grow(1.0)
                        .shrink(),
                    )
                    .child(
                        IconButton::new(&glyphs::CHEVRON_UP)
                            .variant(IconButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .label(format!("Move {title} up"))
                            .help("Move section up")
                            .disabled(n == 0)
                            .on_press(move |ui: &mut FormatsUi| ui.move_section(id, -1))
                            .build(p.k)
                            .pressable()
                            .key(format!("{}-up-{n}", keys::SECTION)),
                    )
                    .child(
                        IconButton::new(&glyphs::CHEVRON_DOWN)
                            .variant(IconButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .label(format!("Move {title} down"))
                            .help("Move section down")
                            .disabled(n + 1 >= count)
                            .on_press(move |ui: &mut FormatsUi| ui.move_section(id, 1))
                            .build(p.k)
                            .pressable()
                            .key(format!("{}-down-{n}", keys::SECTION)),
                    )
                    .child(
                        IconButton::new(&icons::MINUS)
                            .variant(IconButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .label(format!("Remove {title}"))
                            .help("Remove this section")
                            .on_press(move |ui: &mut FormatsUi| ui.remove_section(id))
                            .build(p.k)
                            .pressable()
                            .key(format!("{}-remove-{n}", keys::SECTION)),
                    ),
            )
            .child(input(
                &row_data.instructions,
                format!("{title} focus"),
                "What to cover (optional)",
                Field::SectionInstructions(id),
                format!("{}-instructions-{n}", keys::SECTION),
                p,
            ));
        sections_col = sections_col.child(arrive(id, card_el));
    }

    let sections = section(
        p,
        "Sections",
        vec![
            help(p, SECTIONS_HELP, "formats-sections-help"),
            Button::new("Add section")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .icon(&icons::PLUS)
                .disabled(editor.sections.len() >= CustomSummaryFormat::MAX_SECTIONS)
                .help("Add a written section to the summary")
                .on_press(|ui: &mut FormatsUi| ui.add_section())
                .build(p.k)
                .pressable()
                .key(keys::SECTION_ADD),
        ],
        sections_col,
    );

    let outcome_row = |label: &str, on: bool, which: OutcomeToggle, key: &str| {
        line(
            p,
            label,
            vec![
                Switch::new(on)
                    .label(label)
                    .hide_label()
                    .control_size(ControlSize::Small)
                    .on_toggle(move |ui: &mut FormatsUi| ui.toggle_outcome(which))
                    .build(p.k)
                    .key(key),
            ],
        )
    };
    let outcomes = section(
        p,
        "Outcome lists",
        vec![help(p, OUTCOMES_HELP, "formats-outcomes-help")],
        card(
            p,
            vec![
                outcome_row(
                    "Decisions",
                    editor.outcomes.decisions,
                    OutcomeToggle::Decisions,
                    keys::OUTCOME_DECISIONS,
                ),
                outcome_row(
                    "Action items",
                    editor.outcomes.action_items,
                    OutcomeToggle::ActionItems,
                    keys::OUTCOME_ACTION_ITEMS,
                ),
                outcome_row(
                    "Open questions",
                    editor.outcomes.open_questions,
                    OutcomeToggle::OpenQuestions,
                    keys::OUTCOME_OPEN_QUESTIONS,
                ),
                outcome_row(
                    "Risks",
                    editor.outcomes.risks,
                    OutcomeToggle::Risks,
                    keys::OUTCOME_RISKS,
                ),
                outcome_row(
                    "Meeting type's outcomes",
                    editor.outcomes.meeting_type,
                    OutcomeToggle::MeetingType,
                    keys::OUTCOME_MEETING_TYPE,
                ),
            ],
        ),
    );

    vec![name, length, instructions, sections, outcomes]
}
