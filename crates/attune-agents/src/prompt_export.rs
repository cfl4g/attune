//! Single-source prompt exporter and deterministic prompt manifest for evals
//! and fine-tuning.
//!
//! Every exported request and every manifest hash is built by calling the exact
//! production request builders in this crate—never a second copy of any prompt
//! or schema.
//!
//! Update the checked-in manifest after an intentional prompt or schema edit:
//!
//! ```sh
//! cargo run --locked -p attune-agents --example export-prompts -- --write-manifest
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use attune_core::alerts::{Level, Rule};
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::meeting::{Origin, SavedMeeting, Status};
use attune_core::meeting_types::{LookFor, MeetingType};
use attune_core::notes::Note;
use attune_core::outcomes::{
    Brief, Due, LeftOpen, LoopKind, Outcome, OutcomeKind, PartSummary, SectionBody, SummaryFormat,
    SummarySection, Written,
};
use attune_core::summary_formats::{
    CustomSection, CustomSummaryFormat, IncludedOutcomes, SummaryLength,
};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::topics::MapDetails;
use attune_core::transcript::{
    LedgerWord, MeetingId, Passage, PassageId, SpeakerId, Stability, Turn, TurnId, Word,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::alerts;
use crate::ask::{self, AskCitation};
use crate::catalog::BuiltInModel;
use crate::client::{ChatRequest, DecisionReply, DecisionRequest};
use crate::coach;
use crate::live_map::decision::{self, Mapper, PassageInput, TopicProseMode};
use crate::live_map::prompts::{self, Profile};
use crate::mapper;
use crate::meeting::{AgendaItem, MeetingSetup};
use crate::recall::{self, RecallItem, RecallSource};
use crate::sentiment;
use crate::speaker_names;
use crate::synthesis::{self, Source};

/// Relative path (from the workspace root) of the checked-in prompt manifest.
pub const MANIFEST_RELATIVE_PATH: &str = "crates/attune-agents/prompt_manifest.json";

/// Command printed in errors when the manifest is out of date.
pub const UPDATE_MANIFEST_CMD: &str =
    "cargo run --locked -p attune-agents --example export-prompts -- --write-manifest";

/// Options controlling which tasks [`export_meeting`] emits.
#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// If non-empty, emit only records whose `task` is in this set.
    pub tasks: BTreeSet<String>,
    /// Post-meeting model used for `synthesis_outcomes` and `synthesis_parts_extract`.
    /// Defaults to [`BuiltInModel::Gemma4E4B`].
    pub model: Option<BuiltInModel>,
}

impl ExportOptions {
    fn wants(&self, task: &str) -> bool {
        self.tasks.is_empty() || self.tasks.contains(task)
    }

    fn post_model(&self) -> BuiltInModel {
        self.model.unwrap_or(BuiltInModel::Gemma4E4B)
    }
}

/// Builds the deterministic prompt manifest containing one SHA-256 hash per
/// model task over its exact instructions and output format.
///
/// The hashes are computed by running each production builder on fixed
/// canonical probe inputs so they never depend on any external meeting content,
/// and always change when a task's instructions, criteria, schema, thinking
/// flag, or token limit changes.
pub fn build_manifest() -> Value {
    let mut tasks = Map::new();

    // --- Live /v1/systemone tasks ---
    let live_probes = probe_live_map_decisions();
    insert_decision_task(
        &mut tasks,
        "live_map_topic",
        "crates/attune-agents/src/live_map/decision.rs",
        &live_probes.topic_payload,
        &["choice"],
    );
    insert_decision_task(
        &mut tasks,
        "live_map_name",
        "crates/attune-agents/src/live_map/decision.rs",
        &live_probes.name_payload,
        &["choice"],
    );
    insert_decision_task(
        &mut tasks,
        "live_map_loop",
        "crates/attune-agents/src/live_map/decision.rs",
        &live_probes.loop_payload,
        &["choice"],
    );
    insert_decision_task(
        &mut tasks,
        "live_map_closes",
        "crates/attune-agents/src/live_map/decision.rs",
        &live_probes.closes_payload,
        &["choice"],
    );
    insert_decision_task(
        &mut tasks,
        "live_map_agenda",
        "crates/attune-agents/src/live_map/decision.rs",
        &live_probes.agenda_payload,
        &["choice", "noul"],
    );
    insert_decision_task(
        &mut tasks,
        "live_map_outcomes",
        "crates/attune-agents/src/live_map/decision.rs",
        &live_probes.outcomes_payload,
        &["choice", "noul"],
    );

    let alerts_probe = probe_alerts();
    insert_decision_task(
        &mut tasks,
        "live_alerts",
        "crates/attune-agents/src/alerts.rs",
        &alerts_probe,
        &["noul"],
    );

    let (stance_probe, role_probe) = probe_sentiment();
    insert_decision_task(
        &mut tasks,
        "live_sentiment_stance",
        "crates/attune-agents/src/sentiment.rs",
        &stance_probe,
        &["choice"],
    );
    insert_decision_task(
        &mut tasks,
        "live_sentiment_role",
        "crates/attune-agents/src/sentiment.rs",
        &role_probe,
        &["choice"],
    );

    let coach_probe = probe_coach();
    insert_decision_task(
        &mut tasks,
        "live_coach",
        "crates/attune-agents/src/coach.rs",
        &coach_probe,
        &["noul"],
    );

    let recall_probe = probe_recall();
    insert_decision_task(
        &mut tasks,
        "live_recall",
        "crates/attune-agents/src/recall.rs",
        &recall_probe,
        &["noul"],
    );

    let live_names_probe = probe_live_speaker_names();
    insert_decision_task(
        &mut tasks,
        "live_speaker_names",
        "crates/attune-agents/src/speaker_names.rs",
        &live_names_probe,
        &["choice"],
    );

    // --- Live /v1/chat/completions tasks ---
    let prose_excerpts = vec![
        "Speaker 1: <EXCERPT_1>".to_string(),
        "Speaker 2: <EXCERPT_2>".to_string(),
    ];
    let prose_title = decision::topic_prose_chat(
        TopicProseMode::TitleOnly,
        Language::English,
        &prose_excerpts,
    );
    insert_chat_task(
        &mut tasks,
        "live_topic_prose_title",
        "live",
        "crates/attune-agents/src/live_map/decision.rs",
        &prose_title,
        &chat_hash_payload(&prose_title),
    );
    let prose_both = decision::topic_prose_chat(
        TopicProseMode::TitleAndSummary,
        Language::English,
        &prose_excerpts,
    );
    insert_chat_task(
        &mut tasks,
        "live_topic_prose_title_and_summary",
        "live",
        "crates/attune-agents/src/live_map/decision.rs",
        &prose_both,
        &chat_hash_payload(&prose_both),
    );
    let prose_summary = decision::topic_prose_chat(
        TopicProseMode::SummaryOnly,
        Language::English,
        &prose_excerpts,
    );
    insert_chat_task(
        &mut tasks,
        "live_topic_prose_summary",
        "live",
        "crates/attune-agents/src/live_map/decision.rs",
        &prose_summary,
        &chat_hash_payload(&prose_summary),
    );

    // --- Post-meeting /v1/chat/completions tasks ---
    let (probe_meeting, probe_source, probe_outcomes, probe_written, probe_summary_sections) =
        canonical_post_meeting_probe();

    let outcomes_e4b = synthesis::outcomes::request(&probe_source, BuiltInModel::Gemma4E4B);
    let outcomes_26b = synthesis::outcomes::request(&probe_source, BuiltInModel::Gemma4_26B);
    insert_chat_task(
        &mut tasks,
        "synthesis_outcomes",
        "post_meeting",
        "crates/attune-agents/src/synthesis/outcomes.rs",
        &outcomes_e4b,
        &json!({
            "gemma4_e4b": chat_hash_payload(&outcomes_e4b),
            "gemma4_26b": chat_hash_payload(&outcomes_26b),
        }),
    );

    let part_req = synthesis::parts::request(&probe_source, 0, 2, BuiltInModel::Gemma4E4B);
    insert_chat_task(
        &mut tasks,
        "synthesis_parts_extract",
        "post_meeting",
        "crates/attune-agents/src/synthesis/parts.rs",
        &part_req,
        &chat_hash_payload(&part_req),
    );

    let merge_req = synthesis::parts::merge_request(&probe_outcomes);
    insert_chat_task(
        &mut tasks,
        "synthesis_parts_merge",
        "post_meeting",
        "crates/attune-agents/src/synthesis/parts.rs",
        &merge_req,
        &chat_hash_payload(&merge_req),
    );

    // Cover every SummaryFormat variant exhaustively (DecisionsAndActions sends no model request).
    for format in [
        SummaryFormat::Standard,
        SummaryFormat::Brief,
        SummaryFormat::Detailed,
        SummaryFormat::DecisionsAndActions,
        SummaryFormat::Custom(canonical_custom_format()),
    ] {
        let task_name = match &format {
            SummaryFormat::Standard => Some("synthesis_summary_standard"),
            SummaryFormat::Brief => Some("synthesis_summary_brief"),
            SummaryFormat::Detailed => Some("synthesis_summary_detailed"),
            SummaryFormat::DecisionsAndActions => None,
            SummaryFormat::Custom(_) => Some("synthesis_summary_custom"),
        };
        if let Some(name) = task_name {
            let mut src = clone_source_with_format(&probe_source, format);
            // Include a sample project brief & sentiment so changes to those headers hash too.
            src.project_brief = Some("<PROJECT_BRIEF>".into());
            src.sentiment = Some("<SENTIMENT_SUMMARY>".into());
            let req = synthesis::summary::request(&src, &probe_outcomes);
            insert_chat_task(
                &mut tasks,
                name,
                "post_meeting",
                "crates/attune-agents/src/synthesis/summary.rs",
                &req,
                &chat_hash_payload(&req),
            );
        }
    }

    let parts_summaries = vec![
        PartSummary {
            from: StreamTime::from_secs_f64(0.0),
            text: "<PART_1_SUMMARY>".into(),
        },
        PartSummary {
            from: StreamTime::from_secs_f64(600.0),
            text: "<PART_2_SUMMARY>".into(),
        },
    ];
    let from_parts_req =
        synthesis::summary::request_from_parts(&probe_source, &parts_summaries, &probe_outcomes);
    insert_chat_task(
        &mut tasks,
        "synthesis_summary_from_parts",
        "post_meeting",
        "crates/attune-agents/src/synthesis/summary.rs",
        &from_parts_req,
        &chat_hash_payload(&from_parts_req),
    );

    let title_req =
        synthesis::title::request(&probe_source, &probe_written, &probe_summary_sections);
    insert_chat_task(
        &mut tasks,
        "synthesis_title",
        "post_meeting",
        "crates/attune-agents/src/synthesis/title.rs",
        &title_req,
        &chat_hash_payload(&title_req),
    );

    let eligible = synthesis::speaker_names::eligible_speakers(&probe_meeting);
    if let Some(spk_req) = synthesis::speaker_names::request(&probe_meeting, &eligible) {
        insert_chat_task(
            &mut tasks,
            "synthesis_speaker_names",
            "post_meeting",
            "crates/attune-agents/src/synthesis/speaker_names.rs",
            &spk_req,
            &chat_hash_payload(&spk_req),
        );
    }

    let map_passages: Arc<[Passage]> = probe_meeting.passages().into();
    let map_setup = MeetingSetup::from_brief(&probe_meeting.brief);
    for (task_name, model) in [
        ("map_meeting", BuiltInModel::Gemma4E4B),
        ("map_meeting_26b", BuiltInModel::Gemma4_26B),
    ] {
        let profile = Profile::of(model);
        let en = mapper::preview_saved_map_request(
            map_setup.clone(),
            Language::English,
            Arc::clone(&map_passages),
            probe_meeting.speaker_names.clone(),
            profile,
        );
        let da = mapper::preview_saved_map_request(
            map_setup.clone(),
            Language::Danish,
            Arc::clone(&map_passages),
            probe_meeting.speaker_names.clone(),
            profile,
        );
        if let Some(ref req_en) = en {
            let payload = json!({
                "en": chat_hash_payload(req_en),
                "da": da.as_ref().map(chat_hash_payload),
            });
            insert_chat_task(
                &mut tasks,
                task_name,
                "post_meeting",
                "crates/attune-agents/src/mapper/saved.rs",
                req_en,
                &payload,
            );
        }
    }

    let ask_req = ask::build_chat_request(
        "<QUESTION>",
        &[("<PREV_Q>".into(), "<PREV_A>".into())],
        &[AskCitation {
            index: 1,
            meeting: None,
            source_title: "<SOURCE_TITLE>".into(),
            passage: None,
            at: Some(StreamTime::from_secs_f64(65.0)),
            speaker: Some("<SPEAKER>".into()),
            excerpt: "<EXCERPT>".into(),
        }],
    );
    insert_chat_task(
        &mut tasks,
        "ask",
        "post_meeting",
        "crates/attune-agents/src/ask.rs",
        &ask_req,
        &chat_hash_payload(&ask_req),
    );

    // Sort keys deterministically via BTreeMap.
    let sorted: BTreeMap<String, Value> = tasks.into_iter().collect();
    let sorted_map: Map<String, Value> = sorted.into_iter().collect();
    json!({
        "schema_version": 1,
        "tasks": Value::Object(sorted_map),
    })
}

/// Returns a map from `task_name -> prompt_sha256` from [`build_manifest`].
pub fn task_hashes() -> BTreeMap<String, String> {
    let manifest = build_manifest();
    let mut out = BTreeMap::new();
    if let Some(tasks) = manifest["tasks"].as_object() {
        for (name, spec) in tasks {
            if let Some(hash) = spec["prompt_sha256"].as_str() {
                out.insert(name.clone(), hash.to_string());
            }
        }
    }
    out
}

/// Exports the exact runtime requests the app would send for `meeting` across
/// all selected live and post-meeting tasks.
///
/// Accepts both canonical `meetings.jsonl` records (`passages`, `speakers: {"P1": ...}`)
/// and Attune keyed fixtures (`turns`, `speakers: {"Speaker 1": ...}`).
pub fn export_meeting(meeting: &Value, options: &ExportOptions) -> Result<Vec<Value>, String> {
    let parsed = ParsedMeeting::from_json(meeting)?;
    let hashes = task_hashes();
    let hash_of = |task: &str| -> String { hashes.get(task).cloned().unwrap_or_default() };
    let mut records = Vec::new();

    // 1. Live Map decision tasks (`live_map_*`)
    let wants_any_live_map = [
        "live_map_topic",
        "live_map_name",
        "live_map_loop",
        "live_map_closes",
        "live_map_agenda",
        "live_map_outcomes",
    ]
    .iter()
    .any(|t| options.wants(t));
    if wants_any_live_map {
        export_live_map_decisions(&parsed, options, &hash_of, &mut records);
    }

    // 2. Live Alerts (`live_alerts`)
    if options.wants("live_alerts") && !parsed.alert_rules.is_empty() {
        let known: Vec<alerts::Known> = parsed
            .passages
            .iter()
            .map(|p| alerts::Known {
                id: p.id,
                start: p.start,
                end: p.end,
                speaker: p.speaker,
                text: p.text(),
            })
            .collect();
        for (idx, target) in known.iter().enumerate() {
            if target.text.split_whitespace().count() < 3 {
                continue;
            }
            let before = alerts::preceding(&known[..idx], target);
            let req = alerts::build_request(&before, target, &parsed.alert_rules);
            records.push(decision_record(
                &parsed.id,
                "live_alerts",
                &hash_of("live_alerts"),
                &req,
                json!({
                    "passage_index": idx,
                    "passage": format!("p{}", idx + 1),
                    "rules": parsed.alert_rules.iter().map(|r| &r.when).collect::<Vec<_>>(),
                }),
            ));
        }
    }

    // 3. Live Sentiment (`live_sentiment_stance` & `live_sentiment_role`)
    if options.wants("live_sentiment_stance") || options.wants("live_sentiment_role") {
        let known: Vec<sentiment::Known> = parsed
            .passages
            .iter()
            .filter_map(|p| {
                let speaker = p.speaker?;
                let text = p.text();
                (text.split_whitespace().count() >= 4).then(|| sentiment::Known {
                    id: p.id,
                    start: p.start,
                    speaker,
                    speaker_label: parsed.speaker_display(speaker),
                    text,
                })
            })
            .collect();
        for idx in 0..known.len() {
            let full = sentiment::build_batch_request(&known, &[idx], idx);
            if options.wants("live_sentiment_stance")
                && let Some(q) = full.questions.get("stance")
            {
                let mut qs = Map::new();
                qs.insert("stance".into(), q.clone());
                let req = DecisionRequest::new(full.state.clone(), qs);
                records.push(decision_record(
                    &parsed.id,
                    "live_sentiment_stance",
                    &hash_of("live_sentiment_stance"),
                    &req,
                    json!({
                        "passage_index": idx,
                        "speaker": known[idx].speaker_label,
                    }),
                ));
            }
            if options.wants("live_sentiment_role")
                && let Some(q) = full.questions.get("role")
            {
                let mut qs = Map::new();
                qs.insert("role".into(), q.clone());
                let req = DecisionRequest::new(full.state.clone(), qs);
                records.push(decision_record(
                    &parsed.id,
                    "live_sentiment_role",
                    &hash_of("live_sentiment_role"),
                    &req,
                    json!({
                        "passage_index": idx,
                        "speaker": known[idx].speaker_label,
                    }),
                ));
            }
        }
    }

    // 4. Live Coach (`live_coach`)
    if options.wants("live_coach") {
        let candidates: Vec<coach::Candidate> = parsed
            .passages
            .iter()
            .map(|p| {
                let is_you = p.speaker == Some(SpeakerId::YOU);
                let text = p.text();
                let check_ask = !is_you && text.contains('?');
                let check_commitment = is_you && text.split_whitespace().count() >= 4;
                coach::Candidate {
                    id: p.id,
                    end: p.end,
                    speaker_label: p
                        .speaker
                        .map_or_else(|| "Speaker".into(), |s| parsed.speaker_display(s)),
                    text,
                    is_you,
                    check_ask,
                    check_commitment,
                }
            })
            .collect();
        for (idx, target) in candidates.iter().enumerate() {
            if !target.check_ask && !target.check_commitment {
                continue;
            }
            let req =
                coach::build_request(&candidates[..=idx], target, parsed.user_name.as_deref());
            let mut meta = Map::new();
            meta.insert("passage_index".into(), json!(idx));
            meta.insert("passage".into(), json!(format!("p{}", idx + 1)));
            if let Some(name) = &parsed.user_name {
                meta.insert("user_name".into(), json!(name));
            }
            records.push(decision_record(
                &parsed.id,
                "live_coach",
                &hash_of("live_coach"),
                &req,
                Value::Object(meta),
            ));
        }
    }

    // 5. Live Recall (`live_recall`)
    if options.wants("live_recall") {
        for pair in &parsed.recall_pairs {
            if pair.candidates.is_empty() {
                continue;
            }
            let req = recall::build_verify_request(&pair.passage_text, &pair.candidates);
            records.push(decision_record(
                &parsed.id,
                "live_recall",
                &hash_of("live_recall"),
                &req,
                json!({
                    "passage": pair.alias,
                }),
            ));
        }
    }

    // 6. Live Speaker Names (`live_speaker_names`)
    if options.wants("live_speaker_names") {
        let known_names: Vec<String> = parsed.speaker_names.values().cloned().collect();
        let third_parties: Vec<String> = meeting
            .get("third_party_names")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let raw_passages = meeting
            .get("passages")
            .or_else(|| meeting.get("turns"))
            .and_then(Value::as_array);
        for idx in 0..parsed.passages.len() {
            let text = parsed.passages[idx].text();
            let lower = text.to_lowercase();
            let explicit_mentions: Vec<String> = raw_passages
                .and_then(|arr| arr.get(idx))
                .and_then(|p| p.get("name_mentions"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m.get("name").and_then(Value::as_str).map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let mentioned: Vec<String> = if !explicit_mentions.is_empty() {
                explicit_mentions
            } else {
                let mut names: Vec<String> = known_names
                    .iter()
                    .chain(third_parties.iter())
                    .filter(|n| n.len() >= 2 && lower.contains(&n.to_lowercase()))
                    .cloned()
                    .collect();
                if names.is_empty() {
                    names = speaker_names::extract_candidate_names(&text);
                }
                names
            };
            if mentioned.is_empty() {
                continue;
            }
            let lo = idx.saturating_sub(1);
            let hi = (idx + 2).min(parsed.passages.len());
            let mut seen_win = BTreeSet::new();
            let mut unnamed = Vec::new();
            let mut has_you = false;
            let lines: Vec<String> = parsed.passages[lo..hi]
                .iter()
                .map(|p| {
                    if let Some(s) = p.speaker {
                        if s == SpeakerId::YOU {
                            has_you = true;
                        } else if seen_win.insert(s) {
                            unnamed.push((s, s.to_string()));
                        }
                    }
                    let lbl = p
                        .speaker
                        .map_or_else(|| "Speaker".into(), |s| s.to_string());
                    format!("{lbl}: {}", p.text())
                })
                .collect();
            if unnamed.is_empty() {
                continue;
            }
            let state = speaker_names::conversation_state(&lines);
            let req = speaker_names::build_batch_request(&state, &unnamed, has_you, &mentioned);
            records.push(decision_record(
                &parsed.id,
                "live_speaker_names",
                &hash_of("live_speaker_names"),
                &req,
                json!({
                    "passage_index": idx,
                    "passage": format!("p{}", idx + 1),
                    "candidates": mentioned,
                    "has_you": has_you,
                    "unnamed": unnamed
                        .iter()
                        .map(|(s, l)| json!({"key": format!("s{}", s.0), "label": l}))
                        .collect::<Vec<_>>(),
                }),
            ));
        }
    }

    // 7. Live Topic Prose (`live_topic_prose_*`)
    export_topic_prose(&parsed, options, &hash_of, &mut records);

    // 8. Post-meeting Synthesis & Map Meeting & Ask
    let source = parsed.to_source(SummaryFormat::Standard);
    let model = options.post_model();

    if options.wants("synthesis_outcomes") {
        let req = synthesis::outcomes::request(&source, model);
        records.push(chat_record(
            &parsed.id,
            "synthesis_outcomes",
            "post_meeting",
            &hash_of("synthesis_outcomes"),
            &req,
            json!({ "language": parsed.language.code() }),
        ));
    }

    if options.wants("synthesis_parts_extract") {
        let req = synthesis::parts::request(&source, 0, 2, model);
        records.push(chat_record(
            &parsed.id,
            "synthesis_parts_extract",
            "post_meeting",
            &hash_of("synthesis_parts_extract"),
            &req,
            json!({ "part_index": 0, "part_count": 2 }),
        ));
    }

    if options.wants("synthesis_parts_merge") && !parsed.outcomes.is_empty() {
        let req = synthesis::parts::merge_request(&parsed.outcomes);
        records.push(chat_record(
            &parsed.id,
            "synthesis_parts_merge",
            "post_meeting",
            &hash_of("synthesis_parts_merge"),
            &req,
            json!({ "outcome_count": parsed.outcomes.len() }),
        ));
    }

    let summary_specs: [(&str, SummaryFormat); 4] = [
        ("synthesis_summary_standard", SummaryFormat::Standard),
        ("synthesis_summary_brief", SummaryFormat::Brief),
        ("synthesis_summary_detailed", SummaryFormat::Detailed),
        (
            "synthesis_summary_custom",
            SummaryFormat::Custom(
                parsed
                    .custom_summary_format
                    .clone()
                    .unwrap_or_else(canonical_custom_format),
            ),
        ),
    ];
    for (task_name, fmt) in summary_specs {
        if options.wants(task_name) {
            let src = parsed.to_source(fmt);
            let headings = synthesis::summary::written_headings(&src);
            let req = synthesis::summary::request(&src, &parsed.outcomes);
            records.push(chat_record(
                &parsed.id,
                task_name,
                "post_meeting",
                &hash_of(task_name),
                &req,
                json!({
                    "language": parsed.language.code(),
                    "headings": headings,
                }),
            ));
        }
    }

    if options.wants("synthesis_summary_from_parts") && !parsed.part_summaries.is_empty() {
        let headings = synthesis::summary::written_headings(&source);
        let req = synthesis::summary::request_from_parts(
            &source,
            &parsed.part_summaries,
            &parsed.outcomes,
        );
        records.push(chat_record(
            &parsed.id,
            "synthesis_summary_from_parts",
            "post_meeting",
            &hash_of("synthesis_summary_from_parts"),
            &req,
            json!({ "headings": headings }),
        ));
    }

    if options.wants("synthesis_title") {
        let written = Written {
            outcomes: parsed.outcomes.clone(),
            title: None,
            missing: None,
            summary_failed: None,
            parts: Vec::new(),
        };
        let req = synthesis::title::request(&source, &written, &parsed.summary_sections);
        records.push(chat_record(
            &parsed.id,
            "synthesis_title",
            "post_meeting",
            &hash_of("synthesis_title"),
            &req,
            json!({ "language": parsed.language.code() }),
        ));
    }

    if options.wants("synthesis_speaker_names") {
        let saved = parsed.to_saved_meeting(false);
        let eligible = synthesis::speaker_names::eligible_speakers(&saved);
        if let Some(req) = synthesis::speaker_names::request(&saved, &eligible) {
            records.push(chat_record(
                &parsed.id,
                "synthesis_speaker_names",
                "post_meeting",
                &hash_of("synthesis_speaker_names"),
                &req,
                json!({
                    "eligible": eligible.iter().map(|(_, l)| l).collect::<Vec<_>>(),
                }),
            ));
        }
    }

    for (task_name, map_model) in [
        ("map_meeting", BuiltInModel::Gemma4E4B),
        ("map_meeting_26b", BuiltInModel::Gemma4_26B),
    ] {
        if options.wants(task_name) {
            let saved = parsed.to_saved_meeting(true);
            let setup = MeetingSetup::from_brief(&saved.brief);
            if let Some(req) = mapper::preview_saved_map_request(
                setup,
                saved.language,
                saved.passages().into(),
                saved.speaker_names.clone(),
                Profile::of(map_model),
            ) {
                records.push(chat_record(
                    &parsed.id,
                    task_name,
                    "post_meeting",
                    &hash_of(task_name),
                    &req,
                    json!({ "language": parsed.language.code() }),
                ));
            }
        }
    }

    if options.wants("ask") {
        for q in &parsed.ask_questions {
            let req = ask::build_chat_request(&q.question, &q.history, &q.sources);
            records.push(chat_record(
                &parsed.id,
                "ask",
                "post_meeting",
                &hash_of("ask"),
                &req,
                json!({ "question": q.question }),
            ));
        }
    }

    Ok(records)
}

fn export_live_map_decisions(
    parsed: &ParsedMeeting,
    options: &ExportOptions,
    hash_of: &dyn Fn(&str) -> String,
    records: &mut Vec<Value>,
) {
    let mut mapper = Mapper::new(
        parsed.language,
        parsed.meeting_type.clone(),
        parsed.agenda.clone(),
        Vec::new(),
        4,
    );
    mapper.set_speaker_names(parsed.speaker_names.clone());
    let use_hints = parsed.passage_hints.iter().any(Option::is_some);
    let mut loop_alias_to_id: BTreeMap<String, String> = BTreeMap::new();
    let mut loop_id_to_alias: BTreeMap<String, String> = BTreeMap::new();
    let pid_to_aliases: BTreeMap<PassageId, (String, String)> = parsed
        .passages
        .iter()
        .enumerate()
        .map(|(i, p)| {
            (
                p.id,
                (
                    format!("p{}", i + 1),
                    parsed
                        .passage_aliases
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| format!("p{}", i + 1)),
                ),
            )
        })
        .collect();

    for (idx, p) in parsed.passages.iter().enumerate() {
        let input = PassageInput {
            id: p.id,
            speaker: p.speaker,
            text: p.text(),
        };
        let hint = parsed.passage_hints.get(idx).and_then(Option::as_ref);
        let mut captured: Vec<DecisionRequest> = Vec::new();
        let mut ask = |req: &DecisionRequest| -> Result<DecisionReply, ()> {
            captured.push(req.clone());
            if use_hints {
                Ok(hinted_decision_reply(req, hint, &loop_alias_to_id))
            } else {
                Ok(neutral_decision_reply(req))
            }
        };
        let _stats = mapper.add_passage(input, &mut ask).ok();

        for req in captured {
            let mut by_task: BTreeMap<&'static str, Map<String, Value>> = BTreeMap::new();
            for (qkey, qval) in &req.questions {
                let task = live_map_task_for_key(qkey);
                if options.wants(task) {
                    by_task
                        .entry(task)
                        .or_default()
                        .insert(qkey.clone(), qval.clone());
                }
            }
            for (task, qs) in by_task {
                let sub = DecisionRequest::new(req.state.clone(), qs);
                let mut meta = json!({
                    "passage_index": idx,
                    "passage": format!("p{}", idx + 1),
                });
                if task == "live_map_closes" && !loop_id_to_alias.is_empty() {
                    meta["open_loop_aliases"] = json!(loop_id_to_alias);
                }
                records.push(decision_record(
                    &parsed.id,
                    task,
                    &hash_of(task),
                    &sub,
                    meta,
                ));
            }
        }

        if use_hints {
            for lp in &mapper.map().loops {
                if let Some(first_pid) = lp.passages.first()
                    && let Some((canonical_alias, raw_alias)) = pid_to_aliases.get(first_pid)
                {
                    loop_alias_to_id.insert(canonical_alias.clone(), lp.id.clone());
                    loop_alias_to_id.insert(raw_alias.clone(), lp.id.clone());
                    loop_id_to_alias.insert(lp.id.clone(), raw_alias.clone());
                }
            }
        }
    }
}

fn export_topic_prose(
    parsed: &ParsedMeeting,
    options: &ExportOptions,
    hash_of: &dyn Fn(&str) -> String,
    records: &mut Vec<Value>,
) {
    let modes = [
        (
            "live_topic_prose_title",
            TopicProseMode::TitleOnly,
            "title_only",
        ),
        (
            "live_topic_prose_title_and_summary",
            TopicProseMode::TitleAndSummary,
            "title_and_summary",
        ),
        (
            "live_topic_prose_summary",
            TopicProseMode::SummaryOnly,
            "summary_only",
        ),
    ];
    if !modes.iter().any(|(t, _, _)| options.wants(t)) {
        return;
    }

    if !parsed.topic_prose_windows.is_empty() {
        for win in &parsed.topic_prose_windows {
            let Some((task_name, mode, mode_str)) =
                modes.iter().find(|(_, _, m)| *m == win.mode.as_str())
            else {
                continue;
            };
            if !options.wants(task_name) || win.excerpts.is_empty() {
                continue;
            }
            let req = decision::topic_prose_chat(*mode, parsed.language, &win.excerpts);
            records.push(chat_record(
                &parsed.id,
                task_name,
                "live",
                &hash_of(task_name),
                &req,
                json!({
                    "mode": mode_str,
                    "language": parsed.language.code(),
                }),
            ));
        }
        return;
    }

    let excerpts: Vec<String> = parsed
        .passages
        .iter()
        .take(6)
        .map(|p| {
            let spk = p
                .speaker
                .map_or_else(|| "Speaker 1".into(), |s| parsed.speaker_display(s));
            format!("{spk}: {}", p.text())
        })
        .collect();
    if excerpts.is_empty() {
        return;
    }
    for (task_name, mode, mode_str) in modes {
        if !options.wants(task_name) {
            continue;
        }
        let slice = if mode == TopicProseMode::TitleOnly {
            &excerpts[..excerpts.len().min(3)]
        } else {
            &excerpts[..]
        };
        let req = decision::topic_prose_chat(mode, parsed.language, slice);
        records.push(chat_record(
            &parsed.id,
            task_name,
            "live",
            &hash_of(task_name),
            &req,
            json!({
                "mode": mode_str,
                "language": parsed.language.code(),
            }),
        ));
    }
}

fn live_map_task_for_key(key: &str) -> &'static str {
    if key == "topic" {
        "live_map_topic"
    } else if key == "name_current" || key.starts_with("name_") {
        "live_map_name"
    } else if key == "loop" || key == "loop_sentence" {
        "live_map_loop"
    } else if key == "closes" {
        "live_map_closes"
    } else if key == "agenda" || key.starts_with("done_") {
        "live_map_agenda"
    } else {
        "live_map_outcomes"
    }
}

fn neutral_decision_reply(req: &DecisionRequest) -> DecisionReply {
    let mut answers = Map::new();
    for (k, v) in &req.questions {
        if v.get("type").and_then(Value::as_str) == Some("noul") {
            answers.insert(k.clone(), json!({"type": "noul", "noul": 0.1}));
        } else if let Some(criteria) = v.get("criteria").and_then(Value::as_object) {
            let pick = if k == "topic" && criteria.contains_key("new") {
                "new".to_string()
            } else if criteria.contains_key("none") {
                "none".to_string()
            } else {
                criteria.keys().next().cloned().unwrap_or_default()
            };
            let mut probs = Map::new();
            for opt in criteria.keys() {
                probs.insert(opt.clone(), json!(if opt == &pick { 0.9 } else { 0.05 }));
            }
            answers.insert(
                k.clone(),
                json!({"type": "choice", "choice": pick, "probabilities": probs, "confidence": 0.9}),
            );
        }
    }
    DecisionReply {
        answers,
        input_tokens: 0,
    }
}

fn choice_reply(criteria: &Map<String, Value>, pick: &str) -> Value {
    let mut probs = Map::new();
    let other_n = criteria.len().saturating_sub(1).max(1) as f64;
    let other_p = 0.05 / other_n;
    for opt in criteria.keys() {
        probs.insert(opt.clone(), json!(if opt == pick { 0.95 } else { other_p }));
    }
    json!({
        "type": "choice",
        "choice": pick,
        "probabilities": probs,
        "confidence": 0.95,
    })
}

fn current_topic_key(criteria: &Map<String, Value>) -> Option<String> {
    if let Some((k, _)) = criteria.iter().find(|(k, v)| {
        k.starts_with('T') && v.as_str().is_some_and(|desc| desc.starts_with("[CURRENT]"))
    }) {
        return Some(k.clone());
    }
    criteria.keys().find(|k| k.starts_with('T')).cloned()
}

fn hinted_decision_reply(
    req: &DecisionRequest,
    hint: Option<&PassageStateHint>,
    loop_alias_to_id: &BTreeMap<String, String>,
) -> DecisionReply {
    let mut answers = Map::new();
    for (k, v) in &req.questions {
        if v.get("type").and_then(Value::as_str) == Some("noul") {
            let yes = match (k.as_str(), hint) {
                ("decision", Some(h)) => h.decision.unwrap_or(false),
                ("action", Some(h)) => h.action.unwrap_or(false),
                ("wrap_up", Some(h)) => h.wrap_up.unwrap_or(false),
                (done_k, Some(h)) if done_k.starts_with("done_") => {
                    let aid = done_k.trim_start_matches("done_");
                    h.agenda_done.iter().any(|x| x == aid)
                }
                (name_k, _) if name_k == "name_current" || name_k.starts_with("name_") => true,
                _ => false,
            };
            answers.insert(
                k.clone(),
                json!({"type": "noul", "noul": if yes { 0.95 } else { 0.05 }}),
            );
        } else if let Some(criteria) = v.get("criteria").and_then(Value::as_object) {
            let pick: String = match k.as_str() {
                "topic" => match hint.and_then(|h| h.topic_action.as_deref()) {
                    Some("continue") => current_topic_key(criteria)
                        .or_else(|| criteria.contains_key("new").then(|| "new".into()))
                        .unwrap_or_else(|| "none".into()),
                    Some(explicit) if criteria.contains_key(explicit) => explicit.to_string(),
                    _ => current_topic_key(criteria)
                        .or_else(|| criteria.contains_key("new").then(|| "new".into()))
                        .unwrap_or_else(|| criteria.keys().next().cloned().unwrap_or_default()),
                },
                "loop" => hint
                    .and_then(|h| h.loop_kind.as_deref())
                    .filter(|lk| criteria.contains_key(*lk))
                    .map(String::from)
                    .unwrap_or_else(|| {
                        if criteria.contains_key("none") {
                            "none".into()
                        } else {
                            criteria.keys().next().cloned().unwrap_or_default()
                        }
                    }),
                "closes" => {
                    let resolved = hint
                        .and_then(|h| h.closes_alias.as_deref())
                        .and_then(|raw| {
                            if criteria.contains_key(raw) {
                                Some(raw.to_string())
                            } else {
                                loop_alias_to_id
                                    .get(raw)
                                    .filter(|lid| criteria.contains_key(lid.as_str()))
                                    .cloned()
                            }
                        });
                    resolved.unwrap_or_else(|| "none".into())
                }
                "agenda" => hint
                    .and_then(|h| h.agenda.as_deref())
                    .filter(|ag| criteria.contains_key(*ag))
                    .map(String::from)
                    .unwrap_or_else(|| {
                        if criteria.contains_key("none") {
                            "none".into()
                        } else {
                            criteria.keys().next().cloned().unwrap_or_default()
                        }
                    }),
                "owner" => hint
                    .and_then(|h| h.owner.as_deref())
                    .and_then(|o| {
                        if criteria.contains_key(o) {
                            Some(o.to_string())
                        } else if o.eq_ignore_ascii_case("you") {
                            if criteria.contains_key("S0") {
                                Some("S0".to_string())
                            } else {
                                criteria
                                    .iter()
                                    .find(|(_, desc)| {
                                        desc.as_str().is_some_and(|s| {
                                            let trimmed = s.trim();
                                            trimmed.eq_ignore_ascii_case("you")
                                                || trimmed.ends_with(" (You)")
                                        })
                                    })
                                    .map(|(k, _)| k.clone())
                            }
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| {
                        if criteria.contains_key("nobody") {
                            "nobody".into()
                        } else {
                            criteria.keys().next().cloned().unwrap_or_default()
                        }
                    }),
                _ => {
                    if criteria.contains_key("c1") {
                        "c1".into()
                    } else if criteria.contains_key("s1") {
                        "s1".into()
                    } else if criteria.contains_key("none") {
                        "none".into()
                    } else {
                        criteria.keys().next().cloned().unwrap_or_default()
                    }
                }
            };
            answers.insert(k.clone(), choice_reply(criteria, &pick));
        }
    }
    DecisionReply {
        answers,
        input_tokens: 0,
    }
}

// ---------------------------------------------------------------------------
// Canonical probe builders (meeting-content-independent manifest hashing)
// ---------------------------------------------------------------------------

struct LiveMapProbes {
    topic_payload: Value,
    name_payload: Value,
    loop_payload: Value,
    closes_payload: Value,
    agenda_payload: Value,
    outcomes_payload: Value,
}

fn probe_live_map_decisions() -> LiveMapProbes {
    let agenda = AgendaItem::agenda(&[(
        "<AGENDA_TOPIC>".to_string(),
        "<AGENDA_DONE_WHEN>".to_string(),
    )]);
    let mut mapper = Mapper::new(
        Language::English,
        MeetingType::default(),
        agenda,
        Vec::new(),
        1,
    );

    let mut topic_qs = Vec::new();
    let mut name_qs = Vec::new();
    let mut loop_qs = Vec::new();
    let mut closes_qs = Vec::new();
    let mut agenda_qs = Vec::new();
    let mut outcomes_qs = Vec::new();
    let mut states = Vec::new();

    // Passage 1 (medium, opens topic T1, opens loop L1, discusses A1, triggers action+owner+loop_sentence+done_A1)
    let p1 = PassageInput {
        id: PassageId(TurnId(1)),
        speaker: Some(SpeakerId(0)),
        text: "First sentence raises a concrete question about budget? Second sentence commits to sending the spreadsheet tomorrow.".into(),
    };
    let mut p1_reqs = Vec::new();
    let _stats = mapper
        .add_passage(p1, &mut |req| {
            p1_reqs.push(req.clone());
            let mut answers = Map::new();
            for (k, v) in &req.questions {
                if k == "topic" {
                    answers.insert(
                        k.clone(),
                        json!({"choice": "new", "probabilities": {"new": 0.95, "none": 0.05}}),
                    );
                } else if k == "loop" {
                    answers.insert(
                        k.clone(),
                        json!({"choice": "question", "probabilities": {"question": 0.95, "none": 0.05}}),
                    );
                } else if k == "agenda" {
                    answers.insert(
                        k.clone(),
                        json!({"choice": "A1", "probabilities": {"A1": 0.95, "none": 0.05}}),
                    );
                } else if k == "action" {
                    answers.insert(k.clone(), json!({"noul": 0.95}));
                } else if v.get("type").and_then(Value::as_str) == Some("noul") {
                    answers.insert(k.clone(), json!({"noul": 0.1}));
                } else if let Some(criteria) = v.get("criteria").and_then(Value::as_object) {
                    let first = criteria.keys().next().cloned().unwrap_or_default();
                    let mut probs = Map::new();
                    for opt in criteria.keys() {
                        probs.insert(opt.clone(), json!(if opt == &first { 0.9 } else { 0.05 }));
                    }
                    answers.insert(k.clone(), json!({"choice": first, "probabilities": probs}));
                }
            }
            Ok::<_, ()>(DecisionReply {
                answers,
                input_tokens: 0,
            })
        })
        .ok();

    // Passage 2 (medium, sees active T1, open loop L1, discussed agenda A1 -> triggers name_current, closes, done_A1)
    let p2 = PassageInput {
        id: PassageId(TurnId(2)),
        speaker: Some(SpeakerId(1)),
        text: "We confirmed the budget allocation and settled the open spreadsheet question for the quarterly launch.".into(),
    };
    let mut p2_reqs = Vec::new();
    let _stats = mapper
        .add_passage(p2, &mut |req| {
            p2_reqs.push(req.clone());
            Ok::<_, ()>(neutral_decision_reply(req))
        })
        .ok();

    // Passage 3 (short <=4 words with '?' so it isn't skipped as backchannel -> exercises SHORT_WORDS tier)
    let p3 = PassageInput {
        id: PassageId(TurnId(3)),
        speaker: Some(SpeakerId(0)),
        text: "Budget ready?".into(),
    };
    let mut p3_reqs = Vec::new();
    let _stats = mapper
        .add_passage(p3, &mut |req| {
            p3_reqs.push(req.clone());
            Ok::<_, ()>(neutral_decision_reply(req))
        })
        .ok();

    // Passage 4 (long >=250 words -> exercises LONG_WORDS tier)
    let long_text = (0..260)
        .map(|i| format!("token{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let p4 = PassageInput {
        id: PassageId(TurnId(4)),
        speaker: Some(SpeakerId(1)),
        text: long_text,
    };
    let mut p4_reqs = Vec::new();
    let _stats = mapper
        .add_passage(p4, &mut |req| {
            p4_reqs.push(req.clone());
            Ok::<_, ()>(neutral_decision_reply(req))
        })
        .ok();

    // Finish pass -> exercises naming at Stop
    let mut finish_reqs = Vec::new();
    let _stats = mapper
        .finish(&mut |req| {
            finish_reqs.push(req.clone());
            Ok::<_, ()>(neutral_decision_reply(req))
        })
        .ok();

    for req in p1_reqs
        .iter()
        .chain(p2_reqs.iter())
        .chain(p3_reqs.iter())
        .chain(p4_reqs.iter())
        .chain(finish_reqs.iter())
    {
        states.push(req.state.clone());
        for (k, v) in &req.questions {
            match live_map_task_for_key(k) {
                "live_map_topic" => topic_qs.push(json!({ "key": k, "question": v })),
                "live_map_name" => name_qs.push(json!({ "key": k, "question": v })),
                "live_map_loop" => loop_qs.push(json!({ "key": k, "question": v })),
                "live_map_closes" => closes_qs.push(json!({ "key": k, "question": v })),
                "live_map_agenda" => agenda_qs.push(json!({ "key": k, "question": v })),
                _ => outcomes_qs.push(json!({ "key": k, "question": v })),
            }
        }
    }

    // Named-owner probe: captures the `"<Name> (<default>)"` owner criteria
    // shape without altering any non-owner live_map_* manifest hashes.
    let mut named_mapper = Mapper::new(
        Language::English,
        MeetingType::default(),
        Vec::new(),
        Vec::new(),
        1,
    );
    named_mapper.set_speaker_names(BTreeMap::from([
        (SpeakerId::YOU, "<YOU_NAME>".into()),
        (SpeakerId(0), "<SPEAKER_1_NAME>".into()),
    ]));
    let mut named_owner_qs = Vec::new();
    let _stats = named_mapper
        .add_passage(
            PassageInput {
                id: PassageId(TurnId(1)),
                speaker: Some(SpeakerId::YOU),
                text: "Opening remark from you about the rollout schedule.".into(),
            },
            &mut |req| Ok::<_, ()>(neutral_decision_reply(req)),
        )
        .ok();
    let _stats = named_mapper
        .add_passage(
            PassageInput {
                id: PassageId(TurnId(2)),
                speaker: Some(SpeakerId(0)),
                text: "Confirmed speaker delegates a task to you for tomorrow.".into(),
            },
            &mut |req| {
                if let Some(q) = req.questions.get("owner") {
                    named_owner_qs.push(json!({ "key": "owner", "question": q }));
                }
                let mut reply = neutral_decision_reply(req);
                if reply.answers.contains_key("action") {
                    reply.answers.insert("action".into(), json!({"noul": 0.95}));
                }
                Ok::<_, ()>(reply)
            },
        )
        .ok();

    LiveMapProbes {
        topic_payload: json!({ "states": states, "questions": topic_qs }),
        name_payload: json!({ "questions": name_qs }),
        loop_payload: json!({ "questions": loop_qs }),
        closes_payload: json!({ "questions": closes_qs }),
        agenda_payload: json!({ "questions": agenda_qs }),
        outcomes_payload: json!({
            "questions": outcomes_qs,
            "owner_with_confirmed_names": named_owner_qs,
        }),
    }
}

fn probe_alerts() -> Value {
    let k1 = alerts::Known {
        id: PassageId(TurnId(1)),
        start: StreamTime::from_secs_f64(0.0),
        end: StreamTime::from_secs_f64(5.0),
        speaker: Some(SpeakerId(0)),
        text: "<PRECEDING_PASSAGE>".into(),
    };
    let k2 = alerts::Known {
        id: PassageId(TurnId(2)),
        start: StreamTime::from_secs_f64(6.0),
        end: StreamTime::from_secs_f64(12.0),
        speaker: Some(SpeakerId(1)),
        text: "<TARGET_PASSAGE>".into(),
    };
    let rules = vec![Rule::new("<RULE_NAME>", "<RULE_CONDITION>", Level::Normal)];
    let req_with_ctx = alerts::build_request(&[&k1], &k2, &rules);
    let req_no_ctx = alerts::build_request(&[], &k2, &rules);
    json!({
        "with_context": decision_hash_payload(&req_with_ctx),
        "without_context": decision_hash_payload(&req_no_ctx),
    })
}

fn probe_sentiment() -> (Value, Value) {
    let known = vec![
        sentiment::Known {
            id: PassageId(TurnId(1)),
            start: StreamTime::from_secs_f64(0.0),
            speaker: SpeakerId(0),
            speaker_label: "Speaker 1".into(),
            text: "<TURN_1_TEXT>".into(),
        },
        sentiment::Known {
            id: PassageId(TurnId(2)),
            start: StreamTime::from_secs_f64(5.0),
            speaker: SpeakerId(1),
            speaker_label: "Speaker 2".into(),
            text: "<TURN_2_TEXT>".into(),
        },
    ];
    let req = sentiment::build_batch_request(&known, &[1], 1);
    let stance = json!({
        "state": req.state,
        "question": req.questions.get("stance"),
    });
    let role = json!({
        "state": req.state,
        "question": req.questions.get("role"),
    });
    (stance, role)
}

fn probe_coach() -> Value {
    let c1 = coach::Candidate {
        id: PassageId(TurnId(1)),
        end: StreamTime::from_secs_f64(5.0),
        speaker_label: "Speaker 1".into(),
        text: "<ASK_TEXT>?".into(),
        is_you: false,
        check_ask: true,
        check_commitment: true,
    };
    let req_without_name = coach::build_request(std::slice::from_ref(&c1), &c1, None);
    let req_with_name = coach::build_request(std::slice::from_ref(&c1), &c1, Some("<USER_NAME>"));
    json!({
        "without_name": decision_hash_payload(&req_without_name),
        "with_name": decision_hash_payload(&req_with_name),
    })
}

fn probe_recall() -> Value {
    let candidates = vec![RecallItem {
        at: StreamTime::from_secs_f64(10.0),
        question: "<QUERY>".into(),
        excerpt: "<EXCERPT>".into(),
        source: RecallSource::File(PathBuf::new()),
        source_title: "<SOURCE_TITLE>".into(),
    }];
    let req = recall::build_verify_request("<LIVE_PASSAGE>", &candidates);
    decision_hash_payload(&req)
}

fn probe_live_speaker_names() -> Value {
    let lines = vec![
        "Speaker 1: <TURN_1>".to_string(),
        "Speaker 2: <TURN_2>".to_string(),
    ];
    let state = speaker_names::conversation_state(&lines);
    let unnamed = vec![
        (SpeakerId(0), "Speaker 1".to_string()),
        (SpeakerId(1), "Speaker 2".to_string()),
    ];
    let names = vec!["<CANDIDATE_NAME>".to_string()];
    let req = speaker_names::build_batch_request(&state, &unnamed, true, &names);
    decision_hash_payload(&req)
}

fn canonical_custom_format() -> CustomSummaryFormat {
    CustomSummaryFormat::new(
        "canonical-custom".into(),
        "<CUSTOM_FORMAT_NAME>",
        SummaryLength::Standard,
        "<CUSTOM_INSTRUCTIONS>",
        vec![CustomSection {
            title: "<SECTION_1>".into(),
            instructions: "<SECTION_1_INSTRUCTIONS>".into(),
        }],
        IncludedOutcomes::default(),
    )
}

fn canonical_post_meeting_probe() -> (
    SavedMeeting,
    Source,
    Vec<Outcome>,
    Written,
    Vec<SummarySection>,
) {
    let turns = vec![
        make_turn(1, Some(SpeakerId(0)), 2.0, 8.0, "<PASSAGE_1>"),
        make_turn(2, Some(SpeakerId(1)), 10.0, 16.0, "<PASSAGE_2>"),
    ];
    let meeting_type = MeetingType {
        look_for: vec![LookFor {
            name: "<LOOK_FOR_KIND>".into(),
            description: "<LOOK_FOR_DESC>".into(),
        }],
        ..MeetingType::default()
    };
    let brief = Brief {
        meeting_type,
        agenda: vec!["<AGENDA_1>".into()],
        open_loops: vec![LeftOpen {
            id: "L1".into(),
            kind: LoopKind::Question,
            text: "<OPEN_LOOP_1>".into(),
            raised: vec![StreamTime::from_secs_f64(2.0)],
        }],
        summary_format: SummaryFormat::Standard,
        ..Brief::default()
    };
    let notes = vec![Note {
        at: Some(StreamTime::from_secs_f64(12.0)),
        text: "<USER_NOTE_1>".into(),
    }];
    let saved = SavedMeeting {
        id: MeetingId::new(),
        origin: Origin::Attune,
        folder: PathBuf::new(),
        title: "<TITLE>".into(),
        location: "<LOCATION>".into(),
        context: "<CONTEXT>".into(),
        created_at: Timestamp::from_unix(0),
        status: Status::Final,
        turns,
        speaker_names: BTreeMap::new(),
        speaker_name_confidence: BTreeMap::new(),
        swift_turns: Vec::new(),
        language: Language::English,
        terms: Terms::parse("<TERM_1>"),
        topics: Vec::new(),
        map: MapDetails::default(),
        brief: brief.clone(),
        progress: None,
        summaries: Vec::new(),
        alerts: Vec::new(),
        alert_rules: Vec::new(),
        notes: notes.clone(),
        project: None,
        engines: None,
        pinned: false,
        archived: false,
        corrections: Vec::new(),
        recording: None,
        biometrics: None,
        sentiment: None,
    };
    let passages = saved.passages();
    let speakers = vec![SpeakerId(0), SpeakerId(1)];
    let mut legend_names = BTreeMap::new();
    legend_names.insert(SpeakerId(0), "<NAME_1>".to_string());
    legend_names.insert(SpeakerId(1), "<NAME_2>".to_string());
    let source = Source {
        title: saved.title.clone(),
        location: saved.location.clone(),
        context: saved.context.clone(),
        language: saved.language,
        terms: saved.terms.clone(),
        legend: prompts::legend(&speakers, &legend_names),
        passages,
        notes,
        brief,
        project_brief: None,
        sentiment: None,
    };
    let outcomes = vec![Outcome {
        id: None,
        kind: OutcomeKind::ActionItem,
        title: "<OUTCOME_1>".into(),
        owner: Some("{P1}".into()),
        due: Some(Due::Said("<DUE_1>".into())),
        evidence: vec![StreamTime::from_secs_f64(2.0)],
        done: false,
        removed: false,
        edited: false,
        suggested_title: None,
        suggested_kind: None,
        sent_to_reminders: None,
    }];
    let written = Written {
        outcomes: outcomes.clone(),
        title: None,
        missing: None,
        summary_failed: None,
        parts: Vec::new(),
    };
    let sections = vec![SummarySection {
        title: "Overview".into(),
        body: SectionBody::Written("<SUMMARY_OVERVIEW>".into()),
    }];
    (saved, source, outcomes, written, sections)
}

fn clone_source_with_format(source: &Source, format: SummaryFormat) -> Source {
    let mut brief = source.brief.clone();
    brief.summary_format = format;
    Source {
        title: source.title.clone(),
        location: source.location.clone(),
        context: source.context.clone(),
        language: source.language,
        terms: source.terms.clone(),
        legend: source.legend.clone(),
        passages: source.passages.clone(),
        notes: source.notes.clone(),
        brief,
        project_brief: source.project_brief.clone(),
        sentiment: source.sentiment.clone(),
    }
}

fn make_turn(id: u64, speaker: Option<SpeakerId>, start: f64, end: f64, text: &str) -> Turn {
    let words: Vec<LedgerWord> = text
        .split_whitespace()
        .enumerate()
        .map(|(i, w)| {
            let ws = start + (i as f64) * 0.1;
            LedgerWord {
                word: Word {
                    text: w.to_string(),
                    start: StreamTime::from_secs_f64(ws),
                    end: StreamTime::from_secs_f64((ws + 0.08).min(end)),
                    confidence: 1.0,
                },
                stability: Stability::Final,
            }
        })
        .collect();
    Turn {
        id: TurnId(id),
        speaker,
        words,
    }
}

// ---------------------------------------------------------------------------
// Hashing & serialization helpers
// ---------------------------------------------------------------------------

fn sha256_json(value: &Value) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn chat_hash_payload(req: &ChatRequest) -> Value {
    json!({
        "instructions": req.instructions,
        "input": req.input,
        "schema": req.schema,
        "max_tokens": req.max_tokens,
        "top_logprobs": req.top_logprobs,
        "thinking": req.thinking,
    })
}

fn decision_hash_payload(req: &DecisionRequest) -> Value {
    json!({
        "state": req.state,
        "questions": req.questions,
    })
}

fn insert_chat_task(
    tasks: &mut Map<String, Value>,
    name: &str,
    phase: &str,
    source: &str,
    req: &ChatRequest,
    hash_payload: &Value,
) {
    tasks.insert(
        name.into(),
        json!({
            "kind": "chat",
            "phase": phase,
            "source": source,
            "thinking": req.thinking,
            "has_schema": req.schema.is_some(),
            "max_tokens": req.max_tokens,
            "prompt_sha256": sha256_json(hash_payload),
        }),
    );
}

fn insert_decision_task(
    tasks: &mut Map<String, Value>,
    name: &str,
    source: &str,
    hash_payload: &Value,
    question_types: &[&str],
) {
    tasks.insert(
        name.into(),
        json!({
            "kind": "decision",
            "phase": "live",
            "source": source,
            "question_types": question_types,
            "prompt_sha256": sha256_json(hash_payload),
        }),
    );
}

fn chat_record(
    meeting_id: &str,
    task: &str,
    phase: &str,
    prompt_sha256: &str,
    req: &ChatRequest,
    meta: Value,
) -> Value {
    json!({
        "meeting_id": meeting_id,
        "task": task,
        "kind": "chat",
        "phase": phase,
        "prompt_sha256": prompt_sha256,
        "system": req.instructions,
        "user": req.input,
        "schema": req.schema,
        "thinking": req.thinking,
        "max_tokens": req.max_tokens,
        "meta": meta,
    })
}

fn decision_record(
    meeting_id: &str,
    task: &str,
    prompt_sha256: &str,
    req: &DecisionRequest,
    meta: Value,
) -> Value {
    json!({
        "meeting_id": meeting_id,
        "task": task,
        "kind": "decision",
        "phase": "live",
        "prompt_sha256": prompt_sha256,
        "state": req.state,
        "questions": req.questions,
        "meta": meta,
    })
}

// ---------------------------------------------------------------------------
// Input meeting parser (canonical meetings.jsonl + Attune fixtures)
// ---------------------------------------------------------------------------

struct RecallPairInput {
    alias: String,
    passage_text: String,
    candidates: Vec<RecallItem>,
}

struct AskQuestionInput {
    question: String,
    history: Vec<(String, String)>,
    sources: Vec<AskCitation>,
}

struct TopicProseWindowInput {
    mode: String,
    excerpts: Vec<String>,
}

struct PassageStateHint {
    topic_action: Option<String>,
    loop_kind: Option<String>,
    closes_alias: Option<String>,
    agenda: Option<String>,
    agenda_done: Vec<String>,
    decision: Option<bool>,
    action: Option<bool>,
    owner: Option<String>,
    wrap_up: Option<bool>,
}

impl PassageStateHint {
    fn from_item(item: &Value) -> Option<Self> {
        let topic_action = item["topic_action"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let loop_kind = item["loop"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let closes_alias = item["closes_alias"]
            .as_str()
            .or_else(|| item["closes"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let agenda = item["agenda"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let agenda_done: Vec<String> = item["agenda_done"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let decision = item["decision"].as_bool();
        let action = item["action"].as_bool();
        let owner = item["owner"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let wrap_up = item["wrap_up"].as_bool();
        if topic_action.is_none()
            && loop_kind.is_none()
            && closes_alias.is_none()
            && agenda.is_none()
            && agenda_done.is_empty()
            && decision.is_none()
            && action.is_none()
            && owner.is_none()
            && wrap_up.is_none()
        {
            None
        } else {
            Some(Self {
                topic_action,
                loop_kind,
                closes_alias,
                agenda,
                agenda_done,
                decision,
                action,
                owner,
                wrap_up,
            })
        }
    }
}

struct ParsedMeeting {
    id: String,
    language: Language,
    meeting_type: MeetingType,
    title: String,
    location: String,
    context: String,
    terms: Terms,
    user_name: Option<String>,
    speakers_ordered: Vec<SpeakerId>,
    speaker_names: BTreeMap<SpeakerId, String>,
    turns: Vec<Turn>,
    passages: Vec<Passage>,
    passage_aliases: Vec<String>,
    passage_hints: Vec<Option<PassageStateHint>>,
    notes: Vec<Note>,
    agenda: Vec<AgendaItem>,
    agenda_lines: Vec<String>,
    open_loops: Vec<LeftOpen>,
    alert_rules: Vec<Rule>,
    outcomes: Vec<Outcome>,
    summary_sections: Vec<SummarySection>,
    part_summaries: Vec<PartSummary>,
    custom_summary_format: Option<CustomSummaryFormat>,
    recall_pairs: Vec<RecallPairInput>,
    ask_questions: Vec<AskQuestionInput>,
    topic_prose_windows: Vec<TopicProseWindowInput>,
}

impl ParsedMeeting {
    fn from_json(v: &Value) -> Result<ParsedMeeting, String> {
        let id = v["id"].as_str().unwrap_or("meeting").to_string();
        let language = match v["language"].as_str().unwrap_or("en") {
            "da" | "Danish" | "danish" => Language::Danish,
            _ => Language::English,
        };
        let meeting_type = v["type"]
            .as_str()
            .and_then(|name| {
                MeetingType::built_in()
                    .into_iter()
                    .find(|t| t.name.eq_ignore_ascii_case(name))
            })
            .unwrap_or_default();
        let title = v["title"].as_str().unwrap_or("").to_string();
        let location = v["location"].as_str().unwrap_or("").to_string();
        let context = v["context"]
            .as_str()
            .or_else(|| v["description"].as_str())
            .unwrap_or("")
            .to_string();
        let terms = v["terms"].as_str().map(Terms::parse).unwrap_or_default();
        let user_name = v["user_name"]
            .as_str()
            .and_then(attune_core::coach::normalize_user_name);

        // Parse speakers map (supports {"P1": "Anna"} and {"Speaker 1": "Wendeline"}).
        let mut speaker_names: BTreeMap<SpeakerId, String> = BTreeMap::new();
        let mut key_to_id: BTreeMap<String, SpeakerId> = BTreeMap::new();
        if let Some(obj) = v["speakers"].as_object() {
            for (k, val) in obj {
                let sid = parse_speaker_key(k, key_to_id.len() as u32);
                key_to_id.insert(k.clone(), sid);
                if let Some(name) = val.as_str()
                    && !name.trim().is_empty()
                {
                    speaker_names.insert(sid, name.trim().to_string());
                }
            }
        }

        // Parse passages or turns.
        let raw_items = v["passages"]
            .as_array()
            .or_else(|| v["turns"].as_array())
            .ok_or_else(|| format!("meeting '{id}' has neither 'passages' nor 'turns'"))?;

        let mut turns = Vec::with_capacity(raw_items.len());
        let mut passages = Vec::with_capacity(raw_items.len());
        let mut passage_aliases = Vec::with_capacity(raw_items.len());
        let mut passage_hints = Vec::with_capacity(raw_items.len());
        let mut alias_to_text: BTreeMap<String, String> = BTreeMap::new();
        let mut cursor_s = 2.0_f64;

        for item in raw_items {
            let text = item["text"].as_str().unwrap_or("").trim();
            if text.is_empty() {
                continue;
            }
            let spk_raw = item["speaker"].as_str().unwrap_or("P1");
            let sid = if let Some(&existing) = key_to_id.get(spk_raw) {
                existing
            } else {
                let sid = parse_speaker_key(spk_raw, key_to_id.len() as u32);
                key_to_id.insert(spk_raw.to_string(), sid);
                sid
            };
            let start_s = item["start_s"]
                .as_f64()
                .or_else(|| item["start"].as_f64())
                .unwrap_or(cursor_s);
            let dur = (text.split_whitespace().count() as f64 * 0.45).max(2.0);
            let end_s = item["end_s"]
                .as_f64()
                .or_else(|| item["end"].as_f64())
                .unwrap_or(start_s + dur)
                .max(start_s + 0.5);
            cursor_s = end_s + 0.5;

            let idx = turns.len();
            let turn = make_turn((idx + 1) as u64, Some(sid), start_s, end_s, text);
            let passage = Passage {
                id: PassageId(turn.id),
                start: turn.start(),
                end: turn.end(),
                speaker: turn.speaker,
                turns: vec![turn.id],
                final_text: text.to_string(),
                draft_text: String::new(),
            };
            let raw_alias = item["alias"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| format!("p{}", idx + 1));
            if let Some(a) = item["alias"].as_str() {
                alias_to_text.insert(a.to_string(), text.to_string());
            }
            alias_to_text.insert(format!("p{}", idx + 1), text.to_string());
            alias_to_text.insert(format!("t{}", idx + 1), text.to_string());
            turns.push(turn);
            passages.push(passage);
            passage_aliases.push(raw_alias);
            passage_hints.push(PassageStateHint::from_item(item));
        }

        let mut speakers_ordered: Vec<SpeakerId> = key_to_id.values().copied().collect();
        speakers_ordered.sort_by_key(|s| {
            if *s == SpeakerId::YOU {
                0
            } else {
                u64::from(s.0) + 1
            }
        });
        speakers_ordered.dedup();

        // Notes.
        let mut notes = Vec::new();
        if let Some(arr) = v["notes"].as_array() {
            for n in arr {
                let text = n["text"].as_str().unwrap_or("").trim();
                if !text.is_empty() {
                    notes.push(Note {
                        at: n["at_s"]
                            .as_f64()
                            .or_else(|| n["at"].as_f64())
                            .map(StreamTime::from_secs_f64),
                        text: text.to_string(),
                    });
                }
            }
        }

        // Agenda.
        let mut agenda_drafts = Vec::new();
        let mut agenda_lines = Vec::new();
        if let Some(arr) = v["agenda"].as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    agenda_drafts.push((s.to_string(), String::new()));
                    agenda_lines.push(s.to_string());
                } else if let Some(topic) = item["topic"].as_str() {
                    let done = item["done_when"].as_str().unwrap_or("").to_string();
                    agenda_drafts.push((topic.to_string(), done));
                    agenda_lines.push(topic.to_string());
                }
            }
        }
        let agenda = AgendaItem::agenda(&agenda_drafts);

        // Open loops.
        let mut open_loops = Vec::new();
        if let Some(arr) = v["open_loops"].as_array() {
            for (i, lp) in arr.iter().enumerate() {
                let lid = lp["id"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| format!("L{}", i + 1));
                let kind = match lp["kind"].as_str().unwrap_or("question") {
                    "disagreement" => LoopKind::Disagreement,
                    "parked" => LoopKind::Parked,
                    _ => LoopKind::Question,
                };
                let text = lp["text"].as_str().unwrap_or("").trim().to_string();
                let mut raised = Vec::new();
                if let Some(t_arr) = lp["turns"].as_array() {
                    for t in t_arr {
                        if let Some(ts) = t.as_str()
                            && let Ok(n) = ts.trim_start_matches('t').parse::<usize>()
                            && n >= 1
                            && let Some(p) = passages.get(n - 1)
                        {
                            raised.push(p.start);
                        }
                    }
                }
                if raised.is_empty()
                    && let Some(first) = passages.first()
                {
                    raised.push(first.start);
                }
                if !text.is_empty() {
                    open_loops.push(LeftOpen {
                        id: lid,
                        kind,
                        text,
                        raised,
                    });
                }
            }
        }

        // Alert rules: explicit `alert_rules` if provided, else the meeting type's rules.
        let mut alert_rules = Vec::new();
        if let Some(arr) = v["alert_rules"].as_array() {
            for (i, r) in arr.iter().enumerate() {
                if let Some(when) = r.as_str() {
                    alert_rules.push(Rule::new(&format!("Rule {}", i + 1), when, Level::Normal));
                } else if let Some(when) = r["when"].as_str() {
                    let name = r["name"].as_str().unwrap_or("Rule");
                    alert_rules.push(Rule::new(name, when, Level::Normal));
                }
            }
        } else {
            alert_rules = meeting_type.alert_rules.clone();
        }

        // Optional pre-extracted outcomes (used by summary / title / parts_merge).
        let mut outcomes = Vec::new();
        if let Some(arr) = v["outcomes"].as_array() {
            for o in arr {
                let title = o["title"].as_str().unwrap_or("").trim().to_string();
                if title.is_empty() {
                    continue;
                }
                let kind = match o["kind"].as_str().unwrap_or("action_item") {
                    "decision" => OutcomeKind::Decision,
                    "open_question" => OutcomeKind::OpenQuestion,
                    "risk" => OutcomeKind::Risk,
                    "action_item" => OutcomeKind::ActionItem,
                    other => OutcomeKind::Custom(other.to_string()),
                };
                let owner = o["owner"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let due = o["due_date"]
                    .as_str()
                    .or_else(|| o["due"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| Due::Said(s.to_string()));
                let mut evidence = Vec::new();
                if let Some(t_arr) = o["turns"].as_array() {
                    for t in t_arr {
                        if let Some(ts) = t.as_str()
                            && let Ok(n) = ts.trim_start_matches('t').parse::<usize>()
                            && n >= 1
                            && let Some(p) = passages.get(n - 1)
                        {
                            evidence.push(p.start);
                        }
                    }
                }
                if evidence.is_empty() {
                    evidence.push(passages.first().map_or(StreamTime::ZERO, |p| p.start));
                }
                outcomes.push(Outcome {
                    id: None,
                    kind,
                    title,
                    owner,
                    due,
                    evidence,
                    done: false,
                    removed: false,
                    edited: false,
                    suggested_title: None,
                    suggested_kind: None,
                    sent_to_reminders: None,
                });
            }
        }

        // Optional summary Markdown (used by synthesis_title).
        let summary_sections = parse_summary_sections(&v["summary"]);

        // Optional part summaries (used by synthesis_summary_from_parts).
        let mut part_summaries = Vec::new();
        if let Some(arr) = v["part_summaries"].as_array() {
            for ps in arr {
                if let Some(text) = ps["text"].as_str() {
                    part_summaries.push(PartSummary {
                        from: StreamTime::from_secs_f64(ps["from_s"].as_f64().unwrap_or(0.0)),
                        text: text.to_string(),
                    });
                }
            }
        }

        // Optional custom summary format.
        let custom_summary_format = v.get("custom_summary_format").and_then(|cf| {
            let name = cf["name"].as_str()?;
            let secs: Vec<CustomSection> = cf["sections"]
                .as_array()?
                .iter()
                .filter_map(|s| {
                    Some(CustomSection {
                        title: s["title"].as_str()?.to_string(),
                        instructions: s["instructions"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect();
            let length = match cf["length"].as_str().unwrap_or("standard") {
                "short" | "brief" => SummaryLength::Brief,
                "detailed" => SummaryLength::Detailed,
                _ => SummaryLength::Standard,
            };
            Some(CustomSummaryFormat::new(
                cf["id"].as_str().unwrap_or("custom").to_string(),
                name,
                length,
                cf["instructions"].as_str().unwrap_or(""),
                secs,
                IncludedOutcomes::default(),
            ))
        });

        // Optional recall pairs.
        let mut recall_pairs = Vec::new();
        if let Some(arr) = v["recall_pairs"].as_array() {
            for rp in arr {
                let alias = rp["alias"].as_str().unwrap_or("p1").to_string();
                let passage_text = rp["passage_text"]
                    .as_str()
                    .map(String::from)
                    .or_else(|| alias_to_text.get(&alias).cloned())
                    .unwrap_or_default();
                if passage_text.is_empty() {
                    continue;
                }
                let candidates: Vec<RecallItem> = rp["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| {
                        Some(RecallItem {
                            at: StreamTime::ZERO,
                            question: String::new(),
                            excerpt: c["excerpt"].as_str()?.trim().to_string(),
                            source: RecallSource::File(PathBuf::new()),
                            source_title: c["source_title"].as_str()?.trim().to_string(),
                        })
                    })
                    .collect();
                if !candidates.is_empty() {
                    recall_pairs.push(RecallPairInput {
                        alias,
                        passage_text,
                        candidates,
                    });
                }
            }
        }

        // Optional Ask questions.
        let mut ask_questions = Vec::new();
        if let Some(arr) = v["ask_questions"].as_array() {
            for aq in arr {
                let Some(question) = aq["question"].as_str() else {
                    continue;
                };
                let history: Vec<(String, String)> = aq["history"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|h| {
                        Some((
                            h["user"].as_str()?.to_string(),
                            h["assistant"].as_str()?.to_string(),
                        ))
                    })
                    .collect();
                let sources: Vec<AskCitation> = aq["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        Some(AskCitation {
                            index: s["index"].as_u64().map_or(i + 1, |n| n as usize),
                            meeting: None,
                            source_title: s["source_title"].as_str().unwrap_or("Meeting").into(),
                            passage: None,
                            at: s["at_s"].as_f64().map(StreamTime::from_secs_f64),
                            speaker: s["speaker"].as_str().map(String::from),
                            excerpt: s["excerpt"].as_str()?.to_string(),
                        })
                    })
                    .collect();
                ask_questions.push(AskQuestionInput {
                    question: question.to_string(),
                    history,
                    sources,
                });
            }
        }

        // Optional explicit topic prose windows.
        let mut topic_prose_windows = Vec::new();
        if let Some(arr) = v["topic_prose_windows"].as_array() {
            for w in arr {
                let Some(mode) = w["mode"].as_str() else {
                    continue;
                };
                let excerpts: Vec<String> = w["excerpts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
                if !excerpts.is_empty() {
                    topic_prose_windows.push(TopicProseWindowInput {
                        mode: mode.to_string(),
                        excerpts,
                    });
                }
            }
        }

        Ok(ParsedMeeting {
            id,
            language,
            meeting_type,
            title,
            location,
            context,
            terms,
            user_name,
            speakers_ordered,
            speaker_names,
            turns,
            passages,
            passage_aliases,
            passage_hints,
            notes,
            agenda,
            agenda_lines,
            open_loops,
            alert_rules,
            outcomes,
            summary_sections,
            part_summaries,
            custom_summary_format,
            recall_pairs,
            ask_questions,
            topic_prose_windows,
        })
    }

    fn speaker_display(&self, id: SpeakerId) -> String {
        self.speaker_names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    fn to_source(&self, summary_format: SummaryFormat) -> Source {
        let brief = Brief {
            meeting_type: self.meeting_type.clone(),
            agenda: self.agenda_lines.clone(),
            open_loops: self.open_loops.clone(),
            summary_format,
            ..Brief::default()
        };
        Source {
            title: self.title.clone(),
            location: self.location.clone(),
            context: self.context.clone(),
            language: self.language,
            terms: self.terms.clone(),
            legend: prompts::legend(&self.speakers_ordered, &self.speaker_names),
            passages: self.passages.clone(),
            notes: self.notes.clone(),
            brief,
            project_brief: None,
            sentiment: None,
        }
    }

    fn to_saved_meeting(&self, include_speaker_names: bool) -> SavedMeeting {
        SavedMeeting {
            id: MeetingId::new(),
            origin: Origin::Attune,
            folder: PathBuf::new(),
            title: self.title.clone(),
            location: self.location.clone(),
            context: self.context.clone(),
            created_at: Timestamp::from_unix(0),
            status: Status::Final,
            turns: self.turns.clone(),
            speaker_names: if include_speaker_names {
                self.speaker_names.clone()
            } else {
                BTreeMap::new()
            },
            speaker_name_confidence: BTreeMap::new(),
            swift_turns: Vec::new(),
            language: self.language,
            terms: self.terms.clone(),
            topics: Vec::new(),
            map: MapDetails::default(),
            brief: Brief {
                meeting_type: self.meeting_type.clone(),
                agenda: self.agenda_lines.clone(),
                open_loops: self.open_loops.clone(),
                summary_format: SummaryFormat::Standard,
                ..Brief::default()
            },
            progress: None,
            summaries: Vec::new(),
            alerts: Vec::new(),
            alert_rules: self.alert_rules.clone(),
            notes: self.notes.clone(),
            project: None,
            engines: None,
            pinned: false,
            archived: false,
            corrections: Vec::new(),
            recording: None,
            biometrics: None,
            sentiment: None,
        }
    }
}

fn parse_speaker_key(key: &str, fallback: u32) -> SpeakerId {
    if key.eq_ignore_ascii_case("you") {
        return SpeakerId::YOU;
    }
    let digits = key
        .strip_prefix("Speaker ")
        .or_else(|| key.strip_prefix('P'))
        .or_else(|| key.strip_prefix('S'));
    if let Some(d) = digits
        && let Ok(n) = d.trim().parse::<u32>()
        && n >= 1
    {
        return SpeakerId(n - 1);
    }
    SpeakerId(fallback)
}

fn parse_summary_sections(v: &Value) -> Vec<SummarySection> {
    if let Some(md) = v.as_str() {
        let mut sections = Vec::new();
        let mut current_title: Option<String> = None;
        let mut current_body: Vec<&str> = Vec::new();
        for line in md.lines() {
            if let Some(heading) = line.strip_prefix("## ") {
                if let Some(title) = current_title.take() {
                    sections.push(SummarySection {
                        title,
                        body: SectionBody::Written(current_body.join("\n").trim().to_string()),
                    });
                    current_body.clear();
                }
                current_title = Some(heading.trim().to_string());
            } else {
                current_body.push(line);
            }
        }
        if let Some(title) = current_title {
            sections.push(SummarySection {
                title,
                body: SectionBody::Written(current_body.join("\n").trim().to_string()),
            });
        } else if !md.trim().is_empty() {
            sections.push(SummarySection {
                title: "Summary".into(),
                body: SectionBody::Written(md.trim().to_string()),
            });
        }
        return sections;
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn manifest_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("prompt_manifest.json")
    }

    #[test]
    fn prompt_manifest_is_up_to_date() {
        let path = manifest_path();
        let expected = build_manifest();
        let disk_raw = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "missing {}: {e}\nRun: {UPDATE_MANIFEST_CMD}",
                path.display()
            )
        });
        let disk: Value = serde_json::from_str(&disk_raw).unwrap_or_else(|e| {
            panic!(
                "invalid JSON in {}: {e}\nRun: {UPDATE_MANIFEST_CMD}",
                path.display()
            )
        });
        if disk != expected {
            let mut diffs = Vec::new();
            let empty = Map::new();
            let old_tasks = disk["tasks"].as_object().unwrap_or(&empty);
            let new_tasks = expected["tasks"].as_object().unwrap_or(&empty);
            let all_keys: BTreeSet<&String> = old_tasks.keys().chain(new_tasks.keys()).collect();
            for key in all_keys {
                match (old_tasks.get(key), new_tasks.get(key)) {
                    (None, Some(_)) => diffs.push(format!("  + {key} (added)")),
                    (Some(_), None) => diffs.push(format!("  - {key} (removed)")),
                    (Some(a), Some(b)) if a != b => diffs.push(format!(
                        "  ~ {key}: {} -> {}",
                        a["prompt_sha256"].as_str().unwrap_or("?"),
                        b["prompt_sha256"].as_str().unwrap_or("?"),
                    )),
                    _ => {}
                }
            }
            panic!(
                "prompt_manifest.json is out of date:\n{}\n\nUpdate it with:\n  {UPDATE_MANIFEST_CMD}\n",
                diffs.join("\n")
            );
        }
    }

    /// Scans `crates/attune-agents/src/` (outside `#[cfg(test)]` and
    /// infrastructure files) for every `ChatRequest` and `DecisionRequest`
    /// construction site and verifies every file and site count is covered by
    /// the prompt manifest.
    #[test]
    fn every_request_builder_is_covered_by_prompt_manifest() {
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        files.sort();

        // Infrastructure modules that wrap/transport requests rather than define
        // model tasks, plus this exporter itself.
        let infrastructure: BTreeSet<&str> = [
            "crates/attune-agents/src/batch.rs",
            "crates/attune-agents/src/client.rs",
            "crates/attune-agents/src/prompt_export.rs",
        ]
        .into_iter()
        .collect();

        // Expected non-test request-construction counts per source file.
        // Adding a new model task in a new or existing file fails this test
        // until the task is registered in `prompt_export::build_manifest`.
        let expected_sites: BTreeMap<&str, usize> = BTreeMap::from([
            ("crates/attune-agents/src/alerts.rs", 1),
            ("crates/attune-agents/src/ask.rs", 1),
            ("crates/attune-agents/src/coach.rs", 1),
            ("crates/attune-agents/src/live_map/decision.rs", 6),
            ("crates/attune-agents/src/mapper/saved.rs", 1),
            ("crates/attune-agents/src/recall.rs", 1),
            ("crates/attune-agents/src/sentiment.rs", 1),
            ("crates/attune-agents/src/speaker_names.rs", 1),
            ("crates/attune-agents/src/synthesis/outcomes.rs", 1),
            ("crates/attune-agents/src/synthesis/parts.rs", 1),
            ("crates/attune-agents/src/synthesis/speaker_names.rs", 1),
            ("crates/attune-agents/src/synthesis/summary.rs", 1),
            ("crates/attune-agents/src/synthesis/title.rs", 1),
        ]);

        let mut actual_sites: BTreeMap<String, usize> = BTreeMap::new();
        for path in &files {
            let rel = format!(
                "crates/attune-agents/src/{}",
                path.strip_prefix(&src_dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            );
            if infrastructure.contains(rel.as_str()) {
                continue;
            }
            let content = std::fs::read_to_string(path).unwrap();
            let count = count_non_test_request_constructions(&content);
            if count > 0 {
                actual_sites.insert(rel, count);
            }
        }

        let expected_owned: BTreeMap<String, usize> = expected_sites
            .iter()
            .map(|(k, v)| ((*k).to_string(), *v))
            .collect();
        assert_eq!(
            actual_sites, expected_owned,
            "Model request construction sites changed without updating prompt_export.rs!\n\
             Register any new task in `prompt_export::build_manifest`, update `expected_sites`, \
             and run:\n  {UPDATE_MANIFEST_CMD}"
        );

        // Also verify every file in `expected_sites` is referenced by at least one manifest task.
        let manifest = build_manifest();
        let manifest_sources: BTreeSet<String> = manifest["tasks"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(|v| v["source"].as_str().map(String::from))
            .collect();
        for file in expected_sites.keys() {
            assert!(
                manifest_sources.contains(*file),
                "source file {file} constructs a model request but has no task in prompt_manifest.json"
            );
        }
    }

    #[test]
    fn manifest_hashes_do_not_depend_on_meeting_content() {
        let m1 = json!({
            "id": "m-alpha",
            "language": "en",
            "type": "Sales call",
            "speakers": {"P1": "Alice", "P2": "Bob"},
            "passages": [
                {"turn": 1, "start_s": 1.0, "speaker": "P1", "text": "Hello Bob, let us review pricing."},
                {"turn": 2, "start_s": 5.0, "speaker": "P2", "text": "Sounds good, I will send the quote Friday."}
            ]
        });
        let m2 = json!({
            "id": "m-beta",
            "language": "da",
            "type": "General",
            "speakers": {"P1": "Søren", "P2": "Mette"},
            "passages": [
                {"turn": 1, "start_s": 2.0, "speaker": "P1", "text": "Hej Mette, vi skal beslutte lanceringen."},
                {"turn": 2, "start_s": 8.0, "speaker": "P2", "text": "Jeg tager kontakt til drift i morgen."}
            ]
        });
        let r1 = export_meeting(&m1, &ExportOptions::default()).unwrap();
        let r2 = export_meeting(&m2, &ExportOptions::default()).unwrap();
        let hashes = task_hashes();
        for rec in r1.iter().chain(r2.iter()) {
            let task = rec["task"].as_str().unwrap();
            assert_eq!(
                rec["prompt_sha256"].as_str().unwrap(),
                hashes[task],
                "task {task} hash drifted from manifest"
            );
        }
    }

    #[test]
    fn exported_requests_equal_app_builders() {
        let meeting = json!({
            "id": "verify-eq",
            "language": "en",
            "type": "Sales call",
            "context": "Quarterly renewal call.",
            "speakers": {"P1": "Anna", "P2": "Mads"},
            "passages": [
                {"turn": 1, "start_s": 2.0, "speaker": "P1", "text": "Can we agree on a 10 percent discount?"},
                {"turn": 2, "start_s": 8.0, "speaker": "P2", "text": "I need to involve our CFO before signing."}
            ],
            "notes": [{"at_s": 10.0, "text": "Send revised proposal Monday"}],
            "outcomes": [{"kind": "action_item", "title": "Send revised proposal", "owner": "{P1}", "turns": ["n1"]}],
            "summary": "## Overview\nDiscussed renewal pricing.\n\n## Key takeaways\n- CFO sign-off needed.",
            "ask_questions": [{
                "question": "Who needs to sign off?",
                "history": [],
                "sources": [{"index": 1, "source_title": "Renewal", "at_s": 8.0, "speaker": "Mads", "excerpt": "I need to involve our CFO before signing."}]
            }]
        });

        let parsed = ParsedMeeting::from_json(&meeting).unwrap();

        // 1. Live task: live_alerts
        let opts_alerts = ExportOptions {
            tasks: BTreeSet::from(["live_alerts".into()]),
            model: None,
        };
        let exported_alerts = export_meeting(&meeting, &opts_alerts).unwrap();
        assert_eq!(exported_alerts.len(), 2);
        let k0 = alerts::Known {
            id: parsed.passages[0].id,
            start: parsed.passages[0].start,
            end: parsed.passages[0].end,
            speaker: parsed.passages[0].speaker,
            text: parsed.passages[0].text(),
        };
        let k1 = alerts::Known {
            id: parsed.passages[1].id,
            start: parsed.passages[1].start,
            end: parsed.passages[1].end,
            speaker: parsed.passages[1].speaker,
            text: parsed.passages[1].text(),
        };
        let direct_alert = alerts::build_request(&[&k0], &k1, &parsed.alert_rules);
        assert_eq!(exported_alerts[1]["state"], direct_alert.state);
        assert_eq!(
            exported_alerts[1]["questions"],
            Value::Object(direct_alert.questions)
        );

        // 2. Post-meeting task: synthesis_outcomes
        let opts_out = ExportOptions {
            tasks: BTreeSet::from(["synthesis_outcomes".into()]),
            model: None,
        };
        let exported_out = export_meeting(&meeting, &opts_out).unwrap();
        assert_eq!(exported_out.len(), 1);
        let direct_out = synthesis::outcomes::request(
            &parsed.to_source(SummaryFormat::Standard),
            BuiltInModel::Gemma4E4B,
        );
        assert_eq!(exported_out[0]["system"], direct_out.instructions);
        assert_eq!(exported_out[0]["user"], direct_out.input);
        assert_eq!(exported_out[0]["schema"], direct_out.schema.unwrap());
        assert_eq!(exported_out[0]["thinking"], direct_out.thinking);

        // 3. Post-meeting task with thinking: ask
        let opts_ask = ExportOptions {
            tasks: BTreeSet::from(["ask".into()]),
            model: None,
        };
        let exported_ask = export_meeting(&meeting, &opts_ask).unwrap();
        assert_eq!(exported_ask.len(), 1);
        assert_eq!(exported_ask[0]["thinking"], true);
    }

    #[test]
    fn stateful_multi_passage_meeting_emits_open_items_closes_agenda_done_and_owner() {
        let meeting = json!({
            "id": "stateful-live-map-test",
            "language": "en",
            "type": "Team sync",
            "speakers": {"P1": "Nora", "P2": "Bram"},
            "agenda": [
                {"id": "A1", "topic": "Warehouse sensor rollout", "done_when": "the team settles the deployment window"}
            ],
            "passages": [
                {
                    "alias": "p1",
                    "start_s": 2.0,
                    "speaker": "P1",
                    "text": "Let us review the warehouse sensor rollout first. Do the cold-storage units need shielded cabling before installation?",
                    "topic_action": "new",
                    "loop": "question",
                    "agenda": "A1",
                    "agenda_done": [],
                    "decision": false,
                    "action": false,
                    "wrap_up": false
                },
                {
                    "alias": "p2",
                    "start_s": 14.0,
                    "speaker": "P2",
                    "text": "Yes, facilities confirmed the cold-storage units already have shielded conduit installed, so we can deploy next Tuesday.",
                    "topic_action": "continue",
                    "loop": "none",
                    "closes_alias": "p1",
                    "agenda": "A1",
                    "agenda_done": ["A1"],
                    "decision": true,
                    "action": false,
                    "wrap_up": false
                },
                {
                    "alias": "p3",
                    "start_s": 26.0,
                    "speaker": "P2",
                    "text": "I will send the updated Tuesday installation checklist to the warehouse floor leads this afternoon.",
                    "topic_action": "continue",
                    "loop": "none",
                    "agenda": "none",
                    "agenda_done": [],
                    "decision": false,
                    "action": true,
                    "owner": "S2",
                    "wrap_up": false
                }
            ]
        });

        let opts = ExportOptions {
            tasks: BTreeSet::from([
                "live_map_topic".into(),
                "live_map_loop".into(),
                "live_map_closes".into(),
                "live_map_agenda".into(),
                "live_map_outcomes".into(),
            ]),
            model: None,
        };
        let recs = export_meeting(&meeting, &opts).unwrap();

        // 1. Real OPEN ITEMS: appears in state on p2 and triggers live_map_closes with L1.
        let closes: Vec<&Value> = recs
            .iter()
            .filter(|r| r["task"] == "live_map_closes")
            .collect();
        assert!(
            !closes.is_empty(),
            "expected live_map_closes record when an earlier passage opened a loop"
        );
        let p2_closes = closes
            .iter()
            .find(|r| r["meta"]["passage"] == "p2")
            .expect("expected live_map_closes on p2");
        assert!(
            p2_closes["state"]
                .as_str()
                .unwrap_or("")
                .contains("OPEN ITEMS:"),
            "expected OPEN ITEMS: in p2 state, got: {}",
            p2_closes["state"]
        );
        assert!(
            p2_closes["questions"]["closes"]["criteria"]
                .as_object()
                .is_some_and(|c| c.contains_key("L1") && c.contains_key("none")),
            "expected L1 and none in closes criteria"
        );
        assert_eq!(p2_closes["meta"]["open_loop_aliases"]["L1"], "p1");

        // 2. Agenda transitions to discussed and emits done_A1 (agenda_done).
        let has_done_a1 = recs.iter().any(|r| {
            r["task"] == "live_map_agenda"
                && r["questions"]
                    .as_object()
                    .is_some_and(|q| q.contains_key("done_A1"))
        });
        assert!(
            has_done_a1,
            "expected done_A1 question inside live_map_agenda"
        );

        // 3. Action=true on p3 triggers follow-up owner question.
        let p3_owner = recs.iter().find(|r| {
            r["task"] == "live_map_outcomes"
                && r["meta"]["passage"] == "p3"
                && r["questions"]
                    .as_object()
                    .is_some_and(|q| q.contains_key("owner"))
        });
        assert!(
            p3_owner.is_some(),
            "expected owner follow-up question on p3"
        );

        // 4. Multi-passage topic continuity: p3 should still see T1 (not T1..T3).
        let p3_topic = recs
            .iter()
            .find(|r| r["task"] == "live_map_topic" && r["meta"]["passage"] == "p3")
            .expect("expected live_map_topic on p3");
        let topic_criteria = p3_topic["questions"]["topic"]["criteria"]
            .as_object()
            .unwrap();
        assert!(topic_criteria.contains_key("T1"));
        assert!(
            !topic_criteria.contains_key("T2"),
            "continued passages must not open spurious T2/T3 topics: {topic_criteria:?}"
        );
    }

    #[test]
    fn live_coach_exports_with_and_without_user_name() {
        let base_meeting = json!({
            "id": "coach-name-test",
            "language": "en",
            "speakers": {"You": "You", "P1": "Mads"},
            "passages": [
                {"turn": 1, "start_s": 1.0, "speaker": "You", "text": "I will send the updated deck over."},
                {"turn": 2, "start_s": 5.0, "speaker": "P1", "text": "Anna, can you send the deck?"}
            ]
        });
        let named_meeting = json!({
            "id": "coach-name-test",
            "language": "en",
            "user_name": "  Anna  ",
            "speakers": {"You": "You", "P1": "Mads"},
            "passages": [
                {"turn": 1, "start_s": 1.0, "speaker": "You", "text": "I will send the updated deck over."},
                {"turn": 2, "start_s": 5.0, "speaker": "P1", "text": "Anna, can you send the deck?"}
            ]
        });
        let blank_meeting = json!({
            "id": "coach-name-test",
            "language": "en",
            "user_name": "   ",
            "speakers": {"You": "You", "P1": "Mads"},
            "passages": [
                {"turn": 1, "start_s": 1.0, "speaker": "You", "text": "I will send the updated deck over."},
                {"turn": 2, "start_s": 5.0, "speaker": "P1", "text": "Anna, can you send the deck?"}
            ]
        });
        let opts = ExportOptions {
            tasks: BTreeSet::from(["live_coach".into()]),
            model: None,
        };

        let without = export_meeting(&base_meeting, &opts).unwrap();
        let with = export_meeting(&named_meeting, &opts).unwrap();
        let blank = export_meeting(&blank_meeting, &opts).unwrap();

        assert_eq!(without.len(), 2);
        assert_eq!(with.len(), 2);
        assert_eq!(blank, without, "blank user_name matches omitted user_name");

        // Passage 1: dateless_commitment is unchanged with or without user_name.
        assert_eq!(with[0]["state"], without[0]["state"]);
        assert_eq!(with[0]["questions"], without[0]["questions"]);

        // Passage 2: asked_you includes the user's name only when set.
        assert_eq!(with[1]["state"], without[1]["state"]);
        assert_eq!(
            without[1]["questions"]["asked_you"]["instructions"],
            "In the conversation above, is Mads asking You a direct, non-rhetorical question (\"Anna, can you send the deck?\") that expects You to respond?"
        );
        assert_eq!(
            with[1]["questions"]["asked_you"]["instructions"],
            "You are Anna. In the conversation above, is Mads asking You a direct, non-rhetorical question (\"Anna, can you send the deck?\") that expects You to respond?"
        );
        assert_eq!(without[1]["meta"].get("user_name"), None);
        assert_eq!(with[1]["meta"]["user_name"], "Anna");
    }

    #[test]
    fn live_map_owner_exports_confirmed_names_only_in_owner_criteria() {
        let base_passages = json!([
            {
                "alias": "p1",
                "start_s": 2.0,
                "speaker": "You",
                "text": "Let us review the Q2 rollout checklist together today.",
                "topic_action": "new",
                "loop": "none",
                "decision": false,
                "action": false,
                "wrap_up": false
            },
            {
                "alias": "p2",
                "start_s": 10.0,
                "speaker": "Speaker 1",
                "text": "Liam, can you email the vendor about the renewed SLA terms tomorrow?",
                "topic_action": "continue",
                "loop": "none",
                "decision": false,
                "action": true,
                "owner": "You",
                "wrap_up": false
            }
        ]);
        let unnamed = json!({
            "id": "owner-names-test",
            "language": "en",
            "type": "Team sync",
            "passages": base_passages,
        });
        let named = json!({
            "id": "owner-names-test",
            "language": "en",
            "type": "Team sync",
            "speakers": {"You": "Liam", "Speaker 1": "Marcus"},
            "passages": base_passages,
        });
        let opts = ExportOptions {
            tasks: BTreeSet::from([
                "live_map_topic".into(),
                "live_map_loop".into(),
                "live_map_outcomes".into(),
            ]),
            model: None,
        };
        let recs_unnamed = export_meeting(&unnamed, &opts).unwrap();
        let recs_named = export_meeting(&named, &opts).unwrap();
        assert_eq!(recs_unnamed.len(), recs_named.len());

        // Non-owner records and every `state` string stay byte-identical.
        for (u, n) in recs_unnamed.iter().zip(recs_named.iter()) {
            assert_eq!(u["state"], n["state"]);
            if !u["questions"]
                .as_object()
                .is_some_and(|q| q.contains_key("owner"))
            {
                assert_eq!(u["questions"], n["questions"]);
            }
        }

        let u_owner = recs_unnamed
            .iter()
            .find(|r| {
                r["questions"]
                    .as_object()
                    .is_some_and(|q| q.contains_key("owner"))
            })
            .expect("unnamed owner record");
        let n_owner = recs_named
            .iter()
            .find(|r| {
                r["questions"]
                    .as_object()
                    .is_some_and(|q| q.contains_key("owner"))
            })
            .expect("named owner record");

        assert_eq!(u_owner["questions"]["owner"]["criteria"]["S0"], "You");
        assert_eq!(u_owner["questions"]["owner"]["criteria"]["S1"], "Speaker 1");
        assert_eq!(
            n_owner["questions"]["owner"]["criteria"]["S0"],
            "Liam (You)"
        );
        assert_eq!(
            n_owner["questions"]["owner"]["criteria"]["S1"],
            "Marcus (Speaker 1)"
        );
    }

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn count_non_test_request_constructions(src: &str) -> usize {
        // Stop at the first `#[cfg(test)]` module (every file in attune-agents
        // places unit tests at the bottom under `#[cfg(test)]`).
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let mut count = 0;
        for line in prod.lines() {
            let code = line.split("//").next().unwrap_or("");
            count += code.matches("ChatRequest::new(").count();
            count += code.matches("DecisionRequest::new(").count();
            // Match struct literals (`ChatRequest {` / `DecisionRequest {`)
            // without counting return-type annotations (`-> ChatRequest {`).
            for literal in ["ChatRequest {", "DecisionRequest {"] {
                let mut rest = code;
                while let Some(pos) = rest.find(literal) {
                    let before = rest[..pos].trim_end();
                    if !before.ends_with("->") {
                        count += 1;
                    }
                    rest = &rest[pos + literal.len()..];
                }
            }
        }
        count
    }
}
