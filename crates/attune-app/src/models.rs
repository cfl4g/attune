//! The models meetings need, downloaded in the background from launch, so
//! the first Record does not wait minutes for 1.6 GB, and how far they have
//! come, for the window.
//!
//! One thread downloads one model at a time, in the order they are wanted:
//! the meeting language's live model, the speaker model, then the
//! language's final-pass models, each the one the person's choices name
//! ([`EngineChoices`]). Choosing Danish wants Danish's. A user click
//! ([`Downloads::fetch`]) jumps to the front, pausing the download in
//! progress (keeping its `.partial` for resume) so it shows as queued and
//! resumes after the clicked model finishes. A failed download records the
//! failure on that model alone and keeps the rest of the queue running; a
//! model still missing at Record downloads then, as before, behind the
//! Preparing phase. A download can be cancelled, keeping what it fetched
//! for the next one, and a model can be removed.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;

use attune_agents::{BuiltInModel, ChosenModel, DecisionModel, ModelServer, Synthesis};
use attune_asr::catalog::{self, Artifact};
use attune_core::engine::EngineError;
use attune_core::language::Language;

use crate::engine_choice::EngineChoices;

/// Downloads a model, telling the callback its bytes on disk as they grow,
/// and stopping once the flag is set.
type Fetch =
    dyn Fn(&Artifact, &AtomicBool, &mut dyn FnMut(u64)) -> Result<(), EngineError> + Send + Sync;
/// Whether a model is downloaded and verified.
type Installed = dyn Fn(&Artifact) -> bool + Send + Sync;
/// Removes a model; the bytes it freed.
type Remove = dyn Fn(&Artifact) -> Result<u64, EngineError> + Send + Sync;

/// What the download queue is doing with a model or set of models.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadStatus {
    /// Not downloading and not waiting in the queue.
    Idle,
    /// Currently transferring.
    Downloading,
    /// Waiting in the queue behind another model (named for the tooltip).
    Queued { waiting_for: &'static str },
}

/// How far the models a language needs have come: what the window shows
/// while any is missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub language: Language,
    /// Bytes on disk of the models `language` needs.
    pub have: u64,
    /// Bytes of all of them.
    pub total: u64,
    /// Whether one of `language`'s models is downloading now, waiting in the
    /// queue, or idle.
    pub status: DownloadStatus,
    /// Why a download of one of `language`'s models stopped; [`Downloads::want`]
    /// or [`Downloads::fetch`] tries again.
    pub failure: Option<String>,
}

impl Progress {
    /// How much is done, 0 to 1.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 1.0;
        }
        (self.have as f64 / self.total as f64).clamp(0.0, 1.0) as f32
    }
}

/// The built-in post-meeting language model: converged on Gemma 4 E4B.
pub fn automatic_model(_models_dir: &Path, _memory: Option<u64>) -> BuiltInModel {
    BuiltInModel::Gemma4E4B
}

/// The built-in language model post-meeting outcomes, summaries and titles
/// run on: Automatic ([`automatic_model`]) unless the person picked one in
/// Settings, which `settings.json` keeps (`Settings::language_model`). The
/// Live Map, live alerts and Map Meeting run on the fixed decision model
/// (`H2O-Lightning-4B`). Synthesis reads [`ChosenModel`] as each job starts,
/// so a pick applies from the next; a pick that is not downloaded downloads
/// then.
#[derive(Clone)]
pub struct LanguageModels(Arc<LanguageShared>);

struct LanguageShared {
    models_dir: PathBuf,
    memory: Option<u64>,
    picked: Mutex<Option<BuiltInModel>>,
    chosen: ChosenModel,
    save: Option<Box<dyn Fn(Option<BuiltInModel>) + Send + Sync>>,
}

/// What Settings shows of the built-in language models (live meeting and
/// post-meeting summary).
#[derive(Clone, Debug, PartialEq)]
pub struct LanguageModelView {
    /// The person's pick; `None` is Automatic.
    pub picked: Option<BuiltInModel>,
    /// What Automatic runs here.
    pub automatic: BuiltInModel,
    /// This computer's memory, when known.
    pub memory: Option<u64>,
    /// The models downloaded and verified.
    pub installed: Vec<BuiltInModel>,
    /// The post-meeting model while it downloads, and how far it has come.
    pub fetching: Option<(BuiltInModel, Fetching)>,
    /// Whether the live decision model (`H2O-Lightning-4B`) is downloaded.
    pub decision_installed: bool,
    /// Whether a verified fallback release (v2) is on disk while the current
    /// decision model is not yet downloaded.
    pub decision_fallback_installed: bool,
    /// The live decision model while it downloads, and how far it has come.
    pub decision_fetching: Option<Fetching>,
}

impl LanguageModelView {
    /// The model in force.
    pub fn current(&self) -> BuiltInModel {
        self.picked.unwrap_or(self.automatic)
    }

    /// Whether this computer has the memory for `model` (unknown counts as
    /// yes).
    pub fn fits(&self, model: BuiltInModel) -> bool {
        self.memory.is_none_or(|bytes| model.fits(bytes))
    }
}

impl LanguageModels {
    /// Converged on Gemma 4 E4B for post-meeting summaries; any legacy
    /// `picked` value in `settings.json` is ignored.
    pub fn new(models_dir: PathBuf, memory: Option<u64>, _picked: Option<&str>) -> LanguageModels {
        let current = automatic_model(&models_dir, memory);
        LanguageModels(Arc::new(LanguageShared {
            models_dir,
            memory,
            picked: Mutex::new(None),
            chosen: ChosenModel::new(current),
            save: None,
        }))
    }

    /// Calls `save` with each pick the person makes.
    pub fn saving(self, save: impl Fn(Option<BuiltInModel>) + Send + Sync + 'static) -> Self {
        let shared = &self.0;
        LanguageModels(Arc::new(LanguageShared {
            models_dir: shared.models_dir.clone(),
            memory: shared.memory,
            picked: Mutex::new(*lock(&shared.picked)),
            chosen: shared.chosen.clone(),
            save: Some(Box::new(save)),
        }))
    }

    /// The model in force, shared with the threads that ask it.
    pub fn chosen(&self) -> ChosenModel {
        self.0.chosen.clone()
    }

    /// Picks `model` (`None`: Automatic), saves the pick, and downloads it
    /// through `downloads` when it is not on disk.
    pub fn choose(&self, model: Option<BuiltInModel>, downloads: Option<&Downloads>) {
        *lock(&self.0.picked) = model;
        let current = model.unwrap_or_else(|| automatic_model(&self.0.models_dir, self.0.memory));
        self.0.chosen.set(current);
        if let Some(save) = &self.0.save {
            save(model);
        }
        if let Some(downloads) = downloads {
            downloads.fetch(&[current.weights(), current.draft()]);
        }
    }

    /// What Settings shows now; `downloads` says how far a download has
    /// come (without them, the disk says what is installed).
    pub fn view(&self, downloads: Option<&Downloads>) -> LanguageModelView {
        let current = self.0.chosen.get();
        let installed = BuiltInModel::ALL
            .into_iter()
            .filter(|model| attune_agents::catalog::installed(*model, &self.0.models_dir).is_some())
            .collect();
        let decision = DecisionModel::LIVE;
        let decision_installed =
            attune_agents::catalog::installed_decision(decision, &self.0.models_dir).is_some();
        let decision_fallback_installed = !decision_installed
            && attune_agents::catalog::installed_decision_fallback(decision, &self.0.models_dir)
                .is_some();
        let decision_fetching = downloads
            .and_then(|d| d.fetching(&[decision.weights()]))
            .filter(|fetching| fetching.is_active() || fetching.failure.is_some());
        LanguageModelView {
            picked: *lock(&self.0.picked),
            automatic: automatic_model(&self.0.models_dir, self.0.memory),
            memory: self.0.memory,
            installed,
            fetching: downloads
                .and_then(|d| d.fetching(&[current.weights(), current.draft()]))
                .filter(|fetching| fetching.is_active() || fetching.failure.is_some())
                .map(|fetching| (current, fetching)),
            decision_installed,
            decision_fallback_installed,
            decision_fetching,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// This computer's memory in bytes: `sysctl hw.memsize` on macOS, `MemTotal`
/// in `/proc/meminfo` on Linux.
pub fn physical_memory() -> Option<u64> {
    if cfg!(target_os = "macos") {
        let output = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        String::from_utf8(output.stdout).ok()?.trim().parse().ok()
    } else {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
        let kilobytes: u64 = line.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kilobytes * 1024)
    }
}

/// How far a set of models has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetching {
    /// Bytes on disk of the models.
    pub have: u64,
    /// Bytes of all of them.
    pub total: u64,
    /// Whether one of these models is downloading now, waiting in the queue,
    /// or idle.
    pub status: DownloadStatus,
    /// Why a download of one of these models stopped; [`Downloads::fetch`]
    /// tries again.
    pub failure: Option<String>,
}

impl Fetching {
    /// How much is done, 0 to 1.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 1.0;
        }
        (self.have as f64 / self.total as f64).clamp(0.0, 1.0) as f32
    }

    /// Whether one of these models is downloading or waiting in the queue.
    pub fn is_active(&self) -> bool {
        !matches!(self.status, DownloadStatus::Idle)
    }

    /// Whether one of these models is downloading right now.
    pub fn is_downloading(&self) -> bool {
        matches!(self.status, DownloadStatus::Downloading)
    }

    /// The model this download waits for, when queued.
    pub fn queued_behind(&self) -> Option<&'static str> {
        match self.status {
            DownloadStatus::Queued { waiting_for } => Some(waiting_for),
            _ => None,
        }
    }
}

/// The download thread's handle; clones share it.
#[derive(Clone)]
pub struct Downloads(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    queued: Condvar,
    listeners: Mutex<Vec<Box<dyn Fn() + Send>>>,
    /// Which models each language's meetings run.
    choices: EngineChoices,
    fetch: Box<Fetch>,
    installed: Box<Installed>,
    remove: Box<Remove>,
    /// Set to stop the model downloading now.
    cancel: AtomicBool,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Artifact>,
    /// The model downloading now, and its bytes on disk.
    current: Option<(Artifact, u64)>,
    /// Set when `current` was paused by a user-prioritized request so it
    /// stays in `queue` for resume without recording a failure.
    preempted: bool,
    /// Models known to be installed.
    done: Vec<Artifact>,
    /// Bytes kept on disk for a paused or failed model (keyed by filename).
    partial: HashMap<&'static str, u64>,
    /// Why each failed model stopped (keyed by filename).
    failures: HashMap<&'static str, String>,
}

impl Downloads {
    /// The download thread for the models in `models_dir` that `choices`
    /// name. It waits until a language is wanted.
    pub fn spawn(models_dir: PathBuf, choices: EngineChoices) -> std::io::Result<Downloads> {
        let (installed_in, removed_from) = (models_dir.clone(), models_dir.clone());
        Downloads::with(
            choices,
            Box::new(move |artifact, canceled, progress| {
                catalog::ensure_reporting(artifact, &models_dir, canceled, progress).map(drop)
            }),
            Box::new(move |artifact| catalog::installed(artifact, &installed_in).is_some()),
            Box::new(move |artifact| catalog::remove(artifact, &removed_from)),
        )
    }

    /// Downloads on stand-ins for the network and the disk, for tests.
    pub fn with(
        choices: EngineChoices,
        fetch: Box<Fetch>,
        installed: Box<Installed>,
        remove: Box<Remove>,
    ) -> std::io::Result<Downloads> {
        let downloads = Downloads(Arc::new(Shared {
            state: Mutex::new(State::default()),
            queued: Condvar::new(),
            listeners: Mutex::new(Vec::new()),
            choices,
            fetch,
            installed,
            remove,
            cancel: AtomicBool::new(false),
        }));
        // Detached: quitting mid-download leaves a partial file the next
        // launch resumes.
        let worker = downloads.clone();
        thread::Builder::new()
            .name("attune-models".into())
            .spawn(move || worker.run())?;
        Ok(downloads)
    }

    /// The models a meeting in `language` needs with the choices in force,
    /// in the order it needs them: the live model, the speaker model, the
    /// final pass's (`Choices::files`).
    pub fn needs(&self, language: Language) -> Vec<Artifact> {
        self.0.choices.get().files(language)
    }

    /// Stops downloading `artifacts`: those queued leave the queue, and the
    /// one downloading stops after its next read, keeping its bytes for a
    /// later download. No failure is recorded.
    pub fn cancel(&self, artifacts: &[Artifact]) {
        let mut state = self.0.lock();
        state.queue.retain(|queued| !artifacts.contains(queued));
        for artifact in artifacts {
            state.failures.remove(artifact.filename);
        }
        if state
            .current
            .is_some_and(|(current, _)| artifacts.contains(&current))
        {
            state.preempted = false;
            self.0.cancel.store(true, Ordering::Release);
        }
        drop(state);
        self.0.changed();
    }

    /// Removes `artifact` from disk; the bytes freed. Refused while it is
    /// queued or downloading, or while another download holds the folder.
    pub fn remove(&self, artifact: &Artifact) -> Result<u64, String> {
        let mut state = self.0.lock();
        let busy = state.queue.contains(artifact)
            || state
                .current
                .is_some_and(|(current, _)| current == *artifact);
        if busy {
            return Err(format!("{} is downloading", artifact.name));
        }
        let freed = (self.0.remove)(artifact).map_err(|e| e.0)?;
        state.done.retain(|done| done != artifact);
        state.failures.remove(artifact.filename);
        state.partial.remove(artifact.filename);
        drop(state);
        self.0.changed();
        Ok(freed)
    }

    /// Downloads what `language` needs and is not installed, after what is
    /// already queued. Asking again is harmless: a model queued, downloading
    /// or installed is not queued twice. Clears any previous failure on those
    /// models, so this also retries them.
    pub fn want(&self, language: Language) {
        self.enqueue(&self.needs(language));
    }

    /// Appends missing `artifacts` to the back of the queue without
    /// interrupting a download already in progress.
    pub fn enqueue(&self, artifacts: &[Artifact]) {
        let mut state = self.0.lock();
        for artifact in artifacts {
            state.failures.remove(artifact.filename);
            if self.0.known(&mut state, artifact) {
                continue;
            }
            let downloading = state
                .current
                .is_some_and(|(current, _)| current == *artifact);
            if !downloading && !state.queue.contains(artifact) {
                state.queue.push_back(*artifact);
            }
        }
        drop(state);
        self.0.queued.notify_all();
        self.0.changed();
    }

    /// Moves missing `artifacts` to the front of the queue so a user click
    /// starts immediately. If another model is currently downloading, it
    /// pauses (keeping its `.partial` on disk), shows as queued behind the
    /// clicked model, and resumes after `artifacts` finish.
    pub fn fetch(&self, artifacts: &[Artifact]) {
        let mut state = self.0.lock();
        let mut missing = Vec::new();
        for artifact in artifacts {
            state.failures.remove(artifact.filename);
            if self.0.known(&mut state, artifact) {
                continue;
            }
            if !missing.contains(artifact) {
                missing.push(*artifact);
            }
        }
        if !missing.is_empty() {
            state.queue.retain(|queued| !missing.contains(queued));
            match state.current {
                Some((current, _)) if current == missing[0] && !state.preempted => {
                    // Already downloading the first requested artifact: place
                    // any remaining ones immediately behind it.
                    for artifact in missing[1..].iter().rev() {
                        state.queue.push_front(*artifact);
                    }
                }
                Some((current, bytes)) => {
                    if bytes > 0 {
                        state.partial.insert(current.filename, bytes);
                    }
                    if !missing.contains(&current) && !state.queue.contains(&current) {
                        state.queue.push_front(current);
                    }
                    for artifact in missing.iter().rev() {
                        state.queue.push_front(*artifact);
                    }
                    state.preempted = true;
                    self.0.cancel.store(true, Ordering::Release);
                }
                None => {
                    for artifact in missing.iter().rev() {
                        state.queue.push_front(*artifact);
                    }
                }
            }
        }
        drop(state);
        self.0.queued.notify_all();
        self.0.changed();
    }

    /// How far `language`'s models have come; `None` once all are installed.
    pub fn progress(&self, language: Language) -> Option<Progress> {
        let fetching = self.fetching(&self.needs(language))?;
        Some(Progress {
            language,
            have: fetching.have,
            total: fetching.total,
            status: fetching.status,
            failure: fetching.failure,
        })
    }

    /// Whether `artifact` is downloaded and verified on disk.
    pub fn is_installed(&self, artifact: &Artifact) -> bool {
        let mut state = self.0.lock();
        self.0.known(&mut state, artifact)
    }

    /// How far `artifacts` have come; `None` once all are installed.
    pub fn fetching(&self, artifacts: &[Artifact]) -> Option<Fetching> {
        let mut state = self.0.lock();
        let mut have = 0;
        let mut total = 0;
        let mut missing = false;
        let mut downloading = false;
        let mut queued = false;
        let mut failure = None;
        for artifact in artifacts {
            total += artifact.bytes;
            if self.0.known(&mut state, artifact) {
                have += artifact.bytes;
                continue;
            }
            missing = true;
            if let Some((current, bytes)) = state.current
                && current == *artifact
            {
                have += bytes;
                downloading = true;
            } else {
                if let Some(&bytes) = state.partial.get(artifact.filename) {
                    have += bytes;
                }
                if state.queue.contains(artifact) {
                    queued = true;
                }
            }
            if failure.is_none()
                && let Some(reason) = state.failures.get(artifact.filename)
            {
                failure = Some(reason.clone());
            }
        }
        if !missing {
            return None;
        }
        let status = if downloading {
            DownloadStatus::Downloading
        } else if queued {
            let waiting_for = state
                .current
                .map(|(current, _)| current.name)
                .or_else(|| {
                    state
                        .queue
                        .iter()
                        .find(|a| !artifacts.contains(a))
                        .map(|a| a.name)
                })
                .unwrap_or("another model");
            DownloadStatus::Queued { waiting_for }
        } else {
            DownloadStatus::Idle
        };
        Some(Fetching {
            have,
            total,
            status,
            failure,
        })
    }

    /// Calls `listener` on the download thread whenever progress changes.
    pub fn subscribe(&self, listener: impl Fn() + Send + 'static) {
        self.0
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(listener));
    }

    /// Connects `synthesis` to these background downloads: when a synthesis
    /// job wants a chosen post-meeting model that is not installed, its files
    /// are enqueued quietly in the background, and whenever any post-meeting
    /// model finishes installing, pending synthesis jobs run automatically.
    pub fn connect_synthesis(&self, server: &Arc<ModelServer>, synthesis: Synthesis) -> Synthesis {
        let downloads = self.clone();
        let synthesis = synthesis.with_missing_model(move |model| {
            downloads.enqueue(&[model.weights(), model.draft()]);
        });
        let installed_state =
            |server: &ModelServer| BuiltInModel::ALL.map(|model| server.installed(model));
        let seen = Mutex::new(installed_state(server));
        let (watch_server, watch_synthesis) = (Arc::clone(server), synthesis.clone());
        self.subscribe(move || {
            let now = installed_state(&watch_server);
            let mut prev = seen.lock().unwrap_or_else(|e| e.into_inner());
            let newly_installed = now.iter().zip(prev.iter()).any(|(n, p)| *n && !*p);
            *prev = now;
            drop(prev);
            if newly_installed {
                watch_synthesis.recover();
            }
        });
        synthesis
    }

    fn run(&self) {
        loop {
            let (artifact, initial) = {
                let mut state = self.0.lock();
                let artifact = loop {
                    match state.queue.pop_front() {
                        Some(artifact) if self.0.known(&mut state, &artifact) => {}
                        Some(artifact) => break artifact,
                        None => {
                            state = self.0.queued.wait(state).unwrap_or_else(|e| e.into_inner())
                        }
                    }
                };
                let initial = state.partial.get(artifact.filename).copied().unwrap_or(0);
                state.current = Some((artifact, initial));
                state.preempted = false;
                (artifact, initial)
            };
            self.0.changed();
            // Tell the window every half percent (capped at 2 MiB so large
            // models tick visibly even on slower links), not every 64 KiB read.
            let step = (artifact.bytes / 200).clamp(1, 2 << 20);
            let mut told = initial;
            let result = (self.0.fetch)(&artifact, &self.0.cancel, &mut |have| {
                if let Some((_, bytes)) = &mut self.0.lock().current {
                    *bytes = have;
                }
                if have >= told.saturating_add(step) {
                    told = have;
                    self.0.changed();
                }
            });
            let mut state = self.0.lock();
            let last_bytes = state.current.take().map_or(0, |(_, bytes)| bytes);
            // A cancel meant for this download is spent, whatever it did.
            let canceled = self.0.cancel.swap(false, Ordering::AcqRel);
            let preempted = std::mem::take(&mut state.preempted);
            match result {
                Ok(()) => {
                    state.done.push(artifact);
                    state.failures.remove(artifact.filename);
                    state.partial.remove(artifact.filename);
                    state.queue.retain(|queued| *queued != artifact);
                }
                Err(_) if canceled || preempted => {
                    if last_bytes > 0 {
                        state.partial.insert(artifact.filename, last_bytes);
                    }
                }
                Err(EngineError(reason)) => {
                    eprintln!("attune-app: {reason}");
                    if last_bytes > 0 {
                        state.partial.insert(artifact.filename, last_bytes);
                    }
                    state.failures.insert(artifact.filename, reason);
                }
            }
            drop(state);
            self.0.changed();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `artifact` is installed, asking the disk once until it is.
    fn known(&self, state: &mut State, artifact: &Artifact) -> bool {
        if state.done.contains(artifact) {
            return true;
        }
        let installed = (self.installed)(artifact);
        if installed {
            state.done.push(*artifact);
        }
        installed
    }

    fn changed(&self) {
        for listener in self
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            listener();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Downloads on a fake network: each fetch reports half the file,
    /// then waits for the test to let it finish (`Ok`) or fail.
    struct Fake {
        downloads: Downloads,
        release: mpsc::Sender<Result<(), String>>,
        /// The models fetched, in order.
        fetched: Arc<Mutex<Vec<&'static str>>>,
    }

    fn fake(choices: EngineChoices, installed: &[&'static str]) -> Fake {
        let (release, finish) = mpsc::channel::<Result<(), String>>();
        let finish = Mutex::new(finish);
        let disk = Arc::new(Mutex::new(installed.to_vec()));
        let fetched = Arc::new(Mutex::new(Vec::new()));
        let (on_disk, log, removing) = (disk.clone(), fetched.clone(), disk.clone());
        let downloads = Downloads::with(
            choices,
            Box::new(move |artifact, canceled, progress| {
                log.lock().unwrap().push(artifact.name);
                progress(artifact.bytes / 2);
                // Holds until released; a cancel ends it as the real
                // download does, between two reads.
                loop {
                    if canceled.load(Ordering::Acquire) {
                        return Err(EngineError(catalog::CANCELLED.into()));
                    }
                    match finish
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_millis(5))
                    {
                        Ok(result) => {
                            result.map_err(EngineError)?;
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        // The test is over.
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(EngineError("gone".into()));
                        }
                    }
                }
                progress(artifact.bytes);
                disk.lock().unwrap().push(artifact.name);
                Ok(())
            }),
            Box::new(move |artifact| on_disk.lock().unwrap().contains(&artifact.name)),
            Box::new(move |artifact| {
                let mut disk = removing.lock().unwrap();
                let had = disk.contains(&artifact.name);
                disk.retain(|name| *name != artifact.name);
                Ok(if had { artifact.bytes } else { 0 })
            }),
        )
        .unwrap();
        Fake {
            downloads,
            release,
            fetched,
        }
    }

    /// Waits until `condition` holds of the progress, or fails.
    fn until(
        downloads: &Downloads,
        language: Language,
        condition: impl Fn(Option<Progress>) -> bool,
    ) {
        for _ in 0..500 {
            if condition(downloads.progress(language)) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("stuck at {:?}", downloads.progress(language));
    }

    const EN_LIVE: Artifact = catalog::PARAKEET_UNIFIED_EN;
    const EN_FINAL: Artifact = catalog::PARAKEET_V3;

    /// Automatic speakers: the speaker model every language needs.
    fn speaker() -> Artifact {
        attune_diar::Checkpoint::automatic().artifact()
    }

    #[test]
    fn downloads_a_languages_models_live_first_and_counts_their_bytes() {
        let Fake {
            downloads,
            release,
            fetched,
        } = fake(EngineChoices::default(), &[]);
        let total = EN_LIVE.bytes + speaker().bytes + EN_FINAL.bytes;
        let before = downloads.progress(Language::English).unwrap();
        assert_eq!((before.have, before.total), (0, total), "nothing yet");

        downloads.want(Language::English);
        until(&downloads, Language::English, |p| {
            p.is_some_and(|p| p.have == EN_LIVE.bytes / 2)
        });
        release.send(Ok(())).unwrap();
        until(&downloads, Language::English, |p| {
            p.is_some_and(|p| p.have == EN_LIVE.bytes + speaker().bytes / 2)
        });
        release.send(Ok(())).unwrap();
        release.send(Ok(())).unwrap();
        until(&downloads, Language::English, |p| p.is_none());
        assert_eq!(
            *fetched.lock().unwrap(),
            [EN_LIVE.name, speaker().name, EN_FINAL.name]
        );
    }

    #[test]
    fn installed_models_are_not_downloaded_and_asking_twice_queues_once() {
        let Fake {
            downloads,
            release,
            fetched,
        } = fake(EngineChoices::default(), &[EN_LIVE.name, speaker().name]);
        let half = downloads.progress(Language::English).unwrap();
        assert_eq!(half.have, EN_LIVE.bytes + speaker().bytes);
        downloads.want(Language::English);
        downloads.want(Language::English);
        release.send(Ok(())).unwrap();
        until(&downloads, Language::English, |p| p.is_none());
        // Danish shares only the speaker model.
        let danish = downloads.progress(Language::Danish).unwrap();
        assert_eq!(danish.have, speaker().bytes);
        assert_eq!(*fetched.lock().unwrap(), [EN_FINAL.name]);
    }

    #[test]
    fn a_failed_download_says_why_keeps_the_queue_and_wanting_again_retries_it() {
        let Fake {
            downloads,
            release,
            fetched,
        } = fake(EngineChoices::default(), &[speaker().name]);
        downloads.want(Language::English);
        // EN_LIVE fails; EN_FINAL stays queued and completes.
        release.send(Err("offline".into())).unwrap();
        release.send(Ok(())).unwrap();
        until(&downloads, Language::English, |p| {
            p.is_some_and(|p| {
                p.status == DownloadStatus::Idle && p.failure.as_deref() == Some("offline")
            })
        });
        assert_eq!(*fetched.lock().unwrap(), [EN_LIVE.name, EN_FINAL.name]);
        assert_eq!(downloads.fetching(&[EN_FINAL]), None, "EN_FINAL finished");

        // Retrying retries only the missing failed model.
        downloads.want(Language::English);
        until(&downloads, Language::English, |p| {
            p.is_some_and(|p| p.failure.is_none())
        });
        release.send(Ok(())).unwrap();
        until(&downloads, Language::English, |p| p.is_none());
        assert_eq!(
            *fetched.lock().unwrap(),
            [EN_LIVE.name, EN_FINAL.name, EN_LIVE.name]
        );
    }

    #[test]
    fn fetching_a_model_on_request_shows_it_active_until_it_is_installed() {
        let Fake {
            downloads,
            release,
            fetched,
        } = fake(EngineChoices::default(), &[speaker().name]);
        let model = [EN_FINAL];
        let before = downloads.fetching(&model).unwrap();
        assert_eq!(before.status, DownloadStatus::Idle, "nothing asked yet");
        assert_eq!((before.have, before.total), (0, EN_FINAL.bytes));

        downloads.fetch(&model);
        let mut halfway = None;
        for _ in 0..500 {
            halfway = downloads.fetching(&model).filter(|f| f.have > 0);
            if halfway.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            halfway.map(|f| (f.status, f.have)),
            Some((DownloadStatus::Downloading, EN_FINAL.bytes / 2))
        );
        release.send(Ok(())).unwrap();
        for _ in 0..500 {
            if downloads.fetching(&model).is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(downloads.fetching(&model), None);
        assert_eq!(*fetched.lock().unwrap(), [EN_FINAL.name]);
    }

    #[test]
    fn queued_model_reports_queued_status_and_which_model_it_waits_for() {
        let Fake {
            downloads,
            release,
            fetched,
        } = fake(EngineChoices::default(), &[speaker().name]);
        let h2o = attune_agents::DecisionModel::H2OLightning4B.weights();

        downloads.want(Language::English);
        eventually("EN_LIVE downloading", || {
            downloads
                .fetching(&[EN_LIVE])
                .is_some_and(|f| f.is_downloading() && f.have > 0)
        });

        downloads.enqueue(&[h2o]);
        let h2o_state = downloads.fetching(&[h2o]).unwrap();
        assert_eq!(
            h2o_state.status,
            DownloadStatus::Queued {
                waiting_for: EN_LIVE.name,
            }
        );
        assert_eq!(h2o_state.have, 0);
        assert_eq!(h2o_state.failure, None);

        // Drain in queue order: EN_LIVE, EN_FINAL, then H2O.
        release.send(Ok(())).unwrap();
        eventually("EN_FINAL downloading and H2O waiting for EN_FINAL", || {
            downloads.fetching(&[h2o]).is_some_and(|f| {
                f.status
                    == DownloadStatus::Queued {
                        waiting_for: EN_FINAL.name,
                    }
            })
        });
        release.send(Ok(())).unwrap();
        eventually("H2O downloading", || {
            downloads
                .fetching(&[h2o])
                .is_some_and(|f| f.is_downloading())
        });
        release.send(Ok(())).unwrap();
        eventually("H2O installed", || downloads.fetching(&[h2o]).is_none());
        assert_eq!(
            *fetched.lock().unwrap(),
            [EN_LIVE.name, EN_FINAL.name, h2o.name]
        );
    }

    #[test]
    fn fetch_jumps_to_front_pauses_active_download_and_resumes_it_after() {
        let Fake {
            downloads,
            release,
            fetched,
        } = fake(EngineChoices::default(), &[speaker().name]);
        let h2o = attune_agents::DecisionModel::H2OLightning4B.weights();

        downloads.want(Language::English);
        eventually("EN_LIVE halfway", || {
            downloads
                .fetching(&[EN_LIVE])
                .is_some_and(|f| f.is_downloading() && f.have == EN_LIVE.bytes / 2)
        });

        // User clicks Download on H2O: jumps to front, pauses EN_LIVE.
        downloads.fetch(&[h2o]);
        eventually("H2O downloading", || {
            downloads
                .fetching(&[h2o])
                .is_some_and(|f| f.is_downloading() && f.have > 0)
        });

        // Paused English shows as Queued behind H2O and preserves partial bytes.
        let english = downloads.progress(Language::English).unwrap();
        assert_eq!(
            english.status,
            DownloadStatus::Queued {
                waiting_for: h2o.name,
            }
        );
        assert_eq!(english.have, speaker().bytes + EN_LIVE.bytes / 2);
        assert_eq!(english.failure, None);

        // H2O finishes -> EN_LIVE resumes, then EN_FINAL finishes.
        release.send(Ok(())).unwrap();
        eventually("EN_LIVE resumed", || {
            downloads
                .fetching(&[EN_LIVE])
                .is_some_and(|f| f.is_downloading())
        });
        assert_eq!(downloads.fetching(&[h2o]), None);
        release.send(Ok(())).unwrap();
        release.send(Ok(())).unwrap();
        until(&downloads, Language::English, |p| p.is_none());
        assert_eq!(
            *fetched.lock().unwrap(),
            [EN_LIVE.name, h2o.name, EN_LIVE.name, EN_FINAL.name]
        );
    }

    #[test]
    fn failure_marks_only_failed_model_and_keeps_queued_models() {
        let Fake {
            downloads,
            release,
            fetched,
        } = fake(EngineChoices::default(), &[speaker().name, EN_FINAL.name]);
        let h2o = attune_agents::DecisionModel::H2OLightning4B.weights();

        downloads.enqueue(&[EN_LIVE, h2o]);
        eventually("EN_LIVE downloading", || {
            downloads
                .fetching(&[EN_LIVE])
                .is_some_and(|f| f.is_downloading())
        });
        assert_eq!(
            downloads.fetching(&[h2o]).unwrap().status,
            DownloadStatus::Queued {
                waiting_for: EN_LIVE.name,
            }
        );

        // EN_LIVE fails; H2O must stay queued and start downloading with no error.
        release.send(Err("timeout".into())).unwrap();
        eventually("H2O downloading after EN_LIVE failed", || {
            downloads
                .fetching(&[h2o])
                .is_some_and(|f| f.is_downloading())
        });
        let h2o_state = downloads.fetching(&[h2o]).unwrap();
        assert_eq!(
            h2o_state.failure, None,
            "unrelated model must not inherit failure"
        );

        let en_state = downloads.fetching(&[EN_LIVE]).unwrap();
        assert_eq!(en_state.status, DownloadStatus::Idle);
        assert_eq!(en_state.failure.as_deref(), Some("timeout"));

        release.send(Ok(())).unwrap();
        eventually("H2O installed", || downloads.fetching(&[h2o]).is_none());
        assert_eq!(*fetched.lock().unwrap(), [EN_LIVE.name, h2o.name]);
        // EN_LIVE remains marked failed until retried.
        assert_eq!(
            downloads.fetching(&[EN_LIVE]).unwrap().failure.as_deref(),
            Some("timeout")
        );
    }

    /// Waits until `condition` holds, or fails saying `what`.
    fn eventually(what: &str, condition: impl Fn() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("never: {what}");
    }

    use crate::engine_choice::{Engine, Pass, Role};
    use attune_asr::SpeechModel;

    const ENGLISH_FINAL: Role = Role::Speech(Language::English, Pass::Final);
    const WHISPER: Engine = Engine::Speech(SpeechModel::Whisper);

    /// Choices whose downloads run on the fake network, settling as the
    /// app's do, with everything Automatic English needs on disk.
    fn choosing() -> (EngineChoices, Fake) {
        let choices = EngineChoices::default();
        let fake = fake(
            choices.clone(),
            &[EN_LIVE.name, speaker().name, EN_FINAL.name],
        );
        let (settling, downloads) = (choices.clone(), fake.downloads.clone());
        fake.downloads
            .subscribe(move || settling.settle(&downloads));
        (choices, fake)
    }

    #[test]
    fn a_pick_downloads_first_and_takes_effect_only_once_it_is_in() {
        let (choices, fake) = choosing();
        choices.choose(ENGLISH_FINAL, Some(WHISPER), Some(&fake.downloads));
        assert!(choices.pending().is_some());
        assert_eq!(
            choices.get().engine(ENGLISH_FINAL),
            Engine::Speech(SpeechModel::ParakeetV3),
            "Parakeet v3 until Whisper is in"
        );
        fake.release.send(Ok(())).unwrap();
        fake.release.send(Ok(())).unwrap();
        eventually("Whisper chosen", || {
            choices.get().engine(ENGLISH_FINAL) == WHISPER
        });
        assert_eq!(choices.pending(), None);
        assert_eq!(
            *fake.fetched.lock().unwrap(),
            [catalog::WHISPER_TURBO.name, catalog::SILERO_VAD.name]
        );
    }

    #[test]
    fn a_failed_download_keeps_the_earlier_choice_and_says_why() {
        let (choices, fake) = choosing();
        choices.choose(ENGLISH_FINAL, Some(WHISPER), Some(&fake.downloads));
        fake.release.send(Err("offline".into())).unwrap();
        eventually("the failure", || choices.failed().is_some());
        let failed = choices.failed().unwrap();
        assert_eq!((failed.role, failed.engine), (ENGLISH_FINAL, WHISPER));
        assert_eq!(failed.reason, "offline");
        assert_eq!(choices.pending(), None);
        assert_eq!(
            choices.get().engine(ENGLISH_FINAL),
            Engine::Speech(SpeechModel::ParakeetV3)
        );
        assert_eq!(fake.downloads.needs(Language::English)[2], EN_FINAL);
    }

    #[test]
    fn a_cancelled_download_keeps_the_earlier_choice_and_records_no_failure() {
        let (choices, fake) = choosing();
        choices.choose(ENGLISH_FINAL, Some(WHISPER), Some(&fake.downloads));
        eventually("Whisper downloading", || {
            fake.downloads
                .fetching(&[catalog::WHISPER_TURBO])
                .is_some_and(|f| f.have > 0)
        });
        choices.cancel(&fake.downloads);
        eventually("the download stopped", || {
            fake.downloads
                .fetching(&[catalog::WHISPER_TURBO])
                .is_some_and(|f| !f.is_active())
        });
        assert_eq!(choices.pending(), None);
        assert_eq!(choices.failed(), None);
        assert_eq!(
            fake.downloads
                .fetching(&[catalog::WHISPER_TURBO])
                .unwrap()
                .failure,
            None
        );
        assert_eq!(
            choices.get().engine(ENGLISH_FINAL),
            Engine::Speech(SpeechModel::ParakeetV3)
        );
        assert_eq!(*fake.fetched.lock().unwrap(), [catalog::WHISPER_TURBO.name]);
    }

    #[test]
    fn connect_synthesis_downloads_chosen_model_quietly_and_recovers_when_installed() {
        use attune_agents::{
            ModelFiles, ModelStore as AgentModelStore, ServedModel, ServerSettings,
        };
        use attune_core::date::Timestamp;
        use attune_core::outcomes::{Brief, Progress};
        use attune_core::store::{self, MeetingStore, SavedTurn, Stage};
        use attune_core::time::StreamTime;
        use attune_core::transcript::{MeetingId, SpeakerId, TurnId, Word};

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("Models");
        std::fs::create_dir_all(&models_dir).unwrap();
        // Only a .partial exists for Gemma 4 E4B: not installed.
        let weights = BuiltInModel::Gemma4E4B.weights();
        let draft = BuiltInModel::Gemma4E4B.draft();
        std::fs::write(
            models_dir.join(format!("{}.partial", weights.filename)),
            b"partial",
        )
        .unwrap();

        let lang_models =
            LanguageModels::new(models_dir.clone(), Some(64 << 30), Some("gemma4-26B"));
        assert_eq!(lang_models.chosen().get(), BuiltInModel::Gemma4E4B);

        // Shared installed state between the fake downloader and the ModelServer store.
        let disk: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let (release, finish) = mpsc::channel::<Result<(), String>>();
        let finish = Mutex::new(finish);
        let (on_disk_dl, on_disk_check, on_disk_server) =
            (disk.clone(), disk.clone(), disk.clone());
        let downloads = Downloads::with(
            EngineChoices::default(),
            Box::new(move |artifact, canceled, progress| {
                progress(artifact.bytes / 2);
                loop {
                    if canceled.load(Ordering::Acquire) {
                        return Err(EngineError(catalog::CANCELLED.into()));
                    }
                    match finish
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_millis(5))
                    {
                        Ok(result) => {
                            result.map_err(EngineError)?;
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(EngineError("gone".into()));
                        }
                    }
                }
                progress(artifact.bytes);
                on_disk_dl.lock().unwrap().push(artifact.name);
                Ok(())
            }),
            Box::new(move |artifact| on_disk_check.lock().unwrap().contains(&artifact.name)),
            Box::new(|_| Ok(0)),
        )
        .unwrap();

        struct DiskStore(Arc<Mutex<Vec<&'static str>>>);
        impl AgentModelStore for DiskStore {
            fn installed(&self, model: ServedModel) -> Option<ModelFiles> {
                let ServedModel::Chat(chat) = model else {
                    return None;
                };
                let disk = self.0.lock().unwrap();
                if disk.contains(&chat.weights().name) && disk.contains(&chat.draft().name) {
                    Some(ModelFiles {
                        weights: PathBuf::from("/fake/weights.gguf"),
                        draft: Some(PathBuf::from("/fake/draft.gguf")),
                    })
                } else {
                    None
                }
            }
            fn download(
                &self,
                model: ServedModel,
            ) -> Result<ModelFiles, attune_agents::ModelError> {
                Err(attune_agents::ModelError::NotInstalled(model))
            }
        }

        let server = Arc::new(ModelServer::new(ServerSettings::new(
            PathBuf::from("/nonexistent/llama-server"),
            Arc::new(DiskStore(on_disk_server)),
            dir.path().join("llama-server.log"),
        )));
        let store = MeetingStore::new(dir.path().join("Meetings"));
        let id = MeetingId::new();
        let claim = store
            .create(id, Timestamp::from_unix(1_762_610_592), Language::English)
            .unwrap();
        let mut doc = claim.read().unwrap().unwrap();
        doc.turns = vec![SavedTurn {
            id: TurnId(1),
            speaker: Some(SpeakerId(0)),
            words: vec![Word::new(
                "Hello",
                StreamTime::ZERO,
                StreamTime::from_secs_f64(1.0),
            )],
        }];
        doc.stage = Stage::Final;
        claim
            .save(&mut doc, Timestamp::from_unix(1_762_610_600))
            .unwrap();
        drop(claim);

        let synthesis = Synthesis::spawn(
            Arc::clone(&server),
            lang_models.chosen(),
            store.clone(),
            attune_core::clock::system(),
        )
        .unwrap();
        let synthesis = downloads.connect_synthesis(&server, synthesis);

        // Trigger synthesis: Gemma 4 E4B is missing -> enqueues quiet background
        // download, keeps outcomes Pending, and Settings view shows normal Downloading.
        synthesis.mapped(id, Brief::default());
        eventually("E4B downloading in Settings view", || {
            lang_models
                .view(Some(&downloads))
                .fetching
                .is_some_and(|(m, f)| {
                    m == BuiltInModel::Gemma4E4B
                        && f.status == DownloadStatus::Downloading
                        && f.failure.is_none()
                })
        });
        assert_eq!(
            store::read_outcomes(&store.folder(id)).map(|o| o.progress),
            Some(Progress::Pending),
            "outcomes stay Pending while 26B downloads"
        );

        // Finish both artifacts: subscriber calls synthesis.recover() automatically,
        // which now attempts to start llama-server (failing on /nonexistent/llama-server,
        // proving recovery fired automatically instead of staying Pending).
        release.send(Ok(())).unwrap();
        release.send(Ok(())).unwrap();
        eventually("synthesis recovered automatically after download", || {
            matches!(
                store::read_outcomes(&store.folder(id)).map(|o| o.progress),
                Some(Progress::Failed { reason }) if reason.contains("Cannot start llama-server")
            )
        });
        assert_eq!(
            downloads.fetching(&[weights, draft]),
            None,
            "both weights and draft installed"
        );
        synthesis.stop();
    }

    #[test]
    fn a_pick_already_on_disk_takes_effect_at_once_and_frees_what_nothing_uses() {
        let choices = EngineChoices::default();
        let fake = fake(
            choices.clone(),
            &[
                EN_LIVE.name,
                speaker().name,
                EN_FINAL.name,
                catalog::WHISPER_TURBO.name,
                catalog::SILERO_VAD.name,
            ],
        );
        // Danish's Automatic uses Whisper and Silero; English's Parakeet v3.
        assert!(choices.unused(&fake.downloads).is_empty());
        choices.choose(ENGLISH_FINAL, Some(WHISPER), Some(&fake.downloads));
        assert_eq!(choices.get().engine(ENGLISH_FINAL), WHISPER);
        assert!(fake.fetched.lock().unwrap().is_empty(), "nothing fetched");
        assert_eq!(choices.unused(&fake.downloads), [EN_FINAL]);
        assert_eq!(fake.downloads.remove(&EN_FINAL), Ok(EN_FINAL.bytes));
        assert!(choices.unused(&fake.downloads).is_empty());
        assert!(fake.downloads.fetching(&[EN_FINAL]).is_some(), "gone");
    }

    #[test]
    fn a_model_downloading_is_not_removed() {
        let (choices, fake) = choosing();
        choices.choose(ENGLISH_FINAL, Some(WHISPER), Some(&fake.downloads));
        eventually("Whisper downloading", || {
            fake.downloads
                .fetching(&[catalog::WHISPER_TURBO])
                .is_some_and(|f| f.is_active())
        });
        assert!(fake.downloads.remove(&catalog::WHISPER_TURBO).is_err());
        choices.cancel(&fake.downloads);
    }
}
