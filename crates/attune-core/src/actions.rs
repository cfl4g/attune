//! Tracked actions: one durable local list across every meeting, separate
//! from each meeting's `outcomes.json`.
//!
//! Each [`TrackedAction`] has a stable [`ActionId`] and zero or more
//! [`ActionSource`] links back to meetings (each keeping the source passage
//! times when known and a snapshot of the meeting's title and start time so
//! removing a meeting never leaves a dead link).
//!
//! Storage lives in `<meetings>/.actions/actions.json` behind an exclusive
//! lock (`active.lock`), written atomically through a synced temporary file
//! and directory sync ([`crate::store::write_atomically`]). Every write
//! reloads the current file first; a damaged file or one saved by a newer
//! version of Attune is never silently overwritten.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::date::{Day, Timestamp};
use crate::meeting::SavedMeeting;
use crate::outcomes::{Due, Outcome};
use crate::speakers::with_names;
use crate::store::{self, StoreError};
use crate::time::StreamTime;
use crate::transcript::MeetingId;

/// Hidden folder inside the meetings root holding the actions store.
pub const FOLDER: &str = ".actions";
/// File name of the versioned actions store.
pub const FILE: &str = "actions.json";
/// Format identifier recorded in every `actions.json`.
pub const FORMAT: &str = "attune-rs actions";
/// Current format version written by this build.
pub const VERSION: u32 = 1;

/// Serializes writes to the actions store within this process.
static ACTIONS_WRITE: Mutex<()> = Mutex::new(());

/// Stable identifier of one tracked action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionId(pub Uuid);

impl ActionId {
    pub fn new() -> Self {
        ActionId(Uuid::new_v4())
    }
}

impl Default for ActionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ActionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Normalizes an outcome title for case-insensitive matching within a meeting.
pub fn normalize_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// A link from a tracked action back to a meeting that raised or mentioned it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSource {
    pub meeting: MeetingId,
    /// Snapshot of the meeting's title when linked, shown if the meeting is
    /// later removed.
    pub meeting_title: String,
    /// Snapshot of when the meeting started.
    pub meeting_at: Timestamp,
    /// Stream times of the cited passages in that meeting, in meeting order.
    /// Empty when the action had no passage timestamp (e.g. an after-meeting note).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<StreamTime>,
    /// Normalized titles of extracted outcomes in this meeting that refer to
    /// this tracked action, so re-extraction or edits stay matched without duplicates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_titles: Vec<String>,
    pub linked_at: Timestamp,
}

impl ActionSource {
    /// Builds a source link for an extracted outcome in `meeting`.
    pub fn from_outcome(meeting: &SavedMeeting, outcome: &Outcome, linked_at: Timestamp) -> Self {
        let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
        let mut matched_titles = Vec::new();
        push_unique_title(&mut matched_titles, &outcome.title);
        if let Some(suggested) = &outcome.suggested_title {
            push_unique_title(&mut matched_titles, suggested);
        }
        let resolved = named(&outcome.title);
        push_unique_title(&mut matched_titles, &resolved);
        ActionSource {
            meeting: meeting.id,
            meeting_title: meeting.title.clone(),
            meeting_at: meeting.created_at,
            evidence: outcome.evidence.clone(),
            matched_titles,
            linked_at,
        }
    }

    /// Display title fallback when the meeting is no longer in the library.
    pub fn display_meeting_title(&self) -> &str {
        if self.meeting_title.trim().is_empty() {
            "Untitled meeting"
        } else {
            &self.meeting_title
        }
    }

    /// Merges additional evidence times and matched titles from the same meeting.
    fn merge_from(&mut self, other: &ActionSource) {
        if !other.meeting_title.trim().is_empty() {
            self.meeting_title = other.meeting_title.clone();
        }
        for &time in &other.evidence {
            if !self.evidence.contains(&time) {
                self.evidence.push(time);
            }
        }
        self.evidence.sort();
        for title in &other.matched_titles {
            push_unique_title(&mut self.matched_titles, title);
        }
    }

    fn matches_titles(&self, candidates: &[String]) -> bool {
        candidates
            .iter()
            .any(|candidate| self.matched_titles.iter().any(|t| t == candidate))
    }

    fn overlaps_evidence(&self, evidence: &[StreamTime]) -> bool {
        !self.evidence.is_empty()
            && !evidence.is_empty()
            && evidence.iter().any(|t| self.evidence.contains(t))
    }
}

/// One durable action in the master actions list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedAction {
    pub id: ActionId,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(flatten)]
    pub due: Option<Due>,
    /// Local calendar day of the meeting where a [`Due::Said`] phrase was spoken,
    /// so relative phrases keep resolving to the right date even if that meeting
    /// is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_reference_day: Option<Day>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ActionSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_to_reminders: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
}

impl TrackedAction {
    /// Resolves the due date against `due_reference_day` (or `fallback` if none).
    pub fn due_day(&self, fallback: Day) -> Option<Day> {
        let anchor = self.due_reference_day.unwrap_or(fallback);
        self.due.as_ref()?.day(anchor)
    }

    /// Whether this action links to `meeting`.
    pub fn has_meeting(&self, meeting: MeetingId) -> bool {
        self.sources.iter().any(|s| s.meeting == meeting)
    }

    /// The source link for `meeting`, if any.
    pub fn source_for(&self, meeting: MeetingId) -> Option<&ActionSource> {
        self.sources.iter().find(|s| s.meeting == meeting)
    }

    /// Converts this tracked action into an [`Outcome`] view for meeting-level
    /// surfaces (Reminders export, carry-over, summary listing), using `meeting`'s
    /// evidence times when linked.
    pub fn as_outcome_for(&self, meeting: MeetingId) -> Outcome {
        let evidence = self
            .source_for(meeting)
            .map(|s| s.evidence.clone())
            .unwrap_or_default();
        Outcome {
            kind: crate::outcomes::OutcomeKind::ActionItem,
            title: self.title.clone(),
            owner: self.owner.clone(),
            due: self.due.clone(),
            evidence,
            done: self.done,
            removed: false,
            edited: true,
            suggested_title: None,
            suggested_kind: None,
            sent_to_reminders: self.sent_to_reminders,
        }
    }
}

/// Finds the tracked action that corresponds to an extracted `outcome` in
/// `meeting`. Prefers a match whose evidence overlaps when titles collide.
pub fn find_for_outcome<'a>(
    actions: &'a [TrackedAction],
    meeting: MeetingId,
    outcome: &Outcome,
) -> Option<&'a TrackedAction> {
    let candidates = outcome_title_candidates(outcome);
    if candidates.is_empty() {
        return None;
    }
    if let Some(exact) = actions.iter().find(|action| {
        action.sources.iter().any(|source| {
            source.meeting == meeting
                && source.matches_titles(&candidates)
                && source.overlaps_evidence(&outcome.evidence)
        })
    }) {
        return Some(exact);
    }
    actions.iter().find(|action| {
        action
            .sources
            .iter()
            .any(|source| source.meeting == meeting && source.matches_titles(&candidates))
    })
}

fn outcome_title_candidates(outcome: &Outcome) -> Vec<String> {
    let mut out = Vec::new();
    push_unique_title(&mut out, &outcome.title);
    if let Some(suggested) = &outcome.suggested_title {
        push_unique_title(&mut out, suggested);
    }
    out
}

fn push_unique_title(list: &mut Vec<String>, raw: &str) {
    let normalized = normalize_title(raw);
    if !normalized.is_empty() && !list.contains(&normalized) {
        list.push(normalized);
    }
}

fn clean_owner(owner: Option<String>) -> Option<String> {
    owner
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn clean_due(due: Option<Due>) -> Option<Due> {
    match due {
        Some(Due::Said(words)) if words.trim().is_empty() => None,
        Some(Due::Said(words)) => Some(Due::Said(words.trim().to_string())),
        other => other,
    }
}

/// Fields for creating a manual tracked action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAction {
    pub title: String,
    pub owner: Option<String>,
    pub due: Option<Due>,
    pub due_reference_day: Option<Day>,
    pub project: Option<Uuid>,
}

/// Extracted meeting action being accepted into the master actions list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptOutcome {
    pub meeting: MeetingId,
    pub meeting_title: String,
    pub meeting_at: Timestamp,
    pub meeting_day: Day,
    pub project: Option<Uuid>,
    pub title: String,
    pub owner: Option<String>,
    pub due: Option<Due>,
    pub done: bool,
    pub sent_to_reminders: Option<Timestamp>,
    pub evidence: Vec<StreamTime>,
    pub matched_titles: Vec<String>,
}

impl AcceptOutcome {
    /// Builds an acceptance payload from a saved meeting and one of its action
    /// items, resolving speaker references `{P1}` to their current names.
    pub fn from_meeting(meeting: &SavedMeeting, outcome: &Outcome, meeting_day: Day) -> Self {
        let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
        let title = named(&outcome.title).trim().to_string();
        let owner = outcome.owner.as_deref().map(named);
        let mut matched_titles = Vec::new();
        push_unique_title(&mut matched_titles, &outcome.title);
        if let Some(suggested) = &outcome.suggested_title {
            push_unique_title(&mut matched_titles, suggested);
        }
        push_unique_title(&mut matched_titles, &title);
        AcceptOutcome {
            meeting: meeting.id,
            meeting_title: meeting.title.clone(),
            meeting_at: meeting.created_at,
            meeting_day,
            project: meeting.project,
            title,
            owner: clean_owner(owner),
            due: clean_due(outcome.due.clone()),
            done: outcome.done,
            sent_to_reminders: outcome.sent_to_reminders,
            evidence: outcome.evidence.clone(),
            matched_titles,
        }
    }
}

/// A change applied to an existing tracked action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionEdit {
    /// Edits all fields from the Actions page. A blank title keeps the current title.
    Update {
        title: String,
        owner: Option<String>,
        due: Option<Due>,
        due_reference_day: Option<Day>,
        project: Option<Uuid>,
    },
    /// Edits title, owner and due from a meeting card, preserving the action's project.
    UpdateFromMeeting {
        title: String,
        owner: Option<String>,
        due: Option<Due>,
        due_reference_day: Option<Day>,
    },
    /// Marks the action complete or reopens it.
    SetDone(bool),
    /// Records that the action was sent to Reminders at this time.
    SentToReminders(Timestamp),
    /// Attaches another meeting link (or merges evidence into an existing link
    /// for that meeting).
    LinkSource(ActionSource),
    /// Detaches a meeting's source link from this action.
    UnlinkMeeting(MeetingId),
}

#[derive(Deserialize)]
struct Header {
    format: String,
    version: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ActionsFile {
    format: String,
    version: u32,
    revision: u64,
    actions: Vec<TrackedAction>,
}

impl ActionsFile {
    fn empty() -> Self {
        ActionsFile {
            format: FORMAT.to_string(),
            version: VERSION,
            revision: 0,
            actions: Vec::new(),
        }
    }
}

/// Durable local store for tracked actions (`<meetings>/.actions/actions.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionStore {
    folder: PathBuf,
}

impl ActionStore {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        ActionStore {
            folder: folder.into(),
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn file_path(&self) -> PathBuf {
        self.folder.join(FILE)
    }

    /// Reads every tracked action from disk. Returns an empty list when no
    /// store file exists yet. Returns [`StoreError::Unreadable`] when the file
    /// is damaged or was written by a newer version of Attune.
    pub fn read(&self) -> Result<Vec<TrackedAction>, StoreError> {
        Ok(self.load()?.actions)
    }

    /// Adds a manual action and persists it atomically. Refuses a blank title.
    pub fn add(&self, new: NewAction, now: Timestamp) -> Result<TrackedAction, StoreError> {
        let title = new.title.trim().to_string();
        if title.is_empty() {
            return Err(StoreError::Unreadable {
                path: self.file_path(),
                reason: "an action needs a title".into(),
            });
        }
        let due = clean_due(new.due);
        let due_reference_day = match &due {
            Some(Due::Said(_)) => new.due_reference_day,
            _ => None,
        };
        let action = TrackedAction {
            id: ActionId::new(),
            title,
            done: false,
            owner: clean_owner(new.owner),
            due,
            due_reference_day,
            project: new.project,
            sources: Vec::new(),
            sent_to_reminders: None,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };
        self.mutate(|file| {
            file.actions.push(action.clone());
            Ok((true, action))
        })
    }

    /// Accepts an extracted meeting action. Returns `(action, true)` when a new
    /// tracked action was created, or `(existing, false)` without modifying the
    /// list when the same meeting outcome is already tracked.
    pub fn accept(
        &self,
        item: AcceptOutcome,
        now: Timestamp,
    ) -> Result<(TrackedAction, bool), StoreError> {
        self.mutate(|file| {
            if let Some(existing) = find_existing_for_accept(&file.actions, &item) {
                return Ok((false, (existing.clone(), false)));
            }
            let action = build_from_accept(item, now)?;
            file.actions.push(action.clone());
            Ok((true, (action, true)))
        })
    }

    /// Accepts every unaccepted action in `items` in one atomic write. Items
    /// already tracked are skipped without creating duplicates.
    pub fn accept_all(
        &self,
        items: Vec<AcceptOutcome>,
        now: Timestamp,
    ) -> Result<Vec<TrackedAction>, StoreError> {
        self.mutate(|file| {
            let mut added = Vec::new();
            for item in items {
                if find_existing_for_accept(&file.actions, &item).is_some() {
                    continue;
                }
                if item.title.trim().is_empty() {
                    continue;
                }
                let action = build_from_accept(item, now)?;
                file.actions.push(action.clone());
                added.push(action);
            }
            Ok((!added.is_empty(), added))
        })
    }

    /// Applies `edit` to tracked action `id` and persists atomically.
    pub fn edit(
        &self,
        id: ActionId,
        edit: &ActionEdit,
        now: Timestamp,
    ) -> Result<TrackedAction, StoreError> {
        self.mutate(|file| {
            let Some(action) = file.actions.iter_mut().find(|a| a.id == id) else {
                return Err(StoreError::NoSuchAction);
            };
            let changed = apply_edit(action, edit, now);
            Ok((changed, action.clone()))
        })
    }

    /// Deletes tracked action `id`. Returns `true` if it existed and was removed.
    pub fn delete(&self, id: ActionId) -> Result<bool, StoreError> {
        self.mutate(|file| {
            let before = file.actions.len();
            file.actions.retain(|a| a.id != id);
            let removed = file.actions.len() != before;
            Ok((removed, removed))
        })
    }

    /// Deletes every tracked action linked to `meeting`. Returns how many were
    /// removed. Called only when the user explicitly opts in during meeting
    /// deletion.
    pub fn delete_for_meeting(&self, meeting: MeetingId) -> Result<usize, StoreError> {
        self.mutate(|file| {
            let before = file.actions.len();
            file.actions.retain(|a| !a.has_meeting(meeting));
            let removed = before - file.actions.len();
            Ok((removed > 0, removed))
        })
    }

    fn load(&self) -> Result<ActionsFile, StoreError> {
        let path = self.file_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ActionsFile::empty());
            }
            Err(error) => return Err(StoreError::Io { path, error }),
        };
        let unreadable = |reason: String| StoreError::Unreadable {
            path: path.clone(),
            reason,
        };
        let header: Header =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
        if header.format != FORMAT {
            return Err(unreadable(format!(
                "not an Attune actions file ({:?})",
                header.format
            )));
        }
        if header.version > VERSION {
            return Err(unreadable(format!(
                "saved by a newer Attune (format version {})",
                header.version
            )));
        }
        serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))
    }

    /// Loads, mutates and atomically rewrites `actions.json` under both an
    /// in-process mutex and an exclusive advisory lock file. Never overwrites
    /// an unreadable or newer-version file.
    fn mutate<R>(
        &self,
        change: impl FnOnce(&mut ActionsFile) -> Result<(bool, R), StoreError>,
    ) -> Result<R, StoreError> {
        let _guard = ACTIONS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        store::owner_only_dir(&self.folder, true)?;
        let _lock = self.acquire_lock()?;
        // Always load from disk first: refuses to overwrite a damaged or newer file.
        let mut file = self.load()?;
        let (changed, result) = change(&mut file)?;
        if !changed {
            return Ok(result);
        }
        file.format = FORMAT.to_string();
        file.version = VERSION;
        file.revision += 1;
        let path = self.file_path();
        let mut bytes =
            serde_json::to_vec_pretty(&file).map_err(|error| StoreError::Unreadable {
                path,
                reason: error.to_string(),
            })?;
        bytes.push(b'\n');
        store::write_atomically(&self.folder, FILE, &bytes)?;
        Ok(result)
    }

    fn acquire_lock(&self) -> Result<File, StoreError> {
        let path = self.folder.join(store::LOCK);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(&path).map_err(|error| StoreError::Io {
            path: path.clone(),
            error,
        })?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => StoreError::Busy(self.folder.clone()),
            fs::TryLockError::Error(error) => StoreError::Io { path, error },
        })?;
        Ok(lock)
    }
}

fn find_existing_for_accept<'a>(
    actions: &'a [TrackedAction],
    item: &AcceptOutcome,
) -> Option<&'a TrackedAction> {
    let mut candidates = item.matched_titles.clone();
    push_unique_title(&mut candidates, &item.title);
    if candidates.is_empty() {
        return None;
    }
    if let Some(exact) = actions.iter().find(|action| {
        action.sources.iter().any(|source| {
            source.meeting == item.meeting
                && source.matches_titles(&candidates)
                && source.overlaps_evidence(&item.evidence)
        })
    }) {
        return Some(exact);
    }
    actions.iter().find(|action| {
        action
            .sources
            .iter()
            .any(|source| source.meeting == item.meeting && source.matches_titles(&candidates))
    })
}

fn build_from_accept(item: AcceptOutcome, now: Timestamp) -> Result<TrackedAction, StoreError> {
    let title = item.title.trim().to_string();
    if title.is_empty() {
        return Err(StoreError::Unreadable {
            path: PathBuf::from(FILE),
            reason: "an action needs a title".into(),
        });
    }
    let due = clean_due(item.due);
    let due_reference_day = match &due {
        Some(Due::Said(_)) => Some(item.meeting_day),
        _ => None,
    };
    let mut matched_titles = Vec::new();
    for t in &item.matched_titles {
        push_unique_title(&mut matched_titles, t);
    }
    push_unique_title(&mut matched_titles, &title);
    let mut evidence = item.evidence;
    evidence.sort();
    evidence.dedup();
    Ok(TrackedAction {
        id: ActionId::new(),
        title,
        done: item.done,
        owner: clean_owner(item.owner),
        due,
        due_reference_day,
        project: item.project,
        sources: vec![ActionSource {
            meeting: item.meeting,
            meeting_title: item.meeting_title,
            meeting_at: item.meeting_at,
            evidence,
            matched_titles,
            linked_at: now,
        }],
        sent_to_reminders: item.sent_to_reminders,
        created_at: now,
        updated_at: now,
        completed_at: item.done.then_some(now),
    })
}

fn apply_edit(action: &mut TrackedAction, edit: &ActionEdit, now: Timestamp) -> bool {
    match edit {
        ActionEdit::Update {
            title,
            owner,
            due,
            due_reference_day,
            project,
        } => {
            let next_title = match title.trim() {
                "" => action.title.clone(),
                t => t.to_string(),
            };
            let next_owner = clean_owner(owner.clone());
            let next_due = clean_due(due.clone());
            let next_ref = match &next_due {
                Some(Due::Said(_)) => (*due_reference_day).or(action.due_reference_day),
                _ => None,
            };
            if next_title == action.title
                && next_owner == action.owner
                && next_due == action.due
                && next_ref == action.due_reference_day
                && *project == action.project
            {
                return false;
            }
            action.title = next_title;
            action.owner = next_owner;
            action.due = next_due;
            action.due_reference_day = next_ref;
            action.project = *project;
            action.updated_at = now;
            true
        }
        ActionEdit::UpdateFromMeeting {
            title,
            owner,
            due,
            due_reference_day,
        } => {
            let next_title = match title.trim() {
                "" => action.title.clone(),
                t => t.to_string(),
            };
            let next_owner = clean_owner(owner.clone());
            let next_due = clean_due(due.clone());
            let next_ref = match &next_due {
                Some(Due::Said(_)) => (*due_reference_day).or(action.due_reference_day),
                _ => None,
            };
            if next_title == action.title
                && next_owner == action.owner
                && next_due == action.due
                && next_ref == action.due_reference_day
            {
                return false;
            }
            action.title = next_title;
            action.owner = next_owner;
            action.due = next_due;
            action.due_reference_day = next_ref;
            action.updated_at = now;
            true
        }
        ActionEdit::SetDone(done) => {
            if action.done == *done {
                return false;
            }
            action.done = *done;
            action.completed_at = if *done { Some(now) } else { None };
            action.updated_at = now;
            true
        }
        ActionEdit::SentToReminders(at) => {
            if action.sent_to_reminders == Some(*at) {
                return false;
            }
            action.sent_to_reminders = Some(*at);
            action.updated_at = now;
            true
        }
        ActionEdit::LinkSource(source) => {
            if let Some(existing) = action
                .sources
                .iter_mut()
                .find(|s| s.meeting == source.meeting)
            {
                let before = existing.clone();
                existing.merge_from(source);
                if *existing == before {
                    return false;
                }
            } else {
                let mut added = source.clone();
                added.evidence.sort();
                added.evidence.dedup();
                action.sources.push(added);
            }
            action.updated_at = now;
            true
        }
        ActionEdit::UnlinkMeeting(meeting) => {
            let before = action.sources.len();
            action.sources.retain(|s| s.meeting != *meeting);
            if action.sources.len() == before {
                return false;
            }
            action.updated_at = now;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    fn day(y: i64, m: i64, d: i64) -> Day {
        Day::from_civil(y, m, d).unwrap()
    }

    fn sample_accept(meeting: MeetingId, title: &str, secs: f64) -> AcceptOutcome {
        AcceptOutcome {
            meeting,
            meeting_title: "Planning".into(),
            meeting_at: ts("2026-11-02T10:00:00Z"),
            meeting_day: day(2026, 11, 2),
            project: None,
            title: title.into(),
            owner: Some("Grace".into()),
            due: Some(Due::Said("by Friday".into())),
            done: false,
            sent_to_reminders: None,
            evidence: vec![StreamTime::from_secs_f64(secs)],
            matched_titles: vec![normalize_title(title)],
        }
    }

    #[test]
    fn restart_preserves_actions_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        let store = ActionStore::new(&folder);
        let m1 = MeetingId::new();
        let m2 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        let (accepted, created) = store
            .accept(sample_accept(m1, "Draft the café opening budget", 5.0), now)
            .unwrap();
        assert!(created);
        store
            .edit(
                accepted.id,
                &ActionEdit::LinkSource(ActionSource {
                    meeting: m2,
                    meeting_title: "Follow-up".into(),
                    meeting_at: ts("2026-11-09T10:00:00Z"),
                    evidence: vec![StreamTime::from_secs_f64(12.0)],
                    matched_titles: vec!["check café budget".into()],
                    linked_at: ts("2026-11-09T10:30:00Z"),
                }),
                ts("2026-11-09T10:30:00Z"),
            )
            .unwrap();

        // Simulate restart: brand-new ActionStore handle on the same folder.
        let restarted = ActionStore::new(&folder);
        let loaded = restarted.read().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, accepted.id);
        assert_eq!(loaded[0].title, "Draft the café opening budget");
        assert_eq!(loaded[0].sources.len(), 2);
        assert_eq!(loaded[0].sources[0].meeting, m1);
        assert_eq!(loaded[0].sources[1].meeting, m2);
        assert_eq!(
            loaded[0].due_day(day(2026, 12, 1)),
            Some(day(2026, 11, 6)),
            "relative due date keeps original meeting day even on a later fallback day"
        );
    }

    #[test]
    fn double_accept_and_accept_all_never_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        let (first, created1) = store
            .accept(sample_accept(m1, "Draft the café opening budget", 5.0), now)
            .unwrap();
        assert!(created1);
        let (second, created2) = store
            .accept(sample_accept(m1, "draft the café opening budget", 5.0), now)
            .unwrap();
        assert!(!created2);
        assert_eq!(first.id, second.id);
        assert_eq!(store.read().unwrap().len(), 1);

        // Even after the title is edited on the Actions page, re-accepting the
        // original extracted outcome matches its `matched_titles` and does not duplicate.
        store
            .edit(
                first.id,
                &ActionEdit::Update {
                    title: "Finalize café budget".into(),
                    owner: Some("Grace".into()),
                    due: Some(Due::On(day(2026, 11, 14))),
                    due_reference_day: None,
                    project: None,
                },
                ts("2026-11-03T09:00:00Z"),
            )
            .unwrap();
        let added = store
            .accept_all(
                vec![
                    sample_accept(m1, "Draft the café opening budget", 5.0),
                    sample_accept(m1, "Confirm espresso machine delivery", 20.0),
                ],
                ts("2026-11-03T09:05:00Z"),
            )
            .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].title, "Confirm espresso machine delivery");
        assert_eq!(store.read().unwrap().len(), 2);
    }

    #[test]
    fn damaged_file_is_refused_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir_all(&folder).unwrap();
        let damaged = b"{not valid json";
        fs::write(folder.join(FILE), damaged).unwrap();

        let store = ActionStore::new(&folder);
        assert!(matches!(store.read(), Err(StoreError::Unreadable { .. })));
        let err = store.add(
            NewAction {
                title: "Must not overwrite".into(),
                owner: None,
                due: None,
                due_reference_day: None,
                project: None,
            },
            ts("2026-11-02T10:30:00Z"),
        );
        assert!(matches!(err, Err(StoreError::Unreadable { .. })));
        assert_eq!(fs::read(folder.join(FILE)).unwrap(), damaged);
    }

    #[test]
    fn newer_version_file_is_refused_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir_all(&folder).unwrap();
        let future = serde_json::json!({
            "format": FORMAT,
            "version": VERSION + 1,
            "revision": 7,
            "actions": []
        });
        let bytes = serde_json::to_vec_pretty(&future).unwrap();
        fs::write(folder.join(FILE), &bytes).unwrap();

        let store = ActionStore::new(&folder);
        match store.read() {
            Err(StoreError::Unreadable { reason, .. }) => {
                assert!(reason.contains("newer Attune"), "{reason}");
            }
            other => panic!("expected newer-version Unreadable error, got {other:?}"),
        }
        let err = store.add(
            NewAction {
                title: "Must not overwrite newer version".into(),
                owner: None,
                due: None,
                due_reference_day: None,
                project: None,
            },
            ts("2026-11-02T10:30:00Z"),
        );
        assert!(matches!(err, Err(StoreError::Unreadable { .. })));
        assert_eq!(fs::read(folder.join(FILE)).unwrap(), bytes);
    }

    #[test]
    fn interrupted_write_leftover_tmp_does_not_damage_existing_actions() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        let store = ActionStore::new(&folder);
        let now = ts("2026-11-02T10:30:00Z");

        let saved = store
            .add(
                NewAction {
                    title: "Send supplier quote".into(),
                    owner: Some("Ada".into()),
                    due: Some(Due::On(day(2026, 11, 10))),
                    due_reference_day: None,
                    project: None,
                },
                now,
            )
            .unwrap();

        // Simulate a crash or full disk mid-write that left a truncated .tmp file.
        fs::write(folder.join(format!("{FILE}.tmp")), b"{\"format\":\"attune").unwrap();

        let loaded = store.read().unwrap();
        assert_eq!(loaded, vec![saved.clone()]);

        // A subsequent write cleanly replaces the .tmp file and updates actions.json.
        let updated = store
            .edit(
                saved.id,
                &ActionEdit::SetDone(true),
                ts("2026-11-03T10:00:00Z"),
            )
            .unwrap();
        assert!(updated.done);
        assert!(store.read().unwrap()[0].done);
    }

    #[test]
    fn edits_from_actions_page_and_meeting_update_same_record() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let project = Uuid::new_v4();
        let now = ts("2026-11-02T10:30:00Z");

        let mut accept = sample_accept(m1, "Draft budget", 5.0);
        accept.project = Some(project);
        let (action, _) = store.accept(accept, now).unwrap();

        // Edit from meeting view: keeps project, updates due date.
        let from_meeting = store
            .edit(
                action.id,
                &ActionEdit::UpdateFromMeeting {
                    title: "Draft Q4 budget".into(),
                    owner: Some("Grace".into()),
                    due: Some(Due::On(day(2026, 11, 20))),
                    due_reference_day: None,
                },
                ts("2026-11-03T08:00:00Z"),
            )
            .unwrap();
        assert_eq!(from_meeting.project, Some(project));
        assert_eq!(from_meeting.due, Some(Due::On(day(2026, 11, 20))));

        // Edit from Actions page: marks complete, then reopens, then changes project.
        let done = store
            .edit(
                action.id,
                &ActionEdit::SetDone(true),
                ts("2026-11-04T08:00:00Z"),
            )
            .unwrap();
        assert!(done.done);
        assert_eq!(done.completed_at, Some(ts("2026-11-04T08:00:00Z")));

        let reopened = store
            .edit(
                action.id,
                &ActionEdit::SetDone(false),
                ts("2026-11-05T08:00:00Z"),
            )
            .unwrap();
        assert!(!reopened.done);
        assert_eq!(reopened.completed_at, None);

        let all = store.read().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, action.id);
        assert_eq!(all[0].title, "Draft Q4 budget");
        assert_eq!(all[0].due, Some(Due::On(day(2026, 11, 20))));
    }

    #[test]
    fn delete_for_meeting_only_removes_actions_linked_to_that_meeting() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let m2 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        store
            .accept(sample_accept(m1, "From meeting A", 5.0), now)
            .unwrap();
        let (from_b, _) = store
            .accept(sample_accept(m2, "From meeting B", 8.0), now)
            .unwrap();
        let manual = store
            .add(
                NewAction {
                    title: "Manual task".into(),
                    owner: None,
                    due: None,
                    due_reference_day: None,
                    project: None,
                },
                now,
            )
            .unwrap();

        let removed = store.delete_for_meeting(m1).unwrap();
        assert_eq!(removed, 1);
        let remaining = store.read().unwrap();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().any(|a| a.id == from_b.id));
        assert!(remaining.iter().any(|a| a.id == manual.id));
    }
}
