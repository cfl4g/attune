//! What a meeting is held for and what it means to get through, chosen on
//! the new-meeting screen: its type (`attune_core::meeting_types`, a
//! built-in or one of the person's own) and a typed agenda.

use attune_core::alerts::Rule;
use attune_core::meeting_types::MeetingType;
use attune_core::outcomes::{Brief, SummaryFormat};

/// One item of a meeting's agenda: a topic and, optionally, what makes it
/// done ("the allegation is stated and the employee responds"). A meeting
/// has an agenda only when the person types one; there is no default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgendaItem {
    /// "A1", "A2", ... in agenda order; stable for the meeting.
    pub id: String,
    pub topic: String,
    pub done_when: Option<String>,
}

impl AgendaItem {
    /// At most this many items, and this many characters in a topic and in
    /// a done-when.
    pub const MAX_ITEMS: usize = 12;
    pub const MAX_TOPIC: usize = 120;
    pub const MAX_DONE_WHEN: usize = 160;

    /// The agenda the person typed, as (topic, done when) pairs, numbered:
    /// runs of whitespace become one space, text is cut to the limits, and
    /// items without a topic are dropped.
    pub fn agenda<T: AsRef<str>, D: AsRef<str>>(drafts: &[(T, D)]) -> Vec<AgendaItem> {
        drafts
            .iter()
            .map(|(topic, done_when)| {
                (
                    cut(topic.as_ref(), Self::MAX_TOPIC),
                    cut(done_when.as_ref(), Self::MAX_DONE_WHEN),
                )
            })
            .filter(|(topic, _)| !topic.is_empty())
            .take(Self::MAX_ITEMS)
            .enumerate()
            .map(|(index, (topic, done_when))| AgendaItem {
                id: format!("A{}", index + 1),
                topic,
                done_when: (!done_when.is_empty()).then_some(done_when),
            })
            .collect()
    }
}

/// What the person chose for a meeting before it started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeetingSetup {
    pub meeting_type: MeetingType,
    pub agenda: Vec<AgendaItem>,
    /// Whether the Live Map maps it while it records; on by default. Off,
    /// it asks the model nothing
    /// until Stop, keeps no topics or loops, and still hands the type and
    /// agenda to the outcomes.
    pub live_map: bool,
    /// The alert rules it runs with: its type's and the person's own, less
    /// those turned off (`crate::alerts`). None by default.
    pub alert_rules: Vec<Rule>,
    /// The format its summary is written in: the one the person chose
    /// last, for a new meeting.
    pub summary_format: SummaryFormat,
}

impl Default for MeetingSetup {
    fn default() -> Self {
        MeetingSetup {
            meeting_type: MeetingType::default(),
            agenda: Vec::new(),
            live_map: true,
            alert_rules: Vec::new(),
            summary_format: SummaryFormat::default(),
        }
    }
}

/// How an agenda item is handed to the outcomes, one line each: the topic,
/// then what makes it done (as the Live Map hands it over).
const DONE_WHEN: &str = " — done when: ";

impl MeetingSetup {
    /// What the outcomes need of the setup: the type and the agenda, one
    /// line per item. With the Live Map on and nothing to map it live (an
    /// import), `unmapped` asks the passes to map the transcript first.
    pub fn brief(&self, unmapped: bool) -> Brief {
        Brief {
            meeting_type: self.meeting_type.clone(),
            agenda: self
                .agenda
                .iter()
                .map(|item| match &item.done_when {
                    Some(done_when) => format!("{}{DONE_WHEN}{done_when}", item.topic),
                    None => item.topic.clone(),
                })
                .collect(),
            unmapped: unmapped && self.live_map,
            summary_format: self.summary_format.clone(),
            ..Brief::default()
        }
    }

    /// The setup a brief was made from ([`brief`](Self::brief)), to map
    /// the meeting with.
    pub fn from_brief(brief: &Brief) -> MeetingSetup {
        let drafts: Vec<(&str, &str)> = brief
            .agenda
            .iter()
            .map(|line| line.split_once(DONE_WHEN).unwrap_or((line, "")))
            .collect();
        MeetingSetup {
            meeting_type: brief.meeting_type.clone(),
            agenda: AgendaItem::agenda(&drafts),
            summary_format: brief.summary_format.clone(),
            ..MeetingSetup::default()
        }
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

    #[test]
    fn a_setups_summary_format_goes_into_its_brief_and_comes_back() {
        let setup = MeetingSetup {
            summary_format: SummaryFormat::Detailed,
            ..MeetingSetup::default()
        };
        let brief = setup.brief(false);
        assert_eq!(brief.summary_format, SummaryFormat::Detailed);
        assert_eq!(
            MeetingSetup::from_brief(&brief).summary_format,
            SummaryFormat::Detailed
        );
        assert_eq!(
            MeetingSetup::default().brief(true).summary_format,
            SummaryFormat::Standard
        );
    }

    #[test]
    fn a_setups_own_type_goes_into_its_brief_whole_and_comes_back() {
        let own = MeetingType::from_id("sales-call").duplicate();
        let setup = MeetingSetup {
            meeting_type: own.clone(),
            ..MeetingSetup::default()
        };
        let brief = setup.brief(false);
        let saved = serde_json::to_value(&brief).unwrap();
        assert_eq!(saved["meeting_type"]["name"], "Sales call copy");
        let read: Brief = serde_json::from_value(saved).unwrap();
        assert_eq!(MeetingSetup::from_brief(&read).meeting_type, own);
    }

    #[test]
    fn agenda_numbers_items_with_a_topic_and_cuts_text_to_the_limits() {
        let long = "x".repeat(200);
        let agenda = AgendaItem::agenda(&[
            ("  Pricing  ", "a price both   sides can work with"),
            ("", "dropped: no topic"),
            (long.as_str(), ""),
        ]);
        assert_eq!(agenda.len(), 2);
        assert_eq!(agenda[0].id, "A1");
        assert_eq!(agenda[0].topic, "Pricing");
        assert_eq!(
            agenda[0].done_when.as_deref(),
            Some("a price both sides can work with")
        );
        assert_eq!(agenda[1].id, "A2");
        assert_eq!(agenda[1].topic.chars().count(), AgendaItem::MAX_TOPIC);
        assert_eq!(agenda[1].done_when, None);
    }

    #[test]
    fn agenda_keeps_at_most_twelve_items() {
        let drafts: Vec<(String, String)> = (0..20)
            .map(|i| (format!("Item {i}"), String::new()))
            .collect();
        let agenda = AgendaItem::agenda(&drafts);
        assert_eq!(agenda.len(), AgendaItem::MAX_ITEMS);
        assert_eq!(agenda[11].id, "A12");
    }
}
