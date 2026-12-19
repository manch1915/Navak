//! The JSON-RPC 2.0 framing of ACP and the parts of its messages Navak builds
//! or reads.
//!
//! ACP lines carry `"jsonrpc": "2.0"` (Codex's do not); reading reuses
//! [`crate::codex::rpc::classify`], which ignores the field. Every shape here
//! is read leniently: an unknown field is ignored, a missing one defaults, so
//! a newer agent does not break the client.

use std::path::Path;

use navak_core::event::{TokenUsage, TurnOutcome, clip};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::codex::rpc::{Reply, RpcId};

/// The ACP version this client speaks.
pub const PROTOCOL_VERSION: u64 = 1;

/// Bytes kept of a stop reason this build does not know.
const MAX_STOP_REASON_BYTES: usize = 64;

/// A request line for the agent.
///
/// # Errors
/// When `params` cannot be serialized.
pub fn request_line(id: &RpcId, method: &str, params: &Value) -> serde_json::Result<String> {
    serde_json::to_string(
        &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
    )
}

/// A notification line for the agent.
///
/// # Errors
/// When `params` cannot be serialized.
pub fn notification_line(method: &str, params: &Value) -> serde_json::Result<String> {
    serde_json::to_string(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
}

/// The line that answers the agent's request `id`.
///
/// # Errors
/// When the reply cannot be serialized.
pub fn reply_line(id: &RpcId, reply: &Reply) -> serde_json::Result<String> {
    let message = match reply {
        Reply::Result(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Reply::Error { code, message } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }),
    };
    serde_json::to_string(&message)
}

/// The `params` of `initialize`: protocol version 1, no client file system
/// and no client terminal (the agent reads, writes and runs on its own).
pub fn initialize_params(client_name: &str, client_version: &str) -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
        "clientInfo": { "name": client_name, "version": client_version },
    })
}

/// A text block of a prompt.
pub fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// An image block of a prompt: the picture's bytes in base64. Send it only
/// to an agent whose [`AgentCapabilities::image`] is set.
pub fn image_block(media_type: &str, bytes: &[u8]) -> Value {
    json!({ "type": "image", "mimeType": media_type, "data": crate::base64::encode(bytes) })
}

/// A link to a file the agent reads itself; every agent takes it.
pub fn file_link_block(path: &Path) -> Value {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let uri = format!("file:///{}", path.to_string_lossy().replace('\\', "/"));
    json!({ "type": "resource_link", "uri": uri, "name": name })
}

/// An MCP server for `session/new`, `session/load` and `session/resume`.
///
/// `Debug` shows header and environment names, never their values: one of
/// them usually carries a credential (the token of Navak's MCP gateway goes
/// in an `Authorization` header, never on a command line).
#[derive(Clone, PartialEq, Eq)]
pub enum McpServer {
    /// Reached over streamable HTTP; needs [`AgentCapabilities::mcp_http`].
    Http {
        /// The server's name as the agent shows it.
        name: String,
        /// Its address.
        url: String,
        /// Headers sent with every request, as `(name, value)`.
        headers: Vec<(String, String)>,
    },
    /// Started by the agent as a child process; every agent takes it.
    Stdio {
        /// The server's name as the agent shows it.
        name: String,
        /// The program.
        command: String,
        /// Its arguments.
        args: Vec<String>,
        /// Its environment variables, as `(name, value)`.
        env: Vec<(String, String)>,
    },
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http { name, url, headers } => {
                let headers: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
                f.debug_struct("Http")
                    .field("name", name)
                    .field("url", url)
                    .field("headers", &headers)
                    .finish()
            }
            Self::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let env: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
                f.debug_struct("Stdio")
                    .field("name", name)
                    .field("command", command)
                    .field("args", args)
                    .field("env", &env)
                    .finish()
            }
        }
    }
}

impl McpServer {
    /// An HTTP server reached with `Authorization: Bearer <token>`.
    pub fn http_with_bearer(name: &str, url: &str, token: &str) -> Self {
        Self::Http {
            name: name.to_owned(),
            url: url.to_owned(),
            headers: vec![("Authorization".to_owned(), format!("Bearer {token}"))],
        }
    }

    /// The server's name.
    pub fn name(&self) -> &str {
        match self {
            Self::Http { name, .. } | Self::Stdio { name, .. } => name,
        }
    }

    /// The server as ACP lists it.
    pub fn to_wire(&self) -> Value {
        let pairs = |pairs: &[(String, String)]| -> Vec<Value> {
            pairs
                .iter()
                .map(|(name, value)| json!({ "name": name, "value": value }))
                .collect()
        };
        match self {
            Self::Http { name, url, headers } => json!({
                "type": "http",
                "name": name,
                "url": url,
                "headers": pairs(headers),
            }),
            Self::Stdio {
                name,
                command,
                args,
                env,
            } => json!({
                "name": name,
                "command": command,
                "args": args,
                "env": pairs(env),
            }),
        }
    }
}

/// What the agent said it can do in its answer to `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentCapabilities {
    /// The protocol version the agent chose.
    pub protocol_version: u64,
    /// The agent's name, when given.
    pub name: Option<String>,
    /// The agent's version, when given.
    pub version: Option<String>,
    /// `session/load`: open a saved session and replay its history.
    pub load_session: bool,
    /// `session/resume`: open a saved session without replaying it.
    pub resume_session: bool,
    /// `session/list`.
    pub list_sessions: bool,
    /// `session/close`.
    pub close_session: bool,
    /// Pictures in a prompt.
    pub image: bool,
    /// Sound in a prompt.
    pub audio: bool,
    /// Embedded file contents in a prompt.
    pub embedded_context: bool,
    /// MCP servers over HTTP.
    pub mcp_http: bool,
    /// MCP servers over SSE (deprecated by MCP).
    pub mcp_sse: bool,
    /// Ids of the ways the agent offers to sign in.
    pub auth_methods: Vec<String>,
}

impl AgentCapabilities {
    /// Reads the `result` of `initialize`.
    pub fn from_result(result: &Value) -> Self {
        let caps = &result["agentCapabilities"];
        let flag = |value: &Value| value.as_bool().unwrap_or(false);
        // A session capability is an object; absent or null is "no".
        let offered = |name: &str| {
            caps["sessionCapabilities"]
                .get(name)
                .is_some_and(|value| !value.is_null())
        };
        Self {
            protocol_version: result["protocolVersion"].as_u64().unwrap_or(0),
            name: result["agentInfo"]["name"].as_str().map(str::to_owned),
            version: result["agentInfo"]["version"].as_str().map(str::to_owned),
            load_session: flag(&caps["loadSession"]),
            resume_session: offered("resume"),
            list_sessions: offered("list"),
            close_session: offered("close"),
            image: flag(&caps["promptCapabilities"]["image"]),
            audio: flag(&caps["promptCapabilities"]["audio"]),
            embedded_context: flag(&caps["promptCapabilities"]["embeddedContext"]),
            mcp_http: flag(&caps["mcpCapabilities"]["http"]),
            mcp_sse: flag(&caps["mcpCapabilities"]["sse"]),
            auth_methods: result["authMethods"]
                .as_array()
                .map(|methods| {
                    methods
                        .iter()
                        .filter_map(|method| method["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// Why a turn ended, as the answer to `session/prompt` said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished.
    EndTurn,
    /// The token limit was reached.
    MaxTokens,
    /// The turn made more model requests than allowed.
    MaxTurnRequests,
    /// The agent refused to go on.
    Refusal,
    /// The client cancelled the turn.
    Cancelled,
    /// A reason this build does not know, cut to a bound. Treated as a
    /// failed turn, never as a reason to stop reading.
    Other(String),
}

impl StopReason {
    /// Reads the wire word.
    pub fn from_wire(word: &str) -> Self {
        match word {
            "end_turn" => Self::EndTurn,
            "max_tokens" => Self::MaxTokens,
            "max_turn_requests" => Self::MaxTurnRequests,
            "refusal" => Self::Refusal,
            "cancelled" => Self::Cancelled,
            other => Self::Other(clip(other, MAX_STOP_REASON_BYTES)),
        }
    }

    /// The wire word.
    pub fn as_str(&self) -> &str {
        match self {
            Self::EndTurn => "end_turn",
            Self::MaxTokens => "max_tokens",
            Self::MaxTurnRequests => "max_turn_requests",
            Self::Refusal => "refusal",
            Self::Cancelled => "cancelled",
            Self::Other(word) => word,
        }
    }

    /// How a turn that stopped for this reason ended.
    pub fn outcome(&self) -> TurnOutcome {
        match self {
            Self::EndTurn => TurnOutcome::Completed,
            Self::Cancelled => TurnOutcome::Interrupted,
            Self::MaxTokens | Self::MaxTurnRequests | Self::Refusal | Self::Other(_) => {
                TurnOutcome::Failed
            }
        }
    }
}

/// The `usage` of a `session/prompt` answer (an unstable part of ACP that
/// OpenCode sends).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct WireUsage {
    input_tokens: u64,
    output_tokens: u64,
    thought_tokens: u64,
    cached_read_tokens: u64,
    cached_write_tokens: u64,
}

/// The tokens of a `usage` object; `None` when absent or unreadable.
/// ACP counts reasoning apart from output and cached input apart from
/// input, as Navak does for the cache; reasoning goes into output.
pub fn token_usage(usage: &Value) -> Option<TokenUsage> {
    if !usage.is_object() {
        return None;
    }
    let usage: WireUsage = serde_json::from_value(usage.clone()).ok()?;
    Some(TokenUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens.saturating_add(usage.thought_tokens),
        cache_read_input_tokens: usage.cached_read_tokens,
        cache_creation_input_tokens: usage.cached_write_tokens,
    })
}

/// What a `usage_update` said about the session's context and cost.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextUsage {
    /// Tokens the context holds now.
    pub used: u64,
    /// Tokens the context can hold.
    pub size: u64,
    /// The session's cost so far, when the agent reports one.
    pub cost: Option<Cost>,
}

/// A sum of money as the agent reported it.
#[derive(Debug, Clone, PartialEq)]
pub struct Cost {
    /// The amount.
    pub amount: f64,
    /// ISO 4217 code, e.g. `USD`.
    pub currency: String,
}

impl ContextUsage {
    /// Reads a `usage_update`; `None` without `used` and `size`.
    pub fn from_update(update: &Value) -> Option<Self> {
        let cost = update["cost"].as_object().and_then(|cost| {
            Some(Cost {
                amount: cost.get("amount")?.as_f64()?,
                currency: clip(cost.get("currency")?.as_str()?, 16),
            })
        });
        Some(Self {
            used: update["used"].as_u64()?,
            size: update["size"].as_u64()?,
            cost,
        })
    }

    /// The cost in US dollars, when reported in them.
    pub fn cost_usd(&self) -> Option<f64> {
        self.cost
            .as_ref()
            .filter(|cost| cost.currency.eq_ignore_ascii_case("USD"))
            .map(|cost| cost.amount)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_value_should_not_show_in_debug() {
        let server = McpServer::http_with_bearer("navak", "http://127.0.0.1:1/mcp", "secret-1");
        let shown = format!("{server:?}");
        assert!(shown.contains("Authorization"));
        assert!(!shown.contains("secret-1"));
        assert_eq!(
            server.to_wire()["headers"][0],
            json!({ "name": "Authorization", "value": "Bearer secret-1" })
        );
    }

    #[test]
    fn an_unknown_stop_reason_should_be_a_failed_turn() {
        let reason = StopReason::from_wire("out_of_coffee");
        assert_eq!(reason, StopReason::Other("out_of_coffee".to_owned()));
        assert_eq!(reason.outcome(), TurnOutcome::Failed);
        assert_eq!(
            StopReason::from_wire("cancelled").outcome(),
            TurnOutcome::Interrupted
        );
    }

    #[test]
    fn reasoning_should_count_as_output() {
        let usage = token_usage(&json!({
            "inputTokens": 10, "outputTokens": 3, "thoughtTokens": 4,
            "cachedReadTokens": 7, "totalTokens": 24
        }));
        assert_eq!(
            usage,
            Some(TokenUsage {
                input_tokens: 10,
                output_tokens: 7,
                cache_read_input_tokens: 7,
                cache_creation_input_tokens: 0,
            })
        );
        assert_eq!(token_usage(&json!({ "inputTokens": "many" })), None);
    }
}
