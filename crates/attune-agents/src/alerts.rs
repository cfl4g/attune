//! "Alert me when": a meeting's alert rules (its type's and the person's
//! own, [`MeetingSetup::alert_rules`]) matched against the transcript while
//! it records, on the built-in decision model (`H2O-Lightning-4B`,
//! `POST /v1/systemone`).
//!
//! - **What is matched.** Each passage once it is settled, as the Live Map
//!   takes it: final, with its speaker, and not the newest; at Stop, every
//!   passage. Each is asked about against every rule's condition, and again
//!   when its words change after that; an alert it raised stays.
//! - **A request.** Each new passage is evaluated in one `/v1/systemone`
//!   request with at most two preceding settled passages (within 5 minutes)
//!   as context and the new passage's text inline in each rule's `noul`
//!   question (the condition without an "Alert me when" the person typed
//!   before it). At the rule's [`threshold`] or above, the passage raised
//!   the alert.
//! - **Never in the way.** One thread, `attune-alerts`, alongside the Live
//!   Map's ([`crate::LiveMapper`]); requests are [`Priority::Live`], ahead
//!   of the Live Map's and the outcomes' background work. A failed request
//!   (the model is not downloaded, the server crashed, or a reply leaves a
//!   question unanswered) keeps its passages; they go again once another
//!   passage settles, or at Stop.
//! - **Kept.** The rules the meeting runs with are saved in its package as
//!   it starts (`alerts.json`), and each new alert, naming its rule, is
//!   saved beside them (by stream time) and then published
//!   ([`AlertSnapshot`]), so the saved meeting shows them too, named as
//!   they were raised.

use std::collections::HashMap;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::alerts::{Alert, Level, MeetingAlerts, Rule};
use attune_core::publish::{Publisher, Snapshot};
use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, Passage, PassageId, SpeakerId};
use serde_json::{Map, json};

use crate::batch::LiveBatcher;
use crate::cancel::Cancel;
use crate::catalog::DecisionModel;
use crate::client::{DecisionReply, DecisionRequest};
use crate::error::ModelError;
use crate::follow::Follow;
use crate::meeting::MeetingSetup;
use crate::server::{ModelServer, Priority};

/// How likely a question answered "yes" must be to raise its rule's alert.
/// Normal is 0.75; Fewer and More were chosen on the sales call's answer
/// key (ADR 0007, "Alert rules of the person's own").
pub fn threshold(level: Level) -> f64 {
    match level {
        Level::Fewer => 0.9,
        Level::Normal => 0.75,
        Level::More => 0.5,
    }
}

/// Preceding settled passages shown before the new passage as context...
const PRECEDING_PASSAGES: usize = 2;
/// ...ending at most this long before the new passage ends...
const CONTEXT_SPAN: Duration = Duration::from_secs(300);
/// ...in at most this many bytes.
const CONTEXT_BYTES: usize = 80_000;

/// A meeting's alerts, published when they change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlertSnapshot {
    pub revision: u64,
    /// The meeting watched; `None` before the first one starts.
    pub meeting: Option<MeetingId>,
    /// In the order they were raised.
    pub alerts: Vec<Alert>,
}

impl Snapshot for AlertSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.meeting == other.meeting && self.alerts == other.alerts
    }
}

/// The alerts' thread. Dropping it stops the thread and cancels a request
/// in flight.
pub struct Alerts {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    follow: Arc<Follow>,
    publisher: Publisher<AlertSnapshot>,
    cancel: Cancel,
}

impl Alerts {
    /// Starts the thread, which matches every meeting `session` publishes
    /// against its alert rules on the live decision model, and saves each
    /// meeting's rules and alerts in its package in `store`, when meetings
    /// are saved.
    pub fn spawn(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        store: Option<MeetingStore>,
    ) -> std::io::Result<Alerts> {
        Self::spawn_inner(session, server, None, store)
    }

    /// Starts the alerts worker sharing `batcher` with sibling live workers so
    /// concurrent `/v1/systemone` checks on the same passage share one prefill.
    pub fn spawn_with_batcher(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: LiveBatcher,
        store: Option<MeetingStore>,
    ) -> std::io::Result<Alerts> {
        Self::spawn_inner(session, server, Some(batcher), store)
    }

    fn spawn_inner(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: Option<LiveBatcher>,
        store: Option<MeetingStore>,
    ) -> std::io::Result<Alerts> {
        let shared = Arc::new(Shared {
            follow: Follow::new(session),
            publisher: Publisher::new(),
            cancel: Cancel::new(),
        });
        let worker = Worker {
            shared: Arc::clone(&shared),
            server,
            batcher,
            store,
            meeting: None,
        };
        let worker = thread::Builder::new()
            .name("attune-alerts".into())
            .spawn(move || worker.run())?;
        Ok(Alerts {
            shared,
            worker: Some(worker),
        })
    }

    /// The setup the next meeting to start is watched with, until set
    /// again: its alert rules.
    pub fn set_next(&self, setup: MeetingSetup) {
        self.shared.follow.set_next(setup);
    }

    pub fn publisher(&self) -> &Publisher<AlertSnapshot> {
        &self.shared.publisher
    }
}

impl Drop for Alerts {
    fn drop(&mut self) {
        self.shared.follow.close();
        self.shared.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}

/// A settled passage, as the model is shown it.
#[derive(Clone, Debug)]
pub(crate) struct Known {
    pub(crate) id: PassageId,
    pub(crate) start: StreamTime,
    pub(crate) end: StreamTime,
    pub(crate) speaker: Option<SpeakerId>,
    pub(crate) text: String,
}

/// One meeting being watched.
struct Watch {
    snapshot: AlertSnapshot,
    /// The rules it runs with, none blank.
    rules: Vec<Rule>,
    /// Settled passages, in meeting order.
    known: Vec<Known>,
    /// Passages asked about, or given up on, with their words then: one
    /// whose words changed since is asked about again.
    asked: HashMap<PassageId, String>,
    /// How many passages had settled when a request last failed: the next
    /// goes once more have.
    failed_at: Option<usize>,
    /// The meeting stopped: every passage is settled.
    ended: bool,
    /// Stop's last request is done; nothing more is asked.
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
    /// Whether a pending passage can be sent immediately without waiting for
    /// another session publication.
    fn has_work(&self) -> bool {
        let Some(watch) = &self.meeting else {
            return false;
        };
        !watch.finished
            && watch.pending().next().is_some()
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
                // A continued meeting's saved passages were asked about
                // before; its alerts stay.
                let alerts = match (&self.store, session.meeting) {
                    (Some(store), Some(id)) if !started.earlier.is_empty() => {
                        store::read_alerts(&store.folder(id)).alerts
                    }
                    _ => Vec::new(),
                };
                let rules: Vec<Rule> = started
                    .setup
                    .alert_rules
                    .iter()
                    .filter(|rule| !rule.is_blank())
                    .cloned()
                    .collect();
                // The meeting keeps the rules it runs with, alerts or none.
                if !rules.is_empty() {
                    self.save(session.meeting, &rules, &alerts);
                }
                self.meeting = Some(Watch {
                    snapshot: AlertSnapshot {
                        revision: 0,
                        meeting: session.meeting,
                        alerts,
                    },
                    rules,
                    known: Vec::new(),
                    asked: started.earlier.iter().map(|p| (p.id, p.text())).collect(),
                    failed_at: None,
                    ended: false,
                    finished: false,
                });
            }
            let Some(watch) = &mut self.meeting else {
                continue;
            };
            if watch.finished {
                continue;
            }
            watch.ingest(&session);
            self.shared.publisher.publish(watch.snapshot.clone());
            if watch.ended {
                while self
                    .meeting
                    .as_ref()
                    .is_some_and(|w| w.pending().next().is_some())
                {
                    if !self.ask() {
                        break;
                    }
                }
                if let Some(watch) = &mut self.meeting {
                    watch.finished = true;
                }
            } else if self.has_work() {
                self.ask();
            }
        }
    }

    /// One `/v1/systemone` request about the next passage not yet asked about.
    /// Returns `true` when the request succeeded, `false` when nothing was
    /// asked or it failed.
    fn ask(&mut self) -> bool {
        let Some(watch) = &mut self.meeting else {
            return false;
        };
        let Some((request, passage, rules)) = watch.request() else {
            return false;
        };
        let decided = match (&self.batcher, watch.ended) {
            (Some(batcher), false) => batcher.decide(passage.id, &request, &self.shared.cancel),
            _ => self.server.decide(
                DecisionModel::H2OLightning4B,
                Priority::Live,
                &request,
                &self.shared.cancel,
            ),
        };
        let result = decided.and_then(|reply| {
            let ids: Vec<String> = (1..=rules.len()).map(|n| format!("q{n}")).collect();
            probabilities(&reply, &ids)
        });
        match result {
            Ok(probabilities) => {
                watch.failed_at = None;
                watch.asked.insert(passage.id, passage.text.clone());
                let mut raised = false;
                for (index, rule) in rules.iter().enumerate() {
                    let probability = probabilities[index];
                    let alert = Alert::of(rule, passage.start);
                    if probability >= threshold(rule.level)
                        && !watch.snapshot.alerts.contains(&alert)
                    {
                        watch.snapshot.alerts.push(alert);
                        raised = true;
                    }
                }
                if raised {
                    // Saved before it is published: whoever sees the new
                    // alert can read it in the package.
                    let (meeting, rules) = (watch.snapshot.meeting, watch.rules.clone());
                    let snapshot = watch.snapshot.clone();
                    self.save(meeting, &rules, &snapshot.alerts);
                    self.shared.publisher.publish(snapshot);
                }
                true
            }
            Err(ModelError::Cancelled | ModelError::Closed) => false,
            Err(error) => {
                eprintln!("attune-alerts: {error}");
                watch.failed_at = Some(watch.known.len());
                false
            }
        }
    }

    /// Saves `meeting`'s rules and alerts in its package, when meetings are
    /// saved.
    fn save(&self, meeting: Option<MeetingId>, rules: &[Rule], alerts: &[Alert]) {
        let (Some(store), Some(id)) = (&self.store, meeting) else {
            return;
        };
        let kept = MeetingAlerts {
            rules: rules.to_vec(),
            alerts: alerts.to_vec(),
        };
        if let Err(error) = store.save_alerts(id, &kept) {
            eprintln!("attune-alerts: the alerts were not saved: {error}");
        }
    }
}

impl Watch {
    /// Takes the settled passages of `session` (the Live Map's rule:
    /// every passage but the newest once final and with its speaker; every
    /// passage once the meeting stopped).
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
            .filter(|(index, p)| {
                self.ended || (index + 1 < count && !p.is_draft() && p.speaker.is_some())
            })
            .map(|(_, p)| known(p))
            .collect();
    }

    /// Settled passages not yet asked about as they read now, when there
    /// is anything to ask.
    fn pending(&self) -> impl Iterator<Item = &Known> {
        let any = !self.rules.is_empty();
        self.known.iter().filter(move |k| any && !self.was_asked(k))
    }

    /// Whether `passage` was asked about, or given up on, with the words it
    /// has now.
    fn was_asked(&self, passage: &Known) -> bool {
        passage.text.split_whitespace().count() < 3
            || self.asked.get(&passage.id) == Some(&passage.text)
    }

    /// The `/v1/systemone` request about the next passage not yet asked about,
    /// with at most [`PRECEDING_PASSAGES`] preceding lines as context and the
    /// passage's text inline in each rule's question (`q1`, `q2`, ...).
    /// `None` when nothing is left to ask.
    fn request(&self) -> Option<(DecisionRequest, Known, Vec<Rule>)> {
        if self.rules.is_empty() {
            return None;
        }
        let index = self.known.iter().position(|k| !self.was_asked(k))?;
        let target = self.known[index].clone();
        let before = preceding(&self.known[..index], &target);
        Some((
            build_request(&before, &target, &self.rules),
            target,
            self.rules.clone(),
        ))
    }
}

pub(crate) fn build_request(before: &[&Known], target: &Known, rules: &[Rule]) -> DecisionRequest {
    let target_line = format!("{}: {}", label(target.speaker), target.text);
    let state = if before.is_empty() {
        format!("NEW PASSAGE:\n{target_line}")
    } else {
        let lines: Vec<String> = before
            .iter()
            .map(|k| format!("{}: {}", label(k.speaker), k.text))
            .collect();
        format!(
            "PRECEDING CONTEXT (already heard, for reference only):\n{}\n\nNEW PASSAGE:\n{target_line}",
            lines.join("\n")
        )
    };
    let mut asked = Map::new();
    for (n, rule) in rules.iter().enumerate() {
        asked.insert(
            format!("q{}", n + 1),
            json!({
                "type": "noul",
                "instructions": format!(
                    "Does this new passage — \"{target_line}\" — meet this condition: {}? Judge only this new passage, not the preceding context.",
                    condition(&rule.when)
                ),
            }),
        );
    }
    DecisionRequest::new(state, asked)
}

fn known(passage: &Passage) -> Known {
    Known {
        id: passage.id,
        start: passage.start,
        end: passage.end,
        speaker: passage.speaker,
        text: passage.text(),
    }
}

/// Up to [`PRECEDING_PASSAGES`] passages immediately before `target`, within
/// [`CONTEXT_SPAN`] and leaving room in [`CONTEXT_BYTES`].
pub(crate) fn preceding<'a>(before: &'a [Known], target: &Known) -> Vec<&'a Known> {
    let mut shown: Vec<&Known> = before
        .iter()
        .rev()
        .take(PRECEDING_PASSAGES)
        .filter(|k| target.end.since(k.end) <= CONTEXT_SPAN)
        .collect();
    shown.reverse();
    let budget = CONTEXT_BYTES.saturating_sub(target.text.len() + 64);
    let bytes = |shown: &[&Known]| -> usize { shown.iter().map(|k| k.text.len() + 24).sum() };
    while !shown.is_empty() && bytes(&shown) > budget {
        shown.remove(0);
    }
    shown
}

/// How a line names its speaker: as the window does.
fn label(speaker: Option<SpeakerId>) -> String {
    speaker.map_or_else(|| "Unknown".to_string(), |s| s.to_string())
}

/// P(yes) for each `noul` question in `ids`, in order.
fn probabilities(reply: &DecisionReply, ids: &[String]) -> Result<Vec<f64>, ModelError> {
    ids.iter()
        .map(|id| {
            reply
                .answers
                .get(id)
                .and_then(|a| a["noul"].as_f64())
                .ok_or_else(|| {
                    ModelError::Invalid("the alerts reply left a question unanswered".into())
                })
        })
        .collect()
}

/// The condition a rule's words ask about: `when` without a leading "alert
/// me" and the "when" after it ("whenever", "if", or "when" one letter
/// off, as in "alert me whe ..."), and the dots or colon that follow.
pub(crate) fn condition(when: &str) -> &str {
    let when = when.trim();
    let Some(rest) = when
        .get(.."alert me".len())
        .filter(|lead| lead.eq_ignore_ascii_case("alert me"))
        .map(|_| &when["alert me".len()..])
    else {
        return when;
    };
    // "alert me" as words, not "alert meetings ...".
    if rest.starts_with(char::is_alphanumeric) {
        return when;
    }
    let rest = rest.trim_start();
    let word = rest
        .find(|c: char| !c.is_alphabetic())
        .map_or(rest, |end| &rest[..end]);
    let rest = if is_when(&word.to_lowercase()) {
        &rest[word.len()..]
    } else {
        rest
    };
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || ".…:,;-–—".contains(c));
    if rest.is_empty() { when } else { rest }
}

/// Whether `word` (lowercase) is the "when" of "alert me when": "whenever",
/// "if", or "when" with at most one letter added, dropped or changed.
fn is_when(word: &str) -> bool {
    const WHEN: &str = "when";
    if matches!(word, "whenever" | "if") {
        return true;
    }
    let (a, b): (Vec<char>, Vec<char>) = (word.chars().collect(), WHEN.chars().collect());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if long.len() - short.len() > 1 || short.is_empty() {
        return false;
    }
    let same_start = short.iter().zip(&long).take_while(|(x, y)| x == y).count();
    if short.len() == long.len() {
        // At most one letter changed.
        short[same_start..]
            .iter()
            .zip(&long[same_start..])
            .filter(|(x, y)| x != y)
            .count()
            <= 1
    } else {
        // One letter added or dropped: the rest lines up after it.
        short[same_start..] == long[same_start + 1..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probabilities_read_noul_scores_and_refuse_a_missing_one() {
        let mut answers = Map::new();
        answers.insert("q1".into(), json!({"noul": 0.88}));
        answers.insert("q2".into(), json!({"noul": 0.12}));
        let reply = DecisionReply {
            answers,
            input_tokens: 90,
        };
        let ids = ["q1".to_string(), "q2".to_string()];
        assert_eq!(probabilities(&reply, &ids).unwrap(), [0.88, 0.12]);
        let missing = ["q3".to_string()];
        assert!(matches!(
            probabilities(&reply, &missing),
            Err(ModelError::Invalid(_))
        ));
    }

    #[test]
    fn condition_drops_an_alert_me_when_and_keeps_anything_else() {
        let asked = [
            ("alert me whe someone mentions X", "someone mentions X"),
            ("Alert me when… a price comes up", "a price comes up"),
            ("ALERT ME WHENEVER: a date is set", "a date is set"),
            ("alert me if the CFO is named", "the CFO is named"),
            ("Alert me wen someone objects", "someone objects"),
            ("alert me someone objects", "someone objects"),
            // Not the lead-in, or nothing after it: as written.
            ("someone mentions X", "someone mentions X"),
            ("alert meetings run long", "alert meetings run long"),
            ("Alerting comes up", "Alerting comes up"),
            ("alert me when", "alert me when"),
            (
                "  the prospect asks about price ",
                "the prospect asks about price",
            ),
        ];
        for (when, condition_asked) in asked {
            assert_eq!(condition(when), condition_asked, "{when:?}");
        }
    }
}
