//! When the voice process should exit: after a stretch with no dictation.
//!
//! The model takes hundreds of megabytes, so the process lives only while it is being used.
//! Time is passed in by the caller, which keeps the logic testable without sleeping.

use std::time::{Duration, Instant};

/// Idle time after which the voice process exits.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(60);

/// Tracks the last activity and whether work is in progress.
#[derive(Debug, Clone)]
pub struct IdleTimer {
    timeout: Duration,
    last_activity: Instant,
    busy: bool,
}

impl IdleTimer {
    /// A timer that starts counting at `now`.
    pub fn new(timeout: Duration, now: Instant) -> Self {
        Self {
            timeout,
            last_activity: now,
            busy: false,
        }
    }

    /// Records activity at `now` and restarts the countdown.
    pub fn touch(&mut self, now: Instant) {
        self.last_activity = self.last_activity.max(now);
    }

    /// Marks recording or recognition as running (never exit) or finished (count from `now`).
    pub fn set_busy(&mut self, busy: bool, now: Instant) {
        self.busy = busy;
        self.touch(now);
    }

    /// Whether the process should exit at `now`.
    pub fn should_exit(&self, now: Instant) -> bool {
        !self.busy && now.saturating_duration_since(self.last_activity) >= self.timeout
    }

    /// Time left before exit at `now`; `None` while busy. Useful as a wait timeout.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        if self.busy {
            return None;
        }
        Some(
            self.timeout
                .saturating_sub(now.saturating_duration_since(self.last_activity)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn exits_after_the_timeout_only() {
        let t0 = Instant::now();
        let timer = IdleTimer::new(DEFAULT_IDLE_EXIT, t0);
        assert!(!timer.should_exit(t0 + 59 * S));
        assert!(timer.should_exit(t0 + 60 * S));
        assert_eq!(timer.remaining(t0 + 45 * S), Some(15 * S));
        assert_eq!(timer.remaining(t0 + 90 * S), Some(Duration::ZERO));
    }

    #[test]
    fn activity_restarts_the_countdown() {
        let t0 = Instant::now();
        let mut timer = IdleTimer::new(DEFAULT_IDLE_EXIT, t0);
        timer.touch(t0 + 50 * S);
        assert!(!timer.should_exit(t0 + 100 * S));
        assert!(timer.should_exit(t0 + 110 * S));
    }

    #[test]
    fn never_exits_while_busy() {
        let t0 = Instant::now();
        let mut timer = IdleTimer::new(DEFAULT_IDLE_EXIT, t0);
        timer.set_busy(true, t0 + S);
        assert!(!timer.should_exit(t0 + 3600 * S));
        assert_eq!(timer.remaining(t0 + 3600 * S), None);
        timer.set_busy(false, t0 + 3600 * S);
        assert!(!timer.should_exit(t0 + 3650 * S));
        assert!(timer.should_exit(t0 + 3660 * S));
    }

    #[test]
    fn an_older_timestamp_does_not_move_the_clock_back() {
        let t0 = Instant::now();
        let mut timer = IdleTimer::new(DEFAULT_IDLE_EXIT, t0 + 30 * S);
        timer.touch(t0);
        assert!(!timer.should_exit(t0 + 80 * S));
        assert!(timer.should_exit(t0 + 90 * S));
    }
}
