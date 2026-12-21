//! The label layer: how a backend's voices become the speakers a meeting
//! shows.
//!
//! [`Stable`] is the only policy: labels that never change once shown, as
//! transcribe.cpp's streaming Sortformer gives them. The quality check
//! measured it against labels that re-run over the meeting so far,
//! relabel after 15 s and propose merges, which rewrote 19–43 % of what
//! was on screen
//! for no gain on calls (ADR 0006). The policy stays a seam for the next
//! measured rule, such as splitting a label whose voice prints form two
//! groups; ADR 0006 says how the re-run hooks would come back.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use attune_core::engine::SpeakerEvent;
use attune_core::transcript::{SpeakerId, SpeakerSegment};

use crate::model::{StreamUpdate, Voice, VoiceSpan};

/// Turns a backend's voices into the meeting's speakers. One per meeting,
/// on the meeting's speaker worker thread.
pub trait LabelPolicy: Send {
    /// The live stream's newest decision, in the stream's voices. Returns
    /// what the meeting is told.
    fn online(&mut self, update: StreamUpdate) -> Vec<SpeakerEvent>;
}

/// Labels that never change once shown: each live voice is a speaker, in
/// the order voices first speak, and nothing is re-run or merged.
#[derive(Debug, Default)]
pub struct Stable {
    speakers: HashMap<Voice, SpeakerId>,
    /// The next unused speaker ID.
    next: u32,
    /// The open segments last sent, which the next update replaces.
    open: Vec<SpeakerSegment>,
}

impl Stable {
    fn speaker(&mut self, voice: Voice) -> SpeakerId {
        let next = &mut self.next;
        *self.speakers.entry(voice).or_insert_with(|| {
            *next += 1;
            SpeakerId(*next - 1)
        })
    }
}

impl LabelPolicy for Stable {
    fn online(&mut self, update: StreamUpdate) -> Vec<SpeakerEvent> {
        // Number new voices by when they first speak, closed or open.
        let mut by_start: Vec<&VoiceSpan> = update.closed.iter().chain(&update.open).collect();
        by_start.sort_by_key(|span| span.start);
        for span in by_start {
            self.speaker(span.voice);
        }
        let mut segments = |spans: &[VoiceSpan]| -> Vec<SpeakerSegment> {
            spans
                .iter()
                .map(|span| SpeakerSegment {
                    speaker: self.speaker(span.voice),
                    start: span.start,
                    end: span.end,
                })
                .collect()
        };
        let closed = segments(&update.closed);
        let open = segments(&update.open);
        if closed.is_empty() && open == self.open {
            return Vec::new();
        }
        self.open = open.clone();
        vec![SpeakerEvent::Segments { closed, open }]
    }
}

/// Shared speech below this is noise, not evidence that two labels are one
/// voice.
pub const MINIMUM_SHARED: Duration = Duration::from_secs(1);

/// The final pass's speakers in the meeting's IDs ([`align_to_live`]), or
/// `None` to keep the live speakers: when the run heard at most one voice
/// where the meeting showed two or more speakers, each with at least
/// [`MINIMUM_SHARED`] of speech.
///
/// Nemotron 3 at its offline preset heard a synthetic meeting of four macOS
/// voices as one voice, every word under one speaker, where its live run
/// had shown two (NVIDIA's own Transformers model, offline, heard the same
/// one). On the real recordings in `bench/recordings` no final pass of
/// either model came down to one voice from two or more; the one that came
/// down from six to five (Nemotron 3, NOTSOFAR MTG_32040, five people) was
/// right, so fewer voices alone is no reason to keep the live ones.
pub fn final_speakers(spans: &[VoiceSpan], live: &[SpeakerSegment]) -> Option<Vec<SpeakerSegment>> {
    let mut heard: BTreeMap<Voice, Duration> = BTreeMap::new();
    for span in spans {
        *heard.entry(span.voice).or_default() += span.end.since(span.start);
    }
    let mut shown: BTreeMap<SpeakerId, Duration> = BTreeMap::new();
    for segment in live {
        *shown.entry(segment.speaker).or_default() += segment.end.since(segment.start);
    }
    let voices = |speech: &mut dyn Iterator<Item = &Duration>| {
        speech.filter(|speech| **speech >= MINIMUM_SHARED).count()
    };
    if voices(&mut heard.values()) <= 1 && voices(&mut shown.values()) >= 2 {
        return None;
    }
    Some(align_to_live(spans, live))
}

/// The final pass's voices in the meeting's IDs: each offline voice takes
/// the live speaker it shares the most speech with, one to one, largest
/// overlap first and at least [`MINIMUM_SHARED`]; the rest take the lowest
/// IDs no live speaker uses, in the order they first speak. So a voice
/// keeps the ID, and later the name, it had while recording (the final
/// pass runs it).
fn align_to_live(spans: &[VoiceSpan], live: &[SpeakerSegment]) -> Vec<SpeakerSegment> {
    let shared = shared_speech(spans, live);
    let mut pairs: Vec<(Duration, Voice, SpeakerId)> = shared
        .into_iter()
        .flat_map(|(voice, speakers)| {
            speakers
                .into_iter()
                .map(move |(speaker, shared)| (shared, voice, speaker))
        })
        .filter(|(shared, _, _)| *shared >= MINIMUM_SHARED)
        .collect();
    // Largest first; ties on the IDs, so the result does not depend on order.
    pairs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut mapping: BTreeMap<Voice, SpeakerId> = BTreeMap::new();
    let mut used: BTreeSet<SpeakerId> = live.iter().map(|s| s.speaker).collect();
    let mut claimed: BTreeSet<SpeakerId> = BTreeSet::new();
    for (_, voice, speaker) in pairs {
        if !mapping.contains_key(&voice) && claimed.insert(speaker) {
            mapping.insert(voice, speaker);
        }
    }
    let mut by_start: Vec<&VoiceSpan> = spans.iter().collect();
    by_start.sort_by_key(|span| span.start);
    for span in by_start {
        mapping.entry(span.voice).or_insert_with(|| {
            let fresh = (0..)
                .map(SpeakerId)
                .find(|id| !used.contains(id))
                .unwrap_or(SpeakerId(u32::MAX));
            used.insert(fresh);
            fresh
        });
    }
    spans
        .iter()
        .map(|span| SpeakerSegment {
            speaker: mapping.get(&span.voice).copied().unwrap_or(SpeakerId(0)),
            start: span.start,
            end: span.end,
        })
        .collect()
}

/// How long each voice in `spans` shares with each speaker in `live`. Only
/// segments starting within the longest one before a span ends can overlap
/// it, so sorting keeps a long meeting cheap.
fn shared_speech(
    spans: &[VoiceSpan],
    live: &[SpeakerSegment],
) -> BTreeMap<Voice, BTreeMap<SpeakerId, Duration>> {
    let mut live: Vec<&SpeakerSegment> = live.iter().collect();
    live.sort_by_key(|s| s.start);
    let longest = live
        .iter()
        .map(|s| s.end.since(s.start))
        .max()
        .unwrap_or_default();
    let mut shared: BTreeMap<Voice, BTreeMap<SpeakerId, Duration>> = BTreeMap::new();
    for span in spans {
        let from = live.partition_point(|s| s.start < span.start - longest);
        for segment in live[from..].iter().take_while(|s| s.start < span.end) {
            let overlap = segment.overlap(span.start, span.end);
            if !overlap.is_zero() {
                *shared
                    .entry(span.voice)
                    .or_default()
                    .entry(segment.speaker)
                    .or_default() += overlap;
            }
        }
    }
    shared
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::time::StreamTime;

    fn at(seconds: f64) -> StreamTime {
        StreamTime::from_secs_f64(seconds)
    }

    fn span(voice: u32, start: f64, end: f64) -> VoiceSpan {
        VoiceSpan {
            voice: Voice(voice),
            start: at(start),
            end: at(end),
        }
    }

    fn segment(speaker: u32, start: f64, end: f64) -> SpeakerSegment {
        SpeakerSegment {
            speaker: SpeakerId(speaker),
            start: at(start),
            end: at(end),
        }
    }

    fn speakers(segments: &[SpeakerSegment]) -> Vec<u32> {
        segments.iter().map(|s| s.speaker.0).collect()
    }

    #[test]
    fn stable_numbers_voices_by_first_speech_and_never_renumbers() {
        let mut policy = Stable::default();
        let events = policy.online(StreamUpdate {
            closed: vec![span(7, 2.0, 3.0), span(3, 0.0, 2.0)],
            open: vec![span(9, 3.0, 3.5)],
        });
        assert_eq!(
            events,
            [SpeakerEvent::Segments {
                closed: vec![segment(1, 2.0, 3.0), segment(0, 0.0, 2.0)],
                open: vec![segment(2, 3.0, 3.5)],
            }]
        );
        let events = policy.online(StreamUpdate {
            closed: vec![span(9, 3.0, 4.0), span(3, 4.0, 5.0)],
            open: vec![],
        });
        assert_eq!(
            events,
            [SpeakerEvent::Segments {
                closed: vec![segment(2, 3.0, 4.0), segment(0, 4.0, 5.0)],
                open: vec![],
            }]
        );
    }

    #[test]
    fn stable_sends_nothing_new_only_when_nothing_changed() {
        let mut policy = Stable::default();
        let open = StreamUpdate {
            closed: vec![],
            open: vec![span(0, 0.0, 1.0)],
        };
        assert_eq!(policy.online(open.clone()).len(), 1);
        assert!(policy.online(open).is_empty(), "the same open speech again");
        assert_eq!(
            policy.online(StreamUpdate::default()),
            [SpeakerEvent::Segments {
                closed: vec![],
                open: vec![],
            }],
            "open speech that ended without closing is withdrawn"
        );
        assert!(policy.online(StreamUpdate::default()).is_empty());
    }

    #[test]
    fn align_matches_the_largest_shared_speech_one_to_one() {
        // A shares 20 s with Speaker 1 and 10 s with Speaker 2; B shares 1 s
        // with Speaker 2; C shares 0.5 s with Speaker 3, below the minimum.
        let final_spans = [span(0, 0.0, 30.0), span(1, 31.0, 33.0), span(2, 40.0, 40.5)];
        let live = [
            segment(0, 0.0, 20.0),
            segment(1, 20.0, 32.0),
            segment(2, 40.0, 41.0),
        ];
        assert_eq!(
            speakers(&align_to_live(&final_spans, &live)),
            [0, 1, 3],
            "C gets the lowest ID no live speaker uses"
        );
    }

    #[test]
    fn align_gives_new_voices_ids_in_the_order_they_speak() {
        // A recovered meeting has no live speakers.
        let final_spans = [span(5, 3.0, 4.0), span(2, 0.0, 2.0), span(5, 5.0, 6.0)];
        assert_eq!(speakers(&align_to_live(&final_spans, &[])), [1, 0, 1]);
    }

    #[test]
    fn final_speakers_keep_the_live_ones_when_one_voice_replaces_several() {
        let one_voice = [span(0, 0.0, 6.0), span(0, 6.5, 12.0)];
        let two_people = [segment(0, 0.0, 6.0), segment(1, 6.5, 12.0)];
        assert_eq!(final_speakers(&one_voice, &two_people), None);
        // A second voice under the minimum is not a second voice heard.
        let one_and_a_cough = [span(0, 0.0, 6.0), span(1, 6.2, 6.5), span(0, 6.5, 12.0)];
        assert_eq!(final_speakers(&one_and_a_cough, &two_people), None);
    }

    #[test]
    fn final_speakers_may_hear_fewer_voices_than_live() {
        // Live split one person in two (Nemotron 3 showed six labels for
        // five people on NOTSOFAR MTG_32040); the final pass joins them.
        let final_spans = [span(0, 0.0, 6.0), span(1, 6.0, 12.0)];
        let live = [
            segment(0, 0.0, 6.0),
            segment(1, 6.0, 9.0),
            segment(2, 9.0, 12.0),
        ];
        assert_eq!(
            final_speakers(&final_spans, &live).map(|s| speakers(&s)),
            Some(vec![0, 1])
        );
    }

    #[test]
    fn final_speakers_keep_one_voice_where_live_showed_one() {
        let one_voice = [span(0, 0.0, 6.0), span(0, 6.5, 12.0)];
        // Live showed one person, and a label that held under a second.
        let live = [segment(0, 0.0, 11.5), segment(1, 11.5, 12.0)];
        assert_eq!(
            final_speakers(&one_voice, &live).map(|s| speakers(&s)),
            Some(vec![0, 0])
        );
        // A recovered meeting has no live speakers.
        assert_eq!(
            final_speakers(&one_voice, &[]).map(|s| speakers(&s)),
            Some(vec![0, 0])
        );
    }

    #[test]
    fn align_follows_the_voice_not_the_number() {
        // The offline run numbers the two people the other way round.
        let final_spans = [span(1, 0.0, 5.0), span(0, 5.0, 10.0), span(1, 10.0, 15.0)];
        let live = [
            segment(0, 0.0, 5.0),
            segment(1, 5.0, 10.0),
            segment(0, 10.0, 14.0),
        ];
        assert_eq!(speakers(&align_to_live(&final_spans, &live)), [0, 1, 0]);
    }
}
