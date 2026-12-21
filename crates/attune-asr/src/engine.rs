//! The thread that owns the loaded speech model and runs all of its
//! inference, as Hex's `src/transcription/engine.rs` does
//! (anomalyco/hex@e8cbeb9).
//!
//! transcribe.cpp's `Stream` borrows its `Session`, so a stream lives inside
//! a function on the thread that owns them. Hex runs each live stream that
//! way (`with_stream` in `src/transcription/gguf_session.rs`): the engine
//! thread takes a stream's input from a channel until it ends. Copied here:
//!
//! - One thread owns the model. A meeting's recognizer reaches it through a
//!   [`SpeechEngine`] handle; the model stays loaded across meetings.
//! - One live model at a time ([`LiveModel`]): by default Parakeet Unified
//!   for English and Nemotron 3.5 for Danish, or the one the person picked
//!   ([`crate::SpeechModel`]). The engine holds one, as Hex's engine holds
//!   its one active model; a meeting with another unloads it and loads its
//!   own while that meeting prepares.
//! - Load and prewarm on [`SpeechEngine::prepare`]: eight seconds of silence
//!   through a stream of the live shape, so the GPU compiles every window
//!   shape before the first word (Hex's `STREAM_PREWARM_SAMPLES`). Skipped
//!   when the model ran within the last minute.
//! - A new native session after every stream, so scheduler scratch sized by
//!   one stream never outlives it.
//! - Metal on macOS with one CPU thread for the decoder (Hex's
//!   `session_options`); the CPU elsewhere. The patched transcribe.cpp keeps
//!   the weights resident on Metal for three minutes after a run.
//! - Unload after a stretch with no work, and reload on the next request.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use attune_core::clock::Clock;
use attune_core::engine::EngineError;
use attune_core::language::Language;
use attune_core::terms::Terms;

use crate::SAMPLE_RATE;
use crate::SpeechModel;
use crate::catalog::{self, Artifact};
use crate::vocabulary::Slot;
use crate::words::Token;

/// How the English model streams: 5.6 s of history, 560 ms chunks and 560 ms
/// of look-ahead (`[70, 7, 7]` in 80 ms encoder frames).
/// Hex streams at transcribe.cpp's default 1,040 ms, which showed first words
/// about 0.9 s later.
pub const CHUNK_MS: i32 = 560;
/// Nemotron's look-ahead in 80 ms encoder frames: 6 gives 560 ms chunks, so
/// first words show about 1.0 s after speech starts, against 1.6 s at
/// 1,120 ms (13), with no more errors (29.9 %
/// against 31.8 % on FLEURS Danish). Hex never sets it, so it streams at
/// transcribe.cpp's default.
pub const NEMOTRON_LOOKAHEAD_FRAMES: i32 = 6;
/// The locales Nemotron's language prompt takes for English and Danish
/// (Hex's `NEMOTRON_3_5_LOCALES`, `src/transcription/artifacts.rs`,
/// anomalyco/hex@e117dbe0).
const NEMOTRON_ENGLISH: &str = "en-US";
const NEMOTRON_DANISH: &str = "da-DK";
/// Whether Nemotron's decoder is held to the language by a forced prefix
/// (`vendor/patches/transcribe.cpp/0002-nemotron-forced-language-prefix.patch`):
/// off. On FLEURS Danish it halves the sentences that slip into Swedish,
/// Norwegian or German words (21 of 930 against 44), but the first words
/// come about 0.27 s later (median; 0.6 s at the 90th percentile), past the
/// 1.5 s the live words must show within, and word errors rise from 29.9 %
/// to 32.3 %. The final pass replaces the live words either way.
pub const NEMOTRON_FORCED_PREFIX: bool = false;

/// A live model for a language, and how it streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveModel {
    pub language: Language,
    pub model: SpeechModel,
    pub artifact: Artifact,
    shape: StreamShape,
    /// Where the recognizer ends its windows (`recognizer.rs`).
    pub(crate) windows: crate::recognizer::Windows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamShape {
    /// Parakeet Unified: buffered chunks with look-ahead.
    Buffered { chunk_ms: i32, right_ms: i32 },
    /// Nemotron: cache-aware chunks, with the language as the encoder's
    /// prompt, and, when `forced_prefix`, as the decoder's forced prefix.
    CacheAware {
        lookahead_frames: i32,
        locale: &'static str,
        forced_prefix: bool,
    },
}

impl LiveModel {
    /// The live model meetings in `language` use unless the person picks
    /// another: Automatic ([`SpeechModel::automatic_live`]).
    pub fn for_language(language: Language) -> LiveModel {
        match language {
            Language::English => LiveModel::parakeet_unified(),
            Language::Danish => LiveModel::nemotron(language),
        }
    }

    /// `model` live in `language`; `None` when it cannot be
    /// ([`SpeechModel::runs_live`]).
    pub fn of(model: SpeechModel, language: Language) -> Option<LiveModel> {
        if !model.runs_live(language) {
            return None;
        }
        match model {
            SpeechModel::ParakeetUnified => Some(LiveModel::parakeet_unified()),
            SpeechModel::Nemotron => Some(LiveModel::nemotron(language)),
            SpeechModel::ParakeetV3 | SpeechModel::Whisper => None,
        }
    }

    fn parakeet_unified() -> LiveModel {
        LiveModel {
            language: Language::English,
            model: SpeechModel::ParakeetUnified,
            artifact: catalog::PARAKEET_UNIFIED_EN,
            shape: StreamShape::Buffered {
                chunk_ms: CHUNK_MS,
                right_ms: CHUNK_MS,
            },
            windows: crate::recognizer::Windows::AT_PAUSES,
        }
    }

    /// Nemotron with `language` as its prompt. Its long windows carry what
    /// it heard across pauses, whatever the language (`docs/danish.md`).
    fn nemotron(language: Language) -> LiveModel {
        LiveModel {
            language,
            model: SpeechModel::Nemotron,
            artifact: catalog::NEMOTRON_3_5,
            shape: StreamShape::CacheAware {
                lookahead_frames: NEMOTRON_LOOKAHEAD_FRAMES,
                locale: match language {
                    Language::English => NEMOTRON_ENGLISH,
                    Language::Danish => NEMOTRON_DANISH,
                },
                forced_prefix: NEMOTRON_FORCED_PREFIX,
            },
            windows: crate::recognizer::Windows::LONG,
        }
    }

    /// Token timings, and the language for Nemotron: a stream fills token
    /// rows only.
    fn run_options(&self) -> transcribe_cpp::RunOptions {
        transcribe_cpp::RunOptions {
            timestamps: transcribe_cpp::TimestampKind::Token,
            language: match self.shape {
                StreamShape::Buffered { .. } => None,
                StreamShape::CacheAware { locale, .. } => Some(locale.to_string()),
            },
            ..Default::default()
        }
    }

    fn stream_options(&self) -> transcribe_cpp::StreamOptions {
        let family = match self.shape {
            StreamShape::Buffered { chunk_ms, right_ms } => {
                transcribe_cpp::StreamExtension::ParakeetBuffered(
                    transcribe_cpp::ParakeetBufferedStreamOptions {
                        left_ms: None,
                        chunk_ms: Some(chunk_ms),
                        right_ms: Some(right_ms),
                    },
                )
            }
            StreamShape::CacheAware {
                lookahead_frames,
                forced_prefix,
                ..
            } => transcribe_cpp::StreamExtension::ParakeetStream(
                transcribe_cpp::ParakeetStreamOptions {
                    att_context_right: Some(lookahead_frames),
                    forced_language_prefix: forced_prefix,
                },
            ),
        };
        transcribe_cpp::StreamOptions {
            family: Some(family),
            ..Default::default()
        }
    }
}
/// 8 s of audio reaches every window shape a stream uses (the left context
/// grows to 5.6 s), so the kernels compile while preparing, not on the first
/// words (Hex's `STREAM_PREWARM_SAMPLES`).
const PREWARM_SAMPLES: usize = 8 * SAMPLE_RATE as usize;
/// A run this recent left the weights resident, so a prewarm would only
/// repeat work (Hex's `RECENT_RUN`).
const RECENT_RUN: Duration = Duration::from_secs(60);
/// How long the model stays loaded with nothing to do, as Hex's default for
/// Labs › Unload model when idle.
pub const UNLOAD_AFTER: Duration = Duration::from_secs(3 * 60);
/// How long dropping the engine waits for its thread to free the model
/// (Hex's `SHUTDOWN_DEADLINE`). Only a wedged native run reaches it.
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(10);

/// Where the engine finds its models and how long it keeps one.
#[derive(Clone, Debug)]
pub struct EngineSettings {
    /// Where models are downloaded and kept ([`catalog::models_dir`]).
    pub models_dir: PathBuf,
    /// Download a model on first use. Off, a missing model fails `prepare`.
    pub download: bool,
    pub unload_after: Duration,
}

impl EngineSettings {
    /// The live models in `models_dir`, downloaded on first use.
    pub fn new(models_dir: PathBuf) -> Self {
        EngineSettings {
            models_dir,
            download: true,
            unload_after: UNLOAD_AFTER,
        }
    }
}

enum Command {
    Prepare(LiveModel, Sender<Result<(), EngineError>>),
    Begin {
        live: LiveModel,
        terms: Terms,
        reply: Sender<Result<(), EngineError>>,
        input: Receiver<StreamInput>,
        output: Sender<Result<Option<Vec<Token>>, EngineError>>,
    },
    Shutdown,
}

enum StreamInput {
    Feed(Vec<f32>),
    Finish,
}

/// The speech engine thread, shared by every meeting's recognizer. Cloning
/// shares the thread. Dropping the last handle stops it and waits until the
/// model is freed: ggml's Metal device aborts the process at exit
/// (`GGML_ASSERT([rsets->data count] == 0)`) if a model is still loaded
/// when `exit` runs its static destructors, as Hex's
/// `src/desktop/process_exit.rs` explains. The app should still end with
/// `_exit` as Hex does, for native threads it does not own.
#[derive(Clone)]
pub struct SpeechEngine {
    shared: Arc<Shared>,
}

struct Shared {
    commands: Sender<Command>,
    /// Where Danish live refinement finds Whisper ([`crate::refine`]).
    models_dir: PathBuf,
    loaded: Arc<AtomicBool>,
    /// Disconnects when the engine thread has ended and freed the model.
    finished: Mutex<Receiver<()>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Shared {
    /// Stops the engine thread and waits until it freed the model. Later
    /// calls return at once.
    fn shut_down(&self) {
        // A stream still open keeps the thread busy until it ends; the
        // recognizer drops its stream before its engine handle.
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

impl SpeechEngine {
    /// Starts the `attune-speech-engine` thread. Nothing loads until
    /// [`prepare`](Self::prepare) or the first stream.
    pub fn spawn(settings: EngineSettings, clock: Arc<dyn Clock>) -> Result<Self, EngineError> {
        let (commands, inbox) = mpsc::channel();
        let loaded = Arc::new(AtomicBool::new(false));
        let (done, finished) = mpsc::channel::<()>();
        let models_dir = settings.models_dir.clone();
        let mut worker = Worker {
            settings,
            clock,
            live: None,
            model: None,
            session: None,
            last_run: None,
            warmed: Vec::new(),
            loaded: loaded.clone(),
        };
        let thread = thread::Builder::new()
            .name("attune-speech-engine".into())
            .spawn(move || {
                worker.run(inbox);
                // The model goes first; then `done` tells the last handle.
                drop(worker);
                drop(done);
            })
            .map_err(|e| EngineError(format!("could not start the speech engine: {e}")))?;
        Ok(SpeechEngine {
            shared: Arc::new(Shared {
                commands,
                models_dir,
                loaded,
                finished: Mutex::new(finished),
                thread: Mutex::new(Some(thread)),
            }),
        })
    }

    /// Downloads `live`'s model if needed, loads it (in place of any
    /// other) and prewarms it. Returns at once when it is loaded and ran
    /// recently.
    pub fn prepare(&self, live: LiveModel) -> Result<(), EngineError> {
        let (reply, answer) = mpsc::channel();
        self.send(Command::Prepare(live, reply))?;
        answer.recv().map_err(|_| gone())?
    }

    /// Stops the engine thread and waits until it freed the model, though
    /// other handles remain: for an app that is quitting, whose `exit` must
    /// not find a Metal model still loaded (see [`SpeechEngine`]). Every
    /// handle fails from then on.
    pub fn shut_down(&self) {
        self.shared.shut_down();
    }

    /// Whether a model is in memory now.
    pub fn is_loaded(&self) -> bool {
        self.shared.loaded.load(Ordering::Acquire)
    }

    /// A recognizer for one meeting heard by `live` (its model in its
    /// language), biased toward the meeting's `terms` where the model can
    /// be, and spelling them as the person does ([`crate::vocabulary`]). A
    /// Danish meeting's words are refined by Whisper once each utterance
    /// ends ([`crate::refine`]).
    pub fn recognizer(&self, live: LiveModel, terms: Terms) -> crate::LiveRecognizer {
        crate::LiveRecognizer::new(
            Box::new(EngineStreams {
                engine: self.clone(),
                live,
                terms: terms.clone(),
            }),
            live.windows,
            terms.clone(),
            crate::refine::hearing(live.language, self.shared.models_dir.clone(), terms),
        )
    }

    /// Opens a live stream of `live`, biased toward `terms`. It holds the
    /// engine until it is finished or dropped; another stream's `begin`
    /// waits until then.
    pub(crate) fn begin(
        &self,
        live: LiveModel,
        terms: &Terms,
    ) -> Result<EngineStream, EngineError> {
        let (input, stream_input) = mpsc::channel();
        let (stream_output, output) = mpsc::channel();
        let (reply, answer) = mpsc::channel();
        self.send(Command::Begin {
            live,
            terms: terms.clone(),
            reply,
            input: stream_input,
            output: stream_output,
        })?;
        answer.recv().map_err(|_| gone())??;
        Ok(EngineStream { input, output })
    }

    fn send(&self, command: Command) -> Result<(), EngineError> {
        self.shared.commands.send(command).map_err(|_| gone())
    }
}

/// A meeting's way to the engine: its streams are of its live model.
pub(crate) struct EngineStreams {
    pub(crate) engine: SpeechEngine,
    pub(crate) live: LiveModel,
    pub(crate) terms: Terms,
}

fn gone() -> EngineError {
    EngineError("the speech engine has stopped".into())
}

/// One live stream on the engine thread. Dropping it without
/// [`finish`](Self::finish) abandons the stream.
pub(crate) struct EngineStream {
    input: Sender<StreamInput>,
    output: Receiver<Result<Option<Vec<Token>>, EngineError>>,
}

impl EngineStream {
    /// Feeds 16 kHz samples. Returns the stream's token rows when they
    /// changed.
    pub(crate) fn feed(&mut self, samples: &[f32]) -> Result<Option<Vec<Token>>, EngineError> {
        self.input
            .send(StreamInput::Feed(samples.to_vec()))
            .map_err(|_| gone())?;
        self.output.recv().map_err(|_| gone())?
    }

    /// Ends the input and returns every token row of the stream.
    pub(crate) fn finish(self) -> Result<Vec<Token>, EngineError> {
        self.input.send(StreamInput::Finish).map_err(|_| gone())?;
        Ok(self.output.recv().map_err(|_| gone())??.unwrap_or_default())
    }
}

struct Worker {
    settings: EngineSettings,
    clock: Arc<dyn Clock>,
    /// Which live model `model` is; `None` while none is loaded.
    live: Option<LiveModel>,
    model: Option<transcribe_cpp::Model>,
    session: Option<transcribe_cpp::Session>,
    /// When the last stream completed; `None` until the first.
    last_run: Option<Instant>,
    /// Models whose Metal/ggml kernels have already been prewarmed in this
    /// process: reloading after an idle unload skips the 8 s silence burn.
    warmed: Vec<LiveModel>,
    loaded: Arc<AtomicBool>,
}

impl Worker {
    fn run(&mut self, inbox: Receiver<Command>) {
        loop {
            let command = match inbox.recv_timeout(self.settings.unload_after) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => {
                    self.unload();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            match command {
                Command::Prepare(live, reply) => {
                    // The caller may have given up waiting; nothing to undo.
                    reply.send(self.prepare(live)).ok();
                }
                Command::Shutdown => return,
                Command::Begin {
                    live,
                    terms,
                    reply,
                    input,
                    output,
                } => match self.load(live) {
                    Ok(()) => {
                        reply.send(Ok(())).ok();
                        self.stream(&terms, &input, &output);
                    }
                    Err(error) => {
                        reply.send(Err(error)).ok();
                    }
                },
            }
        }
    }

    fn prepare(&mut self, live: LiveModel) -> Result<(), EngineError> {
        self.load(live)?;
        if self.warmed.contains(&live)
            || self
                .last_run
                .is_some_and(|last| self.clock.now().saturating_duration_since(last) < RECENT_RUN)
        {
            return Ok(());
        }
        let silence = vec![0.0; PREWARM_SAMPLES];
        // A warm-up takes no terms (Hex's `RunKind::takes_vocabulary`).
        self.with_stream(&Terms::default(), |stream| {
            stream.feed(&silence)?;
            stream.finalize().map(drop)
        })?
        .map_err(|e| EngineError(format!("could not prewarm the speech model: {e}")))?;
        self.warmed.push(live);
        Ok(())
    }

    /// Loads `wanted` (downloading it first if allowed) unless it is the
    /// one loaded; any other is freed first, so only one is ever in memory.
    fn load(&mut self, wanted: LiveModel) -> Result<(), EngineError> {
        if self.model.is_some() && self.live == Some(wanted) {
            return Ok(());
        }
        self.unload();
        let settings = &self.settings;
        let artifact = &wanted.artifact;
        let path = if settings.download {
            catalog::ensure(artifact, &settings.models_dir)?
        } else {
            catalog::installed(artifact, &settings.models_dir).ok_or_else(|| {
                EngineError(format!(
                    "{} is not downloaded in {}",
                    artifact.name,
                    settings.models_dir.display()
                ))
            })?
        };
        let model = load_model(&path)?;
        self.session = Some(new_session(&model)?);
        self.model = Some(model);
        self.live = Some(wanted);
        self.loaded.store(true, Ordering::Release);
        Ok(())
    }

    fn unload(&mut self) {
        self.session = None;
        self.model = None;
        self.live = None;
        // A run of the other model leaves this one's kernels cold.
        self.last_run = None;
        self.loaded.store(false, Ordering::Release);
    }

    /// Serves one live stream until it finishes or its recognizer goes away.
    fn stream(
        &mut self,
        terms: &Terms,
        input: &Receiver<StreamInput>,
        output: &Sender<Result<Option<Vec<Token>>, EngineError>>,
    ) {
        let served = self.with_stream(terms, |stream| {
            for message in input {
                match message {
                    StreamInput::Feed(samples) => {
                        let reply = stream
                            .feed(&samples)
                            .map(|update| update.result_changed.then(|| tokens(stream)))
                            .map_err(stream_error);
                        let failed = reply.is_err();
                        if output.send(reply).is_err() || failed {
                            return;
                        }
                    }
                    StreamInput::Finish => {
                        let reply = stream
                            .finalize()
                            .map(|_| Some(tokens(stream)))
                            .map_err(stream_error);
                        output.send(reply).ok();
                        return;
                    }
                }
            }
        });
        if let Err(error) = served {
            output.send(Err(error)).ok();
        }
    }

    /// Runs `drive` on a stream of the live shape, then replaces the session
    /// so the stream's buffers and scratch are released (Hex's `with_stream`).
    fn with_stream<R>(
        &mut self,
        terms: &Terms,
        drive: impl FnOnce(&mut transcribe_cpp::Stream<'_>) -> R,
    ) -> Result<R, EngineError> {
        let (Some(model), Some(live)) = (self.model.clone(), self.live) else {
            return Err(EngineError("the speech model is not loaded".into()));
        };
        let mut session = match self.session.take() {
            Some(session) => session,
            None => new_session(&model)?,
        };
        let options = Slot::of(&model).options(live.run_options(), terms, true);
        let result = session
            .stream(&options, &live.stream_options())
            .map(|mut stream| drive(&mut stream))
            .map_err(stream_error);
        drop(session);
        if result.is_ok() {
            self.last_run = Some(self.clock.now());
        }
        self.session = new_session(&model).ok();
        result
    }
}

fn tokens(stream: &transcribe_cpp::Stream<'_>) -> Vec<Token> {
    stream.snapshot().tokens.iter().map(Token::from).collect()
}

fn stream_error(error: transcribe_cpp::Error) -> EngineError {
    EngineError(format!("speech recognition failed: {error}"))
}

/// Loads a model on Metal on macOS (and refuses a fallback, as Hex's
/// `Parakeet::load_from` does) and on the CPU elsewhere.
pub(crate) fn load_model(path: &std::path::Path) -> Result<transcribe_cpp::Model, EngineError> {
    quiet_logging();
    let backend = if cfg!(target_os = "macos") {
        transcribe_cpp::Backend::Metal
    } else {
        transcribe_cpp::Backend::Cpu
    };
    let model = transcribe_cpp::Model::load_with(
        path,
        &transcribe_cpp::ModelOptions {
            backend,
            ..Default::default()
        },
    )
    .map_err(|e| {
        EngineError(format!(
            "could not load the speech model {}: {e}",
            path.display()
        ))
    })?;
    if cfg!(target_os = "macos") {
        let device = model
            .device()
            .map_err(|e| EngineError(format!("the speech model has no device: {e}")))?;
        if device.kind != "metal" {
            return Err(EngineError(format!(
                "the speech model loaded on {} ({}) instead of Metal",
                device.kind, device.name
            )));
        }
    }
    Ok(model)
}

/// On a GPU only the per-token decoder runs on the CPU, and spinning ggml
/// workers stall it under load, so it keeps to the calling thread (Hex's
/// `session_options`).
pub(crate) fn new_session(
    model: &transcribe_cpp::Model,
) -> Result<transcribe_cpp::Session, EngineError> {
    let gpu = model.device().is_ok_and(|device| {
        matches!(
            device.device_type,
            transcribe_cpp::DeviceType::Gpu | transcribe_cpp::DeviceType::Igpu
        )
    });
    let options = if gpu {
        transcribe_cpp::SessionOptions {
            n_threads: 1,
            ..Default::default()
        }
    } else {
        transcribe_cpp::SessionOptions::default()
    };
    model
        .session_with(&options)
        .map_err(|e| EngineError(format!("could not open a speech session: {e}")))
}

/// transcribe.cpp logs every load and run to stderr; Hex turns it off unless
/// diagnosing.
pub(crate) fn quiet_logging() {
    static QUIET: Once = Once::new();
    QUIET.call_once(transcribe_cpp::disable_logging);
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::clock::ManualClock;

    #[test]
    fn engine_drop_waits_until_its_thread_has_freed_what_it_held() {
        let settings = EngineSettings {
            download: false,
            ..EngineSettings::new(std::env::temp_dir().join("attune-asr-no-models"))
        };
        let engine = SpeechEngine::spawn(settings, Arc::new(ManualClock::new())).unwrap();
        let clone = engine.clone();
        // The engine thread holds its own reference to the loaded flag.
        let held = Arc::downgrade(&engine.shared.loaded);
        drop(engine);
        assert!(held.upgrade().is_some(), "a clone keeps the thread");
        drop(clone);
        assert!(
            held.upgrade().is_none(),
            "the last handle returns only after the thread ended"
        );
    }

    #[test]
    fn engine_prepare_without_the_model_says_where_it_looked() {
        let directory = std::env::temp_dir().join("attune-asr-no-models");
        let settings = EngineSettings {
            download: false,
            ..EngineSettings::new(directory.clone())
        };
        let engine = SpeechEngine::spawn(settings, Arc::new(ManualClock::new())).unwrap();
        let error = engine
            .prepare(LiveModel::for_language(Language::Danish))
            .unwrap_err();
        assert!(error.0.contains("Nemotron"), "{error}");
        assert!(error.0.contains("is not downloaded"), "{error}");
        assert!(
            error.0.contains(&directory.display().to_string()),
            "{error}"
        );
        assert!(!engine.is_loaded());
    }
}
