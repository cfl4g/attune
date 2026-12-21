//! The title bar's input level meter and recording clock: values that change
//! with every captured packet, about a hundred times a second, kept out of
//! the session's snapshots so they never re-run the view.
//!
//! Through the snapshot they would redraw the whole window a hundred times
//! a second. They are Rune live values: [`Live`] rects for the meter's
//! bars and a [`LiveText`] for the clock, the way Hex's meeting capsule binds
//! its timer and recording dot (`timer` and `dot` in Hex's
//! `src/rune_ui/capture_capsule/view.rs`, anomalyco/hex@e8cbeb9). A producer
//! thread sets them; the window repaints the bound elements without running
//! the view, building rows, or laying out.
//!
//! The producer is [`Metered`], around the meeting's speech recognizer. Its
//! worker receives every captured packet in stream order, so metering there
//! needs no change to the engine contracts. When capture reports its own
//! levels (wave 1's capture supervisors), the meter can move there and keep
//! the same [`Meters`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use attune_core::engine::{AudioPacket, EngineError, SpeechEvent, SpeechRecognizer};
use rune::{El, Live, LiveText, el};

use crate::style::{Paint, clock};

/// The meter's bars.
pub const BARS: usize = 5;
/// Each bar's share of the meter's height at full level, a small peak in
/// the middle.
const PROFILE: [f32; BARS] = [0.38, 0.68, 1.0, 0.6, 0.3];
const BAR_W: f32 = 3.0;
const BAR_GAP: f32 = 2.0;
/// The meter's box.
pub const METER_W: f32 = BARS as f32 * BAR_W + (BARS - 1) as f32 * BAR_GAP;
pub const METER_H: f32 = 16.0;
/// A bar at rest (quiet, or paused) keeps a low outline of the profile, so
/// the meter reads as a meter rather than a row of dots.
fn rest_h(index: usize) -> f32 {
    4.0 + 4.0 * PROFILE[index]
}
/// Levels move in steps this fine (~1 px on the 16 px meter), so steady room
/// noise does not wake the window for sub-pixel jitter: `Live::set` ignores an
/// unchanged value.
const STEPS: f32 = 12.0;
/// Quiet room hum below this level (-46 dBFS) snaps to rest so silence paints
/// zero meter frames.
const NOISE_FLOOR: f32 = 0.08;
/// Stream-time interval between meter bar updates (~10 Hz), keeping the VU
/// meter responsive without driving high-frequency Metal compositing.
const METER_INTERVAL_MS: u64 = 100;
/// What the clock shows before any audio.
const ZERO: &str = "00:00:00";
/// No second or meter bucket shown yet.
const NONE: u64 = u64::MAX;

/// The live values a meeting's audio drives. Cloning shares them: the
/// window binds them and a producer thread sets them.
#[derive(Clone)]
pub struct Meters {
    bars: [Live<[f32; 4]>; BARS],
    clock: LiveText,
    /// The whole second the clock shows, so it is set once a second.
    second: Arc<AtomicU64>,
    /// Last published `METER_INTERVAL_MS` bucket in stream time.
    bucket: Arc<AtomicU64>,
    /// Peak level (`f32::to_bits`) accumulated inside the current bucket.
    peak: Arc<AtomicU32>,
}

impl Default for Meters {
    fn default() -> Self {
        Meters {
            bars: std::array::from_fn(|index| Live::new(bar_rect(index, 0.0))),
            clock: LiveText::new(ZERO),
            second: Arc::new(AtomicU64::new(NONE)),
            bucket: Arc::new(AtomicU64::new(NONE)),
            peak: Arc::new(AtomicU32::new(0.0_f32.to_bits())),
        }
    }
}

impl Meters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Elapsed recording time in whole seconds (0.0 before audio arrives).
    pub fn elapsed_secs(&self) -> f64 {
        let sec = self.second.load(Ordering::Relaxed);
        if sec == NONE { 0.0 } else { sec as f64 }
    }

    /// A packet the meeting's first recognizer heard arrived: it updates the
    /// bars at ~15 Hz (coalescing peaks across 10 ms packets) and the clock
    /// once per second. Lock-free except for the clock's once-a-second text.
    pub fn hear(&self, packet: &AudioPacket) {
        let lvl = level(&packet.samples);
        let bucket = packet.start.as_micros() / (METER_INTERVAL_MS * 1_000);
        let prev = self.bucket.load(Ordering::Acquire);
        if prev == NONE || bucket != prev {
            self.bucket.store(bucket, Ordering::Release);
            let pending = f32::from_bits(self.peak.swap(0.0_f32.to_bits(), Ordering::AcqRel));
            self.show_level(lvl.max(pending));
        } else {
            let mut cur = self.peak.load(Ordering::Relaxed);
            while lvl > f32::from_bits(cur) {
                match self.peak.compare_exchange_weak(
                    cur,
                    lvl.to_bits(),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => cur = actual,
                }
            }
        }
        self.show_seconds(packet.end().as_secs_f64() as u64);
    }

    /// Shows `level` (0 to 1) on the bars.
    pub fn show_level(&self, level: f32) {
        let level = if level < NOISE_FLOOR {
            0.0
        } else {
            (level.clamp(0.0, 1.0) * STEPS).round() / STEPS
        };
        for (index, bar) in self.bars.iter().enumerate() {
            bar.set(bar_rect(index, level));
        }
    }

    /// Shows `seconds` of recording on the clock.
    pub fn show_seconds(&self, seconds: u64) {
        if self.second.swap(seconds, Ordering::AcqRel) != seconds {
            self.clock.set(clock(seconds));
        }
    }

    /// A new meeting: quiet bars and a clock at zero.
    pub fn reset(&self) {
        self.show_level(0.0);
        self.second.store(NONE, Ordering::Release);
        self.bucket.store(NONE, Ordering::Release);
        self.peak.store(0.0_f32.to_bits(), Ordering::Release);
        self.clock.set(ZERO);
    }

    /// The whole seconds of recording the clock shows; 0 before any audio.
    pub fn seconds(&self) -> u64 {
        match self.second.load(Ordering::Acquire) {
            NONE => 0,
            seconds => seconds,
        }
    }

    /// The clock's text as it stands.
    pub fn clock_text(&self) -> Arc<str> {
        self.clock.get()
    }

    /// Each bar's height as it stands, left to right.
    pub fn bar_heights(&self) -> [f32; BARS] {
        std::array::from_fn(|index| self.bars[index].get()[3])
    }

    /// The recording clock, bound to its live text in a box sized for
    /// "00:00:00", so a new second repaints it without a layout.
    pub fn clock_el(&self, p: Paint, key: &str, color: rune::Color) -> El {
        rune::text(ZERO)
            .key(key)
            .font(p.tabular(p.k.ty.ui_medium))
            .color(color)
            .live_text(&self.clock)
    }

    /// The input level meter. While `live` its bars follow the audio, rising
    /// fast and falling slower; otherwise they rest, dimmed.
    pub fn meter_el(&self, p: Paint, key: &str, live: bool) -> El {
        let color = if live { p.k.c.success.fg } else { p.faint() };
        let mut meter = el()
            .key(key)
            .size(METER_W, METER_H)
            .role("meter")
            .label("Input level")
            .a11y_value(if live { "Live" } else { "Not recording" });
        for (index, bar) in self.bars.iter().enumerate() {
            let [x, y, w, h] = bar_rect(index, 0.0);
            let mut shape = el()
                .absolute(x, y)
                .size(w, h)
                .radius(BAR_W / 2.0)
                .fill(color)
                .a11y_hidden();
            if live {
                // Direct live rect without a continuous spring: each 15 Hz
                // bucket paints a single frame instead of spinning Metal at
                // 120 Hz between packets.
                shape = shape.live_rect(bar);
            }
            meter = meter.child(shape);
        }
        meter
    }
}

/// Bar `index`'s rect at `level`, standing on the meter's floor.
fn bar_rect(index: usize, level: f32) -> [f32; 4] {
    let x = index as f32 * (BAR_W + BAR_GAP);
    let h = (METER_H * PROFILE[index] * (level * 1.4).min(1.0)).max(rest_h(index));
    [x, METER_H - h, BAR_W, h]
}

/// A packet's loudness for the meter: its RMS from -50 to 0 dBFS as 0 to 1.
pub fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    let rms = power.sqrt();
    if rms <= 0.0 || !rms.is_finite() {
        return 0.0;
    }
    ((20.0 * rms.log10() + 50.0) / 50.0).clamp(0.0, 1.0)
}

/// A meeting's speech recognizer that meters each packet before passing it
/// on. `prepare` starts the meeting's meters from zero.
pub struct Metered {
    inner: Box<dyn SpeechRecognizer>,
    meters: Meters,
}

impl Metered {
    pub fn new(inner: Box<dyn SpeechRecognizer>, meters: Meters) -> Self {
        Metered { inner, meters }
    }
}

impl SpeechRecognizer for Metered {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.meters.reset();
        self.inner.prepare()
    }

    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeechEvent>, EngineError> {
        self.meters.hear(packet);
        self.inner.feed(packet)
    }

    fn flush(&mut self) -> Result<Vec<SpeechEvent>, EngineError> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::engine::{AudioKind, TimedEvent};
    use attune_core::fake::{SAMPLE_RATE, Scripted, synthetic_meeting};
    use attune_core::time::StreamTime;

    fn rest() -> [f32; BARS] {
        std::array::from_fn(rest_h)
    }

    fn packet(kind: AudioKind, start_ms: u64, amplitude: f32) -> AudioPacket {
        let samples: Vec<f32> = (0..160)
            .map(|i| amplitude * (i as f32 * 0.3).sin())
            .collect();
        AudioPacket {
            kind,
            start: StreamTime::from_millis(start_ms),
            sample_rate: SAMPLE_RATE,
            samples: Arc::from(samples),
        }
    }

    #[test]
    fn level_maps_rms_from_minus_fifty_dbfs_to_full_scale() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0.0; 160]), 0.0);
        // Full-scale square wave: 0 dBFS.
        assert!((level(&[1.0, -1.0, 1.0, -1.0]) - 1.0).abs() < 1e-6);
        // RMS 0.01 is -40 dBFS: a fifth of the way up.
        assert!((level(&[0.01, -0.01]) - 0.2).abs() < 1e-4);
        // Quieter than -50 dBFS shows nothing.
        assert_eq!(level(&[0.001, -0.001]), 0.0);
    }

    #[test]
    fn meters_raise_the_bars_for_speech_and_rest_them_for_silence() {
        let meters = Meters::new();
        assert_eq!(meters.bar_heights(), rest());
        meters.hear(&packet(AudioKind::Microphone, 0, 0.3));
        let loud = meters.bar_heights();
        assert!(loud[2] > rest()[2], "the middle bar rises: {loud:?}");
        assert!(
            loud[2] > loud[0] && loud[2] > loud[4],
            "a peak in the middle"
        );
        // Within the same bucket the bars hold steady without repainting.
        meters.hear(&packet(AudioKind::Microphone, 10, 0.0));
        assert_eq!(meters.bar_heights(), loud);
        // In the next bucket silence rests the bars.
        meters.hear(&packet(AudioKind::Microphone, METER_INTERVAL_MS + 10, 0.0));
        assert_eq!(meters.bar_heights(), rest());
        // Quiet room hum below the noise floor stays at rest.
        meters.hear(&packet(
            AudioKind::Microphone,
            METER_INTERVAL_MS * 2 + 10,
            0.004,
        ));
        assert_eq!(meters.bar_heights(), rest());
    }

    #[test]
    fn meters_follow_whichever_track_the_first_recognizer_hears() {
        // The microphone's, a mixed call stream, or the system audio
        // recorded without a microphone: the recognizer's worker feeds it
        // only its own track.
        for kind in [AudioKind::Microphone, AudioKind::Mixed, AudioKind::System] {
            let meters = Meters::new();
            meters.hear(&packet(kind, 0, 0.5));
            assert!(
                meters.bar_heights()[2] > rest()[2],
                "{kind:?} moves the bars"
            );
        }
    }

    #[test]
    fn meters_clock_follows_stream_time_and_resets() {
        let meters = Meters::new();
        assert_eq!(&*meters.clock_text(), "00:00:00");
        meters.hear(&packet(AudioKind::System, 3_721_000, 0.0));
        assert_eq!(&*meters.clock_text(), "01:02:01");
        meters.reset();
        assert_eq!(&*meters.clock_text(), "00:00:00");
        assert_eq!(meters.bar_heights(), rest());
    }

    #[test]
    fn metered_meters_every_packet_and_passes_the_words_through() {
        let events: Vec<TimedEvent> = synthetic_meeting(2);
        let meters = Meters::new();
        let mut plain = Scripted::speech(&events);
        let mut metered = Metered::new(Box::new(Scripted::speech(&events)), meters.clone());
        metered.prepare().unwrap();
        let mut start = 0;
        while start < 20_000 {
            let p = packet(AudioKind::Microphone, start, 0.2);
            assert_eq!(metered.feed(&p).unwrap(), plain.feed(&p).unwrap());
            start += 10;
        }
        assert_eq!(metered.flush().unwrap(), plain.flush().unwrap());
        assert_eq!(&*meters.clock_text(), "00:00:20");
        assert!(meters.bar_heights()[2] > rest()[2]);
    }
}
