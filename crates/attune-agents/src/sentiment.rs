//! Labs: participant sentiment & stance tracking during a live meeting on
//! the built-in decision model (`POST /v1/systemone`).
//!
//! When enabled via its `Arc<AtomicBool>` flag, each settled non-backchannel
//! passage with a speaker is evaluated with a single 7-way `choice` question
//! (`neutral`, `supportive`, `curious`, `uncertain`, `skeptical`, `concerned`,
//! `frustrated`) over the multi-turn conversation:
//! - When [`LiveBatcher`] is active alongside `LiveMapper`, the question
//!   piggybacks on `LiveMapper`'s append-only prefix-cached transcript in the
//!   same `/v1/systemone` request (zero extra prefill).
//! - When `LiveMapper` is off, `Sentiment` builds its own append-only chunked
//!   transcript (resetting every [`STATE_CHUNK_TURNS`] turns) to preserve KV
//!   prefix-cache hits across consecutive turns.
//!
//! Per-speaker stances are smoothed over each speaker's last [`HISTORY_WINDOW`]
//! scored turns (weighted toward the most recent) and decay back to neutral
//! after [`NEUTRAL_DECAY_TURNS`] consecutive neutral turns so a speaker never
//! stays stuck on an old badge.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::publish::{Publisher, Snapshot};
use attune_core::sentiment::{MeetingSentiment, SentimentPoint};
use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::store::MeetingStore;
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

/// Single-turn probability threshold for an immediate high-confidence stance.
pub const STRONG_STANCE_THRESHOLD: f64 = 0.72;
/// Recency-weighted rolling probability threshold across a speaker's recent turns.
pub const ROLLING_STANCE_THRESHOLD: f64 = 0.50;
/// Single-turn probability threshold for an immediate high-confidence meeting role.
pub const STRONG_ROLE_THRESHOLD: f64 = 0.68;
/// Recency-weighted rolling probability threshold for a speaker's meeting role.
pub const ROLLING_ROLE_THRESHOLD: f64 = 0.45;
/// Minimum `neutral` probability on a turn to count toward neutral decay.
const NEUTRAL_DOMINANT: f64 = 0.55;
/// Consecutive neutral turns required to clear a speaker's active stance badge.
const NEUTRAL_DECAY_TURNS: usize = 2;
/// Consecutive neutral turns required to clear a speaker's active role badge.
const ROLE_NEUTRAL_DECAY_TURNS: usize = 3;
/// Number of recent scored turns kept per speaker for rolling smoothing.
const HISTORY_WINDOW: usize = 3;
/// Maximum number of recent smoothed stances kept in [`SpeakerStance::history`].
pub const STANCE_HISTORY_LEN: usize = 5;
/// Minimum words in a settled turn before evaluating stance and role.
const MIN_TURN_WORDS: usize = 6;
/// Append-only fallback transcript chunk size (turns) before starting a fresh
/// prefix, preserving KV prefix caching when `LiveMapper` is disabled.
const STATE_CHUNK_TURNS: usize = 20;

/// A speaker's detected non-neutral stance over recent discussion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stance {
    Supportive,
    Curious,
    Uncertain,
    Skeptical,
    Concerned,
    Frustrated,
}

impl Stance {
    pub const ALL: [Stance; 6] = [
        Stance::Supportive,
        Stance::Curious,
        Stance::Uncertain,
        Stance::Skeptical,
        Stance::Concerned,
        Stance::Frustrated,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Stance::Supportive => "supportive",
            Stance::Curious => "curious",
            Stance::Uncertain => "uncertain",
            Stance::Skeptical => "skeptical",
            Stance::Concerned => "concerned",
            Stance::Frustrated => "frustrated",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Stance::Supportive => "Supportive",
            Stance::Curious => "Curious",
            Stance::Uncertain => "Uncertain",
            Stance::Skeptical => "Skeptical",
            Stance::Concerned => "Concerned",
            Stance::Frustrated => "Frustrated",
        }
    }
}

/// Probability distribution returned by the 7-way `stance` choice question.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StanceScores {
    pub neutral: f64,
    pub supportive: f64,
    pub curious: f64,
    pub uncertain: f64,
    pub skeptical: f64,
    pub concerned: f64,
    pub frustrated: f64,
}

impl StanceScores {
    fn get(self, stance: Stance) -> f64 {
        match stance {
            Stance::Supportive => self.supportive,
            Stance::Curious => self.curious,
            Stance::Uncertain => self.uncertain,
            Stance::Skeptical => self.skeptical,
            Stance::Concerned => self.concerned,
            Stance::Frustrated => self.frustrated,
        }
    }

    fn best_non_neutral(self) -> (Stance, f64) {
        Stance::ALL
            .into_iter()
            .map(|s| (s, self.get(s)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((Stance::Supportive, 0.0))
    }
}

/// Rolling multi-turn stance state for one speaker.
#[derive(Clone, Debug, Default)]
pub struct SpeakerHistory {
    recent: VecDeque<StanceScores>,
    trail: VecDeque<Stance>,
    consecutive_neutral: usize,
    current: Option<Stance>,
}

impl SpeakerHistory {
    /// Incorporates a newly scored turn and returns the speaker's smoothed stance.
    pub fn update(&mut self, scores: StanceScores) -> Option<Stance> {
        let (best_single, best_single_p) = scores.best_non_neutral();
        if scores.neutral >= NEUTRAL_DOMINANT && scores.neutral > best_single_p {
            self.consecutive_neutral += 1;
            if self.consecutive_neutral >= NEUTRAL_DECAY_TURNS {
                self.recent.clear();
                self.current = None;
                return None;
            }
        } else {
            self.consecutive_neutral = 0;
        }

        if self.recent.len() == HISTORY_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(scores);

        // Immediate high-confidence signal on the latest turn.
        if best_single_p >= STRONG_STANCE_THRESHOLD {
            self.current = Some(best_single);
            self.push_trail(best_single);
            return self.current;
        }

        // Recency-weighted rolling average across up to 3 recent turns.
        let weights: &[f64] = match self.recent.len() {
            1 => &[1.0],
            2 => &[0.4, 0.6],
            _ => &[0.2, 0.3, 0.5],
        };
        let mut weighted_neutral = 0.0;
        let mut best_rolling: Option<(Stance, f64)> = None;
        for (w, s) in weights.iter().zip(self.recent.iter()) {
            weighted_neutral += w * s.neutral;
        }
        for stance in Stance::ALL {
            let p: f64 = weights
                .iter()
                .zip(self.recent.iter())
                .map(|(w, s)| w * s.get(stance))
                .sum();
            if best_rolling.is_none_or(|(_, cur)| p > cur) {
                best_rolling = Some((stance, p));
            }
        }
        if let Some((stance, p)) = best_rolling
            && p >= ROLLING_STANCE_THRESHOLD
            && p > weighted_neutral
        {
            self.current = Some(stance);
        }
        if let Some(stance) = self.current {
            self.push_trail(stance);
        }
        self.current
    }

    fn push_trail(&mut self, stance: Stance) {
        if self.trail.len() == STANCE_HISTORY_LEN {
            self.trail.pop_front();
        }
        self.trail.push_back(stance);
    }

    /// Recent smoothed stances (oldest first, up to [`STANCE_HISTORY_LEN`]).
    pub fn trail(&self) -> Vec<Stance> {
        self.trail.iter().copied().collect()
    }
}

/// A speaker's detected meeting role over recent turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpeakerRole {
    Driving,
    Facilitating,
    Proposing,
    Questioning,
    Challenging,
    Deciding,
}

impl SpeakerRole {
    pub const ALL: [SpeakerRole; 6] = [
        SpeakerRole::Driving,
        SpeakerRole::Facilitating,
        SpeakerRole::Proposing,
        SpeakerRole::Questioning,
        SpeakerRole::Challenging,
        SpeakerRole::Deciding,
    ];

    pub fn key(self) -> &'static str {
        match self {
            SpeakerRole::Driving => "driving",
            SpeakerRole::Facilitating => "facilitating",
            SpeakerRole::Proposing => "proposing",
            SpeakerRole::Questioning => "questioning",
            SpeakerRole::Challenging => "challenging",
            SpeakerRole::Deciding => "deciding",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SpeakerRole::Driving => "Driving",
            SpeakerRole::Facilitating => "Facilitating",
            SpeakerRole::Proposing => "Proposing",
            SpeakerRole::Questioning => "Questioning",
            SpeakerRole::Challenging => "Challenging",
            SpeakerRole::Deciding => "Deciding",
        }
    }
}

/// Probability distribution returned by the 7-way `role` choice question.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoleScores {
    pub neutral: f64,
    pub driving: f64,
    pub facilitating: f64,
    pub proposing: f64,
    pub questioning: f64,
    pub challenging: f64,
    pub deciding: f64,
}

impl RoleScores {
    fn get(self, role: SpeakerRole) -> f64 {
        match role {
            SpeakerRole::Driving => self.driving,
            SpeakerRole::Facilitating => self.facilitating,
            SpeakerRole::Proposing => self.proposing,
            SpeakerRole::Questioning => self.questioning,
            SpeakerRole::Challenging => self.challenging,
            SpeakerRole::Deciding => self.deciding,
        }
    }

    fn best_non_neutral(self) -> (SpeakerRole, f64) {
        SpeakerRole::ALL
            .into_iter()
            .map(|r| (r, self.get(r)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((SpeakerRole::Driving, 0.0))
    }
}

/// Rolling multi-turn meeting role state for one speaker.
#[derive(Clone, Debug, Default)]
pub struct RoleHistory {
    recent: VecDeque<RoleScores>,
    consecutive_neutral: usize,
    current: Option<SpeakerRole>,
}

impl RoleHistory {
    /// Incorporates a newly scored turn and returns the speaker's smoothed role.
    pub fn update(&mut self, scores: RoleScores) -> Option<SpeakerRole> {
        let (best_single, best_single_p) = scores.best_non_neutral();
        if scores.neutral >= NEUTRAL_DOMINANT && scores.neutral > best_single_p {
            self.consecutive_neutral += 1;
            if self.consecutive_neutral >= ROLE_NEUTRAL_DECAY_TURNS {
                self.recent.clear();
                self.current = None;
                return None;
            }
        } else {
            self.consecutive_neutral = 0;
        }

        if self.recent.len() == HISTORY_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(scores);

        if best_single_p >= STRONG_ROLE_THRESHOLD {
            self.current = Some(best_single);
            return self.current;
        }

        let weights: &[f64] = match self.recent.len() {
            1 => &[1.0],
            2 => &[0.4, 0.6],
            _ => &[0.2, 0.3, 0.5],
        };
        let mut weighted_neutral = 0.0;
        let mut best_rolling: Option<(SpeakerRole, f64)> = None;
        for (w, s) in weights.iter().zip(self.recent.iter()) {
            weighted_neutral += w * s.neutral;
        }
        for role in SpeakerRole::ALL {
            let p: f64 = weights
                .iter()
                .zip(self.recent.iter())
                .map(|(w, s)| w * s.get(role))
                .sum();
            if best_rolling.is_none_or(|(_, cur)| p > cur) {
                best_rolling = Some((role, p));
            }
        }
        if let Some((role, p)) = best_rolling
            && p >= ROLLING_ROLE_THRESHOLD
            && p > weighted_neutral
        {
            self.current = Some(role);
        }
        self.current
    }
}

/// One speaker's most recent detected stance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeakerStance {
    pub stance: Stance,
    /// Previous distinct non-neutral stance, when the speaker shifted stance.
    pub previous: Option<Stance>,
    /// Up to [`STANCE_HISTORY_LEN`] recent smoothed stances (oldest first,
    /// current stance last).
    pub history: Vec<Stance>,
    pub snippet: String,
    pub at: StreamTime,
}

/// Published per-speaker stances and meeting roles for the active meeting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SentimentSnapshot {
    pub revision: u64,
    pub meeting: Option<MeetingId>,
    pub stances: HashMap<SpeakerId, SpeakerStance>,
    pub roles: HashMap<SpeakerId, SpeakerRole>,
}

impl Snapshot for SentimentSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.meeting == other.meeting && self.stances == other.stances && self.roles == other.roles
    }
}

/// The sentiment worker thread. Dropping it stops the thread and cancels any
/// in-flight request.
pub struct Sentiment {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    follow: Arc<Follow>,
    publisher: Publisher<SentimentSnapshot>,
    cancel: Cancel,
    enabled: Arc<AtomicBool>,
}

impl Sentiment {
    pub fn spawn(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        enabled: Arc<AtomicBool>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(session, server, None, None, enabled)
    }

    /// Spawns the sentiment worker using a shared [`LiveBatcher`] so requests
    /// for the same passage coalesce with `LiveMapper` and `Alerts` into one
    /// `/v1/systemone` prefill, persisting `sentiment.json` into `store` when
    /// a meeting finishes.
    pub fn spawn_with_batcher(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: LiveBatcher,
        store: Option<MeetingStore>,
        enabled: Arc<AtomicBool>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(session, server, Some(batcher), store, enabled)
    }

    fn spawn_inner(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: Option<LiveBatcher>,
        store: Option<MeetingStore>,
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
            store,
            meeting: None,
        };
        let worker = thread::Builder::new()
            .name("attune-sentiment".into())
            .spawn(move || worker.run())?;
        Ok(Sentiment {
            shared,
            worker: Some(worker),
        })
    }

    pub fn publisher(&self) -> &Publisher<SentimentSnapshot> {
        &self.shared.publisher
    }
}

impl Drop for Sentiment {
    fn drop(&mut self) {
        self.shared.follow.close();
        self.shared.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}

#[derive(Clone)]
pub(crate) struct Known {
    pub(crate) id: PassageId,
    pub(crate) start: StreamTime,
    pub(crate) speaker: SpeakerId,
    pub(crate) speaker_label: String,
    pub(crate) text: String,
}

struct Watch {
    snapshot: SentimentSnapshot,
    known: Vec<Known>,
    asked: HashMap<PassageId, String>,
    history: HashMap<SpeakerId, SpeakerHistory>,
    role_history: HashMap<SpeakerId, RoleHistory>,
    /// Chronological stance shifts and dominant roles persisted to `sentiment.json`.
    log: MeetingSentiment,
    last_logged_stance: HashMap<SpeakerId, Stance>,
    failed_at: Option<usize>,
    ended: bool,
    finished: bool,
}

struct Worker {
    shared: Arc<Shared>,
    server: Arc<ModelServer>,
    batcher: Option<LiveBatcher>,
    store: Option<MeetingStore>,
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
            && watch.next_unasked_index().is_some()
            && (watch.ended || watch.failed_at != Some(watch.known.len()))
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
                    snapshot: SentimentSnapshot {
                        revision: 0,
                        meeting: session.meeting,
                        stances: HashMap::new(),
                        roles: HashMap::new(),
                    },
                    known: Vec::new(),
                    asked: started.earlier.iter().map(|p| (p.id, p.text())).collect(),
                    history: HashMap::new(),
                    role_history: HashMap::new(),
                    log: MeetingSentiment::default(),
                    last_logged_stance: HashMap::new(),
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
                if !watch.snapshot.stances.is_empty() || !watch.snapshot.roles.is_empty() {
                    watch.snapshot.stances.clear();
                    watch.snapshot.roles.clear();
                    watch.history.clear();
                    watch.role_history.clear();
                    self.shared.publisher.publish(watch.snapshot.clone());
                }
                continue;
            }
            self.shared.publisher.publish(watch.snapshot.clone());
            if watch.ended {
                if !watch.log.is_empty()
                    && let Some(meeting_id) = watch.snapshot.meeting
                    && let Some(store) = &self.store
                    && let Err(error) = store.save_sentiment(meeting_id, &watch.log)
                {
                    eprintln!("attune-sentiment: could not save sentiment.json: {error}");
                }
                watch.finished = true;
            } else if self.has_work() {
                self.ask();
            }
        }
    }

    fn ask(&mut self) -> bool {
        let Some(watch) = &mut self.meeting else {
            return false;
        };
        let (all_unasked, targets) = watch.unasked_batch();
        let Some(&latest_index) = all_unasked.last() else {
            return false;
        };
        let latest_id = watch.known[latest_index].id;
        let target_passages: Vec<Known> = targets.iter().map(|&i| watch.known[i].clone()).collect();
        let request = build_batch_request(&watch.known, &targets, latest_index);
        let decided = match &self.batcher {
            Some(batcher) => batcher.decide(latest_id, &request, &self.shared.cancel),
            None => self.server.decide(
                DecisionModel::H2OLightning4B,
                Priority::Live,
                &request,
                &self.shared.cancel,
            ),
        };
        let result = decided.and_then(|reply| parse_batch(&reply.answers, target_passages.len()));
        match result {
            Ok(scored) => {
                watch.failed_at = None;
                for idx in all_unasked {
                    let k = &watch.known[idx];
                    watch.asked.insert(k.id, k.text.clone());
                }
                for (passage, (scores, role_scores)) in target_passages.into_iter().zip(scored) {
                    let speaker_history = watch.history.entry(passage.speaker).or_default();
                    let updated = speaker_history.update(scores);
                    let trail = speaker_history.trail();
                    match updated {
                        Some(stance) => {
                            let previous =
                                watch.snapshot.stances.get(&passage.speaker).and_then(|s| {
                                    if s.stance != stance {
                                        Some(s.stance)
                                    } else {
                                        s.previous
                                    }
                                });
                            let snippet = excerpt(&passage.text, 120);
                            if watch.last_logged_stance.get(&passage.speaker) != Some(&stance) {
                                watch.last_logged_stance.insert(passage.speaker, stance);
                                watch.log.points.push(SentimentPoint {
                                    at: passage.start,
                                    speaker: passage.speaker,
                                    stance: stance.key().to_string(),
                                    snippet: snippet.clone(),
                                });
                            }
                            watch.snapshot.stances.insert(
                                passage.speaker,
                                SpeakerStance {
                                    stance,
                                    previous,
                                    history: trail,
                                    snippet,
                                    at: passage.start,
                                },
                            );
                        }
                        None => {
                            watch.snapshot.stances.remove(&passage.speaker);
                        }
                    }
                    if let Some(role_scores) = role_scores {
                        let updated_role = watch
                            .role_history
                            .entry(passage.speaker)
                            .or_default()
                            .update(role_scores);
                        match updated_role {
                            Some(role) => {
                                watch.snapshot.roles.insert(passage.speaker, role);
                                watch
                                    .log
                                    .roles
                                    .insert(passage.speaker, role.label().to_string());
                            }
                            None => {
                                watch.snapshot.roles.remove(&passage.speaker);
                            }
                        }
                    }
                }
                self.shared.publisher.publish(watch.snapshot.clone());
                true
            }
            Err(ModelError::Cancelled | ModelError::Closed) => false,
            Err(error) => {
                eprintln!("attune-sentiment: {error}");
                watch.failed_at = Some(watch.known.len());
                false
            }
        }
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
        let count = session.passages.len();
        self.known = session
            .passages
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let settled = self.ended || (i + 1 < count && !p.is_draft());
                let speaker = p.speaker?;
                let text = p.text();
                (settled && text.split_whitespace().count() >= MIN_TURN_WORDS).then_some(Known {
                    id: p.id,
                    start: p.start,
                    speaker,
                    speaker_label: session.speaker_name(Some(speaker)),
                    text,
                })
            })
            .collect();
    }

    fn next_unasked_index(&self) -> Option<usize> {
        self.known
            .iter()
            .position(|k| self.asked.get(&k.id).map(String::as_str) != Some(k.text.as_str()))
    }

    /// Returns `(all_unasked, latest_per_speaker)` so a single cadence tick
    /// scores each speaker who spoke in the window once (their latest turn)
    /// without falling behind on short rapid-fire exchanges.
    fn unasked_batch(&self) -> (Vec<usize>, Vec<usize>) {
        let all_unasked: Vec<usize> = self
            .known
            .iter()
            .enumerate()
            .filter_map(|(i, k)| {
                (self.asked.get(&k.id).map(String::as_str) != Some(k.text.as_str())).then_some(i)
            })
            .collect();
        let mut latest_by_speaker: HashMap<SpeakerId, usize> = HashMap::new();
        for &idx in &all_unasked {
            latest_by_speaker.insert(self.known[idx].speaker, idx);
        }
        let mut targets: Vec<usize> = latest_by_speaker.into_values().collect();
        targets.sort_unstable();
        (all_unasked, targets)
    }
}

/// Builds an append-only chunked conversation state (resetting every
/// [`STATE_CHUNK_TURNS`] turns) so KV prefix caching hits across consecutive
/// turns even when `LiveMapper` is disabled. When `LiveBatcher` coalesces with
/// `LiveMapper`, `LiveMapper`'s richer state is shared instead.
fn fallback_state(known: &[Known], index: usize) -> String {
    let chunk_start = (index / STATE_CHUNK_TURNS) * STATE_CHUNK_TURNS;
    let lines: Vec<String> = known[chunk_start..=index]
        .iter()
        .map(|k| format!("{}: {}", k.speaker_label, k.text))
        .collect();
    format!("CONVERSATION:\n{}", lines.join("\n"))
}

fn question_keys(slot: usize, count: usize) -> (String, String) {
    if count == 1 {
        ("stance".into(), "role".into())
    } else {
        (format!("stance_{slot}"), format!("role_{slot}"))
    }
}

pub(crate) fn build_batch_request(
    known: &[Known],
    targets: &[usize],
    latest_index: usize,
) -> DecisionRequest {
    let mut asked = Map::new();
    for (slot, &idx) in targets.iter().enumerate() {
        let passage = &known[idx];
        let snippet = excerpt(&passage.text, 120);
        let (stance_key, role_key) = question_keys(slot, targets.len());
        asked.insert(
            stance_key,
            json!({
                "type": "choice",
                "instructions": format!(
                    "In the conversation above, what is {}'s stance in their latest turn (\"{}\") considering the preceding turns?",
                    passage.speaker_label, snippet
                ),
                "criteria": {
                    "neutral": "Factual, procedural, or matter-of-fact update with no clear emotional or evaluative stance",
                    "supportive": "Agrees, endorses, builds positively on an idea, or expresses enthusiasm or confidence",
                    "curious": "Asks constructive questions, explores options, or seeks clarity without pushback",
                    "uncertain": "Expresses hesitation, doubt, confusion, or reluctance",
                    "skeptical": "Challenges assumptions, questions feasibility, or pushes back analytically",
                    "concerned": "Flags risk, worry, blockers, or urgency without sharp tension",
                    "frustrated": "Expresses frustration, impatience, sharp friction, or strong disagreement",
                },
            }),
        );
        asked.insert(
            role_key,
            json!({
                "type": "choice",
                "instructions": format!(
                    "In the conversation above, what meeting role is {} playing in their latest turn (\"{}\")?",
                    passage.speaker_label, snippet
                ),
                "criteria": {
                    "neutral": "Routine status update, brief acknowledgment, or no distinct meeting role",
                    "driving": "Steers the agenda, pushes work forward, sets direction, or assigns next steps",
                    "facilitating": "Moderates discussion, invites others in, summarizes consensus, or keeps time",
                    "proposing": "Pitches an idea, solution, plan, or concrete option for the group",
                    "questioning": "Probes for details, clarifies requirements, or asks open questions",
                    "challenging": "Tests assumptions, pushes back on a proposal, or highlights counter-arguments",
                    "deciding": "Approves, rejects, commits to a choice, or closes an open decision",
                },
            }),
        );
    }
    DecisionRequest::new(fallback_state(known, latest_index), asked)
}

pub fn parse_scores(reply: DecisionReply) -> Result<StanceScores, ModelError> {
    parse_stance_from(&reply.answers, "stance")
}

fn parse_batch(
    answers: &Map<String, serde_json::Value>,
    count: usize,
) -> Result<Vec<(StanceScores, Option<RoleScores>)>, ModelError> {
    let mut out = Vec::with_capacity(count);
    for slot in 0..count {
        let (stance_key, role_key) = question_keys(slot, count);
        let stance = parse_stance_from(answers, &stance_key)?;
        let role = parse_role_from(answers, &role_key);
        out.push((stance, role));
    }
    Ok(out)
}

fn parse_stance_from(
    answers: &Map<String, serde_json::Value>,
    key: &str,
) -> Result<StanceScores, ModelError> {
    let probs = answers
        .get(key)
        .and_then(|a| a.get("probabilities"))
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            ModelError::Invalid(format!("decision reply omitted '{key}' probabilities"))
        })?;
    let read = |field: &str| -> Result<f64, ModelError> {
        probs
            .get(field)
            .and_then(|v| v.as_f64())
            .ok_or_else(|| ModelError::Invalid(format!("stance reply omitted '{field}'")))
    };
    Ok(StanceScores {
        neutral: read("neutral")?,
        supportive: read("supportive")?,
        curious: read("curious")?,
        uncertain: read("uncertain")?,
        skeptical: read("skeptical")?,
        concerned: read("concerned")?,
        frustrated: read("frustrated")?,
    })
}

fn parse_role_from(answers: &Map<String, serde_json::Value>, key: &str) -> Option<RoleScores> {
    let probs = answers
        .get(key)
        .and_then(|a| a.get("probabilities"))
        .and_then(|v| v.as_object())?;
    let read = |field: &str| probs.get(field).and_then(|v| v.as_f64());
    Some(RoleScores {
        neutral: read("neutral")?,
        driving: read("driving")?,
        facilitating: read("facilitating")?,
        proposing: read("proposing")?,
        questioning: read("questioning")?,
        challenging: read("challenging")?,
        deciding: read("deciding")?,
    })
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
    use attune_core::transcript::TurnId;

    fn scores(
        neutral: f64,
        supportive: f64,
        curious: f64,
        uncertain: f64,
        skeptical: f64,
        concerned: f64,
        frustrated: f64,
    ) -> StanceScores {
        StanceScores {
            neutral,
            supportive,
            curious,
            uncertain,
            skeptical,
            concerned,
            frustrated,
        }
    }

    #[test]
    fn strong_single_turn_surfaces_immediately_and_neutral_turns_decay_it() {
        let mut history = SpeakerHistory::default();
        // High-confidence frustrated turn surfaces immediately.
        assert_eq!(
            history.update(scores(0.05, 0.0, 0.0, 0.05, 0.05, 0.05, 0.80)),
            Some(Stance::Frustrated)
        );
        // One neutral turn holds the current stance.
        assert_eq!(
            history.update(scores(0.75, 0.05, 0.05, 0.05, 0.05, 0.03, 0.02)),
            Some(Stance::Frustrated)
        );
        // Two consecutive neutral turns decay the badge back to clean.
        assert_eq!(
            history.update(scores(0.80, 0.05, 0.05, 0.03, 0.03, 0.02, 0.02)),
            None
        );
    }

    #[test]
    fn moderate_consistent_turns_accumulate_over_rolling_window() {
        let mut history = SpeakerHistory::default();
        // First mildly skeptical turn (below 0.72, but >= 0.50 and > neutral).
        assert_eq!(
            history.update(scores(0.45, 0.05, 0.05, 0.05, 0.40, 0.0, 0.0)),
            None
        );
        // Second turn reinforces skepticism -> weighted average crosses 0.50.
        assert_eq!(
            history.update(scores(0.25, 0.02, 0.03, 0.05, 0.60, 0.03, 0.02)),
            Some(Stance::Skeptical)
        );
    }

    #[test]
    fn fallback_state_is_append_only_within_a_chunk() {
        let known: Vec<Known> = (0..4)
            .map(|i| Known {
                id: PassageId(TurnId(i + 1)),
                start: StreamTime::from_millis(i * 1000),
                speaker: SpeakerId(i as u32 % 2),
                speaker_label: format!("Speaker {}", (i % 2) + 1),
                text: format!("This is settled turn number {i} in the call."),
            })
            .collect();
        let s1 = fallback_state(&known, 1);
        let s2 = fallback_state(&known, 2);
        assert!(
            s2.starts_with(&s1),
            "turn 2 state must extend turn 1 prefix for KV caching"
        );
    }

    #[test]
    fn stance_trail_keeps_last_five_smoothed_stances() {
        let mut history = SpeakerHistory::default();
        let seq = [
            scores(0.05, 0.05, 0.80, 0.02, 0.03, 0.03, 0.02), // Curious
            scores(0.05, 0.05, 0.80, 0.02, 0.03, 0.03, 0.02), // Curious
            scores(0.05, 0.02, 0.03, 0.80, 0.05, 0.03, 0.02), // Uncertain
            scores(0.05, 0.02, 0.03, 0.05, 0.80, 0.03, 0.02), // Skeptical
            scores(0.05, 0.02, 0.03, 0.05, 0.05, 0.78, 0.02), // Concerned
            scores(0.05, 0.80, 0.03, 0.03, 0.03, 0.03, 0.03), // Supportive
        ];
        for s in seq {
            history.update(s);
        }
        assert_eq!(
            history.trail(),
            vec![
                Stance::Curious,
                Stance::Uncertain,
                Stance::Skeptical,
                Stance::Concerned,
                Stance::Supportive,
            ]
        );
    }

    #[test]
    fn role_history_smooths_and_decays_after_three_neutral_turns() {
        let mut roles = RoleHistory::default();
        let driving = RoleScores {
            neutral: 0.10,
            driving: 0.75,
            facilitating: 0.05,
            proposing: 0.04,
            questioning: 0.02,
            challenging: 0.02,
            deciding: 0.02,
        };
        let neutral = RoleScores {
            neutral: 0.80,
            driving: 0.05,
            facilitating: 0.05,
            proposing: 0.03,
            questioning: 0.03,
            challenging: 0.02,
            deciding: 0.02,
        };
        assert_eq!(roles.update(driving), Some(SpeakerRole::Driving));
        assert_eq!(roles.update(neutral), Some(SpeakerRole::Driving));
        assert_eq!(roles.update(neutral), Some(SpeakerRole::Driving));
        assert_eq!(roles.update(neutral), None);
    }
}
