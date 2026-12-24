//! Pause detection over 16 kHz audio, so the live stream is cut into windows
//! at natural pauses. Copied from Hex's `src/transcription/pause_segmenter.rs`
//! (anomalyco/hex@e8cbeb9; see `THIRD_PARTY_NOTICES.md`), which cuts meeting
//! audio the same way, without the quiet-frame classification only Hex's
//! dictation uses.
//!
//! Speech is any 20 ms frame at least 12 dB above an adaptive noise floor and
//! never quieter than -55 dBFS. The floor starts at the first frame, falls
//! immediately, and rises slowly, so speech between word gaps cannot drag it
//! up to the speech level.
//!
//! Beyond Hex, [`SpeechRuns`] keeps where those speech frames start and stop
//! on the stream clock, so the recognizer can place words where they were
//! spoken, and [`Utterances`] finds where an utterance ends, for live
//! refinement.

use std::time::Duration;

use attune_core::time::StreamTime;

use crate::SAMPLE_RATE;

const RATE: usize = SAMPLE_RATE as usize;
/// 20 ms of audio.
pub(crate) const FRAME_SAMPLES: usize = RATE / 50;
const SPEECH_MARGIN_DB: f32 = 12.0;
const MINIMUM_SPEECH_DB: f32 = -55.0;
const LOWEST_FLOOR_DB: f32 = -90.0;
/// About 3 dB per second at 50 frames per second.
const FLOOR_RISE_DB_PER_FRAME: f32 = 0.06;
const MINIMUM_PIECE: Duration = Duration::from_secs(3);
const PAUSE: Duration = Duration::from_millis(600);
const LONG_PIECE: Duration = Duration::from_secs(8);
const LONG_PIECE_PAUSE: Duration = Duration::from_millis(300);

/// Classifies consecutive 20 ms frames as speech or not against the adaptive
/// noise floor described above.
#[derive(Default)]
struct SpeechFrames {
    floor_db: Option<f32>,
}

impl SpeechFrames {
    fn is_speech(&mut self, frame: &[f32]) -> bool {
        let (level_db, floor_db) = self.measure(frame);
        level_db > (floor_db + SPEECH_MARGIN_DB).max(MINIMUM_SPEECH_DB)
    }

    /// The frame's DC-removed level and the noise floor after it, in dBFS.
    /// A microphone's DC offset would otherwise count as level and pin every
    /// frame to the floor.
    fn measure(&mut self, frame: &[f32]) -> (f32, f32) {
        let count = frame.len() as f32;
        let mean = frame.iter().sum::<f32>() / count;
        let energy = frame
            .iter()
            .map(|sample| (sample - mean) * (sample - mean))
            .sum::<f32>()
            / count;
        let level_db = if energy.is_finite() {
            10.0 * energy.max(1e-18).log10()
        } else {
            0.0
        };
        let floor_db = match self.floor_db {
            Some(floor_db) if level_db >= floor_db => floor_db + FLOOR_RISE_DB_PER_FRAME,
            _ => level_db.max(LOWEST_FLOOR_DB),
        };
        self.floor_db = Some(floor_db);
        (level_db, floor_db)
    }
}

/// Finds pauses that end a piece of speech: 600 ms of non-speech after at
/// least 3 s, or 300 ms once a piece is 8 s long.
#[derive(Default)]
pub(crate) struct PauseSegmenter {
    speech: SpeechFrames,
    frame: Vec<f32>,
    position: usize,
    piece_start: usize,
    silent_frames: usize,
    heard_speech: bool,
}

impl PauseSegmenter {
    /// Consumes contiguous samples and returns the last cut found within them,
    /// as an absolute sample offset (the middle of the pause) from the first
    /// sample ever pushed.
    pub(crate) fn push(&mut self, mut samples: &[f32]) -> Option<usize> {
        let mut cut = None;
        while !samples.is_empty() {
            let take = samples.len().min(FRAME_SAMPLES - self.frame.len());
            self.frame.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.frame.len() == FRAME_SAMPLES {
                cut = self.complete_frame().or(cut);
                self.frame.clear();
            }
        }
        cut
    }

    fn complete_frame(&mut self) -> Option<usize> {
        self.position += FRAME_SAMPLES;
        if self.speech.is_speech(&self.frame) {
            self.silent_frames = 0;
            self.heard_speech = true;
            return None;
        }
        self.silent_frames += 1;
        let piece = self.position - self.piece_start;
        let pause = if piece >= samples(LONG_PIECE) {
            LONG_PIECE_PAUSE
        } else {
            PAUSE
        };
        if !self.heard_speech
            || piece < samples(MINIMUM_PIECE)
            || self.silent_frames * FRAME_SAMPLES < samples(pause)
        {
            return None;
        }
        let cut = self.position - self.silent_frames * FRAME_SAMPLES / 2;
        self.piece_start = cut;
        self.silent_frames = 0;
        self.heard_speech = false;
        Some(cut)
    }
}

/// Shorter quiet than this between speech frames is a dip inside speech (a
/// stop consonant, the gap between two words), not a pause.
const DIP: Duration = Duration::from_millis(100);

/// One stretch of speech on the stream clock: from its first speech frame's
/// start to its last speech frame's end, with no quiet of [`DIP`] or more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub start: StreamTime,
    pub end: StreamTime,
}

/// Where speech starts and stops, on the stream clock: the frames the pause
/// segmenter counts as speech (the same test, its own floor), joined into
/// [`Run`]s. The recognizer places words by them (`recognizer::place`).
#[derive(Default)]
pub(crate) struct SpeechRuns {
    speech: SpeechFrames,
    frame: Vec<f32>,
    /// The stream time of the frame being filled's first sample.
    frame_start: StreamTime,
    /// Oldest first.
    runs: Vec<Run>,
}

impl SpeechRuns {
    /// Consumes contiguous samples whose first is at `at`.
    pub(crate) fn push(&mut self, mut samples: &[f32], mut at: StreamTime) {
        while !samples.is_empty() {
            if self.frame.is_empty() {
                self.frame_start = at;
            }
            let take = samples.len().min(FRAME_SAMPLES - self.frame.len());
            self.frame.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            at = at.after_samples(take, SAMPLE_RATE);
            if self.frame.len() == FRAME_SAMPLES {
                if self.speech.is_speech(&self.frame) {
                    self.add(self.frame_start, at);
                }
                self.frame.clear();
            }
        }
    }

    fn add(&mut self, start: StreamTime, end: StreamTime) {
        match self.runs.last_mut() {
            Some(run) if start.since(run.end) < DIP => run.end = end,
            _ => self.runs.push(Run { start, end }),
        }
    }

    /// The latest run that starts no later than `time`.
    pub(crate) fn before(&self, time: StreamTime) -> Option<Run> {
        let after = self.runs.partition_point(|run| run.start <= time);
        after.checked_sub(1).map(|index| self.runs[index])
    }

    /// Whether `run` reaches `time`, allowing a dip: the speech has gone on
    /// from its start until then.
    pub(crate) fn lasts_until(run: Run, time: StreamTime) -> bool {
        time.since(run.end) < DIP
    }

    /// Forgets runs that ended before `time`.
    pub(crate) fn forget_before(&mut self, time: StreamTime) {
        let keep = self.runs.partition_point(|run| run.end < time);
        self.runs.drain(..keep);
    }
}

/// Quiet that ends an utterance, how long one may grow without it, the
/// audio kept before its first speech, and the least speech one needs.
const UTTERANCE_PAUSE: Duration = Duration::from_millis(1_650);
const LONGEST_UTTERANCE: Duration = Duration::from_secs(12);
const PRE_ROLL: Duration = Duration::from_millis(450);
const LEAST_SPEECH: Duration = Duration::from_millis(250);

/// A finished utterance's audio and where it starts on the stream clock.
#[derive(Debug, PartialEq)]
pub(crate) struct Utterance {
    pub start: StreamTime,
    pub samples: Vec<f32>,
}

impl Utterance {
    pub(crate) fn end(&self) -> StreamTime {
        self.start.after_samples(self.samples.len(), SAMPLE_RATE)
    }
}

/// Cuts the audio into utterances, by the pause segmenter's speech test
/// (its own floor): one starts [`PRE_ROLL`] before a speech frame and ends
/// after [`UTTERANCE_PAUSE`] without speech, or once it is
/// [`LONGEST_UTTERANCE`] long. Then its last [`PRE_ROLL`] is the next one's
/// pre-roll. One with less than [`LEAST_SPEECH`] of speech is dropped.
#[derive(Default)]
pub(crate) struct Utterances {
    speech: SpeechFrames,
    frame: Vec<f32>,
    /// The stream time of the frame being filled's first sample.
    frame_start: StreamTime,
    /// The audio just before the frame being filled, at most [`PRE_ROLL`].
    pre_roll: Vec<f32>,
    open: Option<Open>,
}

struct Open {
    start: StreamTime,
    samples: Vec<f32>,
    speech: usize,
    quiet: usize,
}

impl Utterances {
    /// Consumes contiguous samples whose first is at `at`, at most one
    /// frame's worth, as the recognizer pushes them. Returns the utterance
    /// they finished.
    pub(crate) fn push(&mut self, mut samples: &[f32], mut at: StreamTime) -> Option<Utterance> {
        let mut finished = None;
        while !samples.is_empty() {
            if self.frame.is_empty() {
                self.frame_start = at;
            }
            let take = samples.len().min(FRAME_SAMPLES - self.frame.len());
            self.frame.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            at = at.after_samples(take, SAMPLE_RATE);
            if self.frame.len() == FRAME_SAMPLES {
                let frame = std::mem::take(&mut self.frame);
                finished = self.complete_frame(&frame).or(finished);
                self.frame = frame;
                self.frame.clear();
            }
        }
        finished
    }

    /// Ends the utterance under way, as at the end of the audio or before
    /// missed audio; what comes next starts afresh.
    pub(crate) fn finish(&mut self) -> Option<Utterance> {
        let finished = self.close();
        self.pre_roll.clear();
        self.frame.clear();
        finished
    }

    fn complete_frame(&mut self, frame: &[f32]) -> Option<Utterance> {
        let speech = self.speech.is_speech(frame);
        let Some(open) = &mut self.open else {
            if speech {
                let mut samples = std::mem::take(&mut self.pre_roll);
                let start = self.frame_start - duration(samples.len());
                samples.extend_from_slice(frame);
                self.open = Some(Open {
                    start,
                    samples,
                    speech: frame.len(),
                    quiet: 0,
                });
            } else {
                self.pre_roll.extend_from_slice(frame);
                let excess = self.pre_roll.len().saturating_sub(samples(PRE_ROLL));
                self.pre_roll.drain(..excess);
            }
            return None;
        };
        open.samples.extend_from_slice(frame);
        if speech {
            open.speech += frame.len();
            open.quiet = 0;
        } else {
            open.quiet += frame.len();
        }
        if open.quiet >= samples(UTTERANCE_PAUSE)
            || open.samples.len() >= samples(LONGEST_UTTERANCE)
        {
            return self.close();
        }
        None
    }

    fn close(&mut self) -> Option<Utterance> {
        let open = self.open.take()?;
        let tail = open.samples.len().saturating_sub(samples(PRE_ROLL));
        self.pre_roll = open.samples[tail..].to_vec();
        (open.speech >= samples(LEAST_SPEECH)).then_some(Utterance {
            start: open.start,
            samples: open.samples,
        })
    }
}

fn duration(samples: usize) -> Duration {
    Duration::from_micros(samples as u64 * 1_000_000 / RATE as u64)
}

const fn samples(duration: Duration) -> usize {
    duration.as_millis() as usize * RATE / 1_000
}

#[cfg(test)]
pub(crate) mod tests {
    //! Hex's tests for the segmenter, unchanged.
    use super::*;

    /// Deterministic noise at a target RMS level in dBFS.
    pub(crate) fn noise(duration_ms: usize, level_db: f32, seed: &mut u32) -> Vec<f32> {
        let amplitude = 10f32.powf(level_db / 20.0) * 3f32.sqrt();
        (0..duration_ms * RATE / 1_000)
            .map(|_| {
                *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                amplitude * ((*seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
            })
            .collect()
    }

    /// Alternating speech and pauses: `(speech_ms, pause_ms)`. Speech is
    /// syllable-like bursts separated by 60 ms dips to the room level.
    pub(crate) fn utterance(parts: &[(usize, usize)], floor_db: f32) -> Vec<f32> {
        let mut seed = 7;
        let mut audio = Vec::new();
        let room = |audio: &mut Vec<f32>, duration_ms: usize, seed: &mut u32| {
            if floor_db.is_finite() {
                audio.extend(noise(duration_ms, floor_db, seed));
            } else {
                audio.resize(audio.len() + duration_ms * RATE / 1_000, 0.0);
            }
        };
        for &(speech, pause) in parts {
            let mut remaining = speech;
            while remaining > 0 {
                let burst = if remaining <= 360 { remaining } else { 240 };
                audio.extend(noise(burst, -20.0, &mut seed));
                remaining -= burst;
                if remaining > 0 {
                    room(&mut audio, 60, &mut seed);
                    remaining -= 60;
                }
            }
            room(&mut audio, pause, &mut seed);
        }
        audio
    }

    fn cuts(audio: &[f32], chunk: usize) -> Vec<usize> {
        let mut segmenter = PauseSegmenter::default();
        audio
            .chunks(chunk)
            .filter_map(|chunk| segmenter.push(chunk))
            .collect()
    }

    fn ms(samples: usize) -> usize {
        samples * 1_000 / RATE
    }

    #[test]
    fn cuts_in_the_middle_of_a_pause_after_a_long_enough_piece() {
        let audio = utterance(&[(4_000, 1_000), (2_000, 0)], -70.0);
        let found = cuts(&audio, 147);
        assert_eq!(found.len(), 1);
        // Speech ends at 4.0 s; the 600 ms pause completes at 4.6 s.
        assert_eq!(ms(found[0]), 4_300);
    }

    #[test]
    fn short_pieces_wait_for_a_later_pause() {
        let audio = utterance(&[(800, 650), (800, 650), (2_000, 800), (500, 0)], -70.0);
        let found = cuts(&audio, 320);
        assert_eq!(found.len(), 1, "{found:?}");
        // The first two pauses close pieces under three seconds.
        assert_eq!(ms(found[0]), 5_200);
    }

    #[test]
    fn short_pauses_split_only_long_pieces() {
        let audio = utterance(&[(5_000, 400), (4_000, 400), (1_000, 0)], -70.0);
        let found = cuts(&audio, 480);
        assert_eq!(found.len(), 1, "{found:?}");
        // 400 ms is too short at 5.4 s but enough after 8 s.
        assert_eq!(ms(found[0]), 9_550);
    }

    #[test]
    fn noise_floor_adapts_to_room_noise() {
        let audio = utterance(&[(4_000, 1_000), (4_000, 1_000), (500, 0)], -40.0);
        assert_eq!(cuts(&audio, 320).len(), 2);

        // A noisy room with no speech never cuts.
        let mut seed = 3;
        assert!(cuts(&noise(20_000, -40.0, &mut seed), 320).is_empty());
    }

    #[test]
    fn digital_silence_counts_as_a_pause_and_speech_still_registers_after_it() {
        let audio = utterance(
            &[(4_000, 1_000), (4_000, 2_000), (4_000, 1_000), (500, 0)],
            f32::NEG_INFINITY,
        );
        let found = cuts(&audio, 512);
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(ms(found[0]), 4_300);
        assert_eq!(ms(found[1]), 9_300);
    }

    /// The utterances in `audio` pushed a frame at a time from `start`,
    /// then finished: (start ms, end ms) each.
    fn utterances(audio: &[f32], start: StreamTime) -> Vec<(u64, u64)> {
        let mut utterances = Utterances::default();
        let mut at = start;
        let mut found = Vec::new();
        for frame in audio.chunks(FRAME_SAMPLES) {
            found.extend(utterances.push(frame, at));
            at = at.after_samples(frame.len(), SAMPLE_RATE);
        }
        found.extend(utterances.finish());
        let millis = |time: StreamTime| time.as_micros() / 1_000;
        found
            .iter()
            .map(|u| (millis(u.start), millis(u.end())))
            .collect()
    }

    #[test]
    fn utterances_end_after_1650_ms_of_quiet_with_450_ms_before_their_speech() {
        // Room noise, two sentences 1 s apart, a 2 s pause, one more.
        let audio = utterance(
            &[(0, 1_000), (3_000, 1_000), (2_000, 2_000), (1_000, 500)],
            -70.0,
        );
        let start = StreamTime::from_millis(10_000);
        assert_eq!(
            utterances(&audio, start),
            [
                // A 1 s pause does not end one; 1.65 s into the 2 s one does
                // (on 20 ms frames, 1.66 s).
                (10_550, 18_660),
                // The next takes the last 450 ms of the quiet before it;
                // the end of the audio finishes it.
                (18_550, 20_500)
            ]
        );
    }

    #[test]
    fn utterances_end_at_twelve_seconds_without_a_pause() {
        // 300 ms of room, then 30 s of speech without a pause.
        let audio = utterance(&[(0, 300), (30_000, 0)], -70.0);
        assert_eq!(
            utterances(&audio, StreamTime::ZERO),
            [(0, 12_000), (11_550, 23_560), (23_110, 30_300)],
            "each starts with the last 450 ms of the one before"
        );
    }

    #[test]
    fn utterances_need_a_quarter_second_of_speech() {
        // A 120 ms click in a quiet room, then 2 s of quiet.
        let mut audio = utterance(&[(0, 1_000)], -70.0);
        let mut seed = 9;
        audio.extend(noise(120, -20.0, &mut seed));
        audio.extend(utterance(&[(0, 2_000)], -70.0));
        assert_eq!(utterances(&audio, StreamTime::ZERO), []);
    }

    #[test]
    fn leading_silence_alone_never_cuts() {
        let mut audio = vec![0.0; RATE * 5];
        audio.extend(utterance(&[(2_000, 0)], -70.0));
        assert!(cuts(&audio, 320).is_empty());
    }
}
