//! The `llama-server` Attune runs for its built-in models: one for the
//! whole app, on a
//! free loopback port, started by [`ModelServer::prewarm`] or the first
//! request, switched when a request (never a prewarm) names the other model,
//! stopped after [`IDLE_TIMEOUT`] without requests and when the app quits. It
//! answers one request at a time, as llama-server does with one slot; a
//! [`Priority::Live`] request goes ahead of [`Priority::Background`] ones
//! that wait, and a request already running is never interrupted.
//!
//! Process supervision: the child's stdout and stderr are read to the end on
//! their own threads and kept only up to a bound, so the child never blocks
//! on a full pipe; cancellation is a flag checked between short waits; and
//! a server that crashed or failed to start is started again by the next
//! request after a backoff (0.5 s, doubling to 8 s), as Attune's capture
//! supervisors reopen a device.
//!
//! Requests run on the caller's thread: callers are background workers (the
//! Live Map, outcomes, the summary), never the session or capture threads.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use attune_core::clock::{self, Clock};
use attune_core::config::Config;

use crate::cancel::Cancel;
use crate::catalog::{self, DecisionModel, ModelFiles, ServedModel};
use crate::client::{ChatReply, ChatRequest, Client, DecisionReply, DecisionRequest, Endpoint};
use crate::error::ModelError;
use crate::http::WAIT_SLICE;
use crate::process;

/// How long the server stays loaded after its last request. Loading the 26B
/// takes tens of seconds, and passes come in bursts after a meeting.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// Loading 14 GB of weights from a cold disk is the slow case.
pub const START_TIMEOUT: Duration = Duration::from_secs(300);
/// The context the chat server is started with: an hour of transcript.
pub const CONTEXT_TOKENS: u32 = 32_768;
/// The context, batch size and parallel slots the decision server is started
/// with: `--kv-unified` shares an 8,192-token KV pool across parallel slots
/// with a 2,048-token batch cap so `/v1/systemone` batches `noul` questions
/// concurrently without inflating Metal compute scratch buffers or stalling
/// the UI's Metal frames during live meetings. Macs with 24 GB+ RAM use 4
/// slots; smaller machines use 2 slots.
pub const DECISION_CONTEXT_TOKENS: u32 = 8_192;
pub const DECISION_BATCH_TOKENS: u32 = 2_048;
pub const DECISION_PARALLEL_MIN: u32 = 2;
pub const DECISION_PARALLEL_MAX: u32 = 4;
pub const DECISION_PARALLEL_RAM_THRESHOLD: u64 = 24 << 30;
pub const DECISION_CACHE_RAM_MIB: u32 = 256;

/// Picks the decision server's `-np` slot count from physical RAM in bytes:
/// 4 on 24 GB+ machines, 2 on smaller or unknown-memory machines.
pub fn decision_parallel_for_memory(physical_memory: Option<u64>) -> u32 {
    if physical_memory.is_some_and(|ram| ram >= DECISION_PARALLEL_RAM_THRESHOLD) {
        DECISION_PARALLEL_MAX
    } else {
        DECISION_PARALLEL_MIN
    }
}
pub const DECISION_CTX_CHECKPOINTS: u32 = 8;
pub const DECISION_CHECKPOINT_MIN_STEP: u32 = 256;
/// How much of the server's output is kept in its log per run. The rest is
/// read and dropped, so the server never waits on its output.
pub const LOG_LIMIT: u64 = 16 * 1024 * 1024;
/// The wait before the first restart after a crash or a failed start; it
/// doubles with each failure in a row up to [`RESTART_BACKOFF_MAX`].
pub const RESTART_BACKOFF: Duration = Duration::from_millis(500);
pub const RESTART_BACKOFF_MAX: Duration = Duration::from_secs(8);
const HEALTH_INTERVAL: Duration = Duration::from_millis(250);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
/// The end of the server's output kept for error messages.
const LOG_TAIL_BYTES: usize = 2048;

/// Which waiting request runs next. A request already running is never
/// interrupted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    /// Work nobody is waiting on: the Live Map tick, outcomes, the summary.
    Background,
    /// Someone may be waiting on it: watch matching, a question asked in the
    /// window.
    Live,
}

/// What the server is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Stopped,
    /// Loading `model`; requests for it wait.
    Starting(ServedModel),
    Running {
        model: ServedModel,
        port: u16,
    },
}

/// Where a model's files come from. The server asks for installed files on a
/// request, and downloads only for a prewarm, so a request never waits on a
/// download.
pub trait ModelStore: Send + Sync {
    /// The model's files if they are downloaded and verified.
    fn installed(&self, model: ServedModel) -> Option<ModelFiles>;
    /// The model's files, downloading what is missing (`catalog::ensure_served`).
    fn download(&self, model: ServedModel) -> Result<ModelFiles, ModelError>;
}

/// The models folder the speech models share (`Attune/Models`).
#[derive(Clone, Debug)]
pub struct Downloads {
    pub directory: PathBuf,
}

impl ModelStore for Downloads {
    fn installed(&self, model: ServedModel) -> Option<ModelFiles> {
        catalog::installed_served_or_fallback(model, &self.directory)
    }

    fn download(&self, model: ServedModel) -> Result<ModelFiles, ModelError> {
        catalog::ensure_served(model, &self.directory)
    }
}

/// How the server is started and when it stops.
#[derive(Clone)]
pub struct ServerSettings {
    pub executable: PathBuf,
    pub store: Arc<dyn ModelStore>,
    /// The server's output; the previous run's is kept beside it as
    /// `<name>.previous.log`, so a crash's log survives the restart.
    pub log: PathBuf,
    pub idle_timeout: Duration,
    pub start_timeout: Duration,
    pub clock: Arc<dyn Clock>,
    /// Parallel slots (`-np`) for `ServedModel::Decision` (4 or 8 by RAM).
    pub decision_parallel: u32,
}

impl ServerSettings {
    pub fn new(executable: PathBuf, store: Arc<dyn ModelStore>, log: PathBuf) -> ServerSettings {
        ServerSettings {
            executable,
            store,
            log,
            idle_timeout: IDLE_TIMEOUT,
            start_timeout: START_TIMEOUT,
            clock: clock::system(),
            decision_parallel: DECISION_PARALLEL_MIN,
        }
    }

    /// The app's settings: the `llama-server` [`find_llama_server`] finds
    /// and the models folder the speech models share. The app chooses where
    /// the server's log goes, not `~/Library/Logs/Attune/llama-server.log`,
    /// which another app may write.
    pub fn from_config(config: &Config, log: PathBuf) -> Result<ServerSettings, ModelError> {
        let directory = attune_asr::catalog::models_dir(config.models_dir.as_deref())
            .map_err(|error| ModelError::Download(error.0))?;
        Ok(ServerSettings::new(
            find_llama_server(config)?,
            Arc::new(Downloads { directory }),
            log,
        ))
    }
}

/// The `llama-server` executable name on this platform.
const LLAMA_SERVER_BIN: &str = if cfg!(windows) {
    "llama-server.exe"
} else {
    "llama-server"
};

/// The `llama-server` to run: the app bundle's own copy
/// (`Helpers/llama/llama-server[.exe]`, put there by
/// `scripts/bundle-llama-server.sh` or `scripts/bundle-llama-server.ps1`),
/// else `ATTUNE_LLAMA_SERVER`, else one on the `PATH` (or in Homebrew's
/// folders on Unix).
pub fn find_llama_server(config: &Config) -> Result<PathBuf, ModelError> {
    let bundled = std::env::current_exe().ok().and_then(|executable| {
        Some(
            executable
                .parent()?
                .parent()?
                .join("Helpers")
                .join("llama")
                .join(LLAMA_SERVER_BIN),
        )
    });
    locate(bundled, config)
}

fn locate(bundled: Option<PathBuf>, config: &Config) -> Result<PathBuf, ModelError> {
    if let Some(bundled) = bundled.filter(|path| is_executable(path)) {
        return Ok(bundled);
    }
    if let Some(chosen) = &config.llama_server {
        return if is_executable(chosen) {
            Ok(chosen.clone())
        } else {
            Err(ModelError::ServerMissing(format!(
                "ATTUNE_LLAMA_SERVER is not an executable: {}",
                chosen.display()
            )))
        };
    }
    #[cfg(unix)]
    let extra = [Path::new("/opt/homebrew/bin"), Path::new("/usr/local/bin")];
    #[cfg(not(unix))]
    let extra: [&Path; 0] = [];
    config
        .search_path
        .iter()
        .map(PathBuf::as_path)
        .chain(extra)
        .map(|folder| folder.join(LLAMA_SERVER_BIN))
        .find(|path| is_executable(path))
        .ok_or_else(|| {
            ModelError::ServerMissing(
                "No llama-server was found to run the built-in model. Reinstall Attune, install llama.cpp, or set ATTUNE_LLAMA_SERVER to a llama-server executable.".into(),
            )
        })
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The one `llama-server` of the app. Share it as `Arc<ModelServer>`;
/// dropping it stops the server.
pub struct ModelServer {
    shared: Arc<Shared>,
    idle: Option<JoinHandle<()>>,
}

struct Shared {
    settings: ServerSettings,
    /// Set by [`ModelServer::shutdown`] so any in-progress `start()` or
    /// `prewarm()` aborts its `/health` checks immediately.
    shutdown: Cancel,
    /// Exclusive lock beside `settings.log` for verified orphan cleanup on
    /// Unix; acquired at [`ModelServer::new`] if the log folder already exists,
    /// else lazily when the first server starts.
    owner_lock: Mutex<Option<process::OwnerLock>>,
    inner: Mutex<Inner>,
    /// Signalled on every change: a turn freed, a start finished, a request
    /// done, shutdown.
    changed: Condvar,
}

#[cfg(target_os = "linux")]
struct SpawnRequest {
    command: Command,
    reply: std::sync::mpsc::Sender<std::io::Result<Child>>,
}

/// Lifecycle of the Linux child-spawning slot hosted on `attune-model-server`
/// so `PR_SET_PDEATHSIG` binds to this long-lived thread instead of a
/// short-lived `prewarm` thread.
#[cfg(target_os = "linux")]
enum Spawner {
    Stopped,
    Idle,
    Pending(Box<SpawnRequest>),
}

struct Inner {
    process: Process,
    /// Requests between `perform`'s start and end, and running prewarms.
    in_flight: usize,
    /// Whether a request holds the turn.
    turn_taken: bool,
    waiting: Vec<Waiter>,
    next_ticket: u64,
    /// When `in_flight` last fell to zero.
    idle_since: Instant,
    /// Crashes and failed starts since the last good request.
    failures: u32,
    last_failure: Option<Instant>,
    #[cfg(target_os = "linux")]
    spawner: Spawner,
}

enum Process {
    Stopped,
    Starting(Starting),
    Running(Running),
}

struct Starting {
    model: ServedModel,
    /// Populated as soon as `spawn()` succeeds so `shutdown()` can kill the
    /// child immediately without waiting for model loading to finish.
    child: Option<ManagedChild>,
}

struct Running {
    model: ServedModel,
    port: u16,
    api_key: String,
    child: ManagedChild,
    log: Arc<Log>,
}

/// A spawned `llama-server` child that is always killed and reaped when
/// stopped or dropped (including during a panic unwind).
struct ManagedChild {
    child: Child,
    #[cfg(windows)]
    _job: Option<process::ChildJob>,
    record: Option<process::RunRecordGuard>,
}

impl ManagedChild {
    fn new(
        child: Child,
        owner_lock: &Mutex<Option<process::OwnerLock>>,
        executable: &Path,
        port: u16,
        model: &Path,
        log: &Log,
    ) -> ManagedChild {
        #[cfg(windows)]
        let job = match process::ChildJob::attach(&child) {
            Ok(job) => Some(job),
            Err(error) => {
                log.note(&error.to_string());
                None
            }
        };
        let record = owner_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .and_then(
                |owner| match owner.record_child(&child, executable, port, model) {
                    Ok(guard) => Some(guard),
                    Err(error) => {
                        log.note(&error.to_string());
                        None
                    }
                },
            );
        ManagedChild {
            child,
            #[cfg(windows)]
            _job: job,
            record,
        }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.record.take();
        }
        Ok(status)
    }
}

impl Drop for ManagedChild {
    /// Kills the child and waits for it to exit, then removes its run record.
    /// The standard library kills at once (`SIGKILL` on Unix), with no
    /// `SIGTERM` first, which loses nothing: the server keeps no state between
    /// requests.
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
        self.record.take();
    }
}

#[derive(Clone, Copy)]
struct Waiter {
    ticket: u64,
    priority: Priority,
}

/// Whether a start gives way to requests. A prewarm never stops or replaces
/// a server while anyone else is in flight, since that may be a request for
/// the other model.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Starter {
    Request,
    Prewarm,
}

impl ModelServer {
    pub fn new(settings: ServerSettings) -> ModelServer {
        let now = settings.clock.now();
        // If the log folder already exists (e.g. Application Support on launch,
        // or a second run after a SIGKILL), acquire the lock and reap any
        // verified orphan before anything else runs. Any setup failure is
        // retried and logged once `start()` opens `llama-server.log`.
        let owner_lock = process::OwnerLock::acquire_and_reap(&settings.log, false)
            .ok()
            .flatten();
        let shared = Arc::new(Shared {
            settings,
            shutdown: Cancel::new(),
            owner_lock: Mutex::new(owner_lock),
            inner: Mutex::new(Inner {
                process: Process::Stopped,
                in_flight: 0,
                turn_taken: false,
                waiting: Vec::new(),
                next_ticket: 0,
                idle_since: now,
                failures: 0,
                last_failure: None,
                #[cfg(target_os = "linux")]
                spawner: Spawner::Idle,
            }),
            changed: Condvar::new(),
        });
        let watcher = Arc::clone(&shared);
        // Without the idle thread the server would only stop at quit; the
        // app still works, so a failure to spawn it is not fatal.
        let idle = thread::Builder::new()
            .name("attune-model-server".into())
            .spawn(move || watcher.stop_when_idle())
            .ok();
        #[cfg(target_os = "linux")]
        if idle.is_none() {
            shared.lock().spawner = Spawner::Stopped;
        }
        ModelServer { shared, idle }
    }

    pub fn status(&self) -> Status {
        match &self.shared.lock().process {
            Process::Stopped => Status::Stopped,
            Process::Starting(starting) => Status::Starting(starting.model),
            Process::Running(running) => Status::Running {
                model: running.model,
                port: running.port,
            },
        }
    }

    /// Whether `model`'s files are downloaded and verified, so a request
    /// for it can run. Costs one or two `stat`s, not a hash.
    pub fn installed(&self, model: impl Into<ServedModel>) -> bool {
        self.shared.settings.store.installed(model.into()).is_some()
    }

    /// Requests waiting for their turn.
    pub fn waiting(&self) -> usize {
        self.shared.lock().waiting.len()
    }

    /// Runs `body` against the server for `model`, started or switched first,
    /// once no other request is running: the oldest waiting request of the
    /// highest priority goes next. Fails with [`ModelError::NotInstalled`]
    /// when the model is not downloaded; requests never download.
    ///
    /// A request is never retried here: a request has no side effects,
    /// so the caller may send it again, and the next request restarts a
    /// server that crashed.
    pub fn perform<T>(
        &self,
        model: impl Into<ServedModel>,
        priority: Priority,
        cancel: &Cancel,
        body: impl FnOnce(&Client) -> Result<T, ModelError>,
    ) -> Result<T, ModelError> {
        let model = model.into();
        let _use = self.shared.enter();
        let _turn = self.shared.take_turn(priority, cancel)?;
        let client = self
            .shared
            .ensure_running(model, cancel, Starter::Request)?;
        let result = body(&client);
        self.shared.settle(result)
    }

    /// One chat request on a post-meeting `model`; see [`ModelServer::perform`]
    /// and [`Client::complete`].
    pub fn complete(
        &self,
        model: impl Into<ServedModel>,
        priority: Priority,
        request: &ChatRequest,
        cancel: &Cancel,
        partial: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, ModelError> {
        self.perform(model, priority, cancel, |client| {
            client.complete(request, cancel, partial)
        })
    }

    /// One `/v1/systemone` decision request on `model`; swaps the server to
    /// the decision model if a chat model was resident.
    pub fn decide(
        &self,
        model: DecisionModel,
        priority: Priority,
        request: &DecisionRequest,
        cancel: &Cancel,
    ) -> Result<DecisionReply, ModelError> {
        self.perform(model, priority, cancel, |client| {
            client.decide(request, cancel)
        })
    }

    /// Downloads `model` if needed and starts the server for it on a
    /// background thread, so the first request does not wait for the model
    /// to load. A failure is left for that request to report. It never stops
    /// or replaces a server a request is using or starting.
    pub fn prewarm(&self, model: impl Into<ServedModel>) {
        let model = model.into();
        let shared = Arc::clone(&self.shared);
        // A prewarm that cannot start a thread is only a missed head start.
        thread::Builder::new()
            .name("attune-model-prewarm".into())
            .spawn(move || {
                let _use = shared.enter();
                if shared.settings.store.download(model).is_ok() {
                    shared
                        .ensure_running(model, &shared.shutdown, Starter::Prewarm)
                        .ok();
                }
            })
            .ok();
    }

    /// Stops the server (whether running or still starting) and fails every
    /// waiting and later request with [`ModelError::Closed`]. Does not return
    /// until any in-progress start has finished cleaning up, so no child can
    /// survive or be spawned after this call returns. Called when the app
    /// quits; dropping the server does the same.
    pub fn shutdown(&self) {
        let mut inner = self.shared.lock();
        self.shared.shutdown.cancel();
        match &mut inner.process {
            Process::Running(_) => {
                inner.process = Process::Stopped;
            }
            Process::Starting(starting) => {
                starting.child = None;
            }
            Process::Stopped => {}
        }
        self.shared.changed.notify_all();
        // Wait for any thread currently inside `start()` (e.g. mid-`spawn()` or
        // exiting its health loop) to transition `process` back to `Stopped`.
        while matches!(inner.process, Process::Starting(_)) {
            inner = self.shared.wait(inner, WAIT_SLICE);
        }
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(idle) = self.idle.take() {
            idle.join().ok();
        }
    }
}

/// Counts a request or prewarm as in flight until it is dropped.
struct InFlight<'a>(&'a Shared);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let mut inner = self.0.lock();
        inner.in_flight -= 1;
        if inner.in_flight == 0 {
            inner.idle_since = self.0.settings.clock.now();
        }
        drop(inner);
        self.0.changed.notify_all();
    }
}

/// The turn to use the server, held until dropped.
struct Turn<'a>(&'a Shared);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.lock().turn_taken = false;
        self.0.changed.notify_all();
    }
}

/// Guarantees that `Process::Starting` transitions back to `Stopped` and any
/// spawned child is killed and reaped on early return, error, or panic unwind,
/// so [`ModelServer::shutdown`] never hangs or leaks a child.
struct StartGuard<'a> {
    shared: &'a Shared,
    active: bool,
}

impl Drop for StartGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut inner = self.shared.lock();
        if matches!(inner.process, Process::Starting(_)) {
            inner.process = Process::Stopped;
        }
        drop(inner);
        self.shared.changed.notify_all();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn wait<'a>(&self, inner: MutexGuard<'a, Inner>, at_most: Duration) -> MutexGuard<'a, Inner> {
        match self.changed.wait_timeout(inner, at_most) {
            Ok((inner, _)) => inner,
            Err(poisoned) => poisoned.into_inner().0,
        }
    }

    fn enter(&self) -> InFlight<'_> {
        self.lock().in_flight += 1;
        self.changed.notify_all();
        InFlight(self)
    }

    fn take_turn(&self, priority: Priority, cancel: &Cancel) -> Result<Turn<'_>, ModelError> {
        let mut inner = self.lock();
        let ticket = inner.next_ticket;
        inner.next_ticket += 1;
        inner.waiting.push(Waiter { ticket, priority });
        loop {
            let refusal = if self.shutdown.is_cancelled() {
                Some(ModelError::Closed)
            } else if cancel.is_cancelled() {
                Some(ModelError::Cancelled)
            } else {
                None
            };
            if let Some(error) = refusal {
                inner.waiting.retain(|waiter| waiter.ticket != ticket);
                drop(inner);
                self.changed.notify_all();
                return Err(error);
            }
            let next = inner
                .waiting
                .iter()
                .max_by_key(|waiter| (waiter.priority, std::cmp::Reverse(waiter.ticket)))
                .map(|waiter| waiter.ticket);
            if !inner.turn_taken && next == Some(ticket) {
                inner.waiting.retain(|waiter| waiter.ticket != ticket);
                inner.turn_taken = true;
                return Ok(Turn(self));
            }
            inner = self.wait(inner, WAIT_SLICE);
        }
    }

    /// A client for the running server for `model`, after starting it,
    /// replacing one for the other model, or replacing one that crashed.
    fn ensure_running(
        &self,
        model: ServedModel,
        cancel: &Cancel,
        starter: Starter,
    ) -> Result<Client, ModelError> {
        let mut inner = self.lock();
        loop {
            if self.shutdown.is_cancelled() {
                return Err(ModelError::Closed);
            }
            if cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            let yields = starter == Starter::Prewarm && inner.in_flight > 1;
            match &mut inner.process {
                Process::Starting(_) => {
                    inner = self.wait(inner, WAIT_SLICE);
                    continue;
                }
                Process::Running(running) => {
                    let alive = matches!(running.child.try_wait(), Ok(None));
                    if alive && running.model == model {
                        return Ok(self.client(running.port, model, &running.api_key));
                    }
                    if yields {
                        return Err(ModelError::Cancelled);
                    }
                    if !alive {
                        // Crashed since the last request; it counts as a
                        // failure for the backoff.
                        inner.failures += 1;
                        inner.last_failure = Some(self.settings.clock.now());
                    }
                    stop(&mut inner.process);
                    continue;
                }
                Process::Stopped => {}
            }
            if yields {
                return Err(ModelError::Cancelled);
            }
            let files = self
                .settings
                .store
                .installed(model)
                .ok_or(ModelError::NotInstalled(model))?;
            if let Some(ready) = self.restart_at(&inner) {
                let now = self.settings.clock.now();
                if now < ready {
                    inner = self.wait(inner, (ready - now).min(WAIT_SLICE));
                    continue;
                }
            }
            inner.process = Process::Starting(Starting { model, child: None });
            let mut start_guard = StartGuard {
                shared: self,
                active: true,
            };
            drop(inner);
            let started = self.start(model, &files, cancel);
            inner = self.lock();
            let result = match started {
                Ok(client) => {
                    start_guard.active = false;
                    Ok(client)
                }
                Err(error) => {
                    if matches!(inner.process, Process::Starting(_)) {
                        inner.process = Process::Stopped;
                    }
                    start_guard.active = false;
                    if error != ModelError::Cancelled && error != ModelError::Closed {
                        inner.failures += 1;
                        inner.last_failure = Some(self.settings.clock.now());
                    }
                    Err(error)
                }
            };
            drop(inner);
            self.changed.notify_all();
            return result;
        }
    }

    /// When the next start may begin, after a crash or failed start.
    fn restart_at(&self, inner: &Inner) -> Option<Instant> {
        let last = inner.last_failure?;
        let doublings = inner.failures.saturating_sub(1).min(16);
        let backoff = RESTART_BACKOFF
            .saturating_mul(1 << doublings)
            .min(RESTART_BACKOFF_MAX);
        (inner.failures > 0).then_some(last + backoff)
    }

    fn client(&self, port: u16, model: ServedModel, api_key: &str) -> Client {
        Client::new(
            Endpoint::loopback(port, model.id()),
            Arc::clone(&self.settings.clock),
        )
        .with_api_key(api_key)
    }

    fn ensure_owner_lock(&self, log: &Log) {
        let mut lock = self
            .owner_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if lock.is_none() {
            match process::OwnerLock::acquire_and_reap(&self.settings.log, true) {
                Ok(acquired) => *lock = acquired,
                Err(error) => log.note(&error.to_string()),
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn spawn_child(&self, mut command: Command) -> std::io::Result<Child> {
        let mut inner = self.lock();
        if self.shutdown.is_cancelled() {
            return Err(std::io::Error::other("model server closed"));
        }
        if matches!(inner.spawner, Spawner::Stopped) {
            drop(inner);
            return command.spawn();
        }
        let (reply, receiver) = std::sync::mpsc::channel();
        inner.spawner = Spawner::Pending(Box::new(SpawnRequest { command, reply }));
        self.changed.notify_all();
        drop(inner);
        receiver
            .recv()
            .map_err(|_| std::io::Error::other("model server supervisor stopped"))?
    }

    #[cfg(not(target_os = "linux"))]
    fn spawn_child(&self, mut command: Command) -> std::io::Result<Child> {
        command.spawn()
    }

    /// Starts llama-server and waits until it serves:
    /// - Chat models (Gemma 4): one slot, 32,768-token context, Jinja chat
    ///   template so thinking can be disabled, draft head for speculative
    ///   decoding, `--cache-reuse 256`, and `--swa-full` for E4B.
    /// - Decision model (H2O-Lightning-4B): 8,192-token context/batch/ubatch,
    ///   one slot, and cross-request prefix checkpoints in RAM (`--cache-ram`,
    ///   `--ctx-checkpoints`, `--checkpoint-min-step`).
    fn start(
        &self,
        model: ServedModel,
        files: &ModelFiles,
        cancel: &Cancel,
    ) -> Result<Client, ModelError> {
        let settings = &self.settings;
        let failed = |reason: String, log: String| ModelError::ServerFailed { reason, log };
        if self.shutdown.is_cancelled() {
            return Err(ModelError::Closed);
        }
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let port = free_port().map_err(|error| {
            failed(
                format!("Cannot find a free port for llama-server: {error}"),
                String::new(),
            )
        })?;
        let api_key = generate_api_key();
        let log = Arc::new(Log::open(&settings.log));
        self.ensure_owner_lock(&log);
        let mut command = Command::new(&settings.executable);
        // Pass the per-launch bearer secret via the environment rather than
        // `--api-key` so other local users cannot read it from `ps`.
        command.env("LLAMA_API_KEY", &api_key).args([
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ]);
        match model {
            ServedModel::Chat(chat) => {
                command
                    .args(["--ctx-size", &CONTEXT_TOKENS.to_string(), "--parallel", "1"])
                    .args(["-fa", "on", "-ctk", "q8_0", "-ctv", "q8_0"])
                    .args(["--jinja", "--cache-reuse", "256"]);
                if chat.keeps_full_sliding_window_cache() {
                    command.arg("--swa-full");
                }
                command.arg("--model").arg(&files.weights);
                if let Some(draft) = &files.draft {
                    command
                        .arg("--model-draft")
                        .arg(draft)
                        .args(["--spec-type", "draft-mtp"]);
                }
            }
            ServedModel::Decision(_) => {
                let ctx = DECISION_CONTEXT_TOKENS.to_string();
                let batch = DECISION_BATCH_TOKENS.to_string();
                let parallel = settings.decision_parallel.max(1).to_string();
                command
                    .args([
                        "-c",
                        &ctx,
                        "-b",
                        &batch,
                        "-ub",
                        &batch,
                        "-np",
                        &parallel,
                        "--kv-unified",
                        "-fa",
                        "on",
                        "-ctk",
                        "q8_0",
                        "-ctv",
                        "q8_0",
                        "--jinja",
                    ])
                    .args(["--cache-ram", &DECISION_CACHE_RAM_MIB.to_string()])
                    .args([
                        "--ctx-checkpoints",
                        &DECISION_CTX_CHECKPOINTS.to_string(),
                        "--checkpoint-min-step",
                        &DECISION_CHECKPOINT_MIN_STEP.to_string(),
                    ])
                    .arg("--model")
                    .arg(&files.weights);
            }
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.spawn_child(command).map_err(|error| {
            if self.shutdown.is_cancelled() {
                return ModelError::Closed;
            }
            failed(
                format!(
                    "Cannot start llama-server at {}: {error}",
                    settings.executable.display()
                ),
                String::new(),
            )
        })?;
        if let Some(stdout) = child.stdout.take() {
            log.capture(stdout);
        }
        if let Some(stderr) = child.stderr.take() {
            log.capture(stderr);
        }
        let managed = ManagedChild::new(
            child,
            &self.owner_lock,
            &settings.executable,
            port,
            &files.weights,
            &log,
        );
        {
            let mut inner = self.lock();
            if self.shutdown.is_cancelled() {
                drop(managed);
                return Err(ModelError::Closed);
            }
            if let Process::Starting(starting) = &mut inner.process {
                starting.child = Some(managed);
            } else {
                drop(managed);
                return Err(ModelError::Closed);
            }
        }
        let client = self.client(port, model, &api_key);
        let deadline = settings.clock.now() + settings.start_timeout;
        loop {
            let exited = {
                let mut inner = self.lock();
                if self.shutdown.is_cancelled() {
                    return Err(ModelError::Closed);
                }
                let Process::Starting(starting) = &mut inner.process else {
                    return Err(ModelError::Closed);
                };
                let Some(child) = starting.child.as_mut() else {
                    return Err(ModelError::Closed);
                };
                child.try_wait().ok().flatten()
            };
            if let Some(status) = exited {
                let tail = log.tail();
                return Err(failed(
                    format!(
                        "llama-server exited ({status}) while loading {}; see {}",
                        model.display_name(),
                        settings.log.display()
                    ),
                    tail,
                ));
            }
            if self.shutdown.is_cancelled() {
                return Err(ModelError::Closed);
            }
            if cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            if client.healthy(cancel, &self.shutdown, HEALTH_TIMEOUT) {
                // Re-check that our child is still running so a rogue process
                // answering `/health` on the port cannot mask an `EADDRINUSE` exit,
                // and promote `Starting` -> `Running` atomically under the lock.
                let mut inner = self.lock();
                if self.shutdown.is_cancelled() {
                    return Err(ModelError::Closed);
                }
                let Process::Starting(starting) = &mut inner.process else {
                    return Err(ModelError::Closed);
                };
                let alive = starting
                    .child
                    .as_mut()
                    .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
                if alive && let Some(child) = starting.child.take() {
                    inner.process = Process::Running(Running {
                        model,
                        port,
                        api_key,
                        child,
                        log,
                    });
                    return Ok(client);
                }
                continue;
            }
            if settings.clock.now() >= deadline {
                let tail = log.tail();
                return Err(failed(
                    format!(
                        "llama-server did not finish loading {} within {} s; see {}",
                        model.display_name(),
                        settings.start_timeout.as_secs(),
                        settings.log.display()
                    ),
                    tail,
                ));
            }
            // Wait up to `HEALTH_INTERVAL`, waking immediately on `shutdown()`
            // and checking caller cancellation every `WAIT_SLICE`.
            let mut remaining = HEALTH_INTERVAL;
            while !remaining.is_zero() {
                if cancel.is_cancelled() || self.shutdown.is_cancelled() {
                    break;
                }
                let step = remaining.min(WAIT_SLICE);
                let inner = self.lock();
                if self.shutdown.is_cancelled() {
                    break;
                }
                let _inner = self.wait(inner, step);
                remaining = remaining.saturating_sub(step);
            }
        }
    }

    /// Turns a request's connection failure into [`ModelError::ServerExited`]
    /// when the server is gone, and clears the failure count after a good
    /// request.
    fn settle<T>(&self, result: Result<T, ModelError>) -> Result<T, ModelError> {
        match result {
            Ok(value) => {
                self.lock().failures = 0;
                Ok(value)
            }
            Err(ModelError::Disconnected | ModelError::Unreachable(_)) if self.exited() => {
                let mut inner = self.lock();
                inner.failures += 1;
                inner.last_failure = Some(self.settings.clock.now());
                let log = stop(&mut inner.process).map_or_else(String::new, |log| log.tail());
                drop(inner);
                self.changed.notify_all();
                Err(ModelError::ServerExited { log })
            }
            Err(error) => Err(error),
        }
    }

    /// Whether the running server has exited. A connection can close a
    /// moment before the exit is visible, so this waits up to half a second.
    fn exited(&self) -> bool {
        for _ in 0..10 {
            let mut inner = self.lock();
            match &mut inner.process {
                Process::Running(running) => {
                    if !matches!(running.child.try_wait(), Ok(None)) {
                        return true;
                    }
                }
                _ => return false,
            }
            drop(inner);
            thread::sleep(WAIT_SLICE);
        }
        false
    }

    /// The idle thread: stops the server once nothing has been in flight for
    /// the idle timeout. On Linux it also performs `command.spawn()` so
    /// `PR_SET_PDEATHSIG` binds to this long-lived thread.
    fn stop_when_idle(&self) {
        #[cfg(target_os = "linux")]
        struct SpawnerGuard<'a>(&'a Shared);
        #[cfg(target_os = "linux")]
        impl Drop for SpawnerGuard<'_> {
            fn drop(&mut self) {
                let mut inner = self.0.lock();
                if let Spawner::Pending(req) =
                    std::mem::replace(&mut inner.spawner, Spawner::Stopped)
                {
                    req.reply
                        .send(Err(std::io::Error::other("model server closed")))
                        .ok();
                }
                drop(inner);
                self.0.changed.notify_all();
            }
        }
        #[cfg(target_os = "linux")]
        let _spawner_guard = SpawnerGuard(self);

        let mut inner = self.lock();
        while !self.shutdown.is_cancelled() {
            #[cfg(target_os = "linux")]
            if let Spawner::Pending(mut req) = std::mem::replace(&mut inner.spawner, Spawner::Idle)
            {
                drop(inner);
                process::configure_parent_death(&mut req.command);
                let result = req.command.spawn();
                req.reply.send(result).ok();
                inner = self.lock();
                continue;
            }
            let mut wait = self.settings.idle_timeout;
            if matches!(inner.process, Process::Running(_)) && inner.in_flight == 0 {
                let idle_for = self
                    .settings
                    .clock
                    .now()
                    .saturating_duration_since(inner.idle_since);
                if idle_for >= self.settings.idle_timeout {
                    stop(&mut inner.process);
                    self.changed.notify_all();
                    continue;
                }
                wait = self.settings.idle_timeout - idle_for;
            }
            inner = self.wait(inner, wait);
        }
    }
}

/// Ends the running server, if there is one, and returns its log.
///
/// The caller holds the lock until the process has exited, so
/// [`ModelServer::status`] says `Stopped` only once the server no longer
/// listens or holds its model. Marking it stopped first and killing it after
/// let a caller see `Stopped` while the old process still served.
fn stop(process: &mut Process) -> Option<Arc<Log>> {
    let Process::Running(running) = process else {
        return None;
    };
    let log = Arc::clone(&running.log);
    // Dropping `Running` runs `ManagedChild::drop`, which kills and reaps the
    // child and clears its run record while the caller still holds `inner`.
    *process = Process::Stopped;
    Some(log)
}

/// A port nothing listens on right now; the server binds it moments later.
fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port())
}

/// A fresh random hex bearer token for one `llama-server` launch, using the
/// OS CSPRNG via `uuid::Uuid::new_v4` (244 bits of entropy across two UUIDs).
fn generate_api_key() -> String {
    format!(
        "{:x}{:x}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// The server's output: written to the log file up to [`LOG_LIMIT`], with
/// its end kept in memory for error messages.
struct Log {
    state: Mutex<LogState>,
}

struct LogState {
    file: Option<File>,
    written: u64,
    truncated: bool,
    tail: VecDeque<u8>,
}

impl Log {
    /// Starts a new log at `path`, keeping the previous one beside it. A log
    /// that cannot be written is only kept in memory.
    fn open(path: &Path) -> Log {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).ok();
        }
        if path.exists() {
            fs::rename(path, path.with_extension("previous.log")).ok();
        }
        Log {
            state: Mutex::new(LogState {
                file: File::create(path).ok(),
                written: 0,
                truncated: false,
                tail: VecDeque::with_capacity(LOG_TAIL_BYTES),
            }),
        }
    }

    /// Reads `stream` to its end on its own thread.
    /// If the thread cannot start, the stream is dropped, which closes the
    /// pipe: the server then fails its writes instead of blocking on them.
    fn capture(self: &Arc<Self>, mut stream: impl Read + Send + 'static) {
        let log = Arc::clone(self);
        thread::Builder::new()
            .name("attune-model-log".into())
            .spawn(move || {
                let mut piece = [0_u8; 8192];
                loop {
                    match stream.read(&mut piece) {
                        Ok(0) => return,
                        Ok(read) => log.append(&piece[..read]),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => return,
                    }
                }
            })
            .ok();
    }

    /// Writes a single diagnostic line from Attune into the server log.
    fn note(&self, line: &str) {
        self.append(format!("{line}\n").as_bytes());
    }

    fn append(&self, bytes: &[u8]) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = &mut *state;
        for &byte in bytes {
            if state.tail.len() == LOG_TAIL_BYTES {
                state.tail.pop_front();
            }
            state.tail.push_back(byte);
        }
        let Some(file) = &mut state.file else {
            return;
        };
        let room = LOG_LIMIT.saturating_sub(state.written);
        let kept = bytes.len().min(usize::try_from(room).unwrap_or(usize::MAX));
        if kept > 0 && file.write_all(&bytes[..kept]).is_ok() {
            state.written += kept as u64;
        }
        if kept < bytes.len() && !state.truncated {
            state.truncated = true;
            writeln!(
                file,
                "\n[Attune kept the first {} MiB of llama-server's output]",
                LOG_LIMIT >> 20
            )
            .ok();
        }
    }

    /// The last lines the server printed.
    fn tail(&self) -> String {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let bytes: Vec<u8> = state.tail.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        lines[lines.len().saturating_sub(5)..].join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("attune-agents-{name}-{}", std::process::id()));
        fs::remove_dir_all(&folder).ok();
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn executable(path: &Path) {
        fs::write(path, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn locate_prefers_the_bundle_then_the_setting_then_the_path() {
        let root = folder("locate");
        let bundled = root.join("bundle-llama-server");
        let chosen = root.join("chosen-llama-server");
        let on_path = root.join("bin");
        fs::create_dir_all(&on_path).unwrap();
        executable(&chosen);
        executable(&on_path.join(LLAMA_SERVER_BIN));
        let config = Config {
            llama_server: Some(chosen.clone()),
            search_path: vec![on_path.clone()],
            ..Config::default()
        };
        // The bundle is missing, so the setting wins over the PATH.
        assert_eq!(locate(Some(bundled.clone()), &config), Ok(chosen.clone()));
        // Once the app bundle has its own copy, that copy runs.
        executable(&bundled);
        assert_eq!(locate(Some(bundled.clone()), &config), Ok(bundled));
        let path_only = Config {
            search_path: vec![on_path.clone()],
            ..Config::default()
        };
        assert_eq!(locate(None, &path_only), Ok(on_path.join(LLAMA_SERVER_BIN)));
        // A setting that names no executable is an error, not a fallback.
        let wrong = Config {
            llama_server: Some(root.join("missing")),
            search_path: vec![on_path],
            ..Config::default()
        };
        assert!(matches!(
            locate(None, &wrong),
            Err(ModelError::ServerMissing(message)) if message.contains("ATTUNE_LLAMA_SERVER")
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn log_keeps_the_previous_run_and_stops_writing_at_its_limit() {
        let root = folder("log");
        let path = root.join("llama-server.log");
        fs::write(&path, "the previous run").unwrap();
        let log = Log::open(&path);
        assert_eq!(
            fs::read_to_string(root.join("llama-server.previous.log")).unwrap(),
            "the previous run"
        );
        let line = vec![b'x'; 1 << 20];
        for _ in 0..(LOG_LIMIT >> 20) + 3 {
            log.append(&line);
        }
        log.append(b"\nthe last line\n");
        assert_eq!(log.tail().lines().last(), Some("the last line"));
        drop(log);
        let size = fs::metadata(&path).unwrap().len();
        assert!(size > LOG_LIMIT && size < LOG_LIMIT + 200, "{size}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn decision_parallel_scales_with_physical_memory() {
        assert_eq!(decision_parallel_for_memory(None), DECISION_PARALLEL_MIN);
        assert_eq!(
            decision_parallel_for_memory(Some(16 << 30)),
            DECISION_PARALLEL_MIN
        );
        assert_eq!(
            decision_parallel_for_memory(Some(24 << 30)),
            DECISION_PARALLEL_MAX
        );
        assert_eq!(
            decision_parallel_for_memory(Some(64 << 30)),
            DECISION_PARALLEL_MAX
        );
    }

    #[test]
    fn generate_api_key_returns_distinct_64_char_hex_tokens() {
        let a = generate_api_key();
        let b = generate_api_key();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(a, b);
    }
}
