//! Maps a meeting on the real built-in decision model (`H2O-Lightning-4B`),
//! end to end but for the audio: the meeting's turns are played at real-time
//! (or fast) pace as a recorded speech and speaker engine would report them,
//! through the real session, the Live Map's thread, the alerts' thread,
//! `llama-server` and the model. Prints each request's time, settle-to-map
//! delay (median, p95, and share within 3 s), topics, loops, agenda, and
//! alerts scored against the meeting's answer key.
//!
//! When a post-meeting chat model (`gemma4-26B` or `gemma4-E4B`) is named
//! (and `--no-synthesis` is not set), also runs a final pass and synthesis
//! after Stop, swapping `llama-server` from H2O to Gemma 4.
//!
//! ```sh
//! cargo run --locked --release -p attune-agents --example fetch-language-model -- h2o-lightning-4b
//! ATTUNE_LLAMA_SERVER=/path/to/llama-server cargo run --locked --release \
//!     -p attune-agents --example live-map -- crates/attune-agents/tests/fixtures/sales-call.json gemma4-E4B
//! ```
//!
//! Options:
//! - `--alerts=fewer|normal|more|type`
//! - `--notes=NOTES.json`
//! - `--pace=realtime|fast` (default: `realtime`)
//! - `--no-synthesis` (skip post-meeting Gemma 4 outcomes/summary)
//! - `--out=FILE` (write JSON summary of topics, loops, and latency)
//!
//! The models must already be downloaded; the example never downloads them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use attune_agents::live_map::LoopStatus;
use attune_agents::live_map::view::{self, AgendaState};
use attune_agents::meeting::{AgendaItem, MeetingSetup};
use attune_agents::{
    Alerts, BuiltInModel, DecisionModel, LiveMapper, MapSnapshot, Model, ModelServer, ServedModel,
    ServerSettings, Status, Synthesis, Timing,
};
use attune_core::alerts::{Level, Rule};
use attune_core::cleanup::readable;
use attune_core::clock::{self, Clock};
use attune_core::config::Config;
use attune_core::engine::{EngineEvent, SpeakerEvent, SpeechEvent, TimedEvent};
use attune_core::fake::{FakeAudioSource, Pace, Scripted};
use attune_core::finish::{FinalPass, FinalTranscriber, Finisher};
use attune_core::language::Language;
use attune_core::meeting_types::MeetingType;
use attune_core::notes::Note;
use attune_core::outcomes::{MeetingOutcomes, OutcomeKind, Progress, SectionBody};
use attune_core::session::{self, Command, Engines, Phase, Recognizers, Saving};
use attune_core::store::{self, MeetingStore};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::topics;
use attune_core::transcript::{
    MeetingId, PassageId, SpeakerId, SpeakerSegment, Word, group_passages,
};
use serde_json::{Value, json};

/// A rule of the person's own the sales call is run with beside its type's:
/// (name, condition).
const OWN_RULE: (&str, &str) = (
    "Follow-up promised",
    "someone says they will check something and come back to the others",
);

/// The sales call's alerts, by rule (the type's in
/// `MeetingType::alert_rules` order, then [`OWN_RULE`]) and the turn that
/// meets it.
const ALERT_KEY: [(usize, &str); 4] = [(0, "t16"), (1, "t20"), (2, "t21"), (2, "t23")];

const LATENCY_TARGET_MS: f64 = 3000.0;

/// One turn of the meeting file.
struct Turn {
    id: String,
    speaker: u32,
    start: f64,
    end: f64,
    text: String,
}

#[derive(Default)]
struct LatencyTracker {
    /// When each settled non-empty passage last settled (or changed), with
    /// the speaker and readable text it had then.
    settled: HashMap<PassageId, (Instant, Option<SpeakerId>, String)>,
    updating_since: Option<Instant>,
    /// Per-passage (request_ms, delay_ms) recorded when `LiveMapper` finishes
    /// mapping `last_mapped`.
    recorded: Vec<(PassageId, f64, f64)>,
}

fn main() -> Result<(), String> {
    let usage = "usage: live-map MEETING.json [gemma4-26B|gemma4-E4B] [TERMS] [--alerts=fewer|normal|more|type] [--notes=NOTES.json] [--pace=realtime|fast] [--no-synthesis] [--out=FILE]";
    let (options, args): (Vec<String>, Vec<String>) =
        std::env::args().skip(1).partition(|a| a.starts_with("--"));
    let mut level = Some(Level::Normal);
    let mut notes = Value::Null;
    let mut pace = Pace::RealTime;
    let mut run_synthesis = true;
    let mut out_path: Option<String> = None;
    for option in &options {
        match option.as_str() {
            "--alerts=fewer" => level = Some(Level::Fewer),
            "--alerts=normal" => level = Some(Level::Normal),
            "--alerts=more" => level = Some(Level::More),
            "--alerts=type" => level = None,
            "--pace=realtime" => pace = Pace::RealTime,
            "--pace=fast" => pace = Pace::Burst,
            "--no-synthesis" => run_synthesis = false,
            _ => {
                if let Some(file) = option.strip_prefix("--notes=") {
                    notes =
                        serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?)
                            .map_err(|e| e.to_string())?;
                } else if let Some(file) = option.strip_prefix("--out=") {
                    out_path = Some(file.to_string());
                } else {
                    return Err(usage.into());
                }
            }
        }
    }
    let (path, synth_model, terms) = match args.as_slice() {
        [path] => (path, None, Terms::default()),
        [path, model] => (
            path,
            Some(BuiltInModel::named(model).ok_or("name a model: gemma4-26B or gemma4-E4B")?),
            Terms::default(),
        ),
        [path, model, terms] => (
            path,
            Some(BuiltInModel::named(model).ok_or("name a model: gemma4-26B or gemma4-E4B")?),
            Terms::parse(terms),
        ),
        _ => return Err(usage.into()),
    };
    if synth_model.is_none() {
        run_synthesis = false;
    }

    let meeting: Value = serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let language = match meeting["language"].as_str() {
        Some("da") => Language::Danish,
        _ => Language::English,
    };
    let turns = turns(&meeting)?;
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
    let meeting_type = MeetingType::built_in()
        .into_iter()
        .find(|t| meeting["type"].as_str() == Some(t.name.as_str()))
        .unwrap_or_default();
    let mut alert_rules = meeting_type.alert_rules.clone();
    if let Some(fixture_rules) = meeting["alert_rules"].as_array() {
        for rule in fixture_rules {
            let name = rule["name"].as_str().unwrap_or("");
            let when = rule["when"].as_str().unwrap_or("");
            let rule_level = match rule["level"].as_str() {
                Some("fewer") => Level::Fewer,
                Some("more") => Level::More,
                _ => Level::Normal,
            };
            alert_rules.push(Rule::new(name, when, level.unwrap_or(rule_level)));
        }
    }
    if let Some(level) = level {
        if meeting["id"].as_str() == Some("en-sales-call") {
            alert_rules.push(Rule::new(OWN_RULE.0, OWN_RULE.1, level));
        }
        for rule in &mut alert_rules {
            rule.level = level;
        }
    }
    let setup = MeetingSetup {
        meeting_type,
        agenda: AgendaItem::agenda(&drafts),
        alert_rules,
        ..MeetingSetup::default()
    };

    let clock = clock::system();
    let config = Config::from_env();
    let log = std::env::temp_dir().join("attune-live-map-example.log");
    let settings = ServerSettings::from_config(&config, log.clone()).map_err(|e| e.to_string())?;
    let server = Arc::new(ModelServer::new(settings));
    if !server.installed(DecisionModel::H2OLightning4B) {
        return Err(format!(
            "{} is not downloaded (fetch-language-model)",
            DecisionModel::H2OLightning4B.id()
        ));
    }
    if run_synthesis
        && let Some(model) = synth_model
        && !server.installed(model)
    {
        return Err(format!(
            "{} is not downloaded (fetch-language-model)",
            model.id()
        ));
    }
    // Prewarm H2O before starting the meeting clock so initial model load does
    // not count against the first passage's latency.
    server.prewarm(DecisionModel::H2OLightning4B);
    let warm_start = clock.now();
    while !matches!(
        server.status(),
        Status::Running {
            model: ServedModel::Decision(DecisionModel::H2OLightning4B),
            ..
        }
    ) {
        if clock.now().duration_since(warm_start) > Duration::from_secs(120) {
            return Err("H2O-Lightning-4B did not start within 120 s".into());
        }
        clock.sleep(Duration::from_millis(50));
    }

    let events = events(&turns);
    let length = Duration::from_secs_f64(turns.last().map_or(0.0, |t| t.end) + 3.0);
    let factory_clock = clock.clone();
    let folder =
        std::env::temp_dir().join(format!("attune-live-map-example-{}", std::process::id()));
    let store = MeetingStore::new(folder.join("Meetings"));
    let final_words: Vec<Word> = events
        .iter()
        .filter_map(|e| match &e.event {
            EngineEvent::Speech(SpeechEvent::Final(words)) => Some(words.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    let finisher = Finisher::spawn(
        store.clone(),
        FinalPass {
            words: Box::new(SameWords(final_words)),
            speakers: None,
        },
        clock.clone(),
    )
    .map_err(|e| e.to_string())?;
    let synthesis = if run_synthesis && let Some(model) = synth_model {
        let s = Synthesis::spawn(server.clone(), model, store.clone(), clock.clone())
            .map_err(|e| e.to_string())?;
        let after = s.clone();
        finisher.on_saved(move |id| after.finalized(id));
        Some(s)
    } else {
        None
    };
    let session = session::spawn(
        Box::new(move |_, _, _| {
            Ok(Engines {
                audio: Box::new(FakeAudioSource::new(pace, factory_clock.clone()).duration(length)),
                speech: Recognizers::Microphone(Box::new(Scripted::speech(&events))),
                speaker: Box::new(Scripted::speaker(&events)),
                terms: terms.clone(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            })
        }),
        Some(Saving {
            store: store.clone(),
            finisher: run_synthesis.then_some(finisher.clone()),
            clock: clock.clone(),
        }),
    )
    .map_err(|e| e.to_string())?;
    let mapper = LiveMapper::spawn(
        session.publisher(),
        Model {
            server: server.clone(),
            timing: Timing::default(),
        },
        Some(store.clone()),
        synthesis.clone(),
    )
    .map_err(|e| e.to_string())?;
    mapper.set_next(setup.clone());
    let alerts = Alerts::spawn(session.publisher(), server.clone(), Some(store.clone()))
        .map_err(|e| e.to_string())?;
    alerts.set_next(setup.clone());

    let tracker = Arc::new(Mutex::new(LatencyTracker::default()));
    {
        let tracker = Arc::clone(&tracker);
        let pub_session = session.publisher().clone();
        let sub_clock = clock.clone();
        session.publisher().subscribe(move || {
            let snap = pub_session.latest();
            let now = sub_clock.now();
            let ended = matches!(
                snap.phase,
                Phase::Finalizing | Phase::Saved | Phase::Failed(_)
            );
            let count = snap.passages.len();
            let mut guard = tracker.lock().unwrap_or_else(|e| e.into_inner());
            for (index, p) in snap.passages.iter().enumerate() {
                let is_settled =
                    ended || (index + 1 < count && !p.is_draft() && p.speaker.is_some());
                if !is_settled {
                    continue;
                }
                let text = readable(&p.text());
                if text.trim().is_empty() {
                    continue;
                }
                let same = guard
                    .settled
                    .get(&p.id)
                    .is_some_and(|(_, speaker, prev)| *speaker == p.speaker && *prev == text);
                if !same {
                    guard.settled.insert(p.id, (now, p.speaker, text));
                }
            }
        });
    }
    {
        let tracker = Arc::clone(&tracker);
        let pub_map = mapper.publisher().clone();
        let sub_clock = clock.clone();
        mapper.publisher().subscribe(move || {
            let snap = pub_map.latest();
            let now = sub_clock.now();
            let mut guard = tracker.lock().unwrap_or_else(|e| e.into_inner());
            match (snap.updating, guard.updating_since) {
                (true, None) => guard.updating_since = Some(now),
                (false, Some(from)) => {
                    guard.updating_since = None;
                    if let Some(pid) = snap.last_mapped {
                        let settled_at = guard.settled.get(&pid).map_or(from, |(at, _, _)| *at);
                        let req_ms = now.duration_since(from).as_secs_f64() * 1000.0;
                        let delay_ms = now.duration_since(settled_at).as_secs_f64() * 1000.0;
                        guard.recorded.push((pid, req_ms, delay_ms));
                    }
                }
                _ => {}
            }
        });
    }

    let mut raised = 0;
    let mut settled_times: HashMap<StreamTime, f64> = HashMap::new();

    println!(
        "{} ({}) on {}: {} turns, {:.0} s, a {} with {} agenda items and {} alert rules ({}); server log {}",
        meeting["id"].as_str().unwrap_or("meeting"),
        language.name(),
        DecisionModel::H2OLightning4B.id(),
        turns.len(),
        length.as_secs_f64(),
        setup.meeting_type.name,
        setup.agenda.len(),
        setup.alert_rules.len(),
        level.map_or("the type's only", Level::name),
        log.display()
    );
    session
        .send(Command::SetLanguage(language))
        .map_err(|e| format!("{e:?}"))?;
    session.send(Command::Start).map_err(|e| format!("{e:?}"))?;
    let started = clock.now();
    let mut audio_made = false;
    let mut printed_requests = 0usize;
    let mut stopped = false;
    let mut quiet_since: Option<f64> = None;
    let last_turn_start = StreamTime::from_secs_f64(turns.last().map_or(0.0, |t| t.start));
    loop {
        clock.sleep(Duration::from_millis(50));
        let now = clock.now().duration_since(started).as_secs_f64();
        let map = mapper.publisher().latest();
        {
            let guard = tracker.lock().unwrap_or_else(|e| e.into_inner());
            while printed_requests < guard.recorded.len() {
                let (pid, req_ms, delay_ms) = guard.recorded[printed_requests];
                printed_requests += 1;
                println!(
                    "{now:6.1} s  request {printed_requests:3} ({:?}): {req_ms:5.0} ms, {delay_ms:6.0} ms after settling{}",
                    pid,
                    map.failure
                        .as_ref()
                        .map(|f| format!(": {f}"))
                        .unwrap_or_default()
                );
            }
        }
        let snapshot = session.publisher().latest();
        let count = snapshot.passages.len();
        for passage in snapshot.passages.iter().take(count.saturating_sub(1)) {
            settled_times.entry(passage.start).or_insert(now);
        }
        let found = alerts.publisher().latest();
        for alert in &found.alerts[raised.min(found.alerts.len())..] {
            let since = settled_times.get(&alert.at).map_or(f64::NAN, |at| now - at);
            println!(
                "{now:6.1} s  alert at {} ({since:.1} s after its passage settled): {}",
                clock_time(alert.at),
                alert.title()
            );
        }
        raised = found.alerts.len();
        if let (false, Some(id)) = (audio_made, snapshot.meeting) {
            std::fs::write(store.audio_path(id), b"").map_err(|e| e.to_string())?;
            audio_made = true;
            for note in notes["notes"].as_array().into_iter().flatten() {
                let at = note["at"].as_f64().map(StreamTime::from_secs_f64);
                if let Some(note) = Note::new(at, note["text"].as_str().unwrap_or("")) {
                    store.add_note(id, note).map_err(|e| e.to_string())?;
                }
            }
        }
        let reached_end = match pace {
            Pace::RealTime => now > length.as_secs_f64(),
            Pace::Burst => snapshot
                .passages
                .last()
                .is_some_and(|p| p.end > last_turn_start),
        };
        if !stopped && snapshot.phase == Phase::Recording && reached_end {
            session.send(Command::Stop).map_err(|e| format!("{e:?}"))?;
            stopped = true;
            println!("{now:6.1} s  Stop");
        }
        if map.ended && !map.updating {
            let since = *quiet_since.get_or_insert(now);
            if now - since > 3.0 {
                break;
            }
        } else {
            quiet_since = None;
        }
        if now > length.as_secs_f64() + 900.0 {
            return Err("the map did not finish within 15 minutes of Stop".into());
        }
    }
    let map = mapper.publisher().latest();
    let passages = session.publisher().latest().passages.clone();
    // Map a passage to the meeting file's turns that start inside it; if a
    // single-word split passage falls strictly inside a turn, fall back to the
    // turn with the largest overlap.
    let turns_of = |id: PassageId| -> Vec<String> {
        let Some(p) = passages.iter().find(|p| p.id == id) else {
            return Vec::new();
        };
        let mut inside: Vec<String> = turns
            .iter()
            .filter(|t| {
                let start = StreamTime::from_secs_f64(t.start);
                start >= p.start && start < p.end
            })
            .map(|t| t.id.clone())
            .collect();
        if inside.is_empty() {
            let ps = p.start.as_secs_f64();
            let pe = p.end.as_secs_f64();
            if let Some(best) = turns
                .iter()
                .map(|t| (t, t.end.min(pe) - t.start.max(ps)))
                .filter(|(_, ov)| *ov > 0.0)
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(t, _)| t.id.clone())
            {
                inside.push(best);
            }
        }
        inside
    };
    let recorded = tracker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .recorded
        .clone();
    let summary = report(
        &map,
        &passages,
        &setup,
        &agenda_key,
        &meeting,
        &turns_of,
        &recorded,
    );
    if let Some(file) = out_path {
        let text = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
        std::fs::write(&file, text).map_err(|e| e.to_string())?;
        println!("\nWrote {file}");
    }

    let found = alerts.publisher().latest();
    let rules = &setup.alert_rules;
    let raised: Vec<(usize, Vec<String>)> = found
        .alerts
        .iter()
        .map(|alert| {
            let rule = rules.iter().position(|r| r.when == alert.when);
            let passage = passages.iter().find(|p| p.start == alert.at);
            (
                rule.unwrap_or(usize::MAX),
                passage.map(|p| turns_of(p.id)).unwrap_or_default(),
            )
        })
        .collect();
    if !rules.is_empty() {
        println!("\nALERTS (rule: turns of the passage that raised it)");
        for (rule, turns) in &raised {
            println!(
                "  {}: {}",
                rules.get(*rule).map_or("?", Rule::title),
                turns.join(", ")
            );
        }
    }
    let alert_key: Vec<(usize, String)> = if let Some(items) = meeting["alerts"].as_array() {
        items
            .iter()
            .filter_map(|item| {
                Some((
                    item["rule"].as_u64()? as usize,
                    item["turn"].as_str()?.to_string(),
                ))
            })
            .collect()
    } else if meeting["id"].as_str() == Some("en-sales-call") {
        ALERT_KEY
            .iter()
            .map(|(r, t)| (*r, (*t).to_string()))
            .collect()
    } else {
        Vec::new()
    };
    if !alert_key.is_empty() {
        let in_key = |(rule, turns): &(usize, Vec<String>)| {
            alert_key
                .iter()
                .any(|(kr, kt)| kr == rule && turns.iter().any(|t| t == kt))
        };
        let hit = |(rule, turn): &(usize, String)| {
            raised
                .iter()
                .any(|(r, turns)| r == rule && turns.iter().any(|t| t == turn))
        };
        println!("  rule (level): true alerts of the key's, false alerts");
        for (index, rule) in rules.iter().enumerate() {
            let key = alert_key.iter().filter(|(r, _)| *r == index);
            let caught = key.clone().filter(|k| hit(k)).count();
            let false_alarms = raised.iter().filter(|r| r.0 == index && !in_key(r)).count();
            println!(
                "  {} ({}): {caught} of {}, {false_alarms} false",
                rule.title(),
                rule.level.name(),
                key.count()
            );
        }
        let ran = |(rule, _): &&(usize, String)| *rule < rules.len();
        let caught = alert_key.iter().filter(ran).filter(|k| hit(k)).count();
        let false_alarms = raised.iter().filter(|r| !in_key(r)).count();
        println!(
            "  {caught} of {} in the key raised; {false_alarms} raised outside it",
            alert_key.iter().filter(ran).count()
        );
    }
    if let Some(id) = map.meeting {
        let saved = store::read_topics(&store.folder(id));
        println!("\nSAVED TOPICS (topics.json, as the saved meeting's timeline shows them)");
        let current = topics::current(&saved);
        for (index, topic) in saved.iter().enumerate() {
            let visits: Vec<String> = topic
                .visits
                .iter()
                .map(|v| format!("{}-{}", clock_time(v.start), clock_time(v.end)))
                .collect();
            let speakers: Vec<String> = topic
                .speakers(&passages)
                .iter()
                .map(ToString::to_string)
                .collect();
            let named_label = attune_core::speakers::with_names(&topic.label, |s| s.to_string());
            println!(
                "  {}{} ({:.1} min) {} by {}",
                if named_label.is_empty() {
                    "(unnamed)"
                } else {
                    named_label.as_str()
                },
                if current == Some(index) {
                    " [last]"
                } else {
                    ""
                },
                topic.length().as_secs_f64() / 60.0,
                visits.join(", "),
                speakers.join(", ")
            );
        }
    }
    let written = match (synthesis.as_ref(), map.meeting) {
        (Some(_), Some(id)) => outcomes(&store, id, &turns, &meeting, &notes, clock.as_ref()),
        _ => Ok(()),
    };
    drop(alerts);
    drop(mapper);
    if let Some(s) = synthesis {
        s.stop();
    }
    finisher.stop();
    server.shutdown();
    std::fs::remove_dir_all(&folder).ok();
    written
}

/// The final pass's words: the meeting's own, again.
struct SameWords(Vec<Word>);

impl FinalTranscriber for SameWords {
    fn transcribe(
        &mut self,
        _audio: &std::path::Path,
        _language: Language,
        _engine: Option<&str>,
        _terms: &attune_core::terms::Terms,
        _proceed: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<Word>, attune_core::engine::EngineError> {
        Ok(self.0.clone())
    }
}

fn outcomes(
    store: &MeetingStore,
    id: MeetingId,
    turns: &[Turn],
    meeting: &Value,
    notes: &Value,
    clock: &dyn Clock,
) -> Result<(), String> {
    let waiting = clock.now();
    let saved = loop {
        match store::read_outcomes(&store.folder(id)) {
            Some(MeetingOutcomes {
                progress: Progress::Pending | Progress::Writing { .. },
                ..
            })
            | None => {}
            Some(done) => break done,
        }
        if clock.now().duration_since(waiting) > Duration::from_secs(900) {
            return Err("the outcomes were not written within 15 minutes".into());
        }
        clock.sleep(Duration::from_millis(200));
    };
    println!(
        "\nOUTCOMES AND SUMMARY written {:.1} s after the map finished (final pass, then two requests, and a third for the title)",
        clock.now().duration_since(waiting).as_secs_f64()
    );
    let sections = saved
        .summary()
        .map(|s| s.sections.clone())
        .unwrap_or_default();
    let written = match saved.progress {
        Progress::Written(written) => written,
        Progress::Failed { reason } => return Err(format!("the outcomes failed: {reason}")),
        Progress::Pending | Progress::Writing { .. } => unreachable!("waited above"),
    };
    let kept = store::read_notes(&store.folder(id));
    println!("  notes kept with the meeting: {}", kept.len());
    println!(
        "  suggested title: {}",
        written.title.as_deref().unwrap_or("(none)")
    );
    let document = store
        .read(id)
        .map_err(|e| e.to_string())?
        .ok_or("no document")?;
    let passages = group_passages(&document.transcript().turns);
    let turns_at = |time: StreamTime| -> Vec<String> {
        let Some(passage) = passages.iter().find(|p| p.end > time).or(passages.last()) else {
            return Vec::new();
        };
        turns
            .iter()
            .filter(|t| {
                let start = StreamTime::from_secs_f64(t.start);
                start >= passage.start && start < passage.end
            })
            .map(|t| t.id.clone())
            .collect()
    };
    let named = |text: &str| attune_core::speakers::with_names(text, |s| s.to_string());
    let code = |kind: &OutcomeKind| match kind {
        OutcomeKind::ActionItem => "action_item".to_string(),
        OutcomeKind::Decision => "decision".to_string(),
        OutcomeKind::OpenQuestion => "open_question".to_string(),
        OutcomeKind::Risk => "risk".to_string(),
        OutcomeKind::Custom(name) => name.to_lowercase(),
    };
    let cited: Vec<(String, Vec<String>)> = written
        .outcomes
        .iter()
        .map(|o| {
            (
                code(&o.kind),
                o.evidence.iter().flat_map(|t| turns_at(*t)).collect(),
            )
        })
        .collect();
    for (outcome, (_, turns)) in written.outcomes.iter().zip(&cited) {
        let details: Vec<String> = [
            outcome.owner.as_deref().map(named),
            outcome.due.as_ref().map(ToString::to_string),
        ]
        .into_iter()
        .flatten()
        .collect();
        println!(
            "  [{}] {}{} ({})",
            outcome.kind.label(),
            named(&outcome.title),
            if details.is_empty() {
                String::new()
            } else {
                format!(" — {}", details.join(", "))
            },
            turns.join(",")
        );
    }
    let key = meeting["outcomes"].as_array().cloned().unwrap_or_default();
    let accepts = |item: &Value, kind: &str| {
        std::iter::once(&item["kind"])
            .chain(item["also_accepted"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .any(|k| k.to_lowercase() == kind)
    };
    let cites = |item: &Value, turns: &[String]| {
        item["turns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|t| turns.iter().any(|c| c == t))
    };
    println!("\nANSWER KEY");
    let mut found = 0;
    for item in &key {
        let hit = cited
            .iter()
            .any(|(kind, turns)| accepts(item, kind) && cites(item, turns));
        found += usize::from(hit);
        println!(
            "  {} {} ({})",
            if hit { "found " } else { "MISSED" },
            item["id"].as_str().unwrap_or(""),
            item["description"].as_str().unwrap_or("")
        );
    }
    let extra = cited
        .iter()
        .filter(|(kind, turns)| {
            !key.iter()
                .any(|item| accepts(item, kind) && cites(item, turns))
        })
        .count();
    println!(
        "  {found} of {} key outcomes found; {extra} of {} outcomes match no key item",
        key.len(),
        cited.len()
    );
    let notes_key = notes["key"].as_array().cloned().unwrap_or_default();
    if !notes_key.is_empty() {
        println!("\nNOTES KEY");
        let summary: String = sections
            .iter()
            .filter_map(|section| match &section.body {
                SectionBody::Written(text) => Some(text.to_lowercase()),
                SectionBody::Outcomes(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut found = 0;
        for item in &notes_key {
            let terms: Vec<String> = item["terms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_lowercase)
                .collect();
            let has = |text: &str| terms.iter().any(|t| text.contains(t.as_str()));
            let hit = match item["in"].as_str() {
                Some("outcomes") => written.shown().any(|o| {
                    item["kind"].as_str() == Some(code(&o.kind).as_str())
                        && has(&o.title.to_lowercase())
                }),
                _ => has(&summary),
            };
            found += usize::from(hit);
            println!(
                "  {} {} ({})",
                if hit { "found " } else { "MISSED" },
                item["id"].as_str().unwrap_or(""),
                item["description"].as_str().unwrap_or("")
            );
        }
        println!("  {found} of {} found", notes_key.len());
    }
    println!("\nSUMMARY");
    for section in &sections {
        match &section.body {
            SectionBody::Written(text) => {
                println!("  ## {}\n{}", section.title, indent(&named(text)));
            }
            SectionBody::Outcomes(kind) => {
                let items: Vec<String> = written
                    .of_kind(kind)
                    .map(|o| format!("- {}", named(&o.title)))
                    .collect();
                if !items.is_empty() {
                    println!(
                        "  ## {} (from the outcomes)\n{}",
                        section.title,
                        indent(&items.join("\n"))
                    );
                }
            }
        }
    }
    Ok(())
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|l| format!("    {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn clock_time(time: StreamTime) -> String {
    let seconds = time.as_secs_f64() as u64;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn turns(meeting: &Value) -> Result<Vec<Turn>, String> {
    meeting["turns"]
        .as_array()
        .ok_or("the meeting has no turns")?
        .iter()
        .map(|t| {
            let speaker = t["speaker"].as_str().unwrap_or("");
            Ok(Turn {
                id: t["id"].as_str().unwrap_or("").to_string(),
                speaker: speaker
                    .trim_start_matches("Speaker ")
                    .parse::<u32>()
                    .map_err(|_| format!("speaker {speaker}"))?
                    .saturating_sub(1),
                start: t["start"].as_f64().ok_or("a turn without a start")?,
                end: t["end"].as_f64().ok_or("a turn without an end")?,
                text: t["text"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

fn events(turns: &[Turn]) -> Vec<TimedEvent> {
    let mut events = Vec::new();
    for turn in turns {
        let words: Vec<&str> = turn.text.split_whitespace().collect();
        let step = (turn.end - turn.start) / words.len().max(1) as f64;
        let words = words
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let start = turn.start + step * i as f64;
                Word::new(
                    *w,
                    StreamTime::from_secs_f64(start),
                    StreamTime::from_secs_f64(start + step * 0.9),
                )
            })
            .collect();
        events.push(TimedEvent {
            at: StreamTime::from_secs_f64(turn.end + 0.2),
            event: EngineEvent::Speaker(SpeakerEvent::Segments {
                closed: vec![SpeakerSegment {
                    speaker: SpeakerId(turn.speaker),
                    start: StreamTime::from_secs_f64(turn.start),
                    end: StreamTime::from_secs_f64(turn.end),
                }],
                open: Vec::new(),
            }),
        });
        events.push(TimedEvent {
            at: StreamTime::from_secs_f64(turn.end + 0.3),
            event: EngineEvent::Speech(SpeechEvent::Final(words)),
        });
    }
    events
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// The key topic of each passage: the last key topic whose first turn is no
/// later than the passage's first turn; a passage no turn starts in takes the
/// one before's.
fn key_topics_of(
    key: &[Value],
    passages: &[attune_core::transcript::Passage],
    turns_of: &dyn Fn(PassageId) -> Vec<String>,
) -> Vec<usize> {
    let number = |turn: &str| turn.trim_start_matches('t').parse::<usize>().ok();
    let firsts: Vec<usize> = key
        .iter()
        .map(|k| {
            k["first_turn"]
                .as_str()
                .and_then(number)
                .unwrap_or(usize::MAX)
        })
        .collect();
    let mut last = 0;
    passages
        .iter()
        .map(|p| {
            if let Some(first) = turns_of(p.id).iter().filter_map(|t| number(t)).min() {
                last = firsts.iter().rposition(|f| *f <= first).unwrap_or(0);
            }
            last
        })
        .collect()
}

/// Scores the map's topics against the key's: how many, the share of filed
/// passages on a topic whose majority key topic is the passage's own, how many
/// extra topics split a key topic (splits) and how many key topics no topic
/// holds (merges).
fn score_topics(
    map: &MapSnapshot,
    passages: &[attune_core::transcript::Passage],
    meeting: &Value,
    turns_of: &dyn Fn(PassageId) -> Vec<String>,
) -> Value {
    let key_topics = meeting["topics"].as_array().cloned().unwrap_or_default();
    if key_topics.is_empty() {
        return json!(null);
    }
    let truth = key_topics_of(&key_topics, passages, turns_of);
    let topics = map.map.topics.len();
    let topic_index = |id: PassageId| -> Option<usize> {
        map.map
            .topics
            .iter()
            .position(|topic| topic.passages.contains(&id))
    };
    let mut counts = vec![BTreeMap::<usize, usize>::new(); topics];
    let mut filed = 0usize;
    for (p, k) in passages.iter().zip(&truth) {
        if let Some(t) = topic_index(p.id) {
            *counts[t].entry(*k).or_default() += 1;
            filed += 1;
        }
    }
    let majority: Vec<Option<usize>> = counts
        .iter()
        .map(|c| {
            c.iter()
                .fold(None, |best: Option<(usize, usize)>, (k, n)| match best {
                    Some((_, m)) if m >= *n => best,
                    _ => Some((*k, *n)),
                })
                .map(|(k, _)| k)
        })
        .collect();
    let right = passages
        .iter()
        .zip(&truth)
        .filter(|(p, k)| topic_index(p.id).is_some_and(|t| majority[t] == Some(**k)))
        .count();
    let mut holders = vec![0usize; key_topics.len()];
    for k in majority.iter().flatten() {
        holders[*k] += 1;
    }
    let splits: usize = holders.iter().map(|n| n.saturating_sub(1)).sum();
    let merges = holders.iter().filter(|n| **n == 0).count();
    let accuracy = if filed > 0 {
        100.0 * right as f64 / filed as f64
    } else {
        0.0
    };
    println!(
        "\nTOPICS AGAINST THE KEY: {topics} topics, key {}; {right} of {filed} filed passages on the right topic ({accuracy:.1}%), {filed} of {} filed; {splits} extra topics split a key topic, {merges} key topics held by no topic",
        key_topics.len(),
        passages.len(),
    );
    json!({
        "right": right,
        "filed": filed,
        "total": passages.len(),
        "accuracy_pct": (accuracy * 10.0).round() / 10.0,
        "produced": topics,
        "key": key_topics.len(),
        "splits": splits,
        "merges": merges,
    })
}

fn report(
    map: &MapSnapshot,
    passages: &[attune_core::transcript::Passage],
    setup: &MeetingSetup,
    agenda_key: &[Value],
    meeting: &Value,
    turns_of: &dyn Fn(PassageId) -> Vec<String>,
    recorded: &[(PassageId, f64, f64)],
) -> Value {
    let cites = |ids: &[PassageId]| {
        ids.iter()
            .flat_map(|id| turns_of(*id))
            .collect::<Vec<_>>()
            .join(",")
    };
    let named = |text: &str| attune_core::speakers::with_names(text, |s| s.to_string());
    let mut req_ms: Vec<f64> = recorded.iter().map(|(_, r, _)| *r).collect();
    let mut delay_ms: Vec<f64> = recorded.iter().map(|(_, _, d)| *d).collect();
    req_ms.sort_by(f64::total_cmp);
    delay_ms.sort_by(f64::total_cmp);
    let within_3s = delay_ms.iter().filter(|&&d| d <= LATENCY_TARGET_MS).count();
    let within_3s_pct = if delay_ms.is_empty() {
        0.0
    } else {
        100.0 * within_3s as f64 / delay_ms.len() as f64
    };
    println!(
        "\n{} requests; request median {:.0} ms (p95 {:.0} ms, max {:.0} ms); settle-to-map median {:.0} ms (p95 {:.0} ms, max {:.0} ms), {within_3s}/{} ({within_3s_pct:.1}%) within 3 s",
        recorded.len(),
        percentile(&req_ms, 0.50),
        percentile(&req_ms, 0.95),
        req_ms.last().copied().unwrap_or(0.0),
        percentile(&delay_ms, 0.50),
        percentile(&delay_ms, 0.95),
        delay_ms.last().copied().unwrap_or(0.0),
        delay_ms.len(),
    );

    println!("\nTOPICS");
    for topic in &map.map.topics {
        let label = named(&topic.label);
        println!(
            "  {} {} [{}]: {}",
            topic.id,
            if label.is_empty() {
                "(unnamed)"
            } else {
                label.as_str()
            },
            cites(&topic.passages),
            named(topic.summary.as_deref().unwrap_or("-"))
        );
    }
    let topics_score = score_topics(map, passages, meeting, turns_of);

    println!("\nLOOPS");
    let mut backchannel_loops = 0usize;
    for open in &map.map.loops {
        let words: usize = open
            .passages
            .iter()
            .filter_map(|pid| passages.iter().find(|p| p.id == *pid))
            .map(|p| readable(&p.text()).split_whitespace().count())
            .sum();
        if words <= 4 {
            backchannel_loops += 1;
        }
        println!(
            "  {} {:?} {:?} [{}] ({words}w) {}{}",
            open.id,
            open.kind,
            open.status,
            cites(&open.passages),
            named(&open.text),
            open.outcome
                .as_ref()
                .map(|o| format!(" -> {} [{}]", named(o), cites(&open.closing)))
                .unwrap_or_default()
        );
    }
    println!(
        "  wrap-up at {}",
        map.map.wrap_up.map(|p| cites(&[p])).unwrap_or("-".into())
    );

    if !setup.agenda.is_empty() {
        println!("\nAGENDA (expected, got)");
        let mut agenda_right = 0;
        for (item, key) in setup.agenda.iter().zip(agenda_key) {
            let got = match view::agenda_state(item, &map.map) {
                AgendaState::Open => "open",
                AgendaState::Discussed => "discussed",
                AgendaState::Done => "done",
            };
            let expected = key["status"].as_str().unwrap_or("?");
            agenda_right += usize::from(got == expected);
            println!(
                "  {} {}: {expected}, {got}{}{}",
                item.id,
                item.topic,
                if view::flagged(item, &map.map, map.ended) {
                    " (flagged)"
                } else {
                    ""
                },
                if got == expected { "" } else { "  <- differs" }
            );
        }
        println!("  {agenda_right} of {} as expected", setup.agenda.len());
    }

    println!("\nLOOPS IN THE KEY (expected, got)");
    let key = meeting["loops"].as_array().cloned().unwrap_or_default();
    let mut loops_right = 0usize;
    let mut loops_detected = 0usize;
    let mut matched: HashSet<&str> = HashSet::new();
    for expected in &key {
        let raised: Vec<&str> = expected["turns"]
            .as_array()
            .map(|t| t.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let found = map.map.loops.iter().find(|l| {
            l.passages
                .iter()
                .flat_map(|p| turns_of(*p))
                .any(|t| raised.contains(&t.as_str()))
        });
        let got = found.map(|l| match l.status {
            LoopStatus::Open => "open",
            LoopStatus::Parked => "parked",
            LoopStatus::Closed => "answered",
            LoopStatus::Removed => "removed",
        });
        let status = expected["status"].as_str().unwrap_or("?");
        if found.is_some() {
            loops_detected += 1;
        }
        loops_right += usize::from(got == Some(status));
        if let Some(l) = found {
            matched.insert(l.id.as_str());
        }
        println!(
            "  {} [{}]: {status}, {}",
            expected["description"].as_str().unwrap_or(""),
            raised.join(","),
            got.map(|g| format!("{g} ({})", found.map_or("", |l| l.id.as_str())))
                .unwrap_or("not found".into())
        );
    }
    let extra = map
        .map
        .loops
        .iter()
        .filter(|l| !matched.contains(l.id.as_str()))
        .count();
    println!(
        "  {loops_right} of {} right ({loops_detected} detected); {} loops in the map, {extra} outside key, {backchannel_loops} backchannel-only",
        key.len(),
        map.map.loops.len()
    );

    json!({
        "meeting": meeting["id"],
        "requests": recorded.len(),
        "latency": {
            "request_median_ms": percentile(&req_ms, 0.50).round(),
            "request_p95_ms": percentile(&req_ms, 0.95).round(),
            "delay_median_ms": percentile(&delay_ms, 0.50).round(),
            "delay_p95_ms": percentile(&delay_ms, 0.95).round(),
            "delay_max_ms": delay_ms.last().copied().unwrap_or(0.0).round(),
            "within_3s": within_3s,
            "within_3s_total": delay_ms.len(),
            "within_3s_pct": (within_3s_pct * 10.0).round() / 10.0,
        },
        "topics": topics_score,
        "loops": {
            "key_total": key.len(),
            "key_right": loops_right,
            "key_detected": loops_detected,
            "total": map.map.loops.len(),
            "extra": extra,
            "backchannel_only": backchannel_loops,
        },
    })
}
