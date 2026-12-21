//! The reply's JSON schema for one request, which `llama-server` enforces
//! while the model writes. Every new passage
//! gets a topic or "none"; cited passages are ones the request showed; a
//! loop or theme ID is one the map has, in a state the operation applies
//! to, and never a loop the person changed. What the schema leaves out cannot be written at all.
//!
//! Every array and string is bounded, so a model that loops under the
//! grammar still ends with valid JSON instead of filling the context.
//! Property order matters: the server writes properties in schema order, so
//! topics come before the operations that build on them (`serde_json`'s
//! `preserve_order` keeps it).

use serde_json::{Map, Value, json};

use super::{LiveMap, LoopKind, LoopStatus};

pub const SLUG_PATTERN: &str = "^[a-z0-9][a-z0-9-]{0,39}$";
pub const LOOP_ID_PATTERN: &str = "^L[0-9]{1,4}$";
pub const THEME_ID_PATTERN: &str = "^T[0-9]{1,4}$";

/// What one request asks for.
#[derive(Clone, Debug, Default)]
pub struct Shape<'a> {
    /// The new passages' aliases, in meeting order.
    pub new_turns: &'a [String],
    /// Every alias the request shows, which operations may cite.
    pub citable: &'a [String],
    /// A passage before the first new one has a topic, so it may say "=".
    pub first_follows_a_topic: bool,
    /// Topics whose summary is due; each must get one.
    pub summaries_due: &'a [String],
    /// A loop opened in the reply may also be closed in it (the small
    /// Gemma's prompts).
    pub closes_new_loops: bool,
}

fn enumeration<S: AsRef<str>>(values: &[S]) -> Value {
    json!({"type": "string", "enum": values.iter().map(|v| v.as_ref()).collect::<Vec<_>>()})
}

fn text(max: u32) -> Value {
    json!({"type": "string", "maxLength": max})
}

fn object(properties: Vec<(String, Value)>, optional: &[&str]) -> Value {
    let required: Vec<Value> = properties
        .iter()
        .filter(|(key, _)| !optional.contains(&key.as_str()))
        .map(|(key, _)| Value::String(key.clone()))
        .collect();
    json!({
        "type": "object",
        "properties": Map::from_iter(properties),
        "required": required,
        "additionalProperties": false,
    })
}

/// The schema of the reply to one request about `map`.
pub fn for_map(map: &LiveMap, shape: &Shape) -> Value {
    let turns =
        json!({"type": "array", "items": enumeration(shape.citable), "minItems": 1, "maxItems": 8});
    let slug = json!({"type": "string", "pattern": SLUG_PATTERN});
    let known: Vec<&str> = map.topics.iter().map(|t| t.id.as_str()).collect();
    let mut topic_choices: Vec<Value> = Vec::new();
    if !known.is_empty() {
        topic_choices.push(enumeration(&known));
    }
    topic_choices.push(slug.clone());
    let mut topic_or_same = topic_choices.clone();
    topic_or_same.push(enumeration(&[super::reply::SAME_AS_PREVIOUS]));
    topic_choices.push(enumeration(&[super::reply::NO_TOPIC]));
    topic_or_same.push(enumeration(&[super::reply::NO_TOPIC]));
    let turn_topics = shape
        .new_turns
        .iter()
        .enumerate()
        .map(|(index, alias)| {
            let choices = if index == 0 && !shape.first_follows_a_topic {
                &topic_choices
            } else {
                &topic_or_same
            };
            (alias.clone(), json!({"anyOf": choices}))
        })
        .collect();

    let op = |name: &str, fields: Vec<(&str, Value)>, optional: &[&str]| {
        let mut properties = vec![("op".to_string(), enumeration(&[name]))];
        properties.extend(fields.into_iter().map(|(k, v)| (k.to_string(), v)));
        properties.push(("turns".to_string(), turns.clone()));
        object(properties, optional)
    };
    // The person's loops are left out: the model may no longer change them.
    let ids = |keep: &dyn Fn(LoopStatus) -> bool| -> Vec<&str> {
        map.models_loops()
            .filter(|l| keep(l.status))
            .map(|l| l.id.as_str())
            .collect()
    };
    let parkable = ids(&|s| s == LoopStatus::Open);
    let reopenable = ids(&|s| s != LoopStatus::Open);
    let closable = ids(&|s| s != LoopStatus::Closed);
    let themes: Vec<&str> = map.themes.iter().map(|t| t.id.as_str()).collect();
    let new_loop_id = json!({"type": "string", "pattern": LOOP_ID_PATTERN});
    let kinds: Vec<&str> = LoopKind::ALL.iter().map(|k| k.code()).collect();
    let mut ops = vec![op(
        "open_loop",
        vec![
            ("id", new_loop_id.clone()),
            ("kind", enumeration(&kinds)),
            ("text", text(200)),
        ],
        &[],
    )];
    if !parkable.is_empty() {
        ops.push(op("park_loop", vec![("id", enumeration(&parkable))], &[]));
    }
    if !reopenable.is_empty() {
        ops.push(op(
            "reopen_loop",
            vec![("id", enumeration(&reopenable))],
            &[],
        ));
    }
    if shape.closes_new_loops {
        let id = if closable.is_empty() {
            new_loop_id
        } else {
            json!({"anyOf": [enumeration(&closable), new_loop_id]})
        };
        ops.push(op(
            "close_loop",
            vec![("id", id), ("outcome", text(200))],
            &[],
        ));
    } else if !closable.is_empty() {
        ops.push(op(
            "close_loop",
            vec![("id", enumeration(&closable)), ("outcome", text(200))],
            &[],
        ));
    }
    if !themes.is_empty() {
        ops.push(op(
            "theme",
            vec![("id", enumeration(&themes)), ("text", text(160))],
            &["text"],
        ));
    }
    ops.push(op(
        "theme",
        vec![
            ("id", json!({"type": "string", "pattern": THEME_ID_PATTERN})),
            ("text", text(160)),
        ],
        &[],
    ));
    ops.push(op("wrap_up", vec![], &[]));

    let mut properties: Vec<(String, Value)> = Vec::new();
    if !shape.summaries_due.is_empty() {
        let entry = object(
            vec![("label".into(), text(80)), ("summary".into(), text(420))],
            &[],
        );
        properties.push((
            "summaries".into(),
            object(
                shape
                    .summaries_due
                    .iter()
                    .map(|slug| (slug.clone(), entry.clone()))
                    .collect(),
                &[],
            ),
        ));
    }
    properties.push((
        "topics".into(),
        json!({"type": "array", "items": object(
            vec![("topic".into(), slug), ("label".into(), text(80)), ("summary".into(), text(420))],
            &[],
        ), "maxItems": 12}),
    ));
    properties.push(("turn_topics".into(), object(turn_topics, &[])));
    properties.push((
        "ops".into(),
        json!({"type": "array", "items": {"anyOf": ops}, "maxItems": 16}),
    ));
    // Every agenda item not yet done gets an answer for the new passages,
    // as every new passage gets a topic. Only a meeting with an agenda has
    // the key.
    let open_items: Vec<&str> = map
        .agenda
        .iter()
        .filter(|a| a.done.is_empty())
        .map(|a| a.id.as_str())
        .collect();
    if !open_items.is_empty() && !shape.new_turns.is_empty() {
        let entry = json!({"anyOf": [
            enumeration(&["no"]),
            object(vec![("state".into(), enumeration(&["discussed", "done"])), ("turns".into(), turns.clone())], &[]),
        ]});
        properties.push((
            "agenda".into(),
            object(
                open_items
                    .iter()
                    .map(|id| (id.to_string(), entry.clone()))
                    .collect(),
                &[],
            ),
        ));
    }
    object(properties, &[])
}
