//! Labs: recall relevant excerpts from past saved meetings and local context
//! folders during a live meeting, using a 2-stage retrieve-then-verify pipeline:
//!
//! 1. Fast local retrieval on CPU narrows saved meetings and Markdown/text
//!    docs to the top [`VERIFY_CANDIDATES`] excerpts. Passages with no local
//!    candidates make zero model calls.
//! 2. One batched `/v1/systemone` request on `H2O-Lightning-4B` verifies those
//!    candidates in parallel and publishes only the top match scoring at or
//!    above [`RECALL_THRESHOLD`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::outcomes::{Progress, SectionBody};
use attune_core::publish::{Publisher, Snapshot};
use attune_core::session::{self, Phase, SessionSnapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, PassageId};
use serde_json::{Map, json};

use crate::batch::LiveBatcher;
use crate::cancel::Cancel;
use crate::catalog::DecisionModel;
use crate::client::{DecisionReply, DecisionRequest};
use crate::error::ModelError;
use crate::follow::Follow;
use crate::server::{ModelServer, Priority};

/// Minimum P(yes) for a retrieved candidate excerpt to be shown.
pub const RECALL_THRESHOLD: f64 = 0.75;
/// Top local candidates verified in one batched `/v1/systemone` call.
pub const VERIFY_CANDIDATES: usize = 5;
/// Maximum number of recalled cards kept per live meeting.
const MAX_ITEMS: usize = 8;
/// Caps on scanning a user-configured local context folder.
const MAX_FOLDER_FILES: usize = 200;
const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Where a recalled excerpt came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecallSource {
    Meeting(MeetingId),
    File(PathBuf),
}

/// One recalled excerpt from a past meeting or local context document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallItem {
    pub at: StreamTime,
    pub question: String,
    pub excerpt: String,
    pub source: RecallSource,
    pub source_title: String,
}

/// Published recalled past-meeting items for the active meeting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecallSnapshot {
    pub revision: u64,
    pub meeting: Option<MeetingId>,
    pub items: Vec<RecallItem>,
}

impl Snapshot for RecallSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.meeting == other.meeting && self.items == other.items
    }
}

/// The recall worker thread. Dropping it stops the thread and cancels any
/// in-flight request.
pub struct Recall {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    follow: Arc<Follow>,
    publisher: Publisher<RecallSnapshot>,
    cancel: Cancel,
    enabled: Arc<AtomicBool>,
    context_folders: Arc<Mutex<Vec<PathBuf>>>,
}

impl Recall {
    pub fn spawn(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        store: Option<MeetingStore>,
        enabled: Arc<AtomicBool>,
        context_folders: Arc<Mutex<Vec<PathBuf>>>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(session, server, None, store, enabled, context_folders)
    }

    pub fn spawn_with_batcher(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: LiveBatcher,
        store: Option<MeetingStore>,
        enabled: Arc<AtomicBool>,
        context_folders: Arc<Mutex<Vec<PathBuf>>>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(
            session,
            server,
            Some(batcher),
            store,
            enabled,
            context_folders,
        )
    }

    fn spawn_inner(
        session: &session::Publisher,
        server: Arc<ModelServer>,
        batcher: Option<LiveBatcher>,
        store: Option<MeetingStore>,
        enabled: Arc<AtomicBool>,
        context_folders: Arc<Mutex<Vec<PathBuf>>>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            follow: Follow::new(session),
            publisher: Publisher::new(),
            cancel: Cancel::new(),
            enabled,
            context_folders,
        });
        let worker = Worker {
            shared: Arc::clone(&shared),
            server,
            batcher,
            store,
            meeting: None,
        };
        let worker = thread::Builder::new()
            .name("attune-recall".into())
            .spawn(move || worker.run())?;
        Ok(Recall {
            shared,
            worker: Some(worker),
        })
    }

    pub fn publisher(&self) -> &Publisher<RecallSnapshot> {
        &self.shared.publisher
    }
}

impl Drop for Recall {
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
    text: String,
}

struct Watch {
    snapshot: RecallSnapshot,
    project: Option<String>,
    known: Vec<Known>,
    asked: HashMap<PassageId, String>,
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
        let has_folders = !self
            .shared
            .context_folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if !self.enabled() || (self.store.is_none() && !has_folders) {
            return false;
        }
        let Some(watch) = &self.meeting else {
            return false;
        };
        !watch.finished
            && watch.snapshot.items.len() < MAX_ITEMS
            && watch.next_unasked().is_some()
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
                let project = match (&self.store, session.meeting) {
                    (Some(store), Some(id)) => store
                        .read(id)
                        .ok()
                        .flatten()
                        .and_then(|doc| doc.project.map(|p| p.to_string())),
                    _ => None,
                };
                self.meeting = Some(Watch {
                    snapshot: RecallSnapshot {
                        revision: 0,
                        meeting: session.meeting,
                        items: Vec::new(),
                    },
                    project,
                    known: Vec::new(),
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
                continue;
            }
            self.shared.publisher.publish(watch.snapshot.clone());
            if watch.ended {
                watch.finished = true;
            } else if self.has_work() {
                self.ask();
            }
        }
    }

    fn ask(&mut self) -> bool {
        let store = self.store.clone();
        let folders = self
            .shared
            .context_folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if store.is_none() && folders.is_empty() {
            return false;
        }
        let Some(watch) = &mut self.meeting else {
            return false;
        };
        let Some(passage) = watch.next_unasked().cloned() else {
            return false;
        };
        if passage.text.split_whitespace().count() < 4 {
            watch.asked.insert(passage.id, passage.text);
            return true;
        }
        // Stage 1: fast local retrieval on CPU (< 2 ms). No hits => zero LLM calls.
        let candidates: Vec<RecallItem> = retrieve_candidates(
            store.as_ref(),
            &folders,
            watch.snapshot.meeting,
            watch.project.as_deref(),
            &passage.text,
            passage.start,
            VERIFY_CANDIDATES,
        )
        .into_iter()
        .filter(|c| {
            !watch
                .snapshot
                .items
                .iter()
                .any(|i| i.source == c.source && i.excerpt == c.excerpt)
        })
        .collect();
        if candidates.is_empty() {
            watch.asked.insert(passage.id, passage.text);
            return true;
        }

        // Stage 2: one batched `/v1/systemone` call verifies only the top candidates.
        let request = build_verify_request(&passage.text, &candidates);
        let reply = match &self.batcher {
            Some(batcher) => batcher.decide(passage.id, &request, &self.shared.cancel),
            None => self.server.decide(
                DecisionModel::H2OLightning4B,
                Priority::Live,
                &request,
                &self.shared.cancel,
            ),
        };
        let result = reply.and_then(|reply| pick_verified_candidate(&reply, &candidates));
        match result {
            Ok(verified) => {
                watch.failed_at = None;
                watch.asked.insert(passage.id, passage.text.clone());
                if let Some(hit) = verified {
                    watch.snapshot.items.push(hit);
                    self.shared.publisher.publish(watch.snapshot.clone());
                }
                true
            }
            Err(ModelError::Cancelled | ModelError::Closed) => false,
            Err(error) => {
                eprintln!("attune-recall: {error}");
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
                let text = p.text();
                (settled && !text.trim().is_empty()).then_some(Known {
                    id: p.id,
                    start: p.start,
                    text,
                })
            })
            .collect();
    }

    fn next_unasked(&self) -> Option<&Known> {
        self.known
            .iter()
            .find(|k| self.asked.get(&k.id).map(String::as_str) != Some(k.text.as_str()))
    }
}

pub(crate) fn build_verify_request(
    passage_text: &str,
    candidates: &[RecallItem],
) -> DecisionRequest {
    let mut asked = Map::new();
    for (i, candidate) in candidates.iter().enumerate() {
        asked.insert(
            format!("c{i}"),
            json!({
                "type": "noul",
                "instructions": format!(
                    "Does this excerpt from \"{}\" — \"{}\" — directly answer a question or provide relevant procedure or decision context for the live passage?",
                    candidate.source_title, candidate.excerpt
                ),
            }),
        );
    }
    DecisionRequest::new(format!("LIVE PASSAGE:\n{passage_text}"), asked)
}

/// Picks the highest-scoring verified candidate at or above [`RECALL_THRESHOLD`].
pub fn pick_verified_candidate(
    reply: &DecisionReply,
    candidates: &[RecallItem],
) -> Result<Option<RecallItem>, ModelError> {
    let mut best: Option<(usize, f64)> = None;
    for i in 0..candidates.len() {
        let key = format!("c{i}");
        let p = reply
            .answers
            .get(&key)
            .and_then(|a| a["noul"].as_f64())
            .ok_or_else(|| ModelError::Invalid(format!("decision reply omitted '{key}'")))?;
        if p >= RECALL_THRESHOLD && best.is_none_or(|(_, best_p)| p > best_p) {
            best = Some((i, p));
        }
    }
    Ok(best.map(|(i, _)| candidates[i].clone()))
}

/// Searches saved meetings in `store` and optional local Markdown/text docs in
/// `context_folders`, returning up to `limit` top-ranked candidates.
pub fn retrieve_candidates(
    store: Option<&MeetingStore>,
    context_folders: &[PathBuf],
    exclude: Option<MeetingId>,
    project: Option<&str>,
    query: &str,
    at: StreamTime,
    limit: usize,
) -> Vec<RecallItem> {
    let terms = keywords(query);
    if terms.len() < 2 || limit == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(usize, RecallItem)> = Vec::new();
    if let Some(store) = store
        && let Ok(entries) = std::fs::read_dir(store.root())
    {
        for entry in entries.flatten() {
            let folder = entry.path();
            if !folder.is_dir() {
                continue;
            }
            let Ok(Some(doc)) = store::read_document(&folder) else {
                continue;
            };
            let id = doc.id;
            if Some(id) == exclude {
                continue;
            }
            let title = if doc.title.trim().is_empty() {
                "Untitled meeting".to_string()
            } else {
                doc.title.trim().to_string()
            };
            let doc_project = doc.project.map(|p| p.to_string());
            let project_boost =
                usize::from(project.is_some() && doc_project.as_deref() == project) + 1;

            let mut candidates: Vec<String> = Vec::new();
            if let Some(outcomes) = store::read_outcomes(&folder) {
                if let Some(summary) = outcomes.summaries.last() {
                    for section in &summary.sections {
                        if let SectionBody::Written(body) = &section.body {
                            for line in body.lines() {
                                let line = line.trim();
                                if !line.is_empty() {
                                    candidates.push(line.to_string());
                                }
                            }
                        }
                    }
                }
                if let Progress::Written(written) = outcomes.progress {
                    for outcome in written.outcomes {
                        if !outcome.removed && !outcome.title.trim().is_empty() {
                            candidates.push(outcome.title);
                        }
                    }
                }
            }
            for turn in &doc.transcript().turns {
                let text: String = turn
                    .words
                    .iter()
                    .map(|w| w.word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text.trim().is_empty() {
                    candidates.push(text);
                }
            }

            let mut best_in_meeting: Option<(usize, String)> = None;
            for candidate in candidates {
                let hits = overlap(&terms, &candidate);
                if hits < 2 {
                    continue;
                }
                let score = hits * project_boost;
                if best_in_meeting
                    .as_ref()
                    .is_none_or(|(best_score, _)| score > *best_score)
                {
                    best_in_meeting = Some((score, candidate));
                }
            }
            if let Some((score, candidate)) = best_in_meeting {
                scored.push((
                    score,
                    RecallItem {
                        at,
                        question: excerpt(query, 120),
                        excerpt: excerpt(&candidate, 180),
                        source: RecallSource::Meeting(id),
                        source_title: title,
                    },
                ));
            }
        }
    }
    let mut files = Vec::new();
    for dir in context_folders {
        if let Ok(root_canon) = std::fs::canonicalize(dir) {
            collect_docs(&root_canon, dir, 0, &mut files);
        }
    }
    for file in files {
        let Some(content) = read_bounded_utf8(&file, MAX_FILE_BYTES) else {
            continue;
        };
        let title = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Document")
            .to_string();
        let mut best_in_file: Option<(usize, String)> = None;
        for paragraph in content.split("\n\n") {
            let paragraph = paragraph.trim();
            if paragraph.is_empty() {
                continue;
            }
            let hits = overlap(&terms, paragraph);
            if hits < 2 {
                continue;
            }
            if best_in_file
                .as_ref()
                .is_none_or(|(best_score, _)| hits > *best_score)
            {
                best_in_file = Some((hits, paragraph.to_string()));
            }
        }
        if let Some((score, paragraph)) = best_in_file {
            scored.push((
                score,
                RecallItem {
                    at,
                    question: excerpt(query, 120),
                    excerpt: excerpt(&paragraph, 180),
                    source: RecallSource::File(file),
                    source_title: title,
                },
            ));
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.truncate(limit);
    scored.into_iter().map(|(_, item)| item).collect()
}

/// Convenience returning the single highest-scoring candidate.
pub fn search_sources(
    store: Option<&MeetingStore>,
    context_folders: &[PathBuf],
    exclude: Option<MeetingId>,
    project: Option<&str>,
    query: &str,
    at: StreamTime,
) -> Option<RecallItem> {
    retrieve_candidates(store, context_folders, exclude, project, query, at, 1)
        .into_iter()
        .next()
}

const MAX_FOLDER_DEPTH: usize = 16;

/// Recursively collects readable Markdown/text documents up to [`MAX_FOLDER_FILES`],
/// skipping symbolic links and confining resolved files to `root_canon`.
fn collect_docs(root_canon: &Path, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= MAX_FOLDER_FILES || depth > MAX_FOLDER_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_FOLDER_FILES {
            return;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        if ft.is_dir() {
            collect_docs(root_canon, &path, depth + 1, out);
        } else if ft.is_file()
            && is_text_doc(&path)
            && let Ok(canon) = std::fs::canonicalize(&path)
            && canon.starts_with(root_canon)
        {
            out.push(path);
        }
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn is_text_doc(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "txt" | "rst" | "org"
            )
        })
}

const STOP_WORDS: &[&str] = &[
    "about",
    "after",
    "again",
    "agree",
    "agreed",
    "before",
    "being",
    "could",
    "decide",
    "decided",
    "didn",
    "does",
    "earlier",
    "from",
    "have",
    "into",
    "just",
    "last",
    "meeting",
    "more",
    "other",
    "past",
    "previous",
    "previously",
    "said",
    "should",
    "some",
    "that",
    "their",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "time",
    "very",
    "wait",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "with",
    "would",
    "your",
];

fn keywords(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() >= 3 && !STOP_WORDS.contains(&w.as_str()))
        .collect()
}

fn overlap(terms: &HashSet<String>, candidate: &str) -> usize {
    let words: HashSet<String> = candidate
        .split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() >= 3)
        .collect();
    terms.intersection(&words).count()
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
    use attune_core::date::Timestamp;
    use attune_core::language::Language;
    use attune_core::ledger::LedgerState;
    use attune_core::transcript::{LedgerWord, Stability, Turn, TurnId, Word};

    #[test]
    fn search_store_finds_relevant_past_meeting_and_prefers_same_project() {
        let dir = std::env::temp_dir().join(format!("attune-recall-test-{}", MeetingId::new().0));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let store = MeetingStore::new(&dir);
        let project_id = MeetingId::new().0;

        let make_state = |sentence: &str| {
            let words: Vec<LedgerWord> = sentence
                .split_whitespace()
                .enumerate()
                .map(|(i, w)| LedgerWord {
                    word: Word {
                        text: w.to_string(),
                        start: StreamTime::from_secs_f64(i as f64),
                        end: StreamTime::from_secs_f64(i as f64 + 0.5),
                        confidence: 1.0,
                    },
                    stability: Stability::Final,
                })
                .collect();
            LedgerState {
                turns: vec![Turn {
                    id: TurnId(1),
                    speaker: None,
                    words,
                }],
                segments: Vec::new(),
                remaps: Vec::new(),
            }
        };

        let now = Timestamp::from_unix(1_700_000_000);
        let other = MeetingId::new();
        let claim = store.create(other, now, Language::English).unwrap();
        let mut doc = store.read(other).unwrap().unwrap();
        doc.title = "Other sync".into();
        doc.set_transcript(&make_state("pricing tier"));
        claim.save(&mut doc, now).unwrap();
        drop(claim);

        let later = Timestamp::from_unix(1_700_001_000);
        let same = MeetingId::new();
        let claim = store.create(same, later, Language::English).unwrap();
        let mut doc = store.read(same).unwrap().unwrap();
        doc.title = "Q3 Pricing Review".into();
        doc.project = Some(project_id);
        doc.set_transcript(&make_state(
            "We locked the enterprise pricing tier at ninety dollars.",
        ));
        claim.save(&mut doc, later).unwrap();
        drop(claim);

        let current = MeetingId::new();
        let hit = search_sources(
            Some(&store),
            &[],
            Some(current),
            Some(&project_id.to_string()),
            "What did we decide on the enterprise pricing tier?",
            StreamTime::from_secs_f64(12.0),
        )
        .expect("should recall the project's pricing meeting");

        assert_eq!(hit.source, RecallSource::Meeting(same));
        assert_eq!(hit.source_title, "Q3 Pricing Review");
        assert!(hit.excerpt.contains("ninety dollars"));

        // Also searches multiple local Markdown/text folders when configured.
        let docs_a = dir.join("docs-a");
        let docs_b = dir.join("docs-b");
        std::fs::create_dir_all(&docs_a).unwrap();
        std::fs::create_dir_all(&docs_b).unwrap();
        let spec = docs_b.join("architecture.md");
        std::fs::write(
            &spec,
            "Overview paragraph.\n\nThe retention window for audit logs is ninety days in Europe.\n",
        )
        .unwrap();
        let doc_hit = search_sources(
            None,
            &[docs_a, docs_b],
            None,
            None,
            "What is the retention window for audit logs?",
            StreamTime::from_secs_f64(25.0),
        )
        .expect("should recall from local context folders");
        assert_eq!(doc_hit.source, RecallSource::File(spec));
        assert_eq!(doc_hit.source_title, "architecture.md");
        assert!(doc_hit.excerpt.contains("ninety days"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn retrieve_candidates_ignores_symlinked_context_directories() {
        let root = std::env::temp_dir().join(format!("attune-recall-sym-{}", std::process::id()));
        let ctx = root.join("ctx");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ctx).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("secret.md"),
            "Quarterly acquisition roadmap budget forecast confidential\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, ctx.join("ext")).unwrap();

        let items = retrieve_candidates(
            None,
            &[ctx],
            None,
            None,
            "acquisition roadmap budget forecast",
            StreamTime::ZERO,
            5,
        );
        assert!(
            items.is_empty(),
            "must not follow symlinks outside context folder"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn pick_verified_candidate_selects_highest_above_threshold_and_filters_false_positives() {
        let candidates = vec![
            RecallItem {
                at: StreamTime::ZERO,
                question: "discount".into(),
                excerpt: "Unrelated keyword match".into(),
                source: RecallSource::Meeting(MeetingId::new()),
                source_title: "Noise".into(),
            },
            RecallItem {
                at: StreamTime::ZERO,
                question: "discount".into(),
                excerpt: "Escalate discounts above 15% to Finance.".into(),
                source: RecallSource::File(PathBuf::from("sales-playbook.md")),
                source_title: "sales-playbook.md".into(),
            },
        ];
        let verified = DecisionReply {
            answers: Map::from_iter([
                ("c0".into(), json!({ "noul": 0.22 })),
                ("c1".into(), json!({ "noul": 0.91 })),
            ]),
            input_tokens: 0,
        };
        let picked = pick_verified_candidate(&verified, &candidates)
            .unwrap()
            .expect("should pick verified playbook hit");
        assert_eq!(picked.source_title, "sales-playbook.md");

        let rejected = DecisionReply {
            answers: Map::from_iter([
                ("c0".into(), json!({ "noul": 0.30 })),
                ("c1".into(), json!({ "noul": 0.45 })),
            ]),
            input_tokens: 0,
        };
        assert_eq!(
            pick_verified_candidate(&rejected, &candidates).unwrap(),
            None
        );
    }
}
