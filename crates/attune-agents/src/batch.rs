//! Coalesces concurrent live `/v1/systemone` decision requests across sibling
//! workers into a single shared-prefill request on `H2O-Lightning-4B`, paced
//! by a minimum idle cadence floor ([`MIN_INTERVAL`]).
//!
//! When passages settle, `LiveMapper`, `Alerts`, `Sentiment`, `Recall`, and
//! `SpeakerNames` all wake on the same session publish. Sending separate
//! `/v1/systemone` requests on every short turn prefills the transcript
//! repeatedly and pegs the GPU. [`LiveBatcher`] holds a single collecting
//! batch until both [`COALESCE_WINDOW`] and [`MIN_INTERVAL`] since the last
//! completed dispatch have elapsed, picks the richest `state`, namespaces each
//! contributor's `questions`, fires one `/v1/systemone` call, and demultiplexes
//! the answers back to each caller.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use attune_core::clock::{self, Clock};
use attune_core::transcript::PassageId;
use serde_json::{Map, Value};

use crate::cancel::Cancel;
use crate::catalog::DecisionModel;
use crate::client::{DecisionReply, DecisionRequest};
use crate::error::ModelError;
use crate::server::{ModelServer, Priority};

/// How long the first worker in a fresh tick waits for sibling workers to join
/// the same `/v1/systemone` batch.
const COALESCE_WINDOW: Duration = Duration::from_millis(25);
/// Minimum idle gap between completed live `/v1/systemone` dispatches so Metal
/// rests between bursts instead of staying pegged on every short turn.
pub const MIN_INTERVAL: Duration = Duration::from_secs(5);
/// Poll slice while waiting out [`MIN_INTERVAL`] so cancellation wakes promptly.
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// Number of sibling workers (`LiveMapper`, `Alerts`, `Sentiment`, `Recall`,
/// `SpeakerNames`) after which a fresh tick dispatches without waiting out
/// [`COALESCE_WINDOW`].
const MAX_COALESCE: usize = 5;

type Runner = Arc<
    dyn Fn(&DecisionRequest, &Cancel) -> Result<DecisionReply, ModelError> + Send + Sync + 'static,
>;

/// Coalesces live decision requests into one `/v1/systemone` call at most once
/// every [`MIN_INTERVAL`]. Cloning shares the same batcher across workers.
#[derive(Clone)]
pub struct LiveBatcher {
    inner: Arc<Inner>,
}

struct Inner {
    pending: Mutex<Pending>,
    window: Duration,
    min_interval: Duration,
    max_coalesce: usize,
    clock: Arc<dyn Clock>,
    run: Runner,
}

#[derive(Default)]
struct Pending {
    slot: Option<Arc<Slot>>,
    last_finished: Option<Instant>,
}

struct Slot {
    state: Mutex<SlotState>,
    ready: Condvar,
}

enum SlotState {
    Collecting(Vec<Entry>),
    Dispatched,
}

struct Entry {
    state: String,
    questions: Map<String, Value>,
    preserve_state: bool,
    reply: Sender<Result<DecisionReply, ModelError>>,
}

/// Compatibility bucket for coalescing states inside [`LiveBatcher`].
///
/// Workers with incompatible context layouts (e.g. `LiveMapper`'s single-passage
/// `map` state vs `Alerts`'s `PRECEDING CONTEXT` window vs `Sentiment`/`Coach`'s
/// multi-turn `CONVERSATION:` transcript) must not silently overwrite each
/// other's state. Entries in the same bucket share one prefill; incompatible
/// buckets still run serially inside the same batcher turn so they never
/// compete for parallel GPU slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StateGroup {
    Generic,
    Conversation,
    AlertWindow,
    LivePassage,
}

fn state_group(state: &str) -> StateGroup {
    if state.starts_with("CONVERSATION:\n") {
        StateGroup::Conversation
    } else if state.starts_with("PRECEDING CONTEXT") || state.starts_with("NEW PASSAGE:\n") {
        StateGroup::AlertWindow
    } else if state.starts_with("LIVE PASSAGE:\n") {
        StateGroup::LivePassage
    } else {
        StateGroup::Generic
    }
}

impl LiveBatcher {
    /// Creates a live batcher backed by `server` on [`DecisionModel::H2OLightning4B`]
    /// with the default [`MIN_INTERVAL`] cadence floor.
    pub fn new(server: Arc<ModelServer>) -> Self {
        Self::with_runner(
            COALESCE_WINDOW,
            MIN_INTERVAL,
            MAX_COALESCE,
            clock::system(),
            Arc::new(move |request, cancel| {
                server.decide(
                    DecisionModel::H2OLightning4B,
                    Priority::Live,
                    request,
                    cancel,
                )
            }),
        )
    }

    fn with_runner(
        window: Duration,
        min_interval: Duration,
        max_coalesce: usize,
        clock: Arc<dyn Clock>,
        run: Runner,
    ) -> Self {
        LiveBatcher {
            inner: Arc::new(Inner {
                pending: Mutex::new(Pending::default()),
                window,
                min_interval,
                max_coalesce,
                clock,
                run,
            }),
        }
    }

    /// Evaluates `request`, coalescing with any sibling workers that arrive
    /// before the current batch dispatches (at most once per [`MIN_INTERVAL`]).
    pub fn decide(
        &self,
        passage: PassageId,
        request: &DecisionRequest,
        cancel: &Cancel,
    ) -> Result<DecisionReply, ModelError> {
        self.decide_inner(passage, request, false, cancel)
    }

    /// Evaluates `request` serialized through the batcher's cadence floor
    /// while preserving `request.state` verbatim (never merged into a sibling
    /// worker's state). Used by workers whose narrow multi-turn window (such
    /// as `SpeakerNames`) must stay intact.
    pub fn decide_preserving_state(
        &self,
        passage: PassageId,
        request: &DecisionRequest,
        cancel: &Cancel,
    ) -> Result<DecisionReply, ModelError> {
        self.decide_inner(passage, request, true, cancel)
    }

    fn decide_inner(
        &self,
        _passage: PassageId,
        request: &DecisionRequest,
        preserve_state: bool,
        cancel: &Cancel,
    ) -> Result<DecisionReply, ModelError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        let mut pending_entry = Some(Entry {
            state: request.state.clone(),
            questions: request.questions.clone(),
            preserve_state,
            reply: reply_tx,
        });

        let leader = {
            let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            let mut joined = false;
            if let Some(existing) = pending.slot.clone() {
                let mut state = existing.state.lock().unwrap_or_else(|e| e.into_inner());
                if let SlotState::Collecting(entries) = &mut *state
                    && let Some(entry) = pending_entry.take()
                {
                    entries.push(entry);
                    if entries.len() >= self.inner.max_coalesce {
                        existing.ready.notify_one();
                    }
                    joined = true;
                }
            }
            if joined {
                None
            } else if let Some(entry) = pending_entry.take() {
                let slot = Arc::new(Slot {
                    state: Mutex::new(SlotState::Collecting(vec![entry])),
                    ready: Condvar::new(),
                });
                let earliest = pending.last_finished.map(|t| t + self.inner.min_interval);
                pending.slot = Some(slot.clone());
                Some((slot, earliest))
            } else {
                None
            }
        };

        if let Some((slot, earliest)) = leader {
            self.lead(slot, earliest, cancel);
        }

        loop {
            if cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            match reply_rx.recv_timeout(CANCEL_POLL) {
                Ok(reply) => return reply,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ModelError::Closed),
            }
        }
    }

    fn lead(&self, slot: Arc<Slot>, earliest: Option<Instant>, cancel: &Cancel) {
        // Wait for sibling workers and the cadence floor without holding
        // `pending` (strict lock order: `pending` -> `slot.state` everywhere).
        let coalesce_deadline = self.inner.clock.now() + self.inner.window;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let now = self.inner.clock.now();
            let floor_rem = earliest
                .and_then(|d| d.checked_duration_since(now))
                .unwrap_or(Duration::ZERO);
            let coalesce_rem = coalesce_deadline
                .checked_duration_since(now)
                .unwrap_or(Duration::ZERO);
            let state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            let count = match &*state {
                SlotState::Collecting(entries) => entries.len(),
                SlotState::Dispatched => 0,
            };
            let wait = if !floor_rem.is_zero() {
                floor_rem.max(coalesce_rem)
            } else if count < self.inner.max_coalesce && !coalesce_rem.is_zero() {
                coalesce_rem
            } else {
                break;
            };
            let slice = wait.min(CANCEL_POLL);
            drop(
                slot.ready
                    .wait_timeout(state, slice)
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
        {
            let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                pending.slot = None;
            }
        }
        let entries = {
            let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *state, SlotState::Dispatched) {
                SlotState::Collecting(entries) => entries,
                SlotState::Dispatched => Vec::new(),
            }
        };

        if entries.is_empty() {
            return;
        }
        if cancel.is_cancelled() {
            for entry in entries {
                entry.reply.send(Err(ModelError::Cancelled)).ok();
            }
            return;
        }

        // Partition entries into compatible state groups so workers with
        // incompatible context layouts (e.g. LiveMapper's 1-passage `map`
        // state vs Sentiment/Coach's multi-turn `CONVERSATION:` vs Alerts'
        // `PRECEDING CONTEXT` vs SpeakerNames' preserved narrow window) never
        // overwrite each other's context, while still running serially through
        // this batcher with zero parallel GPU contention.
        let mut buckets: Vec<Vec<Entry>> = Vec::new();
        let mut bucket_groups: Vec<Option<StateGroup>> = Vec::new();
        for entry in entries {
            if entry.preserve_state {
                buckets.push(vec![entry]);
                bucket_groups.push(None);
                continue;
            }
            let group = state_group(&entry.state);
            if let Some(pos) = bucket_groups.iter().position(|g| *g == Some(group)) {
                buckets[pos].push(entry);
            } else {
                buckets.push(vec![entry]);
                bucket_groups.push(Some(group));
            }
        }

        for bucket in buckets {
            if cancel.is_cancelled() {
                for entry in bucket {
                    entry.reply.send(Err(ModelError::Cancelled)).ok();
                }
                continue;
            }
            self.dispatch_bucket(bucket, cancel);
        }
        self.record_finished();
    }

    fn dispatch_bucket(&self, entries: Vec<Entry>, cancel: &Cancel) {
        if entries.len() == 1 {
            let mut iter = entries.into_iter();
            if let Some(only) = iter.next() {
                let req = DecisionRequest::new(only.state, only.questions);
                let result = (self.inner.run)(&req, cancel);
                only.reply.send(result).ok();
            }
            return;
        }

        let shared_state = entries
            .iter()
            .max_by_key(|e| e.state.len())
            .map(|e| e.state.clone())
            .unwrap_or_default();

        let mut merged_questions = Map::new();
        for (idx, entry) in entries.iter().enumerate() {
            let prefix = format!("b{idx}_");
            for (k, v) in &entry.questions {
                merged_questions.insert(format!("{prefix}{k}"), v.clone());
            }
        }

        let merged_request = DecisionRequest::new(shared_state, merged_questions);
        let outcome = (self.inner.run)(&merged_request, cancel);
        match outcome {
            Ok(reply) => {
                let input_tokens = reply.input_tokens;
                let mut per_entry: Vec<Map<String, Value>> =
                    (0..entries.len()).map(|_| Map::new()).collect();
                for (k, v) in reply.answers {
                    if let Some(rest) = k.strip_prefix('b')
                        && let Some((idx_str, orig_key)) = rest.split_once('_')
                        && let Ok(idx) = idx_str.parse::<usize>()
                        && let Some(map) = per_entry.get_mut(idx)
                    {
                        map.insert(orig_key.to_string(), v);
                    }
                }
                for (entry, answers) in entries.into_iter().zip(per_entry) {
                    entry
                        .reply
                        .send(Ok(DecisionReply {
                            answers,
                            input_tokens,
                        }))
                        .ok();
                }
            }
            Err(error) => {
                let msg = error.to_string();
                let is_cancelled = matches!(error, ModelError::Cancelled);
                let is_closed = matches!(error, ModelError::Closed);
                for entry in entries {
                    let err = if is_cancelled {
                        ModelError::Cancelled
                    } else if is_closed {
                        ModelError::Closed
                    } else {
                        ModelError::Invalid(msg.clone())
                    };
                    entry.reply.send(Err(err)).ok();
                }
            }
        }
    }

    fn record_finished(&self) {
        let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.last_finished = Some(self.inner.clock.now());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use serde_json::json;

    use super::*;

    #[test]
    fn coalesces_concurrent_workers_into_one_call() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen_state = Arc::new(Mutex::new(String::new()));
        let calls_clone = calls.clone();
        let seen_clone = seen_state.clone();
        let batcher = LiveBatcher::with_runner(
            Duration::from_millis(200),
            Duration::ZERO,
            3,
            clock::system(),
            Arc::new(move |req, _| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
                *seen_clone.lock().unwrap() = req.state.clone();
                let mut answers = Map::new();
                for key in req.questions.keys() {
                    answers.insert(key.clone(), json!({"type": "noul", "noul": 0.9}));
                }
                Ok(DecisionReply {
                    answers,
                    input_tokens: 128,
                })
            }),
        );

        // Even when workers report slightly different PassageIds, they still
        // coalesce onto one shared prefill.
        let handles: Vec<_> = [
            (41, "SHORT", "q1"),
            (42, "MEDIUM CONTEXT\nNEW PASSAGE", "aligned"),
            (
                42,
                "RICHEST LIVE MAP CONTEXT WITH LOOPS AND AGENDA",
                "topic",
            ),
        ]
        .into_iter()
        .map(|(id, state, q)| {
            let b = batcher.clone();
            thread::spawn(move || {
                let mut qs = Map::new();
                qs.insert(q.into(), json!({"type": "noul", "instructions": q}));
                let req = DecisionRequest::new(state, qs);
                let passage = PassageId(attune_core::transcript::TurnId(id));
                let reply = b.decide(passage, &req, &Cancel::new()).unwrap();
                assert!(reply.answers.contains_key(q), "missing {q} in {reply:?}");
                assert_eq!(reply.answers.len(), 1);
                assert_eq!(reply.input_tokens, 128);
            })
        })
        .collect();

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *seen_state.lock().unwrap(),
            "RICHEST LIVE MAP CONTEXT WITH LOOPS AND AGENDA"
        );
    }

    #[test]
    fn cadence_floor_paces_consecutive_dispatches() {
        let clock = clock::system();
        let batcher = LiveBatcher::with_runner(
            Duration::ZERO,
            Duration::from_millis(120),
            1,
            clock.clone(),
            Arc::new(|req, _| {
                let mut answers = Map::new();
                for key in req.questions.keys() {
                    answers.insert(key.clone(), json!({"type": "noul", "noul": 0.5}));
                }
                Ok(DecisionReply {
                    answers,
                    input_tokens: 16,
                })
            }),
        );
        let mut qs = Map::new();
        qs.insert("q".into(), json!({"type": "noul", "instructions": "q"}));
        let req = DecisionRequest::new("S", qs);
        let p = PassageId(attune_core::transcript::TurnId(1));

        let t0 = clock.now();
        batcher.decide(p, &req, &Cancel::new()).unwrap();
        batcher.decide(p, &req, &Cancel::new()).unwrap();
        let elapsed = clock.now().saturating_duration_since(t0);
        assert!(
            elapsed >= Duration::from_millis(100),
            "second dispatch must wait out min_interval, elapsed={elapsed:?}"
        );
    }

    #[test]
    fn preserves_incompatible_worker_states_when_coalescing() {
        let seen_states = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let seen_clone = seen_states.clone();
        let batcher = LiveBatcher::with_runner(
            Duration::from_millis(200),
            Duration::ZERO,
            3,
            clock::system(),
            Arc::new(move |req, _| {
                seen_clone
                    .lock()
                    .unwrap()
                    .push((req.state.clone(), req.questions.keys().cloned().collect()));
                let mut answers = Map::new();
                for key in req.questions.keys() {
                    answers.insert(key.clone(), json!({"type": "noul", "noul": 0.9}));
                }
                Ok(DecisionReply {
                    answers,
                    input_tokens: 64,
                })
            }),
        );

        let b1 = batcher.clone();
        let b2 = batcher.clone();
        let b3 = batcher.clone();
        let p = PassageId(attune_core::transcript::TurnId(5));

        let h1 = thread::spawn(move || {
            let mut qs = Map::new();
            qs.insert("topic".into(), json!({"type": "noul", "instructions": "t"}));
            let req = DecisionRequest::new(
                "MEETING: General, held in English.\nRECENT TOPICS:\nT1: Budget\nNEW PASSAGES (most recent last):\n[p5] Speaker 2: Sounds good.",
                qs,
            );
            b1.decide(p, &req, &Cancel::new()).unwrap();
        });
        let h2 = thread::spawn(move || {
            let mut qs = Map::new();
            qs.insert("n0".into(), json!({"type": "noul", "instructions": "name"}));
            let req = DecisionRequest::new(
                "CONVERSATION:\nSpeaker 1: Over to Elena.\nSpeaker 2: Sounds good.",
                qs,
            );
            b2.decide_preserving_state(p, &req, &Cancel::new()).unwrap();
        });
        let h3 = thread::spawn(move || {
            let mut qs = Map::new();
            qs.insert(
                "stance".into(),
                json!({"type": "noul", "instructions": "s"}),
            );
            let req = DecisionRequest::new(
                "CONVERSATION:\nSpeaker 1: Earlier turn.\nSpeaker 1: Over to Elena.\nSpeaker 2: Sounds good.",
                qs,
            );
            b3.decide(p, &req, &Cancel::new()).unwrap();
        });

        h1.join().unwrap();
        h2.join().unwrap();
        h3.join().unwrap();

        let calls = seen_states.lock().unwrap();
        assert_eq!(
            calls.len(),
            3,
            "LiveMapper map state, SpeakerNames preserved state, and Sentiment CONVERSATION state must not overwrite each other: {calls:?}"
        );
        assert!(calls.iter().any(
            |(s, _)| s.contains("Over to Elena.\nSpeaker 2: Sounds good.")
                && !s.contains("Earlier turn.")
        ));
    }
}
