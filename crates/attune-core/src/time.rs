//! Stream time: where a moment sits in a meeting's captured audio.

use std::fmt;
use std::ops::{Add, Sub};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Time since the start of a meeting's captured audio, in whole microseconds.
///
/// Every audio packet, word and speaker segment is stamped on this clock.
/// Paused stretches are not on it: capture stops while paused, so the next
/// packet continues where the last one ended. Microseconds keep equality
/// exact, which `f64` seconds would not. Serialized as seconds (a JSON number),
/// so recorded event files stay readable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamTime(u64);

impl StreamTime {
    pub const ZERO: StreamTime = StreamTime(0);

    pub const fn from_micros(micros: u64) -> Self {
        StreamTime(micros)
    }

    pub const fn from_millis(millis: u64) -> Self {
        StreamTime(millis * 1_000)
    }

    /// Rounds to the nearest microsecond; negative and non-finite values are zero.
    pub fn from_secs_f64(seconds: f64) -> Self {
        if seconds.is_finite() && seconds > 0.0 {
            StreamTime((seconds * 1_000_000.0).round() as u64)
        } else {
            StreamTime::ZERO
        }
    }

    pub const fn as_micros(self) -> u64 {
        self.0
    }

    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1_000_000.0
    }

    /// The time `samples` samples at `sample_rate` Hz after this one.
    pub fn after_samples(self, samples: usize, sample_rate: u32) -> Self {
        let rate = u64::from(sample_rate.max(1));
        StreamTime(self.0 + samples as u64 * 1_000_000 / rate)
    }

    /// The gap from `earlier` to this time, zero when `earlier` is later.
    pub fn since(self, earlier: StreamTime) -> Duration {
        Duration::from_micros(self.0.saturating_sub(earlier.0))
    }
}

impl Add<Duration> for StreamTime {
    type Output = StreamTime;
    fn add(self, rhs: Duration) -> StreamTime {
        StreamTime(self.0 + rhs.as_micros() as u64)
    }
}

impl Sub<Duration> for StreamTime {
    type Output = StreamTime;
    fn sub(self, rhs: Duration) -> StreamTime {
        StreamTime(self.0.saturating_sub(rhs.as_micros() as u64))
    }
}

impl fmt::Display for StreamTime {
    /// `m:ss`, as a transcript shows a passage's start.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seconds = self.0 / 1_000_000;
        write!(f, "{}:{:02}", seconds / 60, seconds % 60)
    }
}

impl Serialize for StreamTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.as_secs_f64())
    }
}

impl<'de> Deserialize<'de> for StreamTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let seconds = f64::deserialize(deserializer)?;
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(serde::de::Error::custom(format!(
                "a stream time is a non-negative number of seconds, not {seconds}"
            )));
        }
        Ok(StreamTime::from_secs_f64(seconds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_time_round_trips_through_json_seconds() {
        let time = StreamTime::from_millis(1_250);
        let json = serde_json::to_string(&time).unwrap();
        assert_eq!(json, "1.25");
        assert_eq!(serde_json::from_str::<StreamTime>(&json).unwrap(), time);
    }

    #[test]
    fn stream_time_rejects_negative_seconds() {
        assert!(serde_json::from_str::<StreamTime>("-1.0").is_err());
    }

    #[test]
    fn stream_time_advances_by_samples() {
        let start = StreamTime::from_millis(1_000);
        assert_eq!(
            start.after_samples(1_600, 16_000),
            StreamTime::from_millis(1_100)
        );
    }

    #[test]
    fn stream_time_displays_minutes_and_seconds() {
        assert_eq!(StreamTime::from_millis(125_400).to_string(), "2:05");
    }
}
