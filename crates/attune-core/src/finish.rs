//! The final pass, on its own thread: after a meeting is saved, diarize and
//! transcribe its saved audio again with the offline models and promote that
//! transcript over the live one.
//!
//! It never holds up a meeting. The session saves the live transcript and
//! is done; the finisher then works through its queue in the background,
//! and yields to live work as Hex's engine makes background work yield to
//! dictation (`Command::Background` in `src/transcription/engine.rs`,
//! anomalyco/hex@e8cbeb9): before each piece of audio it waits while any
//! meeting is preparing, recording or stopping ([`Priority`]). So a final
//! pass delays the next meeting's live engine by at most one piece.
//!
//! The same queue recovers meetings at launch ([`Finisher::recover`]): an
//! interrupted recording (audio on disk, no saved transcript) gets its
//! transcript from its audio, and a final pass cut short by quitting runs
//! again.
//!
//! Continue takes a meeting back from the queue ([`Finisher::take_back`]):
//! its pass, queued or under way, stops before its next piece of work
//! without saving, and the finisher lets go of the package; Stop queues
//! the whole meeting again.
//!
//! It publishes the meeting it is working on and how much of its recording
//! is transcribed ([`Progress`]), which a saved meeting shows in place of
//! plain "Transcribing" ("Transcribing · 42%").

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::clock::Clock;
use crate::date::Timestamp;
use crate::engine::{EngineError, EngineEvent, SpeakerEvent};
use crate::language::Language;
use crate::ledger::{LedgerState, TranscriptLedger};
use crate::publish::{Publisher, Snapshot};
use crate::store::{Claim, MeetingDocument, MeetingStore, Stage, StoreError};
use crate::terms::Terms;
use crate::transcript::{MeetingId, SpeakerSegment, Word};

/// Transcribes a saved recording offline: `FinalPass` in `attune-asr`
/// (by default Parakeet v3 for English, Whisper for Danish), a fake in
/// tests.
pub trait FinalTranscriber: Send {
    /// Every word in the WAV at `audio`, spoken in `language`, with stream
    /// times from its start, recognized by the model `engine` names (the
    /// meeting's [`crate::store::MeetingEngines::final_speech`]; `None` for a meeting
    /// that names none, which gets the language's Automatic model) with the
    /// meeting's `terms` (biased toward them where the model can be, and
    /// spelled as they are).
    /// Call `proceed` before each piece of work (loading the model, each
    /// stretch of audio) with the share of the recording transcribed so
    /// far, 0 to 1, which the window shows: it waits while live work has
    /// priority, and returns `false` when the work must stop because the
    /// app is quitting.
    fn transcribe(
        &mut self,
        audio: &Path,
        language: Language,
        engine: Option<&str>,
        terms: &Terms,
        proceed: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<Word>, EngineError>;

    /// Nothing more is queued: free what a run keeps (the model), so it is
    /// not held between meetings or at quit.
    fn idle(&mut self) {}
}

/// Says who spoke when in a saved recording, offline: the speaker engine
/// in `attune-diar`, a fake in tests. The final pass diarizes the whole
/// recording again.
pub trait FinalDiarizer: Send {
    /// Who spoke when in the WAV at `audio`, in the meeting's speaker IDs,
    /// by the speaker model `engine` names (the meeting's
    /// [`crate::store::MeetingEngines::final_speakers`]; `None` for the Automatic one).
    /// `live` is the speech the meeting already labelled (empty for a
    /// recording a crash interrupted), so a voice keeps the ID, and the
    /// name, it had live. Its speakers
    /// are the speaker engine's own, before the meeting's remaps: the
    /// final pass resolves the result through them again, so two voices the
    /// person merged stay one even when this run tells them apart. An empty
    /// result keeps the live speakers. `proceed` is the transcriber's.
    fn diarize(
        &mut self,
        audio: &Path,
        engine: Option<&str>,
        live: &[SpeakerSegment],
        proceed: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<SpeakerSegment>, EngineError>;
}

/// What the final pass runs over a saved recording: the words, and
/// optionally the speakers. Without a diarizer the live speakers stay.
pub struct FinalPass {
    pub words: Box<dyn FinalTranscriber>,
    pub speakers: Option<Box<dyn FinalDiarizer>>,
}

/// The final pass under way, as the window shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub revision: u64,
    /// The meeting being finished, and the share of its recording
    /// transcribed, 0 to 100, once the transcriber has said (it says
    /// nothing while the speakers are found).
    pub working: Option<(MeetingId, Option<u8>)>,
}

impl Snapshot for Progress {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.working == other.working
    }
}

/// Whether live work (a meeting preparing, recording or stopping) is under
/// way; background work waits for it to end. Cloning shares it.
#[derive(Clone, Default)]
pub struct Priority {
    shared: Arc<(Mutex<usize>, Condvar)>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Priority {
    pub fn new() -> Self {
        Self::default()
    }

    /// Live work has priority until the returned guard is dropped.
    pub fn live(&self) -> LiveWork {
        *lock(&self.shared.0) += 1;
        LiveWork {
            priority: self.clone(),
        }
    }

    pub fn is_live(&self) -> bool {
        *lock(&self.shared.0) > 0
    }

    /// Waits until no live work holds priority or `halt` says to stop
    /// (checked whenever the priority changes or [`Priority::wake`] is
    /// called).
    fn wait_until_idle(&self, halt: &dyn Fn() -> bool) {
        let (count, changed) = &*self.shared;
        let mut live = lock(count);
        while *live > 0 && !halt() {
            live = changed.wait(live).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn wake(&self) {
        self.shared.1.notify_all();
    }
}

/// Holds live priority while it lives ([`Priority::live`]).
pub struct LiveWork {
    priority: Priority,
}

impl Drop for LiveWork {
    fn drop(&mut self) {
        let (count, changed) = &*self.priority.shared;
        let mut live = lock(count);
        *live = live.saturating_sub(1);
        changed.notify_all();
    }
}

/// What a finished final pass hands back: the promoted transcript, or why
/// there is none.
pub type Outcome = Result<LedgerState, String>;

/// Called once with a queued meeting's outcome, on the finisher's thread.
pub type Done = Box<dyn FnOnce(Outcome) + Send>;

type Saved = Arc<dyn Fn(MeetingId) + Send + Sync>;

enum Job {
    /// Finish `id`, unless it was taken back after this was queued (its
    /// turn moved on); `again`, a finished meeting too, in another language.
    Finish {
        id: MeetingId,
        turn: u64,
        again: Option<Again>,
        done: Option<Done>,
    },
    Shutdown,
}

/// Transcribe Again: the language a meeting is transcribed in from now on,
/// and the final speech model its final pass runs (the
/// [`crate::store::MeetingEngines::final_speech`] the app chose for that
/// language; `None` is its Automatic one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Again {
    pub language: Language,
    pub final_speech: Option<String>,
}

/// Which meetings Continue took back, shared by the handles and the thread.
#[derive(Default)]
struct Handoff {
    /// Each meeting's turn, moved on each time it is taken back; a meeting
    /// never taken back is at 0.
    turns: HashMap<MeetingId, u64>,
    /// The meeting whose package the thread holds now.
    working: Option<MeetingId>,
}

type Handoffs = Arc<(Mutex<Handoff>, Condvar)>;

fn turn_of(handoff: &Handoffs, id: MeetingId) -> u64 {
    lock(&handoff.0).turns.get(&id).copied().unwrap_or(0)
}

/// The `attune-finisher` thread. Cloning shares it; dropping the last handle
/// stops it after the piece it is working on, leaving that meeting to the
/// next launch's [`recover`](Finisher::recover).
#[derive(Clone)]
pub struct Finisher {
    shared: Arc<Shared>,
}

struct Shared {
    jobs: Sender<Job>,
    handoff: Handoffs,
    priority: Priority,
    progress: Publisher<Progress>,
    stop: Arc<AtomicBool>,
    store: MeetingStore,
    saved: Arc<Mutex<Vec<Saved>>>,
    finished: Mutex<Receiver<()>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// How long dropping the finisher waits for its thread to free its model
/// (the speech engine's `SHUTDOWN_DEADLINE`).
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(10);

impl Shared {
    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.priority.wake();
        // The thread may have ended already; then there is nothing to stop.
        self.jobs.send(Job::Shutdown).ok();
        if let Err(RecvTimeoutError::Disconnected) =
            lock(&self.finished).recv_timeout(SHUTDOWN_DEADLINE)
            && let Some(thread) = lock(&self.thread).take()
        {
            // A panicked thread has nothing left to free.
            drop(thread.join());
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Finisher {
    /// Starts the finisher for `store`'s meetings. Nothing loads until the
    /// first meeting is queued.
    pub fn spawn(
        store: MeetingStore,
        pass: FinalPass,
        clock: Arc<dyn Clock>,
    ) -> std::io::Result<Self> {
        let (jobs, queue) = mpsc::channel();
        let priority = Priority::new();
        let stop = Arc::new(AtomicBool::new(false));
        let saved: Arc<Mutex<Vec<Saved>>> = Arc::default();
        let (done, finished) = mpsc::channel::<()>();
        let progress = Publisher::new();
        let handoff = Handoffs::default();
        let mut worker = Worker {
            handoff: handoff.clone(),
            store: store.clone(),
            transcriber: pass.words,
            diarizer: pass.speakers,
            clock,
            priority: priority.clone(),
            stop: stop.clone(),
            saved: saved.clone(),
            progress: progress.clone(),
        };
        let thread = thread::Builder::new()
            .name("attune-finisher".into())
            .spawn(move || {
                worker.run(&queue);
                // The transcriber (and its model) goes first; then `done`
                // tells the last handle.
                drop(worker);
                drop(done);
            })?;
        Ok(Finisher {
            shared: Arc::new(Shared {
                jobs,
                handoff,
                priority,
                progress,
                stop,
                store,
                saved,
                finished: Mutex::new(finished),
                thread: Mutex::new(Some(thread)),
            }),
        })
    }

    /// Stops the thread after the piece it is working on and waits (up to
    /// ten seconds) until it has freed its model, whoever else holds a
    /// handle: the app calls it before it exits, since ggml's Metal device
    /// aborts at exit while a model is loaded (see `attune_asr::SpeechEngine`).
    /// A meeting cut short is left for the next launch's
    /// [`recover`](Self::recover).
    pub fn stop(&self) {
        self.shared.stop();
    }

    /// What the session holds while a meeting is live, so the final pass yields.
    pub fn priority(&self) -> &Priority {
        &self.shared.priority
    }

    /// The meeting being finished and how far it has come.
    pub fn progress(&self) -> &Publisher<Progress> {
        &self.shared.progress
    }

    /// Queues `id`'s final pass; `done` hears its outcome. A meeting already
    /// final (or whose final pass failed) is left as it is: running it again
    /// is not retried on its own.
    pub fn finish(&self, id: MeetingId, done: impl FnOnce(Outcome) + Send + 'static) {
        // A stopped finisher drops the job; the next launch recovers it.
        self.shared
            .jobs
            .send(Job::Finish {
                id,
                turn: turn_of(&self.shared.handoff, id),
                again: None,
                done: Some(Box::new(done)),
            })
            .ok();
    }

    /// Transcribe Again: queues `id`'s final pass over its whole recording
    /// in `again`'s language with its final speech model, also for a
    /// meeting already final or whose pass failed. The package takes the
    /// language and the model first, and its transcript stays as it is until
    /// the pass replaces it, so a quit before then leaves it to
    /// [`recover`](Self::recover), which finishes it in the new language.
    /// A meeting being recorded is refused (its package is in use): `done`
    /// hears why.
    pub fn transcribe_again(
        &self,
        id: MeetingId,
        again: Again,
        done: impl FnOnce(Outcome) + Send + 'static,
    ) {
        self.shared
            .jobs
            .send(Job::Finish {
                id,
                turn: turn_of(&self.shared.handoff, id),
                again: Some(again),
                done: Some(Box::new(done)),
            })
            .ok();
    }

    /// Continue: gives up `id`'s final pass, queued or under way, so the
    /// session can claim its package. A pass under way stops before its
    /// next piece of work without saving; its `done` hears it was taken
    /// back. Waits up to `deadline` for the thread to let go of the
    /// package, and says whether it has. The meeting is queued again only
    /// by another [`finish`](Self::finish), as Stop does.
    pub fn take_back(&self, id: MeetingId, deadline: Duration) -> bool {
        let (handoff, changed) = &*self.shared.handoff;
        let mut handoff = lock(handoff);
        *handoff.turns.entry(id).or_insert(0) += 1;
        // A pass waiting for live work to end hears it at once.
        self.shared.priority.wake();
        let (handoff, _) = changed
            .wait_timeout_while(handoff, deadline, |h| h.working == Some(id))
            .unwrap_or_else(|e| e.into_inner());
        handoff.working != Some(id)
    }

    /// Queues every meeting nobody holds whose final pass is still to run
    /// ([`MeetingStore::unfinished`]): call once at launch. Returns them.
    pub fn recover(&self) -> Vec<MeetingId> {
        let unfinished = self.shared.store.unfinished();
        for id in &unfinished {
            self.shared
                .jobs
                .send(Job::Finish {
                    id: *id,
                    turn: turn_of(&self.shared.handoff, *id),
                    again: None,
                    done: None,
                })
                .ok();
        }
        unfinished
    }

    /// Calls `saved` with the meeting's ID after each save the finisher
    /// makes, from its thread: the meeting library refreshes on it.
    pub fn on_saved(&self, saved: impl Fn(MeetingId) + Send + Sync + 'static) {
        lock(&self.shared.saved).push(Arc::new(saved));
    }
}

struct Worker {
    handoff: Handoffs,
    store: MeetingStore,
    transcriber: Box<dyn FinalTranscriber>,
    diarizer: Option<Box<dyn FinalDiarizer>>,
    clock: Arc<dyn Clock>,
    priority: Priority,
    stop: Arc<AtomicBool>,
    saved: Arc<Mutex<Vec<Saved>>>,
    progress: Publisher<Progress>,
}

/// The final pass stopped because the app is quitting; nothing was saved.
const STOPPED: &str = "the final pass stopped before it finished";
/// The final pass stopped because Continue took the meeting back; nothing
/// was saved.
const TAKEN_BACK: &str = "the meeting was continued before its final pass finished";

impl Worker {
    fn run(&mut self, queue: &Receiver<Job>) {
        loop {
            let job = match queue.try_recv() {
                Ok(job) => job,
                Err(mpsc::TryRecvError::Empty) => {
                    self.transcriber.idle();
                    match queue.recv() {
                        Ok(job) => job,
                        Err(_) => return,
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => return,
            };
            let Job::Finish {
                id,
                turn,
                again,
                done,
            } = job
            else {
                return;
            };
            if self.stop.load(Ordering::Acquire) {
                if let Some(done) = done {
                    done(Err(STOPPED.into()));
                }
                return;
            }
            {
                let mut handoff = lock(&self.handoff.0);
                if handoff.turns.get(&id).copied().unwrap_or(0) != turn {
                    drop(handoff);
                    if let Some(done) = done {
                        done(Err(TAKEN_BACK.into()));
                    }
                    continue;
                }
                handoff.working = Some(id);
            }
            let outcome = self.finish(id, turn, again);
            self.progress.publish(Progress::default());
            // The claim has closed: Continue may take the package.
            lock(&self.handoff.0).working = None;
            self.handoff.1.notify_all();
            if let Some(done) = done {
                done(outcome);
            }
        }
    }

    fn now(&self) -> Timestamp {
        Timestamp::from_system(self.clock.wall())
    }

    fn save(&self, claim: &Claim, document: &mut MeetingDocument) -> Result<(), String> {
        claim
            .save(document, self.now())
            .map_err(|error| error.to_string())?;
        let saved: Vec<Saved> = lock(&self.saved).clone();
        for notify in saved {
            notify(claim.id());
        }
        Ok(())
    }

    fn finish(&mut self, id: MeetingId, turn: u64, again: Option<Again>) -> Outcome {
        let claim = self.store.claim(id).map_err(|error| error.to_string())?;
        let mut document = match claim.read().map_err(|error| error.to_string())? {
            Some(document) => document,
            None => interrupted_without_document(&claim)?,
        };
        if let Some(Again {
            language,
            final_speech,
        }) = again
        {
            // Its final pass is to run again, in this language; the
            // corrections made in another are replaced with the rest.
            document.set_language(language);
            document
                .engines
                .get_or_insert_with(Default::default)
                .final_speech = final_speech;
            if matches!(document.stage, Stage::Final | Stage::Failed { .. }) {
                document.stage = Stage::Live;
            }
            self.save(&claim, &mut document)?;
        }
        match document.stage {
            Stage::Final | Stage::Failed { .. } => return Ok(document.transcript()),
            Stage::Recording => {
                document.stage = Stage::Interrupted;
                self.save(&claim, &mut document)?;
            }
            Stage::Interrupted | Stage::Live => {}
        }
        let audio = claim.audio_path();
        if !audio.is_file() {
            return self.fail(&claim, &mut document, "the recording is missing".into());
        }
        let (priority, stop, handoff) = (
            self.priority.clone(),
            self.stop.clone(),
            self.handoff.clone(),
        );
        let halted = move || {
            if stop.load(Ordering::Acquire) {
                Some(STOPPED)
            } else if turn_of(&handoff, id) != turn {
                Some(TAKEN_BACK)
            } else {
                None
            }
        };
        let halt = halted.clone();
        let mut proceed = move || {
            priority.wait_until_idle(&|| halt().is_some());
            halt().is_none()
        };
        if let Some(why) = halted() {
            return Err(why.into());
        }
        if !proceed() {
            return Err(halted().unwrap_or(STOPPED).into());
        }
        let transcript = document.transcript();
        let progress = self.progress.clone();
        progress.publish(Progress {
            working: Some((id, None)),
            ..Progress::default()
        });
        // The engines the meeting recorded, so a choice made since applies
        // from the next meeting.
        let engines = document.engines.clone().unwrap_or_default();
        let speakers = match &mut self.diarizer {
            Some(diarizer) => diarizer.diarize(
                &audio,
                engines.final_speakers.as_deref(),
                &transcript.segments,
                &mut proceed,
            ),
            None => Ok(Vec::new()),
        };
        let result = speakers.and_then(|speakers| {
            let words = self.transcriber.transcribe(
                &audio,
                document.language,
                engines.final_speech.as_deref(),
                &document.terms,
                &mut |share| {
                    // Whole percents: the publisher drops a share that
                    // rounds to the one shown.
                    let percent = (share.clamp(0.0, 1.0) * 100.0) as u8;
                    progress.publish(Progress {
                        working: Some((id, Some(percent))),
                        ..Progress::default()
                    });
                    proceed()
                },
            )?;
            Ok((words, speakers))
        });
        match result {
            Ok((words, speakers)) => {
                let mut ledger = TranscriptLedger::new();
                ledger.load(&transcript);
                if !speakers.is_empty() {
                    // The final speakers replace every live segment.
                    let until = speakers
                        .iter()
                        .chain(&transcript.segments)
                        .map(|s| s.end)
                        .chain(words.iter().map(|w| w.end))
                        .max()
                        .unwrap_or_default();
                    ledger.apply(&EngineEvent::Speaker(SpeakerEvent::History {
                        segments: speakers,
                        until,
                    }));
                }
                ledger.promote(&words);
                // The person's corrections in this language stay.
                document.set_final_transcript(&ledger.state());
                document.stage = Stage::Final;
                self.save(&claim, &mut document)?;
                Ok(document.transcript())
            }
            Err(error) => match halted() {
                Some(why) => Err(why.into()),
                None => self.fail(&claim, &mut document, error.0),
            },
        }
    }

    /// Records that the final pass could not run; the transcript stays.
    fn fail(&self, claim: &Claim, document: &mut MeetingDocument, reason: String) -> Outcome {
        document.stage = Stage::Failed {
            reason: reason.clone(),
        };
        self.save(claim, document)?;
        Err(reason)
    }
}

/// The document for a package that has audio and nothing else (a crash
/// before its first save), dated when its recording was created. Its
/// language was never written; English, the default, is assumed. The
/// session writes the document before capture starts, so only a crash in
/// between leaves such a package.
fn interrupted_without_document(claim: &Claim) -> Result<MeetingDocument, String> {
    let audio = claim.audio_path();
    let metadata = std::fs::metadata(&audio).map_err(|error| {
        StoreError::Io {
            path: audio.clone(),
            error,
        }
        .to_string()
    })?;
    let created = metadata
        .created()
        .or_else(|_| metadata.modified())
        .map(Timestamp::from_system)
        .unwrap_or_default();
    let mut document = MeetingDocument::new(claim.id(), created, Language::default());
    document.stage = Stage::Interrupted;
    Ok(document)
}
