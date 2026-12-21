//! Import Recordings… and Load Transcript…, on their own thread,
//! `attune-import`: the window hands over the files and the new-meeting
//! card's choices, and this makes the meeting (`attune_core::import`) and
//! hands it on, publishing how far it got.
//!
//! - **Recordings**: decoded and joined in the order given
//!   (`attune_audio::import::decode`) into a file in the meetings folder,
//!   which becomes the new package's recording; then the outcomes are
//!   promised (`Synthesis::mapped`, pending until the final pass has saved
//!   it) and the final pass is queued (`Finisher::finish`), as at Stop.
//!   After Hex's audio import (`src/meeting/import.rs`,
//!   anomalyco/hex@6fa9f18b), which decodes on a worker thread and then
//!   hands the meeting to its final pass.
//! - **A transcript**: read (`attune_core::import::read`) and saved as a
//!   final meeting; then its outcomes are written, mapped first with the
//!   Live Map on.
//!
//! One import at a time, in the order asked. Quitting stops a decode
//! between blocks and removes what it wrote; a meeting already made is
//! finished by recovery at the next launch, as a recorded one is.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use attune_agents::Synthesis;
use attune_core::clock::Clock;
use attune_core::date::Timestamp;
use attune_core::finish::Finisher;
use attune_core::import::{self, Setup};
use attune_core::library::Library;
use attune_core::outcomes::Brief;
use attune_core::publish::{Publisher, Snapshot};
use attune_core::store::MeetingStore;
use attune_core::transcript::MeetingId;

use crate::engine_choice::EngineChoices;

/// What to import, and the meeting it makes.
#[derive(Clone, Debug)]
pub struct Request {
    pub what: What,
    /// The card's title, language, terms and project.
    pub setup: Setup,
    /// The card's type and agenda, for the outcomes; `unmapped` when the
    /// Live Map is on.
    pub brief: Brief,
}

#[derive(Clone, Debug)]
pub enum What {
    /// Recordings in the order they are joined, and when the first was
    /// made, which dates the meeting.
    Recordings {
        files: Vec<PathBuf>,
        made: Option<Timestamp>,
    },
    Transcript(PathBuf),
}

/// What the window shows of the imports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportSnapshot {
    pub revision: u64,
    /// The import under way: what it is, and how far, 0 to 100, when known.
    pub working: Option<(String, Option<u8>)>,
    /// The last import's result: the meeting it made, or why it failed.
    /// `finished` counts them, so the same result twice is news twice.
    pub last: Option<Result<MeetingId, String>>,
    pub finished: u64,
}

impl Snapshot for ImportSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        ImportSnapshot {
            revision: other.revision,
            ..self.clone()
        } == *other
    }
}

/// The `attune-import` thread. Cloning shares it; [`stop`](Importer::stop)
/// ends it.
#[derive(Clone)]
pub struct Importer {
    shared: Arc<Shared>,
}

struct Shared {
    jobs: Mutex<Option<Sender<Request>>>,
    publisher: Publisher<ImportSnapshot>,
    stop: Arc<AtomicBool>,
    synthesis: Arc<Mutex<Option<Synthesis>>>,
    engines: Arc<Mutex<Option<EngineChoices>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// Where a decode writes before the package exists; a leftover is
/// removed at the next start.
const STAGING: &str = ".import-";

impl Importer {
    /// Starts the thread, which makes meetings in `store`, hands their
    /// recordings to `finisher` and tells `library` of each. Removes what
    /// an import cut short by a crash left.
    pub fn spawn(
        store: MeetingStore,
        finisher: Option<Finisher>,
        library: Option<Library>,
        clock: Arc<dyn Clock>,
    ) -> std::io::Result<Importer> {
        sweep(store.root());
        let (jobs, inbox) = mpsc::channel();
        let shared = Arc::new(Shared {
            jobs: Mutex::new(Some(jobs)),
            publisher: Publisher::new(),
            stop: Arc::new(AtomicBool::new(false)),
            synthesis: Arc::default(),
            engines: Arc::default(),
            thread: Mutex::new(None),
        });
        let worker = Worker {
            store,
            finisher,
            library,
            clock,
            publisher: shared.publisher.clone(),
            stop: shared.stop.clone(),
            synthesis: shared.synthesis.clone(),
            engines: shared.engines.clone(),
        };
        let thread = thread::Builder::new()
            .name("attune-import".into())
            .spawn(move || worker.run(&inbox))?;
        *lock(&shared.thread) = Some(thread);
        Ok(Importer { shared })
    }

    /// Writes each import's outcomes and summary with `synthesis`, once
    /// there is one (the app makes it with the language model, later).
    pub fn with_synthesis(&self, synthesis: Synthesis) {
        *lock(&self.shared.synthesis) = Some(synthesis);
    }

    /// Names, in each imported recording's package, the final pass's
    /// engines `choices` hold as it is imported, as a recorded meeting's
    /// are named at Record. Without them the final pass runs Automatic.
    pub fn with_engines(&self, choices: EngineChoices) {
        *lock(&self.shared.engines) = Some(choices);
    }

    /// Queues `request`.
    pub fn import(&self, request: Request) {
        if let Some(jobs) = lock(&self.shared.jobs).as_ref() {
            // A stopped thread drops it: the app is quitting.
            jobs.send(request).ok();
        }
    }

    pub fn publisher(&self) -> &Publisher<ImportSnapshot> {
        &self.shared.publisher
    }

    /// Stops the thread, a decode between blocks, and waits for it.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        lock(&self.shared.jobs).take();
        if let Some(thread) = lock(&self.shared.thread).take() {
            // A panicked thread has nothing left to stop.
            drop(thread.join());
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Removes decodes a crash left in the meetings folder.
fn sweep(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(STAGING) {
            std::fs::remove_file(entry.path()).ok();
        }
    }
}

struct Worker {
    store: MeetingStore,
    finisher: Option<Finisher>,
    library: Option<Library>,
    clock: Arc<dyn Clock>,
    publisher: Publisher<ImportSnapshot>,
    stop: Arc<AtomicBool>,
    synthesis: Arc<Mutex<Option<Synthesis>>>,
    engines: Arc<Mutex<Option<EngineChoices>>>,
}

impl Worker {
    fn run(&self, inbox: &Receiver<Request>) {
        while let Ok(request) = inbox.recv() {
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            let result = match &request.what {
                What::Recordings { files, made } => self.recordings(files, *made, &request),
                What::Transcript(file) => self.transcript(file, &request),
            };
            if let Err(reason) = &result {
                eprintln!("attune-import: {reason}");
            }
            let latest = self.publisher.latest();
            self.publisher.publish(ImportSnapshot {
                working: None,
                last: Some(result),
                finished: latest.finished + 1,
                ..ImportSnapshot::default()
            });
        }
    }

    fn now(&self) -> Timestamp {
        Timestamp::from_system(self.clock.wall())
    }

    fn working(&self, what: &str, share: Option<u8>) {
        let latest = self.publisher.latest();
        self.publisher.publish(ImportSnapshot {
            working: Some((what.to_string(), share)),
            ..(*latest).clone()
        });
    }

    fn recordings(
        &self,
        files: &[PathBuf],
        made: Option<Timestamp>,
        request: &Request,
    ) -> Result<MeetingId, String> {
        let what = match files.len() {
            1 => "Importing the recording".to_string(),
            n => format!("Importing {n} recordings"),
        };
        self.working(&what, Some(0));
        let id = MeetingId::new();
        std::fs::create_dir_all(self.store.root())
            .map_err(|error| format!("{}: {error}", self.store.root().display()))?;
        let staged = self.store.root().join(format!("{STAGING}{}.wav", id.0));
        let mut shown = 0;
        attune_audio::import::decode(
            files,
            &staged,
            &mut |share| {
                let percent = (share * 100.0) as u8;
                if percent != shown {
                    shown = percent;
                    self.working(&what, Some(percent));
                }
            },
            &|| self.stop.load(Ordering::Acquire),
        )?;
        // Untitled on the card: named after the first file, as Hex names
        // an imported meeting.
        let mut setup = request.setup.clone();
        if setup.title.trim().is_empty() {
            setup.title = files
                .first()
                .and_then(|f| f.file_stem())
                .map(|stem| stem.to_string_lossy().trim().to_string())
                .unwrap_or_default();
        }
        if let Some(choices) = lock(&self.engines).as_ref() {
            setup.engines = Some(choices.get().for_import(setup.language));
        }
        let now = self.now();
        let made = self
            .store
            .import_recordings(id, made.unwrap_or(now), &staged, &setup, now);
        if let Err(error) = made {
            std::fs::remove_file(&staged).ok();
            return Err(error.to_string());
        }
        // Outcomes promised before the final pass can finish it.
        if let Some(synthesis) = lock(&self.synthesis).as_ref() {
            synthesis.mapped(id, request.brief.clone());
        }
        if let Some(finisher) = &self.finisher {
            finisher.finish(id, |_| {});
        }
        self.refresh();
        Ok(id)
    }

    fn transcript(&self, file: &Path, request: &Request) -> Result<MeetingId, String> {
        let name = file
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.working(&format!("Loading {name}"), None);
        let transcript = import::read(file)?;
        let id = MeetingId::new();
        self.store
            .import_transcript(id, &transcript, &request.setup, self.now())
            .map_err(|error| error.to_string())?;
        if let Some(synthesis) = lock(&self.synthesis).as_ref() {
            synthesis.mapped(id, request.brief.clone());
        }
        self.refresh();
        Ok(id)
    }

    fn refresh(&self) {
        if let Some(library) = &self.library {
            library.refresh();
        }
    }
}
