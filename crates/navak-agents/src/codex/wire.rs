//! Serde shapes of the `codex app-server` messages Navak reads.
//!
//! Only the fields Navak uses are declared and nearly all are optional:
//! the protocol is marked experimental and gains fields between versions,
//! so serde skips what it does not know. Shapes as observed on 0.173.0
//! (`tests/fixtures/codex/`), cross-checked with the schema the same
//! version generates (`codex app-server generate-ts`).

use serde::Deserialize;
use serde_json::Value;

/// `thread/started`.
#[derive(Debug, Deserialize)]
pub(crate) struct ThreadStarted {
    pub(crate) thread: Thread,
}

/// The `thread` object of `thread/started` and of the answers to
/// `thread/start`, `thread/resume` and `thread/fork`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Thread {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) cwd: Option<String>,
    #[serde(default)]
    pub(crate) cli_version: Option<String>,
}

/// `turn/started` and `turn/completed`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnEnvelope {
    pub(crate) thread_id: String,
    pub(crate) turn: Turn,
}

/// The `turn` object.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Turn {
    pub(crate) id: String,
    /// `completed`, `interrupted`, `failed` or `inProgress`.
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) error: Option<TurnError>,
    #[serde(default)]
    pub(crate) duration_ms: Option<u64>,
    /// What the turn holds in this message; on `turn/completed` its final
    /// answer (observed), so it can be recovered when its own
    /// `item/completed` was lost.
    #[serde(default)]
    pub(crate) items: Vec<Value>,
}

/// Why a turn failed (`turn.error`, and `error` notifications).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnError {
    #[serde(default)]
    pub(crate) message: String,
    /// A label such as `modelNotFound`; a string or, for some kinds, an object.
    #[serde(default)]
    pub(crate) codex_error_info: Option<Value>,
}

/// `error`: a failure inside a turn, which may be retried. The error itself
/// comes again in `turn.error` when the turn ends.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ErrorNotification {
    #[serde(default)]
    pub(crate) will_retry: bool,
}

/// `item/started` and `item/completed`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ItemEnvelope {
    pub(crate) item: Value,
    #[serde(default)]
    pub(crate) turn_id: Option<String>,
}

/// `item/agentMessage/delta`, `item/reasoning/textDelta`,
/// `item/reasoning/summaryTextDelta`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Delta {
    pub(crate) item_id: String,
    pub(crate) delta: String,
}

/// `serverRequest/resolved`: the server no longer waits for an answer.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RequestResolved {
    #[serde(default)]
    pub(crate) thread_id: Option<String>,
    pub(crate) request_id: super::rpc::RpcId,
}

/// `item/commandExecution/requestApproval`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CommandApproval {
    /// `command`, `humanCommand` or `writeStdin`; absent on older servers.
    #[serde(default)]
    pub(crate) kind: Option<String>,
    pub(crate) thread_id: String,
    pub(crate) turn_id: String,
    pub(crate) item_id: String,
    #[serde(default)]
    pub(crate) approval_id: Option<String>,
    #[serde(default)]
    pub(crate) reason: Option<String>,
    #[serde(default)]
    pub(crate) command: Option<String>,
    #[serde(default)]
    pub(crate) cwd: Option<String>,
    #[serde(default)]
    pub(crate) command_actions: Option<Value>,
    #[serde(default)]
    pub(crate) proposed_execpolicy_amendment: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) proposed_network_policy_amendments: Option<Vec<Value>>,
    /// What the client may offer, in order (experimental field, sent by 0.173.0).
    #[serde(default)]
    pub(crate) available_decisions: Option<Vec<Value>>,
}

/// `item/fileChange/requestApproval`. The changes themselves are in the
/// `fileChange` item started just before.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileChangeApproval {
    pub(crate) thread_id: String,
    pub(crate) turn_id: String,
    pub(crate) item_id: String,
    #[serde(default)]
    pub(crate) reason: Option<String>,
    #[serde(default)]
    pub(crate) grant_root: Option<String>,
}

/// `thread/tokenUsage/updated`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TokenUsageUpdated {
    #[serde(default)]
    pub(crate) turn_id: Option<String>,
    pub(crate) token_usage: ThreadTokenUsage,
}

/// The thread's tokens so far and those of the latest model request.
#[derive(Debug, Deserialize)]
pub(crate) struct ThreadTokenUsage {
    pub(crate) total: TokenBreakdown,
    pub(crate) last: TokenBreakdown,
}

/// `TokenUsageBreakdown`: `inputTokens` include the cached ones.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct TokenBreakdown {
    pub(crate) input_tokens: u64,
    pub(crate) cached_input_tokens: u64,
    pub(crate) cache_write_input_tokens: u64,
    pub(crate) output_tokens: u64,
}

/// `account/rateLimits/updated`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RateLimitsUpdated {
    pub(crate) rate_limits: RateLimitSnapshot,
}

/// `RateLimitSnapshot`, as far as Navak shows it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RateLimitSnapshot {
    #[serde(default)]
    pub(crate) limit_id: Option<String>,
    #[serde(default)]
    pub(crate) primary: Option<RateLimitWindow>,
    #[serde(default)]
    pub(crate) secondary: Option<RateLimitWindow>,
    #[serde(default)]
    pub(crate) rate_limit_reached_type: Option<Value>,
}

/// `RateLimitWindow`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RateLimitWindow {
    pub(crate) used_percent: f64,
    #[serde(default)]
    pub(crate) window_duration_mins: Option<u64>,
    #[serde(default)]
    pub(crate) resets_at: Option<i64>,
}
