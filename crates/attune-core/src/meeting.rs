//! A saved meeting as people read it, whichever app saved it: an Attune
//! package ([`crate::store`]) or an old Swift Attune one ([`crate::swift`]).
//! The CLI, exports and the meeting library read meetings through this.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::alerts::{Alert, Rule};
use crate::biometrics::MeetingBiometrics;
use crate::correction::Correction;
use crate::date::Timestamp;
use crate::language::Language;
use crate::ledger::transcript_end;
use crate::notes::Note;
use crate::outcomes::{Brief, MeetingOutcomes, Progress, SummaryVersion};
use crate::sentiment::MeetingSentiment;
use crate::store::{self, Stage};
use crate::swift;
use crate::terms::Terms;
use crate::time::StreamTime;
use crate::topics::{MapDetails, Topic};
use crate::transcript::{MeetingId, Passage, SpeakerId, Turn, TurnId, group_passages};

/// Which app saved a meeting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    Attune,
    /// The Swift Attune; read only.
    Swift,
}

/// Where a saved meeting is, as a person would put it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    /// Being recorded now.
    Recording,
    /// The recording stopped unexpectedly; recovery has not run yet.
    Interrupted,
    /// The live transcript; the final pass is still to run.
    Live,
    /// The final transcript.
    Final,
    /// The final pass failed; the transcript is the earlier one.
    Failed(String),
}

impl Status {
    pub fn label(&self) -> &str {
        match self {
            Status::Recording => "recording",
            Status::Interrupted => "interrupted",
            Status::Live => "live transcript",
            Status::Final => "final transcript",
            Status::Failed(_) => "final pass failed",
        }
    }
}

/// One saved meeting, read at a moment.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedMeeting {
    pub id: MeetingId,
    pub origin: Origin,
    pub folder: PathBuf,
    /// As the person named it; empty when unnamed.
    pub title: String,
    /// Where the meeting took place (one line, `meeting.json`); empty when
    /// unset.
    pub location: String,
    /// Background context written for the meeting (`meeting.json`); empty
    /// when unset.
    pub context: String,
    pub created_at: Timestamp,
    pub status: Status,
    pub turns: Vec<Turn>,
    /// Names of voices that have one: the names the person gave them, or a
    /// Swift meeting's participants.
    pub speaker_names: BTreeMap<SpeakerId, String>,
    /// Confidence (0..=100) for automatically assigned speaker names; absent
    /// for manually named speakers.
    pub speaker_name_confidence: BTreeMap<SpeakerId, u8>,
    /// For a Swift meeting, the Swift UUID of each turn, by `TurnId - 1`.
    pub swift_turns: Vec<Option<Uuid>>,
    pub language: Language,
    /// The terms it was recognized with (`meeting.json`), which its
    /// language-model passes spell as the person does; empty when the
    /// package keeps none.
    pub terms: Terms,
    /// What it was about, as its Live Map saved it (`topics.json`, or a
    /// Swift meeting's `liveMap`).
    pub topics: Vec<Topic>,
    /// The rest of its Live Map, from the same place: the loops it closed,
    /// the themes, the agenda's progress. None for a meeting saved before
    /// they were kept.
    pub map: MapDetails,
    /// What its passes need: its type, its agenda and the loops still open
    /// when it ended (`outcomes.json`, or what the Swift app kept). The
    /// default (General, nothing else) when nothing was kept.
    pub brief: Brief,
    /// What it came to: the outcomes and summary once written, or that they
    /// are being written or failed (`outcomes.json`, or what the Swift app
    /// wrote); `None` when nobody has written them.
    pub progress: Option<Progress>,
    /// Every summary it has had, oldest first, the last the current one
    /// (`outcomes.json`, or the Swift app's latest); none before one is
    /// written.
    pub summaries: Vec<SummaryVersion>,
    /// Where it met its alert rules (`alerts.json`), each naming its rule;
    /// none for a meeting without that file.
    pub alerts: Vec<Alert>,
    /// The alert rules it ran with (`alerts.json`): Continue runs with
    /// them. None for a meeting saved before rules were kept, or without
    /// any.
    pub alert_rules: Vec<Rule>,
    /// What the person typed while it recorded or after (`notes.json`), in
    /// order; none for a Swift meeting, whose notes are not read.
    pub notes: Vec<Note>,
    /// A Swift meeting's Project; Attune meetings have none yet.
    pub project: Option<Uuid>,
    /// The engines it was made with (`meeting.json`); `None` for a meeting
    /// made before meetings recorded them, a loaded transcript, or a meeting
    /// another app recorded.
    pub engines: Option<store::MeetingEngines>,
    /// Pinned to the top of the sidebar (`meeting.json`).
    pub pinned: bool,
    /// Archived out of Recents and Projects (`meeting.json`).
    pub archived: bool,
    /// Where the person corrected its transcript (`meeting.json`), in its
    /// language; none for a Swift meeting.
    pub corrections: Vec<Correction>,
    /// Its package's recording (`audio.wav`), which Export Audio… reads;
    /// `None` for a loaded transcript, or a meeting another app recorded.
    pub recording: Option<PathBuf>,
    /// Private biometric heart-rate recording (`biometrics.json`); never
    /// exported.
    pub biometrics: Option<MeetingBiometrics>,
    /// Persisted participant sentiment shifts (`sentiment.json`); never
    /// exported.
    pub sentiment: Option<MeetingSentiment>,
}

impl SavedMeeting {
    /// Reads the meeting in `folder`: an Attune package (`meeting.json`)
    /// or a Swift one (`session.json`). `None` when the folder is neither.
    pub fn open(folder: &Path) -> Option<Result<SavedMeeting, String>> {
        if folder.join(store::DOCUMENT).is_file() {
            Some(Self::open_attune(folder))
        } else if folder.join(swift::DOCUMENT).is_file() {
            Some(Self::open_swift(folder))
        } else {
            None
        }
    }

    fn open_attune(folder: &Path) -> Result<SavedMeeting, String> {
        let document = store::read_document(folder)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("{} has no {}", folder.display(), store::DOCUMENT))?;
        let status = match document.stage {
            Stage::Recording if store::in_progress(folder) => Status::Recording,
            Stage::Recording | Stage::Interrupted => Status::Interrupted,
            Stage::Live => Status::Live,
            Stage::Final => Status::Final,
            Stage::Failed { ref reason } => Status::Failed(reason.clone()),
        };
        let kept = store::read_alerts(folder);
        let turns = document.transcript().turns;
        Ok(SavedMeeting {
            id: document.id,
            origin: Origin::Attune,
            folder: folder.to_path_buf(),
            title: document.title.trim().to_string(),
            location: document.location,
            context: document.context,
            created_at: document.created_at,
            status,
            turns,
            speaker_names: document.speaker_names,
            speaker_name_confidence: document.speaker_name_confidence,
            swift_turns: Vec::new(),
            language: document.language,
            terms: document.terms,
            topics: store::read_topics(folder),
            map: store::read_map_details(folder),
            brief: Brief::default(),
            progress: None,
            summaries: Vec::new(),
            alerts: kept.alerts,
            alert_rules: kept.rules,
            notes: store::read_notes(folder),
            project: document.project,
            engines: document.engines,
            pinned: document.pinned,
            archived: document.archived,
            corrections: document.corrections,
            recording: Some(folder.join(store::AUDIO)).filter(|audio| audio.is_file()),
            biometrics: store::read_biometrics(folder),
            sentiment: store::read_sentiment(folder),
        }
        .with_outcomes(store::read_outcomes(folder)))
    }

    fn open_swift(folder: &Path) -> Result<SavedMeeting, String> {
        let meeting = swift::read(folder)?;
        let status = match meeting.lifecycle.as_str() {
            "ready" => Status::Final,
            "finalizing" => Status::Live,
            "preparing" | "recording" | "paused" if swift::in_progress(folder) => Status::Recording,
            "failed" => Status::Failed("failed in the Swift Attune".into()),
            _ => Status::Interrupted,
        };
        Ok(SavedMeeting {
            id: meeting.id,
            origin: Origin::Swift,
            folder: folder.to_path_buf(),
            title: meeting.title.trim().to_string(),
            location: String::new(),
            context: String::new(),
            created_at: meeting.created_at,
            status,
            turns: meeting.turns,
            speaker_names: meeting.speakers,
            speaker_name_confidence: BTreeMap::new(),
            swift_turns: meeting.turn_uuids,
            language: meeting.language,
            terms: Terms::default(),
            topics: meeting.topics,
            map: meeting.map,
            brief: meeting.brief,
            progress: meeting.written.map(Progress::Written),
            summaries: meeting.summary.into_iter().collect(),
            alerts: Vec::new(),
            alert_rules: Vec::new(),
            notes: Vec::new(),
            project: meeting.project,
            engines: None,
            pinned: false,
            archived: false,
            corrections: Vec::new(),
            recording: None,
            biometrics: None,
            sentiment: None,
        })
    }

    /// The meeting with `outcomes` as what it came to, when there are any:
    /// its own `outcomes.json`, or for a Swift meeting the outcomes
    /// Attune wrote for it, which take the place of the Swift app's.
    pub fn with_outcomes(mut self, outcomes: Option<MeetingOutcomes>) -> SavedMeeting {
        if let Some(outcomes) = outcomes {
            self.brief = outcomes.brief;
            self.progress = Some(outcomes.progress);
            self.summaries = outcomes.summaries;
        }
        self
    }

    /// The current summary: the last version.
    pub fn summary(&self) -> Option<&SummaryVersion> {
        self.summaries.last()
    }

    /// What the outcomes and summary of this meeting are written from: its
    /// brief, which for a Swift meeting names the package to read. The
    /// person's outcomes the passes keep ([`Brief::kept`]) are not in it:
    /// the synthesis reads them from what is saved as it starts.
    pub fn brief_for_passes(&self) -> Brief {
        Brief {
            swift_package: (self.origin == Origin::Swift).then(|| self.folder.clone()),
            kept: Vec::new(),
            prior_identities: Vec::new(),
            ..self.brief.clone()
        }
    }

    /// A Swift meeting's outcomes as the Swift app wrote them, to save
    /// beside the meetings once they change, since its package is never
    /// written. `None` for an Attune meeting, whose `outcomes.json` holds
    /// its own, and when nothing is written.
    pub fn swift_outcomes(&self) -> Option<MeetingOutcomes> {
        match (self.origin, &self.progress) {
            (Origin::Swift, Some(progress @ Progress::Written(_))) => Some(MeetingOutcomes {
                brief: self.brief_for_passes(),
                progress: progress.clone(),
                summaries: self.summaries.clone(),
            }),
            _ => None,
        }
    }

    /// The meeting's editable details: title, location and context.
    pub fn details(&self) -> store::MeetingDetails {
        store::MeetingDetails {
            title: self.title.clone(),
            location: self.location.clone(),
            context: self.context.clone(),
        }
    }

    /// The title, or "Untitled meeting".
    pub fn display_title(&self) -> &str {
        if self.title.is_empty() {
            "Untitled meeting"
        } else {
            &self.title
        }
    }

    /// Turns `ids` as saved, in the meeting's order: what a correction of
    /// the passage made of them replaces ([`crate::correction`]).
    pub fn saved_turns(&self, ids: &[TurnId]) -> Vec<store::SavedTurn> {
        self.turns
            .iter()
            .filter(|turn| ids.contains(&turn.id))
            .map(|turn| store::SavedTurn {
                id: turn.id,
                speaker: turn.speaker,
                words: turn.words.iter().map(|w| w.word.clone()).collect(),
            })
            .collect()
    }

    /// A voice the meeting does not have yet, for a passage moved to a new
    /// speaker: after every voice that speaks or has a name.
    pub fn new_voice(&self) -> SpeakerId {
        let highest = self
            .turns
            .iter()
            .filter_map(|turn| turn.speaker)
            .chain(self.speaker_names.keys().copied())
            .filter(|voice| *voice != SpeakerId::YOU)
            .map(|voice| voice.0)
            .max();
        SpeakerId(highest.map_or(0, |n| n + 1))
    }

    /// The rows a transcript shows.
    pub fn passages(&self) -> Vec<Passage> {
        group_passages(&self.turns)
    }

    /// Where the last word ends.
    pub fn duration(&self) -> StreamTime {
        transcript_end(&self.turns)
    }

    /// A voice's name: its participant's, else "Speaker N".
    pub fn speaker_name(&self, speaker: Option<SpeakerId>) -> String {
        match speaker {
            Some(id) => self
                .speaker_names
                .get(&id)
                .cloned()
                .unwrap_or_else(|| id.to_string()),
            None => "Unknown speaker".to_string(),
        }
    }

    /// The Attune turn of a Swift turn UUID: what a Swift note, claim or
    /// outcome cites.
    pub fn turn_for_swift(&self, uuid: Uuid) -> Option<TurnId> {
        self.swift_turns
            .iter()
            .position(|id| *id == Some(uuid))
            .map(|index| TurnId(index as u64 + 1))
    }

    /// The Swift UUID of an Attune turn of a Swift meeting.
    pub fn swift_uuid(&self, turn: TurnId) -> Option<Uuid> {
        let index = usize::try_from(turn.0).ok()?.checked_sub(1)?;
        self.swift_turns.get(index).copied().flatten()
    }
}
