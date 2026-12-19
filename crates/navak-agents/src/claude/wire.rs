//! Serde shapes of the `claude` stream-json messages Navak reads.
//!
//! Only the fields Navak uses are declared; serde skips the rest, so new fields
//! added by future CLI versions never break parsing. Optional fields are
//! `Option`/`default` because the recordings show them missing in some messages.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

/// `{"type":"system","subtype":"init",...}`, sent at the start of every turn.
#[derive(Debug, Deserialize)]
pub(crate) struct SystemInit {
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) model: String,
    #[serde(default, rename = "permissionMode")]
    pub(crate) permission_mode: String,
    #[serde(default)]
    pub(crate) cwd: String,
    #[serde(default)]
    pub(crate) claude_code_version: String,
    #[serde(default)]
    pub(crate) tools: Vec<String>,
    #[serde(default)]
    pub(crate) mcp_servers: Vec<McpServer>,
    #[serde(default)]
    pub(crate) slash_commands: Option<Vec<Value>>,
    #[serde(default)]
    pub(crate) skills: Option<Vec<Value>>,
    #[serde(default)]
    pub(crate) terminal_slash_commands: Option<Vec<Value>>,
}

/// One entry of `system/init.mcp_servers`.
#[derive(Debug, Deserialize)]
pub(crate) struct McpServer {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) status: String,
}

/// `{"type":"system","subtype":"status","status":"requesting",...}`.
#[derive(Debug, Deserialize)]
pub(crate) struct SystemStatus {
    #[serde(default)]
    pub(crate) status: Option<String>,
}

/// `{"type":"stream_event","event":{...}}`: an Anthropic streaming event, forwarded.
#[derive(Debug, Deserialize)]
pub(crate) struct StreamEventEnvelope {
    pub(crate) event: StreamEvent,
    #[serde(default)]
    pub(crate) parent_tool_use_id: Option<String>,
}

/// The inner streaming event. Everything Navak does not render collapses into `Other`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum StreamEvent {
    ContentBlockStart {
        content_block: StartedBlock,
    },
    ContentBlockDelta {
        delta: Delta,
    },
    #[serde(other)]
    Other,
}

/// `content_block_start.content_block`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum StartedBlock {
    ToolUse {
        id: String,
        name: String,
    },
    #[serde(other)]
    Other,
}

/// `content_block_delta.delta`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(other)]
    Other,
}

/// `{"type":"assistant","message":{"content":[...]},...}`.
#[derive(Debug, Deserialize)]
pub(crate) struct AssistantEnvelope {
    pub(crate) message: AssistantMessage,
    #[serde(default)]
    pub(crate) parent_tool_use_id: Option<String>,
    /// Record id; the transcript stores the same message under the same id.
    #[serde(default)]
    pub(crate) uuid: Option<String>,
}

/// The finalized assistant message. Blocks stay raw so unknown kinds keep their name.
#[derive(Debug, Deserialize)]
pub(crate) struct AssistantMessage {
    #[serde(default)]
    pub(crate) content: Vec<Value>,
    #[serde(default)]
    pub(crate) usage: Option<Usage>,
}

/// `usage` of a model request or of a whole turn. Absent counters read as 0.
///
/// Null or odd counters read as 0 too: `usage` rides on the turn end, and a
/// counter must never cost the line that ends the turn.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Usage {
    #[serde(deserialize_with = "lenient")]
    pub(crate) input_tokens: u64,
    #[serde(deserialize_with = "lenient")]
    pub(crate) output_tokens: u64,
    #[serde(deserialize_with = "lenient")]
    pub(crate) cache_read_input_tokens: u64,
    #[serde(deserialize_with = "lenient")]
    pub(crate) cache_creation_input_tokens: u64,
}

/// A `text` block.
#[derive(Debug, Deserialize)]
pub(crate) struct TextBlock {
    pub(crate) text: String,
}

/// A `thinking` block. The `signature` field is not needed by Navak.
#[derive(Debug, Deserialize)]
pub(crate) struct ThinkingBlock {
    pub(crate) thinking: String,
}

/// A `tool_use` block with complete arguments.
#[derive(Debug, Deserialize)]
pub(crate) struct ToolUseBlock {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) input: Value,
}

/// `{"type":"user","message":{"content":...}}`. Content is a string for plain
/// echoed prompts and an array of blocks otherwise.
#[derive(Debug, Deserialize)]
pub(crate) struct UserEnvelope {
    pub(crate) message: UserMessage,
    /// Set when the tool results belong to a sub-agent's tool calls.
    #[serde(default)]
    pub(crate) parent_tool_use_id: Option<String>,
    #[serde(default)]
    pub(crate) uuid: Option<String>,
    /// The tool's structured result next to its text result: `tool_use_result`
    /// on the stream, `toolUseResult` in the transcript.
    #[serde(default, alias = "toolUseResult")]
    pub(crate) tool_use_result: Option<Value>,
}

/// The user message body.
#[derive(Debug, Deserialize)]
pub(crate) struct UserMessage {
    #[serde(default)]
    pub(crate) content: Value,
}

/// A `tool_result` block inside a user message.
#[derive(Debug, Deserialize)]
pub(crate) struct ToolResultBlock {
    pub(crate) tool_use_id: String,
    /// A string or an array of content blocks; absent for tools with no output.
    #[serde(default)]
    pub(crate) content: Value,
    #[serde(default)]
    pub(crate) is_error: bool,
}

/// `{"type":"result",...}`, the end of a turn.
///
/// Every field is read leniently: a missing, null or oddly typed field takes
/// its default. Losing this line would leave the session in a turn forever
/// (queue stalled, no hibernation, scheduled runs never finishing), which is
/// far worse than a summary with a few blanks.
#[derive(Debug, Deserialize)]
pub(crate) struct ResultMessage {
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) subtype: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) is_error: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) result: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) terminal_reason: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) duration_ms: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) total_cost_usd: Option<f64>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) session_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) usage: Option<Usage>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) duration_api_ms: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) num_turns: Option<u32>,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) uuid: Option<String>,
}

/// Reads a field as `T`, falling back to `T::default()` when it is null or of
/// another type, so one odd field does not fail the whole message.
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

/// `{"type":"rate_limit_event","rate_limit_info":{...}}`.
#[derive(Debug, Deserialize)]
pub(crate) struct RateLimitEnvelope {
    pub(crate) rate_limit_info: RateLimitInfo,
}

/// Usage of the subscription window that triggered the event, plus every window
/// the server reported in `unifiedWindows`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RateLimitInfo {
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) rate_limit_type: Option<String>,
    #[serde(default)]
    pub(crate) resets_at: Option<i64>,
    #[serde(default)]
    pub(crate) utilization: Option<f64>,
    #[serde(default)]
    pub(crate) unified_windows: BTreeMap<String, UnifiedWindow>,
}

/// One entry of `rate_limit_info.unifiedWindows`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UnifiedWindow {
    #[serde(default)]
    pub(crate) utilization: Option<f64>,
    #[serde(default)]
    pub(crate) resets_at: Option<i64>,
}

/// A `command_lifecycle` message: the CLI's progress report on one user line
/// that carried a `uuid`. States seen: `queued`, `started`, `completed`,
/// `cancelled`.
#[derive(Debug, Deserialize)]
pub(crate) struct CommandLifecycle {
    pub(crate) command_uuid: String,
    pub(crate) state: String,
}

/// The fields that mark a `user` message as the echo of a line read from
/// stdin (`--replay-user-messages`).
#[derive(Debug, Deserialize)]
pub(crate) struct ReplayMarker {
    #[serde(default, rename = "isReplay")]
    pub(crate) is_replay: bool,
    #[serde(default)]
    pub(crate) uuid: Option<String>,
}
