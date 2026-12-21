//! How the Live Map reads against the transcript, for the window: where
//! each agenda item stands, the topics in the order they came up with the
//! stretches of the meeting on each.

use std::collections::HashMap;

use attune_core::time::StreamTime;
use attune_core::topics::{Topic, lanes};
use attune_core::transcript::{Passage, PassageId};

use super::LiveMap;
use crate::meeting::AgendaItem;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgendaState {
    Open,
    Discussed,
    Done,
}

/// Done once the map marks its done-when met; an item without one is done
/// once discussed.
pub fn agenda_state(item: &AgendaItem, map: &LiveMap) -> AgendaState {
    let progress = map.agenda.iter().find(|a| a.id == item.id);
    state_of(
        item,
        progress.is_some_and(|p| !p.discussed.is_empty()),
        progress.is_some_and(|p| !p.done.is_empty()),
    )
}

/// An item's state from whether the meeting took it up and whether it
/// met its done-when, live or as a saved meeting keeps it
/// (`attune_core::topics::AgendaProgress`).
pub fn state_of(item: &AgendaItem, discussed: bool, done: bool) -> AgendaState {
    if done || (item.done_when.is_none() && discussed) {
        AgendaState::Done
    } else if discussed {
        AgendaState::Discussed
    } else {
        AgendaState::Open
    }
}

/// Still not done near the end of the meeting: once someone moves to end
/// it, or it has stopped recording.
pub fn flagged(item: &AgendaItem, map: &LiveMap, ended: bool) -> bool {
    (ended || map.wrap_up.is_some()) && agenda_state(item, map) != AgendaState::Done
}

/// The map's topics as the window shows and the package keeps them, in
/// the order they first came up, each with the stretches of the meeting
/// spent on it. A visit runs from a passage on the topic
/// until a passage on another; passages with no topic do not interrupt it.
/// A topic with no passage in `passages` is left out.
pub fn topics(map: &LiveMap, passages: &[Passage]) -> Vec<Topic> {
    let topic_of: HashMap<PassageId, usize> = map
        .topics
        .iter()
        .enumerate()
        .flat_map(|(index, topic)| topic.passages.iter().map(move |p| (*p, index)))
        .collect();
    let labelled: Vec<(StreamTime, StreamTime, usize)> = passages
        .iter()
        .filter_map(|p| Some((p.start, p.end, *topic_of.get(&p.id)?)))
        .collect();
    lanes(&labelled)
        .into_iter()
        .map(|(index, visits)| {
            let topic = &map.topics[index];
            Topic {
                label: topic.label.clone(),
                summary: topic.summary.clone(),
                visits,
            }
        })
        .collect()
}
