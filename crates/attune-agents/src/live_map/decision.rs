//! Decision-model Live Map: one `/v1/systemone` request per settled passage
//! with the small `map` state (setup, recent topics, active open loops, and
//! the passage itself), wired to [`TopicNlpIndex`] for topic tiers, phrase
//! groups, novelty cues and naming candidates.
//!
//! The output is [`LiveMap`]. Live decisions and tasks are kept internally on
//! [`Mapper`] until the UI adds a place for them.

use std::collections::{BTreeMap, HashMap};

use attune_core::alerts::Rule;
use attune_core::coach::normalize_user_name;
use attune_core::language::Language;
use attune_core::meeting_types::MeetingType;
use attune_core::transcript::{PassageId, SpeakerId};
use serde_json::{Map, Value, json};

use crate::alerts;
use crate::client::{ChatRequest, DecisionReply, DecisionRequest};
use crate::live_map::topic_nlp::TopicNlpIndex;
use crate::live_map::view::{self, AgendaState};
use crate::live_map::{LiveMap, LoopEdit, LoopKind, LoopStatus, OpenLoop, Topic};
use crate::meeting::AgendaItem;

/// Topics a passage may join besides a new one: the most recently active.
const TOPIC_CHOICES: usize = 6;
/// Name candidates a naming question offers, at most.
const CANDIDATES: usize = 6;
/// A candidate names a topic only above this probability; below it the
/// topic stays unnamed (or keeps its existing name).
const NAME_FLOOR: f64 = 0.5;
/// A topic is renamed only when the new name beats the current one by this
/// much in the same answer.
const RENAME_MARGIN: f64 = 0.2;
/// A yes-or-no map question counts as yes at this probability.
const YES: f64 = 0.5;
/// Closing a loop requires both a strong winning probability and a clear
/// margin over `"none"`, so topic changes or deferrals do not close open items.
const LOOP_CLOSE_FLOOR: f64 = 0.70;
const LOOP_CLOSE_MARGIN: f64 = 0.30;
/// A passage opens a new loop when its winning non-`none` kind reaches
/// `LOOP_OPEN_FLOOR`. In a long monologue (`>= LONG_MONOLOGUE_WORDS`), a
/// single deferred issue sits inside many framing sentences and splits
/// probability mass, so it opens when `1 - p(none) >= LOOP_OPEN_SIGNAL` and
/// the winning kind reaches `LOOP_OPEN_LONG_FLOOR`.
const LOOP_OPEN_FLOOR: f64 = 0.70;
const LOOP_OPEN_SIGNAL: f64 = 0.75;
const LOOP_OPEN_LONG_FLOOR: f64 = 0.60;
/// Cap on unresolved open loops carried in state and `closes`, keeping
/// prompts lean as a live meeting grows.
const LOOP_CHOICES: usize = 4;
/// A passage of this many words or fewer is a backchannel: its topic
/// question offers only the current topic, new and none.
const SHORT_WORDS: usize = 4;
/// A passage of this many words or more carries its own context: its topic
/// question offers only the current topic, new and none, plus an NLP cue.
const LONG_WORDS: usize = 250;
/// A long monologue by a speaker not yet heard on the active topic opens a
/// new topic when its non-background novelty is at least `HIGH_NOVELTY_RATIO`
/// and its lexical similarity to the active topic is below
/// `LOW_SIMILARITY_MAX`.
const LONG_MONOLOGUE_WORDS: usize = 150;
const HIGH_NOVELTY_RATIO: f64 = 0.75;
const LOW_SIMILARITY_MAX: f64 = 0.25;

/// Sanitizes a user-confirmed speaker name for inclusion in a single-line
/// `/v1/systemone` choice description: replaces control characters with spaces
/// and delegates whitespace collapsing and length capping
/// ([`attune_core::coach::MAX_USER_NAME`]) to [`normalize_user_name`].
fn sanitize_speaker_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    normalize_user_name(&cleaned)
}

/// Formats a speaker's choice description for the `owner` question:
/// `"<Name> (<default>)"` when a confirmed name is present and distinct from
/// the default (`"You"` / `"Speaker N"`), or the default label verbatim when
/// unnamed (keeping prompts byte-identical without confirmed names).
pub fn owner_label_for(speaker: SpeakerId, confirmed_name: Option<&str>) -> String {
    let default = speaker.to_string();
    match confirmed_name.and_then(sanitize_speaker_name) {
        Some(name) if !name.eq_ignore_ascii_case(&default) => format!("{name} ({default})"),
        _ => default,
    }
}

/// One settled passage handed to [`Mapper::add_passage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassageInput {
    pub id: PassageId,
    pub speaker: Option<SpeakerId>,
    pub text: String,
}

/// A decision or task detected while mapping (kept internally by [`Mapper`]).
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionOutcome {
    pub passage: PassageId,
    pub text: String,
    pub owner: Option<SpeakerId>,
    pub probability: f64,
}

/// Telemetry from one [`Mapper::add_passage`] or [`Mapper::finish`] step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepStats {
    pub changed: bool,
    pub questions: usize,
    pub input_tokens: u64,
}

/// A settled passage as the mapper knows it.
struct Known {
    id: PassageId,
    alias: String,
    speaker: Option<SpeakerId>,
    text: String,
    topic: Option<usize>,
    /// Whether the model has already been asked about this passage.
    asked: bool,
}

/// What [`LiveMap`] does not keep about a topic.
#[derive(Default)]
struct TopicNotes {
    /// The label's source: a candidate phrase (and its last probability),
    /// an agenda item (`agenda:<id>`), an abstractive prose title
    /// (`prose:<title>`), or `None` while unnamed.
    named: Option<(String, f64)>,
    since_named: usize,
    /// Passage count when the live abstractive summary was last written.
    summarized_at: usize,
    agenda_votes: BTreeMap<String, usize>,
}

impl TopicNotes {
    fn is_agenda(&self) -> bool {
        self.named
            .as_ref()
            .is_some_and(|(n, _)| n.starts_with("agenda:"))
    }

    fn is_prose(&self) -> bool {
        self.named
            .as_ref()
            .is_some_and(|(n, _)| n.starts_with("prose:"))
    }

    /// Agenda- and prose-named topics are never overwritten by extractive
    /// `topic_nlp` candidate pairs (`"X & Y"`).
    fn blocks_extractive_name(&self) -> bool {
        self.is_agenda() || self.is_prose()
    }
}

/// The questions planned for one passage and what applying their answers needs.
struct Plan {
    index: usize,
    cur_candidates: Vec<String>,
    sentences: Vec<String>,
}

/// Which live topic-prose prompt variant `topic_prose_request` builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TopicProseMode {
    TitleOnly,
    TitleAndSummary,
    SummaryOnly,
}

/// Builds the exact `/v1/chat/completions` request for one live topic-prose
/// variant from `excerpts` in `language`.
pub(crate) fn topic_prose_chat(
    mode: TopicProseMode,
    language: Language,
    excerpts: &[String],
) -> ChatRequest {
    let lang = language.name();
    match mode {
        TopicProseMode::TitleAndSummary => {
            let instructions = format!(
                "Write a meeting topic title and a one-sentence live summary in {lang} for these passages. \
                 Reply with JSON only: {{\"title\": \"...\", \"summary\": \"...\"}}. \
                 Title: 2 to 4 short words naming the single main theme; never join two unrelated fragments with '&', \
                 no speaker names, no quotes, no trailing punctuation. \
                 Summary: one short complete sentence (at most 25 words) stating what is being discussed or decided, grounded in the passages."
            );
            let mut request =
                ChatRequest::new(instructions, excerpts.join("\n")).with_schema(json!({
                    "type": "object",
                    "properties": {
                        "title": {"type": "string", "maxLength": 80},
                        "summary": {"type": "string", "maxLength": 420}
                    },
                    "required": ["title", "summary"],
                    "additionalProperties": false
                }));
            request.max_tokens = 160;
            request
        }
        TopicProseMode::SummaryOnly => {
            let instructions = format!(
                "Write a one-sentence live summary in {lang} for these meeting passages. \
                 Reply with JSON only: {{\"summary\": \"...\"}}. \
                 One short complete sentence (at most 25 words) stating what is being discussed or decided, grounded in the passages."
            );
            let mut request =
                ChatRequest::new(instructions, excerpts.join("\n")).with_schema(json!({
                    "type": "object",
                    "properties": {
                        "summary": {"type": "string", "maxLength": 420}
                    },
                    "required": ["summary"],
                    "additionalProperties": false
                }));
            request.max_tokens = 140;
            request
        }
        TopicProseMode::TitleOnly => {
            let instructions = format!(
                "Write one concise 2 to 4 word meeting topic heading in {lang} naming the single main theme. \
                 Reply with JSON only: {{\"title\": \"...\"}}. \
                 Never join two unrelated fragments with '&', no speaker names, no quotes, no trailing punctuation."
            );
            let mut request =
                ChatRequest::new(instructions, excerpts.join("\n")).with_schema(json!({
                    "type": "object",
                    "properties": {
                        "title": {"type": "string", "maxLength": 80}
                    },
                    "required": ["title"],
                    "additionalProperties": false
                }));
            request.max_tokens = 32;
            request
        }
    }
}

/// Stateful per-meeting mapper driven by `/v1/systemone` probability answers.
pub struct Mapper {
    nlp: TopicNlpIndex,
    language: Language,
    meeting_type: MeetingType,
    agenda: Vec<AgendaItem>,
    rules: Vec<Rule>,
    summary_cadence: usize,
    map: LiveMap,
    notes: Vec<TopicNotes>,
    known: Vec<Known>,
    decisions: Vec<DecisionOutcome>,
    actions: Vec<DecisionOutcome>,
    /// Confirmed speaker names used in `owner` choice labels (`Name (Speaker N)`).
    /// Unconfirmed auto-detected guesses are omitted; `state` and all non-owner
    /// prompts keep the stable default labels (`You` / `Speaker N`) so mid-meeting
    /// renames never invalidate the shared KV prefix cache or perturb other tasks.
    speaker_names: BTreeMap<SpeakerId, String>,
    /// Each rule's probability at each passage (when `rules` is non-empty).
    alert_p: Vec<(usize, PassageId, f64)>,
}

impl Mapper {
    /// Starts an empty mapper for one meeting.
    ///
    /// Pass `rules` when evaluating alert rules inside the same request;
    /// pass an empty `Vec` when [`crate::Alerts`] evaluates them separately.
    pub fn new(
        language: Language,
        meeting_type: MeetingType,
        agenda: Vec<AgendaItem>,
        rules: Vec<Rule>,
        summary_cadence: usize,
    ) -> Mapper {
        let agenda_topics: Vec<&str> = agenda.iter().map(|item| item.topic.as_str()).collect();
        let nlp = TopicNlpIndex::new(language, &agenda_topics);
        Mapper {
            nlp,
            language,
            map: LiveMap::with_agenda(&agenda),
            meeting_type,
            agenda,
            rules,
            summary_cadence: summary_cadence.max(1),
            notes: Vec::new(),
            known: Vec::new(),
            decisions: Vec::new(),
            actions: Vec::new(),
            speaker_names: BTreeMap::new(),
            alert_p: Vec::new(),
        }
    }

    /// Updates the user-confirmed speaker names used when building `owner`
    /// choice options. Passing an empty map leaves every prompt byte-identical
    /// to unnamed mode; updating mid-meeting never mutates `state` or re-asks
    /// earlier passages.
    pub fn set_speaker_names(&mut self, names: BTreeMap<SpeakerId, String>) {
        self.speaker_names.clear();
        for (speaker, raw) in names {
            if let Some(clean) = sanitize_speaker_name(&raw) {
                self.speaker_names.insert(speaker, clean);
            }
        }
    }

    pub fn map(&self) -> &LiveMap {
        &self.map
    }

    /// Builds a short abstractive chat request for `topic_index` on the resident
    /// decision model:
    /// - Initial title (`< 3` passages, not yet agenda- or prose-named):
    ///   `{"title"}`.
    /// - First summary (at `>= 3` passages, or on `final_pass` at Stop):
    ///   `{"title", "summary"}` for non-agenda topics (refining the initial
    ///   title once with fuller context), or `{"summary"}` for agenda topics.
    /// - Later summary refreshes (every 6 new passages, or on `final_pass` when
    ///   new passages arrived since the last summary): `{"summary"}` only,
    ///   keeping the topic's title stable.
    pub fn topic_prose_request(&self, topic_index: usize, final_pass: bool) -> Option<ChatRequest> {
        const SUMMARY_MIN_PASSAGES: usize = 3;
        const SUMMARY_REFRESH_STEP: usize = 6;

        let topic = self.map.topics.get(topic_index)?;
        let note = self.notes.get(topic_index)?;
        let count = topic.passages.len();
        if count == 0 {
            return None;
        }
        let needs_title = !note.blocks_extractive_name();
        let needs_summary = if final_pass {
            topic.summary.is_none() || count > note.summarized_at
        } else {
            count >= SUMMARY_MIN_PASSAGES
                && (topic.summary.is_none() || count >= note.summarized_at + SUMMARY_REFRESH_STEP)
        };
        if !needs_summary && !needs_title {
            return None;
        }

        let window = if needs_summary { 6 } else { 3 };
        let start = count.saturating_sub(window);
        let excerpts: Vec<String> = topic.passages[start..]
            .iter()
            .filter_map(|pid| self.known.iter().find(|k| k.id == *pid))
            .map(|k| format!("{}: {}", self.speaker_label(k.speaker), k.text.trim()))
            .collect();
        if excerpts.is_empty() {
            return None;
        }
        let include_title = needs_title || (!note.is_agenda() && topic.summary.is_none());
        let mode = if needs_summary && include_title {
            TopicProseMode::TitleAndSummary
        } else if needs_summary {
            TopicProseMode::SummaryOnly
        } else {
            TopicProseMode::TitleOnly
        };
        Some(topic_prose_chat(mode, self.language, &excerpts))
    }

    /// Applies an abstractive title and/or 1-sentence summary JSON reply for
    /// `topic_index`. Agenda-named topics keep their agenda title; non-JSON
    /// replies are ignored so malformed output never leaks into the map.
    pub fn apply_topic_prose(&mut self, topic_index: usize, reply: &str) -> bool {
        let Some(topic) = self.map.topics.get_mut(topic_index) else {
            return false;
        };
        let Some(note) = self.notes.get_mut(topic_index) else {
            return false;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(reply.trim()) else {
            return false;
        };
        let cleaned_title = parsed
            .get("title")
            .and_then(Value::as_str)
            .map(clean_title)
            .unwrap_or_default();
        let raw_summary = parsed
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 420);

        let mut changed = false;
        let can_update_title = !note.is_agenda() && (!note.is_prose() || topic.summary.is_none());
        if can_update_title && !cleaned_title.is_empty() {
            if cleaned_title != topic.label {
                topic.label = cleaned_title.clone();
                changed = true;
            }
            note.named = Some((format!("prose:{cleaned_title}"), 1.0));
            note.since_named = 0;
        }
        if let Some(summary) = raw_summary {
            topic.summary = Some(summary.to_string());
            note.summarized_at = topic.passages.len();
            changed = true;
        }
        changed
    }

    pub fn decisions(&self) -> &[DecisionOutcome] {
        &self.decisions
    }

    pub fn actions(&self) -> &[DecisionOutcome] {
        &self.actions
    }

    pub fn alert_probabilities(&self) -> &[(usize, PassageId, f64)] {
        &self.alert_p
    }

    /// Applies the person's edit to loop `id`. Once edited, the loop leaves
    /// `OPEN ITEMS:` and `closes` so the model can no longer change it.
    pub fn edit_loop(&mut self, id: &str, edit: LoopEdit) -> bool {
        self.map.edit(id, edit)
    }

    /// Whether [`add_passage`](Self::add_passage) needs a model request for
    /// `passage`. Empty passages and already-asked passages update locally
    /// without calling the server.
    fn is_backchannel(&self, text: &str) -> bool {
        !self.map.topics.is_empty() && !text.contains('?') && text.split_whitespace().count() < 4
    }

    pub fn needs_request(&self, passage: &PassageInput) -> bool {
        if passage.text.split_whitespace().next().is_none() || self.is_backchannel(&passage.text) {
            return false;
        }
        self.known
            .iter()
            .find(|k| k.id == passage.id)
            .is_none_or(|k| !k.asked)
    }

    /// Processes one settled passage in one `/v1/systemone` request (plus an
    /// optional follow-up request on the same cached state prefix when a loop,
    /// action item, or newly discussed agenda item triggers one).
    ///
    /// If `ask` returns an error, the passage is not kept so the caller can
    /// retry it cleanly.
    pub fn add_passage<E>(
        &mut self,
        passage: PassageInput,
        ask: &mut dyn FnMut(&DecisionRequest) -> Result<DecisionReply, E>,
    ) -> Result<StepStats, E> {
        if let Some(existing) = self.known.iter().position(|k| k.id == passage.id) {
            self.known[existing].speaker = passage.speaker;
            self.known[existing].text = passage.text;
            // Already asked passages only refresh their text/speaker for
            // future context without re-opening or self-closing loops.
            if self.known[existing].asked
                || self.known[existing]
                    .text
                    .split_whitespace()
                    .next()
                    .is_none()
            {
                return Ok(StepStats::default());
            }
            return self.ask_and_apply(existing, false, ask);
        }

        let index = self.known.len();
        self.known.push(Known {
            id: passage.id,
            alias: format!("p{}", index + 1),
            speaker: passage.speaker,
            text: passage.text,
            topic: None,
            asked: false,
        });

        // Empty passages (all fillers stripped by `readable`) need no request.
        if self.known[index].text.split_whitespace().next().is_none() {
            return Ok(StepStats::default());
        }

        // Short non-question backchannels once a topic is active are absorbed
        // into the current topic without spending a `/v1/systemone` call.
        if self.is_backchannel(&self.known[index].text) {
            let current = self.map.topics.len() - 1;
            let id = self.known[index].id;
            if !self.map.topics[current].passages.contains(&id) {
                self.map.topics[current].passages.push(id);
            }
            self.known[index].topic = Some(current);
            self.known[index].asked = true;
            return Ok(StepStats::default());
        }

        self.ask_and_apply(index, true, ask)
    }

    fn ask_and_apply<E>(
        &mut self,
        index: usize,
        pop_on_err: bool,
        ask: &mut dyn FnMut(&DecisionRequest) -> Result<DecisionReply, E>,
    ) -> Result<StepStats, E> {
        let (questions, plan) = self.plan(index);
        let state = self.state(&[index]);
        let mut total_questions = questions.len();
        let request = DecisionRequest::new(state.clone(), questions);
        let reply = match ask(&request) {
            Ok(reply) => reply,
            Err(error) => {
                if pop_on_err {
                    self.known.pop();
                }
                return Err(error);
            }
        };
        let mut answers = reply.answers;
        let mut tokens = reply.input_tokens;

        // Follow-up questions (`loop_sentence`, `owner`, `done_<id>`) ride on
        // the exact same state string so the server reuses the cached prefix.
        let followup = self.followup_questions(&plan, &answers);
        if !followup.is_empty() {
            total_questions += followup.len();
            let follow_request = DecisionRequest::new(state, followup);
            match ask(&follow_request) {
                Ok(extra) => {
                    tokens += extra.input_tokens;
                    for (k, v) in extra.answers {
                        answers.insert(k, v);
                    }
                }
                Err(error) => {
                    if pop_on_err {
                        self.known.pop();
                    }
                    return Err(error);
                }
            }
        }

        self.known[index].asked = true;
        let changed = self.apply(&plan, &answers);
        Ok(StepStats {
            changed,
            questions: total_questions,
            input_tokens: tokens,
        })
    }

    /// At Stop: requests final model-chosen titles for every non-agenda topic
    /// that is still unnamed or grew since its last naming pass.
    pub fn finish<E>(
        &mut self,
        ask: &mut dyn FnMut(&DecisionRequest) -> Result<DecisionReply, E>,
    ) -> Result<StepStats, E> {
        if self.known.is_empty() {
            return Ok(StepStats::default());
        }
        let last = self.known.len() - 1;
        let mut questions = Map::new();
        let mut name_due: Vec<(usize, Vec<String>)> = Vec::new();
        for t in 0..self.map.topics.len() {
            if !self.notes[t].blocks_extractive_name()
                && (self.notes[t].since_named > 0 || self.notes[t].named.is_none())
            {
                let titles = self.nlp.name_candidates(t as u32, CANDIDATES).titles;
                if let Some(q) = self.naming_question(&titles, t, last) {
                    questions.insert(format!("name_{t}"), q);
                    name_due.push((t, titles));
                }
            }
        }
        if questions.is_empty() {
            return Ok(StepStats::default());
        }
        let q_count = questions.len();
        let request = DecisionRequest::new(self.state(&[]), questions);
        let reply = ask(&request)?;
        let mut changed = false;
        for (t, titles) in &name_due {
            if let Some(answer) = reply.answers.get(&format!("name_{t}")) {
                self.notes[*t].since_named = 0;
                changed |= self.rename(*t, answer, titles);
            }
        }
        Ok(StepStats {
            changed,
            questions: q_count,
            input_tokens: reply.input_tokens,
        })
    }

    fn speaker_label(&self, speaker: Option<SpeakerId>) -> String {
        speaker.map_or_else(|| "Someone".into(), |s| s.to_string())
    }

    fn owner_label(&self, speaker: SpeakerId) -> String {
        owner_label_for(
            speaker,
            self.speaker_names.get(&speaker).map(String::as_str),
        )
    }

    /// The small `map` state shared by every question in one request: meeting
    /// type and language, agenda progress, recently active topics, active open
    /// loops, and the new passage(s).
    fn state(&self, window: &[usize]) -> String {
        let mut lines = vec![match self.language {
            Language::English => format!("MEETING: {}, held in English.", self.meeting_type.name),
            Language::Danish => format!("MEETING: {}, held in Danish.", self.meeting_type.name),
        }];
        if !self.agenda.is_empty() {
            lines.push("AGENDA:".into());
            for item in &self.agenda {
                let state = match view::agenda_state(item, &self.map) {
                    AgendaState::Open => "not taken up yet",
                    AgendaState::Discussed => "discussed, not done",
                    AgendaState::Done => "done",
                };
                lines.push(match &item.done_when {
                    Some(done) => {
                        format!("{}: {} (done when: {done}) [{state}]", item.id, item.topic)
                    }
                    None => format!("{}: {} [{state}]", item.id, item.topic),
                });
            }
        }
        let topics = self.recent_topics(self.known.len());
        if !topics.is_empty() {
            lines.push("RECENT TOPICS:".into());
            for t in topics {
                lines.push(format!(
                    "{}: {}",
                    self.map.topics[t].id,
                    self.prompt_topic_label(t)
                ));
            }
        }
        let exclude = (window.len() == 1).then(|| self.known[window[0]].id);
        let open = self.open_loops_for(exclude);
        if !open.is_empty() {
            lines.push("OPEN ITEMS:".into());
            for i in open {
                let l = &self.map.loops[i];
                lines.push(format!("{} ({}): {}", l.id, kind_name(l.kind), l.text));
            }
        }
        lines.push("NEW PASSAGES (most recent last):".into());
        for &index in window {
            let k = &self.known[index];
            lines.push(format!(
                "[{}] {}: {}",
                k.alias,
                self.speaker_label(k.speaker),
                k.text
            ));
        }
        lines.join("\n")
    }

    /// The topics a passage at `before` may join: the most recently used.
    fn recent_topics(&self, before: usize) -> Vec<usize> {
        let mut recent: Vec<usize> = Vec::new();
        for k in self.known[..before].iter().rev() {
            if let Some(t) = k.topic
                && !recent.contains(&t)
            {
                recent.push(t);
            }
            if recent.len() == TOPIC_CHOICES {
                break;
            }
        }
        recent
    }

    /// Label used inside model prompts for topic `t`: its named label once the
    /// model has named it, else its top NLP phrase or ID so prompts never stay
    /// blank while `Topic::label` remains empty until named.
    fn prompt_topic_label(&self, t: usize) -> String {
        let label = &self.map.topics[t].label;
        if !label.is_empty() {
            return label.clone();
        }
        self.nlp
            .phrase_group(t as u32, 1)
            .into_iter()
            .next()
            .map(|(p, _)| capitalized(&p))
            .unwrap_or_else(|| self.map.topics[t].id.clone())
    }

    /// Active open loops a passage may close: at most `LOOP_CHOICES`, excluding
    /// parked items (explicitly deferred for later), user-edited loops, and any
    /// loop raised on `exclude` (a loop cannot close on its own raising passage).
    fn open_loops_for(&self, exclude: Option<PassageId>) -> Vec<usize> {
        self.map
            .loops
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                l.status == LoopStatus::Open
                    && !l.edited
                    && exclude.is_none_or(|id| !l.passages.contains(&id))
            })
            .map(|(i, _)| i)
            .rev()
            .take(LOOP_CHOICES)
            .collect()
    }

    /// Follow-up questions triggered by the main pass: `loop_sentence`,
    /// `owner`, and `done_<id>` for an agenda item discussed for the first
    /// time on this passage.
    fn followup_questions(&self, plan: &Plan, answers: &Map<String, Value>) -> Map<String, Value> {
        let mut followup = Map::new();
        let p = &self.known[plan.index].alias;
        let words = self.known[plan.index].text.split_whitespace().count();
        if plan.sentences.len() >= 2 && answers.get("loop").is_some_and(|a| opens_loop(a, words)) {
            let mut options = Map::new();
            for (n, s) in plan.sentences.iter().enumerate().take(8) {
                options.insert(format!("s{}", n + 1), json!(quote(s, 25)));
            }
            followup.insert(
                "loop_sentence".into(),
                json!({
                    "type": "choice",
                    "instructions": format!("Which sentence of [{p}] states what is left open?"),
                    "criteria": options
                }),
            );
        }
        if answers
            .get("action")
            .and_then(|a| a["noul"].as_f64())
            .unwrap_or(0.0)
            >= YES
        {
            let mut owners = Map::new();
            let mut speakers: Vec<SpeakerId> =
                self.known.iter().filter_map(|k| k.speaker).collect();
            speakers.sort();
            speakers.dedup();
            for s in &speakers {
                owners.insert(owner_key(*s), json!(self.owner_label(*s)));
            }
            owners.insert("nobody".into(), json!("Nobody takes a task on"));
            followup.insert(
                "owner".into(),
                json!({
                    "type": "choice",
                    "instructions": format!("Who takes on the task in passage [{p}]?"),
                    "criteria": owners
                }),
            );
        }
        if let Some((item_id, prob)) = answers.get("agenda").and_then(top)
            && item_id != "none"
            && prob >= YES
            && let Some(item) = self.agenda.iter().find(|a| a.id == item_id)
            && view::agenda_state(item, &self.map) == AgendaState::Open
            && let Some(done_when) = &item.done_when
        {
            followup.insert(
                format!("done_{}", item.id),
                json!({
                    "type": "noul",
                    "instructions": format!(
                        "Agenda item {} ({}) is done when: {done_when}. Does passage [{p}] meet that?",
                        item.id, item.topic
                    )
                }),
            );
        }
        followup
    }

    /// Builds the main-pass questions for `self.known[index]`.
    fn plan(&self, index: usize) -> (Map<String, Value>, Plan) {
        let p = self.known[index].alias.clone();
        let mut questions = Map::new();

        // Topic: three tiers by word count.
        let recent = self.recent_topics(index);
        questions.insert("topic".into(), self.topic_question(index, &recent));

        // Naming: a topic has no label until the model names it;
        // `name_current` runs once the topic has grown by `summary_cadence`
        // passages (or while still unnamed on any non-backchannel passage).
        let current = recent.first().copied();
        let words = self.known[index].text.split_whitespace().count();
        let cur_candidates = current.map_or_else(Vec::new, |t| {
            self.nlp.name_candidates(t as u32, CANDIDATES).titles
        });
        let ask_cur = words > SHORT_WORDS
            && current.is_some_and(|t| {
                !self.notes[t].blocks_extractive_name()
                    && (self.notes[t].named.is_none()
                        || (words < LONG_WORDS
                            && self.notes[t].since_named >= self.summary_cadence))
            })
            && !cur_candidates.is_empty();
        if ask_cur
            && let Some(t) = current
            && let Some(q) = self.naming_question(&cur_candidates, t, index)
        {
            questions.insert("name_current".into(), q);
        }

        // Pure backchannels (<=4 words with no content keyphrases) carry no
        // loop, closure, agenda done-when, decision, action, or wrap-up.
        let backchannel = words <= SHORT_WORDS
            && self
                .nlp
                .passage_keyphrases(&self.known[index].text, 1)
                .is_empty();
        let sentences = sentences(&self.known[index].text);
        if !backchannel {
            let loop_ctx = if words < LONG_MONOLOGUE_WORDS {
                let before = &self.known[index.saturating_sub(2)..index];
                if before.is_empty() {
                    String::new()
                } else {
                    let lines: Vec<String> = before
                        .iter()
                        .map(|k| {
                            format!(
                                "[{}] {}: {}",
                                k.alias,
                                self.speaker_label(k.speaker),
                                trunc_words(&k.text, 24)
                            )
                        })
                        .collect();
                    format!("Preceding transcript:\n{}\n", lines.join("\n"))
                }
            } else {
                String::new()
            };
            questions.insert(
                "loop".into(),
                json!({
                    "type": "choice",
                    "instructions": format!(
                        "{loop_ctx}Classify whether passage [{p}] opens a real unresolved meeting loop. Ignore introductions, meeting facilitation, action requests, delegations, instructions asking someone to do a task, open brainstorming prompts, wrap-up remarks, procedural chair remarks, and cut-off fragments."
                    ),
                    "criteria": {
                        "none": "Nothing left open to track (including instructions, delegations, and polite requests for someone to do a task)",
                        "question": "Asks a concrete work, product, or decision question seeking an answer or voicing an open feasibility doubt (not an instruction, delegation, or request for someone to do a task)",
                        "disagreement": "Directly contradicts or refuses another speaker's point in an active exchange, leaving a dispute unresolved",
                        "parked": "Puts a subject or follow-up issue off for later, a future discussion, or committee work"
                    }
                }),
            );
        }
        let open = self.open_loops_for(Some(self.known[index].id));
        if !backchannel && !open.is_empty() {
            let mut options = Map::new();
            for &l in &open {
                options.insert(self.map.loops[l].id.clone(), json!(self.map.loops[l].text));
            }
            options.insert(
                "none".into(),
                json!("It does not directly answer, settle or decide any of the open items (including topic changes or promises to check later)"),
            );
            questions.insert(
                "closes".into(),
                json!({
                    "type": "choice",
                    "instructions": format!(
                        "Which open item, if any, does passage [{p}] directly answer, settle or decide? Changing the topic, deferring, or promising to check later does not close an open item."
                    ),
                    "criteria": options
                }),
            );
        }

        // Agenda.
        let not_done: Vec<&AgendaItem> = self
            .agenda
            .iter()
            .filter(|item| view::agenda_state(item, &self.map) != AgendaState::Done)
            .collect();
        if !not_done.is_empty() {
            let mut options = Map::new();
            for item in &not_done {
                options.insert(item.id.clone(), json!(item.topic));
            }
            options.insert("none".into(), json!("None of these agenda items"));
            questions.insert(
                "agenda".into(),
                json!({
                    "type": "choice",
                    "instructions": format!(
                        "Which agenda item does passage [{p}] discuss? Listing what the meeting will cover does not discuss an item."
                    ),
                    "criteria": options
                }),
            );
            if !backchannel {
                for item in &not_done {
                    // Only check `done_when` on items already under discussion;
                    // an item first opened on this passage gets `done_<id>` in
                    // the follow-up pass.
                    if view::agenda_state(item, &self.map) == AgendaState::Discussed
                        && let Some(done_when) = &item.done_when
                    {
                        questions.insert(
                            format!("done_{}", item.id),
                            json!({
                                "type": "noul",
                                "instructions": format!(
                                    "Agenda item {} ({}) is done when: {done_when}. Does passage [{p}] meet that?",
                                    item.id, item.topic
                                )
                            }),
                        );
                    }
                }
            }
        }

        // Decisions, tasks and wrap-up.
        if !backchannel {
            questions.insert(
                "decision".into(),
                json!({
                    "type": "noul",
                    "instructions": format!("Does passage [{p}] state a decision the meeting takes?")
                }),
            );
            questions.insert(
                "action".into(),
                json!({
                    "type": "noul",
                    "instructions": format!("In passage [{p}], does someone take on a task to do after the meeting?")
                }),
            );
            if self.map.wrap_up.is_none() {
                questions.insert(
                    "wrap_up".into(),
                    json!({
                        "type": "noul",
                        "instructions": format!("In passage [{p}], does someone move to end the meeting?")
                    }),
                );
            }
        }

        // Optional inline alert rules (unused when `Alerts` evaluates them on
        // its own `Priority::Live` thread).
        for (n, rule) in self.rules.iter().enumerate() {
            questions.insert(
                format!("alert_{n}"),
                json!({
                    "type": "noul",
                    "instructions": format!(
                        "Does passage [{p}] meet this condition: {}?",
                        alerts::condition(&rule.when)
                    )
                }),
            );
        }

        (
            questions,
            Plan {
                index,
                cur_candidates,
                sentences,
            },
        )
    }

    /// Three-tier topic question: backchannel (<=4 words), substantive (5-249
    /// words, with phrase groups and 2-turn context), or long speech (>=250
    /// words, with NLP novelty cue).
    fn topic_question(&self, index: usize, recent: &[usize]) -> Value {
        let known = &self.known[index];
        let p = known.alias.as_str();
        let words = known.text.split_whitespace().count();
        let current = recent.first().copied();
        let id = |t: usize| self.map.topics[t].id.as_str();
        let label = |t: usize| self.prompt_topic_label(t);
        let mut options = Map::new();

        if words <= SHORT_WORDS {
            if let Some(t) = current {
                let title = label(t);
                options.insert(
                    id(t).into(),
                    json!(format!("[CURRENT] {}", trunc_words(&title, 6))),
                );
            }
            options.insert("new".into(), json!("New topic"));
            options.insert("none".into(), json!("Empty filler / backchannel"));
            let rule = current.map_or(String::new(), |t| format!("Active: {}. ", id(t)));
            return json!({
                "type": "choice",
                "instructions": format!("{rule}Topic of [{p}]?"),
                "criteria": options
            });
        }

        let novelty = self.nlp.novelty(&known.text, current.map(|t| t as u32));
        let speaker = self.speaker_label(known.speaker);
        let new_speaker = current.is_some_and(|t| !self.nlp.speakers(t as u32).contains(&speaker));
        let key_phrases = self.nlp.passage_keyphrases(&known.text, 5);
        let percent = (novelty.ratio * 100.0).round() as u32;

        if words >= LONG_WORDS {
            if let Some(t) = current {
                let phrases = self.nlp.phrase_group(t as u32, 5);
                let phrases: Vec<&str> = phrases.iter().take(2).map(|(p, _)| p.as_str()).collect();
                let title = label(t);
                let title = trunc_words(&title, 6);
                options.insert(
                    id(t).into(),
                    json!(if phrases.is_empty() {
                        format!("[CURRENT] {title}")
                    } else {
                        format!("[CURRENT] {title} ({})", phrases.join(", "))
                    }),
                );
            }
            options.insert(
                "new".into(),
                json!("New topic or new speaker's distinct angle/point"),
            );
            options.insert("none".into(), json!("Filler only"));
            let (cue, rule) = match current {
                Some(t) => {
                    let unseen: Vec<&str> =
                        novelty.phrases.iter().take(3).map(String::as_str).collect();
                    let phrases_str = if unseen.is_empty() {
                        key_phrases
                            .iter()
                            .take(3)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    } else {
                        unseen.join(", ")
                    };
                    (
                        format!(
                            "NLP ({words}w{}): {phrases_str}; {percent}% new, lex {:.2} vs {}. ",
                            if new_speaker { ", new speaker" } else { "" },
                            novelty.similarity,
                            id(t)
                        ),
                        format!(
                            "Active: {}. Choose 'new' if new speaker opens a distinct theme or angle. ",
                            id(t)
                        ),
                    )
                }
                None => (String::new(), String::new()),
            };
            return json!({
                "type": "choice",
                "instructions": format!("{cue}{rule}Topic of [{p}]?"),
                "criteria": options
            });
        }

        // The current topic and the two others closest to the passage's words,
        // in the order the topics began.
        let mut others: Vec<usize> = recent
            .iter()
            .copied()
            .filter(|&t| Some(t) != current)
            .collect();
        others.sort_by(|&a, &b| {
            self.nlp
                .lexical_similarity(&known.text, b as u32)
                .total_cmp(&self.nlp.lexical_similarity(&known.text, a as u32))
        });
        let mut kept: Vec<usize> = current
            .into_iter()
            .chain(others.into_iter().take(2))
            .collect();
        kept.sort_unstable();
        for t in kept {
            let mut parts = vec![format!(
                "{}{}",
                if Some(t) == current { "[CURRENT] " } else { "" },
                label(t)
            )];
            let phrases: Vec<String> = self
                .nlp
                .phrase_group(t as u32, 5)
                .into_iter()
                .take(4)
                .map(|(p, _)| p)
                .collect();
            if !phrases.is_empty() {
                parts.push(format!("topic phrases: {}", phrases.join(", ")));
            }
            let tail = self
                .nlp
                .recent_tail(t as u32)
                .filter(|_| Some(t) == current);
            if let Some(tail) = tail.filter(|tail| !tail.is_empty()) {
                parts.push(format!("recent: {}", trunc_words(&tail, 18)));
            } else if let Some(opening) = self.nlp.opening(t as u32).filter(|o| !o.is_empty()) {
                parts.push(format!("opened with: {}", trunc_words(opening, 12)));
            }
            options.insert(id(t).into(), json!(parts.join(" | ")));
        }
        if current.is_some() {
            options.insert(
                "new".into(),
                json!("Starts a new topic, next agenda phase, or a new speaker opening a distinct main point whose focus differs from the listed topics"),
            );
            options.insert(
                "none".into(),
                json!("Pure empty filler only (e.g. 'Okay', 'Mm-hmm') with no tie to any topic; never use this for replies, follow-ups, or chair handoffs"),
            );
        } else {
            options.insert(
                "new".into(),
                json!("Starts a substantive subject, participant introductions, or an agenda item"),
            );
            options.insert(
                "none".into(),
                json!("Empty filler or a procedural chair opening that only opens the session or hands the floor to the first speaker (never use for introductions or agenda items)"),
            );
        }

        let before = &self.known[index.saturating_sub(2)..index];
        let preceding = if before.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = before
                .iter()
                .map(|k| {
                    let tag = k.topic.map_or(String::new(), |t| format!(" ({})", id(t)));
                    format!(
                        "[{}]{tag} {}: {}",
                        k.alias,
                        self.speaker_label(k.speaker),
                        trunc_words(&k.text, 24)
                    )
                })
                .collect();
            format!("Immediately preceding transcript:\n{}\n", lines.join("\n"))
        };
        let phrases = key_phrases
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let spoken = if new_speaker {
            " (speaker NOT yet heard on active topic)"
        } else {
            ""
        };
        let analysis = match current {
            Some(t) if words >= 45 && novelty.ratio >= 0.50 => format!(
                "NLP analysis of [{p}] ({words}w{spoken}): phrases=[{phrases}]; unseen in {}=[{}] ({percent}% new, lex overlap {:.2}).\n",
                id(t),
                novelty
                    .phrases
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
                novelty.similarity
            ),
            Some(_) if !phrases.is_empty() => {
                format!("NLP analysis of [{p}] ({words}w{spoken}): phrases=[{phrases}].\n")
            }
            _ => String::new(),
        };
        let rule = match current {
            Some(t) => format!(
                "Active topic: {0}. Rules: (1) Short turns, follow-ups, direct answers, and moderator/chair handoffs thanking the prior speaker belong to {0}. (2) Choose 'new' when [{p}] moves the meeting to a different subject, next phase, or a new speaker opens a substantial speech on a distinct sub-theme. ",
                id(t)
            ),
            None => format!(
                "No topic exists yet. Choose 'new' when [{p}] starts a subject, participant introductions, or an agenda item; choose 'none' only for empty filler or a chair opening that merely hands the floor to the first speaker. "
            ),
        };
        json!({
            "type": "choice",
            "instructions": format!("{preceding}{analysis}{rule}Which topic is passage [{p}] about?"),
            "criteria": options
        })
    }

    /// The question that names topic `t` from its phrase-group title candidates:
    /// a `choice` over 2+ candidates, or a `noul` confirmation for a single
    /// candidate. `None` when no candidates exist.
    fn naming_question(&self, candidates: &[String], t: usize, _index: usize) -> Option<Value> {
        if candidates.is_empty() {
            return None;
        }
        let phrases: Vec<String> = self
            .nlp
            .phrase_group(t as u32, 5)
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        let mut parts = Vec::new();
        if !phrases.is_empty() {
            parts.push(format!("phrases: {}", phrases.join(", ")));
        }
        if let Some(open) = self.nlp.opening(t as u32).filter(|o| !o.is_empty()) {
            parts.push(format!("opened with: {}", trunc_words(open, 20)));
        }
        let ctx = if parts.is_empty() {
            String::new()
        } else {
            format!("{} ({}). ", self.map.topics[t].id, parts.join("; "))
        };
        if candidates.len() == 1 {
            return Some(json!({
                "type": "noul",
                "instructions": format!(
                    "{ctx}Does the title \"{}\" accurately describe the main subject of {}?",
                    candidates[0], self.map.topics[t].id
                ),
            }));
        }
        let mut options = Map::new();
        for (n, c) in candidates.iter().enumerate() {
            options.insert(format!("c{}", n + 1), json!(c));
        }
        Some(json!({
            "type": "choice",
            "instructions": format!(
                "{ctx}Which title best captures the main subject of the passages on {} (prefer a clear descriptive title covering the core theme over a single narrow word)?",
                self.map.topics[t].id
            ),
            "criteria": options
        }))
    }

    /// Files a passage on topic `t` in the phrase index.
    fn file(&mut self, index: usize, t: usize) {
        let k = &self.known[index];
        let speaker = self.speaker_label(k.speaker);
        let (alias, text) = (k.alias.clone(), k.text.clone());
        self.nlp.add_passage(t as u32, &alias, &speaker, &text);
    }

    fn apply(&mut self, plan: &Plan, answers: &Map<String, Value>) -> bool {
        let index = plan.index;
        let id = self.known[index].id;
        let mut changed = false;

        // Agenda first: a topic on an agenda item takes its title.
        let mut agenda_item: Option<String> = None;
        if let Some((item, prob)) = answers.get("agenda").and_then(top)
            && item != "none"
            && prob >= YES
            && let Some(progress) = self.map.agenda.iter_mut().find(|a| a.id == item)
        {
            if !progress.discussed.contains(&id) {
                progress.discussed.push(id);
            }
            agenda_item = Some(item);
            changed = true;
        }
        let ids: Vec<String> = self.agenda.iter().map(|a| a.id.clone()).collect();
        for item in ids {
            let p = answers
                .get(&format!("done_{item}"))
                .and_then(|a| a["noul"].as_f64())
                .unwrap_or(0.0);
            let discussed = self
                .map
                .agenda
                .iter()
                .any(|a| a.id == item && !a.discussed.is_empty());
            if p >= YES
                && discussed
                && let Some(progress) = self.map.agenda.iter_mut().find(|a| a.id == item)
            {
                if !progress.done.contains(&id) {
                    progress.done.push(id);
                }
                changed = true;
            }
        }

        // Topic.
        let previous = self.known[..index].iter().rev().find_map(|k| k.topic);
        let force_new = previous.is_some_and(|t| {
            let text = &self.known[index].text;
            if text.split_whitespace().count() < LONG_MONOLOGUE_WORDS {
                return false;
            }
            let speaker = self.speaker_label(self.known[index].speaker);
            if self.nlp.speakers(t as u32).contains(&speaker) {
                return false;
            }
            let nov = self.nlp.novelty(text, Some(t as u32));
            nov.ratio >= HIGH_NOVELTY_RATIO && nov.similarity < LOW_SIMILARITY_MAX
        });
        match answers.get("topic").and_then(top) {
            Some((choice, _)) if choice == "none" => {}
            Some((choice, _)) if choice == "new" || force_new || self.map.topics.is_empty() => {
                let t = self.map.topics.len();
                // The first topic in a session absorbs any leading unlabelled
                // passages (e.g. opening remarks that scored "none") so its
                // timeline bar starts at the beginning of the meeting rather
                // than leaving a blank gap before the first topic.
                let mut topic_passages = Vec::new();
                if t == 0 {
                    for earlier in &mut self.known[..index] {
                        if earlier.topic.is_none() {
                            earlier.topic = Some(0);
                            topic_passages.push(earlier.id);
                        }
                    }
                }
                topic_passages.push(id);
                // A topic starts unnamed and without a summary: never show a
                // raw transcript quote as its label or summary.
                self.map.topics.push(Topic {
                    id: format!("T{}", t + 1),
                    label: String::new(),
                    passages: topic_passages,
                    summary: None,
                });
                self.notes.push(TopicNotes {
                    since_named: self.summary_cadence,
                    ..TopicNotes::default()
                });
                self.known[index].topic = Some(t);
                self.file(index, t);
                changed = true;
            }
            Some((choice, _)) => {
                if let Some(t) = self.map.topics.iter().position(|topic| topic.id == choice) {
                    if !self.map.topics[t].passages.contains(&id) {
                        self.map.topics[t].passages.push(id);
                    }
                    self.known[index].topic = Some(t);
                    self.file(index, t);
                    self.notes[t].since_named += 1;
                    if Some(t) == previous
                        && let Some(answer) = answers.get("name_current")
                        && (self.rename(t, answer, &plan.cur_candidates)
                            || self.notes[t].named.is_some())
                    {
                        self.notes[t].since_named = 0;
                    }
                    changed = true;
                }
            }
            None => {}
        }
        if let (Some(t), Some(item)) = (self.known[index].topic, &agenda_item) {
            *self.notes[t].agenda_votes.entry(item.clone()).or_default() += 1;
            let on = self.map.topics[t].passages.len();
            if let Some((best, votes)) = self.notes[t].agenda_votes.iter().max_by_key(|(_, v)| **v)
                && let Some(agenda) = self.agenda.iter().find(|a| &a.id == best)
            {
                let tag = format!("agenda:{}", agenda.id);
                // Strict majority of at least two votes, and each agenda item
                // names at most one topic so distinct topics keep their own
                // phrase-group titles.
                let ok = *votes >= 2
                    && *votes * 2 > on
                    && self.notes.iter().enumerate().all(|(other, n)| {
                        other == t || n.named.as_ref().is_none_or(|(name, _)| name != &tag)
                    });
                if ok {
                    self.map.topics[t].label = agenda.topic.clone();
                    self.notes[t].named = Some((tag, 1.0));
                }
            }
        }

        // Loops: close one, then open one. Moving to wrap up does not settle
        // open items, a loop cannot close on its own raising passage, closing
        // requires confidence and margin over "none", and a single-sentence
        // passage that closed a loop does not also open a duplicate loop.
        let yes = |key: &str| {
            answers
                .get(key)
                .and_then(|a| a["noul"].as_f64())
                .unwrap_or(0.0)
        };
        let wrapping_up = yes("wrap_up") >= YES;
        let mut closed_loop = false;
        if !wrapping_up
            && let Some(closes_ans) = answers.get("closes")
            && let Some((choice, prob)) = top(closes_ans)
            && choice != "none"
            && closes_loop(closes_ans, prob)
            && let Some(l) = self.map.loops.iter_mut().find(|l| {
                l.id == choice
                    && !l.edited
                    && l.status != LoopStatus::Removed
                    && !l.passages.contains(&id)
            })
        {
            l.status = LoopStatus::Closed;
            l.outcome = Some(quote(&self.known[index].text, 25));
            l.closing = vec![id];
            closed_loop = true;
            changed = true;
        }
        let words = self.known[index].text.split_whitespace().count();
        let in_wrap_up = wrapping_up || self.map.wrap_up.is_some();
        if !(closed_loop && plan.sentences.len() <= 1)
            && !self.map.loops.iter().any(|l| l.passages.contains(&id))
            && let Some(loop_ans) = answers.get("loop")
            && opens_loop(loop_ans, words)
            && let Some((kind, _)) = top(loop_ans)
            && !(in_wrap_up && kind == "parked" && words < LONG_MONOLOGUE_WORDS)
        {
            let kind = match kind.as_str() {
                "question" => LoopKind::Question,
                "disagreement" => LoopKind::Disagreement,
                _ => LoopKind::Parked,
            };
            let text = answers
                .get("loop_sentence")
                .and_then(top)
                .and_then(|(s, _)| s.trim_start_matches('s').parse::<usize>().ok())
                .and_then(|n| {
                    n.checked_sub(1)
                        .and_then(|i| plan.sentences.get(i).cloned())
                })
                .unwrap_or_else(|| self.known[index].text.clone());
            let n = self.map.loops.len() + 1;
            self.map.loops.push(OpenLoop {
                id: format!("L{n}"),
                kind,
                text: quote(&text, 25),
                status: if kind == LoopKind::Parked {
                    LoopStatus::Parked
                } else {
                    LoopStatus::Open
                },
                passages: vec![id],
                outcome: None,
                closing: Vec::new(),
                edited: false,
            });
            changed = true;
        }

        if yes("decision") >= YES {
            self.decisions.push(DecisionOutcome {
                passage: id,
                text: quote(&self.known[index].text, 25),
                owner: None,
                probability: yes("decision"),
            });
            changed = true;
        }
        if yes("action") >= YES {
            let owner = answers
                .get("owner")
                .and_then(top)
                .filter(|(o, _)| o != "nobody")
                .and_then(|(o, _)| o.strip_prefix('S').and_then(|n| n.parse::<u32>().ok()))
                .map(|n| {
                    if n == 0 {
                        SpeakerId::YOU
                    } else {
                        SpeakerId(n - 1)
                    }
                });
            self.actions.push(DecisionOutcome {
                passage: id,
                text: quote(&self.known[index].text, 25),
                owner,
                probability: yes("action"),
            });
            changed = true;
        }
        if self.map.wrap_up.is_none() && wrapping_up {
            self.map.wrap_up = Some(id);
            changed = true;
        }
        for n in 0..self.rules.len() {
            self.alert_p.push((n, id, yes(&format!("alert_{n}"))));
        }
        changed
    }

    /// Names topic `t` from a naming answer (either a `choice` over 2+
    /// candidates or a `noul` confirmation for a single candidate): above the
    /// floor, changing an existing name only by a clear margin; a topic on an
    /// agenda item keeps the item's title.
    fn rename(&mut self, t: usize, answer: &Value, candidates: &[String]) -> bool {
        if self.notes[t].blocks_extractive_name() {
            return false;
        }
        if let Some(p) = answer["noul"].as_f64() {
            let Some(phrase) = candidates.first() else {
                return false;
            };
            if p < NAME_FLOOR || self.notes[t].named.is_some() {
                return false;
            }
            let next = capitalized(phrase);
            let changed = self.map.topics[t].label != next;
            self.map.topics[t].label = next;
            self.notes[t].named = Some((phrase.clone(), p));
            return changed;
        }
        let probs: HashMap<String, f64> = probabilities(answer).into_iter().collect();
        let Some((best, p)) = top(answer) else {
            return false;
        };
        let Some(phrase) = best
            .strip_prefix('c')
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1).and_then(|i| candidates.get(i)))
        else {
            return false;
        };
        if p < NAME_FLOOR {
            return false;
        }
        let current = self.notes[t].named.as_ref().map(|(n, _)| n.clone());
        let current_p = current
            .as_ref()
            .and_then(|name| candidates.iter().position(|c| c == name))
            .and_then(|i| probs.get(&format!("c{}", i + 1)).copied())
            .unwrap_or(0.0);
        if current.is_none()
            || (current.as_deref() != Some(phrase) && p - current_p >= RENAME_MARGIN)
        {
            let next = capitalized(phrase);
            let changed = self.map.topics[t].label != next;
            self.map.topics[t].label = next;
            self.notes[t].named = Some((phrase.clone(), p));
            changed
        } else {
            false
        }
    }
}

/// Whether a `closes` choice answer confidently closes the winning loop over `"none"`.
fn closes_loop(answer: &Value, prob: f64) -> bool {
    if prob < LOOP_CLOSE_FLOOR {
        return false;
    }
    let p_none = probabilities(answer)
        .iter()
        .find(|(k, _)| k == "none")
        .map_or(0.0, |(_, p)| *p);
    prob - p_none >= LOOP_CLOSE_MARGIN
}

fn owner_key(speaker: SpeakerId) -> String {
    if speaker == SpeakerId::YOU {
        "S0".into()
    } else {
        format!("S{}", speaker.0 + 1)
    }
}

fn kind_name(kind: LoopKind) -> &'static str {
    match kind {
        LoopKind::Question => "question",
        LoopKind::Disagreement => "disagreement",
        LoopKind::Parked => "parked",
    }
}

/// Whether a `loop` answer confidently opens a loop.
fn opens_loop(answer: &Value, words: usize) -> bool {
    let Some((kind, prob)) = top(answer) else {
        return false;
    };
    if kind == "none" {
        return false;
    }
    if prob >= LOOP_OPEN_FLOOR {
        return true;
    }
    if words >= LONG_MONOLOGUE_WORDS {
        let p_none = probabilities(answer)
            .iter()
            .find(|(k, _)| k == "none")
            .map_or(0.0, |(_, p)| *p);
        return (1.0 - p_none) >= LOOP_OPEN_SIGNAL && prob >= LOOP_OPEN_LONG_FLOOR;
    }
    false
}

/// The top option of a choice answer, or `"true"`/`"false"` of a `noul` one.
fn top(answer: &Value) -> Option<(String, f64)> {
    if let Some(p) = answer["noul"].as_f64() {
        return Some(if p >= 0.5 {
            ("true".into(), p)
        } else {
            ("false".into(), 1.0 - p)
        });
    }
    probabilities(answer)
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

fn probabilities(answer: &Value) -> Vec<(String, f64)> {
    answer["probabilities"]
        .as_object()
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_f64()?)))
                .collect()
        })
        .unwrap_or_default()
}

fn truncate_words(text: &str, max_words: usize, suffix: &str) -> String {
    let all: Vec<&str> = text.split_whitespace().collect();
    if all.len() <= max_words {
        all.join(" ")
    } else {
        format!("{}{suffix}", all[..max_words].join(" "))
    }
}

/// The first `words` words of `text`, with an ellipsis when cut.
fn quote(text: &str, words: usize) -> String {
    truncate_words(text, words, "…")
}

/// The first `n` words of `text`, with `"..."` when cut.
fn trunc_words(text: &str, n: usize) -> String {
    truncate_words(text, n, "...")
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
        if word.ends_with(['.', '?', '!']) {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
    out.into_iter()
        .filter(|s| s.split_whitespace().count() >= 3)
        .collect()
}

fn clean_title(raw: &str) -> String {
    let cleaned = raw
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '*' | '#'))
        .trim_end_matches(['.', ':', ';'])
        .trim();
    if cleaned.is_empty() || cleaned.chars().count() > 80 {
        String::new()
    } else {
        capitalized(cleaned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::transcript::TurnId;

    fn pid(n: u64) -> PassageId {
        PassageId(TurnId(n))
    }

    fn choice(probs: &[(&str, f64)]) -> Value {
        let mut map = Map::new();
        for (k, v) in probs {
            map.insert((*k).into(), json!(v));
        }
        json!({"probabilities": map})
    }

    fn noul(p: f64) -> Value {
        json!({"noul": p})
    }

    fn reply(pairs: &[(&str, Value)]) -> DecisionReply {
        let mut answers = Map::new();
        for (k, v) in pairs {
            answers.insert((*k).into(), v.clone());
        }
        DecisionReply {
            answers,
            input_tokens: 100,
        }
    }

    #[test]
    fn opens_and_closes_loops_respects_user_edits_and_wrap_up_guard() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );

        // Passage 1 opens a topic and a question loop.
        let stats = mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "Does the billing sync handle Dutch VAT rules for our Amsterdam entity?"
                        .into(),
                },
                &mut |req| {
                    assert!(req.state.contains("MEETING: General, held in English."));
                    assert!(req.questions.contains_key("topic"));
                    assert!(req.questions.contains_key("loop"));
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("new", 0.9), ("none", 0.1)])),
                        (
                            "loop",
                            choice(&[
                                ("question", 0.85),
                                ("none", 0.1),
                                ("parked", 0.03),
                                ("disagreement", 0.02),
                            ]),
                        ),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert!(stats.changed);
        assert_eq!(mapper.map().topics.len(), 1);
        assert_eq!(mapper.map().loops.len(), 1);
        assert_eq!(mapper.map().loops[0].id, "L1");
        assert_eq!(mapper.map().loops[0].status, LoopStatus::Open);

        // Passage 2 is a wrap-up remark: even if `closes` scores high, wrap_up blocks closing.
        mapper
            .add_passage(
                PassageInput {
                    id: pid(2),
                    speaker: Some(SpeakerId(1)),
                    text: "Alright, let's wrap up for today and continue next week.".into(),
                },
                &mut |req| {
                    assert!(req.state.contains("OPEN ITEMS:\nL1 (question):"));
                    assert!(req.questions.contains_key("closes"));
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("T1", 0.8), ("new", 0.1), ("none", 0.1)])),
                        ("loop", choice(&[("none", 0.9), ("parked", 0.1)])),
                        ("closes", choice(&[("L1", 0.7), ("none", 0.3)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.85)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(
            mapper.map().loops[0].status,
            LoopStatus::Open,
            "wrap_up must not falsely close an open loop"
        );
        assert_eq!(mapper.map().wrap_up, Some(pid(2)));

        // User closes L1: it leaves OPEN ITEMS and `closes` on subsequent requests.
        assert!(mapper.edit_loop("L1", LoopEdit::Close));
        mapper
            .add_passage(
                PassageInput {
                    id: pid(3),
                    speaker: Some(SpeakerId(0)),
                    text: "One more note about the accounting export format for next month.".into(),
                },
                &mut |req| {
                    assert!(!req.state.contains("OPEN ITEMS:"));
                    assert!(!req.questions.contains_key("closes"));
                    Ok::<_, ()>(reply(&[
                        (
                            "topic",
                            choice(&[("T1", 0.9), ("new", 0.05), ("none", 0.05)]),
                        ),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(mapper.map().loops[0].status, LoopStatus::Closed);
        assert!(mapper.map().loops[0].edited);
    }

    #[test]
    fn failed_request_rolls_back_passage_so_retry_keeps_aliases_clean() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        let input = PassageInput {
            id: pid(1),
            speaker: Some(SpeakerId(0)),
            text: "Let us review the deployment timeline for Friday.".into(),
        };
        let err = mapper.add_passage(input.clone(), &mut |_| Err("server down"));
        assert_eq!(err, Err("server down"));

        let mut seen_state = String::new();
        mapper
            .add_passage(input, &mut |req| {
                seen_state = req.state.clone();
                Ok::<_, ()>(reply(&[
                    ("topic", choice(&[("new", 0.9), ("none", 0.1)])),
                    ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                    ("decision", noul(0.05)),
                    ("action", noul(0.05)),
                    ("wrap_up", noul(0.01)),
                ]))
            })
            .unwrap();
        assert!(seen_state.contains("[p1] Speaker 1:"));
        assert!(!seen_state.contains("[p2]"));
    }

    #[test]
    fn followup_pass_reuses_state_for_agenda_done_and_action_owner() {
        let agenda = AgendaItem::agenda(&[("Pricing", "both sides agree on a figure")]);
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("sales-call"),
            agenda,
            Vec::new(),
            3,
        );
        let mut states = Vec::new();
        let mut calls = 0;
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId::YOU),
                    text:
                        "We agree on ten thousand per year and I will send the contract tomorrow."
                            .into(),
                },
                &mut |req| {
                    states.push(req.state.clone());
                    calls += 1;
                    if calls == 1 {
                        assert!(!req.questions.contains_key("done_A1"));
                        assert!(!req.questions.contains_key("owner"));
                        Ok::<_, ()>(reply(&[
                            ("topic", choice(&[("new", 0.9), ("none", 0.1)])),
                            ("agenda", choice(&[("A1", 0.85), ("none", 0.15)])),
                            ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                            ("decision", noul(0.8)),
                            ("action", noul(0.9)),
                            ("wrap_up", noul(0.02)),
                        ]))
                    } else {
                        assert!(req.questions.contains_key("done_A1"));
                        assert!(req.questions.contains_key("owner"));
                        Ok::<_, ()>(reply(&[
                            ("done_A1", noul(0.92)),
                            ("owner", choice(&[("S0", 0.9), ("nobody", 0.1)])),
                        ]))
                    }
                },
            )
            .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(
            states[0], states[1],
            "follow-up must reuse exact state prefix"
        );
        assert_eq!(mapper.map().agenda[0].discussed, vec![pid(1)]);
        assert_eq!(mapper.map().agenda[0].done, vec![pid(1)]);
        assert_eq!(mapper.decisions().len(), 1);
        assert_eq!(mapper.actions().len(), 1);
        assert_eq!(mapper.actions()[0].owner, Some(SpeakerId::YOU));
    }

    #[test]
    fn topics_have_no_quote_label_or_summary_until_model_names_them() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        // Passage 1 opens a topic: label stays empty, summary stays None.
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "There is a replication lag issue on the Postgres secondary host for the data team."
                        .into(),
                },
                &mut |_| {
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("new", 0.9), ("none", 0.1)])),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(mapper.map().topics.len(), 1);
        assert_eq!(
            mapper.map().topics[0].label,
            "",
            "a new topic has no label until the model names it"
        );
        assert_eq!(
            mapper.map().topics[0].summary,
            None,
            "a topic has no raw quote summary"
        );

        // Passage 2 stays on T1 and triggers name_current; model picks c1.
        let mut saw_name_current = false;
        let mut saw_point = false;
        mapper
            .add_passage(
                PassageInput {
                    id: pid(2),
                    speaker: Some(SpeakerId(1)),
                    text: "We plan to provision a dedicated Postgres host so replication lag stops blocking metrics."
                        .into(),
                },
                &mut |req| {
                    saw_name_current = req.questions.contains_key("name_current");
                    saw_point = req.questions.contains_key("point");
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("T1", 0.9), ("new", 0.05), ("none", 0.05)])),
                        ("name_current", choice(&[("c1", 0.85), ("c2", 0.15)])),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert!(saw_name_current, "unnamed topic asks model to name it");
        assert!(
            !saw_point,
            "decision mapper never asks for raw-quote point summaries"
        );
        assert!(!mapper.map().topics[0].label.is_empty());
        assert_eq!(mapper.map().topics[0].summary, None);

        // finish() never sets a raw transcript quote as summary.
        mapper
            .finish(&mut |req| {
                assert!(
                    !req.questions.keys().any(|k| k.starts_with("point_")),
                    "finish must not ask for raw-quote summaries: {:?}",
                    req.questions.keys().collect::<Vec<_>>()
                );
                Ok::<_, ()>(reply(&[]))
            })
            .unwrap();
        assert_eq!(mapper.map().topics[0].summary, None);
    }

    #[test]
    fn loop_cannot_close_on_own_passage_and_requires_floor_and_margin_over_none() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        // Passage 1 gets topic=none but opens L1. Re-sending passage 1 with
        // revised text must not re-ask or self-close L1.
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "Whose responsibility is it to fix the Postgres replication constraints?"
                        .into(),
                },
                &mut |_| {
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("none", 0.8), ("new", 0.2)])),
                        ("loop", choice(&[("question", 0.9), ("none", 0.1)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(mapper.map().loops.len(), 1);
        assert_eq!(mapper.map().loops[0].status, LoopStatus::Open);

        let mut reasked = false;
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "Whose responsibility is it to fix the Postgres replication lag constraints?"
                        .into(),
                },
                &mut |_| {
                    reasked = true;
                    Ok::<_, ()>(reply(&[("closes", choice(&[("L1", 0.95), ("none", 0.05)]))]))
                },
            )
            .unwrap();
        assert!(!reasked, "already-asked passage must not be re-asked");
        assert_eq!(mapper.map().loops.len(), 1);
        assert_eq!(mapper.map().loops[0].status, LoopStatus::Open);

        // Passage 2 is a topic change with weak closes score (0.58 vs none 0.42):
        // below LOOP_CLOSE_FLOOR (0.70) and LOOP_CLOSE_MARGIN (0.30), so L1 stays open.
        mapper
            .add_passage(
                PassageInput {
                    id: pid(2),
                    speaker: Some(SpeakerId(1)),
                    text: "I am sorry, I wanted to move on to item seven now.".into(),
                },
                &mut |_| {
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("new", 0.8), ("none", 0.2)])),
                        ("closes", choice(&[("L1", 0.58), ("none", 0.42)])),
                        ("loop", choice(&[("none", 0.9), ("question", 0.1)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(
            mapper.map().loops[0].status,
            LoopStatus::Open,
            "marginal closes score must not close open loop"
        );

        // Passage 3 directly answers with strong confidence & margin (0.85 vs 0.15): closes L1.
        mapper
            .add_passage(
                PassageInput {
                    id: pid(3),
                    speaker: Some(SpeakerId(2)),
                    text: "Infrastructure owns the secondary host escalations and will build a dedicated host."
                        .into(),
                },
                &mut |_| {
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("T1", 0.8), ("new", 0.1), ("none", 0.1)])),
                        ("closes", choice(&[("L1", 0.85), ("none", 0.15)])),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(mapper.map().loops[0].status, LoopStatus::Closed);
        assert_eq!(mapper.map().loops[0].closing, vec![pid(3)]);
    }

    #[test]
    fn prose_named_topic_is_never_overwritten_by_extractive_naming() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            1,
        );
        let add = |mapper: &mut Mapper, id: u64, text: &str, saw_name_current: &mut bool| {
            mapper
                .add_passage(
                    PassageInput {
                        id: pid(id),
                        speaker: Some(SpeakerId(1)),
                        text: text.into(),
                    },
                    &mut |req| {
                        if req.questions.contains_key("name_current") {
                            *saw_name_current = true;
                        }
                        Ok::<_, ()>(reply(&[
                            (
                                "topic",
                                choice(&[("T1", 0.9), ("new", 0.05), ("none", 0.05)]),
                            ),
                            ("name_current", choice(&[("c1", 0.95), ("c2", 0.05)])),
                            ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                            ("decision", noul(0.05)),
                            ("action", noul(0.05)),
                            ("wrap_up", noul(0.01)),
                        ]))
                    },
                )
                .unwrap();
        };

        // Passage 1 opens a topic; prose naming sets a clean abstractive title.
        let mut saw = false;
        add(
            &mut mapper,
            1,
            "We need to align the school expansion timeline and budget committee recommendation.",
            &mut saw,
        );
        assert!(mapper.topic_prose_request(0, false).is_some());
        assert!(!mapper.apply_topic_prose(0, "not valid json"));
        assert!(mapper.map().topics[0].label.is_empty());
        assert!(mapper.apply_topic_prose(0, r#"{"title":"School Expansion Plan"}"#));
        assert_eq!(mapper.map().topics[0].label, "School Expansion Plan");

        // Subsequent passages must not ask extractive `name_current` or overwrite the title.
        saw = false;
        add(
            &mut mapper,
            2,
            "The finance committee also reviewed the fifth grade classroom capacity figures.",
            &mut saw,
        );
        assert!(
            !saw,
            "prose-named topic must not trigger legacy extractive name_current"
        );
        assert_eq!(mapper.map().topics[0].label, "School Expansion Plan");
        // Before 3 passages, live pass does not summarize, but final_pass at Stop does.
        assert!(mapper.topic_prose_request(0, false).is_none());
        assert!(mapper.topic_prose_request(0, true).is_some());

        // Passage 3 triggers the first summary + title refinement.
        add(
            &mut mapper,
            3,
            "Parents want clarity on when the fifth grade wing opens and how transport works.",
            &mut saw,
        );
        assert!(!saw);
        assert!(mapper.topic_prose_request(0, false).is_some());
        assert!(mapper.apply_topic_prose(
            0,
            r#"{"title":"Jonstrup School Expansion","summary":"Aligning timeline, budget, and fifth-grade capacity."}"#,
        ));
        assert_eq!(mapper.map().topics[0].label, "Jonstrup School Expansion");
        assert_eq!(
            mapper.map().topics[0].summary.as_deref(),
            Some("Aligning timeline, budget, and fifth-grade capacity.")
        );

        // Once summarized, later prose refreshes ask summary-only and never churn the title.
        add(
            &mut mapper,
            4,
            "Bus routes will be adjusted before the autumn term starts.",
            &mut saw,
        );
        let final_req = mapper
            .topic_prose_request(0, true)
            .expect("final pass refreshes summary after new passage");
        assert_eq!(
            final_req.schema.as_ref().and_then(|s| s.get("required")),
            Some(&json!(["summary"]))
        );
        assert!(mapper.apply_topic_prose(
            0,
            r#"{"title":"Different Churn Title","summary":"Updated summary with transport details."}"#,
        ));
        assert_eq!(mapper.map().topics[0].label, "Jonstrup School Expansion");
        assert_eq!(
            mapper.map().topics[0].summary.as_deref(),
            Some("Updated summary with transport details.")
        );

        // finish() must also leave prose-named topics untouched.
        let mut saw_finish_name = false;
        mapper
            .finish(&mut |req| {
                if !req.questions.is_empty() {
                    saw_finish_name = true;
                }
                Ok::<_, ()>(reply(&[]))
            })
            .unwrap();
        assert!(!saw_finish_name);
        assert_eq!(mapper.map().topics[0].label, "Jonstrup School Expansion");
    }

    #[test]
    fn first_topic_absorbs_leading_unlabelled_passages() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        // Passage 1 is opening filler ("topic": "none").
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "Good morning everyone, can you hear me okay?".into(),
                },
                &mut |_| {
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("none", 0.9), ("new", 0.1)])),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert!(mapper.map().topics.is_empty());

        // Passage 2 opens the first topic: it should start from passage 1.
        mapper
            .add_passage(
                PassageInput {
                    id: pid(2),
                    speaker: Some(SpeakerId(1)),
                    text:
                        "Let's review the budget committee recommendation for the school expansion."
                            .into(),
                },
                &mut |_| {
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("new", 0.9), ("none", 0.1)])),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(mapper.map().topics.len(), 1);
        assert_eq!(mapper.map().topics[0].passages, vec![pid(1), pid(2)]);
    }

    #[test]
    fn short_backchannels_absorb_into_current_topic_without_model_call() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "Let's review the release schedule for next quarter.".into(),
                },
                &mut |_| {
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("new", 0.9), ("none", 0.1)])),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.05)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(mapper.map().topics.len(), 1);

        let mut calls = 0usize;
        let backchannel = PassageInput {
            id: pid(2),
            speaker: Some(SpeakerId(1)),
            text: "Yeah, sounds good.".into(),
        };
        assert!(!mapper.needs_request(&backchannel));
        mapper
            .add_passage(backchannel, &mut |_| {
                calls += 1;
                Ok::<_, ()>(reply(&[]))
            })
            .unwrap();
        assert_eq!(calls, 0);
        assert_eq!(mapper.map().topics[0].passages, vec![pid(1), pid(2)]);

        // A short question still reaches the model.
        let question = PassageInput {
            id: pid(3),
            speaker: Some(SpeakerId(1)),
            text: "When?".into(),
        };
        assert!(mapper.needs_request(&question));
    }

    #[test]
    fn owner_uses_confirmed_names_while_keeping_state_and_unnamed_byte_identical() {
        let mut unnamed = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        let mut named = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        named.set_speaker_names(BTreeMap::from([
            (SpeakerId::YOU, "Liam".into()),
            (SpeakerId(0), "Alex Chen".into()),
            (SpeakerId(1), "Alex Patel".into()),
            (SpeakerId(2), "Marcus".into()),
            (SpeakerId(3), "Marcus".into()),
        ]));

        let passages = [
            PassageInput {
                id: pid(1),
                speaker: Some(SpeakerId::YOU),
                text: "Let us review the Q2 rollout checklist and task owners.".into(),
            },
            PassageInput {
                id: pid(2),
                speaker: Some(SpeakerId(0)),
                text: "I have the staging numbers ready to share with everyone.".into(),
            },
            PassageInput {
                id: pid(3),
                speaker: Some(SpeakerId(1)),
                text: "Finance also needs the updated forecast by Wednesday.".into(),
            },
            PassageInput {
                id: pid(4),
                speaker: Some(SpeakerId(2)),
                text: "We should confirm who sends the client security questionnaire.".into(),
            },
            PassageInput {
                id: pid(5),
                speaker: Some(SpeakerId(3)),
                text: "Alex Patel, can you send the finalized forecast to finance by Wednesday?"
                    .into(),
            },
        ];

        let mut unnamed_reqs = Vec::new();
        let mut named_reqs = Vec::new();

        for (i, p) in passages.iter().enumerate() {
            let is_last = i + 1 == passages.len();
            let run = |m: &mut Mapper, log: &mut Vec<DecisionRequest>| {
                let mut call = 0;
                m.add_passage(p.clone(), &mut |req| {
                    log.push(req.clone());
                    call += 1;
                    if call == 1 {
                        Ok::<_, ()>(reply(&[
                            (
                                "topic",
                                choice(&[("T1", 0.9), ("new", 0.05), ("none", 0.05)]),
                            ),
                            ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                            ("decision", noul(0.05)),
                            ("action", noul(if is_last { 0.95 } else { 0.05 })),
                            ("wrap_up", noul(0.01)),
                        ]))
                    } else {
                        Ok::<_, ()>(reply(&[(
                            "owner",
                            choice(&[("S2", 0.92), ("nobody", 0.08)]),
                        )]))
                    }
                })
                .unwrap();
            };
            run(&mut unnamed, &mut unnamed_reqs);
            run(&mut named, &mut named_reqs);
        }

        assert_eq!(unnamed_reqs.len(), named_reqs.len());
        // Every non-owner request (and the shared state string for every call,
        // including the follow-up) stays byte-identical so KV prefix caching
        // and non-owner tasks are completely unaffected.
        for (u, n) in unnamed_reqs.iter().zip(named_reqs.iter()) {
            assert_eq!(u.state, n.state, "state must stay byte-identical");
            for (k, uv) in &u.questions {
                if k != "owner" {
                    assert_eq!(
                        Some(uv),
                        n.questions.get(k),
                        "non-owner question {k} must stay byte-identical"
                    );
                }
            }
        }

        let unnamed_owner = &unnamed_reqs.last().unwrap().questions["owner"]["criteria"];
        let named_owner = &named_reqs.last().unwrap().questions["owner"]["criteria"];
        assert_eq!(unnamed_owner["S0"], "You");
        assert_eq!(unnamed_owner["S1"], "Speaker 1");
        assert_eq!(unnamed_owner["S2"], "Speaker 2");
        assert_eq!(unnamed_owner["S3"], "Speaker 3");
        assert_eq!(unnamed_owner["S4"], "Speaker 4");
        assert_eq!(unnamed_owner["nobody"], "Nobody takes a task on");

        // Same first name stays disambiguated; split speaker keeps distinct keys.
        assert_eq!(named_owner["S0"], "Liam (You)");
        assert_eq!(named_owner["S1"], "Alex Chen (Speaker 1)");
        assert_eq!(named_owner["S2"], "Alex Patel (Speaker 2)");
        assert_eq!(named_owner["S3"], "Marcus (Speaker 3)");
        assert_eq!(named_owner["S4"], "Marcus (Speaker 4)");
        assert_eq!(named_owner["nobody"], "Nobody takes a task on");
        assert_eq!(named.actions().last().unwrap().owner, Some(SpeakerId(1)));
    }

    #[test]
    fn mid_meeting_rename_and_sanitization_preserve_prefix_and_bounds() {
        let mut mapper = Mapper::new(
            Language::English,
            MeetingType::from_id("general"),
            Vec::new(),
            Vec::new(),
            3,
        );
        // Passage 1 before any names are confirmed.
        let mut p1_owner_criteria = Value::Null;
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "I will send the draft architecture notes after this meeting.".into(),
                },
                &mut |req| {
                    if let Some(q) = req.questions.get("owner") {
                        p1_owner_criteria = q["criteria"].clone();
                        return Ok::<_, ()>(reply(&[(
                            "owner",
                            choice(&[("S1", 0.9), ("nobody", 0.1)]),
                        )]));
                    }
                    Ok::<_, ()>(reply(&[
                        ("topic", choice(&[("new", 0.9), ("none", 0.1)])),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.92)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();
        assert_eq!(p1_owner_criteria["S1"], "Speaker 1");

        // Confirm names mid-meeting, including redundant, blank, multiline, and overlong inputs.
        let long_name = format!(
            "Søren {}",
            "x".repeat(attune_core::coach::MAX_USER_NAME + 20)
        );
        mapper.set_speaker_names(BTreeMap::from([
            (SpeakerId::YOU, "You".into()),
            (SpeakerId(0), "  Anne-Marie\n\tO'Brien\x00  ".into()),
            (SpeakerId(1), "   ".into()),
            (SpeakerId(2), "Speaker 3".into()),
            (SpeakerId(3), long_name),
        ]));

        // Already-asked passage 1 must not be re-asked after a rename.
        let mut reasked = false;
        mapper
            .add_passage(
                PassageInput {
                    id: pid(1),
                    speaker: Some(SpeakerId(0)),
                    text: "I will send the draft architecture notes after this meeting.".into(),
                },
                &mut |_| {
                    reasked = true;
                    Ok::<_, ()>(reply(&[]))
                },
            )
            .unwrap();
        assert!(!reasked);

        // Introduce speakers 1, 2, 3 and check owner criteria + state stability.
        for (id, spk) in [(2, SpeakerId::YOU), (3, SpeakerId(1)), (4, SpeakerId(2))] {
            mapper
                .add_passage(
                    PassageInput {
                        id: pid(id),
                        speaker: Some(spk),
                        text: "Following up on the architecture rollout checklist today.".into(),
                    },
                    &mut |_| {
                        Ok::<_, ()>(reply(&[
                            (
                                "topic",
                                choice(&[("T1", 0.9), ("new", 0.05), ("none", 0.05)]),
                            ),
                            ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                            ("decision", noul(0.05)),
                            ("action", noul(0.05)),
                            ("wrap_up", noul(0.01)),
                        ]))
                    },
                )
                .unwrap();
        }
        let mut p5_state = String::new();
        let mut p5_owner = Value::Null;
        mapper
            .add_passage(
                PassageInput {
                    id: pid(5),
                    speaker: Some(SpeakerId(3)),
                    text: "Anne-Marie, can you send the partner contract tomorrow?".into(),
                },
                &mut |req| {
                    if let Some(q) = req.questions.get("owner") {
                        p5_owner = q["criteria"].clone();
                        return Ok::<_, ()>(reply(&[(
                            "owner",
                            choice(&[("S1", 0.95), ("nobody", 0.05)]),
                        )]));
                    }
                    p5_state = req.state.clone();
                    Ok::<_, ()>(reply(&[
                        (
                            "topic",
                            choice(&[("T1", 0.9), ("new", 0.05), ("none", 0.05)]),
                        ),
                        ("loop", choice(&[("none", 0.95), ("question", 0.05)])),
                        ("decision", noul(0.05)),
                        ("action", noul(0.95)),
                        ("wrap_up", noul(0.01)),
                    ]))
                },
            )
            .unwrap();

        assert!(p5_state.contains("[p5] Speaker 4:"));
        assert_eq!(p5_owner["S0"], "You", "redundant 'You' avoids 'You (You)'");
        assert_eq!(p5_owner["S1"], "Anne-Marie O'Brien (Speaker 1)");
        assert_eq!(p5_owner["S2"], "Speaker 2", "blank name falls back");
        assert_eq!(
            p5_owner["S3"], "Speaker 3",
            "redundant 'Speaker 3' avoids 'Speaker 3 (Speaker 3)'"
        );
        let s4 = p5_owner["S4"].as_str().unwrap();
        assert!(s4.starts_with("Søren ") && s4.ends_with(" (Speaker 4)"));
        assert!(!s4.contains('\n'));
        let name_part = s4.strip_suffix(" (Speaker 4)").unwrap();
        assert_eq!(name_part.chars().count(), attune_core::coach::MAX_USER_NAME);
        assert_eq!(mapper.actions().last().unwrap().owner, Some(SpeakerId(0)));
    }
}
