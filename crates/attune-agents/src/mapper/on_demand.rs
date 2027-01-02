//! Map Meeting: a saved meeting that no Live Map heard (recorded or
//! imported with the Live Map off, or before there was one) is mapped from
//! its saved passages when the person asks, on a thread of its own,
//! `attune-map-meeting`, one meeting at a time. Map Again is the same on a
//! meeting that has a map: the new one replaces it whole.
//!
//! The passages go to the model as the Live Map reads a meeting at Stop
//! (`map_saved`, which maps an import before its outcomes): in meeting
//! order, as many at a time as one Live Map request takes, the topics'
//! summaries every few requests and at the end. A request that fails is
//! tried once more; then the mapping stops. Unlike `map_saved`, which keeps
//! what was mapped so the outcomes can go on, Map Meeting saves only a whole
//! map: a failure or a cancel leaves the meeting as it was. Saved, the
//! meeting keeps its topics and the rest of its map in `topics.json`, and
//! the loops left open in its outcomes' brief (`Brief::open_loops`), as a
//! meeting the Live Map heard does; its transcript and its outcomes are
//! not touched.
//!
//! [`MeetingMapper::publisher`] says how far it has come, for the window.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use attune_core::meeting::{Origin, SavedMeeting};
use attune_core::outcomes::LeftOpen;
use attune_core::publish::{Publisher, Snapshot};
use attune_core::store::{MeetingStore, StoreError};
use attune_core::topics::{MapDetails, Topic};
use attune_core::transcript::{MeetingId, PassageId};

use super::saved::{Asked, MAX_PENDING, SUMMARY_CADENCE, SavedMap};
use crate::cancel::Cancel;
use crate::catalog::{BuiltInModel, ChosenModel};
use crate::error::ModelError;
use crate::live_map::prompts::Profile;
use crate::meeting::MeetingSetup;
use crate::server::ModelServer;

/// What Map Meeting is doing, published when it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mapping {
    pub revision: u64,
    pub state: MapState,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum MapState {
    /// Nothing asked, or the last mapping was cancelled.
    #[default]
    Idle,
    /// Mapping `meeting`: the share of its passages read, 0 to 1.
    Working { meeting: MeetingId, share: f32 },
    /// `meeting`'s map is saved.
    Mapped(MeetingId),
    /// `meeting` could not be mapped, and why; it is as it was.
    Failed { meeting: MeetingId, reason: String },
}

impl Snapshot for Mapping {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.state == other.state
    }
}

/// Map Meeting's thread, started for each meeting asked. Cloning shares it;
/// dropping the last handle cancels a mapping under way and waits for its
/// worker thread to finish.
#[derive(Clone)]
pub struct MeetingMapper {
    handle: Arc<Handle>,
}

/// Owned only by external [`MeetingMapper`] handles (never by the worker
/// thread), so dropping the last handle cancels any in-flight mapping and joins
/// spawned worker threads before returning.
struct Handle {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

struct Shared {
    server: Arc<ModelServer>,
    model: ChosenModel,
    store: MeetingStore,
    publisher: Publisher<Mapping>,
    job: Mutex<Job>,
}

/// The mapping under way: its number, counting from 1, and its cancel.
#[derive(Default)]
struct Job {
    number: u64,
    cancel: Option<Cancel>,
}

impl Shared {
    fn job(&self) -> MutexGuard<'_, Job> {
        self.job.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Publishes `state` for job `number`, unless it was cancelled or
    /// another has started since; `last` ends it.
    fn publish(&self, number: u64, state: MapState, last: bool) {
        let mut job = self.job();
        let current = job.number == number
            && job
                .cancel
                .as_ref()
                .is_some_and(|cancel| !cancel.is_cancelled());
        if !current {
            return;
        }
        if last {
            job.cancel = None;
        }
        self.publisher.publish(Mapping { revision: 0, state });
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(cancel) = self.shared.job().cancel.take() {
            cancel.cancel();
        }
        let threads: Vec<JoinHandle<()>> = self
            .threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for thread in threads {
            thread.join().ok();
        }
    }
}

impl MeetingMapper {
    /// Maps meetings in `store` with `model` (as chosen when each mapping
    /// starts) on `server`, when asked.
    pub fn new(
        server: Arc<ModelServer>,
        model: impl Into<ChosenModel>,
        store: MeetingStore,
    ) -> Self {
        MeetingMapper {
            handle: Arc::new(Handle {
                shared: Arc::new(Shared {
                    server,
                    model: model.into(),
                    store,
                    publisher: Publisher::new(),
                    job: Mutex::new(Job::default()),
                }),
                threads: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn publisher(&self) -> &Publisher<Mapping> {
        &self.handle.shared.publisher
    }

    /// Maps `meeting` in the background, publishing how far it has come.
    /// False, starting nothing, while another meeting is being mapped, for
    /// a read-only meeting (its package is never written), for one with no
    /// passages, and when the thread cannot start.
    pub fn map(&self, meeting: Arc<SavedMeeting>) -> bool {
        if meeting.origin != Origin::Attune || meeting.passages().is_empty() {
            return false;
        }
        let mut job = self.handle.shared.job();
        if job.cancel.is_some() {
            return false;
        }
        let cancel = Cancel::new();
        job.number += 1;
        job.cancel = Some(cancel.clone());
        let number = job.number;
        let id = meeting.id;
        self.handle.shared.publisher.publish(Mapping {
            revision: 0,
            state: MapState::Working {
                meeting: id,
                share: 0.0,
            },
        });
        drop(job);
        // Reap any finished prior worker threads before spawning a new one.
        {
            let mut threads = self
                .handle
                .threads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut still_running = Vec::with_capacity(threads.len());
            for thread in threads.drain(..) {
                if thread.is_finished() {
                    thread.join().ok();
                } else {
                    still_running.push(thread);
                }
            }
            *threads = still_running;
        }
        let shared = Arc::clone(&self.handle.shared);
        let started = thread::Builder::new()
            .name("attune-map-meeting".into())
            .spawn(move || run(&shared, number, &cancel, &meeting));
        match started {
            Ok(thread) => {
                self.handle
                    .threads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(thread);
                true
            }
            Err(error) => {
                let reason = format!("the mapping could not start: {error}");
                self.handle.shared.publish(
                    number,
                    MapState::Failed {
                        meeting: id,
                        reason,
                    },
                    true,
                );
                false
            }
        }
    }

    /// Stops the mapping under way, saving nothing: the meeting stays as
    /// it was, and the state is [`MapState::Idle`] at once.
    pub fn cancel(&self) {
        let mut job = self.handle.shared.job();
        if let Some(cancel) = job.cancel.take() {
            cancel.cancel();
            self.handle.shared.publisher.publish(Mapping {
                revision: 0,
                state: MapState::Idle,
            });
        }
    }
}

fn run(shared: &Shared, number: u64, cancel: &Cancel, meeting: &SavedMeeting) {
    let id = meeting.id;
    let mapped = map_meeting(
        &shared.server,
        shared.model.get(),
        cancel,
        meeting,
        &mut |share| {
            let state = MapState::Working { meeting: id, share };
            shared.publish(number, state, false);
        },
    );
    let state = match mapped {
        // A cancel is published by `cancel`; a closed server is a quit.
        Err(ModelError::Cancelled | ModelError::Closed) => MapState::Idle,
        _ if cancel.is_cancelled() => return,
        Err(error) => MapState::Failed {
            meeting: id,
            reason: error.to_string(),
        },
        Ok(map) => match save(&shared.store, id, map) {
            Ok(()) => MapState::Mapped(id),
            Err(error) => MapState::Failed {
                meeting: id,
                reason: format!("the map could not be saved: {error}"),
            },
        },
    };
    shared.publish(number, state, true);
}

/// A meeting's whole map, to save.
struct MeetingMap {
    topics: Vec<Topic>,
    details: MapDetails,
    open_loops: Vec<LeftOpen>,
}

/// Saves `map` as meeting `id`'s, replacing any map it had: the loops left
/// open in its outcomes' brief first (when it has outcomes), then its
/// topics, so a failure between leaves it with the topics it had (none
/// for Map Meeting), still offering to map it.
fn save(store: &MeetingStore, id: MeetingId, map: MeetingMap) -> Result<(), StoreError> {
    let MeetingMap {
        topics,
        details,
        open_loops,
    } = map;
    store.update_outcomes(id, None, |outcomes| {
        let mut outcomes = outcomes?;
        outcomes.brief.open_loops = open_loops;
        // Mapped now: writing its outcomes again does not map it again.
        outcomes.brief.unmapped = false;
        Some(outcomes)
    })?;
    store.save_topics(id, &topics, &details)
}

/// Maps `source` whole, its type and agenda as it keeps them,
/// telling `progress` the share of its passages read; any request that
/// fails twice fails it.
fn map_meeting(
    server: &ModelServer,
    model: BuiltInModel,
    cancel: &Cancel,
    source: &SavedMeeting,
    progress: &mut dyn FnMut(f32),
) -> Result<MeetingMap, ModelError> {
    let asked = Asked {
        server,
        model,
        profile: Profile::of(model),
        cancel,
    };
    let mut meeting = SavedMap::new(
        MeetingSetup::from_brief(&source.brief),
        source.language,
        source.passages().into(),
        source.speaker_names.clone(),
    );
    let mut waiting = std::mem::take(&mut meeting.pending);
    let total = waiting.len().max(1);
    progress(0.0);
    while !waiting.is_empty() {
        let batch: Vec<PassageId> = waiting.drain(..MAX_PENDING.min(waiting.len())).collect();
        let summaries = if meeting.completed % SUMMARY_CADENCE == SUMMARY_CADENCE - 1 {
            meeting.summaries_due()
        } else {
            Vec::new()
        };
        ask_twice(&mut meeting, &asked, &batch, &summaries)?;
        progress((total - waiting.len()) as f32 / total as f32);
    }
    // Every topic that grew gets its summary, as at Stop.
    let due = meeting.summaries_due();
    if !due.is_empty() {
        ask_twice(&mut meeting, &asked, &[], &due)?;
    }
    Ok(MeetingMap {
        topics: meeting.topics(),
        details: meeting.details(),
        open_loops: meeting.brief().open_loops,
    })
}

/// One request, tried once more when it fails for any reason but a cancel.
fn ask_twice(
    meeting: &mut SavedMap,
    asked: &Asked<'_>,
    batch: &[PassageId],
    summaries: &[String],
) -> Result<(), ModelError> {
    match meeting.ask(asked, batch.to_vec(), summaries) {
        Err(ModelError::Cancelled | ModelError::Closed) | Ok(()) => {}
        Err(_) => {
            // `ask` put the batch back to wait; this asks for it again.
            meeting.pending.clear();
            return meeting.ask(asked, batch.to_vec(), summaries);
        }
    }
    if asked.cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    Ok(())
}
