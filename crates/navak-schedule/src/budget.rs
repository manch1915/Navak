//! Limits on a single scheduled run: wall time, turns and share of the subscription limit.
//!
//! The CLI cannot be told to stop at a token or money budget reliably, so Navak enforces
//! the limits it can observe itself. The counters come from outside (the engine counts
//! turns and time, the rate-limit reader reports usage); this module only compares.

use jiff::SignedDuration;

/// Limits for one run of a task; `None` means no limit of that kind.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RunBudget {
    /// Longest wall time a run may take.
    pub max_duration: Option<SignedDuration>,
    /// Most agent turns a run may take.
    pub max_turns: Option<u32>,
    /// Largest share of the subscription limit, in percentage points, that one run may
    /// use up (5.0 means the run stops once it has consumed 5% of the limit).
    pub max_limit_share: Option<f64>,
}

/// What a run has used so far, as measured by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RunCounters {
    /// Wall time since the run started.
    pub elapsed: SignedDuration,
    /// Agent turns completed.
    pub turns: u32,
    /// Percentage points of the subscription limit used since the run started, when the
    /// agent reports usage; `None` when unknown.
    pub limit_share_used: Option<f64>,
}

/// Whether a run may go on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BudgetVerdict {
    /// Every limit still has room.
    Continue,
    /// A limit is reached; the run should be stopped.
    Stop(BudgetExceeded),
}

/// Which limit stopped a run, with the limit and the measured value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BudgetExceeded {
    /// The run took too long.
    Duration {
        /// The limit.
        limit: SignedDuration,
        /// Time used.
        elapsed: SignedDuration,
    },
    /// The run took too many turns.
    Turns {
        /// The limit.
        limit: u32,
        /// Turns used.
        used: u32,
    },
    /// The run used too large a share of the subscription limit.
    LimitShare {
        /// The limit, in percentage points.
        limit: f64,
        /// Share used, in percentage points.
        used: f64,
    },
}

impl RunBudget {
    /// Compares `counters` with the limits. A limit counts as reached when the measured
    /// value is equal to or above it; when several are reached, time is reported first,
    /// then turns, then the subscription share. An unknown share never stops a run.
    pub fn check(&self, counters: &RunCounters) -> BudgetVerdict {
        if let Some(limit) = self.max_duration
            && counters.elapsed >= limit
        {
            return BudgetVerdict::Stop(BudgetExceeded::Duration {
                limit,
                elapsed: counters.elapsed,
            });
        }
        if let Some(limit) = self.max_turns
            && counters.turns >= limit
        {
            return BudgetVerdict::Stop(BudgetExceeded::Turns {
                limit,
                used: counters.turns,
            });
        }
        if let (Some(limit), Some(used)) = (self.max_limit_share, counters.limit_share_used)
            && used >= limit
        {
            return BudgetVerdict::Stop(BudgetExceeded::LimitShare { limit, used });
        }
        BudgetVerdict::Continue
    }
}
