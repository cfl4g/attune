//! Persisted per-speaker sentiment and stance history (`sentiment.json`),
//! recorded during a live meeting for post-meeting reflection and synthesis.
//!
//! Pure Rust: private to the meeting package (never exported).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::time::StreamTime;
use crate::transcript::SpeakerId;

/// One recorded stance shift for a participant at stream time `at`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentimentPoint {
    pub at: StreamTime,
    pub speaker: SpeakerId,
    /// Lowercase stance key (`supportive`, `curious`, `uncertain`, `skeptical`,
    /// `concerned`, `frustrated`).
    pub stance: String,
    /// Short excerpt from the passage that triggered this stance.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
}

/// Private per-meeting participant sentiment log (`sentiment.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingSentiment {
    #[serde(default)]
    pub points: Vec<SentimentPoint>,
    /// Dominant meeting role observed for each speaker (e.g. `"Decision Maker"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<SpeakerId, String>,
}

impl MeetingSentiment {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.roles.is_empty()
    }
}

/// Chronological stance arc for one speaker in a saved meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeakerArc {
    pub speaker: SpeakerId,
    pub role: Option<String>,
    pub points: Vec<SentimentPoint>,
}

/// Groups persisted sentiment points chronologically by speaker, ordered by
/// earliest appearance. Speakers with no stance points and no role are omitted.
pub fn summarize(sentiment: &MeetingSentiment) -> Vec<SpeakerArc> {
    let mut by_speaker: BTreeMap<SpeakerId, Vec<SentimentPoint>> = BTreeMap::new();
    for pt in &sentiment.points {
        by_speaker.entry(pt.speaker).or_default().push(pt.clone());
    }
    for &speaker in sentiment.roles.keys() {
        by_speaker.entry(speaker).or_default();
    }
    let mut arcs: Vec<SpeakerArc> = by_speaker
        .into_iter()
        .map(|(speaker, mut points)| {
            points.sort_by_key(|p| p.at);
            SpeakerArc {
                speaker,
                role: sentiment.roles.get(&speaker).cloned(),
                points,
            }
        })
        .collect();
    arcs.sort_by_key(|a| {
        (
            a.points.is_empty(),
            a.points.first().map(|p| p.at),
            a.speaker,
        )
    });
    arcs
}

fn mmss(at: StreamTime) -> String {
    let total = at.as_secs_f64().max(0.0).floor() as u64;
    let mins = total / 60;
    let secs = total % 60;
    format!("{mins:02}:{secs:02}")
}

/// Formats persisted participant sentiment shifts as a concise context block
/// for post-meeting synthesis. Returns `None` when no stance points exist.
pub fn format_for_synthesis(
    sentiment: &MeetingSentiment,
    name: impl Fn(SpeakerId) -> String,
) -> Option<String> {
    let arcs = summarize(sentiment);
    let mut lines = Vec::new();
    for arc in arcs {
        if arc.points.is_empty() {
            continue;
        }
        let who = name(arc.speaker);
        let header = match &arc.role {
            Some(role) if !role.is_empty() => format!("{who} ({role})"),
            _ => who,
        };
        let trail = arc
            .points
            .iter()
            .map(|p| format!("{} [{}]", p.stance, mmss(p.at)))
            .collect::<Vec<_>>()
            .join(" -> ");
        lines.push(format!("- {header}: {trail}"));
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "PARTICIPANT SENTIMENT SHIFTS (observed live; use as context for alignment and dynamics, not as direct quotes):\n{}",
        lines.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: f64) -> StreamTime {
        StreamTime::from_secs_f64(secs)
    }

    #[test]
    fn summarizes_and_formats_sentiment_shifts_chronologically() {
        let mut s = MeetingSentiment::default();
        s.roles.insert(SpeakerId(1), "Decision Maker".into());
        s.points.push(SentimentPoint {
            at: t(250.0),
            speaker: SpeakerId(1),
            stance: "skeptical".into(),
            snippet: "Not sure the timeline holds.".into(),
        });
        s.points.push(SentimentPoint {
            at: t(860.0),
            speaker: SpeakerId(1),
            stance: "supportive".into(),
            snippet: "That plan works for me.".into(),
        });
        s.points.push(SentimentPoint {
            at: t(375.0),
            speaker: SpeakerId(2),
            stance: "concerned".into(),
            snippet: "What about migration risk?".into(),
        });

        let arcs = summarize(&s);
        assert_eq!(arcs.len(), 2);
        assert_eq!(arcs[0].speaker, SpeakerId(1));
        assert_eq!(arcs[0].role.as_deref(), Some("Decision Maker"));
        assert_eq!(arcs[0].points.len(), 2);

        let block = format_for_synthesis(&s, |id| match id {
            SpeakerId(1) => "Sarah".into(),
            SpeakerId(2) => "Jim".into(),
            _ => "Other".into(),
        })
        .expect("should format");
        assert!(block.contains("Sarah (Decision Maker): skeptical [04:10] -> supportive [14:20]"));
        assert!(block.contains("Jim: concerned [06:15]"));
    }

    #[test]
    fn empty_sentiment_formats_as_none() {
        let s = MeetingSentiment::default();
        assert!(format_for_synthesis(&s, |_| "Sarah".into()).is_none());
    }
}
