//! Meeting types: what a meeting is held for, as the language-model passes
//! read it. A type fills fixed slots of the passes and never carries prompt
//! text of its own: look-for kinds go to outcome extraction and the
//! summary's lists, alert rules to the alerts' thread, summary sections to
//! the summary (`attune_agents::synthesis`, `attune_agents::alerts`).
//!
//! Seven types are built in and read only ([`MeetingType::built_in`]); the
//! person makes their own from scratch ([`MeetingType::new_blank`]) or by
//! duplicating one and editing it, kept in the app's `settings.json`. Every
//! field is cut to a limit as [`crate::terms::Terms`] cuts terms, whenever a
//! type is made or read ([`MeetingType::new`]), so a hand-edited file cannot
//! pass the limits. A type may also carry a default summary format and a
//! starter agenda applied when picked on the new-meeting card.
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

/// One starter agenda item on a meeting type: a topic and, optionally,
/// what makes it done.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "AgendaTemplateFields")]
pub struct AgendaTemplate {
    pub topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_when: Option<String>,
}

#[derive(Deserialize)]
struct AgendaTemplateFields {
    topic: String,
    #[serde(default)]
    done_when: Option<String>,
}

impl From<AgendaTemplateFields> for AgendaTemplate {
    fn from(fields: AgendaTemplateFields) -> AgendaTemplate {
        AgendaTemplate::new(&fields.topic, fields.done_when.as_deref())
    }
}

impl AgendaTemplate {
    /// At most this many characters in a topic and in a done-when.
    pub const MAX_TOPIC: usize = 120;
    pub const MAX_DONE_WHEN: usize = 160;

    /// An item as typed: runs of whitespace become one space and text is
    /// cut to the limits; a blank done-when becomes `None`.
    pub fn new(topic: &str, done_when: Option<&str>) -> AgendaTemplate {
        let done_when = done_when
            .map(|d| cut(d, Self::MAX_DONE_WHEN))
            .filter(|d| !d.is_empty());
        AgendaTemplate {
            topic: cut(topic, Self::MAX_TOPIC),
            done_when,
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
    /// Optional summary format ID applied when picking this type on a new
    /// meeting card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_summary_format: Option<String>,
    /// Optional starter agenda items applied when picking this type on an
    /// empty new meeting card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_agenda: Vec<AgendaTemplate>,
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
    #[serde(default)]
    default_summary_format: Option<String>,
    #[serde(default)]
    default_agenda: Vec<AgendaTemplate>,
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
        .with_default_summary_format(fields.default_summary_format.as_deref())
        .with_default_agenda(fields.default_agenda)
    }
}

impl Default for MeetingType {
    /// General: fills no slot, so the meeting runs as usual.
    fn default() -> Self {
        MeetingType::general()
    }
}

/// The built-in types' IDs, in the order the type picker lists them.
const BUILT_IN: [&str; 7] = [
    "general",
    "one-on-one",
    "hr-conversation",
    "sales-call",
    "interview",
    "team-sync",
    "project-review",
];

impl MeetingType {
    /// At most this many characters in a name; this many look-for kinds,
    /// alert rules, summary sections and starter agenda items; this many
    /// characters in a section's heading.
    pub const MAX_NAME: usize = 60;
    pub const MAX_LOOK_FOR: usize = 8;
    pub const MAX_RULES: usize = 8;
    pub const MAX_SECTIONS: usize = 8;
    pub const MAX_SECTION: usize = 60;
    pub const MAX_AGENDA: usize = 12;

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
            default_summary_format: None,
            default_agenda: Vec::new(),
        }
    }

    /// Sets the type's default summary format ID, normalizing blank values to
    /// `None`.
    pub fn with_default_summary_format(mut self, format: Option<&str>) -> MeetingType {
        self.default_summary_format = format
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self
    }

    /// Sets the type's starter agenda, normalizing each item, dropping blank
    /// topics, and capping at [`Self::MAX_AGENDA`].
    pub fn with_default_agenda(mut self, agenda: Vec<AgendaTemplate>) -> MeetingType {
        self.default_agenda = agenda
            .iter()
            .map(|item| AgendaTemplate::new(&item.topic, item.done_when.as_deref()))
            .filter(|item| !item.topic.is_empty())
            .take(Self::MAX_AGENDA)
            .collect();
        self
    }

    /// A fresh custom meeting type with a new UUID, named `"Untitled type"`,
    /// with empty slots and no default summary format or starter agenda.
    pub fn new_blank() -> MeetingType {
        MeetingType::new(
            Uuid::new_v4().to_string(),
            "Untitled type",
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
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
            "interview" => (
                "interview",
                "Interview",
                vec![
                    kind(
                        "Strength",
                        "Evidence of a skill, judgment, or experience that fits the role.",
                    ),
                    kind(
                        "Concern",
                        "A gap, inconsistency, or risk raised about the candidate's fit.",
                    ),
                    kind(
                        "Candidate question",
                        "A question the candidate asks about the role, team, or terms.",
                    ),
                ],
                vec![
                    rule(
                        "Compensation",
                        "the candidate asks about salary, equity, or benefits",
                    ),
                    rule(
                        "Timeline",
                        "the candidate mentions another offer, deadline, or competing process",
                    ),
                ],
                &[
                    "Role and background",
                    "Key signals",
                    "Concerns",
                    "Recommendation and next steps",
                ],
            ),
            "team-sync" => (
                "team-sync",
                "Team sync",
                vec![
                    kind(
                        "Blocker",
                        "Something stopping work from moving forward or waiting on another person or team.",
                    ),
                    kind(
                        "Milestone",
                        "A target date, launch, or delivery checkpoint the team commits to or adjusts.",
                    ),
                ],
                vec![
                    rule(
                        "Blocker",
                        "someone says they are blocked or waiting on another team",
                    ),
                    rule("Slip", "someone says a deadline or target date will slip"),
                ],
                &[
                    "Updates",
                    "Blockers and dependencies",
                    "Priorities",
                    "Next steps",
                ],
            ),
            "project-review" => (
                "project-review",
                "Project review",
                vec![
                    kind(
                        "Scope change",
                        "An addition, cut, or change to what the project will deliver.",
                    ),
                    kind(
                        "Lesson learned",
                        "Something that went well or poorly and should be repeated or changed next time.",
                    ),
                ],
                vec![
                    rule(
                        "Scope creep",
                        "someone proposes adding work outside the agreed scope",
                    ),
                    rule(
                        "Timeline risk",
                        "someone raises a risk to the launch or delivery date",
                    ),
                ],
                &["Status", "What went well", "Issues and risks", "Next steps"],
            ),
            _ => ("general", "General", Vec::new(), Vec::new(), &[]),
        };
        MeetingType {
            id: id.into(),
            name: name.into(),
            look_for,
            alert_rules,
            summary_sections: sections.iter().map(|s| s.to_string()).collect(),
            default_summary_format: None,
            default_agenda: Vec::new(),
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
        .with_default_summary_format(self.default_summary_format.as_deref())
        .with_default_agenda(self.default_agenda.clone())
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

    #[test]
    fn new_blank_creates_an_empty_editable_type_with_fresh_id() {
        let a = MeetingType::new_blank();
        let b = MeetingType::new_blank();
        assert_ne!(a.id, b.id);
        assert!(!a.is_built_in());
        assert_eq!(a.name, "Untitled type");
        assert!(a.look_for.is_empty());
        assert!(a.alert_rules.is_empty());
        assert!(a.summary_sections.is_empty());
        assert_eq!(a.default_summary_format, None);
        assert!(a.default_agenda.is_empty());
    }

    #[test]
    fn template_fields_normalize_clamp_and_stay_backwards_compatible() {
        let long = "z".repeat(300);
        let mut agenda = vec![
            AgendaTemplate::new("  ", Some("dropped")),
            AgendaTemplate::new("  Kickoff   goals  ", Some("  agreed   scope  ")),
            AgendaTemplate::new(&long, Some(&long)),
            AgendaTemplate::new("Wrap up", Some("   ")),
        ];
        agenda.extend((0..15).map(|n| AgendaTemplate::new(&format!("Topic {n}"), None)));
        let kind = own()
            .with_default_summary_format(Some("  detailed  "))
            .with_default_agenda(agenda);
        assert_eq!(kind.default_summary_format.as_deref(), Some("detailed"));
        assert_eq!(kind.default_agenda.len(), MeetingType::MAX_AGENDA);
        assert_eq!(kind.default_agenda[0].topic, "Kickoff goals");
        assert_eq!(
            kind.default_agenda[0].done_when.as_deref(),
            Some("agreed scope")
        );
        assert_eq!(
            kind.default_agenda[1].topic.chars().count(),
            AgendaTemplate::MAX_TOPIC
        );
        assert_eq!(
            kind.default_agenda[1]
                .done_when
                .as_ref()
                .unwrap()
                .chars()
                .count(),
            AgendaTemplate::MAX_DONE_WHEN
        );
        assert_eq!(kind.default_agenda[2].topic, "Wrap up");
        assert_eq!(kind.default_agenda[2].done_when, None);

        // Duplicate carries template fields.
        let copy = kind.duplicate();
        assert_eq!(copy.default_summary_format, kind.default_summary_format);
        assert_eq!(copy.default_agenda, kind.default_agenda);

        // Blank default summary format normalizes to None and is omitted from JSON.
        let blank_fmt = own().with_default_summary_format(Some("   "));
        assert_eq!(blank_fmt.default_summary_format, None);
        let json = serde_json::to_value(&blank_fmt).unwrap();
        assert!(json.get("default_summary_format").is_none());
        assert!(json.get("default_agenda").is_none());

        // Old JSON without the new fields deserializes cleanly.
        let legacy: MeetingType = serde_json::from_str(
            r#"{"id":"legacy-1","name":"Legacy","look_for":[],"alert_rules":[],"summary_sections":["Overview"]}"#,
        )
        .unwrap();
        assert_eq!(legacy.default_summary_format, None);
        assert!(legacy.default_agenda.is_empty());

        // Hand-edited JSON with blank format and oversized agenda normalizes on read.
        let raw = serde_json::json!({
            "id": "edited-1",
            "name": "Edited",
            "default_summary_format": "  brief ",
            "default_agenda": [
                {"topic": "   ", "done_when": "ignored"},
                {"topic": long, "done_when": "   "}
            ]
        });
        let read: MeetingType = serde_json::from_value(raw).unwrap();
        assert_eq!(read.default_summary_format.as_deref(), Some("brief"));
        assert_eq!(read.default_agenda.len(), 1);
        assert_eq!(
            read.default_agenda[0].topic.chars().count(),
            AgendaTemplate::MAX_TOPIC
        );
        assert_eq!(read.default_agenda[0].done_when, None);
    }

    #[test]
    fn new_built_in_types_fill_all_slots_and_serialize_by_id() {
        let interview = MeetingType::from_id("interview");
        assert!(interview.is_built_in());
        assert_eq!(interview.name, "Interview");
        assert_eq!(
            interview
                .look_for
                .iter()
                .map(|k| k.name.as_str())
                .collect::<Vec<_>>(),
            ["Strength", "Concern", "Candidate question"]
        );
        assert_eq!(
            interview
                .alert_rules
                .iter()
                .map(|r| (r.name.as_str(), r.level))
                .collect::<Vec<_>>(),
            [("Compensation", Level::Normal), ("Timeline", Level::Normal)]
        );
        assert_eq!(
            interview.summary_sections,
            [
                "Role and background",
                "Key signals",
                "Concerns",
                "Recommendation and next steps",
            ]
        );

        let sync = MeetingType::from_id("team-sync");
        assert!(sync.is_built_in());
        assert_eq!(sync.name, "Team sync");
        assert_eq!(
            sync.look_for
                .iter()
                .map(|k| k.name.as_str())
                .collect::<Vec<_>>(),
            ["Blocker", "Milestone"]
        );
        assert_eq!(
            sync.alert_rules
                .iter()
                .map(|r| (r.name.as_str(), r.level))
                .collect::<Vec<_>>(),
            [("Blocker", Level::Normal), ("Slip", Level::Normal)]
        );
        assert_eq!(
            sync.summary_sections,
            [
                "Updates",
                "Blockers and dependencies",
                "Priorities",
                "Next steps",
            ]
        );

        let review = MeetingType::from_id("project-review");
        assert!(review.is_built_in());
        assert_eq!(review.name, "Project review");
        assert_eq!(
            review
                .look_for
                .iter()
                .map(|k| k.name.as_str())
                .collect::<Vec<_>>(),
            ["Scope change", "Lesson learned"]
        );
        assert_eq!(
            review
                .alert_rules
                .iter()
                .map(|r| (r.name.as_str(), r.level))
                .collect::<Vec<_>>(),
            [
                ("Scope creep", Level::Normal),
                ("Timeline risk", Level::Normal)
            ]
        );
        assert_eq!(
            review.summary_sections,
            ["Status", "What went well", "Issues and risks", "Next steps"]
        );

        // Built-ins serialize by ID in stored format.
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Holder {
            #[serde(with = "stored")]
            kind: MeetingType,
        }
        for id in ["interview", "team-sync", "project-review"] {
            let holder = Holder {
                kind: MeetingType::from_id(id),
            };
            assert_eq!(
                serde_json::to_value(&holder).unwrap(),
                serde_json::json!({"kind": id})
            );
            let roundtrip: Holder =
                serde_json::from_value(serde_json::json!({"kind": id})).unwrap();
            assert_eq!(roundtrip.kind, MeetingType::from_id(id));
        }
    }
}
