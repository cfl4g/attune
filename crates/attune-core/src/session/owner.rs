//! The session owner thread: it owns one [`Session`], carries out its
//! effects (engine workers, capture) and publishes its state.
//!
//! Threads:
//!
//! - `attune-session` (this file): takes commands, engine events and worker
//!   reports from one inbox, in arrival order, and publishes snapshots.
//! - `attune-speech` and `attune-speaker`: one per engine, each owning its
//!   engine and feeding it packets in order. On a call recorded as two
//!   tracks a second recognizer, `attune-system-speech`, takes the system
//!   audio; the speaker worker hears both tracks ([`SpeakerWorker`]).
//! - The audio source's own capture thread, which only offers packets to the
//!   workers' bounded queues and never waits ([`PacketSink`]).
//!
//! With [`Saving`], each meeting is a package in the meetings folder
//! ([`crate::store`]): created at Start, before the engines, so the audio
//! writer can record into it; saved with the live transcript at Stop; then
//! handed to the final pass ([`crate::finish`]), whose transcript the
//! session shows if the meeting is still on screen. A saved meeting
//! continued ([`Command::Continue`]) is claimed again: its saved transcript
//! stays first, the recording goes on where its audio ends, the new voices
//! are numbered after its own, and Stop saves and finishes the whole
//! meeting again. That holds while its final pass waits or runs too, and
//! for a meeting a crash interrupted: the finisher gives the pass up
//! ([`Finisher::take_back`]) and Stop queues it again.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::machine::{Command, Effect, Input, Report, Session, Worker};
use super::publish::Publisher;
use crate::clock::Clock;
use crate::date::Timestamp;
use crate::echo::LevelMeter;
use crate::engine::{
    AudioKind, AudioPacket, AudioSource, Diarizer, EngineError, EngineEvent, PacketSink,
    SpeakerEvent, SpeechRecognizer,
};
use crate::finish::{Finisher, LiveWork};
use crate::language::Language;
use crate::ledger::LedgerState;
use crate::store::{Claim, MeetingDetails, MeetingDocument, MeetingEngines, MeetingStore, Stage};
use crate::terms::Terms;
use crate::transcript::{MeetingId, SpeakerId, SpeakerRemap, SpeakerSegment};

/// How many packets of a track a worker's queue holds before capture starts
/// missing them for it: about 2.5 s of 10 ms packets.
pub const WORKER_QUEUE: usize = 256;

/// How long Continue waits for the final pass to let go of the meeting: it
/// stops before its next piece of audio, a few seconds of work at most.
const TAKE_BACK_DEADLINE: Duration = Duration::from_secs(30);

/// One meeting's engines, made fresh for each meeting.
pub struct Engines {
    pub audio: Box<dyn AudioSource>,
    /// A recognizer for each track `audio` sends; which tracks they are
    /// decides whose voices `speaker` separates.
    pub speech: Recognizers,
    pub speaker: Box<dyn Diarizer>,
    /// The terms the recognizers were given ([`Terms`]). The package keeps
    /// them, so the final pass, and recovery after a crash, use them too.
    pub terms: Terms,
    /// What else the person chose for a new meeting, which its package
    /// keeps: the title (empty until named), location, context and the
    /// project it is filed in. A continued meeting keeps its own details
    /// and project.
    pub title: String,
    pub location: String,
    pub context: String,
    pub project: Option<uuid::Uuid>,
    /// The engines' names ([`MeetingEngines`]), which the package keeps as
    /// the engines are made, so the final pass, and recovery after a
    /// crash, run the ones this meeting chose; `None` keeps what the
    /// package had (tests' fakes).
    pub made_with: Option<MeetingEngines>,
}

/// The speech recognizers of a meeting, one for each track its audio
/// sends. A speech engine serves one stream at a time, so a call's two
/// tracks take a recognizer each.
pub enum Recognizers {
    /// The microphone, or the one stream of a source that mixes its
    /// tracks: a room, whose voices the speaker engine tells apart.
    Microphone(Box<dyn SpeechRecognizer>),
    /// The system audio without a microphone: every voice is another
    /// app's, and the speaker engine tells them all apart. Nobody is "You".
    System(Box<dyn SpeechRecognizer>),
    /// A call, the microphone and the system audio as two tracks: the
    /// microphone is "You", and the speaker engine tells apart the voices
    /// of the system audio.
    Call {
        microphone: Box<dyn SpeechRecognizer>,
        system: Box<dyn SpeechRecognizer>,
    },
}

impl Recognizers {
    /// The same tracks with the first recognizer (the microphone's, or the
    /// system audio's recorded alone) replaced by what `wrap` makes of it:
    /// a meter, or a probe's history before the live words.
    pub fn wrap_first(
        self,
        wrap: impl FnOnce(Box<dyn SpeechRecognizer>) -> Box<dyn SpeechRecognizer>,
    ) -> Self {
        match self {
            Recognizers::Microphone(speech) => Recognizers::Microphone(wrap(speech)),
            Recognizers::System(speech) => Recognizers::System(wrap(speech)),
            Recognizers::Call { microphone, system } => Recognizers::Call {
                microphone: wrap(microphone),
                system,
            },
        }
    }
}

/// Whether the engines record a new meeting or more of a saved one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recording {
    /// A new meeting: the recording is a new file.
    New,
    /// A saved meeting continued: the recording continues its file, and
    /// stream time where its audio ends.
    Continued,
}

/// Makes the engines when a meeting starts, given the meeting's ID, the
/// language it is recorded in, which picks the speech recognizer's model,
/// and whether it is new or continued. With [`Saving`], the meeting's
/// package exists by then, and the recording goes to (or continues)
/// [`MeetingStore::audio_path`] of that ID.
pub type EngineFactory =
    Box<dyn FnMut(MeetingId, Language, Recording) -> Result<Engines, EngineError> + Send>;

/// Where a session keeps its meetings, and what finishes them.
pub struct Saving {
    pub store: MeetingStore,
    /// Runs the final pass after each save; `None` keeps the live transcript.
    pub finisher: Option<Finisher>,
    /// Dates the meetings.
    pub clock: Arc<dyn Clock>,
}

enum Inbox {
    /// From a handle: a command.
    Input(Input),
    /// From one meeting's worker: a report or an engine decision. Only the
    /// current meeting's count; an earlier meeting's worker can still be
    /// finishing (preparing, flushing) after a new meeting starts.
    Worker { meeting: MeetingId, input: Input },
    /// The last handle went away.
    Shutdown,
}

/// Sends `Shutdown` when the last handle clone is dropped.
struct Guard(Sender<Inbox>);

impl Drop for Guard {
    fn drop(&mut self) {
        // The thread may have ended already; then there is nothing to stop.
        self.0.send(Inbox::Shutdown).ok();
    }
}

#[derive(Clone)]
enum Target {
    Session(Sender<Inbox>),
    Detached(Sender<Command>),
}

/// The session as the UI and the menu bar see it. Cloning shares it.
#[derive(Clone)]
pub struct SessionHandle {
    target: Target,
    publisher: Publisher,
    _guard: Option<Arc<Guard>>,
}

impl fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionHandle")
            .field("publisher", &self.publisher)
            .finish()
    }
}

/// The session thread has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionGone;

impl fmt::Display for SessionGone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the session has stopped")
    }
}

impl std::error::Error for SessionGone {}

impl SessionHandle {
    /// A handle with no thread behind it: commands go to the returned
    /// receiver, and the caller publishes. For tests and headless scenes.
    pub fn detached(publisher: Publisher) -> (SessionHandle, Receiver<Command>) {
        let (commands, received) = mpsc::channel();
        (
            SessionHandle {
                target: Target::Detached(commands),
                publisher,
                _guard: None,
            },
            received,
        )
    }

    /// Asks the session to act. It answers by publishing; a command that
    /// doesn't apply is dropped (the published phase shows why).
    pub fn send(&self, command: Command) -> Result<(), SessionGone> {
        match &self.target {
            Target::Session(inbox) => inbox
                .send(Inbox::Input(Input::Command(command)))
                .map_err(|_| SessionGone),
            Target::Detached(commands) => commands.send(command).map_err(|_| SessionGone),
        }
    }

    pub fn publisher(&self) -> &Publisher {
        &self.publisher
    }
}

/// Starts the session owner thread. `engines` runs on it at each Start.
/// Without `saving` nothing is written to disk (tests, the frame probe).
pub fn spawn(engines: EngineFactory, saving: Option<Saving>) -> std::io::Result<SessionHandle> {
    let (inbox, receiver) = mpsc::channel();
    let publisher = Publisher::new();
    let mut owner = Owner {
        session: Session::new(),
        publisher: publisher.clone(),
        engines,
        saving,
        inbox: inbox.clone(),
        meeting: None,
    };
    thread::Builder::new()
        .name("attune-session".into())
        .spawn(move || owner.run(receiver))?;
    Ok(SessionHandle {
        target: Target::Session(inbox.clone()),
        publisher,
        _guard: Some(Arc::new(Guard(inbox))),
    })
}

/// What one meeting started.
struct Meeting {
    id: MeetingId,
    audio: Box<dyn AudioSource>,
    /// The session's own copy; dropping it (and stopping the source) ends
    /// the workers' audio.
    sink: Option<PacketSink>,
    workers: Vec<JoinHandle<()>>,
    /// The meeting's package and its document as last saved.
    package: Option<Package>,
    /// Whether capture ever started: a meeting that recorded nothing leaves
    /// no package behind.
    captured: bool,
    /// Background work waits while this is held.
    _live: Option<LiveWork>,
}

struct Package {
    claim: Claim,
    document: MeetingDocument,
    /// A continued meeting's stage before it was continued, which it gets
    /// back if nothing more is recorded; `None` for a new meeting, whose
    /// package is removed then.
    earlier: Option<Stage>,
}

struct Owner {
    session: Session,
    publisher: Publisher,
    engines: EngineFactory,
    saving: Option<Saving>,
    inbox: Sender<Inbox>,
    meeting: Option<Meeting>,
}

impl Owner {
    fn run(&mut self, receiver: Receiver<Inbox>) {
        for item in receiver {
            let input = match item {
                Inbox::Input(input) => input,
                Inbox::Worker { meeting, input } => {
                    if self.session.meeting() != Some(meeting) {
                        continue;
                    }
                    input
                }
                Inbox::Shutdown => break,
            };
            let mut pending = VecDeque::from([input]);
            while let Some(input) = pending.pop_front() {
                match self.session.handle(input) {
                    Ok(effects) => {
                        for effect in effects {
                            pending.extend(self.carry_out(effect));
                        }
                    }
                    // The published phase already says why nothing happened.
                    Err(_rejected) => {}
                }
            }
            self.publisher.publish(self.session.snapshot());
        }
        if let Some(mut meeting) = self.meeting.take() {
            meeting.audio.stop();
        }
    }

    /// Does `effect`; returns what the session must hear next at once, in
    /// order.
    fn carry_out(&mut self, effect: Effect) -> Vec<Input> {
        self.carry_out_one(effect).into_iter().flatten().collect()
    }

    fn carry_out_one(&mut self, effect: Effect) -> Option<Vec<Input>> {
        let failed = |error: EngineError| Some(vec![Input::Report(Report::Failed(error.0))]);
        match effect {
            Effect::PrepareEngines(meeting) | Effect::ContinueEngines(meeting) => {
                let recording = match effect {
                    Effect::ContinueEngines(_) => Recording::Continued,
                    _ => Recording::New,
                };
                match self.start_meeting(meeting, recording) {
                    Ok((meeting, inputs)) => {
                        self.meeting = Some(meeting);
                        Some(inputs)
                    }
                    Err(error) => failed(error),
                }
            }
            Effect::StartCapture | Effect::ResumeCapture => {
                let meeting = self.meeting.as_mut()?;
                let sink = meeting.sink.clone()?;
                match meeting.audio.start(sink) {
                    Ok(()) => {
                        meeting.captured = true;
                        None
                    }
                    Err(error) => failed(error),
                }
            }
            Effect::PauseCapture => {
                self.meeting.as_mut()?.audio.stop();
                None
            }
            Effect::StopCapture => {
                let meeting = self.meeting.as_mut()?;
                meeting.audio.stop();
                meeting.sink = None;
                None
            }
            Effect::Finalize => {
                let meeting = self.meeting.take()?;
                // The workers reported Drained, so they are ending.
                for worker in meeting.workers {
                    // A worker that panicked can't report; the meeting still ends.
                    drop(worker.join());
                }
                // Dropping the source finishes the recording's file.
                drop(meeting.audio);
                let saved = match meeting.package {
                    Some(package) => self.save_and_finish(meeting.id, package),
                    None => Ok(()),
                };
                Some(vec![Input::Report(match saved {
                    Ok(()) => Report::Finalized,
                    Err(reason) => Report::Failed(reason),
                })])
            }
            Effect::Abort => {
                let mut meeting = self.meeting.take()?;
                meeting.audio.stop();
                drop(meeting.audio);
                // The workers end on their own once their audio closes.
                if let Some(package) = meeting.package {
                    if meeting.captured {
                        // Keep what was recorded. Should this save fail too,
                        // the package still says Recording, and the next
                        // launch recovers it from its audio.
                        drop(self.save_and_finish(meeting.id, package));
                    } else {
                        self.release(package);
                    }
                }
                None
            }
        }
    }

    /// Saves the meeting with its live transcript and queues its final pass.
    fn save_and_finish(&mut self, id: MeetingId, package: Package) -> Result<(), String> {
        let Some(saving) = &self.saving else {
            return Ok(());
        };
        let Package {
            claim,
            mut document,
            ..
        } = package;
        document.set_transcript(&self.session.transcript().state());
        document.speaker_names = self.session.speaker_names().clone();
        document.speaker_name_confidence = self.session.speaker_name_confidence().clone();
        document.set_details(self.session.details());
        document.stage = Stage::Live;
        claim
            .save(&mut document, Timestamp::from_system(saving.clock.wall()))
            .map_err(|error| format!("could not save the meeting: {error}"))?;
        // The finisher claims the package next.
        drop(claim);
        if let Some(finisher) = &saving.finisher {
            let inbox = self.inbox.clone();
            finisher.finish(id, move |outcome| {
                if let Ok(state) = outcome {
                    let input = Input::Report(Report::Promoted(Arc::new(state)));
                    // The session may have stopped; the package has the result.
                    inbox.send(Inbox::Worker { meeting: id, input }).ok();
                }
            });
        }
        Ok(())
    }

    /// Gives back a package nothing was recorded into: a new meeting's is
    /// removed, a continued meeting gets its earlier stage back, and its
    /// final pass, if it had not run, is queued again.
    fn release(&self, package: Package) {
        let Package {
            claim,
            mut document,
            earlier,
        } = package;
        match (earlier, &self.saving) {
            (Some(stage), Some(saving)) => {
                let unfinished = !matches!(stage, Stage::Final | Stage::Failed { .. });
                if document.stage != stage {
                    document.stage = stage;
                    let now = Timestamp::from_system(saving.clock.wall());
                    if let Err(error) = claim.save(&mut document, now) {
                        // The next launch recovers it from its audio.
                        eprintln!(
                            "attune-session: the continued meeting was not restored: {error}"
                        );
                    }
                }
                let id = claim.id();
                drop(claim);
                if unfinished {
                    self.finish_later(id);
                }
            }
            _ => discard(claim),
        }
    }

    /// Queues `id`'s final pass again after Continue took it back and
    /// recorded nothing; its outcome reaches the package, and the window
    /// through the library.
    fn finish_later(&self, id: MeetingId) {
        if let Some(finisher) = self.saving.as_ref().and_then(|s| s.finisher.as_ref()) {
            finisher.finish(id, |_| {});
        }
    }

    /// Makes the meeting's package (or claims a continued one's), engines
    /// and workers. Returns what the session must hear: a continued
    /// meeting's saved transcript, then the workers.
    fn start_meeting(
        &mut self,
        id: MeetingId,
        recording: Recording,
    ) -> Result<(Meeting, Vec<Input>), EngineError> {
        let language = self.session.language();
        let mut inputs = Vec::new();
        let mut first_voice = None;
        let (mut package, live) = match (&self.saving, recording) {
            (Some(saving), Recording::New) => {
                let created = Timestamp::from_system(saving.clock.wall());
                let claim = saving
                    .store
                    .create(id, created, language)
                    .map_err(|error| {
                        EngineError(format!("could not create the meeting's folder: {error}"))
                    })?;
                let document = claim
                    .read()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| MeetingDocument::new(id, created, language));
                let live = saving.finisher.as_ref().map(|f| f.priority().live());
                let package = Package {
                    claim,
                    document,
                    earlier: None,
                };
                (Some(package), live)
            }
            (Some(saving), Recording::Continued) => {
                let cannot =
                    |why: String| EngineError(format!("could not continue the meeting: {why}"));
                // Its final pass, if one waits or runs, gives the package up;
                // Stop queues the whole meeting again.
                if let Some(finisher) = &saving.finisher
                    && !finisher.take_back(id, TAKE_BACK_DEADLINE)
                {
                    return Err(cannot(
                        "its final pass is still busy; try again in a moment".into(),
                    ));
                }
                let claimed = saving.store.claim(id).map_err(|e| cannot(e.to_string()));
                let read = claimed.and_then(|claim| {
                    let document = claim
                        .read()
                        .map_err(|error| cannot(error.to_string()))?
                        .ok_or_else(|| cannot("it has no saved transcript".into()))?;
                    Ok((claim, document))
                });
                let (claim, mut document) = read.inspect_err(|_| {
                    // Not continued after all: its final pass runs again.
                    self.finish_later(id);
                })?;
                // It records on in the language the person chose for it;
                // one that differs is the whole meeting's from now on, so
                // Stop's final pass transcribes all of it in that language,
                // replacing the corrections made in the old one.
                document.set_language(language);
                let transcript = document.transcript();
                first_voice = Some(next_voice(&transcript));
                inputs.push(Input::Report(Report::Earlier {
                    transcript: Arc::new(transcript),
                    names: document.speaker_names.clone(),
                    name_confidence: document.speaker_name_confidence.clone(),
                    details: document.details(),
                }));
                let live = saving.finisher.as_ref().map(|f| f.priority().live());
                let package = Package {
                    claim,
                    earlier: Some(document.stage.clone()),
                    document,
                };
                (Some(package), live)
            }
            (None, Recording::New) => (None, None),
            (None, Recording::Continued) => {
                return Err(EngineError(
                    "could not continue the meeting: meetings are not being saved".into(),
                ));
            }
        };
        let Engines {
            audio,
            speech,
            speaker,
            terms,
            title,
            location,
            context,
            project,
            made_with,
        } = match (self.engines)(id, language, recording) {
            Ok(engines) => engines,
            Err(error) => {
                if let Some(package) = package {
                    self.release(package);
                }
                return Err(error);
            }
        };
        let initial_details =
            (recording == Recording::New).then(|| MeetingDetails::new(&title, &location, &context));
        if let Some(details) = &initial_details {
            inputs.push(Input::Report(Report::Details(details.clone())));
        }
        if let (Some(package), Some(saving)) = (&mut package, &self.saving) {
            let before = package.document.clone();
            let document = &mut package.document;
            if !terms.is_empty() {
                document.terms = terms;
            }
            if made_with.is_some() {
                document.engines = made_with;
            }
            if let Some(details) = &initial_details {
                document.set_details(details);
                document.project = project;
            }
            document.stage = Stage::Recording;
            let now = Timestamp::from_system(saving.clock.wall());
            if *document != before
                && let Err(error) = package.claim.save(&mut package.document, now)
            {
                // Saved again at Stop; only a crash before then loses them.
                eprintln!("attune-session: the meeting's setup was not saved yet: {error}");
            }
        }
        // Every worker's queue gets every track's packets and keeps those
        // it hears.
        let tracks = match speech {
            Recognizers::Call { .. } => 2,
            Recognizers::Microphone(_) | Recognizers::System(_) => 1,
        };
        let queue = WORKER_QUEUE * tracks;
        let mut packets = Vec::new();
        let mut workers = Vec::new();
        let mut names = Vec::new();
        let mut start = |worker: Worker, engine: Box<dyn WorkerEngine>| {
            let (sender, receiver) = mpsc::sync_channel(queue);
            packets.push(sender);
            names.push(worker);
            workers.push(spawn_worker(
                worker,
                engine,
                receiver,
                (id, self.inbox.clone()),
            )?);
            Ok::<(), EngineError>(())
        };
        // The tracks decide whose voices the speaker engine tells apart,
        // from the first word.
        let speaker = match speech {
            Recognizers::Microphone(speech) => {
                start(
                    Worker::Speech,
                    Box::new(SpeechWorker::new(speech, AudioKind::Microphone)),
                )?;
                SpeakerWorker::room(speaker)
            }
            Recognizers::System(speech) => {
                start(
                    Worker::Speech,
                    Box::new(SpeechWorker::new(speech, AudioKind::System)),
                )?;
                SpeakerWorker::system_audio(speaker)
            }
            Recognizers::Call { microphone, system } => {
                start(
                    Worker::Speech,
                    Box::new(SpeechWorker::new(microphone, AudioKind::Microphone)),
                )?;
                start(
                    Worker::SystemSpeech,
                    Box::new(SpeechWorker::new(system, AudioKind::System)),
                )?;
                SpeakerWorker::call(speaker)
            }
        };
        start(
            Worker::Speaker,
            Box::new(speaker.numbered_from(first_voice.unwrap_or(0))),
        )?;
        inputs.push(Input::Report(Report::Workers(names)));
        Ok((
            Meeting {
                id,
                audio,
                sink: Some(PacketSink::new(packets)),
                workers,
                package,
                captured: false,
                _live: live,
            },
            inputs,
        ))
    }
}

/// The first speaker ID after every voice of a saved transcript (but
/// "You"): a continued meeting's new voices start there.
fn next_voice(transcript: &LedgerState) -> u32 {
    let segments = transcript.segments.iter().map(|s| s.speaker);
    let turns = transcript.turns.iter().filter_map(|t| t.speaker);
    let remaps = transcript.remaps.iter().flat_map(|r| [r.from, r.into]);
    segments
        .chain(turns)
        .chain(remaps)
        .filter(|s| *s != SpeakerId::YOU)
        .map(|s| s.0.saturating_add(1))
        .max()
        .unwrap_or(0)
}

/// Removes the package of a new meeting that recorded nothing: it holds
/// only the session's own first document (and perhaps an empty recording).
fn discard(claim: Claim) {
    // Nothing of the person's is in it; a folder left behind is recovered
    // as a meeting with a missing recording.
    std::fs::remove_dir_all(claim.folder()).ok();
}

/// What a worker does with its engine.
trait WorkerEngine: Send + 'static {
    fn prepare(&mut self) -> Result<(), EngineError>;
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<Input>, EngineError>;
    fn flush(&mut self) -> Result<Vec<Input>, EngineError>;
}

/// A recognizer of one track.
struct SpeechWorker {
    recognizer: Box<dyn SpeechRecognizer>,
    track: AudioKind,
}

impl SpeechWorker {
    fn new(recognizer: Box<dyn SpeechRecognizer>, track: AudioKind) -> Self {
        SpeechWorker { recognizer, track }
    }

    fn decided(&self, events: Vec<crate::engine::SpeechEvent>) -> Vec<Input> {
        events
            .into_iter()
            .map(|event| Input::Engine(self.track, EngineEvent::Speech(event)))
            .collect()
    }
}

impl WorkerEngine for SpeechWorker {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.recognizer.prepare()
    }
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<Input>, EngineError> {
        // The microphone's recognizer takes a mixed stream too.
        let hears = match packet.kind {
            AudioKind::System => self.track == AudioKind::System,
            AudioKind::Microphone | AudioKind::Mixed => self.track != AudioKind::System,
        };
        if !hears {
            return Ok(Vec::new());
        }
        let events = self.recognizer.feed(packet)?;
        Ok(self.decided(events))
    }
    fn flush(&mut self) -> Result<Vec<Input>, EngineError> {
        let events = self.recognizer.flush()?;
        Ok(self.decided(events))
    }
}

/// How often the session gets the tracks' levels and the "You" segment.
const LEVELS_EVERY: Duration = Duration::from_millis(100);

/// The speaker worker: it hears every track and decides whose voices the
/// one speaker engine separates, as the quality check recommends (the speaker
/// model with the `Stable` labels; ADR 0006). What the person chose to record
/// decides which, from the first word:
///
/// - **A room** ([`SpeakerWorker::room`]: the microphone only): the speaker
///   engine separates the voices on the microphone.
/// - **A call** ([`SpeakerWorker::call`]: the microphone and the system
///   audio as two tracks): the microphone is one person, [`SpeakerId::YOU`],
///   and the speaker engine separates the people on the system audio.
/// - **The system audio alone** ([`SpeakerWorker::system_audio`]: no
///   microphone): the speaker engine separates every voice on it, and
///   nobody is "You".
///
/// It also measures both tracks' levels for the session's echo check. The
/// quality check runs it outside a session (`attune-quality listen`).
pub struct SpeakerWorker {
    diarizer: Box<dyn Diarizer>,
    /// The track the diarizer hears: the microphone in a room, the system
    /// audio on a call or alone.
    separates: AudioKind,
    /// The microphone is "You": on a call.
    you: bool,
    levels: LevelMeter,
    levels_sent: crate::time::StreamTime,
    /// Where the microphone audio heard so far starts and ends.
    microphone_start: Option<crate::time::StreamTime>,
    microphone_end: crate::time::StreamTime,
    /// Added to every voice the diarizer names, so a continued meeting's
    /// new voices are not its saved ones.
    first_voice: u32,
}

impl SpeakerWorker {
    /// A meeting in a room: the diarizer hears the microphone.
    pub fn room(diarizer: Box<dyn Diarizer>) -> Self {
        SpeakerWorker::new(diarizer, AudioKind::Microphone, false)
    }

    /// A call: "You" on the microphone, the diarizer on the system audio.
    pub fn call(diarizer: Box<dyn Diarizer>) -> Self {
        SpeakerWorker::new(diarizer, AudioKind::System, true)
    }

    /// The system audio recorded without a microphone: the diarizer hears
    /// it, and nobody is "You".
    pub fn system_audio(diarizer: Box<dyn Diarizer>) -> Self {
        SpeakerWorker::new(diarizer, AudioKind::System, false)
    }

    fn new(diarizer: Box<dyn Diarizer>, separates: AudioKind, you: bool) -> Self {
        SpeakerWorker {
            diarizer,
            separates,
            you,
            levels: LevelMeter::default(),
            levels_sent: crate::time::StreamTime::ZERO,
            microphone_start: None,
            microphone_end: crate::time::StreamTime::ZERO,
            first_voice: 0,
        }
    }

    /// Numbers the voices the diarizer names from `first` on (0 by
    /// default): a continued meeting's new voices come after its saved
    /// ones, so each capture has its own speakers.
    pub fn numbered_from(mut self, first: u32) -> Self {
        self.first_voice = first;
        self
    }

    fn about(&self, track: AudioKind, events: Vec<SpeakerEvent>) -> Vec<Input> {
        let voice = |speaker: SpeakerId| match speaker {
            SpeakerId::YOU => speaker,
            SpeakerId(n) => SpeakerId(n.saturating_add(self.first_voice)),
        };
        let segments = |list: Vec<SpeakerSegment>| -> Vec<SpeakerSegment> {
            list.into_iter()
                .map(|s| SpeakerSegment {
                    speaker: voice(s.speaker),
                    ..s
                })
                .collect()
        };
        events
            .into_iter()
            .map(|event| match event {
                SpeakerEvent::Segments { closed, open } => SpeakerEvent::Segments {
                    closed: segments(closed),
                    open: segments(open),
                },
                SpeakerEvent::Remap(remap) => SpeakerEvent::Remap(SpeakerRemap {
                    from: voice(remap.from),
                    into: voice(remap.into),
                }),
                SpeakerEvent::History {
                    segments: list,
                    until,
                } => SpeakerEvent::History {
                    segments: segments(list),
                    until,
                },
            })
            .map(|event| Input::Engine(track, EngineEvent::Speaker(event)))
            .collect()
    }

    /// On a call, "You" on the microphone from its start to the audio
    /// heard: open while the meeting records, closed at its end.
    fn you(&self, open: bool) -> Option<Input> {
        if !self.you {
            return None;
        }
        // From this capture's first microphone audio: a continued
        // meeting's saved speakers stay theirs.
        let segment = vec![SpeakerSegment {
            speaker: SpeakerId::YOU,
            start: self
                .microphone_start
                .unwrap_or(crate::time::StreamTime::ZERO),
            end: self.microphone_end,
        }];
        let event = if open {
            SpeakerEvent::Segments {
                closed: Vec::new(),
                open: segment,
            }
        } else {
            SpeakerEvent::Segments {
                closed: segment,
                open: Vec::new(),
            }
        };
        Some(Input::Engine(
            AudioKind::Microphone,
            EngineEvent::Speaker(event),
        ))
    }
}

impl SpeakerWorker {
    /// Loads and warms the speaker model.
    pub fn prepare(&mut self) -> Result<(), EngineError> {
        self.diarizer.prepare()
    }

    /// Takes the next packet of either track, in stream order: the
    /// speaker decisions, each about its track, and the levels.
    pub fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<Input>, EngineError> {
        let mut out = Vec::new();
        self.levels.hear(packet);
        // A mixed stream is the microphone's, as its recognizer takes it.
        let track = match packet.kind {
            AudioKind::System => AudioKind::System,
            AudioKind::Microphone | AudioKind::Mixed => {
                self.microphone_start.get_or_insert(packet.start);
                self.microphone_end = self.microphone_end.max(packet.end());
                AudioKind::Microphone
            }
        };
        if track == self.separates {
            let events = self.diarizer.feed(packet)?;
            out.extend(self.about(track, events));
        }
        if packet.end().since(self.levels_sent) >= LEVELS_EVERY {
            self.levels_sent = packet.end();
            let levels = self.levels.take();
            if !levels.is_empty() {
                out.push(Input::Levels(levels));
            }
            out.extend(self.you(true));
        }
        Ok(out)
    }

    /// The audio has ended: the rest of the decisions.
    pub fn flush(&mut self) -> Result<Vec<Input>, EngineError> {
        let events = self.diarizer.flush()?;
        let mut out: Vec<Input> = self.about(self.separates, events);
        let levels = self.levels.take();
        if !levels.is_empty() {
            out.push(Input::Levels(levels));
        }
        out.extend(self.you(false));
        Ok(out)
    }
}

impl WorkerEngine for SpeakerWorker {
    fn prepare(&mut self) -> Result<(), EngineError> {
        SpeakerWorker::prepare(self)
    }
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<Input>, EngineError> {
        SpeakerWorker::feed(self, packet)
    }
    fn flush(&mut self) -> Result<Vec<Input>, EngineError> {
        SpeakerWorker::flush(self)
    }
}

fn spawn_worker(
    worker: Worker,
    mut engine: Box<dyn WorkerEngine>,
    packets: Receiver<AudioPacket>,
    (meeting, inbox): (MeetingId, Sender<Inbox>),
) -> Result<JoinHandle<()>, EngineError> {
    let name = match worker {
        Worker::Speech => "attune-speech",
        Worker::SystemSpeech => "attune-system-speech",
        Worker::Speaker => "attune-speaker",
    };
    let send = move |input: Input| inbox.send(Inbox::Worker { meeting, input }).is_ok();
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let fail =
                |error: EngineError| Input::Report(Report::Failed(format!("{name}: {error}")));
            if let Err(error) = engine.prepare() {
                send(fail(error));
                return;
            }
            if !send(Input::Report(Report::Ready(worker))) {
                return;
            }
            // Packets until capture stops and the session drops its sink.
            for packet in packets {
                match engine.feed(&packet) {
                    Ok(inputs) => {
                        for input in inputs {
                            send(input);
                        }
                    }
                    Err(error) => {
                        send(fail(error));
                        return;
                    }
                }
            }
            match engine.flush() {
                Ok(inputs) => {
                    for input in inputs {
                        send(input);
                    }
                    send(Input::Report(Report::Drained(worker)));
                }
                Err(error) => {
                    send(fail(error));
                }
            }
        })
        .map_err(|error| EngineError(format!("could not start {name}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SystemClock;
    use crate::fake::{FakeAudioSource, Pace, Scripted};
    use crate::session::machine::Phase;
    use crate::session::machine::SessionSnapshot;

    /// Waits for a published snapshot that satisfies `done`, using the
    /// publisher's wake rather than polling.
    fn wait_for(
        handle: &SessionHandle,
        done: impl Fn(&SessionSnapshot) -> bool,
    ) -> Arc<SessionSnapshot> {
        let (woke, wakes) = mpsc::channel();
        handle.publisher().subscribe(move || {
            // The waiting test may have finished; then nobody needs the wake.
            woke.send(()).ok();
        });
        loop {
            let latest = handle.publisher().latest();
            if done(&latest) {
                return latest;
            }
            if wakes.recv_timeout(Duration::from_secs(10)).is_err() {
                panic!(
                    "timed out; last phase {:?}",
                    handle.publisher().latest().phase
                );
            }
        }
    }

    fn fake_engines(script: &str) -> EngineFactory {
        let events = crate::engine::parse_events(script).unwrap();
        Box::new(move |_meeting, _language, _recording| {
            Ok(Engines {
                audio: Box::new(FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))),
                speech: Recognizers::Microphone(Box::new(Scripted::speech(&events))),
                speaker: Box::new(Scripted::speaker(&events)),
                terms: Default::default(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            })
        })
    }

    const SCRIPT: &str = r#"
{"at": 0.2, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 0.0, "end": 2.0}]}}}
{"at": 0.5, "speech": {"partial": [{"text": "hello", "start": 0.1, "end": 0.4}]}}
{"at": 1.0, "speech": {"final": [{"text": "Hello", "start": 0.1, "end": 0.4}, {"text": "there", "start": 0.5, "end": 0.9}]}}
"#;

    #[test]
    fn spawned_session_records_through_fake_engines_and_saves() {
        let handle = spawn(fake_engines(SCRIPT), None).unwrap();
        handle.send(Command::Start).unwrap();
        let live = wait_for(&handle, |s| {
            s.passages.iter().any(|p| p.final_text == "Hello there")
        });
        assert_eq!(live.phase, Phase::Recording);
        handle.send(Command::Stop).unwrap();
        let saved = wait_for(&handle, |s| s.phase == Phase::Saved);
        assert_eq!(saved.passages.len(), 1);
        assert_eq!(saved.passages[0].text(), "Hello there");
    }

    #[test]
    fn spawned_session_fails_when_an_engine_cannot_prepare() {
        let handle = spawn(
            Box::new(|_meeting, _language, _recording| {
                Ok(Engines {
                    audio: Box::new(FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))),
                    speech: Recognizers::Microphone(Box::new(
                        Scripted::speech(&[]).failing_prepare("no model"),
                    )),
                    speaker: Box::new(Scripted::speaker(&[])),
                    terms: Default::default(),
                    title: String::new(),
                    location: String::new(),
                    context: String::new(),
                    project: None,
                    made_with: None,
                })
            }),
            None,
        )
        .unwrap();
        handle.send(Command::Start).unwrap();
        let failed = wait_for(&handle, |s| matches!(s.phase, Phase::Failed(_)));
        assert_eq!(
            failed.phase,
            Phase::Failed("attune-speech: no model".into())
        );
    }

    #[test]
    fn spawned_session_makes_engines_for_the_meeting_it_publishes() {
        let (made, made_for) = mpsc::channel();
        let mut engines = fake_engines(SCRIPT);
        let handle = spawn(
            Box::new(move |meeting, language, recording| {
                made.send(meeting).ok();
                engines(meeting, language, recording)
            }),
            None,
        )
        .unwrap();
        handle.send(Command::Start).unwrap();
        let recording = wait_for(&handle, |s| s.phase == Phase::Recording);
        assert_eq!(
            Some(made_for.recv_timeout(Duration::from_secs(10)).unwrap()),
            recording.meeting
        );
    }

    /// An engine whose `prepare` waits until the test lets it go, and which
    /// says when it was prepared and when it flushed.
    struct Gated {
        gate: Receiver<()>,
        prepared: Sender<()>,
        flushed: Sender<()>,
    }

    impl Gated {
        fn prepare(&mut self) -> Result<(), EngineError> {
            // A dropped gate (the test ended) lets it go too.
            self.gate.recv().ok();
            self.prepared.send(()).ok();
            Ok(())
        }
        fn flush(&mut self) {
            self.flushed.send(()).ok();
        }
    }

    impl Diarizer for Gated {
        fn prepare(&mut self) -> Result<(), EngineError> {
            Gated::prepare(self)
        }
        fn feed(
            &mut self,
            _: &AudioPacket,
        ) -> Result<Vec<crate::engine::SpeakerEvent>, EngineError> {
            Ok(Vec::new())
        }
        fn flush(&mut self) -> Result<Vec<crate::engine::SpeakerEvent>, EngineError> {
            Gated::flush(self);
            Ok(Vec::new())
        }
    }

    impl SpeechRecognizer for Gated {
        fn prepare(&mut self) -> Result<(), EngineError> {
            Gated::prepare(self)
        }
        fn feed(
            &mut self,
            _: &AudioPacket,
        ) -> Result<Vec<crate::engine::SpeechEvent>, EngineError> {
            Ok(Vec::new())
        }
        fn flush(&mut self) -> Result<Vec<crate::engine::SpeechEvent>, EngineError> {
            Gated::flush(self);
            Ok(Vec::new())
        }
    }

    /// A gated engine and the test's ends of its channels.
    fn gated() -> (Gated, Sender<()>, Receiver<()>, Receiver<()>) {
        let (open, gate) = mpsc::channel();
        let (prepared, was_prepared) = mpsc::channel();
        let (flushed, was_flushed) = mpsc::channel();
        (
            Gated {
                gate,
                prepared,
                flushed,
            },
            open,
            was_prepared,
            was_flushed,
        )
    }

    #[test]
    fn spawned_session_ignores_a_worker_of_an_earlier_meeting() {
        // Meeting 1 fails while its speaker engine is still preparing. The
        // person starts meeting 2 at once; meeting 1's speaker then reports
        // Ready late. That report is not meeting 2's speaker, so meeting 2
        // must not start recording on it.
        let (old_speaker, release_old, _, old_flushed) = gated();
        let (new_speech, release_new_speech, new_speech_prepared, _) = gated();
        let (new_speaker, _keep_new_speaker_waiting, _, _) = gated();
        let mut meetings = vec![
            Engines {
                audio: Box::new(FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))),
                speech: Recognizers::Microphone(Box::new(new_speech)),
                speaker: Box::new(new_speaker),
                terms: Default::default(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            },
            Engines {
                audio: Box::new(FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))),
                speech: Recognizers::Microphone(Box::new(
                    Scripted::speech(&[]).failing_prepare("no model"),
                )),
                speaker: Box::new(old_speaker),
                terms: Default::default(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            },
        ];
        let handle = spawn(
            Box::new(move |_meeting, _language, _recording| {
                meetings
                    .pop()
                    .ok_or_else(|| EngineError("no more meetings".into()))
            }),
            None,
        )
        .unwrap();
        let (recorded, recorded_phases) = mpsc::channel();
        let publisher = handle.publisher().clone();
        handle.publisher().subscribe(move || {
            let latest = publisher.latest();
            // The test stops reading once Stopping is recorded.
            recorded.send((latest.meeting, latest.phase.clone())).ok();
        });

        handle.send(Command::Start).unwrap();
        let first = wait_for(&handle, |s| matches!(s.phase, Phase::Failed(_))).meeting;
        handle.send(Command::Start).unwrap();
        let second = wait_for(&handle, |s| {
            s.meeting != first && s.phase == Phase::Preparing
        })
        .meeting;

        // Meeting 2's speech engine is ready; then meeting 1's speaker
        // reports Ready, and flushes because its audio is gone.
        release_new_speech.send(()).unwrap();
        new_speech_prepared
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        release_old.send(()).unwrap();
        old_flushed.recv_timeout(Duration::from_secs(10)).unwrap();

        // Every report above is in the inbox before this command.
        handle.send(Command::Stop).unwrap();
        let mut second_phases = Vec::new();
        while second_phases.last() != Some(&Phase::Stopping) {
            let (meeting, phase) = recorded_phases
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| {
                    panic!(
                        "timed out waiting for meeting 2 to record Stopping; saw {second_phases:?}"
                    )
                });
            if meeting == second {
                second_phases.push(phase);
            }
        }
        assert_eq!(
            second_phases,
            [Phase::Preparing, Phase::Stopping],
            "meeting 2 never recorded: its own speaker engine never became ready"
        );
    }

    /// A diarizer that logs what it hears and marks each flush.
    struct Logged(Arc<std::sync::Mutex<Vec<String>>>);

    impl Diarizer for Logged {
        fn prepare(&mut self) -> Result<(), EngineError> {
            Ok(())
        }
        fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeakerEvent>, EngineError> {
            let ms = packet.start.as_micros() / 1_000;
            self.0
                .lock()
                .unwrap()
                .push(format!("{:?} {ms}", packet.kind));
            Ok(Vec::new())
        }
        fn flush(&mut self) -> Result<Vec<SpeakerEvent>, EngineError> {
            self.0.lock().unwrap().push("flush".into());
            Ok(vec![SpeakerEvent::Segments {
                closed: Vec::new(),
                open: Vec::new(),
            }])
        }
    }

    fn track(kind: AudioKind, ms: u64, amplitude: f32) -> AudioPacket {
        AudioPacket {
            kind,
            start: crate::time::StreamTime::from_millis(ms),
            sample_rate: 16_000,
            samples: Arc::from(vec![amplitude; 160]),
        }
    }

    /// Feeds both tracks, 10 ms at a time, from `from` to `to` ms, the
    /// system audio at `system(ms)`.
    fn hear(
        worker: &mut SpeakerWorker,
        from: u64,
        to: u64,
        system: impl Fn(u64) -> f32,
    ) -> Vec<Input> {
        let mut out = Vec::new();
        for ms in (from..to).step_by(10) {
            out.extend(
                worker
                    .feed(&track(AudioKind::Microphone, ms, 0.01))
                    .unwrap(),
            );
            out.extend(
                worker
                    .feed(&track(AudioKind::System, ms, system(ms)))
                    .unwrap(),
            );
        }
        out
    }

    fn you_segments(inputs: &[Input]) -> Vec<(u64, u64, bool)> {
        inputs
            .iter()
            .filter_map(|input| match input {
                Input::Engine(
                    AudioKind::Microphone,
                    EngineEvent::Speaker(SpeakerEvent::Segments { closed, open }),
                ) => closed
                    .iter()
                    .map(|s| (s, false))
                    .chain(open.iter().map(|s| (s, true)))
                    .find(|(s, _)| s.speaker == SpeakerId::YOU)
                    .map(|(s, open)| {
                        (s.start.as_micros() / 1_000, s.end.as_micros() / 1_000, open)
                    }),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn speaker_worker_in_a_room_separates_the_microphone() {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut worker = SpeakerWorker::room(Box::new(Logged(log.clone())));
        let out = hear(&mut worker, 0, 5_000, |_| 0.0);
        let out: Vec<Input> = out.into_iter().chain(worker.flush().unwrap()).collect();
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 501, "every microphone packet, then the flush");
        assert!(log[..500].iter().all(|l| l.starts_with("Microphone")));
        assert!(you_segments(&out).is_empty(), "nobody is You in a room");
        assert!(
            out.iter().any(|i| matches!(i, Input::Levels(_))),
            "the session gets the levels"
        );
    }

    #[test]
    fn speaker_worker_on_the_system_audio_alone_separates_it_and_nobody_is_you() {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut worker = SpeakerWorker::system_audio(Box::new(Logged(log.clone())));
        let mut out = Vec::new();
        for ms in (0..3_000).step_by(10) {
            out.extend(worker.feed(&track(AudioKind::System, ms, 0.1)).unwrap());
        }
        out.extend(worker.flush().unwrap());
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 301, "every system packet, then the flush");
        assert!(log[..300].iter().all(|l| l.starts_with("System")));
        assert!(
            you_segments(&out).is_empty(),
            "nobody is You without a microphone"
        );
        assert!(
            out.iter()
                .all(|i| !matches!(i, Input::Engine(AudioKind::Microphone, _))),
            "nothing about a microphone"
        );
        assert!(
            out.iter().any(|i| matches!(i, Input::Levels(_))),
            "the session gets the levels"
        );
    }

    #[test]
    fn speaker_worker_on_a_call_is_you_from_the_first_word() {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut worker = SpeakerWorker::call(Box::new(Logged(log.clone())));
        // Only the person here talks for the first two seconds.
        let talking = |ms: u64| if ms >= 2_000 { 0.1 } else { 0.0 };
        let mut out = hear(&mut worker, 0, 3_000, talking);
        out.extend(worker.flush().unwrap());
        let log = log.lock().unwrap();
        assert_eq!(
            log.len(),
            301,
            "every system packet from the start, then the flush"
        );
        assert_eq!(log[0], "System 0");
        assert!(log[..300].iter().all(|l| l.starts_with("System")));
        assert_eq!(log.last().unwrap(), "flush");

        let you = you_segments(&out);
        assert_eq!(
            you.first(),
            Some(&(0, 100, true)),
            "You from the first word, before the other side speaks"
        );
        assert_eq!(you.last(), Some(&(0, 3_000, false)));
        let flushed = out.iter().rev().find(|i| {
            matches!(i, Input::Engine(_, EngineEvent::Speaker(SpeakerEvent::Segments { closed, open }))
                if closed.is_empty() && open.is_empty())
        });
        assert!(
            matches!(flushed, Some(Input::Engine(AudioKind::System, _))),
            "the call's speakers are the system track's"
        );
    }

    #[test]
    fn detached_handle_delivers_commands_synchronously() {
        let (handle, commands) = SessionHandle::detached(Publisher::new());
        for i in 0..100 {
            handle.send(Command::Stop).unwrap();
            assert!(
                matches!(commands.try_recv(), Ok(Command::Stop)),
                "command missing immediately after send on iteration {i}"
            );
        }
        drop(commands);
        assert_eq!(handle.send(Command::Stop), Err(SessionGone));
    }
}
