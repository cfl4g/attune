//! What the app remembers between launches: the language meetings are
//! recorded in, which other apps' sound they record, the terms every
//! meeting is recognized with, the person's own alert rules and meeting
//! types, speaker
//! detection and the Live Map, the meeting type last picked, whether the
//! new-meeting card's More is open, whether transcripts hide fillers and
//! repeats and whether the topic timeline shows, the summary format last
//! chosen, the speech, speaker and language models the person picked,
//! whether to check for updates, and what the update check last found,
//! and whether to notify when a meeting's passes finish. Attune keeps them in a
//! `settings.json` in the app's support folder, written whole and renamed
//! into place.
//!
//! The first launch, with nothing chosen yet, starts in the system's
//! language.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use attune_audio::SystemAudio;
use attune_core::alerts::Rule;
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::meeting_types::MeetingType;
use attune_core::summary_formats::CustomSummaryFormat;
use attune_core::terms::Terms;
use serde::{Deserialize, Serialize};

use crate::updates::{Release, Version};

/// The settings file's name in the support folder.
pub const FILE: &str = "settings.json";

/// The default call recording disclosure notice copied to the clipboard when
/// a Call recording starts and the setting is enabled.
pub const DEFAULT_CALL_NOTICE: &str = "I'm using Attune locally on my Mac to transcribe this meeting (https://github.com/cfl4g/attune).";

/// Maximum number of characters kept in a saved call recording notice.
pub const MAX_CALL_NOTICE_CHARS: usize = 500;

/// Normalizes a call recording notice: trims outer whitespace, collapses
/// newlines to single spaces, and caps length at [`MAX_CALL_NOTICE_CHARS`].
/// Blank text becomes `None` so callers fall back to [`DEFAULT_CALL_NOTICE`].
pub fn normalize_call_notice(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(MAX_CALL_NOTICE_CHARS));
    let mut in_newline = false;
    for ch in raw.trim().chars() {
        if ch == '\n' || ch == '\r' {
            if !in_newline {
                out.push(' ');
                in_newline = true;
            }
        } else {
            in_newline = false;
            out.push(ch);
        }
    }
    let capped: String = out.chars().take(MAX_CALL_NOTICE_CHARS).collect();
    let trimmed = capped.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// What `settings.json` holds. Fields the person never set are absent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The language the person chose for meetings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    /// Which other apps' sound meetings record beside the microphone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_audio: Option<SystemAudio>,
    /// The terms every meeting is recognized with, after its project's.
    #[serde(default, skip_serializing_if = "Terms::is_empty")]
    pub global_terms: Terms,
    /// Each meeting type's terms, by the type's ID, as builds before
    /// [`global_terms`](Self::global_terms) kept them: [`load`](Self::load)
    /// folds them into those, and they are never written again.
    #[serde(default, rename = "terms", skip_serializing)]
    type_terms: BTreeMap<String, Terms>,
    /// The person's own alert rules, in the order they made them; every
    /// meeting runs those that are on beside its type's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alert_rules: Vec<OwnRule>,
    /// The person's own meeting types, in the order they made them, each
    /// cut to the types' limits as it is read
    /// ([`crate::meeting_types::MeetingTypes`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meeting_types: Vec<MeetingType>,
    /// Whether the app looks for a newer release once a day; absent is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_for_updates: Option<bool>,
    /// Whether a meeting's final transcript and outcomes, done or failed,
    /// post a notification ([`crate::notify`]); absent is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifications: Option<bool>,
    /// Whether live alert rules post a notification while Attune is in the
    /// background ([`crate::notify`]); absent is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_notifications: Option<bool>,
    /// Labs: recall excerpts from past meetings when a prior decision is asked
    /// about during a live meeting; absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_recall: Option<bool>,
    /// Labs: show each speaker's live sentiment/stance on the speaker beam;
    /// absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_sentiment: Option<bool>,
    /// Labs: show a talk-balance cue on the speaker beam when one speaker
    /// holds more than 65% of talk time; absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_talk_balance: Option<bool>,
    /// Labs: detect spoken names and suggest speaker renames on the beam;
    /// absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_speaker_names: Option<bool>,
    /// Labs: private live "You" coaching cues and post-meeting delivery
    /// scorecard; absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_coach: Option<bool>,
    /// Labs: multi-turn local Q&A across a saved meeting or project; absent is
    /// off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_ask: Option<bool>,
    /// Labs: connect a local Bluetooth LE heart rate sensor (`0x180D`); absent
    /// is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_biometrics: Option<bool>,
    /// Labs: remembered BLE heart rate peripheral UUID for auto-reconnect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_biometrics_device: Option<String>,
    /// Labs: display name of the remembered BLE heart rate sensor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_biometrics_device_name: Option<String>,
    /// Labs: per-cue toggles and thresholds for Live You coach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs_coach_config: Option<attune_core::coach::CoachConfig>,
    /// The local user's optional name, used by the live coach to recognize
    /// questions addressed to them by name; absent when unset or blank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
    /// Whether the user dismissed the prompt to set their name for You coach;
    /// absent is not dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coach_name_hint_dismissed: Option<bool>,
    /// Labs: optional local folders of Markdown/text docs searched alongside
    /// past meetings by Recall.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labs_context_folders: Vec<PathBuf>,
    /// Whether Attune watches for calls in other apps and offers to record
    /// ([`crate::call_watch`]); absent is on on macOS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detect_calls: Option<bool>,
    /// Whether Attune copies a disclosure notice to the clipboard and posts a
    /// silent notification when a Call recording starts; absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_call_notice: Option<bool>,
    /// Custom call recording disclosure notice; absent or blank uses
    /// [`DEFAULT_CALL_NOTICE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_notice_text: Option<String>,
    /// Whether the Live Map maps new meetings (the new-meeting screen's
    /// switch); absent is on. A `speaker_detection` key an older build
    /// wrote is ignored: speaker detection is always on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_map: Option<bool>,
    /// Whether the new-meeting card shows its More (the Live Map, the
    /// alerts and the agenda); absent is folded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more_open: Option<bool>,
    /// The type the person last picked for a new meeting
    /// (`attune_core::meeting_types::MeetingType::id`); absent, or one no
    /// longer there, is General.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_type: Option<String>,
    /// Whether transcripts read without fillers and repeated words (Hide
    /// fillers and repeats); absent is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_fillers: Option<bool>,
    /// Whether the topic timeline shows under the transcript; absent is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<bool>,
    /// Saved width (points) of the left sidebar; absent uses the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
    /// Saved width (points) of the right side panel; absent uses the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_panel_width: Option<u16>,
    /// The summary format last chosen, which new meetings are summed up in
    /// (`attune_core::outcomes::SummaryFormat::id`: a built-in ID or a custom
    /// format's UUID); absent, or a UUID no longer there, is Standard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_format: Option<String>,
    /// The person's own summary formats, in the order they made them, each
    /// cut to the formats' limits as it is read
    /// ([`crate::summary_formats::SummaryFormats`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summary_formats: Vec<CustomSummaryFormat>,
    /// The speech models the person picked, by language code (`en`,
    /// `da`): the names `attune_asr::SpeechModel::id` gives. Absent is
    /// Automatic ([`crate::engine_choice`] reads them).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub speech_engines: BTreeMap<String, EngineNames>,
    /// The speaker models the person picked: the names
    /// `attune_diar::Checkpoint::id` gives. Absent is Automatic.
    #[serde(default, skip_serializing_if = "EngineNames::is_empty")]
    pub speaker_engines: EngineNames,
    /// The built-in language model the person picked
    /// (`attune_agents::BuiltInModel::id`); absent is Automatic, by this
    /// computer's memory ([`crate::models::LanguageModels`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_model: Option<String>,
    /// The release Skip This Version skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_version: Option<Version>,
    /// When GitHub last answered an update check: the next launch waits a
    /// day after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_check: Option<Timestamp>,
    /// The newer release that check found, offered again at the next
    /// launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<Release>,
}

/// The engines picked for one kind of work, live and for the final
/// transcript (for speakers, after the meeting), by name; absent is
/// Automatic. Kept as written, so a name this build no longer has still
/// reads: [`crate::engine_choice`] falls back to Automatic and says so.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineNames {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<String>,
    #[serde(default, rename = "final", skip_serializing_if = "Option::is_none")]
    pub final_pass: Option<String>,
}

impl EngineNames {
    pub fn is_empty(&self) -> bool {
        self.live.is_none() && self.final_pass.is_none()
    }
}

/// One of the person's alert rules: the rule, and whether it is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnRule {
    #[serde(flatten)]
    pub rule: Rule,
    pub on: bool,
}

/// One change to the settings at a time: each choice is saved by changing
/// its own field in what the file holds now, so two choices made at once
/// (the language on the session's thread, the capture on the window's)
/// both stay.
static SAVING: Mutex<()> = Mutex::new(());

impl Settings {
    /// The settings at `path`. A missing file is no settings; an unreadable
    /// one is reported and ignored, so the app still starts. Each meeting
    /// type's terms from an older file join the terms for every meeting,
    /// so the next save keeps them there.
    pub fn load(path: &Path) -> Settings {
        let mut settings = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                eprintln!(
                    "attune-app: ignoring unreadable settings {}: {error}",
                    path.display()
                );
                Settings::default()
            }),
            Err(_missing) => Settings::default(),
        };
        settings.fold_type_terms();
        settings.user_name = settings
            .user_name
            .as_deref()
            .and_then(attune_core::coach::normalize_user_name);
        settings.call_notice_text = settings
            .call_notice_text
            .as_deref()
            .and_then(normalize_call_notice);
        settings
    }

    /// Every type's terms after those for every meeting, each once, within
    /// the terms' limits.
    fn fold_type_terms(&mut self) {
        if self.type_terms.is_empty() {
            return;
        }
        let by_type = std::mem::take(&mut self.type_terms);
        self.global_terms = Terms::new(
            self.global_terms
                .as_slice()
                .iter()
                .chain(by_type.values().flat_map(Terms::as_slice)),
        );
    }

    /// Writes the settings to `path`, so a crash leaves the old file or the
    /// whole new one, never a part.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        json.push(b'\n');
        let staging = path.with_extension("json.saving");
        let written = (|| {
            let mut file = fs::File::create(&staging)?;
            file.write_all(&json)?;
            file.sync_all()
        })();
        if let Err(error) = written.and_then(|()| fs::rename(&staging, path)) {
            fs::remove_file(&staging).ok();
            return Err(error);
        }
        Ok(())
    }

    /// Changes the settings at `path` with `change` and saves them.
    pub fn update(path: &Path, change: impl FnOnce(&mut Settings)) -> io::Result<()> {
        let _saving = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        let mut settings = Settings::load(path);
        change(&mut settings);
        settings.save(path)
    }

    /// The language new meetings start in: the person's choice, else the
    /// system's (`system_locale`, such as `da-DK`), else English.
    pub fn meeting_language(&self, system_locale: Option<&str>) -> Language {
        self.language
            .unwrap_or_else(|| system_locale.map(Language::for_locale).unwrap_or_default())
    }
}

/// Shared transcript display preferences (`hide_fillers` and `timeline`),
/// synced between the main window's overflow menu and Settings › General.
#[derive(Clone)]
pub struct DisplayPrefs {
    hide_fillers: Arc<AtomicBool>,
    timeline: Arc<AtomicBool>,
    revision: Arc<AtomicU64>,
    path: Option<PathBuf>,
}

impl Default for DisplayPrefs {
    fn default() -> Self {
        Self::new(true, true)
    }
}

impl DisplayPrefs {
    pub fn new(hide_fillers: bool, timeline: bool) -> Self {
        DisplayPrefs {
            hide_fillers: Arc::new(AtomicBool::new(hide_fillers)),
            timeline: Arc::new(AtomicBool::new(timeline)),
            revision: Arc::new(AtomicU64::new(0)),
            path: None,
        }
    }

    /// Loads from `settings.json` at `path` (both default to on) and persists
    /// each subsequent change there.
    pub fn saved_in(path: PathBuf) -> Self {
        let saved = Settings::load(&path);
        DisplayPrefs {
            path: Some(path),
            ..Self::new(
                saved.hide_fillers.unwrap_or(true),
                saved.timeline.unwrap_or(true),
            )
        }
    }

    pub fn hide_fillers(&self) -> bool {
        self.hide_fillers.load(Ordering::Relaxed)
    }

    pub fn set_hide_fillers(&self, hide: bool) {
        if self.hide_fillers.swap(hide, Ordering::Relaxed) != hide {
            self.revision.fetch_add(1, Ordering::Relaxed);
            if let Some(path) = &self.path
                && let Err(error) = Settings::update(path, |s| s.hide_fillers = Some(hide))
            {
                eprintln!(
                    "attune-app: could not save Hide fillers and repeats in {}: {error}",
                    path.display()
                );
            }
        }
    }

    pub fn shows_timeline(&self) -> bool {
        self.timeline.load(Ordering::Relaxed)
    }

    pub fn set_shows_timeline(&self, shown: bool) {
        if self.timeline.swap(shown, Ordering::Relaxed) != shown {
            self.revision.fetch_add(1, Ordering::Relaxed);
            if let Some(path) = &self.path
                && let Err(error) = Settings::update(path, |s| s.timeline = Some(shown))
            {
                eprintln!(
                    "attune-app: could not save the timeline choice in {}: {error}",
                    path.display()
                );
            }
        }
    }

    /// Incremented whenever either preference changes.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }
}

/// Shared experimental Labs toggles (`labs_recall`, `labs_sentiment`,
/// `labs_talk_balance`, `labs_speaker_names`) and `labs_context_folders`,
/// synced between Settings › Labs, the main window, and `attune-agents`.
#[derive(Clone)]
pub struct LabsPrefs {
    recall: Arc<AtomicBool>,
    sentiment: Arc<AtomicBool>,
    talk_balance: Arc<AtomicBool>,
    speaker_names: Arc<AtomicBool>,
    coach: Arc<AtomicBool>,
    coach_name_hint_dismissed: Arc<AtomicBool>,
    ask: Arc<AtomicBool>,
    biometrics: Arc<AtomicBool>,
    biometrics_device: Arc<Mutex<Option<(String, String)>>>,
    coach_config: Arc<Mutex<attune_core::coach::CoachConfig>>,
    context_folders: Arc<Mutex<Vec<PathBuf>>>,
    path: Option<PathBuf>,
}

impl Default for LabsPrefs {
    fn default() -> Self {
        Self::new(false, false)
    }
}

impl LabsPrefs {
    pub fn new(recall: bool, sentiment: bool) -> Self {
        LabsPrefs {
            recall: Arc::new(AtomicBool::new(recall)),
            sentiment: Arc::new(AtomicBool::new(sentiment)),
            talk_balance: Arc::new(AtomicBool::new(false)),
            speaker_names: Arc::new(AtomicBool::new(false)),
            coach: Arc::new(AtomicBool::new(false)),
            coach_name_hint_dismissed: Arc::new(AtomicBool::new(false)),
            ask: Arc::new(AtomicBool::new(false)),
            biometrics: Arc::new(AtomicBool::new(false)),
            biometrics_device: Arc::new(Mutex::new(None)),
            coach_config: Arc::new(Mutex::new(attune_core::coach::CoachConfig::default())),
            context_folders: Arc::new(Mutex::new(Vec::new())),
            path: None,
        }
    }

    /// Loads from `settings.json` at `path` (all toggles default to off) and
    /// persists each subsequent change there.
    pub fn saved_in(path: PathBuf) -> Self {
        let saved = Settings::load(&path);
        let mut coach_config = saved.labs_coach_config.unwrap_or_default();
        coach_config.user_name = saved.user_name;
        LabsPrefs {
            recall: Arc::new(AtomicBool::new(saved.labs_recall.unwrap_or(false))),
            sentiment: Arc::new(AtomicBool::new(saved.labs_sentiment.unwrap_or(false))),
            talk_balance: Arc::new(AtomicBool::new(saved.labs_talk_balance.unwrap_or(false))),
            speaker_names: Arc::new(AtomicBool::new(saved.labs_speaker_names.unwrap_or(false))),
            coach: Arc::new(AtomicBool::new(saved.labs_coach.unwrap_or(false))),
            coach_name_hint_dismissed: Arc::new(AtomicBool::new(
                saved.coach_name_hint_dismissed.unwrap_or(false),
            )),
            ask: Arc::new(AtomicBool::new(saved.labs_ask.unwrap_or(false))),
            biometrics: Arc::new(AtomicBool::new(saved.labs_biometrics.unwrap_or(false))),
            biometrics_device: Arc::new(Mutex::new(saved.labs_biometrics_device.map(|id| {
                let name = saved
                    .labs_biometrics_device_name
                    .unwrap_or_else(|| "Heart rate sensor".into());
                (id, name)
            }))),
            coach_config: Arc::new(Mutex::new(coach_config)),
            context_folders: Arc::new(Mutex::new(saved.labs_context_folders)),
            path: Some(path),
        }
    }

    pub fn recall(&self) -> bool {
        self.recall.load(Ordering::Relaxed)
    }

    pub fn recall_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.recall)
    }

    pub fn set_recall(&self, on: bool) {
        if self.recall.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_recall = Some(on))
        {
            eprintln!(
                "attune-app: could not save Labs recall choice in {}: {error}",
                path.display()
            );
        }
    }

    pub fn sentiment(&self) -> bool {
        self.sentiment.load(Ordering::Relaxed)
    }

    pub fn sentiment_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.sentiment)
    }

    pub fn set_sentiment(&self, on: bool) {
        if self.sentiment.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_sentiment = Some(on))
        {
            eprintln!(
                "attune-app: could not save Labs sentiment choice in {}: {error}",
                path.display()
            );
        }
    }

    pub fn talk_balance(&self) -> bool {
        self.talk_balance.load(Ordering::Relaxed)
    }

    pub fn set_talk_balance(&self, on: bool) {
        if self.talk_balance.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_talk_balance = Some(on))
        {
            eprintln!(
                "attune-app: could not save Labs talk-balance choice in {}: {error}",
                path.display()
            );
        }
    }

    pub fn speaker_names(&self) -> bool {
        self.speaker_names.load(Ordering::Relaxed)
    }

    pub fn speaker_names_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.speaker_names)
    }

    pub fn set_speaker_names(&self, on: bool) {
        if self.speaker_names.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_speaker_names = Some(on))
        {
            eprintln!(
                "attune-app: could not save Labs speaker-names choice in {}: {error}",
                path.display()
            );
        }
    }

    pub fn coach(&self) -> bool {
        self.coach.load(Ordering::Relaxed)
    }

    pub fn coach_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.coach)
    }

    pub fn set_coach(&self, on: bool) {
        if self.coach.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_coach = Some(on))
        {
            eprintln!(
                "attune-app: could not save Labs coach choice in {}: {error}",
                path.display()
            );
        }
    }

    pub fn ask(&self) -> bool {
        self.ask.load(Ordering::Relaxed)
    }

    pub fn set_ask(&self, on: bool) {
        if self.ask.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_ask = Some(on))
        {
            eprintln!(
                "attune-app: could not save Labs ask choice in {}: {error}",
                path.display()
            );
        }
    }

    pub fn biometrics(&self) -> bool {
        self.biometrics.load(Ordering::Relaxed)
    }

    pub fn set_biometrics(&self, on: bool) {
        if self.biometrics.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_biometrics = Some(on))
        {
            eprintln!(
                "attune-app: could not save Labs biometrics choice in {}: {error}",
                path.display()
            );
        }
    }

    pub fn biometrics_device(&self) -> Option<(String, String)> {
        self.biometrics_device
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_biometrics_device(&self, device: Option<(String, String)>) {
        {
            let mut guard = self
                .biometrics_device
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = device.clone();
        }
        if let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| {
                s.labs_biometrics_device = device.as_ref().map(|(id, _)| id.clone());
                s.labs_biometrics_device_name = device.map(|(_, name)| name);
            })
        {
            eprintln!(
                "attune-app: could not save Labs biometrics device in {}: {error}",
                path.display()
            );
        }
    }

    pub fn coach_config(&self) -> attune_core::coach::CoachConfig {
        self.coach_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn coach_config_handle(&self) -> Arc<Mutex<attune_core::coach::CoachConfig>> {
        Arc::clone(&self.coach_config)
    }

    pub fn user_name(&self) -> Option<String> {
        self.coach_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .user_name
            .clone()
    }

    pub fn set_user_name(&self, raw: &str) {
        let normalized = attune_core::coach::normalize_user_name(raw);
        {
            let mut guard = self.coach_config.lock().unwrap_or_else(|e| e.into_inner());
            if guard.user_name == normalized {
                return;
            }
            guard.user_name = normalized.clone();
        }
        if let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.user_name = normalized)
        {
            eprintln!(
                "attune-app: could not save user name in {}: {error}",
                path.display()
            );
        }
    }

    pub fn coach_name_hint_dismissed(&self) -> bool {
        self.coach_name_hint_dismissed.load(Ordering::Relaxed)
    }

    pub fn dismiss_coach_name_hint(&self) {
        if !self.coach_name_hint_dismissed.swap(true, Ordering::Relaxed)
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.coach_name_hint_dismissed = Some(true))
        {
            eprintln!(
                "attune-app: could not save coach name hint dismissal in {}: {error}",
                path.display()
            );
        }
    }

    /// Whether to show the dismissible hint prompting the user to set their
    /// name: only when You coach is enabled, no name is set, and the hint has
    /// not been dismissed.
    pub fn should_show_coach_name_hint(&self) -> bool {
        self.coach() && self.user_name().is_none() && !self.coach_name_hint_dismissed()
    }

    pub fn update_coach_config(&self, edit: impl FnOnce(&mut attune_core::coach::CoachConfig)) {
        let updated = {
            let mut guard = self.coach_config.lock().unwrap_or_else(|e| e.into_inner());
            edit(&mut guard);
            guard.clone()
        };
        if let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_coach_config = Some(updated))
        {
            eprintln!(
                "attune-app: could not save Labs coach settings in {}: {error}",
                path.display()
            );
        }
    }

    pub fn context_folders(&self) -> Vec<PathBuf> {
        self.context_folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn context_folders_handle(&self) -> Arc<Mutex<Vec<PathBuf>>> {
        Arc::clone(&self.context_folders)
    }

    pub fn add_context_folder(&self, folder: PathBuf) {
        let mut guard = self
            .context_folders
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.contains(&folder) {
            return;
        }
        guard.push(folder);
        let folders = guard.clone();
        drop(guard);
        self.save_context_folders(folders);
    }

    pub fn remove_context_folder(&self, index: usize) {
        let mut guard = self
            .context_folders
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if index >= guard.len() {
            return;
        }
        guard.remove(index);
        let folders = guard.clone();
        drop(guard);
        self.save_context_folders(folders);
    }

    fn save_context_folders(&self, folders: Vec<PathBuf>) {
        if let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.labs_context_folders = folders)
        {
            eprintln!(
                "attune-app: could not save Labs context folders in {}: {error}",
                path.display()
            );
        }
    }
}

/// Shared opt-in call recording notice preferences (`copy_call_notice` and
/// `call_notice_text`), synced between Settings › General › Recording and the
/// main window's notifier.
#[derive(Clone)]
pub struct CallNoticePrefs {
    enabled: Arc<AtomicBool>,
    text: Arc<Mutex<Option<String>>>,
    path: Option<PathBuf>,
}

impl Default for CallNoticePrefs {
    fn default() -> Self {
        Self::new(false, None)
    }
}

impl CallNoticePrefs {
    pub fn new(enabled: bool, text: Option<String>) -> Self {
        let normalized = text.as_deref().and_then(normalize_call_notice);
        CallNoticePrefs {
            enabled: Arc::new(AtomicBool::new(enabled)),
            text: Arc::new(Mutex::new(normalized)),
            path: None,
        }
    }

    /// Loads from `settings.json` at `path` (off by default) and persists each
    /// subsequent change there.
    pub fn saved_in(path: PathBuf) -> Self {
        let saved = Settings::load(&path);
        CallNoticePrefs {
            path: Some(path),
            ..Self::new(
                saved.copy_call_notice.unwrap_or(false),
                saved.call_notice_text,
            )
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        if self.enabled.swap(on, Ordering::Relaxed) != on
            && let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.copy_call_notice = Some(on))
        {
            eprintln!(
                "attune-app: could not save call notice toggle in {}: {error}",
                path.display()
            );
        }
    }

    /// The saved custom notice text, or `None` when absent/blank.
    pub fn custom_text(&self) -> Option<String> {
        self.text.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The notice text to copy: the normalized custom text, or
    /// [`DEFAULT_CALL_NOTICE`] when absent or blank.
    pub fn resolved_text(&self) -> String {
        self.custom_text()
            .unwrap_or_else(|| DEFAULT_CALL_NOTICE.to_string())
    }

    /// Normalizes and saves `raw`; blank text or the default message clears
    /// `call_notice_text` so future loads fall back to [`DEFAULT_CALL_NOTICE`].
    pub fn set_text(&self, raw: &str) {
        let normalized = normalize_call_notice(raw).filter(|text| text != DEFAULT_CALL_NOTICE);
        {
            let mut guard = self.text.lock().unwrap_or_else(|e| e.into_inner());
            if *guard == normalized {
                return;
            }
            *guard = normalized.clone();
        }
        if let Some(path) = &self.path
            && let Err(error) = Settings::update(path, |s| s.call_notice_text = normalized)
        {
            eprintln!(
                "attune-app: could not save call notice text in {}: {error}",
                path.display()
            );
        }
    }
}

/// Where the live app keeps `settings.json`: its support folder
/// (`~/Library/Application Support/<bundle identifier>` on macOS,
/// `$XDG_DATA_HOME/Attune` or `~/.local/share/Attune` on Linux,
/// `%APPDATA%\Attune` on Windows; the same folder as its single-instance
/// lock).
pub fn path() -> Option<PathBuf> {
    crate::shell::support_dir().map(|dir| dir.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_start_in_the_system_language_until_the_person_chooses() {
        let nothing = Settings::default();
        assert_eq!(nothing.meeting_language(Some("da-DK")), Language::Danish);
        assert_eq!(nothing.meeting_language(Some("fr-FR")), Language::English);
        assert_eq!(nothing.meeting_language(None), Language::English);
        let chosen = Settings {
            language: Some(Language::English),
            ..Settings::default()
        };
        assert_eq!(chosen.meeting_language(Some("da-DK")), Language::English);
    }

    #[test]
    fn settings_written_before_the_view_choices_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        // As the build before them wrote it.
        fs::write(
            &path,
            br#"{
  "language": "da",
  "system_audio": "call-app",
  "terms": {
    "sales-call": ["Ledgerline"]
  },
  "speaker_detection": false,
  "live_map": true,
  "skipped_version": "0.3.0"
}
"#,
        )
        .unwrap();
        let old = Settings::load(&path);
        assert_eq!(old.language, Some(Language::Danish));
        assert_eq!(old.system_audio, Some(SystemAudio::AllApps));
        assert_eq!(
            old.global_terms,
            Terms::parse("Ledgerline"),
            "a type's terms are every meeting's now"
        );
        assert_eq!(old.skipped_version, Version::parse("0.3.0"));
        assert_eq!(
            (old.meeting_type, old.hide_fillers, old.timeline),
            (None, None, None),
            "nothing chosen yet"
        );
        assert_eq!(old.summary_format, None, "Standard, as before formats");
        // A choice saved now keeps everything the old file held.
        Settings::update(&path, |s| {
            s.meeting_type = Some("sales-call".into());
            s.hide_fillers = Some(false);
            s.timeline = Some(false);
            s.summary_format = Some("brief".into());
        })
        .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["language"], "da");
        assert_eq!(json["global_terms"], serde_json::json!(["Ledgerline"]));
        assert_eq!(json.get("terms"), None, "the old map is not written again");
        assert_eq!(json["meeting_type"], "sales-call");
        assert_eq!(json["hide_fillers"], false);
        assert_eq!(json["timeline"], false);
        assert_eq!(json["summary_format"], "brief");
        assert_eq!(
            json.get("speaker_detection"),
            None,
            "speaker detection is always on: not written again"
        );
    }

    #[test]
    fn settings_keep_the_persons_alert_rules_beside_what_an_older_file_held() {
        use attune_core::alerts::Level;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        // As the build before alert rules wrote it: no rules.
        fs::write(
            &path,
            br#"{
  "language": "en",
  "terms": {
    "sales-call": ["Ledgerline"]
  },
  "meeting_type": "sales-call",
  "hide_fillers": false
}
"#,
        )
        .unwrap();
        let old = Settings::load(&path);
        assert!(old.alert_rules.is_empty());
        assert_eq!(old.meeting_type.as_deref(), Some("sales-call"));
        let rules = vec![
            OwnRule {
                rule: Rule::new(
                    "Follow-up promised",
                    "someone says they will check",
                    Level::More,
                ),
                on: true,
            },
            OwnRule {
                rule: Rule::new("Competitor", "a competitor comes up", Level::Normal),
                on: false,
            },
        ];
        Settings::update(&path, |s| s.alert_rules = rules.clone()).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            json["alert_rules"][0],
            serde_json::json!({
                "name": "Follow-up promised",
                "when": "someone says they will check",
                "level": "more",
                "on": true
            })
        );
        assert_eq!(json["global_terms"][0], "Ledgerline", "the rest stays");
        assert_eq!(json["hide_fillers"], false);
        assert_eq!(Settings::load(&path).alert_rules, rules);
    }

    #[test]
    fn settings_keep_the_persons_meeting_types_cut_to_their_limits_beside_the_rest() {
        use attune_core::alerts::Level;
        use attune_core::meeting_types::LookFor;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        // As the build before own types wrote it: none.
        fs::write(
            &path,
            br#"{"language": "en", "meeting_type": "sales-call"}"#,
        )
        .unwrap();
        assert!(Settings::load(&path).meeting_types.is_empty());
        let board = MeetingType::new(
            "7d1f0c9e-2a4b-4c59-9e1d-3f6a8b2c4d10".into(),
            "Board review",
            vec![LookFor::new("Risk owner", "Who takes a risk on.")],
            vec![Rule::new("Budget", "the budget comes up", Level::More)],
            vec!["Numbers".into(), "Asks".into()],
        );
        Settings::update(&path, |s| s.meeting_types = vec![board.clone()]).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            json["meeting_types"][0],
            serde_json::json!({
                "id": "7d1f0c9e-2a4b-4c59-9e1d-3f6a8b2c4d10",
                "name": "Board review",
                "look_for": [{"name": "Risk owner", "description": "Who takes a risk on."}],
                "alert_rules": [{"name": "Budget", "when": "the budget comes up", "level": "more"}],
                "summary_sections": ["Numbers", "Asks"]
            })
        );
        assert_eq!(json["meeting_type"], "sales-call", "the rest stays");
        assert_eq!(Settings::load(&path).meeting_types, [board]);

        // A file edited past the limits reads within them.
        let long = "x".repeat(400);
        let kinds: Vec<serde_json::Value> = (0..20)
            .map(|n| serde_json::json!({"name": format!("Kind {n}"), "description": long}))
            .collect();
        let sections: Vec<String> = (0..20).map(|n| format!("Section {n}")).collect();
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "meeting_types": [{
                    "id": "a", "name": long, "look_for": kinds,
                    "alert_rules": [{"name": long, "when": long}],
                    "summary_sections": sections
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let read = Settings::load(&path).meeting_types;
        let kind = &read[0];
        assert_eq!(kind.name.chars().count(), MeetingType::MAX_NAME);
        assert_eq!(kind.look_for.len(), MeetingType::MAX_LOOK_FOR);
        assert_eq!(
            kind.look_for[0].description.chars().count(),
            LookFor::MAX_DESCRIPTION
        );
        assert_eq!(kind.alert_rules[0].name.chars().count(), Rule::MAX_NAME);
        assert_eq!(kind.alert_rules[0].when.chars().count(), Rule::MAX_WHEN);
        assert_eq!(kind.summary_sections.len(), MeetingType::MAX_SECTIONS);
    }

    #[test]
    fn settings_keep_custom_summary_formats_clamped_beside_the_rest() {
        use attune_core::summary_formats::{CustomSection, IncludedOutcomes, SummaryLength};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        fs::write(&path, br#"{"language": "en", "summary_format": "brief"}"#).unwrap();
        assert!(Settings::load(&path).summary_formats.is_empty());

        let memo = CustomSummaryFormat::new(
            "9f3a1c2d-8b4e-4d7a-9c5f-1e2d3c4b5a6f".into(),
            "Board memo",
            SummaryLength::Detailed,
            "Lead with numbers.",
            vec![CustomSection::new("Executive summary", "Two sentences.")],
            IncludedOutcomes {
                decisions: true,
                action_items: true,
                ..IncludedOutcomes::default()
            },
        );
        Settings::update(&path, |s| {
            s.summary_formats = vec![memo.clone()];
            s.summary_format = Some(memo.id.clone());
        })
        .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["language"], "en");
        assert_eq!(json["summary_format"], memo.id);
        assert_eq!(json["summary_formats"][0]["name"], "Board memo");
        assert_eq!(Settings::load(&path).summary_formats, [memo]);

        // A hand-edited file past the limits reads clamped within them.
        let long = "z".repeat(1_500);
        let sections: Vec<serde_json::Value> = (0..12)
            .map(|n| serde_json::json!({"title": format!("## Sec {n} {long}"), "instructions": long}))
            .collect();
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "summary_formats": [{
                    "id": "custom-1",
                    "name": long,
                    "instructions": long,
                    "sections": sections
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let read = Settings::load(&path).summary_formats;
        assert_eq!(read[0].name.chars().count(), CustomSummaryFormat::MAX_NAME);
        assert_eq!(
            read[0].instructions.chars().count(),
            CustomSummaryFormat::MAX_INSTRUCTIONS
        );
        assert_eq!(read[0].sections.len(), CustomSummaryFormat::MAX_SECTIONS);
        assert_eq!(
            read[0].sections[0].title.chars().count(),
            CustomSection::MAX_TITLE
        );
        assert_eq!(
            read[0].sections[0].instructions.chars().count(),
            CustomSection::MAX_INSTRUCTIONS
        );
    }

    #[test]
    fn settings_written_before_engine_choices_read_as_automatic_and_keep_the_rest() {
        use crate::engine_choice::{Engine, EngineChoices, Pass, Role};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        // As the build before engine choices wrote it.
        fs::write(
            &path,
            br#"{
  "language": "da",
  "speaker_detection": true,
  "summary_format": "brief"
}
"#,
        )
        .unwrap();
        let old = Settings::load(&path);
        assert!(old.speech_engines.is_empty() && old.speaker_engines.is_empty());
        let choices = EngineChoices::read(&old);
        assert!(choices.fallbacks().is_empty());
        assert_eq!(
            choices.get().picked(Role::Speakers(Pass::Live)),
            None,
            "Automatic"
        );
        // A pick saved now keeps what the old file held.
        let saving = choices.saving({
            let path = path.clone();
            move |change| Settings::update(&path, |s| change(s)).unwrap()
        });
        saving.choose(
            Role::Speech(Language::Danish, Pass::Final),
            Some(Engine::Speech(attune_asr::SpeechModel::ParakeetV3)),
            None,
        );
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["language"], "da");
        assert_eq!(json["summary_format"], "brief");
        assert_eq!(
            json["speech_engines"],
            serde_json::json!({"da": {"final": "parakeet-v3"}})
        );
        let read = EngineChoices::read(&Settings::load(&path));
        assert_eq!(
            read.get()
                .picked(Role::Speech(Language::Danish, Pass::Final)),
            Some(Engine::Speech(attune_asr::SpeechModel::ParakeetV3))
        );
    }

    #[test]
    fn settings_fold_every_types_terms_into_the_terms_for_every_meeting_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        fs::write(
            &path,
            br#"{
  "terms": {
    "one-on-one": ["Nordvik", "ledgerline"],
    "sales-call": ["Ledgerline", "Tallybook"]
  }
}
"#,
        )
        .unwrap();
        assert_eq!(
            Settings::load(&path).global_terms.as_slice(),
            ["Nordvik", "ledgerline", "Tallybook"],
            "each once, whatever its case, in the order the types are kept"
        );
        Settings::update(&path, |s| s.language = Some(Language::English)).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            json["global_terms"],
            serde_json::json!(["Nordvik", "ledgerline", "Tallybook"])
        );
        assert_eq!(json.get("terms"), None);
    }

    #[test]
    fn settings_save_and_load_the_chosen_language() {
        let dir = std::env::temp_dir().join(format!("attune-settings-{}", std::process::id()));
        let path = dir.join("nested").join(FILE);
        assert_eq!(Settings::load(&path), Settings::default(), "no file yet");
        let chosen = Settings {
            language: Some(Language::Danish),
            ..Settings::default()
        };
        chosen.save(&path).unwrap();
        assert_eq!(Settings::load(&path), chosen);
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["language"], "da");
        // Choosing the capture keeps the language, and the other way round.
        Settings::update(&path, |s| s.system_audio = Some(SystemAudio::AllAppsOnly)).unwrap();
        Settings::update(&path, |s| s.language = Some(Language::English)).unwrap();
        assert_eq!(
            Settings::load(&path),
            Settings {
                language: Some(Language::English),
                system_audio: Some(SystemAudio::AllAppsOnly),
                check_for_updates: None,
                ..Settings::default()
            }
        );
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["system_audio"], "all-apps-only");
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default(), "unreadable");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_user_name_round_trips_loads_old_files_and_normalizes_blank() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);

        // Old settings file without user_name still loads cleanly.
        fs::write(&path, br#"{"language": "en"}"#).unwrap();
        let old = Settings::load(&path);
        assert_eq!(old.user_name, None);

        // LabsPrefs loads None, then persists trimmed/single-line name and updates
        // the shared CoachConfig handle immediately.
        let labs = LabsPrefs::saved_in(path.clone());
        let handle = labs.coach_config_handle();
        assert_eq!(labs.user_name(), None);
        assert_eq!(handle.lock().unwrap().user_name, None);

        labs.set_user_name("  Anna\n  Lindholm  ");
        assert_eq!(labs.user_name().as_deref(), Some("Anna Lindholm"));
        assert_eq!(
            handle.lock().unwrap().user_name.as_deref(),
            Some("Anna Lindholm")
        );
        let reloaded = Settings::load(&path);
        assert_eq!(reloaded.user_name.as_deref(), Some("Anna Lindholm"));
        let labs_reloaded = LabsPrefs::saved_in(path.clone());
        assert_eq!(labs_reloaded.user_name().as_deref(), Some("Anna Lindholm"));

        // Blank name clears the setting and omits user_name from JSON.
        labs.set_user_name("   \n\t ");
        assert_eq!(labs.user_name(), None);
        assert_eq!(handle.lock().unwrap().user_name, None);
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json.get("user_name"), None);
        assert_eq!(json["language"], "en", "other settings stay");

        // Hand-edited blank user_name in settings.json loads as None.
        fs::write(&path, br#"{"language": "en", "user_name": "   "}"#).unwrap();
        assert_eq!(Settings::load(&path).user_name, None);
    }

    #[test]
    fn coach_name_hint_visibility_follows_coach_name_and_dismissal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let labs = LabsPrefs::saved_in(path.clone());

        // Hidden while coach is off.
        assert!(!labs.should_show_coach_name_hint());

        // Shown once coach is on and user_name is empty.
        labs.set_coach(true);
        assert!(labs.should_show_coach_name_hint());

        // Hidden when user_name is set; reappears if cleared while not dismissed.
        labs.set_user_name("Anna");
        assert!(!labs.should_show_coach_name_hint());
        labs.set_user_name("   ");
        assert!(labs.should_show_coach_name_hint());

        // Hidden once dismissed, and dismissal persists across reload.
        labs.dismiss_coach_name_hint();
        assert!(!labs.should_show_coach_name_hint());
        let reloaded = LabsPrefs::saved_in(path);
        assert!(reloaded.coach_name_hint_dismissed());
        assert!(!reloaded.should_show_coach_name_hint());
    }

    #[test]
    fn call_notice_defaults_off_normalizes_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);

        // Old settings file without call notice fields loads as off + default text.
        fs::write(&path, br#"{"language": "en"}"#).unwrap();
        let old = Settings::load(&path);
        assert_eq!(old.copy_call_notice, None);
        assert_eq!(old.call_notice_text, None);

        let prefs = CallNoticePrefs::saved_in(path.clone());
        assert!(!prefs.enabled(), "off by default");
        assert_eq!(prefs.custom_text(), None);
        assert_eq!(prefs.resolved_text(), DEFAULT_CALL_NOTICE);

        // Enabling persists copy_call_notice = true.
        prefs.set_enabled(true);
        assert!(prefs.enabled());
        assert_eq!(Settings::load(&path).copy_call_notice, Some(true));

        // Normalization trims outer whitespace, collapses newlines to single spaces,
        // and caps at 500 chars.
        prefs.set_text("  Hello team,\r\n\nI'm transcribing locally.  ");
        assert_eq!(
            prefs.custom_text().as_deref(),
            Some("Hello team, I'm transcribing locally.")
        );
        assert_eq!(
            prefs.resolved_text(),
            "Hello team, I'm transcribing locally."
        );
        let reloaded = CallNoticePrefs::saved_in(path.clone());
        assert!(reloaded.enabled());
        assert_eq!(
            reloaded.resolved_text(),
            "Hello team, I'm transcribing locally."
        );

        let long = "a".repeat(MAX_CALL_NOTICE_CHARS + 50);
        prefs.set_text(&long);
        assert_eq!(prefs.resolved_text().chars().count(), MAX_CALL_NOTICE_CHARS);

        // Blank text clears call_notice_text and falls back to DEFAULT_CALL_NOTICE.
        prefs.set_text("   \n\t ");
        assert_eq!(prefs.custom_text(), None);
        assert_eq!(prefs.resolved_text(), DEFAULT_CALL_NOTICE);
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json.get("call_notice_text"), None);
        assert_eq!(json["copy_call_notice"], true);
        assert_eq!(json["language"], "en", "other settings stay");

        // Hand-edited blank call_notice_text loads as None.
        fs::write(&path, br#"{"call_notice_text": "  \n  "}"#).unwrap();
        assert_eq!(Settings::load(&path).call_notice_text, None);
    }
}
