//! Labs: private live "You" coach combining instant pure-Rust delivery cues
//! (monologue, pace, fillers, overlaps) with lightweight `LiveBatcher` cues
//! (unanswered direct question aimed at You, dateless commitment).
//!
//! Publishes at most one calm, glanceable [`CoachCue`] at a time with a
//! per-kind cooldown so it never nags.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::coach::{self, CoachConfig, CoachCue, CueKind};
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

/// Minimum P(yes) for a model-backed coaching cue (`asked_you`, `dateless_commitment`).
pub const COACH_THRESHOLD: f64 = 0.72;
/// How long a `DatelessCommitment` cue stays visible before auto-clearing.
const COMMITMENT_TTL_SECS: f64 = 45.0;
/// How long an `UnansweredAsk` stays visible if You haven't spoken yet.
const UNANSWERED_TTL_SECS: f64 = 90.0;

const COMMITMENT_CUES: &[&str] = &[
    "i'll ",
    "i will ",
    "let me ",
    "i can send",
    "i'll send",
    "i'll follow up",
    "i'll take",
    "i'll check",
    "i'll handle",
    "jeg skal ",
    "jeg sender",
    "jeg tager",
    "jeg følger op",
];

/// Published live coaching state for the active meeting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoachSnapshot {
    pub revision: u64,
    pub meeting: Option<MeetingId>,
    pub cue: Option<CoachCue>,
}

impl Snapshot for CoachSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.meeting == other.meeting && self.cue == other.cue
    }
}

/// The live coaching worker thread. Dropping it stops the thread and cancels
/// any in-flight request.
pub struct Coach {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    follow: Arc<Follow>,
    publisher: Publisher<CoachSnapshot>,
    cancel: Cancel,
    enabled: Arc<AtomicBool>,
    config: Arc<Mutex<CoachConfig>>,
}

impl Coach {
    pub fn spawn_with_batcher(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: LiveBatcher,
        enabled: Arc<AtomicBool>,
        config: Arc<Mutex<CoachConfig>>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            follow: Follow::new(session),
            publisher: Publisher::new(),
            cancel: Cancel::new(),
            enabled,
            config,
        });
        let worker = Worker {
            shared: Arc::clone(&shared),
            server,
            batcher: Some(batcher),
            meeting: None,
        };
        let worker = thread::Builder::new()
            .name("attune-coach".into())
            .spawn(move || worker.run())?;
        Ok(Coach {
            shared,
            worker: Some(worker),
        })
    }

    pub fn publisher(&self) -> &Publisher<CoachSnapshot> {
        &self.shared.publisher
    }
}

impl Drop for Coach {
    fn drop(&mut self) {
        self.shared.follow.close();
        self.shared.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}

#[derive(Clone)]
pub(crate) struct Candidate {
    pub(crate) id: PassageId,
    pub(crate) end: StreamTime,
    pub(crate) speaker_label: String,
    pub(crate) text: String,
    pub(crate) is_you: bool,
    pub(crate) check_ask: bool,
    pub(crate) check_commitment: bool,
}

struct Watch {
    snapshot: CoachSnapshot,
    you: Option<SpeakerId>,
    now: StreamTime,
    last_you_end: Option<StreamTime>,
    candidates: Vec<Candidate>,
    asked: HashMap<PassageId, String>,
    /// Active model-backed cues awaiting resolution or TTL expiry.
    unanswered_ask: Option<CoachCue>,
    dateless_commitment: Option<CoachCue>,
    /// Last time each cue kind was surfaced (stream time) for 3-min cooldown.
    last_surfaced: HashMap<CueKind, StreamTime>,
    /// Active pure-Rust cues from the latest snapshot.
    rust_cues: Vec<CoachCue>,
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

    fn config(&self) -> CoachConfig {
        self.shared
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn has_model_work(&self) -> bool {
        if !self.enabled() {
            return false;
        }
        let Some(watch) = &self.meeting else {
            return false;
        };
        !watch.finished && !watch.ended && watch.next_candidate().is_some()
    }

    fn run(mut self) {
        loop {
            let tick = if self.has_model_work() {
                Duration::ZERO
            } else {
                Duration::from_secs(1)
            };
            let Some((session, setup)) = self.shared.follow.wait(tick) else {
                return;
            };
            if let Some(started) = setup {
                self.meeting = Some(Watch {
                    snapshot: CoachSnapshot {
                        revision: 0,
                        meeting: session.meeting,
                        cue: None,
                    },
                    you: None,
                    now: StreamTime::default(),
                    last_you_end: None,
                    candidates: Vec::new(),
                    asked: started.earlier.iter().map(|p| (p.id, p.text())).collect(),
                    unanswered_ask: None,
                    dateless_commitment: None,
                    last_surfaced: HashMap::new(),
                    rust_cues: Vec::new(),
                    ended: false,
                    finished: false,
                });
            }
            let enabled = self.enabled();
            let config = self.config();
            let Some(watch) = &mut self.meeting else {
                continue;
            };
            if watch.finished {
                continue;
            }
            watch.ingest(&session, &config);
            if !enabled {
                if watch.snapshot.cue.is_some() {
                    watch.snapshot.cue = None;
                    self.shared.publisher.publish(watch.snapshot.clone());
                }
                continue;
            }
            watch.refresh_active_cue(&config);
            self.shared.publisher.publish(watch.snapshot.clone());
            if watch.ended {
                watch.finished = true;
            } else if self.has_model_work() {
                self.ask(&config);
            }
        }
    }

    fn ask(&mut self, config: &CoachConfig) -> bool {
        let Some(watch) = &mut self.meeting else {
            return false;
        };
        let Some(candidate) = watch.next_candidate().cloned() else {
            return false;
        };
        let request = build_request(&watch.candidates, &candidate, config.user_name.as_deref());
        let decided = match &self.batcher {
            Some(batcher) => batcher.decide(candidate.id, &request, &self.shared.cancel),
            None => self.server.decide(
                DecisionModel::H2OLightning4B,
                Priority::Live,
                &request,
                &self.shared.cancel,
            ),
        };
        match decided {
            Ok(reply) => {
                watch.asked.insert(candidate.id, candidate.text.clone());
                if candidate.check_ask
                    && noul_score(&reply, "asked_you").is_some_and(|p| p >= COACH_THRESHOLD)
                {
                    watch.unanswered_ask = Some(CoachCue {
                        kind: CueKind::UnansweredAsk,
                        label: format!("{} asked you", candidate.speaker_label),
                        detail: excerpt(&candidate.text, 110),
                        at: candidate.end,
                    });
                }
                if candidate.check_commitment
                    && noul_score(&reply, "dateless_commitment")
                        .is_some_and(|p| p >= COACH_THRESHOLD)
                {
                    watch.dateless_commitment = Some(CoachCue {
                        kind: CueKind::DatelessCommitment,
                        label: "Commitment · no due date".into(),
                        detail: excerpt(&candidate.text, 110),
                        at: candidate.end,
                    });
                }
                watch.refresh_active_cue(config);
                self.shared.publisher.publish(watch.snapshot.clone());
                true
            }
            Err(ModelError::Cancelled | ModelError::Closed) => false,
            Err(error) => {
                eprintln!("attune-coach: {error}");
                watch.asked.insert(candidate.id, candidate.text.clone());
                false
            }
        }
    }
}

impl Watch {
    fn ingest(&mut self, session: &SessionSnapshot, config: &CoachConfig) {
        if session.meeting != self.snapshot.meeting {
            return;
        }
        self.ended = matches!(
            session.phase,
            Phase::Finalizing | Phase::Saved | Phase::Failed(_)
        );
        if self.ended {
            self.rust_cues.clear();
            self.unanswered_ask = None;
            self.dateless_commitment = None;
            return;
        }
        self.now = session
            .passages
            .iter()
            .map(|p| p.end)
            .max()
            .unwrap_or_default();
        self.you =
            coach::detect_you_for(&session.speaker_names, &session.passages, config.room_mode);
        let Some(you) = self.you else {
            self.rust_cues.clear();
            self.candidates.clear();
            return;
        };
        self.last_you_end = session
            .passages
            .iter()
            .filter(|p| p.speaker == Some(you))
            .map(|p| p.end)
            .max();
        // Auto-clear unanswered ask once You responds or TTL elapses.
        if let Some(ask) = &self.unanswered_ask {
            let answered = self.last_you_end.is_some_and(|t| t > ask.at);
            let expired = self.now.since(ask.at).as_secs_f64() > UNANSWERED_TTL_SECS;
            if answered || expired {
                self.unanswered_ask = None;
            }
        }
        if let Some(commit) = &self.dateless_commitment
            && self.now.since(commit.at).as_secs_f64() > COMMITMENT_TTL_SECS
        {
            self.dateless_commitment = None;
        }

        if !config.unanswered_ask {
            self.unanswered_ask = None;
        }
        if !config.dateless_commitment {
            self.dateless_commitment = None;
        }
        self.rust_cues = coach::live_cues_with(&session.passages, you, self.now, config);

        let count = session.passages.len();
        self.candidates = session
            .passages
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let settled = i + 1 < count && !p.is_draft();
                let speaker = p.speaker?;
                let text = p.text();
                let words = text.split_whitespace().count();
                let is_you = speaker == you;
                let check_ask =
                    config.unanswered_ask && !is_you && settled && words >= 4 && text.contains('?');
                let check_commitment = config.dateless_commitment
                    && is_you
                    && settled
                    && words >= 6
                    && has_commitment_phrase(&text);
                (settled && (words >= 4)).then_some(Candidate {
                    id: p.id,
                    end: p.end,
                    speaker_label: session.speaker_name(Some(speaker)),
                    text,
                    is_you,
                    check_ask,
                    check_commitment,
                })
            })
            .collect();
    }

    fn next_candidate(&self) -> Option<&Candidate> {
        self.candidates.iter().rev().find(|c| {
            (c.check_ask || c.check_commitment)
                && self.asked.get(&c.id).map(String::as_str) != Some(c.text.as_str())
        })
    }

    /// Selects at most one calm active cue by priority while respecting the
    /// per-kind cooldown.
    fn refresh_active_cue(&mut self, config: &CoachConfig) {
        let mut pool: Vec<CoachCue> = Vec::new();
        if config.unanswered_ask
            && let Some(ask) = &self.unanswered_ask
        {
            pool.push(ask.clone());
        }
        pool.extend(self.rust_cues.iter().cloned());
        if config.dateless_commitment
            && let Some(commit) = &self.dateless_commitment
        {
            pool.push(commit.clone());
        }

        // Keep the current cue if it is still valid in the pool.
        if let Some(current) = &self.snapshot.cue
            && let Some(still) = pool.iter().find(|c| c.kind == current.kind)
        {
            self.snapshot.cue = Some(still.clone());
            return;
        }

        let cooldown_secs = (config.cooldown_mins.max(1) as f64) * 60.0;
        // Otherwise pick the highest-priority cue whose cooldown has elapsed.
        let picked = pool.into_iter().find(|c| {
            self.last_surfaced
                .get(&c.kind)
                .is_none_or(|&prev| self.now.since(prev).as_secs_f64() >= cooldown_secs)
        });
        if let Some(cue) = &picked {
            self.last_surfaced.insert(cue.kind, self.now);
        }
        self.snapshot.cue = picked;
    }
}

fn has_commitment_phrase(text: &str) -> bool {
    let lower = text.to_lowercase();
    COMMITMENT_CUES.iter().any(|cue| lower.contains(cue))
}

pub(crate) fn build_request(
    history: &[Candidate],
    target: &Candidate,
    user_name: Option<&str>,
) -> DecisionRequest {
    let start = history.len().saturating_sub(12);
    let lines: Vec<String> = history[start..]
        .iter()
        .map(|c| {
            let who = if c.is_you {
                "You"
            } else {
                c.speaker_label.as_str()
            };
            format!("{who}: {}", c.text)
        })
        .collect();
    let state = format!("CONVERSATION:\n{}", lines.join("\n"));
    let snippet = excerpt(&target.text, 120);
    let user_name = user_name.and_then(coach::normalize_user_name);
    let mut asked = Map::new();
    if target.check_ask {
        let instructions = match user_name.as_deref() {
            Some(name) => format!(
                "You are {name}. In the conversation above, is {} asking You a direct, non-rhetorical question (\"{}\") that expects You to respond?",
                target.speaker_label, snippet
            ),
            None => format!(
                "In the conversation above, is {} asking You a direct, non-rhetorical question (\"{}\") that expects You to respond?",
                target.speaker_label, snippet
            ),
        };
        asked.insert(
            "asked_you".into(),
            json!({
                "type": "noul",
                "instructions": instructions,
            }),
        );
    }
    if target.check_commitment {
        asked.insert(
            "dateless_commitment".into(),
            json!({
                "type": "noul",
                "instructions": format!(
                    "In the conversation above, did You commit to doing an action or follow-up (\"{}\") without mentioning when or a due date?",
                    snippet
                ),
            }),
        );
    }
    DecisionRequest::new(state, asked)
}

fn noul_score(reply: &DecisionReply, key: &str) -> Option<f64> {
    reply.answers.get(key)?.get("noul")?.as_f64()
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

    fn sample_history_and_target(
        check_ask: bool,
        check_commitment: bool,
    ) -> (Vec<Candidate>, Candidate) {
        let history = vec![
            Candidate {
                id: PassageId(TurnId(1)),
                end: StreamTime::from_secs_f64(5.0),
                speaker_label: "You".into(),
                text: "Let us review the launch checklist.".into(),
                is_you: true,
                check_ask: false,
                check_commitment: false,
            },
            Candidate {
                id: PassageId(TurnId(2)),
                end: StreamTime::from_secs_f64(10.0),
                speaker_label: "Speaker 1".into(),
                text: "Anna, can you send the deck?".into(),
                is_you: false,
                check_ask,
                check_commitment,
            },
        ];
        let target = history[1].clone();
        (history, target)
    }

    #[test]
    fn commitment_phrase_filter_matches_english_and_danish() {
        assert!(has_commitment_phrase("I'll send the updated deck over."));
        assert!(has_commitment_phrase("Jeg sender den nye plan."));
        assert!(!has_commitment_phrase("That sounds really good to me."));
    }

    #[test]
    fn build_request_without_name_is_byte_for_byte_identical_to_baseline() {
        let (history, target) = sample_history_and_target(true, true);
        let req = build_request(&history, &target, None);
        let serialized = serde_json::to_vec(&json!({
            "state": req.state,
            "questions": req.questions,
        }))
        .unwrap();

        let baseline = serde_json::to_vec(&json!({
            "state": "CONVERSATION:\nYou: Let us review the launch checklist.\nSpeaker 1: Anna, can you send the deck?",
            "questions": {
                "asked_you": {
                    "type": "noul",
                    "instructions": "In the conversation above, is Speaker 1 asking You a direct, non-rhetorical question (\"Anna, can you send the deck?\") that expects You to respond?",
                },
                "dateless_commitment": {
                    "type": "noul",
                    "instructions": "In the conversation above, did You commit to doing an action or follow-up (\"Anna, can you send the deck?\") without mentioning when or a due date?",
                },
            },
        }))
        .unwrap();
        assert_eq!(serialized, baseline);

        // Blank / whitespace-only names behave identically to None.
        let blank_req = build_request(&history, &target, Some("   \n\t "));
        let blank_serialized = serde_json::to_vec(&json!({
            "state": blank_req.state,
            "questions": blank_req.questions,
        }))
        .unwrap();
        assert_eq!(blank_serialized, baseline);
    }

    #[test]
    fn build_request_with_name_updates_only_asked_you_instruction() {
        let (history, target) = sample_history_and_target(true, true);
        let without = build_request(&history, &target, None);
        let with = build_request(&history, &target, Some("  Anna\n "));

        assert_eq!(
            with.state, without.state,
            "conversation state stays unchanged"
        );
        assert_eq!(
            with.questions["dateless_commitment"], without.questions["dateless_commitment"],
            "dateless_commitment instruction stays unchanged"
        );
        assert_eq!(
            with.questions["asked_you"],
            json!({
                "type": "noul",
                "instructions": "You are Anna. In the conversation above, is Speaker 1 asking You a direct, non-rhetorical question (\"Anna, can you send the deck?\") that expects You to respond?",
            })
        );
    }
}
