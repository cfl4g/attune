//! After a meeting: its outcomes and its summary, written by the local
//! model once the final transcript is in, on one background thread,
//! `attune-synthesis`: one model for a meeting's post-meeting passes, run
//! in the background, with the result or the reason it failed recorded in
//! the meeting's folder, never retried on its own.
//!
//! Two things must have happened before a meeting's passes run, in either
//! order:
//!
//! - **The Live Map has finished it** ([`Synthesis::mapped`]): its last
//!   requests after Stop are done, and it hands over the meeting type, the
//!   agenda and the loops still open. They are saved at once in the
//!   package's `outcomes.json` as [`Progress::Pending`].
//! - **The final pass has saved it** ([`Synthesis::finalized`], from
//!   `Finisher::on_saved`): the transcript is final, or the final pass
//!   failed and the live one stays.
//!
//! Then two requests at `Priority::Background`: the outcomes
//! ([`outcomes`]), and the summary under the type's sections, given those
//! outcomes ([`summary`]). The result, or why it could not be written,
//! replaces the pending file; the library reads it like the topics. A quit
//! in between leaves it pending, and [`Synthesis::recover`] at the next
//! launch picks it up.
//!
//! Both requests carry the person's notes as their own remarks, marked as
//! such ([`outcomes::notes`]): an action item typed as a note becomes an
//! outcome citing it, and the summary can draw on them.
//!
//! A meeting too long for one outcome request is read in parts instead
//! ([`parts`]): a request per part, each with the notes typed during it,
//! saving how far it has got as [`Progress::Writing`]; one that merges what
//! the parts found more than once; and the summary from the parts'
//! summaries. A part that fails leaves the others' outcomes, with what is
//! missing said in [`Written::missing`]. A meeting that fits sends the two
//! requests it always did.
//!
//! The summary is written in the format the brief names
//! ([`Brief::summary_format`]). The person can choose another for a
//! meeting whose outcomes are written ([`Synthesis::summarize`]): only the
//! summary is written again, from the transcript, or for a long meeting
//! from the parts' summaries kept with the outcomes
//! ([`Written::parts`]), so the outcomes, and what the person did to them,
//! stay as they are. A quit in between leaves the format asked for and the
//! summary's apart, and [`Synthesis::recover`] writes it at the next
//! launch; a failure keeps the summary there was and says why
//! ([`Written::summary_failed`]).
//!
//! Each summary written (the first, in a new format, or with the outcomes
//! written again) becomes the meeting's current summary, a new version
//! after those it had ([`MeetingOutcomes::summaries`]), dated by the
//! clock the thread is given: the one before, the person's edits
//! included, stays among the earlier versions. Writing the outcomes again
//! starts from pending and keeps the versions.
//!
//! A meeting imported with the Live Map on, which no Live Map heard, is
//! mapped first ([`Brief::unmapped`]): its saved passages go to the model
//! as the Live Map would read them at Stop, its topics are saved after each
//! reply, and the loops it leaves open join the brief.
//!
//! The person can also ask for them on any saved meeting whose transcript
//! is final ([`Synthesis::generate`]):
//! again after they were written or failed, or for the first time on a
//! meeting that never had them, such as an old Swift Attune one. The
//! outcomes the person made or changed survive: the pending file carries
//! them in its brief ([`Brief::kept`]), and the new outcomes are merged
//! with them (`attune_core::outcomes::merge`). A Swift
//! meeting's transcript is read from its package, which is never written;
//! its outcomes go in a folder of their own in the meetings folder
//! ([`Brief::swift_package`]).

pub mod outcomes;
pub mod parts;
pub mod speaker_names;
pub mod summary;
pub mod title;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use attune_core::clock::Clock;
use attune_core::date::Timestamp;
use attune_core::export::clock;
use attune_core::language::Language;
use attune_core::meeting::{SavedMeeting, Status};
use attune_core::meeting_types::MeetingType;
use attune_core::notes::Note;
use attune_core::outcomes::{
    Brief, MeetingOutcomes, Outcome, PartSummary, Progress, SummaryFormat, SummarySection, Written,
    merge,
};
use attune_core::publish::{Publisher, Snapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::terms::Terms;
use attune_core::transcript::{MeetingId, Passage, SpeakerId};

use crate::cancel::Cancel;
use crate::catalog::{BuiltInModel, ChosenModel};
use crate::client::{ChatReply, ChatRequest};
use crate::error::ModelError;
use crate::live_map::prompts;
use crate::server::{ModelServer, Priority};

/// Meetings waiting in the synthesis queue for a type switch to start or
/// finish, published whenever the set changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SynthesisWaiting {
    pub revision: u64,
    pub meetings: HashSet<MeetingId>,
}

impl Snapshot for SynthesisWaiting {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.meetings == other.meetings
    }
}

/// Clears a meeting's waiting mark when its queued job finishes, fails, or is
/// dropped (including on worker stop or failed channel send).
struct WaitingToken {
    id: MeetingId,
    counts: Arc<Mutex<HashMap<MeetingId, usize>>>,
    publisher: Arc<Publisher<SynthesisWaiting>>,
}

impl Drop for WaitingToken {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = counts.get_mut(&self.id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.id);
            }
        }
        let meetings = counts.keys().copied().collect();
        drop(counts);
        self.publisher.publish(SynthesisWaiting {
            revision: 0,
            meetings,
        });
    }
}

type WithTypeJob = (MeetingType, Brief, Option<MeetingOutcomes>);

enum Job {
    Mapped(MeetingId, Box<Brief>),
    Finalized(MeetingId),
    /// Its brief, and a Swift meeting's outcomes as the Swift app wrote
    /// them, while Attune has written none for it.
    Generate(MeetingId, Box<(Brief, Option<MeetingOutcomes>)>),
    /// Switch a saved meeting's type, reading the current brief and edits from
    /// disk when the job starts so edits made while queued are never lost.
    WithType(MeetingId, Box<WithTypeJob>, WaitingToken),
    /// As [`Job::Generate`], for the meeting as its package has it then.
    Again(MeetingId),
    /// The summary in another format, and the outcomes of a package never
    /// written, as in [`Job::Generate`].
    Summarize(MeetingId, Box<SummaryFormat>, Option<Box<MeetingOutcomes>>),
    Briefs(ProjectBriefs),
    MissingModel(MissingModel),
    SpeakerNames(Arc<AtomicBool>),
    Stop,
}

/// What a meeting's project's earlier meetings came to, by meeting: the
/// library's `LibrarySnapshot::project_brief`, which the app gives.
pub type ProjectBriefs = Arc<dyn Fn(MeetingId) -> Option<String> + Send + Sync>;

/// Called when a job wants a chosen post-meeting model that is not installed
/// yet, so the app can download it quietly in the background.
pub type MissingModel = Arc<dyn Fn(BuiltInModel) + Send + Sync>;

/// The `attune-synthesis` thread. Cloning shares it; it stops when the last
/// handle is dropped, or at [`stop`](Synthesis::stop).
#[derive(Clone)]
pub struct Synthesis {
    shared: Arc<Shared>,
}

struct Shared {
    jobs: Sender<Job>,
    cancel: Cancel,
    store: MeetingStore,
    waiting_counts: Arc<Mutex<HashMap<MeetingId, usize>>>,
    waiting: Arc<Publisher<SynthesisWaiting>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Shared {
    fn mark_waiting(&self, id: MeetingId) -> WaitingToken {
        let mut counts = self
            .waiting_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *counts.entry(id).or_insert(0) += 1;
        let meetings = counts.keys().copied().collect();
        drop(counts);
        self.waiting.publish(SynthesisWaiting {
            revision: 0,
            meetings,
        });
        WaitingToken {
            id,
            counts: Arc::clone(&self.waiting_counts),
            publisher: Arc::clone(&self.waiting),
        }
    }

    fn stop(&self) {
        self.cancel.cancel();
        // The thread may have ended already; then there is nothing to stop.
        self.jobs.send(Job::Stop).ok();
        let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = thread {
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

impl Synthesis {
    /// Starts the thread, which writes the outcomes of `store`'s meetings
    /// with `model` (as chosen when each job starts) on `server`; `clock`
    /// dates each summary it writes.
    pub fn spawn(
        server: Arc<ModelServer>,
        model: impl Into<ChosenModel>,
        store: MeetingStore,
        clock: Arc<dyn Clock>,
    ) -> std::io::Result<Synthesis> {
        let (jobs, inbox) = mpsc::channel();
        let cancel = Cancel::new();
        let chosen: ChosenModel = model.into();
        let model = chosen.get();
        let worker = Worker {
            server,
            chosen,
            model,
            store: store.clone(),
            cancel: cancel.clone(),
            briefs: None,
            missing_model: None,
            speaker_names: None,
            clock,
        };
        let thread = thread::Builder::new()
            .name("attune-synthesis".into())
            .spawn(move || worker.run(inbox))?;
        Ok(Synthesis {
            shared: Arc::new(Shared {
                jobs,
                cancel,
                store,
                waiting_counts: Arc::new(Mutex::new(HashMap::new())),
                waiting: Arc::new(Publisher::new()),
                thread: Mutex::new(Some(thread)),
            }),
        })
    }

    /// Publishes the set of meetings currently waiting on a queued type switch.
    pub fn waiting(&self) -> &Publisher<SynthesisWaiting> {
        &self.shared.waiting
    }

    /// Whether `id` currently has a type switch queued or running.
    pub fn is_waiting(&self, id: MeetingId) -> bool {
        self.shared
            .waiting_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&id)
    }

    /// Gives the summary of a meeting in a project what the project's
    /// earlier meetings came to, from `briefs`.
    pub fn with_project_briefs(
        self,
        briefs: impl Fn(MeetingId) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.shared.jobs.send(Job::Briefs(Arc::new(briefs))).ok();
        self
    }

    /// Calls `download` when a job wants a chosen post-meeting model that is
    /// not installed yet. If another post-meeting model is installed, the job
    /// runs on it while the chosen one downloads; if none is installed, the
    /// meeting stays pending until [`recover`](Self::recover) runs once the
    /// download finishes.
    pub fn with_missing_model(
        self,
        download: impl Fn(BuiltInModel) + Send + Sync + 'static,
    ) -> Self {
        self.shared
            .jobs
            .send(Job::MissingModel(Arc::new(download)))
            .ok();
        self
    }

    /// Enables the post-meeting speaker identification pass when `enabled` is
    /// true (Labs: automatic speaker naming). Runs before outcomes and summary
    /// so unnamed voices get real names when clearly supported by the transcript.
    pub fn with_speaker_names(self, enabled: Arc<AtomicBool>) -> Self {
        self.shared.jobs.send(Job::SpeakerNames(enabled)).ok();
        self
    }

    /// The Live Map has finished meeting `id`: what only it knew. Or an
    /// import was saved, with the type and agenda it was made with. Saved
    /// at once as pending; the passes run once the final pass has saved it
    /// (an imported transcript is final already).
    pub fn mapped(&self, id: MeetingId, brief: Brief) {
        self.shared.jobs.send(Job::Mapped(id, Box::new(brief))).ok();
    }

    /// The final pass saved meeting `id`: its passes run if the Live Map
    /// has finished it.
    pub fn finalized(&self, id: MeetingId) {
        self.shared.jobs.send(Job::Finalized(id)).ok();
    }

    /// Writes `meeting`'s outcomes and summary now, replacing any it has:
    /// for a meeting that never had them, again after they were written, or
    /// after they failed (Try again). Saved at once as pending, then
    /// written; only a meeting whose transcript is final, or whose final
    /// pass failed, is written.
    pub fn generate(&self, meeting: &SavedMeeting) {
        let job = Job::Generate(
            meeting.id,
            Box::new((meeting.brief_for_passes(), meeting.swift_outcomes())),
        );
        self.shared.jobs.send(job).ok();
    }

    /// Writes `meeting`'s outcomes and summary now using `format` in place of
    /// its brief's current format: used when picking a format before the first
    /// summary or after a failure.
    pub fn generate_with_format(&self, meeting: &SavedMeeting, format: SummaryFormat) {
        let mut brief = meeting.brief_for_passes();
        brief.summary_format = format;
        let job = Job::Generate(meeting.id, Box::new((brief, meeting.swift_outcomes())));
        self.shared.jobs.send(job).ok();
    }

    /// Writes `meeting`'s outcomes and summary now using `meeting_type` in
    /// place of its brief's current type, keeping its `summary_format` and
    /// user-edited outcomes while preserving earlier summaries in History.
    /// Reads the latest saved brief, user edits, and summary history from disk
    /// when the worker starts the job so edits made while queued are never
    /// lost, and marks `meeting.id` as waiting immediately until the job
    /// finishes, fails, or is dropped.
    pub fn generate_with_type(&self, meeting: &SavedMeeting, meeting_type: MeetingType) {
        if self.shared.cancel.is_cancelled() {
            return;
        }
        let token = self.shared.mark_waiting(meeting.id);
        let job = Job::WithType(
            meeting.id,
            Box::new((
                meeting_type,
                meeting.brief_for_passes(),
                meeting.swift_outcomes(),
            )),
            token,
        );
        self.shared.jobs.send(job).ok();
    }

    /// Writes meeting `id`'s outcomes and summary again as
    /// [`generate`](Self::generate) does, reading the meeting from its
    /// package when the job runs: after Transcribe Again replaced its
    /// transcript, so the outcomes read the new one.
    pub fn write_again(&self, id: MeetingId) {
        self.shared.jobs.send(Job::Again(id)).ok();
    }

    /// Writes `meeting`'s summary again in `format`, its outcomes as they
    /// are: the format is saved at once, so the saved meeting shows the
    /// summary being written, and the summary follows. A meeting whose
    /// outcomes are not written yet is written in `format` when they are.
    pub fn summarize(&self, meeting: &SavedMeeting, format: SummaryFormat) {
        let job = Job::Summarize(
            meeting.id,
            Box::new(format),
            meeting.swift_outcomes().map(Box::new),
        );
        self.shared.jobs.send(job).ok();
    }

    /// Queues every meeting whose outcomes are still to be written
    /// ([`MeetingStore::outcomes_due`]): call once at launch. Returns them.
    pub fn recover(&self) -> Vec<MeetingId> {
        let due = self.shared.store.outcomes_due();
        for id in &due {
            self.finalized(*id);
        }
        due
    }

    /// Stops the thread, cancelling a request in flight, and waits for it,
    /// whoever else holds a handle: the app calls it before it stops the
    /// model server. A meeting cut short stays pending for the next launch.
    pub fn stop(&self) {
        self.shared.stop();
    }
}

/// What the passes read: the meeting as saved, and its brief.
pub struct Source {
    pub title: String,
    /// Where the meeting took place (one line); empty when unset.
    pub location: String,
    /// Background context written for the meeting; empty when unset.
    pub context: String,
    pub language: Language,
    /// The terms it was recognized with, spelled as the person does.
    pub terms: Terms,
    /// The participants line (`PARTICIPANTS:` ...); empty without speakers.
    pub legend: String,
    pub passages: Vec<Passage>,
    /// The person's notes, typed while it recorded or after
    /// ([`outcomes::notes`]).
    pub notes: Vec<Note>,
    pub brief: Brief,
    /// What the meeting's project's earlier meetings came to
    /// (`attune_core::projects::brief`), for the summary.
    pub project_brief: Option<String>,
    /// Formatted participant sentiment shifts observed live (`sentiment.json`),
    /// passed as context to the summary.
    pub sentiment: Option<String>,
}

impl Source {
    fn new(meeting: &SavedMeeting, brief: Brief) -> Source {
        let passages = meeting.passages();
        let mut speakers: Vec<SpeakerId> = passages
            .iter()
            .filter_map(|p| p.speaker)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        speakers.sort_by_key(|s| {
            if *s == SpeakerId::YOU {
                0
            } else {
                u64::from(s.0) + 1
            }
        });
        let sentiment = meeting.sentiment.as_ref().and_then(|s| {
            attune_core::sentiment::format_for_synthesis(s, |id| meeting.speaker_name(Some(id)))
        });
        Source {
            title: meeting.title.clone(),
            location: meeting.location.clone(),
            context: meeting.context.clone(),
            language: meeting.language,
            terms: meeting.terms.clone(),
            legend: prompts::legend(&speakers, &meeting.speaker_names),
            passages,
            notes: meeting.notes.clone(),
            brief,
            project_brief: None,
            sentiment,
        }
    }
}

struct Worker {
    server: Arc<ModelServer>,
    chosen: ChosenModel,
    /// The model the job under way runs on: the one chosen as the job started,
    /// or another installed post-meeting model when the chosen one is missing.
    model: BuiltInModel,
    store: MeetingStore,
    cancel: Cancel,
    briefs: Option<ProjectBriefs>,
    missing_model: Option<MissingModel>,
    speaker_names: Option<Arc<AtomicBool>>,
    clock: Arc<dyn Clock>,
}

/// What a write produced: the outcomes, and the summary when the summary
/// pass ran (not for a meeting with no words).
type Wrote = (Written, Option<Vec<SummarySection>>);

impl Worker {
    fn run(mut self, inbox: Receiver<Job>) {
        while let Ok(job) = inbox.recv() {
            if self.cancel.is_cancelled() {
                return;
            }
            self.model = self.chosen.get();
            let (id, _waiting_token) = match job {
                Job::Stop => return,
                Job::Briefs(briefs) => {
                    self.briefs = Some(briefs);
                    continue;
                }
                Job::MissingModel(missing_model) => {
                    self.missing_model = Some(missing_model);
                    continue;
                }
                Job::SpeakerNames(enabled) => {
                    self.speaker_names = Some(enabled);
                    continue;
                }
                Job::Mapped(id, brief) => match self.pending(id, *brief, None) {
                    Some(id) => (id, None),
                    None => continue,
                },
                Job::Generate(id, job) => {
                    let (brief, swift) = *job;
                    match self.pending(id, brief, swift) {
                        Some(id) => (id, None),
                        None => continue,
                    }
                }
                Job::WithType(id, job, token) => {
                    let (meeting_type, fallback_brief, swift) = *job;
                    match self.pending_with_type(id, meeting_type, fallback_brief, swift) {
                        Some(id) => (id, Some(token)),
                        None => continue,
                    }
                }
                Job::Again(id) => match SavedMeeting::open(&self.store.folder(id)) {
                    Some(Ok(meeting)) => {
                        let (brief, swift) = (meeting.brief_for_passes(), meeting.swift_outcomes());
                        match self.pending(id, brief, swift) {
                            Some(id) => (id, None),
                            None => continue,
                        }
                    }
                    _ => continue,
                },
                Job::Summarize(id, format, unsaved) => match self.choose(id, *format, unsaved) {
                    Some(id) => (id, None),
                    None => continue,
                },
                Job::Finalized(id) => (id, None),
            };
            if self.cancel.is_cancelled() {
                return;
            }
            self.attempt(id);
        }
    }

    /// Saves meeting `id`'s outcomes as to be written from `brief`,
    /// carrying the person's outcomes from what was saved (`swift`: a Swift
    /// meeting's, while Attune has none of its own) for the passes to
    /// keep, and every summary it had. `None` when that could not be saved.
    fn pending(
        &self,
        id: MeetingId,
        brief: Brief,
        swift: Option<MeetingOutcomes>,
    ) -> Option<MeetingId> {
        let saved = self.store.update_outcomes(id, swift, |saved| {
            let (mut kept, prior_identities, summaries) = saved
                .map(|s| (s.the_persons(), s.prior_identities(), s.summaries))
                .unwrap_or_default();
            kept.extend(brief.kept.iter().cloned());
            Some(MeetingOutcomes {
                brief: Brief {
                    kept,
                    prior_identities,
                    ..brief
                },
                progress: Progress::Pending,
                summaries,
            })
        });
        match saved {
            Ok(_) => Some(id),
            Err(error) => {
                eprintln!("attune-synthesis: {error}");
                None
            }
        }
    }

    /// Saves meeting `id`'s outcomes as to be written with `meeting_type` in
    /// place of its current brief's type, reading the current brief, user-edited
    /// outcomes, and summary history from disk when the job starts so edits
    /// made while queued survive.
    fn pending_with_type(
        &self,
        id: MeetingId,
        meeting_type: MeetingType,
        fallback_brief: Brief,
        swift: Option<MeetingOutcomes>,
    ) -> Option<MeetingId> {
        let saved = self.store.update_outcomes(id, swift, |saved| {
            let (mut brief, kept, prior_identities, summaries) = match saved {
                Some(s) => {
                    let kept = s.the_persons();
                    let prior = s.prior_identities();
                    (s.brief, kept, prior, s.summaries)
                }
                None => (fallback_brief, Vec::new(), Vec::new(), Vec::new()),
            };
            brief.meeting_type = meeting_type;
            brief.kept = kept;
            brief.prior_identities = prior_identities;
            Some(MeetingOutcomes {
                brief,
                progress: Progress::Pending,
                summaries,
            })
        });
        match saved {
            Ok(_) => Some(id),
            Err(error) => {
                eprintln!("attune-synthesis: {error}");
                None
            }
        }
    }

    /// Saves `format` as meeting `id`'s summary format, a failure to write
    /// the last one forgotten. `None` when there is nothing to write: no
    /// outcomes, the summary in that format already, or nothing saved.
    fn choose(
        &self,
        id: MeetingId,
        format: SummaryFormat,
        unsaved: Option<Box<MeetingOutcomes>>,
    ) -> Option<MeetingId> {
        let saved = self
            .store
            .update_outcomes(id, unsaved.map(|s| *s), |saved| {
                let mut saved = saved?;
                let current = saved.summary_format();
                if let Progress::Written(written) = &mut saved.progress {
                    if current == format && written.summary_failed.is_none() {
                        // Chosen back while another was being written.
                        if saved.brief.summary_format == format {
                            return None;
                        }
                    }
                    written.summary_failed = None;
                }
                saved.brief.summary_format = format;
                Some(saved)
            });
        match saved {
            Ok(true) => Some(id),
            Ok(false) => None,
            Err(error) => {
                eprintln!("attune-synthesis: {error}");
                None
            }
        }
    }

    /// Picks the model for a job that is ready to run: the chosen one when
    /// installed; otherwise triggers a quiet background download of the chosen
    /// model (if wired) and falls back to another installed post-meeting model.
    /// Returns `None` when no post-meeting model is installed and a background
    /// download was requested, so the meeting stays pending until the download
    /// finishes. Without a download callback, returns the chosen model so the
    /// server reports `ModelError::NotInstalled`.
    fn pick_model(&self) -> Option<BuiltInModel> {
        let preferred = self.chosen.get();
        if self.server.installed(preferred) {
            return Some(preferred);
        }
        if let Some(download) = &self.missing_model {
            download(preferred);
        }
        if let Some(fallback) = BuiltInModel::ALL
            .into_iter()
            .find(|&m| m != preferred && self.server.installed(m))
        {
            return Some(fallback);
        }
        if self.missing_model.is_some() {
            None
        } else {
            Some(preferred)
        }
    }

    /// Writes meeting `id`'s outcomes if they are pending and its
    /// transcript is final (or its final pass failed), or its summary when
    /// another format was chosen; otherwise leaves it for the event it
    /// still waits for.
    fn attempt(&mut self, id: MeetingId) {
        let brief = match store::read_outcomes(&self.store.folder(id)) {
            // A long meeting a quit cut short in its parts is written again.
            Some(MeetingOutcomes {
                brief,
                progress: Progress::Pending | Progress::Writing { .. },
                ..
            }) => brief,
            Some(
                saved @ MeetingOutcomes {
                    progress: Progress::Written(_),
                    ..
                },
            ) if saved.summary_writing().is_some() => {
                let Some(model) = self.pick_model() else {
                    return;
                };
                self.model = model;
                return self.summarize_again(id, saved);
            }
            _ => return,
        };
        // A Swift meeting is read from its own package; an Attune one
        // from its folder here.
        let folder = brief
            .swift_package
            .clone()
            .unwrap_or_else(|| self.store.folder(id));
        let mut meeting = match SavedMeeting::open(&folder) {
            Some(Ok(meeting)) => meeting,
            None => {
                // A Swift package that was moved away cannot be read again.
                if let Some(package) = &brief.swift_package {
                    let reason = format!(
                        "the Swift Attune meeting is no longer in {}",
                        package.display()
                    );
                    return self.save(id, brief, Progress::Failed { reason });
                }
                // Its audio, with no document yet: recovery saves one first.
                return;
            }
            Some(Err(reason)) => {
                eprintln!("attune-synthesis: {reason}");
                return self.save(id, brief, Progress::Failed { reason });
            }
        };
        if !matches!(meeting.status, Status::Final | Status::Failed(_)) {
            return;
        }
        let Some(model) = self.pick_model() else {
            return;
        };
        self.model = model;
        // An import no Live Map heard is mapped first: its topics, and the
        // loops it leaves open for the outcomes.
        let brief = if brief.unmapped && brief.swift_package.is_none() {
            let store = self.store.clone();
            let mapped = crate::mapper::map_saved(
                &self.server,
                self.model,
                &self.cancel,
                &brief,
                &meeting,
                &mut |topics, details| {
                    if let Err(error) = store.save_topics(id, &topics, &details) {
                        eprintln!("attune-synthesis: the topics were not saved: {error}");
                    }
                },
            );
            match mapped {
                Ok(mapped) => {
                    // Mapped once: a quit before the outcomes skips this.
                    self.save(id, mapped.clone(), Progress::Pending);
                    mapped
                }
                // Quitting: left pending, to be mapped at the next launch.
                Err(_) => return,
            }
        } else {
            brief
        };
        if brief.swift_package.is_none()
            && self
                .speaker_names
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            self.identify_speakers(id, &mut meeting);
        }
        let mut source = Source::new(&meeting, brief.clone());
        source.project_brief = self.briefs.as_ref().and_then(|briefs| briefs(id));
        let progress = match self.write(id, &source) {
            // The person's outcomes are among them now.
            Ok((written, summary)) => {
                let brief = Brief {
                    kept: Vec::new(),
                    prior_identities: Vec::new(),
                    ..brief
                };
                let format = brief.summary_format.clone();
                let at = self.now();
                // Auto-title meeting.json before marking outcomes.json Written so
                // any reader that wakes on Progress::Written sees the saved title.
                if brief.swift_package.is_none()
                    && let Some(title) = written.title.as_deref()
                    && let Err(error) = self.store.set_title_if_empty(id, title, at)
                {
                    eprintln!("attune-synthesis: could not auto-title meeting: {error}");
                }
                let saved = self.store.update_outcomes(id, None, |saved| {
                    let mut outcomes = MeetingOutcomes {
                        brief,
                        progress: Progress::Written(written),
                        summaries: saved.map(|s| s.summaries).unwrap_or_default(),
                    };
                    if let Some(summary) = summary {
                        outcomes.add_summary(format, summary, at);
                    }
                    Some(outcomes)
                });
                if let Err(error) = saved {
                    eprintln!("attune-synthesis: {error}");
                }
                return;
            }
            // Quitting: left pending for the next launch.
            Err(ModelError::Cancelled | ModelError::Closed) => return,
            Err(error) => {
                eprintln!("attune-synthesis: {error}");
                Progress::Failed {
                    reason: error.to_string(),
                }
            }
        };
        self.save(id, brief, progress);
    }

    /// Secondary pass on the post-meeting model: identifies eligible (non-You,
    /// non-manually-named) speakers from the final-pass transcript, verifies
    /// each name against its quoted evidence and speaker direction, applies
    /// checked names to `meeting.json` (replacing earlier live auto-names and
    /// clearing live auto-names that collide with a checked name, while keeping
    /// unmentioned live auto-names and all manual names), and updates `meeting`
    /// in place so the upcoming summary and outcomes use the resolved names.
    /// Best-effort: any error or invalid reply leaves the meeting as it is and
    /// proceeds to outcomes/summary.
    fn identify_speakers(&self, id: MeetingId, meeting: &mut SavedMeeting) {
        let eligible = speaker_names::eligible_speakers(meeting);
        let Some(req) = speaker_names::request(meeting, &eligible) else {
            return;
        };
        let reply = match self.server.complete(
            self.model,
            Priority::Background,
            &req,
            &self.cancel,
            &mut |_| {},
        ) {
            Ok(reply) => reply,
            Err(ModelError::Cancelled | ModelError::Closed) => return,
            Err(error) => {
                eprintln!("attune-synthesis: speaker naming skipped: {error}");
                return;
            }
        };
        let Some(found) = speaker_names::decode_checked_verified(&reply.text, meeting, &eligible)
        else {
            return;
        };
        if found.is_empty() {
            return;
        }
        let eligible_ids: Vec<SpeakerId> = eligible.iter().map(|(id, _)| *id).collect();
        if let Err(error) =
            self.store
                .replace_auto_speaker_names(id, &eligible_ids, &found, self.now())
        {
            eprintln!("attune-synthesis: could not save speaker names: {error}");
            return;
        }
        let manual_names: HashSet<String> = meeting
            .speaker_names
            .iter()
            .filter(|(speaker, _)| {
                **speaker == SpeakerId::YOU
                    || !meeting.speaker_name_confidence.contains_key(speaker)
            })
            .map(|(_, name)| name.trim().to_lowercase())
            .collect();
        let mut proposed: std::collections::HashMap<SpeakerId, (String, u8)> =
            std::collections::HashMap::new();
        for (speaker, name, confidence) in found {
            let manually_named = meeting.speaker_names.contains_key(&speaker)
                && !meeting.speaker_name_confidence.contains_key(&speaker);
            if !manually_named && !manual_names.contains(&name.trim().to_lowercase()) {
                proposed.insert(speaker, (name, confidence));
            }
        }
        let claimed_names: HashSet<String> = proposed
            .values()
            .map(|(name, _)| name.trim().to_lowercase())
            .collect();
        for speaker in eligible_ids {
            let manually_named = meeting.speaker_names.contains_key(&speaker)
                && !meeting.speaker_name_confidence.contains_key(&speaker);
            if manually_named {
                continue;
            }
            if let Some((name, confidence)) = proposed.remove(&speaker) {
                meeting.speaker_names.insert(speaker, name);
                meeting.speaker_name_confidence.insert(speaker, confidence);
            } else if let Some(existing) = meeting.speaker_names.get(&speaker)
                && claimed_names.contains(&existing.trim().to_lowercase())
            {
                meeting.speaker_names.remove(&speaker);
                meeting.speaker_name_confidence.remove(&speaker);
            }
        }
    }

    /// Writes the summary of meeting `id`, whose outcomes are `saved`, in
    /// the format its brief now names, keeping its outcomes as they are
    /// (the person may change them meanwhile). A long meeting saved before
    /// its parts' summaries were kept is written again whole, the person's
    /// outcomes kept as on Try again.
    fn summarize_again(&mut self, id: MeetingId, saved: MeetingOutcomes) {
        let MeetingOutcomes {
            brief,
            progress: Progress::Written(written),
            ..
        } = saved
        else {
            return;
        };
        let format = brief.summary_format.clone();
        let folder = brief
            .swift_package
            .clone()
            .unwrap_or_else(|| self.store.folder(id));
        let mut meeting = match SavedMeeting::open(&folder) {
            Some(Ok(meeting)) => meeting,
            Some(Err(reason)) => return self.summary_failed(id, &format, reason),
            None => {
                let reason = format!("the meeting is no longer in {}", folder.display());
                return self.summary_failed(id, &format, reason);
            }
        };
        if brief.swift_package.is_none()
            && self
                .speaker_names
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            self.identify_speakers(id, &mut meeting);
        }
        let mut source = Source::new(&meeting, brief.clone());
        source.project_brief = self.briefs.as_ref().and_then(|briefs| briefs(id));
        let long = parts::split(&source, self.model).is_some();
        if long
            && written.parts.is_empty()
            && summary::needs_request(&source.brief.meeting_type, &format)
        {
            if self.pending(id, brief, None).is_some() {
                self.attempt(id);
            }
            return;
        }
        let shown: Vec<Outcome> = written.shown().cloned().collect();
        let parts = if long { &written.parts[..] } else { &[] };
        match self.summary(&source, &shown, parts) {
            Ok(summary) => {
                let at = self.now();
                let saved = self.store.update_outcomes(id, None, |saved| {
                    let mut saved = saved?;
                    let Progress::Written(written) = &mut saved.progress else {
                        return None;
                    };
                    written.summary_failed = None;
                    saved.add_summary(format.clone(), summary, at);
                    Some(saved)
                });
                if let Err(error) = saved {
                    eprintln!("attune-synthesis: {error}");
                }
            }
            // Quitting: the format stays asked for, for the next launch.
            Err(ModelError::Cancelled | ModelError::Closed) => {}
            Err(error) => {
                eprintln!("attune-synthesis: {error}");
                self.summary_failed(id, &format, error.to_string());
            }
        }
    }

    /// The summary in `format` could not be written, for `reason`: the one
    /// there was stays, in its own format, and says why.
    fn summary_failed(&self, id: MeetingId, format: &SummaryFormat, reason: String) {
        let saved = self.store.update_outcomes(id, None, |saved| {
            let mut saved = saved?;
            let Progress::Written(written) = &mut saved.progress else {
                return None;
            };
            written.summary_failed = Some(format!(
                "The summary could not be written as {}: {reason}.",
                format.name()
            ));
            saved.brief.summary_format = saved.summary_format();
            Some(saved)
        });
        if let Err(error) = saved {
            eprintln!("attune-synthesis: {error}");
        }
    }

    /// The summary of `source` in its brief's format, given the outcomes
    /// `shown`: from the transcript, or from a long meeting's `parts`; a
    /// format the model writes nothing of without a request.
    fn summary(
        &self,
        source: &Source,
        shown: &[Outcome],
        parts: &[PartSummary],
    ) -> Result<Vec<SummarySection>, ModelError> {
        let format = &source.brief.summary_format;
        if !summary::needs_request(&source.brief.meeting_type, format) {
            return Ok(summary::sections(&source.brief.meeting_type, format, ""));
        }
        let request = if parts.is_empty() {
            summary::request(source, shown)
        } else {
            summary::request_from_parts(source, parts, shown)
        };
        let reply = self.server.complete(
            self.model,
            Priority::Background,
            &request,
            &self.cancel,
            &mut |_| {},
        )?;
        Ok(summary::sections(
            &source.brief.meeting_type,
            format,
            &reply.text,
        ))
    }

    /// Saves `brief` and `progress` as meeting `id`'s, keeping every
    /// summary it had.
    fn save(&self, id: MeetingId, brief: Brief, progress: Progress) {
        let saved = self.store.update_outcomes(id, None, |saved| {
            Some(MeetingOutcomes {
                brief,
                progress,
                summaries: saved.map(|s| s.summaries).unwrap_or_default(),
            })
        });
        if let Err(error) = saved {
            eprintln!("attune-synthesis: {error}");
        }
    }

    /// Now, to date a summary written.
    fn now(&self) -> Timestamp {
        Timestamp::from_system(self.clock.wall())
    }

    /// The outcomes, then the summary given them; for a meeting too long
    /// for one request, both from its parts ([`parts`]).
    fn write(&self, id: MeetingId, source: &Source) -> Result<Wrote, ModelError> {
        if source.passages.is_empty() {
            return Ok((Written::default(), None));
        }
        let ask = |request: ChatRequest| {
            self.server.complete(
                self.model,
                Priority::Background,
                &request,
                &self.cancel,
                &mut |_| {},
            )
        };
        let (written, summary) = match parts::split(source, self.model) {
            None => {
                let reply = ask(outcomes::request(source, self.model))?;
                let mut found = outcomes::decode(&reply.text, source).ok_or_else(not_json)?;
                attune_core::outcomes::carry_over_ids(&source.brief.prior_identities, &mut found);
                // The person's outcomes stay, and the same ones found again
                // are left out.
                let written = Written {
                    outcomes: merge(&source.brief.kept, found),
                    ..Written::default()
                };
                let shown: Vec<Outcome> = written.shown().cloned().collect();
                let summary = self.summary(source, &shown, &[])?;
                (written, summary)
            }
            Some(ranges) => self.write_in_parts(id, source, &ranges, &ask)?,
        };
        // A meeting without a title of its own is offered one. Without
        // one, the outcomes and the summary still stand.
        if !source.title.trim().is_empty() {
            return Ok((written, Some(summary)));
        }
        let title = match ask(title::request(source, &written, &summary)) {
            Ok(reply) => title::decode(&reply.text),
            Err(error @ (ModelError::Cancelled | ModelError::Closed)) => return Err(error),
            Err(error) => {
                eprintln!("attune-synthesis: no title suggested: {error}");
                None
            }
        };
        Ok((Written { title, ..written }, Some(summary)))
    }

    /// Meeting `id`'s outcomes and summary from its `ranges` of passages:
    /// a request per part, saving how many are read as it goes, then one
    /// that merges what several parts found, then the summary from the
    /// parts' summaries. A part that fails is left out and named in
    /// [`Written::missing`], as is a summary that could not be written;
    /// only when every part fails do they fail.
    fn write_in_parts(
        &self,
        id: MeetingId,
        source: &Source,
        ranges: &[std::ops::Range<usize>],
        ask: &dyn Fn(ChatRequest) -> Result<ChatReply, ModelError>,
    ) -> Result<(Written, Vec<SummarySection>), ModelError> {
        let count = ranges.len();
        let mut found: Vec<Outcome> = Vec::new();
        let mut summaries = Vec::new();
        let mut unread = Vec::new();
        let mut failure = None;
        for index in 0..count {
            let progress = Progress::Writing {
                parts_read: u32::try_from(index).unwrap_or(u32::MAX),
                parts: u32::try_from(count).unwrap_or(u32::MAX),
            };
            self.save(id, source.brief.clone(), progress);
            let part = parts::part(source, ranges, index);
            let read = ask(parts::request(&part, index, count, self.model))
                .and_then(|reply| parts::decode(&reply.text, &part).ok_or_else(not_json));
            match read {
                Ok((outcomes, summary)) => {
                    found.extend(outcomes);
                    if let Some(first) = part.passages.first()
                        && !summary.is_empty()
                    {
                        summaries.push(PartSummary {
                            from: first.start,
                            text: summary,
                        });
                    }
                }
                Err(error @ (ModelError::Cancelled | ModelError::Closed)) => return Err(error),
                Err(error) => {
                    eprintln!("attune-synthesis: part {} of {count}: {error}", index + 1);
                    let (from, to) = (part.passages.first(), part.passages.last());
                    if let (Some(from), Some(to)) = (from, to) {
                        unread.push(format!(
                            "from {} to {} ({error})",
                            clock(from.start),
                            clock(to.end)
                        ));
                    }
                    failure.get_or_insert(error);
                }
            }
        }
        if let Some(error) = failure.clone().filter(|_| unread.len() == count) {
            return Err(error);
        }
        // In the order they came up, a note added after the meeting last.
        found.sort_by_key(|o| (o.evidence.is_empty(), o.evidence.first().copied()));
        if unread.len() + 1 < count && found.len() > 1 {
            match ask(parts::merge_request(&found)) {
                Ok(reply) => match parts::merged(found.clone(), &reply.text) {
                    Some(merged) => found = merged,
                    None => {
                        eprintln!("attune-synthesis: the merge reply was not the requested JSON")
                    }
                },
                Err(error @ (ModelError::Cancelled | ModelError::Closed)) => return Err(error),
                // The outcomes stand, some perhaps twice.
                Err(error) => eprintln!("attune-synthesis: the outcomes were not merged: {error}"),
            }
        }
        attune_core::outcomes::carry_over_ids(&source.brief.prior_identities, &mut found);
        let written = Written {
            outcomes: merge(&source.brief.kept, found),
            ..Written::default()
        };
        let shown: Vec<Outcome> = written.shown().cloned().collect();
        let mut missing = Vec::new();
        if !unread.is_empty() {
            missing.push(format!(
                "The model could not read the meeting {}, so the outcomes and the summary leave that out.",
                unread.join(" and ")
            ));
        }
        let summary = match self.summary(source, &shown, &summaries) {
            Ok(summary) => summary,
            Err(error @ (ModelError::Cancelled | ModelError::Closed)) => return Err(error),
            Err(error) => {
                eprintln!("attune-synthesis: no summary: {error}");
                missing.push(format!("The summary could not be written ({error})."));
                Vec::new()
            }
        };
        let written = Written {
            missing: (!missing.is_empty()).then(|| missing.join(" ")),
            parts: summaries,
            ..written
        };
        Ok((written, summary))
    }
}

fn not_json() -> ModelError {
    ModelError::Invalid("the outcomes reply was not the requested JSON".into())
}
