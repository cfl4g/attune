//! Local Bluetooth LE Heart Rate (`0x180D` / `0x2A37`) parsing, live
//! baseline and stress tracking, and private per-meeting biometric summaries.
//!
//! Pure Rust: never exported and requires no network services.

use std::collections::VecDeque;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::coach::{CoachCue, CueKind};
use crate::time::StreamTime;

/// Plausible human heart-rate bounds (beats per minute).
const MIN_BPM: u16 = 30;
const MAX_BPM: u16 = 240;

/// Plausible beat-to-beat RR-interval bounds (milliseconds).
const MIN_RR_MS: f32 = 250.0;
const MAX_RR_MS: f32 = 2000.0;

/// Number of recent RR-intervals kept for rolling RMSSD (HRV).
const RR_WINDOW: usize = 30;

/// Opening window (seconds) used to establish a meeting's resting baseline.
const BASELINE_WINDOW_SECS: f64 = 90.0;
/// Minimum samples before a baseline is considered established.
const BASELINE_MIN_SAMPLES: usize = 10;

/// Heart-rate elevation above baseline (bpm) that marks Elevated / High stress.
pub const ELEVATED_DELTA_BPM: i16 = 12;
pub const HIGH_DELTA_BPM: i16 = 20;

/// Minimum sustained duration (seconds) above threshold before emitting a cue
/// or recording a post-meeting spike.
const SPIKE_SUSTAIN_SECS: f64 = 10.0;

/// Downsampling bucket width (seconds) when persisting `biometrics.json`.
const SAVE_BUCKET_SECS: f64 = 5.0;

/// Maximum distinct post-meeting spikes reported in a summary.
const MAX_SUMMARY_SPIKES: usize = 5;

/// One decoded Bluetooth GATT Heart Rate Measurement (`0x2A37`) notification.
#[derive(Clone, Debug, PartialEq)]
pub struct HrMeasurement {
    pub bpm: u16,
    /// Beat-to-beat intervals in milliseconds, when the sensor sends them.
    pub rr_ms: Vec<f32>,
    /// Sensor contact state when supported by the peripheral.
    pub contact: Option<bool>,
}

/// Parses a standard Bluetooth GATT Heart Rate Measurement (`0x2A37`) payload.
///
/// Layout per Bluetooth SIG HRS specification:
/// - byte 0: flags
///   - bit 0 (`0x01`): 0 = u8 BPM, 1 = u16 LE BPM
///   - bits 1..=2 (`0x06`): sensor contact status (bit 2 = supported, bit 1 = detected)
///   - bit 3 (`0x08`): energy expended present (+2 bytes)
///   - bit 4 (`0x10`): one or more u16 LE RR-intervals in 1/1024 s units
pub fn parse_hr_measurement(bytes: &[u8]) -> Option<HrMeasurement> {
    let flags = *bytes.first()?;
    let hr_16bit = (flags & 0x01) != 0;
    let contact_supported = (flags & 0x04) != 0;
    let contact_detected = (flags & 0x02) != 0;
    let energy_present = (flags & 0x08) != 0;
    let rr_present = (flags & 0x10) != 0;

    let mut offset = 1usize;
    let bpm = if hr_16bit {
        let lo = *bytes.get(offset)?;
        let hi = *bytes.get(offset + 1)?;
        offset += 2;
        u16::from_le_bytes([lo, hi])
    } else {
        let v = *bytes.get(offset)?;
        offset += 1;
        u16::from(v)
    };

    if !(MIN_BPM..=MAX_BPM).contains(&bpm) {
        return None;
    }

    if energy_present {
        offset = offset.checked_add(2)?;
        if offset > bytes.len() {
            return None;
        }
    }

    let mut rr_ms = Vec::new();
    if rr_present {
        while offset + 1 < bytes.len() {
            let raw = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
            offset += 2;
            let ms = (f32::from(raw) * 1000.0) / 1024.0;
            if (MIN_RR_MS..=MAX_RR_MS).contains(&ms) {
                rr_ms.push(ms);
            }
        }
    }

    let contact = contact_supported.then_some(contact_detected);
    Some(HrMeasurement {
        bpm,
        rr_ms,
        contact,
    })
}

/// One persisted biometric sample inside `biometrics.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BiometricSample {
    pub at: StreamTime,
    pub bpm: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rmssd_ms: Option<f32>,
}

/// Private per-meeting biometric recording (`biometrics.json`). Never exported.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeetingBiometrics {
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_bpm: Option<u16>,
    pub samples: Vec<BiometricSample>,
}

/// Live physiological stress tier derived from heart rate above baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StressLevel {
    #[default]
    Calm,
    Elevated,
    High,
}

/// Current live biometric reading shown on the meeting header / beam.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveBiometrics {
    pub device: String,
    pub bpm: u16,
    pub baseline_bpm: Option<u16>,
    pub delta_bpm: i16,
    pub rmssd_ms: Option<f32>,
    pub stress: StressLevel,
}

/// One notable heart-rate spike in a saved meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BiometricSpike {
    pub start: StreamTime,
    pub peak_at: StreamTime,
    pub peak_bpm: u16,
    pub delta_bpm: i16,
}

/// Private post-meeting biometric summary shown on the Summary tab.
#[derive(Clone, Debug, PartialEq)]
pub struct BiometricSummary {
    pub device: String,
    pub baseline_bpm: u16,
    pub avg_bpm: u16,
    pub peak_bpm: u16,
    pub peak_at: StreamTime,
    pub avg_rmssd_ms: Option<f32>,
    pub spikes: Vec<BiometricSpike>,
}

/// Computes RMSSD (root mean square of successive RR-interval differences) in ms.
/// Requires at least 4 valid RR intervals.
pub fn compute_rmssd(rr_ms: &VecDeque<f32>) -> Option<f32> {
    if rr_ms.len() < 4 {
        return None;
    }
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    let mut iter = rr_ms.iter();
    let mut prev = iter.next().copied()?;
    for &next in iter {
        let diff = f64::from(next - prev);
        // Reject ectopic / dropped-beat jumps (>350 ms between adjacent beats).
        if diff.abs() <= 350.0 {
            sum_sq += diff * diff;
            count += 1;
        }
        prev = next;
    }
    if count < 3 {
        return None;
    }
    Some((sum_sq / count as f64).sqrt() as f32)
}

fn median_u16(values: &[u16]) -> Option<u16> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    Some(sorted[sorted.len() / 2])
}

/// Stateful tracker for a live meeting's heart rate & HRV stream.
#[derive(Clone, Debug)]
pub struct BiometricTracker {
    device: String,
    started_at: Option<StreamTime>,
    baseline_samples: Vec<u16>,
    baseline_bpm: Option<u16>,
    rr_window: VecDeque<f32>,
    elevated_since: Option<StreamTime>,
    last_cue_at: Option<StreamTime>,
    last_reading: Option<LiveBiometrics>,
    raw_samples: Vec<BiometricSample>,
}

impl BiometricTracker {
    pub fn new(device: impl Into<String>) -> Self {
        Self {
            device: device.into(),
            started_at: None,
            baseline_samples: Vec::new(),
            baseline_bpm: None,
            rr_window: VecDeque::with_capacity(RR_WINDOW + 4),
            elevated_since: None,
            last_cue_at: None,
            last_reading: None,
            raw_samples: Vec::new(),
        }
    }

    pub fn set_device(&mut self, device: impl Into<String>) {
        self.device = device.into();
    }

    pub fn latest(&self) -> Option<&LiveBiometrics> {
        self.last_reading.as_ref()
    }

    pub fn samples(&self) -> &[BiometricSample] {
        &self.raw_samples
    }

    pub fn baseline_bpm(&self) -> Option<u16> {
        self.baseline_bpm
    }

    /// Feeds one decoded BLE HR measurement at stream time `at`.
    pub fn record(&mut self, at: StreamTime, m: &HrMeasurement) -> LiveBiometrics {
        let start = *self.started_at.get_or_insert(at);

        for &rr in &m.rr_ms {
            if self.rr_window.len() >= RR_WINDOW {
                self.rr_window.pop_front();
            }
            self.rr_window.push_back(rr);
        }
        let rmssd_ms = compute_rmssd(&self.rr_window);

        let elapsed = (at.as_secs_f64() - start.as_secs_f64()).max(0.0);
        if elapsed <= BASELINE_WINDOW_SECS || self.baseline_samples.len() < BASELINE_MIN_SAMPLES {
            self.baseline_samples.push(m.bpm);
            if self.baseline_samples.len() >= BASELINE_MIN_SAMPLES {
                self.baseline_bpm = median_u16(&self.baseline_samples);
            }
        }

        let delta_bpm = self
            .baseline_bpm
            .map(|b| i16::try_from(i32::from(m.bpm) - i32::from(b)).unwrap_or(0))
            .unwrap_or(0);

        let stress = if delta_bpm >= HIGH_DELTA_BPM {
            StressLevel::High
        } else if delta_bpm >= ELEVATED_DELTA_BPM {
            StressLevel::Elevated
        } else {
            StressLevel::Calm
        };

        if stress == StressLevel::Calm {
            self.elevated_since = None;
        } else if self.elevated_since.is_none() {
            self.elevated_since = Some(at);
        }

        self.raw_samples.push(BiometricSample {
            at,
            bpm: m.bpm,
            rmssd_ms,
        });

        let reading = LiveBiometrics {
            device: self.device.clone(),
            bpm: m.bpm,
            baseline_bpm: self.baseline_bpm,
            delta_bpm,
            rmssd_ms,
            stress,
        };
        self.last_reading = Some(reading.clone());
        reading
    }

    /// Returns a live `StressSpike` coaching cue if heart rate has stayed
    /// elevated for at least [`SPIKE_SUSTAIN_SECS`] and `cooldown` has elapsed.
    pub fn check_stress_cue(&mut self, at: StreamTime, cooldown: Duration) -> Option<CoachCue> {
        let since = self.elevated_since?;
        if at.as_secs_f64() - since.as_secs_f64() < SPIKE_SUSTAIN_SECS {
            return None;
        }
        if let Some(last) = self.last_cue_at
            && at.as_secs_f64() - last.as_secs_f64() < cooldown.as_secs_f64()
        {
            return None;
        }
        let reading = self.last_reading.as_ref()?;
        let baseline = reading.baseline_bpm?;
        if reading.delta_bpm < ELEVATED_DELTA_BPM {
            return None;
        }
        self.last_cue_at = Some(at);
        let label = format!("Heart rate up (+{} bpm)", reading.delta_bpm);
        let detail = match reading.rmssd_ms {
            Some(hrv) => format!(
                "Heart rate rose from {baseline} to {} bpm (HRV {:.0} ms) — pause and breathe before responding.",
                reading.bpm, hrv
            ),
            None => format!(
                "Heart rate rose from {baseline} to {} bpm — pause and breathe before responding.",
                reading.bpm
            ),
        };
        Some(CoachCue {
            kind: CueKind::StressSpike,
            label,
            detail,
            at,
        })
    }

    /// Finalizes the recording into a compact downsampled [`MeetingBiometrics`]
    /// (1 averaged sample per 5 seconds). Returns `None` if fewer than 3
    /// samples were recorded.
    pub fn finish(&self) -> Option<MeetingBiometrics> {
        if self.raw_samples.len() < 3 {
            return None;
        }
        let mut samples = Vec::new();
        let mut bucket_idx: Option<u64> = None;
        let mut bpm_sum: u64 = 0;
        let mut bpm_count: u64 = 0;
        let mut rmssd_sum: f64 = 0.0;
        let mut rmssd_count: u64 = 0;
        let mut bucket_at = StreamTime::ZERO;

        let flush = |samples: &mut Vec<BiometricSample>,
                     at: StreamTime,
                     bpm_sum: u64,
                     bpm_count: u64,
                     rmssd_sum: f64,
                     rmssd_count: u64| {
            if bpm_count == 0 {
                return;
            }
            let bpm = ((bpm_sum + bpm_count / 2) / bpm_count) as u16;
            let rmssd_ms = (rmssd_count > 0).then_some((rmssd_sum / rmssd_count as f64) as f32);
            samples.push(BiometricSample { at, bpm, rmssd_ms });
        };

        for s in &self.raw_samples {
            let idx = (s.at.as_secs_f64().max(0.0) / SAVE_BUCKET_SECS) as u64;
            if bucket_idx != Some(idx) {
                flush(
                    &mut samples,
                    bucket_at,
                    bpm_sum,
                    bpm_count,
                    rmssd_sum,
                    rmssd_count,
                );
                bucket_idx = Some(idx);
                bucket_at = s.at;
                bpm_sum = 0;
                bpm_count = 0;
                rmssd_sum = 0.0;
                rmssd_count = 0;
            }
            bpm_sum += u64::from(s.bpm);
            bpm_count += 1;
            if let Some(r) = s.rmssd_ms {
                rmssd_sum += f64::from(r);
                rmssd_count += 1;
            }
        }
        flush(
            &mut samples,
            bucket_at,
            bpm_sum,
            bpm_count,
            rmssd_sum,
            rmssd_count,
        );

        let baseline_bpm = self.baseline_bpm.or_else(|| {
            let bpms: Vec<u16> = self.raw_samples.iter().map(|s| s.bpm).collect();
            median_u16(&bpms)
        });

        Some(MeetingBiometrics {
            device: self.device.clone(),
            baseline_bpm,
            samples,
        })
    }
}

/// Computes a private post-meeting summary and notable spikes from saved
/// [`MeetingBiometrics`].
pub fn summarize(bio: &MeetingBiometrics) -> Option<BiometricSummary> {
    if bio.samples.is_empty() {
        return None;
    }
    let bpms: Vec<u16> = bio.samples.iter().map(|s| s.bpm).collect();
    let baseline_bpm = bio.baseline_bpm.or_else(|| median_u16(&bpms))?;
    let sum: u64 = bpms.iter().map(|&b| u64::from(b)).sum();
    let avg_bpm = ((sum + bpms.len() as u64 / 2) / bpms.len() as u64) as u16;

    let mut peak_bpm = 0u16;
    let mut peak_at = bio.samples[0].at;
    let mut rmssd_sum = 0.0_f64;
    let mut rmssd_count = 0usize;
    for s in &bio.samples {
        if s.bpm > peak_bpm {
            peak_bpm = s.bpm;
            peak_at = s.at;
        }
        if let Some(r) = s.rmssd_ms {
            rmssd_sum += f64::from(r);
            rmssd_count += 1;
        }
    }
    let avg_rmssd_ms = (rmssd_count > 0).then_some((rmssd_sum / rmssd_count as f64) as f32);

    // Find contiguous runs where bpm >= baseline + ELEVATED_DELTA_BPM for >= SPIKE_SUSTAIN_SECS.
    let threshold = baseline_bpm.saturating_add(ELEVATED_DELTA_BPM as u16);
    let mut spikes = Vec::new();
    let mut run_start: Option<StreamTime> = None;
    let mut run_end = StreamTime::ZERO;
    let mut run_peak_bpm = 0u16;
    let mut run_peak_at = StreamTime::ZERO;

    let finish_run = |spikes: &mut Vec<BiometricSpike>,
                      start: StreamTime,
                      end: StreamTime,
                      peak: u16,
                      peak_at: StreamTime| {
        if end.as_secs_f64() - start.as_secs_f64() >= SPIKE_SUSTAIN_SECS {
            let delta = i16::try_from(i32::from(peak) - i32::from(baseline_bpm)).unwrap_or(0);
            spikes.push(BiometricSpike {
                start,
                peak_at,
                peak_bpm: peak,
                delta_bpm: delta,
            });
        }
    };

    for s in &bio.samples {
        if s.bpm >= threshold {
            if run_start.is_none() {
                run_start = Some(s.at);
                run_peak_bpm = s.bpm;
                run_peak_at = s.at;
            } else if s.bpm > run_peak_bpm {
                run_peak_bpm = s.bpm;
                run_peak_at = s.at;
            }
            run_end = s.at;
        } else if let Some(start) = run_start.take() {
            finish_run(&mut spikes, start, run_end, run_peak_bpm, run_peak_at);
        }
    }
    if let Some(start) = run_start.take() {
        finish_run(&mut spikes, start, run_end, run_peak_bpm, run_peak_at);
    }

    // Keep the top MAX_SUMMARY_SPIKES by peak delta, then sort chronologically.
    if spikes.len() > MAX_SUMMARY_SPIKES {
        spikes.sort_by_key(|a| std::cmp::Reverse(a.delta_bpm));
        spikes.truncate(MAX_SUMMARY_SPIKES);
        spikes.sort_by_key(|a| a.start);
    }

    Some(BiometricSummary {
        device: bio.device.clone(),
        baseline_bpm,
        avg_bpm,
        peak_bpm,
        peak_at,
        avg_rmssd_ms,
        spikes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: f64) -> StreamTime {
        StreamTime::from_secs_f64(secs)
    }

    #[test]
    fn parses_8bit_bpm_without_rr() {
        let m = parse_hr_measurement(&[0x06, 72]).unwrap();
        assert_eq!(m.bpm, 72);
        assert_eq!(m.contact, Some(true));
        assert!(m.rr_ms.is_empty());
    }

    #[test]
    fn parses_16bit_bpm_with_energy_and_rr() {
        // flags: 16-bit (0x01) + energy (0x08) + RR (0x10) = 0x19
        // bpm = 142 (0x8E, 0x00), energy = 100 (0x64, 0x00), rr = 820/1024s (~800.78ms)
        let rr_raw: u16 = 820;
        let bytes = [
            0x19,
            142,
            0,
            100,
            0,
            rr_raw.to_le_bytes()[0],
            rr_raw.to_le_bytes()[1],
        ];
        let m = parse_hr_measurement(&bytes).unwrap();
        assert_eq!(m.bpm, 142);
        assert_eq!(m.contact, None);
        assert_eq!(m.rr_ms.len(), 1);
        assert!((m.rr_ms[0] - 800.78125).abs() < 0.01);
    }

    #[test]
    fn rejects_implausible_bpm_and_truncated_packets() {
        assert_eq!(parse_hr_measurement(&[]), None);
        assert_eq!(parse_hr_measurement(&[0x00]), None);
        assert_eq!(parse_hr_measurement(&[0x00, 12]), None);
        assert_eq!(parse_hr_measurement(&[0x01, 0xFA, 0x00]), None); // 250 bpm
    }

    #[test]
    fn tracker_establishes_baseline_and_fires_sustained_stress_cue() {
        let mut tracker = BiometricTracker::new("Garmin Fenix 7");
        for i in 0..15 {
            let r = tracker.record(
                t(i as f64 * 2.0),
                &HrMeasurement {
                    bpm: 66,
                    rr_ms: vec![910.0, 900.0],
                    contact: Some(true),
                },
            );
            assert_eq!(r.stress, StressLevel::Calm);
        }
        assert_eq!(tracker.latest().unwrap().baseline_bpm, Some(66));
        assert!(tracker.latest().unwrap().rmssd_ms.is_some());

        // Short spike (< 10s) should not fire a cue.
        tracker.record(
            t(40.0),
            &HrMeasurement {
                bpm: 84,
                rr_ms: vec![],
                contact: None,
            },
        );
        assert!(
            tracker
                .check_stress_cue(t(45.0), Duration::from_secs(180))
                .is_none()
        );

        // Sustained spike (>= 10s) fires a StressSpike cue.
        let r = tracker.record(
            t(52.0),
            &HrMeasurement {
                bpm: 86,
                rr_ms: vec![],
                contact: None,
            },
        );
        assert_eq!(r.stress, StressLevel::High);
        let cue = tracker
            .check_stress_cue(t(52.0), Duration::from_secs(180))
            .expect("sustained spike should emit cue");
        assert_eq!(cue.kind, CueKind::StressSpike);
        assert!(cue.label.contains("+20 bpm"));

        // Cooldown prevents immediate re-fire.
        assert!(
            tracker
                .check_stress_cue(t(60.0), Duration::from_secs(180))
                .is_none()
        );

        let saved = tracker
            .finish()
            .expect("should save downsampled biometrics");
        let summary = summarize(&saved).expect("should summarize");
        assert_eq!(summary.baseline_bpm, 66);
        assert_eq!(summary.peak_bpm, 86);
        assert_eq!(summary.spikes.len(), 1);
        assert_eq!(summary.spikes[0].delta_bpm, 20);
    }
}
