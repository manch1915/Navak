//! The review of a diff by two agents: `reviews.*`. Added in protocol 1.20.
//!
//! First `reviews.estimate`: the engine reads the diff and says what a run would cost
//! (turns, size of the diff, rough tokens); nothing runs. Then `reviews.start` with the
//! estimate's id: the run starts in the background, and `review.progress` and
//! `review.done` follow it. Starting the same estimate again returns the same run. The
//! report comes from `reviews.get`; `reviews.cancel` stops a run at any point.

use navak_core::model::{AgentKind, SessionId, Timestamp};
pub use navak_core::review_run::{
    FindingStatus, NoteKind, ReviewDiff, ReviewFinding, ReviewNote, ReviewProviders, ReviewReport,
    ReviewRun, ReviewSide, ReviewStage, ReviewState, ReviewerPick, Severity, Verdict,
};
use serde::{Deserialize, Serialize};

/// The provider and model a client picks for each side of a review; a side left out is
/// chosen by the engine. Added in protocol 1.33.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPicks {
    /// The side that looks for findings first; its runtime overrides `agent_a`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a: Option<ReviewerPick>,
    /// The side that gives verdicts; its runtime overrides `agent_b`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<ReviewerPick>,
}

/// Largest diff a review takes, in bytes of patch text; a larger one is refused with
/// `too_large`.
pub const MAX_REVIEW_DIFF_BYTES: usize = 256 * 1024;
/// How long each agent's turn may take when the client names nothing, in seconds.
pub const DEFAULT_REVIEW_TIMEOUT_SECONDS: u32 = 900;
/// Shortest and longest time a client may give each turn, in seconds.
pub const REVIEW_TIMEOUT_SECONDS: std::ops::RangeInclusive<u32> = 1..=3600;
/// How long an estimate can be started, in seconds.
pub const REVIEW_ESTIMATE_TTL_SECONDS: u32 = 600;

/// Parameters of `reviews.estimate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEstimateQuery {
    /// The session whose folder (its worktree, or its `cwd`) is reviewed.
    pub session_id: SessionId,
    /// Which changes; unstaged ones when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ReviewDiff>,
    /// For `target: base`: the base revision; the base commit of the session's worktree
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The agent that looks for findings first; the session's agent when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_a: Option<AgentKind>,
    /// The agent that gives verdicts; the other agent when absent. Must differ from
    /// `agent_a`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_b: Option<AgentKind>,
    /// How long each agent's turn may take, in seconds
    /// ([`REVIEW_TIMEOUT_SECONDS`]); [`DEFAULT_REVIEW_TIMEOUT_SECONDS`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
    /// The provider and model of each side, on the wire `providers`. With a pick, the
    /// two sides may be the same provider (then with other models, or the same model in
    /// a new context). Added in protocol 1.33: an older engine ignores it.
    #[serde(rename = "providers", default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ReviewPicks>,
}

/// Result of `reviews.estimate`: what a run would take. Nothing runs yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEstimate {
    /// What `reviews.start` takes to start exactly this.
    pub estimate_id: String,
    /// The session.
    pub session_id: SessionId,
    /// Which changes.
    pub target: ReviewDiff,
    /// The base revision, for `target: base`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The agent that looks for findings first.
    pub agent_a: AgentKind,
    /// The agent that gives verdicts.
    pub agent_b: AgentKind,
    /// Files in the diff.
    pub files: u32,
    /// Size of the diff in characters.
    pub diff_chars: u64,
    /// Agent turns at most: A finds, B gives verdicts and adds, A gives verdicts on
    /// what B added (only when B adds something).
    pub turns: u32,
    /// A rough number of tokens the turns read and write, from the size of the diff
    /// and the prompts; files the agents read on their own come on top.
    pub approx_tokens: u64,
    /// How long each turn may take, in seconds.
    pub timeout_seconds: u32,
    /// Values in the diff that look like secrets; the agents get them masked.
    #[serde(default)]
    pub redacted: u32,
    /// Until when `reviews.start` takes this estimate (Unix ms).
    pub expires_at: Timestamp,
    /// The provider and model of each side, on the wire `providers`, and whether both
    /// run on one provider. Absent (engines before protocol 1.33): the built-in
    /// providers of `agent_a` and `agent_b` with their default models.
    #[serde(rename = "providers", default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ReviewProviders>,
}

/// Parameters of `reviews.start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartReview {
    /// The estimate the user confirmed.
    pub estimate_id: String,
}

/// Result of `reviews.start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewStarted {
    /// The run.
    pub run: ReviewRun,
    /// The estimate had been started before: this is that run, nothing new runs.
    #[serde(default)]
    pub already_started: bool,
}

/// Names a run: parameters of `reviews.get` and `reviews.cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRef {
    /// The run.
    pub id: String,
}

/// Parameters of `reviews.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewsQuery {
    /// Runs of this session only; of every session when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Most runs returned, newest first; 20 when absent, at most 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Result of `reviews.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewList {
    /// Runs, newest first, without their findings.
    pub runs: Vec<ReviewRun>,
}

/// Data of `review.progress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewProgress {
    /// The run.
    pub run_id: String,
    /// The session it reviews.
    pub session_id: SessionId,
    /// The step that begins.
    pub stage: ReviewStage,
    /// Findings kept so far.
    #[serde(default)]
    pub findings: u32,
}
