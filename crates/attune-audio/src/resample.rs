//! Converts a device's sample rate to the 16 kHz the speech worker takes.
//!
//! Copied from Hex's `StreamingResampler` (`src/dictation.rs`) and `To16k`
//! (`src/meeting/capture.rs`, anomalyco/hex@e8cbeb9): rubato's FFT resampler
//! in fixed 1,024-sample input chunks, with its start-up delay trimmed so
//! output sample `n` lines up with input sample `n` scaled. Hex resamples the
//! whole recording at the end too; capture never ends, so this keeps only the
//! streaming half.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler, WindowFunction};

use crate::SAMPLE_RATE;

/// Input samples per resampler step.
const CHUNK: usize = 1_024;

/// A stream's samples at its device rate in, 16 kHz out.
pub(crate) struct To16k {
    rate: u32,
    /// `None` when the device already runs at 16 kHz.
    fft: Option<Fft<f32>>,
    /// Input waiting for a full chunk.
    pending: Vec<f32>,
    /// Output still owed to the resampler's delay, dropped as it comes.
    delay: usize,
}

impl To16k {
    pub(crate) fn new(rate: u32) -> Result<Self, String> {
        let fft = (rate != SAMPLE_RATE)
            .then(|| {
                Fft::new_custom(
                    rate as usize,
                    SAMPLE_RATE as usize,
                    CHUNK,
                    1,
                    1,
                    WindowFunction::BlackmanHarris2,
                    FixedSync::Input,
                )
                .map_err(|error| format!("cannot resample {rate} Hz audio: {error}"))
            })
            .transpose()?;
        let delay = fft.as_ref().map_or(0, Resampler::output_delay);
        Ok(To16k {
            rate,
            fft,
            pending: Vec::with_capacity(CHUNK),
            delay,
        })
    }

    /// Takes the next samples at the device rate; returns whatever 16 kHz
    /// audio they complete.
    pub(crate) fn push(&mut self, mut samples: &[f32]) -> Result<Vec<f32>, String> {
        let Some(fft) = &mut self.fft else {
            return Ok(samples.to_vec());
        };
        let mut output = Vec::new();
        while !samples.is_empty() {
            let take = samples.len().min(CHUNK - self.pending.len());
            self.pending.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.pending.len() == CHUNK {
                let input = InterleavedSlice::new(&self.pending[..], 1, CHUNK)
                    .map_err(|error| format!("cannot resample: {error}"))?;
                let chunk = fft
                    .process(&input, None)
                    .map_err(|error| format!("cannot resample: {error}"))?
                    .take_data();
                output.extend(chunk);
                self.pending.clear();
            }
        }
        let trimmed = self.delay.min(output.len());
        output.drain(..trimmed);
        self.delay -= trimmed;
        Ok(output)
    }

    /// How long the input still waiting in the resampler lasts: the output
    /// ends this much before the last input sample.
    pub(crate) fn held_back(&self) -> std::time::Duration {
        std::time::Duration::from_micros(
            self.pending.len() as u64 * 1_000_000 / u64::from(self.rate),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to16k_passes_16_khz_through_unchanged() {
        let mut resample = To16k::new(16_000).unwrap();
        let input: Vec<f32> = (0..500).map(|n| n as f32 / 500.0).collect();
        assert_eq!(resample.push(&input).unwrap(), input);
        assert_eq!(resample.held_back(), std::time::Duration::ZERO);
    }

    #[test]
    fn to16k_turns_48_khz_into_a_third_as_many_samples_of_the_same_tone() {
        let mut resample = To16k::new(48_000).unwrap();
        // One second of a 440 Hz tone, pushed in 10 ms device buffers.
        let tone =
            |n: usize, rate: f32| (2.0 * std::f32::consts::PI * 440.0 * n as f32 / rate).sin();
        let input: Vec<f32> = (0..48_000).map(|n| tone(n, 48_000.0)).collect();
        let mut output = Vec::new();
        for buffer in input.chunks(480) {
            output.extend(resample.push(buffer).unwrap());
        }
        // Everything but the last partial chunk and the trimmed delay is out.
        assert!(
            (14_500..=16_000).contains(&output.len()),
            "{} samples",
            output.len()
        );
        // Away from the start, the output is the same tone at 16 kHz.
        let worst = output[2_000..14_000]
            .iter()
            .enumerate()
            .map(|(n, sample)| (sample - tone(n + 2_000, 16_000.0)).abs())
            .fold(0.0_f32, f32::max);
        assert!(worst < 0.01, "worst error {worst}");
    }
}
