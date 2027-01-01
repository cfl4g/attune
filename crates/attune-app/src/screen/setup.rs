//! The new-meeting screen: a card on the empty live page with what the next
//! meeting is held for, and Record, built with rune-kit's
//! fields, menus, segmented controls and switches on a raised card. What
//! a person decides for every meeting comes first, and the rest folds
//! under More; the
//! fold stays as the person left it (`settings.json`):
//!
//! - the title (optional) and the project it is filed in ([`crate::next`]),
//!   whose capture defaults picking it applies ([`super::project`]);
//! - its type, a menu of the built-in types and the person's own
//!   ([`crate::meeting_types`]), and Edit Meeting Types…, which opens the
//!   window where the person makes and edits their own;
//! - the language and the source (the microphone, other apps' sound, or
//!   both), as segmented controls with a live one-line description under
//!   the source toggle;
//! - More, with a line of what it holds when folded: the Live Map, a
//!   switch the app remembers; the alert rules the meeting will run, the type's then
//!   the person's own that are on ([`crate::rules`], written in Settings,
//!   which a button opens), each with a switch that turns it off for this
//!   meeting only, its condition its help; and the agenda, typed items each
//!   with what makes it done, or filled by From Calendar from the event on
//!   now or about to start ([`crate::events`]): its notes read as an agenda
//!   (`attune_agents::invite`) and its title taken while the card's is
//!   empty; with several such events the person picks one from a menu;
//!   the button says when access is off, no event is near, or the event's
//!   notes hold no agenda (ADR 0007, "Calendar agendas are back");
//! - Record, large, and under it Import Recordings… and Load Transcript…
//!   ([`super::imports`]), which make a meeting with the same setup.
//!
//! The terms the meeting is recognized with are not chosen here: they are
//! the project's and the person's for every meeting ([`crate::terms`]).
//! Privacy mode is not here (ADR 0007), nor a refinement setting: Danish
//! meetings always refine their live words (ADR 0005).
//!
//! The window hands the setup to the Live Map's and the alerts' threads,
//! and the title and project to the engine factory, as the person changes
//! them, so whichever control starts the meeting (Record, the menu bar)
//! starts it with this setup; the title, the agenda and the rules turned
//! off empty once the meeting starts, and the rest stays.

use std::collections::BTreeSet;

use attune_agents::meeting::{AgendaItem, MeetingSetup};
use attune_audio::SystemAudio;
use attune_core::alerts::Rule;
use attune_core::language::Language;
use attune_core::meeting_types::{AgendaTemplate, MeetingType};
use attune_core::outcomes::SummaryFormat;
use attune_core::session::Command;
use attune_core::summary_formats::CustomSummaryFormat;
use attune_core::terms::Terms;
use attune_core::transcript::MeetingId;
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, MenuItem,
    Placement, SegmentedControl, Switch, TextArea, TextInput,
};
use rune_theme_opencode::icons;

use super::{Menu, MenuMotion, Ui, dates, keys};
use crate::events::{self, Event, Reply};
use crate::meeting_types::MeetingTypes;
use crate::next::NextMeeting;
use crate::rules::OwnRules;
use crate::settings::OwnRule;
use crate::style::{Paint, Pressable};
use crate::summary_formats::SummaryFormats;
use crate::terms::MeetingTerms;

/// The card's width: room for the source's four equal segments, each as
/// wide as "Apps only" needs, and the help button beside them, after the
/// labels' column (at 508 pt the help button ran past the card).
const CARD_W: f32 = 540.0;
/// The labels' column.
const LABEL_W: f32 = 120.0;

/// One agenda item as typed.
#[derive(Default)]
pub(super) struct Draft {
    topic: TextEdit,
    done_when: TextEdit,
}

/// The next meeting's setup as the person types it.
#[derive(Default)]
pub(super) struct Setup {
    meeting_type: MeetingType,
    /// Every type, shared with the Meeting Types window, and the copy of
    /// the person's own the menu lists, at its revision.
    pub(super) types: MeetingTypes,
    own_types: (u64, Vec<MeetingType>),
    /// The title, location and context as typed.
    title: TextEdit,
    location: TextEdit,
    context: TextEdit,
    /// The terms for every meeting and each project's, shared with the
    /// engine factory: an import reads them as it starts.
    terms: MeetingTerms,
    /// More is open.
    pub(super) more: bool,
    /// The title, project and Live Map switch, shared with the engine factory.
    next: NextMeeting,
    /// The person's own alert rules, shared with Settings, and the copy the
    /// card shows, at its revision.
    pub(super) own_rules: OwnRules,
    own: (u64, Vec<OwnRule>),
    /// The conditions of the rules turned off for the next meeting.
    skipped: BTreeSet<String>,
    /// Continue gave the threads the continued meeting's setup, and it has
    /// not started yet: until it has, an edit on the card (a field's focus
    /// moving counts) does not replace it.
    continuing: bool,
    agenda: Vec<Draft>,
    /// Starter agenda items last applied from a meeting type template; `None`
    /// when the agenda is empty or was typed by the user or loaded from
    /// Calendar.
    starter_agenda: Option<Vec<AgendaTemplate>>,
    /// Edits a field no longer there would go to (a removed item's).
    spare: TextEdit,
    /// Changed since the Live Map's thread was last given it.
    pub(super) changed: bool,
    /// The meeting whose start last emptied the title and agenda.
    started: Option<MeetingId>,
    /// Every summary format, shared with the Summary Formats window, and the
    /// copy of the person's own the menus list, at its revision.
    pub(super) formats: SummaryFormats,
    own_formats: (u64, Vec<CustomSummaryFormat>),
    /// The format the summary is written in: the one last chosen.
    pub(super) summary_format: SummaryFormat,
    /// What From Calendar last did, and the events its menu offers.
    from_calendar: FromCalendar,
    events: Vec<Event>,
}

/// What From Calendar shows: ready, or what came of the last press until
/// the next.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum FromCalendar {
    #[default]
    Ready,
    /// Waiting for the calendar, or for the person to answer macOS.
    Reading,
    /// Calendar access is off: the next press opens System Settings.
    Refused,
    /// No meeting on now or within [`events::AHEAD`].
    NoEvent,
    /// The event, by its title, whose notes hold no agenda.
    NoAgenda(String),
    /// Why the calendar could not be read.
    Failed(String),
}

#[derive(Clone, Copy)]
enum Field {
    Topic,
    DoneWhen,
}

impl Setup {
    /// The setup as the meeting gets it: items without a topic dropped.
    pub(super) fn setup(&self) -> MeetingSetup {
        let drafts: Vec<(&str, &str)> = self
            .agenda
            .iter()
            .map(|d| (d.topic.text.as_str(), d.done_when.text.as_str()))
            .collect();
        MeetingSetup {
            meeting_type: self.meeting_type.clone(),
            agenda: AgendaItem::agenda(&drafts),
            live_map: self.next.get().live_map,
            alert_rules: self
                .alert_rules()
                .into_iter()
                .filter(|rule| !self.skipped.contains(&rule.when))
                .collect(),
            summary_format: self.summary_format.clone(),
        }
    }

    /// The rules a meeting of the chosen type runs unless turned off: the
    /// type's, then the person's own that are on.
    fn alert_rules(&self) -> Vec<Rule> {
        let mut rules = self.meeting_type.alert_rules.clone();
        rules.extend(crate::rules::running(&self.own.1));
        rules
    }

    fn field(&mut self, index: usize, field: Field) -> &mut TextEdit {
        self.changed = true;
        match (self.agenda.get_mut(index), field) {
            (Some(draft), Field::Topic) => &mut draft.topic,
            (Some(draft), Field::DoneWhen) => &mut draft.done_when,
            (None, _) => &mut self.spare,
        }
    }

    /// Whether the card's agenda may be replaced by a meeting type's starter
    /// agenda: true only when empty (or all blank) or still equal to the
    /// unmodified starter agenda last applied from a meeting type.
    fn agenda_is_replaceable(&self) -> bool {
        if self
            .agenda
            .iter()
            .all(|d| d.topic.text.trim().is_empty() && d.done_when.text.trim().is_empty())
        {
            return true;
        }
        let Some(starter) = &self.starter_agenda else {
            return false;
        };
        self.agenda.len() == starter.len()
            && self.agenda.iter().zip(starter.iter()).all(|(draft, item)| {
                draft.topic.text == item.topic
                    && draft.done_when.text == item.done_when.as_deref().unwrap_or("")
            })
    }
}

impl Ui {
    /// Gives imports the terms for every meeting and each project's, as
    /// `terms` holds them.
    pub fn with_terms(mut self, terms: MeetingTerms) -> Self {
        self.setup.terms = terms;
        self
    }

    /// Opens or folds More, remembered.
    pub fn toggle_more(&mut self) {
        self.setup.more = !self.setup.more;
        let open = self.setup.more;
        self.remember("the new-meeting card's More", |s| s.more_open = Some(open));
    }

    /// Opens More: for scenes and tests.
    pub fn open_more(&mut self) {
        self.setup.more = true;
    }

    /// Gives the next meetings the person's own alert rules, as `rules`
    /// holds them; Settings changes them.
    pub fn with_alert_rules(mut self, rules: OwnRules) -> Self {
        self.use_alert_rules(rules);
        self
    }

    /// Takes `rules` as the person's own: for scenes, and
    /// [`with_alert_rules`](Self::with_alert_rules).
    pub fn use_alert_rules(&mut self, rules: OwnRules) {
        self.setup.own = rules.get();
        self.setup.own_rules = rules;
        self.push_setup_now();
    }

    /// Takes the person's rules when Settings changed them. True when they
    /// did, so the card shows them. From `poll`.
    pub(super) fn refresh_alert_rules(&mut self) -> bool {
        let (revision, rules) = self.setup.own_rules.get();
        if revision == self.setup.own.0 {
            return false;
        }
        self.setup.own = (revision, rules);
        self.push_setup_now();
        true
    }

    /// The rules a meeting runs without the card: the chosen type's and
    /// the person's own that are on.
    pub(super) fn standing_alert_rules(&self) -> Vec<Rule> {
        self.setup.alert_rules()
    }

    /// Turns the rule with condition `when` off for the next meeting, or
    /// back on.
    pub fn toggle_alert_rule(&mut self, when: &str) {
        if !self.setup.skipped.remove(when) {
            self.setup.skipped.insert(when.to_string());
        }
        self.push_setup_now();
    }

    /// Gives the next meetings the title, project and Live Map switch the person
    /// chooses, as `next` holds and saves them.
    pub fn with_next(mut self, next: NextMeeting) -> Self {
        self.setup.next = next;
        self.setup.changed = true;
        self.push_setup();
        self
    }

    /// Gives the card every meeting type, as `types` holds them; the
    /// Meeting Types window changes the person's own. Before
    /// [`with_settings`](Self::with_settings), which picks the type last
    /// picked among them.
    pub fn with_meeting_types(mut self, types: MeetingTypes) -> Self {
        self.use_meeting_types(types);
        self
    }

    /// Takes `types` as every meeting type: for scenes, and
    /// [`with_meeting_types`](Self::with_meeting_types).
    pub fn use_meeting_types(&mut self, types: MeetingTypes) {
        self.setup.own_types = types.own();
        self.setup.types = types;
    }

    /// The type `id` names, built in or the person's; `None` for one no
    /// longer there.
    pub(super) fn meeting_type(&self, id: &str) -> Option<MeetingType> {
        self.setup.types.find(id)
    }

    /// The person's custom meeting types as last seen.
    pub(super) fn own_meeting_types(&self) -> &[MeetingType] {
        &self.setup.own_types.1
    }

    /// Takes the person's types when the Meeting Types window changed
    /// them. The card's type, if one of theirs, becomes its edited version,
    /// or General once deleted; a type the card took from a meeting
    /// (Continue) stays. True when they changed, so the card shows them.
    /// From `poll`.
    pub(super) fn refresh_meeting_types(&mut self) -> bool {
        let (revision, own) = self.setup.types.own();
        if revision == self.setup.own_types.0 {
            return false;
        }
        // Taken from the list as it was, not kept by a meeting.
        let chosen = &self.setup.meeting_type;
        let listed = self.setup.own_types.1.contains(chosen);
        let now = own.iter().find(|t| t.id == chosen.id).cloned();
        self.setup.own_types = (revision, own);
        match now {
            Some(edited) if listed && edited != *chosen => {
                let format_changed = edited.default_summary_format != chosen.default_summary_format;
                self.apply_type_template(&edited, format_changed);
                self.setup.meeting_type = edited;
                self.setup.changed = true;
            }
            None if listed => self.choose_meeting_type(MeetingType::general()),
            _ => {}
        }
        self.push_setup_now();
        true
    }

    /// Applies a meeting type's template defaults to the setup card: its
    /// default summary format (when `apply_format` is true and it resolves in
    /// `SummaryFormats`) and its starter agenda (only when the card's agenda is
    /// empty or still matches the previous type's unmodified starter agenda).
    fn apply_type_template(&mut self, meeting_type: &MeetingType, apply_format: bool) {
        if apply_format
            && let Some(format_id) = meeting_type.default_summary_format.as_deref()
            && let Some(format) = self.summary_format(format_id)
        {
            self.setup.summary_format = format;
        }
        if self.setup.agenda_is_replaceable() {
            if meeting_type.default_agenda.is_empty() {
                if self.setup.starter_agenda.is_some() {
                    self.setup.agenda.clear();
                    self.setup.starter_agenda = None;
                }
            } else {
                self.setup.agenda = meeting_type
                    .default_agenda
                    .iter()
                    .map(|item| Draft {
                        topic: TextEdit::new(item.topic.clone()),
                        done_when: TextEdit::new(item.done_when.clone().unwrap_or_default()),
                    })
                    .collect();
                self.setup.starter_agenda = Some(meeting_type.default_agenda.clone());
            }
        }
    }

    /// The next meeting's type, as the person picked it (or a project's capture
    /// defaults applied it), applying its template defaults.
    pub fn choose_meeting_type(&mut self, meeting_type: MeetingType) {
        self.menu = None;
        self.apply_type_template(&meeting_type, true);
        self.setup.meeting_type = meeting_type;
        self.setup.changed = true;
        self.push_setup();
    }

    /// Sets the meeting type for Continue without modifying the next-meeting
    /// card's summary format or agenda.
    pub(super) fn set_continued_meeting_type(&mut self, meeting_type: MeetingType) {
        self.menu = None;
        self.setup.meeting_type = meeting_type;
    }

    /// The type the person picked from the menu, remembered as the type
    /// new meetings start with (a project's defaults and Continue choose
    /// one without changing it).
    fn pick_meeting_type(&mut self, meeting_type: MeetingType) {
        let id = meeting_type.id.clone();
        self.choose_meeting_type(meeting_type);
        self.remember("the meeting type", |s| s.meeting_type = Some(id));
    }

    /// The next meeting's type.
    pub fn setup_type(&self) -> MeetingType {
        self.setup.meeting_type.clone()
    }

    /// Gives the card and Summary tab every custom summary format, as
    /// `formats` holds them; the Summary Formats window changes the person's
    /// own. Before [`with_settings`](Self::with_settings), which picks the
    /// format last picked among them.
    pub fn with_summary_formats(mut self, formats: SummaryFormats) -> Self {
        self.use_summary_formats(formats);
        self
    }

    /// Takes `formats` as every summary format: for scenes and
    /// [`with_summary_formats`](Self::with_summary_formats).
    pub fn use_summary_formats(&mut self, formats: SummaryFormats) {
        self.setup.own_formats = formats.own();
        self.setup.formats = formats;
    }

    /// The summary format `id` names, built in or custom; `None` if no longer
    /// there.
    pub(super) fn summary_format(&self, id: &str) -> Option<SummaryFormat> {
        self.setup.formats.find(id)
    }

    /// The person's custom summary formats as last seen.
    pub(super) fn own_summary_formats(&self) -> &[CustomSummaryFormat] {
        &self.setup.own_formats.1
    }

    /// Takes the person's custom summary formats when the Summary Formats
    /// window changed them. The card's format, if one of theirs, becomes its
    /// edited version, or Standard once deleted. True when they changed. From
    /// `poll`.
    pub(super) fn refresh_summary_formats(&mut self) -> bool {
        let (revision, own) = self.setup.formats.own();
        if revision == self.setup.own_formats.0 {
            return false;
        }
        let chosen = self.setup.summary_format.clone();
        let listed = chosen
            .as_custom()
            .is_some_and(|c| self.setup.own_formats.1.contains(c));
        let now = own
            .iter()
            .find(|f| f.id == chosen.id())
            .cloned()
            .map(SummaryFormat::Custom);
        self.setup.own_formats = (revision, own.clone());
        match now {
            Some(edited) if listed && edited != chosen => self.choose_setup_summary_format(edited),
            None if listed => self.choose_setup_summary_format(SummaryFormat::Standard),
            _ => {}
        }
        if let Some(page) = self.meeting.as_mut()
            && let Some(pending) = page.pending_format.clone()
            && let Some(custom) = pending.as_custom()
        {
            page.pending_format = Some(
                own.iter()
                    .find(|f| f.id == custom.id)
                    .cloned()
                    .map(SummaryFormat::Custom)
                    .unwrap_or_default(),
            );
        }
        self.push_setup_now();
        true
    }

    /// Sets the next meeting's summary format without updating `settings.json`.
    pub fn choose_setup_summary_format(&mut self, format: SummaryFormat) {
        self.menu = None;
        self.setup.summary_format = format;
        self.setup.changed = true;
        self.push_setup();
    }

    /// Picks the next meeting's summary format from the card menu and saves it
    /// in `settings.json`.
    fn pick_setup_summary_format(&mut self, format: SummaryFormat) {
        let id = format.id().to_string();
        self.choose_setup_summary_format(format);
        self.remember("the summary format", |s| s.summary_format = Some(id));
    }

    /// The next meeting's summary format.
    pub fn setup_summary_format(&self) -> SummaryFormat {
        self.setup.summary_format.clone()
    }

    /// The terms the next meeting is recognized with: its project's, then
    /// those for every meeting.
    pub fn next_terms(&self) -> Terms {
        self.setup.terms.for_meeting(self.next_plan().project)
    }

    /// Types `title` as the next meeting's: for scenes and tests.
    pub fn type_title(&mut self, title: &str) {
        self.setup.title = TextEdit::new(title);
        self.setup.changed = true;
        self.push_setup();
    }

    /// Types `location` as the next meeting's: for scenes and tests.
    pub fn type_location(&mut self, location: &str) {
        self.setup.location = TextEdit::new(location);
        self.setup.changed = true;
        self.push_setup();
    }

    /// Types `context` as the next meeting's: for scenes and tests.
    pub fn type_context(&mut self, context: &str) {
        self.setup.context = TextEdit::new(context);
        self.setup.changed = true;
        self.push_setup();
    }

    /// Files the next meeting in `project`, or in none, with the
    /// project's capture defaults if it has some.
    pub fn choose_project(&mut self, project: Option<uuid::Uuid>) {
        self.menu = None;
        self.setup.next.update(|plan| plan.project = project);
        if let Some(id) = project {
            self.apply_capture_defaults(id);
        }
    }

    /// Turns the Live Map on or off for the next meetings.
    pub fn set_live_map(&mut self, on: bool) {
        self.setup.next.update(|plan| plan.live_map = on);
        self.push_setup_now();
    }

    /// What the next meeting is filed in and whether its Live Map is on.
    pub fn next_plan(&self) -> crate::next::Plan {
        self.setup.next.get()
    }

    /// Adds an agenda item and puts the cursor in its topic.
    pub fn add_agenda_item(&mut self) {
        if self.setup.agenda.len() >= AgendaItem::MAX_ITEMS {
            return;
        }
        for draft in &mut self.setup.agenda {
            draft.topic.focused = false;
            draft.done_when.focused = false;
        }
        self.setup.title.focused = false;
        self.setup.location.focused = false;
        self.setup.context.focused = false;
        let mut draft = Draft::default();
        draft.topic.focused = true;
        self.setup.agenda.push(draft);
        self.setup.changed = true;
    }

    /// Gives the card From Calendar, reading events on `events`' thread.
    pub fn with_events(mut self, events: events::Events) -> Self {
        self.events = Some(events);
        self
    }

    /// From Calendar pressed: reads the events around now, or with access
    /// off opens System Settings where it is allowed, and is ready again.
    pub fn from_calendar(&mut self) {
        let Some(events) = &self.events else {
            return;
        };
        if self.setup.from_calendar == FromCalendar::Refused {
            self.setup.from_calendar = FromCalendar::Ready;
            crate::shell::open_url(events::SETTINGS_URL);
            return;
        }
        self.menu = None;
        self.setup.from_calendar = FromCalendar::Reading;
        events.read(self.calendar.now());
    }

    /// Takes what the calendar answered. True when it answered, so the
    /// card shows it. From `poll`.
    pub(super) fn refresh_events(&mut self) -> bool {
        let Some(reply) = self.events.as_ref().and_then(events::Events::poll) else {
            return false;
        };
        self.calendar_replied(reply);
        true
    }

    /// What the calendar answered: one event fills the card, several open
    /// the menu to pick one, none or no access says so on the button.
    pub(crate) fn calendar_replied(&mut self, reply: Reply) {
        self.setup.from_calendar = match reply {
            Reply::Refused => FromCalendar::Refused,
            Reply::Failed(reason) => FromCalendar::Failed(reason),
            Reply::Found(mut found) => match found.len() {
                0 => FromCalendar::NoEvent,
                1 => {
                    let event = found.remove(0);
                    return self.fill_from_event(&event);
                }
                _ => {
                    self.setup.events = found;
                    self.menu = Some(Menu::SetupEvents);
                    FromCalendar::Ready
                }
            },
        };
    }

    /// Fills the agenda with what `event`'s notes hold, in place of the
    /// items typed, and the title with the event's while the title is
    /// empty.
    fn fill_from_event(&mut self, event: &Event) {
        self.menu = None;
        self.setup.events.clear();
        if self.setup.title.text.trim().is_empty() && !event.title.trim().is_empty() {
            self.setup.title = TextEdit::new(event.title.trim());
            self.setup.changed = true;
        }
        let agenda = attune_agents::invite::agenda(&event.notes);
        self.setup.from_calendar = if agenda.is_empty() {
            FromCalendar::NoAgenda(event.title.trim().to_string())
        } else {
            self.setup.agenda = agenda
                .into_iter()
                .map(|item| Draft {
                    topic: TextEdit::new(item.topic),
                    done_when: TextEdit::new(item.done_when.unwrap_or_default()),
                })
                .collect();
            self.setup.starter_agenda = None;
            self.setup.changed = true;
            FromCalendar::Ready
        };
        self.push_setup();
    }

    /// The event the person picked from From Calendar's menu.
    fn pick_event(&mut self, index: usize) {
        if let Some(event) = self.setup.events.get(index).cloned() {
            self.fill_from_event(&event);
        }
    }

    /// Types `items` as the agenda, (topic, done when) each: for scenes.
    pub(crate) fn draft_agenda(&mut self, items: &[(&str, &str)]) {
        self.setup.agenda = items
            .iter()
            .map(|(topic, done_when)| Draft {
                topic: TextEdit::new(*topic),
                done_when: TextEdit::new(*done_when),
            })
            .collect();
        self.setup.starter_agenda = None;
        self.setup.changed = true;
    }

    fn remove_agenda_item(&mut self, index: usize) {
        if index < self.setup.agenda.len() {
            self.setup.agenda.remove(index);
            self.setup.changed = true;
        }
    }

    /// The setup the next meeting starts with.
    pub fn next_setup(&self) -> MeetingSetup {
        self.setup.setup()
    }

    /// The title typed for the next meeting.
    pub(super) fn next_title(&self) -> String {
        self.setup.title.text.trim().to_string()
    }

    /// The location typed for the next meeting.
    pub(super) fn next_location(&self) -> String {
        self.setup.location.text.clone()
    }

    /// The context typed for the next meeting.
    pub(super) fn next_context(&self) -> String {
        self.setup.context.text.clone()
    }

    /// Gives the Live Map's thread the setup and the engine factory the
    /// title, location and context, when they changed.
    pub(super) fn push_setup(&mut self) {
        if !self.setup.changed || self.setup.continuing {
            return;
        }
        self.give_setup(self.setup.setup());
        let title = self.setup.title.text.clone();
        let location = self.setup.location.text.clone();
        let context = self.setup.context.text.clone();
        self.setup.next.update(|plan| {
            plan.title = title;
            plan.location = location;
            plan.context = context;
        });
        self.setup.changed = false;
    }

    /// Gives the Live Map's and the alerts' threads `setup` for the next
    /// meeting that starts.
    pub(super) fn give_setup(&self, setup: MeetingSetup) {
        if let Some(mapper) = self.intelligence.mapper() {
            mapper.set_next(setup.clone());
        }
        if let Some(alerts) = self.intelligence.alerts() {
            alerts.set_next(setup);
        }
    }

    /// Gives the threads `setup`, a continued meeting's, which stays theirs
    /// until that meeting starts or the person changes the card's.
    pub(super) fn give_continued_setup(&mut self, setup: MeetingSetup) {
        self.give_setup(setup);
        self.setup.continuing = true;
    }

    /// Gives the Live Map's thread the setup now, changed or not.
    pub(super) fn push_setup_now(&mut self) {
        self.setup.continuing = false;
        self.setup.changed = true;
        self.push_setup();
    }

    /// A meeting started: its title and agenda are taken, and the next
    /// starts afresh with the same type, project and switches.
    pub(super) fn meeting_started(&mut self) {
        if self.snapshot.phase.is_active() {
            // The threads took the continued meeting's setup as it started.
            self.setup.continuing = false;
        }
        let meeting = self.snapshot.meeting;
        if meeting.is_some() && meeting != self.setup.started && self.snapshot.phase.is_active() {
            self.setup.started = meeting;
            self.take_title_and_agenda();
            if !self.setup.skipped.is_empty() {
                self.setup.skipped.clear();
                self.push_setup_now();
            }
        }
    }

    /// A meeting took the title, location, context and agenda: the next
    /// starts without them.
    pub(super) fn take_title_and_agenda(&mut self) {
        self.setup.from_calendar = FromCalendar::Ready;
        self.setup.events.clear();
        if !self.setup.agenda.is_empty()
            || !self.setup.title.text.is_empty()
            || !self.setup.location.text.is_empty()
            || !self.setup.context.text.is_empty()
        {
            self.setup.agenda.clear();
            self.setup.starter_agenda = None;
            self.setup.title = TextEdit::new("");
            self.setup.location = TextEdit::new("");
            self.setup.context = TextEdit::new("");
            self.setup.changed = true;
            self.push_setup();
        }
    }

    /// The setup shows on the live page while no meeting runs and the
    /// transcript is empty.
    pub(super) fn shows_setup(&self) -> bool {
        self.snapshot.passages.is_empty() && !self.snapshot.phase.is_active()
    }
}

/// The new-meeting card.
pub(super) fn setup(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let plan = ui.setup.next.get();
    let mut card = p
        .card_depth(
            col()
                .key(keys::SETUP_CARD)
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .radius(p.k.radius.lg)
                .fill(p.card_fill())
                .border(p.hair, p.k.c.border_weak),
        )
        .child(field(
            p,
            "Title",
            TextInput::new(&ui.setup.title)
                .label("Title")
                .placeholder("Untitled meeting")
                .width(None)
                .on_edit(|ui: &mut Ui| {
                    ui.setup.changed = true;
                    &mut ui.setup.title
                })
                .build(p.k)
                .key(keys::SETUP_TITLE),
        ))
        .child(field(
            p,
            "Location",
            TextInput::new(&ui.setup.location)
                .label("Location")
                .placeholder("Location")
                .width(None)
                .on_edit(|ui: &mut Ui| {
                    ui.setup.changed = true;
                    &mut ui.setup.location
                })
                .build(p.k)
                .key(keys::SETUP_LOCATION),
        ))
        .child(field_top(
            p,
            "Context",
            TextArea::new(&ui.setup.context)
                .label("Context")
                .placeholder("Context")
                .rows(3)
                .width(None)
                .on_edit(|ui: &mut Ui| {
                    ui.setup.changed = true;
                    &mut ui.setup.context
                })
                .build(p.k)
                .key(keys::SETUP_CONTEXT),
        ))
        .child(field(p, "Project", project_menu(ui, &plan, p, layer)))
        .child(field(p, "Type", type_menu(ui, p, layer)))
        .child(field(p, "Summary", summary_format_menu(ui, p, layer)))
        .child(field(p, "Language", language(ui, p)));
    if let Some(current) = ui.capture() {
        card = card.child(field_top(p, "Source", source(current, p)));
    }
    card = card
        .child(el().h(p.hair).w_full().my(2.0).fill(p.k.c.border_weak))
        .child(more_row(ui, &plan, p));
    if ui.setup.more {
        card = card
            .child(field(
                p,
                "Live Map",
                switch(
                    p,
                    plan.live_map,
                    "Live Map",
                    keys::SETUP_LIVE_MAP,
                    |ui: &mut Ui| {
                        let on = !ui.next_plan().live_map;
                        ui.set_live_map(on);
                    },
                ),
            ))
            .child(alert_rules(ui, p))
            .child(agenda(ui, p, layer));
    }
    card = card.child(record(ui, p));
    if ui.imports.chosen.is_empty() {
        card = card.child(super::imports::links(p));
    }
    col()
        .key(keys::SETUP)
        .w(CARD_W)
        .gap(14.0)
        .py(24.0)
        .child(
            col().w_full().items_center().child(
                text("New meeting")
                    .key("setup-heading")
                    .role("heading")
                    .level(1)
                    .font(p.k.ty.body_medium)
                    .color(p.strong()),
            ),
        )
        .child(card)
        .child(super::imports::view(ui, p))
}

/// More, folded or open; folded, what it holds after it.
fn more_row(ui: &Ui, plan: &crate::next::Plan, p: Paint) -> El {
    let open = ui.setup.more;
    let mut row_el = row().w_full().gap(12.0).min_h(28.0).center_y().child(
        Button::new("More")
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label_with(move |font, ink| {
                row()
                    .gap(4.0)
                    .center_y()
                    .child(
                        rune::icon(
                            if open {
                                &icons::CHEVRON_DOWN
                            } else {
                                &icons::CHEVRON_RIGHT
                            },
                            14.0,
                        )
                        .color(ink)
                        .a11y_hidden(),
                    )
                    .child(text("More").font(font).color(ink))
            })
            .expanded(open)
            .help("The Live Map, alerts and the agenda")
            .on_press(|ui: &mut Ui| ui.toggle_more())
            .build(p.k)
            .pressable()
            .key(keys::SETUP_MORE),
    );
    if !open {
        let rules = ui.setup.alert_rules();
        let on = rules
            .iter()
            .filter(|rule| !ui.setup.skipped.contains(&rule.when))
            .count();
        let mut parts = vec![format!(
            "Live Map {}",
            if plan.live_map { "on" } else { "off" }
        )];
        if !rules.is_empty() {
            parts.push(match (on, rules.len()) {
                (1, 1) => "1 alert".to_string(),
                (on, all) if on == all => format!("{on} alerts"),
                (on, all) => format!("{on} of {all} alerts"),
            });
        }
        match ui.setup.agenda.len() {
            0 => {}
            1 => parts.push("1 agenda item".into()),
            n => parts.push(format!("{n} agenda items")),
        }
        row_el = row_el.child(el().grow(1.0)).child(
            text(parts.join(" · "))
                .key(keys::SETUP_MORE_SUMMARY)
                .font(p.k.ty.small)
                .color(p.muted())
                .truncate()
                .shrink(),
        );
    }
    row_el
}

/// A label on the left and its control filling the rest.
fn field(p: Paint, title: &str, control: El) -> El {
    row()
        .w_full()
        .gap(12.0)
        .min_h(28.0)
        .center_y()
        .child(
            text(title.to_string())
                .w(LABEL_W)
                .font(p.k.ty.small_medium)
                .color(p.muted()),
        )
        .child(row().grow(1.0).min_w(0.0).center_y().child(control))
}

/// A label aligned to the top line of a multi-line control.
fn field_top(p: Paint, title: &str, control: El) -> El {
    row()
        .w_full()
        .gap(12.0)
        .items_start()
        .child(
            text(title.to_string())
                .w(LABEL_W)
                .pt(7.0)
                .font(p.k.ty.small_medium)
                .color(p.muted()),
        )
        .child(row().grow(1.0).min_w(0.0).child(control))
}

fn label(p: Paint, title: &str) -> El {
    text(title.to_string())
        .font(p.k.ty.small_medium)
        .color(p.muted())
}

/// A menu's trigger: the current choice and a chevron.
pub(super) fn trigger(p: Paint, title: String, help: &str, menu: Menu, key: &str) -> El {
    Button::new(title.clone())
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
        .help(help)
        .on_press(move |ui: &mut Ui| ui.toggle_menu(menu))
        .build(p.k)
        .pressable()
        .key(format!("{key}-button"))
}

fn project_menu(ui: &Ui, plan: &crate::next::Plan, p: Paint, layer: &mut Vec<El>) -> El {
    let projects = &ui.catalog.projects;
    let current = plan
        .project
        .and_then(|id| projects.iter().find(|p| p.id == id));
    let title = current.map_or_else(|| "None".to_string(), |p| p.name.clone());
    let mut menu = KitMenu::new(keys::SETUP_PROJECT)
        .gutter(4.0)
        .min_width(220.0)
        .open(ui.menu == Some(Menu::SetupProject))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(
            MenuItem::new("None")
                .checked(current.is_none())
                .on_select(|ui: &mut Ui| ui.choose_project(None)),
        );
    if !projects.is_empty() {
        menu = menu.separator();
    }
    for project in projects.iter() {
        let id = project.id;
        menu = menu.item(
            MenuItem::new(project.name.clone())
                .checked(Some(id) == plan.project)
                .on_select(move |ui: &mut Ui| ui.choose_project(Some(id))),
        );
    }
    menu.trigger(trigger(
        p,
        title,
        "The project the meeting is filed in",
        Menu::SetupProject,
        keys::SETUP_PROJECT,
    ))
    .build_moving(Placement::BottomStart, p, layer)
}

fn type_menu(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let mut menu = KitMenu::new(keys::SETUP_TYPE)
        .gutter(4.0)
        .min_width(220.0)
        .open(ui.menu == Some(Menu::SetupType))
        .on_close(|ui: &mut Ui| ui.menu = None);
    let item = |choice: MeetingType| {
        MenuItem::new(choice.name.clone())
            .checked(choice.id == ui.setup.meeting_type.id)
            .on_select(move |ui: &mut Ui| ui.pick_meeting_type(choice.clone()))
    };
    for choice in MeetingType::built_in() {
        menu = menu.item(item(choice));
    }
    let own = &ui.setup.own_types.1;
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
    menu.trigger(trigger(
        p,
        ui.setup.meeting_type.name.clone(),
        "What kind of meeting it is: what the outcomes and alerts look for",
        Menu::SetupType,
        keys::SETUP_TYPE,
    ))
    .build_moving(Placement::BottomStart, p, layer)
}

fn summary_format_menu(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let mut menu = KitMenu::new(keys::SETUP_SUMMARY_FORMAT)
        .gutter(4.0)
        .min_width(240.0)
        .max_width(240.0)
        .open(ui.menu == Some(Menu::SetupSummaryFormat))
        .on_close(|ui: &mut Ui| ui.menu = None);
    let item = |choice: SummaryFormat| {
        let desc = choice.description();
        let checked = choice.id() == ui.setup.summary_format.id();
        let mut entry = MenuItem::new(choice.name().to_string())
            .checked(checked)
            .on_select(move |ui: &mut Ui| ui.pick_setup_summary_format(choice.clone()));
        if !desc.is_empty() {
            entry = entry.description(desc);
        }
        entry
    };
    for choice in SummaryFormat::BUILT_IN {
        menu = menu.item(item(choice));
    }
    let own = &ui.setup.own_formats.1;
    if !own.is_empty() {
        menu = menu.separator();
    }
    for choice in own {
        menu = menu.item(item(SummaryFormat::Custom(choice.clone())));
    }
    if ui.has_formats_window() {
        menu = menu.separator().item(
            MenuItem::new("Edit Summary Formats…")
                .on_select(|ui: &mut Ui| ui.show_summary_formats()),
        );
    }
    menu.trigger(trigger(
        p,
        ui.setup.summary_format.name().to_string(),
        "How the summary is written",
        Menu::SetupSummaryFormat,
        keys::SETUP_SUMMARY_FORMAT,
    ))
    .build_moving(Placement::BottomStart, p, layer)
}

/// The meeting's language, as the title bar's menu sets it.
fn language(ui: &Ui, p: Paint) -> El {
    let codes: Vec<String> = Language::ALL
        .iter()
        .map(|l| l.code().to_uppercase())
        .collect();
    let selected = Language::ALL
        .iter()
        .position(|l| *l == ui.snapshot.language);
    SegmentedControl::new(&codes, selected)
        .label("Language")
        .fit()
        .on_pick(|ui: &mut Ui, index, _| {
            if let Some(choice) = Language::ALL.get(index) {
                ui.send(Command::SetLanguage(*choice));
            }
        })
        .build(p.k)
        .key(keys::SETUP_LANGUAGE)
}

/// What it records, as the title bar's menu sets it, with a live one-line
/// description of the selected mode directly beneath the control.
pub(super) fn source(current: SystemAudio, p: Paint) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(source_control(current, p, |ui: &mut Ui, choice| {
            ui.choose_capture(choice)
        }))
        .child(source_description(current, p))
}

/// Short, plain-English name for a capture mode, shared by the card, title
/// bar, Continue sheet and project defaults.
pub(super) fn source_name(source: SystemAudio) -> &'static str {
    match source {
        SystemAudio::AllApps => "Call",
        SystemAudio::Off => "In room",
        SystemAudio::AllAppsOnly => "Listen only",
    }
}

/// Plain-English description of what `source` records, shown under the
/// segmented control so the person can tell the modes apart without jargon.
pub(super) fn source_description_text(source: SystemAudio) -> &'static str {
    match source {
        SystemAudio::AllApps => "Your mic is You; other speakers come from your computer.",
        SystemAudio::Off => "Records your mic only and separates voices in the room.",
        SystemAudio::AllAppsOnly => "Records computer audio only (no mic) and separates voices.",
    }
}

/// The live one-line description under the source control.
pub(super) fn source_description(current: SystemAudio, p: Paint) -> El {
    text(source_description_text(current))
        .key(keys::SETUP_SOURCE_DESCRIPTION)
        .font(p.k.ty.small)
        .color(p.muted())
        .wrap()
}

/// The source's segments, `pick` called with the one chosen.
pub(super) fn source_control<S: 'static>(
    current: SystemAudio,
    p: Paint,
    pick: fn(&mut S, SystemAudio),
) -> El {
    let names: Vec<&str> = SystemAudio::ALL.iter().map(|&s| source_name(s)).collect();
    let selected = SystemAudio::ALL.iter().position(|s| *s == current);
    SegmentedControl::new(&names, selected)
        .label("Source")
        .fit()
        .on_pick(move |state: &mut S, index, _| {
            if let Some(choice) = SystemAudio::ALL.get(index) {
                pick(state, *choice);
            }
        })
        .build(p.k)
        .key(keys::SETUP_SOURCE)
}

/// A help button: `help` shows as it is hovered or focused.
pub(super) fn help(p: Paint, help: &str, key: &str) -> El {
    IconButton::new(&icons::HELP)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label("Help")
        .help(help)
        .build(p.k)
        .pressable()
        .key(key)
}

fn switch(p: Paint, on: bool, title: &str, key: &str, toggle: fn(&mut Ui)) -> El {
    Switch::new(on)
        .label(title)
        .hide_label()
        .control_size(ControlSize::Small)
        .on_toggle(toggle)
        .build(p.k)
        .key(key)
}

/// The rules the meeting will run, each with its name (its condition its
/// help) and a switch that turns it off for this meeting, and a button
/// that opens Settings, where the person writes their own.
fn alert_rules(ui: &Ui, p: Paint) -> El {
    let rules = ui.setup.alert_rules();
    let mut list = col()
        .key(keys::SETUP_ALERTS)
        .w_full()
        .gap(4.0)
        .mt(4.0)
        .child(label(p, "Alerts"));
    for (n, rule) in rules.iter().enumerate() {
        let on = !ui.setup.skipped.contains(&rule.when);
        let when = rule.when.clone();
        list = list.child(
            row()
                .key(format!("{}-{n}", keys::SETUP_ALERTS))
                .w_full()
                .gap(12.0)
                .center_y()
                .min_h(26.0)
                .child(
                    text(rule.title().to_string())
                        .key(format!("{}-name-{n}", keys::SETUP_ALERTS))
                        .font(p.k.ty.small_medium)
                        .color(if on { p.strong() } else { p.muted() })
                        .help(rule.when.clone())
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Switch::new(on)
                        .label(format!("Alert: {}", rule.title()))
                        .hide_label()
                        .control_size(ControlSize::Small)
                        .on_toggle(move |ui: &mut Ui| ui.toggle_alert_rule(&when))
                        .build(p.k)
                        .key(format!("{}-switch-{n}", keys::SETUP_ALERTS)),
                ),
        );
    }
    list.child(
        row().child(
            Button::new("Edit Rules in Settings…")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help("Write alert rules of your own")
                .on_press(|ui: &mut Ui| ui.show_settings())
                .build(p.k)
                .pressable()
                .key(keys::SETUP_EDIT_RULES),
        ),
    )
}

fn agenda(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let full = ui.setup.agenda.len() >= AgendaItem::MAX_ITEMS;
    let mut header = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .child(label(p, "Agenda"))
        .child(el().grow(1.0));
    if ui.events.is_some() {
        header = header.child(from_calendar(ui, p, layer));
    }
    let mut form = col().w_full().gap(6.0).mt(4.0).child(
        header.child(
            Button::new("Add item")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .icon(&icons::PLUS)
                .disabled(full)
                .help("Add an agenda item")
                .on_press(|ui: &mut Ui| ui.add_agenda_item())
                .build(p.k)
                .pressable()
                .key(keys::AGENDA_ADD),
        ),
    );
    for (index, draft) in ui.setup.agenda.iter().enumerate() {
        form = form.child(
            row()
                .key(format!("agenda-draft-{index}"))
                .w_full()
                .gap(6.0)
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(4.0)
                        .child(
                            TextInput::new(&draft.topic)
                                .label(format!("Agenda item {} topic", index + 1))
                                .placeholder("Topic")
                                .width(None)
                                .on_edit(move |ui: &mut Ui| ui.setup.field(index, Field::Topic))
                                .build(p.k)
                                .key(format!("agenda-topic-field-{index}")),
                        )
                        .child(
                            TextInput::new(&draft.done_when)
                                .label(format!("Agenda item {} done when", index + 1))
                                .placeholder("Done when (optional)")
                                .width(None)
                                .on_edit(move |ui: &mut Ui| ui.setup.field(index, Field::DoneWhen))
                                .build(p.k)
                                .key(format!("agenda-done-field-{index}")),
                        ),
                )
                .child(
                    IconButton::new(&icons::MINUS)
                        .variant(IconButtonVariant::Ghost)
                        .label("Remove this item")
                        .help("Remove this item")
                        .on_press(move |ui: &mut Ui| ui.remove_agenda_item(index))
                        .build(p.k)
                        .pressable()
                        .key(format!("agenda-remove-{index}")),
                ),
        );
    }
    form
}

/// From Calendar, saying what its last press found, and the menu of the
/// events to pick from when it found several.
fn from_calendar(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let ahead = events::AHEAD / 60;
    let (title, help) = match &ui.setup.from_calendar {
        FromCalendar::Ready => (
            "From Calendar".to_string(),
            format!(
                "Fill the title and agenda from the calendar event on now or in the next {ahead} minutes"
            ),
        ),
        FromCalendar::Reading => (
            "Reading Calendar".to_string(),
            "Waiting for the calendar".to_string(),
        ),
        FromCalendar::Refused => (
            "Calendar Access Off".to_string(),
            "Open System Settings to allow calendar access in Privacy & Security, Calendars"
                .to_string(),
        ),
        FromCalendar::NoEvent => (
            "No Event Now".to_string(),
            format!(
                "Nothing in the calendar now or in the next {ahead} minutes; press to look again"
            ),
        ),
        FromCalendar::NoAgenda(event) => (
            "No Agenda in Event".to_string(),
            format!("\u{201C}{event}\u{201D} has no agenda in its notes; press to look again"),
        ),
        FromCalendar::Failed(reason) => ("Calendar Not Read".to_string(), reason.clone()),
    };
    let mut menu = KitMenu::new(keys::SETUP_EVENTS)
        .gutter(4.0)
        .min_width(260.0)
        .open(ui.menu == Some(Menu::SetupEvents))
        .on_close(|ui: &mut Ui| ui.menu = None);
    for (index, event) in ui.setup.events.iter().enumerate() {
        let local = |at| dates::time_of_day(ui.calendar.local(at));
        let name = if event.title.trim().is_empty() {
            "Untitled event"
        } else {
            event.title.trim()
        };
        menu = menu.item(
            MenuItem::new(format!(
                "{}\u{2013}{}  {name}",
                local(event.start),
                local(event.end)
            ))
            .on_select(move |ui: &mut Ui| ui.pick_event(index)),
        );
    }
    menu.trigger(
        Button::new(title)
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .icon(&crate::icons::CALENDAR)
            .disabled(ui.setup.from_calendar == FromCalendar::Reading)
            .help(help)
            .on_press(|ui: &mut Ui| ui.from_calendar())
            .build(p.k)
            .pressable()
            .key(keys::SETUP_FROM_CALENDAR),
    )
    .build_moving(Placement::BottomEnd, p, layer)
}

/// Record, large, the card's one accent.
fn record(ui: &Ui, p: Paint) -> El {
    let red = p.recording();
    Button::new("Record")
        .variant(ButtonVariant::Contrast)
        .control_size(ControlSize::Large)
        .label_with(move |font, ink| {
            row()
                .gap(8.0)
                .center()
                .child(el().size(10.0, 10.0).radius(5.0).fill(red))
                .child(text("Record").font(font).color(ink))
        })
        .disabled(ui.snapshot.phase.is_active())
        .help("Start recording")
        .on_press(|ui: &mut Ui| ui.record())
        .build(p.k)
        .pressable()
        .key(keys::SETUP_RECORD)
        .w_full()
        .mt(6.0)
}
