//! The thread that owns the speaker model and runs all of its work, as
//! Hex's `src/transcription/engine.rs` owns its speech model
//! (anomalyco/hex@e8cbeb9): "Commands are handled in order on one thread".
//! `attune_asr::SpeechEngine` copies the same design for speech.
//!
//! - One thread, `attune-speaker-engine`, owns the [`SpeakerModel`] for the
//!   life of the app. Each meeting's [`LiveDiarizer`](crate::LiveDiarizer)
//!   reaches it through a [`SpeakerEngine`] handle.
//! - [`SpeakerEngine::prepare`] loads and warms the model while the meeting
//!   is Preparing, so the first live step after Record does not stall.
//! - A live stream's audio goes in without waiting: the meeting's speaker
//!   worker never blocks on the model, so its packet queue never overflows
//!   while the model runs. Each piece of audio gets one reply, in order.
//! - Offline runs (the final pass) are
//!   background work, as Hex's `Command::Background`: live commands waiting
//!   in the inbox go first. A run in progress is not interrupted, so a live
//!   step can wait one run's length; its audio is queued, never lost.
//! - The model is freed after a stretch with nothing to do and no stream
//!   open, and loaded again on the next request.
//! - Dropping the last handle stops the thread and waits until the model is
//!   freed, as `SpeechEngine` does (Hex's `SHUTDOWN_DEADLINE`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::engine::EngineError;
use attune_core::time::StreamTime;

use crate::model::{SpeakerModel, StreamUpdate, VoiceSpan};
use crate::sortformer::Checkpoint;

/// How long the model stays loaded with nothing to do: the speech engine's
/// `UNLOAD_AFTER`.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(3 * 60);
/// How long dropping the engine waits for its thread to free the model.
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(10);

enum Command {
    Prepare(Sender<Result<(), EngineError>>),
    Begin {
        stream: u64,
        start: StreamTime,
        results: Sender<StreamResult>,
    },
    Feed {
        stream: u64,
        samples: Arc<[f32]>,
    },
    Finish {
        stream: u64,
    },
    Diarize {
        samples: Vec<f32>,
        reply: Sender<Result<Vec<VoiceSpan>, EngineError>>,
    },
    Shutdown,
}

/// One reply to a live stream: one per piece of audio fed, then one when it
/// finishes. A failure ends the stream.
pub(crate) enum StreamResult {
    Fed(StreamUpdate),
    Finished(StreamUpdate),
    Failed(EngineError),
}

/// The speaker engine thread, shared by every meeting. Cloning shares it.
#[derive(Clone)]
pub struct SpeakerEngine {
    shared: Arc<Shared>,
}

struct Shared {
    commands: Sender<Command>,
    loaded: Arc<AtomicBool>,
    next_stream: AtomicU64,
    /// Disconnects when the engine thread has ended and freed the model.
    finished: Mutex<Receiver<()>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Shared {
    fn shut_down(&self) {
        self.commands.send(Command::Shutdown).ok();
        let finished = self.finished.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(RecvTimeoutError::Disconnected) = finished.recv_timeout(SHUTDOWN_DEADLINE)
            && let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            // A panicked engine thread has nothing left to free.
            drop(thread.join());
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.shut_down();
    }
}

fn gone() -> EngineError {
    EngineError("the speaker engine has stopped".into())
}

impl SpeakerEngine {
    /// Starts the `attune-speaker-engine` thread owning `model`. Nothing
    /// loads until [`prepare`](Self::prepare) or the first request; the
    /// model is freed after `unload_after` with nothing to do.
    pub fn spawn(
        model: Box<dyn SpeakerModel>,
        unload_after: Duration,
    ) -> Result<Self, EngineError> {
        let (commands, inbox) = mpsc::channel();
        let loaded = Arc::new(AtomicBool::new(false));
        let (done, finished) = mpsc::channel::<()>();
        let mut worker = Worker {
            model,
            loaded: loaded.clone(),
            unload_after,
            stream: None,
        };
        let thread = thread::Builder::new()
            .name("attune-speaker-engine".into())
            .spawn(move || {
                worker.run(inbox);
                // The model goes first; then `done` tells the last handle.
                drop(worker);
                drop(done);
            })
            .map_err(|e| EngineError(format!("could not start the speaker engine: {e}")))?;
        Ok(SpeakerEngine {
            shared: Arc::new(Shared {
                commands,
                loaded,
                next_stream: AtomicU64::new(1),
                finished: Mutex::new(finished),
                thread: Mutex::new(Some(thread)),
            }),
        })
    }

    fn send(&self, command: Command) -> Result<(), EngineError> {
        self.shared.commands.send(command).map_err(|_| gone())
    }

    /// Loads and warms the model if it is not loaded. Waits for the
    /// commands sent before it.
    pub fn prepare(&self) -> Result<(), EngineError> {
        let (reply, answer) = mpsc::channel();
        self.send(Command::Prepare(reply))?;
        answer.recv().map_err(|_| gone())?
    }

    /// Whether the model is in memory now.
    pub fn is_loaded(&self) -> bool {
        self.shared.loaded.load(Ordering::Acquire)
    }

    /// Stops the engine thread and waits until it freed the model, though
    /// other handles remain: for an app that is quitting. Every handle
    /// fails from then on.
    pub fn shut_down(&self) {
        self.shared.shut_down();
    }

    /// Who spoke when in a whole recording, offline. Background work: live
    /// commands waiting go first. Waits for the answer.
    pub fn diarize(&self, samples: Vec<f32>) -> Result<Vec<VoiceSpan>, EngineError> {
        let (reply, answer) = mpsc::channel();
        self.send(Command::Diarize { samples, reply })?;
        answer.recv().map_err(|_| gone())?
    }

    /// Opens a live stream at stream time `start`. A stream still open is
    /// closed: the engine runs one at a time.
    pub(crate) fn begin(&self, start: StreamTime) -> Result<LiveStream, EngineError> {
        let id = self.shared.next_stream.fetch_add(1, Ordering::Relaxed);
        let (results, replies) = mpsc::channel();
        self.send(Command::Begin {
            stream: id,
            start,
            results,
        })?;
        Ok(LiveStream {
            id,
            engine: self.clone(),
            replies,
            pending: 0,
            finished: false,
        })
    }
}

/// Makes the backend for a speaker model choice.
type MakeModel = dyn Fn(Checkpoint) -> Box<dyn SpeakerModel> + Send + Sync;

/// A speaker engine per speaker model a meeting has asked for, each started
/// on first use and kept for the life of the app, so the live meeting and
/// the final pass can each run the model chosen for them. With one model
/// chosen for both there is one engine, as before there was a choice. Each
/// frees its model after its idle time, so a model nothing uses any more
/// leaves memory. Cloning shares them.
#[derive(Clone)]
pub struct SpeakerEngines {
    make: Arc<MakeModel>,
    unload_after: Duration,
    started: Arc<Mutex<Vec<(Checkpoint, SpeakerEngine)>>>,
}

impl SpeakerEngines {
    /// Engines whose backends `make` builds (`crate::app_model` in the
    /// app), each freeing its model after `unload_after` with nothing to
    /// do. None starts until asked for.
    pub fn new(
        make: impl Fn(Checkpoint) -> Box<dyn SpeakerModel> + Send + Sync + 'static,
        unload_after: Duration,
    ) -> SpeakerEngines {
        SpeakerEngines {
            make: Arc::new(make),
            unload_after,
            started: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The engine running `checkpoint`, started now if it is the first ask.
    pub fn get(&self, checkpoint: Checkpoint) -> Result<SpeakerEngine, EngineError> {
        let mut started = self.started.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, engine)) = started.iter().find(|(c, _)| *c == checkpoint) {
            return Ok(engine.clone());
        }
        let engine = SpeakerEngine::spawn((self.make)(checkpoint), self.unload_after)?;
        started.push((checkpoint, engine.clone()));
        Ok(engine)
    }

    /// Stops every engine and waits until each freed its model: for an app
    /// that is quitting ([`SpeakerEngine::shut_down`]).
    pub fn shut_down(&self) {
        let started = self.started.lock().unwrap_or_else(|e| e.into_inner());
        for (_, engine) in started.iter() {
            engine.shut_down();
        }
    }
}

/// One live stream on the engine. Dropping it unfinished closes it.
pub(crate) struct LiveStream {
    id: u64,
    engine: SpeakerEngine,
    replies: Receiver<StreamResult>,
    /// Pieces of audio fed whose reply has not been taken.
    pending: usize,
    finished: bool,
}

impl LiveStream {
    /// Sends the next audio without waiting.
    pub(crate) fn feed(&mut self, samples: Arc<[f32]>) -> Result<(), EngineError> {
        self.engine.send(Command::Feed {
            stream: self.id,
            samples,
        })?;
        self.pending += 1;
        Ok(())
    }

    /// The replies that have arrived, without waiting.
    pub(crate) fn ready(&mut self) -> Result<Vec<StreamUpdate>, EngineError> {
        let mut updates = Vec::new();
        while self.pending > 0 {
            match self.replies.try_recv() {
                Ok(result) => updates.push(self.take(result)?),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Err(gone()),
            }
        }
        Ok(updates)
    }

    /// Waits for the reply to every piece fed so far.
    pub(crate) fn settle(&mut self) -> Result<Vec<StreamUpdate>, EngineError> {
        let mut updates = Vec::new();
        while self.pending > 0 {
            let result = self.replies.recv().map_err(|_| gone())?;
            updates.push(self.take(result)?);
        }
        Ok(updates)
    }

    fn take(&mut self, result: StreamResult) -> Result<StreamUpdate, EngineError> {
        match result {
            StreamResult::Fed(update) => {
                self.pending -= 1;
                Ok(update)
            }
            StreamResult::Failed(error) => Err(error),
            // Only `finish` asks for it; it never arrives before.
            StreamResult::Finished(_) => Err(EngineError(
                "the speaker engine finished a stream early".into(),
            )),
        }
    }

    /// Ends the stream: waits for every reply, then the last labels.
    pub(crate) fn finish(&mut self) -> Result<Vec<StreamUpdate>, EngineError> {
        let mut updates = self.settle()?;
        self.finished = true;
        self.engine.send(Command::Finish { stream: self.id })?;
        match self.replies.recv().map_err(|_| gone())? {
            StreamResult::Finished(update) => updates.push(update),
            StreamResult::Failed(error) => return Err(error),
            StreamResult::Fed(_) => {
                return Err(EngineError(
                    "the speaker engine answered a stream out of order".into(),
                ));
            }
        }
        Ok(updates)
    }
}

impl Drop for LiveStream {
    fn drop(&mut self) {
        if !self.finished {
            // Nobody waits for the answer; the engine may have stopped.
            self.engine.send(Command::Finish { stream: self.id }).ok();
        }
    }
}

struct Worker {
    model: Box<dyn SpeakerModel>,
    loaded: Arc<AtomicBool>,
    unload_after: Duration,
    /// The open live stream and where its results go.
    stream: Option<(u64, Sender<StreamResult>)>,
}

impl Worker {
    fn run(&mut self, inbox: Receiver<Command>) {
        let mut live: VecDeque<Command> = VecDeque::new();
        let mut background: VecDeque<Command> = VecDeque::new();
        let sort =
            |command: Command, live: &mut VecDeque<Command>, background: &mut VecDeque<Command>| {
                match command {
                    Command::Diarize { .. } => background.push_back(command),
                    command => live.push_back(command),
                }
            };
        loop {
            if live.is_empty() && background.is_empty() {
                match inbox.recv_timeout(self.unload_after) {
                    Ok(command) => sort(command, &mut live, &mut background),
                    Err(RecvTimeoutError::Timeout) => {
                        if self.stream.is_none() {
                            self.unload();
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            // Everything that has arrived, so live work goes before
            // background work sent earlier.
            while let Ok(command) = inbox.try_recv() {
                sort(command, &mut live, &mut background);
            }
            let next = live.pop_front().or_else(|| background.pop_front());
            match next {
                Some(Command::Shutdown) => return,
                Some(command) => self.handle(command),
                None => {}
            }
        }
    }

    fn load(&mut self) -> Result<(), EngineError> {
        if !self.loaded.load(Ordering::Acquire) {
            self.model.prepare()?;
            self.loaded.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn unload(&mut self) {
        if self.loaded.swap(false, Ordering::AcqRel) {
            self.model.unload();
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Prepare(reply) => {
                // The caller may have gone; then nobody needs the answer.
                reply.send(self.load()).ok();
            }
            Command::Begin {
                stream,
                start,
                results,
            } => match self.load().and_then(|()| self.model.begin(start)) {
                Ok(()) => self.stream = Some((stream, results)),
                Err(error) => {
                    self.stream = None;
                    results.send(StreamResult::Failed(error)).ok();
                }
            },
            Command::Feed { stream, samples } => {
                let Some((_, results)) = self.stream.as_ref().filter(|(id, _)| *id == stream)
                else {
                    // Audio for a stream that ended or failed.
                    return;
                };
                let result = match self.model.feed(&samples) {
                    Ok(update) => StreamResult::Fed(update),
                    Err(error) => StreamResult::Failed(error),
                };
                let failed = matches!(result, StreamResult::Failed(_));
                results.send(result).ok();
                if failed {
                    self.stream = None;
                }
            }
            Command::Finish { stream } => {
                if let Some((_, results)) = self.stream.take_if(|(id, _)| *id == stream) {
                    let result = match self.model.finish() {
                        Ok(update) => StreamResult::Finished(update),
                        Err(error) => StreamResult::Failed(error),
                    };
                    results.send(result).ok();
                }
            }
            Command::Diarize { samples, reply } => {
                let result = self.load().and_then(|()| self.model.diarize(&samples));
                reply.send(result).ok();
            }
            // `run` handles it.
            Command::Shutdown => {}
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.unload();
    }
}
