//! `limits.*`: the agents' subscription limits as the engine last saw them, and
//! whether queued messages wait for them. Added in protocol 1.26.

use navak_core::limits::{LimitSource, LimitState, LimitWindow, Rejection};
use navak_core::model::{AgentKind, Timestamp};
use navak_core::provider::{LimitsData, ProviderId};
use serde::{Deserialize, Serialize};

/// One usage window of an agent, with how old the value is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitWindowView {
    /// Which window.
    pub window: LimitWindow,
    /// Share of the window used, from 0.0 to 1.0, when the agent reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    /// Unix time in seconds when the window resets, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    /// Where the value came from.
    pub source: LimitSource,
    /// Unix time in milliseconds when the engine received the value.
    pub received_at: Timestamp,
    /// Milliseconds between `received_at` and the moment the view was made.
    pub age_ms: i64,
    /// False once the window has reset: the share describes the old window and
    /// counts for nothing.
    pub current: bool,
    /// What this window alone puts the agent in.
    pub state: LimitState,
}

/// The `profile` every [`AgentLimits`] carries since protocol 1.32.
pub const LIMITS_PROFILE: &str = "default";

/// What the engine knows about the limits of one agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentLimits {
    /// The agent; the limits are keyed by it alone.
    pub agent: AgentKind,
    /// Always [`LIMITS_PROFILE`] since protocol 1.32, which removed account profiles.
    /// Kept because clients of 1.26 to 1.31 require the field.
    pub profile: String,
    /// The worst state of the windows and of a refusal that still holds.
    pub state: LimitState,
    /// Queued messages of the agent's sessions wait for the limits now. False with
    /// `state` paused when `[limits] pause_queue` is off.
    pub queue_held: bool,
    /// Unix time in milliseconds when the pause ends by itself; absent when nothing
    /// pauses or when only fresh data can end it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<Timestamp>,
    /// Every window reported so far, current or not.
    #[serde(default)]
    pub windows: Vec<LimitWindowView>,
    /// The agent's last refusal for a used-up limit, until data shows work allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<Rejection>,
    /// The custom provider this row is about, with whether it reports limits at all; on
    /// the wire its fields `provider` and `data` sit beside the others. Absent: the
    /// subscription of the built-in provider of `agent`. Added in protocol 1.33: a
    /// client of 1.26 to 1.32 reads such a row as one more row of `agent`, so the engine
    /// sends rows of custom providers only to clients of 1.33 and later.
    #[serde(flatten)]
    pub provider: Option<LimitsProvider>,
}

/// The custom provider a row of [`AgentLimits`] is about. Added in protocol 1.33.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitsProvider {
    /// The provider.
    pub provider: ProviderId,
    /// Whether the provider reports limits; [`LimitsData::None`] for one that does not,
    /// whose row then has no windows.
    #[serde(default, skip_serializing_if = "LimitsData::is_reported")]
    pub data: LimitsData,
}

/// Result of `limits.get`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitsView {
    /// Unix time in milliseconds the view was made at; ages are counted to it.
    pub now: Timestamp,
    /// Percent of a window from which the user is warned.
    pub warn_percent: u8,
    /// Percent of a window from which queued messages wait.
    pub pause_percent: u8,
    /// Whether the engine holds queued messages at `pause_percent`.
    pub pause_queue: bool,
    /// Every agent with known limits, by agent. An agent that has reported nothing
    /// yet is absent. The name is from the time limits were kept per account.
    #[serde(default)]
    pub accounts: Vec<AgentLimits>,
}
