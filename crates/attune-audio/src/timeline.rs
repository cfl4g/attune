//! Lines the inputs up on one timeline and cuts it into 10 ms windows, one
//! packet per track.
//!
//! A call is two tracks, as Hex records one (`src/meeting/capture.rs`,
//! anomalyco/hex@e8cbeb9): the microphone and the system audio, each its own
//! [`AudioKind`]. Every window holds one packet per track, all with the same
//! start and length, the microphone's first, so a consumer can line them up
//! sample for sample. Each input's buffers are placed by the time they were
//! captured, so two devices that deliver at different moments still line up;
//! a stretch an input did not cover is silence in its track, so both tracks
//! keep pace with the meeting while a device is being reopened. Windows are
//! let out only once they are a quarter second old, so a late buffer from
//! either input still lands in its window.
//!
//! A window also waits, up to [`LIVE_WAIT`], for every input
//! that is live (open and delivering) to have delivered it. A supervisor
//! thread that falls behind on a busy computer, or one finding the device it
//! is moving to, still has the audio queued in its device; without the wait
//! its windows would go out as silence and that audio would be lost. An input
//! that failed is not live, so its gap is silence at once.
//!
//! [`mix`] sums a window's tracks into one packet, for a consumer that
//! takes a single stream.
//!
//! Windows are 10 ms, the period the fake source, the fixture and the
//! worker queues
//! (`session::WORKER_QUEUE`) are sized for.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use attune_core::engine::{AudioKind, AudioPacket};
use attune_core::time::StreamTime;

use crate::SAMPLE_RATE;

/// Samples per packet: 40 ms (640 samples at 16 kHz).
pub(crate) const WINDOW: usize = (SAMPLE_RATE / 25) as usize;
/// How old a window must be before it is let out.
pub(crate) const HOLDBACK: Duration = Duration::from_millis(250);
/// A buffer that starts within this many samples (50 ms) of where its input's
/// last buffer ended continues it exactly, so delivery jitter never opens a
/// gap or an overlap inside one input.
const JITTER: i64 = 800;
const HOLDBACK_SAMPLES: i64 = HOLDBACK.as_millis() as i64 * SAMPLE_RATE as i64 / 1_000;
/// The longest a window waits for a live input that has not delivered it
/// yet. Within the worker queues (2.56 s of packets) with room to spare.
pub(crate) const LIVE_WAIT: Duration = Duration::from_secs(1);
const LIVE_WAIT_SAMPLES: i64 = LIVE_WAIT.as_millis() as i64 * SAMPLE_RATE as i64 / 1_000;

struct Chunk {
    start: i64,
    samples: Vec<f32>,
}

impl Chunk {
    fn end(&self) -> i64 {
        self.start + self.samples.len() as i64
    }
}

struct Track {
    kind: AudioKind,
    chunks: VecDeque<Chunk>,
    end: Option<i64>,
    /// Open and delivering, so its windows wait for it (see [`LIVE_WAIT`]).
    live: bool,
}

/// The timeline: positions are samples at 16 kHz since `epoch`, the moment
/// this run of capture began; `base` is the stream time of that moment.
pub(crate) struct Timeline {
    epoch: Instant,
    base: StreamTime,
    /// One per kind, in packet order.
    tracks: Vec<Track>,
    /// The first sample not yet let out.
    cursor: i64,
    /// The end of the latest buffer from any input.
    last_input_end: i64,
}

impl Timeline {
    /// A timeline of the tracks `kinds` (in the order their packets go out)
    /// whose sample 0 is `epoch` and sits at `base` in the stream.
    pub(crate) fn new(epoch: Instant, base: StreamTime, kinds: &[AudioKind]) -> Self {
        Timeline {
            epoch,
            base,
            tracks: kinds
                .iter()
                .map(|&kind| Track {
                    kind,
                    chunks: VecDeque::new(),
                    end: None,
                    live: false,
                })
                .collect(),
            cursor: 0,
            last_input_end: 0,
        }
    }

    /// Adds one input's 16 kHz buffer whose last sample was captured at
    /// `ended_at`. Returns how many of its samples are lost: their window had
    /// already gone out, or the timeline has no track of `kind`.
    pub(crate) fn ingest(&mut self, kind: AudioKind, samples: Vec<f32>, ended_at: Instant) -> u64 {
        if samples.is_empty() {
            return 0;
        }
        let estimated = self.offset(ended_at) - samples.len() as i64;
        let Some(track) = self.tracks.iter_mut().find(|track| track.kind == kind) else {
            return samples.len() as u64;
        };
        let start = match track.end {
            Some(end) if (estimated - end).abs() <= JITTER => end,
            _ => estimated,
        };
        let chunk = Chunk { start, samples };
        let late = (self.cursor.min(chunk.end()) - start.max(0)).max(0) as u64;
        track.end = Some(chunk.end());
        self.last_input_end = self.last_input_end.max(chunk.end());
        track.chunks.push_back(chunk);
        late
    }

    /// Whether `kind` is open and delivering, so windows wait for it. Its
    /// supervisor says so when it opens the device and when the device fails.
    pub(crate) fn set_live(&mut self, kind: AudioKind, live: bool) {
        if let Some(track) = self.tracks.iter_mut().find(|track| track.kind == kind) {
            track.live = live;
        }
    }

    /// The windows at least [`HOLDBACK`] old at `now` that every live input
    /// has delivered, or that have waited [`LIVE_WAIT`] for it: one packet
    /// per track each.
    pub(crate) fn drain(&mut self, now: Instant) -> Vec<Vec<AudioPacket>> {
        let now = self.offset(now);
        let waited = now - LIVE_WAIT_SAMPLES;
        let limit = self
            .tracks
            .iter()
            .filter(|track| track.live)
            .map(|track| track.end.unwrap_or(0).max(waited))
            .fold(now - HOLDBACK_SAMPLES, i64::min);
        let mut windows = Vec::new();
        while self.cursor + WINDOW as i64 <= limit {
            windows.push(self.next_window());
        }
        windows
    }

    /// Everything the inputs delivered, without waiting: capture stopped. The
    /// last window is padded with silence to a whole 10 ms.
    pub(crate) fn finish(&mut self) -> Vec<Vec<AudioPacket>> {
        let mut windows = Vec::new();
        while self.cursor < self.last_input_end {
            windows.push(self.next_window());
        }
        windows
    }

    /// Where the next window starts in the stream.
    pub(crate) fn position(&self) -> StreamTime {
        self.base.after_samples(self.cursor as usize, SAMPLE_RATE)
    }

    fn next_window(&mut self) -> Vec<AudioPacket> {
        let start = self.cursor;
        let end = start + WINDOW as i64;
        let at = self.position();
        let packets = self
            .tracks
            .iter_mut()
            .map(|track| {
                let mut window = vec![0.0_f32; WINDOW];
                for chunk in &track.chunks {
                    let (first, last) = (start.max(chunk.start), end.min(chunk.end()));
                    for at in first..last {
                        window[(at - start) as usize] += chunk.samples[(at - chunk.start) as usize];
                    }
                }
                track.chunks.retain(|chunk| chunk.end() > end);
                AudioPacket {
                    kind: track.kind,
                    start: at,
                    sample_rate: SAMPLE_RATE,
                    samples: Arc::from(window),
                }
            })
            .collect();
        self.cursor = end;
        packets
    }

    /// Samples from the epoch to `at`, negative before it.
    fn offset(&self, at: Instant) -> i64 {
        let samples =
            |gap: Duration| (gap.as_micros() as i64 * i64::from(SAMPLE_RATE) + 500_000) / 1_000_000;
        match at.checked_duration_since(self.epoch) {
            Some(after) => samples(after),
            None => -samples(self.epoch - at),
        }
    }
}

/// One window's tracks summed into one packet, clamped to full scale.
/// Several tracks make an
/// [`AudioKind::Mixed`] packet; one track is passed on as it is.
pub(crate) fn mix(mut window: Vec<AudioPacket>) -> Option<AudioPacket> {
    if window.len() <= 1 {
        return window.pop();
    }
    let first = &window[0];
    let mut samples = vec![0.0_f32; first.samples.len()];
    for packet in &window {
        for (sum, sample) in samples.iter_mut().zip(packet.samples.iter()) {
            *sum += sample;
        }
    }
    for sample in &mut samples {
        *sample = sample.clamp(-1.0, 1.0);
    }
    Some(AudioPacket {
        kind: AudioKind::Mixed,
        start: first.start,
        sample_rate: first.sample_rate,
        samples: Arc::from(samples),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::clock::{Clock, ManualClock};

    const CALL: [AudioKind; 2] = [AudioKind::Microphone, AudioKind::System];

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// `millis` of 16 kHz audio at one level.
    fn level(value: f32, millis: usize) -> Vec<f32> {
        vec![value; millis * 16]
    }

    /// One track's samples across `windows`.
    fn track(windows: &[Vec<AudioPacket>], index: usize) -> Vec<f32> {
        windows
            .iter()
            .flat_map(|window| window[index].samples.iter().copied())
            .collect()
    }

    #[test]
    fn timeline_lines_up_two_inputs_by_capture_time_one_packet_per_track() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::ZERO, &CALL);
        // The system audio's buffer arrives first, though it was captured later.
        timeline.ingest(AudioKind::System, level(0.25, 20), epoch + ms(40));
        timeline.ingest(AudioKind::Microphone, level(0.5, 30), epoch + ms(30));
        let windows = timeline.drain(epoch + ms(40) + HOLDBACK);
        assert_eq!(windows.len(), 1);
        for (index, window) in windows.iter().enumerate() {
            let kinds: Vec<_> = window.iter().map(|p| p.kind).collect();
            assert_eq!(kinds, CALL, "microphone first, then system");
            let start = StreamTime::from_millis(index as u64 * 40);
            assert!(
                window.iter().all(|p| p.start == start
                    && p.samples.len() == WINDOW
                    && p.sample_rate == 16_000)
            );
        }
        // 0-30 ms microphone; 20-40 ms system; each in its own track.
        let microphone = track(&windows, 0);
        let system = track(&windows, 1);
        assert_eq!(microphone, [level(0.5, 30), level(0.0, 10)].concat());
        assert_eq!(system, [level(0.0, 20), level(0.25, 20)].concat());
    }

    #[test]
    fn mix_sums_a_windows_tracks_and_clamps() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::ZERO, &CALL);
        timeline.ingest(AudioKind::Microphone, level(0.75, 80), epoch + ms(80));
        timeline.ingest(AudioKind::System, level(0.25, 40), epoch + ms(40));
        timeline.ingest(AudioKind::System, level(0.75, 40), epoch + ms(80));
        let mixed: Vec<_> = timeline.finish().into_iter().filter_map(mix).collect();
        assert_eq!(mixed.len(), 2);
        assert!(mixed.iter().all(|p| p.kind == AudioKind::Mixed));
        assert_eq!(mixed[0].samples[..], level(1.0, 40)[..]);
        assert_eq!(
            mixed[1].samples[..],
            level(1.0, 40)[..],
            "1.5 clamps to 1.0"
        );
        assert_eq!(mixed[1].start, StreamTime::from_millis(40));

        let mut alone = Timeline::new(epoch, StreamTime::ZERO, &[AudioKind::Microphone]);
        alone.ingest(AudioKind::Microphone, level(0.5, 40), epoch + ms(40));
        let packet = alone.finish().into_iter().find_map(mix).unwrap();
        assert_eq!(packet.kind, AudioKind::Microphone, "one track is not mixed");
    }

    #[test]
    fn timeline_holds_windows_back_a_quarter_second() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::ZERO, &[AudioKind::Microphone]);
        timeline.ingest(AudioKind::Microphone, level(0.5, 160), epoch + ms(160));
        assert!(timeline.drain(epoch + ms(160)).is_empty(), "too fresh");
        assert_eq!(timeline.drain(epoch + ms(330)).len(), 2, "up to 80 ms");
        assert_eq!(timeline.drain(epoch + ms(410)).len(), 2, "up to 160 ms");
    }

    #[test]
    fn timeline_fills_time_an_input_did_not_cover_with_silence_in_its_track() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::from_millis(5_000), &CALL);
        timeline.ingest(AudioKind::Microphone, level(0.75, 10), epoch + ms(10));
        // The system audio delivers nothing at all; the microphone is gone
        // from 10 ms to 110 ms (more than jitter), then back.
        timeline.ingest(AudioKind::Microphone, level(-0.5, 10), epoch + ms(120));
        let windows = timeline.drain(epoch + ms(120) + HOLDBACK);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0][0].start, StreamTime::from_millis(5_000));
        let microphone = track(&windows, 0);
        assert_eq!(microphone[..160], level(0.75, 10)[..]);
        assert_eq!(
            microphone[160..1_760],
            level(0.0, 100)[..],
            "the gap is silence"
        );
        assert_eq!(microphone[1_760..], level(-0.5, 10)[..]);
        assert_eq!(
            track(&windows, 1),
            level(0.0, 120),
            "a silent track still goes out"
        );
    }

    #[test]
    fn timeline_keeps_one_input_continuous_through_delivery_jitter() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::ZERO, &[AudioKind::Microphone]);
        // The second buffer is stamped 7 ms late, the third 4 ms early.
        timeline.ingest(AudioKind::Microphone, level(0.1, 10), epoch + ms(10));
        timeline.ingest(AudioKind::Microphone, level(0.2, 10), epoch + ms(27));
        timeline.ingest(AudioKind::Microphone, level(0.3, 20), epoch + ms(36));
        let heard = track(&timeline.finish(), 0);
        let expected: Vec<f32> = [level(0.1, 10), level(0.2, 10), level(0.3, 20)].concat();
        assert_eq!(heard, expected, "no gap, no overlap");
    }

    #[test]
    fn timeline_counts_samples_that_arrive_after_their_window_left() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::ZERO, &CALL);
        timeline.ingest(AudioKind::Microphone, level(0.5, 120), epoch + ms(120));
        assert_eq!(timeline.drain(epoch + ms(370)).len(), 3);
        // A system buffer for 80-130 ms turns up only now: 40 ms of it is lost.
        let late = timeline.ingest(AudioKind::System, level(0.5, 50), epoch + ms(130));
        assert_eq!(late, 40 * 16);
        let rest = timeline.finish();
        assert_eq!(rest[0][1].start, StreamTime::from_millis(120));
        assert_eq!(track(&rest, 1)[..160], level(0.5, 10)[..]);
        // A kind the timeline has no track for is lost whole.
        let mut alone = Timeline::new(epoch, StreamTime::ZERO, &[AudioKind::Microphone]);
        assert_eq!(
            alone.ingest(AudioKind::System, level(0.5, 10), epoch + ms(10)),
            160
        );
    }

    #[test]
    fn timeline_waits_for_a_live_input_that_fell_behind_up_to_the_live_wait() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::ZERO, &[AudioKind::Microphone]);
        timeline.set_live(AudioKind::Microphone, true);
        timeline.ingest(AudioKind::Microphone, level(0.5, 120), epoch + ms(120));
        // At 600 ms the microphone has delivered only 120 ms: its supervisor
        // fell behind. Windows past 120 ms wait instead of going out silent.
        assert_eq!(timeline.drain(epoch + ms(600)).len(), 3);
        timeline.ingest(AudioKind::Microphone, level(0.25, 360), epoch + ms(480));
        let caught_up = timeline.drain(epoch + ms(700));
        assert_eq!(caught_up.len(), 8, "up to 440 ms");
        assert!(
            track(&caught_up, 0).iter().all(|s| *s == 0.25),
            "no silence"
        );
        // Past the live wait, time nothing covered is silence after all: at
        // 1.6 s, windows up to 600 ms go out, 480-600 ms silent.
        let windows = timeline.drain(epoch + ms(1_600));
        assert_eq!(windows.len(), 4, "up to 600 ms");
        assert!(track(&windows[..1], 0).iter().all(|s| *s == 0.25));
        assert!(track(&windows[1..], 0).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn timeline_stops_waiting_for_an_input_that_is_no_longer_live() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(epoch, StreamTime::ZERO, &[AudioKind::Microphone]);
        timeline.set_live(AudioKind::Microphone, true);
        timeline.ingest(AudioKind::Microphone, level(0.5, 120), epoch + ms(120));
        assert_eq!(timeline.drain(epoch + ms(450)).len(), 3);
        // The device failed: its gap goes out as silence on the holdback.
        timeline.set_live(AudioKind::Microphone, false);
        assert_eq!(timeline.drain(epoch + ms(450)).len(), 2, "up to 200 ms");
    }

    #[test]
    fn timeline_finish_pads_the_last_window_and_reports_where_the_stream_continues() {
        let epoch = ManualClock::new().now();
        let mut timeline = Timeline::new(
            epoch,
            StreamTime::from_millis(1_000),
            &[AudioKind::Microphone],
        );
        timeline.ingest(AudioKind::Microphone, level(0.5, 50), epoch + ms(50));
        let windows = timeline.finish();
        assert_eq!(windows.len(), 2);
        assert_eq!(track(&windows, 0)[800..], level(0.0, 30)[..]);
        assert_eq!(timeline.position(), StreamTime::from_millis(1_080));
        assert!(timeline.finish().is_empty(), "nothing twice");
    }
}
