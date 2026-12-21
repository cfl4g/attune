//! What the model proposes after reading new passages: the topic of every
//! new one, the topics that are new, the summaries asked for, and changes
//! to loops, themes and the agenda, all citing passages by the alias the
//! request gave them.

use serde_json::{Map, Value};

use super::LoopKind;

/// A topic a reply introduces, or a summary it rewrites.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopicUpdate {
    pub slug: String,
    pub label: Option<String>,
    pub summary: Option<String>,
}

/// A new passage's topic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnTopic {
    Slug(String),
    /// "=": the topic of the passage before it in the meeting.
    SameAsPrevious,
    /// "none": a passage with nothing to map, such as a cut-off fragment.
    None,
}

/// One change to a loop, a theme or the agenda, citing passages by alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    OpenLoop {
        id: String,
        kind: LoopKind,
        text: String,
        turns: Vec<String>,
    },
    ParkLoop {
        id: String,
        turns: Vec<String>,
    },
    ReopenLoop {
        id: String,
        turns: Vec<String>,
    },
    CloseLoop {
        id: String,
        outcome: String,
        turns: Vec<String>,
    },
    /// A known ID adds passages and may reword it; a new one needs text.
    Theme {
        id: Option<String>,
        text: Option<String>,
        turns: Vec<String>,
    },
    WrapUp {
        turns: Vec<String>,
    },
    /// The meeting took up an agenda item, or met its done-when. Replies
    /// give it under "agenda" rather than in "ops".
    Agenda {
        id: String,
        done: bool,
        turns: Vec<String>,
    },
}

impl Op {
    pub fn turns(&self) -> &[String] {
        match self {
            Op::OpenLoop { turns, .. }
            | Op::ParkLoop { turns, .. }
            | Op::ReopenLoop { turns, .. }
            | Op::CloseLoop { turns, .. }
            | Op::Theme { turns, .. }
            | Op::WrapUp { turns }
            | Op::Agenda { turns, .. } => turns,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// Topics this reply introduces.
    pub topics: Vec<TopicUpdate>,
    /// Rewritten summaries of existing topics.
    pub summaries: Vec<TopicUpdate>,
    /// Every new passage's topic, by alias, in the reply's order.
    pub turn_topics: Vec<(String, TurnTopic)>,
    pub ops: Vec<Op>,
}

/// "=" in `turn_topics`.
pub const SAME_AS_PREVIOUS: &str = "=";
/// The `turn_topics` value that leaves a passage out of every topic.
pub const NO_TOPIC: &str = "none";

impl Reply {
    /// Parses the model's reply: one JSON object, or one inside prose or a
    /// code fence. Items that do not parse are counted, not fatal. `None`
    /// when there is no such object or it has none of the reply's keys.
    pub fn parse(text: &str) -> Option<(Reply, usize)> {
        let object = first_object(text)?;
        if !["turn_topics", "ops", "summaries"]
            .iter()
            .any(|key| object.contains_key(*key))
        {
            return None;
        }
        let mut reply = Reply::default();
        let mut invalid = 0;
        for item in array(&object, "topics") {
            match item
                .as_object()
                .and_then(|o| Some((o, string(o.get("topic"))?)))
            {
                Some((o, slug)) if !is_no_topic(&slug) => reply.topics.push(TopicUpdate {
                    slug,
                    label: string(o.get("label")),
                    summary: summary(o.get("summary")),
                }),
                _ => invalid += 1,
            }
        }
        for (slug, value) in object
            .get("summaries")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            match value.as_object() {
                Some(o) => reply.summaries.push(TopicUpdate {
                    slug: slug.clone(),
                    label: string(o.get("label")),
                    summary: summary(o.get("summary")),
                }),
                None => invalid += 1,
            }
        }
        for (alias, value) in object
            .get("turn_topics")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let alias = alias.trim().to_string();
            let topic = match value {
                Value::Null => TurnTopic::None,
                value => match string(Some(value)) {
                    Some(slug) if slug == SAME_AS_PREVIOUS => TurnTopic::SameAsPrevious,
                    Some(slug) if is_no_topic(&slug) => TurnTopic::None,
                    Some(slug) => TurnTopic::Slug(slug),
                    None => {
                        invalid += 1;
                        continue;
                    }
                },
            };
            reply.turn_topics.push((alias, topic));
        }
        for item in array(&object, "ops") {
            match item.as_object().and_then(op) {
                Some(op) => reply.ops.push(op),
                None => invalid += 1,
            }
        }
        // An agenda item the new passages take up or finish; "no" for one
        // they do not.
        let agenda = object.get("agenda").and_then(Value::as_object);
        let mut ids: Vec<&String> = agenda.into_iter().flat_map(|a| a.keys()).collect();
        ids.sort();
        for id in ids {
            let Some(entry) = agenda.and_then(|a| a.get(id)) else {
                continue;
            };
            if entry.as_str() == Some("no") {
                continue;
            }
            let state = entry.get("state").and_then(Value::as_str);
            match (state, entry.get("turns").and_then(Value::as_array)) {
                (Some(state @ ("discussed" | "done")), Some(turns)) => reply.ops.push(Op::Agenda {
                    id: id.trim().to_string(),
                    done: state == "done",
                    turns: aliases(turns),
                }),
                _ => invalid += 1,
            }
        }
        Some((reply, invalid))
    }
}

fn op(object: &Map<String, Value>) -> Option<Op> {
    let field = |key: &str| string(object.get(key));
    let turns = object
        .get("turns")
        .and_then(Value::as_array)
        .map(|t| aliases(t))
        .unwrap_or_default();
    Some(match field("op")?.as_str() {
        "open_loop" => Op::OpenLoop {
            id: field("id")?,
            kind: LoopKind::from_code(&field("kind")?)?,
            text: field("text")?,
            turns,
        },
        "park_loop" => Op::ParkLoop {
            id: field("id")?,
            turns,
        },
        "reopen_loop" => Op::ReopenLoop {
            id: field("id")?,
            turns,
        },
        "close_loop" => Op::CloseLoop {
            id: field("id")?,
            outcome: field("outcome")?,
            turns,
        },
        "theme" => {
            let (id, text) = (field("id"), field("text").or_else(|| field("theme")));
            if id.is_none() && text.is_none() {
                return None;
            }
            Op::Theme { id, text, turns }
        }
        "wrap_up" => Op::WrapUp { turns },
        _ => return None,
    })
}

fn aliases(turns: &[Value]) -> Vec<String> {
    turns
        .iter()
        .filter_map(|t| Some(t.as_str()?.trim().to_string()))
        .collect()
}

fn array<'a>(object: &'a Map<String, Value>, key: &str) -> impl Iterator<Item = &'a Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// A trimmed, non-empty string.
fn string(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// A word a model writes for "no topic" in place of a slug.
fn is_no_topic(slug: &str) -> bool {
    ["none", "null", "nil", "undefined", "no-topic", "n/a"]
        .iter()
        .any(|word| slug.eq_ignore_ascii_case(word))
}

/// A summary, unless it is a placeholder a model writes for a topic it has
/// nothing to say about yet ("No content available."): such a summary is
/// left out, so it is asked for again. Only these exact phrases count.
fn summary(value: Option<&Value>) -> Option<String> {
    const PLACEHOLDERS: [&str; 18] = [
        "none",
        "null",
        "n/a",
        "tbd",
        "no content",
        "no content available",
        "no content yet",
        "no summary",
        "no summary available",
        "no summary yet",
        "nothing to summarize",
        "not available",
        "intet indhold",
        "intet indhold tilgængeligt",
        "ingen indhold",
        "ingen opsummering",
        "ingen resumé",
        "",
    ];
    let text = string(value)?;
    let key = text
        .to_lowercase()
        .trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!PLACEHOLDERS.contains(&key.as_str())).then_some(text)
}

/// The first JSON object in `text`: the whole of it, or from its first `{`
/// to its last `}` when prose or a code fence surrounds it.
fn first_object(text: &str) -> Option<Map<String, Value>> {
    let parse = |slice: &str| {
        serde_json::from_str::<Value>(slice)
            .ok()?
            .as_object()
            .cloned()
    };
    parse(text.trim()).or_else(|| {
        let start = text.find('{')?;
        let end = text.rfind('}')?;
        parse(text.get(start..=end)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_topics_turns_ops_and_agenda_from_a_fenced_reply() {
        let text = r#"Here it is:
```json
{"topics":[{"topic":"pricing","label":"Pricing","summary":"No summary yet."}],
 "turn_topics":{"t1":"pricing","t2":"=","t3":"none"},
 "ops":[{"op":"open_loop","id":"L1","kind":"question","text":"Dutch VAT?","turns":["t2"]},
        {"op":"teleport","turns":["t1"]}],
 "agenda":{"A2":"no","A1":{"state":"done","turns":["t1"]}}}
```"#;
        let (reply, invalid) = Reply::parse(text).unwrap();
        assert_eq!(invalid, 1, "the unknown op is counted, not fatal");
        assert_eq!(
            reply.topics[0].summary, None,
            "a placeholder summary is dropped"
        );
        assert_eq!(
            reply.turn_topics,
            [
                ("t1".into(), TurnTopic::Slug("pricing".into())),
                ("t2".into(), TurnTopic::SameAsPrevious),
                ("t3".into(), TurnTopic::None),
            ]
        );
        assert_eq!(
            reply.ops,
            [
                Op::OpenLoop {
                    id: "L1".into(),
                    kind: LoopKind::Question,
                    text: "Dutch VAT?".into(),
                    turns: vec!["t2".into()]
                },
                Op::Agenda {
                    id: "A1".into(),
                    done: true,
                    turns: vec!["t1".into()]
                },
            ]
        );
    }

    #[test]
    fn parse_refuses_an_object_without_the_reply_keys() {
        assert_eq!(Reply::parse(r#"{"title":"x"}"#), None);
        assert_eq!(Reply::parse("not json"), None);
    }
}
