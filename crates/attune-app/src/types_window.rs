//! The Meeting Types window: the person's own meeting types, created from
//! scratch or duplicated from a type and edited in place, beside the built-in
//! ones, which it shows read only ([`crate::meeting_types`]). Built as the
//! Summary Formats and Settings windows are ([`crate::formats_window`],
//! [`crate::settings_window`]): a fixed window of sections, each a heading
//! with its help and its add button over raised cards, typing saved once it
//! pauses for a quarter second, and button, menu, reorder, and removal actions
//! saved at once.
//!
//! At the top, the type picker, the Built in tag for built-ins, New,
//! Duplicate, and for one of the person's own, Delete (armed by the first
//! press). Below: Name, Default summary format, Look for, Alert rules,
//! Summary sections, and Starter agenda. The terms a meeting is recognized
//! with are not a type's: they are every meeting's and each project's
//! ([`crate::terms`]).
//!
//! A change applies from the next meeting of the type; a meeting already
//! made keeps the type it ran with unless switched on its saved page. Opening
//! this window from the app menu, Settings › General, or Edit Meeting Types…
//! shows it; closing it hides it.

use std::time::Duration;

use attune_core::alerts::{Level, Rule};
use attune_core::meeting_types::{AgendaTemplate, LookFor, MeetingType};
use attune_core::outcomes::SummaryFormat;
use rune::{AppSpec, Cx, El, ScrollSpec, TextEdit, Tx, Waker, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, MenuItem,
    Placement, SegmentedControl, TextInput, glyphs,
};
use rune_theme_opencode::icons;

use crate::meeting_types::MeetingTypes;
use crate::screen::MenuMotion;
use crate::settings_window::{DRAFT_DELAY, card, help, line, section, tag};
use crate::style::{Paint, Pressable, metrics};
use crate::summary_formats::SummaryFormats;

/// The window's size, fixed as Settings' is; the body scrolls once it
/// outgrows it.
pub const SIZE: (f32, f32) = (560.0, 620.0);

/// Keys tests address.
pub mod keys {
    /// The type picker (`types-picker-button`, items `types-picker-item<i>`:
    /// the built-in types, then the person's own), the built-in tag, New,
    /// Duplicate and Delete.
    pub const PICKER: &str = "types-picker";
    pub const BUILT_IN: &str = "types-built-in";
    pub const NEW: &str = "types-new";
    pub const DUPLICATE: &str = "types-duplicate";
    pub const DELETE: &str = "types-delete";
    /// The name: a field for the person's own type, a line for a built-in.
    pub const NAME: &str = "types-name";
    /// Default summary format picker (`types-default-format-button`, items
    /// `types-default-format-item<i>`: None, built-ins, custom formats) for
    /// custom types, text for built-ins.
    pub const DEFAULT_FORMAT: &str = "types-default-format";
    /// Look for: Add kind, and per kind `types-kind-<i>` with its name
    /// `-name-<i>`, description `-description-<i>`, reorder `-up-<i>` /
    /// `-down-<i>`, and remove `-remove-<i>` (a built-in's name and
    /// description are text).
    pub const KIND_ADD: &str = "types-kind-add";
    pub const KIND: &str = "types-kind";
    /// Alert rules: Add rule, and per rule `types-rule-<i>` with its name
    /// `-name-<i>`, condition `-when-<i>`, cue `-cue-<i>`, level `-level-<i>`
    /// (segments Fewer alerts, Normal, More alerts), reorder `-up-<i>` /
    /// `-down-<i>`, and remove `-remove-<i>`.
    pub const RULE_ADD: &str = "types-rule-add";
    pub const RULE: &str = "types-rule";
    /// Summary sections: Add section, and per section `types-section-<i>`
    /// with its field `-field-<i>`, reorder `-up-<i>` / `-down-<i>`, and
    /// remove `-remove-<i>`.
    pub const SECTION_ADD: &str = "types-section-add";
    pub const SECTION: &str = "types-section";
    /// Starter agenda: Add item, and per item `types-agenda-<i>` with its
    /// topic `-topic-<i>`, done-when `-done-<i>`, reorder `-up-<i>` /
    /// `-down-<i>`, and remove `-remove-<i>`.
    pub const AGENDA_ADD: &str = "types-agenda-add";
    pub const AGENDA: &str = "types-agenda";
}

/// One look-for kind as edited, with an identity that stays with the row
/// as rows before it are removed, so a callback built for a removed row
/// never reaches another one.
struct KindRow {
    id: u64,
    name: TextEdit,
    description: TextEdit,
}

struct RuleRow {
    id: u64,
    name: TextEdit,
    when: TextEdit,
    cue: TextEdit,
    level: Level,
}

struct SectionRow {
    id: u64,
    heading: TextEdit,
}

struct AgendaRow {
    id: u64,
    topic: TextEdit,
    done_when: TextEdit,
}

/// Which text field an edit goes to.
#[derive(Clone, Copy)]
enum Field {
    Name,
    KindName(u64),
    KindDescription(u64),
    RuleName(u64),
    RuleWhen(u64),
    RuleCue(u64),
    Section(u64),
    AgendaTopic(u64),
    AgendaDoneWhen(u64),
}

/// Which list a reorder button targets.
#[derive(Clone, Copy)]
enum ListKind {
    Kind,
    Rule,
    Section,
    Agenda,
}

/// Which dropdown menu is open in this window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenMenu {
    Picker,
    DefaultFormat,
}

/// One of the person's types as edited.
struct TypeEditor {
    id: String,
    name: TextEdit,
    default_summary_format: Option<String>,
    kinds: Vec<KindRow>,
    rules: Vec<RuleRow>,
    sections: Vec<SectionRow>,
    agenda: Vec<AgendaRow>,
    next_row: u64,
    /// What an edit for a row that is gone lands in; never saved.
    detached: TextEdit,
    /// The row an add made last: only it arrives with motion.
    added: Option<u64>,
    /// When the typed text first differed from what is saved.
    typed_since: Option<f64>,
}

impl TypeEditor {
    fn of(kind: &MeetingType) -> TypeEditor {
        let mut editor = TypeEditor {
            id: kind.id.clone(),
            name: TextEdit::new(kind.name.clone()),
            default_summary_format: kind.default_summary_format.clone(),
            kinds: Vec::new(),
            rules: Vec::new(),
            sections: Vec::new(),
            agenda: Vec::new(),
            next_row: 0,
            detached: TextEdit::default(),
            added: None,
            typed_since: None,
        };
        for look_for in &kind.look_for {
            editor.push_kind(look_for);
        }
        for rule in &kind.alert_rules {
            editor.push_rule(rule);
        }
        for heading in &kind.summary_sections {
            editor.push_section(heading);
        }
        for item in &kind.default_agenda {
            editor.push_agenda(item);
        }
        editor
    }

    fn row_id(&mut self) -> u64 {
        self.next_row += 1;
        self.next_row
    }

    fn push_kind(&mut self, look_for: &LookFor) -> u64 {
        let id = self.row_id();
        self.kinds.push(KindRow {
            id,
            name: TextEdit::new(look_for.name.clone()),
            description: TextEdit::new(look_for.description.clone()),
        });
        id
    }

    fn push_rule(&mut self, rule: &Rule) -> u64 {
        let id = self.row_id();
        self.rules.push(RuleRow {
            id,
            name: TextEdit::new(rule.name.clone()),
            when: TextEdit::new(rule.when.clone()),
            cue: TextEdit::new(rule.cue.clone()),
            level: rule.level,
        });
        id
    }

    fn push_section(&mut self, heading: &str) -> u64 {
        let id = self.row_id();
        self.sections.push(SectionRow {
            id,
            heading: TextEdit::new(heading),
        });
        id
    }

    fn push_agenda(&mut self, item: &AgendaTemplate) -> u64 {
        let id = self.row_id();
        self.agenda.push(AgendaRow {
            id,
            topic: TextEdit::new(item.topic.clone()),
            done_when: TextEdit::new(item.done_when.clone().unwrap_or_default()),
        });
        id
    }

    /// The field an edit goes to, or a detached one for a row already
    /// removed.
    fn field(&mut self, field: Field) -> &mut TextEdit {
        let found = match field {
            Field::Name => Some(&mut self.name),
            Field::KindName(id) => self
                .kinds
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.name),
            Field::KindDescription(id) => self
                .kinds
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.description),
            Field::RuleName(id) => self
                .rules
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.name),
            Field::RuleWhen(id) => self
                .rules
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.when),
            Field::RuleCue(id) => self
                .rules
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.cue),
            Field::Section(id) => self
                .sections
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.heading),
            Field::AgendaTopic(id) => self
                .agenda
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.topic),
            Field::AgendaDoneWhen(id) => self
                .agenda
                .iter_mut()
                .find(|r| r.id == id)
                .map(|r| &mut r.done_when),
        };
        match found {
            Some(edit) => edit,
            None => {
                self.detached = TextEdit::default();
                &mut self.detached
            }
        }
    }

    /// Every field unfocused, before another takes the cursor.
    fn blur(&mut self) {
        self.name.focused = false;
        for row in &mut self.kinds {
            row.name.focused = false;
            row.description.focused = false;
        }
        for row in &mut self.rules {
            row.name.focused = false;
            row.when.focused = false;
            row.cue.focused = false;
        }
        for row in &mut self.sections {
            row.heading.focused = false;
        }
        for row in &mut self.agenda {
            row.topic.focused = false;
            row.done_when.focused = false;
        }
    }

    /// The type as saved: cut to the types' limits, rows without content
    /// left out ([`MeetingType::new`]).
    fn project(&self) -> MeetingType {
        MeetingType::new(
            self.id.clone(),
            &self.name.text,
            self.kinds
                .iter()
                .map(|r| LookFor::new(&r.name.text, &r.description.text))
                .collect(),
            self.rules
                .iter()
                .map(|r| Rule::new(&r.name.text, &r.when.text, r.level).with_cue(&r.cue.text))
                .collect(),
            self.sections
                .iter()
                .map(|r| r.heading.text.clone())
                .collect(),
        )
        .with_default_summary_format(self.default_summary_format.as_deref())
        .with_default_agenda(
            self.agenda
                .iter()
                .map(|r| AgendaTemplate::new(&r.topic.text, Some(&r.done_when.text)))
                .collect(),
        )
    }
}

/// The window's state: every type, every summary format, the one shown, and,
/// for one of the person's own, the fields editing it.
pub struct TypesUi {
    types: MeetingTypes,
    formats: SummaryFormats,
    /// The revision of the person's types the window shows.
    seen: u64,
    /// The revision of the person's summary formats the window has seen.
    formats_seen: u64,
    /// The ID of the type shown.
    selected: String,
    editor: Option<TypeEditor>,
    menu: Option<OpenMenu>,
    /// Delete was pressed once: the next press deletes.
    armed: bool,
    /// What an edit for a built-in lands in; never saved.
    detached: TextEdit,
}

impl TypesUi {
    /// The window over `types` and `formats`, showing General.
    pub fn new(types: MeetingTypes, formats: SummaryFormats) -> Self {
        let seen = types.own().0;
        let formats_seen = formats.own().0;
        TypesUi {
            types,
            formats,
            seen,
            formats_seen,
            selected: MeetingType::general().id,
            editor: None,
            menu: None,
            armed: false,
            detached: TextEdit::default(),
        }
    }

    /// The type shown: General if the one selected is gone.
    fn shown(&self) -> MeetingType {
        self.types.find(&self.selected).unwrap_or_default()
    }

    /// Shows the type `id` names.
    pub fn select(&mut self, id: &str) {
        self.save_now();
        self.menu = None;
        self.armed = false;
        let kind = self.types.find(id).unwrap_or_default();
        self.editor = (!kind.is_built_in()).then(|| TypeEditor::of(&kind));
        self.selected = kind.id;
    }

    /// Opens the type picker: for goldens.
    pub fn open_picker(&mut self) {
        self.menu = Some(OpenMenu::Picker);
    }

    fn toggle_menu(&mut self, menu: OpenMenu) {
        self.menu = if self.menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
    }

    /// Creates a new blank custom type and focuses its name field.
    pub fn create_new(&mut self) {
        self.add_custom(MeetingType::new_blank());
    }

    /// Duplicate: a copy of the type shown becomes one of the person's,
    /// shown with its name ready to type over.
    pub fn duplicate(&mut self) {
        self.save_now();
        let copy = self.shown().duplicate();
        self.add_custom(copy);
    }

    fn add_custom(&mut self, created: MeetingType) {
        self.save_now();
        let (_, mut own) = self.types.own();
        own.push(created.clone());
        self.types.set(own);
        self.seen = self.types.own().0;
        self.select(&created.id);
        if let Some(editor) = &mut self.editor {
            editor.name.focused = true;
        }
    }

    /// Delete: the first press arms it, the second deletes the type shown,
    /// if it is the person's, and shows General.
    pub fn delete(&mut self) {
        if self.editor.is_none() {
            return;
        }
        if !self.armed {
            self.armed = true;
            return;
        }
        let (_, mut own) = self.types.own();
        own.retain(|t| t.id != self.selected);
        self.editor = None;
        self.types.set(own);
        self.seen = self.types.own().0;
        self.select(&MeetingType::general().id);
    }

    /// Saves the type as the fields have it now, when it differs.
    fn save_now(&mut self) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.typed_since = None;
        let edited = editor.project();
        let (_, mut own) = self.types.own();
        if let Some(slot) = own.iter_mut().find(|t| t.id == edited.id) {
            if *slot == edited {
                return;
            }
            *slot = edited;
            self.types.set(own);
            self.seen = self.types.own().0;
        }
    }

    /// Saves typed text once typing paused for [`DRAFT_DELAY`]; true when
    /// it saved, so the picker shows a new name. From `poll`.
    fn save_typing(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let saved = self.types.find(&self.selected);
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

    /// The field an edit goes to; a built-in shows none, so an edit that
    /// still arrives for one lands nowhere. (Focus leaving a field is an
    /// edit too, so an edit does not disarm Delete.)
    fn edit(&mut self, field: Field) -> &mut TextEdit {
        match &mut self.editor {
            Some(editor) => editor.field(field),
            None => {
                self.detached = TextEdit::default();
                &mut self.detached
            }
        }
    }

    /// Adds a row with `push`, focuses the field `focus` names, and saves.
    fn add(&mut self, push: impl FnOnce(&mut TypeEditor) -> u64, focus: fn(u64) -> Field) {
        self.armed = false;
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.blur();
        let id = push(editor);
        editor.field(focus(id)).focused = true;
        editor.added = Some(id);
    }

    /// Add kind: an empty kind, its name focused, unless the type has the
    /// most it can.
    pub fn add_kind(&mut self) {
        if self
            .editor
            .as_ref()
            .is_some_and(|e| e.kinds.len() >= MeetingType::MAX_LOOK_FOR)
        {
            return;
        }
        self.add(|e| e.push_kind(&LookFor::new("", "")), Field::KindName);
    }

    /// Add rule: an empty rule at the normal level, its name focused.
    pub fn add_rule(&mut self) {
        if self
            .editor
            .as_ref()
            .is_some_and(|e| e.rules.len() >= MeetingType::MAX_RULES)
        {
            return;
        }
        self.add(
            |e| e.push_rule(&Rule::new("", "", Level::Normal)),
            Field::RuleName,
        );
    }

    /// Add section: an empty heading, focused.
    pub fn add_section(&mut self) {
        if self
            .editor
            .as_ref()
            .is_some_and(|e| e.sections.len() >= MeetingType::MAX_SECTIONS)
        {
            return;
        }
        self.add(|e| e.push_section(""), Field::Section);
    }

    /// Add starter agenda item: an empty item, its topic focused.
    pub fn add_agenda(&mut self) {
        if self
            .editor
            .as_ref()
            .is_some_and(|e| e.agenda.len() >= MeetingType::MAX_AGENDA)
        {
            return;
        }
        self.add(
            |e| e.push_agenda(&AgendaTemplate::new("", None)),
            Field::AgendaTopic,
        );
    }

    fn remove(&mut self, field: Field) {
        self.armed = false;
        if let Some(editor) = &mut self.editor {
            match field {
                Field::KindName(id) => editor.kinds.retain(|r| r.id != id),
                Field::RuleName(id) => editor.rules.retain(|r| r.id != id),
                Field::Section(id) => editor.sections.retain(|r| r.id != id),
                Field::AgendaTopic(id) => editor.agenda.retain(|r| r.id != id),
                _ => {}
            }
        }
        self.save_now();
    }

    fn move_row(&mut self, list: ListKind, id: u64, delta: isize) {
        self.armed = false;
        if let Some(editor) = &mut self.editor {
            fn swap_by_id<T>(rows: &mut [T], id_of: impl Fn(&T) -> u64, id: u64, delta: isize) {
                if let Some(pos) = rows.iter().position(|r| id_of(r) == id)
                    && let Some(target) = pos.checked_add_signed(delta).filter(|&t| t < rows.len())
                {
                    rows.swap(pos, target);
                }
            }
            match list {
                ListKind::Kind => swap_by_id(&mut editor.kinds, |r| r.id, id, delta),
                ListKind::Rule => swap_by_id(&mut editor.rules, |r| r.id, id, delta),
                ListKind::Section => swap_by_id(&mut editor.sections, |r| r.id, id, delta),
                ListKind::Agenda => swap_by_id(&mut editor.agenda, |r| r.id, id, delta),
            }
        }
        self.save_now();
    }

    fn set_default_summary_format(&mut self, format_id: Option<String>) {
        self.menu = None;
        self.armed = false;
        if let Some(editor) = &mut self.editor {
            editor.default_summary_format = format_id;
        }
        self.save_now();
    }

    fn default_format_label(&self, format_id: Option<&str>) -> String {
        match format_id {
            None => "None".into(),
            Some(id) => self
                .formats
                .find(id)
                .map(|f| f.name().to_string())
                .unwrap_or_else(|| "None".into()),
        }
    }

    fn set_level(&mut self, id: u64, level: Level) {
        self.armed = false;
        if let Some(row) = self
            .editor
            .as_mut()
            .and_then(|e| e.rules.iter_mut().find(|r| r.id == id))
        {
            row.level = level;
        }
        self.save_now();
    }
}

impl Drop for TypesUi {
    fn drop(&mut self) {
        self.save_now();
    }
}

/// `App::on_close` / `App::on_quit`: flushes any typed draft before the window
/// hides or the app exits, so closing right after typing never loses the last
/// edit.
pub fn on_close(ui: &mut TypesUi, _tx: &mut Tx) {
    ui.save_now();
}

/// The window's spec.
pub fn spec() -> AppSpec<TypesUi> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some(SIZE),
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new(
            "Meeting Types",
            SIZE,
            || TypesUi::new(MeetingTypes::default(), SummaryFormats::default()),
            view,
        )
    }
}

/// A change to the types or summary formats wakes this window.
fn setup(ui: &mut TypesUi, waker: Waker) {
    let wake_formats = waker.clone();
    ui.types.subscribe(move || waker());
    ui.formats.subscribe(move || wake_formats());
}

/// Saves typed text once typing pauses, and shows the types as saved once
/// nothing is being typed.
fn poll(ui: &mut TypesUi, clock: f64, tx: &mut Tx) -> bool {
    let mut changed = ui.save_typing(clock, tx);
    let (formats_rev, _) = ui.formats.own();
    if formats_rev != ui.formats_seen {
        ui.formats_seen = formats_rev;
        changed = true;
    }
    let (revision, _) = ui.types.own();
    let typing = ui.editor.as_ref().is_some_and(|e| e.typed_since.is_some());
    if revision == ui.seen || typing {
        return changed;
    }
    ui.seen = revision;
    let selected = ui.selected.clone();
    ui.select(&selected);
    true
}

pub fn view(ui: &TypesUi, cx: &mut Cx<TypesUi>) -> El {
    let p = Paint::new(cx.system_dark(), cx.env().scale, cx.is_reduced_motion());
    let mut layer = Vec::new();
    let shown = ui.shown();
    let page = match &ui.editor {
        Some(editor) => editing(ui, editor, p, &mut layer),
        None => built_in(ui, &shown, p),
    };
    let body = col()
        .key("types")
        .w_full()
        .h_full()
        .fill(p.canvas_fill())
        .child(bar(ui, &shown, p, &mut layer))
        .child(
            col()
                .key("types-body")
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

/// The picker, the built-in tag, New, Duplicate and Delete.
fn bar(ui: &TypesUi, shown: &MeetingType, p: Paint, layer: &mut Vec<El>) -> El {
    let picker_open = ui.menu == Some(OpenMenu::Picker);
    let mut menu = KitMenu::new(keys::PICKER)
        .gutter(4.0)
        .min_width(240.0)
        .open(picker_open)
        .on_close(|ui: &mut TypesUi| ui.menu = None);
    let (_, own) = ui.types.own();
    let item = |kind: &MeetingType| {
        let id = kind.id.clone();
        MenuItem::new(kind.name.clone())
            .checked(kind.id == shown.id)
            .on_select(move |ui: &mut TypesUi| ui.select(&id))
    };
    for kind in MeetingType::built_in() {
        menu = menu.item(item(&kind));
    }
    if !own.is_empty() {
        menu = menu.separator();
    }
    for kind in &own {
        menu = menu.item(item(kind));
    }
    let title = shown.name.clone();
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
        .expanded(picker_open)
        .help("The meeting type shown")
        .on_press(|ui: &mut TypesUi| ui.toggle_menu(OpenMenu::Picker))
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
                .help("Create a new custom meeting type")
                .on_press(|ui: &mut TypesUi| ui.create_new())
                .build(p.k)
                .pressable()
                .key(keys::NEW),
        )
        .child(
            Button::new("Duplicate")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .help("Make a copy of this type that you can edit")
                .on_press(|ui: &mut TypesUi| ui.duplicate())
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
                .help("Delete this type; meetings made with it keep it")
                .on_press(|ui: &mut TypesUi| ui.delete())
                .build(p.k)
                .pressable()
                .key(keys::DELETE),
        );
    }
    bar
}

const DEFAULT_FORMAT_HELP: &str = "Summary format selected automatically on the new-meeting \
     card when you pick this type. You can still override it for any meeting.";
const KINDS_HELP: &str = "Kinds of outcome to find beside action items, decisions, \
     open questions and risks. The summary lists each kind it found.";
const RULES_HELP: &str = "A meeting of this type runs these beside your own rules; the \
     new-meeting card turns one off for a meeting. Fewer alerts asks the model to be surer; \
     More alerts lets it fire on less.";
const SECTIONS_HELP: &str = "The headings the summary is written under, before the lists \
     of outcomes. Without any, it takes the General type's.";
const AGENDA_HELP: &str = "Agenda items pre-filled on the new-meeting card when you pick \
     this type and the card's agenda is empty. Never overwrites items you typed or loaded \
     from Calendar.";

/// A built-in type, read only: its slots as text.
fn built_in(ui: &TypesUi, kind: &MeetingType, p: Paint) -> Vec<El> {
    let muted =
        |s: String, key: String| text(s).key(key).font(p.k.ty.small).color(p.muted()).wrap();
    let none = || card(p, vec![line_text(p, "None", None)]);
    let name = section(
        p,
        "Name",
        Vec::new(),
        card(p, vec![line_text(p, &kind.name, Some(keys::NAME))]),
    );
    let default_format_label = ui.default_format_label(kind.default_summary_format.as_deref());
    let default_format = section(
        p,
        "Default summary format",
        vec![help(p, DEFAULT_FORMAT_HELP, "types-default-format-help")],
        card(
            p,
            vec![line_text(
                p,
                &default_format_label,
                Some(keys::DEFAULT_FORMAT),
            )],
        ),
    );
    let kinds = if kind.look_for.is_empty() {
        none()
    } else {
        card(
            p,
            kind.look_for
                .iter()
                .enumerate()
                .map(|(n, l)| {
                    col()
                        .key(format!("{}-{n}", keys::KIND))
                        .w_full()
                        .px(14.0)
                        .py(10.0)
                        .gap(2.0)
                        .child(
                            text(l.name.clone())
                                .key(format!("{}-name-{n}", keys::KIND))
                                .font(p.k.ty.ui_medium)
                                .color(p.strong()),
                        )
                        .child(muted(
                            l.description.clone(),
                            format!("{}-description-{n}", keys::KIND),
                        ))
                })
                .collect(),
        )
    };
    let rules = if kind.alert_rules.is_empty() {
        none()
    } else {
        card(
            p,
            kind.alert_rules
                .iter()
                .enumerate()
                .map(|(n, r)| {
                    col()
                        .key(format!("{}-{n}", keys::RULE))
                        .w_full()
                        .px(14.0)
                        .py(10.0)
                        .gap(2.0)
                        .child(
                            row()
                                .w_full()
                                .gap(8.0)
                                .child(
                                    text(r.name.clone())
                                        .key(format!("{}-name-{n}", keys::RULE))
                                        .font(p.k.ty.ui_medium)
                                        .color(p.strong())
                                        .grow(1.0),
                                )
                                .child(
                                    text(r.level.name())
                                        .key(format!("{}-level-{n}", keys::RULE))
                                        .font(p.k.ty.small)
                                        .color(p.muted()),
                                ),
                        )
                        .child(muted(r.when.clone(), format!("{}-when-{n}", keys::RULE)))
                })
                .collect(),
        )
    };
    let sections = if kind.summary_sections.is_empty() {
        none()
    } else {
        card(
            p,
            kind.summary_sections
                .iter()
                .enumerate()
                .map(|(n, s)| line_text(p, s, Some(&format!("{}-field-{n}", keys::SECTION))))
                .collect(),
        )
    };
    let agenda = if kind.default_agenda.is_empty() {
        none()
    } else {
        card(
            p,
            kind.default_agenda
                .iter()
                .enumerate()
                .map(|(n, item)| {
                    let mut row_col = col()
                        .key(format!("{}-{n}", keys::AGENDA))
                        .w_full()
                        .px(14.0)
                        .py(10.0)
                        .gap(2.0)
                        .child(
                            text(item.topic.clone())
                                .key(format!("{}-topic-{n}", keys::AGENDA))
                                .font(p.k.ty.ui_medium)
                                .color(p.strong()),
                        );
                    if let Some(done_when) = &item.done_when {
                        row_col = row_col.child(muted(
                            done_when.clone(),
                            format!("{}-done-{n}", keys::AGENDA),
                        ));
                    }
                    row_col
                })
                .collect(),
        )
    };
    vec![
        name,
        default_format,
        section(
            p,
            "Look for",
            vec![help(p, KINDS_HELP, "types-kinds-help")],
            kinds,
        ),
        section(
            p,
            "Alert rules",
            vec![help(p, RULES_HELP, "types-rules-help")],
            rules,
        ),
        section(
            p,
            "Summary sections",
            vec![help(p, SECTIONS_HELP, "types-sections-help")],
            sections,
        ),
        section(
            p,
            "Starter agenda",
            vec![help(p, AGENDA_HELP, "types-agenda-help")],
            agenda,
        ),
    ]
}

/// A card's line of plain text, keyed if given.
fn line_text(p: Paint, title: &str, key: Option<&str>) -> El {
    let line_el = line(p, title, Vec::new());
    match key {
        Some(key) => line_el.key(key),
        None => line_el,
    }
}

/// An add button for a section's heading, off at the type's limit.
fn add_button(
    label: &str,
    help_text: &str,
    full: bool,
    press: fn(&mut TypesUi),
    key: &str,
    p: Paint,
) -> El {
    Button::new(label)
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .icon(&icons::PLUS)
        .disabled(full)
        .help(help_text)
        .on_press(press)
        .build(p.k)
        .pressable()
        .key(key)
}

fn reorder_buttons(
    title: &str,
    kind: ListKind,
    id: u64,
    n: usize,
    count: usize,
    key_prefix: &str,
    p: Paint,
) -> (El, El) {
    let up = IconButton::new(&glyphs::CHEVRON_UP)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label(format!("Move {title} up"))
        .help("Move up")
        .disabled(n == 0)
        .on_press(move |ui: &mut TypesUi| ui.move_row(kind, id, -1))
        .build(p.k)
        .pressable()
        .key(format!("{key_prefix}-up-{n}"));
    let down = IconButton::new(&glyphs::CHEVRON_DOWN)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label(format!("Move {title} down"))
        .help("Move down")
        .disabled(n + 1 >= count)
        .on_press(move |ui: &mut TypesUi| ui.move_row(kind, id, 1))
        .build(p.k)
        .pressable()
        .key(format!("{key_prefix}-down-{n}"));
    (up, down)
}

fn remove_button(label: String, help_text: &str, field: Field, key: String, p: Paint) -> El {
    IconButton::new(&icons::MINUS)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label(label)
        .help(help_text)
        .on_press(move |ui: &mut TypesUi| ui.remove(field))
        .build(p.k)
        .pressable()
        .key(key)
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
        .on_edit(move |ui: &mut TypesUi| ui.edit(field))
        .build(p.k)
        .key(key)
}

/// A raised card for one row of a list.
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

/// "None yet" in a card, for a list with no rows.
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

/// The default summary format picker for an editable meeting type.
fn default_format_menu(ui: &TypesUi, editor: &TypeEditor, p: Paint, layer: &mut Vec<El>) -> El {
    let open = ui.menu == Some(OpenMenu::DefaultFormat);
    let resolved_id = editor
        .default_summary_format
        .as_deref()
        .and_then(|id| ui.formats.find(id).map(|f| f.id().to_string()));
    let mut menu = KitMenu::new(keys::DEFAULT_FORMAT)
        .gutter(4.0)
        .min_width(240.0)
        .open(open)
        .on_close(|ui: &mut TypesUi| ui.menu = None)
        .item(
            MenuItem::new("None")
                .checked(resolved_id.is_none())
                .on_select(|ui: &mut TypesUi| ui.set_default_summary_format(None)),
        )
        .separator();
    let item = |choice: SummaryFormat| {
        let id = choice.id().to_string();
        let checked = resolved_id.as_deref() == Some(id.as_str());
        let desc = choice.description();
        let mut entry = MenuItem::new(choice.name().to_string())
            .checked(checked)
            .on_select(move |ui: &mut TypesUi| ui.set_default_summary_format(Some(id.clone())));
        if !desc.is_empty() {
            entry = entry.description(desc);
        }
        entry
    };
    for format in SummaryFormat::BUILT_IN {
        menu = menu.item(item(format));
    }
    let (_, own) = ui.formats.own();
    if !own.is_empty() {
        menu = menu.separator();
    }
    for format in own {
        menu = menu.item(item(SummaryFormat::Custom(format)));
    }
    let title = ui.default_format_label(editor.default_summary_format.as_deref());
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
        .expanded(open)
        .help("Default summary format applied when picking this meeting type")
        .on_press(|ui: &mut TypesUi| ui.toggle_menu(OpenMenu::DefaultFormat))
        .build(p.k)
        .pressable()
        .key(format!("{}-button", keys::DEFAULT_FORMAT));
    menu.trigger(trigger)
        .build_moving(Placement::BottomStart, p, layer)
}

/// One of the person's types: every slot editable.
fn editing(ui: &TypesUi, editor: &TypeEditor, p: Paint, layer: &mut Vec<El>) -> Vec<El> {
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
                        "Name of the meeting type",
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

    let default_format = section(
        p,
        "Default summary format",
        vec![help(p, DEFAULT_FORMAT_HELP, "types-default-format-help")],
        card(
            p,
            vec![
                row()
                    .w_full()
                    .min_h(42.0)
                    .px(12.0)
                    .py(6.0)
                    .center_y()
                    .child(default_format_menu(ui, editor, p, layer)),
            ],
        ),
    );

    let mut kinds = col().w_full().gap(10.0);
    if editor.kinds.is_empty() {
        kinds = kinds.child(empty(
            p,
            "Nothing beyond the usual outcomes",
            "types-kinds-empty",
        ));
    }
    let kind_count = editor.kinds.len();
    for (n, kind) in editor.kinds.iter().enumerate() {
        let id = kind.id;
        let title = match kind.name.text.trim() {
            "" => format!("Kind {}", n + 1),
            named => named.to_string(),
        };
        let (up, down) = reorder_buttons(&title, ListKind::Kind, id, n, kind_count, keys::KIND, p);
        let card_el = row_card(p, format!("{}-{n}", keys::KIND))
            .child(
                row()
                    .w_full()
                    .gap(4.0)
                    .center_y()
                    .child(
                        input(
                            &kind.name,
                            format!("{title} name"),
                            "Name (Objection)",
                            Field::KindName(id),
                            format!("{}-name-{n}", keys::KIND),
                            p,
                        )
                        .grow(1.0)
                        .shrink(),
                    )
                    .child(up)
                    .child(down)
                    .child(remove_button(
                        format!("Remove {title}"),
                        "Remove this kind",
                        Field::KindName(id),
                        format!("{}-remove-{n}", keys::KIND),
                        p,
                    )),
            )
            .child(input(
                &kind.description,
                format!("{title} description"),
                "What counts (a reason the prospect gives not to buy)",
                Field::KindDescription(id),
                format!("{}-description-{n}", keys::KIND),
                p,
            ));
        kinds = kinds.child(arrive(id, card_el));
    }

    let mut rules = col().w_full().gap(10.0);
    if editor.rules.is_empty() {
        rules = rules.child(empty(p, "No rules", "types-rules-empty"));
    }
    let levels: Vec<&str> = Level::ALL.iter().map(|level| level.name()).collect();
    let rule_count = editor.rules.len();
    for (n, rule) in editor.rules.iter().enumerate() {
        let id = rule.id;
        let title = match rule.name.text.trim() {
            "" => format!("Rule {}", n + 1),
            named => named.to_string(),
        };
        let selected = Level::ALL.iter().position(|level| *level == rule.level);
        let (up, down) = reorder_buttons(&title, ListKind::Rule, id, n, rule_count, keys::RULE, p);
        let card_el = row_card(p, format!("{}-{n}", keys::RULE))
            .child(
                row()
                    .w_full()
                    .gap(4.0)
                    .center_y()
                    .child(
                        input(
                            &rule.name,
                            format!("{title} name"),
                            "Name",
                            Field::RuleName(id),
                            format!("{}-name-{n}", keys::RULE),
                            p,
                        )
                        .grow(1.0)
                        .shrink(),
                    )
                    .child(up)
                    .child(down)
                    .child(remove_button(
                        format!("Remove {title}"),
                        "Remove this rule",
                        Field::RuleName(id),
                        format!("{}-remove-{n}", keys::RULE),
                        p,
                    )),
            )
            .child(input(
                &rule.when,
                format!("{title} condition"),
                "Alert me when… (the prospect asks for a discount)",
                Field::RuleWhen(id),
                format!("{}-when-{n}", keys::RULE),
                p,
            ))
            .child(input(
                &rule.cue,
                format!("{title} cue"),
                "Optional cue or response to show when triggered…",
                Field::RuleCue(id),
                format!("{}-cue-{n}", keys::RULE),
                p,
            ))
            .child(
                SegmentedControl::new(&levels, selected)
                    .label(format!("{title} level"))
                    .fit()
                    .on_pick(move |ui: &mut TypesUi, index, _| {
                        if let Some(&level) = Level::ALL.get(index) {
                            ui.set_level(id, level);
                        }
                    })
                    .build(p.k)
                    .key(format!("{}-level-{n}", keys::RULE)),
            );
        rules = rules.child(arrive(id, card_el));
    }

    let section_count = editor.sections.len();
    let sections = if editor.sections.is_empty() {
        empty(p, "The General type's sections", "types-sections-empty")
    } else {
        card(
            p,
            editor
                .sections
                .iter()
                .enumerate()
                .map(|(n, section)| {
                    let id = section.id;
                    let title = match section.heading.text.trim() {
                        "" => format!("Section {}", n + 1),
                        named => named.to_string(),
                    };
                    let (up, down) = reorder_buttons(
                        &title,
                        ListKind::Section,
                        id,
                        n,
                        section_count,
                        keys::SECTION,
                        p,
                    );
                    let row_el = row()
                        .key(format!("{}-{n}", keys::SECTION))
                        .w_full()
                        .min_h(42.0)
                        .px(8.0)
                        .gap(4.0)
                        .center_y()
                        .child(
                            input(
                                &section.heading,
                                format!("Section {}", n + 1),
                                "Heading (Next steps)",
                                Field::Section(id),
                                format!("{}-field-{n}", keys::SECTION),
                                p,
                            )
                            .grow(1.0)
                            .shrink(),
                        )
                        .child(up)
                        .child(down)
                        .child(remove_button(
                            format!("Remove {title}"),
                            "Remove this section",
                            Field::Section(id),
                            format!("{}-remove-{n}", keys::SECTION),
                            p,
                        ));
                    arrive(id, row_el)
                })
                .collect(),
        )
    };

    let mut agenda = col().w_full().gap(10.0);
    if editor.agenda.is_empty() {
        agenda = agenda.child(empty(p, "No starter agenda", "types-agenda-empty"));
    }
    let agenda_count = editor.agenda.len();
    for (n, item) in editor.agenda.iter().enumerate() {
        let id = item.id;
        let title = match item.topic.text.trim() {
            "" => format!("Agenda item {}", n + 1),
            named => named.to_string(),
        };
        let (up, down) = reorder_buttons(
            &title,
            ListKind::Agenda,
            id,
            n,
            agenda_count,
            keys::AGENDA,
            p,
        );
        let card_el = row_card(p, format!("{}-{n}", keys::AGENDA))
            .child(
                row()
                    .w_full()
                    .gap(4.0)
                    .center_y()
                    .child(
                        input(
                            &item.topic,
                            format!("{title} topic"),
                            "Topic",
                            Field::AgendaTopic(id),
                            format!("{}-topic-{n}", keys::AGENDA),
                            p,
                        )
                        .grow(1.0)
                        .shrink(),
                    )
                    .child(up)
                    .child(down)
                    .child(remove_button(
                        format!("Remove {title}"),
                        "Remove this starter agenda item",
                        Field::AgendaTopic(id),
                        format!("{}-remove-{n}", keys::AGENDA),
                        p,
                    )),
            )
            .child(input(
                &item.done_when,
                format!("{title} done when"),
                "Done when (optional)",
                Field::AgendaDoneWhen(id),
                format!("{}-done-{n}", keys::AGENDA),
                p,
            ));
        agenda = agenda.child(arrive(id, card_el));
    }

    vec![
        name,
        default_format,
        section(
            p,
            "Look for",
            vec![
                help(p, KINDS_HELP, "types-kinds-help"),
                add_button(
                    "Add kind",
                    "Add a kind of outcome to look for",
                    editor.kinds.len() >= MeetingType::MAX_LOOK_FOR,
                    TypesUi::add_kind,
                    keys::KIND_ADD,
                    p,
                ),
            ],
            kinds,
        ),
        section(
            p,
            "Alert rules",
            vec![
                help(p, RULES_HELP, "types-rules-help"),
                add_button(
                    "Add rule",
                    "Add an alert rule to this type",
                    editor.rules.len() >= MeetingType::MAX_RULES,
                    TypesUi::add_rule,
                    keys::RULE_ADD,
                    p,
                ),
            ],
            rules,
        ),
        section(
            p,
            "Summary sections",
            vec![
                help(p, SECTIONS_HELP, "types-sections-help"),
                add_button(
                    "Add section",
                    "Add a heading to the summary",
                    editor.sections.len() >= MeetingType::MAX_SECTIONS,
                    TypesUi::add_section,
                    keys::SECTION_ADD,
                    p,
                ),
            ],
            sections,
        ),
        section(
            p,
            "Starter agenda",
            vec![
                help(p, AGENDA_HELP, "types-agenda-help"),
                add_button(
                    "Add item",
                    "Add a starter agenda item",
                    editor.agenda.len() >= MeetingType::MAX_AGENDA,
                    TypesUi::add_agenda,
                    keys::AGENDA_ADD,
                    p,
                ),
            ],
            agenda,
        ),
    ]
}
