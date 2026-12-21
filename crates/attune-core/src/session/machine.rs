//! One meeting's state machine, without threads: inputs in, effects out.
//! The owner thread (`owner.rs`) carries out the effects; tests drive this
//! directly.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::echo::Levels;
use crate::engine::{AudioKind, EngineEvent};
use crate::language::Language;
use crate::ledger::LedgerState;
use crate::speakers;
use crate::store::{MeetingDetails, SpeakerEdit};
use crate::tracks::TrackedTranscript;
use crate::transcript::{MeetingId, Passage, SpeakerId, SpeakerRemap};

/// Where a meeting is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No meeting yet.
    Idle,
    /// Engines are loading and warming; capture starts once both are ready.
    Preparing,
    /// Capturing; live words arrive.
    Recording,
    /// Capture stopped for now; engines keep their state.
    Paused,
    /// Capture has stopped; the engines finish the audio they have.
    Stopping,
    /// Drafts are final and the meeting is being saved.
    Finalizing,
    /// Done: written to disk when the session saves. The final pass may
    /// still replace the transcript ([`Report::Promoted`]).
    Saved,
    /// Something failed; the reason is for the person.
    Failed(String),
}

impl Phase {
    /// What the window and the menu bar say.
    pub fn title(&self) -> &str {
        match self {
            Phase::Idle => "Ready",
            Phase::Preparing => "Preparing…",
            Phase::Recording => "Recording",
            Phase::Paused => "Paused",
            Phase::Stopping => "Stopping…",
            Phase::Finalizing => "Finishing…",
            Phase::Saved => "Saved",
            Phase::Failed(_) => "Failed",
        }
    }

    /// A meeting is under way: capturing, paused, or finishing.
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Phase::Preparing
                | Phase::Recording
                | Phase::Paused
                | Phase::Stopping
                | Phase::Finalizing
        )
    }
}

/// What the person asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Start a new meeting (from Idle, Saved or Failed).
    Start,
    /// Record more of a saved meeting (from Idle, Saved or Failed):
    /// Continue. Its saved transcript stays first and the
    /// new audio, words and speakers follow it in the same package. It
    /// records in the session's language, as Start does: one other than
    /// the meeting's becomes the meeting's, and Stop's final pass
    /// transcribes the whole recording in it.
    Continue(MeetingId),
    Pause,
    Resume,
    /// End the meeting: stop capture, finish, save.
    Stop,
    /// Record the next meeting in this language. Between meetings only: a
    /// meeting keeps the language it started in, as its capture options
    /// are locked while it records.
    SetLanguage(Language),
    /// Rename or merge the meeting's voices while it records: from
    /// Preparing until the meeting is saved
    /// (Stopping included), when the saved meeting takes its edits. A name
    /// shows at once and is saved with the meeting; a merge puts every word
    /// of one voice, earlier and later, under the other. A merge that
    /// already holds, or names a voice that does not speak, does nothing.
    Speakers(SpeakerEdit),
    /// Set the meeting's title, location and context while it records: from
    /// Preparing until the meeting is saved (Stopping included), when the
    /// saved meeting takes its edits. The snapshot publishes them at once
    /// and Stop saves them with the meeting.
    Details(MeetingDetails),
}

/// One of the session's engine workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Worker {
    /// The microphone's recognizer (or the one stream's).
    Speech,
    /// The system audio's recognizer, on a call recorded as two tracks.
    SystemSpeech,
    Speaker,
}

/// The workers a meeting has unless the owner says otherwise: one track.
const DEFAULT_WORKERS: [Worker; 2] = [Worker::Speech, Worker::Speaker];

/// What the owner thread and the workers tell the state machine.
#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    /// The meeting's engines were made, with these workers: [`Worker::Speech`]
    /// and [`Worker::Speaker`] unless it says otherwise.
    Workers(Vec<Worker>),
    /// The worker prepared its engine.
    Ready(Worker),
    /// The worker's audio ended and it sent its flushed decisions.
    Drained(Worker),
    /// The meeting was saved (when the session saves) and its engines ended.
    Finalized,
    /// The final pass replaced this meeting's live transcript, after Saved.
    Promoted(Arc<LedgerState>),
    /// A new meeting's initial details from the new-meeting card: reported
    /// by the owner thread as it makes the engines.
    Details(MeetingDetails),
    /// A continued meeting's saved transcript: the owner thread read it as
    /// it made the engines. The meeting records on in the session's
    /// language, which the package takes.
    Earlier {
        transcript: Arc<LedgerState>,
        /// The names the person gave its voices.
        names: BTreeMap<SpeakerId, String>,
        /// Confidence (0..=100) for automatically assigned speaker names.
        name_confidence: BTreeMap<SpeakerId, u8>,
        /// The saved meeting's title, location and context.
        details: MeetingDetails,
    },
    /// Something failed; the meeting cannot go on.
    Failed(String),
}

/// Everything the state machine takes, in the order it arrives.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Command(Command),
    /// An engine's decision about one track's audio.
    Engine(AudioKind, EngineEvent),
    /// Both tracks' latest levels, for the echo check.
    Levels(Levels),
    Report(Report),
}

/// What the owner thread must do after an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Create this meeting's engines and their workers; each prepares, then
    /// reports Ready. The ID lets an engine name what it keeps for the
    /// meeting (the audio writer's file), and lets the owner thread tell
    /// this meeting's workers from an earlier meeting's.
    PrepareEngines(MeetingId),
    /// As `PrepareEngines`, for a saved meeting continued: its package
    /// exists, and the recording continues where its audio ends. The owner
    /// thread reports [`Report::Earlier`] before the workers.
    ContinueEngines(MeetingId),
    StartCapture,
    PauseCapture,
    ResumeCapture,
    /// Stop capture and close the workers' audio; each flushes, then reports Drained.
    StopCapture,
    /// Save the meeting and hand it to the final pass, then report Finalized.
    Finalize,
    /// Stop everything this meeting started (after a failure).
    Abort,
}

/// A command that doesn't apply in the current phase. Nothing changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    pub command: Command,
    pub phase: Phase,
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} does not apply while {}",
            self.command,
            self.phase.title()
        )
    }
}

impl std::error::Error for Rejected {}

/// What the UI reads: immutable, shared, and replaced whole on each change.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionSnapshot {
    /// Increases by one each time a changed snapshot is published.
    pub revision: u64,
    pub meeting: Option<MeetingId>,
    pub phase: Phase,
    /// The transcript as rows, oldest first.
    pub passages: Arc<[Passage]>,
    /// The ledger's revision: changes to the turns only.
    pub transcript_revision: u64,
    /// The meeting's language while one is under way; between meetings,
    /// the language the next one starts in.
    pub language: Language,
    /// The names the person gave the meeting's voices; a voice without one
    /// is "Speaker N" ([`SessionSnapshot::speaker_name`]).
    pub speaker_names: Arc<BTreeMap<SpeakerId, String>>,
    /// Confidence (0..=100) for automatically assigned speaker names; absent
    /// for manually named speakers.
    pub speaker_name_confidence: Arc<BTreeMap<SpeakerId, u8>>,
    /// The meeting's title, location and context while one is under way.
    pub details: MeetingDetails,
    /// Who speaks now while the meeting records, by the engines' latest
    /// decisions ([`TrackedTranscript::speaking`]); nobody otherwise. It
    /// changes as the speaker engine decides (every 0.72 s on a Mac), and
    /// a pause between words can clear it for one decision.
    pub speaking: Option<SpeakerId>,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        SessionSnapshot {
            revision: 0,
            meeting: None,
            phase: Phase::Idle,
            passages: Arc::from(Vec::new()),
            transcript_revision: 0,
            language: Language::default(),
            speaker_names: Arc::default(),
            speaker_name_confidence: Arc::default(),
            details: MeetingDetails::default(),
            speaking: None,
        }
    }
}

impl SessionSnapshot {
    /// Equal apart from the revision: nothing a reader can see changed.
    pub fn same_content(&self, other: &SessionSnapshot) -> bool {
        self.meeting == other.meeting
            && self.phase == other.phase
            && self.transcript_revision == other.transcript_revision
            && self.language == other.language
            && self.speaker_names == other.speaker_names
            && self.speaker_name_confidence == other.speaker_name_confidence
            && self.details == other.details
            && self.speaking == other.speaking
    }

    /// What the window calls a voice: the name the person gave it, else
    /// "Speaker N" ("You" for the person at this computer); nothing for
    /// words whose voice is not known yet.
    pub fn speaker_name(&self, speaker: Option<SpeakerId>) -> String {
        speaker.map_or_else(String::new, |speaker| {
            self.speaker_names
                .get(&speaker)
                .cloned()
                .unwrap_or_else(|| speaker.to_string())
        })
    }
}

/// One meeting's state.
#[derive(Debug)]
pub struct Session {
    phase: Phase,
    meeting: Option<MeetingId>,
    transcript: TrackedTranscript,
    workers: Vec<Worker>,
    ready: Vec<Worker>,
    drained: Vec<Worker>,
    passages: Arc<[Passage]>,
    language: Language,
    /// The names the person gave the meeting's voices.
    names: Arc<BTreeMap<SpeakerId, String>>,
    /// Confidence (0..=100) for automatically assigned speaker names.
    name_confidence: Arc<BTreeMap<SpeakerId, u8>>,
    /// The meeting's title, location and context.
    details: MeetingDetails,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        Session {
            phase: Phase::Idle,
            meeting: None,
            transcript: TrackedTranscript::new(),
            workers: DEFAULT_WORKERS.to_vec(),
            ready: Vec::new(),
            drained: Vec::new(),
            passages: Arc::from(Vec::new()),
            language: Language::default(),
            names: Arc::default(),
            name_confidence: Arc::default(),
            details: MeetingDetails::default(),
        }
    }

    /// A session already recording, as after Start and both engines ready:
    /// where a replay of recorded engine events begins.
    pub fn recording() -> Self {
        let mut session = Session::new();
        for input in [
            Input::Command(Command::Start),
            Input::Report(Report::Ready(Worker::Speech)),
            Input::Report(Report::Ready(Worker::Speaker)),
        ] {
            // Each of these applies in the phase the one before leaves.
            drop(session.handle(input));
        }
        session
    }

    /// Ends a recording session as the owner thread would once both
    /// workers drain and the final pass runs: drafts become final, then Saved.
    pub fn finish(&mut self) {
        for input in [
            Input::Command(Command::Stop),
            Input::Report(Report::Drained(Worker::Speech)),
            Input::Report(Report::Drained(Worker::Speaker)),
            Input::Report(Report::Finalized),
        ] {
            drop(self.handle(input));
        }
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The meeting the session holds, from Start until the next Start.
    pub fn meeting(&self) -> Option<MeetingId> {
        self.meeting
    }

    /// The language the meeting under way records in, or the next one will.
    pub fn language(&self) -> Language {
        self.language
    }

    pub fn transcript(&self) -> &TrackedTranscript {
        &self.transcript
    }

    /// The names the person gave the meeting's voices.
    pub fn speaker_names(&self) -> &BTreeMap<SpeakerId, String> {
        &self.names
    }

    /// Confidence (0..=100) for automatically assigned speaker names.
    pub fn speaker_name_confidence(&self) -> &BTreeMap<SpeakerId, u8> {
        &self.name_confidence
    }

    /// The meeting's title, location and context.
    pub fn details(&self) -> &MeetingDetails {
        &self.details
    }

    /// Takes one input. A command that already holds (Pause while Paused,
    /// Stop while Stopping) succeeds with no effects, so a double click is
    /// harmless. A command that doesn't apply is rejected and changes nothing.
    /// Engine events and reports never fail: one that arrives late (an engine
    /// event after Saved) is ignored.
    pub fn handle(&mut self, input: Input) -> Result<Vec<Effect>, Rejected> {
        match input {
            Input::Command(command) => self.command(command),
            Input::Engine(track, event) => {
                if self.is_listening() {
                    self.change_transcript(|transcript| transcript.apply(track, &event));
                }
                Ok(Vec::new())
            }
            Input::Levels(levels) => {
                if self.is_listening() {
                    self.change_transcript(|transcript| transcript.hear(&levels));
                }
                Ok(Vec::new())
            }
            Input::Report(report) => Ok(self.report(report)),
        }
    }

    /// Takes many engine events about the microphone and rebuilds the
    /// transcript once: loading a recording or a long replay. Same words as
    /// handling them one by one; each word's speaker is decided once, from
    /// the segments at the end.
    pub fn replay<'a>(&mut self, events: impl IntoIterator<Item = &'a EngineEvent>) {
        if self.is_listening() {
            self.change_transcript(|transcript| transcript.apply_all(events));
        }
    }

    /// Engine decisions still change the transcript.
    fn is_listening(&self) -> bool {
        matches!(
            self.phase,
            Phase::Recording | Phase::Paused | Phase::Stopping
        )
    }

    fn command(&mut self, command: Command) -> Result<Vec<Effect>, Rejected> {
        use Phase::*;
        let effects = match (command, &self.phase) {
            (Command::Speakers(edit), Preparing | Recording | Paused | Stopping) => {
                self.edit_speakers(edit);
                Vec::new()
            }
            (Command::Details(details), Preparing | Recording | Paused | Stopping) => {
                self.details = details.normalized();
                Vec::new()
            }
            (start @ (Command::Start | Command::Continue(_)), Idle | Saved | Failed(_)) => {
                let (meeting, effect) = match start {
                    Command::Continue(id) => (id, Effect::ContinueEngines(id)),
                    _ => {
                        let id = MeetingId::new();
                        (id, Effect::PrepareEngines(id))
                    }
                };
                self.meeting = Some(meeting);
                self.transcript = TrackedTranscript::new();
                self.passages = Arc::from(Vec::new());
                self.names = Arc::default();
                self.name_confidence = Arc::default();
                self.details = MeetingDetails::default();
                self.workers = DEFAULT_WORKERS.to_vec();
                self.ready.clear();
                self.drained.clear();
                self.phase = Preparing;
                vec![effect]
            }
            (Command::Start, Preparing | Recording | Paused) => Vec::new(),
            (Command::Continue(id), Preparing | Recording | Paused) if self.meeting == Some(id) => {
                Vec::new()
            }
            (Command::Pause, Recording) => {
                self.phase = Paused;
                vec![Effect::PauseCapture]
            }
            (Command::Pause, Paused) => Vec::new(),
            (Command::Resume, Paused) => {
                self.phase = Recording;
                vec![Effect::ResumeCapture]
            }
            (Command::Resume, Recording) => Vec::new(),
            (Command::Stop, Preparing | Recording | Paused) => {
                self.phase = Stopping;
                vec![Effect::StopCapture]
            }
            (Command::Stop, Stopping | Finalizing | Saved) => Vec::new(),
            (Command::SetLanguage(language), Idle | Saved | Failed(_)) => {
                self.language = language;
                Vec::new()
            }
            (Command::SetLanguage(language), _) if language == self.language => Vec::new(),
            (command, phase) => {
                return Err(Rejected {
                    command,
                    phase: phase.clone(),
                });
            }
        };
        Ok(effects)
    }

    fn report(&mut self, report: Report) -> Vec<Effect> {
        use Phase::*;
        match (report, &self.phase) {
            (Report::Failed(reason), phase) if phase.is_active() => {
                // What is saved has no drafts and no word waiting for its
                // speaker.
                self.change_transcript(TrackedTranscript::finalize_drafts);
                self.phase = Failed(reason);
                vec![Effect::Abort]
            }
            (Report::Details(details), Preparing) => {
                self.details = details.normalized();
                Vec::new()
            }
            (
                Report::Earlier {
                    transcript,
                    names,
                    name_confidence,
                    details,
                },
                Preparing,
            ) => {
                self.names = Arc::new(names);
                self.name_confidence = Arc::new(name_confidence);
                self.details = details.normalized();
                self.change_transcript(|tracked| {
                    *tracked = TrackedTranscript::after(&transcript);
                    true
                });
                Vec::new()
            }
            (Report::Workers(workers), Preparing) => {
                self.workers = workers;
                Vec::new()
            }
            (Report::Ready(worker), Preparing) => {
                if !self.ready.contains(&worker) {
                    self.ready.push(worker);
                }
                if self.workers.iter().all(|w| self.ready.contains(w)) {
                    self.phase = Recording;
                    vec![Effect::StartCapture]
                } else {
                    Vec::new()
                }
            }
            (Report::Drained(worker), Stopping) => {
                if !self.drained.contains(&worker) {
                    self.drained.push(worker);
                }
                if self.workers.iter().all(|w| self.drained.contains(w)) {
                    self.change_transcript(TrackedTranscript::finalize_drafts);
                    self.phase = Finalizing;
                    vec![Effect::Finalize]
                } else {
                    Vec::new()
                }
            }
            (Report::Finalized, Finalizing) => {
                self.phase = Saved;
                Vec::new()
            }
            // The saved meeting is still on screen: show the final transcript.
            (Report::Promoted(state), Saved) => {
                self.change_transcript(|transcript| {
                    transcript.load(&state);
                    true
                });
                Vec::new()
            }
            // A report for a phase already left (a Ready after Stop) changes nothing.
            _ => Vec::new(),
        }
    }

    /// Renames or merges voices (`Command::Speakers`): the same rules as a
    /// saved meeting's edit (`MeetingDocument::rename_speaker` and
    /// `merge_speakers`), on the live transcript.
    fn edit_speakers(&mut self, edit: SpeakerEdit) {
        match edit {
            SpeakerEdit::Rename { speaker, name } => {
                speakers::rename(Arc::make_mut(&mut self.names), speaker, &name);
                if self.name_confidence.contains_key(&speaker) {
                    Arc::make_mut(&mut self.name_confidence).remove(&speaker);
                }
            }
            SpeakerEdit::AutoRename {
                speaker,
                name,
                confidence,
            } => {
                if speaker == SpeakerId::YOU {
                    return;
                }
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return;
                }
                let confidence = confidence.min(100);
                if self.names.contains_key(&speaker) {
                    match self.name_confidence.get(&speaker).copied() {
                        None => return, // manually named
                        Some(existing) if existing >= confidence => return,
                        Some(_) => {}
                    }
                }
                speakers::rename(Arc::make_mut(&mut self.names), speaker, trimmed);
                if self.names.contains_key(&speaker) {
                    Arc::make_mut(&mut self.name_confidence).insert(speaker, confidence);
                }
            }
            SpeakerEdit::Merge { from, into } => {
                let speaks = |voice| {
                    self.transcript
                        .turns()
                        .iter()
                        .any(|turn| turn.speaker == Some(voice))
                };
                if from == into || !speaks(from) || !speaks(into) {
                    return;
                }
                self.change_transcript(|transcript| transcript.merge(SpeakerRemap { from, into }));
                // `into` keeps its own name.
                if self.names.contains_key(&from) {
                    Arc::make_mut(&mut self.names).remove(&from);
                }
                if self.name_confidence.contains_key(&from) {
                    Arc::make_mut(&mut self.name_confidence).remove(&from);
                }
            }
        }
    }

    fn change_transcript(&mut self, change: impl FnOnce(&mut TrackedTranscript) -> bool) {
        if change(&mut self.transcript) {
            self.passages = Arc::from(self.transcript.passages());
        }
    }

    /// The state as the UI should see it. `revision` is the publisher's to set.
    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            revision: 0,
            meeting: self.meeting,
            phase: self.phase.clone(),
            passages: self.passages.clone(),
            transcript_revision: self.transcript.revision(),
            language: self.language,
            speaker_names: self.names.clone(),
            speaker_name_confidence: self.name_confidence.clone(),
            details: self.details.clone(),
            speaking: (self.phase == Phase::Recording)
                .then(|| self.transcript.speaking())
                .flatten(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::SpeechEvent;
    use crate::time::StreamTime;
    use crate::transcript::Word;

    fn run(session: &mut Session, input: Input) -> Vec<Effect> {
        session.handle(input).unwrap()
    }

    fn cmd(command: Command) -> Input {
        Input::Command(command)
    }

    fn recording() -> Session {
        let session = Session::recording();
        assert_eq!(session.phase(), &Phase::Recording);
        session
    }

    fn final_word(text: &str) -> Input {
        Input::Engine(
            AudioKind::Microphone,
            EngineEvent::Speech(SpeechEvent::Final(vec![Word::new(
                text,
                StreamTime::ZERO,
                StreamTime::from_millis(400),
            )])),
        )
    }

    #[test]
    fn session_records_only_after_both_engines_are_ready() {
        let mut session = Session::new();
        let effects = run(&mut session, cmd(Command::Start));
        let meeting = session.snapshot().meeting.unwrap();
        assert_eq!(effects, [Effect::PrepareEngines(meeting)]);
        assert_eq!(session.phase(), &Phase::Preparing);
        assert_eq!(
            run(&mut session, Input::Report(Report::Ready(Worker::Speech))),
            []
        );
        assert_eq!(
            session.phase(),
            &Phase::Preparing,
            "the diarizer is still warming"
        );
        assert_eq!(
            run(&mut session, Input::Report(Report::Ready(Worker::Speaker))),
            [Effect::StartCapture]
        );
        assert_eq!(session.phase(), &Phase::Recording);
    }

    #[test]
    fn session_with_two_tracks_waits_for_every_worker() {
        let mut session = Session::new();
        run(&mut session, cmd(Command::Start));
        let workers = vec![Worker::Speech, Worker::SystemSpeech, Worker::Speaker];
        run(&mut session, Input::Report(Report::Workers(workers)));
        run(&mut session, Input::Report(Report::Ready(Worker::Speech)));
        run(&mut session, Input::Report(Report::Ready(Worker::Speaker)));
        assert_eq!(
            session.phase(),
            &Phase::Preparing,
            "the system audio's recognizer"
        );
        assert_eq!(
            run(
                &mut session,
                Input::Report(Report::Ready(Worker::SystemSpeech))
            ),
            [Effect::StartCapture]
        );
        run(&mut session, cmd(Command::Stop));
        run(&mut session, Input::Report(Report::Drained(Worker::Speech)));
        run(
            &mut session,
            Input::Report(Report::Drained(Worker::Speaker)),
        );
        assert_eq!(session.phase(), &Phase::Stopping);
        assert_eq!(
            run(
                &mut session,
                Input::Report(Report::Drained(Worker::SystemSpeech))
            ),
            [Effect::Finalize]
        );
    }

    #[test]
    fn session_language_changes_between_meetings_and_holds_during_one() {
        let mut session = Session::new();
        assert_eq!(session.snapshot().language, Language::English);
        run(&mut session, cmd(Command::SetLanguage(Language::Danish)));
        assert_eq!(session.snapshot().language, Language::Danish);
        run(&mut session, cmd(Command::Start));
        assert_eq!(
            session.handle(cmd(Command::SetLanguage(Language::English))),
            Err(Rejected {
                command: Command::SetLanguage(Language::English),
                phase: Phase::Preparing,
            }),
            "a meeting keeps the language it started in"
        );
        assert_eq!(
            run(&mut session, cmd(Command::SetLanguage(Language::Danish))),
            [],
            "the language it already has is no change"
        );
        assert_eq!(session.language(), Language::Danish);
        session.finish();
        run(&mut session, cmd(Command::SetLanguage(Language::English)));
        let snapshot = session.snapshot();
        assert_eq!(
            (snapshot.phase, snapshot.language),
            (Phase::Saved, Language::English),
            "once saved, the next meeting can start in another"
        );
    }

    #[test]
    fn session_walks_from_recording_to_saved() {
        let mut session = recording();
        assert_eq!(
            run(&mut session, cmd(Command::Pause)),
            [Effect::PauseCapture]
        );
        assert_eq!(
            run(&mut session, cmd(Command::Resume)),
            [Effect::ResumeCapture]
        );
        assert_eq!(run(&mut session, cmd(Command::Stop)), [Effect::StopCapture]);
        assert_eq!(session.phase(), &Phase::Stopping);
        run(&mut session, Input::Report(Report::Drained(Worker::Speech)));
        assert_eq!(
            run(
                &mut session,
                Input::Report(Report::Drained(Worker::Speaker))
            ),
            [Effect::Finalize]
        );
        assert_eq!(session.phase(), &Phase::Finalizing);
        run(&mut session, Input::Report(Report::Finalized));
        assert_eq!(session.phase(), &Phase::Saved);
    }

    #[test]
    fn session_repeated_commands_are_harmless_and_inapplicable_ones_rejected() {
        let mut session = recording();
        run(&mut session, cmd(Command::Pause));
        assert_eq!(
            run(&mut session, cmd(Command::Pause)),
            [],
            "a second Pause does nothing"
        );
        let mut idle = Session::new();
        assert_eq!(
            idle.handle(cmd(Command::Pause)),
            Err(Rejected {
                command: Command::Pause,
                phase: Phase::Idle
            })
        );
        assert_eq!(idle.phase(), &Phase::Idle);
    }

    #[test]
    fn session_failure_aborts_and_a_new_start_begins_a_fresh_meeting() {
        let mut session = recording();
        run(&mut session, final_word("before"));
        let first = session.snapshot().meeting;
        assert_eq!(
            run(
                &mut session,
                Input::Report(Report::Failed("microphone gone".into()))
            ),
            [Effect::Abort]
        );
        assert_eq!(session.phase(), &Phase::Failed("microphone gone".into()));
        run(&mut session, cmd(Command::Start));
        let snapshot = session.snapshot();
        assert_ne!(snapshot.meeting, first);
        assert!(snapshot.passages.is_empty(), "the new meeting starts empty");
    }

    #[test]
    fn session_ignores_engine_events_outside_a_meeting() {
        let mut session = Session::new();
        run(&mut session, final_word("stray"));
        assert!(session.snapshot().passages.is_empty());
        let mut session = recording();
        run(&mut session, final_word("kept"));
        assert_eq!(session.snapshot().passages[0].text(), "kept");
    }

    #[test]
    fn session_replay_matches_handling_events_one_by_one() {
        let events = crate::fake::synthetic_meeting(30);
        let mut one_by_one = recording();
        for event in &events {
            run(
                &mut one_by_one,
                Input::Engine(AudioKind::Microphone, event.event.clone()),
            );
        }
        let mut batched = recording();
        batched.replay(events.iter().map(|e| &e.event));
        assert_eq!(batched.snapshot().passages, one_by_one.snapshot().passages);
    }

    #[test]
    fn session_shows_the_promoted_transcript_only_once_saved() {
        let mut session = recording();
        run(&mut session, final_word("live"));
        let mut promoted = crate::ledger::TranscriptLedger::new();
        promoted.promote(&[Word::new(
            "final",
            StreamTime::ZERO,
            StreamTime::from_millis(400),
        )]);
        let promoted = Arc::new(promoted.state());
        run(
            &mut session,
            Input::Report(Report::Promoted(promoted.clone())),
        );
        assert_eq!(
            session.snapshot().passages[0].text(),
            "live",
            "a final pass result before Saved is not this meeting's yet"
        );
        session.finish();
        let before = session.snapshot().transcript_revision;
        run(&mut session, Input::Report(Report::Promoted(promoted)));
        let snapshot = session.snapshot();
        assert_eq!(snapshot.passages[0].text(), "final");
        assert!(snapshot.transcript_revision > before, "a change to publish");
    }

    #[test]
    fn session_stop_finalizes_drafts() {
        let mut session = recording();
        run(
            &mut session,
            Input::Engine(
                AudioKind::Microphone,
                EngineEvent::Speech(SpeechEvent::Partial(vec![Word::new(
                    "almost",
                    StreamTime::ZERO,
                    StreamTime::from_millis(300),
                )])),
            ),
        );
        assert!(session.snapshot().passages[0].is_draft());
        run(&mut session, cmd(Command::Stop));
        run(&mut session, Input::Report(Report::Drained(Worker::Speech)));
        run(
            &mut session,
            Input::Report(Report::Drained(Worker::Speaker)),
        );
        assert!(!session.snapshot().passages[0].is_draft());
    }

    /// Two voices, one after the other: "one two" by 0, "three" by 1,
    /// "four" by 0 again, each word 400 ms after a long pause.
    fn two_voices(session: &mut Session) {
        use crate::engine::SpeakerEvent;
        use crate::transcript::SpeakerSegment;
        let segment = |speaker, from: u64, to: u64| SpeakerSegment {
            speaker: SpeakerId(speaker),
            start: StreamTime::from_millis(from),
            end: StreamTime::from_millis(to),
        };
        let words = [("one", 0), ("two", 500), ("three", 5_000), ("four", 10_000)];
        let words = words
            .iter()
            .map(|(text, at)| {
                Word::new(
                    *text,
                    StreamTime::from_millis(*at),
                    StreamTime::from_millis(at + 400),
                )
            })
            .collect();
        run(
            session,
            Input::Engine(
                AudioKind::Microphone,
                EngineEvent::Speech(SpeechEvent::Final(words)),
            ),
        );
        run(
            session,
            Input::Engine(
                AudioKind::Microphone,
                EngineEvent::Speaker(SpeakerEvent::Segments {
                    closed: vec![
                        segment(0, 0, 1_000),
                        segment(1, 4_900, 5_500),
                        segment(0, 9_900, 10_500),
                    ],
                    open: Vec::new(),
                }),
            ),
        );
    }

    fn rows(snapshot: &SessionSnapshot) -> Vec<(String, String)> {
        snapshot
            .passages
            .iter()
            .map(|p| (snapshot.speaker_name(p.speaker), p.text()))
            .collect()
    }

    fn row(name: &str, text: &str) -> (String, String) {
        (name.to_string(), text.to_string())
    }

    #[test]
    fn session_renames_a_voice_while_recording_and_an_empty_name_resets_it() {
        let mut session = recording();
        two_voices(&mut session);
        let rename = |speaker, name: &str| {
            cmd(Command::Speakers(SpeakerEdit::Rename {
                speaker: SpeakerId(speaker),
                name: name.into(),
            }))
        };
        assert_eq!(run(&mut session, rename(1, "  Grace ")), []);
        assert_eq!(
            rows(&session.snapshot()),
            [
                row("Speaker 1", "one two"),
                row("Grace", "three"),
                row("Speaker 1", "four")
            ]
        );
        run(&mut session, rename(1, ""));
        assert_eq!(
            session.snapshot().speaker_name(Some(SpeakerId(1))),
            "Speaker 2"
        );
        assert!(session.speaker_names().is_empty());
    }

    #[test]
    fn session_merges_a_voices_earlier_and_later_words_into_another() {
        let mut session = recording();
        two_voices(&mut session);
        let grace = SpeakerEdit::Rename {
            speaker: SpeakerId(1),
            name: "Grace".into(),
        };
        run(&mut session, cmd(Command::Speakers(grace)));
        let merge = cmd(Command::Speakers(SpeakerEdit::Merge {
            from: SpeakerId(0),
            into: SpeakerId(1),
        }));
        run(&mut session, merge.clone());
        assert_eq!(
            rows(&session.snapshot()),
            [
                row("Grace", "one two"),
                row("Grace", "three"),
                row("Grace", "four")
            ],
            "every word of voice 0 is Grace's, and she keeps her name"
        );
        // Words the speaker engine gives voice 0 later are Grace's too.
        run(
            &mut session,
            Input::Engine(
                AudioKind::Microphone,
                EngineEvent::Speech(SpeechEvent::Final(vec![Word::new(
                    "five",
                    StreamTime::from_millis(15_000),
                    StreamTime::from_millis(15_400),
                )])),
            ),
        );
        run(
            &mut session,
            Input::Engine(
                AudioKind::Microphone,
                EngineEvent::Speaker(crate::engine::SpeakerEvent::Segments {
                    closed: vec![crate::transcript::SpeakerSegment {
                        speaker: SpeakerId(0),
                        start: StreamTime::from_millis(14_900),
                        end: StreamTime::from_millis(15_500),
                    }],
                    open: Vec::new(),
                }),
            ),
        );
        let snapshot = session.snapshot();
        assert_eq!(
            snapshot
                .passages
                .last()
                .map(|p| snapshot.speaker_name(p.speaker)),
            Some("Grace".into())
        );

        let before = session.snapshot();
        assert_eq!(
            run(&mut session, merge),
            [],
            "a merge that holds does nothing"
        );
        let same = cmd(Command::Speakers(SpeakerEdit::Merge {
            from: SpeakerId(1),
            into: SpeakerId(7),
        }));
        assert_eq!(
            run(&mut session, same),
            [],
            "nor one with a voice that does not speak"
        );
        assert!(session.snapshot().same_content(&before));
    }

    #[test]
    fn session_takes_speaker_edits_only_until_the_meeting_is_saved() {
        let mut session = recording();
        two_voices(&mut session);
        let rename = cmd(Command::Speakers(SpeakerEdit::Rename {
            speaker: SpeakerId(0),
            name: "Ada".into(),
        }));
        run(&mut session, cmd(Command::Stop));
        assert_eq!(
            run(&mut session, rename.clone()),
            [],
            "Stopping: before it is saved"
        );
        assert_eq!(session.snapshot().speaker_name(Some(SpeakerId(0))), "Ada");
        session.finish();
        assert!(
            session.handle(rename).is_err(),
            "once saved, the saved meeting takes the edits"
        );
        run(&mut session, cmd(Command::Start));
        assert!(
            session.snapshot().speaker_names.is_empty(),
            "a new meeting starts without names"
        );
    }
}
