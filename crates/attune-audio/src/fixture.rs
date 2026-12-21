//! `ATTUNE_AUDIO_FIXTURE`: a WAV file that stands in for every capture
//! device, so tests and benchmarks drive the real capture pipeline (the
//! supervisor, resampling, the timeline, the writer) without recording
//! anyone. Copied from Hex's `HEX_AUDIO_FIXTURE` (`src/audio/fixture.rs`,
//! anomalyco/hex@e8cbeb9): the file plays at real-time pace in 10 ms chunks
//! and loops, and each chunk is stamped with when its last sample was due, as
//! a device stamps its samples: a late wake delivers a chunk late but never
//! moves it. Unlike Hex's, which starts the file over at each open, this one
//! carries on where it stopped, so a paused meeting resumes mid-sentence.
//! Use synthetic or public-dataset audio only.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use attune_core::clock::Clock;
use attune_core::engine::{AudioKind, EngineError};

use crate::capture::{Delivery, Input, Stream};

/// Chunks per second, as a device's 10 ms period delivers them.
const CHUNKS_PER_SECOND: u32 = 100;

/// A WAV file played as a microphone, or as another input
/// ([`as_input`](Self::as_input)).
pub struct Fixture {
    kind: AudioKind,
    samples: Arc<[f32]>,
    sample_rate: u32,
    clock: Arc<dyn Clock>,
    /// The next sample to play, kept across opens.
    offset: Arc<AtomicUsize>,
}

impl Fixture {
    /// Decodes `path` to mono. Fails on a file that isn't a WAV or holds less
    /// than one chunk.
    pub fn open(path: &Path, clock: Arc<dyn Clock>) -> Result<Self, EngineError> {
        let (samples, sample_rate) = read(path)?;
        Ok(Fixture {
            kind: AudioKind::Microphone,
            samples: Arc::from(samples),
            sample_rate,
            clock,
            offset: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Plays the file as the `kind` input instead of the microphone, so a
    /// call's two sides can be two fixtures: the microphone and the system
    /// audio, mixed or kept apart as capture would (the quality check's
    /// call meetings).
    pub fn as_input(mut self, kind: AudioKind) -> Self {
        self.kind = kind;
        self
    }
}

fn read(path: &Path) -> Result<(Vec<f32>, u32), EngineError> {
    let fail = |error: hound::Error| {
        EngineError(format!(
            "could not read the audio fixture {}: {error}",
            path.display()
        ))
    };
    let mut reader = hound::WavReader::open(path).map_err(fail)?;
    let spec = reader.spec();
    let interleaved = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .map_err(fail)?,
        hound::SampleFormat::Int => {
            let scale = (1_i64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|sample| sample.map(|sample| sample as f32 / scale))
                .collect::<Result<Vec<_>, _>>()
                .map_err(fail)?
        }
    };
    let channels = usize::from(spec.channels.max(1));
    let mono: Vec<f32> = interleaved
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
        .collect();
    if mono.len() < (spec.sample_rate / CHUNKS_PER_SECOND) as usize {
        return Err(EngineError(format!(
            "the audio fixture {} holds no audio",
            path.display()
        )));
    }
    Ok((mono, spec.sample_rate))
}

impl Input for Fixture {
    fn kind(&self) -> AudioKind {
        self.kind
    }

    fn open(&mut self) -> Result<Box<dyn Stream>, EngineError> {
        Ok(Box::new(Playing {
            samples: self.samples.clone(),
            sample_rate: self.sample_rate,
            clock: self.clock.clone(),
            offset: self.offset.clone(),
            began: self.clock.now(),
            chunks: 0,
        }))
    }
}

struct Playing {
    samples: Arc<[f32]>,
    sample_rate: u32,
    clock: Arc<dyn Clock>,
    offset: Arc<AtomicUsize>,
    began: Instant,
    chunks: u32,
}

impl Stream for Playing {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn next(&mut self, timeout: Duration) -> Delivery {
        let period = Duration::from_secs(1) / CHUNKS_PER_SECOND;
        // Paced against the start, so a late wake never drifts.
        let due = self.began + period * (self.chunks + 1);
        let now = self.clock.now();
        if due > now {
            if due - now > timeout {
                self.clock.sleep(timeout);
                return Delivery::Nothing;
            }
            self.clock.sleep(due - now);
        }
        let frames = (self.sample_rate / CHUNKS_PER_SECOND) as usize;
        let mut at = self.offset.load(Ordering::Acquire) % self.samples.len();
        let mut chunk = Vec::with_capacity(frames);
        while chunk.len() < frames {
            let take = (frames - chunk.len()).min(self.samples.len() - at);
            chunk.extend_from_slice(&self.samples[at..at + take]);
            at = (at + take) % self.samples.len();
        }
        self.offset.store(at, Ordering::Release);
        self.chunks += 1;
        Delivery::Audio {
            samples: chunk,
            ended_at: due,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::clock::ManualClock;
    use std::path::PathBuf;

    /// A synthetic stereo WAV: left 0.5, right -0.25, for `frames` frames.
    fn stereo_wav(name: &str, frames: usize) -> PathBuf {
        let path = std::env::temp_dir().join(format!("attune-{name}-{}.wav", std::process::id()));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..frames {
            writer.write_sample(16_384_i16).unwrap();
            writer.write_sample(-8_192_i16).unwrap();
        }
        writer.finalize().unwrap();
        path
    }

    fn audio(delivery: Delivery) -> (Vec<f32>, Instant) {
        match delivery {
            Delivery::Audio { samples, ended_at } => (samples, ended_at),
            other => panic!("expected audio, got {other:?}"),
        }
    }

    #[test]
    fn fixture_plays_mono_chunks_on_the_clock_and_loops() {
        let path = stereo_wav("fixture-loop", 120);
        let clock = Arc::new(ManualClock::new());
        let mut fixture = Fixture::open(&path, clock.clone()).unwrap();
        std::fs::remove_file(&path).unwrap();
        let began = clock.now();
        let mut stream = fixture.open().unwrap();
        assert_eq!(stream.sample_rate(), 8_000);
        let chunks: Vec<_> = (0..3)
            .map(|_| audio(stream.next(Duration::from_secs(1))))
            .collect();
        let ends: Vec<_> = chunks.iter().map(|(_, end)| *end - began).collect();
        assert_eq!(ends, [10, 20, 30].map(Duration::from_millis));
        assert_eq!(
            clock.elapsed(),
            Duration::from_millis(30),
            "paced on the clock"
        );
        assert!(chunks.iter().all(|(samples, _)| samples.len() == 80));
        assert!(
            (chunks[0].0[0] - 0.125).abs() < 1e-6,
            "left and right averaged"
        );
        // 120 frames loop: the third chunk is frames 40..120 then 0..0.
        assert_eq!(fixture.offset.load(Ordering::Acquire), 0);
    }

    #[test]
    fn fixture_waits_no_longer_than_asked() {
        let path = stereo_wav("fixture-timeout", 120);
        let clock = Arc::new(ManualClock::new());
        let mut fixture = Fixture::open(&path, clock.clone()).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut stream = fixture.open().unwrap();
        assert_eq!(stream.next(Duration::from_millis(4)), Delivery::Nothing);
        assert_eq!(clock.elapsed(), Duration::from_millis(4));
        let (_, ended_at) = audio(stream.next(Duration::from_millis(100)));
        assert_eq!(clock.elapsed(), Duration::from_millis(10));
        assert_eq!(ended_at, clock.now());
    }

    #[test]
    fn fixture_plays_as_the_input_it_is_given() {
        let path = stereo_wav("fixture-kind", 120);
        let clock = Arc::new(ManualClock::new());
        let microphone = Fixture::open(&path, clock.clone()).unwrap();
        let system = Fixture::open(&path, clock)
            .unwrap()
            .as_input(AudioKind::System);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(microphone.kind(), AudioKind::Microphone);
        assert_eq!(system.kind(), AudioKind::System);
    }

    #[test]
    fn fixture_rejects_a_file_without_audio() {
        let path = stereo_wav("fixture-empty", 10);
        let error = Fixture::open(&path, Arc::new(ManualClock::new()))
            .err()
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(error.0.contains("holds no audio"), "{error}");
    }
}
