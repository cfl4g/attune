//! The meetings folder: one package (a folder) per meeting.
//!
//! ```text
//! <meetings folder>/                 owner-only (0700)
//!   <meeting id>/                    the package, named by the meeting's UUID
//!     meeting.json                   the document (store::document), 0600
//!     audio.wav                      the recording, written by the audio writer
//!     active.lock                    held by whoever is changing the meeting
//!     topics.json                    what it was about, written by the Live Map
//!     outcomes.json                  what it came to, written after the final pass
//!     alerts.json                    its alert rules and alerts, written while it records
//!     notes.json                     the person's notes, written as they type or edit them
//!   .projects/<project id>.json      a project (crate::projects)
//! ```
//!
//! Every write goes to a temporary file that is synced and then renamed
//! over the old one, files are readable only by their owner, and a reader
//! never sees half a file. Each meeting has its own folder and a lock file
//! that a recorder holds, so a reader can tell a meeting in progress from
//! an interrupted one.
//!
//! Each save names the
//! revision it was based on and is refused when the file has moved on, so a
//! late save never overwrites a newer one, and the one owner holding the
//! package's lock is the only writer. The folder is named by the meeting's
//! ID, not its title and date: a second save of a meeting
//! can only land in its own folder, and the audio's path is known the moment
//! the meeting starts (`PrepareEngines` carries the ID).
//!
//! `topics.json` is the one file the lock does not cover: the Live Map that
//! mapped the meeting is its only writer ([`MeetingStore::save_topics`]),
//! and it is kept apart from the document so that writing it never waits
//! for a final pass that holds the lock for minutes. It cites the meeting
//! by stream time ([`crate::topics`]), so the final pass leaves it true.
//! `outcomes.json` is kept the same way, for the same reasons: its only
//! writer is the synthesis that writes the meeting's outcomes and summary
//! (`attune_agents::Synthesis`, [`MeetingStore::save_outcomes`]). So is
//! `alerts.json`: its only writer is the thread that matches the meeting's
//! alerts while it records (`attune_agents::Alerts`,
//! [`MeetingStore::save_alerts`]); it cites the meeting by stream time too.
//! So is `notes.json`: its only writer is the library's thread, which adds,
//! rewrites and deletes the person's notes one request at a time
//! ([`MeetingStore::add_note`], [`MeetingStore::edit_note`]).

mod document;

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub use document::{
    FORMAT, MAX_CONTEXT, MAX_LOCATION, MeetingDetails, MeetingDocument, MeetingEngines,
    SavedSpeakers, SavedTurn, Stage, VERSION,
};

use crate::alerts::{Alert, MeetingAlerts, Rule};
use crate::correction::TranscriptEdit;
use crate::date::Timestamp;
use crate::language::Language;
use crate::notes::{self, Note, NoteEdit};
use crate::outcomes::{
    Made, MeetingOutcomes, Progress, SummaryFormat, SummarySection, SummaryVersion,
};
use crate::topics::{MapDetails, Topic};
use crate::transcript::{MeetingId, SpeakerId};

/// A change to a meeting's voices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeakerEdit {
    /// Names a voice manually; an empty name takes its name away.
    Rename { speaker: SpeakerId, name: String },
    /// Names a voice automatically with a confidence score (0..=100). Never
    /// overwrites a manually named voice or a higher-confidence auto-name.
    AutoRename {
        speaker: SpeakerId,
        name: String,
        confidence: u8,
    },
    /// Two voices are one person: `from` joins `into`.
    Merge { from: SpeakerId, into: SpeakerId },
}

/// Puts a package in the Trash, where the person can get it back
/// ([`MeetingStore::trash`]): the app's runs `/usr/bin/trash`; tests move
/// it into a folder of their own.
pub type Trash = std::sync::Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// The document in each package.
pub const DOCUMENT: &str = "meeting.json";
/// The recording in each package.
pub const AUDIO: &str = "audio.wav";
/// Held (an exclusive `flock`) by the one process changing the package.
pub const LOCK: &str = "active.lock";
/// What the meeting was about, beside the document.
pub const TOPICS: &str = "topics.json";
/// The meeting's alerts, written by the thread that matched them.
pub const ALERTS: &str = "alerts.json";
/// What every `alerts.json` says it is, and the version this build writes.
const ALERTS_FORMAT: &str = "attune-rs alerts";
/// The rules the meeting ran with, and each alert's rule, came later in
/// the same version: a build from before reads the alerts and passes over
/// them, as `topics.json` gained the rest of the map.
const ALERTS_VERSION: u32 = 1;
/// The person's notes, written by the library's thread.
pub const NOTES: &str = "notes.json";
/// Private per-meeting heart rate & HRV recording (never exported).
pub const BIOMETRICS: &str = "biometrics.json";
const BIOMETRICS_FORMAT: &str = "attune-rs biometrics";
const BIOMETRICS_VERSION: u32 = 1;
/// Private per-meeting participant sentiment history (never exported).
pub const SENTIMENT: &str = "sentiment.json";
const SENTIMENT_FORMAT: &str = "attune-rs sentiment";
const SENTIMENT_VERSION: u32 = 1;
/// What every `notes.json` says it is, and the version this build writes.
/// Version 2 lets a note have no time (added after the meeting); version 1
/// reads as it is, every note with its time.
const NOTES_FORMAT: &str = "attune-rs notes";
const NOTES_VERSION: u32 = 2;
/// What every `topics.json` says it is, and the version this build writes.
/// Version 1 gained the rest of the map ([`MapDetails`]) as fields an older
/// build passes over, so it still reads the topics; a file without them
/// reads as a map with none.
const TOPICS_FORMAT: &str = "attune-rs topics";
const TOPICS_VERSION: u32 = 1;

/// What the meeting came to, beside the document.
pub const OUTCOMES: &str = "outcomes.json";
/// What every `outcomes.json` says it is, and the version this build writes.
/// It reads this one and older:
///
/// - 2: an outcome keeps what the person did to it (`done`, `removed`,
///   `edited`, `suggested_title`) and the brief the outcomes the passes
///   keep (`kept`). A version 1 file reads as nothing done to any. A long
///   meeting's progress in parts (`writing`) and what its written outcomes
///   leave out (`missing`) came later in the same version: a build from
///   before passes over `missing`, and reads a file still `writing` as
///   none until it is written.
/// - 3: every summary the meeting has had (`summaries`, beside `progress`),
///   the last the current one. The summary of a version 1 or 2 file
///   (`summary` and `summary_format` in its written progress) reads as the
///   first version, made by the model at a time not recorded.
/// - 4: the brief keeps a type of the person's whole (`meeting_type` an
///   object: its ID, name and slots), which a build from before cannot
///   read; a built-in is its ID, as in every earlier version.
/// - 5: `brief.summary_format` and each version's `format` may keep a
///   custom summary format whole (an object: its ID, name, length,
///   instructions, sections and outcomes), which a build from before
///   cannot read; built-in formats remain ID strings (Standard omitted).
const OUTCOMES_FORMAT: &str = "attune-rs outcomes";
const OUTCOMES_VERSION: u32 = 5;

/// Held while an `outcomes.json` is written, and while it is read to be
/// changed: the person's edits (on the library's thread) and the synthesis
/// (on its own) both write it, and neither may lose the other's change.
static OUTCOMES_WRITE: Mutex<()> = Mutex::new(());

/// The contents of `outcomes.json`.
#[derive(serde::Serialize, serde::Deserialize)]
struct OutcomesFile {
    format: String,
    version: u32,
    #[serde(flatten)]
    outcomes: MeetingOutcomes,
}

/// Where a version 1 or 2 `outcomes.json` kept its one summary: in its
/// written progress.
#[derive(serde::Deserialize)]
struct SummaryBefore3 {
    progress: WrittenBefore3,
}

#[derive(serde::Deserialize)]
struct WrittenBefore3 {
    state: String,
    #[serde(default)]
    summary: Vec<SummarySection>,
    #[serde(default)]
    summary_format: SummaryFormat,
}

/// The contents of `alerts.json`.
#[derive(serde::Serialize, serde::Deserialize)]
struct AlertsFile {
    format: String,
    version: u32,
    /// Absent in a file written before rules were kept.
    #[serde(default)]
    rules: Vec<Rule>,
    alerts: Vec<Alert>,
}

/// The contents of `notes.json`.
#[derive(serde::Serialize, serde::Deserialize)]
struct NotesFile {
    format: String,
    version: u32,
    notes: Vec<Note>,
}

/// The contents of `topics.json`.
#[derive(serde::Serialize, serde::Deserialize)]
struct TopicsFile {
    format: String,
    version: u32,
    topics: Vec<Topic>,
    #[serde(flatten)]
    details: MapDetails,
}

/// Why a package could not be read or written.
#[derive(Debug)]
pub enum StoreError {
    Io {
        path: PathBuf,
        error: io::Error,
    },
    /// Another owner holds the package's lock.
    Busy(PathBuf),
    /// The file on disk is at another revision than the save was based on:
    /// something newer was saved, and it is kept.
    Conflict {
        expected: u64,
        found: u64,
    },
    /// A new meeting's package already has a document.
    Exists(PathBuf),
    /// The document is not one this build can read.
    Unreadable {
        path: PathBuf,
        reason: String,
    },
    /// The meeting's final pass is still to run or it is being recorded:
    /// its speakers are not edited until its transcript is final.
    NotFinal,
    /// A merge named a voice that does not speak in the meeting, or one
    /// voice twice.
    NoSuchVoice,
    /// An outcome edit named an outcome the meeting no longer has as it
    /// was shown: they were written again, or are being written.
    NoSuchOutcome,
    /// A summary edit was made on a summary that is no longer the current
    /// one: it was written again meanwhile.
    SummaryChanged,
    /// A note edit named a note the meeting no longer has as it was shown.
    NoSuchNote,
    /// A correction named a passage the meeting no longer has as it was
    /// shown: something else changed it since.
    NoSuchPassage,
    /// An action edit named a tracked action that is no longer in the store.
    NoSuchAction,
    /// A project of the Swift Attune's: Attune reads it and never
    /// writes it.
    ReadOnly,
    /// The meeting is recording, being continued, or its final transcript
    /// is still to be made: it stays where it is.
    InUse,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Io { path, error } => write!(f, "{}: {error}", path.display()),
            StoreError::Busy(path) => {
                write!(f, "{} is being changed by another task", path.display())
            }
            StoreError::Conflict { expected, found } => write!(
                f,
                "the meeting changed on disk (revision {found}, this save was based on {expected}); the newer version is kept"
            ),
            StoreError::Exists(path) => write!(f, "{} already holds a meeting", path.display()),
            StoreError::Unreadable { path, reason } => write!(f, "{}: {reason}", path.display()),
            StoreError::NotFinal => write!(
                f,
                "the final transcript is not ready yet; speakers can be changed once it is"
            ),
            StoreError::NoSuchVoice => write!(f, "those voices can't be merged"),
            StoreError::NoSuchOutcome => write!(
                f,
                "the outcomes changed before the edit was saved; edit them as they are now"
            ),
            StoreError::SummaryChanged => write!(
                f,
                "the summary changed before the edit was saved; edit it as it is now"
            ),
            StoreError::NoSuchNote => write!(
                f,
                "the note changed before the edit was saved; edit it as it is now"
            ),
            StoreError::NoSuchPassage => write!(
                f,
                "the passage changed before the correction was saved; correct it as it is now"
            ),
            StoreError::NoSuchAction => write!(f, "that action is no longer in Actions"),
            StoreError::ReadOnly => write!(
                f,
                "the Swift Attune's projects are read only here; change them in the Swift Attune"
            ),
            StoreError::InUse => write!(
                f,
                "it is recording or its final transcript is being made; try again once it is saved"
            ),
        }
    }
}

impl std::error::Error for StoreError {}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> StoreError + '_ {
    move |error| StoreError::Io {
        path: path.to_path_buf(),
        error,
    }
}

/// The folder that holds every Attune meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeetingStore {
    root: PathBuf,
}

impl MeetingStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        MeetingStore { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The meeting's package.
    pub fn folder(&self, id: MeetingId) -> PathBuf {
        self.root.join(id.0.to_string())
    }

    /// Where the meeting's recording goes. The engine factory hands it to
    /// the audio writer (`CaptureOptions::recording`); the session has
    /// created the package by the time the factory runs.
    pub fn audio_path(&self, id: MeetingId) -> PathBuf {
        self.folder(id).join(AUDIO)
    }

    /// Creates a new meeting's package, owner-only, claims it, and saves its
    /// first document (revision 1, [`Stage::Recording`], recorded in
    /// `language`). Refuses a package that already has a document, so a
    /// meeting is never made twice.
    pub fn create(
        &self,
        id: MeetingId,
        created_at: Timestamp,
        language: Language,
    ) -> Result<Claim, StoreError> {
        owner_only_dir(&self.root, true)?;
        let folder = self.folder(id);
        match owner_only_dir(&folder, false) {
            Ok(()) => {}
            Err(StoreError::Io { error, .. }) if error.kind() == io::ErrorKind::AlreadyExists => {
                if folder.join(DOCUMENT).exists() {
                    return Err(StoreError::Exists(folder));
                }
            }
            Err(error) => return Err(error),
        }
        let claim = Claim::take(id, folder)?;
        let mut document = MeetingDocument::new(id, created_at, language);
        claim.save(&mut document, created_at)?;
        Ok(claim)
    }

    /// Claims an existing package to change it; [`StoreError::Busy`] while
    /// another owner holds it.
    pub fn claim(&self, id: MeetingId) -> Result<Claim, StoreError> {
        Claim::take(id, self.folder(id))
    }

    /// Renames or merges the meeting's voices and saves it. Only a
    /// meeting whose transcript is final (or whose final pass failed) is
    /// edited: until then the final pass would assemble its speakers again.
    /// Refused with [`StoreError::Busy`] while another owner holds it.
    ///
    /// Repeating a rename leaves the meeting as it was; repeating a merge
    /// is refused with [`StoreError::NoSuchVoice`], since `from` no longer
    /// speaks.
    pub fn edit_speakers(
        &self,
        id: MeetingId,
        edit: &SpeakerEdit,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        if !matches!(document.stage, Stage::Final | Stage::Failed { .. }) {
            return Err(StoreError::NotFinal);
        }
        match edit {
            SpeakerEdit::Rename { speaker, name } => document.rename_speaker(*speaker, name),
            SpeakerEdit::AutoRename {
                speaker,
                name,
                confidence,
            } => {
                document.auto_rename_speaker(*speaker, name, *confidence);
            }
            SpeakerEdit::Merge { from, into } => {
                if !document.merge_speakers(*from, *into) {
                    return Err(StoreError::NoSuchVoice);
                }
            }
        }
        claim.save(&mut document, now)
    }

    /// Applies automatically detected speaker names to a saved meeting without
    /// overwriting manually named speakers or higher-confidence automatic names.
    /// Returns `true` if at least one speaker was updated.
    pub fn apply_auto_speaker_names(
        &self,
        id: MeetingId,
        names: &[(SpeakerId, String, u8)],
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        if names.is_empty() {
            return Ok(false);
        }
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        let mut changed = false;
        for (speaker, name, confidence) in names {
            if document.auto_rename_speaker(*speaker, name, *confidence) {
                changed = true;
            }
        }
        if changed {
            claim.save(&mut document, now)?;
        }
        Ok(changed)
    }

    /// Applies verified post-meeting automatic speaker names for `eligible`
    /// voices: a checked name may replace an earlier live auto-name regardless
    /// of confidence; a live auto-name omitted from `names` is kept unless a
    /// checked name assigns that same name to another speaker. Never overwrites
    /// manually named speakers or `You`.
    pub fn replace_auto_speaker_names(
        &self,
        id: MeetingId,
        eligible: &[SpeakerId],
        names: &[(SpeakerId, String, u8)],
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        if eligible.is_empty() {
            return Ok(false);
        }
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        let changed = document.replace_auto_speaker_names(eligible, names);
        if changed {
            claim.save(&mut document, now)?;
        }
        Ok(changed)
    }

    /// Corrects meeting `id`'s transcript ([`TranscriptEdit`]) and saves it
    /// through the revision check every save makes. Only a meeting whose
    /// transcript is final (or whose final pass failed) is corrected, as
    /// with [`edit_speakers`](Self::edit_speakers), and only while the
    /// turns the correction replaces are still as the window showed them:
    /// otherwise [`StoreError::NoSuchPassage`], nothing written. Refused
    /// with [`StoreError::Busy`] while it records or its final pass runs.
    ///
    /// Repeating a correction is refused with
    /// [`StoreError::NoSuchPassage`]: the turns it replaced are gone.
    pub fn edit_transcript(
        &self,
        id: MeetingId,
        edit: &TranscriptEdit,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        if !matches!(document.stage, Stage::Final | Stage::Failed { .. }) {
            return Err(StoreError::NotFinal);
        }
        if !document.edit_transcript(edit) {
            return Err(StoreError::NoSuchPassage);
        }
        claim.save(&mut document, now)
    }

    /// Files meeting `id` in `project` (none takes it out of its project)
    /// and saves it. Any stage:
    /// the final pass keeps the project. Refused with [`StoreError::Busy`]
    /// while it records or its final pass runs. Repeating it changes
    /// nothing.
    pub fn file_in_project(
        &self,
        id: MeetingId,
        project: Option<uuid::Uuid>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        if document.project == project {
            return Ok(());
        }
        document.project = project;
        claim.save(&mut document, now)
    }

    /// Titles meeting `id` `title` (trimmed) and saves it, as the person
    /// accepts a suggested title. Any stage: the final pass keeps the
    /// title. Refused with [`StoreError::Busy`] while it records or its
    /// final pass runs. Repeating it changes nothing.
    pub fn set_title(&self, id: MeetingId, title: &str, now: Timestamp) -> Result<(), StoreError> {
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        let title = title.trim();
        if document.title == title {
            return Ok(());
        }
        document.title = title.to_string();
        claim.save(&mut document, now)
    }

    /// Titles meeting `id` `title` (trimmed) only when the meeting currently
    /// has no title of its own. Never overwrites a title the person already
    /// set. Returns `true` when the title was saved.
    pub fn set_title_if_empty(
        &self,
        id: MeetingId,
        title: &str,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let title = title.trim();
        if title.is_empty() {
            return Ok(false);
        }
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        if !document.title.trim().is_empty() {
            return Ok(false);
        }
        document.title = title.to_string();
        claim.save(&mut document, now)?;
        Ok(true)
    }

    /// Sets meeting `id`'s title, location and context (normalized to their
    /// limits) and saves it. Any stage: the final pass keeps them. Refused
    /// with [`StoreError::Busy`] while it records or its final pass runs.
    /// Repeating it changes nothing.
    pub fn set_details(
        &self,
        id: MeetingId,
        details: &MeetingDetails,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        if !document.set_details(details) {
            return Ok(());
        }
        claim.save(&mut document, now)
    }

    /// Pins or unpins meeting `id`. Pinning an archived meeting unarchives it.
    /// Refused with [`StoreError::Busy`] while it records or its final pass
    /// runs. Repeating it changes nothing.
    pub fn set_pinned(
        &self,
        id: MeetingId,
        pinned: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        let archived = if pinned { false } else { document.archived };
        if document.pinned == pinned && document.archived == archived {
            return Ok(());
        }
        document.pinned = pinned;
        document.archived = archived;
        claim.save(&mut document, now)
    }

    /// Archives or unarchives meeting `id`. Archiving a pinned meeting unpins
    /// it. Refused with [`StoreError::Busy`] while it records or its final
    /// pass runs. Repeating it changes nothing.
    pub fn set_archived(
        &self,
        id: MeetingId,
        archived: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let claim = self.claim(id)?;
        let path = claim.folder().join(DOCUMENT);
        let mut document = claim.read()?.ok_or(StoreError::Io {
            path,
            error: io::ErrorKind::NotFound.into(),
        })?;
        let pinned = if archived { false } else { document.pinned };
        if document.archived == archived && document.pinned == pinned {
            return Ok(());
        }
        document.archived = archived;
        document.pinned = pinned;
        claim.save(&mut document, now)
    }

    /// Moves meeting `id`'s package out of the meetings folder with `trash`
    /// (the system's Trash in the app, [`Trash`]), whole, so the person can
    /// put it back from there. Refused with [`StoreError::InUse`], nothing
    /// moved, while another owner holds the package (it records, is
    /// continued, or its final pass runs) or its final pass is still to
    /// run. The claim is held while it moves, so no recording or final
    /// pass can start on it meanwhile. Repeating it finds no package.
    pub fn trash(
        &self,
        id: MeetingId,
        trash: &dyn Fn(&Path) -> io::Result<()>,
    ) -> Result<(), StoreError> {
        // Only a package: a read-only meeting's folder here holds only
        // its outcomes, and claiming it would write a lock file into it.
        let path = self.folder(id).join(DOCUMENT);
        if !path.is_file() {
            return Err(io_error(&path)(io::ErrorKind::NotFound.into()));
        }
        let claim = match self.claim(id) {
            Err(StoreError::Busy(_)) => return Err(StoreError::InUse),
            claimed => claimed?,
        };
        let folder = claim.folder().to_path_buf();
        let document = claim
            .read()?
            .ok_or(io_error(&path)(io::ErrorKind::NotFound.into()))?;
        if document.stage == Stage::Recording || document.stage.awaits_final_pass() {
            return Err(StoreError::InUse);
        }
        trash(&folder).map_err(io_error(&folder))?;
        if folder.exists() {
            return Err(io_error(&folder)(io::Error::other(
                "it is still in the meetings folder",
            )));
        }
        Ok(())
    }

    /// Where Attune keeps its projects: a hidden folder in the meetings
    /// folder, which the library and recovery pass by
    /// ([`crate::projects`]).
    pub fn projects_folder(&self) -> PathBuf {
        self.root.join(crate::projects::FOLDER)
    }

    /// The durable actions store beside the meetings folder
    /// ([`crate::actions::ActionStore`]).
    pub fn actions(&self) -> crate::actions::ActionStore {
        crate::actions::ActionStore::new(self.root.join(crate::actions::FOLDER))
    }

    /// Saves what meeting `id` was about so far, its topics and the rest
    /// of its map, replacing what was saved before. Written atomically
    /// without claiming the package: the Live Map that maps the meeting is
    /// the file's only writer. Refused when the package does not exist; it
    /// is never created here.
    pub fn save_topics(
        &self,
        id: MeetingId,
        topics: &[Topic],
        details: &MapDetails,
    ) -> Result<(), StoreError> {
        let folder = self.folder(id);
        let file = TopicsFile {
            format: TOPICS_FORMAT.to_string(),
            version: TOPICS_VERSION,
            topics: topics.to_vec(),
            details: details.clone(),
        };
        let mut bytes = serde_json::to_vec(&file).map_err(|error| StoreError::Unreadable {
            path: folder.join(TOPICS),
            reason: error.to_string(),
        })?;
        bytes.push(b'\n');
        write_atomically(&folder, TOPICS, &bytes)
    }

    /// Saves meeting `id`'s alert rules and its alerts so far, replacing
    /// what was saved before. Written atomically without claiming the
    /// package, as [`save_topics`](Self::save_topics) is: the thread that
    /// matches the meeting's alerts is the file's only writer. Refused when
    /// the package does not exist.
    pub fn save_alerts(&self, id: MeetingId, saved: &MeetingAlerts) -> Result<(), StoreError> {
        let folder = self.folder(id);
        let file = AlertsFile {
            format: ALERTS_FORMAT.to_string(),
            version: ALERTS_VERSION,
            rules: saved.rules.clone(),
            alerts: saved.alerts.clone(),
        };
        let mut bytes = serde_json::to_vec(&file).map_err(|error| StoreError::Unreadable {
            path: folder.join(ALERTS),
            reason: error.to_string(),
        })?;
        bytes.push(b'\n');
        write_atomically(&folder, ALERTS, &bytes)
    }

    /// Adds `note` after meeting `id`'s notes so far.
    pub fn add_note(&self, id: MeetingId, note: Note) -> Result<(), StoreError> {
        self.update_notes(id, |notes| {
            notes.push(note);
            Ok(())
        })
    }

    /// Rewrites or deletes `seen`, one of meeting `id`'s notes as the
    /// window showed it ([`notes::edit`]). Refused with
    /// [`StoreError::NoSuchNote`] when it is no longer there as shown.
    pub fn edit_note(&self, id: MeetingId, seen: &Note, edit: &NoteEdit) -> Result<(), StoreError> {
        self.update_notes(id, |notes| {
            notes::edit(notes, seen, edit)
                .then_some(())
                .ok_or(StoreError::NoSuchNote)
        })
    }

    /// Reads meeting `id`'s notes, changes them and writes them whole.
    /// Written atomically without claiming the package, as
    /// [`save_topics`](Self::save_topics) is: the library's thread is the
    /// file's only writer, one request at a time. Refused when the folder
    /// holds no meeting (a Swift meeting has only its outcomes here), or a
    /// `notes.json` this build cannot read, which is kept.
    fn update_notes(
        &self,
        id: MeetingId,
        change: impl FnOnce(&mut Vec<Note>) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let folder = self.folder(id);
        let document = folder.join(DOCUMENT);
        if !document.is_file() {
            return Err(io_error(&document)(io::ErrorKind::NotFound.into()));
        }
        let path = folder.join(NOTES);
        let mut notes = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<NotesFile>(&bytes)
                .ok()
                .filter(|file| file.format == NOTES_FORMAT && file.version <= NOTES_VERSION)
                .map(|file| file.notes)
                .ok_or_else(|| StoreError::Unreadable {
                    path: path.clone(),
                    reason: "not notes this version of Attune can read".into(),
                })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(io_error(&path)(error)),
        };
        change(&mut notes)?;
        let file = NotesFile {
            format: NOTES_FORMAT.to_string(),
            version: NOTES_VERSION,
            notes,
        };
        let mut bytes = serde_json::to_vec(&file).map_err(|error| StoreError::Unreadable {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        bytes.push(b'\n');
        write_atomically(&folder, NOTES, &bytes)
    }

    /// Saves the person's private biometric recording (`biometrics.json`) for
    /// meeting `id`, replacing any previous one. Never exported.
    pub fn save_biometrics(
        &self,
        id: MeetingId,
        biometrics: &crate::biometrics::MeetingBiometrics,
    ) -> Result<(), StoreError> {
        let folder = self.folder(id);
        let document = folder.join(DOCUMENT);
        if !document.is_file() {
            return Err(io_error(&document)(io::ErrorKind::NotFound.into()));
        }
        let path = folder.join(BIOMETRICS);
        let file = BiometricsFile {
            format: BIOMETRICS_FORMAT.to_string(),
            version: BIOMETRICS_VERSION,
            biometrics: biometrics.clone(),
        };
        let mut bytes = serde_json::to_vec(&file).map_err(|error| StoreError::Unreadable {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        bytes.push(b'\n');
        write_atomically(&folder, BIOMETRICS, &bytes)
    }

    /// Saves the meeting's persisted participant sentiment history
    /// (`sentiment.json`), replacing any previous one. Never exported.
    pub fn save_sentiment(
        &self,
        id: MeetingId,
        sentiment: &crate::sentiment::MeetingSentiment,
    ) -> Result<(), StoreError> {
        let folder = self.folder(id);
        let document = folder.join(DOCUMENT);
        if !document.is_file() {
            return Err(io_error(&document)(io::ErrorKind::NotFound.into()));
        }
        let path = folder.join(SENTIMENT);
        let file = SentimentFile {
            format: SENTIMENT_FORMAT.to_string(),
            version: SENTIMENT_VERSION,
            sentiment: sentiment.clone(),
        };
        let mut bytes = serde_json::to_vec(&file).map_err(|error| StoreError::Unreadable {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        bytes.push(b'\n');
        write_atomically(&folder, SENTIMENT, &bytes)
    }

    /// Saves what meeting `id` came to, or that it is still to be written,
    /// replacing what was saved before. Written atomically without claiming
    /// the package, as [`save_topics`](Self::save_topics) is: the synthesis
    /// that writes the outcomes is the file's only writer. Refused when the
    /// package does not exist, unless they are a Swift meeting's
    /// ([`Brief::swift_package`](crate::outcomes::Brief::swift_package)):
    /// its folder here, named by its ID, holds only them, and is made for
    /// them. The Swift package is never written.
    pub fn save_outcomes(
        &self,
        id: MeetingId,
        outcomes: &MeetingOutcomes,
    ) -> Result<(), StoreError> {
        let _writing = OUTCOMES_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        self.write_outcomes(id, outcomes)
    }

    /// Saves what `change` makes of meeting `id`'s outcomes as saved, with
    /// no other save of outcomes in this process in between: an edit of
    /// the person's never loses the synthesis's save, nor the other way
    /// round. `unsaved` stands for a meeting with no `outcomes.json`: a
    /// Swift meeting's outcomes as its package holds them, saved beside
    /// it on the first change. Nothing is saved when `change` returns
    /// `None`; returns whether something was.
    pub fn update_outcomes(
        &self,
        id: MeetingId,
        unsaved: Option<MeetingOutcomes>,
        change: impl FnOnce(Option<MeetingOutcomes>) -> Option<MeetingOutcomes>,
    ) -> Result<bool, StoreError> {
        let _writing = OUTCOMES_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(outcomes) = change(read_outcomes(&self.folder(id)).or(unsaved)) else {
            return Ok(false);
        };
        self.write_outcomes(id, &outcomes)?;
        Ok(true)
    }

    fn write_outcomes(&self, id: MeetingId, outcomes: &MeetingOutcomes) -> Result<(), StoreError> {
        let folder = self.folder(id);
        if outcomes.brief.swift_package.is_some() {
            owner_only_dir(&self.root, true)?;
            match owner_only_dir(&folder, false) {
                Err(StoreError::Io { error, .. })
                    if error.kind() == io::ErrorKind::AlreadyExists => {}
                other => other?,
            }
        }
        let file = OutcomesFile {
            format: OUTCOMES_FORMAT.to_string(),
            version: OUTCOMES_VERSION,
            outcomes: outcomes.clone(),
        };
        let mut bytes =
            serde_json::to_vec_pretty(&file).map_err(|error| StoreError::Unreadable {
                path: folder.join(OUTCOMES),
                reason: error.to_string(),
            })?;
        bytes.push(b'\n');
        write_atomically(&folder, OUTCOMES, &bytes)
    }

    /// Meetings whose outcomes are still to be written
    /// ([`Progress::Pending`], or [`Progress::Writing`] when a quit cut a
    /// long meeting's parts short), or whose summary a quit cut short while
    /// it was written again in another format
    /// ([`MeetingOutcomes::summary_writing`]), whatever stage their
    /// transcript is at: the synthesis checks each when it picks it up.
    pub fn outcomes_due(&self) -> Vec<MeetingId> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut found: Vec<MeetingId> = entries
            .flatten()
            .filter_map(|entry| {
                let id = uuid::Uuid::parse_str(entry.file_name().to_str()?).ok()?;
                let outcomes = read_outcomes(&entry.path())?;
                let due = matches!(
                    outcomes.progress,
                    Progress::Pending | Progress::Writing { .. }
                ) || outcomes.summary_writing().is_some();
                due.then_some(MeetingId(id))
            })
            .collect();
        found.sort_by_key(|id| id.0);
        found
    }

    /// The meeting's document as saved, read without claiming it.
    pub fn read(&self, id: MeetingId) -> Result<Option<MeetingDocument>, StoreError> {
        read_document(&self.folder(id))
    }

    /// Meetings nobody holds whose final pass is still to run: a recording
    /// that was interrupted (its document says Recording, or there is audio
    /// and no document), or a saved meeting whose final pass never ended.
    /// A meeting whose final pass failed is not retried on its own.
    pub fn unfinished(&self) -> Vec<MeetingId> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let folder = entry.path();
            let Some(id) = folder
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| uuid::Uuid::parse_str(name).ok())
            else {
                continue;
            };
            if !folder.is_dir() || in_progress(&folder) {
                continue;
            }
            let unfinished = match read_document(&folder) {
                Ok(Some(document)) => {
                    document.stage == Stage::Recording || document.stage.awaits_final_pass()
                }
                Ok(None) => folder.join(AUDIO).is_file(),
                Err(_) => false,
            };
            if unfinished {
                found.push(MeetingId(id));
            }
        }
        found.sort_by_key(|id| id.0);
        found
    }
}

/// Whether some process holds the package's lock: a recorder or a final
/// pass is changing it. Tries a shared lock on the file opened read-only, so
/// a lock file left behind by a finished owner reads as not in progress and
/// nothing is created or written.
pub fn in_progress(folder: &Path) -> bool {
    owner_holds(&folder.join(LOCK)).unwrap_or(false)
}

/// Whether an owner holds the lock file at `path`: a shared lock on it is
/// refused only while someone holds it exclusively.
fn owner_holds(path: &Path) -> io::Result<bool> {
    let file = File::open(path)?;
    match file.try_lock_shared() {
        // Dropping the file releases the shared lock.
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Reads a package's document; `None` when it has none yet.
pub fn read_document(folder: &Path) -> Result<Option<MeetingDocument>, StoreError> {
    let path = folder.join(DOCUMENT);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::Io { path, error }),
    };
    let unreadable = |reason: String| StoreError::Unreadable {
        path: path.clone(),
        reason,
    };
    let header: document::Header =
        serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
    if header.format != FORMAT {
        return Err(unreadable(format!(
            "not an Attune meeting ({:?})",
            header.format
        )));
    }
    if header.version > VERSION {
        return Err(unreadable(format!(
            "saved by a newer Attune (format version {})",
            header.version
        )));
    }
    let mut document: MeetingDocument =
        serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
    document.normalize_details();
    Ok(Some(document))
}

/// What the meeting in `folder` was about, as its Live Map last saved it.
/// None when it has no `topics.json`, or one this build cannot read (a
/// newer version, a damaged file): topics are an extra, never a reason a
/// meeting cannot be opened.
pub fn read_topics(folder: &Path) -> Vec<Topic> {
    read_topics_file(folder)
        .map(|file| file.topics)
        .unwrap_or_default()
}

/// The rest of the map of the meeting in `folder`, beside its topics: none
/// when it has no `topics.json`, one this build cannot read, or one saved
/// before the rest was kept.
pub fn read_map_details(folder: &Path) -> MapDetails {
    read_topics_file(folder)
        .map(|file| file.details)
        .unwrap_or_default()
}

fn read_topics_file(folder: &Path) -> Option<TopicsFile> {
    fs::read(folder.join(TOPICS))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<TopicsFile>(&bytes).ok())
        .filter(|file| file.format == TOPICS_FORMAT && file.version <= TOPICS_VERSION)
}

/// The alert rules and alerts of the meeting in `folder`. None when it has
/// no `alerts.json`, or one this build cannot read: like topics, alerts
/// never stop a meeting opening. A file written before rules were kept
/// has alerts that name no rule, and no rules.
pub fn read_alerts(folder: &Path) -> MeetingAlerts {
    fs::read(folder.join(ALERTS))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AlertsFile>(&bytes).ok())
        .filter(|file| file.format == ALERTS_FORMAT && file.version <= ALERTS_VERSION)
        .map(|file| MeetingAlerts {
            rules: file.rules,
            alerts: file.alerts,
        })
        .unwrap_or_default()
}

/// The notes of the meeting in `folder`, in the order they were typed.
/// None when it has no `notes.json` (a meeting saved before notes, or
/// without any), or one this build cannot read: like alerts, notes never
/// stop a meeting opening.
pub fn read_notes(folder: &Path) -> Vec<Note> {
    fs::read(folder.join(NOTES))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<NotesFile>(&bytes).ok())
        .filter(|file| file.format == NOTES_FORMAT && file.version <= NOTES_VERSION)
        .map(|file| file.notes)
        .unwrap_or_default()
}

/// Private biometric samples recorded for the meeting in `folder`
/// (`biometrics.json`). `None` when absent or unreadable.
pub fn read_biometrics(folder: &Path) -> Option<crate::biometrics::MeetingBiometrics> {
    fs::read(folder.join(BIOMETRICS))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BiometricsFile>(&bytes).ok())
        .filter(|file| file.format == BIOMETRICS_FORMAT && file.version <= BIOMETRICS_VERSION)
        .map(|file| file.biometrics)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BiometricsFile {
    format: String,
    version: u32,
    #[serde(flatten)]
    biometrics: crate::biometrics::MeetingBiometrics,
}

/// Persisted participant sentiment history for the meeting in `folder`
/// (`sentiment.json`). `None` when absent or unreadable.
pub fn read_sentiment(folder: &Path) -> Option<crate::sentiment::MeetingSentiment> {
    fs::read(folder.join(SENTIMENT))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SentimentFile>(&bytes).ok())
        .filter(|file| file.format == SENTIMENT_FORMAT && file.version <= SENTIMENT_VERSION)
        .map(|file| file.sentiment)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SentimentFile {
    format: String,
    version: u32,
    #[serde(flatten)]
    sentiment: crate::sentiment::MeetingSentiment,
}

/// What the meeting in `folder` came to. None when it has no
/// `outcomes.json`, or one this build cannot read (a newer version, a
/// damaged file): like topics, outcomes never stop a meeting opening.
pub fn read_outcomes(folder: &Path) -> Option<MeetingOutcomes> {
    let bytes = fs::read(folder.join(OUTCOMES)).ok()?;
    let file: OutcomesFile = serde_json::from_slice(&bytes).ok()?;
    if file.format != OUTCOMES_FORMAT || file.version > OUTCOMES_VERSION {
        return None;
    }
    let mut outcomes = file.outcomes;
    if file.version < 3 {
        let before: SummaryBefore3 = serde_json::from_slice(&bytes).ok()?;
        if before.progress.state == "written" {
            outcomes.summaries = vec![SummaryVersion {
                at: None,
                made: Made::Written,
                format: before.progress.summary_format,
                sections: before.progress.summary,
            }];
        }
    }
    Some(outcomes)
}

/// The right to change one package, held until dropped: an exclusive lock
/// on its `active.lock`.
#[derive(Debug)]
pub struct Claim {
    id: MeetingId,
    folder: PathBuf,
    /// The kernel releases the lock when this closes, also on a crash.
    _lock: File,
}

impl Claim {
    fn take(id: MeetingId, folder: PathBuf) -> Result<Claim, StoreError> {
        let path = folder.join(LOCK);
        let lock = owner_only_file(OpenOptions::new().read(true).write(true).create(true))
            .open(&path)
            .map_err(io_error(&path))?;
        loop {
            match lock.try_lock() {
                Ok(()) => {
                    return Ok(Claim {
                        id,
                        folder,
                        _lock: lock,
                    });
                }
                // An owner holds the lock exclusively. A reader asking
                // whether one does (`in_progress`, the library's scan) holds
                // it shared for a moment: that must not refuse the claim, so
                // the claim tries again once the reader has looked.
                Err(fs::TryLockError::WouldBlock) => match owner_holds(&path) {
                    Ok(true) => return Err(StoreError::Busy(folder)),
                    Ok(false) => std::thread::yield_now(),
                    Err(error) => return Err(StoreError::Io { path, error }),
                },
                Err(fs::TryLockError::Error(error)) => {
                    return Err(StoreError::Io { path, error });
                }
            }
        }
    }

    pub fn id(&self) -> MeetingId {
        self.id
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn audio_path(&self) -> PathBuf {
        self.folder.join(AUDIO)
    }

    pub fn read(&self) -> Result<Option<MeetingDocument>, StoreError> {
        read_document(&self.folder)
    }

    /// Saves `document` as the revision after the one it was read at, and
    /// updates its `revision` and `updated_at` to what was written. Refused
    /// with [`StoreError::Conflict`], writing nothing, when the file is at
    /// another revision: a document is saved only over the one it came from.
    ///
    /// The write is atomic: a temporary file, synced, renamed over the
    /// document, and the folder synced, so after a crash the document is the
    /// old one or the new one, whole. Repeating a save that succeeded is
    /// refused rather than saved twice.
    pub fn save(&self, document: &mut MeetingDocument, now: Timestamp) -> Result<(), StoreError> {
        let found = match read_document(&self.folder) {
            Ok(saved) => saved.map_or(0, |saved| saved.revision),
            // An unreadable document is replaced only by a save based on nothing.
            Err(StoreError::Unreadable { .. }) => u64::MAX,
            Err(error) => return Err(error),
        };
        if found != document.revision {
            return Err(StoreError::Conflict {
                expected: document.revision,
                found,
            });
        }
        let mut next = document.clone();
        next.normalize_details();
        next.revision += 1;
        next.updated_at = now;
        // An older version read is written as this one: every field it
        // lacked was read with its default.
        next.version = VERSION;
        let mut bytes = serde_json::to_vec(&next).map_err(|error| StoreError::Unreadable {
            path: self.folder.join(DOCUMENT),
            reason: error.to_string(),
        })?;
        bytes.push(b'\n');
        write_atomically(&self.folder, DOCUMENT, &bytes)?;
        *document = next;
        Ok(())
    }
}

/// Writes `name` in `folder` atomically, readable only by its owner, and
/// syncs the folder so the rename itself survives a power loss.
pub(crate) fn write_atomically(folder: &Path, name: &str, bytes: &[u8]) -> Result<(), StoreError> {
    let target = folder.join(name);
    let temporary = folder.join(format!("{name}.tmp"));
    let written = (|| -> Result<(), StoreError> {
        let mut file = owner_only_file(OpenOptions::new().write(true).create(true).truncate(true))
            .open(&temporary)
            .map_err(io_error(&temporary))?;
        restrict_to_owner(&file).map_err(io_error(&temporary))?;
        file.write_all(bytes).map_err(io_error(&temporary))?;
        file.sync_all().map_err(io_error(&temporary))?;
        Ok(())
    })();
    if let Err(error) = written {
        fs::remove_file(&temporary).ok();
        return Err(error);
    }
    fs::rename(&temporary, &target).map_err(io_error(&target))?;
    sync_dir(folder).map_err(io_error(folder))
}

/// Syncs `folder` so a rename inside it survives power loss on Unix. On Windows,
/// opening a directory with `File::open` fails with `PermissionDenied` (os error 5).
#[cfg(unix)]
fn sync_dir(folder: &Path) -> io::Result<()> {
    File::open(folder).and_then(|directory| directory.sync_all())
}

#[cfg(not(unix))]
fn sync_dir(_folder: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn owner_only_file(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600)
}

#[cfg(not(unix))]
fn owner_only_file(options: &mut OpenOptions) -> &mut OpenOptions {
    options
}

#[cfg(unix)]
fn restrict_to_owner(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_to_owner(_file: &File) -> io::Result<()> {
    Ok(())
}

/// Creates `path` readable only by its owner; with `recursive`, also its
/// missing parents, and an existing folder is fine.
pub(crate) fn owner_only_dir(path: &Path, recursive: bool) -> Result<(), StoreError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(io_error(path))
}
