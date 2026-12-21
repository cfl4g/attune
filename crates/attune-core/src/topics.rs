//! What a meeting was about, topic by topic: each topic's name, a short
//! summary, and the stretches of the meeting spent on it. The side panel's
//! topic cards and the topic timeline read this, live and for a saved
//! meeting.
//!
//! Topics are kept by stream time, not by passage, after Hex's chapters
//! (`Chapter::start_ms` in `src/meeting/chapters.rs`, anomalyco/hex@8eb6dacc).
//! The final pass rewrites a meeting's turns and passages, but its audio
//! keeps its times, so a topic found in the live transcript falls on the
//! same stretch of the final one, with no matcher to carry a citation of a
//! turn onto the final transcript.
//!
//! The Live Map (`attune_agents::live_map`) finds the topics while a meeting
//! records; `attune_agents::live_map::view::topics` turns its map into
//! these, and the package keeps the latest in `topics.json`
//! ([`crate::store::MeetingStore::save_topics`]), with the rest of the map
//! ([`MapDetails`]): the loops closed while it recorded, what each speaker
//! kept coming back to, and how far it got with each agenda item, by stream
//! time too. The loops still open at Stop are the outcomes' brief's
//! ([`crate::outcomes::LeftOpen`]).

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::outcomes::LoopKind;
use crate::time::StreamTime;
use crate::transcript::{Passage, PassageId, SpeakerId};

/// One subject the meeting spent time on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    /// Two to four words ("DNS failover").
    pub label: String,
    /// One or two sentences on what was said and where it landed, once
    /// written. Speakers in it are references the model wrote, `{P1}`
    /// ([`crate::speakers::with_names`] puts names in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Each time the meeting was on it, in meeting order, never
    /// overlapping another topic's.
    pub visits: Vec<Visit>,
}

/// One stretch of the meeting on a topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    pub start: StreamTime,
    pub end: StreamTime,
}

impl Visit {
    /// Whether `time` falls in it.
    pub fn holds(&self, time: StreamTime) -> bool {
        self.start <= time && time < self.end
    }
}

impl Topic {
    /// How long the meeting spent on it, over every visit.
    pub fn length(&self) -> Duration {
        self.visits.iter().map(|v| v.end.since(v.start)).sum()
    }

    /// Who spoke on it, most talk first: each passage
    /// that starts in one of its visits counts its length for its speaker.
    pub fn speakers(&self, passages: &[Passage]) -> Vec<SpeakerId> {
        let mut talk: HashMap<SpeakerId, Duration> = HashMap::new();
        for passage in passages {
            if let Some(speaker) = passage.speaker
                && self.visits.iter().any(|v| v.holds(passage.start))
            {
                *talk.entry(speaker).or_default() += passage.end.since(passage.start);
            }
        }
        let mut speakers: Vec<(SpeakerId, Duration)> = talk.into_iter().collect();
        speakers.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        speakers.into_iter().map(|(speaker, _)| speaker).collect()
    }
}

/// The rest of a meeting's Live Map, beside its topics: each citation as
/// the start of the passage it cites, as [`crate::outcomes::LeftOpen`]
/// keeps the loops still open. Empty for a meeting saved before it was
/// kept, or not mapped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapDetails {
    /// The loops closed while it recorded, in the order they were raised.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_loops: Vec<ClosedLoop>,
    /// What each speaker kept wanting or worrying about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub themes: Vec<Theme>,
    /// Where the meeting took up each agenda item, and where it met the
    /// item's done-when, by the item's ID ("A1", in the brief's order).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agenda: Vec<AgendaProgress>,
}

impl MapDetails {
    pub fn is_empty(&self) -> bool {
        self.closed_loops.is_empty() && self.themes.is_empty() && self.agenda.is_empty()
    }

    /// A continued meeting's: what was kept before, then this part's, the
    /// agenda's progress joined item by item.
    pub fn continued(earlier: &MapDetails, now: MapDetails) -> MapDetails {
        let mut details = earlier.clone();
        details.closed_loops.extend(now.closed_loops);
        details.themes.extend(now.themes);
        for progress in now.agenda {
            match details.agenda.iter_mut().find(|a| a.id == progress.id) {
                Some(kept) => {
                    kept.discussed.extend(progress.discussed);
                    if kept.done.is_empty() {
                        kept.done = progress.done;
                    }
                }
                None => details.agenda.push(progress),
            }
        }
        details
    }

    /// Agenda item `id`'s progress, if the meeting took it up.
    pub fn progress(&self, id: &str) -> Option<&AgendaProgress> {
        self.agenda.iter().find(|a| a.id == id)
    }
}

/// A loop a later passage, or the person, closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedLoop {
    /// The Live Map's ID ("L2").
    pub id: String,
    pub kind: LoopKind,
    pub text: String,
    /// The start of each passage that raised it.
    pub raised: Vec<StreamTime>,
    /// How it was resolved: the model's words, or "Became an action item".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// The start of each passage that closed it; none when the person did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed: Vec<StreamTime>,
    /// The person closed it, not the model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_person: bool,
}

/// What one speaker wants or worries about, from their passages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    /// The Live Map's ID ("T2").
    pub id: String,
    pub text: String,
    /// The start of each passage it came up in, all one speaker's.
    pub said: Vec<StreamTime>,
}

/// How far a meeting got with one agenda item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgendaProgress {
    pub id: String,
    /// The start of each passage that took it up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discussed: Vec<StreamTime>,
    /// The start of each passage that met its done-when.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub done: Vec<StreamTime>,
}

/// Each topic's visits, from the stretches of the meeting labelled with
/// it: `labelled` is each passage or turn that has a topic,
/// in meeting order, as its start, its end and its topic's index. A visit
/// runs from a stretch on the topic until a stretch on another; stretches
/// with no topic do not interrupt it. The topics come in the order they
/// first came up, each with its visits.
pub fn lanes(labelled: &[(StreamTime, StreamTime, usize)]) -> Vec<(usize, Vec<Visit>)> {
    let mut lanes: Vec<(usize, Vec<Visit>)> = Vec::new();
    let mut index = 0;
    while let Some(&(start, first_end, topic)) = labelled.get(index) {
        let mut last_end = first_end;
        let mut next = index + 1;
        while let Some(&(_, end, _)) = labelled.get(next).filter(|(_, _, t)| *t == topic) {
            last_end = end;
            next += 1;
        }
        let end = labelled
            .get(next)
            .map_or(last_end, |&(after, _, _)| last_end.max(after));
        let visit = Visit {
            start,
            end: end.max(start),
        };
        match lanes.iter_mut().find(|(t, _)| *t == topic) {
            Some((_, visits)) => visits.push(visit),
            None => lanes.push((topic, vec![visit])),
        }
        index = next;
    }
    lanes
}

/// The topic the meeting is on now: the one with the latest visit.
pub fn current(topics: &[Topic]) -> Option<usize> {
    topics
        .iter()
        .enumerate()
        .filter_map(|(index, topic)| Some((topic.visits.last()?.start, index)))
        .max()
        .map(|(_, index)| index)
}

/// The passage at `time`: the first, in meeting order, that has not ended
/// by then, else the last. Where a jump to `time` lands.
pub fn passage_at(passages: &[Passage], time: StreamTime) -> Option<PassageId> {
    passages
        .iter()
        .find(|p| p.end > time)
        .or(passages.last())
        .map(|p| p.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::TurnId;

    fn at(seconds: f64) -> StreamTime {
        StreamTime::from_secs_f64(seconds)
    }

    fn passage(id: u64, speaker: u32, start: f64, end: f64) -> Passage {
        Passage {
            id: PassageId(TurnId(id)),
            speaker: Some(SpeakerId(speaker)),
            start: at(start),
            end: at(end),
            turns: vec![TurnId(id)],
            final_text: "words".into(),
            draft_text: String::new(),
        }
    }

    fn topic(visits: &[(f64, f64)]) -> Topic {
        Topic {
            label: "Budget".into(),
            summary: None,
            visits: visits
                .iter()
                .map(|&(start, end)| Visit {
                    start: at(start),
                    end: at(end),
                })
                .collect(),
        }
    }

    #[test]
    fn length_adds_every_visit() {
        assert_eq!(
            topic(&[(0.0, 60.0), (120.0, 150.0)]).length(),
            Duration::from_secs(90)
        );
    }

    #[test]
    fn speakers_rank_talk_inside_the_visits_only() {
        let passages = [
            passage(1, 0, 0.0, 10.0),
            passage(2, 1, 10.0, 40.0),
            passage(3, 2, 70.0, 200.0), // starts after the first visit
            passage(4, 0, 120.0, 125.0),
        ];
        let topic = topic(&[(0.0, 60.0), (120.0, 150.0)]);
        assert_eq!(topic.speakers(&passages), vec![SpeakerId(1), SpeakerId(0)]);
    }

    #[test]
    fn current_is_the_topic_visited_last() {
        let topics = [topic(&[(0.0, 10.0), (50.0, 60.0)]), topic(&[(10.0, 50.0)])];
        assert_eq!(current(&topics), Some(0));
        assert_eq!(current(&[]), None);
    }

    #[test]
    fn passage_at_lands_on_the_passage_a_time_falls_in() {
        let passages = [passage(1, 0, 0.0, 10.0), passage(5, 1, 12.0, 20.0)];
        assert_eq!(passage_at(&passages, at(3.0)), Some(PassageId(TurnId(1))));
        // In the pause between two passages: the one after it.
        assert_eq!(passage_at(&passages, at(11.0)), Some(PassageId(TurnId(5))));
        // After the last word: the last passage.
        assert_eq!(passage_at(&passages, at(99.0)), Some(PassageId(TurnId(5))));
        assert_eq!(passage_at(&[], at(1.0)), None);
    }
}
