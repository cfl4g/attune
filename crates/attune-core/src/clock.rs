//! The one place that reads the wall clock. Everything else takes a [`Clock`],
//! so timing logic runs under a test clock (clippy.toml forbids
//! `Instant::now` and `SystemTime::now` elsewhere).

use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// A source of the current time.
pub trait Clock: Send + Sync {
    /// A monotonic instant, for intervals and pacing.
    fn now(&self) -> Instant;
    /// Wall-clock time, for what a person reads (a meeting's date).
    fn wall(&self) -> SystemTime;
    /// Waits `duration`. The system clock sleeps; a test clock advances.
    fn sleep(&self, duration: Duration);
}

/// The real clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    #[allow(
        clippy::disallowed_methods,
        reason = "the clock module is the one reader"
    )]
    fn now(&self) -> Instant {
        Instant::now()
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "the clock module is the one reader"
    )]
    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The shared real clock, for wiring at startup.
pub fn system() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}

/// A clock that moves only when told to: `sleep` and `advance` move it.
#[derive(Debug)]
pub struct ManualClock {
    start: Instant,
    wall_start: SystemTime,
    elapsed: Mutex<Duration>,
}

impl ManualClock {
    pub fn new() -> Self {
        let real = SystemClock;
        ManualClock {
            start: real.now(),
            wall_start: real.wall(),
            elapsed: Mutex::new(Duration::ZERO),
        }
    }

    /// A clock whose wall time starts at `wall`: dates that stay the same
    /// from run to run, for scenes and goldens.
    pub fn starting_at(wall: SystemTime) -> Self {
        ManualClock {
            wall_start: wall,
            ..ManualClock::new()
        }
    }

    pub fn advance(&self, by: Duration) {
        let mut elapsed = self.elapsed.lock().unwrap_or_else(|e| e.into_inner());
        *elapsed += by;
    }

    pub fn elapsed(&self) -> Duration {
        *self.elapsed.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed()
    }

    fn wall(&self) -> SystemTime {
        self.wall_start + self.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        self.advance(duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_moves_only_when_slept() {
        let clock = ManualClock::new();
        let before = clock.now();
        assert_eq!(clock.now(), before);
        clock.sleep(Duration::from_millis(250));
        assert_eq!(clock.now() - before, Duration::from_millis(250));
    }
}
