//! Freezes an answer-keyed meeting into a per-passage decision suite.
//!
//! Runs the meeting's turns through the real `attune_core::session::Session`
//! in stream-time order (no wall-clock waiting) so passage grouping, text
//! cleanup and settling match the live app. At each settled passage, writes:
//!
//! - the stream time (`settled_s`) when the passage became settled,
//! - the state a decision model sees (from the meeting's answer key up to
//!   before this passage, so every model sees the same inputs),
//! - the `/v1/systemone` questions for that passage, and
//! - the expected answers derived from the key.
//!
//! ```sh
//! cargo run --locked -p attune-agents --example capture-decisions -- \
//!     crates/attune-agents/tests/fixtures/sales-call.json \
//!     [--out=bench/decisions/suite/en-sales-call.json] [--state=history|map]
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};

use attune_agents::live_map::decision::owner_label_for;
use attune_agents::live_map::view::{self, AgendaState};
use attune_agents::live_map::{LiveMap, LoopKind, LoopStatus, OpenLoop, Topic};
use attune_agents::meeting::AgendaItem;
use attune_core::alerts::Rule;
use attune_core::cleanup::readable;
use attune_core::engine::{AudioKind, EngineEvent, SpeakerEvent, SpeechEvent, TimedEvent};
use attune_core::language::Language;
use attune_core::meeting_types::MeetingType;
use attune_core::session::{Input, Session};
use attune_core::time::StreamTime;
use attune_core::transcript::{PassageId, SpeakerId, SpeakerSegment, Word};
use serde_json::{Map, Value, json};

/// Passages shown in the default (`history`) state, newest last.
const WINDOW: usize = 12;
/// Most recently active topics offered as choices beside `new` and `none`.
const TOPIC_CHOICES: usize = 6;
/// Most recent unresolved loops offered to a closing question.
const LOOP_CHOICES: usize = 8;

/// The synthetic sales call's alert key (matches `examples/live-map.rs`).
const SALES_ALERT_KEY: [(usize, &str); 4] = [(0, "t16"), (1, "t20"), (2, "t21"), (2, "t23")];
/// The custom alert rule the synthetic sales call runs beside its type's rules.
const SALES_OWN_RULE: (&str, &str) = (
    "Follow-up promised",
    "someone says they will check something and come back to the others",
);

struct Turn {
    id: String,
    speaker: u32,
    start: f64,
    end: f64,
    text: String,
}

struct SettledPassage {
    index: usize,
    alias: String,
    id: PassageId,
    speaker: Option<SpeakerId>,
    text: String,
    start: StreamTime,
    end: StreamTime,
    settled_s: f64,
    turns: Vec<String>,
    topic: Option<usize>,
}

struct KeyTopic {
    description: String,
    first_turn: String,
}

struct KeyLoop {
    turns: HashSet<String>,
    answer_turns: HashSet<String>,
    kind: LoopKind,
    description: String,
    optional: bool,
}

struct KeyOutcome {
    kind: String,
    turns: HashSet<String>,
    owner: Option<String>,
    optional: bool,
    also_accepted: HashSet<String>,
}

struct KeyAgenda {
    id: String,
    turns: HashSet<String>,
    done_turns: HashSet<String>,
    first_idx: Option<usize>,
    last_idx: Option<usize>,
}

fn main() -> Result<(), String> {
    let usage = "usage: capture-decisions MEETING.json [--out=FILE] [--state=history|map] [--window=N] [--speaker-names]";
    let (options, args): (Vec<String>, Vec<String>) =
        std::env::args().skip(1).partition(|a| a.starts_with("--"));
    let path = match args.as_slice() {
        [path] => path.as_str(),
        _ => return Err(usage.into()),
    };

    let mut out: Option<String> = None;
    let mut history: Option<usize> = Some(WINDOW);
    let mut use_speaker_names = false;
    for option in &options {
        if let Some(file) = option.strip_prefix("--out=") {
            out = Some(file.to_string());
        } else if option == "--state=map" {
            history = None;
        } else if option == "--state=history" {
            history = Some(WINDOW);
        } else if option == "--speaker-names" {
            use_speaker_names = true;
        } else if let Some(w) = option.strip_prefix("--window=") {
            let n: usize = w.parse().map_err(|_| usage.to_string())?;
            if n == 0 {
                return Err("--window must be at least 1".into());
            }
            history = Some(n);
        } else {
            return Err(usage.into());
        }
    }

    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let meeting: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}"))?;
    let suite = capture(&meeting, history, use_speaker_names)?;
    let encoded = serde_json::to_vec_pretty(&suite).map_err(|e| e.to_string())?;

    if let Some(out_path) = out {
        if let Some(parent) = std::path::Path::new(&out_path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("{out_path}: {e}"))?;
        }
        std::fs::write(&out_path, encoded).map_err(|e| format!("{out_path}: {e}"))?;
    } else {
        println!("{}", String::from_utf8(encoded).map_err(|e| e.to_string())?);
    }
    Ok(())
}

fn capture(
    meeting: &Value,
    history: Option<usize>,
    use_speaker_names: bool,
) -> Result<Value, String> {
    let meeting_id = meeting["id"].as_str().unwrap_or("meeting").to_string();
    let language_code = meeting["language"].as_str().unwrap_or("en").to_string();
    let language = if language_code == "da" {
        Language::Danish
    } else {
        Language::English
    };
    let meeting_type = MeetingType::built_in()
        .into_iter()
        .find(|t| meeting["type"].as_str() == Some(t.name.as_str()))
        .unwrap_or_default();

    let turns = parse_turns(meeting)?;
    let duration_s = turns.last().map_or(0.0, |t| t.end) + 3.0;

    let agenda_raw = meeting["agenda"].as_array().cloned().unwrap_or_default();
    let drafts: Vec<(String, String)> = agenda_raw
        .iter()
        .map(|item| {
            (
                item["topic"].as_str().unwrap_or("").to_string(),
                item["done_when"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let agenda = AgendaItem::agenda(&drafts);

    let mut rules = meeting_type.alert_rules.clone();
    if meeting_id == "en-sales-call" {
        rules.push(Rule::new(
            SALES_OWN_RULE.0,
            SALES_OWN_RULE.1,
            Default::default(),
        ));
    }

    // Drive the real Session synchronously in event-time order.
    let mut settled = run_session(&turns, duration_s)?;

    // Parse answer-key structures.
    let turn_order: HashMap<String, usize> = turns
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.clone(), i))
        .collect();
    let key_topics = parse_key_topics(meeting);
    let key_loops = parse_key_loops(meeting);
    let key_outcomes = parse_key_outcomes(meeting);
    let key_agenda = parse_key_agenda(&agenda_raw, &turn_order);
    let wrap_up_turns: HashSet<String> = meeting["wrap_up_turns"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_else(|| {
            if meeting_id == "en-sales-call" {
                HashSet::from(["t29".to_string()])
            } else {
                HashSet::new()
            }
        });

    let speaker_names = meeting["speakers"].as_object();
    let confirmed_names: BTreeMap<SpeakerId, String> = if use_speaker_names {
        speaker_names
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| {
                        let name = v.as_str()?.trim();
                        if name.is_empty() {
                            return None;
                        }
                        let sid = if k.eq_ignore_ascii_case("you") {
                            SpeakerId::YOU
                        } else {
                            let n = k.trim_start_matches("Speaker ").parse::<u32>().ok()?;
                            SpeakerId(n.checked_sub(1)?)
                        };
                        Some((sid, name.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let resolve_owner = |owner: &str| -> Option<String> {
        if let Some(map) = speaker_names {
            for (k, v) in map {
                if (v.as_str() == Some(owner) || k == owner)
                    && let Ok(n) = k.trim_start_matches("Speaker ").parse::<u32>()
                {
                    return Some(format!("S{n}"));
                }
            }
        }
        owner
            .trim_start_matches("Speaker ")
            .parse::<u32>()
            .ok()
            .map(|n| format!("S{n}"))
    };

    // Walk settled passages in order, updating an oracle LiveMap AFTER
    // capturing each passage's case so every model sees the exact pre-passage state.
    let mut map = LiveMap::with_agenda(&agenda);
    let mut active_oracle_loops: Vec<(usize, String)> = Vec::new(); // (key_loop_idx, map_loop_id)
    let mut opened_key_loops: HashSet<usize> = HashSet::new();
    let mut active_topic_idx: Option<usize> = None;

    let mut cases = Vec::with_capacity(settled.len());
    for i in 0..settled.len() {
        let window: Vec<usize> = match history {
            Some(n) => (i.saturating_sub(n - 1)..=i).collect(),
            None => vec![i],
        };
        let state = build_state(
            language,
            &meeting_type,
            &agenda,
            &map,
            &settled,
            i,
            &window,
            history.is_some(),
        );
        let questions = build_questions(
            &agenda,
            &rules,
            &map,
            &settled,
            i,
            &key_topics,
            &active_oracle_loops,
            &confirmed_names,
        );
        let expected = build_expected(
            &meeting_id,
            &settled[i],
            &map,
            &agenda,
            &key_agenda,
            &key_topics,
            active_topic_idx,
            &key_loops,
            &active_oracle_loops,
            &key_outcomes,
            &wrap_up_turns,
            &rules,
            &turn_order,
            &resolve_owner,
        );

        cases.push(json!({
            "index": i,
            "passage": settled[i].alias,
            "turns": settled[i].turns,
            "settled_s": round3(settled[i].settled_s),
            "state": state,
            "questions": questions,
            "expected": expected,
        }));

        // Advance oracle map with ground truth from this passage.
        advance_oracle(
            &mut map,
            &mut settled[i],
            &key_topics,
            &mut active_topic_idx,
            &key_loops,
            &mut opened_key_loops,
            &mut active_oracle_loops,
            &key_agenda,
            &wrap_up_turns,
        );
    }

    let passages_json: Vec<Value> = settled
        .iter()
        .map(|p| {
            json!({
                "index": p.index,
                "alias": p.alias,
                "id": p.id.0,
                "turns": p.turns,
                "speaker": speaker_label(p.speaker),
                "start_s": round3(p.start.as_secs_f64()),
                "end_s": round3(p.end.as_secs_f64()),
                "settled_s": round3(p.settled_s),
                "text": p.text,
            })
        })
        .collect();

    Ok(json!({
        "schema_version": 1,
        "state_mode": if history.is_some() { "history" } else { "map" },
        "window": history,
        "meeting": {
            "id": meeting_id,
            "language": language_code,
            "type": meeting_type.name,
            "duration_s": round3(duration_s),
            "turn_count": turns.len(),
            "passage_count": settled.len(),
        },
        "passages": passages_json,
        "cases": cases,
    }))
}

fn run_session(turns: &[Turn], duration_s: f64) -> Result<Vec<SettledPassage>, String> {
    let mut events = build_events(turns);
    events.sort_by_key(|e| e.at);

    let mut session = Session::recording();
    let mut seen: HashSet<PassageId> = HashSet::new();
    let mut out: Vec<SettledPassage> = Vec::new();

    let mut collect = |session: &Session, at_s: f64, ended: bool| {
        let snap = session.snapshot();
        let count = snap.passages.len();
        for (idx, p) in snap.passages.iter().enumerate() {
            let is_settled = ended || (idx + 1 < count && !p.is_draft() && p.speaker.is_some());
            if is_settled && seen.insert(p.id) {
                let index = out.len();
                let passage_turns: Vec<String> = turns
                    .iter()
                    .filter(|t| {
                        let s = StreamTime::from_secs_f64(t.start);
                        s >= p.start && s < p.end
                    })
                    .map(|t| t.id.clone())
                    .collect();
                out.push(SettledPassage {
                    index,
                    alias: format!("p{}", index + 1),
                    id: p.id,
                    speaker: p.speaker,
                    text: readable(&p.text()),
                    start: p.start,
                    end: p.end,
                    settled_s: at_s,
                    turns: passage_turns,
                    topic: None,
                });
            }
        }
    };

    for timed in events {
        let at_s = timed.at.as_secs_f64();
        session
            .handle(Input::Engine(AudioKind::Microphone, timed.event))
            .map_err(|e| format!("{e:?}"))?;
        collect(&session, at_s, false);
    }

    session.finish();
    collect(&session, duration_s, true);
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn build_state(
    language: Language,
    meeting_type: &MeetingType,
    agenda: &[AgendaItem],
    map: &LiveMap,
    settled: &[SettledPassage],
    current_idx: usize,
    window: &[usize],
    full_history: bool,
) -> String {
    let mut lines = vec![match language {
        Language::English => format!("MEETING: {}, held in English.", meeting_type.name),
        Language::Danish => format!("MEETING: {}, held in Danish.", meeting_type.name),
    }];
    if !agenda.is_empty() {
        lines.push("AGENDA:".into());
        for item in agenda {
            let state = match view::agenda_state(item, map) {
                AgendaState::Open => "not taken up yet",
                AgendaState::Discussed => "discussed, not done",
                AgendaState::Done => "done",
            };
            lines.push(match &item.done_when {
                Some(done) => format!("{}: {} (done when: {done}) [{state}]", item.id, item.topic),
                None => format!("{}: {} [{state}]", item.id, item.topic),
            });
        }
    }
    let topics: Vec<usize> = if full_history {
        (0..map.topics.len()).collect()
    } else {
        recent_topics(settled, current_idx)
    };
    if !topics.is_empty() {
        lines.push(if full_history {
            "TOPICS SO FAR:".into()
        } else {
            "RECENT TOPICS:".into()
        });
        for t in topics {
            lines.push(format!("{}: {}", map.topics[t].id, map.topics[t].label));
        }
    }
    let open = open_loops(map);
    if !open.is_empty() {
        lines.push("OPEN ITEMS:".into());
        for i in open {
            let l = &map.loops[i];
            lines.push(format!("{} ({}): {}", l.id, kind_name(l.kind), l.text));
        }
    }
    lines.push(if full_history {
        "TRANSCRIPT (most recent last):".into()
    } else {
        "NEW PASSAGES (most recent last):".into()
    });
    for &idx in window {
        let p = &settled[idx];
        lines.push(format!(
            "[{}] {}: {}",
            p.alias,
            speaker_label(p.speaker),
            p.text
        ));
    }
    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
fn build_questions(
    agenda: &[AgendaItem],
    rules: &[Rule],
    map: &LiveMap,
    settled: &[SettledPassage],
    index: usize,
    key_topics: &[KeyTopic],
    _active_loops: &[(usize, String)],
    confirmed_names: &BTreeMap<SpeakerId, String>,
) -> Map<String, Value> {
    let p = &settled[index].alias;
    let mut questions = Map::new();

    // Topic question (always asked when meeting has a topic key or existing topics).
    if !key_topics.is_empty() || !map.topics.is_empty() {
        let recent = recent_topics(settled, index);
        let mut options = Map::new();
        for &t in &recent {
            options.insert(map.topics[t].id.clone(), json!(map.topics[t].label));
        }
        options.insert(
            "new".into(),
            json!("A subject none of the listed topics covers"),
        );
        options.insert(
            "none".into(),
            json!(
                "Nothing to file: a greeting, a filler, an acknowledgement or a cut-off fragment"
            ),
        );
        questions.insert(
            "topic".into(),
            json!({
                "type": "choice",
                "instructions": format!("Which topic is passage [{p}] about?"),
                "criteria": options,
            }),
        );
    }

    // Open loop opened by this passage.
    questions.insert(
        "loop".into(),
        json!({
            "type": "choice",
            "instructions": format!("What does passage [{p}] leave open?"),
            "criteria": {
                "none": "It leaves nothing open",
                "question": "It asks a question that it does not answer itself",
                "disagreement": "Speakers disagree and it is not settled",
                "parked": "Someone explicitly puts a subject off for later",
            },
        }),
    );

    // Open loop closed by this passage.
    let open = open_loops(map);
    if !open.is_empty() {
        let mut options = Map::new();
        for &l in &open {
            options.insert(map.loops[l].id.clone(), json!(map.loops[l].text));
        }
        options.insert(
            "none".into(),
            json!("It answers, settles or decides none of the open items"),
        );
        questions.insert(
            "closes".into(),
            json!({
                "type": "choice",
                "instructions": format!("Which open item does passage [{p}] answer, settle or decide?"),
                "criteria": options,
            }),
        );
    }

    // Agenda discussed and done-when.
    let not_done: Vec<&AgendaItem> = agenda
        .iter()
        .filter(|item| view::agenda_state(item, map) != AgendaState::Done)
        .collect();
    if !not_done.is_empty() {
        let mut options = Map::new();
        for item in &not_done {
            options.insert(item.id.clone(), json!(item.topic));
        }
        options.insert("none".into(), json!("None of these agenda items"));
        questions.insert(
            "agenda".into(),
            json!({
                "type": "choice",
                "instructions": format!("Which agenda item does passage [{p}] discuss? Listing what the meeting will cover does not discuss an item."),
                "criteria": options,
            }),
        );
        for item in &not_done {
            if let Some(done_when) = &item.done_when {
                questions.insert(
                    format!("done_{}", item.id),
                    json!({
                        "type": "noul",
                        "instructions": format!("Agenda item {} ({}) is done when: {done_when}. Does passage [{p}] meet that?", item.id, item.topic),
                    }),
                );
            }
        }
    }

    // Decisions, actions and owner.
    questions.insert(
        "decision".into(),
        json!({
            "type": "noul",
            "instructions": format!("Does passage [{p}] state a decision the meeting takes?"),
        }),
    );
    questions.insert(
        "action".into(),
        json!({
            "type": "noul",
            "instructions": format!("In passage [{p}], does someone take on a task to do after the meeting?"),
        }),
    );

    let mut owners = Map::new();
    let mut speakers: Vec<SpeakerId> = settled[..=index].iter().filter_map(|k| k.speaker).collect();
    speakers.sort();
    speakers.dedup();
    for s in &speakers {
        owners.insert(
            owner_key(*s),
            json!(owner_label_for(
                *s,
                confirmed_names.get(s).map(String::as_str)
            )),
        );
    }
    owners.insert("nobody".into(), json!("Nobody takes a task on"));
    questions.insert(
        "owner".into(),
        json!({
            "type": "choice",
            "instructions": format!("Who takes on the task in passage [{p}]?"),
            "criteria": owners,
        }),
    );

    if map.wrap_up.is_none() {
        questions.insert(
            "wrap_up".into(),
            json!({
                "type": "noul",
                "instructions": format!("In passage [{p}], does someone move to end the meeting?"),
            }),
        );
    }

    for (n, rule) in rules.iter().enumerate() {
        questions.insert(
            format!("alert_{n}"),
            json!({
                "type": "noul",
                "instructions": format!("Does passage [{p}] meet this condition: {}?", condition(&rule.when)),
            }),
        );
    }

    questions
}

#[allow(clippy::too_many_arguments)]
fn build_expected(
    meeting_id: &str,
    passage: &SettledPassage,
    map: &LiveMap,
    agenda: &[AgendaItem],
    key_agenda: &[KeyAgenda],
    key_topics: &[KeyTopic],
    active_topic_idx: Option<usize>,
    key_loops: &[KeyLoop],
    active_oracle_loops: &[(usize, String)],
    key_outcomes: &[KeyOutcome],
    wrap_up_turns: &HashSet<String>,
    rules: &[Rule],
    turn_order: &HashMap<String, usize>,
    resolve_owner: &dyn Fn(&str) -> Option<String>,
) -> Map<String, Value> {
    let mut expected = Map::new();
    let pturns: HashSet<&str> = passage.turns.iter().map(String::as_str).collect();
    let hits = |set: &HashSet<String>| set.iter().any(|t| pturns.contains(t.as_str()));

    // Topic expected (when the meeting key defines topic spans).
    if !key_topics.is_empty() {
        let starts_new = key_topics
            .iter()
            .any(|kt| pturns.contains(kt.first_turn.as_str()));
        if starts_new {
            expected.insert("topic".into(), json!({"kind": "topic", "want": "new"}));
        } else if let Some(t) = active_topic_idx {
            // Allow either the current oracle topic or "none" on short filler passages.
            let word_count = passage.text.split_whitespace().count();
            if word_count >= 5 {
                expected.insert(
                    "topic".into(),
                    json!({"kind": "topic", "want": map.topics[t].id}),
                );
            }
        }
    }

    // Loop opened.
    let req_loop = key_loops.iter().find(|kl| !kl.optional && hits(&kl.turns));
    let opt_loop = key_loops.iter().find(|kl| kl.optional && hits(&kl.turns));
    if let Some(kl) = req_loop {
        expected.insert(
            "loop".into(),
            json!({"kind": "loop", "want": kind_name(kl.kind)}),
        );
    } else if opt_loop.is_none() {
        expected.insert("loop".into(), json!({"kind": "loop", "want": "none"}));
    }

    // Loop closed (only when open loops are offered).
    if !open_loops(map).is_empty() {
        let closed = active_oracle_loops
            .iter()
            .find(|(ki, _)| hits(&key_loops[*ki].answer_turns));
        let want = closed.map_or("none", |(_, id)| id.as_str());
        expected.insert("closes".into(), json!({"kind": "closes", "want": want}));
    }

    // Agenda discussed and done-when.
    let not_done: Vec<&AgendaItem> = agenda
        .iter()
        .filter(|item| view::agenda_state(item, map) != AgendaState::Done)
        .collect();
    if !not_done.is_empty() {
        let hit_item = not_done.iter().find(|item| {
            key_agenda
                .iter()
                .find(|ka| ka.id == item.id)
                .is_some_and(|ka| hits(&ka.turns))
        });
        if let Some(item) = hit_item {
            expected.insert("agenda".into(), json!({"kind": "agenda", "want": item.id}));
        } else {
            // Only assert "none" when this passage lies outside every active
            // agenda item's annotated turn span, avoiding false negatives on
            // unannotated turns in the middle of an agenda item.
            let p_indices: Vec<usize> = passage
                .turns
                .iter()
                .filter_map(|t| turn_order.get(t).copied())
                .collect();
            let inside_any_span = !p_indices.is_empty()
                && not_done.iter().any(|item| {
                    key_agenda
                        .iter()
                        .find(|ka| ka.id == item.id)
                        .is_some_and(|ka| match (ka.first_idx, ka.last_idx) {
                            (Some(lo), Some(hi)) => {
                                p_indices.iter().any(|&idx| idx >= lo && idx <= hi)
                            }
                            _ => false,
                        })
                });
            if !inside_any_span {
                expected.insert("agenda".into(), json!({"kind": "agenda", "want": "none"}));
            }
        }

        for item in &not_done {
            if item.done_when.is_some() {
                let is_done = key_agenda
                    .iter()
                    .find(|ka| ka.id == item.id)
                    .is_some_and(|ka| hits(&ka.done_turns));
                expected.insert(
                    format!("done_{}", item.id),
                    json!({"kind": "agenda_done", "want": if is_done { "true" } else { "false" }}),
                );
            }
        }
    }

    // Decisions.
    let req_dec = key_outcomes
        .iter()
        .any(|o| !o.optional && o.kind == "decision" && hits(&o.turns));
    let opt_dec = key_outcomes.iter().any(|o| {
        (o.optional && o.kind == "decision" || o.also_accepted.contains("decision"))
            && hits(&o.turns)
    });
    if req_dec {
        expected.insert(
            "decision".into(),
            json!({"kind": "decision", "want": "true"}),
        );
    } else if !opt_dec {
        expected.insert(
            "decision".into(),
            json!({"kind": "decision", "want": "false"}),
        );
    }

    // Actions and owner.
    let req_act = key_outcomes
        .iter()
        .find(|o| !o.optional && o.kind == "action_item" && hits(&o.turns));
    let opt_act = key_outcomes.iter().any(|o| {
        (o.optional && o.kind == "action_item" || o.also_accepted.contains("action_item"))
            && hits(&o.turns)
    });
    if let Some(act) = req_act {
        expected.insert("action".into(), json!({"kind": "action", "want": "true"}));
        if let Some(owner) = act.owner.as_deref().and_then(resolve_owner) {
            expected.insert("owner".into(), json!({"kind": "owner", "want": owner}));
        }
    } else if !opt_act {
        expected.insert("action".into(), json!({"kind": "action", "want": "false"}));
    }

    // Wrap-up.
    if map.wrap_up.is_none() && !wrap_up_turns.is_empty() {
        let is_wrap = hits(wrap_up_turns);
        expected.insert(
            "wrap_up".into(),
            json!({"kind": "wrap_up", "want": if is_wrap { "true" } else { "false" }}),
        );
    }

    // Alerts (synthetic sales call has a per-rule alert key).
    if meeting_id == "en-sales-call" {
        for n in 0..rules.len() {
            let hit = SALES_ALERT_KEY
                .iter()
                .any(|(rule_idx, turn)| *rule_idx == n && pturns.contains(turn));
            expected.insert(
                format!("alert_{n}"),
                json!({
                    "kind": "alert",
                    "rule": n,
                    "want": if hit { "true" } else { "false" },
                }),
            );
        }
    }

    expected
}

#[allow(clippy::too_many_arguments)]
fn advance_oracle(
    map: &mut LiveMap,
    passage: &mut SettledPassage,
    key_topics: &[KeyTopic],
    active_topic_idx: &mut Option<usize>,
    key_loops: &[KeyLoop],
    opened_key_loops: &mut HashSet<usize>,
    active_oracle_loops: &mut Vec<(usize, String)>,
    key_agenda: &[KeyAgenda],
    wrap_up_turns: &HashSet<String>,
) {
    let pturns: HashSet<&str> = passage.turns.iter().map(String::as_str).collect();
    let hits = |set: &HashSet<String>| set.iter().any(|t| pturns.contains(t.as_str()));

    // Agenda progress.
    for ka in key_agenda {
        if let Some(progress) = map.agenda.iter_mut().find(|a| a.id == ka.id) {
            if hits(&ka.turns) {
                progress.discussed.push(passage.id);
            }
            if hits(&ka.done_turns) {
                progress.done.push(passage.id);
            }
        }
    }

    // Topic transitions from the key (or agenda items for meetings without explicit topics).
    if let Some(kt) = key_topics
        .iter()
        .find(|kt| pturns.contains(kt.first_turn.as_str()))
    {
        let idx = map.topics.len();
        map.topics.push(Topic {
            id: format!("T{}", idx + 1),
            label: kt.description.clone(),
            passages: vec![passage.id],
            summary: None,
        });
        *active_topic_idx = Some(idx);
        passage.topic = Some(idx);
    } else if let Some(idx) = *active_topic_idx {
        map.topics[idx].passages.push(passage.id);
        passage.topic = Some(idx);
    }

    // Close open oracle loops whose answer_turns hit this passage.
    let mut still_active = Vec::new();
    for (ki, loop_id) in active_oracle_loops.drain(..) {
        if hits(&key_loops[ki].answer_turns) {
            if let Some(l) = map.loops.iter_mut().find(|l| l.id == loop_id) {
                l.status = LoopStatus::Closed;
                l.closing.push(passage.id);
            }
        } else {
            still_active.push((ki, loop_id));
        }
    }
    *active_oracle_loops = still_active;

    // Open required key loops on their first matching passage.
    for (ki, kl) in key_loops.iter().enumerate() {
        if kl.optional || opened_key_loops.contains(&ki) || !hits(&kl.turns) {
            continue;
        }
        opened_key_loops.insert(ki);
        let loop_id = format!("L{}", map.loops.len() + 1);
        map.loops.push(OpenLoop {
            id: loop_id.clone(),
            kind: kl.kind,
            text: kl.description.clone(),
            status: if kl.kind == LoopKind::Parked {
                LoopStatus::Parked
            } else {
                LoopStatus::Open
            },
            passages: vec![passage.id],
            outcome: None,
            closing: Vec::new(),
            edited: false,
        });
        active_oracle_loops.push((ki, loop_id));
    }

    if map.wrap_up.is_none() && hits(wrap_up_turns) {
        map.wrap_up = Some(passage.id);
    }
}

fn recent_topics(settled: &[SettledPassage], before: usize) -> Vec<usize> {
    let mut recent = Vec::new();
    for p in settled[..before].iter().rev() {
        if let Some(t) = p.topic
            && !recent.contains(&t)
        {
            recent.push(t);
        }
        if recent.len() == TOPIC_CHOICES {
            break;
        }
    }
    recent
}

fn open_loops(map: &LiveMap) -> Vec<usize> {
    map.loops
        .iter()
        .enumerate()
        .filter(|(_, l)| l.is_unresolved() && !l.edited)
        .map(|(i, _)| i)
        .rev()
        .take(LOOP_CHOICES)
        .collect()
}

fn parse_turns(meeting: &Value) -> Result<Vec<Turn>, String> {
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

fn build_events(turns: &[Turn]) -> Vec<TimedEvent> {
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

fn parse_key_topics(meeting: &Value) -> Vec<KeyTopic> {
    meeting["topics"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some(KeyTopic {
                        description: t["description"].as_str()?.to_string(),
                        first_turn: t["first_turn"].as_str()?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_key_loops(meeting: &Value) -> Vec<KeyLoop> {
    meeting["loops"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|l| {
                    let status = l["status"].as_str().unwrap_or("open");
                    let desc = l["description"].as_str().unwrap_or("").to_string();
                    let lower = desc.to_lowercase();
                    let kind = if status == "parked" {
                        LoopKind::Parked
                    } else if lower.contains("disagree") || lower.contains("uenighed") {
                        LoopKind::Disagreement
                    } else {
                        LoopKind::Question
                    };
                    KeyLoop {
                        turns: string_set(&l["turns"]),
                        answer_turns: string_set(&l["answer_turns"]),
                        kind,
                        description: desc,
                        optional: l["optional"].as_bool().unwrap_or(false),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_key_outcomes(meeting: &Value) -> Vec<KeyOutcome> {
    meeting["outcomes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|o| KeyOutcome {
                    kind: o["kind"].as_str().unwrap_or("").to_string(),
                    turns: string_set(&o["turns"]),
                    owner: o["owner"].as_str().map(String::from),
                    optional: o["optional"].as_bool().unwrap_or(false),
                    also_accepted: o["also_accepted"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(|s| s.to_lowercase())
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_key_agenda(agenda: &[Value], turn_order: &HashMap<String, usize>) -> Vec<KeyAgenda> {
    agenda
        .iter()
        .map(|a| {
            let turns = string_set(&a["turns"]);
            let done_turns = string_set(&a["done_turns"]);
            let mut indices: Vec<usize> = turns
                .iter()
                .chain(done_turns.iter())
                .filter_map(|t| turn_order.get(t).copied())
                .collect();
            indices.sort_unstable();
            KeyAgenda {
                id: a["id"].as_str().unwrap_or("").to_string(),
                turns,
                done_turns,
                first_idx: indices.first().copied(),
                last_idx: indices.last().copied(),
            }
        })
        .collect()
}

fn string_set(val: &Value) -> HashSet<String> {
    val.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn speaker_label(speaker: Option<SpeakerId>) -> String {
    match speaker {
        Some(SpeakerId::YOU) => "You".into(),
        Some(SpeakerId(n)) => format!("Speaker {}", n + 1),
        None => "Someone".into(),
    }
}

fn owner_key(speaker: SpeakerId) -> String {
    if speaker == SpeakerId::YOU {
        "S0".into()
    } else {
        format!("S{}", speaker.0 + 1)
    }
}

fn kind_name(kind: LoopKind) -> &'static str {
    match kind {
        LoopKind::Question => "question",
        LoopKind::Disagreement => "disagreement",
        LoopKind::Parked => "parked",
    }
}

fn condition(when: &str) -> String {
    let lower = when.to_lowercase();
    for lead in ["alert me when", "alert me if", "whenever", "when"] {
        if lower.starts_with(lead) {
            return when[lead.len()..]
                .trim_start_matches(['…', '.', ' '])
                .trim()
                .to_string();
        }
    }
    when.to_string()
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
