//! Labs: multi-turn local Q&A ("Ask this meeting" / "Ask project") over saved
//! meetings and optional local context folders.
//!
//! Retrieves top matching passages, outcomes, notes, and local docs on CPU,
//! then streams a grounded answer with clickable `[N]` citations from the
//! built-in local chat model (`Gemma 4 E4B`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use attune_core::outcomes::{Progress, SectionBody};
use attune_core::publish::{Publisher, Snapshot};
use attune_core::store::{self, MeetingStore};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, PassageId};

use crate::cancel::Cancel;
use crate::catalog::BuiltInModel;
use crate::client::ChatRequest;
use crate::error::ModelError;
use crate::server::{ModelServer, Priority};

/// Maximum retrieved source excerpts included in one Q&A prompt.
const MAX_SOURCES: usize = 14;
/// Maximum prior Q&A turns included as multi-turn conversation history.
const MAX_HISTORY_TURNS: usize = 4;
/// Maximum tokens generated per answer.
const MAX_ANSWER_TOKENS: u32 = 1536;
/// Caps on scanning user-configured local context folders.
const MAX_FOLDER_FILES: usize = 150;
const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Which meetings an Ask thread searches.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AskScope {
    Meeting(MeetingId),
    /// Project UUID string (`project.id.to_string()`).
    Project(String),
    All,
}

/// One grounded source cited by an answer (`[index]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskCitation {
    pub index: usize,
    pub meeting: Option<MeetingId>,
    pub source_title: String,
    pub passage: Option<PassageId>,
    pub at: Option<StreamTime>,
    pub speaker: Option<String>,
    pub excerpt: String,
}

/// One question-and-answer turn in a multi-turn Ask thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskTurn {
    pub question: String,
    pub answer: String,
    pub citations: Vec<AskCitation>,
    pub streaming: bool,
    pub error: Option<String>,
}

/// Published state of the active Ask Q&A thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AskSnapshot {
    pub revision: u64,
    pub scope: Option<AskScope>,
    pub turns: Vec<AskTurn>,
    pub busy: bool,
}

impl Snapshot for AskSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    fn same_content(&self, other: &Self) -> bool {
        self.scope == other.scope && self.turns == other.turns && self.busy == other.busy
    }
}

enum Command {
    Ask { scope: AskScope, question: String },
    Clear { scope: Option<AskScope> },
    Shutdown,
}

/// Background worker running multi-turn local Q&A on `Gemma 4 E4B`.
pub struct Ask {
    tx: Sender<Command>,
    publisher: Arc<Publisher<AskSnapshot>>,
    cancel: Arc<Mutex<Cancel>>,
    worker: Option<JoinHandle<()>>,
}

impl Ask {
    pub fn spawn(
        server: Arc<ModelServer>,
        store: Option<MeetingStore>,
        context_folders: Arc<Mutex<Vec<PathBuf>>>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let publisher = Arc::new(Publisher::new());
        let cancel = Arc::new(Mutex::new(Cancel::new()));
        let worker_pub = Arc::clone(&publisher);
        let worker_cancel = Arc::clone(&cancel);
        let handle = thread::Builder::new()
            .name("attune-ask".into())
            .spawn(move || {
                Worker {
                    rx,
                    server,
                    store,
                    context_folders,
                    publisher: worker_pub,
                    cancel: worker_cancel,
                    state: AskSnapshot::default(),
                }
                .run();
            })?;
        Ok(Ask {
            tx,
            publisher,
            cancel,
            worker: Some(handle),
        })
    }

    pub fn publisher(&self) -> &Publisher<AskSnapshot> {
        &self.publisher
    }

    /// Submits a question in `scope`, cancelling any in-flight answer.
    pub fn ask(&self, scope: AskScope, question: String) {
        let trimmed = question.trim();
        if trimmed.is_empty() {
            return;
        }
        self.cancel_in_flight();
        self.tx
            .send(Command::Ask {
                scope,
                question: trimmed.to_string(),
            })
            .ok();
    }

    /// Clears the current conversation thread (optionally switching scope).
    pub fn clear(&self, scope: Option<AskScope>) {
        self.cancel_in_flight();
        self.tx.send(Command::Clear { scope }).ok();
    }

    fn cancel_in_flight(&self) {
        if let Ok(mut guard) = self.cancel.lock() {
            guard.cancel();
            *guard = Cancel::new();
        }
    }
}

impl Drop for Ask {
    fn drop(&mut self) {
        self.cancel_in_flight();
        self.tx.send(Command::Shutdown).ok();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}

struct Worker {
    rx: Receiver<Command>,
    server: Arc<ModelServer>,
    store: Option<MeetingStore>,
    context_folders: Arc<Mutex<Vec<PathBuf>>>,
    publisher: Arc<Publisher<AskSnapshot>>,
    cancel: Arc<Mutex<Cancel>>,
    state: AskSnapshot,
}

impl Worker {
    fn run(mut self) {
        while let Ok(cmd) = self.rx.recv() {
            match cmd {
                Command::Shutdown => return,
                Command::Clear { scope } => {
                    self.state.scope = scope;
                    self.state.turns.clear();
                    self.state.busy = false;
                    self.publish();
                }
                Command::Ask { scope, question } => {
                    self.handle_ask(scope, question);
                }
            }
        }
    }

    fn handle_ask(&mut self, scope: AskScope, question: String) {
        if self.state.scope.as_ref() != Some(&scope) {
            self.state.scope = Some(scope.clone());
            self.state.turns.clear();
        }
        let folders = self
            .context_folders
            .lock()
            .map(|f| f.clone())
            .unwrap_or_default();
        let history: Vec<(String, String)> = self
            .state
            .turns
            .iter()
            .filter(|t| t.error.is_none() && !t.answer.trim().is_empty())
            .rev()
            .take(MAX_HISTORY_TURNS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|t| (t.question.clone(), t.answer.clone()))
            .collect();
        let retrieval_query = match history.last() {
            Some((prev_q, prev_a)) => format!("{question} {prev_q} {prev_a}"),
            None => question.clone(),
        };
        let sources = retrieve_sources(self.store.as_ref(), &folders, &scope, &retrieval_query);

        let turn_idx = self.state.turns.len();
        self.state.turns.push(AskTurn {
            question: question.clone(),
            answer: String::new(),
            citations: Vec::new(),
            streaming: true,
            error: None,
        });
        self.state.busy = true;
        self.publish();

        if sources.is_empty() {
            if let Some(turn) = self.state.turns.get_mut(turn_idx) {
                turn.streaming = false;
                turn.answer = "No matching notes or transcript passages were found.".into();
            }
            self.state.busy = false;
            self.publish();
            return;
        }

        let request = build_chat_request(&question, &history, &sources);
        let cancel = self
            .cancel
            .lock()
            .map(|c| c.clone())
            .unwrap_or_else(|_| Cancel::new());
        let publisher = Arc::clone(&self.publisher);
        let mut streamed = String::new();
        let mut state_clone = self.state.clone();
        let result = self.server.complete(
            BuiltInModel::Gemma4E4B,
            Priority::Live,
            &request,
            &cancel,
            &mut |text_so_far| {
                // `ModelServer::complete` passes the cumulative reply text so
                // far (not a delta), so assign rather than appending.
                streamed.clear();
                streamed.push_str(text_so_far);
                if let Some(turn) = state_clone.turns.get_mut(turn_idx) {
                    turn.answer = streamed.clone();
                }
                publisher.publish(state_clone.clone());
            },
        );

        match result {
            Ok(reply) => {
                let final_text = if reply.text.trim().is_empty() {
                    streamed
                } else {
                    reply.text
                };
                let cited = cited_sources(&final_text, &sources);
                if let Some(turn) = self.state.turns.get_mut(turn_idx) {
                    turn.answer = final_text.trim().to_string();
                    turn.citations = cited;
                    turn.streaming = false;
                    turn.error = None;
                }
            }
            Err(ModelError::Cancelled | ModelError::Closed) => {
                if let Some(turn) = self.state.turns.get_mut(turn_idx) {
                    turn.streaming = false;
                    if turn.answer.trim().is_empty() {
                        self.state.turns.pop();
                    }
                }
            }
            Err(error) => {
                if let Some(turn) = self.state.turns.get_mut(turn_idx) {
                    turn.streaming = false;
                    turn.error = Some(error.to_string());
                }
            }
        }
        self.state.busy = false;
        self.publish();
    }

    fn publish(&self) {
        self.publisher.publish(self.state.clone());
    }
}

#[derive(Clone)]
struct Retrieved {
    score: usize,
    meeting: Option<MeetingId>,
    source_title: String,
    passage: Option<PassageId>,
    at: Option<StreamTime>,
    speaker: Option<String>,
    text: String,
}

fn retrieve_sources(
    store: Option<&MeetingStore>,
    folders: &[PathBuf],
    scope: &AskScope,
    question: &str,
) -> Vec<AskCitation> {
    let terms = query_terms(question);
    let mut items: Vec<Retrieved> = Vec::new();
    let mut fallback: Vec<Retrieved> = Vec::new();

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
            match scope {
                AskScope::Meeting(target) if doc.id != *target => continue,
                AskScope::Project(pid)
                    if doc.project.map(|p| p.to_string()).as_deref() != Some(pid.as_str()) =>
                {
                    continue;
                }
                _ => {}
            }
            let title = if doc.title.trim().is_empty() {
                "Untitled meeting".to_string()
            } else {
                doc.title.trim().to_string()
            };

            if let Some(outcomes) = store::read_outcomes(&folder) {
                if let Some(summary) = outcomes.summaries.last() {
                    for section in &summary.sections {
                        if let SectionBody::Written(body) = &section.body {
                            let body = body.trim();
                            if !body.is_empty() {
                                let text = format!("{}: {body}", section.title);
                                let score = overlap(&terms, &text) * 2;
                                let r = Retrieved {
                                    score,
                                    meeting: Some(doc.id),
                                    source_title: title.clone(),
                                    passage: None,
                                    at: None,
                                    speaker: None,
                                    text,
                                };
                                if score > 0 {
                                    items.push(r);
                                } else if matches!(scope, AskScope::Meeting(_)) {
                                    fallback.push(r);
                                }
                            }
                        }
                    }
                }
                if let Progress::Written(written) = outcomes.progress {
                    for outcome in written.outcomes {
                        if !outcome.removed && !outcome.title.trim().is_empty() {
                            let score = overlap(&terms, &outcome.title) * 2;
                            let r = Retrieved {
                                score,
                                meeting: Some(doc.id),
                                source_title: title.clone(),
                                passage: None,
                                at: outcome.evidence.first().copied(),
                                speaker: outcome.owner.clone(),
                                text: outcome.title,
                            };
                            if score > 0 {
                                items.push(r);
                            } else if matches!(scope, AskScope::Meeting(_)) {
                                fallback.push(r);
                            }
                        }
                    }
                }
            }

            for note in store::read_notes(&folder) {
                let body = note.text.trim();
                if body.is_empty() {
                    continue;
                }
                let score = overlap(&terms, body) * 2;
                let r = Retrieved {
                    score,
                    meeting: Some(doc.id),
                    source_title: title.clone(),
                    passage: None,
                    at: note.at,
                    speaker: Some("Note".into()),
                    text: body.to_string(),
                };
                if score > 0 {
                    items.push(r);
                } else if matches!(scope, AskScope::Meeting(_)) {
                    fallback.push(r);
                }
            }

            let names = &doc.speaker_names;
            for turn in &doc.transcript().turns {
                let text: String = turn
                    .words
                    .iter()
                    .map(|w| w.word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                let speaker = turn
                    .speaker
                    .map(|s| names.get(&s).cloned().unwrap_or_else(|| s.to_string()));
                let score = overlap(&terms, text)
                    + speaker.as_deref().map_or(0, |s| overlap(&terms, s) * 2);
                let r = Retrieved {
                    score,
                    meeting: Some(doc.id),
                    source_title: title.clone(),
                    passage: Some(PassageId(turn.id)),
                    at: Some(turn.start()),
                    speaker,
                    text: text.to_string(),
                };
                if score > 0 {
                    items.push(r);
                } else if matches!(scope, AskScope::Meeting(_)) {
                    fallback.push(r);
                }
            }
        }
    }

    if !matches!(scope, AskScope::Meeting(_)) && !terms.is_empty() {
        for folder in folders {
            scan_folder(folder, &terms, &mut items);
        }
    }

    items.sort_by_key(|a| std::cmp::Reverse(a.score));
    items.truncate(MAX_SOURCES);
    if items.len() < 4 && !fallback.is_empty() {
        let need = MAX_SOURCES.saturating_sub(items.len());
        items.extend(fallback.into_iter().take(need));
    }

    items
        .into_iter()
        .enumerate()
        .map(|(i, r)| AskCitation {
            index: i + 1,
            meeting: r.meeting,
            source_title: r.source_title,
            passage: r.passage,
            at: r.at,
            speaker: r.speaker,
            excerpt: excerpt(&r.text, 280),
        })
        .collect()
}

fn scan_folder(root: &Path, terms: &HashSet<String>, out: &mut Vec<Retrieved>) {
    use std::io::Read;
    let Ok(root_canon) = std::fs::canonicalize(root) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut visited = 0usize;
    for entry in entries.flatten() {
        if visited >= MAX_FOLDER_FILES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase);
        if !matches!(ext.as_deref(), Some("md" | "txt" | "markdown")) {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !canon.starts_with(&root_canon) {
            continue;
        }
        let Ok(file) = std::fs::File::open(&canon) else {
            continue;
        };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        visited += 1;
        let mut buf = Vec::new();
        if file
            .take(MAX_FILE_BYTES.saturating_add(1))
            .read_to_end(&mut buf)
            .is_err()
            || buf.len() as u64 > MAX_FILE_BYTES
        {
            continue;
        }
        let Ok(content) = String::from_utf8(buf) else {
            continue;
        };
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Document")
            .to_string();
        for para in content.split("\n\n") {
            let trimmed = para.trim();
            if trimmed.len() < 20 {
                continue;
            }
            let score = overlap(terms, trimmed);
            if score >= 2 {
                out.push(Retrieved {
                    score,
                    meeting: None,
                    source_title: title.clone(),
                    passage: None,
                    at: None,
                    speaker: None,
                    text: trimmed.to_string(),
                });
            }
        }
    }
}

pub(crate) fn build_chat_request(
    question: &str,
    history: &[(String, String)],
    sources: &[AskCitation],
) -> ChatRequest {
    let instructions = "You answer questions strictly from the provided meeting excerpts and notes. \
Be concise, direct, and factual. Cite supporting excerpts inline with bracketed numbers like [1] or [2]. \
If the excerpts do not contain the answer, say so clearly without guessing."
        .to_string();

    let mut input = String::new();
    if !history.is_empty() {
        input.push_str("CONVERSATION SO FAR:\n");
        for (q, a) in history {
            input.push_str(&format!("User: {q}\nAssistant: {a}\n\n"));
        }
    }
    input.push_str("SOURCES:\n");
    for s in sources {
        let who = s
            .speaker
            .as_deref()
            .map(|w| format!(" ({w})"))
            .unwrap_or_default();
        let time =
            s.at.map(|t| {
                let secs = t.as_secs_f64() as u64;
                format!(" @ {:02}:{:02}", secs / 60, secs % 60)
            })
            .unwrap_or_default();
        input.push_str(&format!(
            "[{}] {}{}{}: {}\n",
            s.index, s.source_title, time, who, s.excerpt
        ));
    }
    input.push_str(&format!("\nQUESTION:\n{question}"));

    ChatRequest {
        instructions,
        input,
        schema: None,
        max_tokens: MAX_ANSWER_TOKENS,
        top_logprobs: None,
        thinking: true,
    }
}

/// Returns the subset of `sources` whose `[N]` marker appears in `answer`,
/// in order of first appearance.
pub fn cited_sources(answer: &str, sources: &[AskCitation]) -> Vec<AskCitation> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let bytes = answer.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b']' {
                if let Ok(num) = answer[start..end].parse::<usize>()
                    && seen.insert(num)
                    && let Some(src) = sources.iter().find(|s| s.index == num)
                {
                    out.push(src.clone());
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn query_terms(text: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "that", "this", "with", "from", "what", "when", "where", "were",
        "was", "are", "did", "does", "have", "has", "had", "about", "into", "over", "they", "them",
        "their", "our", "your", "you", "who", "why", "how", "can", "could", "would", "should",
        "say", "said", "talk", "talked", "meeting", "meetings",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.len() >= 3 && !STOP.contains(&w.as_str()))
        .collect()
}

fn overlap(terms: &HashSet<String>, text: &str) -> usize {
    if terms.is_empty() {
        return 0;
    }
    let words: HashSet<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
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

    #[test]
    fn cited_sources_extracts_unique_citations_in_order() {
        let sources = vec![
            AskCitation {
                index: 1,
                meeting: None,
                source_title: "Sync".into(),
                passage: None,
                at: None,
                speaker: None,
                excerpt: "First".into(),
            },
            AskCitation {
                index: 2,
                meeting: None,
                source_title: "Sync".into(),
                passage: None,
                at: None,
                speaker: None,
                excerpt: "Second".into(),
            },
            AskCitation {
                index: 3,
                meeting: None,
                source_title: "Sync".into(),
                passage: None,
                at: None,
                speaker: None,
                excerpt: "Third".into(),
            },
        ];
        let cited = cited_sources(
            "Pricing was locked [3] after review [1] and confirmed [3].",
            &sources,
        );
        let ids: Vec<usize> = cited.iter().map(|c| c.index).collect();
        assert_eq!(ids, vec![3, 1]);
    }

    #[test]
    fn build_chat_request_includes_multiturn_history_and_sources() {
        let sources = vec![AskCitation {
            index: 1,
            meeting: None,
            source_title: "Pricing".into(),
            passage: None,
            at: Some(StreamTime::from_secs_f64(75.0)),
            speaker: Some("Sarah".into()),
            excerpt: "We locked enterprise at $90.".into(),
        }];
        let req = build_chat_request(
            "What about discounts?",
            &[("What is the price?".into(), "$90 [1].".into())],
            &sources,
        );
        assert!(req.input.contains("CONVERSATION SO FAR:"));
        assert!(req.input.contains("User: What is the price?"));
        assert!(
            req.input
                .contains("[1] Pricing @ 01:15 (Sarah): We locked enterprise at $90.")
        );
        assert!(req.input.contains("QUESTION:\nWhat about discounts?"));
    }

    #[cfg(unix)]
    #[test]
    fn scan_folder_skips_symlinked_files() {
        let root = std::env::temp_dir().join(format!("attune-ask-sym-{}", std::process::id()));
        let ctx = root.join("ctx");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ctx).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("secret.md"),
            "Quarterly acquisition roadmap budget forecast confidential alpha bravo\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), ctx.join("secret.md")).unwrap();

        let terms: HashSet<String> = ["acquisition", "roadmap", "budget"]
            .into_iter()
            .map(String::from)
            .collect();
        let mut out = Vec::new();
        scan_folder(&ctx, &terms, &mut out);
        assert!(
            out.is_empty(),
            "must skip symlinked files in context folders"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}
