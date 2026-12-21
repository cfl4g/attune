//! Map Meeting on the real built-in language model: an eval meeting
//! (`tests/fixtures/README.md`) saved as a finished meeting no Live Map
//! heard, its outcomes written (none), then mapped as the Map tab's button
//! maps it (`MeetingMapper`). Prints how far it came and when, the map it
//! saved (topics, loops, the agenda's progress) beside the meeting's
//! answer key, and that the transcript and outcomes are as they were.
//!
//! ```sh
//! ATTUNE_LLAMA_SERVER=/path/to/llama-server cargo run --locked --release \
//!     -p attune-agents --example map-meeting -- crates/attune-agents/tests/fixtures/sales-call.json gemma4-26B
//! ```
//!
//! The model must be downloaded; the example never downloads it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use attune_agents::meeting::{AgendaItem, MeetingSetup};
use attune_agents::{BuiltInModel, MapState, MeetingMapper, ModelServer, ServerSettings};
use attune_core::config::Config;
use attune_core::date::Timestamp;
use attune_core::language::Language;
use attune_core::meeting::SavedMeeting;
use attune_core::meeting_types::MeetingType;
use attune_core::outcomes::{MeetingOutcomes, Progress, Written};
use attune_core::store::{self, MeetingStore, SavedTurn, Stage};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, SpeakerId, TurnId, Word};
use serde_json::Value;

#[allow(
    clippy::disallowed_methods,
    reason = "an example times the run on the wall clock"
)]
fn now() -> Instant {
    Instant::now()
}

fn main() -> Result<(), String> {
    let usage = "usage: map-meeting MEETING.json gemma4-26B|gemma4-E4B";
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [path, model] = args.as_slice() else {
        return Err(usage.into());
    };
    let model = BuiltInModel::named(model).ok_or("name a model: gemma4-26B or gemma4-E4B")?;
    let meeting: Value = serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let agenda_key = meeting["agenda"].as_array().cloned().unwrap_or_default();
    let drafts: Vec<(String, String)> = agenda_key
        .iter()
        .map(|item| {
            (
                item["topic"].as_str().unwrap_or("").to_string(),
                item["done_when"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let setup = MeetingSetup {
        meeting_type: MeetingType::built_in()
            .into_iter()
            .find(|t| meeting["type"].as_str() == Some(t.name.as_str()))
            .unwrap_or_default(),
        agenda: AgendaItem::agenda(&drafts),
        ..MeetingSetup::default()
    };

    let folder =
        std::env::temp_dir().join(format!("attune-map-meeting-example-{}", std::process::id()));
    let store = MeetingStore::new(folder.join("Meetings"));
    let id = save(&store, &meeting, &setup)?;
    let document =
        std::fs::read(store.folder(id).join(store::DOCUMENT)).map_err(|e| e.to_string())?;
    let outcomes = store::read_outcomes(&store.folder(id));

    let config = Config::from_env();
    let log = std::env::temp_dir().join("attune-map-meeting-example.log");
    let settings = ServerSettings::from_config(&config, log).map_err(|e| e.to_string())?;
    let server = Arc::new(ModelServer::new(settings));
    if !server.installed(model) {
        return Err(format!(
            "{} is not downloaded (fetch-language-model)",
            model.id()
        ));
    }
    let mapper = MeetingMapper::new(server.clone(), model, store.clone());
    let saved = SavedMeeting::open(&store.folder(id))
        .ok_or("no meeting")?
        .map_err(|e| e.to_string())?;
    println!(
        "{} passages, mapping on {}",
        saved.passages().len(),
        model.id()
    );
    let started = now();
    if !mapper.map(Arc::new(saved)) {
        return Err("Map Meeting did not start".into());
    }
    let mut last = None;
    let result = loop {
        let state = mapper.publisher().latest().state.clone();
        if last.as_ref() != Some(&state) {
            println!("{:6.1} s  {state:?}", started.elapsed().as_secs_f64());
            last = Some(state.clone());
        }
        match state {
            MapState::Working { .. } => std::thread::sleep(Duration::from_millis(250)),
            other => break other,
        }
    };
    server.shutdown();
    if result != MapState::Mapped(id) {
        return Err(format!("not mapped: {result:?}"));
    }

    let folder_of = store.folder(id);
    println!("\nTopics:");
    for topic in store::read_topics(&folder_of) {
        let visits: Vec<String> = topic
            .visits
            .iter()
            .map(|v| format!("{}-{}", clock(v.start), clock(v.end)))
            .collect();
        println!(
            "  {} [{}]: {}",
            topic.label,
            visits.join(", "),
            topic.summary.unwrap_or_default()
        );
    }
    let after = store::read_outcomes(&folder_of).ok_or("no outcomes")?;
    println!("\nLoops left open (outcomes' brief):");
    for open in &after.brief.open_loops {
        let at: Vec<String> = open.raised.iter().map(|t| clock(*t)).collect();
        println!(
            "  {} {:?} at {}: {}",
            open.id,
            open.kind,
            at.join(", "),
            open.text
        );
    }
    let details = store::read_map_details(&folder_of);
    println!("Loops closed:");
    for closed in &details.closed_loops {
        println!(
            "  {} {:?}: {} -> {}",
            closed.id,
            closed.kind,
            closed.text,
            closed.outcome.clone().unwrap_or_default()
        );
    }
    println!("Agenda:");
    for item in &setup.agenda {
        let progress = details.progress(&item.id);
        let state = match progress {
            Some(p) if !p.done.is_empty() => "done",
            Some(p) if !p.discussed.is_empty() => "discussed",
            _ => "open",
        };
        let key = agenda_key
            .iter()
            .find(|k| k["id"].as_str() == Some(item.id.as_str()))
            .and_then(|k| k["status"].as_str())
            .unwrap_or("?");
        println!("  {} {}: {state} (key: {key})", item.id, item.topic);
    }
    println!("\nThe key's loops:");
    for key in meeting["loops"].as_array().cloned().unwrap_or_default() {
        println!(
            "  {} ({}): {}",
            key["id"].as_str().unwrap_or(""),
            key["status"].as_str().unwrap_or(""),
            key["description"].as_str().unwrap_or("")
        );
    }
    let same_document =
        std::fs::read(folder_of.join(store::DOCUMENT)).map_err(|e| e.to_string())? == document;
    let same_outcomes = outcomes.map(|o| o.progress) == Some(after.progress);
    println!("\nTranscript unchanged: {same_document}; outcomes unchanged: {same_outcomes}");
    std::fs::remove_dir_all(&folder).ok();
    Ok(())
}

/// The meeting's turns saved as a finished meeting, words spread over each
/// turn, with its outcomes written (none) and its type and agenda kept in
/// their brief, as a meeting recorded with the Live Map off keeps them.
fn save(store: &MeetingStore, meeting: &Value, setup: &MeetingSetup) -> Result<MeetingId, String> {
    let id = MeetingId::new();
    let claim = store
        .create(id, Timestamp::from_unix(1_762_610_592), Language::English)
        .map_err(|e| e.to_string())?;
    let mut document = claim
        .read()
        .map_err(|e| e.to_string())?
        .ok_or("no document")?;
    let turns = meeting["turns"]
        .as_array()
        .ok_or("the meeting has no turns")?;
    document.turns = turns
        .iter()
        .enumerate()
        .map(|(index, turn)| {
            let speaker = turn["speaker"].as_str().unwrap_or("");
            let speaker = speaker
                .trim_start_matches("Speaker ")
                .parse::<u32>()
                .unwrap_or(1);
            let (start, end) = (
                turn["start"].as_f64().unwrap_or(0.0),
                turn["end"].as_f64().unwrap_or(0.0),
            );
            let words: Vec<&str> = turn["text"]
                .as_str()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            let step = (end - start) / words.len().max(1) as f64;
            SavedTurn {
                id: TurnId(index as u64 + 1),
                speaker: Some(SpeakerId(speaker.saturating_sub(1))),
                words: words
                    .iter()
                    .enumerate()
                    .map(|(n, word)| {
                        let from = start + step * n as f64;
                        Word::new(
                            *word,
                            StreamTime::from_secs_f64(from),
                            StreamTime::from_secs_f64(from + step * 0.9),
                        )
                    })
                    .collect(),
            }
        })
        .collect();
    document.stage = Stage::Final;
    claim
        .save(&mut document, Timestamp::from_unix(1_762_610_700))
        .map_err(|e| e.to_string())?;
    drop(claim);
    store
        .save_outcomes(
            id,
            &MeetingOutcomes::new(setup.brief(false), Progress::Written(Written::default())),
        )
        .map_err(|e| e.to_string())?;
    Ok(id)
}

fn clock(time: StreamTime) -> String {
    let seconds = time.as_secs_f64() as u64;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}
