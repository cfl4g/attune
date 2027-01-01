//! The side panel beside the transcript: a tab bar of icons with counts
//! over one tab, the same tabs for the live meeting and a saved one:
//! Outcomes (how many), Loops (how many are still open), Map, Summary,
//! Alerts (how many) and Notes (how many). The selected tab shows its name
//! in place of its icon, as the names do not all fit.
//!
//! - **Outcomes** and **Summary** ([`outcomes`]): written after a meeting,
//!   from its final transcript; on any saved meeting the person can have
//!   them written again (Generate summary). Live, they say they come after,
//!   under the action items the meeting before in its project left open.
//! - **Loops**: the questions
//!   nobody has answered, the items parked for later and the disagreements,
//!   unresolved first, then those a later passage closed with how; once
//!   someone moves to wrap up while loops are open, a banner says how many.
//!   A saved meeting keeps the loops still open when it ended.
//! - **Map**: live, the agenda, each item open, discussed or done, flagged
//!   when it is
//!   not done near the end; then a card per topic in the order they came up
//!   ([`topics::cards`]), live or as the saved meeting keeps them.
//! - **Alerts**: each moment a passage met one of the meeting's alert
//!   rules, named by its rule with the condition under it, its time
//!   jumping there.
//! - **Notes**: a field to type a note (⌘N focuses it), live while the
//!   meeting runs and on a saved meeting; then the notes, newest first,
//!   each with its time, which jumps there, or "After the meeting" for one
//!   added later. Each row's menu rewrites the note in place or deletes it
//!   ([`crate::notes`]).
//!
//! The live tabs read the Live Map the `attune-live-map` thread publishes
//! (`attune_agents::LiveMapper`). When the built-in language model is not
//! downloaded the panel offers it; when it cannot run, or a request
//! failed, the panel says why. The transcript never waits on any of it.
//! The tab bar is drawn as rune-kit's segmented control, whose
//! segments hold text only, with an icon and a count in each segment.

use std::sync::Arc;

use attune_agents::live_map::view::{self, AgendaState};
use attune_agents::live_map::{LoopEdit, LoopKind, LoopStatus, OpenLoop};
use attune_agents::meeting::{AgendaItem, MeetingSetup};
use attune_agents::{
    AlertSnapshot, Alerts, Ask, AskCitation, AskScope, AskSnapshot, Coach, CoachSnapshot,
    DecisionModel, LiveMapper, MapSnapshot, NameSuggestion, Recall, RecallItem, RecallSnapshot,
    RecallSource, Sentiment, SentimentSnapshot, SpeakerNames, SpeakerNamesSnapshot, SpeakerStance,
    Synthesis, SynthesisWaiting,
};
use attune_core::alerts::Alert;
use attune_core::meeting::SavedMeeting;
use attune_core::notes::Note;
use attune_core::outcomes::{LeftOpen, Progress as Outcomes};
use attune_core::speakers::with_names;
use attune_core::time::StreamTime;
use attune_core::topics::{ClosedLoop, MapDetails};
use attune_core::transcript::{PassageId, SpeakerId};
use rune::{Color, Cursor, El, Icon, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, MenuItem,
    Placement, Progress, TextInput,
};
use rune_theme_opencode::icons;

use super::outcomes::{self, Pane};
use super::{Menu, MenuMotion, Page, Ui, keys, topics};
use crate::models::{DownloadStatus, Fetching};
use crate::style::{Paint, Pressable, metrics, motion, row_time};

/// The panel's tabs, in the tab bar's order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tab {
    Outcomes,
    /// The live meeting's first tab.
    #[default]
    Loops,
    Map,
    /// A saved meeting's first tab.
    Summary,
    Alerts,
    /// Labs: multi-turn local Q&A over a saved meeting.
    Ask,
    Notes,
}

impl Tab {
    pub const ALL: [Tab; 7] = [
        Tab::Outcomes,
        Tab::Loops,
        Tab::Map,
        Tab::Summary,
        Tab::Alerts,
        Tab::Ask,
        Tab::Notes,
    ];

    /// Tabs shown during a live meeting (no empty post-meeting placeholders).
    pub const LIVE: [Tab; 4] = [Tab::Loops, Tab::Map, Tab::Alerts, Tab::Notes];

    /// Tabs shown on a saved meeting (no separate Loops tab; unresolved items
    /// live under Follow-up).
    pub const SAVED: [Tab; 5] = [
        Tab::Summary,
        Tab::Outcomes,
        Tab::Map,
        Tab::Alerts,
        Tab::Notes,
    ];

    /// Tabs shown on a saved meeting when Labs › Ask meetings is enabled.
    pub const SAVED_WITH_ASK: [Tab; 6] = [
        Tab::Summary,
        Tab::Outcomes,
        Tab::Map,
        Tab::Alerts,
        Tab::Ask,
        Tab::Notes,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Outcomes => "Follow-up",
            Tab::Loops => "Open",
            Tab::Map => "Map",
            Tab::Summary => "Summary",
            Tab::Alerts => "Alerts",
            Tab::Ask => "Ask",
            Tab::Notes => "Notes",
        }
    }

    /// Its segment's key: `tab-outcomes`, `tab-loops`, ...
    pub fn key(self) -> &'static str {
        match self {
            Tab::Outcomes => "tab-outcomes",
            Tab::Loops => "tab-loops",
            Tab::Map => "tab-map",
            Tab::Summary => "tab-summary",
            Tab::Alerts => "tab-alerts",
            Tab::Ask => "tab-ask",
            Tab::Notes => "tab-notes",
        }
    }

    /// The tab's symbol, from the theme where it has one.
    fn icon(self) -> &'static Icon {
        match self {
            Tab::Outcomes => &icons::CHECKLIST,
            Tab::Loops => &crate::icons::LOOPS,
            Tab::Map => &crate::icons::MAP,
            Tab::Summary => &icons::FILE_DOCUMENT,
            Tab::Alerts => &icons::OUTLINE_EYE,
            Tab::Ask => &icons::MAGNIFYING_GLASS,
            Tab::Notes => &icons::PENCIL_LINE,
        }
    }
}

/// The Live Map as the window holds it.
#[derive(Default)]
pub(super) struct Intelligence {
    mapper: Option<LiveMapper>,
    /// Why the map cannot run on this computer at all.
    unavailable: Option<String>,
    pub(super) map: Arc<MapSnapshot>,
    /// The live meeting's tab, and a saved meeting's.
    pub(super) tab: Tab,
    pub(super) saved_tab: Tab,
    /// The decision model's download as last shown, while the model is missing.
    fetching: Option<Fetching>,
    /// Whether a verified fallback decision model (v2) is installed while the
    /// current release (v3.2) is offered as an update.
    decision_update: bool,
    /// Writes saved meetings' outcomes; Try again asks it again.
    pub(super) synthesis: Option<Synthesis>,
    /// Meetings currently waiting in the synthesis queue for a type switch.
    pub(super) synthesis_waiting: Arc<SynthesisWaiting>,
    /// Matches each meeting's alert rules while it records.
    alerts: Option<Alerts>,
    pub(super) alert_snapshot: Arc<AlertSnapshot>,
    /// Labs: recalls excerpts from past meetings during a live meeting.
    recall: Option<Recall>,
    pub(super) recall_snapshot: Arc<RecallSnapshot>,
    /// Labs: tracks per-speaker sentiment/stance during a live meeting.
    sentiment: Option<Sentiment>,
    pub(super) sentiment_snapshot: Arc<SentimentSnapshot>,
    /// Labs: suggests speaker names from spoken mentions during a live meeting.
    speaker_names: Option<SpeakerNames>,
    pub(super) speaker_names_snapshot: Arc<SpeakerNamesSnapshot>,
    /// Labs: private live You coach.
    coach: Option<Coach>,
    pub(super) coach_snapshot: Arc<CoachSnapshot>,
    /// Labs: multi-turn local Q&A over a saved meeting or project.
    ask: Option<Ask>,
    pub(super) ask_snapshot: Arc<AskSnapshot>,
}

impl Intelligence {
    pub(super) fn mapper(&self) -> Option<&LiveMapper> {
        self.mapper.as_ref()
    }

    pub(super) fn alerts(&self) -> Option<&Alerts> {
        self.alerts.as_ref()
    }

    pub(super) fn recall(&self) -> Option<&Recall> {
        self.recall.as_ref()
    }

    pub(super) fn sentiment(&self) -> Option<&Sentiment> {
        self.sentiment.as_ref()
    }

    pub(super) fn speaker_names(&self) -> Option<&SpeakerNames> {
        self.speaker_names.as_ref()
    }

    pub(super) fn coach(&self) -> Option<&Coach> {
        self.coach.as_ref()
    }

    pub(super) fn ask(&self) -> Option<&Ask> {
        self.ask.as_ref()
    }
}

impl Ui {
    /// Shows the Live Map `mapper` keeps, and gives it the setup of each
    /// meeting the person starts.
    pub fn with_live_map(mut self, mapper: LiveMapper) -> Self {
        self.intelligence.map = mapper.publisher().latest();
        self.intelligence.mapper = Some(mapper);
        self.push_setup_now();
        self
    }

    /// Shows the alerts `alerts` raises under their passages, and gives it
    /// the setup of each meeting the person starts.
    pub fn with_alerts(mut self, alerts: Alerts) -> Self {
        self.intelligence.alert_snapshot = alerts.publisher().latest();
        self.intelligence.alerts = Some(alerts);
        self.push_setup_now();
        self
    }

    /// Shows `snapshot` as the alerts' next publication, for scenes and
    /// tests without their thread.
    pub fn show_alerts(&mut self, mut snapshot: AlertSnapshot) {
        snapshot.revision = self.intelligence.alert_snapshot.revision + 1;
        self.take_alerts(Arc::new(snapshot));
    }

    /// The live meeting's alerts: none before one starts and after New
    /// meeting.
    pub fn live_alerts(&self) -> &[attune_core::alerts::Alert] {
        let alerts = &*self.intelligence.alert_snapshot;
        if self.snapshot.meeting.is_some() && alerts.meeting == self.snapshot.meeting {
            &alerts.alerts
        } else {
            &[]
        }
    }

    /// Shows Labs › Recall excerpts from past meetings during live meetings.
    pub fn with_recall(mut self, recall: Recall) -> Self {
        self.intelligence.recall_snapshot = recall.publisher().latest();
        self.intelligence.recall = Some(recall);
        self
    }

    /// Shows Labs › Participant sentiment stances on the speaker beam.
    pub fn with_sentiment(mut self, sentiment: Sentiment) -> Self {
        self.intelligence.sentiment_snapshot = sentiment.publisher().latest();
        self.beam.set_sentiment(
            self.intelligence.sentiment_snapshot.stances.clone(),
            self.intelligence.sentiment_snapshot.roles.clone(),
        );
        self.intelligence.sentiment = Some(sentiment);
        self
    }

    /// Shows `snapshot` as Recall's next publication, for scenes and tests.
    pub fn show_recall(&mut self, mut snapshot: RecallSnapshot) {
        snapshot.revision = self.intelligence.recall_snapshot.revision + 1;
        self.intelligence.recall_snapshot = Arc::new(snapshot);
    }

    /// Shows `snapshot` as Sentiment's next publication, for scenes and tests.
    pub fn show_sentiment(&mut self, mut snapshot: SentimentSnapshot) {
        snapshot.revision = self.intelligence.sentiment_snapshot.revision + 1;
        self.beam
            .set_sentiment(snapshot.stances.clone(), snapshot.roles.clone());
        self.intelligence.sentiment_snapshot = Arc::new(snapshot);
    }

    /// Recalled excerpts for the active live meeting.
    pub fn live_recall(&self) -> &[RecallItem] {
        let recall = &*self.intelligence.recall_snapshot;
        if self.snapshot.meeting.is_some() && recall.meeting == self.snapshot.meeting {
            &recall.items
        } else {
            &[]
        }
    }

    /// Shows Labs › Automatic speaker naming suggestions on the speaker beam.
    pub fn with_speaker_names(mut self, names: SpeakerNames) -> Self {
        self.intelligence.speaker_names_snapshot = names.publisher().latest();
        self.intelligence.speaker_names = Some(names);
        self
    }

    /// Shows `snapshot` as SpeakerNames' next publication, for scenes and tests,
    /// and auto-applies eligible speaker names.
    pub fn show_speaker_names(&mut self, mut snapshot: SpeakerNamesSnapshot) {
        snapshot.revision = self.intelligence.speaker_names_snapshot.revision + 1;
        self.intelligence.speaker_names_snapshot = Arc::new(snapshot);
        self.apply_live_speaker_names();
    }

    /// Shows Labs › Live You coach cues on the speaker beam.
    pub fn with_coach(mut self, coach: Coach) -> Self {
        self.intelligence.coach_snapshot = coach.publisher().latest();
        self.intelligence.coach = Some(coach);
        self
    }

    /// Shows `snapshot` as Coach's next publication, for scenes and tests.
    pub fn show_coach(&mut self, mut snapshot: CoachSnapshot) {
        snapshot.revision = self.intelligence.coach_snapshot.revision + 1;
        self.intelligence.coach_snapshot = Arc::new(snapshot);
    }

    /// Active live coaching cue for the current meeting, if enabled and not dismissed.
    pub fn live_coach_cue(&self) -> Option<&attune_core::coach::CoachCue> {
        let meeting = self.snapshot.meeting?;
        if self.labs.coach()
            && self.labs.coach_config().stress_spike
            && let Some((m, cue)) = &self.live_stress_cue
            && *m == meeting
            && self.coach_dismissed != Some((meeting, cue.kind))
        {
            return Some(cue);
        }
        let snap = &*self.intelligence.coach_snapshot;
        if snap.meeting != Some(meeting) {
            return None;
        }
        let cue = snap.cue.as_ref()?;
        if self.coach_dismissed == Some((meeting, cue.kind)) {
            return None;
        }
        Some(cue)
    }

    /// Connects Labs › Ask multi-turn local Q&A.
    pub fn with_ask(mut self, ask: Ask) -> Self {
        self.intelligence.ask_snapshot = ask.publisher().latest();
        self.intelligence.ask = Some(ask);
        self
    }

    /// Shows `snapshot` as Ask's next publication, for scenes and tests.
    pub fn show_ask(&mut self, mut snapshot: AskSnapshot) {
        snapshot.revision = self.intelligence.ask_snapshot.revision + 1;
        self.intelligence.ask_snapshot = Arc::new(snapshot);
    }

    /// Latest Ask Q&A snapshot.
    pub fn ask_snapshot(&self) -> &AskSnapshot {
        &self.intelligence.ask_snapshot
    }

    /// Submits the typed Ask question in `scope` and clears the input box.
    pub(super) fn submit_ask(&mut self, scope: AskScope) {
        let question = self.ask_input.text.trim().to_string();
        if question.is_empty() {
            return;
        }
        self.ask_input = rune::TextEdit::new("");
        if let Some(ask) = self.intelligence.ask() {
            ask.ask(scope, question);
        }
    }

    /// Clears the Ask thread for `scope`.
    pub(super) fn clear_ask(&mut self, scope: Option<AskScope>) {
        if let Some(ask) = self.intelligence.ask() {
            ask.clear(scope);
        } else {
            self.show_ask(AskSnapshot {
                revision: 0,
                scope,
                turns: Vec::new(),
                busy: false,
            });
        }
    }

    /// Automatically applies detected speaker names to the active live meeting
    /// without overwriting manually named or manually edited speakers.
    pub(super) fn apply_live_speaker_names(&mut self) {
        let Some(meeting) = self.snapshot.meeting else {
            return;
        };
        if !matches!(
            self.snapshot.phase,
            attune_core::session::Phase::Preparing
                | attune_core::session::Phase::Recording
                | attune_core::session::Phase::Paused
                | attune_core::session::Phase::Stopping
        ) {
            return;
        }
        let suggestions = self.live_name_suggestions().to_vec();
        for s in suggestions {
            if s.speaker == SpeakerId::YOU {
                continue;
            }
            if self.manual_speaker_edits.contains(&(meeting, s.speaker)) {
                continue;
            }
            // Skip if manually named (has a name with no auto confidence).
            if self.snapshot.speaker_names.contains_key(&s.speaker)
                && !self
                    .snapshot
                    .speaker_name_confidence
                    .contains_key(&s.speaker)
            {
                continue;
            }
            // Skip if already auto-named with >= this confidence.
            if self
                .snapshot
                .speaker_name_confidence
                .get(&s.speaker)
                .is_some_and(|&c| c >= s.confidence)
            {
                continue;
            }
            if !self
                .applied_auto_names
                .insert((meeting, s.speaker, s.name.clone(), s.confidence))
            {
                continue;
            }
            self.send(attune_core::session::Command::Speakers(
                attune_core::store::SpeakerEdit::AutoRename {
                    speaker: s.speaker,
                    name: s.name,
                    confidence: s.confidence,
                },
            ));
        }
    }

    /// Pending speaker name suggestions for the active live meeting.
    pub fn live_name_suggestions(&self) -> &[NameSuggestion] {
        let names = &*self.intelligence.speaker_names_snapshot;
        if self.snapshot.meeting.is_some() && names.meeting == self.snapshot.meeting {
            &names.suggestions
        } else {
            &[]
        }
    }

    /// Detected stance for `speaker` in the active live meeting, if any.
    pub fn live_stance(&self, speaker: SpeakerId) -> Option<&SpeakerStance> {
        let sentiment = &*self.intelligence.sentiment_snapshot;
        if self.snapshot.meeting.is_some() && sentiment.meeting == self.snapshot.meeting {
            sentiment.stances.get(&speaker)
        } else {
            None
        }
    }

    /// The Live Map cannot run here: the panel says `reason`.
    pub fn without_live_map(mut self, reason: String) -> Self {
        self.intelligence.unavailable = Some(reason);
        self
    }

    /// Shows `snapshot` as the Live Map's next publication, for scenes and
    /// tests without its thread.
    pub fn show_map(&mut self, mut snapshot: MapSnapshot) {
        snapshot.revision = self.intelligence.map.revision + 1;
        self.intelligence.map = Arc::new(snapshot);
        self.update_topics();
    }

    /// Shows the language model's download as `fetching`, for scenes.
    pub fn show_model_download(&mut self, fetching: Option<Fetching>) {
        self.intelligence.fetching = fetching;
        self.intelligence.decision_update = false;
    }

    /// Shows `fetching` as an optional update over an already-installed
    /// fallback decision model, for scenes and tests.
    pub fn show_model_update(&mut self, fetching: Option<Fetching>) {
        self.intelligence.decision_update = fetching.is_some();
        self.intelligence.fetching = fetching;
    }

    /// The Live Map as last published.
    pub fn map(&self) -> &MapSnapshot {
        &self.intelligence.map
    }

    pub fn panel_tab(&self) -> Tab {
        self.intelligence.tab
    }

    pub fn show_tab(&mut self, tab: Tab) {
        self.intelligence.tab = tab;
    }

    pub fn saved_tab(&self) -> Tab {
        self.intelligence.saved_tab
    }

    pub fn show_saved_tab(&mut self, tab: Tab) {
        self.intelligence.saved_tab = tab;
    }

    /// Shows `tab` on the page on screen.
    pub(super) fn pick_tab(&mut self, tab: Tab) {
        if matches!(self.page, Page::Meeting(_)) {
            self.intelligence.saved_tab = tab;
        } else {
            self.intelligence.tab = tab;
        }
    }

    /// Takes the Live Map's latest publication and the model's download.
    /// True when the view must run again.
    pub(super) fn refresh_map(&mut self) -> bool {
        self.push_setup();
        let mut changed = false;
        if let Some(latest) = self
            .intelligence
            .mapper
            .as_ref()
            .map(|m| m.publisher().latest())
            .filter(|l| l.revision != self.intelligence.map.revision)
        {
            self.intelligence.map = latest;
            self.update_topics();
            changed = true;
        }
        if let Some(latest) = self
            .intelligence
            .alerts
            .as_ref()
            .map(|a| a.publisher().latest())
            .filter(|l| l.revision != self.intelligence.alert_snapshot.revision)
        {
            self.take_alerts(latest);
            changed = true;
        }
        if let Some(latest) = self
            .intelligence
            .recall
            .as_ref()
            .map(|r| r.publisher().latest())
            .filter(|l| l.revision != self.intelligence.recall_snapshot.revision)
        {
            self.intelligence.recall_snapshot = latest;
            changed = true;
        }
        if let Some(latest) = self
            .intelligence
            .sentiment
            .as_ref()
            .map(|s| s.publisher().latest())
            .filter(|l| l.revision != self.intelligence.sentiment_snapshot.revision)
        {
            let (stances, roles) =
                if self.snapshot.meeting.is_some() && latest.meeting == self.snapshot.meeting {
                    (latest.stances.clone(), latest.roles.clone())
                } else {
                    (Default::default(), Default::default())
                };
            self.beam.set_sentiment(stances, roles);
            self.intelligence.sentiment_snapshot = latest;
            changed = true;
        }
        if let Some(latest) = self
            .intelligence
            .speaker_names
            .as_ref()
            .map(|n| n.publisher().latest())
            .filter(|l| l.revision != self.intelligence.speaker_names_snapshot.revision)
        {
            self.intelligence.speaker_names_snapshot = latest;
            self.apply_live_speaker_names();
            changed = true;
        }
        if let Some(latest) = self
            .intelligence
            .coach
            .as_ref()
            .map(|c| c.publisher().latest())
            .filter(|l| l.revision != self.intelligence.coach_snapshot.revision)
        {
            self.intelligence.coach_snapshot = latest;
            changed = true;
        }
        if let Some(latest) = self
            .intelligence
            .ask
            .as_ref()
            .map(|a| a.publisher().latest())
            .filter(|l| l.revision != self.intelligence.ask_snapshot.revision)
        {
            self.intelligence.ask_snapshot = latest;
            changed = true;
        }
        let fetching = self.model_fetching();
        let update = fetching.is_some() && self.model_has_fallback();
        if self.downloads.is_some()
            && (fetching != self.intelligence.fetching
                || update != self.intelligence.decision_update)
        {
            self.intelligence.fetching = fetching;
            self.intelligence.decision_update = update;
            changed = true;
        }
        changed
    }

    /// How far the live decision model has come while it is not installed.
    fn model_fetching(&self) -> Option<Fetching> {
        self.intelligence.mapper.as_ref()?;
        self.downloads
            .as_ref()?
            .fetching(&[DecisionModel::H2OLightning4B.weights()])
    }

    /// Whether a verified fallback decision model is installed on disk.
    fn model_has_fallback(&self) -> bool {
        let Some(downloads) = &self.downloads else {
            return false;
        };
        DecisionModel::H2OLightning4B
            .fallback_weights()
            .is_some_and(|fallback| downloads.is_installed(&fallback))
    }

    fn download_model(&mut self) {
        if let Some(downloads) = &self.downloads {
            downloads.fetch(&[DecisionModel::H2OLightning4B.weights()]);
            self.refresh_map();
            self.refresh_download();
        }
    }

    /// Sends the person's `edit` of the shown map's loop at `index` to the
    /// Live Map, and shows the map it publishes with it.
    fn edit_loop(&mut self, index: usize, edit: LoopEdit) {
        self.menu = None;
        let target = self
            .shown_map()
            .and_then(|map| Some((map.meeting?, map.map.loops.get(index)?.id.clone())));
        if let (Some(mapper), Some((meeting, id))) = (self.intelligence.mapper(), target) {
            mapper.edit_loop(meeting, &id, edit);
            self.refresh_map();
        }
    }

    /// Marks `seen`, an action item the meeting before left open, done in
    /// `meeting`, on the library's thread.
    fn mark_carried_done(&mut self, meeting: &SavedMeeting, seen: attune_core::outcomes::Outcome) {
        if let Some(library) = &self.library {
            library.edit_outcome(
                meeting,
                seen,
                attune_core::outcomes::OutcomeEdit::Done(true),
            );
        }
    }

    /// Opens the menu of the live loop at `index`, for scenes.
    pub(crate) fn open_loop_menu(&mut self, index: usize) {
        self.menu = Some(Menu::Loop(index));
    }

    /// The map of the meeting on screen; empty before one starts and after
    /// New meeting.
    pub(super) fn shown_map(&self) -> Option<&MapSnapshot> {
        let map = &*self.intelligence.map;
        (self.snapshot.meeting.is_some() && map.meeting == self.snapshot.meeting).then_some(map)
    }

    /// Model text about the live meeting with each speaker's name, as the
    /// transcript shows it, in place of its reference.
    fn live_named(&self, text: &str) -> String {
        with_names(text, |speaker| self.snapshot.speaker_name(Some(speaker)))
    }

    /// The voice of a live passage.
    fn speaker_of(&self, passage: PassageId) -> Option<SpeakerId> {
        self.snapshot
            .passages
            .iter()
            .find(|p| p.id == passage)
            .and_then(|p| p.speaker)
    }

    fn start_of(&self, passage: PassageId) -> Option<f64> {
        self.snapshot
            .passages
            .iter()
            .find(|p| p.id == passage)
            .map(|p| p.start.as_secs_f64())
    }
}

/// The tabs whose strip button carries a badge of what is new since the
/// tab last showed: outcomes, loops
/// still open, alerts.
const BADGED: [Tab; 3] = [Tab::Outcomes, Tab::Loops, Tab::Alerts];

impl Ui {
    /// Each tab's count, by [`Tab::ALL`], for the meeting on screen: the
    /// outcomes shown, the loops still open, the alerts and the notes.
    pub(super) fn tab_counts(&self) -> [Option<usize>; Tab::ALL.len()] {
        if matches!(self.page, Page::Meeting(_)) {
            let Some(meeting) = self.meeting().and_then(|m| m.saved()) else {
                return [None; Tab::ALL.len()];
            };
            let outcomes = match &meeting.progress {
                Some(Outcomes::Written(written)) => Some(written.shown().count()),
                _ => None,
            };
            return [
                outcomes,
                Some(meeting.brief.open_loops.len()),
                None,
                None,
                Some(meeting.alerts.len()),
                None,
                Some(meeting.notes.len()),
            ];
        }
        let unresolved = self
            .shown_map()
            .map_or(0, |m| m.map.unresolved_loops().count());
        [
            None,
            Some(unresolved),
            None,
            None,
            Some(self.live_alerts().len()),
            None,
            Some(self.live_notes().len()),
        ]
    }

    /// The meeting on screen, which the strip's badges are counted for.
    fn badge_meeting(&self) -> Option<attune_core::transcript::MeetingId> {
        match self.page {
            Page::Meeting(id) => Some(id),
            Page::Live => self.snapshot.meeting,
            Page::Search | Page::Actions => None,
        }
    }

    /// While the panel shows, its tab's count is seen. From `poll`.
    pub(super) fn see_tab(&mut self) {
        if !self.side_panel || matches!(self.page, Page::Search | Page::Actions) {
            return;
        }
        let tab = if matches!(self.page, Page::Meeting(_)) {
            self.intelligence.saved_tab
        } else {
            self.intelligence.tab
        };
        let index = Tab::ALL.iter().position(|t| *t == tab).unwrap_or_default();
        let count = self.tab_counts()[index].unwrap_or(0);
        self.seen.insert((self.badge_meeting(), tab), count);
    }

    /// What is new on `tab` since it last showed: its count, less what was
    /// seen of it then.
    pub fn badge(&self, tab: Tab) -> usize {
        if !BADGED.contains(&tab) {
            return 0;
        }
        let index = Tab::ALL.iter().position(|t| *t == tab).unwrap_or_default();
        let count = self.tab_counts()[index].unwrap_or(0);
        let seen = self
            .seen
            .get(&(self.badge_meeting(), tab))
            .copied()
            .unwrap_or(0);
        count.saturating_sub(seen)
    }

    /// Opens the side panel on `tab`.
    fn open_panel_on(&mut self, tab: Tab) {
        self.side_panel = true;
        self.pick_tab(tab);
    }
}

/// The side panel closed: a 44 point column with
/// a button per tab, Notes after a rule, each opening the panel on its
/// tab; a badge on Outcomes, Loops and Alerts counts what is new since the
/// tab last showed.
pub(super) fn strip(ui: &Ui, p: Paint) -> El {
    let c = &p.k.c;
    let button = |tab: Tab| {
        let badge = ui.badge(tab);
        let color = match tab {
            Tab::Outcomes => c.success.icon,
            Tab::Loops => c.warning.icon,
            _ => c.info.icon,
        };
        let label = if badge > 0 {
            format!("{}, {badge} new", tab.title())
        } else {
            tab.title().to_string()
        };
        let mut button = el()
            .key(format!("strip-{}", tab.key()))
            .role("button")
            .label(label)
            .help(tab.title())
            .focusable(true)
            .size(32.0, 32.0)
            .center()
            .radius(7.0)
            .hover(c.hover)
            .press(c.pressed)
            .on_press(move |ui: &mut Ui, tx: &mut Tx| {
                tx.motion(motion::PANEL);
                ui.open_panel_on(tab);
            })
            .pressable()
            .child(
                icon(tab.icon(), 15.0)
                    .color(c.text_muted)
                    .group_color(c.text_base)
                    .a11y_hidden(),
            );
        if badge > 0 {
            let key = format!("strip-{}-badge", tab.key());
            button = button.child(
                row()
                    .absolute(17.0, 3.0)
                    .min_w(13.0)
                    .h(13.0)
                    .px(3.0)
                    .center()
                    .a11y_hidden()
                    .child(super::pop(p, &key, badge, 6.5, color))
                    .child(
                        super::rolling(&key, badge.to_string(), badge)
                            .font(p.tabular(rune::TextStyle {
                                size: 9.0,
                                line_height: 13.0,
                                ..p.k.ty.text_xsmall_medium
                            }))
                            .color(c.white)
                            .build(p.k)
                            .key(key),
                    ),
            );
        }
        button
    };
    let mut strip = col()
        .key(keys::PANEL_STRIP)
        .role("toolbar")
        .label("Side panel")
        .w(metrics::STRIP_W)
        .h_full()
        .pt(10.0)
        .gap(4.0)
        .items_center()
        .fill(c.layer_01);
    let visible: &[Tab] = if matches!(ui.page, Page::Meeting(_)) {
        if ui.labs.ask() {
            &Tab::SAVED_WITH_ASK
        } else {
            &Tab::SAVED
        }
    } else {
        &Tab::LIVE
    };
    for &tab in visible.iter().filter(|t| **t != Tab::Notes) {
        strip = strip.child(button(tab));
    }
    strip
        .child(
            el().w(20.0)
                .h(p.hair)
                .my(4.0)
                .fill(c.border_weak)
                .a11y_hidden(),
        )
        .child(button(Tab::Notes))
}

/// The side panel; its menus go in `layer`.
pub(super) fn side_panel(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    if matches!(ui.page, Page::Meeting(_)) {
        return saved_panel(ui, p, layer);
    }
    let map = ui.shown_map();
    let tab = if Tab::LIVE.contains(&ui.intelligence.tab) {
        ui.intelligence.tab
    } else {
        Tab::Loops
    };
    let alerts = ui.live_alerts();
    let notes = ui.live_notes();
    let bar = tab_bar(p, &Tab::LIVE, tab, ui.tab_counts(), ui.marks.get().tab);
    let body = panel_body().children(availability(ui, p, map));
    let content = tab_content(p, tab);
    let content = match tab {
        Tab::Loops => content
            .children(recalled_items(ui, p))
            .children(carried_over(ui, p, layer))
            .children(live_tab(ui, p, map, layer)),
        Tab::Map => content.children(map_tab(ui, p, map)),
        Tab::Alerts => content.children(alerts_tab(
            p,
            alerts,
            |s| ui.snapshot.speaker_name(Some(s)),
            &ui.snapshot.passages,
        )),
        Tab::Notes => content.children(notes_tab(ui, p, &notes, layer)),
        Tab::Outcomes | Tab::Summary | Tab::Ask => content,
    };
    let body = body.child(content);
    let updating = map.is_some_and(|m| m.updating);
    let typing = tab == Tab::Notes && ui.notes_meeting().is_some();
    let header = col()
        .w_full()
        .gap(4.0)
        .child(bar)
        .children(typing.then(|| note_field(ui, p)))
        .children(updating.then(|| {
            text("Updating…")
                .key(keys::PANEL_UPDATING)
                .font(p.k.ty.small)
                .color(p.faint())
        }));
    // Under the Map's cards once the person has scrolled the meeting's
    // topic away: Follow the Meeting.
    let follow = (tab == Tab::Map)
        .then(|| topics::follow_button(ui, p))
        .flatten()
        .map(|button| row().w_full().py(8.0).center().child(button));
    panel(ui, p, header, body).children(follow)
}

/// Labs: excerpts recalled from past meetings during the current call.
fn recalled_items(ui: &Ui, p: Paint) -> Option<El> {
    let items = ui.live_recall();
    if items.is_empty() {
        return None;
    }
    let mut cards = col().key("recall-list").w_full().gap(6.0);
    for (n, item) in items.iter().enumerate().rev() {
        let source = item.source.clone();
        let title = item.source_title.clone();
        let header = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                text(format!("From \u{201C}{title}\u{201D}"))
                    .key(format!("recall-source-{n}"))
                    .font(p.k.ty.small_medium)
                    .color(p.muted())
                    .grow(1.0)
                    .shrink()
                    .truncate(),
            )
            .child(
                Button::new("Open")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .help(format!("Open \u{201C}{title}\u{201D}"))
                    .on_press(move |ui: &mut Ui| match &source {
                        RecallSource::Meeting(id) => ui.open_meeting(*id, None),
                        RecallSource::File(path) => crate::shell::reveal_in_finder(path),
                    })
                    .build(p.k)
                    .pressable()
                    .key(format!("recall-open-{n}")),
            );
        cards = cards.child(
            p.card_subtle(
                col()
                    .key(format!("recall-{n}"))
                    .w_full()
                    .px(11.0)
                    .py(9.0)
                    .gap(4.0)
                    .radius(p.k.radius.md)
                    .fill(p.card_fill())
                    .border(p.hair, p.k.c.border_weak)
                    .child(header)
                    .child(
                        text(item.excerpt.clone())
                            .key(format!("recall-excerpt-{n}"))
                            .font(p.k.ty.ui)
                            .color(p.strong())
                            .wrap(),
                    ),
            ),
        );
    }
    Some(cards)
}

/// Over the live meeting's outcomes, the action items the meeting before
/// it in its project left open, each with its done box: marking one done
/// saves it in that meeting, where
/// it stays; its menu's Edit… shows its fields (`outcomes::form`), whose
/// changes are saved there too. Worked out as the tab shows, from the
/// library as published.
fn carried_over(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> Option<El> {
    let carried = ui.catalog.carried_over(ui.snapshot.meeting?)?;
    let before = carried.meeting.id;
    let title = carried.meeting.display_title().to_string();
    let header = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            text(format!("From \u{201C}{title}\u{201D}"))
                .key("carried-over-from")
                .help(
                    "Open action items from the last meeting in this project. \
                     They stay in that meeting.",
                )
                .font(p.k.ty.small_medium)
                .color(p.muted())
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .child(
            Button::new("Open")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help(format!("Open \u{201C}{title}\u{201D}"))
                .on_press(move |ui: &mut Ui| ui.open_meeting(before, None))
                .build(p.k)
                .pressable()
                .key(keys::CARRIED_OVER_OPEN),
        );
    let mut card = p.card_subtle(
        col()
            .key(keys::CARRIED_OVER)
            .w_full()
            .px(11.0)
            .py(9.0)
            .gap(6.0)
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak)
            .child(header),
    );
    for (n, item) in carried.items.iter().enumerate() {
        let editing = ui.outcome_form.as_ref().is_some_and(|form| {
            form.card == outcomes::Card::Carried(n) && form.meeting_id() == before
        });
        if editing {
            card = card.child(outcomes::form(ui, p, layer).key(format!("carried-{n}")));
            continue;
        }
        let meeting = carried.meeting.clone();
        let seen = item.clone();
        let tracked_id = carried.tracked_ids.get(n).copied().flatten();
        let named = |text: &str| with_names(text, |s| carried.meeting.speaker_name(Some(s)));
        let (edit_meeting, edit_seen) = (carried.meeting.clone(), item.clone());
        let menu = KitMenu::new(format!("carried-menu-{n}"))
            .gutter(4.0)
            .min_width(160.0)
            .open(ui.menu == Some(Menu::Carried(n)))
            .on_close(|ui: &mut Ui| ui.menu = None)
            .item(MenuItem::new("Edit…").on_select(move |ui: &mut Ui| {
                let kind = edit_seen.kind.clone();
                ui.open_form(
                    outcomes::Card::Carried(n),
                    edit_meeting.clone(),
                    edit_seen.clone(),
                    kind,
                    tracked_id,
                )
            }))
            .trigger(
                IconButton::new(&icons::OUTLINE_DOTS)
                    .variant(IconButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .label("Edit")
                    .on_press(move |ui: &mut Ui| ui.toggle_menu(Menu::Carried(n)))
                    .build(p.k)
                    .pressable()
                    .key(format!("carried-more-{n}")),
            )
            .build_moving(Placement::BottomEnd, p, layer);
        let mut line = row()
            .key(format!("carried-{n}"))
            .w_full()
            .gap(8.0)
            .child(
                rune_kit::Checkbox::new(false)
                    .on_toggle(move |ui: &mut Ui| {
                        if let Some(action_id) = tracked_id {
                            ui.toggle_action_done(action_id, true);
                        } else {
                            ui.mark_carried_done(&meeting, seen.clone());
                        }
                    })
                    .build(p.k)
                    .label("Done")
                    .help(format!("Mark done in \u{201C}{title}\u{201D}"))
                    .key(format!("carried-done-{n}"))
                    .mt(2.0),
            )
            .child(
                text(named(&item.title))
                    .key(format!("carried-title-{n}"))
                    .font(p.k.ty.ui)
                    .color(p.strong())
                    .wrap()
                    .grow(1.0)
                    .shrink(),
            );
        if let Some(owner) = item.owner.as_deref().filter(|o| !o.is_empty()) {
            line = line.child(
                text(named(owner))
                    .key(format!("carried-owner-{n}"))
                    .font(p.k.ty.small)
                    .color(p.muted()),
            );
        }
        card = card.child(line.child(menu));
    }
    Some(card)
}

/// The Notes tab's field: Return adds the note, live at the latest words,
/// on a saved meeting with no time (⌘N focuses it).
fn note_field(ui: &Ui, p: Paint) -> El {
    TextInput::new(&ui.note)
        .label("Note")
        .placeholder(crate::notes::PLACEHOLDER)
        .width(None)
        .leading_icon(&icons::PENCIL_LINE)
        .trailing(
            text(crate::notes::SHORTCUT)
                .font(p.k.ty.small)
                .color(p.faint())
                .a11y_hidden(),
        )
        .on_edit(|ui: &mut Ui| &mut ui.note)
        .on_submit(|ui: &mut Ui, _| ui.add_note())
        .build(p.k)
        .key(keys::NOTE_FIELD)
        .mt(4.0)
}

/// The Notes tab: the notes, newest first, each with its time, which
/// jumps there, and a menu to rewrite or delete it when the meeting takes
/// notes ([`Ui::notes_meeting`]); its menus go in `layer`.
fn notes_tab(ui: &Ui, p: Paint, notes: &[Note], layer: &mut Vec<El>) -> Vec<El> {
    let meeting = ui.notes_meeting();
    if notes.is_empty() {
        return vec![match (ui.page, meeting) {
            (Page::Live, _) => empty(
                p,
                "No notes yet",
                "Type a note while the meeting records; it is kept with the meeting at the latest words (⌘N).",
            ),
            (_, Some(_)) => empty(
                p,
                "No notes",
                "Type a note to keep with this meeting (⌘N). Notes typed while it recorded show here too.",
            ),
            (_, None) => empty(
                p,
                "No notes",
                "Notes typed while a meeting records show here.",
            ),
        }];
    }
    notes
        .iter()
        .enumerate()
        .rev()
        .map(|(n, note)| {
            let when = match note.at {
                Some(at) => text(row_time(at.as_secs_f64()))
                    .key(format!("note-at-{n}"))
                    .font(p.tabular(p.k.ty.small))
                    .color(p.muted())
                    .cursor(Cursor::Pointer)
                    .help("Show this moment in the transcript")
                    .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(at, tx))
                    .pressable(),
                None => text(crate::notes::AFTER)
                    .key(format!("note-at-{n}"))
                    .font(p.k.ty.small)
                    .color(p.faint()),
            };
            let rewriting = meeting.is_some_and(|m| ui.rewriting_note == Some((m, note.clone())));
            let card = p.card_subtle(
                col()
                    .key(format!("note-{n}"))
                    .w_full()
                    .px(11.0)
                    .py(9.0)
                    .gap(4.0)
                    .radius(p.k.radius.md)
                    .fill(p.card_fill())
                    .border(p.hair, p.k.c.border_weak)
                    .child(when),
            );
            if rewriting {
                return card.child(note_rewrite_field(ui, p));
            }
            let words = text(note.text.clone())
                .key(format!("note-text-{n}"))
                .font(p.k.ty.ui)
                .color(p.strong())
                .wrap();
            match meeting {
                Some(meeting) => card.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(words.grow(1.0).shrink())
                        .child(note_menu(ui, p, n, meeting, note, layer)),
                ),
                None => card.child(words),
            }
        })
        .collect()
}

/// Note `n`'s menu: Edit… shows its words in a field; Delete deletes it.
fn note_menu(
    ui: &Ui,
    p: Paint,
    n: usize,
    meeting: attune_core::transcript::MeetingId,
    note: &Note,
    layer: &mut Vec<El>,
) -> El {
    let edit = note.clone();
    let delete = note.clone();
    KitMenu::new(format!("note-menu-{n}"))
        .gutter(4.0)
        .min_width(160.0)
        .open(ui.menu == Some(Menu::Note(n)))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(
            MenuItem::new("Edit…")
                .on_select(move |ui: &mut Ui| ui.start_note_rewrite(meeting, edit.clone())),
        )
        .item(
            MenuItem::new("Delete")
                .danger(true)
                .on_select(move |ui: &mut Ui| {
                    ui.edit_note(
                        meeting,
                        delete.clone(),
                        attune_core::notes::NoteEdit::Delete,
                    )
                }),
        )
        .trigger(
            IconButton::new(&icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Edit or delete")
                .on_press(move |ui: &mut Ui| ui.toggle_menu(Menu::Note(n)))
                .build(p.k)
                .pressable()
                .key(format!("note-more-{n}")),
        )
        .build_moving(Placement::BottomEnd, p, layer)
}

/// A note's words in a field with Save and Cancel, in its row: Return
/// saves, Escape cancels.
fn note_rewrite_field(ui: &Ui, p: Paint) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(
            TextInput::new(&ui.note_text)
                .label("Note")
                .placeholder(crate::notes::PLACEHOLDER)
                .width(None)
                .on_edit(|ui: &mut Ui| &mut ui.note_text)
                .on_submit(|ui: &mut Ui, _| ui.finish_note_rewrite())
                .on_key(|ui: &mut Ui, event, _| {
                    let escape = event.key == rune::Key::Escape;
                    if escape {
                        ui.cancel_note_rewrite();
                    }
                    escape
                })
                .build(p.k)
                .key(keys::NOTE_EDIT_FIELD),
        )
        .child(
            row()
                .gap(6.0)
                .child(
                    Button::new("Save")
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.finish_note_rewrite())
                        .build(p.k)
                        .pressable()
                        .key(keys::NOTE_SAVE),
                )
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|ui: &mut Ui| ui.cancel_note_rewrite())
                        .build(p.k)
                        .pressable()
                        .key(keys::NOTE_CANCEL),
                ),
        )
}

/// The tab bar: rune-kit's segmented control drawn with an icon and a
/// count in each segment, the selected one by name. `counts` are by
/// [`Tab::ALL`]; none or 0
/// shows no number.
///
/// The selected tab's raised fill is a marker under the tabs at `marker`,
/// where the view last saw that tab: it slides to the tab pressed.
fn tab_bar(
    p: Paint,
    tabs: &[Tab],
    selected: Tab,
    counts: [Option<usize>; Tab::ALL.len()],
    marker: Option<[f32; 4]>,
) -> El {
    let c = &p.k.c;
    let font = rune::TextStyle {
        line_height: 13.0,
        ..p.k.ty.ui
    };
    let mut bar = row()
        .key(keys::PANEL_TABS)
        .role("radiogroup")
        .label("Side panel")
        .focus_group()
        .w_full()
        .h(28.0)
        .center_y()
        .radius(6.0)
        .fill(c.layer_01)
        .box_shadow(rune::Shadow {
            spread: 0.5,
            color: c.border_base,
            ..Default::default()
        })
        // The marker and the tabs' widths move together.
        .motion(motion::GLIDE)
        .children(marker.map(|at| {
            p.pill_depth(
                el().key("tab-marker")
                    .absolute(at[0], at[1])
                    .size(at[2], at[3])
                    .radius(6.0)
                    .fill(p.card_fill())
                    .border(p.hair, p.k.c.border_weak)
                    .a11y_hidden(),
            )
        }));
    for (pos, &tab) in tabs.iter().enumerate() {
        let index = Tab::ALL.iter().position(|t| *t == tab).unwrap_or_default();
        let on = tab == selected;
        let ink = if on { c.text_base } else { c.text_muted };
        let count = counts[index].filter(|n| *n > 0);
        let label = match count {
            Some(n) => format!("{}, {n}", tab.title()),
            None => tab.title().to_string(),
        };
        let mut segment = row()
            .key(tab.key())
            .role("radio")
            .label(label)
            .focusable(true)
            .focus_selected(on)
            .focus_ring(2.0, 1.0, c.border_focus)
            .position_in_set(pos + 1, tabs.len())
            .grow(1.0)
            .h(28.0)
            .px(8.0)
            .gap(4.0)
            .center()
            .radius(6.0)
            .on_press(move |ui: &mut Ui| ui.pick_tab(tab))
            .pressable();
        // The selected segment keeps its name whole; the icons give way.
        segment = if on {
            segment.child(text(tab.title()).font(font).color(ink).a11y_hidden())
        } else {
            segment.hover(c.hover).press(c.pressed).child(
                icon(tab.icon(), 15.0)
                    .color(ink)
                    .group_color(c.text_base)
                    .a11y_hidden(),
            )
        };
        if let Some(n) = count {
            segment = segment.child(
                text(n.to_string())
                    .key(format!("{}-count", tab.key()))
                    .font(p.tabular(font))
                    .color(ink)
                    .a11y_hidden(),
            );
        }
        bar = bar.child(segment);
    }
    bar
}

/// The Alerts tab: each alert, in meeting order, with the time it was
/// raised, which jumps there; `name` names a passage's voice.
fn alerts_tab(
    p: Paint,
    alerts: &[Alert],
    name: impl Fn(SpeakerId) -> String,
    passages: &[attune_core::transcript::Passage],
) -> Vec<El> {
    if alerts.is_empty() {
        return vec![empty(
            p,
            "No alerts",
            "When a passage meets one of the meeting's alert rules (its type's, or your own from Settings), it shows here and under the passage.",
        )];
    }
    let info = p.k.c.info;
    let mut sorted: Vec<&Alert> = alerts.iter().collect();
    sorted.sort_by_key(|a| a.at);
    sorted
        .into_iter()
        .enumerate()
        .map(|(n, alert)| {
            let at = alert.at;
            let who = attune_core::topics::passage_at(passages, at)
                .and_then(|id| passages.iter().find(|p| p.id == id))
                .and_then(|passage| passage.speaker);
            let mut said = row().gap(4.0).center_y();
            if let Some(speaker) = who {
                said = said
                    .child(
                        text(name(speaker))
                            .font(p.k.ty.small_medium)
                            .color(p.speaker(Some(speaker))),
                    )
                    .child(text("·").font(p.k.ty.small).color(p.faint()));
            }
            p.card_subtle(
                col()
                    .key(format!("alert-card-{n}"))
                    .w_full()
                    .px(11.0)
                    .py(9.0)
                    .gap(5.0)
                    .radius(p.k.radius.md)
                    .fill(p.card_fill())
                    .border(p.hair, p.k.c.border_weak),
            )
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        icon(&icons::OUTLINE_EYE, 13.0)
                            .color(info.icon)
                            .a11y_hidden(),
                    )
                    .child(text("ALERT").font(p.k.ty.text_xsmall_medium).color(info.fg)),
            )
            .child(
                text(alert.title().to_string())
                    .key(format!("alert-rule-{n}"))
                    .font(p.k.ty.ui_medium)
                    .color(p.strong())
                    .wrap(),
            )
            .children(alert.detail().map(|when| {
                text(when.to_string())
                    .key(format!("alert-when-{n}"))
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .wrap()
            }))
            .child(
                said.child(
                    text(row_time(at.as_secs_f64()))
                        .key(format!("alert-at-{n}"))
                        .font(p.tabular(p.k.ty.small))
                        .color(p.muted())
                        .cursor(Cursor::Pointer)
                        .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(at, tx))
                        .pressable(),
                ),
            )
        })
        .collect()
}

/// A tab's content in the panel's body: changing tabs cross-fades it with
/// the content before.
fn tab_content(p: Paint, tab: Tab) -> El {
    col()
        .key(format!("{}-content", tab.key()))
        .w_full()
        .gap(8.0)
        .transition(p.swap_transition())
}

/// The panel's scrolling body.
fn panel_body() -> El {
    col()
        .key(keys::PANEL_BODY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .px(12.0)
        .pt(4.0)
        .pb(16.0)
        .gap(8.0)
}

/// The panel: `header` over `body`, with a left-edge drag-resize handle.
fn panel(ui: &Ui, p: Paint, header: El, body: El) -> El {
    let resize_handle = el()
        .key("side-panel-resize-handle")
        .absolute(-3.0, 0.0)
        .w(6.0)
        .h_full()
        .cursor(Cursor::ResizeColumn)
        .hover(p.k.c.border_weak)
        .on_drag(
            |ui: &mut Ui, drag: &mut rune::Drag, _tx: &mut Tx| match drag.phase {
                rune::Phase::Down => {
                    if drag.clicks >= 2 {
                        ui.set_side_panel_w(metrics::SIDE_PANEL_W);
                        ui.save_side_panel_w();
                        drag.data = ui.side_panel_w;
                    } else {
                        drag.data = ui.side_panel_w;
                    }
                }
                rune::Phase::Move => {
                    ui.set_side_panel_w(drag.data - drag.dx);
                }
                rune::Phase::Up => {
                    if drag.cancelled() {
                        ui.set_side_panel_w(drag.data);
                    } else {
                        ui.save_side_panel_w();
                    }
                }
            },
        );
    col()
        .key(keys::SIDE_PANEL)
        .role("complementary")
        .label("Side panel")
        .w(ui.side_panel_w)
        .h_full()
        .child(
            col()
                .key("panel-header")
                .w_full()
                .px(12.0)
                .pt(10.0)
                .pb(6.0)
                .child(header),
        )
        .child(body)
        .child(resize_handle)
}

/// What stops the map from running, or why its last update failed.
fn availability(ui: &Ui, p: Paint, map: Option<&MapSnapshot>) -> Option<El> {
    if let Some(reason) = &ui.intelligence.unavailable {
        return Some(note(
            p,
            keys::MAP_NOTICE,
            "The Live Map cannot run",
            reason,
            None,
        ));
    }
    let failure_note = map.and_then(|m| m.failure.as_deref()).map(|failure| {
        note(
            p,
            keys::MAP_NOTICE,
            "The last update failed",
            &format!("{failure}. The next one tries again."),
            None,
        )
    });
    if let Some(fetching) = &ui.intelligence.fetching {
        let card = download(p, fetching, ui.intelligence.decision_update);
        if let Some(notice) = failure_note.filter(|_| ui.intelligence.decision_update) {
            return Some(col().w_full().gap(8.0).child(card).child(notice));
        }
        return Some(card);
    }
    failure_note
}

/// The live decision model is not downloaded (or an update is available over
/// an installed fallback): what it is and a Download/Update button, its
/// progress, queued state, or why the download stopped with Try again.
fn download(p: Paint, fetching: &Fetching, is_update: bool) -> El {
    let size = gigabytes(fetching.total);
    let name = DecisionModel::H2OLightning4B.display_name();
    let mut card = col()
        .key(keys::MAP_DOWNLOAD)
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak);
    match fetching.status {
        DownloadStatus::Downloading => {
            card = card
                .child(
                    text(format!(
                        "Downloading {name}: {} of {size}",
                        gigabytes(fetching.have)
                    ))
                    .key("map-download-status")
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .wrap(),
                )
                .child(
                    Progress::new(Some(fetching.fraction()))
                        .build(p.k)
                        .key("map-download-progress")
                        .w_full(),
                );
            return card;
        }
        DownloadStatus::Queued { waiting_for } => {
            return card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(name)
                            .font(p.k.ty.small_medium)
                            .color(p.text())
                            .grow(1.0)
                            .truncate(),
                    )
                    .child(
                        text("Queued")
                            .key("map-download-status")
                            .font(p.k.ty.small)
                            .color(p.muted())
                            .help(format!("Waiting for {waiting_for}")),
                    ),
            );
        }
        DownloadStatus::Idle => {}
    }
    let (detail, action) = match &fetching.failure {
        Some(reason) => (format!("The download stopped: {reason}"), "Try again"),
        None if is_update => (
            format!("An update to {name} ({size}) is available."),
            "Update",
        ),
        None => (
            format!("The Live Map needs {name}, a {size} download."),
            "Download",
        ),
    };
    card.child(
        text(detail)
            .key("map-download-status")
            .font(p.k.ty.small)
            .color(if fetching.failure.is_some() {
                p.k.c.danger.fg
            } else {
                p.muted()
            })
            .wrap(),
    )
    .child(
        Button::new(action)
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .on_press(|ui: &mut Ui| ui.download_model())
            .build(p.k)
            .pressable()
            .key(keys::MAP_DOWNLOAD_BUTTON),
    )
}

/// "14.7 GB".
fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

pub(super) fn note(p: Paint, key: &str, title: &str, detail: &str, color: Option<Color>) -> El {
    note_with_spinner(p, key, title, detail, color, false)
}

pub(super) fn working_note(p: Paint, key: &str, title: &str, detail: &str) -> El {
    note_with_spinner(p, key, title, detail, None, true)
}

fn note_with_spinner(
    p: Paint,
    key: &str,
    title: &str,
    detail: &str,
    color: Option<Color>,
    spinning: bool,
) -> El {
    let title_el = text(title.to_string())
        .key("map-notice-title")
        .font(p.k.ty.small_medium)
        .color(color.unwrap_or(p.text()));
    let heading = if spinning {
        row()
            .gap(6.0)
            .center_y()
            .child(
                rune_kit::Spinner::new()
                    .size(14.0)
                    .color(p.muted())
                    .build(p.k),
            )
            .child(title_el)
    } else {
        title_el
    };
    col()
        .key(key)
        .w_full()
        .padding(10.0)
        .gap(2.0)
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .child(heading)
        .child(
            text(detail.to_string())
                .key("map-notice-detail")
                .font(p.k.ty.small)
                .color(p.muted())
                .wrap(),
        )
}

/// The Live tab: the wrap-up banner, the open loops, then the closed ones;
/// while the meeting records, each with its menu.
fn live_tab(ui: &Ui, p: Paint, map: Option<&MapSnapshot>, layer: &mut Vec<El>) -> Vec<El> {
    // By their place in the map, which the menus name them by; a loop the
    // person removed is not shown.
    let loops: Vec<(usize, &OpenLoop)> = map
        .map(|m| &m.map.loops[..])
        .unwrap_or_default()
        .iter()
        .enumerate()
        .filter(|(_, l)| l.status != LoopStatus::Removed)
        .collect();
    let editable = map.is_some_and(|m| !m.ended);
    let mut card = |(index, open): &(usize, &OpenLoop)| {
        let menu = editable.then(|| loop_menu(ui, p, *index, open, layer));
        loop_card(p, &live_loop(ui, open), menu)
    };
    if loops.is_empty() {
        return vec![empty(
            p,
            "No open loops yet",
            "Questions nobody has answered, items parked for later and open disagreements appear here as they come up.",
        )];
    }
    let unresolved: Vec<(usize, &OpenLoop)> = loops
        .iter()
        .filter(|(_, l)| l.is_unresolved())
        .copied()
        .collect();
    let mut out = Vec::new();
    if map.is_some_and(|m| m.map.wrap_up.is_some()) && !unresolved.is_empty() {
        let count = unresolved.len();
        let message = if count == 1 {
            "Before you wrap up: 1 loop is still open.".to_string()
        } else {
            format!("Before you wrap up: {count} loops are still open.")
        };
        let w = &p.k.c.warning;
        out.push(
            row()
                .key(keys::WRAP_UP)
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(6.0)
                .center_y()
                .radius(p.k.radius.md)
                .fill(w.bg)
                .border(p.hair, w.border)
                .child(icon(&icons::WARNING, 14.0).color(w.fg).a11y_hidden())
                .child(
                    text(message)
                        .key("wrap-up-text")
                        .font(p.k.ty.small_medium)
                        .color(w.fg)
                        .wrap()
                        .shrink(),
                ),
        );
    }
    if !unresolved.is_empty() {
        out.push(section(p, "Open loops"));
        out.extend(unresolved.iter().map(&mut card));
    }
    let closed: Vec<(usize, &OpenLoop)> = loops
        .iter()
        .filter(|(_, l)| l.status == LoopStatus::Closed)
        .rev()
        .copied()
        .collect();
    if !closed.is_empty() {
        out.push(section(p, "Closed").mt(6.0));
        out.extend(closed.iter().map(&mut card));
    }
    out
}

/// A live loop's menu: an open or
/// parked one is made an action item, resolved or removed; a closed one
/// reopened or removed. Each goes to the Live Map, which shows it at once.
fn loop_menu(ui: &Ui, p: Paint, index: usize, open: &OpenLoop, layer: &mut Vec<El>) -> El {
    let edit = |label: &str, edit: LoopEdit| {
        MenuItem::new(label).on_select(move |ui: &mut Ui| ui.edit_loop(index, edit))
    };
    let mut menu = KitMenu::new(format!("loop-menu-{}", open.id))
        .gutter(4.0)
        .min_width(180.0)
        .open(ui.menu == Some(Menu::Loop(index)))
        .on_close(|ui: &mut Ui| ui.menu = None);
    menu = if open.is_unresolved() {
        menu.item(edit("Make action item", LoopEdit::ActionItem))
            .item(edit("Mark resolved", LoopEdit::Close))
    } else {
        menu.item(edit("Reopen", LoopEdit::Reopen))
    };
    menu.item(edit("Not a loop", LoopEdit::Remove).danger(true))
        .trigger(
            IconButton::new(&icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Loop actions")
                .on_press(move |ui: &mut Ui| ui.toggle_menu(Menu::Loop(index)))
                .build(p.k)
                .pressable()
                .key(format!("loop-more-{}", open.id)),
        )
        .build_moving(Placement::BottomEnd, p, layer)
}

/// A loop as its card shows it, live or saved.
struct LoopCard<'a> {
    id: &'a str,
    kind: LoopKind,
    /// With speakers' names in place of their references.
    text: String,
    /// "open 3 min", "parked", "resolved".
    status: String,
    parked: bool,
    closed: bool,
    /// Who raised it: their name and voice.
    raised_by: Option<(String, SpeakerId)>,
    /// When it was raised; the time jumps there.
    at: Option<StreamTime>,
    /// How it closed.
    outcome: Option<String>,
}

/// A live loop's card.
fn live_loop<'a>(ui: &Ui, open: &'a OpenLoop) -> LoopCard<'a> {
    let status = match open.status {
        LoopStatus::Parked => "parked".to_string(),
        LoopStatus::Closed if open.edited => "resolved by you".to_string(),
        LoopStatus::Closed => "resolved".to_string(),
        LoopStatus::Removed => "removed".to_string(),
        LoopStatus::Open => {
            let raised = open.passages.first().and_then(|id| ui.start_of(*id));
            let now = ui.snapshot.passages.last().map(|p| p.end.as_secs_f64());
            match (raised, now) {
                (Some(raised), Some(now)) => {
                    format!("open {} min", ((now - raised) / 60.0).round().max(1.0))
                }
                _ => "open".to_string(),
            }
        }
    };
    let first = open.passages.first();
    LoopCard {
        id: &open.id,
        kind: open.kind,
        text: ui.live_named(&open.text),
        status,
        parked: open.status == LoopStatus::Parked,
        closed: open.status == LoopStatus::Closed,
        raised_by: first
            .and_then(|id| ui.speaker_of(*id))
            .map(|s| (ui.snapshot.speaker_name(Some(s)), s)),
        at: first
            .and_then(|id| ui.start_of(*id))
            .map(StreamTime::from_secs_f64),
        outcome: open.outcome.as_deref().map(|o| ui.live_named(o)),
    }
}

fn loop_card(p: Paint, open: &LoopCard, menu: Option<El>) -> El {
    let closed = open.closed;
    let kind = match open.kind {
        LoopKind::Question => "QUESTION",
        LoopKind::Parked => "PARKED",
        LoopKind::Disagreement => "DISAGREEMENT",
    };
    let text_color = if closed { p.muted() } else { p.strong() };
    let mut card = p
        .card_subtle(
            col()
                .key(format!("loop-{}", open.id))
                .w_full()
                .px(11.0)
                .py(9.0)
                .gap(5.0)
                .radius(p.k.radius.md)
                .fill(p.card_fill())
                .border(p.hair, p.k.c.border_weak),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(kind)
                        .key("loop-kind")
                        .font(p.k.ty.text_xsmall_medium)
                        .color(if open.kind == LoopKind::Disagreement {
                            p.k.c.danger.fg
                        } else {
                            p.muted()
                        }),
                )
                .child(el().grow(1.0))
                .child(
                    text(open.status.clone())
                        .key(format!("loop-status-{}", open.id))
                        .font(p.tabular(p.k.ty.small))
                        .color(if open.parked { p.paused() } else { p.muted() }),
                )
                .children(menu.map(|menu| menu.ml(4.0))),
        )
        .child(
            text(open.text.clone())
                .key(format!("loop-text-{}", open.id))
                .font(if closed { p.k.ty.ui } else { p.k.ty.ui_medium })
                .color(text_color)
                .wrap(),
        );
    if !closed {
        card = card.fill(p.k.c.bg_base);
    }
    if let Some(at) = open.at {
        let mut raised = row().gap(4.0).center_y();
        if let Some((name, speaker)) = &open.raised_by {
            raised = raised
                .child(text("Raised by").font(p.k.ty.small).color(p.muted()))
                .child(
                    text(name.clone())
                        .font(p.k.ty.small_medium)
                        .color(p.speaker(Some(*speaker))),
                )
                .child(text("·").font(p.k.ty.small).color(p.faint()));
        }
        card = card.child(
            raised.child(
                text(row_time(at.as_secs_f64()))
                    .key(format!("loop-at-{}", open.id))
                    .font(p.tabular(p.k.ty.small))
                    .color(p.muted())
                    .cursor(Cursor::Pointer)
                    .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(at, tx))
                    .pressable(),
            ),
        );
    }
    if let (true, Some(outcome)) = (closed, &open.outcome) {
        let ok = p.k.c.success.fg;
        card = card.child(
            row()
                .gap(5.0)
                .child(icon(&icons::CHECK, 12.0).color(ok).a11y_hidden())
                .child(
                    text(outcome.clone())
                        .key(format!("loop-outcome-{}", open.id))
                        .font(p.k.ty.small)
                        .color(ok)
                        .wrap()
                        .shrink(),
                ),
        );
    }
    card
}

/// The Map tab: the agenda, then the topics.
fn map_tab(ui: &Ui, p: Paint, map: Option<&MapSnapshot>) -> Vec<El> {
    let mut out = Vec::new();
    if let Some(snapshot) = map.filter(|m| !m.setup.agenda.is_empty()) {
        out.push(agenda(p, &live_agenda(ui, snapshot)));
    }
    let Some(shown) = ui.shown_topics().filter(|s| !s.topics.is_empty()) else {
        out.push(empty(
            p,
            "No topics yet",
            "Each topic appears here with a short summary as the meeting moves through it.",
        ));
        return out;
    };
    out.push(topics_section(p, shown.topics.len(), None));
    out.extend(topics::cards(&shown, p, ui.pulse.as_ref()));
    out
}

/// "TOPICS" over the cards, with how many there are, and `action` after
/// them (a saved meeting's Map Again).
fn topics_section(p: Paint, count: usize, action: Option<El>) -> El {
    row()
        .key(keys::TOPICS)
        .w_full()
        .center_y()
        .mt(4.0)
        .child(section(p, "Topics").mt(0.0))
        .child(el().grow(1.0))
        .child(
            text(count.to_string())
                .key("topic-count")
                .font(p.tabular(p.k.ty.small))
                .color(p.muted()),
        )
        .children(action.map(|action| action.ml(4.0)))
}

/// A saved meeting's panel: the same tabs, from what the meeting keeps.
fn saved_panel(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let saved_tabs: &[Tab] = if ui.labs.ask() {
        &Tab::SAVED_WITH_ASK
    } else {
        &Tab::SAVED
    };
    let tab = if saved_tabs.contains(&ui.intelligence.saved_tab) {
        ui.intelligence.saved_tab
    } else {
        Tab::Outcomes
    };
    let Some(meeting) = ui.meeting().and_then(|m| m.saved()) else {
        return panel(
            ui,
            p,
            tab_bar(
                p,
                saved_tabs,
                tab,
                [None; Tab::ALL.len()],
                ui.marks.get().tab,
            ),
            panel_body(),
        );
    };
    let counts = ui.tab_counts();
    let passages = ui
        .meeting()
        .and_then(|m| m.open())
        .map(|o| &o.passages[..])
        .unwrap_or_default();
    let content = tab_content(p, tab);
    let content = match tab {
        Tab::Outcomes => {
            let unwritten = !matches!(meeting.progress, Some(Outcomes::Written(_)));
            let content = content.children(outcomes::pane(ui, p, Pane::Outcomes, layer));
            if unwritten && !meeting.brief.open_loops.is_empty() {
                content.children(saved_loops(p, meeting, passages))
            } else {
                content
            }
        }
        Tab::Loops => content.children(saved_loops(p, meeting, passages)),
        Tab::Map => {
            let items = MeetingSetup::from_brief(&meeting.brief).agenda;
            let content = content.children(
                (!items.is_empty()).then(|| agenda(p, &saved_agenda(&items, &meeting.map))),
            );
            match ui.shown_topics().filter(|s| !s.topics.is_empty()) {
                Some(shown) => {
                    let mappable = ui.can_map(meeting);
                    content
                        .children(
                            mappable
                                .then(|| super::map_meeting::again_card(ui, p, meeting))
                                .flatten(),
                        )
                        .child(topics_section(
                            p,
                            shown.topics.len(),
                            mappable.then(|| super::map_meeting::again_button(ui, p)),
                        ))
                        .children(topics::cards(&shown, p, ui.pulse.as_ref()))
                }
                None if ui.can_map(meeting) => {
                    content.child(super::map_meeting::card(ui, p, meeting))
                }
                None => content.child(empty(
                    p,
                    "No topics",
                    "Topics come from the Live Map while a meeting records, with the built-in language model.",
                )),
            }
        }
        Tab::Summary => content
            .children(outcomes::pane(ui, p, Pane::Summary, layer))
            .children(
                ui.labs
                    .should_show_coach_name_hint()
                    .then(|| coach_name_hint_card(p)),
            )
            .children(
                ui.labs
                    .coach()
                    .then(|| {
                        personal_scorecard_card(
                            p,
                            meeting,
                            passages,
                            ui.labs.coach_config().room_mode,
                        )
                    })
                    .flatten(),
            )
            .children(biometrics_card(p, meeting))
            .children(sentiment_card(p, meeting)),
        Tab::Alerts => content.children(alerts_tab(
            p,
            &meeting.alerts,
            |s| meeting.speaker_name(Some(s)),
            passages,
        )),
        Tab::Ask => content.children(ask_tab(ui, p, AskScope::Meeting(meeting.id))),
        Tab::Notes => content.children(notes_tab(ui, p, &meeting.notes, layer)),
    };
    let body = panel_body().child(content);
    let typing = tab == Tab::Notes && ui.notes_meeting().is_some();
    let asking = tab == Tab::Ask;
    let header = col()
        .w_full()
        .gap(4.0)
        .child(tab_bar(p, saved_tabs, tab, counts, ui.marks.get().tab))
        .children(typing.then(|| note_field(ui, p)))
        .children(asking.then(|| ask_field(ui, p, AskScope::Meeting(meeting.id))));
    panel(ui, p, header, body)
}

/// A saved meeting's Loops tab: the loops still open when it ended, then
/// those closed while it recorded, latest first, as the live tab lists
/// them.
fn saved_loops(
    p: Paint,
    meeting: &SavedMeeting,
    passages: &[attune_core::transcript::Passage],
) -> Vec<El> {
    let loops = &meeting.brief.open_loops;
    let closed = &meeting.map.closed_loops;
    if loops.is_empty() && closed.is_empty() {
        return vec![empty(
            p,
            "No open loops",
            "Questions nobody answered, items parked for later and open disagreements the Live Map found while the meeting recorded show here.",
        )];
    }
    let raised_by = |at: Option<StreamTime>| {
        at.and_then(|at| passages.iter().find(|p| p.start == at))
            .and_then(|passage| passage.speaker)
            .map(|s| (meeting.speaker_name(Some(s)), s))
    };
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut out = Vec::new();
    if !loops.is_empty() {
        out.push(section(p, "Still open"));
    }
    out.extend(loops.iter().map(|open: &LeftOpen| {
        let at = open.raised.first().copied();
        loop_card(
            p,
            &LoopCard {
                id: &open.id,
                kind: open.kind,
                text: named(&open.text),
                status: if open.kind == LoopKind::Parked {
                    "parked"
                } else {
                    "open"
                }
                .into(),
                parked: open.kind == LoopKind::Parked,
                closed: false,
                raised_by: raised_by(at),
                at,
                outcome: None,
            },
            None,
        )
    }));
    if !closed.is_empty() {
        out.push(section(p, "Closed").mt(if loops.is_empty() { 4.0 } else { 6.0 }));
    }
    out.extend(closed.iter().rev().map(|done: &ClosedLoop| {
        let at = done.raised.first().copied();
        loop_card(
            p,
            &LoopCard {
                id: &done.id,
                kind: done.kind,
                text: named(&done.text),
                status: if done.by_person {
                    "resolved by you"
                } else {
                    "resolved"
                }
                .into(),
                parked: false,
                closed: true,
                raised_by: raised_by(at),
                at,
                outcome: done.outcome.as_deref().map(named),
            },
            None,
        )
    }));
    out
}

/// One agenda item as the Map tab shows it, live or saved.
struct AgendaRow<'a> {
    item: &'a AgendaItem,
    state: AgendaState,
    /// Not done once the meeting wraps up or ends.
    flagged: bool,
    /// Where the meeting first took it up: a press jumps there.
    at: Option<StreamTime>,
}

/// The live meeting's agenda, as the map has it now.
fn live_agenda<'a>(ui: &Ui, snapshot: &'a MapSnapshot) -> Vec<AgendaRow<'a>> {
    snapshot
        .setup
        .agenda
        .iter()
        .map(|item| {
            let at = snapshot
                .map
                .agenda
                .iter()
                .find(|a| a.id == item.id)
                .into_iter()
                .flat_map(|a| a.discussed.iter())
                .filter_map(|id| ui.start_of(*id))
                .reduce(f64::min)
                .map(StreamTime::from_secs_f64);
            AgendaRow {
                item,
                state: view::agenda_state(item, &snapshot.map),
                flagged: view::flagged(item, &snapshot.map, snapshot.ended),
                at,
            }
        })
        .collect()
}

/// A saved meeting's agenda (its brief's), as its map kept it: every item
/// not done is flagged, the meeting having ended.
fn saved_agenda<'a>(items: &'a [AgendaItem], details: &MapDetails) -> Vec<AgendaRow<'a>> {
    items
        .iter()
        .map(|item| {
            let progress = details.progress(&item.id);
            let discussed = progress.map_or(&[][..], |p| &p.discussed[..]);
            let done = progress.is_some_and(|p| !p.done.is_empty());
            let state = view::state_of(item, !discussed.is_empty(), done);
            AgendaRow {
                item,
                state,
                flagged: state != AgendaState::Done,
                at: discussed.iter().min().copied(),
            }
        })
        .collect()
}

/// The agenda above the topics: each item open, discussed or done, and
/// flagged when it is not done once the meeting wraps up or ends. An item
/// the meeting took up jumps the transcript to where it first did.
fn agenda(p: Paint, rows: &[AgendaRow]) -> El {
    let done = rows.iter().filter(|r| r.state == AgendaState::Done).count();
    let mut panel = col()
        .key(keys::AGENDA)
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text("Agenda").font(p.k.ty.small_medium).color(p.strong()))
                .child(el().grow(1.0))
                .child(
                    text(format!("{done} of {} done", rows.len()))
                        .key("agenda-done")
                        .font(p.k.ty.small)
                        .color(p.muted()),
                ),
        );
    for row_of in rows {
        let item = row_of.item;
        let (glyph, label, color) = match (row_of.state, row_of.flagged) {
            (AgendaState::Discussed, true) => (&icons::CIRCLE_EXCLAMATION, "Not done", p.paused()),
            (AgendaState::Open, true) => (&icons::CIRCLE_EXCLAMATION, "Not discussed", p.paused()),
            (AgendaState::Done, _) => (&icons::CIRCLE_CHECK, "Done", p.k.c.success.fg),
            (AgendaState::Discussed, false) => (&icons::STATUS_ACTIVE, "Discussed", p.accent()),
            (AgendaState::Open, false) => (&icons::STATUS, "Open", p.faint()),
        };
        let mut words = col().grow(1.0).shrink().gap(1.0).child(
            text(item.topic.clone())
                .key(format!("agenda-topic-{}", item.id))
                .font(p.k.ty.ui)
                .color(p.text())
                .wrap(),
        );
        if let Some(done_when) = &item.done_when {
            words = words.child(
                text(format!("Done when {done_when}"))
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .wrap(),
            );
        }
        let mut line = row()
            .key(format!("agenda-{}", item.id))
            .w_full()
            .gap(6.0)
            .radius(p.k.radius.sm)
            .child(icon(glyph, 14.0).color(color).mt(1.0).a11y_hidden())
            .child(words)
            .child(
                text(label)
                    .key(format!("agenda-state-{}", item.id))
                    .font(p.k.ty.small)
                    .color(if row_of.flagged {
                        p.paused()
                    } else {
                        p.muted()
                    }),
            );
        if let Some(at) = row_of.at {
            line = line
                .cursor(Cursor::Pointer)
                .hover(p.k.c.hover)
                .help("Show where the meeting took this up")
                .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(at, tx))
                .pressable();
        }
        panel = panel.child(line);
    }
    panel
}

pub(super) fn section(p: Paint, title: &str) -> El {
    text(title.to_uppercase())
        .font(p.k.ty.text_xsmall_medium)
        .color(p.muted())
        .mt(4.0)
}

/// A tab with nothing to show: a few words, and what would show there as
/// their help.
pub(super) fn empty(p: Paint, title: &str, detail: &str) -> El {
    col()
        .key(keys::PANEL_EMPTY)
        .w_full()
        .pt(32.0)
        .px(12.0)
        .child(
            text(title.to_string())
                .key("panel-empty-title")
                .font(p.k.ty.ui_medium)
                .color(p.muted())
                .help(detail.to_string()),
        )
}

/// Private post-meeting delivery scorecard for "You" (Labs › Live You coach).
/// Computed purely in Rust and never exported.
fn personal_scorecard_card(
    p: Paint,
    meeting: &SavedMeeting,
    passages: &[attune_core::transcript::Passage],
    allow_room_mode: bool,
) -> Option<El> {
    let you =
        attune_core::coach::detect_you_for(&meeting.speaker_names, passages, allow_room_mode)?;
    let commitments = match &meeting.progress {
        Some(Outcomes::Written(written)) => written
            .outcomes
            .iter()
            .filter(|o| {
                !o.removed
                    && o.owner
                        .as_deref()
                        .is_some_and(|w| w.trim().eq_ignore_ascii_case("you"))
            })
            .count() as u32,
        _ => 0,
    };
    let stats = attune_core::coach::scorecard(passages, you, commitments)?;
    let pct = (stats.talk_share * 100.0).round() as u32;
    let mins = (stats.talk_seconds / 60.0).round() as u32;
    let talk_str = if mins == 0 {
        "<1m".to_string()
    } else {
        format!("{mins}m")
    };
    let fillers_str = if stats.top_fillers.is_empty() {
        format!("{}", stats.filler_count)
    } else {
        let top = stats
            .top_fillers
            .iter()
            .map(|(w, c)| format!("{w} ×{c}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{} ({top})", stats.filler_count)
    };
    let metric = |label: &str, value: String| {
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text(label.to_string())
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .grow(1.0),
            )
            .child(
                text(value)
                    .font(p.tabular(p.k.ty.small_medium))
                    .color(p.strong()),
            )
    };
    Some(
        col()
            .key("personal-scorecard")
            .w_full()
            .mt(8.0)
            .px(10.0)
            .py(10.0)
            .gap(6.0)
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak)
            .child(
                text("YOUR DELIVERY (PRIVATE)")
                    .font(p.k.ty.text_xsmall_medium)
                    .color(p.muted())
                    .help("Computed locally on your track and never included in exports"),
            )
            .child(metric("Talk share", format!("{pct}% · {talk_str}")))
            .child(metric(
                "Pace",
                format!("{} wpm (peak {})", stats.avg_wpm, stats.peak_wpm),
            ))
            .child(metric("Fillers", fillers_str))
            .child(metric("Overlaps", stats.overlaps.to_string()))
            .child(metric("Questions asked", stats.questions.to_string()))
            .child(metric("Your commitments", stats.commitments.to_string())),
    )
}

/// Dismissible hint shown next to the post-meeting You coach scorecard when
/// You coach is on and "Your name" is empty. Never shown during a live meeting.
fn coach_name_hint_card(p: Paint) -> El {
    col()
        .key(keys::COACH_NAME_HINT)
        .w_full()
        .mt(8.0)
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .radius(p.k.radius.md)
        .fill(p.k.c.layer_01)
        .border(p.hair, p.k.c.border_weak)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text("Set your name so You coach catches questions aimed at you.")
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    IconButton::new(&icons::CLOSE)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("Dismiss")
                        .help("Dismiss this hint")
                        .on_press(|ui: &mut Ui| ui.labs.dismiss_coach_name_hint())
                        .build(p.k)
                        .pressable()
                        .key(keys::COACH_NAME_HINT_DISMISS),
                ),
        )
        .child(
            Button::new("Set your name")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.show_coach_settings())
                .build(p.k)
                .pressable()
                .key(keys::COACH_NAME_HINT_OPEN),
        )
}

/// Private post-meeting heart rate & spike summary (`biometrics.json`).
/// Never included in exports.
fn biometrics_card(p: Paint, meeting: &SavedMeeting) -> Option<El> {
    let bio = meeting.biometrics.as_ref()?;
    let summary = attune_core::biometrics::summarize(bio)?;
    let metric = |label: &'static str, value: String| {
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text(label)
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                text(value)
                    .font(p.k.ty.small_medium)
                    .color(p.strong())
                    .shrink(),
            )
    };
    let mut card = col()
        .key("personal-biometrics")
        .w_full()
        .mt(8.0)
        .px(10.0)
        .py(10.0)
        .gap(6.0)
        .radius(p.k.radius.md)
        .fill(p.card_fill())
        .border(p.hair, p.k.c.border_weak)
        .child(
            text("YOUR BIOMETRICS (PRIVATE)")
                .font(p.k.ty.text_xsmall_medium)
                .color(p.muted())
                .help("Recorded locally from your Bluetooth heart rate sensor and never included in exports"),
        )
        .child(metric(
            "Heart rate",
            format!(
                "{} bpm (peak {}, base {})",
                summary.avg_bpm, summary.peak_bpm, summary.baseline_bpm
            ),
        ));
    if let Some(hrv) = summary.avg_rmssd_ms {
        card = card.child(metric("HRV (RMSSD)", format!("{hrv:.0} ms")));
    }
    if !summary.device.is_empty() {
        card = card.child(metric("Sensor", summary.device));
    }
    if !summary.spikes.is_empty() {
        let mut chips = row().w_full().wrap().gap(6.0);
        for (i, spike) in summary.spikes.iter().enumerate() {
            let at = spike.start;
            let label = format!("{} +{} bpm", row_time(at.as_secs_f64()), spike.delta_bpm);
            chips = chips.child(
                Button::new(label)
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .help(format!(
                        "Jump to heart rate spike (peaked at {} bpm)",
                        spike.peak_bpm
                    ))
                    .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(at, tx))
                    .build(p.k)
                    .pressable()
                    .key(format!("biometrics-spike-{i}")),
            );
        }
        card = card.child(
            col()
                .w_full()
                .gap(4.0)
                .mt(2.0)
                .child(text("Spikes").font(p.k.ty.small).color(p.muted()))
                .child(chips),
        );
    }
    Some(card)
}

/// Private post-meeting participant sentiment arcs (`sentiment.json`).
/// Click any stance chip to jump straight to that moment in the transcript.
fn sentiment_card(p: Paint, meeting: &SavedMeeting) -> Option<El> {
    let sentiment = meeting.sentiment.as_ref()?;
    let arcs = attune_core::sentiment::summarize(sentiment);
    if arcs.is_empty() {
        return None;
    }
    let stance_tone = |stance: &str| match stance {
        "supportive" => p.k.c.success.fg,
        "curious" => p.accent(),
        "uncertain" | "skeptical" => p.paused(),
        "concerned" | "frustrated" => p.k.c.danger.fg,
        _ => p.muted(),
    };
    let mut card = col()
        .key("participant-sentiment")
        .w_full()
        .mt(8.0)
        .px(10.0)
        .py(10.0)
        .gap(8.0)
        .radius(p.k.radius.md)
        .fill(p.card_fill())
        .border(p.hair, p.k.c.border_weak)
        .child(
            text("PARTICIPANT SENTIMENT (PRIVATE)")
                .font(p.k.ty.text_xsmall_medium)
                .color(p.muted())
                .help("Stance shifts observed live and used as context for the summary. Never included in exports."),
        );
    for (i, arc) in arcs.iter().enumerate() {
        let who = meeting.speaker_name(Some(arc.speaker));
        let mut header = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                el().size(7.0, 7.0)
                    .radius(3.5)
                    .fill(p.speaker(Some(arc.speaker)))
                    .a11y_hidden(),
            )
            .child(
                text(who)
                    .font(p.k.ty.small_medium)
                    .color(p.strong())
                    .truncate()
                    .shrink(),
            );
        if let Some(role) = &arc.role {
            header = header.child(
                el().px(5.0)
                    .py(1.0)
                    .radius(p.k.radius.sm)
                    .fill(p.k.c.layer_02)
                    .child(
                        text(role.to_lowercase())
                            .font(p.k.ty.text_xsmall_medium)
                            .color(p.muted()),
                    ),
            );
        }
        let mut speaker_col = col()
            .key(format!("sentiment-speaker-{i}"))
            .w_full()
            .gap(4.0)
            .child(header);
        if !arc.points.is_empty() {
            let mut trail = row().w_full().flex_wrap().gap(4.0).center_y();
            for (j, pt) in arc.points.iter().enumerate() {
                if j > 0 {
                    trail = trail.child(
                        text("\u{2192}")
                            .font(p.k.ty.small)
                            .color(p.faint())
                            .a11y_hidden(),
                    );
                }
                let at = pt.at;
                let tone = stance_tone(&pt.stance);
                let label = format!("{} {}", pt.stance, row_time(at.as_secs_f64()));
                let tip = if pt.snippet.is_empty() {
                    format!("Jump to {}", row_time(at.as_secs_f64()))
                } else {
                    format!("{} — \"{}\"", row_time(at.as_secs_f64()), pt.snippet)
                };
                trail = trail.child(
                    row()
                        .key(format!("sentiment-pt-{i}-{j}"))
                        .px(6.0)
                        .py(2.0)
                        .radius(p.k.radius.sm)
                        .fill(p.k.c.layer_02)
                        .cursor(Cursor::Pointer)
                        .help(tip)
                        .on_press(move |ui: &mut Ui, tx: &mut Tx| ui.jump_to(at, tx))
                        .pressable()
                        .child(text(label).font(p.k.ty.small_medium).color(tone)),
                );
            }
            speaker_col = speaker_col.child(trail);
        }
        card = card.child(speaker_col);
    }
    Some(card)
}

/// Ask input box for a saved meeting or project scope.
pub(super) fn ask_field(ui: &Ui, p: Paint, scope: AskScope) -> El {
    let submit_scope = scope.clone();
    let btn_scope = scope.clone();
    let clear_scope = scope.clone();
    let has_turns =
        ui.ask_snapshot().scope.as_ref() == Some(&scope) && !ui.ask_snapshot().turns.is_empty();
    let placeholder = match &scope {
        AskScope::Meeting(_) => "Ask about this meeting…",
        AskScope::Project(_) => "Ask this project…",
        AskScope::All => "Ask across all meetings…",
    };
    let mut bar = row()
        .key("ask-input-row")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            TextInput::new(&ui.ask_input)
                .label("Ask")
                .placeholder(placeholder)
                .on_edit(|ui: &mut Ui| &mut ui.ask_input)
                .on_submit(move |ui: &mut Ui, _| ui.submit_ask(submit_scope.clone()))
                .build(p.k)
                .grow(1.0)
                .key("ask-input"),
        )
        .child(
            Button::new(if ui.ask_snapshot().busy { "…" } else { "Ask" })
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(ui.ask_snapshot().busy || ui.ask_input.text.trim().is_empty())
                .on_press(move |ui: &mut Ui| ui.submit_ask(btn_scope.clone()))
                .build(p.k)
                .pressable()
                .key("ask-submit"),
        );
    if has_turns {
        bar = bar.child(
            Button::new("Clear")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(move |ui: &mut Ui| ui.clear_ask(Some(clear_scope.clone())))
                .build(p.k)
                .pressable()
                .key("ask-clear"),
        );
    }
    bar
}

/// Multi-turn Q&A thread for `scope`.
pub(super) fn ask_tab(ui: &Ui, p: Paint, scope: AskScope) -> Vec<El> {
    let snap = ui.ask_snapshot();
    if snap.scope.as_ref() != Some(&scope) || snap.turns.is_empty() {
        return vec![empty(
            p,
            "Ask a question",
            "Answers are generated locally by Gemma 4 E4B from your transcripts, outcomes, and notes.",
        )];
    }
    snap.turns
        .iter()
        .enumerate()
        .map(|(i, turn)| {
            let mut card = col()
                .key(format!("ask-turn-{i}"))
                .w_full()
                .px(10.0)
                .py(10.0)
                .gap(6.0)
                .radius(p.k.radius.md)
                .fill(p.card_fill())
                .border(p.hair, p.k.c.border_weak)
                .child(
                    text(turn.question.clone())
                        .key(format!("ask-q-{i}"))
                        .font(p.k.ty.ui_medium)
                        .color(p.strong())
                        .wrap(),
                );
            if let Some(err) = &turn.error {
                card = card.child(
                    text(err.clone())
                        .key(format!("ask-err-{i}"))
                        .font(p.k.ty.small)
                        .color(p.k.c.danger.fg)
                        .wrap(),
                );
            } else {
                let body = if turn.answer.is_empty() && turn.streaming {
                    "Thinking…".to_string()
                } else {
                    turn.answer.clone()
                };
                card = card.child(
                    text(body)
                        .key(format!("ask-a-{i}"))
                        .font(p.k.ty.ui)
                        .color(p.text())
                        .wrap(),
                );
            }
            if !turn.citations.is_empty() {
                let mut list = col().w_full().gap(4.0);
                for (ci, cite) in turn.citations.iter().enumerate() {
                    list = list.child(citation_row(p, &scope, i, ci, cite));
                }
                card = card.child(list);
            }
            card
        })
        .collect()
}

fn citation_row(
    p: Paint,
    scope: &AskScope,
    turn_idx: usize,
    cite_idx: usize,
    cite: &AskCitation,
) -> El {
    let c = &p.k.c;
    let same_meeting = matches!(scope, AskScope::Meeting(mid) if cite.meeting == Some(*mid));
    let time = cite
        .at
        .map(|t| row_time(t.as_secs_f64()))
        .unwrap_or_default();
    let meta = if same_meeting {
        match (&cite.speaker, time.is_empty()) {
            (Some(who), false) => format!("{time} · {who}"),
            (None, false) => time.clone(),
            (Some(who), true) => who.clone(),
            (None, true) => "Summary".to_string(),
        }
    } else {
        match (&cite.speaker, time.is_empty()) {
            (Some(who), false) => format!("{} · {who} · {time}", cite.source_title),
            (None, false) => format!("{} · {time}", cite.source_title),
            (Some(who), true) => format!("{} · {who}", cite.source_title),
            (None, true) => cite.source_title.clone(),
        }
    };
    let excerpt = cite.excerpt.trim();
    let meeting = cite.meeting;
    let passage = cite.passage;
    let at = cite.at;
    let interactive = meeting.is_some();
    let mut r = row()
        .key(format!("ask-cite-{turn_idx}-{cite_idx}"))
        .role("button")
        .label(format!("[{}] {meta}", cite.index))
        .w_full()
        .min_w(0.0)
        .px(6.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(p.k.radius.sm)
        .fill(c.layer_01)
        .help(cite.excerpt.clone())
        .child(
            text(format!("[{}]", cite.index))
                .font(p.tabular(p.k.ty.small_medium))
                .color(p.accent())
                .shrink(),
        )
        .child(
            text(meta)
                .font(p.k.ty.small_medium)
                .color(p.strong())
                .truncate()
                .shrink(),
        );
    if same_meeting && !excerpt.is_empty() {
        r = r.child(
            text(excerpt.to_string())
                .font(p.k.ty.small)
                .color(p.faint())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    }
    if interactive {
        r = r
            .hover(c.hover)
            .press(c.pressed)
            .on_press(move |ui: &mut Ui, tx: &mut Tx| {
                if let Some(mid) = meeting {
                    let on_same = ui.page == Page::Meeting(mid)
                        || (ui.page == Page::Live && ui.snapshot.meeting == Some(mid));
                    if on_same {
                        if let Some(t) = at {
                            ui.jump_to(t, tx);
                        } else if ui.page == Page::Meeting(mid) {
                            ui.show_saved_tab(Tab::Summary);
                        }
                    } else {
                        ui.open_meeting(mid, passage);
                        if passage.is_none()
                            && let Some(t) = at
                        {
                            ui.jump_to(t, tx);
                        }
                    }
                }
            })
            .pressable();
    }
    r
}
