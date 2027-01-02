//! The meeting library: every saved meeting in the meetings folder (and the
//! Swift Attune's, read only), a catalog of them, and a search over their
//! titles, speakers, notes, current summaries and transcripts.
//!
//! - [`Catalog`] reads the folders: a folder is read again only when the
//!   sizes and times of the files it is read from, or whether its lock is
//!   held, have changed; unreadable folders are listed as skipped, never
//!   repaired.
//! - The search: every query word must appear in one field, ignoring case
//!   and accents (`fold`); up to five hits per meeting, newest meeting
//!   first.
//! - Projects ([`crate::projects`]): Attune's own, which the person
//!   makes, renames, edits and deletes here ([`Library::create_project`],
//!   [`Library::save_project`], [`Library::delete_project`]), and the Swift
//!   Attune's, read beside its sessions and never written; each meeting
//!   says which it belongs to, and an Attune meeting is filed in one
//!   here ([`Library::file`]). The next meeting in a project shows the
//!   action items the one before left open
//!   ([`LibrarySnapshot::carried_over`]).
//! - [`Library`] is the `attune-library` thread. It rescans when asked and
//!   at an interval, and publishes [`LibrarySnapshot`]s the way the session
//!   publishes its state ([`crate::publish`]). Each snapshot holds every
//!   meeting as read ([`LibrarySnapshot::open`]), so the window shows one
//!   without reading the disk. The person's speaker edits are saved on this
//!   thread too ([`Library::edit`]), and so are their outcome edits
//!   ([`Library::edit_outcome`]), their summary edits and restores
//!   ([`Library::edit_summary`]), and their notes, added, rewritten and
//!   deleted ([`Library::add_note`], [`Library::edit_note`]); the edited
//!   meeting is published as saved. A meeting moved to the Trash
//!   ([`Library::trash`]) leaves the next publication. This core has no
//!   platform code to watch the folders with, so it
//!   compares file stamps on a timer, and the app asks for a rescan
//!   whenever it saves.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, SystemTime};

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::actions::{
    self, AcceptOutcome, ActionEdit, ActionId, ActionSource, DismissId, DismissOutcome,
    DismissedOutcome, MeetingResolution, NewAction, OutcomeResolution, TrackedAction,
};
use crate::clock::Clock;
use crate::correction::TranscriptEdit;
use crate::date::Timestamp;
use crate::meeting::{Origin, SavedMeeting, Status};
use crate::notes::{Note, NoteEdit};
use crate::outcomes::{
    MeetingOutcomes, Outcome, OutcomeEdit, OutcomeId, OutcomeKind, Progress, SectionBody,
    SummaryEdit,
};
use crate::projects;
pub use crate::projects::Project;
use crate::publish::{Publisher, Snapshot};
use crate::speakers::with_names;
use crate::store::{self, MeetingDetails, MeetingStore, SpeakerEdit};
use crate::swift;
use crate::time::StreamTime;
use crate::transcript::{MeetingId, Passage, PassageId};

/// Hits listed per meeting.
pub const HITS_PER_MEETING: usize = 5;

/// One meeting as a list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct MeetingSummary {
    pub id: MeetingId,
    pub origin: Origin,
    pub folder: PathBuf,
    pub title: String,
    pub created_at: Timestamp,
    pub duration: StreamTime,
    pub status: Status,
    /// The voices' names, in the order they first speak.
    pub speakers: Vec<String>,
    pub passages: usize,
    /// The [`Project`] it is filed in (a Swift meeting's `projectID`).
    pub project: Option<uuid::Uuid>,
    pub pinned: bool,
    pub archived: bool,
}

/// Every project the library knows, by name: Attune's own (in
/// `meetings`' projects folder) and the Swift Attune's (`Projects` beside
/// its sessions folder `swift`). A project in both is Attune's.
fn read_projects(meetings: &Path, swift: Option<&Path>) -> Vec<Project> {
    let mut found = projects::read(&meetings.join(projects::FOLDER), Origin::Attune);
    let theirs = swift
        .and_then(Path::parent)
        .map(|parent| projects::read(&parent.join("Projects"), Origin::Swift))
        .unwrap_or_default();
    for project in theirs {
        if !found.iter().any(|p| p.id == project.id) {
            found.push(project);
        }
    }
    projects::sort(&mut found);
    found
}

impl MeetingSummary {
    pub fn display_title(&self) -> &str {
        if self.title.is_empty() {
            "Untitled meeting"
        } else {
            &self.title
        }
    }
}

/// A folder that could not be read as a meeting.
#[derive(Clone, Debug, PartialEq)]
pub struct Skipped {
    pub folder: PathBuf,
    pub reason: String,
}

/// Where a hit is.
#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Title,
    Speakers,
    Passage {
        id: PassageId,
        start: StreamTime,
        speaker: String,
    },
    /// One of the person's notes: its time, and the passage there (none
    /// for a note added after the meeting).
    Note {
        at: Option<StreamTime>,
        passage: Option<PassageId>,
    },
    /// A section of the current summary, by its title.
    Summary {
        section: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub field: Field,
    /// About 120 characters around the first query word.
    pub snippet: String,
}

/// One meeting that matched, with where.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchResult {
    pub meeting: MeetingId,
    pub hits: Vec<Hit>,
}

/// A meeting as it was read, its passages, and its searchable text folded
/// once when it is read. The library keeps every meeting it lists, so
/// opening one, searching it or exporting it reads nothing from disk.
#[derive(Debug)]
struct Entry {
    meeting: Arc<SavedMeeting>,
    passages: Arc<[Passage]>,
    title: String,
    speakers: (String, String),
    /// Each passage's "speaker text", folded, by index in `passages`.
    folded: Vec<String>,
    /// Each note's words, folded, by index in the meeting's notes.
    notes: Vec<String>,
    /// Each section of the current summary the model wrote or the person
    /// edited, once the outcomes are written: its title, its text with
    /// voices named, and that text folded.
    summary: Vec<(String, String, String)>,
}

impl Entry {
    fn new(meeting: SavedMeeting) -> Self {
        let speakers = speakers_of(&meeting).join(", ");
        let passages: Arc<[Passage]> = meeting.passages().into();
        let folded = passages
            .iter()
            .map(|passage| {
                let speaker = meeting.speaker_name(passage.speaker);
                fold(&format!("{speaker} {}", passage.text()))
            })
            .collect();
        let summary = match (&meeting.progress, meeting.summary()) {
            (Some(Progress::Written(_)), Some(current)) => current
                .sections
                .iter()
                .filter_map(|section| match &section.body {
                    SectionBody::Written(text) => {
                        let named = with_names(text, |s| meeting.speaker_name(Some(s)));
                        let folded = fold(&named);
                        Some((section.title.clone(), named, folded))
                    }
                    SectionBody::Outcomes(_) => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        Entry {
            summary,
            title: fold(&meeting.title),
            notes: meeting.notes.iter().map(|note| fold(&note.text)).collect(),
            speakers: (speakers.clone(), fold(&speakers)),
            meeting: Arc::new(meeting),
            passages,
            folded,
        }
    }
}

/// A meeting the library has read, to show: shared with the library, never
/// edited, replaced by a new one when its folder changes.
#[derive(Clone, Debug)]
pub struct OpenMeeting {
    pub meeting: Arc<SavedMeeting>,
    /// `meeting.passages()`, grouped once when it was read.
    pub passages: Arc<[Passage]>,
}

impl OpenMeeting {
    /// Whether `other` is the same reading of the same meeting.
    pub fn same(&self, other: &OpenMeeting) -> bool {
        Arc::ptr_eq(&self.meeting, &other.meeting)
    }
}

/// The action items the meeting before one in its project left open, to
/// show on the next: they stay in that
/// meeting, where marking one done saves it.
#[derive(Clone, Debug)]
pub struct CarriedOver {
    /// The project's meeting before.
    pub meeting: Arc<SavedMeeting>,
    /// Its action items neither done nor removed, in its order (reflecting
    /// tracked action state where tracked).
    pub items: Vec<Outcome>,
    /// For each item in `items`, the [`ActionId`] when backed by a tracked
    /// action, or `None` for an untracked meeting outcome.
    pub tracked_ids: Vec<Option<ActionId>>,
}

/// An edit the library could not save.
#[derive(Clone, Debug, PartialEq)]
pub struct FailedEdit {
    /// Which edit, counting from 1 the edits the library was asked for: a
    /// second failure of the same edit is news, though it reads the same.
    pub edit: u64,
    /// The meeting edited; `None` for a project's edit.
    pub meeting: Option<MeetingId>,
    pub reason: String,
}

/// The failure of edit number `edit`, if it failed.
fn failure(
    edit: u64,
    meeting: Option<MeetingId>,
    saved: Result<(), store::StoreError>,
) -> Option<FailedEdit> {
    saved.err().map(|error| FailedEdit {
        edit,
        meeting,
        reason: error.to_string(),
    })
}

/// One open, unaccepted, non-dismissed action item waiting in "To review".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewItem {
    /// Original outcome from the meeting's `outcomes.json` (used with
    /// [`AcceptOutcome::from_meeting`], [`DismissOutcome::from_meeting`], and
    /// the Link dialog).
    pub outcome: Outcome,
    /// Title with speaker references `{P1}` resolved to names.
    pub title: String,
    /// Owner with speaker references resolved to names.
    pub owner: Option<String>,
    /// Candidate tracked action IDs when [`actions::resolve_meeting_outcomes`]
    /// flagged this item as [`OutcomeResolution::Ambiguous`].
    pub possible_matches: Vec<ActionId>,
    /// Pre-folded `"<title> <owner>"` for frame-time text filtering.
    pub search_text: String,
}

/// One meeting's group of open unaccepted action items for "To review".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewMeeting {
    pub meeting: MeetingId,
    pub title: String,
    pub created_at: Timestamp,
    pub project: Option<uuid::Uuid>,
    pub origin: Origin,
    /// Pre-folded display title for frame-time text filtering.
    pub search_title: String,
    /// Open, unaccepted, non-dismissed action items in meeting order.
    pub items: Vec<ReviewItem>,
}

impl ReviewMeeting {
    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            "Untitled meeting"
        } else {
            &self.title
        }
    }
}

/// A dismissed review item that currently suppresses an open unaccepted action
/// item in an active (non-archived, non-trashed) meeting, shown in the
/// collapsible Dismissed restore list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DismissedReviewItem {
    pub id: DismissId,
    pub meeting: MeetingId,
    pub meeting_title: String,
    pub project: Option<uuid::Uuid>,
    pub title: String,
    pub owner: Option<String>,
    pub dismissed_at: Timestamp,
    /// Pre-folded `"<title> <owner> <meeting_title>"` for frame-time filtering.
    pub search_text: String,
}

/// The library at a moment: immutable, shared, replaced whole on change.
#[derive(Clone, Debug, Default)]
pub struct LibrarySnapshot {
    /// Increases by one each time a changed snapshot is published.
    pub revision: u64,
    /// The first scan has finished.
    pub loaded: bool,
    /// Newest first.
    pub meetings: Arc<[MeetingSummary]>,
    pub skipped: Arc<[Skipped]>,
    /// Every project, Attune's and the Swift Attune's, by name.
    pub projects: Arc<[Project]>,
    /// Every tracked action in the durable actions store.
    pub actions: Arc<[TrackedAction]>,
    /// Every dismissed review item recorded in `actions.json`.
    pub dismissed: Arc<[DismissedOutcome]>,
    /// Precomputed "To review" groups across all non-archived meetings, newest
    /// meeting first, built on the library thread so the UI never reads disk or
    /// re-resolves every meeting on each frame.
    pub review_meetings: Arc<[ReviewMeeting]>,
    /// Currently suppressed open action items (for the collapsible Dismissed
    /// restore list), newest dismissed first.
    pub dismissed_reviews: Arc<[DismissedReviewItem]>,
    /// Set when `actions.json` could not be read (damaged or newer version);
    /// writes are refused until resolved so nothing is silently overwritten.
    pub actions_error: Option<String>,
    /// The last edit (a speaker's, a project, a filing) that could not be
    /// saved, until one is.
    pub failed_edit: Option<FailedEdit>,
    /// Each entry is shared with the catalog's cache and replaced only when
    /// its folder changed, so comparing pointers compares content.
    index: Arc<HashMap<MeetingId, Arc<Entry>>>,
}

impl Snapshot for LibrarySnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }
    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }
    fn same_content(&self, other: &Self) -> bool {
        self.loaded == other.loaded
            && self.meetings == other.meetings
            && self.skipped == other.skipped
            && self.projects == other.projects
            && self.actions == other.actions
            && self.dismissed == other.dismissed
            && self.actions_error == other.actions_error
            && self.failed_edit == other.failed_edit
            && self.index.len() == other.index.len()
            && self.index.iter().all(|(id, entry)| {
                other
                    .index
                    .get(id)
                    .is_some_and(|theirs| Arc::ptr_eq(entry, theirs))
            })
    }
}

impl LibrarySnapshot {
    pub fn meeting(&self, id: MeetingId) -> Option<&MeetingSummary> {
        self.meetings.iter().find(|m| m.id == id)
    }

    /// The tracked action with `id`, if present.
    pub fn action(&self, id: ActionId) -> Option<&TrackedAction> {
        self.actions.iter().find(|a| a.id == id)
    }

    /// The tracked action corresponding unambiguously to an extracted `outcome`
    /// in `meeting`.
    pub fn tracked_action_for(
        &self,
        meeting: MeetingId,
        outcome: &Outcome,
    ) -> Option<&TrackedAction> {
        let resolution = match self.index.get(&meeting) {
            Some(entry) => {
                self.resolve_meeting_actions(&entry.meeting, std::slice::from_ref(outcome))
            }
            None => actions::resolve_meeting_outcomes(
                &self.actions,
                meeting,
                std::slice::from_ref(outcome),
                |s| s.to_string(),
            ),
        };
        match resolution.outcomes.into_iter().next() {
            Some(OutcomeResolution::Tracked(action)) => Some(action),
            _ => None,
        }
    }

    /// Resolves every extracted action item in `meeting` against tracked
    /// actions, distinguishing unambiguous matches, ambiguous overlaps,
    /// untracked items, and tracked actions no longer mentioned in `extracted`.
    pub fn resolve_meeting_actions(
        &self,
        meeting: &SavedMeeting,
        extracted: &[Outcome],
    ) -> MeetingResolution<'_> {
        actions::resolve_meeting_outcomes(&self.actions, meeting.id, extracted, |text| {
            with_names(text, |s| meeting.speaker_name(Some(s)))
        })
    }

    /// Every tracked action linked to `meeting`.
    pub fn actions_for_meeting(&self, meeting: MeetingId) -> Vec<&TrackedAction> {
        self.actions
            .iter()
            .filter(|a| a.has_meeting(meeting))
            .collect()
    }

    /// Tracked actions whose sole source is `meeting` (not linked to any other
    /// meeting).
    pub fn sole_source_actions_for_meeting(&self, meeting: MeetingId) -> Vec<&TrackedAction> {
        self.actions
            .iter()
            .filter(|a| a.is_sole_source(meeting))
            .collect()
    }

    /// Returns this snapshot with `actions` set and the review index updated,
    /// for scenes and tests.
    pub fn with_actions(mut self, actions: Vec<TrackedAction>) -> Self {
        self.actions = actions.into();
        self.recompute_reviews();
        self
    }

    /// Returns this snapshot with `dismissed` set and the review index updated,
    /// for scenes and tests.
    pub fn with_dismissed(mut self, dismissed: Vec<DismissedOutcome>) -> Self {
        self.dismissed = dismissed.into();
        self.recompute_reviews();
        self
    }

    /// Returns this snapshot with `actions_error` set, for scenes and tests.
    pub fn with_actions_error(mut self, reason: impl Into<String>) -> Self {
        self.actions_error = Some(reason.into());
        self.recompute_reviews();
        self
    }

    fn recompute_reviews(&mut self) {
        let (reviews, dismissed_reviews) = build_review_index(
            &self.meetings,
            &self.index,
            &self.actions,
            &self.dismissed,
            self.actions_error.is_some(),
        );
        self.review_meetings = reviews;
        self.dismissed_reviews = dismissed_reviews;
    }

    /// The meeting as the library read it, to show or export.
    pub fn open(&self, id: MeetingId) -> Option<OpenMeeting> {
        self.index.get(&id).map(|entry| OpenMeeting {
            meeting: entry.meeting.clone(),
            passages: entry.passages.clone(),
        })
    }

    /// What meeting `id`'s project's earlier meetings came to, for the
    /// local model ([`projects::brief`]); `None` when it is in no project,
    /// or its project has nothing to say yet.
    pub fn project_brief(&self, id: MeetingId) -> Option<String> {
        let meeting = self.index.get(&id)?;
        let project_id = meeting.meeting.project?;
        let project = self.projects.iter().find(|p| p.id == project_id)?;
        let members: Vec<&SavedMeeting> = self
            .meetings
            .iter()
            .filter(|m| m.project == Some(project_id) && m.id != id)
            .filter_map(|m| self.index.get(&m.id))
            .map(|entry| entry.meeting.as_ref())
            .collect();
        projects::brief(project, &members, meeting.meeting.created_at)
    }

    /// The action items left open by the meeting that came before meeting
    /// `id` in its project: the
    /// latest one that started earlier, if it left any open. `None` when
    /// `id` is in no project, is first in it, or the one before left
    /// nothing open; an older meeting's are not looked for.
    pub fn carried_over(&self, id: MeetingId) -> Option<CarriedOver> {
        let meeting = self.meeting(id)?;
        let project = meeting.project?;
        self.projects.iter().find(|p| p.id == project)?;
        let before = self
            .meetings
            .iter()
            .filter(|m| m.project == Some(project) && m.id != id)
            .filter(|m| m.created_at < meeting.created_at)
            .max_by_key(|m| m.created_at)?;
        let previous = self.index.get(&before.id)?.meeting.clone();
        let mut items = Vec::new();
        let mut tracked_ids = Vec::new();
        let mut seen_tracked = HashSet::new();
        let extracted: Vec<Outcome> = match &previous.progress {
            Some(Progress::Written(written)) => written
                .shown()
                .filter(|o| o.kind == OutcomeKind::ActionItem)
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        let resolution = self.resolve_meeting_actions(&previous, &extracted);
        for (outcome, res) in extracted.into_iter().zip(resolution.outcomes) {
            match res {
                OutcomeResolution::Tracked(tracked) => {
                    if seen_tracked.insert(tracked.id) && !tracked.done {
                        items.push(tracked.as_outcome_for(previous.id));
                        tracked_ids.push(Some(tracked.id));
                    }
                }
                OutcomeResolution::Untracked => {
                    if !outcome.done {
                        items.push(outcome);
                        tracked_ids.push(None);
                    }
                }
                // Ambiguous overlaps are not auto-merged or carried over as
                // duplicates; any open tracked candidate is added below.
                OutcomeResolution::Ambiguous(_) => {}
            }
        }
        for tracked in resolution.unmatched_tracked {
            if !tracked.done && seen_tracked.insert(tracked.id) {
                items.push(tracked.as_outcome_for(previous.id));
                tracked_ids.push(Some(tracked.id));
            }
        }
        (!items.is_empty()).then_some(CarriedOver {
            meeting: previous,
            items,
            tracked_ids,
        })
    }

    /// A meeting by its full ID or a unique prefix of at least six
    /// characters.
    pub fn find(&self, text: &str) -> Result<&MeetingSummary, String> {
        let text = text.trim().to_lowercase();
        if let Some(meeting) = self.meetings.iter().find(|m| m.id.0.to_string() == text) {
            return Ok(meeting);
        }
        let matches: Vec<&MeetingSummary> = self
            .meetings
            .iter()
            .filter(|m| text.len() >= 6 && m.id.0.to_string().starts_with(&text))
            .collect();
        match matches.as_slice() {
            [meeting] => Ok(meeting),
            [] => Err(format!(
                "no meeting has the ID {text:?}; `attune list` shows them"
            )),
            many => Err(format!(
                "{text:?} starts {} meetings' IDs; give more of it",
                many.len()
            )),
        }
    }

    /// Meetings where every word of `query` appears in one field, newest
    /// first, with up to [`HITS_PER_MEETING`] hits each.
    pub fn search(&self, query: &str) -> Vec<SearchResult> {
        let folded = fold(query);
        let words: Vec<&str> = folded.split_whitespace().collect();
        if words.is_empty() {
            return Vec::new();
        }
        let matches = |text: &str| words.iter().all(|word| text.contains(word));
        let mut results = Vec::new();
        for meeting in self.meetings.iter() {
            let Some(entry) = self.index.get(&meeting.id) else {
                continue;
            };
            let hit = |field: Field, text: &str| Hit {
                field,
                snippet: snippet(text, words[0]),
            };
            let mut hits = Vec::new();
            if matches(&entry.title) {
                hits.push(hit(Field::Title, &entry.meeting.title));
            }
            if matches(&entry.speakers.1) {
                hits.push(hit(Field::Speakers, &entry.speakers.0));
            }
            // The person's own words before what was said.
            for (note, folded) in entry.meeting.notes.iter().zip(&entry.notes) {
                if hits.len() == HITS_PER_MEETING {
                    break;
                }
                if matches(folded) {
                    let passage = note.at.and_then(|at| {
                        entry
                            .passages
                            .iter()
                            .find(|p| p.end > at)
                            .or(entry.passages.last())
                            .map(|p| p.id)
                    });
                    hits.push(hit(
                        Field::Note {
                            at: note.at,
                            passage,
                        },
                        &note.text,
                    ));
                }
            }
            // What the meeting came to, before each word of it.
            for (title, text, folded) in &entry.summary {
                if hits.len() == HITS_PER_MEETING {
                    break;
                }
                if matches(folded) {
                    let field = Field::Summary {
                        section: title.clone(),
                    };
                    hits.push(hit(field, text));
                }
            }
            for (passage, folded) in entry.passages.iter().zip(&entry.folded) {
                if hits.len() == HITS_PER_MEETING {
                    break;
                }
                if matches(folded) {
                    let field = Field::Passage {
                        id: passage.id,
                        start: passage.start,
                        speaker: entry.meeting.speaker_name(passage.speaker),
                    };
                    hits.push(hit(field, &passage.text()));
                }
            }
            if !hits.is_empty() {
                results.push(SearchResult {
                    meeting: meeting.id,
                    hits,
                });
            }
        }
        results
    }
}

/// Lowercase, accents removed (NFKD without combining marks).
pub fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for character in text.chars() {
        for lower in character.to_lowercase() {
            folded.extend(lower.nfkd().filter(|c| !is_combining_mark(*c)));
        }
    }
    folded
}

/// About 120 characters of `text` around the first match of the folded
/// `word`. When folding changed the
/// text's length, positions don't line up, so it shows the start instead.
fn snippet(text: &str, word: &str) -> String {
    const RADIUS: usize = 60;
    let chars: Vec<char> = text.chars().collect();
    let folded: Vec<char> = fold(text).chars().collect();
    let needle: Vec<char> = word.chars().collect();
    let found = (folded.len() == chars.len())
        .then(|| {
            folded
                .windows(needle.len().max(1))
                .position(|window| window == needle.as_slice())
        })
        .flatten();
    let Some(at) = found else {
        return chars.iter().take(RADIUS * 2).collect();
    };
    let start = at.saturating_sub(RADIUS);
    let end = (at + needle.len() + RADIUS).min(chars.len());
    let slice: String = chars[start..end].iter().collect();
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(slice.trim());
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn speakers_of(meeting: &SavedMeeting) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for turn in &meeting.turns {
        if seen.insert(turn.speaker) {
            names.push(meeting.speaker_name(turn.speaker));
        }
    }
    names
}

/// The folders the library reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    /// Attune meetings ([`store::MeetingStore::root`]).
    pub meetings: PathBuf,
    /// The Swift Attune's sessions folder, read only; `None` to skip it.
    pub swift: Option<PathBuf>,
}

/// The sizes and times of what a folder is read from, and whether a writer
/// holds it: a folder whose fingerprint is unchanged is not read again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    files: Vec<Option<(u64, Option<SystemTime>)>>,
    in_progress: bool,
}

fn stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.len(), metadata.modified().ok()))
}

const FOLDER_FILES: &[&str] = &[
    store::DOCUMENT,
    store::TOPICS,
    store::OUTCOMES,
    store::ALERTS,
    store::NOTES,
    store::BIOMETRICS,
    store::SENTIMENT,
    swift::DOCUMENT,
];

/// `overlay` is where Attune keeps a Swift meeting's outcomes, once the
/// folder has been read as one.
fn fingerprint(folder: &Path, overlay: Option<&Path>) -> Fingerprint {
    let mut files: Vec<_> = FOLDER_FILES
        .iter()
        .map(|name| stamp(&folder.join(name)))
        .collect();
    files.extend(overlay.map(|o| stamp(&o.join(store::OUTCOMES))));
    Fingerprint {
        files,
        in_progress: store::in_progress(folder) || swift::in_progress(folder),
    }
}

/// What a folder was read as last time.
type Cached = (Fingerprint, Result<(MeetingSummary, Arc<Entry>), String>);

/// Precomputes the "To review" groups and active dismissed restore items
/// across all non-archived meetings in `meetings` (already newest first).
fn build_review_index(
    meetings: &[MeetingSummary],
    index: &HashMap<MeetingId, Arc<Entry>>,
    actions: &[TrackedAction],
    dismissed: &[DismissedOutcome],
    actions_unreadable: bool,
) -> (Arc<[ReviewMeeting]>, Arc<[DismissedReviewItem]>) {
    if actions_unreadable {
        return (Arc::default(), Arc::default());
    }
    let mut review_meetings = Vec::new();
    let mut dismissed_reviews = Vec::new();
    let mut seen_dismissed = HashSet::new();

    for summary in meetings {
        // Archived meetings are tucked out of active workspace lists (matching
        // the sidebar's Recents and Projects rule); trashed meetings are
        // already absent from `meetings`.
        if summary.archived {
            continue;
        }
        let Some(entry) = index.get(&summary.id) else {
            continue;
        };
        let Some(Progress::Written(written)) = &entry.meeting.progress else {
            continue;
        };
        let extracted: Vec<Outcome> = written.of_kind(&OutcomeKind::ActionItem).cloned().collect();
        if extracted.is_empty() {
            continue;
        }
        let meeting = &entry.meeting;
        let resolve_speaker = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
        let resolution =
            actions::resolve_meeting_outcomes(actions, summary.id, &extracted, resolve_speaker);
        let dismissal_matches = actions::resolve_meeting_dismissals(
            actions,
            dismissed,
            summary.id,
            &extracted,
            resolve_speaker,
        );

        let display_title = summary.display_title().to_string();
        let mut items = Vec::new();
        for ((outcome, res), dismissed_hit) in extracted
            .into_iter()
            .zip(resolution.outcomes)
            .zip(dismissal_matches)
        {
            if outcome.done {
                continue;
            }
            let possible_matches = match res {
                OutcomeResolution::Tracked(_) => continue,
                OutcomeResolution::Untracked => Vec::new(),
                OutcomeResolution::Ambiguous(candidates) => {
                    candidates.into_iter().map(|a| a.id).collect()
                }
            };
            let title = resolve_speaker(&outcome.title).trim().to_string();
            let owner = outcome
                .owner
                .as_deref()
                .map(resolve_speaker)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            if let Some(record) = dismissed_hit {
                if seen_dismissed.insert(record.id) {
                    let mut hay = String::new();
                    hay.push_str(&title);
                    if let Some(owner) = &owner {
                        hay.push(' ');
                        hay.push_str(owner);
                    }
                    hay.push(' ');
                    hay.push_str(&display_title);
                    dismissed_reviews.push(DismissedReviewItem {
                        id: record.id,
                        meeting: summary.id,
                        meeting_title: display_title.clone(),
                        project: summary.project,
                        title,
                        owner,
                        dismissed_at: record.dismissed_at,
                        search_text: fold(&hay),
                    });
                }
                continue;
            }

            let mut hay = String::new();
            hay.push_str(&title);
            if let Some(owner) = &owner {
                hay.push(' ');
                hay.push_str(owner);
            }
            items.push(ReviewItem {
                outcome,
                title,
                owner,
                possible_matches,
                search_text: fold(&hay),
            });
        }

        if !items.is_empty() {
            review_meetings.push(ReviewMeeting {
                meeting: summary.id,
                title: summary.title.clone(),
                created_at: summary.created_at,
                project: summary.project,
                origin: summary.origin,
                search_title: fold(&display_title),
                items,
            });
        }
    }

    dismissed_reviews.sort_by(|a, b| {
        b.dismissed_at
            .cmp(&a.dismissed_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    (review_meetings.into(), dismissed_reviews.into())
}

/// Reads the meetings folders into a [`LibrarySnapshot`], rereading only
/// folders that changed since the last scan.
pub struct Catalog {
    roots: Roots,
    cache: HashMap<PathBuf, Cached>,
    actions_stamp: Option<Option<(u64, Option<SystemTime>)>>,
    actions: Arc<[TrackedAction]>,
    dismissed: Arc<[DismissedOutcome]>,
    actions_error: Option<String>,
    review_meetings: Arc<[ReviewMeeting]>,
    dismissed_reviews: Arc<[DismissedReviewItem]>,
    review_dirty: bool,
}

impl Catalog {
    pub fn new(roots: Roots) -> Self {
        Catalog {
            roots,
            cache: HashMap::new(),
            actions_stamp: None,
            actions: Arc::default(),
            dismissed: Arc::default(),
            actions_error: None,
            review_meetings: Arc::default(),
            dismissed_reviews: Arc::default(),
            review_dirty: true,
        }
    }

    pub fn roots(&self) -> &Roots {
        &self.roots
    }

    /// Every readable meeting, newest first, and what could not be read.
    pub fn scan(&mut self) -> LibrarySnapshot {
        let mut folders = Vec::new();
        for root in std::iter::once(&self.roots.meetings).chain(&self.roots.swift) {
            // A folder that does not exist yet holds no meetings.
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let folder = entry.path();
                let hidden = entry.file_name().to_string_lossy().starts_with('.');
                if !hidden && folder.is_dir() {
                    folders.push(folder);
                }
            }
        }
        let mut seen = HashSet::new();
        let mut meetings = Vec::new();
        let mut index = HashMap::new();
        let mut skipped = Vec::new();
        let mut meetings_changed = self.review_dirty;
        for folder in folders {
            seen.insert(folder.clone());
            let overlay = |read: &Result<(MeetingSummary, Arc<Entry>), String>| {
                read.as_ref()
                    .ok()
                    .filter(|(summary, _)| summary.origin == Origin::Swift)
                    .map(|(summary, _)| self.roots.meetings.join(summary.id.0.to_string()))
            };
            let cached = self.cache.get(&folder);
            let mut print = fingerprint(
                &folder,
                cached.and_then(|(_, read)| overlay(read)).as_deref(),
            );
            let fresh = !matches!(cached, Some((cached, _)) if *cached == print);
            if fresh {
                meetings_changed = true;
                let Some(read) = SavedMeeting::open(&folder) else {
                    self.cache.remove(&folder);
                    continue;
                };
                let mut overlay_stamp = None;
                let read = read.map(|meeting| {
                    // A Swift meeting's outcomes that Attune wrote take
                    // the place of the Swift app's.
                    let meeting = match meeting.origin {
                        Origin::Swift => {
                            let own = self.roots.meetings.join(meeting.id.0.to_string());
                            // Stat before reading so a concurrent write is caught on the next scan.
                            overlay_stamp = Some(stamp(&own.join(store::OUTCOMES)));
                            meeting.with_outcomes(store::read_outcomes(&own))
                        }
                        Origin::Attune => meeting,
                    };
                    (summarize(&meeting), Arc::new(Entry::new(meeting)))
                });
                // Keep the pre-read folder fingerprint so a concurrent write during
                // SavedMeeting::open() is detected on the next scan instead of
                // caching stale data under the newer fingerprint.
                print.files.truncate(FOLDER_FILES.len());
                if let Some(overlay_stamp) = overlay_stamp {
                    print.files.push(overlay_stamp);
                }
                self.cache.insert(folder.clone(), (print, read));
            }
            match self.cache.get(&folder).map(|(_, read)| read) {
                Some(Ok((summary, entry))) => {
                    // Two packages with one ID (a copy made in Finder): the
                    // Attune one wins over a Swift one, else the first.
                    let duplicate = index.contains_key(&summary.id);
                    if duplicate {
                        let kept: Option<&MeetingSummary> = meetings
                            .iter()
                            .find(|m: &&MeetingSummary| m.id == summary.id);
                        if kept.is_some_and(|k| k.origin == Origin::Attune)
                            || summary.origin == Origin::Swift
                        {
                            continue;
                        }
                        meetings.retain(|m: &MeetingSummary| m.id != summary.id);
                    }
                    meetings.push(summary.clone());
                    index.insert(summary.id, entry.clone());
                }
                Some(Err(reason)) => skipped.push(Skipped {
                    folder: folder.clone(),
                    reason: reason.clone(),
                }),
                None => {}
            }
        }
        let before_retain = self.cache.len();
        self.cache.retain(|folder, _| seen.contains(folder));
        if self.cache.len() != before_retain {
            meetings_changed = true;
        }
        skipped.sort_by(|a, b| a.folder.cmp(&b.folder));
        let actions_store = store::MeetingStore::new(&self.roots.meetings).actions();
        let actions_stamp = stamp(&actions_store.file_path());
        if self.actions_stamp != Some(actions_stamp) {
            meetings_changed = true;
            match actions_store.read_all() {
                Ok(data) => {
                    self.actions = data.actions.into();
                    self.dismissed = data.dismissed.into();
                    self.actions_error = None;
                }
                Err(error) => {
                    self.actions_error = Some(error.to_string());
                }
            }
            self.actions_stamp = Some(actions_stamp);
        }
        let mut snapshot = assemble_raw(meetings, index);
        if meetings_changed {
            let (reviews, dismissed_reviews) = build_review_index(
                &snapshot.meetings,
                &snapshot.index,
                &self.actions,
                &self.dismissed,
                self.actions_error.is_some(),
            );
            self.review_meetings = reviews;
            self.dismissed_reviews = dismissed_reviews;
            self.review_dirty = false;
        }
        snapshot.skipped = skipped.into();
        snapshot.projects = read_projects(&self.roots.meetings, self.roots.swift.as_deref()).into();
        snapshot.actions = self.actions.clone();
        snapshot.dismissed = self.dismissed.clone();
        snapshot.review_meetings = self.review_meetings.clone();
        snapshot.dismissed_reviews = self.dismissed_reviews.clone();
        snapshot.actions_error = self.actions_error.clone();
        snapshot
    }
}

/// A loaded snapshot of these meetings, newest first, without precomputing reviews yet.
fn assemble_raw(
    mut meetings: Vec<MeetingSummary>,
    index: HashMap<MeetingId, Arc<Entry>>,
) -> LibrarySnapshot {
    meetings.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.id.0.cmp(&b.id.0))
    });
    LibrarySnapshot {
        revision: 0,
        loaded: true,
        meetings: meetings.into(),
        skipped: Arc::default(),
        projects: Arc::default(),
        actions: Arc::default(),
        dismissed: Arc::default(),
        review_meetings: Arc::default(),
        dismissed_reviews: Arc::default(),
        actions_error: None,
        failed_edit: None,
        index: Arc::new(index),
    }
}

impl LibrarySnapshot {
    /// The snapshot a scan of folders holding these meetings would make:
    /// for scenes and tests that show a library without folders.
    pub fn of(meetings: Vec<SavedMeeting>) -> LibrarySnapshot {
        let mut summaries = Vec::new();
        let mut index = HashMap::new();
        for meeting in meetings {
            summaries.push(summarize(&meeting));
            index.insert(meeting.id, Arc::new(Entry::new(meeting)));
        }
        let mut snapshot = assemble_raw(summaries, index);
        snapshot.recompute_reviews();
        snapshot
    }
}

fn summarize(meeting: &SavedMeeting) -> MeetingSummary {
    MeetingSummary {
        id: meeting.id,
        origin: meeting.origin,
        folder: meeting.folder.clone(),
        title: meeting.title.clone(),
        created_at: meeting.created_at,
        duration: meeting.duration(),
        status: meeting.status.clone(),
        speakers: speakers_of(meeting),
        passages: meeting.passages().len(),
        project: meeting.project,
        pinned: meeting.pinned,
        archived: meeting.archived,
    }
}

enum Request {
    Refresh(Option<Sender<()>>),
    Edit(MeetingId, SpeakerEdit),
    Correct(MeetingId, TranscriptEdit),
    EditOutcome(Box<OutcomeRequest>),
    EditSummary(Box<SummaryRequest>),
    File(MeetingId, Option<uuid::Uuid>),
    Title(MeetingId, String),
    Details(MeetingId, MeetingDetails),
    Pin(MeetingId, bool),
    Archive(MeetingId, bool),
    SaveProject(Project),
    DeleteProject(uuid::Uuid),
    AddNote(MeetingId, Note),
    EditNote(MeetingId, Note, NoteEdit),
    AddAction(NewAction),
    AcceptAction(AcceptOutcome),
    AcceptAllActions(Vec<AcceptOutcome>),
    DismissOutcome(DismissOutcome),
    UndismissOutcome(DismissId),
    EditAction(ActionId, ActionEdit),
    DeleteAction(ActionId),
    Trash(MeetingId, store::Trash, bool),
    Shutdown,
}

/// An outcome edit for the library's thread.
struct OutcomeRequest {
    meeting: MeetingId,
    unsaved: Option<MeetingOutcomes>,
    seen: Outcome,
    edit: OutcomeEdit,
}

/// A summary edit for the library's thread.
struct SummaryRequest {
    meeting: MeetingId,
    unsaved: Option<MeetingOutcomes>,
    seen: usize,
    edit: SummaryEdit,
}

/// Sends `Shutdown` when the last handle is dropped.
struct Guard(Sender<Request>);

impl Drop for Guard {
    fn drop(&mut self) {
        // The thread may have ended already.
        self.0.send(Request::Shutdown).ok();
    }
}

/// The `attune-library` thread. Cloning shares it; dropping the last handle
/// stops it.
#[derive(Clone)]
pub struct Library {
    requests: Sender<Request>,
    publisher: Publisher<LibrarySnapshot>,
    _guard: Arc<Guard>,
}

impl Library {
    /// Starts the thread: it scans at once, then whenever asked and every
    /// `interval`. `clock` dates the edits it saves.
    pub fn spawn(
        roots: Roots,
        interval: Duration,
        clock: Arc<dyn Clock>,
    ) -> std::io::Result<Library> {
        let (requests, inbox) = mpsc::channel();
        let publisher = Publisher::new();
        let publishing = publisher.clone();
        let store = MeetingStore::new(&roots.meetings);
        let mut catalog = Catalog::new(roots);
        thread::Builder::new()
            .name("attune-library".into())
            .spawn(move || {
                let mut failed = None;
                let mut edits = 0;
                let mut refreshed: Vec<Sender<()>> = Vec::new();
                let mut next = inbox.recv_timeout(Duration::ZERO);
                loop {
                    // Each burst of requests is carried out in order, then
                    // scanned once.
                    loop {
                        match next {
                            Ok(Request::Refresh(done)) => {
                                if let Some(done) = done {
                                    refreshed.push(done);
                                }
                            }
                            Ok(Request::Edit(meeting, edit)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.edit_speakers(meeting, &edit, now);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::Correct(meeting, edit)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.edit_transcript(meeting, &edit, now);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::EditOutcome(request)) => {
                                let OutcomeRequest {
                                    meeting,
                                    unsaved,
                                    seen,
                                    edit,
                                } = *request;
                                edits += 1;
                                let saved = store
                                    .update_outcomes(meeting, unsaved, |outcomes| {
                                        let mut outcomes = outcomes?;
                                        outcomes.edit(&seen, &edit).then_some(outcomes)
                                    })
                                    .and_then(|found| {
                                        found.then_some(()).ok_or(store::StoreError::NoSuchOutcome)
                                    });
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::EditSummary(request)) => {
                                let SummaryRequest {
                                    meeting,
                                    unsaved,
                                    seen,
                                    edit,
                                } = *request;
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store
                                    .update_outcomes(meeting, unsaved, |outcomes| {
                                        let mut outcomes = outcomes?;
                                        outcomes.edit_summary(seen, &edit, now).then_some(outcomes)
                                    })
                                    .and_then(|found| {
                                        found.then_some(()).ok_or(store::StoreError::SummaryChanged)
                                    });
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::File(meeting, project)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.file_in_project(meeting, project, now);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::Title(meeting, title)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.set_title(meeting, &title, now);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::Details(meeting, details)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.set_details(meeting, &details, now);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::Pin(meeting, pinned)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.set_pinned(meeting, pinned, now);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::Archive(meeting, archived)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.set_archived(meeting, archived, now);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::SaveProject(project)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = match project.origin {
                                    Origin::Attune => {
                                        projects::save(&store.projects_folder(), &project, now)
                                    }
                                    Origin::Swift => Err(store::StoreError::ReadOnly),
                                };
                                failed = failure(edits, None, saved);
                            }
                            Ok(Request::DeleteProject(id)) => {
                                edits += 1;
                                // Only Attune's folder is looked in: a
                                // Swift project's file is never there.
                                let deleted = projects::delete(&store.projects_folder(), id);
                                failed = failure(edits, None, deleted);
                            }
                            Ok(Request::AddNote(meeting, note)) => {
                                edits += 1;
                                let saved = store.add_note(meeting, note);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::EditNote(meeting, seen, edit)) => {
                                edits += 1;
                                let saved = store.edit_note(meeting, &seen, &edit);
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::AddAction(new)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = store.actions().add(new, now).map(|_| ());
                                failed = failure(edits, None, saved);
                            }
                            Ok(Request::AcceptAction(mut item)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let meeting = item.meeting;
                                let saved = store.actions().check_writable().and_then(|()| {
                                    if item.outcome_id.is_none() {
                                        item.outcome_id = stamp_outcome_id(
                                            &store,
                                            meeting,
                                            &item.matched_titles,
                                            &item.evidence,
                                            item.owner.as_deref(),
                                        );
                                    }
                                    store.actions().accept(item, now).map(|_| ())
                                });
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::AcceptAllActions(mut items)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let meeting = items.first().map(|i| i.meeting);
                                let saved = store.actions().check_writable().and_then(|()| {
                                    for item in &mut items {
                                        if item.outcome_id.is_none() {
                                            item.outcome_id = stamp_outcome_id(
                                                &store,
                                                item.meeting,
                                                &item.matched_titles,
                                                &item.evidence,
                                                item.owner.as_deref(),
                                            );
                                        }
                                    }
                                    store.actions().accept_all(items, now).map(|_| ())
                                });
                                failed = failure(edits, meeting, saved);
                            }
                            Ok(Request::DismissOutcome(mut item)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let meeting = item.meeting;
                                let saved = store.actions().check_writable().and_then(|()| {
                                    if item.outcome_id.is_none() {
                                        item.outcome_id = stamp_outcome_id(
                                            &store,
                                            meeting,
                                            &item.matched_titles,
                                            &item.evidence,
                                            item.owner.as_deref(),
                                        );
                                    }
                                    store.actions().dismiss(item, now).map(|_| ())
                                });
                                failed = failure(edits, Some(meeting), saved);
                            }
                            Ok(Request::UndismissOutcome(id)) => {
                                edits += 1;
                                let saved = store.actions().undismiss(id).map(|_| ());
                                failed = failure(edits, None, saved);
                            }
                            Ok(Request::EditAction(id, edit)) => {
                                let now = Timestamp::from_system(clock.wall());
                                edits += 1;
                                let saved = match edit {
                                    ActionEdit::LinkSource(mut source) => {
                                        store.actions().check_writable().and_then(|()| {
                                            if source.outcome_ids.is_empty()
                                                && let Some(oid) = stamp_outcome_id(
                                                    &store,
                                                    source.meeting,
                                                    &source.matched_titles,
                                                    &source.evidence,
                                                    source.owner.as_deref(),
                                                )
                                            {
                                                source.outcome_ids.push(oid);
                                            }
                                            store
                                                .actions()
                                                .edit(id, &ActionEdit::LinkSource(source), now)
                                                .map(|_| ())
                                        })
                                    }
                                    other => store.actions().edit(id, &other, now).map(|_| ()),
                                };
                                failed = failure(edits, None, saved);
                            }
                            Ok(Request::DeleteAction(id)) => {
                                edits += 1;
                                let saved = store.actions().delete(id).map(|_| ());
                                failed = failure(edits, None, saved);
                            }
                            Ok(Request::Trash(meeting, trash, delete_actions)) => {
                                edits += 1;
                                let result: Result<(), String> = if delete_actions {
                                    match store.actions().check_writable() {
                                        Err(error) => Err(format!(
                                            "could not update Actions before moving the meeting ({error}); the meeting and its actions were kept"
                                        )),
                                        Ok(()) => match store.trash(meeting, trash.as_ref()) {
                                            Err(error) => Err(error.to_string()),
                                            Ok(()) => {
                                                match store.actions().delete_for_meeting(meeting) {
                                                    Ok(_) => Ok(()),
                                                    Err(error) => Err(format!(
                                                        "the meeting was moved to the Trash, but its tracked actions could not be deleted ({error}). The actions were kept and can be deleted from the Actions page"
                                                    )),
                                                }
                                            }
                                        },
                                    }
                                } else {
                                    store.trash(meeting, trash.as_ref()).map_err(|e| e.to_string())
                                };
                                failed = result.err().map(|reason| FailedEdit {
                                    edit: edits,
                                    meeting: Some(meeting),
                                    reason,
                                });
                            }
                            Ok(Request::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                            Err(RecvTimeoutError::Timeout) => break,
                        }
                        next = inbox.recv_timeout(Duration::ZERO);
                    }
                    publishing.publish(LibrarySnapshot {
                        failed_edit: failed.clone(),
                        ..catalog.scan()
                    });
                    for done in refreshed.drain(..) {
                        done.send(()).ok();
                    }
                    next = inbox.recv_timeout(interval);
                    if let Err(RecvTimeoutError::Timeout) = next {
                        // The interval's rescan.
                        next = Ok(Request::Refresh(None));
                    }
                }
            })?;
        Ok(Library {
            requests: requests.clone(),
            publisher,
            _guard: Arc::new(Guard(requests)),
        })
    }

    pub fn publisher(&self) -> &Publisher<LibrarySnapshot> {
        &self.publisher
    }

    /// Rescans soon, without waiting for the interval: after a save.
    pub fn refresh(&self) {
        // A stopped library has nothing to refresh.
        self.requests.send(Request::Refresh(None)).ok();
    }

    /// Rescans now and waits until that scan has finished, whether or not
    /// anything changed to publish.
    pub fn refresh_and_wait(&self) {
        let (done, waited) = mpsc::channel();
        if self.requests.send(Request::Refresh(Some(done))).is_ok() {
            waited.recv().ok();
        }
    }

    /// Files an Attune meeting in `project` (`None` takes it out of its
    /// project) on the library's thread ([`MeetingStore::file_in_project`]),
    /// then publishes it as saved, or [`LibrarySnapshot::failed_edit`]. A
    /// Swift meeting is never written, so it cannot be filed.
    pub fn file(&self, meeting: MeetingId, project: Option<uuid::Uuid>) {
        // A stopped library files nothing.
        self.requests.send(Request::File(meeting, project)).ok();
    }

    /// Titles an Attune meeting `title` on the library's thread
    /// ([`MeetingStore::set_title`]), as the person accepts the suggested
    /// title, then publishes it as saved, or
    /// [`LibrarySnapshot::failed_edit`]. A read-only meeting is never
    /// written.
    pub fn set_title(&self, meeting: MeetingId, title: &str) {
        // A stopped library titles nothing.
        self.requests
            .send(Request::Title(meeting, title.to_string()))
            .ok();
    }

    /// Sets an Attune meeting's title, location and context on the library's
    /// thread ([`MeetingStore::set_details`]), then publishes it as saved, or
    /// [`LibrarySnapshot::failed_edit`]. A read-only meeting is never
    /// written.
    pub fn set_details(&self, meeting: MeetingId, details: MeetingDetails) {
        // A stopped library edits nothing.
        self.requests.send(Request::Details(meeting, details)).ok();
    }

    /// Pins or unpins an Attune meeting on the library's thread
    /// ([`MeetingStore::set_pinned`]). Pinning an archived meeting unarchives
    /// it. A read-only meeting is never written.
    pub fn set_pinned(&self, meeting: MeetingId, pinned: bool) {
        self.requests.send(Request::Pin(meeting, pinned)).ok();
    }

    /// Archives or unarchives an Attune meeting on the library's thread
    /// ([`MeetingStore::set_archived`]). Archiving a pinned meeting unpins it.
    /// A read-only meeting is never written.
    pub fn set_archived(&self, meeting: MeetingId, archived: bool) {
        self.requests.send(Request::Archive(meeting, archived)).ok();
    }

    /// Makes a project named `name` (trimmed) and returns its ID at once;
    /// the library saves it on its thread and publishes it. An empty name
    /// makes nothing.
    pub fn create_project(&self, name: &str) -> Option<uuid::Uuid> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let project = Project {
            id: uuid::Uuid::new_v4(),
            name: name.to_string(),
            instructions: String::new(),
            terms: Default::default(),
            defaults: None,
            origin: Origin::Attune,
        };
        let id = project.id;
        // A stopped library makes nothing.
        self.requests.send(Request::SaveProject(project)).ok();
        Some(id)
    }

    /// Saves Attune's `project` whole on the library's thread: a new
    /// name (trimmed), instructions or capture defaults
    /// ([`projects::save`]), then publishes it, or
    /// [`LibrarySnapshot::failed_edit`]. A Swift project is read only: it
    /// is refused, its file untouched.
    pub fn save_project(&self, project: Project) {
        // A stopped library saves nothing; the project stays as it was.
        self.requests.send(Request::SaveProject(project)).ok();
    }

    /// Deletes Attune's project `id` on the library's thread, and only
    /// the project: its meetings stay, in no
    /// project. A Swift project is never deleted; asking fails as for a
    /// project not there.
    pub fn delete_project(&self, id: uuid::Uuid) {
        // A stopped library deletes nothing.
        self.requests.send(Request::DeleteProject(id)).ok();
    }

    /// Marks done, removes or rewrites `seen`, one of `meeting`'s outcomes
    /// as the window showed it, on the library's thread
    /// ([`MeetingStore::update_outcomes`]), then publishes the meeting as
    /// saved, or [`LibrarySnapshot::failed_edit`] when that outcome is no
    /// longer there. A Swift meeting's package is never written: its
    /// outcomes, with the edit, are saved beside the meetings, as the
    /// outcomes Attune writes for it are.
    pub fn edit_outcome(&self, meeting: &SavedMeeting, seen: Outcome, edit: OutcomeEdit) {
        // A stopped library edits nothing; the outcome stays as it was.
        self.requests
            .send(Request::EditOutcome(Box::new(OutcomeRequest {
                meeting: meeting.id,
                unsaved: meeting.swift_outcomes(),
                seen,
                edit,
            })))
            .ok();
    }

    /// Edits a section of `meeting`'s current summary, or makes an earlier
    /// version current again, as a new version
    /// ([`MeetingOutcomes::edit_summary`]), on the library's thread; `seen`
    /// is the version current when the person made it. Then publishes the
    /// meeting as saved, or [`LibrarySnapshot::failed_edit`] when the
    /// summary was written again meanwhile. A Swift meeting's package is
    /// never written: its outcomes and summaries go beside the meetings,
    /// as an outcome edit's do.
    pub fn edit_summary(&self, meeting: &SavedMeeting, seen: usize, edit: SummaryEdit) {
        // A stopped library edits nothing; the summary stays as it was.
        self.requests
            .send(Request::EditSummary(Box::new(SummaryRequest {
                meeting: meeting.id,
                unsaved: meeting.swift_outcomes(),
                seen,
                edit,
            })))
            .ok();
    }

    /// Adds `note` to meeting `id`'s notes on the library's thread
    /// ([`MeetingStore::add_note`]), then publishes the meeting with it, or
    /// [`LibrarySnapshot::failed_edit`]. The window adds them to the
    /// meeting it records, which the library lists while it records, and
    /// to a saved one; a Swift meeting is never written.
    pub fn add_note(&self, meeting: MeetingId, note: Note) {
        // A stopped library adds nothing.
        self.requests.send(Request::AddNote(meeting, note)).ok();
    }

    /// Rewrites or deletes `seen`, one of `meeting`'s notes as the window
    /// showed it, on the library's thread ([`MeetingStore::edit_note`]),
    /// then publishes the meeting as saved, or
    /// [`LibrarySnapshot::failed_edit`] when that note is no longer there.
    /// Requests are carried out in the order sent, so a second edit sent
    /// before the first is published finds its note too.
    pub fn edit_note(&self, meeting: MeetingId, seen: Note, edit: NoteEdit) {
        // A stopped library edits nothing; the note stays as it was.
        self.requests
            .send(Request::EditNote(meeting, seen, edit))
            .ok();
    }

    /// Adds a manual tracked action on the library's thread and publishes it.
    pub fn add_action(&self, action: NewAction) {
        self.requests.send(Request::AddAction(action)).ok();
    }

    /// Accepts an extracted meeting action into the durable actions store
    /// (idempotent: accepting twice never duplicates).
    pub fn accept_action(&self, item: AcceptOutcome) {
        self.requests.send(Request::AcceptAction(item)).ok();
    }

    /// Accepts every unaccepted action item from a meeting in one atomic write.
    pub fn accept_all_actions(&self, items: Vec<AcceptOutcome>) {
        self.requests.send(Request::AcceptAllActions(items)).ok();
    }

    /// Dismisses an extracted meeting action item from "To review" and persists
    /// it in `actions.json` (stamping an outcome ID on writable Attune meetings
    /// when missing, without touching read-only Swift packages).
    pub fn dismiss_outcome(&self, item: DismissOutcome) {
        self.requests.send(Request::DismissOutcome(item)).ok();
    }

    /// Restores a previously dismissed review item back to "To review".
    pub fn undismiss_outcome(&self, id: DismissId) {
        self.requests.send(Request::UndismissOutcome(id)).ok();
    }

    /// Edits tracked action `id` on the library's thread and publishes it.
    pub fn edit_action(&self, id: ActionId, edit: ActionEdit) {
        self.requests.send(Request::EditAction(id, edit)).ok();
    }

    /// Marks tracked action `id` complete or reopens it.
    pub fn set_action_done(&self, id: ActionId, done: bool) {
        self.edit_action(id, ActionEdit::SetDone(done));
    }

    /// Attaches a meeting source link to tracked action `id`.
    pub fn link_action(&self, id: ActionId, source: ActionSource) {
        self.edit_action(id, ActionEdit::LinkSource(source));
    }

    /// Deletes tracked action `id` from the durable actions store.
    pub fn delete_action(&self, id: ActionId) {
        self.requests.send(Request::DeleteAction(id)).ok();
    }

    /// Moves Attune meeting `meeting`'s package to the Trash with
    /// `trash` on the library's thread ([`MeetingStore::trash`]), keeping its
    /// tracked actions intact by default.
    pub fn trash(&self, meeting: MeetingId, trash: store::Trash) {
        self.trash_with_actions(meeting, trash, false);
    }

    /// Moves Attune meeting `meeting`'s package to the Trash; when
    /// `delete_actions` is true and the move succeeds, also deletes tracked
    /// actions linked to `meeting`.
    pub fn trash_with_actions(
        &self,
        meeting: MeetingId,
        trash: store::Trash,
        delete_actions: bool,
    ) {
        // A stopped library moves nothing.
        self.requests
            .send(Request::Trash(meeting, trash, delete_actions))
            .ok();
    }

    /// Renames or merges a saved meeting's voices on the library's thread
    /// ([`MeetingStore::edit_speakers`]), then publishes the meeting as
    /// saved, or [`LibrarySnapshot::failed_edit`] with why it was not.
    pub fn edit(&self, meeting: MeetingId, edit: SpeakerEdit) {
        // A stopped library edits nothing; the meeting stays as it was.
        self.requests.send(Request::Edit(meeting, edit)).ok();
    }

    /// Corrects a saved meeting's transcript on the library's thread
    /// ([`MeetingStore::edit_transcript`]): a passage's words, its voice,
    /// or a correction undone. Then publishes the meeting as saved, or
    /// [`LibrarySnapshot::failed_edit`] with why it was not. Requests are
    /// carried out in the order sent, so an undo sent right after its
    /// correction finds the passage the correction left.
    pub fn correct(&self, meeting: MeetingId, edit: TranscriptEdit) {
        // A stopped library corrects nothing; the meeting stays as it was.
        self.requests.send(Request::Correct(meeting, edit)).ok();
    }
}

/// Best-effort: for an Attune meeting package whose `outcomes.json` was saved
/// before persistent [`OutcomeId`]s existed, stamps a fresh [`OutcomeId`] onto
/// the matching outcome (identified by title + exact evidence + compatible
/// owner) so future display and edits never depend on text matching. Never
/// writes to a read-only Swift meeting.
fn stamp_outcome_id(
    store: &MeetingStore,
    meeting: MeetingId,
    matched_titles: &[String],
    evidence: &[StreamTime],
    owner: Option<&str>,
) -> Option<OutcomeId> {
    if !store.folder(meeting).join(store::DOCUMENT).is_file() {
        return None;
    }
    let speaker_names = store
        .read(meeting)
        .ok()
        .flatten()
        .map(|doc| doc.speaker_names)
        .unwrap_or_default();
    let resolve = |text: &str| {
        with_names(text, |s| {
            speaker_names.get(&s).cloned().unwrap_or_else(|| match s {
                crate::transcript::SpeakerId::YOU => "You".into(),
                crate::transcript::SpeakerId(n) => format!("Speaker {}", n + 1),
            })
        })
    };
    let mut norm_ev = evidence.to_vec();
    norm_ev.sort();
    norm_ev.dedup();
    let owner_norm = owner
        .map(actions::normalize_title)
        .filter(|s| !s.is_empty());
    let mut stamped = None;
    let saved = store.update_outcomes(meeting, None, |outcomes| {
        let mut outcomes = outcomes?;
        let Progress::Written(written) = &mut outcomes.progress else {
            return None;
        };
        let target = written.outcomes.iter_mut().find(|o| {
            if o.removed || o.kind != OutcomeKind::ActionItem {
                return false;
            }
            let mut o_ev = o.evidence.clone();
            o_ev.sort();
            o_ev.dedup();
            if o_ev != norm_ev {
                return false;
            }
            let resolved_title = actions::normalize_title(&resolve(&o.title));
            let title_hit = matched_titles.iter().any(|t| {
                *t == actions::normalize_title(&o.title)
                    || *t == resolved_title
                    || o.suggested_title
                        .as_deref()
                        .is_some_and(|s| *t == actions::normalize_title(s))
            });
            if !title_hit {
                return false;
            }
            let o_owner_norm = o
                .owner
                .as_deref()
                .map(resolve)
                .map(|s| actions::normalize_title(&s))
                .filter(|s| !s.is_empty());
            if let (Some(a), Some(b)) = (owner_norm.as_deref(), o_owner_norm.as_deref())
                && a != b
            {
                return false;
            }
            true
        })?;
        if let Some(existing) = target.id {
            stamped = Some(existing);
            return None;
        }
        let id = OutcomeId::new();
        target.id = Some(id);
        stamped = Some(id);
        Some(outcomes)
    });
    match saved {
        Ok(_) => stamped,
        Err(_) => None,
    }
}
