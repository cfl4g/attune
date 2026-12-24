//! Echo suppression for a call recorded as two tracks, copied from Hex
//! (anomalyco/hex@e8cbeb9, MIT; see `THIRD_PARTY_NOTICES.md`): the signal test
//! of `src/meeting/echo.rs` and `suppress_echo` of `src/meeting/transcript.rs`,
//! with Hex's constants.
//! Capture's two tracks feed it ([`EchoEnvelope::hear`] takes each packet);
//! the session hides what it judges echo once it transcribes each track on
//! its own, and the quality check (`attune-quality`) judges with it today.
//!
//! When a call plays through the speakers, the microphone hears the remote
//! voices tens of milliseconds after the system audio carries them. Per-20 ms
//! frame energies of both tracks on one timeline let a stretch of the
//! microphone be classified as bleed (explained by delayed, attenuated system
//! audio) or as local speech, which survives double-talk because it is
//! louder than the predicted bleed. A microphone utterance is echo when the
//! signal says bleed, or, when the signal cannot tell, when its words repeat
//! the remote words around it.
//!
//! Hex judges entries of its chunked transcript; here a caller judges the
//! ledger's microphone turns. Where Hex anchors each track at its first
//! packet's capture time, here both tracks are on the meeting's stream time,
//! where capture has already lined them up. A track is an [`AudioKind`]:
//! `Microphone` or `System`; a `Mixed` stream holds both and cannot be
//! judged, so it is ignored.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::engine::{AudioKind, AudioPacket};

const FRAME_MS: u64 = 20;
const SILENT_DB: f32 = -100.0;
/// A source whose next packet starts further than this from where the last
/// one ended is re-anchored instead of appended.
const DISCONTINUITY_MS: u64 = 40;
/// Lag search, in frames, of the microphone behind the system track. The
/// acoustic path adds tens of milliseconds; the margins absorb the arrival
/// latency of each source's first packet, which anchors its timeline.
const LAG_MIN_FRAMES: i64 = -15;
const LAG_MAX_FRAMES: i64 = 30;
/// Bleed gain and the noise floor are estimated over this much audio on
/// each side of a segment.
const CONTEXT_MS: u64 = 5_000;
/// Whether and how late the microphone hears the call is estimated over
/// this much audio on each side; it changes only with the user's setup.
const COUPLING_CONTEXT_MS: u64 = 60_000;
/// Segments whose centres share a block of this many frames share one
/// coupling estimate, computed once the audio around it is complete.
const COUPLING_BLOCK_FRAMES: i64 = 500;
/// Remote speech in the system track; digital silence is far below this.
pub const SYSTEM_ACTIVE_DB: f32 = -55.0;
/// The level frames' length.
pub const FRAME: std::time::Duration = std::time::Duration::from_millis(FRAME_MS);
const MIN_SYSTEM_FRAMES: usize = 25;
/// Frames this far above the microphone noise floor carry sound.
const ACTIVE_ABOVE_FLOOR_DB: f32 = 6.0;
const GAIN_PERCENTILE: f32 = 0.35;
/// Frames this far above the predicted bleed are local speech.
const LOCAL_MARGIN_DB: f32 = 9.0;
/// Reverberation keeps bleed audible after the system frame that caused it,
/// decaying across subsequent frames.
const REVERB_FRAMES: i64 = 8;
const REVERB_DECAY_DB: f32 = 1.5;
/// Below this envelope correlation the microphone does not hear the call.
const MIN_CORRELATION: f32 = 0.2;
const MIN_ACTIVE_FRAMES: usize = 10;
const MIN_GAIN_FRAMES: usize = 10;
/// A segment is bleed when at most this share of its sound is local.
const BLEED_MAX_LOCAL: f32 = 0.2;
/// A segment is local speech when at least this share of its sound is local.
const LOCAL_MIN_LOCAL: f32 = 0.5;
/// Half a second of local frames within one second is someone speaking in
/// the room, even inside a segment that is mostly bleed; keyboard clicks
/// and other incidental sounds stay far below it.
const BURST_WINDOW_FRAMES: usize = 50;
const BURST_MIN_FRAMES: usize = 25;

/// How much of a microphone segment delayed system audio does not explain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Locality {
    /// Share of the segment's sound frames that are local.
    pub share: f32,
    /// Most local frames within any one-second window.
    pub burst: usize,
}

/// What the signal says about one microphone segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    /// Delayed system audio explains the microphone sound.
    Bleed,
    /// The microphone carries sound the system audio does not explain.
    Local,
}

#[derive(Debug, Default)]
struct Track {
    /// dB per frame; frame `i` starts at `i * FRAME_MS` on the timeline.
    frames: Vec<f32>,
    anchor_ms: u64,
    rate: u32,
    samples_since_anchor: u64,
    sum: f64,
    count: usize,
}

impl Track {
    fn expected_ms(&self) -> u64 {
        self.anchor_ms + self.samples_since_anchor * 1_000 / u64::from(self.rate.max(1))
    }

    fn push(&mut self, start_ms: u64, samples: &[f32], rate: u32) {
        if rate == 0 || samples.is_empty() {
            return;
        }
        if self.rate != rate || self.expected_ms().abs_diff(start_ms) > DISCONTINUITY_MS {
            self.anchor_ms = start_ms;
            self.rate = rate;
            self.samples_since_anchor = 0;
            self.sum = 0.0;
            self.count = 0;
        }
        let frame_len = (rate as usize * FRAME_MS as usize / 1_000).max(1);
        for &sample in samples {
            self.sum += f64::from(sample) * f64::from(sample);
            self.count += 1;
            self.samples_since_anchor += 1;
            if self.count == frame_len {
                let frame_start_ms = self.anchor_ms
                    + (self.samples_since_anchor - frame_len as u64) * 1_000 / u64::from(rate);
                let index = (frame_start_ms / FRAME_MS) as usize;
                if self.frames.len() <= index {
                    self.frames.resize(index + 1, SILENT_DB);
                }
                self.frames[index] = (10.0 * (self.sum / frame_len as f64 + 1e-10).log10()) as f32;
                self.sum = 0.0;
                self.count = 0;
            }
        }
    }

    fn at(&self, frame: i64) -> f32 {
        usize::try_from(frame)
            .ok()
            .and_then(|frame| self.frames.get(frame))
            .copied()
            .unwrap_or(SILENT_DB)
    }
}

/// New 20 ms frame levels of both tracks: what the speaker worker, which
/// hears both, sends the session for [`EchoEnvelope::add`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Levels {
    /// Per track (system, microphone): the index of the first new frame
    /// and the frames' levels in dB.
    tracks: [(usize, Vec<f32>); 2],
}

impl Levels {
    pub fn is_empty(&self) -> bool {
        self.tracks.iter().all(|(_, frames)| frames.is_empty())
    }
}

/// Turns packets into [`Levels`]: the speaker worker's half of the
/// envelope, so the session gets a few numbers instead of the audio.
#[derive(Debug, Default)]
pub struct LevelMeter {
    tracks: [Track; 2],
    sent: [usize; 2],
}

impl LevelMeter {
    pub fn hear(&mut self, packet: &AudioPacket) {
        if let Some(index) = index(packet.kind) {
            let start_ms = packet.start.as_micros() / 1_000;
            self.tracks[index].push(start_ms, &packet.samples, packet.sample_rate);
        }
    }

    /// The frames completed since the last call.
    pub fn take(&mut self) -> Levels {
        let mut levels = Levels::default();
        for (index, track) in self.tracks.iter().enumerate() {
            let from = self.sent[index].min(track.frames.len());
            levels.tracks[index] = (from, track.frames[from..].to_vec());
            self.sent[index] = track.frames.len();
        }
        levels
    }
}

/// Frame energies of both meeting tracks on one millisecond timeline.
#[derive(Debug, Default)]
pub struct EchoEnvelope {
    tracks: [Track; 2],
    /// Envelope correlation and lag per coupling block.
    couplings: RefCell<HashMap<i64, Option<(f32, i64)>>>,
}

impl EchoEnvelope {
    /// Appends a packet of either track at its place on the stream.
    pub fn hear(&mut self, packet: &AudioPacket) {
        let start_ms = packet.start.as_micros() / 1_000;
        self.push(packet.kind, start_ms, &packet.samples, packet.sample_rate);
    }

    /// Appends audio of `track` that starts at `start_ms` on the timeline.
    pub fn push(&mut self, track: AudioKind, start_ms: u64, samples: &[f32], rate: u32) {
        if let Some(index) = index(track) {
            self.tracks[index].push(start_ms, samples, rate);
        }
    }

    /// Adds frames a [`LevelMeter`] measured.
    pub fn add(&mut self, levels: &Levels) {
        for (track, (from, frames)) in self.tracks.iter_mut().zip(&levels.tracks) {
            let end = from + frames.len();
            if track.frames.len() < end {
                track.frames.resize(end, SILENT_DB);
            }
            track.frames[*from..end].copy_from_slice(frames);
        }
    }

    /// Where the frames heard of `track` end, in milliseconds.
    pub fn heard_ms(&self, track: AudioKind) -> u64 {
        index(track).map_or(0, |index| self.tracks[index].frames.len() as u64 * FRAME_MS)
    }

    /// Whether the system audio carries remote speech anywhere between
    /// `start_ms` and `end_ms`: the call is talking.
    pub fn system_active(&self, start_ms: u64, end_ms: u64) -> bool {
        let [system, _] = &self.tracks;
        (start_ms / FRAME_MS..end_ms.div_ceil(FRAME_MS))
            .any(|frame| system.at(frame as i64) > SYSTEM_ACTIVE_DB)
    }

    /// Forgets one track, before rebuilding it from its recording.
    pub fn clear(&mut self, track: AudioKind) {
        if let Some(index) = index(track) {
            self.tracks[index] = Track::default();
            self.couplings.get_mut().clear();
        }
    }

    /// The best envelope correlation and lag, in frames, of the microphone
    /// behind the system track around the frames `first..last`.
    fn coupling(&self, first: i64, last: i64) -> Option<(f32, i64)> {
        let block = (first + last) / 2 / COUPLING_BLOCK_FRAMES;
        if let Some(coupling) = self.couplings.borrow().get(&block) {
            return *coupling;
        }
        let [system, microphone] = &self.tracks;
        let center = block * COUPLING_BLOCK_FRAMES + COUPLING_BLOCK_FRAMES / 2;
        let reach = (COUPLING_CONTEXT_MS / FRAME_MS) as i64;
        let end = center + reach;
        let recorded = microphone.frames.len().min(system.frames.len()) as i64;
        let mut best: Option<(f32, i64)> = None;
        for lag in LAG_MIN_FRAMES..=LAG_MAX_FRAMES {
            let pairs = ((center - reach).max(0)..end.min(microphone.frames.len() as i64))
                .map(|frame| (microphone.at(frame), system.at(frame - lag)))
                .filter(|(_, system)| *system > SYSTEM_ACTIVE_DB)
                .collect::<Vec<_>>();
            if pairs.len() < MIN_SYSTEM_FRAMES {
                continue;
            }
            let correlation = pearson(&pairs);
            if best.is_none_or(|(best, _)| correlation > best) {
                best = Some((correlation, lag));
            }
        }
        // Audio still arriving can change the estimate.
        if end + LAG_MAX_FRAMES <= recorded {
            self.couplings.borrow_mut().insert(block, best);
        }
        best
    }

    /// Classifies the microphone between `start_ms` and `end_ms`, or `None`
    /// when there is too little sound or remote audio to tell.
    pub fn assess(&self, start_ms: u64, end_ms: u64) -> Option<Signal> {
        let Locality { share, burst } = self.locality(start_ms, end_ms)?;
        if share >= LOCAL_MIN_LOCAL {
            Some(Signal::Local)
        } else if share <= BLEED_MAX_LOCAL && burst < BURST_MIN_FRAMES {
            Some(Signal::Bleed)
        } else {
            None
        }
    }

    /// How much of the segment's sound delayed system audio does not
    /// explain, or `None` when the segment is nearly silent.
    pub fn locality(&self, start_ms: u64, end_ms: u64) -> Option<Locality> {
        let [system, microphone] = &self.tracks;
        let first = (start_ms / FRAME_MS) as i64;
        let last = ((end_ms / FRAME_MS) as i64).max(first + 1);
        let around = |margin_ms: u64| {
            let start = (start_ms.saturating_sub(margin_ms) / FRAME_MS) as i64;
            let end = (((end_ms + margin_ms) / FRAME_MS) as i64)
                .min(microphone.frames.len() as i64)
                .max(last);
            start..end
        };
        let context = around(CONTEXT_MS);
        let best = self.coupling(first, last);

        let mut floor = context
            .clone()
            .map(|frame| microphone.at(frame))
            .collect::<Vec<_>>();
        let floor = percentile(&mut floor, 0.1)?;
        let active = (first..last)
            .filter(|&frame| microphone.at(frame) >= floor + ACTIVE_ABOVE_FLOOR_DB)
            .collect::<Vec<_>>();
        // Without remote audio nearby, or when the microphone does not hear
        // it, nothing can explain the sound.
        let Some((_, lag)) = best.filter(|(correlation, _)| *correlation >= MIN_CORRELATION) else {
            return (active.len() >= MIN_ACTIVE_FRAMES).then_some(Locality {
                share: 1.0,
                burst: active.len().min(BURST_WINDOW_FRAMES),
            });
        };

        let remote_at = |frame: i64| {
            let source = frame - lag;
            (0..=REVERB_FRAMES)
                .map(|reverb| system.at(source - reverb) - reverb as f32 * REVERB_DECAY_DB)
                .chain(std::iter::once(system.at(source + 1) - REVERB_DECAY_DB))
                .fold(SILENT_DB, f32::max)
        };
        let span_gain = |span: std::ops::Range<i64>, min_frames: usize| {
            let mut loud = span
                .clone()
                .map(|frame| system.at(frame - lag))
                .filter(|level| *level > SYSTEM_ACTIVE_DB)
                .collect::<Vec<_>>();
            if loud.len() < min_frames {
                return None;
            }
            let loud_threshold = percentile(&mut loud, 0.5)?;
            let mut differences = span
                .filter(|&frame| system.at(frame - lag) >= loud_threshold)
                .map(|frame| microphone.at(frame) - remote_at(frame))
                .collect::<Vec<_>>();
            // A low percentile, so the user's own speech over loud remote frames
            // does not inflate the bleed estimate.
            percentile(&mut differences, GAIN_PERCENTILE)
        };
        // Estimating before and after the segment keeps a speaker mute or
        // volume change on one side from dragging down the bleed reference.
        let gain = [
            span_gain(context.start..first, MIN_GAIN_FRAMES),
            span_gain(last..context.end, MIN_GAIN_FRAMES),
        ]
        .into_iter()
        .flatten()
        .reduce(f32::max)
        .or_else(|| span_gain(context, 1))?;

        let local = active
            .iter()
            .copied()
            .filter(|&frame| {
                microphone.at(frame) > (gain + remote_at(frame)).max(floor) + LOCAL_MARGIN_DB
            })
            .collect::<Vec<_>>();
        if active.len() < MIN_ACTIVE_FRAMES {
            let remote_frames = (first..last)
                .filter(|&frame| remote_at(frame) > SYSTEM_ACTIVE_DB)
                .count();
            if local.is_empty() && remote_frames * 2 >= (last - first) as usize {
                return Some(Locality {
                    share: 0.0,
                    burst: 0,
                });
            }
            return None;
        }
        let window = BURST_WINDOW_FRAMES as i64;
        let mut burst = 0;
        let mut from = 0;
        for (to, frame) in local.iter().enumerate() {
            while local[from] <= frame - window {
                from += 1;
            }
            burst = burst.max(to + 1 - from);
        }
        Some(Locality {
            share: local.len() as f32 / active.len() as f32,
            burst,
        })
    }
}

fn index(track: AudioKind) -> Option<usize> {
    match track {
        AudioKind::System => Some(0),
        AudioKind::Microphone => Some(1),
        AudioKind::Mixed => None,
    }
}

fn pearson(pairs: &[(f32, f32)]) -> f32 {
    let count = pairs.len() as f32;
    let (mean_x, mean_y) = pairs
        .iter()
        .fold((0.0, 0.0), |(x, y), (a, b)| (x + a / count, y + b / count));
    let (mut covariance, mut variance_x, mut variance_y) = (0.0, 0.0, 0.0);
    for (x, y) in pairs {
        covariance += (x - mean_x) * (y - mean_y);
        variance_x += (x - mean_x) * (x - mean_x);
        variance_y += (y - mean_y) * (y - mean_y);
    }
    let denominator = (variance_x * variance_y).sqrt();
    if denominator <= f32::EPSILON {
        0.0
    } else {
        covariance / denominator
    }
}

fn percentile(values: &mut [f32], fraction: f32) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    let position = ((values.len() - 1) as f32 * fraction).round() as usize;
    Some(values[position])
}

const ECHO_WINDOW_MS: u64 = 1_500;
const UTTERANCE_GAP_MS: u64 = 700;
const SENTENCE_WORDS: usize = 3;
const ECHO_SIMILARITY: f32 = 0.6;

/// A stretch of one track's transcript: Hex's `TranscriptEntry`, with only
/// what echo suppression reads.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptEntry {
    /// `Microphone` or `System`; other entries are neither judged nor
    /// compared.
    pub source: AudioKind,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// Drops microphone utterances that echo remote speech, which happens when
/// the call plays through speakers. An utterance is echo when the signal
/// says delayed system audio explains it, or when its words repeat
/// overlapping remote speech unless the signal shows local speech
/// (double-talk). `signal` classifies a microphone time span. Returns the
/// dropped count.
pub fn suppress_echo(
    entries: Vec<TranscriptEntry>,
    signal: impl Fn(u64, u64) -> Option<Signal>,
) -> (Vec<TranscriptEntry>, u64) {
    let system = entries
        .iter()
        .filter(|entry| entry.source == AudioKind::System)
        .collect::<Vec<_>>();
    let mut microphone = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.source == AudioKind::Microphone)
        .collect::<Vec<_>>();
    microphone.sort_by_key(|(_, entry)| entry.start_ms);
    let mut utterances: Vec<Vec<(usize, &TranscriptEntry)>> = Vec::new();
    for (index, entry) in microphone {
        match utterances.last_mut() {
            Some(utterance)
                if entry
                    .start_ms
                    .saturating_sub(utterance.last().map_or(0, |(_, last)| last.end_ms))
                    <= UTTERANCE_GAP_MS =>
            {
                utterance.push((index, entry));
            }
            _ => utterances.push(vec![(index, entry)]),
        }
    }
    let is_echo = |spoken: &[String], start_ms: u64, end_ms: u64, judge_words: bool| match signal(
        start_ms, end_ms,
    ) {
        Some(Signal::Bleed) => true,
        Some(Signal::Local) => false,
        None => judge_words && echo_score(spoken, start_ms, end_ms, &system) >= ECHO_SIMILARITY,
    };
    let mut dropped = vec![false; entries.len()];
    let mut dropped_utterances = 0;
    for utterance in utterances {
        let spoken = utterance
            .iter()
            .flat_map(|(_, entry)| tokens(&entry.text))
            .collect::<Vec<_>>();
        let end = utterance
            .iter()
            .map(|(_, entry)| entry.end_ms)
            .max()
            .unwrap_or_default();
        if is_echo(&spoken, utterance[0].1.start_ms, end, true) {
            dropped_utterances += 1;
            // Bleed can run straight into the user's own sentence; a sentence
            // the signal shows is local survives its echoing neighbours.
            for (index, entry) in utterance {
                dropped[index] = tokens(&entry.text).len() < SENTENCE_WORDS
                    || signal(entry.start_ms, entry.end_ms) != Some(Signal::Local);
            }
            continue;
        }
        if utterance.len() == 1 {
            continue;
        }
        for (index, entry) in utterance {
            let spoken = tokens(&entry.text);
            if is_echo(
                &spoken,
                entry.start_ms,
                entry.end_ms,
                spoken.len() >= SENTENCE_WORDS,
            ) {
                dropped_utterances += 1;
                dropped[index] = true;
            }
        }
    }
    let kept = entries
        .into_iter()
        .zip(dropped)
        .filter_map(|(entry, dropped)| (!dropped).then_some(entry))
        .collect();
    (kept, dropped_utterances)
}

/// The share of `spoken` that remote speech within the echo window contains.
fn echo_score(spoken: &[String], start_ms: u64, end_ms: u64, remote: &[&TranscriptEntry]) -> f32 {
    let start = start_ms.saturating_sub(ECHO_WINDOW_MS);
    let end = end_ms + ECHO_WINDOW_MS;
    let remote = remote
        .iter()
        .filter(|entry| entry.start_ms < end && start < entry.end_ms)
        .flat_map(|entry| tokens(&entry.text))
        .collect::<Vec<_>>();
    if remote.is_empty() || spoken.is_empty() {
        return 0.0;
    }
    let matched = spoken
        .iter()
        .filter(|token| remote.iter().any(|remote| tokens_match(token, remote)))
        .count();
    matched as f32 / spoken.len() as f32
}

fn tokens(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn tokens_match(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let left = left.chars().collect::<Vec<_>>();
    let right = right.chars().collect::<Vec<_>>();
    if left.len() < 3 || right.len() < 3 {
        return false;
    }
    let distance = edit_distance(&left, &right);
    1.0 - distance as f32 / left.len().max(right.len()) as f32 >= ECHO_SIMILARITY
}

fn edit_distance(left: &[char], right: &[char]) -> usize {
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    let mut current = vec![0; right.len() + 1];
    for (row, left_char) in left.iter().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != right_char);
            current[column + 1] = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}
