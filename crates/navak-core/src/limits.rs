//! Subscription usage limits of the agents, in one shape for every agent.
//!
//! Each adapter turns what its CLI reports (Claude Code's `rate_limit_event`,
//! Codex's `account/rateLimits/*`) into a [`LimitsUpdate`]. A
//! [`LimitsSnapshot`] keeps the latest value of every window of one agent,
//! and the functions here decide from it, without any clock of their
//! own, whether usage is normal, close to the limit or should stop, when a
//! stop may end, and which values are no longer current.
//!
//! Units: shares of a window run from 0.0 to 1.0; reset times are Unix
//! seconds, as both agents send them; the time a value arrived is Unix
//! milliseconds, like every other [`Timestamp`] in Navak.

use serde::{Deserialize, Serialize};

use crate::event::clip;
use crate::model::{AgentKind, Timestamp};
use crate::provider::ProviderId;

/// Windows a snapshot keeps at most; agents report two or three, so the
/// ceiling only bounds a misbehaving one.
pub const MAX_WINDOWS: usize = 16;

/// Bytes of a window name kept; longer ones are cut.
pub const MAX_NAME_BYTES: usize = 64;

/// Which usage window a value describes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitWindow {
    /// The rolling five-hour window.
    FiveHour,
    /// The weekly window.
    Week,
    /// Any other window, by the name the agent (or Navak, for a window of an
    /// unusual length) gave it, e.g. `seven_day_opus` or `60_minutes`.
    Other(String),
}

impl LimitWindow {
    /// The window an agent names `five_hour` or `seven_day`, or another one
    /// under its own (cut) name.
    pub fn from_name(name: &str) -> Self {
        match name {
            "five_hour" => Self::FiveHour,
            "seven_day" => Self::Week,
            other => Self::Other(clip(other, MAX_NAME_BYTES)),
        }
    }

    /// The window of the given length in minutes: 300 and 10 080 are the
    /// five-hour and weekly windows, anything else is `<N>_minutes`.
    pub fn from_minutes(minutes: i64) -> Self {
        match minutes {
            300 => Self::FiveHour,
            10_080 => Self::Week,
            other => Self::Other(format!("{other}_minutes")),
        }
    }
}

/// Where a value came from; the more direct the source, the more it is
/// trusted when values disagree later on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitSource {
    /// An event in the agent's output stream, sent along with a turn.
    StreamEvent,
    /// The data the agent hands to a status-line command.
    StatusLine,
    /// The answer to a method Navak called to read the limits.
    MethodReply,
}

/// What Navak knows about one usage window of one agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RateLimit {
    /// The agent the window belongs to.
    pub agent: AgentKind,
    /// Which window.
    pub window: LimitWindow,
    /// Share of the window already used, from 0.0 to 1.0, when reported.
    pub used: Option<f64>,
    /// Unix time in seconds when the window resets, when reported.
    pub resets_at: Option<i64>,
    /// Where the value came from.
    pub source: LimitSource,
    /// Unix time in milliseconds when Navak received the value; the age a
    /// client shows is counted from it.
    pub received_at: Timestamp,
}

impl RateLimit {
    /// Whether the value still describes the window: it does until the window
    /// resets, after which the old share says nothing about the new window.
    pub fn is_current(&self, now: Timestamp) -> bool {
        self.resets_at
            .is_none_or(|resets_at| resets_at.saturating_mul(1000) > now)
    }

    /// How old the value is, in milliseconds; never negative.
    pub fn age_ms(&self, now: Timestamp) -> i64 {
        now.saturating_sub(self.received_at).max(0)
    }
}

/// The agent refused work because a limit was used up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rejection {
    /// The window that ran out, when the agent said which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<LimitWindow>,
    /// Unix time in seconds when work is allowed again, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    /// Where the refusal came from.
    pub source: LimitSource,
    /// Unix time in milliseconds when Navak received it.
    pub received_at: Timestamp,
}

/// What one message of an agent said about its limits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitsUpdate {
    /// The agent that sent it.
    pub agent: AgentKind,
    /// Windows the message reported; one it left out keeps its last value.
    #[serde(default)]
    pub windows: Vec<RateLimit>,
    /// Present when the message says a limit is used up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<Rejection>,
    /// Entries of the message that could not be read and were skipped.
    #[serde(default)]
    pub skipped: u32,
    /// The custom provider of the session the message came from; absent for
    /// the built-in provider of `agent`. The subscription limits of `agent`
    /// take only updates without one: a custom provider's limits say nothing
    /// about the user's subscription.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
}

impl LimitsUpdate {
    /// An update of `agent` with nothing in it yet.
    pub fn new(agent: AgentKind) -> Self {
        Self {
            agent,
            windows: Vec::new(),
            rejection: None,
            skipped: 0,
            provider: None,
        }
    }

    /// Whether the update came from a session on the built-in provider of its
    /// agent, so it describes the user's subscription.
    pub fn is_from_builtin_provider(&self) -> bool {
        self.provider.is_none()
    }

    /// Whether the update carries anything besides skipped entries.
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.rejection.is_none()
    }
}

/// How close an agent is to its limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitState {
    /// Nothing to report.
    Normal,
    /// A window is past the warning threshold.
    Warning,
    /// A window is past the pause threshold, or the agent refused work:
    /// queued work should wait.
    Paused,
}

/// The thresholds the state is decided by.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Thresholds {
    /// Share of a window from which the user is warned.
    pub warn_at: f64,
    /// Share of a window from which queued work waits.
    pub pause_at: f64,
    /// How long after a reset a pause still holds, in milliseconds: the
    /// agent's clock and the server's may differ, and a turn started a moment
    /// too early is refused.
    pub resume_margin_ms: i64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            warn_at: 0.80,
            pause_at: 0.95,
            resume_margin_ms: 60_000,
        }
    }
}

/// The state one window puts its agent in.
///
/// A window past `pause_at` pauses until its reset plus the margin; any other
/// value stops counting once the window resets.
pub fn window_state(limit: &RateLimit, now: Timestamp, thresholds: &Thresholds) -> LimitState {
    let Some(used) = limit.used else {
        return LimitState::Normal;
    };
    if used >= thresholds.pause_at {
        let held = limit.resets_at.is_none_or(|resets_at| {
            now < reset_ms(resets_at).saturating_add(thresholds.resume_margin_ms)
        });
        if held {
            return LimitState::Paused;
        }
    }
    if !limit.is_current(now) {
        return LimitState::Normal;
    }
    if used >= thresholds.warn_at {
        LimitState::Warning
    } else {
        LimitState::Normal
    }
}

/// Whether a refusal still holds: until its reset plus the margin, or, when
/// the reset time is unknown, until a later update clears it.
pub fn rejection_holds(rejection: &Rejection, now: Timestamp, thresholds: &Thresholds) -> bool {
    rejection.resets_at.is_none_or(|resets_at| {
        now < reset_ms(resets_at).saturating_add(thresholds.resume_margin_ms)
    })
}

/// The latest known limits of one agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitsSnapshot {
    /// The agent.
    pub agent: AgentKind,
    /// The last value of every window reported, at most [`MAX_WINDOWS`].
    pub windows: Vec<RateLimit>,
    /// The last refusal, until a later update shows work allowed again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<Rejection>,
}

impl LimitsSnapshot {
    /// An empty snapshot of `agent`.
    pub fn new(agent: AgentKind) -> Self {
        Self {
            agent,
            windows: Vec::new(),
            rejection: None,
        }
    }

    /// Takes in an update of the same agent; returns `false` and changes
    /// nothing for an update of another one.
    ///
    /// A window takes the newer value; a window the update leaves out keeps
    /// its own (Codex sends sparse updates). A refusal is kept until a later
    /// update reports windows without one.
    pub fn merge(&mut self, update: &LimitsUpdate) -> bool {
        // A custom provider's limits are not the subscription's: taking them
        // would pause the user's own sessions for another company's quota.
        if update.agent != self.agent || !update.is_from_builtin_provider() {
            return false;
        }
        for limit in &update.windows {
            let known = self
                .windows
                .iter()
                .position(|known| known.window == limit.window);
            match known {
                Some(index) if self.windows[index].received_at <= limit.received_at => {
                    self.windows[index] = limit.clone();
                }
                Some(_) => {}
                None if self.windows.len() < MAX_WINDOWS => self.windows.push(limit.clone()),
                None => {}
            }
        }
        match &update.rejection {
            Some(rejection) => {
                let mut rejection = rejection.clone();
                if rejection.resets_at.is_none() {
                    rejection.resets_at = rejection
                        .window
                        .as_ref()
                        .and_then(|window| self.window(window))
                        .and_then(|limit| limit.resets_at);
                }
                self.rejection = Some(rejection);
            }
            None => {
                let newer = update.windows.iter().map(|limit| limit.received_at).max();
                if let (Some(newer), Some(known)) = (newer, &self.rejection)
                    && newer >= known.received_at
                {
                    self.rejection = None;
                }
            }
        }
        true
    }

    /// The last value of a window, current or not.
    pub fn window(&self, window: &LimitWindow) -> Option<&RateLimit> {
        self.windows.iter().find(|limit| &limit.window == window)
    }

    /// The windows whose values still describe them; a value from before a
    /// reset is never shown as current.
    pub fn current(&self, now: Timestamp) -> impl Iterator<Item = &RateLimit> {
        self.windows
            .iter()
            .filter(move |limit| limit.is_current(now))
    }

    /// The agent's state: the worst of its windows and of the refusal.
    pub fn state(&self, now: Timestamp, thresholds: &Thresholds) -> LimitState {
        let refused = self
            .rejection
            .as_ref()
            .is_some_and(|rejection| rejection_holds(rejection, now, thresholds));
        if refused {
            return LimitState::Paused;
        }
        self.windows
            .iter()
            .map(|limit| window_state(limit, now, thresholds))
            .max()
            .unwrap_or(LimitState::Normal)
    }

    /// When a pause ends by itself, in Unix milliseconds: the latest reset,
    /// plus the margin, of everything that pauses now. `None` when nothing
    /// pauses, or when something pauses with no known reset time (a later
    /// update has to end it).
    pub fn resume_at(&self, now: Timestamp, thresholds: &Thresholds) -> Option<Timestamp> {
        let mut resets = Vec::new();
        if let Some(rejection) = &self.rejection
            && rejection_holds(rejection, now, thresholds)
        {
            resets.push(rejection.resets_at);
        }
        for limit in &self.windows {
            if window_state(limit, now, thresholds) == LimitState::Paused {
                resets.push(limit.resets_at);
            }
        }
        if resets.is_empty() {
            return None;
        }
        let mut latest = i64::MIN;
        for reset in resets {
            latest = latest.max(reset_ms(reset?).saturating_add(thresholds.resume_margin_ms));
        }
        Some(latest)
    }
}

/// A share in 0.0..=1.0 from a reported fraction: above 1.0 means over the
/// limit and counts as 1.0; a negative or non-finite value is unreadable.
pub fn share_from_fraction(value: f64) -> Option<f64> {
    (value.is_finite() && value >= 0.0).then(|| value.min(1.0))
}

/// A share in 0.0..=1.0 from a reported percentage (0–100, more when over
/// the limit).
pub fn share_from_percent(value: f64) -> Option<f64> {
    share_from_fraction(value / 100.0)
}

/// The current time as a `received_at`, for adapters stamping what they
/// read; everything that decides takes the time as a parameter instead.
pub fn received_now() -> Timestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            Timestamp::try_from(elapsed.as_millis()).unwrap_or(Timestamp::MAX)
        })
}

fn reset_ms(resets_at: i64) -> Timestamp {
    resets_at.saturating_mul(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Timestamp = 1_000_000_000;
    const RESET: i64 = 1_000_000 + 3600;

    fn limit(window: LimitWindow, used: f64) -> RateLimit {
        RateLimit {
            agent: AgentKind::Claude,
            window,
            used: Some(used),
            resets_at: Some(RESET),
            source: LimitSource::StreamEvent,
            received_at: NOW,
        }
    }

    fn update(windows: Vec<RateLimit>) -> LimitsUpdate {
        LimitsUpdate {
            windows,
            ..LimitsUpdate::new(AgentKind::Claude)
        }
    }

    fn snapshot(windows: Vec<RateLimit>) -> LimitsSnapshot {
        let mut snapshot = LimitsSnapshot::new(AgentKind::Claude);
        snapshot.merge(&update(windows));
        snapshot
    }

    fn rejection(resets_at: Option<i64>) -> Rejection {
        Rejection {
            window: Some(LimitWindow::FiveHour),
            resets_at,
            source: LimitSource::StreamEvent,
            received_at: NOW,
        }
    }

    #[test]
    fn agent_names_and_lengths_map_to_the_two_known_windows() {
        assert_eq!(
            [
                LimitWindow::from_name("five_hour"),
                LimitWindow::from_name("seven_day"),
                LimitWindow::from_minutes(300),
                LimitWindow::from_minutes(10_080),
            ],
            [
                LimitWindow::FiveHour,
                LimitWindow::Week,
                LimitWindow::FiveHour,
                LimitWindow::Week
            ]
        );
    }

    #[test]
    fn an_unknown_window_is_kept_under_its_own_name() {
        assert_eq!(
            (
                LimitWindow::from_name("seven_day_opus"),
                LimitWindow::from_minutes(60)
            ),
            (
                LimitWindow::Other("seven_day_opus".into()),
                LimitWindow::Other("60_minutes".into())
            )
        );
    }

    #[test]
    fn usage_below_the_warning_threshold_is_normal() {
        let state =
            snapshot(vec![limit(LimitWindow::FiveHour, 0.79)]).state(NOW, &Thresholds::default());
        assert_eq!(state, LimitState::Normal);
    }

    #[test]
    fn usage_from_the_warning_threshold_warns() {
        let state =
            snapshot(vec![limit(LimitWindow::FiveHour, 0.80)]).state(NOW, &Thresholds::default());
        assert_eq!(state, LimitState::Warning);
    }

    #[test]
    fn usage_from_the_pause_threshold_pauses() {
        let state = snapshot(vec![
            limit(LimitWindow::FiveHour, 0.10),
            limit(LimitWindow::Week, 0.95),
        ])
        .state(NOW, &Thresholds::default());
        assert_eq!(state, LimitState::Paused);
    }

    #[test]
    fn thresholds_are_parameters() {
        let thresholds = Thresholds {
            warn_at: 0.5,
            pause_at: 0.6,
            resume_margin_ms: 0,
        };
        let state = snapshot(vec![limit(LimitWindow::Week, 0.55)]).state(NOW, &thresholds);
        assert_eq!(state, LimitState::Warning);
    }

    #[test]
    fn an_update_from_a_custom_provider_should_not_touch_the_subscription() {
        let mut snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 0.2)]);
        let before = snapshot.clone();

        let taken = snapshot.merge(&LimitsUpdate {
            rejection: Some(rejection(Some(RESET))),
            provider: Some(ProviderId::parse("p-deepseek").unwrap()),
            ..LimitsUpdate::new(AgentKind::Claude)
        });

        assert!(!taken);
        assert_eq!(snapshot, before);
        let wire = serde_json::to_value(LimitsUpdate::new(AgentKind::Claude)).unwrap();
        assert!(wire.get("provider").is_none());
    }

    #[test]
    fn a_refusal_pauses_whatever_the_share() {
        let mut snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 0.2)]);
        snapshot.merge(&LimitsUpdate {
            rejection: Some(rejection(Some(RESET))),
            ..LimitsUpdate::new(AgentKind::Claude)
        });
        assert_eq!(
            snapshot.state(NOW, &Thresholds::default()),
            LimitState::Paused
        );
    }

    #[test]
    fn a_refusal_without_a_reset_takes_the_reset_of_its_window() {
        let mut snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 1.0)]);
        snapshot.merge(&LimitsUpdate {
            rejection: Some(rejection(None)),
            ..LimitsUpdate::new(AgentKind::Claude)
        });
        assert_eq!(
            snapshot.rejection.and_then(|rejection| rejection.resets_at),
            Some(RESET)
        );
    }

    #[test]
    fn a_later_update_without_a_refusal_clears_it() {
        let mut snapshot = LimitsSnapshot::new(AgentKind::Claude);
        snapshot.merge(&LimitsUpdate {
            rejection: Some(rejection(None)),
            ..LimitsUpdate::new(AgentKind::Claude)
        });
        let mut later = limit(LimitWindow::FiveHour, 0.1);
        later.received_at = NOW + 1;
        snapshot.merge(&update(vec![later]));
        assert_eq!(snapshot.rejection, None);
    }

    #[test]
    fn a_pause_lifts_at_the_reset_plus_the_margin() {
        let thresholds = Thresholds::default();
        let snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 0.97)]);
        let resume = RESET * 1000 + thresholds.resume_margin_ms;
        assert_eq!(
            (
                snapshot.resume_at(NOW, &thresholds),
                snapshot.state(resume - 1, &thresholds),
                snapshot.state(resume, &thresholds),
            ),
            (Some(resume), LimitState::Paused, LimitState::Normal)
        );
    }

    #[test]
    fn a_pause_lifts_only_when_every_pausing_window_reset() {
        let thresholds = Thresholds::default();
        let mut week = limit(LimitWindow::Week, 1.0);
        week.resets_at = Some(RESET + 86_400);
        let snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 1.0), week]);
        assert_eq!(
            snapshot.resume_at(NOW, &thresholds),
            Some((RESET + 86_400) * 1000 + thresholds.resume_margin_ms)
        );
    }

    #[test]
    fn a_refusal_with_no_known_reset_has_no_resume_time() {
        let mut snapshot = LimitsSnapshot::new(AgentKind::Codex);
        snapshot.merge(&LimitsUpdate {
            rejection: Some(Rejection {
                window: None,
                ..rejection(None)
            }),
            ..LimitsUpdate::new(AgentKind::Codex)
        });
        assert_eq!(snapshot.resume_at(NOW, &Thresholds::default()), None);
    }

    #[test]
    fn nothing_paused_has_no_resume_time() {
        let snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 0.5)]);
        assert_eq!(snapshot.resume_at(NOW, &Thresholds::default()), None);
    }

    #[test]
    fn a_value_from_before_the_reset_is_not_current() {
        let snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 0.9)]);
        let after = RESET * 1000;
        assert_eq!(
            (
                snapshot.current(after - 1).count(),
                snapshot.current(after).count()
            ),
            (1, 0)
        );
    }

    #[test]
    fn a_warning_ends_when_the_window_resets() {
        let snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 0.85)]);
        assert_eq!(
            snapshot.state(RESET * 1000, &Thresholds::default()),
            LimitState::Normal
        );
    }

    #[test]
    fn age_counts_from_receipt() {
        assert_eq!(
            limit(LimitWindow::Week, 0.1).age_ms(NOW + 3_600_000),
            3_600_000
        );
    }

    #[test]
    fn an_older_value_does_not_replace_a_newer_one() {
        let mut snapshot = snapshot(vec![limit(LimitWindow::FiveHour, 0.5)]);
        let mut older = limit(LimitWindow::FiveHour, 0.1);
        older.received_at = NOW - 1;
        snapshot.merge(&update(vec![older]));
        assert_eq!(
            snapshot
                .window(&LimitWindow::FiveHour)
                .and_then(|limit| limit.used),
            Some(0.5)
        );
    }

    #[test]
    fn a_sparse_update_keeps_the_windows_it_leaves_out() {
        let mut snapshot = snapshot(vec![
            limit(LimitWindow::FiveHour, 0.5),
            limit(LimitWindow::Week, 0.2),
        ]);
        snapshot.merge(&update(vec![limit(LimitWindow::FiveHour, 0.6)]));
        assert_eq!(
            snapshot.window(&LimitWindow::Week).and_then(|l| l.used),
            Some(0.2)
        );
    }

    #[test]
    fn an_update_of_another_agent_is_not_merged() {
        let mut snapshot = LimitsSnapshot::new(AgentKind::Codex);
        let merged = snapshot.merge(&update(vec![limit(LimitWindow::FiveHour, 0.5)]));
        assert!(!merged && snapshot.windows.is_empty());
    }

    #[test]
    fn windows_are_bounded() {
        let mut snapshot = LimitsSnapshot::new(AgentKind::Claude);
        let many = (0..MAX_WINDOWS + 5)
            .map(|i| limit(LimitWindow::Other(format!("w{i}")), 0.1))
            .collect();
        snapshot.merge(&update(many));
        assert_eq!(snapshot.windows.len(), MAX_WINDOWS);
    }

    #[test]
    fn shares_are_clamped_and_garbage_is_unreadable() {
        assert_eq!(
            [
                share_from_percent(38.0),
                share_from_percent(140.0),
                share_from_fraction(-0.1),
                share_from_fraction(f64::NAN),
            ],
            [Some(0.38), Some(1.0), None, None]
        );
    }

    #[test]
    fn an_update_round_trips_through_json() {
        let original = LimitsUpdate {
            rejection: Some(rejection(Some(RESET))),
            skipped: 2,
            ..update(vec![limit(LimitWindow::Other("overage".into()), 0.3)])
        };
        let json = serde_json::to_string(&original).unwrap_or_default();
        let read: Option<LimitsUpdate> = serde_json::from_str(&json).ok();
        assert_eq!(read, Some(original));
    }
}
