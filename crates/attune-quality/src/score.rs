//! Scores a meeting's transcript as a person saw it: the recorded engine
//! decisions of each track ([`Track`]) go through the session's own
//! transcript ([`TrackedTranscript`]: a ledger per track, merged) in the
//! order they were decided, and after each change the scorer looks at every
//! word on screen and its speaker label, as the window would draw it.
//!
//! - **Words.** At the end (drafts made final, as at Stop): the plain word
//!   error rate and the speaker-attributed one (cpWER, [`crate::wer`]).
//! - **First words.** For each reference utterance, the time from its first
//!   sound to the first word on screen that overlaps it.
//! - **Labels.** For each 10 ms frame where one person speaks
//!   ([`Reference::frames`]), the label of the word on screen covering it,
//!   change by change: when a label first shows, when the label it ends
//!   with showed for good (the last change), and whether it ever changed
//!   after it first showed: whether the label it showed went from every
//!   word over it (a word relabelled, or hidden as echo). On a call a
//!   second track's word can join one over the same frame (overlapping
//!   speech); that changes no label shown. Words whose speaker the engine has not reached
//!   show no label (the ledger holds it). A label is a track and the
//!   diarizer's speaker ID on it, after remaps.
//! - **Final labels.** Each label is matched with one true speaker, the
//!   matching that agrees on the most frames (Hungarian), and the share of
//!   labelled frames whose final label is the right person; also how often
//!   the first label shown was already right, under the same matching.
//!
//! With two tracks of a call and their audio, both tracks' levels reach the
//! transcript as the speaker worker sends them in the app, in 10 ms packets
//! up to each decision's time, so microphone words over the other side wait
//! for the echo check and echo never shows ([`attune_core::tracks`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use attune_core::echo::LevelMeter;
use attune_core::engine::{AudioKind, AudioPacket, EngineEvent, SpeakerEvent, TimedEvent};
use attune_core::time::StreamTime;
use attune_core::tracks::{SYSTEM_TURNS, TrackedTranscript};
use attune_core::transcript::{SpeakerId, SpeakerSegment};
use serde::Serialize;

use crate::reference::{FRAME_MICROS, Reference};
use crate::text;
use crate::wer::{self, CpErrors, Errors};

/// The rate of the audio the echo judge reads.
pub const SAMPLE_RATE: u32 = 16_000;

/// One track's recorded decisions: speech and speaker events, each at the
/// stream time it was decided.
#[derive(Clone, Debug)]
pub struct Track {
    /// "mixed", "microphone" or "system": labels are named after it.
    pub name: String,
    pub events: Vec<TimedEvent>,
}

/// Both sides of a call, as heard, for the echo judge.
#[derive(Clone, Debug)]
pub struct CallAudio {
    pub microphone: Vec<f32>,
    pub system: Vec<f32>,
}

/// A diarizer for a track whose every word is one person: one closed
/// segment over everything, decided before any word ("the microphone is
/// you").
pub fn one_speaker() -> Vec<TimedEvent> {
    vec![TimedEvent {
        at: StreamTime::ZERO,
        event: EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![SpeakerSegment {
                speaker: SpeakerId::YOU,
                start: StreamTime::ZERO,
                end: StreamTime::from_secs_f64(86_400.0),
            }],
            open: vec![],
        }),
    }]
}

#[derive(Clone, Debug, Serialize)]
pub struct Score {
    /// Plain word error rate of the final transcript.
    pub wer: f64,
    pub word_errors: Errors,
    /// Speaker-attributed word error rate (cpWER).
    pub cpwer: f64,
    pub cp_errors: CpErrors,
    /// Seconds from an utterance's first sound to its first word on screen.
    pub first_words: Spread,
    /// Utterances no word on screen ever overlapped.
    pub utterances_missed: usize,
    /// Seconds from a frame's sound to its first label.
    pub first_label: Spread,
    /// Seconds from a frame's sound to the label it keeps.
    pub stable_label: Spread,
    /// Share of labelled speech whose label changed after it first showed.
    pub relabelled: f64,
    /// Share of single-speaker speech that ever showed a label.
    pub labelled: f64,
    /// Share of labelled speech whose final label is the right person.
    pub label_accuracy: f64,
    /// Share of labelled speech whose first label was the right person.
    pub first_label_accuracy: f64,
    /// Share of the final words said by one person (the speech at a word's
    /// middle) that show under that person's label; a word without a label
    /// is wrong. Labels are matched to people as for `label_accuracy`.
    pub words_right_speaker: f64,
    /// Labels holding at least 2 s of speech at the end.
    pub labels: usize,
    /// True speakers.
    pub speakers: usize,
    /// Microphone turns hidden as echo at the end.
    pub echo_hidden: usize,
    /// Changes the scorer looked at.
    pub changes: usize,
}

/// Median and 90th percentile (nearest rank), seconds; `None` without values.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Spread {
    pub median: Option<f64>,
    pub p90: Option<f64>,
    pub count: usize,
}

impl Spread {
    pub fn of(mut values: Vec<f64>) -> Self {
        values.sort_by(f64::total_cmp);
        let rank = |q: f64| {
            (!values.is_empty()).then(|| {
                let index = ((q * values.len() as f64).ceil() as usize).clamp(1, values.len()) - 1;
                values[index]
            })
        };
        Spread {
            median: rank(0.5),
            p90: rank(0.9),
            count: values.len(),
        }
    }
}

/// A word as the window shows it.
#[derive(Clone, Debug)]
struct Shown {
    text: String,
    start: StreamTime,
    end: StreamTime,
    label: Option<usize>,
}

/// What one frame has shown so far.
#[derive(Clone, Copy, Debug, Default)]
struct FrameHistory {
    first: Option<(usize, StreamTime)>,
    last: Option<usize>,
    stable_at: Option<StreamTime>,
    changed: bool,
}

/// Replays `tracks` and scores what they show against `reference`.
pub fn score(reference: &Reference, tracks: &[Track], call: Option<&CallAudio>) -> Score {
    let mut order: Vec<(StreamTime, usize, usize)> = tracks
        .iter()
        .enumerate()
        .flat_map(|(t, track)| {
            track
                .events
                .iter()
                .enumerate()
                .map(move |(i, e)| (e.at, t, i))
        })
        .collect();
    order.sort();

    let frames = reference.frames();
    let mut history = vec![FrameHistory::default(); frames.len()];
    let mut first_seen: Vec<Option<StreamTime>> = vec![None; reference.utterances.len()];
    let mut labels = Labels::default();
    let mut transcript = TrackedTranscript::new();
    // The track each turn is from: the system audio's turns are numbered
    // after the microphone's.
    let microphone = tracks.iter().position(|t| t.name != "system");
    let system = tracks.iter().position(|t| t.name == "system");
    let kind = |t: usize| {
        if Some(t) == system {
            AudioKind::System
        } else {
            AudioKind::Microphone
        }
    };
    let mut levels = Heard::new(call);
    let mut changes = 0;

    let mut look = |at: StreamTime, transcript: &TrackedTranscript, labels: &mut Labels| {
        let shown = shown(tracks, transcript, microphone, system, labels);
        see(
            at,
            &shown,
            &frames,
            &mut history,
            reference,
            &mut first_seen,
        );
    };
    for (at, t, i) in &order {
        let mut changed = levels.hear_until(*at, &mut transcript);
        changed |= transcript.apply(kind(*t), &tracks[*t].events[*i].event);
        if changed {
            changes += 1;
            look(*at, &transcript, &mut labels);
        }
    }
    let end = order.last().map_or(StreamTime::ZERO, |(at, _, _)| *at);
    let mut finalized = levels.hear_until(StreamTime::from_secs_f64(86_400.0), &mut transcript);
    finalized |= transcript.finalize_drafts();
    if finalized {
        changes += 1;
        look(end, &transcript, &mut labels);
    }
    let last = shown(tracks, &transcript, microphone, system, &mut labels);

    // Words.
    let mut by_time = last.clone();
    by_time.sort_by_key(|w| w.start);
    let hypothesis: Vec<String> = by_time.iter().flat_map(|w| text::words(&w.text)).collect();
    let word_errors = wer::word_errors(&reference.words(), &hypothesis);
    let mut by_label: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for word in &by_time {
        let name = word.label.map_or("(none)".to_string(), |l| labels.name(l));
        by_label
            .entry(name)
            .or_default()
            .extend(text::words(&word.text));
    }
    let cp_errors = wer::cp_word_errors(&reference.words_by_speaker(), &by_label);

    // First words.
    let first_words = Spread::of(
        reference
            .utterances
            .iter()
            .zip(&first_seen)
            .filter_map(|(u, seen)| seen.map(|at| seconds(at) - seconds(u.start)))
            .collect(),
    );

    // Labels: match final labels with speakers by shared frames.
    let speakers = reference.speakers();
    let labelled: Vec<(usize, &FrameHistory)> = history
        .iter()
        .enumerate()
        .filter(|(_, h)| h.first.is_some())
        .collect();
    let mut shared: HashMap<(usize, usize), i64> = HashMap::new();
    let mut held: HashMap<usize, usize> = HashMap::new();
    for (index, h) in &labelled {
        if let Some(label) = h.last {
            *shared.entry((frames[*index].speaker, label)).or_default() += 1;
            *held.entry(label).or_default() += 1;
        }
    }
    let label_ids: Vec<usize> = {
        let mut ids: Vec<usize> = held.keys().copied().collect();
        ids.sort_unstable();
        ids
    };
    let size = speakers.len().max(label_ids.len());
    let cost: Vec<Vec<i64>> = (0..size)
        .map(|s| {
            (0..size)
                .map(|l| {
                    -label_ids
                        .get(l)
                        .map_or(0, |label| *shared.get(&(s, *label)).unwrap_or(&0))
                })
                .collect()
        })
        .collect();
    let assignment = wer::hungarian(&cost);
    let speaker_of: HashMap<usize, usize> = assignment
        .iter()
        .enumerate()
        .filter(|(s, _)| *s < speakers.len())
        .filter_map(|(s, l)| Some((*label_ids.get(*l)?, s)))
        .collect();
    let right = |frame: usize, label: Option<usize>| {
        label.and_then(|l| speaker_of.get(&l)) == Some(&frames[frame].speaker)
    };
    let count = labelled.len().max(1) as f64;
    let label_accuracy = labelled.iter().filter(|(i, h)| right(*i, h.last)).count() as f64 / count;
    let first_label_accuracy = labelled
        .iter()
        .filter(|(i, h)| right(*i, h.first.map(|(l, _)| l)))
        .count() as f64
        / count;
    let said: Vec<(usize, Option<usize>)> = last
        .iter()
        .filter_map(|w| {
            let middle = (seconds(w.start) + seconds(w.end)) / 2.0;
            // The frame whose 10 ms holds the middle, if one person spoke then.
            let index = frames.partition_point(|f| seconds(f.at) + FRAME_SECONDS / 2.0 <= middle);
            let frame = frames.get(index)?;
            (seconds(frame.at) - FRAME_SECONDS / 2.0 <= middle).then_some((index, w.label))
        })
        .collect();
    let words_right_speaker =
        said.iter().filter(|(i, l)| right(*i, *l)).count() as f64 / said.len().max(1) as f64;

    Score {
        wer: word_errors.rate(),
        word_errors,
        cpwer: cp_errors.errors.rate(),
        cp_errors,
        first_words,
        utterances_missed: first_seen.iter().filter(|s| s.is_none()).count(),
        first_label: Spread::of(
            labelled
                .iter()
                .filter_map(|(i, h)| h.first.map(|(_, at)| seconds(at) - seconds(frames[*i].at)))
                .collect(),
        ),
        stable_label: Spread::of(
            labelled
                .iter()
                .filter_map(|(i, h)| h.stable_at.map(|at| seconds(at) - seconds(frames[*i].at)))
                .collect(),
        ),
        relabelled: labelled.iter().filter(|(_, h)| h.changed).count() as f64 / count,
        labelled: labelled.len() as f64 / frames.len().max(1) as f64,
        label_accuracy,
        first_label_accuracy,
        words_right_speaker,
        labels: held.values().filter(|frames| **frames >= 200).count(),
        speakers: speakers.len(),
        echo_hidden: transcript.microphone_turns_hidden(),
        changes,
    }
}

fn seconds(time: StreamTime) -> f64 {
    time.as_secs_f64()
}

/// Labels by (track, speaker), numbered as first seen.
#[derive(Default)]
struct Labels {
    ids: HashMap<(usize, SpeakerId), usize>,
    names: Vec<String>,
}

impl Labels {
    fn id(&mut self, track: usize, name: &str, speaker: SpeakerId) -> usize {
        let next = self.names.len();
        *self.ids.entry((track, speaker)).or_insert_with(|| {
            self.names.push(format!("{name}:{speaker}"));
            next
        })
    }

    fn name(&self, id: usize) -> String {
        self.names.get(id).cloned().unwrap_or_default()
    }
}

/// The words on screen now.
fn shown(
    tracks: &[Track],
    transcript: &TrackedTranscript,
    microphone: Option<usize>,
    system: Option<usize>,
    labels: &mut Labels,
) -> Vec<Shown> {
    let mut words = Vec::new();
    for turn in transcript.turns() {
        let track = if turn.id > SYSTEM_TURNS {
            system
        } else {
            microphone
        };
        let Some(t) = track else { continue };
        let label = turn.speaker.map(|s| labels.id(t, &tracks[t].name, s));
        words.extend(turn.words.iter().map(|w| Shown {
            text: w.word.text.clone(),
            start: w.word.start,
            end: w.word.end,
            label,
        }));
    }
    words
}

/// Updates each frame's and utterance's history with what shows at `at`.
fn see(
    at: StreamTime,
    shown: &[Shown],
    frames: &[crate::reference::Frame],
    history: &mut [FrameHistory],
    reference: &Reference,
    first_seen: &mut [Option<StreamTime>],
) {
    // Every label on a word covering each frame; the last drawn is the
    // frame's. On a call two tracks' words can cover one frame at once.
    let mut now: Vec<Vec<usize>> = vec![Vec::new(); frames.len()];
    for word in shown {
        if let Some(label) = word.label {
            let from = frames.partition_point(|f| f.at < word.start);
            let to = frames.partition_point(|f| f.at < word.end);
            for slot in &mut now[from..to] {
                slot.push(label);
            }
        }
    }
    for (h, labels) in history.iter_mut().zip(now) {
        let Some(&label) = labels.last() else {
            continue;
        };
        match h.first {
            None => {
                h.first = Some((label, at));
                h.stable_at = Some(at);
            }
            Some(_) if h.last != Some(label) => {
                // A jump: the label it showed is on no word over it now.
                // Another track's word joining it (overlapping speech, its
                // words at the edges) changes nothing that was shown.
                if h.last.is_none_or(|last| !labels.contains(&last)) {
                    h.changed = true;
                }
                h.stable_at = Some(at);
            }
            Some(_) => {}
        }
        h.last = Some(label);
    }
    // First words: only utterances not seen yet, against words near them.
    let mut sorted: Vec<&Shown> = shown.iter().collect();
    sorted.sort_by_key(|w| w.start);
    for (utterance, seen) in reference.utterances.iter().zip(first_seen.iter_mut()) {
        if seen.is_some() {
            continue;
        }
        let before_end = sorted.partition_point(|w| w.start < utterance.end);
        let overlaps = sorted[..before_end]
            .iter()
            .rev()
            .take_while(|w| w.start + std::time::Duration::from_secs(30) > utterance.start)
            .any(|w| w.end > utterance.start);
        if overlaps {
            *seen = Some(at);
        }
    }
}

/// Both tracks' levels for the transcript's echo check, heard as far as
/// the replay has come.
struct Heard {
    audio: Option<CallAudio>,
    meter: LevelMeter,
    heard: usize,
}

impl Heard {
    fn new(call: Option<&CallAudio>) -> Self {
        Heard {
            audio: call.cloned(),
            meter: LevelMeter::default(),
            heard: 0,
        }
    }

    /// Gives `transcript` the audio's levels up to `at`, in 10 ms packets
    /// as capture sends them. Returns whether its turns changed.
    fn hear_until(&mut self, at: StreamTime, transcript: &mut TrackedTranscript) -> bool {
        const PACKET: usize = (SAMPLE_RATE / 100) as usize;
        let Some(audio) = &self.audio else {
            return false;
        };
        let target = (at.as_micros() * u64::from(SAMPLE_RATE) / 1_000_000) as usize;
        let target = target.min(audio.microphone.len().max(audio.system.len()));
        if self.heard + PACKET > target {
            return false;
        }
        while self.heard + PACKET <= target {
            let range = self.heard..self.heard + PACKET;
            let start =
                StreamTime::from_micros(self.heard as u64 * 1_000_000 / u64::from(SAMPLE_RATE));
            for (kind, samples) in [
                (AudioKind::Microphone, &audio.microphone),
                (AudioKind::System, &audio.system),
            ] {
                let samples = samples.get(range.clone()).unwrap_or(&[]);
                self.meter.hear(&AudioPacket {
                    kind,
                    start,
                    sample_rate: SAMPLE_RATE,
                    samples: Arc::from(samples),
                });
            }
            self.heard += PACKET;
        }
        transcript.hear(&self.meter.take())
    }
}

/// The frame length, for callers that report frames as time.
pub const FRAME_SECONDS: f64 = FRAME_MICROS as f64 / 1_000_000.0;
