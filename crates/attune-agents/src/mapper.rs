//! Keeps the Live Map current while a meeting records: one background
//! thread, `attune-live-map`, reads the transcript the session publishes,
//! asks the local decision model (`H2O-Lightning-4B`, `POST /v1/systemone`)
//! about each settled passage via [`decision::Mapper`], saves topics and map
//! details in the meeting package, and publishes the map for the window.
//!
//! The thread owns its state, reads the published transcript rather than
//! the recorder's, and hands the window a fresh copy when it changes. Each
//! settled passage goes in its own `/v1/systemone`
//! request with the small `map` state; at Stop it drains any remaining
//! passages and asks for closing summaries and final topic titles. The
//! passages read without fillers and repeats
//! ([`attune_core::cleanup::readable`]), as the transcript shows them, so a
//! revision that only drops an "uh" is not news.
//!
//! After each reply, and once more when Stop's requests are done, it saves
//! the meeting's topics and the rest of its map (the loops it closed, the
//! themes, the agenda's progress) in its package (`topics.json`,
//! `MeetingStore::save_topics`), by stream time, so the saved meeting keeps
//! them once the final pass has replaced its transcript.
//!
//! A saved meeting that is continued is mapped from where it was: its saved
//! passages count as read, its saved topics stay first in what is saved and
//! shown, its loops left open stay in the outcomes' brief and the rest of
//! its map in `topics.json`, and the new loops are numbered after every
//! loop it kept.
//!
//! The person's changes to a loop ([`LiveMapper::edit_loop`]) show at
//! once: the window's thread applies each to the map last published and
//! publishes that, and this thread applies it to its own map before it next
//! publishes, both under one lock so neither publication leaves it out. The
//! loop is the person's from then on, leaving `OPEN ITEMS:` and `closes`.
//! A loop made an action item joins the outcomes' brief at Stop
//! ([`Brief::kept`]).
//!
//! With the Live Map off for a meeting ([`MeetingSetup::live_map`]) it asks
//! nothing and keeps no map, but still hands the meeting over at Stop.
//!
//! Once Stop's requests are done it hands what the meeting's outcomes need
//! and only it knows (the meeting type, the agenda, the loops still open)
//! to the synthesis that writes them after the final pass
//! ([`Synthesis::mapped`]), which waits for the Live Map's last loops.
//!
//! It never holds up the transcript: the session publishes whatever this
//! thread is doing, the model runs in its own process, and requests are
//! `Priority::Background`, behind anything someone is waiting for. A
//! request that fails (the model is not downloaded, the server is missing,
//! crashed or timed out) leaves the map as it was; its passage waits for
//! the next settled passage or Stop, and the snapshot says why the last one
//! failed.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::cleanup::readable;
use attune_core::outcomes::{Brief, LeftOpen, Outcome, OutcomeKind};
use attune_core::publish::{Publisher, Snapshot};
use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::speakers::with_names;
use attune_core::store::{self, MeetingStore};
use attune_core::topics::{self, MapDetails, Topic};
use attune_core::transcript::{MeetingId, Passage, PassageId, SpeakerId};

use crate::batch::LiveBatcher;
use crate::cancel::Cancel;
use crate::catalog::DecisionModel;
use crate::error::ModelError;
use crate::follow::{Follow, Started};
use crate::live_map::decision::{Mapper, PassageInput};
use crate::live_map::{LiveMap, LoopEdit, LoopStatus, view};
use crate::meeting::MeetingSetup;
use crate::server::{ModelServer, Priority};
use crate::synthesis::Synthesis;

mod on_demand;
mod saved;

pub use on_demand::{MapState, Mapping, MeetingMapper};
pub(crate) use saved::{map_saved, preview_request as preview_saved_map_request};

/// When topic summaries and names refresh.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// After this many new passages on a topic, refresh its summary and name.
    pub summary_cadence: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { summary_cadence: 3 }
    }
}

/// The map the window shows, published when it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MapSnapshot {
    pub revision: u64,
    /// The meeting mapped; `None` before the first one starts.
    pub meeting: Option<MeetingId>,
    pub setup: MeetingSetup,
    pub map: LiveMap,
    /// The meeting stopped recording: an agenda item not done is flagged.
    pub ended: bool,
    /// A request is running or waiting for the model.
    pub updating: bool,
    /// Why the last request failed, until one succeeds.
    pub failure: Option<String>,
    /// A continued meeting's saved topics, before the map's.
    pub earlier_topics: Vec<Topic>,
    /// The last passage the model finished mapping.
    pub last_mapped: Option<PassageId>,
}

impl MapSnapshot {
    /// The meeting's topics placed on `passages` (the session's): a
    /// continued meeting's saved ones, then the map's ([`view::topics`]).
    pub fn topics(&self, passages: &[Passage]) -> Vec<Topic> {
        let mut topics = self.earlier_topics.clone();
        topics.extend(view::topics(&self.map, passages));
        topics
    }
}

impl Snapshot for MapSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        MapSnapshot {
            revision: other.revision,
            ..self.clone()
        } == *other
    }
}

/// The Live Map's thread. Dropping it stops the thread and cancels a
/// request in flight.
pub struct LiveMapper {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    follow: Arc<Follow>,
    publisher: Publisher<MapSnapshot>,
    cancel: Cancel,
    /// The person's loop edits the thread has still to apply. Held while
    /// either side publishes, so each publication has every edit.
    edits: Mutex<Vec<Edit>>,
}

/// A loop edit for a meeting.
struct Edit {
    meeting: MeetingId,
    id: String,
    edit: LoopEdit,
}

impl Shared {
    fn edits(&self) -> MutexGuard<'_, Vec<Edit>> {
        self.edits.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Publishes `meeting`'s map with the edits still waiting applied.
    fn publish(&self, meeting: &mut Meeting) {
        let mut edits = self.edits();
        let Some(id) = meeting.snapshot.meeting else {
            self.publisher.publish(meeting.snapshot.clone());
            return;
        };
        // An edit for another meeting has nothing left to change.
        for edit in edits.drain(..).filter(|edit| edit.meeting == id) {
            meeting.edit(&edit.id, edit.edit);
        }
        self.publisher.publish(meeting.snapshot.clone());
    }
}

/// What the Live Map thread needs to ask the decision model.
pub struct Model {
    pub server: Arc<ModelServer>,
    pub timing: Timing,
}

impl LiveMapper {
    /// Starts the thread, which maps every meeting `session` publishes and
    /// saves each one's topics in its package in `store`, when meetings are
    /// saved, and hands each meeting to `synthesis` once Stop's requests
    /// are done.
    pub fn spawn(
        session: &session::Publisher,
        model: Model,
        store: Option<MeetingStore>,
        synthesis: Option<Synthesis>,
    ) -> std::io::Result<LiveMapper> {
        Self::spawn_inner(session, model, None, store, synthesis)
    }

    /// Starts the Live Map worker sharing `batcher` with sibling live workers.
    pub fn spawn_with_batcher(
        session: &session::Publisher,
        model: Model,
        batcher: LiveBatcher,
        store: Option<MeetingStore>,
        synthesis: Option<Synthesis>,
    ) -> std::io::Result<LiveMapper> {
        Self::spawn_inner(session, model, Some(batcher), store, synthesis)
    }

    fn spawn_inner(
        session: &session::Publisher,
        model: Model,
        batcher: Option<LiveBatcher>,
        store: Option<MeetingStore>,
        synthesis: Option<Synthesis>,
    ) -> std::io::Result<LiveMapper> {
        let shared = Arc::new(Shared {
            follow: Follow::new(session),
            publisher: Publisher::new(),
            cancel: Cancel::new(),
            edits: Mutex::new(Vec::new()),
        });
        let worker = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("attune-live-map".into())
            .spawn(move || Worker::new(worker, model, batcher, store, synthesis).run())?;
        Ok(LiveMapper {
            shared,
            worker: Some(worker),
        })
    }

    /// The type and agenda the next meeting to start is mapped with, until
    /// set again.
    pub fn set_next(&self, setup: MeetingSetup) {
        self.shared.follow.set_next(setup);
    }

    pub fn publisher(&self) -> &Publisher<MapSnapshot> {
        &self.shared.publisher
    }

    /// The person closes, reopens or removes loop `id` of `meeting`'s map,
    /// or makes it an action item, while the meeting records. Published at
    /// once with the edit; the thread applies it to its mapper before the
    /// next request. Ignored once the meeting has stopped, and for a loop
    /// the map does not have.
    pub fn edit_loop(&self, meeting: MeetingId, id: &str, edit: LoopEdit) {
        let mut edits = self.shared.edits();
        let latest = self.shared.publisher.latest();
        if latest.meeting != Some(meeting) || latest.ended {
            return;
        }
        let mut shown = (*latest).clone();
        if !shown.map.edit(id, edit) {
            return;
        }
        edits.push(Edit {
            meeting,
            id: id.to_string(),
            edit,
        });
        self.shared.publisher.publish(shown);
    }
}

impl Drop for LiveMapper {
    fn drop(&mut self) {
        self.shared.follow.close();
        self.shared.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}

/// A passage the map can cite: settled, so its words and speaker hold.
#[derive(Clone, Debug, PartialEq)]
struct Known {
    id: PassageId,
    speaker: Option<SpeakerId>,
    text: String,
}

/// One meeting being mapped.
struct Meeting {
    snapshot: MapSnapshot,
    decision: Mapper,
    /// Settled passages, in meeting order.
    known: Vec<Known>,
    /// Every passage, as the session last published them.
    passages: Arc<[Passage]>,
    /// Current speaker names from the session, substituted into saved topics.
    speaker_names: Arc<BTreeMap<SpeakerId, String>>,
    /// What the mapper last saw of each passage: its speaker and text.
    sent: HashMap<PassageId, (Option<SpeakerId>, String)>,
    pending: VecDeque<PassageId>,
    /// How many passages had settled when a request last failed: the next
    /// goes once more have, or at Stop.
    failed_at: Option<usize>,
    prewarmed: bool,
    /// Stop's last requests are done; nothing more is asked.
    finished: bool,
    /// A continued meeting's brief as saved, whose loops left open stay.
    earlier_brief: Option<Brief>,
    /// A continued meeting's rest of the map as saved, which stays.
    earlier_details: MapDetails,
    /// Loops the person made action items, in the order they did.
    action_items: Vec<String>,
}

struct Worker {
    shared: Arc<Shared>,
    model: Model,
    batcher: Option<LiveBatcher>,
    store: Option<MeetingStore>,
    synthesis: Option<Synthesis>,
    meeting: Option<Meeting>,
}

impl Worker {
    fn new(
        shared: Arc<Shared>,
        model: Model,
        batcher: Option<LiveBatcher>,
        store: Option<MeetingStore>,
        synthesis: Option<Synthesis>,
    ) -> Worker {
        Worker {
            shared,
            model,
            batcher,
            store,
            synthesis,
            meeting: None,
        }
    }

    /// Saves the meeting's topics and the rest of its map as the map and
    /// the transcript have them now. A failure only costs the saved copy;
    /// the window shows the map.
    fn save_topics(&self) {
        let (Some(store), Some(meeting)) = (&self.store, &self.meeting) else {
            return;
        };
        let Some(id) = meeting.snapshot.meeting else {
            return;
        };
        let mut topics = meeting.snapshot.topics(&meeting.passages);
        let name = |s: SpeakerId| {
            meeting
                .speaker_names
                .get(&s)
                .cloned()
                .unwrap_or_else(|| s.to_string())
        };
        for topic in &mut topics {
            topic.label = with_names(&topic.label, name);
            topic.summary = topic.summary.as_deref().map(|s| with_names(s, name));
        }
        if let Err(error) = store.save_topics(id, &topics, &meeting.details()) {
            eprintln!("attune-live-map: the topics were not saved: {error}");
        }
    }

    /// Whether a pending passage can be sent immediately without waiting for
    /// a new session publication.
    fn has_work(&self) -> bool {
        let Some(meeting) = &self.meeting else {
            return false;
        };
        !meeting.finished
            && !meeting.pending.is_empty()
            && (meeting.snapshot.ended || meeting.failed_at != Some(meeting.known.len()))
    }

    fn run(mut self) {
        loop {
            let tick = if self.has_work() {
                Duration::ZERO
            } else {
                Duration::from_secs(1)
            };
            let Some((session, setup)) = self.shared.follow.wait(tick) else {
                return;
            };
            if let Some(started) = setup {
                self.meeting = Some(Meeting::new(
                    &session,
                    started,
                    self.store.as_ref(),
                    self.model.timing,
                ));
            }
            let Some(meeting) = &mut self.meeting else {
                continue;
            };
            if meeting.finished {
                continue;
            }
            meeting.ingest(&session);
            if !meeting.prewarmed
                && meeting.snapshot.setup.live_map
                && session.phase == Phase::Recording
                && self.model.server.installed(DecisionModel::H2OLightning4B)
            {
                meeting.prewarmed = true;
                self.model.server.prewarm(DecisionModel::H2OLightning4B);
            }
            self.shared.publish(meeting);
            if meeting.snapshot.ended {
                self.finish();
            } else if self.has_work() {
                self.send_next();
            }
        }
    }

    /// Stop: drain any remaining settled passages, then ask for closing
    /// summaries and final topic names, save, and hand the brief to synthesis.
    fn finish(&mut self) {
        while self.meeting.as_ref().is_some_and(|m| !m.pending.is_empty()) {
            if !self.send_next() {
                break;
            }
        }
        if self
            .meeting
            .as_ref()
            .is_some_and(|m| m.snapshot.setup.live_map)
        {
            self.send_finish();
        }
        // The last passages' final times, whatever Stop's requests did.
        // Saved before the last publication, as `send_next` saves before its own.
        self.save_topics();
        if let Some(meeting) = &mut self.meeting {
            meeting.finished = true;
            self.shared.publish(meeting);
        }
        if let (Some(synthesis), Some(meeting)) = (&self.synthesis, &self.meeting)
            && let Some(id) = meeting.snapshot.meeting
            && !meeting.passages.is_empty()
        {
            synthesis.mapped(id, meeting.brief());
        }
    }

    /// Sends one waiting passage to the decision model. Returns `true` when
    /// the request succeeded (or the passage was empty), `false` on failure.
    fn send_next(&mut self) -> bool {
        let Some(meeting) = &mut self.meeting else {
            return false;
        };
        let Some(id) = meeting.pending.pop_front() else {
            return false;
        };
        if !meeting.needs_request(id) {
            return meeting
                .ask_one(&self.model.server, None, &self.shared.cancel, id)
                .is_ok();
        }
        meeting.snapshot.updating = true;
        self.shared.publish(meeting);
        let result = meeting.ask_one(
            &self.model.server,
            self.batcher.as_ref(),
            &self.shared.cancel,
            id,
        );
        let answered = result.is_ok();
        meeting.snapshot.updating = false;
        if answered {
            meeting.snapshot.last_mapped = Some(id);
            meeting.failed_at = None;
            self.save_topics();
        } else {
            meeting.failed_at = Some(meeting.known.len());
        }
        if let Some(meeting) = &mut self.meeting {
            self.shared.publish(meeting);
        }
        answered
    }

    /// Stop's closing summaries and final topic titles.
    fn send_finish(&mut self) {
        let Some(meeting) = &mut self.meeting else {
            return;
        };
        meeting.snapshot.last_mapped = None;
        meeting.snapshot.updating = true;
        self.shared.publish(meeting);
        let answered = meeting
            .finish_map(&self.model.server, &self.shared.cancel)
            .is_ok();
        meeting.snapshot.updating = false;
        if answered {
            self.save_topics();
        }
        if let Some(meeting) = &mut self.meeting {
            self.shared.publish(meeting);
        }
    }
}

impl Meeting {
    /// A meeting that started as `session` published it; a continued one's
    /// saved passages, topics and brief are read already.
    fn new(
        session: &SessionSnapshot,
        started: Started,
        store: Option<&MeetingStore>,
        timing: Timing,
    ) -> Meeting {
        let Started { setup, earlier } = started;
        let folder = match (store, session.meeting) {
            (Some(store), Some(id)) if !earlier.is_empty() => Some(store.folder(id)),
            _ => None,
        };
        let sent = earlier
            .iter()
            .map(|p| (p.id, (p.speaker, readable(&p.text()))))
            .collect();
        let mut decision = Mapper::new(
            session.language,
            setup.meeting_type.clone(),
            setup.agenda.clone(),
            Vec::new(),
            timing.summary_cadence,
        );
        decision.set_speaker_names(confirmed_speaker_names(session));
        let map = decision.map().clone();
        Meeting {
            snapshot: MapSnapshot {
                revision: 0,
                meeting: session.meeting,
                map,
                setup,
                ended: false,
                updating: false,
                failure: None,
                earlier_topics: folder
                    .as_deref()
                    .map(store::read_topics)
                    .unwrap_or_default(),
                last_mapped: None,
            },
            decision,
            earlier_brief: folder
                .as_deref()
                .and_then(store::read_outcomes)
                .map(|outcomes| outcomes.brief),
            earlier_details: folder
                .as_deref()
                .map(store::read_map_details)
                .unwrap_or_default(),
            known: Vec::new(),
            passages: Arc::from([]),
            speaker_names: session.speaker_names.clone(),
            sent,
            pending: VecDeque::new(),
            failed_at: None,
            prewarmed: false,
            finished: false,
            action_items: Vec::new(),
        }
    }

    /// The person's `edit` of loop `id`: applied to the mapper and snapshot,
    /// and an action item remembered for the brief.
    fn edit(&mut self, id: &str, edit: LoopEdit) {
        if !self.decision.edit_loop(id, edit) {
            return;
        }
        self.snapshot.map = self.decision.map().clone();
        if edit == LoopEdit::ActionItem && !self.action_items.iter().any(|a| a == id) {
            self.action_items.push(id.to_string());
        }
    }

    /// Whether asking the model about `id` will send a request rather than
    /// updating local state alone.
    fn needs_request(&self, id: PassageId) -> bool {
        let Some(k) = self.known.iter().find(|k| k.id == id) else {
            return false;
        };
        self.decision.needs_request(&PassageInput {
            id: k.id,
            speaker: k.speaker,
            text: k.text.clone(),
        })
    }

    /// Asks the decision model about one passage `id` and syncs the snapshot.
    /// A failure leaves the map as it was and puts `id` back at the front of
    /// `pending`, with the reason in the snapshot.
    fn ask_one(
        &mut self,
        server: &ModelServer,
        batcher: Option<&LiveBatcher>,
        cancel: &Cancel,
        id: PassageId,
    ) -> Result<(), ModelError> {
        let Some(k) = self.known.iter().find(|k| k.id == id).cloned() else {
            return Ok(());
        };
        let input = PassageInput {
            id: k.id,
            speaker: k.speaker,
            text: k.text.clone(),
        };
        let mut first_call = true;
        let result = self.decision.add_passage(input, &mut |request| {
            if first_call && let Some(batcher) = batcher {
                first_call = false;
                batcher.decide(id, request, cancel)
            } else {
                server.decide(
                    DecisionModel::H2OLightning4B,
                    Priority::Background,
                    request,
                    cancel,
                )
            }
        });
        match result {
            Ok(_) => {
                self.refresh_topic_prose(server, cancel, false);
                self.sent.insert(k.id, (k.speaker, k.text));
                self.snapshot.map = self.decision.map().clone();
                self.snapshot.failure = None;
                Ok(())
            }
            Err(error @ (ModelError::Cancelled | ModelError::Closed)) => Err(error),
            Err(error) => {
                eprintln!("attune-live-map: {error}");
                if !self.pending.contains(&id) {
                    self.pending.push_front(id);
                }
                self.snapshot.failure = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Stop's closing summaries and final topic names.
    fn finish_map(&mut self, server: &ModelServer, cancel: &Cancel) -> Result<(), ModelError> {
        self.refresh_topic_prose(server, cancel, true);
        let result = self.decision.finish(&mut |request| {
            server.decide(
                DecisionModel::H2OLightning4B,
                Priority::Background,
                request,
                cancel,
            )
        });
        match result {
            Ok(_) => {
                self.snapshot.map = self.decision.map().clone();
                self.snapshot.failure = None;
                Ok(())
            }
            Err(error @ (ModelError::Cancelled | ModelError::Closed)) => Err(error),
            Err(error) => {
                eprintln!("attune-live-map: {error}");
                self.snapshot.failure = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Best-effort abstractive titles and live 1-sentence topic summaries using
    /// the resident decision model's `/v1/chat/completions` endpoint (enabled by
    /// `0002-h2o-lightning-text-generation.patch`). Failures are ignored so
    /// unpatched servers and decision-only fakes fall back to `topic_nlp`.
    fn refresh_topic_prose(&mut self, server: &ModelServer, cancel: &Cancel, final_pass: bool) {
        let count = self.decision.map().topics.len();
        for topic_index in 0..count {
            let Some(request) = self.decision.topic_prose_request(topic_index, final_pass) else {
                continue;
            };
            if let Ok(reply) = server.complete(
                DecisionModel::H2OLightning4B,
                Priority::Background,
                &request,
                cancel,
                &mut |_| {},
            ) {
                self.decision.apply_topic_prose(topic_index, &reply.text);
            }
        }
    }

    /// Takes the settled passages of `session`: every passage but the last
    /// while recording, since the last one may still grow, and only once
    /// its words are final and its speaker known; every passage once the
    /// meeting has stopped. A passage new or changed since the model saw it
    /// waits for its request.
    fn ingest(&mut self, session: &SessionSnapshot) {
        if session.meeting != self.snapshot.meeting {
            return;
        }
        let ended = matches!(
            session.phase,
            Phase::Finalizing | Phase::Saved | Phase::Failed(_)
        );
        self.snapshot.ended = ended;
        self.passages = Arc::clone(&session.passages);
        self.speaker_names = session.speaker_names.clone();
        self.decision
            .set_speaker_names(confirmed_speaker_names(session));
        let count = session.passages.len();
        self.known = session
            .passages
            .iter()
            .enumerate()
            .filter(|(index, p)| {
                ended || (index + 1 < count && !p.is_draft() && p.speaker.is_some())
            })
            .map(|(_, p)| known(p))
            .collect();
        if !self.snapshot.setup.live_map {
            return;
        }
        for passage in &self.known {
            let seen = self.sent.get(&passage.id);
            let same = seen.is_some_and(|(speaker, text)| {
                *speaker == passage.speaker && *text == passage.text
            });
            if !same && !self.pending.contains(&passage.id) {
                self.pending.push_back(passage.id);
            }
        }
    }

    /// What the meeting's outcomes need from the map: the type, the agenda,
    /// and each loop still open or parked, by the start of the passages
    /// that raised it.
    fn brief(&self) -> Brief {
        let start = |id: &PassageId| self.start(*id);
        let brief = Brief {
            open_loops: self
                .snapshot
                .map
                .unresolved_loops()
                .map(|open| LeftOpen {
                    id: self.kept_id(&open.id),
                    kind: open.kind,
                    text: open.text.clone(),
                    raised: open.passages.iter().filter_map(start).collect(),
                })
                .filter(|open| !open.raised.is_empty())
                .collect(),
            kept: self
                .action_items
                .iter()
                .filter_map(|id| self.snapshot.map.loops.iter().find(|l| l.id == *id))
                .filter_map(|made| {
                    let evidence: Vec<_> = made.passages.iter().filter_map(start).collect();
                    let mut outcome = Outcome::found(
                        OutcomeKind::ActionItem,
                        made.action_item(),
                        None,
                        None,
                        evidence,
                    );
                    outcome.edited = true;
                    (!outcome.evidence.is_empty()).then_some(outcome)
                })
                .collect(),
            ..self.snapshot.setup.brief(false)
        };
        match &self.earlier_brief {
            Some(earlier) => continued(earlier, brief),
            None => brief,
        }
    }

    /// Where passage `id` starts.
    fn start(&self, id: PassageId) -> Option<attune_core::time::StreamTime> {
        self.passages.iter().find(|p| p.id == id).map(|p| p.start)
    }

    /// The ID loop `id` of the map is kept under: on a continued meeting,
    /// numbered after every loop kept before, open or closed, in the order
    /// the map raised them, so no two kept loops share one.
    fn kept_id(&self, id: &str) -> String {
        let earlier = self
            .earlier_brief
            .iter()
            .flat_map(|brief| brief.open_loops.iter().map(|l| l.id.as_str()))
            .chain(
                self.earlier_details
                    .closed_loops
                    .iter()
                    .map(|l| l.id.as_str()),
            )
            .filter_map(|id| id.strip_prefix('L')?.parse::<usize>().ok())
            .max();
        let at = self.snapshot.map.loops.iter().position(|l| l.id == id);
        match (earlier, at) {
            (Some(highest), Some(at)) => format!("L{}", highest + 1 + at),
            _ => id.to_string(),
        }
    }

    /// The rest of the map as the package keeps it (`topics.json`): the
    /// loops closed, the themes and the agenda's progress, each citation as
    /// its passage's start; a continued meeting's earlier ones first.
    fn details(&self) -> MapDetails {
        let starts = |ids: &[PassageId]| -> Vec<attune_core::time::StreamTime> {
            ids.iter().filter_map(|id| self.start(*id)).collect()
        };
        let map = &self.snapshot.map;
        let now = MapDetails {
            closed_loops: map
                .loops
                .iter()
                .filter(|l| l.status == LoopStatus::Closed)
                .map(|l| topics::ClosedLoop {
                    id: self.kept_id(&l.id),
                    kind: l.kind,
                    text: l.text.clone(),
                    raised: starts(&l.passages),
                    outcome: l.outcome.clone(),
                    closed: starts(&l.closing),
                    by_person: l.edited,
                })
                .filter(|l| !l.raised.is_empty())
                .collect(),
            themes: map
                .themes
                .iter()
                .map(|t| topics::Theme {
                    id: t.id.clone(),
                    text: t.text.clone(),
                    said: starts(&t.passages),
                })
                .filter(|t| !t.said.is_empty())
                .collect(),
            agenda: map
                .agenda
                .iter()
                .map(|a| topics::AgendaProgress {
                    id: a.id.clone(),
                    discussed: starts(&a.discussed),
                    done: starts(&a.done),
                })
                .filter(|a| !a.discussed.is_empty() || !a.done.is_empty())
                .collect(),
        };
        MapDetails::continued(&self.earlier_details, now)
    }
}

/// A continued meeting's brief: the loops it left open, then the new
/// ones (numbered after every loop kept, [`Meeting::kept_id`]); its agenda
/// when the new part has none; its summary format.
fn continued(earlier: &Brief, mut brief: Brief) -> Brief {
    let mut open_loops = earlier.open_loops.clone();
    open_loops.append(&mut brief.open_loops);
    brief.open_loops = open_loops;
    brief.summary_format = earlier.summary_format.clone();
    if brief.agenda.is_empty() {
        brief.agenda = earlier.agenda.clone();
    }
    brief
}

fn known(passage: &Passage) -> Known {
    Known {
        id: passage.id,
        speaker: passage.speaker,
        text: readable(&passage.text()),
    }
}

/// Only user-confirmed speaker names (absent from `speaker_name_confidence`).
/// Unconfirmed auto-detected guesses are omitted so tentative labels never
/// shift task ownership or churn prompts mid-meeting.
fn confirmed_speaker_names(session: &SessionSnapshot) -> BTreeMap<SpeakerId, String> {
    session
        .speaker_names
        .iter()
        .filter(|(id, _)| !session.speaker_name_confidence.contains_key(id))
        .map(|(id, name)| (*id, name.clone()))
        .collect()
}
