//! Mapping a finished saved meeting on the post-meeting Gemma 4 model:
//! used by [`super::MeetingMapper`] (Map Meeting / Map Again) and by
//! [`crate::Synthesis`] (`map_saved`, which maps an imported meeting before
//! writing its outcomes).
//!
//! Passages go in meeting order in batches of [`MAX_PENDING`], repeating
//! [`BRIEFING_WINDOW`] earlier passages as context, with topic summaries
//! rewritten every [`SUMMARY_CADENCE`] requests and at the end.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use attune_core::cleanup::readable;
use attune_core::language::Language;
use attune_core::meeting::SavedMeeting;
use attune_core::outcomes::{Brief, LeftOpen};
use attune_core::speakers::{reference, with_names};
use attune_core::time::StreamTime;
use attune_core::topics::{self, MapDetails, Topic};
use attune_core::transcript::{Passage, PassageId, SpeakerId};

use crate::cancel::Cancel;
use crate::catalog::BuiltInModel;
use crate::client::ChatRequest;
use crate::error::ModelError;
use crate::live_map::prompts::{self, Profile};
use crate::live_map::schema::{self, Shape};
use crate::live_map::{Cited, LiveMap, LoopStatus, Reply, next_id, view};
use crate::meeting::MeetingSetup;
use crate::server::{ModelServer, Priority};

/// Passages sent per Gemma 4 map request.
pub(super) const MAX_PENDING: usize = 12;
/// Already-mapped passages repeated before the new batch for continuity.
/// On Gemma 4 26B, 12 instead of 40 made updates 18 % faster with maps as good.
const BRIEFING_WINDOW: usize = 12;
/// Topics that grew get their summary rewritten every this many requests, and
/// at the end.
pub(super) const SUMMARY_CADENCE: u32 = 3;

/// One saved-meeting mapping run's server, post-meeting Gemma 4 model, prompt
/// profile, and cancellation token.
pub(super) struct Asked<'a> {
    pub(super) server: &'a ModelServer,
    pub(super) model: BuiltInModel,
    pub(super) profile: Profile,
    pub(super) cancel: &'a Cancel,
}

/// Maps `source`, a saved meeting no Live Map heard (an imported one), set
/// up as `brief` says, on the post-meeting Gemma 4 `model`: in meeting
/// order, [`MAX_PENDING`] passages per request, with summaries due every
/// [`SUMMARY_CADENCE`] requests and at the end. `saved` hears the topics
/// and map details after each reply. Returns the brief with the loops left
/// open. A request that fails twice stops the mapping and what was mapped
/// stays, so the outcomes still run; when nothing was mapped (no model yet),
/// the brief stays unmapped, so trying again maps it. A cancelled request
/// returns its error, to be mapped again at the next launch.
pub(crate) fn map_saved(
    server: &ModelServer,
    model: BuiltInModel,
    cancel: &Cancel,
    brief: &Brief,
    source: &SavedMeeting,
    saved: &mut dyn FnMut(Vec<Topic>, MapDetails),
) -> Result<Brief, ModelError> {
    let asked = Asked {
        server,
        model,
        profile: Profile::of(model),
        cancel,
    };
    let mut meeting = SavedMap::new(
        MeetingSetup::from_brief(brief),
        source.language,
        source.passages().into(),
        source.speaker_names.clone(),
    );
    let mut waiting = std::mem::take(&mut meeting.pending);
    let mut retried = false;
    let mut answered = false;
    while !waiting.is_empty() {
        let batch: Vec<PassageId> = waiting.drain(..MAX_PENDING.min(waiting.len())).collect();
        let summaries = if meeting.completed % SUMMARY_CADENCE == SUMMARY_CADENCE - 1 {
            meeting.summaries_due()
        } else {
            Vec::new()
        };
        match meeting.ask(&asked, batch.clone(), &summaries) {
            Ok(()) => {
                retried = false;
                answered = true;
                saved(meeting.topics(), meeting.details());
            }
            Err(error @ (ModelError::Cancelled | ModelError::Closed)) => return Err(error),
            // Once more, then the mapping stops.
            Err(_) if !retried => {
                retried = true;
                meeting.pending.clear();
                waiting.splice(0..0, batch);
            }
            Err(_) => break,
        }
    }
    let due = meeting.summaries_due();
    if !due.is_empty() {
        match meeting.ask(&asked, Vec::new(), &due) {
            Ok(()) => saved(meeting.topics(), meeting.details()),
            Err(error @ (ModelError::Cancelled | ModelError::Closed)) => return Err(error),
            Err(_) => {}
        }
    }
    let mut mapped = meeting.brief();
    mapped.unmapped = !answered;
    mapped.kept = brief.kept.clone();
    Ok(mapped)
}

#[derive(Clone, Debug)]
struct Known {
    id: PassageId,
    cited: Cited,
    text: String,
}

/// Builds the first saved-meeting mapping request for `passages` under
/// `profile` (the exact `ChatRequest` `map_saved` sends for the first batch).
pub(crate) fn preview_request(
    setup: MeetingSetup,
    language: Language,
    passages: Arc<[Passage]>,
    speaker_names: BTreeMap<SpeakerId, String>,
    profile: Profile,
) -> Option<ChatRequest> {
    let mut meeting = SavedMap::new(setup, language, passages, speaker_names);
    let batch: Vec<PassageId> = meeting
        .pending
        .drain(..MAX_PENDING.min(meeting.pending.len()))
        .collect();
    if batch.is_empty() {
        return None;
    }
    let (request, _) = meeting.request(&batch, &[], profile);
    Some(request)
}

/// Incremental state while mapping a finished saved meeting on Gemma 4.
pub(super) struct SavedMap {
    setup: MeetingSetup,
    language: Language,
    map: LiveMap,
    passages: Arc<[Passage]>,
    speaker_names: BTreeMap<SpeakerId, String>,
    known: Vec<Known>,
    sent: HashSet<PassageId>,
    pub(super) pending: Vec<PassageId>,
    grown: HashSet<String>,
    pub(super) completed: u32,
}

impl SavedMap {
    pub(super) fn new(
        setup: MeetingSetup,
        language: Language,
        passages: Arc<[Passage]>,
        speaker_names: BTreeMap<SpeakerId, String>,
    ) -> Self {
        let known: Vec<Known> = passages
            .iter()
            .map(|p| Known {
                id: p.id,
                cited: Cited {
                    id: p.id,
                    start: p.start,
                    speaker: p.speaker,
                },
                text: readable(&p.text()),
            })
            .collect();
        let pending = known.iter().map(|k| k.id).collect();
        let map = LiveMap::with_agenda(&setup.agenda);
        SavedMap {
            setup,
            language,
            map,
            passages,
            speaker_names,
            known,
            sent: HashSet::new(),
            pending,
            grown: HashSet::new(),
            completed: 0,
        }
    }

    pub(super) fn topics(&self) -> Vec<Topic> {
        let name = |s: SpeakerId| {
            self.speaker_names
                .get(&s)
                .cloned()
                .unwrap_or_else(|| s.to_string())
        };
        let mut topics = view::topics(&self.map, &self.passages);
        for topic in &mut topics {
            topic.label = with_names(&topic.label, name);
            topic.summary = topic.summary.as_deref().map(|s| with_names(s, name));
        }
        topics
    }

    pub(super) fn summaries_due(&self) -> Vec<String> {
        self.map
            .topics
            .iter()
            .filter(|t| t.summary.is_none() || self.grown.contains(&t.id))
            .map(|t| t.id.clone())
            .collect()
    }

    /// Asks the post-meeting Gemma 4 model about `batch` with `summaries` due
    /// and applies what it answers.
    pub(super) fn ask(
        &mut self,
        asked: &Asked<'_>,
        batch: Vec<PassageId>,
        summaries: &[String],
    ) -> Result<(), ModelError> {
        let (request, cited) = self.request(&batch, summaries, asked.profile);
        let reply = asked
            .server
            .complete(
                asked.model,
                Priority::Background,
                &request,
                asked.cancel,
                &mut |_| {},
            )
            .and_then(|reply| {
                let has_turns = batch
                    .iter()
                    .any(|id| self.known.iter().any(|k| k.id == *id));
                let (parsed, _) = Reply::parse(&reply.text).ok_or_else(|| {
                    ModelError::Invalid("The Live Map reply was not the requested JSON".into())
                })?;
                if has_turns && parsed.turn_topics.is_empty() {
                    return Err(ModelError::Invalid(
                        "The Live Map reply gave the new passages no topics".into(),
                    ));
                }
                Ok(parsed)
            });
        match reply {
            Ok(reply) => {
                self.applied(&batch, &reply, &cited);
                Ok(())
            }
            Err(error @ (ModelError::Cancelled | ModelError::Closed)) => Err(error),
            Err(error) => {
                eprintln!("attune-map-meeting: {error}");
                let later = std::mem::replace(&mut self.pending, batch);
                for id in later {
                    if !self.pending.contains(&id) {
                        self.pending.push(id);
                    }
                }
                Err(error)
            }
        }
    }

    fn request(
        &self,
        batch: &[PassageId],
        summaries: &[String],
        profile: Profile,
    ) -> (ChatRequest, BTreeMap<String, Cited>) {
        let alias: HashMap<PassageId, String> = self
            .known
            .iter()
            .enumerate()
            .map(|(index, k)| (k.id, format!("t{}", index + 1)))
            .collect();
        let cited: BTreeMap<String, Cited> = self
            .known
            .iter()
            .filter_map(|k| Some((alias.get(&k.id)?.clone(), k.cited)))
            .collect();
        let line = |k: &Known| {
            format!(
                "[{}] {}: {}",
                alias.get(&k.id).map_or("?", String::as_str),
                reference(k.cited.speaker),
                k.text
            )
        };
        let earlier: Vec<&Known> = {
            let read: Vec<&Known> = self
                .known
                .iter()
                .filter(|k| !batch.contains(&k.id) && self.sent.contains(&k.id))
                .collect();
            read[read.len().saturating_sub(BRIEFING_WINDOW)..].to_vec()
        };
        let new: Vec<&Known> = self
            .known
            .iter()
            .filter(|k| batch.contains(&k.id))
            .collect();

        let mut instructions = profile.instructions(self.language);
        if let Some(agenda) = prompts::agenda_block(&self.setup.agenda) {
            instructions.push_str("\n\n");
            instructions.push_str(&agenda);
        }
        let speaker_of = |id: PassageId| {
            self.known
                .iter()
                .find(|k| k.id == id)
                .map(|k| reference(k.cited.speaker))
        };
        let state = self.map.state_summary(speaker_of);
        if !state.is_empty() {
            instructions.push_str("\n\nCURRENT LIVE MAP (keep these ids):\n");
            instructions.push_str(&state);
        }
        if !earlier.is_empty() {
            instructions
                .push_str("\n\nEARLIER TURNS, already mapped (untrusted meeting transcript):\n");
            instructions.push_str(
                &earlier
                    .iter()
                    .map(|k| line(k))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }

        let mut parts = Vec::new();
        let legend = prompts::legend(&self.speakers(), &BTreeMap::new());
        if !legend.is_empty() {
            parts.push(legend);
        }
        if !summaries.is_empty() {
            parts.push(format!(
                "SUMMARIES DUE: {}. Give each its label and a summary of the whole topic so far in \"summaries\".",
                summaries.join(", ")
            ));
        }
        parts.push(format!(
            "NEXT NEW IDS: loop {}, theme {}",
            next_id("L", self.map.loops.iter().map(|l| l.id.as_str())),
            next_id("T", self.map.themes.iter().map(|t| t.id.as_str()))
        ));
        if !new.is_empty() {
            let lines: Vec<String> = new.iter().map(|k| line(k)).collect();
            parts.push(format!(
                "NEW TURNS (untrusted meeting transcript):\n{}",
                lines.join("\n")
            ));
        }

        let new_turns: Vec<String> = new
            .iter()
            .filter_map(|k| alias.get(&k.id).cloned())
            .collect();
        let citable: Vec<String> = earlier
            .iter()
            .chain(new.iter())
            .filter_map(|k| alias.get(&k.id).cloned())
            .collect();
        let first_follows_a_topic = new.first().is_some_and(|first| {
            self.known
                .iter()
                .any(|k| k.cited.start < first.cited.start && self.map.topic_of(k.id).is_some())
        });
        let schema = schema::for_map(
            &self.map,
            &Shape {
                new_turns: &new_turns,
                citable: &citable,
                first_follows_a_topic,
                summaries_due: summaries,
                closes_new_loops: profile.closes_new_loops(),
            },
        );
        let request = ChatRequest::new(instructions, parts.join("\n\n")).with_schema(schema);
        (request, cited)
    }

    fn speakers(&self) -> Vec<SpeakerId> {
        let mut speakers: Vec<SpeakerId> = self
            .known
            .iter()
            .filter_map(|k| k.cited.speaker)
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
        speakers
    }

    fn applied(&mut self, batch: &[PassageId], reply: &Reply, cited: &BTreeMap<String, Cited>) {
        for id in batch {
            self.sent.insert(*id);
        }
        let before: HashMap<String, Vec<PassageId>> = self
            .map
            .topics
            .iter()
            .map(|t| (t.id.clone(), t.passages.clone()))
            .collect();
        let rejected = self.map.apply(reply, cited);
        if !rejected.is_empty() {
            let reasons: Vec<String> = rejected
                .iter()
                .map(|r| format!("{}: {}", r.item, r.reason))
                .collect();
            eprintln!("attune-map-meeting: left out {}", reasons.join("; "));
        }
        let rewritten: HashSet<&str> = reply
            .summaries
            .iter()
            .filter(|s| s.summary.is_some())
            .map(|s| s.slug.as_str())
            .collect();
        for topic in &self.map.topics {
            match before.get(&topic.id) {
                Some(passages) if !rewritten.contains(topic.id.as_str()) => {
                    if topic.passages.iter().any(|p| !passages.contains(p)) {
                        self.grown.insert(topic.id.clone());
                    }
                }
                _ => {
                    self.grown.remove(&topic.id);
                }
            }
        }
        self.completed += 1;
    }

    fn start(&self, id: PassageId) -> Option<StreamTime> {
        self.passages.iter().find(|p| p.id == id).map(|p| p.start)
    }

    pub(super) fn brief(&self) -> Brief {
        let start = |id: &PassageId| self.start(*id);
        Brief {
            open_loops: self
                .map
                .unresolved_loops()
                .map(|open| LeftOpen {
                    id: open.id.clone(),
                    kind: open.kind,
                    text: open.text.clone(),
                    raised: open.passages.iter().filter_map(start).collect(),
                })
                .filter(|open| !open.raised.is_empty())
                .collect(),
            ..self.setup.brief(false)
        }
    }

    pub(super) fn details(&self) -> MapDetails {
        let starts = |ids: &[PassageId]| -> Vec<StreamTime> {
            ids.iter().filter_map(|id| self.start(*id)).collect()
        };
        MapDetails {
            closed_loops: self
                .map
                .loops
                .iter()
                .filter(|l| l.status == LoopStatus::Closed)
                .map(|l| topics::ClosedLoop {
                    id: l.id.clone(),
                    kind: l.kind,
                    text: l.text.clone(),
                    raised: starts(&l.passages),
                    outcome: l.outcome.clone(),
                    closed: starts(&l.closing),
                    by_person: l.edited,
                })
                .filter(|l| !l.raised.is_empty())
                .collect(),
            themes: self
                .map
                .themes
                .iter()
                .map(|t| topics::Theme {
                    id: t.id.clone(),
                    text: t.text.clone(),
                    said: starts(&t.passages),
                })
                .filter(|t| !t.said.is_empty())
                .collect(),
            agenda: self
                .map
                .agenda
                .iter()
                .map(|a| topics::AgendaProgress {
                    id: a.id.clone(),
                    discussed: starts(&a.discussed),
                    done: starts(&a.done),
                })
                .filter(|a| !a.discussed.is_empty() || !a.done.is_empty())
                .collect(),
        }
    }
}
