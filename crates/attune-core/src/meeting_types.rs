//! Meeting types: what a meeting is held for, as the language-model passes
//! read it. A type fills fixed slots of the passes and never carries prompt
//! text of its own: look-for kinds go to outcome extraction and the
//! summary's lists, alert rules to the alerts' thread, summary sections to
//! the summary (`attune_agents::synthesis`, `attune_agents::alerts`).
//!
//! Four types are built in and read only ([`MeetingType::built_in`]); the
//! person makes their own by duplicating one and editing it, kept in the
//! app's `settings.json`. Every field is cut to a limit as
//! [`crate::terms::Terms`] cuts terms, whenever a type is made or read
//! ([`MeetingType::new`]), so a hand-edited file cannot pass the limits.
//!
//! A meeting keeps the type it ran with in its brief (`outcomes.json`,
//! [`crate::outcomes::Brief::meeting_type`]), as alerts keep their rules: a
//! built-in by its ID, one of the person's whole, so its outcomes, its
//! summary and Continue still read it after the person edits or deletes
//! the type ([`stored`]).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::alerts::{Level, Rule};

/// One extra kind of outcome to catch, beside the four every meeting has:
/// its name, and one line saying what counts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LookFor {
    pub name: String,
    pub description: String,
}

impl LookFor {
    /// At most this many characters in a name, and in a description.
    pub const MAX_NAME: usize = 40;
    pub const MAX_DESCRIPTION: usize = 200;

    /// A kind as typed: runs of whitespace become one space and text is cut
    /// to the limits.
    pub fn new(name: &str, description: &str) -> LookFor {
        LookFor {
            name: cut(name, Self::MAX_NAME),
            description: cut(description, Self::MAX_DESCRIPTION),
        }
    }
}

/// A meeting type: its ID and name, and the slots it fills.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "Fields")]
pub struct MeetingType {
    /// A built-in's own ("sales-call"), or a fresh UUID for one the person
    /// made: never changes, so a renamed type is the same type.
    pub id: String,
    pub name: String,
    /// Outcome extraction's extra kinds ("Look for").
    pub look_for: Vec<LookFor>,
    /// The alert rules a meeting of the type runs, beside the person's own.
    pub alert_rules: Vec<Rule>,
    /// The headings the summary is written under; none is the General
    /// meeting's sections.
    pub summary_sections: Vec<String>,
}

/// A type as written, before it is cut to the limits.
#[derive(Deserialize)]
struct Fields {
    id: String,
    name: String,
    #[serde(default)]
    look_for: Vec<LookFor>,
    #[serde(default)]
    alert_rules: Vec<Rule>,
    #[serde(default)]
    summary_sections: Vec<String>,
}

impl From<Fields> for MeetingType {
    fn from(fields: Fields) -> MeetingType {
        MeetingType::new(
            fields.id,
            &fields.name,
            fields.look_for,
            fields.alert_rules,
            fields.summary_sections,
        )
    }
}

impl Default for MeetingType {
    /// General: fills no slot, so the meeting runs as usual.
    fn default() -> Self {
        MeetingType::general()
    }
}

/// The built-in types' IDs, in the order the type picker lists them.
const BUILT_IN: [&str; 4] = ["general", "one-on-one", "hr-conversation", "sales-call"];

impl MeetingType {
    /// At most this many characters in a name; this many look-for kinds,
    /// alert rules and summary sections; this many characters in a
    /// section's heading.
    pub const MAX_NAME: usize = 60;
    pub const MAX_LOOK_FOR: usize = 8;
    pub const MAX_RULES: usize = 8;
    pub const MAX_SECTIONS: usize = 8;
    pub const MAX_SECTION: usize = 60;

    /// A type cut to the limits: runs of whitespace become one space and
    /// text is cut as each part's own `new` cuts it; a kind without a name,
    /// a rule with neither a name nor a condition and an empty heading are
    /// dropped, as are a kind's or a heading's repeats whatever their case
    /// (the summary matches headings and kinds that way), and each list
    /// ends at its limit. An empty name reads "Untitled type".
    pub fn new(
        id: String,
        name: &str,
        look_for: Vec<LookFor>,
        alert_rules: Vec<Rule>,
        summary_sections: Vec<String>,
    ) -> MeetingType {
        let mut kinds = std::collections::HashSet::new();
        let look_for = look_for
            .iter()
            .map(|l| LookFor::new(&l.name, &l.description))
            .filter(|l| !l.name.is_empty() && kinds.insert(l.name.to_lowercase()))
            .take(Self::MAX_LOOK_FOR)
            .collect();
        let alert_rules = alert_rules
            .iter()
            .map(|r| Rule::new(&r.name, &r.when, r.level).with_cue(&r.cue))
            .filter(|r| !r.name.is_empty() || !r.when.is_empty())
            .take(Self::MAX_RULES)
            .collect();
        let mut headings = std::collections::HashSet::new();
        let summary_sections = summary_sections
            .iter()
            .map(|s| cut(s, Self::MAX_SECTION))
            .filter(|s| !s.is_empty() && headings.insert(s.to_lowercase()))
            .take(Self::MAX_SECTIONS)
            .collect();
        let name = cut(name, Self::MAX_NAME);
        MeetingType {
            id,
            name: if name.is_empty() {
                "Untitled type".into()
            } else {
                name
            },
            look_for,
            alert_rules,
            summary_sections,
        }
    }

    /// The built-in types, in the order the type picker lists them.
    pub fn built_in() -> Vec<MeetingType> {
        BUILT_IN.into_iter().map(MeetingType::from_id).collect()
    }

    /// Whether `id` names a built-in type.
    pub fn is_built_in_id(id: &str) -> bool {
        BUILT_IN.contains(&id)
    }

    /// Whether it is one of the built-in types, which are read only.
    pub fn is_built_in(&self) -> bool {
        Self::is_built_in_id(&self.id)
    }

    /// The built-in type an ID names; General for one that is not a
    /// built-in's (the person's own are found by the app, which keeps them).
    pub fn from_id(id: &str) -> MeetingType {
        let rule = |name: &str, when: &str| Rule::new(name, when, Level::Normal);
        let kind = |name: &str, description: &str| LookFor::new(name, description);
        let (id, name, look_for, alert_rules, sections): (_, _, _, _, &[&str]) = match id {
            "one-on-one" => (
                "one-on-one",
                "1:1",
                vec![
                    kind(
                        "Feedback",
                        "Feedback one of them gives the other on their work or on how they work together.",
                    ),
                    kind(
                        "Support needed",
                        "Help, resources or a change someone asks for to do their work.",
                    ),
                ],
                vec![
                    rule(
                        "Thinking of leaving",
                        "someone says they are thinking of leaving or looking for another job",
                    ),
                    rule(
                        "Workload",
                        "someone says the workload or stress is too much",
                    ),
                ],
                &[
                    "Check-in",
                    "Progress and priorities",
                    "Topics for next time",
                ],
            ),
            "hr-conversation" => (
                "hr-conversation",
                "HR conversation",
                vec![
                    kind(
                        "Allegation",
                        "A specific incident or conduct the employee is said to be responsible for, as it is put to them.",
                    ),
                    kind(
                        "Employee response",
                        "The employee's own account of, explanation for or reply to a point put to them.",
                    ),
                    kind(
                        "Expectation",
                        "A standard of conduct or performance the employee is told to meet from now on.",
                    ),
                ],
                vec![
                    rule(
                        "Representation",
                        "the employee asks for a union representative, a lawyer or a witness",
                    ),
                    rule("Health", "someone mentions illness, health or a disability"),
                ],
                &[
                    "Background",
                    "Points raised",
                    "The employee's account",
                    "Next steps",
                ],
            ),
            "sales-call" => (
                "sales-call",
                "Sales call",
                vec![
                    kind(
                        "Pain point",
                        "A problem, cost or frustration the prospect says they have today.",
                    ),
                    kind(
                        "Objection",
                        "A reason the prospect gives not to buy, or to wait.",
                    ),
                    kind(
                        "Budget",
                        "What the prospect says about budget, price or who pays.",
                    ),
                    kind(
                        "Competitor",
                        "Another vendor or tool the prospect uses or considers.",
                    ),
                ],
                vec![
                    rule(
                        "Price or terms",
                        "the prospect asks about price, a discount or contract terms",
                    ),
                    rule(
                        "Someone else decides",
                        "the prospect says they need to involve someone else to decide",
                    ),
                ],
                &["The prospect", "Needs", "Fit", "Next steps"],
            ),
            _ => ("general", "General", Vec::new(), Vec::new(), &[]),
        };
        MeetingType {
            id: id.into(),
            name: name.into(),
            look_for,
            alert_rules,
            summary_sections: sections.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// General: fills no slot.
    pub fn general() -> MeetingType {
        MeetingType::from_id("general")
    }

    /// A copy the person can edit: a fresh ID, the name followed by "copy".
    pub fn duplicate(&self) -> MeetingType {
        MeetingType::new(
            Uuid::new_v4().to_string(),
            &format!("{} copy", self.name),
            self.look_for.clone(),
            self.alert_rules.clone(),
            self.summary_sections.clone(),
        )
    }
}

/// How a brief keeps its meeting's type (`outcomes.json`): a built-in by
/// its ID, as every brief did before the person could make types, and one
/// of the person's whole. An ID this build does not know reads as General.
pub mod stored {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::MeetingType;

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Id(String),
        Whole(MeetingType),
    }

    pub fn serialize<S: Serializer>(kind: &MeetingType, serializer: S) -> Result<S::Ok, S::Error> {
        if kind.is_built_in() {
            serializer.serialize_str(&kind.id)
        } else {
            kind.serialize(serializer)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<MeetingType, D::Error> {
        Ok(match Stored::deserialize(deserializer)? {
            Stored::Id(id) => MeetingType::from_id(&id),
            Stored::Whole(kind) if kind.is_built_in() => MeetingType::from_id(&kind.id),
            Stored::Whole(kind) => kind,
        })
    }
}

fn cut(text: &str, limit: usize) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    words
        .chars()
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> MeetingType {
        MeetingType::new(
            "7d1f0c9e-2a4b-4c59-9e1d-3f6a8b2c4d10".into(),
            "Board review",
            vec![LookFor::new("Risk owner", "Who takes a risk on.")],
            vec![Rule::new("Budget", "the budget comes up", Level::More)],
            vec!["Numbers".into(), "Asks".into()],
        )
    }

    #[test]
    fn a_type_is_cut_to_its_limits_and_empty_or_repeated_parts_are_dropped() {
        let long = "x".repeat(500);
        let kinds = (0..12)
            .map(|n| LookFor::new(&format!("Kind {n}"), &long))
            .chain([LookFor::new("", "no name"), LookFor::new("kind 0", "again")])
            .collect();
        let rules = (0..12)
            .map(|n| Rule::new(&format!("Rule {n}"), "x", Level::Normal))
            .collect();
        let mut sections: Vec<String> = vec!["  Asks  ".into(), "".into(), "ASKS".into()];
        sections.extend((0..12).map(|n| format!("Section {n} {long}")));
        let kind = MeetingType::new("id".into(), &long, kinds, rules, sections);
        assert_eq!(kind.name.chars().count(), MeetingType::MAX_NAME);
        assert_eq!(kind.look_for.len(), MeetingType::MAX_LOOK_FOR);
        assert_eq!(kind.look_for[0].name, "Kind 0");
        assert_eq!(
            kind.look_for[0].description.chars().count(),
            LookFor::MAX_DESCRIPTION
        );
        assert_eq!(kind.alert_rules.len(), MeetingType::MAX_RULES);
        assert_eq!(kind.summary_sections.len(), MeetingType::MAX_SECTIONS);
        assert_eq!(kind.summary_sections[0], "Asks");
        assert_eq!(
            kind.summary_sections[1].chars().count(),
            MeetingType::MAX_SECTION
        );
        assert_eq!(
            MeetingType::new("id".into(), "   ", vec![], vec![], vec![]).name,
            "Untitled type"
        );
    }

    #[test]
    fn a_type_read_from_a_file_is_cut_as_one_made_here() {
        let json = format!(
            r#"{{"id": "a", "name": "{}", "summary_sections": ["", "Asks", "asks"]}}"#,
            "y".repeat(100)
        );
        let kind: MeetingType = serde_json::from_str(&json).unwrap();
        assert_eq!(kind.name.chars().count(), MeetingType::MAX_NAME);
        assert_eq!(kind.summary_sections, ["Asks"]);
        assert!(kind.look_for.is_empty() && kind.alert_rules.is_empty());
    }

    #[test]
    fn a_duplicate_is_a_new_type_with_the_same_slots() {
        let sales = MeetingType::from_id("sales-call");
        let copy = sales.duplicate();
        assert_ne!(copy.id, sales.id);
        assert!(!copy.is_built_in());
        assert_eq!(copy.name, "Sales call copy");
        assert_eq!(copy.look_for, sales.look_for);
        assert_eq!(copy.alert_rules, sales.alert_rules);
        assert_eq!(copy.summary_sections, sales.summary_sections);
    }

    #[test]
    fn a_brief_keeps_a_built_in_by_id_and_an_own_type_whole() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Holder {
            #[serde(with = "stored")]
            kind: MeetingType,
        }
        let sales = Holder {
            kind: MeetingType::from_id("sales-call"),
        };
        assert_eq!(
            serde_json::to_value(&sales).unwrap(),
            serde_json::json!({"kind": "sales-call"})
        );
        let mine = Holder { kind: own() };
        let json = serde_json::to_value(&mine).unwrap();
        assert_eq!(json["kind"]["name"], "Board review");
        assert_eq!(json["kind"]["alert_rules"][0]["level"], "more");
        let back: Holder = serde_json::from_value(json).unwrap();
        assert_eq!(back, mine);
        let unknown: Holder = serde_json::from_str(r#"{"kind": "retro"}"#).unwrap();
        assert_eq!(unknown.kind, MeetingType::general());
    }

    #[test]
    fn general_fills_no_slot_and_the_sales_call_fills_three() {
        let general = MeetingType::general();
        assert!(general.look_for.is_empty() && general.alert_rules.is_empty());
        assert!(general.summary_sections.is_empty());
        let sales = MeetingType::from_id("sales-call");
        let kinds: Vec<&str> = sales.look_for.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(kinds, ["Pain point", "Objection", "Budget", "Competitor"]);
        assert_eq!(sales.alert_rules.len(), 2);
        assert_eq!(
            sales.summary_sections,
            ["The prospect", "Needs", "Fit", "Next steps"]
        );
        let ids: Vec<String> = MeetingType::built_in().into_iter().map(|t| t.id).collect();
        assert_eq!(ids, BUILT_IN);
    }
}
