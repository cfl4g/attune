//! Labs: automatic speaker name attribution from spoken mentions in the live
//! transcript, using the built-in decision model (`H2O-Lightning-4B`,
//! `POST /v1/systemone`).
//!
//! 1. A zero-cost pass scans each settled passage for candidate personal names
//!    in introduction or direct-address cues ("I'm Sarah", "Thanks, Marcus",
//!    "Over to Elena"). Passages with no candidate name make no model calls.
//! 2. When a candidate name appears and unnamed speakers exist, one
//!    `/v1/systemone` request asks which unnamed speaker in the conversation
//!    bears that name.
//! 3. When one speaker wins unambiguously (P(yes) >= [`NAME_THRESHOLD`] and
//!    margin >= [`NAME_MARGIN`]), a [`NameSuggestion`] is published for
//!    one-click confirmation on the speaker beam.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::publish::{Publisher, Snapshot};
use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, PassageId, SpeakerId};
use serde_json::{Map, json};

use crate::batch::LiveBatcher;
use crate::cancel::Cancel;
use crate::catalog::DecisionModel;
use crate::client::{DecisionReply, DecisionRequest};
use crate::error::ModelError;
use crate::follow::Follow;
use crate::server::{ModelServer, Priority};

/// Minimum P(yes) required to suggest attributing a name to a speaker.
pub const NAME_THRESHOLD: f64 = 0.80;
/// Minimum margin over the runner-up unnamed speaker so attribution is clear.
pub const NAME_MARGIN: f64 = 0.25;
/// Auto-named speakers at or above this confidence (0..=100) are considered
/// settled during the live pass so we stop querying `llama-server` for them.
/// The post-meeting pass can still refine remaining unnamed or low-confidence
/// speakers over the full final transcript.
pub const LIVE_SETTLED_CONFIDENCE: u8 = 85;
/// Preceding passages included as context for name attribution. One turn before
/// the cue is enough for gratitude cues ("Thanks, Marcus") without pulling in
/// earlier unrelated speakers: in a 4-speaker probe on Attune Lightning 4B v2,
/// 3 preceding turns gave an unrelated earlier speaker P(yes)=0.80 (failing
/// NAME_MARGIN), while 1 preceding turn gave 0.96 vs 0.07.
const CONTEXT_BEFORE: usize = 1;

/// One automatically detected speaker name attribution with its confidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameSuggestion {
    pub speaker: SpeakerId,
    pub name: String,
    /// Model confidence (0..=100), derived from P(yes).
    pub confidence: u8,
    pub snippet: String,
    pub at: StreamTime,
}

/// Published speaker name suggestions for the active meeting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpeakerNamesSnapshot {
    pub revision: u64,
    pub meeting: Option<MeetingId>,
    pub suggestions: Vec<NameSuggestion>,
}

impl Snapshot for SpeakerNamesSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.meeting == other.meeting && self.suggestions == other.suggestions
    }
}

/// The speaker-names worker thread. Dropping it stops the thread and cancels
/// any in-flight request.
pub struct SpeakerNames {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    follow: Arc<Follow>,
    publisher: Publisher<SpeakerNamesSnapshot>,
    cancel: Cancel,
    enabled: Arc<AtomicBool>,
}

impl SpeakerNames {
    pub fn spawn(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        enabled: Arc<AtomicBool>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(session, server, None, enabled)
    }

    pub fn spawn_with_batcher(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: LiveBatcher,
        enabled: Arc<AtomicBool>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(session, server, Some(batcher), enabled)
    }

    fn spawn_inner(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: Option<LiveBatcher>,
        enabled: Arc<AtomicBool>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            follow: Follow::new(session),
            publisher: Publisher::new(),
            cancel: Cancel::new(),
            enabled,
        });
        let worker = Worker {
            shared: Arc::clone(&shared),
            server,
            batcher,
            meeting: None,
        };
        let worker = thread::Builder::new()
            .name("attune-speaker-names".into())
            .spawn(move || worker.run())?;
        Ok(SpeakerNames {
            shared,
            worker: Some(worker),
        })
    }

    pub fn publisher(&self) -> &Publisher<SpeakerNamesSnapshot> {
        &self.shared.publisher
    }
}

impl Drop for SpeakerNames {
    fn drop(&mut self) {
        self.shared.follow.close();
        self.shared.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}

#[derive(Clone)]
struct Known {
    id: PassageId,
    start: StreamTime,
    speaker: SpeakerId,
    speaker_label: String,
    text: String,
}

struct Watch {
    snapshot: SpeakerNamesSnapshot,
    known: Vec<Known>,
    /// Speakers manually named by the user (never overwritten).
    manually_named: HashSet<SpeakerId>,
    /// Confidence (0..=100) for speakers automatically named so far.
    auto_confidence: BTreeMap<SpeakerId, u8>,
    /// Lowercased names already assigned to any speaker in this meeting.
    assigned_names: HashSet<String>,
    /// Negative cache of `(lowercased_name, sorted_window_speakers)` that
    /// already returned no clear speaker, so mentioning an off-call name
    /// repeatedly does not re-query `llama-server`.
    negative_cache: HashSet<(String, Vec<SpeakerId>)>,
    asked: HashMap<PassageId, String>,
    failed_at: Option<usize>,
    ended: bool,
    finished: bool,
}

struct Worker {
    shared: Arc<Shared>,
    server: Arc<ModelServer>,
    batcher: Option<LiveBatcher>,
    meeting: Option<Watch>,
}

impl Worker {
    fn enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Relaxed)
    }

    fn has_work(&self) -> bool {
        if !self.enabled() {
            return false;
        }
        let Some(watch) = &self.meeting else {
            return false;
        };
        !watch.finished
            && !watch.unnamed_speakers().is_empty()
            && watch.next_unasked_index().is_some()
            && watch.failed_at != Some(watch.known.len())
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
                self.meeting = Some(Watch {
                    snapshot: SpeakerNamesSnapshot {
                        revision: 0,
                        meeting: session.meeting,
                        suggestions: Vec::new(),
                    },
                    known: Vec::new(),
                    manually_named: HashSet::new(),
                    auto_confidence: BTreeMap::new(),
                    assigned_names: HashSet::new(),
                    negative_cache: HashSet::new(),
                    asked: started.earlier.iter().map(|p| (p.id, p.text())).collect(),
                    failed_at: None,
                    ended: false,
                    finished: false,
                });
            }
            let enabled = self.enabled();
            let Some(watch) = &mut self.meeting else {
                continue;
            };
            if watch.finished {
                continue;
            }
            watch.ingest(&session);
            if !enabled {
                if !watch.snapshot.suggestions.is_empty() {
                    watch.snapshot.suggestions.clear();
                    self.shared.publisher.publish(watch.snapshot.clone());
                }
                continue;
            }
            self.shared.publisher.publish(watch.snapshot.clone());
            if self.has_work() {
                self.ask();
            } else if let Some(watch) = &mut self.meeting
                && watch.ended
            {
                watch.finished = true;
            }
        }
    }

    fn ask(&mut self) -> bool {
        let Some(watch) = &mut self.meeting else {
            return false;
        };
        let Some(index) = watch.next_unasked_index() else {
            return false;
        };
        let passage = watch.known[index].clone();
        let candidates: Vec<String> = extract_candidate_names(&passage.text)
            .into_iter()
            .filter(|name| !watch.assigned_names.contains(&name.to_lowercase()))
            .collect();
        if candidates.is_empty() {
            watch.asked.insert(passage.id, passage.text);
            return true;
        }
        let window_start = index.saturating_sub(CONTEXT_BEFORE);
        let window_end = (index + 2).min(watch.known.len());
        let window_speakers: HashSet<SpeakerId> = watch.known[window_start..window_end]
            .iter()
            .map(|k| k.speaker)
            .collect();
        let unnamed: Vec<(SpeakerId, String)> = watch
            .unnamed_speakers()
            .into_iter()
            .filter(|(speaker, _)| window_speakers.contains(speaker))
            .collect();
        if unnamed.is_empty() {
            watch.asked.insert(passage.id, passage.text);
            return true;
        }
        let mut window_ids: Vec<SpeakerId> = unnamed.iter().map(|(s, _)| *s).collect();
        window_ids.sort_by_key(|s| s.0);
        let candidates: Vec<String> = candidates
            .into_iter()
            .filter(|name| {
                !watch
                    .negative_cache
                    .contains(&(name.to_lowercase(), window_ids.clone()))
            })
            .collect();
        if candidates.is_empty() {
            watch.asked.insert(passage.id, passage.text);
            return true;
        }
        let context: Vec<String> = watch.known[window_start..window_end]
            .iter()
            .map(|k| format!("{}: {}", k.speaker_label, k.text))
            .collect();
        let state = conversation_state(&context);
        let has_you = window_speakers.contains(&SpeakerId::YOU);

        let request = build_batch_request(&state, &unnamed, has_you, &candidates);
        let reply = match match &self.batcher {
            Some(batcher) => {
                batcher.decide_preserving_state(passage.id, &request, &self.shared.cancel)
            }
            None => self.server.decide(
                DecisionModel::H2OLightning4B,
                Priority::Live,
                &request,
                &self.shared.cancel,
            ),
        } {
            Ok(reply) => reply,
            Err(ModelError::Cancelled | ModelError::Closed) => return false,
            Err(error) => {
                eprintln!("attune-speaker-names: {error}");
                watch.failed_at = Some(watch.known.len());
                return false;
            }
        };
        watch.failed_at = None;
        for (ci, name) in candidates.into_iter().enumerate() {
            let key = format!("n{ci}");
            match pick_attributed_speaker(&reply, &key, &unnamed) {
                Ok(Some((speaker, confidence))) => {
                    let current_conf = watch
                        .auto_confidence
                        .get(&speaker)
                        .copied()
                        .max(
                            watch
                                .snapshot
                                .suggestions
                                .iter()
                                .find(|s| s.speaker == speaker)
                                .map(|s| s.confidence),
                        )
                        .unwrap_or(0);
                    if confidence > current_conf {
                        watch.snapshot.suggestions.retain(|s| s.speaker != speaker);
                        watch.snapshot.suggestions.push(NameSuggestion {
                            speaker,
                            name,
                            confidence,
                            snippet: excerpt(&passage.text, 120),
                            at: passage.start,
                        });
                        self.shared.publisher.publish(watch.snapshot.clone());
                    }
                }
                Ok(None) => {
                    watch
                        .negative_cache
                        .insert((name.to_lowercase(), window_ids.clone()));
                }
                Err(_) => {}
            }
        }
        watch.asked.insert(passage.id, passage.text);
        true
    }
}

impl Watch {
    fn ingest(&mut self, session: &SessionSnapshot) {
        if session.meeting != self.snapshot.meeting {
            return;
        }
        self.ended = matches!(
            session.phase,
            Phase::Finalizing | Phase::Saved | Phase::Failed(_)
        );
        self.auto_confidence = (*session.speaker_name_confidence).clone();
        self.manually_named = session
            .speaker_names
            .keys()
            .copied()
            .filter(|s| !self.auto_confidence.contains_key(s))
            .collect();
        self.assigned_names = session
            .speaker_names
            .values()
            .map(|n| n.to_lowercase())
            .collect();
        // Drop suggestions for speakers that have since been manually named.
        self.snapshot
            .suggestions
            .retain(|s| !self.manually_named.contains(&s.speaker));
        let count = session.passages.len();
        self.known = session
            .passages
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let settled = self.ended || (i + 1 < count && !p.is_draft());
                let speaker = p.speaker?;
                let text = p.text();
                (settled && !text.trim().is_empty()).then_some(Known {
                    id: p.id,
                    start: p.start,
                    speaker,
                    speaker_label: session.speaker_name(Some(speaker)),
                    text,
                })
            })
            .collect();
    }

    fn unnamed_speakers(&self) -> Vec<(SpeakerId, String)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for k in &self.known {
            if k.speaker == SpeakerId::YOU || self.manually_named.contains(&k.speaker) {
                continue;
            }
            let settled_conf = self
                .auto_confidence
                .get(&k.speaker)
                .copied()
                .max(
                    self.snapshot
                        .suggestions
                        .iter()
                        .find(|s| s.speaker == k.speaker)
                        .map(|s| s.confidence),
                )
                .unwrap_or(0);
            if settled_conf >= LIVE_SETTLED_CONFIDENCE {
                continue;
            }
            if seen.insert(k.speaker) {
                out.push((k.speaker, k.speaker_label.clone()));
            }
        }
        out
    }

    fn next_unasked_index(&self) -> Option<usize> {
        for (i, k) in self.known.iter().enumerate() {
            if self.asked.get(&k.id).map(String::as_str) == Some(k.text.as_str()) {
                continue;
            }
            let has_following = self.ended || i + 1 < self.known.len();
            if has_following {
                return Some(i);
            }
            // Wait for one following settled passage when a cue may address the
            // next speaker ("Over to Sarah", "Hi, Marcus", lexical vocatives
            // like "Martin, what do you think?", or "Thanks, Marcus" with no
            // preceding turn yet). Self-introductions and gratitude cues with a
            // preceding turn already have the referent in view.
            let candidates = extract_candidates_with_kind(&k.text);
            let needs_following = candidates.iter().any(|(_, kind)| {
                matches!(kind, CueKind::Forward | CueKind::Lexical)
                    || (matches!(kind, CueKind::Gratitude) && i == 0)
            });
            if !needs_following {
                return Some(i);
            }
        }
        None
    }
}

pub(crate) fn conversation_state(lines: &[String]) -> String {
    format!("CONVERSATION:\n{}", lines.join("\n"))
}

pub fn build_batch_request(
    state: &str,
    unnamed: &[(SpeakerId, String)],
    has_you: bool,
    names: &[String],
) -> DecisionRequest {
    let mut asked = Map::new();
    for (ci, name) in names.iter().enumerate() {
        let mut criteria = Map::new();
        for (speaker, label) in unnamed {
            criteria.insert(format!("s{}", speaker.0), json!(label));
        }
        if has_you {
            criteria.insert("you".into(), json!("You (the local user speaking as You)"));
        }
        criteria.insert(
            "none".into(),
            json!("Someone not speaking in this conversation (third party) or unclear"),
        );
        asked.insert(
            format!("n{ci}"),
            json!({
                "type": "choice",
                "instructions": format!(
                    "Based on this conversation, which speaker is named {name}? \
                     Self-introductions (\"I'm {name}\", \"jeg hedder {name}\") name the speaker saying it; \
                     greetings, vocatives, and handoffs (\"Hi {name}\", \"Over to {name}\", \"{name}, what do you think?\") name the replying addressee, NOT the speaker who said the name; \
                     thanks (\"Thanks, {name}\", \"Tak, {name}\") name the preceding speaker, NOT the speaker saying thanks. \
                     Choose \"none\" if {name} is a third party not speaking here or ambiguous."
                ),
                "criteria": criteria,
            }),
        );
    }
    DecisionRequest::new(state.to_string(), asked)
}

/// Selects the unnamed speaker with the highest normalized `choice` probability
/// if it meets [`NAME_THRESHOLD`] and leads the runner-up across all options
/// (including `you` and `none`) by at least [`NAME_MARGIN`].
/// Returns the speaker and its confidence percentage (`0..=100`).
pub fn pick_attributed_speaker(
    reply: &DecisionReply,
    question_key: &str,
    unnamed: &[(SpeakerId, String)],
) -> Result<Option<(SpeakerId, u8)>, ModelError> {
    let probs = reply
        .answers
        .get(question_key)
        .and_then(|a| a.get("probabilities"))
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            ModelError::Invalid(format!(
                "decision reply omitted '{question_key}' probabilities"
            ))
        })?;
    let mut all_opts: Vec<(Option<SpeakerId>, f64)> = Vec::with_capacity(probs.len());
    let unnamed_keys: HashMap<String, SpeakerId> = unnamed
        .iter()
        .map(|(s, _)| (format!("s{}", s.0), *s))
        .collect();
    for (k, v) in probs {
        let Some(p) = v.as_f64() else {
            continue;
        };
        all_opts.push((unnamed_keys.get(k).copied(), p));
    }
    all_opts.sort_by(|a, b| b.1.total_cmp(&a.1));
    let Some(&(Some(best_speaker), best_p)) = all_opts.first() else {
        return Ok(None);
    };
    if best_p < NAME_THRESHOLD {
        return Ok(None);
    }
    if let Some(&(_, second_p)) = all_opts.get(1)
        && best_p - second_p < NAME_MARGIN
    {
        return Ok(None);
    }
    let confidence = (best_p * 100.0).round().clamp(0.0, 100.0) as u8;
    Ok(Some((best_speaker, confidence)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CueKind {
    SelfIntro,
    Gratitude,
    Forward,
    Lexical,
}

const INTRO_CUES: &[(&str, CueKind)] = &[
    // English
    ("i'm", CueKind::SelfIntro),
    ("i am", CueKind::SelfIntro),
    ("my name is", CueKind::SelfIntro),
    ("this is", CueKind::SelfIntro),
    ("thanks", CueKind::Gratitude),
    ("thank you", CueKind::Gratitude),
    ("hi", CueKind::Forward),
    ("hey", CueKind::Forward),
    ("hello", CueKind::Forward),
    ("over to", CueKind::Forward),
    ("go ahead", CueKind::Forward),
    // Danish
    ("jeg hedder", CueKind::SelfIntro),
    ("mit navn er", CueKind::SelfIntro),
    ("det er", CueKind::SelfIntro),
    ("tak", CueKind::Gratitude),
    ("hej", CueKind::Forward),
    ("goddag", CueKind::Forward),
    ("over til", CueKind::Forward),
    ("værsgo", CueKind::Forward),
    ("ordet til", CueKind::Forward),
];

const NON_NAMES: &[&str] = &[
    // English
    "actually",
    "all",
    "back",
    "correct",
    "done",
    "everybody",
    "everyone",
    "fine",
    "folks",
    "glad",
    "going",
    "good",
    "great",
    "guys",
    "happy",
    "hello",
    "here",
    "hey",
    "hi",
    "just",
    "looking",
    "maybe",
    "no",
    "not",
    "okay",
    "please",
    "ready",
    "really",
    "right",
    "sorry",
    "sure",
    "talking",
    "team",
    "thanks",
    "the",
    "there",
    "thinking",
    "this",
    "trying",
    "welcome",
    "well",
    "working",
    "yes",
    "you",
    // Danish
    "alle",
    "allesammen",
    "dig",
    "fint",
    "folkens",
    "godt",
    "holdet",
    "igen",
    "ikke",
    "ja",
    "jeg",
    "jo",
    "klar",
    "lige",
    "med",
    "nej",
    "nok",
    "selv",
    "skal",
    "så",
    "tak",
    "teamet",
    "velkommen",
    "vi",
];

/// Extracts candidate personal names from spoken introduction or address cues.
pub fn extract_candidate_names(text: &str) -> Vec<String> {
    extract_candidates_with_kind(text)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

fn extract_candidates_with_kind(text: &str) -> Vec<(String, CueKind)> {
    let lower = text.to_lowercase();
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    for &(cue, kind) in INTRO_CUES {
        let mut offset = 0;
        while let Some(pos) = lower[offset..].find(cue) {
            let start = offset + pos + cue.len();
            offset = start;
            // Ensure cue is bounded by non-alphanumeric chars on both sides.
            let cue_start = start - cue.len();
            if cue_start > 0
                && lower[..cue_start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric)
            {
                continue;
            }
            if lower[start..]
                .chars()
                .next()
                .is_none_or(char::is_alphanumeric)
            {
                continue;
            }
            if text.is_char_boundary(start) {
                let rest = &text[start..];
                let candidate = next_name_token(rest).or_else(|| {
                    (kind == CueKind::Gratitude)
                        .then(|| name_after_gratitude_modifier(rest))
                        .flatten()
                });
                if let Some(candidate) = candidate {
                    let key = candidate.to_lowercase();
                    if seen.insert(key) {
                        found.push((candidate, kind));
                    }
                }
            }
        }
    }

    // Lexical pass: match any capitalized token in the embedded EN+DA common
    // first-name lexicon regardless of phrasing ("Marcus, what do you think?",
    // "Good point, Martin.", "I agree with Sarah.").
    for raw in text.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| !c.is_alphabetic());
        if trimmed.len() < 2 || trimmed.len() > 24 {
            continue;
        }
        let mut chars = trimmed.chars();
        if !chars.next().is_some_and(char::is_uppercase) {
            continue;
        }
        if !chars.all(char::is_alphabetic) {
            continue;
        }
        let key = trimmed.to_lowercase();
        if crate::first_names::is_common_first_name(&key) && seen.insert(key) {
            found.push((trimmed.to_string(), CueKind::Lexical));
        }
    }

    found
}

/// Matches gratitude phrases with a short lowercase modifier before the comma
/// and vocative name, e.g. "Thanks so much, Marcus" or "Tak for det, Søren".
fn name_after_gratitude_modifier(rest: &str) -> Option<String> {
    let comma = rest.find(',')?;
    let between = &rest[..comma];
    // Stay within the same clause.
    if between.contains(['.', '!', '?', ';', ':', '\n']) {
        return None;
    }
    let words: Vec<&str> = between.split_whitespace().collect();
    if words.is_empty() || words.len() > 4 {
        return None;
    }
    if !words
        .iter()
        .all(|w| w.chars().all(|c| c.is_lowercase() || c == '\''))
    {
        return None;
    }
    next_name_token(&rest[comma + 1..])
}

fn next_name_token(rest: &str) -> Option<String> {
    let trimmed = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    let token: String = trimmed.chars().take_while(|c| c.is_alphabetic()).collect();
    if token.len() < 2 || token.len() > 24 {
        return None;
    }
    let mut chars = token.chars();
    let first = chars.next()?;
    if !first.is_uppercase() {
        return None;
    }
    let lower = token.to_lowercase();
    if NON_NAMES.contains(&lower.as_str()) {
        return None;
    }
    Some(token)
}

fn excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_candidate_names_finds_intros_and_greetings_and_skips_common_words() {
        assert_eq!(
            extract_candidate_names("Hi everyone, I'm Sarah and thanks, Marcus."),
            vec!["Sarah", "Marcus"]
        );
        assert_eq!(
            extract_candidate_names("Over to Elena for the design review."),
            vec!["Elena"]
        );
        assert_eq!(
            extract_candidate_names("Hej alle, jeg hedder Søren og tak, Mette."),
            vec!["Søren", "Mette"]
        );
        assert_eq!(
            extract_candidate_names("Over til Freja for næste punkt."),
            vec!["Freja"]
        );
        assert_eq!(
            extract_candidate_names("Thanks so much, Marcus."),
            vec!["Marcus"]
        );
        assert_eq!(
            extract_candidate_names("Thank you for that, Elena."),
            vec!["Elena"]
        );
        assert_eq!(
            extract_candidate_names("Tak for det, Søren."),
            vec!["Søren"]
        );
        assert!(extract_candidate_names("Thanks for the update. Next we review Q4.").is_empty());
        assert_eq!(
            extract_candidate_names("Good point, Martin. Can you check that, Søren?"),
            vec!["Martin", "Søren"]
        );
        assert_eq!(
            extract_candidate_names("Marcus, what do you think about the Monday deadline?"),
            vec!["Marcus"]
        );
        assert!(extract_candidate_names("I'm sure this is fine and we are ready.").is_empty());
        assert!(extract_candidate_names("Det er fint, tak alle.").is_empty());
    }

    #[test]
    fn next_unasked_thanks_ready_immediately_with_preceding_turn() {
        use attune_core::transcript::TurnId;

        let mut watch = Watch {
            snapshot: SpeakerNamesSnapshot::default(),
            known: vec![
                Known {
                    id: PassageId(TurnId(1)),
                    start: StreamTime::ZERO,
                    speaker: SpeakerId(1),
                    speaker_label: "Speaker 1".into(),
                    text: "The migration finished with zero downtime.".into(),
                },
                Known {
                    id: PassageId(TurnId(2)),
                    start: StreamTime::from_millis(3000),
                    speaker: SpeakerId(2),
                    speaker_label: "Speaker 2".into(),
                    text: "Thanks, Morten.".into(),
                },
            ],
            manually_named: HashSet::new(),
            auto_confidence: BTreeMap::new(),
            assigned_names: HashSet::new(),
            negative_cache: HashSet::new(),
            asked: HashMap::from([(
                PassageId(TurnId(1)),
                "The migration finished with zero downtime.".into(),
            )]),
            failed_at: None,
            ended: false,
            finished: false,
        };
        // Preceding turn is already in view, so "Thanks, Morten." does not wait
        // for a third passage to settle.
        assert_eq!(watch.next_unasked_index(), Some(1));

        // Without a preceding turn, gratitude still waits for a following turn.
        watch.known.remove(0);
        watch.asked.clear();
        assert_eq!(watch.next_unasked_index(), None);
    }

    #[test]
    fn next_unasked_waits_for_following_settled_passage() {
        use attune_core::transcript::TurnId;

        let mut watch = Watch {
            snapshot: SpeakerNamesSnapshot::default(),
            known: vec![Known {
                id: PassageId(TurnId(1)),
                start: StreamTime::ZERO,
                speaker: SpeakerId(1),
                speaker_label: "Speaker 2".into(),
                text: "Over to Elena.".into(),
            }],
            manually_named: HashSet::new(),
            auto_confidence: BTreeMap::new(),
            assigned_names: HashSet::new(),
            negative_cache: HashSet::new(),
            asked: HashMap::new(),
            failed_at: None,
            ended: false,
            finished: false,
        };
        // Only one settled passage so far: wait for the next speaker's turn to settle.
        assert_eq!(watch.next_unasked_index(), None);

        // Once Elena's reply settles, the handoff passage is ready with her turn in view.
        watch.known.push(Known {
            id: PassageId(TurnId(2)),
            start: StreamTime::from_millis(2000),
            speaker: SpeakerId(2),
            speaker_label: "Speaker 3".into(),
            text: "Thanks, let's look at the roadmap.".into(),
        });
        assert_eq!(watch.next_unasked_index(), Some(0));
    }

    #[test]
    fn next_unasked_lexical_vocative_waits_for_following_turn() {
        use attune_core::transcript::TurnId;

        let mut watch = Watch {
            snapshot: SpeakerNamesSnapshot::default(),
            known: vec![
                Known {
                    id: PassageId(TurnId(1)),
                    start: StreamTime::ZERO,
                    speaker: SpeakerId(1),
                    speaker_label: "Speaker 2".into(),
                    text: "Let's review the release plan.".into(),
                },
                Known {
                    id: PassageId(TurnId(2)),
                    start: StreamTime::from_millis(3000),
                    speaker: SpeakerId(2),
                    speaker_label: "Speaker 3".into(),
                    text: "Martin, what do you think about Friday?".into(),
                },
            ],
            manually_named: HashSet::new(),
            auto_confidence: BTreeMap::new(),
            assigned_names: HashSet::new(),
            negative_cache: HashSet::new(),
            asked: HashMap::from([(
                PassageId(TurnId(1)),
                "Let's review the release plan.".into(),
            )]),
            failed_at: None,
            ended: false,
            finished: false,
        };
        // Even with a preceding turn, a lexical vocative must wait for the
        // addressed speaker's reply so Martin is actually in the window.
        assert_eq!(watch.next_unasked_index(), None);

        watch.known.push(Known {
            id: PassageId(TurnId(3)),
            start: StreamTime::from_millis(6000),
            speaker: SpeakerId(3),
            speaker_label: "Speaker 4".into(),
            text: "Friday works for me.".into(),
        });
        assert_eq!(watch.next_unasked_index(), Some(1));
    }

    #[test]
    fn pick_attributed_speaker_requires_threshold_and_margin() {
        let unnamed = vec![
            (SpeakerId(1), "Speaker 2".into()),
            (SpeakerId(2), "Speaker 3".into()),
        ];
        let clear = DecisionReply {
            answers: Map::from_iter([(
                "n0".into(),
                json!({ "probabilities": { "s1": 0.91, "s2": 0.05, "none": 0.04 } }),
            )]),
            input_tokens: 0,
        };
        assert_eq!(
            pick_attributed_speaker(&clear, "n0", &unnamed).unwrap(),
            Some((SpeakerId(1), 91))
        );

        let ambiguous = DecisionReply {
            answers: Map::from_iter([(
                "n0".into(),
                json!({ "probabilities": { "s1": 0.55, "s2": 0.40, "none": 0.05 } }),
            )]),
            input_tokens: 0,
        };
        assert_eq!(
            pick_attributed_speaker(&ambiguous, "n0", &unnamed).unwrap(),
            None
        );

        let third_party = DecisionReply {
            answers: Map::from_iter([(
                "n0".into(),
                json!({ "probabilities": { "s1": 0.12, "s2": 0.08, "none": 0.80 } }),
            )]),
            input_tokens: 0,
        };
        assert_eq!(
            pick_attributed_speaker(&third_party, "n0", &unnamed).unwrap(),
            None
        );
    }
}
