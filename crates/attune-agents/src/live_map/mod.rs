//! The Live Map: what a meeting has been about so far, kept while it
//! records. Each topic with the passages on it and a running summary; the
//! open loops (questions nobody has answered, items parked for later,
//! disagreements), closed when a later passage resolves them; what each
//! speaker keeps wanting or worrying about; where someone moved to end the
//! meeting; and how far it has got with each agenda item.
//!
//! During recording (and at Stop), [`decision::Mapper`] drives the map on the
//! local decision model (`H2O-Lightning-4B`, `POST /v1/systemone`) with
//! [`topic_nlp::TopicNlpIndex`]. After Stop, Map Meeting, Map Again, and
//! imported-meeting mapping run on the post-meeting Gemma 4 model: the model
//! proposes changes as a [`Reply`] ([`reply`]), constrained by the schema
//! [`schema::for_map`] builds, and [`LiveMap::apply`] checks each change so
//! everything the map holds cites passages of this meeting.
//!
//! The map cites the passages the window
//! shows (`attune_core::transcript::Passage`), the transcript the session
//! publishes. A passage keeps its ID while its words are corrected.
//!
//! The person can close, reopen or remove a loop, or make it an action item
//! ([`LoopEdit`]): the loop is theirs from then on,
//! and the model can no longer change it.
//!
//! Speakers are never stored by name: what the model writes refers to them
//! as `{P1}` ([`attune_core::speakers::reference`]), and the window shows the speaker's
//! current label in its place.

pub mod decision;
pub mod prompts;
pub mod reply;
pub mod schema;
pub mod topic_nlp;
pub mod view;

use std::collections::BTreeMap;

use attune_core::time::StreamTime;
use attune_core::transcript::{PassageId, SpeakerId};

/// The kinds of loop, kept with the meeting when one is left open at Stop.
pub use attune_core::outcomes::LoopKind;
pub use reply::{Op, Reply, TopicUpdate, TurnTopic};

use crate::meeting::AgendaItem;

/// One subject the meeting spends minutes on, by the model's slug
/// ("dns-failover"), stable for the meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topic {
    pub id: String,
    pub label: String,
    pub passages: Vec<PassageId>,
    /// What was said on it and where it landed, rewritten as it grows.
    pub summary: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopStatus {
    Open,
    Parked,
    Closed,
    /// The person said it is not a loop: never shown.
    Removed,
}

impl LoopStatus {
    fn code(self) -> &'static str {
        match self {
            LoopStatus::Open => "open",
            LoopStatus::Parked => "parked",
            LoopStatus::Closed => "closed",
            LoopStatus::Removed => "removed",
        }
    }
}

/// What a closed loop says when the person made it an action item.
pub const BECAME_AN_ACTION_ITEM: &str = "Became an action item";

/// A change the person makes to a loop (and Make Action Item, which closes
/// it so).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopEdit {
    /// Resolved.
    Close,
    Reopen,
    /// Not a loop.
    Remove,
    /// An action item to follow it up, among the meeting's outcomes; the
    /// loop closes.
    ActionItem,
}

/// Something the meeting leaves open, by the model's ID ("L3").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenLoop {
    pub id: String,
    pub kind: LoopKind,
    pub text: String,
    pub status: LoopStatus,
    /// The passages that raised it.
    pub passages: Vec<PassageId>,
    /// How it was resolved, once closed.
    pub outcome: Option<String>,
    pub closing: Vec<PassageId>,
    /// The person closed, reopened, removed it or made it an action item:
    /// the model may no longer change it.
    pub edited: bool,
}

impl OpenLoop {
    /// Still needs an answer: open or parked.
    pub fn is_unresolved(&self) -> bool {
        matches!(self.status, LoopStatus::Open | LoopStatus::Parked)
    }

    /// The model may still change it.
    fn is_the_models(&self) -> bool {
        !self.edited && self.status != LoopStatus::Removed
    }

    /// The action item the person made of it: a parked item is already a
    /// task; a question or disagreement becomes a follow-up.
    pub fn action_item(&self) -> String {
        match self.kind {
            LoopKind::Parked => self.text.clone(),
            LoopKind::Question | LoopKind::Disagreement => format!("Follow up: {}", self.text),
        }
    }
}

/// What one speaker wants or worries about, by the model's ID ("T2"),
/// citing only that speaker's passages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub id: String,
    pub text: String,
    pub passages: Vec<PassageId>,
}

/// Where the meeting took up an agenda item, and where it met the item's
/// done-when, by the item's ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgendaProgress {
    pub id: String,
    pub discussed: Vec<PassageId>,
    pub done: Vec<PassageId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveMap {
    pub topics: Vec<Topic>,
    pub loops: Vec<OpenLoop>,
    pub themes: Vec<Theme>,
    /// The passage where someone moved to end the meeting, if any.
    pub wrap_up: Option<PassageId>,
    /// One entry per agenda item; empty for a meeting without an agenda.
    pub agenda: Vec<AgendaProgress>,
}

/// A change of a reply that did not hold, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub item: String,
    pub reason: &'static str,
}

/// A passage a reply may cite, under the alias the request gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cited {
    pub id: PassageId,
    pub start: StreamTime,
    pub speaker: Option<SpeakerId>,
}

impl LiveMap {
    /// An empty map that tracks `agenda`.
    pub fn with_agenda(agenda: &[AgendaItem]) -> LiveMap {
        LiveMap {
            agenda: agenda
                .iter()
                .map(|item| AgendaProgress {
                    id: item.id.clone(),
                    discussed: Vec::new(),
                    done: Vec::new(),
                })
                .collect(),
            ..LiveMap::default()
        }
    }

    pub fn topic_of(&self, passage: PassageId) -> Option<&Topic> {
        self.topics.iter().find(|t| t.passages.contains(&passage))
    }

    /// Loops that still need an answer.
    pub fn unresolved_loops(&self) -> impl Iterator<Item = &OpenLoop> {
        self.loops.iter().filter(|l| l.is_unresolved())
    }

    /// Applies the person's `edit` to loop `id`, which is theirs from then
    /// on. False for a loop the map does not have,
    /// or one already removed.
    pub fn edit(&mut self, id: &str, edit: LoopEdit) -> bool {
        let Some(found) = self
            .loops
            .iter_mut()
            .find(|l| l.id == id && l.status != LoopStatus::Removed)
        else {
            return false;
        };
        match edit {
            LoopEdit::Close => found.status = LoopStatus::Closed,
            LoopEdit::ActionItem => {
                found.status = LoopStatus::Closed;
                found.outcome = Some(BECAME_AN_ACTION_ITEM.into());
            }
            LoopEdit::Reopen => {
                found.status = LoopStatus::Open;
                found.outcome = None;
                found.closing.clear();
            }
            LoopEdit::Remove => found.status = LoopStatus::Removed,
        }
        found.edited = true;
        true
    }

    /// Applies a reply. `cited` are the passages the reply may cite, by the
    /// alias the request sent. Each change that does not hold is left out
    /// and its reason returned; the rest apply.
    pub fn apply(&mut self, reply: &Reply, cited: &BTreeMap<String, Cited>) -> Vec<Rejection> {
        let mut rejected = Vec::new();
        let mut reject = |item: String, reason| rejected.push(Rejection { item, reason });
        for update in &reply.topics {
            if let Err(reason) = self.introduce(update) {
                reject(format!("topic {}", update.slug), reason);
            }
        }
        for (alias, _) in &reply.turn_topics {
            if !cited.contains_key(alias) {
                reject(format!("turn {alias}"), "cites unknown turns");
            }
        }
        // Membership follows the transcript, whatever order the reply
        // listed turns in, and so does "=".
        let mut order: Vec<&Cited> = cited.values().collect();
        order.sort_by_key(|c| c.start);
        let mut assignments: Vec<(&Cited, &str, &TurnTopic)> = reply
            .turn_topics
            .iter()
            .filter_map(|(alias, topic)| Some((cited.get(alias)?, alias.as_str(), topic)))
            .collect();
        assignments.sort_by_key(|(c, _, _)| c.start);
        for (passage, alias, topic) in assignments {
            match topic {
                TurnTopic::Slug(slug) => self.assign(passage.id, Some(slug)),
                TurnTopic::None => self.assign(passage.id, None),
                TurnTopic::SameAsPrevious => {
                    let previous = order
                        .iter()
                        .rev()
                        .filter(|c| c.start < passage.start && c.id != passage.id)
                        .find_map(|c| self.topic_of(c.id))
                        .map(|t| t.id.clone());
                    match previous {
                        Some(slug) => self.assign(passage.id, Some(&slug)),
                        None => reject(format!("turn {alias}"), "same topic as no earlier turn"),
                    }
                }
            }
        }
        self.topics.retain(|t| !t.passages.is_empty());
        for update in &reply.summaries {
            if let Err(reason) = self.rewrite(update) {
                reject(format!("summary {}", update.slug), reason);
            }
        }
        for op in &reply.ops {
            if let Err(reason) = self.apply_op(op, cited) {
                reject(format!("{op:?}"), reason);
            }
        }
        rejected
    }

    fn introduce(&mut self, update: &TopicUpdate) -> Result<(), &'static str> {
        if self.topics.iter().any(|t| t.id == update.slug) {
            return Err("topic already exists");
        }
        let label = update.label.clone().ok_or("new topic without a label")?;
        self.topics.push(Topic {
            id: update.slug.clone(),
            label,
            passages: Vec::new(),
            summary: update.summary.clone(),
        });
        Ok(())
    }

    fn rewrite(&mut self, update: &TopicUpdate) -> Result<(), &'static str> {
        let topic = self
            .topics
            .iter_mut()
            .find(|t| t.id == update.slug)
            .ok_or("unknown topic")?;
        if let Some(summary) = &update.summary {
            topic.summary = Some(summary.clone());
        }
        // A topic keeps the label it started with: the model tends to
        // relabel a returning topic after its latest passage. Unless it has
        // no label yet or was only derived from the slug.
        if let Some(label) = &update.label
            && (topic.label.is_empty() || topic.label == label_from_slug(&update.slug))
        {
            topic.label = label.clone();
        }
        Ok(())
    }

    /// `None` takes the passage out of every topic.
    fn assign(&mut self, passage: PassageId, slug: Option<&str>) {
        for topic in &mut self.topics {
            topic.passages.retain(|p| *p != passage);
        }
        let Some(slug) = slug else { return };
        match self.topics.iter_mut().find(|t| t.id == slug) {
            Some(topic) => topic.passages.push(passage),
            None => self.topics.push(Topic {
                id: slug.to_string(),
                label: label_from_slug(slug),
                passages: vec![passage],
                summary: None,
            }),
        }
    }

    fn apply_op(&mut self, op: &Op, cited: &BTreeMap<String, Cited>) -> Result<(), &'static str> {
        let passages: Vec<&Cited> = op.turns().iter().filter_map(|a| cited.get(a)).collect();
        if op.turns().is_empty() || passages.len() != op.turns().len() {
            return Err("cites unknown turns");
        }
        let ids: Vec<PassageId> = passages.iter().map(|c| c.id).collect();
        match op {
            Op::OpenLoop { id, kind, text, .. } => {
                if self.loops.iter().any(|l| l.id == *id) {
                    return Err("loop id already used");
                }
                // A small model under a grammar can repeat itself; the same
                // question again is the same loop.
                if let Some(same) = self
                    .loops
                    .iter_mut()
                    .find(|l| l.is_unresolved() && normalized(&l.text) == normalized(text))
                {
                    if same.edited {
                        return Err("loop was edited by the user");
                    }
                    add_all(&mut same.passages, &ids);
                    return Ok(());
                }
                self.loops.push(OpenLoop {
                    id: id.clone(),
                    kind: *kind,
                    text: text.clone(),
                    status: if *kind == LoopKind::Parked {
                        LoopStatus::Parked
                    } else {
                        LoopStatus::Open
                    },
                    passages: ids,
                    outcome: None,
                    closing: Vec::new(),
                    edited: false,
                });
            }
            Op::ParkLoop { id, .. } => {
                let found = self.loop_mut(id)?;
                if found.status != LoopStatus::Open {
                    return Err("only an open loop can be parked");
                }
                found.status = LoopStatus::Parked;
            }
            Op::ReopenLoop { id, .. } => {
                let found = self.loop_mut(id)?;
                if found.status == LoopStatus::Open {
                    return Err("loop is already open");
                }
                found.status = LoopStatus::Open;
                found.outcome = None;
                found.closing.clear();
            }
            Op::CloseLoop { id, outcome, .. } => {
                let found = self.loop_mut(id)?;
                if found.status == LoopStatus::Closed {
                    return Err("loop is already closed");
                }
                if ids.iter().all(|id| found.passages.contains(id)) {
                    return Err("loop cannot close on its own raising passage");
                }
                found.status = LoopStatus::Closed;
                found.outcome = Some(outcome.clone());
                found.closing = ids;
            }
            Op::Theme { id, text, .. } => {
                let speaker = passages[0].speaker;
                if passages.iter().any(|c| c.speaker != speaker) {
                    return Err("theme cites several speakers");
                }
                let speaker_of = |theme: &Theme| {
                    theme
                        .passages
                        .first()
                        .and_then(|p| cited.values().find(|c| c.id == *p))
                        .map(|c| c.speaker)
                };
                // A new ID whose text repeats one of the speaker's themes
                // grows that theme.
                let index = id
                    .as_ref()
                    .and_then(|id| self.themes.iter().position(|t| t.id == *id))
                    .or_else(|| {
                        let text = normalized(text.as_deref()?);
                        self.themes.iter().position(|t| {
                            normalized(&t.text) == text && speaker_of(t) == Some(speaker)
                        })
                    });
                match index {
                    Some(index) => {
                        if speaker_of(&self.themes[index]).is_some_and(|s| s != speaker) {
                            return Err("theme belongs to another speaker");
                        }
                        let theme = &mut self.themes[index];
                        add_all(&mut theme.passages, &ids);
                        if id.is_some()
                            && let Some(text) = text
                        {
                            theme.text = text.clone();
                        }
                    }
                    None => {
                        let text = text.clone().ok_or("new theme without text")?;
                        let id = id.clone().ok_or("new theme without an id")?;
                        self.themes.push(Theme {
                            id,
                            text,
                            passages: ids,
                        });
                    }
                }
            }
            Op::WrapUp { .. } => self.wrap_up = ids.last().copied(),
            Op::Agenda { id, done, .. } => {
                let item = self
                    .agenda
                    .iter_mut()
                    .find(|a| a.id == *id)
                    .ok_or("unknown agenda item")?;
                if !item.done.is_empty() {
                    return Err("agenda item is already done");
                }
                add_all(&mut item.discussed, &ids);
                if *done {
                    item.done = ids;
                }
            }
        }
        Ok(())
    }

    /// A loop the model may change.
    fn loop_mut(&mut self, id: &str) -> Result<&mut OpenLoop, &'static str> {
        let found = self
            .loops
            .iter_mut()
            .find(|l| l.id == id)
            .ok_or("unknown loop")?;
        if !found.is_the_models() {
            return Err("loop was edited by the user");
        }
        Ok(found)
    }

    /// The loops the model may still change: not the person's, not removed.
    pub fn models_loops(&self) -> impl Iterator<Item = &OpenLoop> {
        self.loops.iter().filter(|l| l.is_the_models())
    }

    /// The map in the compact form the model needs to keep using the same
    /// IDs. `speaker` gives a cited
    /// passage's speaker reference.
    pub fn state_summary(&self, speaker: impl Fn(PassageId) -> Option<String>) -> String {
        let mut lines = Vec::new();
        if let Some(topics) = self.topic_list() {
            lines.push(format!("Topics: {topics}"));
        }
        for topic in &self.topics {
            if let Some(summary) = &topic.summary {
                lines.push(format!("{} summary: {summary}", topic.id));
            }
        }
        for open in self
            .loops
            .iter()
            .filter(|l| l.status != LoopStatus::Removed)
        {
            let outcome = open
                .outcome
                .as_ref()
                .map(|o| format!(" → {o}"))
                .unwrap_or_default();
            lines.push(format!(
                "{} [{}, {}] {}{outcome}",
                open.id,
                open.kind.code(),
                open.status.code(),
                open.text
            ));
        }
        for theme in &self.themes {
            if let Some(speaker) = theme.passages.first().and_then(|p| speaker(*p)) {
                lines.push(format!("{} [theme of {speaker}] {}", theme.id, theme.text));
            }
        }
        for item in &self.agenda {
            if !item.discussed.is_empty() {
                let state = if item.done.is_empty() {
                    "discussed"
                } else {
                    "done"
                };
                lines.push(format!("{} [agenda, {state}]", item.id));
            }
        }
        lines.join("\n")
    }

    /// "slug (Label), ..." for the prompt.
    pub fn topic_list(&self) -> Option<String> {
        (!self.topics.is_empty()).then(|| {
            self.topics
                .iter()
                .map(|t| format!("{} ({})", t.id, t.label))
                .collect::<Vec<_>>()
                .join(", ")
        })
    }
}

/// A label for a slug the reply used without introducing: "dns-failover"
/// becomes "Dns failover".
pub fn label_from_slug(slug: &str) -> String {
    let words = slug
        .split(['-', '_'])
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn add_all(into: &mut Vec<PassageId>, ids: &[PassageId]) {
    for id in ids {
        if !into.contains(id) {
            into.push(*id);
        }
    }
}

/// Trimmed, lower-cased, runs of whitespace as one space, for comparing
/// wording.
fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The next ID with `prefix` after those in `ids`: "L4" after "L1" and "L3".
pub fn next_id<'a>(prefix: &str, ids: impl Iterator<Item = &'a str>) -> String {
    let highest = ids
        .filter_map(|id| id.strip_prefix(prefix)?.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("{prefix}{}", highest + 1)
}
