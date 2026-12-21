//! A meeting's alerts: the moments a passage met one of its alert rules.
//! A rule is a named condition ("Price or terms": "the prospect asks about
//! price, a discount or contract terms") and how sure the model must be
//! before it fires ([`Level`]). A meeting runs with its type's rules and
//! the person's own, less those turned off for it. The window shows each
//! alert under the passage that raised it, names its rule in the Alerts tab
//! and the toast, and counts them in the title bar.
//!
//! The local model decides them while the meeting records
//! (`attune_agents::alerts`); the package keeps the rules the meeting ran
//! with and its alerts in `alerts.json` ([`MeetingAlerts`],
//! [`crate::store::MeetingStore::save_alerts`]), so an alert still names
//! its rule after the person edits or deletes it. An alert is kept by
//! stream time, as a topic is ([`crate::topics`]): the final pass rewrites
//! the passages but not the audio's times, so an alert raised live shows
//! under the same stretch of the final transcript.

use serde::{Deserialize, Serialize};

use crate::time::StreamTime;
use crate::transcript::Passage;

/// How sure the model must be that a passage meets a rule before it fires,
/// in plain words: Normal is the confidence alerts always had; Fewer asks
/// for more, More for less (the values are `attune_agents::alerts`').
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Fewer,
    #[default]
    Normal,
    More,
}

impl Level {
    pub const ALL: [Level; 3] = [Level::Fewer, Level::Normal, Level::More];

    /// "Fewer alerts", "Normal", "More alerts".
    pub fn name(self) -> &'static str {
        match self {
            Level::Fewer => "Fewer alerts",
            Level::Normal => "Normal",
            Level::More => "More alerts",
        }
    }
}

/// One alert rule: its name, the condition in the person's (or the meeting
/// type's) own words, and its level.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    pub when: String,
    #[serde(default)]
    pub level: Level,
    /// Optional cue, talking point, or procedure shown when this rule fires.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cue: String,
}

impl Rule {
    /// At most this many characters in a name, condition, and cue.
    pub const MAX_NAME: usize = 60;
    pub const MAX_WHEN: usize = 300;
    pub const MAX_CUE: usize = 500;

    /// A rule as typed: runs of whitespace become one space and text is cut
    /// to the limits.
    pub fn new(name: &str, when: &str, level: Level) -> Rule {
        Rule {
            name: cut(name, Self::MAX_NAME),
            when: cut(when, Self::MAX_WHEN),
            level,
            cue: String::new(),
        }
    }

    /// Attaches an optional cue or procedure shown when this rule fires.
    pub fn with_cue(mut self, cue: &str) -> Rule {
        self.cue = cut(cue, Self::MAX_CUE);
        self
    }

    /// Whether it has a condition to match: a rule without one never runs.
    pub fn is_blank(&self) -> bool {
        self.when.trim().is_empty()
    }

    /// What names it: its name, else its condition.
    pub fn title(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.when
        } else {
            &self.name
        }
    }
}

/// One rule a passage met.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Alert {
    /// The name of the rule that raised it; empty in an `alerts.json`
    /// written before rules were named, whose alerts carry only the
    /// condition.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule: String,
    /// The rule's condition.
    pub when: String,
    /// Optional cue or procedure carried from the rule that fired.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cue: String,
    /// Where the passage that met it starts.
    pub at: StreamTime,
}

impl Alert {
    /// `rule`'s alert at `at`.
    pub fn of(rule: &Rule, at: StreamTime) -> Alert {
        Alert {
            rule: rule.name.clone(),
            when: rule.when.clone(),
            cue: rule.cue.clone(),
            at,
        }
    }

    /// What names it: its rule's name, else its condition.
    pub fn title(&self) -> &str {
        if self.rule.trim().is_empty() {
            &self.when
        } else {
            &self.rule
        }
    }

    /// What shows under the title: the rule's cue/procedure when present,
    /// else its condition when the title is the rule's name.
    pub fn detail(&self) -> Option<&str> {
        if !self.cue.trim().is_empty() {
            Some(self.cue.as_str())
        } else {
            (!self.rule.trim().is_empty()).then_some(self.when.as_str())
        }
    }
}

/// What `alerts.json` keeps: the rules the meeting ran with, and the
/// alerts they raised, in the order raised.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeetingAlerts {
    /// Empty for a meeting saved before rules were kept.
    pub rules: Vec<Rule>,
    pub alerts: Vec<Alert>,
}

/// The alerts that show under `passages[index]`: an alert belongs to the
/// last passage starting at or before its time, and one before every
/// passage to the first. In the order given.
pub fn under<'a>(alerts: &'a [Alert], passages: &[Passage], index: usize) -> Vec<&'a Alert> {
    let Some(passage) = passages.get(index) else {
        return Vec::new();
    };
    let next = passages.get(index + 1).map(|p| p.start);
    alerts
        .iter()
        .filter(|a| (index == 0 || passage.start <= a.at) && next.is_none_or(|next| a.at < next))
        .collect()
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
    use crate::transcript::{PassageId, TurnId};

    fn passage(id: u64, start: f64) -> Passage {
        Passage {
            id: PassageId(TurnId(id)),
            speaker: None,
            start: StreamTime::from_secs_f64(start),
            end: StreamTime::from_secs_f64(start + 1.0),
            turns: vec![TurnId(id)],
            final_text: "words".into(),
            draft_text: String::new(),
        }
    }

    fn alert(at: f64) -> Alert {
        Alert {
            rule: String::new(),
            when: "price".into(),
            cue: String::new(),
            at: StreamTime::from_secs_f64(at),
        }
    }

    #[test]
    fn an_alert_goes_under_the_passage_holding_its_time() {
        let passages = [passage(1, 2.0), passage(5, 10.0), passage(9, 20.0)];
        let alerts = [alert(10.0), alert(12.0), alert(1.0), alert(25.0)];
        let at = |index: usize| -> Vec<StreamTime> {
            under(&alerts, &passages, index)
                .iter()
                .map(|a| a.at)
                .collect()
        };
        assert_eq!(at(1), [alerts[0].at, alerts[1].at], "its start and later");
        assert_eq!(at(0), [alerts[2].at], "before every passage: the first");
        assert_eq!(at(2), [alerts[3].at]);
        assert!(under(&alerts, &passages, 3).is_empty());
    }

    #[test]
    fn a_rule_is_cut_to_its_limits_and_named_by_its_condition_without_a_name() {
        let rule = Rule::new("  Price  ", "asks   about\nprice ", Level::More);
        assert_eq!(
            (rule.name.as_str(), rule.when.as_str()),
            ("Price", "asks about price")
        );
        let long = Rule::new(&"n".repeat(99), &"w".repeat(999), Level::Normal);
        assert_eq!(long.name.chars().count(), Rule::MAX_NAME);
        assert_eq!(long.when.chars().count(), Rule::MAX_WHEN);
        let unnamed = Rule::new(" ", "a competitor comes up", Level::Normal);
        assert_eq!(unnamed.title(), "a competitor comes up");
        assert!(Rule::new("Empty", "  ", Level::Normal).is_blank());
        let raised = Alert::of(&rule, StreamTime::from_secs_f64(3.0));
        assert_eq!(raised.detail(), Some("asks about price"));
        let with_cue = rule
            .clone()
            .with_cue("  Hold list price;\noffer annual billing  ");
        assert_eq!(with_cue.cue, "Hold list price; offer annual billing");
        let raised_with_cue = Alert::of(&with_cue, StreamTime::from_secs_f64(4.0));
        assert_eq!(
            raised_with_cue.detail(),
            Some("Hold list price; offer annual billing")
        );
        assert_eq!(
            (raised.title(), raised.detail()),
            ("Price", Some(rule.when.as_str()))
        );
        let old = alert(1.0);
        assert_eq!(
            (old.title(), old.detail()),
            ("price", None),
            "from before rules: the condition only"
        );
    }
}
