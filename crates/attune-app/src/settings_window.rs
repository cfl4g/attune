//! The Settings window: what the person sets once rather than per meeting,
//! in four tabs of cards of one-line rows with the rarer settings folded
//! under Advanced; where a setting needs explaining, its help says it,
//! never a line under it.
//!
//! - **Models.** Speech and speakers: each language's speech and the
//!   speakers, Automatic unless the person picks another model, with the
//!   six roles' menus ([`crate::engine_choice`]) under Advanced; a menu
//!   item says what its model costs and can do, a pick downloads with
//!   progress and Cancel before it takes effect, and a row says only what
//!   needs the person (a download, a failure, a name that fell back). The
//!   built-in language model, Automatic by memory or one the person picks
//!   ([`crate::models::LanguageModels`]).
//!   Remove for a downloaded model nothing uses, armed by the first press.
//!   A choice applies from the next meeting, which a tag says while one
//!   records.
//! - **Terms.** The names, products and jargon every meeting is recognized
//!   with ([`crate::terms`]), one per row, edited in place:
//!   typing is saved once it pauses for a quarter second, Add term and a
//!   removal at once. A project's own are in its editor.
//! - **Alert rules.** The person's own ([`crate::rules`]), each a name, a
//!   condition, a level and a switch, edited the same way.
//! - **General.** Whether to notify when a meeting's final transcript or
//!   outcomes finish ([`crate::notify::Setting`]). On macOS, a notice if the
//!   menu bar icon is hidden (`NSStatusItem.isVisible`). In a build that
//!   follows a releases feed, whether to check for updates, which [`Updates`]
//!   saves, Check Now with a line that says how the check went, and Install
//!   Update and Restart (disabled while a meeting runs) and What's New when a
//!   newer release waits; the status item's Check for Updates… opens this
//!   window on this tab to say it.
//!
//! The meeting language is not here: a meeting's language is chosen where
//! it is recorded, on the new-meeting card, the title bar and Continue.
//!
//! This window opens from the status item's Settings… entry and from the
//! app menu's Settings… (⌘,). A second Rune
//! window (`App::window`), hidden until then; closing it hides it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_agents::{BuiltInModel, DecisionModel};
use attune_asr::catalog::Artifact;
use attune_core::alerts::{Level, Rule};
use attune_core::session::SessionHandle;
use attune_core::terms::Terms;
use rune::{
    AppSpec, Color, Cx, El, Icon, ScrollSpec, Shadow, Spring, TextEdit, Tx, Waker, col, el, icon,
    row, text,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, SegmentedControl, Switch,
    TextInput,
};
use rune_theme_opencode::icons;

use crate::engine_choice::{self, EngineChoices, EnginesView, RoleView};
use crate::icons as app_icons;
use crate::models::{DownloadStatus, Downloads, Fetching, LanguageModelView, LanguageModels};
use crate::rules::OwnRules;
use crate::settings::OwnRule;
use crate::style::{Paint, Pressable, metrics, motion};
use crate::terms::MeetingTerms;
use crate::updates::{Status, Updates, Version};

/// The window's size, fixed; tall enough that General fits without scrolling.
pub const SIZE: (f32, f32) = (760.0, 760.0);

/// Width of the left navigation sidebar.
const SIDEBAR_W: f32 = 192.0;

/// How long typing pauses before a rule's or a term's text is saved.
pub(crate) const DRAFT_DELAY: f64 = 0.25;

/// The window's tabs, in the order they show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    General,
    Terms,
    AlertRules,
    Labs,
    /// Sub-item under Labs when Recall or Ask meetings is enabled.
    LabsContext,
    /// Sub-item under Labs when Live You coach is enabled.
    LabsCoach,
    /// Sub-item under Labs when Biometrics is enabled.
    LabsBiometrics,
    Models,
}

impl Tab {
    pub const ALL: [Tab; 5] = [
        Tab::General,
        Tab::Terms,
        Tab::AlertRules,
        Tab::Labs,
        Tab::Models,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Terms => "Terms",
            Tab::AlertRules => "Alert rules",
            Tab::Labs => "Labs",
            Tab::LabsContext => "Context folders",
            Tab::LabsCoach => "You coach",
            Tab::LabsBiometrics => "Biometrics",
            Tab::Models => "Models",
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            Tab::General => &app_icons::SLIDERS,
            Tab::Terms => &app_icons::BOOK,
            Tab::AlertRules => &app_icons::BELL,
            Tab::Labs => &icons::FLASK,
            Tab::LabsContext => &icons::FOLDER,
            Tab::LabsCoach => &app_icons::PERSON,
            Tab::LabsBiometrics => &app_icons::HEART,
            Tab::Models => &app_icons::CPU,
        }
    }
}

/// Keys tests address.
pub mod keys {
    /// The tabs: `settings-tabs/segment<i>` in `Tab::ALL` order.
    pub const TABS: &str = "settings-tabs";
    /// Notify when a transcript or summary finishes.
    pub const NOTIFICATIONS: &str = "settings-notifications";
    /// Notify on live alerts while Attune is in the background.
    pub const ALERT_NOTIFICATIONS: &str = "settings-alert-notifications";
    /// Offer to record when joining a call.
    pub const DETECT_CALLS: &str = "settings-detect-calls";
    /// Copy a disclosure notice to the clipboard when recording a call.
    pub const CALL_NOTICE: &str = "settings-call-notice";
    /// Editable call recording disclosure notice text.
    pub const CALL_NOTICE_TEXT: &str = "settings-call-notice-text";
    /// Enable Live Map by default for new meetings.
    pub const LIVE_MAP_DEFAULT: &str = "settings-live-map-default";
    /// Launch Attune at login.
    pub const LAUNCH_AT_LOGIN: &str = "settings-launch-at-login";
    /// Hide fillers and repeats in transcripts.
    pub const HIDE_FILLERS: &str = "settings-hide-fillers";
    /// Show the topic timeline under transcripts.
    pub const SHOW_TIMELINE: &str = "settings-show-timeline";
    /// The meetings folder path and its Reveal in Finder button.
    pub const MEETINGS_DIR: &str = "settings-meetings-dir";
    pub const REVEAL_MEETINGS: &str = "settings-reveal-meetings";
    /// Opens the Meeting Types window from Settings › General.
    pub const MEETING_TYPES: &str = "settings-meeting-types";
    /// Labs toggles: recall, participant sentiment, talk-balance nudge,
    /// automatic speaker naming, and local context folders.
    pub const LABS_RECALL: &str = "settings-labs-recall";
    pub const LABS_SENTIMENT: &str = "settings-labs-sentiment";
    pub const LABS_TALK_BALANCE: &str = "settings-labs-talk-balance";
    pub const LABS_SPEAKER_NAMES: &str = "settings-labs-speaker-names";
    pub const LABS_COACH: &str = "settings-labs-coach";
    pub const LABS_ASK: &str = "settings-labs-ask";
    pub const LABS_BIOMETRICS: &str = "settings-labs-biometrics";
    pub const TAB_LABS_CONTEXT: &str = "settings-tab-labs-context";
    pub const TAB_LABS_COACH: &str = "settings-tab-labs-coach";
    pub const TAB_LABS_BIOMETRICS: &str = "settings-tab-labs-biometrics";
    pub const LABS_CONTEXT_ADD: &str = "settings-labs-context-add";
    pub const LABS_CONTEXT_FOLDER: &str = "settings-labs-context-folder";
    pub const LABS_CONTEXT_REMOVE: &str = "settings-labs-context-remove";
    /// User's own name for Labs › You coach.
    pub const LABS_COACH_USER_NAME: &str = "settings-coach-user-name";
    /// Dismissible hint in Labs prompting the user to set their name for You coach.
    pub const LABS_COACH_NAME_HINT: &str = "settings-labs-coach-name-hint";
    pub const LABS_COACH_NAME_HINT_OPEN: &str = "settings-labs-coach-name-hint-open";
    pub const LABS_COACH_NAME_HINT_DISMISS: &str = "settings-labs-coach-name-hint-dismiss";
    /// Check for updates automatically.
    pub const UPDATES: &str = "settings-updates";
    /// Check Now, the status line, and the install/release-notes actions.
    pub const CHECK_NOW: &str = "settings-check-now";
    pub const UPDATE_STATUS: &str = "settings-update-status";
    pub const INSTALL_UPDATE: &str = "settings-install-update";
    pub const WHATS_NEW: &str = "settings-whats-new";
    pub const UPDATE_FAILED: &str = "settings-update-failed";
    /// Notice shown on macOS when the menu bar status item is hidden.
    pub const MENU_BAR_HIDDEN: &str = "settings-menu-bar-hidden";
    /// Alert rules: Add rule, and per rule `settings-rule-<i>` with its
    /// name field `-name-<i>`, condition field `-when-<i>`, switch `-on-<i>`,
    /// level `-level-<i>` (segments Fewer alerts, Normal, More alerts) and
    /// remove button `-remove-<i>`.
    pub const RULE_ADD: &str = "settings-rule-add";
    pub const RULE: &str = "settings-rule";
    /// Terms: Add term, how many of the most there are, and per term
    /// `settings-term-<i>` with its field `-field-<i>` and remove button
    /// `-remove-<i>`.
    pub const TERM_ADD: &str = "settings-term-add";
    pub const TERM_COUNT: &str = "settings-term-count";
    pub const TERM: &str = "settings-term";
    /// Speech and speakers: the section, each active platform model row
    /// (`settings-engine-<i>`: English live/final, Danish live/final,
    /// Speakers) with its model card link (`-card-<i>`), download progress
    /// (`-progress-<i>`), Cancel (`-cancel-<i>`), and failure (`-failed-<i>`).
    /// Remove for a model nothing uses: `settings-remove-<file>`.
    pub const ENGINES: &str = "settings-engines";
    pub const ENGINE: &str = "settings-engine";
    pub const REMOVE: &str = "settings-remove";
    /// Meeting intelligence models: live meeting (`settings-live-model`) and
    /// post-meeting summary (`settings-language-model`), each with `-card`,
    /// `-progress`, `-status`, `-failed`.
    pub const LIVE_MODEL: &str = "settings-live-model";
    pub const LANGUAGE_MODEL: &str = "settings-language-model";
}

/// One rule as edited, with an identity that stays with the row as rows
/// before it are removed, so a callback built for a removed row never
/// reaches another one.
struct RuleRow {
    id: u64,
    name: TextEdit,
    when: TextEdit,
    cue: TextEdit,
    level: Level,
    on: bool,
}

#[derive(Clone, Copy)]
enum RuleField {
    Name,
    When,
    Cue,
}

/// The rules as edited.
#[derive(Default)]
struct RuleEditor {
    rows: Vec<RuleRow>,
    next_id: u64,
    /// What an edit for a row that is gone lands in; never saved.
    detached: TextEdit,
    /// The row Add rule made last: only it arrives with motion.
    added: Option<u64>,
    /// When the typed text first differed from what is saved.
    typed_since: Option<f64>,
}

impl RuleEditor {
    fn push(&mut self, own: &OwnRule) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.rows.push(RuleRow {
            id,
            name: TextEdit::new(own.rule.name.clone()),
            when: TextEdit::new(own.rule.when.clone()),
            cue: TextEdit::new(own.rule.cue.clone()),
            level: own.rule.level,
            on: own.on,
        });
        id
    }

    fn row(&mut self, id: u64) -> Option<&mut RuleRow> {
        self.rows.iter_mut().find(|row| row.id == id)
    }

    /// Row `id`'s name, condition, or cue field, or a detached one for a row
    /// already removed.
    fn field(&mut self, id: u64, which: RuleField) -> &mut TextEdit {
        match self.rows.iter_mut().find(|row| row.id == id) {
            Some(row) => match which {
                RuleField::Name => &mut row.name,
                RuleField::When => &mut row.when,
                RuleField::Cue => &mut row.cue,
            },
            None => {
                self.detached = TextEdit::default();
                &mut self.detached
            }
        }
    }

    /// The rows as saved: a row with neither a name nor a condition is
    /// left out.
    fn project(&self) -> Vec<OwnRule> {
        self.rows
            .iter()
            .map(|row| OwnRule {
                rule: Rule::new(&row.name.text, &row.when.text, row.level).with_cue(&row.cue.text),
                on: row.on,
            })
            .filter(|own| !own.rule.name.is_empty() || !own.rule.when.is_empty())
            .collect()
    }
}

/// One term as edited, with an identity that stays with the row as rows
/// before it are removed.
struct TermRow {
    id: u64,
    text: TextEdit,
}

/// The terms for every meeting as edited.
#[derive(Default)]
struct TermEditor {
    rows: Vec<TermRow>,
    next_id: u64,
    detached: TextEdit,
    added: Option<u64>,
    typed_since: Option<f64>,
}

impl TermEditor {
    fn of(terms: &Terms) -> TermEditor {
        let mut editor = TermEditor::default();
        for term in terms.as_slice() {
            editor.push(term);
        }
        editor
    }

    fn push(&mut self, term: &str) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.rows.push(TermRow {
            id,
            text: TextEdit::new(term),
        });
        id
    }

    fn field(&mut self, id: u64) -> &mut TextEdit {
        match self.rows.iter_mut().find(|row| row.id == id) {
            Some(row) => &mut row.text,
            None => {
                self.detached = TextEdit::default();
                &mut self.detached
            }
        }
    }

    /// The terms as saved: empty rows and repeats left out, within the
    /// terms' limits.
    fn project(&self) -> Terms {
        Terms::new(self.rows.iter().map(|row| row.text.text.as_str()))
    }
}

/// The window's state: the tab shown; the session, to know when a meeting
/// records; the update check, and whether it is on.
pub struct SettingsUi {
    session: Option<SessionHandle>,
    tab: Tab,
    updates: Option<Updates>,
    /// `None` in a build without a releases feed: no switch shows.
    pub check_for_updates: Option<bool>,
    /// Whether notifications are on, shared with the main window.
    notifications: crate::notify::Setting,
    /// Whether live alert notifications while unfocused are on.
    alert_notifications: crate::notify::Setting,
    /// Whether background call detection is on, shared with the watcher.
    detect_calls: crate::call_watch::Setting,
    /// Opt-in call recording disclosure notice (macOS only in the live app).
    call_notice: Option<crate::settings::CallNoticePrefs>,
    /// Call recording notice message as edited in General › Recording.
    call_notice_text: TextEdit,
    call_notice_typed_since: Option<f64>,
    /// Default Live Map setting, shared with the new-meeting card.
    next: crate::next::NextMeeting,
    /// Transcript display preferences, shared with the main window.
    display: crate::settings::DisplayPrefs,
    /// Experimental Labs toggles, shared with the live workers.
    labs: crate::settings::LabsPrefs,
    /// User's own name as edited in Labs › You coach.
    user_name: TextEdit,
    user_name_typed_since: Option<f64>,
    /// Launch at login toggle (macOS `SMAppService`, or fake in scenes/tests).
    launch_at_login: Option<crate::shell::LaunchAtLogin>,
    /// Where saved meetings are stored, for Reveal in Finder.
    meetings_dir: Option<std::path::PathBuf>,
    /// The update check as last read, this build's version, and how to quit
    /// when an installed update restarts the app.
    update: Status,
    version: Version,
    restart: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Reads whether the macOS menu bar status item is currently visible.
    status_item_visible: Option<Arc<dyn Fn() -> Option<bool> + Send + Sync>>,
    status_item_hidden: bool,
    /// The person's own alert rules, and the rows editing them.
    rules: OwnRules,
    editor: RuleEditor,
    /// The terms for every meeting, at the revision the rows show, and the
    /// rows editing them.
    terms: MeetingTerms,
    terms_seen: u64,
    term_editor: TermEditor,
    /// Speech and speakers: the active platform choices and their downloads,
    /// the section as last read, the model whose Remove is armed, and why
    /// the last removal failed.
    engines: Option<(EngineChoices, Option<Downloads>)>,
    engine_view: Option<EnginesView>,
    recording: bool,
    armed: Option<&'static str>,
    remove_failed: Option<String>,
    /// The built-in language models, their downloads, and the view as last
    /// read.
    language_models: Option<(LanguageModels, Option<Downloads>)>,
    language_view: Option<LanguageModelView>,
    /// Local BLE heart-rate monitor (Labs › Biometrics) and its last snapshot.
    ble: crate::biometrics::BleMonitor,
    ble_snapshot: crate::biometrics::BleSnapshot,
    /// Pending tab switch requested by another window (e.g. "Set name" hint).
    requested_tab: Option<Arc<Mutex<Option<Tab>>>>,
    /// Opens the Meeting Types window from Settings › General.
    types_window: Option<Box<dyn Fn()>>,
}

impl SettingsUi {
    /// Settings for `session`: it shows when a meeting records.
    pub fn new(session: SessionHandle) -> Self {
        let mut ui = Self::showing(None);
        ui.session = Some(session);
        ui
    }

    /// Shows and sets whether `updates` checks, and checks when asked.
    pub fn with_updates(mut self, updates: Updates) -> Self {
        self.check_for_updates = Some(updates.enabled());
        self.update = updates.status();
        self.version = updates.current();
        self.updates = Some(updates);
        self
    }

    /// Sets the displayed app version, for deterministic goldens and tests.
    pub fn with_version(mut self, version: Version) -> Self {
        self.version = version;
        self
    }

    /// Quits the app once an installed update has launched the new copy.
    pub fn with_restart(mut self, restart: impl Fn() + Send + Sync + 'static) -> Self {
        self.restart = Some(Arc::new(restart));
        self
    }

    /// Polls whether the menu bar status item is visible (`Some(false)` shows
    /// a notice in General with how to re-enable it in System Settings).
    pub fn with_status_item_visible(
        mut self,
        visible: impl Fn() -> Option<bool> + Send + Sync + 'static,
    ) -> Self {
        self.status_item_hidden = visible() == Some(false);
        self.status_item_visible = Some(Arc::new(visible));
        self
    }

    /// Shows and sets whether notifications are on, as `setting` holds and
    /// saves it.
    pub fn with_notifications(mut self, setting: crate::notify::Setting) -> Self {
        self.notifications = setting;
        self
    }

    /// Whether notifications are on.
    pub fn notifications(&self) -> bool {
        self.notifications.on()
    }

    /// Shows and sets whether background call detection is on, as `setting`
    /// holds and saves it.
    pub fn with_detect_calls(mut self, setting: crate::call_watch::Setting) -> Self {
        self.detect_calls = setting;
        self
    }

    /// Whether background call detection is on.
    pub fn detect_calls(&self) -> bool {
        self.detect_calls.on()
    }

    /// Shows and sets the opt-in call recording disclosure notice.
    pub fn with_call_notice(mut self, prefs: crate::settings::CallNoticePrefs) -> Self {
        self.call_notice_text = TextEdit::new(prefs.resolved_text());
        self.call_notice_typed_since = None;
        self.call_notice = Some(prefs);
        self
    }

    /// Whether copying the call recording notice is enabled.
    pub fn call_notice_enabled(&self) -> bool {
        self.call_notice
            .as_ref()
            .is_some_and(crate::settings::CallNoticePrefs::enabled)
    }

    /// Shows and sets whether live alert notifications are on.
    pub fn with_alert_notifications(mut self, setting: crate::notify::Setting) -> Self {
        self.alert_notifications = setting;
        self
    }

    /// Whether live alert notifications are on.
    pub fn alert_notifications(&self) -> bool {
        self.alert_notifications.on()
    }

    /// Shares the default Live Map toggle with the new-meeting card.
    pub fn with_next(mut self, next: crate::next::NextMeeting) -> Self {
        self.next = next;
        self
    }

    /// Opens the Meeting Types window when the Edit… button in Settings ›
    /// General is pressed.
    pub fn with_types_window(mut self, open: impl Fn() + 'static) -> Self {
        self.types_window = Some(Box::new(open));
        self
    }

    fn show_meeting_types(&self) {
        if let Some(open) = &self.types_window {
            open();
        }
    }

    /// Whether Live Map is enabled by default for new meetings.
    pub fn live_map_default(&self) -> bool {
        self.next.get().live_map
    }

    /// Shares transcript display preferences with the main window.
    pub fn with_display(mut self, display: crate::settings::DisplayPrefs) -> Self {
        self.display = display;
        self
    }

    /// Whether transcripts hide fillers and repeats.
    pub fn hide_fillers(&self) -> bool {
        self.display.hide_fillers()
    }

    /// Whether transcripts show the topic timeline.
    pub fn shows_timeline(&self) -> bool {
        self.display.shows_timeline()
    }

    /// Shares experimental Labs toggles with the live workers.
    pub fn with_labs(mut self, labs: crate::settings::LabsPrefs) -> Self {
        self.user_name = TextEdit::new(labs.user_name().unwrap_or_default());
        self.user_name_typed_since = None;
        self.labs = labs;
        self
    }

    /// Reads tab switch requests written before opening Settings from another window.
    pub fn with_requested_tab(mut self, target: Arc<Mutex<Option<Tab>>>) -> Self {
        self.requested_tab = Some(target);
        self
    }

    /// Shares the local BLE heart-rate monitor with Labs › Biometrics.
    pub fn with_biometrics(mut self, ble: crate::biometrics::BleMonitor) -> Self {
        self.ble_snapshot = ble.snapshot();
        self.ble = ble;
        self
    }

    /// Whether Labs › Recall from past meetings is enabled.
    pub fn labs_recall(&self) -> bool {
        self.labs.recall()
    }

    /// Whether Labs › Participant sentiment is enabled.
    pub fn labs_sentiment(&self) -> bool {
        self.labs.sentiment()
    }

    /// Whether Labs › Talk-balance nudge is enabled.
    pub fn labs_talk_balance(&self) -> bool {
        self.labs.talk_balance()
    }

    /// Whether Labs › Automatic speaker naming is enabled.
    pub fn labs_speaker_names(&self) -> bool {
        self.labs.speaker_names()
    }

    pub fn labs_coach(&self) -> bool {
        self.labs.coach()
    }

    pub fn labs_ask(&self) -> bool {
        self.labs.ask()
    }

    /// Local folders searched by Labs › Recall.
    pub fn labs_context_folders(&self) -> Vec<std::path::PathBuf> {
        self.labs.context_folders()
    }

    /// Shows and toggles launch at login.
    pub fn with_launch_at_login(mut self, toggle: crate::shell::LaunchAtLogin) -> Self {
        self.launch_at_login = Some(toggle);
        self
    }

    /// Whether launch at login is currently enabled.
    pub fn launch_at_login(&self) -> Option<bool> {
        self.launch_at_login.as_ref().map(|t| t.is_enabled())
    }

    /// Shows the meetings folder path and Reveal in Finder button.
    pub fn with_meetings_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.meetings_dir = Some(dir);
        self
    }

    /// Shows and edits the person's own alert rules, as `rules` holds and
    /// saves them.
    pub fn with_rules(mut self, rules: OwnRules) -> Self {
        let mut editor = RuleEditor::default();
        for own in rules.get().1 {
            editor.push(&own);
        }
        self.editor = editor;
        self.rules = rules;
        self
    }

    /// Shows and edits the terms for every meeting, as `terms` holds and
    /// saves them.
    pub fn with_terms(mut self, terms: MeetingTerms) -> Self {
        let (revision, every) = terms.every_meeting();
        self.term_editor = TermEditor::of(&every);
        self.terms_seen = revision;
        self.terms = terms;
        self
    }

    /// Shows and sets the speech and speaker models `choices` hold,
    /// fetching a pick through `downloads` (without them a pick applies at
    /// once and Remove is not offered).
    pub fn with_engines(mut self, choices: EngineChoices, downloads: Option<Downloads>) -> Self {
        self.engine_view = Some(engine_view(&choices, downloads.as_ref()));
        self.engines = Some((choices, downloads));
        self
    }

    /// Shows and sets the built-in language model `models` hold, fetching a
    /// pick through `downloads`.
    pub fn with_language_model(
        mut self,
        models: LanguageModels,
        downloads: Option<Downloads>,
    ) -> Self {
        self.language_view = Some(models.view(downloads.as_ref()));
        self.language_models = Some((models, downloads));
        self
    }

    /// Shows `tab`.
    pub fn show_tab(&mut self, tab: Tab) {
        self.tab = tab;
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Shows `view` as the section, and whether a meeting records, for
    /// goldens.
    pub fn show_engines(&mut self, view: EnginesView, recording: bool) {
        self.engine_view = Some(view);
        self.recording = recording;
    }

    /// Shows `view` as the language models' section, for goldens.
    pub fn show_language_model(&mut self, view: LanguageModelView) {
        self.language_view = Some(view);
    }

    fn cancel_download(&mut self) {
        if let Some((choices, Some(downloads))) = &self.engines {
            choices.cancel(downloads);
            self.engine_view = Some(engine_view(choices, Some(downloads)));
        }
    }

    /// Remove: the first press arms it, the second removes the model.
    fn remove(&mut self, file: Artifact) {
        if self.armed != Some(file.filename) {
            self.armed = Some(file.filename);
            return;
        }
        self.armed = None;
        if let Some((choices, Some(downloads))) = &self.engines {
            // Only what is still unused: a choice may have taken it since.
            self.remove_failed = if choices.unused(downloads).contains(&file) {
                downloads.remove(&file).err()
            } else {
                None
            };
            self.engine_view = Some(engine_view(choices, Some(downloads)));
        }
    }

    /// Saves the rules as the rows have them now, when they differ.
    fn save_rules(&mut self) {
        self.editor.typed_since = None;
        self.rules.set(self.editor.project());
    }

    /// Saves the terms as the rows have them now, when they differ.
    fn save_terms(&mut self) {
        self.term_editor.typed_since = None;
        self.terms.set(self.term_editor.project());
        self.terms_seen = self.terms.every_meeting().0;
    }

    /// Saves the user's name as typed now, when it differs.
    fn save_user_name(&mut self) {
        self.user_name_typed_since = None;
        self.labs.set_user_name(&self.user_name.text);
    }

    /// Saves the call recording notice as typed now, when it differs.
    fn save_call_notice_text(&mut self) {
        self.call_notice_typed_since = None;
        if let Some(prefs) = &self.call_notice {
            prefs.set_text(&self.call_notice_text.text);
        }
    }

    /// Saves every text field as it is now, when it differs from what is saved.
    fn save_now(&mut self) {
        self.save_rules();
        self.save_terms();
        self.save_user_name();
        self.save_call_notice_text();
    }

    /// Saves typed text once typing paused for [`DRAFT_DELAY`]. From
    /// `poll`.
    fn save_typing(&mut self, clock: f64, tx: &mut Tx) {
        if self.editor.project() == self.rules.get().1 {
            self.editor.typed_since = None;
        } else {
            let since = *self.editor.typed_since.get_or_insert(clock);
            if clock - since >= DRAFT_DELAY {
                self.save_rules();
            } else {
                tx.wake_after(Duration::from_secs_f64(DRAFT_DELAY - (clock - since)));
            }
        }
        if self.term_editor.project() == self.terms.every_meeting().1 {
            self.term_editor.typed_since = None;
        } else {
            let since = *self.term_editor.typed_since.get_or_insert(clock);
            if clock - since >= DRAFT_DELAY {
                self.save_terms();
            } else {
                tx.wake_after(Duration::from_secs_f64(DRAFT_DELAY - (clock - since)));
            }
        }
        if attune_core::coach::normalize_user_name(&self.user_name.text) == self.labs.user_name() {
            self.user_name_typed_since = None;
        } else {
            let since = *self.user_name_typed_since.get_or_insert(clock);
            if clock - since >= DRAFT_DELAY {
                self.save_user_name();
            } else {
                tx.wake_after(Duration::from_secs_f64(DRAFT_DELAY - (clock - since)));
            }
        }
        if let Some(prefs) = &self.call_notice {
            let resolved = crate::settings::normalize_call_notice(&self.call_notice_text.text)
                .unwrap_or_else(|| crate::settings::DEFAULT_CALL_NOTICE.to_string());
            if resolved == prefs.resolved_text() {
                self.call_notice_typed_since = None;
            } else {
                let since = *self.call_notice_typed_since.get_or_insert(clock);
                if clock - since >= DRAFT_DELAY {
                    self.save_call_notice_text();
                } else {
                    tx.wake_after(Duration::from_secs_f64(DRAFT_DELAY - (clock - since)));
                }
            }
        }
    }

    /// Add rule: a new rule, on, at the normal level, its name focused.
    pub fn add_rule(&mut self) {
        for row in &mut self.editor.rows {
            row.name.focused = false;
            row.when.focused = false;
        }
        let id = self.editor.push(&OwnRule {
            rule: Rule::new("", "", Level::Normal),
            on: true,
        });
        if let Some(row) = self.editor.row(id) {
            row.name.focused = true;
        }
        self.editor.added = Some(id);
        self.save_rules();
    }

    fn remove_rule(&mut self, id: u64) {
        self.editor.rows.retain(|row| row.id != id);
        self.save_rules();
    }

    fn toggle_rule(&mut self, id: u64) {
        if let Some(row) = self.editor.row(id) {
            row.on = !row.on;
        }
        self.save_rules();
    }

    fn set_level(&mut self, id: u64, level: Level) {
        if let Some(row) = self.editor.row(id) {
            row.level = level;
        }
        self.save_rules();
    }

    /// Add term: an empty row, focused, unless the terms are full.
    pub fn add_term(&mut self) {
        if self.term_editor.project().as_slice().len() >= Terms::MAX_TERMS {
            return;
        }
        for row in &mut self.term_editor.rows {
            row.text.focused = false;
        }
        let id = self.term_editor.push("");
        if let Some(row) = self.term_editor.rows.iter_mut().find(|r| r.id == id) {
            row.text.focused = true;
        }
        self.term_editor.added = Some(id);
    }

    fn remove_term(&mut self, id: u64) {
        self.term_editor.rows.retain(|row| row.id != id);
        self.save_terms();
    }

    /// Shows `status` as the update check's, for goldens.
    pub fn show_update(&mut self, status: Status) {
        self.update = status;
    }

    /// Shows whether a meeting is recording, for tests and goldens.
    pub fn show_recording(&mut self, recording: bool) {
        self.recording = recording;
    }

    /// Shows the hidden menu bar icon notice, for tests and goldens.
    pub fn show_status_item_hidden(&mut self, hidden: bool) {
        self.status_item_hidden = hidden;
    }

    fn check_now(&mut self) {
        if let Some(updates) = &self.updates {
            updates.check_now();
            self.update = updates.status();
        }
    }

    fn install_update(&mut self) {
        if self.recording {
            return;
        }
        let Some(updates) = &self.updates else {
            return;
        };
        let publisher = self.session.as_ref().map(|s| s.publisher().clone());
        let restart = self.restart.clone();
        updates.install(
            move || {
                publisher
                    .as_ref()
                    .is_some_and(|p| p.latest().phase.is_active())
            },
            move || {
                if let Some(restart) = restart {
                    restart();
                }
            },
        );
        self.update = updates.status();
    }

    /// A still window showing, if given, the update setting, for goldens.
    pub fn showing(check_for_updates: Option<bool>) -> Self {
        SettingsUi {
            session: None,
            tab: Tab::default(),
            updates: None,
            check_for_updates,
            update: Status::default(),
            notifications: crate::notify::Setting::default(),
            alert_notifications: crate::notify::Setting::default(),
            detect_calls: crate::call_watch::Setting::default(),
            call_notice: None,
            call_notice_text: TextEdit::default(),
            call_notice_typed_since: None,
            next: crate::next::NextMeeting::default(),
            display: crate::settings::DisplayPrefs::default(),
            labs: crate::settings::LabsPrefs::default(),
            user_name: TextEdit::default(),
            user_name_typed_since: None,
            launch_at_login: None,
            meetings_dir: None,
            version: Version::parse(crate::updates::CURRENT).unwrap_or(Version::ZERO),
            restart: None,
            status_item_visible: None,
            status_item_hidden: false,
            rules: OwnRules::default(),
            editor: RuleEditor::default(),
            terms: MeetingTerms::default(),
            terms_seen: 0,
            term_editor: TermEditor::default(),
            engines: None,
            engine_view: None,
            recording: false,
            armed: None,
            remove_failed: None,
            language_models: None,
            language_view: None,
            ble: crate::biometrics::BleMonitor::new(),
            ble_snapshot: crate::biometrics::BleSnapshot::default(),
            requested_tab: None,
            types_window: None,
        }
    }

    fn toggle_updates(&mut self) {
        let Some(on) = self.check_for_updates.map(|on| !on) else {
            return;
        };
        self.check_for_updates = Some(on);
        if let Some(updates) = &self.updates {
            updates.set_enabled(on);
        }
    }
}

impl Drop for SettingsUi {
    fn drop(&mut self) {
        self.save_now();
    }
}

/// `App::on_close` / `App::on_quit`: flushes any typed draft before the window
/// hides or the app exits, so closing right after typing never loses the last
/// edit.
pub fn on_close(ui: &mut SettingsUi, _tx: &mut Tx) {
    ui.save_now();
}

/// The window's spec.
pub fn spec() -> AppSpec<SettingsUi> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some(SIZE),
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new("Settings", SIZE, || SettingsUi::showing(None), view)
    }
}

/// A meeting starting or ending wakes this window, and so do the update
/// check, a choice taking effect and a download's progress.
fn setup(ui: &mut SettingsUi, waker: Waker) {
    if let Some(session) = &ui.session {
        let waker = waker.clone();
        session.publisher().subscribe(move || waker());
    }
    if let Some((choices, downloads)) = &ui.engines {
        let wake = waker.clone();
        choices.subscribe(move || wake());
        if let Some(downloads) = downloads {
            let wake = waker.clone();
            downloads.subscribe(move || wake());
        }
    }
    if let Some(updates) = &ui.updates {
        let wake = waker.clone();
        updates.subscribe(move || wake());
    }
    ui.ble.register_waker(waker);
}

/// Takes whether a meeting records, the sections' state and the update
/// check's status, and saves typed text once typing pauses.
fn poll(ui: &mut SettingsUi, clock: f64, tx: &mut Tx) -> bool {
    ui.save_typing(clock, tx);
    let mut changed = false;
    if let Some(target) = &ui.requested_tab
        && let Some(tab) = target.lock().unwrap_or_else(|e| e.into_inner()).take()
        && ui.tab != tab
    {
        ui.tab = tab;
        changed = true;
    }
    if let Some(session) = &ui.session {
        let recording = session.publisher().latest().phase.is_active();
        changed |= recording != ui.recording;
        ui.recording = recording;
    }
    if let Some((choices, downloads)) = &ui.engines {
        let view = engine_view(choices, downloads.as_ref());
        if ui.engine_view.as_ref() != Some(&view) {
            ui.engine_view = Some(view);
            changed = true;
        }
    }
    let ble_snap = ui.ble.snapshot();
    if ble_snap != ui.ble_snapshot {
        ui.ble_snapshot = ble_snap;
        changed = true;
    }
    if let Some((models, downloads)) = &ui.language_models {
        let view = models.view(downloads.as_ref());
        if ui.language_view.as_ref() != Some(&view) {
            ui.language_view = Some(view);
            changed = true;
        }
    }
    // Terms set elsewhere (none yet) show once nothing is being typed.
    let (revision, every) = ui.terms.every_meeting();
    if revision != ui.terms_seen && ui.term_editor.typed_since.is_none() {
        ui.term_editor = TermEditor::of(&every);
        ui.terms_seen = revision;
        changed = true;
    }
    if let Some(updates) = &ui.updates {
        let status = updates.status();
        changed |= status != ui.update;
        ui.update = status;
    }
    if let Some(visible) = &ui.status_item_visible {
        let hidden = visible() == Some(false);
        changed |= hidden != ui.status_item_hidden;
        ui.status_item_hidden = hidden;
    }
    changed
}

/// The section as `choices` and `downloads` have it now; without downloads
/// every model counts as on disk and none as unused.
fn engine_view(choices: &EngineChoices, downloads: Option<&Downloads>) -> EnginesView {
    match downloads {
        Some(downloads) => choices.view(downloads),
        None => EnginesView::of(
            &choices.get(),
            &choices.fallbacks(),
            None,
            None,
            &|_| None,
            Vec::new(),
        ),
    }
}

/// A 34x34 rounded-square tinted icon tile for Lab cards.
fn icon_tile(p: Paint, ic: &'static Icon, scale_name: &'static str) -> El {
    let fill = rune_theme_opencode::scale(scale_name, p.dark, 3);
    let border = rune_theme_opencode::scale(scale_name, p.dark, 5);
    let fg = rune_theme_opencode::scale(scale_name, p.dark, 11);
    let tile = row()
        .w(34.0)
        .h(34.0)
        .radius(9.0)
        .fill(fill)
        .border(p.hair, border)
        .center()
        .shrink()
        .gradient(
            Color::WHITE.alpha(if p.dark { 0.05 } else { 0.55 }),
            Color::BLACK.alpha(if p.dark { 0.12 } else { 0.02 }),
        )
        .box_shadow(Shadow {
            x: 0.0,
            y: 1.0,
            blur: 0.0,
            spread: 0.0,
            color: Color::WHITE.alpha(if p.dark { 0.09 } else { 0.85 }),
            inset: true,
        })
        .box_shadow(Shadow {
            x: 0.0,
            y: 1.0,
            blur: 2.0,
            spread: 0.0,
            color: Color::BLACK.alpha(if p.dark { 0.25 } else { 0.05 }),
            inset: false,
        });
    tile.child(icon(ic, 17.0).color(fg).a11y_hidden())
}

/// A leading 16px rounded icon inside a fixed-width slot so every setting row
/// aligns cleanly on the left.
fn row_icon(p: Paint, ic: &'static Icon) -> El {
    row()
        .w(22.0)
        .h(22.0)
        .center()
        .shrink()
        .child(icon(ic, 16.0).color(p.muted()).a11y_hidden())
}

pub fn view(ui: &SettingsUi, cx: &mut Cx<SettingsUi>) -> El {
    let p = Paint::new(cx.system_dark(), cx.env().scale, cx.is_reduced_motion());
    let mut nav = col().key(keys::TABS).w_full().gap(3.0);
    let show_labs_context = ui.labs.recall() || ui.labs.ask();
    let show_labs_coach = ui.labs.coach();
    let show_labs_biometrics = ui.labs.biometrics();
    let active_tab = match ui.tab {
        Tab::LabsContext if !show_labs_context => Tab::Labs,
        Tab::LabsCoach if !show_labs_coach => Tab::Labs,
        Tab::LabsBiometrics if !show_labs_biometrics => Tab::Labs,
        other => other,
    };

    let sub_item = |tab: Tab, key: &'static str| {
        let active = tab == active_tab;
        let mut item = row()
            .key(key)
            .role("tab")
            .label(tab.name())
            .w_full()
            .h(30.0)
            .pl(28.0)
            .pr(10.0)
            .gap(8.0)
            .radius(p.k.radius.md)
            .center_y()
            .child(
                icon(tab.icon(), 14.0)
                    .color(if active { p.strong() } else { p.muted() })
                    .a11y_hidden(),
            )
            .child(
                text(tab.name())
                    .font(if active {
                        p.k.ty.small_medium
                    } else {
                        p.k.ty.small
                    })
                    .color(if active { p.strong() } else { p.muted() })
                    .truncate(),
            )
            .on_press(move |ui: &mut SettingsUi| {
                ui.tab = tab;
            })
            .pressable();
        if active {
            item = p.pill_depth(item.fill(p.card_fill()).border(p.hair, p.k.c.border_weak));
        } else {
            item = item.hover(p.k.c.hover);
        }
        item
    };

    for (index, tab) in Tab::ALL.iter().copied().enumerate() {
        let active = tab == active_tab;
        let mut item = row()
            .key(format!("{}/segment{index}", keys::TABS))
            .role("tab")
            .label(tab.name())
            .w_full()
            .h(34.0)
            .px(10.0)
            .gap(10.0)
            .radius(p.k.radius.md)
            .center_y()
            .child(
                icon(tab.icon(), 16.0)
                    .color(if active { p.strong() } else { p.muted() })
                    .a11y_hidden(),
            )
            .child(
                text(tab.name())
                    .font(if active { p.k.ty.ui_medium } else { p.k.ty.ui })
                    .color(if active { p.strong() } else { p.text() })
                    .truncate(),
            )
            .on_press(move |ui: &mut SettingsUi| {
                ui.tab = tab;
            })
            .pressable();
        if active {
            item = p.pill_depth(item.fill(p.card_fill()).border(p.hair, p.k.c.border_weak));
        } else {
            item = item.hover(p.k.c.hover);
        }
        nav = nav.child(item);
        if tab == Tab::Labs {
            if show_labs_context {
                nav = nav.child(sub_item(Tab::LabsContext, keys::TAB_LABS_CONTEXT));
            }
            if show_labs_coach {
                nav = nav.child(sub_item(Tab::LabsCoach, keys::TAB_LABS_COACH));
            }
            if show_labs_biometrics {
                nav = nav.child(sub_item(Tab::LabsBiometrics, keys::TAB_LABS_BIOMETRICS));
            }
        }
    }

    let sidebar = col()
        .w(SIDEBAR_W)
        .h_full()
        .shrink()
        .fill(p.k.c.bg_deep)
        .child(el().w_full().h(38.0).window_drag())
        .child(col().w_full().px(10.0).grow(1.0).child(nav))
        .child(
            row()
                .w_full()
                .px(14.0)
                .py(14.0)
                .gap(7.0)
                .center_y()
                .child(
                    icon(&app_icons::ATTUNE_MARK, 14.0)
                        .color(p.muted())
                        .a11y_hidden(),
                )
                .child(
                    text(format!("Attune {}", ui.version))
                        .font(p.k.ty.small)
                        .color(p.faint()),
                ),
        );

    let page = match active_tab {
        Tab::Models => models(ui, p),
        Tab::Terms => terms(ui, p),
        Tab::AlertRules => rules(ui, p),
        Tab::Labs => labs(ui, p),
        Tab::LabsContext => labs_context(ui, p),
        Tab::LabsCoach => labs_coach(ui, p),
        Tab::LabsBiometrics => labs_biometrics(ui, p),
        Tab::General => general(ui, p),
    };

    let header = row()
        .w_full()
        .h(52.0)
        .px(metrics::GUTTER)
        .pt(8.0)
        .center_y()
        .window_drag()
        .child(
            text(active_tab.name())
                .role("heading")
                .level(1)
                .font(rune::TextStyle {
                    size: 18.0,
                    ..p.k.ty.ui_medium
                })
                .color(p.strong()),
        );

    let right = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(p.canvas_fill())
        .child(header)
        .child(
            col()
                .key(format!(
                    "settings-{}",
                    ui.tab.name().to_lowercase().replace(' ', "-")
                ))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .px(metrics::GUTTER)
                .pt(4.0)
                .pb(metrics::GUTTER)
                .gap(20.0)
                .child(page),
        );

    let body = row()
        .key("settings")
        .w_full()
        .h_full()
        .fill(p.k.c.bg_base)
        .child(sidebar)
        .child(el().w(p.hair).h_full().fill(p.k.c.border_weak))
        .child(right);
    rune_kit::root(body, Vec::new())
}

/// A section's heading over its card, with `trailing` (a tag, a button)
/// at its end.
pub(crate) fn section(p: Paint, title: &str, trailing: Vec<El>, card: El) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .min_h(24.0)
                .center_y()
                .pl(4.0)
                .child(
                    text(title.to_string())
                        .role("heading")
                        .level(2)
                        .font(p.k.ty.small_medium)
                        .color(p.muted())
                        .grow(1.0),
                )
                .children(trailing),
        )
        .child(card)
}

/// A raised card of `rows` with a hairline between them and physical elevation.
pub(crate) fn card(p: Paint, rows: Vec<El>) -> El {
    let mut card = p.card_depth(
        col()
            .w_full()
            .radius(p.k.radius.lg)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak),
    );
    for (n, row_el) in rows.into_iter().enumerate() {
        if n > 0 {
            card = card.child(el().w_full().h(p.hair).fill(p.k.c.border_weak));
        }
        card = card.child(row_el);
    }
    card
}

/// One line of a card: its title, then what goes at its end.
pub(crate) fn line(p: Paint, title: &str, end: Vec<El>) -> El {
    row()
        .w_full()
        .min_h(46.0)
        .px(16.0)
        .py(6.0)
        .gap(12.0)
        .center_y()
        .child(
            text(title.to_string())
                .font(p.k.ty.ui_medium)
                .color(p.strong())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .children(end)
}

/// A small tag: "1.6 GB to download".
pub(crate) fn tag(p: Paint, label: String, key: String) -> El {
    row()
        .px(7.0)
        .py(2.0)
        .radius(p.k.radius.sm)
        .fill(p.k.c.layer_02)
        .child(text(label).key(key).font(p.k.ty.small).color(p.muted()))
}

/// A help button: `help` shows as it is hovered or focused.
pub(crate) fn help(p: Paint, help: &str, key: &str) -> El {
    IconButton::new(&icons::HELP)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label("Help")
        .help(help)
        .build(p.k)
        .pressable()
        .key(key)
}

/// The Models tab: read-only disclosure of the platform's active speech,
/// speaker and meeting-intelligence models with download status and Hugging
/// Face model-card links, plus cleanup for any unused downloads on disk.
fn models(ui: &SettingsUi, p: Paint) -> El {
    let mut page = col().w_full().gap(20.0);
    if let Some(view) = &ui.engine_view {
        page = page.child(
            section(p, "Speech and speakers", Vec::new(), speech(view, p)).key(keys::ENGINES),
        );
    }
    if let Some(view) = &ui.language_view {
        page = page.child(section(
            p,
            "Meeting intelligence",
            Vec::new(),
            card(p, language_models(view, p)),
        ));
    }
    if let Some(view) = ui.engine_view.as_ref().filter(|v| !v.unused.is_empty()) {
        page = page.child(section(
            p,
            "Unused downloads",
            Vec::new(),
            unused(ui, &view.unused, p),
        ));
    }
    page
}

/// The five disclosed speech & speaker rows, indexing `Role::ALL` (speakers
/// live and final use the same platform Automatic model, so they show once).
const DISCLOSED_ROLES: [(&str, usize); 5] = [
    ("English (live)", 0),
    ("English (final)", 1),
    ("Danish (live)", 2),
    ("Danish (final)", 3),
    ("Speakers", 4),
];

/// Speech and speakers: one disclosure row per active platform model.
fn speech(view: &EnginesView, p: Paint) -> El {
    let mut rows = Vec::new();
    for (display_idx, (title, role_idx)) in DISCLOSED_ROLES.iter().enumerate() {
        if let Some(role) = view.roles.get(*role_idx) {
            rows.push(role_disclosure_row(display_idx, title, role, p));
        }
    }
    card(p, rows)
}

/// A compact model-name link button opening the Hugging Face repository page.
fn model_card_link(p: Paint, model_name: &str, url: String, key: String) -> El {
    Button::new(format!("{model_name} ↗"))
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .help(format!(
            "Open {model_name} model card on Hugging Face ({url})"
        ))
        .on_press(move |_: &mut SettingsUi| crate::shell::open_url(&url))
        .build(p.k)
        .pressable()
        .key(key)
}

/// One compact read-only model row: leading icon, role on the left, clickable
/// model name in the middle, subtle download status on the right.
fn model_row(
    p: Paint,
    ic: &'static Icon,
    role_title: &str,
    model_name: &str,
    status: Option<(String, String)>,
    url: Option<String>,
    card_key: String,
) -> El {
    let model_el = match url {
        Some(url) => model_card_link(p, model_name, url, card_key),
        None => text(model_name.to_string())
            .font(p.k.ty.ui_medium)
            .color(p.strong())
            .truncate(),
    };
    let mut r = row()
        .w_full()
        .min_h(44.0)
        .px(16.0)
        .py(4.0)
        .gap(10.0)
        .center_y()
        .child(row_icon(p, ic))
        .child(
            text(role_title.to_string())
                .font(p.k.ty.small)
                .color(p.muted())
                .w(128.0)
                .shrink()
                .truncate(),
        )
        .child(row().grow(1.0).min_w(0.0).center_y().child(model_el));
    if let Some((label, key)) = status {
        r = r.child(
            text(label)
                .key(key)
                .font(p.k.ty.small)
                .color(p.muted())
                .shrink(),
        );
    }
    r
}

/// One speech/speaker disclosure row with optional download progress/error.
fn role_disclosure_row(index: usize, title: &str, view: &RoleView, p: Paint) -> El {
    let engine = view.current.engine.unwrap_or_else(|| view.role.automatic());
    let artifact = view.role.files(engine).into_iter().next();
    let model_name = artifact.map_or(engine.name(), |a| a.name);
    let url = artifact.map(|a| a.huggingface_url());
    let ic = if index == 4 {
        &app_icons::USERS
    } else {
        &app_icons::WAVEFORM
    };
    let status = if view.downloading.is_some() {
        Some((
            "Downloading".to_string(),
            format!("{}-status-{index}", keys::ENGINE),
        ))
    } else if let Some(bytes) = view.current.to_download {
        Some((
            format!("{} to download", engine_choice::size(bytes)),
            format!("{}-status-{index}", keys::ENGINE),
        ))
    } else {
        Some((
            "Downloaded".to_string(),
            format!("{}-status-{index}", keys::ENGINE),
        ))
    };
    let mut row_el = col()
        .key(format!("{}-{index}", keys::ENGINE))
        .w_full()
        .child(model_row(
            p,
            ic,
            title,
            model_name,
            status,
            url,
            format!("{}-card-{index}", keys::ENGINE),
        ));
    let mut notes = col().w_full().px(14.0).gap(4.0);
    let mut noted = false;
    if let Some(downloading) = &view.downloading {
        noted = true;
        let cancel = Some(
            IconButton::new(&icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Cancel")
                .help("Stop the download")
                .on_press(|ui: &mut SettingsUi| ui.cancel_download())
                .build(p.k)
                .pressable()
                .key(format!("{}-cancel-{index}", keys::ENGINE)),
        );
        notes = notes.child(match downloading.waiting_for {
            Some(waiting_for) => queued_row(
                p,
                downloading.name,
                waiting_for,
                format!("{}-queued-{index}", keys::ENGINE),
                cancel,
            ),
            None => {
                let percent = (downloading.fraction * 100.0).floor() as u32;
                progress(
                    p,
                    format!("Downloading {} · {percent}%", downloading.name),
                    downloading.fraction,
                    format!("{}-progress-{index}", keys::ENGINE),
                    cancel,
                )
            }
        });
    }
    if let Some(failed) = &view.failed {
        noted = true;
        notes = notes.child(
            text(failed.clone())
                .key(format!("{}-failed-{index}", keys::ENGINE))
                .font(p.k.ty.small)
                .color(p.k.c.danger.fg)
                .wrap(),
        );
    }
    if noted {
        row_el = row_el.child(notes.pb(10.0));
    }
    row_el
}

/// A queued download's line: model name, "Queued" label (reason in tooltip),
/// no progress bar, and optional Cancel.
fn queued_row(p: Paint, name: &str, waiting_for: &str, key: String, cancel: Option<El>) -> El {
    row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(
            text(name.to_string())
                .font(p.k.ty.small)
                .color(p.text())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text("Queued")
                .key(key)
                .font(p.k.ty.small)
                .color(p.muted())
                .help(format!("Waiting for {waiting_for}")),
        )
        .children(cancel)
        .transition(p.arrive_transition())
}

/// A download's line, its bar and, if given, its Cancel.
fn progress(p: Paint, label: String, fraction: f32, key: String, cancel: Option<El>) -> El {
    row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(
            text(label)
                .font(p.k.ty.small)
                .color(p.text())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            rune_kit::Progress::new(Some(fraction))
                .build(p.k)
                .key(key)
                .w(120.0)
                .shrink()
                .motion(if p.reduced {
                    Spring::NONE
                } else {
                    motion::PROGRESS
                }),
        )
        .children(cancel)
        .transition(p.arrive_transition())
}

/// Meeting intelligence models: H2O-Lightning-4B for live meetings and
/// Gemma 4 E4B for post-meeting outcomes & summaries, each with its download
/// status and Hugging Face model-card link.
fn language_models(view: &LanguageModelView, p: Paint) -> Vec<El> {
    let live = DecisionModel::LIVE;
    let live_status = if view
        .decision_fetching
        .as_ref()
        .is_some_and(Fetching::is_active)
    {
        "Downloading".to_string()
    } else if view.decision_installed {
        "Downloaded".to_string()
    } else if view.decision_fallback_installed {
        format!("Update · {}", engine_choice::size(live.download_bytes()))
    } else {
        format!("{} to download", engine_choice::size(live.download_bytes()))
    };
    let mut live_row = col().key(keys::LIVE_MODEL).w_full().child(model_row(
        p,
        &app_icons::BOLT,
        "Live meeting",
        live.display_name(),
        Some((live_status, format!("{}-status", keys::LIVE_MODEL))),
        Some(live.weights().huggingface_url()),
        format!("{}-card", keys::LIVE_MODEL),
    ));
    if let Some(fetching) = &view.decision_fetching {
        live_row = live_row.child(fetching_note(
            p,
            live.display_name(),
            fetching,
            keys::LIVE_MODEL,
        ));
    }

    let summary = BuiltInModel::Gemma4E4B;
    let summary_fetching = view
        .fetching
        .as_ref()
        .filter(|(m, _)| *m == summary)
        .map(|(_, f)| f);
    let summary_status = if summary_fetching.is_some_and(Fetching::is_active) {
        "Downloading".to_string()
    } else if view.installed.contains(&summary) {
        "Downloaded".to_string()
    } else {
        format!(
            "{} to download",
            engine_choice::size(summary.download_bytes())
        )
    };
    let mut summary_row = col().key(keys::LANGUAGE_MODEL).w_full().child(model_row(
        p,
        &app_icons::SPARKLES,
        "Post-meeting summary",
        summary.display_name(),
        Some((summary_status, format!("{}-status", keys::LANGUAGE_MODEL))),
        Some(summary.weights().huggingface_url()),
        format!("{}-card", keys::LANGUAGE_MODEL),
    ));
    if let Some(fetching) = summary_fetching {
        summary_row = summary_row.child(fetching_note(
            p,
            summary.display_name(),
            fetching,
            keys::LANGUAGE_MODEL,
        ));
    }

    vec![live_row, summary_row]
}

fn fetching_note(p: Paint, name: &str, fetching: &Fetching, prefix: &str) -> El {
    let note = match (&fetching.status, &fetching.failure) {
        (DownloadStatus::Downloading, _) => progress(
            p,
            format!(
                "Downloading {name} · {}%",
                (fetching.fraction() * 100.0).floor() as u32
            ),
            fetching.fraction(),
            format!("{prefix}-progress"),
            None,
        ),
        (DownloadStatus::Queued { waiting_for }, _) => {
            queued_row(p, name, waiting_for, format!("{prefix}-queued"), None)
        }
        (DownloadStatus::Idle, Some(reason)) => text(format!("{name} did not download: {reason}"))
            .key(format!("{prefix}-failed"))
            .font(p.k.ty.small)
            .color(p.k.c.danger.fg)
            .wrap(),
        (DownloadStatus::Idle, None) => {
            queued_row(p, name, "another model", format!("{prefix}-queued"), None)
        }
    };
    row().w_full().px(14.0).pb(10.0).child(note)
}

/// Downloaded models nothing uses: each with its size and Remove, which the
/// first press arms ("Remove 740 MB?") and the second carries out.
fn unused(ui: &SettingsUi, files: &[Artifact], p: Paint) -> El {
    let mut rows = Vec::new();
    for file in files {
        let file = *file;
        let size = engine_choice::size(file.bytes);
        let armed = ui.armed == Some(file.filename);
        let button = Button::new(if armed {
            format!("Remove {size}?")
        } else {
            format!("Remove · {size}")
        })
        .variant(if armed {
            ButtonVariant::Danger
        } else {
            ButtonVariant::GhostMuted
        })
        .control_size(ControlSize::Small)
        .help(format!(
            "Delete {} from this Mac, freeing {size}",
            file.name
        ))
        .on_press(move |ui: &mut SettingsUi| ui.remove(file))
        .build(p.k)
        .pressable()
        .key(format!("{}-{}", keys::REMOVE, file.filename));
        rows.push(line(p, file.name, vec![button]));
    }
    if let Some(reason) = &ui.remove_failed {
        rows.push(
            row().w_full().px(14.0).py(10.0).child(
                text(reason.clone())
                    .font(p.k.ty.small)
                    .color(p.k.c.danger.fg)
                    .wrap(),
            ),
        );
    }
    card(p, rows)
}

/// The Terms tab: the terms for every meeting, one per row, with Add term
/// and how many of the most there are.
fn terms(ui: &SettingsUi, p: Paint) -> El {
    let count = ui.term_editor.project().as_slice().len();
    let trailing = vec![
        help(
            p,
            "The speech engines listen for these names, products and jargon in \
             every meeting and spell them as written here. A project's own come \
             first; set them in the project.",
            "settings-terms-help",
        ),
        text(format!("{count} of {}", Terms::MAX_TERMS))
            .key(keys::TERM_COUNT)
            .font(p.k.ty.small)
            .color(p.muted()),
        Button::new("Add term")
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .icon(&icons::PLUS)
            .disabled(count >= Terms::MAX_TERMS)
            .help("Add a term")
            .on_press(|ui: &mut SettingsUi| ui.add_term())
            .build(p.k)
            .pressable()
            .key(keys::TERM_ADD),
    ];
    let body = if ui.term_editor.rows.is_empty() {
        card(
            p,
            vec![
                row().w_full().min_h(42.0).px(14.0).center_y().child(
                    text("No terms yet")
                        .key("settings-terms-empty")
                        .font(p.k.ty.ui)
                        .color(p.muted()),
                ),
            ],
        )
    } else {
        let rows = ui
            .term_editor
            .rows
            .iter()
            .enumerate()
            .map(|(n, term)| {
                let id = term.id;
                let label = if term.text.text.trim().is_empty() {
                    format!("Term {}", n + 1)
                } else {
                    term.text.text.trim().to_string()
                };
                let row_el = row()
                    .key(format!("{}-{n}", keys::TERM))
                    .w_full()
                    .min_h(42.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        TextInput::new(&term.text)
                            .label(format!("Term {}", n + 1))
                            .placeholder("Name, product or jargon")
                            .width(None)
                            .on_edit(move |ui: &mut SettingsUi| ui.term_editor.field(id))
                            .build(p.k)
                            .key(format!("{}-field-{n}", keys::TERM))
                            .grow(1.0)
                            .shrink(),
                    )
                    .child(
                        IconButton::new(&icons::MINUS)
                            .variant(IconButtonVariant::Ghost)
                            .label(format!("Remove {label}"))
                            .help("Remove this term")
                            .on_press(move |ui: &mut SettingsUi| ui.remove_term(id))
                            .build(p.k)
                            .pressable()
                            .key(format!("{}-remove-{n}", keys::TERM)),
                    );
                if ui.term_editor.added == Some(id) {
                    row_el.transition(p.arrive_transition())
                } else {
                    row_el
                }
            })
            .collect();
        card(p, rows)
    };
    section(p, "Every meeting", trailing, body)
}

/// The Alert rules tab: Add rule, and a card per rule.
fn rules(ui: &SettingsUi, p: Paint) -> El {
    let trailing = vec![
        help(
            p,
            "Every meeting runs the rules that are on, beside its type's own, and \
             tells you when a passage meets one. Fewer alerts asks the model to be \
             surer; More alerts lets it fire on less.",
            "settings-rules-help",
        ),
        Button::new("Add rule")
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .icon(&icons::PLUS)
            .help("Add an alert rule of your own")
            .on_press(|ui: &mut SettingsUi| ui.add_rule())
            .build(p.k)
            .pressable()
            .key(keys::RULE_ADD),
    ];
    let mut list = col().w_full().gap(10.0);
    if ui.editor.rows.is_empty() {
        list = list.child(card(
            p,
            vec![
                row().w_full().min_h(42.0).px(14.0).center_y().child(
                    text("No rules of your own yet")
                        .key("settings-rules-empty")
                        .font(p.k.ty.ui)
                        .color(p.muted()),
                ),
            ],
        ));
    }
    for (n, rule) in ui.editor.rows.iter().enumerate() {
        let card = rule_card(n, rule, p);
        list = list.child(if ui.editor.added == Some(rule.id) {
            card.transition(p.arrive_transition())
        } else {
            card
        });
    }
    section(p, "Your rules", trailing, list)
}

/// One rule: its name, switch and remove button; its condition; its level.
fn rule_card(n: usize, rule: &RuleRow, p: Paint) -> El {
    let id = rule.id;
    let names: Vec<&str> = Level::ALL.iter().map(|level| level.name()).collect();
    let selected = Level::ALL.iter().position(|level| *level == rule.level);
    let title = if rule.name.text.trim().is_empty() {
        format!("Rule {}", n + 1)
    } else {
        rule.name.text.trim().to_string()
    };
    col()
        .key(format!("{}-{n}", keys::RULE))
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .radius(p.k.radius.md)
        .fill(p.k.c.surface_raised_base)
        .border(p.hair, p.k.c.border_weak)
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    TextInput::new(&rule.name)
                        .label(format!("{title} name"))
                        .placeholder("Name")
                        .width(None)
                        .on_edit(move |ui: &mut SettingsUi| ui.editor.field(id, RuleField::Name))
                        .build(p.k)
                        .key(format!("{}-name-{n}", keys::RULE))
                        .grow(1.0)
                        .shrink(),
                )
                .child(
                    Switch::new(rule.on)
                        .label(format!("{title} on"))
                        .hide_label()
                        .control_size(ControlSize::Small)
                        .on_toggle(move |ui: &mut SettingsUi| ui.toggle_rule(id))
                        .build(p.k)
                        .key(format!("{}-on-{n}", keys::RULE)),
                )
                .child(
                    IconButton::new(&icons::MINUS)
                        .variant(IconButtonVariant::Ghost)
                        .label(format!("Remove {title}"))
                        .help("Remove this rule")
                        .on_press(move |ui: &mut SettingsUi| ui.remove_rule(id))
                        .build(p.k)
                        .pressable()
                        .key(format!("{}-remove-{n}", keys::RULE)),
                ),
        )
        .child(
            TextInput::new(&rule.when)
                .label(format!("{title} condition"))
                .placeholder("Alert me when… (someone mentions a competitor)")
                .width(None)
                .on_edit(move |ui: &mut SettingsUi| ui.editor.field(id, RuleField::When))
                .build(p.k)
                .key(format!("{}-when-{n}", keys::RULE)),
        )
        .child(
            TextInput::new(&rule.cue)
                .label(format!("{title} cue"))
                .placeholder("Optional cue or response to show when triggered…")
                .width(None)
                .on_edit(move |ui: &mut SettingsUi| ui.editor.field(id, RuleField::Cue))
                .build(p.k)
                .key(format!("{}-cue-{n}", keys::RULE)),
        )
        .child(
            SegmentedControl::new(&names, selected)
                .label(format!("{title} level"))
                .fit()
                .on_pick(move |ui: &mut SettingsUi, index, _| {
                    if let Some(&level) = Level::ALL.get(index) {
                        ui.set_level(id, level);
                    }
                })
                .build(p.k)
                .key(format!("{}-level-{n}", keys::RULE)),
        )
}

/// One switch row inside a General settings card, with a leading rounded icon.
fn switch_row(
    p: Paint,
    ic: &'static Icon,
    title: &'static str,
    on: bool,
    key: &'static str,
    help_text: Option<(&'static str, &'static str)>,
    on_toggle: impl Fn(&mut SettingsUi) + 'static,
) -> El {
    let mut r = row()
        .w_full()
        .min_h(46.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .child(row_icon(p, ic))
        .child(text(title).font(p.k.ty.ui_medium).color(p.strong()));
    if let Some((tip, help_key)) = help_text {
        r = r.child(help(p, tip, help_key));
    }
    r.child(el().grow(1.0)).child(
        Switch::new(on)
            .on_toggle(on_toggle)
            .build(p.k)
            .key(key)
            .label(title),
    )
}

/// Shortens a home-directory prefix to `~` for display.
fn display_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix("/Users/")
        && let Some((_, tail)) = rest.split_once('/')
    {
        return format!("~/{tail}");
    }
    text
}

/// The General tab: Recording, Transcript, Notifications, Storage, and Updates.
fn general(ui: &SettingsUi, p: Paint) -> El {
    let mut recording_rows = vec![
        switch_row(
            p,
            &app_icons::PHONE,
            "Offer to record when joining a call",
            ui.detect_calls.on(),
            keys::DETECT_CALLS,
            Some((
                "While Attune runs in the menu bar, it notices when Zoom, Teams, \
                 Meet or another call app uses your microphone and offers to record.",
                "settings-detect-calls-help",
            )),
            |ui: &mut SettingsUi| ui.detect_calls.set(!ui.detect_calls.on()),
        ),
        switch_row(
            p,
            &app_icons::MAP,
            "Enable Live Map by default",
            ui.next.get().live_map,
            keys::LIVE_MAP_DEFAULT,
            Some((
                "Track topics, open loops and agenda items while recording new meetings.",
                "settings-live-map-help",
            )),
            |ui: &mut SettingsUi| {
                let on = !ui.next.get().live_map;
                ui.next.update(|plan| plan.live_map = on);
            },
        ),
    ];
    if let Some(call_notice) = &ui.call_notice {
        let on = call_notice.enabled();
        let mut row_el = col().w_full().child(switch_row(
            p,
            &icons::OUTLINE_COPY,
            "Copy meeting notice when recording a call",
            on,
            keys::CALL_NOTICE,
            Some((
                "When a Call recording starts, Attune copies this notice to the \
                 clipboard and posts a notification reminding you to paste it in \
                 the meeting chat. The notice is still copied when notifications \
                 for Attune are off.",
                "settings-call-notice-help",
            )),
            |ui: &mut SettingsUi| {
                if let Some(call_notice) = &ui.call_notice {
                    call_notice.set_enabled(!call_notice.enabled());
                }
            },
        ));
        if on {
            row_el = row_el.child(
                row().w_full().pl(48.0).pr(16.0).pb(12.0).child(
                    TextInput::new(&ui.call_notice_text)
                        .label("Meeting notice")
                        .placeholder(crate::settings::DEFAULT_CALL_NOTICE)
                        .width(None)
                        .on_edit(|ui: &mut SettingsUi| &mut ui.call_notice_text)
                        .build(p.k)
                        .key(keys::CALL_NOTICE_TEXT),
                ),
            );
        }
        recording_rows.push(row_el);
    }
    if let Some(login) = &ui.launch_at_login {
        let on = login.is_enabled();
        recording_rows.push(switch_row(
            p,
            &app_icons::POWER,
            "Launch at login",
            on,
            keys::LAUNCH_AT_LOGIN,
            None,
            |ui: &mut SettingsUi| {
                if let Some(login) = &ui.launch_at_login {
                    let next = !login.is_enabled();
                    if let Err(error) = login.set(next) {
                        eprintln!("attune-app: could not update launch at login: {error}");
                    }
                }
            },
        ));
    }
    let recording = section(p, "Recording", Vec::new(), card(p, recording_rows));

    let transcript = section(
        p,
        "Transcript",
        Vec::new(),
        card(
            p,
            vec![
                switch_row(
                    p,
                    &app_icons::SPARKLES,
                    "Hide fillers and repeats",
                    ui.display.hide_fillers(),
                    keys::HIDE_FILLERS,
                    None,
                    |ui: &mut SettingsUi| ui.display.set_hide_fillers(!ui.display.hide_fillers()),
                ),
                switch_row(
                    p,
                    &app_icons::CLOCK,
                    "Show topic timeline",
                    ui.display.shows_timeline(),
                    keys::SHOW_TIMELINE,
                    None,
                    |ui: &mut SettingsUi| {
                        ui.display.set_shows_timeline(!ui.display.shows_timeline())
                    },
                ),
            ],
        ),
    );

    let notifications = section(
        p,
        "Notifications",
        Vec::new(),
        card(
            p,
            vec![
                switch_row(
                    p,
                    &app_icons::BELL,
                    "When a transcript or summary finishes",
                    ui.notifications.on(),
                    keys::NOTIFICATIONS,
                    None,
                    |ui: &mut SettingsUi| ui.notifications.set(!ui.notifications.on()),
                ),
                switch_row(
                    p,
                    &app_icons::BELL_RING,
                    "Live alerts while in the background",
                    ui.alert_notifications.on(),
                    keys::ALERT_NOTIFICATIONS,
                    None,
                    |ui: &mut SettingsUi| ui.alert_notifications.set(!ui.alert_notifications.on()),
                ),
            ],
        ),
    );

    let mut page = col().w_full().gap(16.0);
    if ui.status_item_hidden {
        page = page.child(
            p.card_depth(
                row()
                    .key(keys::MENU_BAR_HIDDEN)
                    .w_full()
                    .px(16.0)
                    .py(10.0)
                    .gap(10.0)
                    .center_y()
                    .radius(p.k.radius.lg)
                    .fill(p.card_fill())
                    .border(p.hair, p.k.c.border_weak)
                    .child(row_icon(p, &app_icons::ATTUNE_MARK))
                    .child(
                        text("Menu bar icon is hidden. Turn it on in System Settings › Menu Bar.")
                            .font(p.k.ty.small)
                            .color(p.text())
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    ),
            ),
        );
    }
    page = page.child(recording).child(transcript).child(notifications);

    if ui.types_window.is_some() {
        let types_row = row()
            .w_full()
            .min_h(46.0)
            .px(16.0)
            .py(6.0)
            .gap(12.0)
            .center_y()
            .child(row_icon(p, &app_icons::SLIDERS))
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(
                        text("Meeting types")
                            .font(p.k.ty.ui_medium)
                            .color(p.strong()),
                    )
                    .child(help(
                        p,
                        "Create and edit meeting types, default summary formats, and starter agendas.",
                        "settings-meeting-types-help",
                    )),
            )
            .child(
                Button::new("Edit…")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Small)
                    .help("Open the Meeting Types window")
                    .on_press(|ui: &mut SettingsUi| ui.show_meeting_types())
                    .build(p.k)
                    .pressable()
                    .key(keys::MEETING_TYPES),
            );
        page = page.child(section(
            p,
            "Templates",
            Vec::new(),
            card(p, vec![types_row]),
        ));
    }

    if let Some(dir) = &ui.meetings_dir {
        let path_to_open = dir.clone();
        let storage_row = row()
            .w_full()
            .min_h(48.0)
            .px(16.0)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .child(row_icon(p, &icons::FOLDER))
            .child(
                col()
                    .gap(2.0)
                    .grow(1.0)
                    .min_w(0.0)
                    .child(
                        text("Meetings folder")
                            .font(p.k.ty.ui_medium)
                            .color(p.strong()),
                    )
                    .child(
                        text(display_path(dir))
                            .key(keys::MEETINGS_DIR)
                            .font(p.k.ty.small)
                            .color(p.muted())
                            .truncate(),
                    ),
            )
            .child(
                Button::new("Reveal in Finder")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Small)
                    .help("Open the meetings folder in Finder")
                    .on_press(move |_: &mut SettingsUi| {
                        crate::shell::reveal_in_finder(&path_to_open);
                    })
                    .build(p.k)
                    .pressable()
                    .key(keys::REVEAL_MEETINGS),
            );
        page = page.child(section(
            p,
            "Storage",
            Vec::new(),
            card(p, vec![storage_row]),
        ));
    }

    page.child(updates(ui, p))
}

/// One elevated Lab card in the 2-column grid:
/// a tinted 34x34 rounded-square icon tile, title, help button, and switch.
#[allow(clippy::too_many_arguments)]
fn lab_card(
    p: Paint,
    ic: &'static Icon,
    scale_name: &'static str,
    title: &'static str,
    on: bool,
    key: &'static str,
    help_text: &'static str,
    help_key: &'static str,
    on_toggle: impl Fn(&mut SettingsUi) + 'static,
) -> El {
    let header = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(icon_tile(p, ic, scale_name))
        .child(el().grow(1.0))
        .child(help(p, help_text, help_key))
        .child(
            Switch::new(on)
                .on_toggle(on_toggle)
                .build(p.k)
                .key(key)
                .label(title),
        );
    p.card_depth(
        col()
            .grow(1.0)
            .min_w(0.0)
            .min_h(92.0)
            .px(14.0)
            .py(14.0)
            .gap(12.0)
            .radius(p.k.radius.lg)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak)
            .child(header)
            .child(text(title).font(p.k.ty.ui_medium).color(p.strong()).wrap()),
    )
}

/// The Labs tab: experimental live intelligence features in a 2-column card
/// grid, plus local context folders for Recall.
fn labs(ui: &SettingsUi, p: Paint) -> El {
    let row_one = row()
        .w_full()
        .gap(12.0)
        .child(lab_card(
            p,
            &app_icons::HISTORY,
            "cobalt",
            "Recall from past meetings",
            ui.labs.recall(),
            keys::LABS_RECALL,
            "When a question about a past decision comes up during a live \
             meeting, Attune searches your saved meetings and context folder \
             and surfaces relevant excerpts.",
            "settings-labs-recall-help",
            |ui: &mut SettingsUi| ui.labs.set_recall(!ui.labs.recall()),
        ))
        .child(lab_card(
            p,
            &app_icons::PULSE,
            "lilac",
            "Participant sentiment",
            ui.labs.sentiment(),
            keys::LABS_SENTIMENT,
            "Shows each speaker's live stance (aligned, hesitant, concerned) \
             on the speaker beam during a meeting.",
            "settings-labs-sentiment-help",
            |ui: &mut SettingsUi| ui.labs.set_sentiment(!ui.labs.sentiment()),
        ));

    let row_two = row()
        .w_full()
        .gap(12.0)
        .child(lab_card(
            p,
            &app_icons::SCALE,
            "amber",
            "Talk-balance nudge",
            ui.labs.talk_balance(),
            keys::LABS_TALK_BALANCE,
            "Shows a quiet cue on the speaker beam when one person has held \
             more than 65% of talk time over three minutes.",
            "settings-labs-talk-balance-help",
            |ui: &mut SettingsUi| ui.labs.set_talk_balance(!ui.labs.talk_balance()),
        ))
        .child(lab_card(
            p,
            &app_icons::USER_CHECK,
            "mint",
            "Automatic speaker naming",
            ui.labs.speaker_names(),
            keys::LABS_SPEAKER_NAMES,
            "Notices names spoken in introductions or greetings during a live \
             meeting and offers one-click speaker renames on the beam.",
            "settings-labs-speaker-names-help",
            |ui: &mut SettingsUi| ui.labs.set_speaker_names(!ui.labs.speaker_names()),
        ));

    let row_three = row()
        .w_full()
        .gap(12.0)
        .child(lab_card(
            p,
            &app_icons::PERSON,
            "cobalt",
            "Live You coach",
            ui.labs.coach(),
            keys::LABS_COACH,
            "Private live delivery cues on calls (pace, monologue, fillers, \
             overlaps, unanswered questions, dateless commitments) and a private \
             post-meeting scorecard.",
            "settings-labs-coach-help",
            |ui: &mut SettingsUi| ui.labs.set_coach(!ui.labs.coach()),
        ))
        .child(lab_card(
            p,
            &icons::MAGNIFYING_GLASS,
            "lilac",
            "Ask meetings",
            ui.labs.ask(),
            keys::LABS_ASK,
            "Multi-turn local Q&A over a saved meeting or project with clickable \
             timestamp citations.",
            "settings-labs-ask-help",
            |ui: &mut SettingsUi| ui.labs.set_ask(!ui.labs.ask()),
        ));

    let row_four = row()
        .w_full()
        .gap(12.0)
        .child(lab_card(
            p,
            &app_icons::HEART,
            "amber",
            "Biometrics (BLE)",
            ui.labs.biometrics(),
            keys::LABS_BIOMETRICS,
            "Connect a local Bluetooth heart rate sensor (Garmin, Whoop, COROS, \
             Suunto strap, Fitbit Charge 6+, or Apple/Pixel Watch broadcaster) \
             for live stress cues and private post-meeting heart rate spikes.",
            "settings-labs-biometrics-help",
            |ui: &mut SettingsUi| {
                let next = !ui.labs.biometrics();
                ui.labs.set_biometrics(next);
                ui.ble.set_enabled(next, ui.labs.biometrics_device());
            },
        ))
        .child(col().grow(1.0).min_w(0.0).px(14.0));

    let experimental = section(
        p,
        "Experimental",
        Vec::new(),
        col()
            .w_full()
            .gap(12.0)
            .child(row_one)
            .child(row_two)
            .child(row_three)
            .child(row_four),
    );

    let hint = (!ui.recording && ui.labs.should_show_coach_name_hint()).then(|| {
        p.card_depth(
            row()
                .key(keys::LABS_COACH_NAME_HINT)
                .w_full()
                .px(14.0)
                .py(10.0)
                .gap(10.0)
                .center_y()
                .radius(p.k.radius.lg)
                .fill(p.card_fill())
                .border(p.hair, p.k.c.border_weak)
                .child(row_icon(p, &app_icons::PERSON))
                .child(
                    text("Set your name so You coach recognizes questions aimed at you.")
                        .font(p.k.ty.small)
                        .color(p.text())
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    Button::new("Set name")
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut SettingsUi| ui.tab = Tab::LabsCoach)
                        .build(p.k)
                        .pressable()
                        .key(keys::LABS_COACH_NAME_HINT_OPEN),
                )
                .child(
                    IconButton::new(&icons::CLOSE)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("Dismiss")
                        .help("Dismiss this hint")
                        .on_press(|ui: &mut SettingsUi| ui.labs.dismiss_coach_name_hint())
                        .build(p.k)
                        .pressable()
                        .key(keys::LABS_COACH_NAME_HINT_DISMISS),
                ),
        )
    });

    col().w_full().gap(20.0).child(experimental).children(hint)
}

/// Labs › Context folders: local Markdown/text folders searched by Recall and
/// Ask meetings.
fn labs_context(ui: &SettingsUi, p: Paint) -> El {
    let folders = ui.labs.context_folders();
    let trailing = vec![
        help(
            p,
            "Local folders of Markdown or text notes searched alongside past \
             meetings by Recall and Ask meetings.",
            "settings-labs-context-help",
        ),
        Button::new("Add folder…")
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .icon(&icons::PLUS)
            .help("Add a local folder of Markdown or text notes")
            .on_press(|ui: &mut SettingsUi| {
                #[cfg(target_os = "macos")]
                if let Some(picked) = rfd::FileDialog::new().pick_folder() {
                    ui.labs.add_context_folder(picked);
                }
                #[cfg(not(target_os = "macos"))]
                let _ = ui;
            })
            .build(p.k)
            .pressable()
            .key(keys::LABS_CONTEXT_ADD),
    ];
    let body = if folders.is_empty() {
        card(
            p,
            vec![
                row()
                    .w_full()
                    .min_h(46.0)
                    .px(16.0)
                    .gap(10.0)
                    .center_y()
                    .child(row_icon(p, &icons::FOLDER))
                    .child(
                        text("No folders added")
                            .key("settings-labs-context-empty")
                            .font(p.k.ty.ui)
                            .color(p.muted()),
                    ),
            ],
        )
    } else {
        let rows = folders
            .iter()
            .enumerate()
            .map(|(n, dir)| {
                let shown = display_path(dir);
                row()
                    .key(format!("{}-{n}", keys::LABS_CONTEXT_FOLDER))
                    .w_full()
                    .min_h(46.0)
                    .px(16.0)
                    .gap(10.0)
                    .center_y()
                    .child(row_icon(p, &icons::FOLDER))
                    .child(
                        text(shown.clone())
                            .font(p.k.ty.ui)
                            .color(p.strong())
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        IconButton::new(&icons::MINUS)
                            .variant(IconButtonVariant::Ghost)
                            .label(format!("Remove {shown}"))
                            .help("Stop searching this folder")
                            .on_press(move |ui: &mut SettingsUi| ui.labs.remove_context_folder(n))
                            .build(p.k)
                            .pressable()
                            .key(format!("{}-{n}", keys::LABS_CONTEXT_REMOVE)),
                    )
            })
            .collect();
        card(p, rows)
    };
    col()
        .w_full()
        .gap(20.0)
        .child(section(p, "Folders", trailing, body))
}

/// Labs › You coach: per-cue toggles, thresholds, and mini-window visibility.
fn labs_coach(ui: &SettingsUi, p: Paint) -> El {
    let cfg = ui.labs.coach_config();
    let profile = section(
        p,
        "You",
        Vec::new(),
        card(
            p,
            vec![
                row()
                    .w_full()
                    .min_h(46.0)
                    .px(16.0)
                    .gap(10.0)
                    .center_y()
                    .child(text("Your name").font(p.k.ty.ui).color(p.strong()))
                    .child(help(
                        p,
                        "Optional. Lets the live coach recognize questions addressed to you by name.",
                        "settings-coach-user-name-help",
                    ))
                    .child(el().grow(1.0))
                    .child(
                        TextInput::new(&ui.user_name)
                            .label("Your name")
                            .placeholder("Optional")
                            .width(Some(220.0))
                            .on_edit(|ui: &mut SettingsUi| &mut ui.user_name)
                            .build(p.k)
                            .key(keys::LABS_COACH_USER_NAME),
                    ),
            ],
        ),
    );
    let cue_row = |label: &'static str,
                   on: bool,
                   key: &'static str,
                   tip: &'static str,
                   toggle: fn(&mut attune_core::coach::CoachConfig)| {
        row()
            .w_full()
            .min_h(46.0)
            .px(16.0)
            .gap(10.0)
            .center_y()
            .child(
                text(label)
                    .font(p.k.ty.ui)
                    .color(p.strong())
                    .grow(1.0)
                    .help(tip),
            )
            .child(
                Switch::new(on)
                    .label(label)
                    .on_toggle(move |ui: &mut SettingsUi| ui.labs.update_coach_config(toggle))
                    .build(p.k)
                    .pressable()
                    .key(key),
            )
    };
    let cues = section(
        p,
        "Live cues",
        Vec::new(),
        card(
            p,
            vec![
                cue_row(
                    "Monologue streak",
                    cfg.monologue,
                    "settings-coach-monologue",
                    "Cue when you speak continuously past the monologue threshold.",
                    |c| c.monologue = !c.monologue,
                ),
                cue_row(
                    "Speaking pace",
                    cfg.pace,
                    "settings-coach-pace",
                    "Cue when your rolling 30 s pace exceeds the fast-pace threshold.",
                    |c| c.pace = !c.pace,
                ),
                cue_row(
                    "Filler words",
                    cfg.fillers,
                    "settings-coach-fillers",
                    "Cue when filler words spike over 5 per minute.",
                    |c| c.fillers = !c.fillers,
                ),
                cue_row(
                    "Overlaps",
                    cfg.overlaps,
                    "settings-coach-overlaps",
                    "Cue when you start speaking over others twice within a minute.",
                    |c| c.overlaps = !c.overlaps,
                ),
                cue_row(
                    "Unanswered questions",
                    cfg.unanswered_ask,
                    "settings-coach-ask",
                    "Cue when someone asks you a direct question you have not answered yet.",
                    |c| c.unanswered_ask = !c.unanswered_ask,
                ),
                cue_row(
                    "Dateless commitments",
                    cfg.dateless_commitment,
                    "settings-coach-commitment",
                    "Cue when you commit to an action without mentioning a timeframe.",
                    |c| c.dateless_commitment = !c.dateless_commitment,
                ),
                cue_row(
                    "Heart rate spike",
                    cfg.stress_spike,
                    "settings-coach-stress-spike",
                    "Cue when your connected heart rate sensor rises +12 bpm above your meeting baseline for 10 seconds.",
                    |c| c.stress_spike = !c.stress_spike,
                ),
            ],
        ),
    );

    type CoachChoice = (
        &'static str,
        bool,
        &'static str,
        fn(&mut attune_core::coach::CoachConfig),
    );
    let choice_row = |label: &'static str, options: &[CoachChoice]| {
        let mut pills = row().gap(6.0).center_y();
        for &(text_label, active, key, apply) in options {
            pills = pills.child(
                Button::new(text_label)
                    .variant(if active {
                        ButtonVariant::Neutral
                    } else {
                        ButtonVariant::GhostMuted
                    })
                    .control_size(ControlSize::Small)
                    .on_press(move |ui: &mut SettingsUi| ui.labs.update_coach_config(apply))
                    .build(p.k)
                    .pressable()
                    .key(key),
            );
        }
        row()
            .w_full()
            .min_h(46.0)
            .px(16.0)
            .gap(10.0)
            .center_y()
            .child(text(label).font(p.k.ty.ui).color(p.strong()).grow(1.0))
            .child(pills)
    };

    let thresholds = section(
        p,
        "Thresholds",
        Vec::new(),
        card(
            p,
            vec![
                choice_row(
                    "Fast pace",
                    &[
                        (
                            "170 wpm",
                            cfg.pace_wpm == 170,
                            "settings-coach-pace-170",
                            |c| {
                                c.pace_wpm = 170;
                            },
                        ),
                        (
                            "185 wpm",
                            cfg.pace_wpm == 185,
                            "settings-coach-pace-185",
                            |c| {
                                c.pace_wpm = 185;
                            },
                        ),
                        (
                            "200 wpm",
                            cfg.pace_wpm == 200,
                            "settings-coach-pace-200",
                            |c| {
                                c.pace_wpm = 200;
                            },
                        ),
                    ],
                ),
                choice_row(
                    "Monologue",
                    &[
                        (
                            "2 min",
                            cfg.monologue_mins == 2,
                            "settings-coach-mono-2",
                            |c| {
                                c.monologue_mins = 2;
                            },
                        ),
                        (
                            "3 min",
                            cfg.monologue_mins == 3,
                            "settings-coach-mono-3",
                            |c| {
                                c.monologue_mins = 3;
                            },
                        ),
                        (
                            "5 min",
                            cfg.monologue_mins == 5,
                            "settings-coach-mono-5",
                            |c| {
                                c.monologue_mins = 5;
                            },
                        ),
                    ],
                ),
                choice_row(
                    "Cooldown",
                    &[
                        (
                            "2 min",
                            cfg.cooldown_mins == 2,
                            "settings-coach-cool-2",
                            |c| {
                                c.cooldown_mins = 2;
                            },
                        ),
                        (
                            "3 min",
                            cfg.cooldown_mins == 3,
                            "settings-coach-cool-3",
                            |c| {
                                c.cooldown_mins = 3;
                            },
                        ),
                        (
                            "5 min",
                            cfg.cooldown_mins == 5,
                            "settings-coach-cool-5",
                            |c| {
                                c.cooldown_mins = 5;
                            },
                        ),
                    ],
                ),
            ],
        ),
    );

    let display = section(
        p,
        "Display",
        Vec::new(),
        card(
            p,
            vec![
                cue_row(
                    "Show cues in mini window",
                    cfg.mini_window,
                    "settings-coach-mini",
                    "Also show the active live coaching pill in the floating mini window.",
                    |c| c.mini_window = !c.mini_window,
                ),
                cue_row(
                    "Enable in room mode",
                    cfg.room_mode,
                    "settings-coach-room-mode",
                    "Also coach in mic-only room meetings when a speaker is named \"You\".",
                    |c| c.room_mode = !c.room_mode,
                ),
            ],
        ),
    );

    col()
        .w_full()
        .gap(20.0)
        .child(profile)
        .child(cues)
        .child(thresholds)
        .child(display)
}

/// Labs › Biometrics: local Bluetooth LE Heart Rate (`0x180D`) pairing and
/// live readout.
fn labs_biometrics(ui: &SettingsUi, p: Paint) -> El {
    use crate::biometrics::BluetoothState;

    let snap = &ui.ble_snapshot;
    let ready = snap.state == BluetoothState::Ready;
    let scanning = snap.scanning;
    let connected = snap.connected_id.is_some();

    let status_text = if let Some(name) = &snap.connected_name {
        match (snap.live_bpm, snap.live_rmssd_ms) {
            (Some(bpm), Some(hrv)) => format!("{name} · {bpm} bpm · HRV {hrv:.0} ms"),
            (Some(bpm), None) => format!("{name} · {bpm} bpm"),
            (None, _) => format!("{name} · Waiting for signal…"),
        }
    } else if snap.connecting_id.is_some() {
        "Connecting…".to_string()
    } else {
        snap.state.label().to_string()
    };

    let mut status_row = row()
        .w_full()
        .min_h(46.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .child(row_icon(p, &app_icons::HEART))
        .child(
            text(status_text)
                .key("settings-biometrics-status")
                .font(p.k.ty.ui_medium)
                .color(if connected { p.strong() } else { p.text() })
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

    if connected {
        status_row = status_row.child(
            Button::new("Disconnect")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut SettingsUi| ui.ble.disconnect())
                .build(p.k)
                .pressable()
                .key("settings-biometrics-disconnect"),
        );
    }

    status_row = status_row.child(
        Button::new(if scanning { "Stop scan" } else { "Scan" })
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .disabled(!ready && !scanning)
            .help("Scan for nearby Bluetooth LE heart rate sensors (0x180D)")
            .on_press(move |ui: &mut SettingsUi| {
                if scanning {
                    ui.ble.stop_scan();
                } else {
                    ui.ble.start_scan();
                }
            })
            .build(p.k)
            .pressable()
            .key("settings-biometrics-scan"),
    );

    let mut status_rows = vec![status_row];
    if let Some(err) = &snap.error {
        status_rows.push(
            row().w_full().px(16.0).py(8.0).child(
                text(err.clone())
                    .font(p.k.ty.small)
                    .color(p.k.c.danger.fg)
                    .wrap(),
            ),
        );
    }
    if let Some((_pref_id, pref_name)) = ui.labs.biometrics_device() {
        status_rows.push(
            row()
                .w_full()
                .min_h(44.0)
                .px(16.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(format!("Auto-connect: {pref_name}"))
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    Button::new("Forget")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut SettingsUi| {
                            ui.labs.set_biometrics_device(None);
                            ui.ble.disconnect();
                        })
                        .build(p.k)
                        .pressable()
                        .key("settings-biometrics-forget"),
                ),
        );
    }

    let sensor_section = section(
        p,
        "Sensor",
        vec![help(
            p,
            "Standard Bluetooth LE Heart Rate (0x180D): Garmin, Whoop, COROS, \
             Suunto straps, Fitbit Charge 6+, and Apple Watch or Pixel Watch \
             heart-rate broadcaster apps. Stays 100% local on this Mac.",
            "settings-biometrics-help",
        )],
        card(p, status_rows),
    );

    let devices_body = if snap.devices.is_empty() {
        card(
            p,
            vec![
                row()
                    .w_full()
                    .min_h(46.0)
                    .px(16.0)
                    .gap(10.0)
                    .center_y()
                    .child(
                        text(if scanning {
                            "Scanning for nearby heart rate sensors…"
                        } else {
                            "No sensors found"
                        })
                        .key("settings-biometrics-empty")
                        .font(p.k.ty.ui)
                        .color(p.muted()),
                    ),
            ],
        )
    } else {
        let rows = snap
            .devices
            .iter()
            .enumerate()
            .map(|(n, dev)| {
                let is_connected = snap.connected_id.as_deref() == Some(dev.id.as_str());
                let is_connecting = snap.connecting_id.as_deref() == Some(dev.id.as_str());
                let id_for_connect = dev.id.clone();
                let name_for_connect = dev.name.clone();
                row()
                    .key(format!("settings-biometrics-device-{n}"))
                    .w_full()
                    .min_h(46.0)
                    .px(16.0)
                    .gap(10.0)
                    .center_y()
                    .child(row_icon(p, &app_icons::HEART))
                    .child(
                        text(dev.name.clone())
                            .font(p.k.ty.ui)
                            .color(p.strong())
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(format!("{} dBm", dev.rssi))
                            .font(p.k.ty.small)
                            .color(p.muted())
                            .shrink(),
                    )
                    .child(
                        Button::new(if is_connected {
                            "Connected"
                        } else if is_connecting {
                            "Connecting…"
                        } else {
                            "Connect"
                        })
                        .variant(if is_connected {
                            ButtonVariant::GhostMuted
                        } else {
                            ButtonVariant::Neutral
                        })
                        .control_size(ControlSize::Small)
                        .disabled(is_connected || is_connecting)
                        .on_press(move |ui: &mut SettingsUi| {
                            ui.labs.set_biometrics_device(Some((
                                id_for_connect.clone(),
                                name_for_connect.clone(),
                            )));
                            ui.ble.connect(&id_for_connect);
                        })
                        .build(p.k)
                        .pressable()
                        .key(format!("settings-biometrics-connect-{n}")),
                    )
            })
            .collect();
        card(p, rows)
    };

    let nearby = section(p, "Nearby sensors", Vec::new(), devices_body);
    col().w_full().gap(20.0).child(sensor_section).child(nearby)
}

/// Check for updates automatically, Check Now, and Install Update and Restart
/// / What's New when a release is available; this version alone in a build
/// without a releases feed.
fn updates(ui: &SettingsUi, p: Paint) -> El {
    let Some(on) = ui.check_for_updates else {
        return card(
            p,
            vec![line(p, &format!("Attune {}", ui.version), Vec::new())],
        );
    };
    let report = ui.update.report(&ui.version);
    let checking = matches!(ui.update.asked, Some(crate::updates::Asked::Checking));
    let working = matches!(ui.update.install, crate::updates::Install::Working(_));
    let title = "Check for updates automatically";
    let switch = row()
        .w_full()
        .min_h(46.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .child(row_icon(p, &icons::OUTLINE_ROTATE_CLOCKWISE))
        .child(text(title).font(p.k.ty.ui_medium).color(p.strong()))
        .child(help(
            p,
            "Once a day, Attune asks GitHub for its newest release and offers it \
             here and in the menu bar. The request carries no meeting data.",
            "settings-updates-help",
        ))
        .child(el().grow(1.0))
        .child(
            Switch::new(on)
                .on_toggle(|ui: &mut SettingsUi| ui.toggle_updates())
                .build(p.k)
                .key(keys::UPDATES)
                .label(title),
        );
    let status_text = match &ui.update.install {
        crate::updates::Install::Working(step) => step.clone(),
        _ => report.unwrap_or_else(|| match &ui.update.available {
            Some(release) => format!("{release} is available."),
            None => format!("Attune {}", ui.version),
        }),
    };
    let status = row()
        .w_full()
        .min_h(46.0)
        .px(16.0)
        .py(6.0)
        .gap(16.0)
        .center_y()
        .child(
            text(status_text)
                .key(keys::UPDATE_STATUS)
                .font(p.k.ty.ui)
                .color(p.text())
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Button::new("Check Now")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(checking || working)
                .help("Ask GitHub for the newest release now")
                .on_press(|ui: &mut SettingsUi| ui.check_now())
                .build(p.k)
                .pressable()
                .key(keys::CHECK_NOW),
        );
    let mut rows = vec![switch, status];
    if let Some(release) = &ui.update.available {
        let can_install = matches!(ui.update.install, crate::updates::Install::Idle)
            && release.disk_image.is_some();
        let page_url = release.page.clone();
        let mut actions = row().w_full().gap(8.0).center_y();
        if can_install {
            actions = actions.child(
                Button::new("Install Update and Restart")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .disabled(ui.recording)
                    .help(if ui.recording {
                        crate::updates::MEETING_ACTIVE
                    } else {
                        "Download, verify and install the update, then restart Attune"
                    })
                    .on_press(|ui: &mut SettingsUi| ui.install_update())
                    .build(p.k)
                    .pressable()
                    .key(keys::INSTALL_UPDATE),
            );
        }
        actions = actions.child(
            Button::new("What's New")
                .variant(if can_install {
                    ButtonVariant::Ghost
                } else {
                    ButtonVariant::Neutral
                })
                .control_size(ControlSize::Small)
                .help("Open the release notes on GitHub")
                .on_press(move |_: &mut SettingsUi| crate::shell::open_url(&page_url))
                .build(p.k)
                .pressable()
                .key(keys::WHATS_NEW),
        );
        let mut update_row = col().w_full().px(16.0).py(10.0).gap(8.0);
        if let crate::updates::Install::Failed(reason) = &ui.update.install {
            update_row = update_row.child(
                text(format!("Not installed: {reason}"))
                    .key(keys::UPDATE_FAILED)
                    .font(p.k.ty.small)
                    .color(p.k.c.danger.fg)
                    .wrap(),
            );
        }
        rows.push(update_row.child(actions));
    }
    section(p, "Updates", Vec::new(), card(p, rows))
}
