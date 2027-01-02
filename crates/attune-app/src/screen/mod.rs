//! The window: the title bar across the top ([`titlebar`]),
//! the sidebar (New meeting, Search and Recents) on the window's deep
//! background beside a raised panel that shows one page, and the status bar
//! along the bottom ([`statusbar`]). The pages:
//!
//! - the live meeting ([`live`]): the speaker beam ([`beam`]); the
//!   transcript as a lazy list that follows the latest words, with a Jump to
//!   latest control once the person scrolls up; the side panel beside it,
//!   with the Live Map's open loops, agenda and topics ([`panel`]); the
//!   topic timeline and the speaker strip along the bottom ([`topics`]);
//!   before a meeting, its type and agenda ([`setup`]), and under them
//!   Import Recordings… and Load Transcript… ([`imports`]);
//! - a saved meeting ([`meeting`]): its final transcript, its speakers to
//!   rename and merge, Copy and Export; its topics in the side panel and
//!   along the bottom;
//! - search across meetings ([`search`]).
//!
//! The library thread (`attune_core::library`) reads every meeting and
//! publishes them; the window shows what it published and sends speaker
//! edits back, as it does with the session.
//!
//! The look is defined in [`crate::style`].
//!
//! What keeps it smooth:
//! - `poll` returns true only when the session published a new revision,
//!   the filter changed, or the person scrolled to or from the latest words.
//! - The level meter, the clock and the beam's shares are live values
//!   ([`crate::meters`], [`beam`]): they repaint without running the view.
//! - Nothing in the view does work beyond building the rows near the
//!   viewport, each memoised on its passage.

mod actions;
mod alert_notice;
mod audio;
mod beam;
mod correct;
pub mod dates;
mod details;
mod imports;
mod live;
mod map_meeting;
mod meeting;
mod outcomes;
mod panel;
mod project;
mod resume;
mod search;
mod setup;
mod sidebar;
pub mod statusbar;
mod titlebar;
mod topics;
mod transcript;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use attune_audio::SystemAudio;
use attune_core::finish::{self, Finisher};
use attune_core::library::{Library, LibrarySnapshot};
use attune_core::publish::Publisher;
use attune_core::session::{Command, Phase, SessionHandle, SessionSnapshot};
use attune_core::store::SpeakerEdit;
use attune_core::transcript::{MeetingId, Passage, PassageId, SpeakerId};
use rune::{Anim, Cx, El, KeyEvent, TextEdit, Titlebar, Tx, Waker, col, row};

use crate::capture::CaptureChoice;
use crate::meters::Meters;
use crate::models::{Downloads, Progress};
use crate::probe::{ProbeStep, ScrollProbe};
use crate::style::{Paint, motion};

pub use actions::{ProjectFilter, StatusFilter};
pub use audio::Shown as AudioExportShown;
pub use beam::{SPEAKING_HOLD, Talk, talk};
pub use dates::Calendar;
pub use meeting::MeetingPage;
pub use outcomes::SummaryView;
pub use panel::Tab;
pub use search::Found;
pub use sidebar::Recent;
pub use transcript::ScrollAt;

/// The window's size at launch, and the size goldens render at.
pub const SIZE: (f32, f32) = (1080.0, 700.0);
/// The smallest the window goes.
pub const MIN_SIZE: (f32, f32) = (860.0, 480.0);
/// The window draws its own title bar (`titlebar`), this tall; Rune keeps
/// the window's buttons over it.
pub const TITLEBAR: Titlebar = Titlebar::new(crate::style::metrics::TITLEBAR_H);

/// Keys tests and scripts address. Rows are `passage-<id>`; a row's text is
/// `text-<id>` and its speaker `speaker-<id>`.
pub mod keys {
    /// The title bar, and in it the meeting's title, its clock, the input
    /// level, the transport's buttons, and the queue badge's counts.
    pub const TITLEBAR: &str = "titlebar";
    pub const TITLE: &str = "title";
    pub const CLOCK: &str = "clock";
    pub const LEVEL: &str = "level";
    pub const RECORD: &str = "record";
    /// On a saved meeting of this app's: Continue in place of Record.
    pub const CONTINUE: &str = "continue";
    /// Continue's sheet (`continue-sheet`, its panel
    /// `continue-sheet-dialog`): the language's and the source's segments,
    /// the Live Map switch, the line that says a
    /// new language transcribes the whole meeting again, Cancel and
    /// Continue.
    pub const CONTINUE_SHEET: &str = "continue-sheet";
    pub const CONTINUE_LANGUAGE: &str = "continue-language";
    pub const CONTINUE_SOURCE: &str = "continue-source";
    pub const CONTINUE_LIVE_MAP: &str = "continue-live-map";
    pub const CONTINUE_RELANGUAGE: &str = "continue-relanguage";
    pub const CONTINUE_CANCEL: &str = "continue-cancel";
    pub const CONTINUE_CONFIRM: &str = "continue-confirm";
    /// The question a saved meeting's More menu's Transcribe Again in
    /// <language>… asks (`transcribe-again-dialog`), with Cancel and
    /// Transcribe Again.
    pub const AGAIN_DIALOG: &str = "transcribe-again-dialog";
    pub const AGAIN_CANCEL: &str = "transcribe-again-cancel";
    pub const AGAIN_CONFIRM: &str = "transcribe-again-confirm";
    pub const PAUSE: &str = "pause";
    pub const RESUME: &str = "resume";
    pub const STOP: &str = "stop";
    pub const QUEUED: &str = "queued";
    pub const ATTENTION: &str = "attention";
    pub const QUEUE_MENU: &str = "queue-menu";
    /// Read-only badge shown while a meeting is active (`source-button`):
    /// the meeting's language and recording mode (e.g. `EN · Call`).
    pub const SOURCE: &str = "source";
    /// Opens the mini window.
    pub const MINI_WINDOW: &str = "mini-window";
    /// The transcript's search: its toggle, and the field it shows; beside
    /// the field, the speaker filter's button `speaker-filter-button` and
    /// its menu's items `speaker-filter-item<i>`: All speakers, a
    /// separator, then each voice in the order it first speaks.
    pub const SEARCH_TOGGLE: &str = "search-toggle";
    pub const FILTER: &str = "filter";
    pub const SPEAKER_FILTER: &str = "speaker-filter";
    /// Hides or shows the sidebar (⌃⌘S).
    pub const SIDEBAR_TOGGLE: &str = "sidebar-toggle";
    pub const SIDE_PANEL_TOGGLE: &str = "side-panel-toggle";
    pub const SIDE_PANEL: &str = "side-panel";
    /// The side panel's tabs (`segment0` Live, `segment1` Map), the
    /// scrolling body under them, "Updating…" while the model works, and
    /// a tab with nothing to show yet.
    pub const PANEL_TABS: &str = "panel-tabs";
    pub const PANEL_BODY: &str = "panel-body";
    /// The side panel closed: a column of its tabs (`strip-tab-loops`, ...,
    /// each badge `strip-tab-loops-badge`).
    pub const PANEL_STRIP: &str = "panel-strip";
    /// Follow the Meeting, over the Map tab.
    pub const FOLLOW_MEETING: &str = "follow-meeting";
    pub const PANEL_UPDATING: &str = "panel-updating";
    pub const PANEL_EMPTY: &str = "panel-empty";
    /// Why the Live Map cannot run or its last update failed; the language
    /// model's download offer, and its Download (or Try again) button.
    pub const MAP_NOTICE: &str = "map-notice";
    pub const MAP_DOWNLOAD: &str = "map-download";
    /// A saved meeting not mapped, in its Map tab: Map Meeting (or Try
    /// again), or how far it has come with Cancel.
    pub const MAP_MEETING_CARD: &str = "map-meeting-card";
    pub const MAP_MEETING: &str = "map-meeting";
    pub const MAP_MEETING_PROGRESS: &str = "map-meeting-progress";
    pub const MAP_MEETING_CANCEL: &str = "map-meeting-cancel";
    /// Map Again in a mapped meeting's Map tab header, and the question it
    /// and the More menu's Map Again… ask (`map-again-dialog`), with Cancel
    /// and Map Again.
    pub const MAP_AGAIN: &str = "map-again";
    pub const MAP_AGAIN_DIALOG: &str = "map-again-dialog";
    pub const MAP_AGAIN_CANCEL: &str = "map-again-cancel";
    pub const MAP_AGAIN_CONFIRM: &str = "map-again-confirm";
    pub const MAP_DOWNLOAD_BUTTON: &str = "map-download-button";
    /// The Live tab: the wrap-up banner, and a card `loop-<id>` per loop,
    /// with `loop-text-<id>`, `loop-status-<id>`, `loop-at-<id>` and, once
    /// closed, `loop-outcome-<id>`.
    pub const WRAP_UP: &str = "wrap-up";
    /// The Map tab: the agenda, a row `agenda-<id>` per item with its
    /// state `agenda-state-<id>`; then the Topics section, a card
    /// `topic-<n>` per topic (`n` counts from 0 in the order they came up),
    /// with `topic-label-<n>`, `topic-length-<n>`, `topic-summary-<n>`,
    /// `topic-now-<n>`, its speakers `topic-speaker-<n>-<i>` and its
    /// visits' times `topic-visit-<n>-<v>`. A saved meeting's panel shows
    /// the same cards.
    pub const AGENDA: &str = "agenda";
    pub const TOPICS: &str = "topics";
    /// A saved meeting's panel: its tabs (`segment0` Topics, `segment1`
    /// Outcomes, `segment2` Summary) under `topics`. Outcomes: a section
    /// `outcome-group-<g>` per kind and a card `outcome-<n>` per outcome
    /// (`n` counts across the groups), with `outcome-title-<n>`,
    /// `outcome-detail-<n>` (owner · due) and the times it was said
    /// `outcome-at-<n>-<i>`. Summary: `summary-section-<n>` per section
    /// shown, with `summary-title-<n>` and `summary-line-<n>-<i>`. Before
    /// they are written, or when that failed: the notice, and Try again.
    pub const OUTCOMES_NOTICE: &str = "outcomes-notice";
    /// Generate summary: under the summary, and in either tab before they
    /// are written or after that failed.
    pub const GENERATE: &str = "generate-summary";
    /// The live Outcomes tab: the action items the meeting before in its
    /// project left open (`carried-over`), its Open button, and per item
    /// `carried-<n>` with `carried-done-<n>`, `carried-title-<n>` and
    /// `carried-owner-<n>`.
    pub const CARRIED_OVER: &str = "carried-over";
    pub const CARRIED_OVER_OPEN: &str = "carried-over-open";
    /// The Outcomes tab's Copy, Accept all, and Send to Reminders (its note
    /// `reminders-notice`), and an outcome's fields: its kind's menu
    /// (`outcome-kind-button`, items `outcome-kind-item<i>`, the core kinds
    /// first), title, owner and due date, the due date spelled out, Save
    /// and Cancel. Its card's menu `outcome-menu-<n>` lists Edit…, Make
    /// action item… (open questions), Send to Reminders (action items, with
    /// Reminders), Accept, Link to existing action…, Remove, as `outcome-menu-<n>-item<i>`.
    pub const COPY_OUTCOMES: &str = "copy-outcomes";
    pub const ACCEPT_ALL_ACTIONS: &str = "accept-all-actions";
    pub const ACCEPT_SKIPPED_NOTICE: &str = "accept-skipped-notice";
    pub const SEND_REMINDERS: &str = "send-reminders";
    pub const REMINDERS_NOTICE: &str = "reminders-notice";
    pub const OUTCOME_KIND: &str = "outcome-kind";
    pub const OUTCOME_FIELD: &str = "outcome-field";
    pub const OUTCOME_OWNER: &str = "outcome-owner";
    pub const OUTCOME_DUE: &str = "outcome-due";
    pub const OUTCOME_DUE_HINT: &str = "outcome-due-hint";
    pub const OUTCOME_SAVE: &str = "outcome-save";
    pub const OUTCOME_CANCEL: &str = "outcome-cancel";
    /// Send to Reminders' dialog: send an item again (`reminder-again`),
    /// or access refused (`reminder-settings`); Cancel.
    pub const REMINDER_DIALOG: &str = "reminder-dialog";
    pub const REMINDER_AGAIN: &str = "reminder-again";
    pub const REMINDER_SETTINGS: &str = "reminder-settings";
    pub const REMINDER_CANCEL: &str = "reminder-cancel";
    /// The saved meeting's type menu in the Summary and Outcomes headers
    /// (`meeting-type-button`, items `meeting-type-item<i>`: built-in types,
    /// then the person's own, then Edit Meeting Types…).
    pub const MEETING_TYPE: &str = "meeting-type";
    /// The Summary tab's format menu (`summary-format-button`, items
    /// `summary-format-item<i>`: built-in formats, then the person's own,
    /// then Edit Summary Formats…), its Copy
    /// menu (`copy-summary-button`, items `copy-summary-item0` Summary and
    /// `copy-summary-item1` Recap, in the tab bar and over an earlier
    /// version), and its note while the summary is written again or after
    /// that failed.
    pub const SUMMARY_FORMAT: &str = "summary-format";
    pub const COPY_SUMMARY: &str = "copy-summary";
    pub const SUMMARY_NOTICE: &str = "summary-notice";
    /// The summary's sections: a section the model wrote has its pencil
    /// `summary-edit-<n>`, and while edited its words in
    /// `summary-field`. History (`summary-history`) lists every version,
    /// newest first, as `summary-version-<n>` (`n` counts from the oldest)
    /// with `summary-version-made-<n>`, `summary-version-when-<n>` and, on
    /// the current one, `summary-version-current-<n>`; a version shows its
    /// sections under `summary-version-title`, `summary-version-detail`
    /// and Restore. `summary-back` goes back a step.
    pub const SUMMARY_FIELD: &str = "summary-field";
    pub const SUMMARY_HISTORY: &str = "summary-history";
    pub const SUMMARY_BACK: &str = "summary-back";
    pub const SUMMARY_RESTORE: &str = "summary-restore";
    /// Writing the summary again over one the person changed: the
    /// question, its Write Again and Cancel.
    pub const SUMMARY_AGAIN_DIALOG: &str = "summary-again-dialog";
    pub const SUMMARY_AGAIN_CONFIRM: &str = "summary-again-confirm";
    pub const SUMMARY_AGAIN_CANCEL: &str = "summary-again-cancel";
    /// The topic timeline along the bottom of the page: a row `lane-<n>`
    /// per topic shown, with its name `lane-label-<n>` and its visits
    /// `lane-visit-<n>-<v>`; Show all topics; the speaker strip, whose
    /// pieces are `who-spoke-<i>`.
    pub const TIMELINE: &str = "timeline";
    pub const ALL_TOPICS: &str = "all-topics";
    pub const SPEAKER_STRIP: &str = "who-spoke";
    /// The new-meeting card on the empty live page (`setup-card`): the
    /// title field; the project's and the type's menus (their buttons
    /// `setup-project-button` and `setup-type-button`, their items
    /// `setup-project-item<i>`, None first then a separator and the
    /// projects by name, and `setup-type-item<i>`: the built-in types,
    /// then the person's own, then Edit Meeting Types…); the language and source segments (`segment<i>`, in
    /// `Language::ALL` and `SystemAudio::ALL` order); More, and in it the
    /// Live Map switch, the alerts, Add item, and
    /// per item `agenda-topic-field-<i>`, `agenda-done-field-<i>`,
    /// `agenda-remove-<i>`; and Record.
    pub const SETUP: &str = "setup";
    pub const SETUP_CARD: &str = "setup-card";
    pub const SETUP_TITLE: &str = "setup-title";
    pub const SETUP_LOCATION: &str = "setup-location";
    pub const SETUP_CONTEXT: &str = "setup-context";
    pub const SETUP_PROJECT: &str = "setup-project";
    pub const SETUP_TYPE: &str = "setup-type";
    pub const SETUP_SUMMARY_FORMAT: &str = "setup-summary-format";
    pub const SETUP_LANGUAGE: &str = "setup-language";
    pub const SETUP_SOURCE: &str = "setup-source";
    pub const SETUP_LIVE_MAP: &str = "setup-live-map";
    pub const SETUP_RECORD: &str = "setup-record";
    /// The source's plain-English description, More, what More holds while
    /// folded, and Edit Rules in Settings… in it.
    pub const SETUP_SOURCE_DESCRIPTION: &str = "setup-source-description";
    pub const SETUP_MORE: &str = "setup-more";
    pub const SETUP_MORE_SUMMARY: &str = "setup-more-summary";
    pub const SETUP_EDIT_RULES: &str = "setup-edit-rules";
    /// The alert rules the next meeting runs: a row `setup-alerts-<i>` per
    /// rule (the type's, then the person's own that are on), its name
    /// `setup-alerts-name-<i>`, its switch `setup-alerts-switch-<i>`
    /// turning it off for that meeting only.
    pub const SETUP_ALERTS: &str = "setup-alerts";
    /// In the card under Record: Import Recordings… and Load
    /// Transcript…; once a recording is chosen, under the card (`imports`)
    /// the list in their place
    /// (`import-list`) with a row `import-row-<i>` per recording in the
    /// order they are joined (its name `import-name-<i>`, when it was
    /// recorded `import-when-<i>`), Add Another…, Cancel and Import; the
    /// import under way (`import-progress`, its text `import-status`);
    /// why the last failed (`import-failure`, `import-dismiss`).
    pub const IMPORTS: &str = "imports";
    pub const IMPORT_RECORDINGS: &str = "import-recordings";
    pub const LOAD_TRANSCRIPT: &str = "load-transcript";
    pub const IMPORT_LIST: &str = "import-list";
    pub const IMPORT_ADD: &str = "import-add";
    pub const IMPORT_CANCEL: &str = "import-cancel";
    pub const IMPORT_START: &str = "import-start";
    pub const IMPORT_PROGRESS: &str = "import-progress";
    pub const IMPORT_FAILURE: &str = "import-failure";
    /// The Notes tab's field (⌘N focuses it), live and on a saved
    /// meeting; each note `note-<n>` (`n` counting from 0 in the order they
    /// were kept, shown newest first), with its time `note-at-<n>` ("After
    /// the meeting" for one added later), words `note-text-<n>` and menu
    /// `note-more-<n>` (Edit… `note-menu-<n>-item0`, Delete `-item1`).
    /// Edit… shows the words in `note-edit-field` with `note-save` and
    /// `note-cancel`.
    pub const NOTE_FIELD: &str = "note-field";
    pub const NOTE_EDIT_FIELD: &str = "note-edit-field";
    pub const NOTE_SAVE: &str = "note-save";
    pub const NOTE_CANCEL: &str = "note-cancel";
    /// An alert under its passage, `alert-<id>-<n>` (`id` the passage's,
    /// `n` counting from 0), and the title bar's count of the live
    /// meeting's alerts.
    pub const ALERTS: &str = "alerts";
    /// The toast that tells a new alert of the live meeting, with Show
    /// (role button, label "Show") and `alert-notice/top/close`.
    pub const ALERT_NOTICE: &str = "alert-notice";
    pub const AGENDA_ADD: &str = "agenda-add";
    /// From Calendar beside Add item (macOS, and tests that give a
    /// calendar), its label what its last press found; the events to pick
    /// from when it found several, `setup-events-item<i>` earliest first.
    pub const SETUP_FROM_CALENDAR: &str = "setup-from-calendar";
    pub const SETUP_EVENTS: &str = "setup-events";
    /// The speaker beam: a card `beam-<n>` per voice (`n` its ID), with
    /// `beam-name-<n>`, `beam-share-<n>` (the percentage) and
    /// `beam-bar-<n>` (its fill `beam-fill-<n>`); `beam-speaking-<n>` shows
    /// on the voice speaking now, `beam-quiet-<n>` on one quiet for eight
    /// minutes or more. From seven voices on, a card is its avatar and
    /// `beam-share-<n>`. Each card opens the voice's menu `voice-<n>` (see
    /// the saved meeting's page), live too, and the voice being renamed
    /// shows `rename-field` in its place. Live, the name prompt: its
    /// button, and the cross that dismisses it for the meeting.
    pub const BEAM: &str = "beam";
    pub const BEAM_LAYOUT_TOGGLE: &str = "beam-layout-toggle";
    pub const NAME_PROMPT: &str = "name-prompt";
    pub const NAME_PROMPT_OPEN: &str = "name-prompt-open";
    pub const NAME_PROMPT_DISMISS: &str = "name-prompt-dismiss";
    /// Dismissible hint next to the saved You coach scorecard when "Your name" is empty.
    pub const COACH_NAME_HINT: &str = "coach-name-hint";
    pub const COACH_NAME_HINT_OPEN: &str = "coach-name-hint-open";
    pub const COACH_NAME_HINT_DISMISS: &str = "coach-name-hint-dismiss";
    /// The status bar: the meeting's state, the passage count, the hints.
    pub const STATUS_BAR: &str = "status-bar";
    pub const PHASE: &str = "phase";
    pub const COUNT: &str = "count";
    pub const HINTS: &str = "hints";
    /// Export Audio… in the status bar: `audio-export-state` says how far
    /// it has come (with `audio-export-progress` and `audio-export-cancel`)
    /// or how it ended (with `audio-export-dismiss`).
    pub const AUDIO_EXPORT: &str = "audio-export";
    pub const AUDIO_EXPORT_STATE: &str = "audio-export-state";
    pub const AUDIO_EXPORT_PROGRESS: &str = "audio-export-progress";
    pub const AUDIO_EXPORT_CANCEL: &str = "audio-export-cancel";
    pub const AUDIO_EXPORT_DISMISS: &str = "audio-export-dismiss";
    pub const TRANSCRIPT: &str = "transcript";
    pub const JUMP: &str = "jump-to-latest";
    pub const EMPTY: &str = "empty";
    /// The band over the transcript while the meeting language's models
    /// download, and its Try again button after a failure.
    pub const DOWNLOAD: &str = "download";
    pub const DOWNLOAD_RETRY: &str = "download-retry";

    /// The sidebar. Its rows: New meeting, Search, then a lazy list: the
    /// sections `section-projects` (with New project, `new-project`) and
    /// `section-recents`, each project `project-<id>` (its name
    /// `project-name-<id>`, its count `project-count-<id>`) and, open, its
    /// meetings `in-project-<id>`; day headers `group-<n>` and meetings
    /// `recent-<id>`. New project shows its name's field
    /// (`new-project-field`) over the list.
    pub const SIDEBAR: &str = "sidebar";
    pub const NEW_MEETING: &str = "nav-new-meeting";
    pub const ACTIONS: &str = "nav-actions";
    pub const SEARCH: &str = "nav-search";
    pub const RECENTS: &str = "recents";
    pub const NEW_PROJECT: &str = "new-project";
    pub const NEW_PROJECT_FIELD: &str = "new-project-field";
    /// A project row's menu (native, on the secondary press): items
    /// `new-meeting`, `edit`, `delete`; a meeting row's: `rename`, its Move
    /// to project submenu, items `move-none`, `move-<project id>` and
    /// `move-new` (New Project…), and `trash` (Move to Trash…). Rename
    /// shows `rename-meeting-field` in the row; Move to Trash… opens
    /// `trash-dialog` (its panel `trash-dialog-dialog`), asking with
    /// Cancel and `trash-confirm`, or saying why it stays with `trash-ok`.
    /// Edit project… and Delete project… open `project-dialog` (its panel
    /// `project-dialog-dialog`): the name, instructions and terms fields, the
    /// capture defaults (`project-defaults`) with Use the card's choices
    /// and Clear, Cancel, and Save or Delete project.
    pub const PROJECT_DIALOG: &str = "project-dialog";
    pub const PROJECT_NAME: &str = "project-name-field";
    pub const PROJECT_INSTRUCTIONS: &str = "project-instructions";
    pub const PROJECT_TERMS: &str = "project-terms";
    pub const PROJECT_DEFAULTS: &str = "project-defaults";
    pub const PROJECT_USE_CARD: &str = "project-use-card";
    pub const PROJECT_CLEAR_DEFAULTS: &str = "project-clear-defaults";
    pub const PROJECT_CANCEL: &str = "project-cancel";
    pub const PROJECT_SAVE: &str = "project-save";
    pub const PROJECT_DELETE: &str = "project-delete";
    pub const RENAME_MEETING: &str = "rename-meeting-field";
    pub const TRASH_DIALOG: &str = "trash-dialog";
    pub const TRASH_CONFIRM: &str = "trash-confirm";
    pub const TRASH_OK: &str = "trash-ok";
    pub const TRASH_DELETE_ACTIONS: &str = "trash-delete-actions";
    pub const TRASH_ACTIONS_NOTE: &str = "trash-actions-note";

    /// A saved meeting's page: its rows are `passage-<id>` as the live
    /// transcript's are, and each voice a beam card `beam-<n>` (`n` the
    /// voice's ID; `beam-talk-<n>` its minutes) whose menu `voice-<n>`
    /// opens from it, its items `voice-<n>-item<i>`: Rename…, Reset name,
    /// then a Merge into item per other voice.
    pub const MEETING_TITLE: &str = "meeting-title";
    pub const MEETING_META: &str = "meeting-meta";
    /// The engines a saved meeting was made with, under its meta line.
    pub const MEETING_ENGINES: &str = "meeting-engines";
    /// The final pass's progress bar beside it, while the pass runs.
    pub const FINAL_PASS_BAR: &str = "final-pass-bar";
    pub const MEETING_TRANSCRIPT: &str = "meeting-transcript";
    pub const COPY: &str = "copy-transcript";
    /// Export's menu: `export-item0` as text, `export-item1` as Markdown,
    /// `export-item2` the outcomes as CSV, and after a separator
    /// `export-item4` Export Audio….
    pub const EXPORT: &str = "export";
    /// The title the outcomes pass suggests for a meeting without one,
    /// under its date line, and its Use button.
    pub const TITLE_SUGGESTION: &str = "title-suggestion";
    pub const TITLE_SUGGESTION_USE: &str = "title-suggestion-use";
    /// The overflow menu: `meeting-more-item0` Hide fillers and repeats,
    /// `meeting-more-item1` Show topic timeline.
    pub const MORE: &str = "meeting-more";
    /// The live page's overflow menu in the title bar, with the same items
    /// (`live-more-item0`, `live-more-item1`), opened by `live-more-button`.
    pub const LIVE_MORE: &str = "live-more";
    /// The project an Attune meeting is filed in: its button
    /// `meeting-project-button`, its items `meeting-project-item<i>` (None
    /// first, then a separator and the projects by name). A Swift meeting
    /// shows its project as `meeting-project`, read only.
    pub const MEETING_PROJECT: &str = "meeting-project";
    /// A saved passage's words in a field, while it is corrected.
    pub const PASSAGE_FIELD: &str = "passage-field";
    pub const RENAME_FIELD: &str = "rename-field";
    pub const RENAME_SAVE: &str = "rename-save";
    pub const RENAME_CANCEL: &str = "rename-cancel";
    /// Why an edit or an export did not happen, with `notice-dismiss`.
    pub const NOTICE: &str = "notice";

    /// The shared meeting details popover, opened from the live page's
    /// title bar or a saved meeting's header (`details-button`,
    /// `details-popover`, its content `details-popover-content`): Title,
    /// Location and Context fields, Cancel and Save.
    pub const DETAILS_BUTTON: &str = "details-button";
    pub const DETAILS_POPOVER: &str = "details-popover";
    pub const DETAILS_TITLE: &str = "details-title";
    pub const DETAILS_LOCATION: &str = "details-location";
    pub const DETAILS_CONTEXT: &str = "details-context";
    pub const DETAILS_SAVE: &str = "details-save";
    pub const DETAILS_CANCEL: &str = "details-cancel";

    /// The search page: the field, and results whose meetings are
    /// `result-<id>` and hits `hit-<id>-<n>`.
    pub const SEARCH_FIELD: &str = "search-field";
    pub const RESULTS: &str = "results";

    /// The Actions page: header, Add action, Open/Completed filters, project
    /// filter, search filter, inline form fields, list and error banner.
    pub const ACTIONS_PAGE: &str = "actions-page";
    pub const ACTIONS_ADD: &str = "actions-add";
    pub const ACTIONS_FILTER_OPEN: &str = "actions-filter-open";
    pub const ACTIONS_FILTER_COMPLETED: &str = "actions-filter-completed";
    pub const ACTIONS_PROJECT_FILTER: &str = "actions-project-filter";
    pub const ACTIONS_SEARCH: &str = "actions-search";
    pub const ACTIONS_LIST: &str = "actions-list";
    pub const ACTIONS_ERROR: &str = "actions-error";
    pub const ACTION_FORM: &str = "action-form";
    pub const ACTION_TITLE: &str = "action-title-field";
    pub const ACTION_OWNER: &str = "action-owner-field";
    pub const ACTION_DUE: &str = "action-due-field";
    pub const ACTION_DUE_HINT: &str = "action-due-hint";
    pub const ACTION_PROJECT: &str = "action-project";
    pub const ACTION_SAVE: &str = "action-save";
    pub const ACTION_CANCEL: &str = "action-cancel";
    /// The "To review" section on the Actions page: empty-state pointer,
    /// collapsible section header, pagination, undo bar, skipped-duplicates
    /// notice, and collapsible Dismissed restore list.
    pub const ACTIONS_EMPTY_REVIEW_HINT: &str = "actions-empty-review-hint";
    pub const ACTIONS_EMPTY_REVIEW_SHOW: &str = "actions-empty-review-show";
    pub const ACTIONS_REVIEW: &str = "actions-review";
    pub const ACTIONS_REVIEW_TOGGLE: &str = "actions-review-toggle";
    pub const ACTIONS_REVIEW_MORE: &str = "actions-review-more";
    pub const ACTIONS_REVIEW_UNDO: &str = "actions-review-undo";
    pub const ACTIONS_REVIEW_UNDO_BUTTON: &str = "actions-review-undo-button";
    pub const ACTIONS_REVIEW_UNDO_CLOSE: &str = "actions-review-undo-close";
    pub const ACTIONS_REVIEW_SKIPPED: &str = "actions-review-skipped";
    pub const ACTIONS_DISMISSED_TOGGLE: &str = "actions-dismissed-toggle";
    pub const ACTIONS_DISMISSED_MORE: &str = "actions-dismissed-more";
    /// Link to existing action dialog opened from a meeting's Outcomes tab.
    pub const LINK_ACTION_DIALOG: &str = "link-action-dialog";
    pub const LINK_ACTION_SEARCH: &str = "link-action-search";
    pub const LINK_ACTION_CANCEL: &str = "link-action-cancel";
}

/// A kit menu that comes in from its trigger: the kit's menus appear at
/// once and only fade out (`menu_anchor` in rune-kit's `overlay.rs`); here
/// each scales and fades in from where it opened on the kit's overlay
/// spring, and leaves quicker ([`Paint::overlay_transition`]).
pub(crate) trait MenuMotion {
    /// Builds the menu at `placement` beside its trigger, its surface into
    /// `layer`, and returns the trigger.
    fn build_moving(self, placement: rune_kit::Placement, p: Paint, layer: &mut Vec<El>) -> El;
}

impl MenuMotion for rune_kit::Menu {
    fn build_moving(self, placement: rune_kit::Placement, p: Paint, layer: &mut Vec<El>) -> El {
        let before = layer.len();
        let trigger = self.placement(placement).build(p.k, layer);
        // An open menu pushes its dismiss scrim, then its surface; these
        // menus have no submenus, so the surface comes last.
        if layer.len() > before
            && let Some(surface) = layer.pop()
        {
            layer.push(surface.transition(p.overlay_transition(placement)));
        }
        trigger
    }
}

/// Where the view last saw the selected side panel tab and sidebar rows,
/// each `[x, y, w, h]` inside the element its marker sits in. A marker is
/// one keyed element under the selection, so when the selection moves the
/// marker springs to its new place (Rune's layout motion) and the labels
/// stay above it; a shared-element flight (`El::matched`) would draw over
/// them while it flies.
#[derive(Clone, Copy, Debug, Default)]
struct Marks {
    /// The side panel's selected tab, in its tab bar.
    tab: Option<[f32; 4]>,
    /// New meeting or Search, in the sidebar's navigation.
    nav: Option<[f32; 4]>,
    /// The open saved meeting's row in Recents, and in its open project,
    /// in the sidebar's scrolling list (unscrolled).
    recent: Option<[f32; 4]>,
    in_project: Option<[f32; 4]>,
}

impl Marks {
    /// Reads the selection's places from the last layout. Each read runs
    /// the view again only when that place moves, never while it springs
    /// (`Cx::layout`).
    fn read(ui: &Ui, cx: &Cx<Ui>) -> Marks {
        let within = |key: &str, parent: &str| {
            let at = cx.layout(key)?;
            let origin = cx.layout(parent)?;
            Some([at[0] - origin[0], at[1] - origin[1], at[2], at[3]])
        };
        let tab = match ui.page {
            Page::Meeting(_) => ui.intelligence.saved_tab,
            Page::Live | Page::Search | Page::Actions => ui.intelligence.tab,
        };
        let (nav, row) = match ui.page {
            Page::Live => (Some(keys::NEW_MEETING), None),
            Page::Actions => (Some(keys::ACTIONS), None),
            Page::Search => (Some(keys::SEARCH), None),
            Page::Meeting(id) => (None, Some(id)),
        };
        Marks {
            tab: ui
                .side_panel
                .then(|| within(tab.key(), keys::PANEL_TABS))
                .flatten(),
            nav: nav.and_then(|key| within(key, "nav")),
            recent: row.and_then(|id| within(&format!("recent-{}", id.0), keys::RECENTS)),
            in_project: row.and_then(|id| within(&format!("in-project-{}", id.0), keys::RECENTS)),
        }
    }
}

/// A count's fill, under its number: keyed by the count, so each new count
/// mounts it again and it swells a little and settles
/// ([`motion::POP`]); under Reduce Motion it just shows. Counts here only
/// go up until they are seen and go.
fn pop(p: Paint, key: &str, count: usize, radius: f32, fill: rune::Color) -> El {
    let pill = rune::el()
        .key(format!("{key}-pop-{count}"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(radius)
        .fill(fill)
        // The fill it replaces is the same, in the same place.
        .transition(rune::Transition::none())
        .a11y_hidden();
    if p.reduced {
        pill
    } else {
        pill.sequence(rune::Sequence::new(motion::POP))
            .motion_intent(rune::MotionIntent::OVERSHOOT)
    }
}

/// `words` that show a count, its digits rolling to a new value: up as it
/// rises, down as it falls (rune-kit's `RollingText`; under Reduce Motion
/// a cross-fade).
fn rolling(key: &str, words: String, count: usize) -> rune_kit::RollingText {
    rune_kit::RollingText::new(key, words)
        .value(count as f64)
        .spring(motion::ROLL)
}

/// What the panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// The meeting the session records, or the empty one before it.
    Live,
    /// The master list of tracked actions across meetings.
    Actions,
    /// A saved meeting, from the library.
    Meeting(MeetingId),
    Search,
}

/// An open menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    /// Meetings waiting for or failed on their final pass.
    Queue,
    /// The new-meeting card's project, type, and summary format.
    SetupProject,
    SetupType,
    SetupSummaryFormat,
    /// From Calendar's events, when it found several.
    SetupEvents,
    /// The project a saved meeting is filed in.
    FileIn,
    Export,
    /// A saved meeting's overflow menu.
    More,
    Voice(attune_core::transcript::SpeakerId),
    /// A speaker card's questions popover.
    Questions(attune_core::transcript::SpeakerId),
    /// The transcript's speaker filter.
    SpeakerFilter,
    /// A saved meeting's outcome card, by its number in the tab.
    Outcome(usize),
    /// The kind in an outcome's fields.
    OutcomeKind,
    /// A live carried-over action item, by its number.
    Carried(usize),
    /// A saved meeting's type menu in the Summary and Outcomes headers.
    SavedMeetingType,
    /// The Summary tab's format.
    SummaryFormat,
    /// The Summary tab's Copy menu (Summary or Recap).
    SummaryCopy,
    /// A live loop's card, by its place in the map's loops.
    Loop(usize),
    /// A note's row in the Notes tab, by its place in the meeting's notes.
    Note(usize),
    /// The Actions page's project filter menu.
    ActionsProjectFilter,
    /// The Actions page's add/edit form project picker.
    ActionFormProject,
    /// A tracked action row's menu on the Actions page.
    Action(attune_core::actions::ActionId),
}

/// Where the transcript is relative to the latest words.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Follow {
    /// At the end: new words keep it there (Rune's `stick_bottom`).
    Latest,
    /// The person scrolled up; new words arrive below without moving it.
    Away,
    /// Jump to latest is gliding back; `offset` is where it was last frame.
    /// Scrolling up again (the offset falling) makes it `Away`.
    Returning { offset: f32 },
}

/// Farther than this from the end, in points, the transcript has left the
/// latest words.
const AWAY: f32 = 32.0;

/// The screen's state: the latest snapshot it drew and what the person did.
pub struct Ui {
    pub snapshot: Arc<SessionSnapshot>,
    session: Option<SessionHandle>,
    /// The level meter and clock the meeting's audio drives.
    pub meters: Meters,
    pub filter: TextEdit,
    /// The filter `shown` was built for.
    applied_filter: String,
    /// Indices into `snapshot.passages` that match the filter, in order.
    shown: Vec<usize>,
    /// The one voice the transcript shows, while search is open (the title
    /// bar's speaker picker).
    speaker_filter: Option<SpeakerId>,
    /// The sidebar shows (⌃⌘S hides it).
    pub sidebar: bool,
    /// Current width (points) of the left sidebar.
    pub sidebar_w: f32,
    /// Where the transcript is scrolled, as the view last reported it.
    scroll: Rc<Cell<ScrollAt>>,
    follow: Follow,
    /// A passage to bring into view at the next poll: a scene that opens
    /// partway up a meeting.
    reveal: Option<PassageId>,
    /// The paint the view was last built with, for rows built after it
    /// (Rune builds lazy rows from state alone).
    paint: Cell<Option<Paint>>,
    /// Where the selected tab and sidebar rows were laid out, as the view
    /// last read them, for the markers that glide to them.
    marks: Cell<Marks>,
    /// Drives a scripted scroll for the frame probe.
    pub probe: Option<ScrollProbe>,
    /// Which other apps the next meeting records, where there is a choice
    /// (macOS). Picking one runs the view again, as any handler does.
    capture: Option<CaptureChoice>,
    /// The meeting whose current recording run has already been checked for
    /// the call recording notice; cleared once the session leaves Recording
    /// and Paused so a later Continue fires again, and never re-fires on
    /// Resume, device changes, or repeat snapshots.
    call_notice_meeting: Option<MeetingId>,
    /// The library thread, to hear from and send speaker edits to.
    library: Option<Library>,
    /// The library as last published.
    pub catalog: Arc<LibrarySnapshot>,
    calendar: Calendar,
    pub page: Page,
    /// Projects and Recents as the sidebar lists them, grouped on
    /// `recents_day`.
    recents: Vec<Recent>,
    /// The projects that list their meetings.
    open_projects: std::collections::HashSet<uuid::Uuid>,
    /// Date groups in Recents whose open/closed state was toggled from default.
    toggled_groups: std::collections::HashSet<String>,
    /// Whether the Archived section at the bottom of the sidebar is expanded.
    archived_open: bool,
    /// Bumped whenever `recents` is rebuilt so the virtual list refreshes.
    recents_version: u64,
    recents_day: i64,
    /// The saved meeting the panel shows, while `page` is one.
    meeting: Option<MeetingPage>,
    /// A voice's new name, while its field shows.
    pub rename: TextEdit,
    /// The voice whose name field shows, and the page it shows on.
    renaming: Option<(Page, SpeakerId)>,
    /// A merge of voices sent and not yet shown (from, into): the merged
    /// voice's card folds into the other's as it goes.
    folding: Option<(SpeakerId, SpeakerId)>,
    /// The meeting whose name prompt the person dismissed.
    name_prompt_dismissed: Option<MeetingId>,
    /// An outcome's title, owner and due date, while its fields show
    /// (`outcome_form`).
    pub outcome_text: TextEdit,
    pub outcome_owner: TextEdit,
    pub outcome_due: TextEdit,
    outcome_form: Option<outcomes::OutcomeForm>,
    /// Send to Reminders' thread, in the app and in tests that give one.
    reminders: Option<crate::reminders::Reminders>,
    /// From Calendar's thread, in the app and in tests that give one.
    events: Option<crate::events::Events>,
    reminder_dialog: Option<outcomes::ReminderDialog>,
    /// The note being typed in the Notes tab, live or saved.
    pub note: TextEdit,
    /// A note's new words, while its field shows.
    pub note_text: TextEdit,
    /// A saved passage's corrected words, while its field shows
    /// ([`correct`]).
    pub passage_text: TextEdit,
    /// A summary section's words, while its field shows ([`outcomes`]).
    pub summary_text: TextEdit,
    /// Writing the summary again over the person's, asked first.
    summary_question: Option<outcomes::SummaryQuestion>,
    /// The note whose words show in a field, by its meeting and as its row
    /// showed it.
    rewriting_note: Option<(MeetingId, attune_core::notes::Note)>,
    /// Transcripts show every word heard, fillers and repeats too, live
    /// and saved. The Live Map reads them cleaned either way.
    pub raw_words: bool,
    /// The topic timeline shows under the transcript.
    pub shows_timeline: bool,
    /// Shared transcript display preferences (synced with Settings › General).
    display: crate::settings::DisplayPrefs,
    display_seen: u64,
    /// Shared Labs preferences (synced with Settings › Labs).
    pub(super) labs: crate::settings::LabsPrefs,
    /// Meeting for which the talk-balance nudge was dismissed.
    pub(super) talk_balance_dismissed: Option<MeetingId>,
    /// Last dismissed live You-coach cue `(meeting, kind)`.
    pub(super) coach_dismissed: Option<(MeetingId, attune_core::coach::CueKind)>,
    /// Local BLE heart-rate monitor (Labs › Biometrics).
    pub(super) ble: Option<crate::biometrics::BleMonitor>,
    /// Last seen BLE monitor state so the status bar repaints when idle too.
    pub(super) ble_snapshot: crate::biometrics::BleSnapshot,
    /// Store used to persist `biometrics.json` when a recording ends.
    ble_store: Option<attune_core::store::MeetingStore>,
    /// Active meeting's live biometric tracker.
    bio_tracker: Option<(MeetingId, attune_core::biometrics::BiometricTracker)>,
    /// Latest live biometric reading for the beam pill.
    pub(super) live_biometrics: Option<attune_core::biometrics::LiveBiometrics>,
    /// Latest live biometric stress cue for You coach.
    pub(super) live_stress_cue: Option<(MeetingId, attune_core::coach::CoachCue)>,
    /// 2-state heartbeat flash (~2 Hz at current BPM) for the heart icon.
    pub(super) heart_beat_on: bool,
    heart_next_toggle: Option<f64>,
    /// Draft question typed into the Ask meetings / Ask project input.
    pub(super) ask_input: TextEdit,
    /// Selected project UUID string for Ask on the Search page (`None` = All meetings).
    pub(super) ask_scope_project: Option<String>,
    /// Auto-applied speaker names sent during the current live meeting
    /// `(meeting, speaker, name, confidence)`, so we don't re-send duplicates.
    pub(super) applied_auto_names:
        std::collections::HashSet<(MeetingId, attune_core::transcript::SpeakerId, String, u8)>,
    /// Speakers manually renamed or cleared during the current live meeting,
    /// so live auto-naming does not override a user's manual clear.
    pub(super) manual_speaker_edits:
        std::collections::HashSet<(MeetingId, attune_core::transcript::SpeakerId)>,
    /// `settings.json`, which keeps the view choices and the meeting type
    /// picked; none in scenes and tests that do not give one.
    settings: Option<std::path::PathBuf>,
    search: search::SearchPage,
    actions: actions::ActionsPage,
    menu: Option<Menu>,
    /// New meeting after a meeting finished: the live page shows an empty
    /// meeting until the next one starts.
    cleared: bool,
    /// The meeting opened after its Stop, so it opens once.
    opened_after_stop: Option<MeetingId>,
    /// The model download thread, in the live app.
    downloads: Option<Downloads>,
    /// The meeting language's models still downloading, as last shown.
    download: Option<Progress>,
    /// The speaker beam's cards and shares, from the snapshot.
    beam: beam::Beam,
    /// Live speaker dashboard is expanded (taller cards with stance, alerts,
    /// loops, and last point) while recording; auto-collapses when stopped.
    pub(super) beam_expanded: bool,
    /// Saved meeting speaker beam is expanded when the person toggles it open.
    pub(super) saved_beam_expanded: bool,
    /// The transcript's search field shows.
    searching: bool,
    /// The side panel shows beside the transcript.
    pub side_panel: bool,
    /// Current width (points) of the right side panel.
    pub side_panel_w: f32,
    /// Saved meetings whose final pass waits or failed, from the library.
    queue: Queue,
    /// The final pass's thread's publication of the meeting it finishes.
    final_pass: Option<Publisher<finish::Progress>>,
    /// Its latest publication.
    finishing: Arc<finish::Progress>,
    /// The Live Map, its tab and the language model's download.
    intelligence: panel::Intelligence,
    /// The live meeting's topics, from the Live Map and the transcript.
    live_topics: Vec<attune_core::topics::Topic>,
    /// The topic timeline shows every topic, not only the last few.
    all_topics: bool,
    /// The topic card a lane showed, pulsing.
    pulse: Option<topics::Pulse>,
    /// A jump's highlight on the passage it landed on.
    flash: Option<transcript::Flash>,
    /// Pending timeline jump re-centres once virtual rows measure and any
    /// side-panel reflow finishes.
    pending_jump: Option<(&'static str, PassageId, Option<f64>)>,
    /// Holds the timeline reader line on the jumped-to row while the scroll
    /// glide settles so unequal row heights don't pull it off the clicked bar.
    jump_lock: Option<(usize, Option<f64>)>,
    /// A new alert told in a toast, for a few seconds.
    alert_notice: Option<alert_notice::AlertNotice>,
    /// Where the reader is, for the line on the timeline.
    reader: topics::Reader,
    /// The Map follows the current topic: its card was on screen last.
    following: bool,
    /// The current topic the Map last followed.
    followed: Option<usize>,
    /// Each tab's count when it last showed, by the meeting on screen: the
    /// closed panel's badges count what came since.
    seen: std::collections::HashMap<(Option<MeetingId>, panel::Tab), usize>,
    /// The probes' invented topics stand in for the Live Map's.
    probe_topics: bool,
    /// The next meeting's type and agenda.
    setup: setup::Setup,
    /// Recordings and transcripts imported from under the card.
    imports: imports::Imports,
    /// Opens and closes the mini window, in the live app.
    mini: Option<MiniWindow>,
    /// The mini window is open: the title bar's button shows it on.
    pub mini_open: bool,
    /// Opens the Settings window, in the live app.
    settings_window: Option<Box<dyn Fn()>>,
    /// Opens Settings directly on Labs › You coach, in the live app.
    coach_settings_window: Option<Box<dyn Fn()>>,
    /// Last seen coach name hint visibility, so changes in Settings redraw this window.
    coach_name_hint_seen: bool,
    /// Opens the Meeting Types window, in the live app.
    types_window: Option<Box<dyn Fn()>>,
    formats_window: Option<Box<dyn Fn()>>,
    /// Continue's sheet, while it shows.
    continue_sheet: Option<resume::Sheet>,
    /// Transcribe Again's question, while it shows: the meeting and the
    /// language.
    again_question: Option<(MeetingId, attune_core::language::Language)>,
    /// What Transcribe Again runs through, in the live app.
    retranscribe: Option<resume::Retranscribe>,
    /// Shows this window, restored and in front, in the live app: what a
    /// click on the Dock icon does ([`on_reopen`]).
    window: Option<Box<dyn Fn()>>,
    /// The shared meeting details popover, while it is open.
    details: Option<details::DetailsEditor>,
    /// A new project's name, while the sidebar's field shows.
    pub new_project: Option<TextEdit>,
    /// The meeting New Project… in its Move to project files in the
    /// project it makes.
    new_project_files: Option<MeetingId>,
    /// A meeting's new title, while its sidebar row shows the field.
    pub meeting_title: TextEdit,
    /// The meeting whose row shows its title's field, and whether the row
    /// is the one under its project.
    retitling: Option<(MeetingId, bool)>,
    /// Puts a meeting's package in the Trash; none offers no Move to Trash…
    trash: Option<attune_core::store::Trash>,
    /// The meeting sent to the Trash, its title before removal, and the
    /// library's failed edit seen then, so the next publication knows whether
    /// it went, stayed, or hit a partial failure deleting actions.
    trashing: Option<(MeetingId, String, u64)>,
    /// Edit project…, Delete project… or Move to Trash…, while it shows.
    project_dialog: Option<project::ProjectDialog>,
    /// Map Meeting on a saved meeting no Live Map heard.
    map_meeting: map_meeting::MapMeeting,
    /// Edits a field no longer there would go to (a closed dialog's).
    spare_edit: TextEdit,
    /// Notifications and the Dock icon's signals, in the live app.
    notifier: Option<crate::notify::Notifier>,
    /// This window has focus ([`on_focus`]): the person looks at it.
    focused: bool,
    /// True once macOS reports this window lost focus: pauses live meter
    /// bar repaints while recording in the background behind another app.
    backgrounded: bool,
    /// A click on a notification that came before the library's first
    /// read listed its meeting: one that launched the app.
    notified: Option<crate::notify::Opens>,
    /// Export Audio…'s export under way, or how the last one ended.
    audio_export: Option<audio::AudioExport>,
    /// What wakes the window as an export moves on, from `setup`.
    audio_waker: Option<Waker>,
}

/// The mini window's controls, from the live app.
struct MiniWindow {
    open: Box<dyn Fn()>,
    close: Box<dyn Fn()>,
}

/// The library's own meetings whose final pass is still to run, and those
/// whose final pass failed: the title bar's badge. The Swift Attune's are
/// read only, so they never wait here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Queue {
    waiting: usize,
    failed: usize,
}

impl Queue {
    fn of(catalog: &LibrarySnapshot) -> Queue {
        use attune_core::meeting::{Origin, Status};
        let mut queue = Queue::default();
        for meeting in catalog.meetings.iter() {
            if meeting.origin != Origin::Attune {
                continue;
            }
            match meeting.status {
                Status::Live | Status::Interrupted => queue.waiting += 1,
                Status::Failed(_) => queue.failed += 1,
                Status::Recording | Status::Final => {}
            }
        }
        queue
    }
}

impl Ui {
    /// The screen of a running session: it shows what the session publishes,
    /// sends it the controls' commands, and binds `meters`, which the
    /// meeting's audio drives.
    pub fn new(session: SessionHandle, meters: Meters) -> Self {
        let snapshot = session.publisher().latest();
        Self::build(snapshot, Some(session), meters)
    }

    /// A still screen of one snapshot, for scenes and goldens: the macOS
    /// window, so with the capture choice at its default.
    pub fn showing(snapshot: SessionSnapshot) -> Self {
        Self::build(Arc::new(snapshot), None, Meters::new())
            .offering(CaptureChoice::new(SystemAudio::AllApps))
    }

    /// Offers the choice of what else to record beside the microphone.
    pub fn offering(mut self, capture: CaptureChoice) -> Self {
        self.capture = Some(capture);
        self
    }

    /// What else the next meeting records, if there is a choice.
    pub fn capture(&self) -> Option<SystemAudio> {
        self.capture.as_ref().map(CaptureChoice::get)
    }

    fn choose_capture(&mut self, choice: SystemAudio) {
        if let Some(capture) = &self.capture {
            capture.set(choice);
        }
    }

    fn build(
        snapshot: Arc<SessionSnapshot>,
        session: Option<SessionHandle>,
        meters: Meters,
    ) -> Self {
        let call_notice_meeting = matches!(snapshot.phase, Phase::Recording | Phase::Paused)
            .then_some(snapshot.meeting)
            .flatten();
        let mut ui = Ui {
            snapshot,
            session,
            meters,
            filter: TextEdit::new(""),
            applied_filter: String::new(),
            shown: Vec::new(),
            speaker_filter: None,
            sidebar: true,
            sidebar_w: crate::style::metrics::SIDEBAR_W,
            scroll: Rc::default(),
            follow: Follow::Latest,
            reveal: None,
            paint: Cell::new(None),
            marks: Cell::default(),
            probe: None,
            capture: None,
            call_notice_meeting,
            library: None,
            catalog: Arc::default(),
            calendar: Calendar::system(),
            page: Page::Live,
            recents: Vec::new(),
            open_projects: Default::default(),
            toggled_groups: Default::default(),
            archived_open: false,
            recents_version: 0,
            recents_day: 0,
            meeting: None,
            rename: TextEdit::new(""),
            renaming: None,
            folding: None,
            name_prompt_dismissed: None,
            outcome_text: TextEdit::new(""),
            outcome_owner: TextEdit::new(""),
            outcome_due: TextEdit::new(""),
            outcome_form: None,
            reminders: None,
            events: None,
            reminder_dialog: None,
            note: TextEdit::new(""),
            note_text: TextEdit::new(""),
            passage_text: TextEdit::new(""),
            summary_text: TextEdit::new(""),
            summary_question: None,
            rewriting_note: None,
            raw_words: false,
            shows_timeline: true,
            display: crate::settings::DisplayPrefs::default(),
            display_seen: 0,
            labs: crate::settings::LabsPrefs::default(),
            talk_balance_dismissed: None,
            coach_dismissed: None,
            ble: None,
            ble_snapshot: crate::biometrics::BleSnapshot::default(),
            ble_store: None,
            bio_tracker: None,
            live_biometrics: None,
            live_stress_cue: None,
            heart_beat_on: false,
            heart_next_toggle: None,
            ask_input: TextEdit::new(""),
            ask_scope_project: None,
            applied_auto_names: std::collections::HashSet::new(),
            manual_speaker_edits: std::collections::HashSet::new(),
            settings: None,
            search: search::SearchPage::default(),
            actions: actions::ActionsPage::default(),
            menu: None,
            cleared: false,
            opened_after_stop: None,
            downloads: None,
            download: None,
            beam: beam::Beam::default(),
            beam_expanded: true,
            saved_beam_expanded: false,
            searching: false,
            side_panel: false,
            side_panel_w: crate::style::metrics::SIDE_PANEL_W,
            queue: Queue::default(),
            final_pass: None,
            finishing: Arc::default(),
            intelligence: panel::Intelligence::default(),
            live_topics: Vec::new(),
            all_topics: false,
            pulse: None,
            flash: None,
            pending_jump: None,
            jump_lock: None,
            alert_notice: None,
            reader: Default::default(),
            following: true,
            followed: None,
            seen: Default::default(),
            probe_topics: false,
            setup: setup::Setup::default(),
            imports: imports::Imports::default(),
            mini: None,
            mini_open: false,
            settings_window: None,
            coach_settings_window: None,
            coach_name_hint_seen: false,
            types_window: None,
            formats_window: None,
            continue_sheet: None,
            again_question: None,
            retranscribe: None,
            window: None,
            details: None,
            new_project: None,
            new_project_files: None,
            meeting_title: TextEdit::default(),
            retitling: None,
            trash: None,
            trashing: None,
            project_dialog: None,
            map_meeting: Default::default(),
            spare_edit: TextEdit::default(),
            notifier: None,
            focused: false,
            backgrounded: false,
            notified: None,
            audio_export: None,
            audio_waker: None,
        };
        // After a meeting, what it came to first.
        ui.intelligence.saved_tab = panel::Tab::Summary;
        ui.took_snapshot();
        ui
    }

    /// Shares experimental Labs toggles with the Settings window.
    pub fn with_labs(mut self, labs: crate::settings::LabsPrefs) -> Self {
        self.coach_name_hint_seen = labs.should_show_coach_name_hint();
        self.labs = labs;
        self
    }

    /// Replaces the Labs preferences in place, for scenes and tests.
    pub fn set_labs(&mut self, labs: crate::settings::LabsPrefs) {
        self.coach_name_hint_seen = labs.should_show_coach_name_hint();
        self.labs = labs;
    }

    /// Connects the local BLE heart-rate monitor (Labs › Biometrics) and the
    /// meeting store where `biometrics.json` is saved when recording stops.
    pub fn with_biometrics(
        mut self,
        ble: crate::biometrics::BleMonitor,
        store: Option<attune_core::store::MeetingStore>,
    ) -> Self {
        self.ble_snapshot = ble.snapshot();
        self.ble = Some(ble);
        self.ble_store = store;
        self
    }

    /// Latest live biometric reading for the current recording (falling back to
    /// the connected BLE sensor's live BPM before the first recorded bucket).
    pub(super) fn current_biometrics(&self) -> Option<attune_core::biometrics::LiveBiometrics> {
        if !self.labs.biometrics() {
            return None;
        }
        if let Some(live) = &self.live_biometrics {
            return Some(live.clone());
        }
        let snap = self.ble.as_ref()?.snapshot();
        let bpm = snap.live_bpm?;
        Some(attune_core::biometrics::LiveBiometrics {
            device: snap
                .connected_name
                .unwrap_or_else(|| "Heart rate sensor".into()),
            bpm,
            baseline_bpm: None,
            delta_bpm: 0,
            rmssd_ms: snap.live_rmssd_ms,
            stress: attune_core::biometrics::StressLevel::Calm,
        })
    }

    /// 2-state heartbeat flash driven by the live BPM (`60 / bpm` period,
    /// 140 ms pulse). Costs ~2 frames/sec while streaming and 0 when idle.
    fn tick_heartbeat(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let bpm = if self.labs.biometrics() {
            self.live_biometrics
                .as_ref()
                .map(|b| b.bpm)
                .or(self.ble_snapshot.live_bpm)
        } else {
            None
        };
        let Some(bpm) = bpm else {
            self.heart_next_toggle = None;
            return std::mem::replace(&mut self.heart_beat_on, false);
        };
        let period = (60.0 / f64::from(bpm)).clamp(0.28, 2.0);
        const FLASH_SECS: f64 = 0.14;
        let off_secs = (period - FLASH_SECS).max(0.14);
        match self.heart_next_toggle {
            None => {
                self.heart_beat_on = true;
                self.heart_next_toggle = Some(clock + FLASH_SECS);
                tx.wake_after(std::time::Duration::from_secs_f64(FLASH_SECS));
                true
            }
            Some(at) if clock >= at => {
                self.heart_beat_on = !self.heart_beat_on;
                let wait = if self.heart_beat_on {
                    FLASH_SECS
                } else {
                    off_secs
                };
                self.heart_next_toggle = Some(clock + wait);
                tx.wake_after(std::time::Duration::from_secs_f64(wait));
                true
            }
            Some(at) => {
                tx.wake_after(std::time::Duration::from_secs_f64((at - clock).max(0.01)));
                false
            }
        }
    }

    /// Live recorded biometric samples and baseline for the bottom timeline.
    pub(super) fn live_biometric_samples(
        &self,
    ) -> (&[attune_core::biometrics::BiometricSample], Option<u16>) {
        if !self.labs.biometrics() {
            return (&[], None);
        }
        match &self.bio_tracker {
            Some((id, tracker)) if self.snapshot.meeting == Some(*id) => {
                (tracker.samples(), tracker.baseline_bpm())
            }
            _ => (&[], None),
        }
    }

    /// Drains live BLE HR readings into the active meeting's tracker, emits
    /// `StressSpike` coaching cues, and saves `biometrics.json` on stop.
    fn refresh_biometrics(&mut self) -> bool {
        let Some(ble) = &self.ble else {
            return false;
        };
        let mut changed = false;
        let snap = ble.snapshot();
        if snap != self.ble_snapshot {
            self.ble_snapshot = snap;
            changed = true;
        }
        let readings = ble.drain_measurements();
        let active_meeting = matches!(
            self.snapshot.phase,
            Phase::Preparing | Phase::Recording | Phase::Paused
        )
        .then_some(self.snapshot.meeting)
        .flatten();

        // Flush previous meeting's tracker if recording ended or switched meetings.
        let should_flush = self
            .bio_tracker
            .as_ref()
            .is_some_and(|(id, _)| active_meeting != Some(*id));
        if should_flush && let Some((prev_id, tracker)) = self.bio_tracker.take() {
            if let Some(saved) = tracker.finish()
                && let Some(store) = &self.ble_store
            {
                if let Err(err) = store.save_biometrics(prev_id, &saved) {
                    eprintln!("attune-app: could not save biometrics.json: {err}");
                } else if let Some(library) = &self.library {
                    library.refresh();
                }
            }
            if self.live_biometrics.take().is_some() {
                changed = true;
            }
            if self.live_stress_cue.take().is_some() {
                changed = true;
            }
        }

        let Some(meeting_id) = active_meeting else {
            return changed;
        };
        if readings.is_empty() {
            return changed;
        }

        let now_secs = self
            .snapshot
            .passages
            .last()
            .map_or(0.0, |p| p.end.as_secs_f64())
            .max(self.meters.elapsed_secs());
        let at = attune_core::time::StreamTime::from_secs_f64(now_secs);

        let tracker = match &mut self.bio_tracker {
            Some((_, t)) => t,
            slot => {
                let first_name = readings
                    .first()
                    .map_or_else(|| "Heart rate sensor".into(), |(n, _)| n.clone());
                &mut slot
                    .insert((
                        meeting_id,
                        attune_core::biometrics::BiometricTracker::new(first_name),
                    ))
                    .1
            }
        };

        for (device_name, m) in readings {
            tracker.set_device(device_name);
            let live = tracker.record(at, &m);
            if self.live_biometrics.as_ref() != Some(&live) {
                self.live_biometrics = Some(live);
                changed = true;
            }
        }

        let cfg = self.labs.coach_config();
        if self.labs.coach() && cfg.stress_spike {
            let cooldown = std::time::Duration::from_secs(u64::from(cfg.cooldown_mins) * 60);
            if let Some(cue) = tracker.check_stress_cue(at, cooldown) {
                self.live_stress_cue = Some((meeting_id, cue));
                changed = true;
            }
        }

        changed
    }

    /// Shared experimental Labs toggles.
    pub fn labs(&self) -> &crate::settings::LabsPrefs {
        &self.labs
    }

    /// Dismisses the talk-balance nudge for the current live meeting.
    pub(super) fn dismiss_talk_balance(&mut self) {
        self.talk_balance_dismissed = self.snapshot.meeting;
    }

    /// Shares transcript display preferences with the Settings window.
    pub fn with_display(mut self, display: crate::settings::DisplayPrefs) -> Self {
        self.raw_words = !display.hide_fillers();
        self.shows_timeline = display.shows_timeline();
        self.display_seen = display.revision();
        self.display = display;
        self
    }

    /// The view choices and the meeting type the person last picked, as
    /// `settings.json` at `path` keeps them, saving each change they make
    /// after.
    pub fn with_settings(mut self, path: std::path::PathBuf) -> Self {
        let saved = crate::settings::Settings::load(&path);
        self.raw_words = !saved.hide_fillers.unwrap_or(true);
        self.shows_timeline = saved.timeline.unwrap_or(true);
        self.setup.more = saved.more_open.unwrap_or(false);
        if let Some(w) = saved.sidebar_width {
            self.set_sidebar_w(f32::from(w));
        }
        if let Some(w) = saved.side_panel_width {
            self.set_side_panel_w(f32::from(w));
        }
        if let Some(id) = &saved.meeting_type {
            self.choose_meeting_type(self.meeting_type(id).unwrap_or_default());
        }
        if let Some(id) = &saved.summary_format {
            self.setup.summary_format = self.summary_format(id).unwrap_or_default();
            self.setup.changed = true;
        }
        self.settings = Some(path);
        self
    }

    /// Changes `settings.json` with `change`, reporting a failure.
    fn remember(&self, what: &str, change: impl FnOnce(&mut crate::settings::Settings)) {
        if let Some(path) = &self.settings
            && let Err(error) = crate::settings::Settings::update(path, change)
        {
            eprintln!(
                "attune-app: could not save {what} in {}: {error}",
                path.display()
            );
        }
    }

    pub(super) fn set_sidebar_w(&mut self, w: f32) {
        self.sidebar_w = w.clamp(
            crate::style::metrics::SIDEBAR_MIN_W,
            crate::style::metrics::SIDEBAR_MAX_W,
        );
    }

    pub(super) fn save_sidebar_w(&self) {
        let w = self.sidebar_w.round() as u16;
        self.remember("sidebar width", |s| s.sidebar_width = Some(w));
    }

    pub(super) fn set_side_panel_w(&mut self, w: f32) {
        self.side_panel_w = w.clamp(
            crate::style::metrics::SIDE_PANEL_MIN_W,
            crate::style::metrics::SIDE_PANEL_MAX_W,
        );
    }

    pub(super) fn save_side_panel_w(&self) {
        let w = self.side_panel_w.round() as u16;
        self.remember("side panel width", |s| s.side_panel_width = Some(w));
    }

    /// Hide fillers and repeats, on or off, remembered.
    pub fn toggle_fillers(&mut self) {
        self.menu = None;
        self.raw_words = !self.raw_words;
        let hide = !self.raw_words;
        self.display.set_hide_fillers(hide);
        self.display_seen = self.display.revision();
        self.remember("Hide fillers and repeats", |s| s.hide_fillers = Some(hide));
    }

    /// Show topic timeline, on or off, remembered.
    pub fn toggle_timeline(&mut self) {
        self.menu = None;
        self.shows_timeline = !self.shows_timeline;
        let shown = self.shows_timeline;
        self.display.set_shows_timeline(shown);
        self.display_seen = self.display.revision();
        self.remember("the timeline choice", |s| s.timeline = Some(shown));
    }

    /// Posts a macOS notification for a live alert when Attune is unfocused.
    pub(super) fn notify_live_alert(
        &mut self,
        meeting: MeetingId,
        alert: &attune_core::alerts::Alert,
    ) {
        let title = if self.snapshot.details.title.trim().is_empty() {
            "Live meeting".to_string()
        } else {
            self.snapshot.details.title.clone()
        };
        if let Some(notifier) = &mut self.notifier {
            notifier.notify_alert(
                meeting,
                &title,
                &alert.rule,
                alert.detail().unwrap_or(&alert.when),
                self.focused,
            );
        }
    }

    /// The title bar's mini window button and ⇧⌘M call `open` and
    /// minimise this window;
    /// pressed again, or when this window comes back ([`on_focus`]), they
    /// call `close`.
    pub fn with_mini_window(
        mut self,
        open: impl Fn() + 'static,
        close: impl Fn() + 'static,
    ) -> Self {
        self.mini = Some(MiniWindow {
            open: Box::new(open),
            close: Box::new(close),
        });
        self
    }

    /// The app menu's Settings… (⌘,) calls `open`, which shows the Settings
    /// window the status item's Settings… opens.
    pub fn with_settings_window(mut self, open: impl Fn() + 'static) -> Self {
        self.settings_window = Some(Box::new(open));
        self
    }

    /// Opens Settings directly on Labs › You coach from the coach name hint.
    pub fn with_coach_settings_window(mut self, open: impl Fn() + 'static) -> Self {
        self.coach_settings_window = Some(Box::new(open));
        self
    }

    /// The type menu's Edit Meeting Types… calls `open`, which shows the
    /// Meeting Types window.
    pub fn with_types_window(mut self, open: impl Fn() + 'static) -> Self {
        self.types_window = Some(Box::new(open));
        self
    }

    /// The format menu's Edit Summary Formats… calls `open`, which shows the
    /// Summary Formats window.
    pub fn with_formats_window(mut self, open: impl Fn() + 'static) -> Self {
        self.formats_window = Some(Box::new(open));
        self
    }

    /// A click on the Dock icon calls `open`, which shows this window,
    /// restored and in front ([`on_reopen`]).
    pub fn with_window(mut self, open: impl Fn() + 'static) -> Self {
        self.window = Some(Box::new(open));
        self
    }

    /// Signals through `notifier` when a meeting's final transcript or
    /// outcomes finish, and opens what a click on its notification asks.
    pub fn with_notifier(mut self, notifier: crate::notify::Notifier) -> Self {
        self.notifier = Some(notifier);
        self
    }

    /// The saved meeting the person looks at: on screen in this window,
    /// which has focus.
    fn looking_at(&self) -> Option<MeetingId> {
        match self.page {
            Page::Meeting(id) if self.focused => Some(id),
            _ => None,
        }
    }

    /// Hands the notifier what the window shows, and opens what a click
    /// on a notification asks for. True when the view must run again.
    fn signal(&mut self) -> bool {
        let looking_at = self.looking_at();
        let Some(notifier) = &mut self.notifier else {
            return false;
        };
        let clicked = notifier.poll(&self.catalog, &self.finishing, looking_at);
        let Some(opens) = clicked.or_else(|| self.notified.take()) else {
            return false;
        };
        if opens.pass != crate::notify::Pass::CallNotice
            && !self.catalog.loaded
            && self.catalog.meeting(opens.meeting).is_none()
        {
            self.notified = Some(opens);
            return false;
        }
        self.open_notified(opens);
        true
    }

    /// A click on a notification: the window comes forward on the
    /// meeting, at the Summary tab for its outcomes, or on the live meeting
    /// page for a call recording notice.
    fn open_notified(&mut self, opens: crate::notify::Opens) {
        if opens.pass == crate::notify::Pass::CallNotice {
            self.page = Page::Live;
        } else if self.catalog.meeting(opens.meeting).is_some() {
            self.open_meeting(opens.meeting, None);
            if let Some(tab) = opens.tab() {
                self.intelligence.saved_tab = tab;
                self.side_panel = true;
            }
        }
        if let Some(open) = &self.window {
            open();
        }
    }

    /// Opens the Settings window, if there is one.
    pub fn show_settings(&mut self) {
        if let Some(open) = &self.settings_window {
            open();
        }
    }

    /// Opens Settings directly on Labs › You coach, falling back to `show_settings`.
    pub fn show_coach_settings(&mut self) {
        if let Some(open) = &self.coach_settings_window {
            open();
        } else {
            self.show_settings();
        }
    }

    /// Opens the Meeting Types window, if there is one.
    pub fn show_meeting_types(&mut self) {
        self.menu = None;
        if let Some(open) = &self.types_window {
            open();
        }
    }

    /// Whether there is a Meeting Types window to open.
    pub(super) fn has_types_window(&self) -> bool {
        self.types_window.is_some()
    }

    /// Opens the Summary Formats window, if there is one.
    pub fn show_summary_formats(&mut self) {
        self.menu = None;
        if let Some(open) = &self.formats_window {
            open();
        }
    }

    /// Whether there is a Summary Formats window to open.
    pub(super) fn has_formats_window(&self) -> bool {
        self.formats_window.is_some()
    }

    pub(super) fn ensure_types_window_for_scene(&mut self) {
        if self.types_window.is_none() {
            self.types_window = Some(Box::new(|| {}));
        }
    }

    pub(super) fn ensure_formats_window_for_scene(&mut self) {
        if self.formats_window.is_none() {
            self.formats_window = Some(Box::new(|| {}));
        }
    }

    /// Opens the mini window, if there is one, and minimises this window.
    pub fn open_mini(&mut self, tx: &mut Tx) {
        if let Some(mini) = &self.mini {
            (mini.open)();
            self.mini_open = true;
            tx.minimize();
        }
    }

    /// Closes the mini window, if it is open.
    fn close_mini(&mut self) {
        if let Some(mini) = self.mini.as_ref().filter(|_| self.mini_open) {
            (mini.close)();
        }
        self.mini_open = false;
    }

    /// The title bar's button and ⇧⌘M: the mini window opens, or closes
    /// when it is open.
    fn toggle_mini(&mut self, tx: &mut Tx) {
        if self.mini_open {
            self.close_mini();
        } else {
            self.open_mini(tx);
        }
    }

    /// Lists the library's meetings in the sidebar and sends it the
    /// person's speaker edits.
    pub fn with_library(mut self, library: Library) -> Self {
        self.catalog = library.publisher().latest();
        self.library = Some(library);
        self.regroup();
        self
    }

    /// Shows how far `finisher` has come with the meeting it finishes, on
    /// that meeting's page.
    pub fn with_finisher(mut self, finisher: &Finisher) -> Self {
        self.finishing = finisher.progress().latest();
        self.final_pass = Some(finisher.progress().clone());
        self
    }

    /// Shows `progress` as the final pass's, for scenes.
    pub fn show_finishing(&mut self, progress: finish::Progress) {
        self.finishing = Arc::new(progress);
    }

    /// The final pass's share of `id`'s recording transcribed, 0 to 100:
    /// `Some(None)` while it is under way before the share is known, `None`
    /// while it is not on `id`.
    fn finishing(&self, id: MeetingId) -> Option<Option<u8>> {
        self.finishing
            .working
            .filter(|(meeting, _)| *meeting == id)
            .map(|(_, share)| share)
    }

    /// Takes the final pass's latest publication. True when it changed.
    fn refresh_finishing(&mut self) -> bool {
        let Some(latest) = self.final_pass.as_ref().map(Publisher::latest) else {
            return false;
        };
        let changed = latest.revision != self.finishing.revision;
        self.finishing = latest;
        changed
    }

    /// Shows how far `downloads` has come with the meeting language's
    /// models, while any is missing.
    pub fn with_downloads(mut self, downloads: Downloads) -> Self {
        self.download = downloads.progress(self.snapshot.language);
        self.downloads = Some(downloads);
        self
    }

    /// Shows `progress` as the models' download, for scenes.
    pub fn show_download(&mut self, progress: Option<Progress>) {
        self.download = progress;
    }

    /// The models' download the window shows, if any.
    pub fn download(&self) -> Option<&Progress> {
        self.download.as_ref()
    }

    /// Takes the download's latest progress for the meeting language. True
    /// when it changed.
    pub(super) fn refresh_download(&mut self) -> bool {
        let Some(downloads) = &self.downloads else {
            return false;
        };
        let latest = downloads.progress(self.snapshot.language);
        let changed = latest != self.download;
        self.download = latest;
        changed
    }

    /// Try again / Download: moves what the meeting language needs to the
    /// front of the queue.
    fn retry_download(&mut self) {
        if let Some(downloads) = &self.downloads {
            downloads.fetch(&downloads.needs(self.snapshot.language));
            self.refresh_download();
            self.refresh_map();
        }
    }

    /// Reads dates in `calendar`'s time: scenes fix the day and the zone.
    pub fn with_calendar(mut self, calendar: Calendar) -> Self {
        self.calendar = calendar;
        self.regroup();
        self
    }

    /// Shows `catalog` as the library's next publication. For scenes and
    /// tests without a library thread.
    pub fn show_library(&mut self, mut catalog: LibrarySnapshot) {
        catalog.revision = self.catalog.revision + 1;
        self.catalog = Arc::new(catalog);
        self.library_changed();
    }

    /// The sidebar's Recents, top to bottom.
    pub fn recents(&self) -> &[Recent] {
        &self.recents
    }

    /// The saved meeting on screen, if the panel shows one.
    pub fn meeting(&self) -> Option<&MeetingPage> {
        self.meeting
            .as_ref()
            .filter(|_| matches!(self.page, Page::Meeting(_)))
    }

    /// Opens a saved meeting, scrolled to passage `at` if given. The
    /// meeting the session is recording opens as the live page.
    pub fn open_meeting(&mut self, id: MeetingId, at: Option<PassageId>) {
        self.menu = None;
        self.details = None;
        if self.snapshot.phase.is_active() && self.snapshot.meeting == Some(id) {
            self.page = Page::Live;
            return;
        }
        self.page = Page::Meeting(id);
        self.meeting = Some(MeetingPage::new(id, &self.catalog, at));
    }

    /// The transcript's search open with `query` typed: for scenes.
    pub(crate) fn search_transcript(&mut self, query: &str) {
        self.searching = true;
        self.filter = TextEdit::new(query);
        self.apply_filter();
    }

    /// The overflow menu open (the live page's or the saved meeting's), as
    /// a press on its button opens it: for scenes.
    pub(crate) fn open_more_menu(&mut self) {
        self.menu = Some(Menu::More);
    }

    /// A saved meeting's Export menu open: for scenes.
    pub(crate) fn open_export_menu(&mut self) {
        self.menu = Some(Menu::Export);
    }

    /// The new-meeting card's project menu open: for scenes.
    pub(crate) fn open_setup_project_menu(&mut self) {
        self.menu = Some(Menu::SetupProject);
    }

    /// The card's type menu open, with Edit Meeting Types… in it as the
    /// live app has it: for scenes.
    pub(crate) fn open_setup_type_menu(&mut self) {
        self.ensure_types_window_for_scene();
        self.menu = Some(Menu::SetupType);
    }

    /// The card's summary format menu open, with Edit Summary Formats… in it
    /// as the live app has it: for scenes.
    pub(crate) fn open_setup_format_menu(&mut self) {
        self.ensure_formats_window_for_scene();
        self.menu = Some(Menu::SetupSummaryFormat);
    }

    /// A saved meeting's project menu open: for scenes.
    pub(crate) fn open_meeting_project_menu(&mut self) {
        self.menu = Some(Menu::FileIn);
    }

    /// Opens a voice's menu on the meeting page, as a press on its chip
    /// does: for scenes.
    pub(crate) fn open_voice_menu(&mut self, voice: attune_core::transcript::SpeakerId) {
        self.menu = Some(Menu::Voice(voice));
    }

    /// The Search page, with `query` typed.
    pub fn search_for(&mut self, query: &str) {
        self.show_search();
        self.search.query = TextEdit::new(query);
        self.search.refresh(&self.catalog, &self.calendar);
    }

    fn show_search(&mut self) {
        self.menu = None;
        self.details = None;
        self.page = Page::Search;
        self.search.query.focused = true;
    }

    /// New meeting: the live page, emptied once a meeting has finished.
    fn new_meeting(&mut self) {
        self.menu = None;
        self.details = None;
        self.page = Page::Live;
        if matches!(self.snapshot.phase, Phase::Saved | Phase::Failed(_)) {
            self.cleared = true;
            self.opened_after_stop = self.snapshot.meeting.or(self.opened_after_stop);
            self.snapshot = Arc::new(Self::emptied(&self.snapshot));
            self.filter = TextEdit::new("");
            self.took_snapshot();
        }
    }

    /// Record, from any page: the live page shows the meeting it starts.
    fn record(&mut self) {
        self.menu = None;
        self.details = None;
        self.page = Page::Live;
        self.push_setup_now();
        self.send(Command::Start);
    }

    /// The saved meeting on screen, when Continue can record more of it:
    /// this app's, not being recorded, and no meeting under way. Its final
    /// pass need not have run: Continue takes it back, and Stop runs it
    /// over the whole meeting. `Err` says why not, for a meeting of this
    /// app's; `None` for no such meeting on screen.
    pub(super) fn continuable(&self) -> Option<Result<MeetingId, &'static str>> {
        use attune_core::meeting::{Origin, Status};
        let open = self.meeting()?.open()?;
        let meeting = &open.meeting;
        if meeting.origin != Origin::Attune {
            return None;
        }
        Some(match meeting.status {
            _ if self.snapshot.phase.is_active() => Err("Another meeting is under way"),
            Status::Recording => Err("It is being recorded"),
            Status::Interrupted | Status::Live | Status::Final | Status::Failed(_) => {
                Ok(meeting.id)
            }
        })
    }

    /// Continue: records more of the saved meeting on screen into its own
    /// package, with its type,
    /// in its language; the live page shows it, saved words first.
    pub fn continue_meeting(&mut self) {
        let Some(Ok(id)) = self.continuable() else {
            return;
        };
        let Some(open) = self.meeting().and_then(MeetingPage::open) else {
            return;
        };
        let meeting = open.meeting.clone();
        self.menu = None;
        self.details = None;
        // The type it ran with, as its brief keeps it, edited or deleted
        // since or not, and its alert rules; the agenda typed for the next
        // meeting waits for it, and the brief keeps the meeting's.
        self.set_continued_meeting_type(meeting.brief.meeting_type.clone());
        self.setup.changed = false;
        // The rules it ran with, kept in its package; one saved before
        // rules were kept runs its type's and the person's own.
        let alert_rules = if meeting.alert_rules.is_empty() {
            self.standing_alert_rules()
        } else {
            meeting.alert_rules.clone()
        };
        self.give_continued_setup(attune_agents::meeting::MeetingSetup {
            meeting_type: self.setup_type(),
            agenda: Vec::new(),
            live_map: self.next_plan().live_map,
            alert_rules,
            // Its own, which the Live Map's brief keeps too.
            summary_format: meeting.brief.summary_format.clone(),
        });
        self.page = Page::Live;
        self.cleared = false;
        self.send(Command::Continue(id));
    }

    /// The title the title bar shows for the live meeting, following the
    /// session's published snapshot.
    pub(super) fn live_title(&self) -> &str {
        if self.snapshot.details.title.is_empty() {
            "Untitled meeting"
        } else {
            &self.snapshot.details.title
        }
    }

    /// New project: the sidebar shows a field for its name.
    pub fn start_new_project(&mut self) {
        let mut name = TextEdit::new("");
        name.focused = true;
        self.new_project = Some(name);
        self.new_project_files = None;
    }

    /// Return in New project's field: makes the project, opened in the
    /// sidebar, and files in it the meeting whose New Project… opened the
    /// field. An empty name makes nothing.
    pub fn create_project(&mut self) {
        let Some(name) = self.new_project.take() else {
            return;
        };
        let meeting = self.new_project_files.take();
        let Some(library) = &self.library else {
            return;
        };
        if let Some(id) = library.create_project(&name.text) {
            // Carried out after the project is saved: the library takes
            // requests in the order sent.
            if let Some(meeting) = meeting {
                library.file(meeting, Some(id));
            }
            self.open_projects.insert(id);
        }
    }

    /// Escape in New project's field: nothing made, nothing filed.
    pub(super) fn cancel_new_project(&mut self) {
        self.new_project = None;
        self.new_project_files = None;
    }

    /// Toggles the live speaker beam between expanded dashboard cards and the
    /// compact strip.
    pub fn toggle_beam_layout(&mut self) {
        self.beam_expanded = !self.beam_expanded;
    }

    pub fn toggle_saved_beam_layout(&mut self) {
        self.saved_beam_expanded = !self.saved_beam_expanded;
    }

    /// Files the saved meeting on screen in `project`, or takes it out.
    pub fn file_meeting(&mut self, project: Option<uuid::Uuid>) {
        self.menu = None;
        if let (Some(library), Some(page)) = (&self.library, &self.meeting) {
            library.file(page.id, project);
        }
    }

    /// Opens or closes the transcript's search; closing it shows every
    /// passage again.
    fn toggle_search(&mut self) {
        self.searching = !self.searching;
        self.filter = TextEdit::new("");
        self.filter.focused = self.searching;
        self.filter_speaker(None);
    }

    /// Shows only `speaker`'s passages, or everyone's.
    pub fn filter_speaker(&mut self, speaker: Option<SpeakerId>) {
        self.menu = None;
        self.speaker_filter = speaker;
        self.apply_filter();
    }

    /// The voice the transcript's filter shows, if one.
    pub fn speaker_filter(&self) -> Option<SpeakerId> {
        self.speaker_filter
    }

    /// The transcript's speaker filter's menu open, as a press on its
    /// button opens it: for scenes.
    pub(crate) fn open_speaker_filter_menu(&mut self) {
        self.menu = Some(Menu::SpeakerFilter);
    }

    /// ⌃⌘S and the title bar's button: hides or shows the sidebar.
    pub fn toggle_sidebar(&mut self) {
        self.sidebar = !self.sidebar;
    }

    /// Opens or closes `menu`, closing any other.
    fn toggle_menu(&mut self, menu: Menu) {
        self.details = None;
        self.menu = (self.menu != Some(menu)).then_some(menu);
    }

    /// An empty meeting in place of `snapshot`'s finished one, keeping its
    /// revision and language.
    fn emptied(snapshot: &SessionSnapshot) -> SessionSnapshot {
        SessionSnapshot {
            revision: snapshot.revision,
            language: snapshot.language,
            ..SessionSnapshot::default()
        }
    }

    /// The notes of the meeting under way, as the library last published
    /// them: none before one starts and after New meeting.
    pub fn live_notes(&self) -> Vec<attune_core::notes::Note> {
        self.snapshot
            .meeting
            .and_then(|id| self.catalog.open(id))
            .map(|open| open.meeting.notes.clone())
            .unwrap_or_default()
    }

    /// The meeting whose notes the Notes tab shows and takes: the one
    /// under way on the live page, the saved one on its page (one of the
    /// old app's is never written, so it takes none).
    pub(super) fn notes_meeting(&self) -> Option<MeetingId> {
        match self.page {
            Page::Live => self
                .snapshot
                .meeting
                .filter(|_| crate::notes::open(&self.snapshot)),
            Page::Meeting(id) => self
                .meeting()
                .and_then(|m| m.saved())
                .filter(|m| m.origin == attune_core::meeting::Origin::Attune)
                .map(|_| id),
            Page::Search | Page::Actions => None,
        }
    }

    /// Return in the Notes tab's field: the note goes to the library, which
    /// keeps it with the meeting: the one under way at the latest words,
    /// a saved one with no time.
    fn add_note(&mut self) {
        match self.page {
            Page::Meeting(_) => {
                if let Some(meeting) = self.notes_meeting() {
                    if let Some(page) = self.meeting.as_mut() {
                        page.edit_title = "Note not added";
                    }
                    crate::notes::add(self.library.as_ref(), meeting, None, &mut self.note);
                }
            }
            _ => crate::notes::add_live(
                self.library.as_ref(),
                &self.snapshot,
                &self.meters,
                &mut self.note,
            ),
        }
    }

    /// ⌘N: the side panel's Notes tab, its field focused: on the live page
    /// while a meeting runs, else on the saved meeting shown.
    fn new_note(&mut self) {
        self.menu = None;
        if matches!(self.page, Page::Search | Page::Actions) || self.snapshot.phase.is_active() {
            self.page = Page::Live;
        }
        self.side_panel = true;
        self.pick_tab(Tab::Notes);
        self.note.focused = self.notes_meeting().is_some();
    }

    /// Rewrites or deletes `seen`, a note of `meeting` as its row showed
    /// it, on the library's thread.
    fn edit_note(
        &mut self,
        meeting: MeetingId,
        seen: attune_core::notes::Note,
        edit: attune_core::notes::NoteEdit,
    ) {
        self.menu = None;
        self.rewriting_note = None;
        if let Some(page) = self.meeting.as_mut() {
            page.edit_title = "Note not changed";
        }
        if let Some(library) = &self.library {
            library.edit_note(meeting, seen, edit);
        }
    }

    /// Shows a note's words in a field in its row, to rewrite.
    pub(crate) fn start_note_rewrite(
        &mut self,
        meeting: MeetingId,
        seen: attune_core::notes::Note,
    ) {
        self.menu = None;
        self.note_text = TextEdit::new(seen.text.clone());
        self.note_text.focused = true;
        self.rewriting_note = Some((meeting, seen));
    }

    /// Saves the rewritten words; words left as they were change nothing.
    fn finish_note_rewrite(&mut self) {
        let Some((meeting, seen)) = self.rewriting_note.take() else {
            return;
        };
        let text = self.note_text.text.trim().to_string();
        if text != seen.text {
            self.edit_note(meeting, seen, attune_core::notes::NoteEdit::Rewrite(text));
        }
    }

    fn cancel_note_rewrite(&mut self) {
        self.rewriting_note = None;
    }

    /// Opens the menu of the note `n`, for scenes.
    pub(crate) fn open_note_menu(&mut self, n: usize) {
        self.menu = Some(Menu::Note(n));
    }

    /// Shows the note `n`'s words in its field, for scenes.
    pub(crate) fn rewrite_note(&mut self, n: usize) {
        let meeting = self.notes_meeting();
        let note = match self.page {
            Page::Meeting(_) => self
                .meeting()
                .and_then(|m| m.saved())
                .and_then(|m| m.notes.get(n).cloned()),
            _ => self.live_notes().get(n).cloned(),
        };
        if let (Some(meeting), Some(note)) = (meeting, note) {
            self.start_note_rewrite(meeting, note);
        }
    }

    /// Sends a speaker edit of the open saved meeting to the library.
    fn edit_saved(&mut self, edit: SpeakerEdit) {
        if let (Some(library), Some(page)) = (&self.library, &mut self.meeting) {
            page.edit_title = "Speakers not changed";
            library.edit(page.id, edit);
        }
    }

    /// Takes the library's latest publication. True when the view must run
    /// again.
    fn refresh_library(&mut self) -> bool {
        let latest = self.library.as_ref().map(|l| l.publisher().latest());
        let mut changed = false;
        if let Some(latest) = latest.filter(|l| l.revision != self.catalog.revision) {
            self.catalog = latest;
            self.library_changed();
            changed = true;
        } else if self.calendar.today() != self.recents_day {
            // After midnight, Today becomes Yesterday.
            self.regroup();
            changed = true;
        }
        changed | self.open_after_stop()
    }

    fn library_changed(&mut self) {
        self.regroup();
        if let Some(page) = &mut self.meeting {
            page.reload(&self.catalog);
        }
        self.trashed();
    }

    /// Opens or closes a project's list of meetings in the sidebar.
    pub fn toggle_project(&mut self, id: uuid::Uuid) {
        if !self.open_projects.remove(&id) {
            self.open_projects.insert(id);
        }
        self.regroup();
    }

    /// Opens or closes a date group in Recents.
    pub fn toggle_group(&mut self, label: String) {
        if !self.toggled_groups.remove(&label) {
            self.toggled_groups.insert(label);
        }
        self.regroup();
    }

    /// Opens or closes the Archived meetings section in the sidebar.
    pub fn toggle_archived(&mut self) {
        self.archived_open = !self.archived_open;
        self.regroup();
    }

    /// Pins or unpins an Attune meeting in the library.
    pub fn pin_meeting(&mut self, id: MeetingId, pinned: bool) {
        if let Some(library) = &self.library {
            library.set_pinned(id, pinned);
        }
    }

    /// Archives or unarchives an Attune meeting in the library.
    pub fn archive_meeting(&mut self, id: MeetingId, archived: bool) {
        if let Some(library) = &self.library {
            library.set_archived(id, archived);
        }
    }

    fn regroup(&mut self) {
        self.recents_day = self.calendar.today();
        self.recents = sidebar::recents(
            &self.catalog,
            &self.calendar,
            self.recents_day,
            &self.open_projects,
            &self.toggled_groups,
            self.archived_open,
        );
        self.recents_version += 1;
        self.queue = Queue::of(&self.catalog);
    }

    /// After Stop, the saved meeting opens once the library lists it, so
    /// the window goes on showing the meeting it recorded.
    fn open_after_stop(&mut self) -> bool {
        let Some(id) = self.snapshot.meeting else {
            return false;
        };
        let due = self.page == Page::Live
            && self.snapshot.phase == Phase::Saved
            && self.opened_after_stop != Some(id)
            && self.catalog.meeting(id).is_some();
        if due {
            self.opened_after_stop = Some(id);
            self.open_meeting(id, None);
        }
        due
    }

    /// Shows `snapshot` as the next revision, as if the session had
    /// published it. For scenes and tests without a session thread.
    pub fn show(&mut self, mut snapshot: SessionSnapshot) {
        snapshot.revision = self.snapshot.revision + 1;
        self.snapshot = Arc::new(snapshot);
        self.took_snapshot();
    }

    /// Brings passage `id` into view at the next poll, without a glide.
    pub fn reveal(&mut self, id: PassageId) {
        self.reveal = Some(id);
    }

    /// The passages on screen, in order.
    pub fn shown(&self) -> impl Iterator<Item = &Passage> {
        self.shown.iter().map(|&i| &self.snapshot.passages[i])
    }

    /// The person has scrolled up from the latest words.
    pub fn is_away(&self) -> bool {
        self.follow == Follow::Away
    }

    /// Where the transcript on screen is scrolled, the live one or a
    /// saved meeting's, as the view last reported it.
    pub fn scroll_at(&self) -> ScrollAt {
        self.meeting()
            .map_or_else(|| self.scroll.get(), MeetingPage::scroll_at)
    }

    /// Takes the session's latest snapshot and the typed filter. True when
    /// the view must run again: a new revision or a new filter.
    pub fn refresh(&mut self) -> bool {
        let latest = self.session.as_ref().map(|s| s.publisher().latest());
        let new_snapshot = latest.filter(|l| l.revision != self.snapshot.revision);
        let new_filter = self.filter.text != self.applied_filter;
        let new_snapshot_taken = new_snapshot.is_some();
        if let Some(latest) = new_snapshot {
            self.cleared &= matches!(latest.phase, Phase::Saved | Phase::Failed(_));
            self.snapshot = if self.cleared {
                Arc::new(Self::emptied(&latest))
            } else {
                latest
            };
        } else if !new_filter {
            return false;
        }
        if new_snapshot_taken {
            self.took_snapshot();
        } else {
            self.apply_filter();
        }
        true
    }

    /// The talk on the beam and the passages shown follow a new snapshot.
    fn took_snapshot(&mut self) {
        match self.snapshot.phase {
            Phase::Recording => {
                if let Some(meeting) = self.snapshot.meeting
                    && self.call_notice_meeting != Some(meeting)
                {
                    self.call_notice_meeting = Some(meeting);
                    if self.capture() == Some(SystemAudio::AllApps)
                        && let Some(notifier) = &mut self.notifier
                    {
                        notifier.notify_call_notice(meeting);
                    }
                }
            }
            Phase::Paused => {}
            _ => {
                self.call_notice_meeting = None;
            }
        }
        if self.snapshot.phase.is_active() {
            // A new or continued recording is under way: open it once it stops.
            self.opened_after_stop = None;
        }
        self.beam.update(&self.snapshot);
        self.meeting_started();
        self.apply_filter();
        self.update_topics();
    }

    /// The passages that match the typed filter and the speaker filter,
    /// omitting filler-only passages whose cleaned text is empty.
    fn apply_filter(&mut self) {
        let needle = self.filter.text.trim().to_lowercase();
        self.applied_filter = self.filter.text.clone();
        let speaker = self.speaker_filter;
        let raw = self.raw_words;
        self.shown = self
            .snapshot
            .passages
            .iter()
            .enumerate()
            .filter(|(_, p)| raw || !transcript::cleaned(p).text().trim().is_empty())
            .filter(|(_, p)| speaker.is_none() || p.speaker == speaker)
            .filter(|(_, p)| needle.is_empty() || p.text().to_lowercase().contains(&needle))
            .map(|(index, _)| index)
            .collect();
    }

    /// Reads where the transcript is scrolled and updates `follow`. True
    /// when Jump to latest must appear or leave.
    fn track_scroll(&mut self) -> bool {
        let at = self.scroll.get();
        if at.viewport <= 0.0 {
            return false;
        }
        let far = at.max - at.offset > AWAY;
        let next = match self.follow {
            Follow::Latest if far => Follow::Away,
            Follow::Away if !far => Follow::Latest,
            Follow::Returning { .. } if !far => Follow::Latest,
            Follow::Returning { offset } if at.offset < offset - 1.0 => Follow::Away,
            Follow::Returning { .. } => Follow::Returning { offset: at.offset },
            same => same,
        };
        let was_away = self.is_away();
        self.follow = next;
        was_away != self.is_away()
    }

    /// Jump to latest: glide to the end; the transcript follows new words
    /// again once it lands (Rune's `Tx::scroll_to_bottom`, which jumps
    /// under Reduce Motion).
    fn jump_to_latest(&mut self, tx: &mut Tx) {
        tx.scroll_to_bottom(keys::TRANSCRIPT);
        self.follow = Follow::Returning {
            offset: self.scroll.get().offset,
        };
    }

    /// Whether Jump to latest shows: only while a meeting captures and the
    /// list is away from its end.
    fn shows_jump(&self) -> bool {
        self.is_away() && matches!(self.snapshot.phase, Phase::Recording | Phase::Paused)
    }

    fn send(&mut self, command: Command) {
        if let Some(session) = &self.session {
            // A stopped session can't answer; the phase on screen stays as it was.
            session.send(command).ok();
        }
    }

    /// The paint of the view being built.
    fn paint(&self) -> Paint {
        self.paint
            .get()
            .unwrap_or_else(|| Paint::new(true, 2.0, false))
    }
}

/// `AppSpec::setup`: a published change wakes the window, whose `poll` then
/// takes it.
pub fn setup(ui: &mut Ui, waker: Waker) {
    if let Some(session) = &ui.session {
        let waker = waker.clone();
        session.publisher().subscribe(move || waker());
    }
    if let Some(library) = &ui.library {
        let waker = waker.clone();
        library.publisher().subscribe(move || waker());
    }
    if let Some(mapper) = ui.intelligence.mapper() {
        let waker = waker.clone();
        mapper.publisher().subscribe(move || waker());
    }
    if let Some(synthesis) = &ui.intelligence.synthesis {
        let waker = waker.clone();
        synthesis.waiting().subscribe(move || waker());
    }
    if let Some(alerts) = ui.intelligence.alerts() {
        let waker = waker.clone();
        alerts.publisher().subscribe(move || waker());
    }
    if let Some(recall) = ui.intelligence.recall() {
        let waker = waker.clone();
        recall.publisher().subscribe(move || waker());
    }
    if let Some(sentiment) = ui.intelligence.sentiment() {
        let waker = waker.clone();
        sentiment.publisher().subscribe(move || waker());
    }
    if let Some(names) = ui.intelligence.speaker_names() {
        let waker = waker.clone();
        names.publisher().subscribe(move || waker());
    }
    if let Some(coach) = ui.intelligence.coach() {
        let waker = waker.clone();
        coach.publisher().subscribe(move || waker());
    }
    if let Some(ask) = ui.intelligence.ask() {
        let waker = waker.clone();
        ask.publisher().subscribe(move || waker());
    }
    if let Some(imports) = ui.imports.publisher() {
        let waker = waker.clone();
        imports.subscribe(move || waker());
    }
    ui.wake_imports_with(waker.clone());
    ui.wake_audio_export_with(waker.clone());
    if let Some(final_pass) = &ui.final_pass {
        let waker = waker.clone();
        final_pass.subscribe(move || waker());
    }
    {
        let waker = waker.clone();
        ui.setup.own_rules.subscribe(move || waker());
    }
    {
        let waker = waker.clone();
        ui.setup.types.subscribe(move || waker());
    }
    {
        let waker = waker.clone();
        ui.setup.formats.subscribe(move || waker());
    }
    if let Some(reminders) = &ui.reminders {
        reminders.wake_with(waker.clone());
    }
    if let Some(events) = &ui.events {
        events.wake_with(waker.clone());
    }
    if let Some(notifier) = &ui.notifier {
        notifier.wake_with(waker.clone());
    }
    if let Some(downloads) = &ui.downloads {
        let waker = waker.clone();
        downloads.subscribe(move || waker());
    }
    if let Some(ble) = &ui.ble {
        ble.register_waker(waker);
    }
}

/// `AppSpec::poll`: true only when something visible changed, so an idle or
/// scrolling window never re-runs the view for nothing.
pub fn poll(ui: &mut Ui, clock: f64, tx: &mut Tx) -> bool {
    let mut changed = ui.refresh();
    changed |= ui.refresh_library();
    changed |= ui.refresh_imports();
    changed |= ui.refresh_finishing();
    changed |= ui.refresh_download();
    changed |= ui.refresh_map();
    changed |= ui.refresh_mapping();
    changed |= ui.refresh_synthesis();
    changed |= ui.refresh_alert_rules();
    changed |= ui.refresh_meeting_types();
    changed |= ui.refresh_summary_formats();
    changed |= ui.refresh_reminders();
    changed |= ui.refresh_events();
    changed |= ui.refresh_audio_export();
    changed |= ui.refresh_biometrics();
    changed |= ui.tick_heartbeat(clock, tx);
    changed |= ui.signal();
    if ui.page == Page::Search {
        changed |= ui.search.refresh(&ui.catalog, &ui.calendar);
    }
    if let Some(id) = ui.reveal.take() {
        tx.scroll_center_in_instant(keys::TRANSCRIPT, transcript::row_key_of(id));
    }
    ui.reveal_imports(tx);
    changed |= ui.end_pulse(clock, tx);
    changed |= ui.end_flash(clock, tx);
    ui.settle_jump(clock, tx);
    if ui.display.revision() != ui.display_seen {
        ui.raw_words = !ui.display.hide_fillers();
        ui.shows_timeline = ui.display.shows_timeline();
        ui.display_seen = ui.display.revision();
        ui.apply_filter();
        changed = true;
    }
    let hint = ui.labs.should_show_coach_name_hint();
    if hint != ui.coach_name_hint_seen {
        ui.coach_name_hint_seen = hint;
        changed = true;
    }
    changed |= ui.end_alert_notice(clock, tx);
    changed |= ui.settle_correction();
    changed |= ui.settle_summary_edit();
    changed |= ui.beam.let_go(clock, tx);
    ui.follow_topic(tx);
    ui.see_tab();
    if let Some(id) = ui
        .meeting
        .as_mut()
        .filter(|_| matches!(ui.page, Page::Meeting(_)))
        .and_then(MeetingPage::take_reveal)
    {
        ui.show_passage(keys::MEETING_TRANSCRIPT, id, false, tx);
        changed = true;
    }
    changed |= ui.track_scroll();
    ui.place_reader();
    let at = ui.scroll_at();
    let passages = ui
        .meeting()
        .map_or(ui.snapshot.passages.len(), MeetingPage::passages);
    if let Some(probe) = &mut ui.probe {
        match probe.tick(clock, at, passages, tx) {
            ProbeStep::Started => crate::probe::log::start(),
            ProbeStep::Finished => {
                if let Some(result) = crate::probe::log::finish() {
                    match result {
                        Ok((report, input)) => {
                            eprintln!("frame probe: {report}");
                            if input.movements > 0 {
                                eprintln!("frame probe: {input}");
                            }
                        }
                        Err(error) => eprintln!("frame probe: {error}"),
                    }
                    tx.quit();
                }
            }
            ProbeStep::Waiting | ProbeStep::Scrolling | ProbeStep::Done => {}
        }
    }
    changed
}

pub fn view(ui: &Ui, cx: &mut Cx<Ui>) -> El {
    let p = Paint::new(cx.system_dark(), cx.env().scale, cx.is_reduced_motion());
    ui.paint.set(Some(p));
    ui.marks.set(Marks::read(ui, cx));
    // Menus mount above the page (rune-kit overlays).
    let mut layer = Vec::new();
    let titlebar = titlebar::titlebar(ui, p, cx.chrome_insets(), &mut layer);
    project::dialog(ui, p, &mut layer);
    actions::link_dialog(ui, p, &mut layer);
    outcomes::dialog(ui, p, &mut layer);
    outcomes::summary_dialog(ui, p, &mut layer);
    resume::dialogs(ui, p, &mut layer);
    map_meeting::dialog(ui, p, &mut layer);
    let (key, page) = match ui.page {
        Page::Live => ("page-live".to_string(), live::page(ui, p, &mut layer)),
        Page::Actions => ("page-actions".to_string(), actions::page(ui, p, &mut layer)),
        Page::Meeting(id) => (format!("page-{}", id.0), meeting::page(ui, p, &mut layer)),
        Page::Search => ("page-search".to_string(), search::page(ui, p)),
    };
    // Another page comes in with a small rise and a fade over the one it
    // replaces, which fades out in place.
    let page = col()
        .key(key)
        .w_full()
        .h_full()
        .transition(p.page_transition())
        .child(page);
    // The page in a raised panel beside the sidebar, on the window's deep
    // background, between the title bar and the status bar.
    // Keep this full-window frame free of multi-layer blurred shadows so live
    // transcript updates do not overdraw a window-sized shadow every frame.
    let panel = col()
        .key("panel")
        .role("main")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .mr(8.0)
        .radius(p.k.radius.lg)
        .fill(p.k.c.bg_base)
        .border(p.hair, p.k.c.border_weak)
        // Children sit inside the border, so their fills never paint over it.
        .padding(p.hair)
        .clip_soft(0.0)
        .child(page);
    let window = col()
        .key("screen")
        .role("none")
        .w_full()
        .h_full()
        .fill(p.k.c.bg_deep)
        // Hover is instant everywhere below, kit controls included.
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .child(titlebar)
        .child(
            row()
                .key("body-row")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .children(ui.sidebar.then(|| {
                    // In from the window's edge, the panel reflowing beside it.
                    sidebar::sidebar(ui, p).transition(p.panel_transition(-ui.sidebar_w))
                }))
                .child(if ui.sidebar { panel } else { panel.ml(8.0) }),
        )
        .child(statusbar::statusbar(ui, p));
    layer.extend(alert_notice::toast(ui, p));
    rune_kit::root(window, layer)
}

/// `App::on_focus`: the window coming back (from the Dock, the status
/// item's Show, Open Attune) closes the mini window, which stood in for it.
/// Whether it has focus decides whether the person looks at the meeting
/// on screen, which then posts no notification and leaves the Dock's
/// badge.
pub fn on_focus(ui: &mut Ui, focused: bool, _tx: &mut Tx) {
    ui.focused = focused;
    ui.backgrounded = !focused;
    if focused {
        ui.close_mini();
    }
    ui.signal();
}

/// `App::on_reopen`: a click on the Dock icon (or opening the app again
/// while it runs) always brings this window back, shown, restored and in
/// front, whatever else of the app shows; the Settings window comes forward
/// only from its own Settings… or ⌘,. Rune's default would instead do
/// nothing while any window shows, and else show the window hidden last, so
/// after Settings had opened the Dock brought only Settings back.
/// Without a window to open (a probe), Rune's default runs.
pub fn on_reopen(ui: &mut Ui, _has_visible_windows: bool, _tx: &mut Tx) -> bool {
    let Some(open) = &ui.window else {
        return false;
    };
    open();
    true
}

/// The app menu's Settings…, with ⌘,, which opens the Settings window
/// ([`Ui::with_settings_window`]).
pub fn settings_menu_item() -> rune::MenuItem<Ui> {
    let item = rune::MenuItem::new("Settings…", |ui: &mut Ui, _| ui.show_settings()).id("settings");
    match "cmd+,".parse() {
        Ok(shortcut) => item.key_equivalent(shortcut),
        Err(error) => {
            eprintln!("attune-app: Settings… has no shortcut: {error}");
            item
        }
    }
}

/// The app menu's Meeting Types…, which opens the Meeting Types window
/// ([`Ui::with_types_window`]).
pub fn meeting_types_menu_item() -> rune::MenuItem<Ui> {
    rune::MenuItem::new("Meeting Types…", |ui: &mut Ui, _| ui.show_meeting_types())
        .id("meeting-types")
}

/// `AppSpec::on_key`: the window's shortcuts, as the status bar lists
/// them. Keys a focused field takes
/// never reach here.
pub fn on_key(ui: &mut Ui, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command('s') && event.mods.ctrl {
        tx.motion(motion::PANEL);
        ui.toggle_sidebar();
    } else if event.is_command('n') && event.mods.shift {
        ui.new_meeting();
    } else if event.is_command('n') {
        tx.motion(motion::PANEL);
        ui.new_note();
    } else if event.is_command('m') && event.mods.shift {
        ui.toggle_mini(tx);
    } else if event.is_command('k') {
        ui.show_search();
    } else if event.is_command('f') {
        ui.page = Page::Live;
        ui.toggle_search();
    } else if event.is_command('z') && !event.mods.shift {
        // Undo outside a field: the last correction or summary edit of
        // the meeting on screen; otherwise the key goes on.
        return ui.undo_edit();
    } else if event.is_command('i') {
        // The live page and a saved meeting have the panel; search and actions do not.
        if matches!(ui.page, Page::Search | Page::Actions) {
            ui.page = Page::Live;
        }
        tx.motion(motion::PANEL);
        ui.side_panel = !ui.side_panel;
    } else {
        return false;
    }
    true
}
