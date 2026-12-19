//! Retry policy of the bridge: the pause between attempts and what the window
//! shows during an outage. Pure logic over explicit instants, so it is tested
//! without waiting.

use std::time::Duration;

use tokio::time::Instant;

use super::{LinkState, UnavailableReason};

/// First pause ceiling. A local pipe answers in microseconds; an engine that
/// is restarting binds its pipe within a few hundred milliseconds, so the
/// first retries come quickly.
pub(crate) const BACKOFF_BASE: Duration = Duration::from_millis(100);

/// Largest pause ceiling. Keeps an engine that stays down from costing the
/// window measurable CPU, while a returning engine is found within seconds.
pub(crate) const BACKOFF_CAP: Duration = Duration::from_secs(5);

/// A connection that lived at least this long resets the pause. A shorter one
/// keeps the pause growing, so an engine that accepts and then drops us at
/// once is not hammered.
pub(crate) const STABLE_AFTER: Duration = Duration::from_secs(3);

/// An outage shorter than this changes nothing on screen. An engine restart
/// takes 100–300 ms; showing it would make the status bar blink.
pub(crate) const SHOW_OUTAGE_AFTER: Duration = Duration::from_secs(1);

/// How long an engine started by the window may take before the window stops
/// saying it is (re)connecting and says the engine is unavailable. Same limit
/// as `navak engine start` gives a fresh engine.
pub(crate) const LAUNCH_GRACE: Duration = Duration::from_secs(20);

/// Picks the actual pause within a ceiling.
pub(crate) type Jitter = Box<dyn FnMut(Duration) -> Duration + Send>;

/// Full jitter: uniformly random between zero and the ceiling, so windows
/// that lost the same engine do not retry in step.
pub(crate) fn full_jitter() -> Jitter {
    Box::new(|ceiling| {
        let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(fastrand::u64(0..=millis))
    })
}

/// Exponential ceiling for the pause between attempts.
#[derive(Debug)]
pub(crate) struct Backoff {
    base: Duration,
    cap: Duration,
    stable_after: Duration,
    ceiling: Duration,
}

impl Backoff {
    pub(crate) fn new(base: Duration, cap: Duration, stable_after: Duration) -> Self {
        Self {
            base,
            cap,
            stable_after,
            ceiling: base,
        }
    }

    /// The ceiling for the coming pause; the next one is twice as high, up to
    /// the cap.
    pub(crate) fn next_ceiling(&mut self) -> Duration {
        let current = self.ceiling;
        self.ceiling = self.ceiling.saturating_mul(2).min(self.cap);
        current
    }

    /// A connection ended after `lived`: reset the ceiling if it was stable.
    pub(crate) fn connection_ended(&mut self, lived: Duration) {
        if lived >= self.stable_after {
            self.ceiling = self.base;
        }
    }
}

/// Timing of what the window is told during an outage.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Display {
    /// See [`SHOW_OUTAGE_AFTER`].
    pub(crate) show_after: Duration,
    /// See [`LAUNCH_GRACE`].
    pub(crate) launch_grace: Duration,
    /// Whether the bridge may start the engine at all.
    pub(crate) can_launch: bool,
}

/// One period without a working connection: from the bridge's start or from a
/// lost connection until the next successful handshake.
#[derive(Debug)]
pub(crate) struct Outage {
    since: Instant,
    /// The outage began with a lost connection, not with the window's start.
    after_loss: bool,
    last_failure: Option<UnavailableReason>,
    launched_at: Option<Instant>,
    launch_failed: bool,
    /// Once "unavailable" is on screen it stays until a connection succeeds.
    unavailable_shown: bool,
}

impl Outage {
    /// The outage every bridge starts in.
    pub(crate) fn at_start(now: Instant) -> Self {
        Self::new(now, false)
    }

    /// An outage after an established connection was lost.
    pub(crate) fn after_loss(now: Instant) -> Self {
        Self::new(now, true)
    }

    fn new(since: Instant, after_loss: bool) -> Self {
        Self {
            since,
            after_loss,
            last_failure: None,
            launched_at: None,
            launch_failed: false,
            unavailable_shown: false,
        }
    }

    /// A connection attempt failed.
    pub(crate) fn record_failure(&mut self, reason: UnavailableReason) {
        self.last_failure = Some(reason);
    }

    /// Whether to start the engine now: only when nobody listens on the pipe,
    /// and at most once per outage. A busy or incompatible engine exists, and
    /// starting another one would not help.
    pub(crate) fn should_launch(&self, reason: UnavailableReason, display: &Display) -> bool {
        display.can_launch
            && reason == UnavailableReason::NotRunning
            && self.launched_at.is_none()
            && !self.launch_failed
    }

    /// The engine was started (`ok`) or could not be.
    pub(crate) fn record_launch(&mut self, now: Instant, ok: bool) {
        if ok {
            self.launched_at = Some(now);
        } else {
            self.launch_failed = true;
        }
    }

    /// What the window should show now, or `None` to leave the screen as it
    /// is (the outage is too short to mention, or nothing has failed yet).
    pub(crate) fn visible(&mut self, now: Instant, display: &Display) -> Option<LinkState> {
        if now < self.since + display.show_after {
            return None;
        }
        let in_progress = if self.after_loss {
            LinkState::Reconnecting
        } else {
            LinkState::Connecting
        };
        let Some(reason) = self.last_failure else {
            // Only an attempt that is still running: say so after a loss;
            // at start, "connecting" is already on screen.
            return Some(in_progress);
        };
        if self.launch_failed {
            return Some(self.unavailable(UnavailableReason::LaunchFailed));
        }
        let transient = matches!(
            reason,
            UnavailableReason::NotRunning | UnavailableReason::ConnectionLost
        );
        let launch_pending = match self.launched_at {
            Some(at) => now < at + display.launch_grace,
            // Nobody will start the engine, so "not running" is final.
            None => reason == UnavailableReason::ConnectionLost,
        };
        if transient && launch_pending && !self.unavailable_shown {
            Some(in_progress)
        } else {
            Some(self.unavailable(reason))
        }
    }

    fn unavailable(&mut self, reason: UnavailableReason) -> LinkState {
        self.unavailable_shown = true;
        LinkState::Unavailable(reason)
    }

    /// The next instant at which [`Outage::visible`] may change by time
    /// alone, so a pause can wake up for it.
    pub(crate) fn next_change(&self, now: Instant, display: &Display) -> Option<Instant> {
        let reveal = self.since + display.show_after;
        if now < reveal {
            return Some(reveal);
        }
        self.launched_at
            .map(|at| at + display.launch_grace)
            .filter(|deadline| now < *deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Display = Display {
        show_after: Duration::from_secs(1),
        launch_grace: Duration::from_secs(20),
        can_launch: true,
    };

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let mut backoff = Backoff::new(ms(100), ms(5000), ms(3000));
        let ceilings: Vec<u64> = (0..9)
            .map(|_| u64::try_from(backoff.next_ceiling().as_millis()).unwrap_or(0))
            .collect();
        assert_eq!(ceilings, [100, 200, 400, 800, 1600, 3200, 5000, 5000, 5000]);
    }

    #[test]
    fn backoff_resets_only_after_a_stable_connection() {
        let mut backoff = Backoff::new(ms(100), ms(5000), ms(3000));
        for _ in 0..4 {
            backoff.next_ceiling();
        }
        backoff.connection_ended(ms(2999));
        assert_eq!(
            backoff.next_ceiling(),
            ms(1600),
            "a short connection keeps growing"
        );
        backoff.connection_ended(ms(3000));
        assert_eq!(
            backoff.next_ceiling(),
            ms(100),
            "a stable connection resets"
        );
    }

    #[test]
    fn full_jitter_stays_within_the_ceiling() {
        let mut jitter = full_jitter();
        for _ in 0..1000 {
            assert!(jitter(ms(250)) <= ms(250));
        }
        assert_eq!(jitter(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn a_short_outage_changes_nothing_on_screen() {
        let start = Instant::now();
        let mut outage = Outage::after_loss(start);
        outage.record_failure(UnavailableReason::NotRunning);
        assert_eq!(outage.visible(start + ms(999), &DISPLAY), None);
        assert_eq!(outage.next_change(start, &DISPLAY), Some(start + ms(1000)));
    }

    #[test]
    fn after_a_loss_the_window_says_it_is_reconnecting_while_the_engine_starts() {
        let start = Instant::now();
        let mut outage = Outage::after_loss(start);
        outage.record_failure(UnavailableReason::NotRunning);
        assert!(outage.should_launch(UnavailableReason::NotRunning, &DISPLAY));
        outage.record_launch(start, true);
        assert!(!outage.should_launch(UnavailableReason::NotRunning, &DISPLAY));
        assert_eq!(
            outage.visible(start + ms(1500), &DISPLAY),
            Some(LinkState::Reconnecting)
        );
        // The started engine never answered: unavailable, and it stays.
        assert_eq!(
            outage.visible(start + Duration::from_secs(21), &DISPLAY),
            Some(LinkState::Unavailable(UnavailableReason::NotRunning))
        );
        outage.record_failure(UnavailableReason::ConnectionLost);
        assert_eq!(
            outage.visible(start + Duration::from_secs(22), &DISPLAY),
            Some(LinkState::Unavailable(UnavailableReason::ConnectionLost))
        );
    }

    #[test]
    fn at_start_a_missing_engine_keeps_connecting_until_the_grace_ends() {
        let start = Instant::now();
        let mut outage = Outage::at_start(start);
        outage.record_failure(UnavailableReason::NotRunning);
        outage.record_launch(start, true);
        assert_eq!(
            outage.visible(start + ms(1500), &DISPLAY),
            Some(LinkState::Connecting)
        );
    }

    #[test]
    fn without_launching_a_missing_engine_is_unavailable_after_the_threshold() {
        let display = Display {
            can_launch: false,
            ..DISPLAY
        };
        let start = Instant::now();
        let mut outage = Outage::at_start(start);
        outage.record_failure(UnavailableReason::NotRunning);
        assert!(!outage.should_launch(UnavailableReason::NotRunning, &display));
        assert_eq!(
            outage.visible(start + ms(1000), &display),
            Some(LinkState::Unavailable(UnavailableReason::NotRunning))
        );
    }

    #[test]
    fn busy_or_incompatible_engines_are_not_started_and_shown_as_such() {
        for reason in [UnavailableReason::Busy, UnavailableReason::Incompatible] {
            let start = Instant::now();
            let mut outage = Outage::after_loss(start);
            outage.record_failure(reason);
            assert!(!outage.should_launch(reason, &DISPLAY));
            assert_eq!(
                outage.visible(start + ms(1000), &DISPLAY),
                Some(LinkState::Unavailable(reason))
            );
        }
    }

    #[test]
    fn a_failed_launch_is_shown_and_not_retried() {
        let start = Instant::now();
        let mut outage = Outage::after_loss(start);
        outage.record_failure(UnavailableReason::NotRunning);
        outage.record_launch(start, false);
        assert!(!outage.should_launch(UnavailableReason::NotRunning, &DISPLAY));
        assert_eq!(
            outage.visible(start + ms(1000), &DISPLAY),
            Some(LinkState::Unavailable(UnavailableReason::LaunchFailed))
        );
    }
}
