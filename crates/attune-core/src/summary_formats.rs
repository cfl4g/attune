//! Summary formats: how a meeting's summary is structured and written.
//!
//! Four formats are built in and read only ([`SummaryFormat::built_in`]):
//! Standard (the meeting type's sections), Brief, Detailed, and Decisions and
//! actions. The person can also create, duplicate, edit and delete custom
//! formats ([`CustomSummaryFormat`]), kept in the app's `settings.json`.
//!
//! Every field of a custom format is normalized and cut to its limit whenever
//! one is made or deserialized ([`CustomSummaryFormat::new`]), so hand-edited
//! files cannot exceed the bounds.
//!
//! A meeting keeps its chosen format in `outcomes.json`
//! ([`crate::outcomes::Brief::summary_format`] and
//! [`crate::outcomes::SummaryVersion::format`]): built-ins by ID string and
//! custom formats whole, so existing meetings and version history keep their
//! format even after the person edits or deletes it.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// How long and thorough the summary's written sections should be.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryLength {
    Brief,
    #[default]
    Standard,
    Detailed,
}

impl SummaryLength {
    /// In the order the editor's segmented control lists them.
    pub const ALL: [SummaryLength; 3] = [
        SummaryLength::Brief,
        SummaryLength::Standard,
        SummaryLength::Detailed,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SummaryLength::Brief => "Brief",
            SummaryLength::Standard => "Standard",
            SummaryLength::Detailed => "Detailed",
        }
    }
}

/// One written section of a custom summary format: its `## ` heading and
/// optional focus note.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "SectionFields")]
pub struct CustomSection {
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
}

#[derive(Deserialize)]
struct SectionFields {
    title: String,
    #[serde(default)]
    instructions: String,
}

impl From<SectionFields> for CustomSection {
    fn from(fields: SectionFields) -> Self {
        CustomSection::new(&fields.title, &fields.instructions)
    }
}

impl CustomSection {
    /// At most this many characters in a section heading and in its note.
    pub const MAX_TITLE: usize = 60;
    pub const MAX_INSTRUCTIONS: usize = 200;

    /// Normalizes a section: collapses whitespace to single spaces, strips
    /// leading `#` characters from the heading, and cuts each field to its
    /// limit.
    pub fn new(title: &str, instructions: &str) -> Self {
        let stripped = title.trim_start_matches(|c: char| c == '#' || c.is_whitespace());
        CustomSection {
            title: cut_single_line(stripped, Self::MAX_TITLE),
            instructions: cut_single_line(instructions, Self::MAX_INSTRUCTIONS),
        }
    }
}

/// Which outcome lists Attune appends from the meeting's extracted outcomes
/// after the model's written sections.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IncludedOutcomes {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decisions: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub action_items: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_questions: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub risks: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub meeting_type: bool,
}

impl IncludedOutcomes {
    /// Whether any outcome list is enabled.
    pub fn any(&self) -> bool {
        self.decisions
            || self.action_items
            || self.open_questions
            || self.risks
            || self.meeting_type
    }

    /// The names of the enabled outcome lists, in display order.
    pub fn labels(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.decisions {
            out.push("Decisions");
        }
        if self.action_items {
            out.push("Action items");
        }
        if self.open_questions {
            out.push("Open questions");
        }
        if self.risks {
            out.push("Risks");
        }
        if self.meeting_type {
            out.push("Meeting type's outcomes");
        }
        out
    }

    fn is_empty(&self) -> bool {
        !self.any()
    }
}

/// A summary format created or duplicated by the person.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "CustomFields")]
pub struct CustomSummaryFormat {
    /// Fresh UUID v4; never changes on rename.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_standard_length")]
    pub length: SummaryLength,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<CustomSection>,
    #[serde(default, skip_serializing_if = "IncludedOutcomes::is_empty")]
    pub outcomes: IncludedOutcomes,
}

fn is_standard_length(length: &SummaryLength) -> bool {
    *length == SummaryLength::Standard
}

#[derive(Deserialize)]
struct CustomFields {
    id: String,
    name: String,
    #[serde(default)]
    length: SummaryLength,
    #[serde(default)]
    instructions: String,
    #[serde(default)]
    sections: Vec<CustomSection>,
    #[serde(default)]
    outcomes: IncludedOutcomes,
}

impl From<CustomFields> for CustomSummaryFormat {
    fn from(fields: CustomFields) -> Self {
        CustomSummaryFormat::new(
            fields.id,
            &fields.name,
            fields.length,
            &fields.instructions,
            fields.sections,
            fields.outcomes,
        )
    }
}

impl CustomSummaryFormat {
    /// Limits on every custom format field.
    pub const MAX_NAME: usize = 60;
    pub const MAX_INSTRUCTIONS: usize = 1_000;
    pub const MAX_SECTIONS: usize = 8;

    /// Normalizes every field to its limit: collapses whitespace on the name
    /// and section fields, strips leading `#` from section titles, normalizes
    /// line breaks on `instructions`, drops empty or case-insensitively
    /// repeated section titles, caps sections at [`Self::MAX_SECTIONS`], and
    /// defaults an empty name to `"Untitled format"`.
    pub fn new(
        id: String,
        name: &str,
        length: SummaryLength,
        instructions: &str,
        sections: Vec<CustomSection>,
        outcomes: IncludedOutcomes,
    ) -> Self {
        let mut seen = HashSet::new();
        let sections = sections
            .into_iter()
            .map(|s| CustomSection::new(&s.title, &s.instructions))
            .filter(|s| !s.title.is_empty() && seen.insert(s.title.to_lowercase()))
            .take(Self::MAX_SECTIONS)
            .collect();
        let name = cut_single_line(name, Self::MAX_NAME);
        CustomSummaryFormat {
            id,
            name: if name.is_empty() {
                "Untitled format".into()
            } else {
                name
            },
            length,
            instructions: cut_multiline(instructions, Self::MAX_INSTRUCTIONS),
            sections,
            outcomes,
        }
    }

    /// A fresh custom format with a new UUID, named `"New format"`, with
    /// Decisions and Action items enabled.
    pub fn new_blank() -> Self {
        CustomSummaryFormat::new(
            Uuid::new_v4().to_string(),
            "New format",
            SummaryLength::Standard,
            "",
            Vec::new(),
            IncludedOutcomes {
                decisions: true,
                action_items: true,
                ..IncludedOutcomes::default()
            },
        )
    }

    /// A copy with a fresh UUID and `"<name> copy"`.
    pub fn duplicate(&self) -> Self {
        CustomSummaryFormat::new(
            Uuid::new_v4().to_string(),
            &format!("{} copy", self.name),
            self.length,
            &self.instructions,
            self.sections.clone(),
            self.outcomes.clone(),
        )
    }

    /// Compact one-line summary of the format's sections and outcome lists for
    /// picker menus.
    pub fn preview(&self) -> String {
        let mut parts: Vec<&str> = self.sections.iter().map(|s| s.title.as_str()).collect();
        if parts.is_empty() && (!self.instructions.is_empty() || !self.outcomes.any()) {
            parts.push("Summary");
        }
        for label in self.outcomes.labels() {
            if !parts.iter().any(|p| p.eq_ignore_ascii_case(label)) {
                parts.push(label);
            }
        }
        parts.join(", ")
    }
}

/// The built-in format IDs, in display order.
const BUILT_IN_IDS: [&str; 4] = ["standard", "brief", "detailed", "decisions-and-actions"];

/// How the summary is written: one of the four built-in formats, or a custom
/// format created by the person.
///
/// Built-ins serialize as their ID strings; custom formats serialize as whole
/// objects so saved meetings keep their format after edits or deletions. An
/// unknown string ID deserializes as [`Standard`](Self::Standard).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum SummaryFormat {
    /// The meeting type's sections.
    #[default]
    Standard,
    /// A few lines to read in a minute or paste in a message.
    Brief,
    /// For someone who was not there: the type's sections at length and the
    /// discussion in order.
    Detailed,
    /// Only what was decided and who does what, without a model request.
    DecisionsAndActions,
    /// A person-authored format.
    Custom(CustomSummaryFormat),
}

impl SummaryFormat {
    /// The four built-in formats, in the order pickers list them.
    pub const BUILT_IN: [SummaryFormat; 4] = [
        SummaryFormat::Standard,
        SummaryFormat::Brief,
        SummaryFormat::Detailed,
        SummaryFormat::DecisionsAndActions,
    ];

    /// The built-in formats as an owned list.
    pub fn built_in() -> Vec<SummaryFormat> {
        Self::BUILT_IN.to_vec()
    }

    /// Whether `id` names one of the built-in formats.
    pub fn is_built_in_id(id: &str) -> bool {
        BUILT_IN_IDS.contains(&id)
    }

    /// Whether this format is built in and read only.
    pub fn is_built_in(&self) -> bool {
        !matches!(self, SummaryFormat::Custom(_))
    }

    /// Whether this format is [`SummaryFormat::Standard`].
    pub fn is_standard(&self) -> bool {
        matches!(self, SummaryFormat::Standard)
    }

    /// How `outcomes.json` and `settings.json` identify it.
    pub fn id(&self) -> &str {
        match self {
            SummaryFormat::Standard => "standard",
            SummaryFormat::Brief => "brief",
            SummaryFormat::Detailed => "detailed",
            SummaryFormat::DecisionsAndActions => "decisions-and-actions",
            SummaryFormat::Custom(custom) => &custom.id,
        }
    }

    /// The built-in format an ID names, or `None` when it is not a built-in.
    pub fn from_built_in_id(id: &str) -> Option<SummaryFormat> {
        match id {
            "standard" => Some(SummaryFormat::Standard),
            "brief" => Some(SummaryFormat::Brief),
            "detailed" => Some(SummaryFormat::Detailed),
            "decisions-and-actions" => Some(SummaryFormat::DecisionsAndActions),
            _ => None,
        }
    }

    /// The built-in format an ID names; Standard for an unknown ID.
    pub fn from_id(id: &str) -> SummaryFormat {
        Self::from_built_in_id(id).unwrap_or_default()
    }

    /// Display name shown in pickers, notices, and version history.
    pub fn name(&self) -> &str {
        match self {
            SummaryFormat::Standard => "Standard",
            SummaryFormat::Brief => "Brief",
            SummaryFormat::Detailed => "Detailed",
            SummaryFormat::DecisionsAndActions => "Decisions and actions",
            SummaryFormat::Custom(custom) => &custom.name,
        }
    }

    /// One-line description for picker menus.
    pub fn description(&self) -> String {
        match self {
            SummaryFormat::Standard => "The meeting type's sections".into(),
            SummaryFormat::Brief => "Five lines and the action items".into(),
            SummaryFormat::Detailed => "At length, the discussion in order".into(),
            SummaryFormat::DecisionsAndActions => "Only the decisions and action items".into(),
            SummaryFormat::Custom(custom) => custom.preview(),
        }
    }

    /// Returns the custom format definition when this is a custom format.
    pub fn as_custom(&self) -> Option<&CustomSummaryFormat> {
        match self {
            SummaryFormat::Custom(custom) => Some(custom),
            _ => None,
        }
    }

    /// A concrete editable copy of this format with a fresh UUID and
    /// `"<name> copy"`.
    pub fn duplicate(&self) -> CustomSummaryFormat {
        let overview = || {
            CustomSection::new(
                "Overview",
                "Summarize the purpose and outcome in a short paragraph.",
            )
        };
        let takeaways = || {
            CustomSection::new(
                "Key takeaways",
                "List the most important information and themes.",
            )
        };
        let standard_outcomes = || IncludedOutcomes {
            decisions: true,
            action_items: true,
            open_questions: true,
            risks: false,
            meeting_type: true,
        };
        match self {
            SummaryFormat::Standard => CustomSummaryFormat::new(
                Uuid::new_v4().to_string(),
                "Standard copy",
                SummaryLength::Standard,
                "",
                vec![overview(), takeaways()],
                standard_outcomes(),
            ),
            SummaryFormat::Brief => CustomSummaryFormat::new(
                Uuid::new_v4().to_string(),
                "Brief copy",
                SummaryLength::Brief,
                "",
                vec![CustomSection::new(
                    "In brief",
                    "At most five bullet points, one line each: what the meeting was for, what it settled, and what happens next.",
                )],
                IncludedOutcomes {
                    action_items: true,
                    ..IncludedOutcomes::default()
                },
            ),
            SummaryFormat::Detailed => CustomSummaryFormat::new(
                Uuid::new_v4().to_string(),
                "Detailed copy",
                SummaryLength::Detailed,
                "",
                vec![
                    overview(),
                    takeaways(),
                    CustomSection::new(
                        "Discussion",
                        "Walk through the meeting in the order it went, a paragraph per topic: what was raised and by whom, the points made on each side with the names, figures and reasons given, and how it ended.",
                    ),
                ],
                standard_outcomes(),
            ),
            SummaryFormat::DecisionsAndActions => CustomSummaryFormat::new(
                Uuid::new_v4().to_string(),
                "Decisions and actions copy",
                SummaryLength::Standard,
                "",
                Vec::new(),
                IncludedOutcomes {
                    decisions: true,
                    action_items: true,
                    ..IncludedOutcomes::default()
                },
            ),
            SummaryFormat::Custom(custom) => custom.duplicate(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StoredFormat {
    Id(String),
    Whole(CustomSummaryFormat),
}

impl Serialize for SummaryFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            SummaryFormat::Custom(custom) if !Self::is_built_in_id(&custom.id) => {
                custom.serialize(serializer)
            }
            other => serializer.serialize_str(other.id()),
        }
    }
}

impl<'de> Deserialize<'de> for SummaryFormat {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match StoredFormat::deserialize(deserializer)? {
            StoredFormat::Id(id) => SummaryFormat::from_id(&id),
            StoredFormat::Whole(custom) => match SummaryFormat::from_built_in_id(&custom.id) {
                Some(built_in) => built_in,
                None => SummaryFormat::Custom(custom),
            },
        })
    }
}

fn cut_single_line(text: &str, limit: usize) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    words
        .chars()
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

fn cut_multiline(text: &str, limit: usize) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .trim()
        .chars()
        .take(limit)
        .collect::<String>()
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board_memo() -> CustomSummaryFormat {
        CustomSummaryFormat::new(
            "9f3a1c2d-8b4e-4d7a-9c5f-1e2d3c4b5a6f".into(),
            "Board memo",
            SummaryLength::Detailed,
            "Write for board members.\nLead with commercial impact.",
            vec![
                CustomSection::new("Executive summary", "Two sentences on purpose and outcome."),
                CustomSection::new("Risks", ""),
            ],
            IncludedOutcomes {
                decisions: true,
                action_items: true,
                ..IncludedOutcomes::default()
            },
        )
    }

    #[test]
    fn custom_format_normalizes_clamps_strips_hashes_and_deduplicates_sections() {
        let long = "x".repeat(1_500);
        let mut sections = vec![
            CustomSection::new("  ##  Executive   summary  ", "  Focus   here  "),
            CustomSection::new("###   ", "dropped: empty after stripping hashes"),
            CustomSection::new("executive summary", "duplicate ignored"),
        ];
        sections.extend((0..12).map(|n| CustomSection::new(&format!("Section {n} {long}"), &long)));
        let format = CustomSummaryFormat::new(
            "id".into(),
            &format!("  {long}  "),
            SummaryLength::Brief,
            &format!("  line 1\r\nline 2\r{long}  "),
            sections,
            IncludedOutcomes::default(),
        );
        assert_eq!(format.name.chars().count(), CustomSummaryFormat::MAX_NAME);
        assert_eq!(
            format.instructions.chars().count(),
            CustomSummaryFormat::MAX_INSTRUCTIONS
        );
        assert!(format.instructions.starts_with("line 1\nline 2\n"));
        assert!(!format.instructions.contains('\r'));
        assert_eq!(format.sections.len(), CustomSummaryFormat::MAX_SECTIONS);
        assert_eq!(format.sections[0].title, "Executive summary");
        assert_eq!(format.sections[0].instructions, "Focus here");
        assert_eq!(
            format.sections[1].title.chars().count(),
            CustomSection::MAX_TITLE
        );
        assert_eq!(
            format.sections[1].instructions.chars().count(),
            CustomSection::MAX_INSTRUCTIONS
        );

        let blank_name = CustomSummaryFormat::new(
            "id".into(),
            "   \n\t ",
            SummaryLength::Standard,
            "",
            Vec::new(),
            IncludedOutcomes::default(),
        );
        assert_eq!(blank_name.name, "Untitled format");
    }

    #[test]
    fn custom_format_deserialized_from_json_enforces_all_limits() {
        let long = "y".repeat(1_500);
        let sections: Vec<serde_json::Value> = (0..12)
            .map(|n| serde_json::json!({"title": format!("## Heading {n} {long}"), "instructions": long}))
            .collect();
        let json = serde_json::json!({
            "id": "custom-1",
            "name": long,
            "length": "detailed",
            "instructions": format!("a\r\nb\r\n{long}"),
            "sections": sections,
            "outcomes": {"decisions": true}
        });
        let format: CustomSummaryFormat = serde_json::from_value(json).unwrap();
        assert_eq!(format.name.chars().count(), CustomSummaryFormat::MAX_NAME);
        assert_eq!(
            format.instructions.chars().count(),
            CustomSummaryFormat::MAX_INSTRUCTIONS
        );
        assert_eq!(format.sections.len(), CustomSummaryFormat::MAX_SECTIONS);
        assert!(format.sections[0].title.starts_with("Heading 0"));
        assert_eq!(
            format.sections[0].title.chars().count(),
            CustomSection::MAX_TITLE
        );
        assert_eq!(
            format.sections[0].instructions.chars().count(),
            CustomSection::MAX_INSTRUCTIONS
        );
        assert!(format.outcomes.decisions);
        assert!(!format.outcomes.action_items);
    }

    #[test]
    fn duplicating_every_built_in_and_custom_format_produces_an_editable_copy() {
        let standard = SummaryFormat::Standard.duplicate();
        assert!(!SummaryFormat::is_built_in_id(&standard.id));
        assert_eq!(standard.name, "Standard copy");
        assert_eq!(standard.length, SummaryLength::Standard);
        assert_eq!(standard.sections.len(), 2);
        assert!(standard.outcomes.decisions && standard.outcomes.action_items);
        assert!(standard.outcomes.open_questions && standard.outcomes.meeting_type);

        let brief = SummaryFormat::Brief.duplicate();
        assert_eq!(brief.name, "Brief copy");
        assert_eq!(brief.length, SummaryLength::Brief);
        assert_eq!(brief.sections.len(), 1);
        assert_eq!(brief.sections[0].title, "In brief");
        assert!(brief.outcomes.action_items && !brief.outcomes.decisions);

        let detailed = SummaryFormat::Detailed.duplicate();
        assert_eq!(detailed.name, "Detailed copy");
        assert_eq!(detailed.length, SummaryLength::Detailed);
        assert_eq!(detailed.sections.len(), 3);
        assert_eq!(detailed.sections[2].title, "Discussion");
        assert!(detailed.sections[2].instructions.ends_with("how it ended."));

        let da = SummaryFormat::DecisionsAndActions.duplicate();
        assert_eq!(da.name, "Decisions and actions copy");
        assert!(da.sections.is_empty());
        assert!(da.outcomes.decisions && da.outcomes.action_items);

        let memo = board_memo();
        let copy = SummaryFormat::Custom(memo.clone()).duplicate();
        assert_ne!(copy.id, memo.id);
        assert_eq!(copy.name, "Board memo copy");
        assert_eq!(copy.length, memo.length);
        assert_eq!(copy.instructions, memo.instructions);
        assert_eq!(copy.sections, memo.sections);
        assert_eq!(copy.outcomes, memo.outcomes);
    }

    #[test]
    fn summary_format_serializes_built_ins_as_ids_and_custom_formats_whole() {
        assert_eq!(
            serde_json::to_string(&SummaryFormat::DecisionsAndActions).unwrap(),
            r#""decisions-and-actions""#
        );
        for format in SummaryFormat::BUILT_IN {
            assert_eq!(SummaryFormat::from_id(format.id()), format);
            let json = serde_json::to_string(&format).unwrap();
            let back: SummaryFormat = serde_json::from_str(&json).unwrap();
            assert_eq!(back, format);
        }
        let unknown: SummaryFormat = serde_json::from_str(r#""haiku""#).unwrap();
        assert_eq!(unknown, SummaryFormat::Standard);

        // An object claiming a built-in ID reads back as the canonical built-in.
        let spoofed: SummaryFormat =
            serde_json::from_str(r#"{"id":"brief","name":"Not brief"}"#).unwrap();
        assert_eq!(spoofed, SummaryFormat::Brief);

        let memo = SummaryFormat::Custom(board_memo());
        let json = serde_json::to_value(&memo).unwrap();
        assert_eq!(json["name"], "Board memo");
        assert_eq!(json["length"], "detailed");
        assert_eq!(json["sections"][0]["title"], "Executive summary");
        assert_eq!(json["outcomes"]["decisions"], true);
        let back: SummaryFormat = serde_json::from_value(json).unwrap();
        assert_eq!(back, memo);
    }

    #[test]
    fn preview_lists_sections_and_deduplicates_enabled_outcomes() {
        let memo = board_memo();
        assert_eq!(
            memo.preview(),
            "Executive summary, Risks, Decisions, Action items"
        );
        let outcomes_only = CustomSummaryFormat::new(
            "id".into(),
            "Actions only",
            SummaryLength::Standard,
            "",
            Vec::new(),
            IncludedOutcomes {
                action_items: true,
                ..IncludedOutcomes::default()
            },
        );
        assert_eq!(outcomes_only.preview(), "Action items");
        let guidance_only = CustomSummaryFormat::new(
            "id".into(),
            "Email",
            SummaryLength::Brief,
            "Write a short client email.",
            Vec::new(),
            IncludedOutcomes {
                action_items: true,
                ..IncludedOutcomes::default()
            },
        );
        assert_eq!(guidance_only.preview(), "Summary, Action items");
    }
}
