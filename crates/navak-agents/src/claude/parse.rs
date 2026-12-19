//! Translation of `claude` stream-json lines into [`AgentEvent`]s.
//!
//! One wire line yields zero or more events: most yield one, streaming events
//! Navak does not render yield none, and a user message with several tool
//! results yields one event per result. Unrecognised messages become
//! [`AgentEvent::Unknown`] so nothing disappears silently.
//!
//! Besides events, a line can acknowledge a user message that Navak sent with
//! a `uuid` ([`UserAck`], via [`parse_output_line`]). Observed with CLI 2.1
//! (`tests/fixtures/claude/replay_*.jsonl`):
//! - `command_lifecycle` reports `queued` when the line is read, `started`
//!   when a turn takes it in, then `completed` or `cancelled` (interrupted);
//!   it appears only for lines that carried a `uuid`;
//! - with `--replay-user-messages` the CLI also echoes the line as a `user`
//!   message with `"isReplay": true` and the same `uuid` at the moment the
//!   model is given it: after `system/init` for a line that starts a turn,
//!   after the tool result for a line folded into a running turn.
//!
//! `command_lifecycle` is not an [`AgentEvent`]: it carries nothing for a user
//! to see. The echo is both an acknowledgment and, since protocol 1.5, an
//! [`AgentEvent::UserMessage`]: the only place the live stream shows what the
//! user sent.

use navak_core::event::{
    AgentEvent, ContentBlock, ImageRef, McpServerState, RateLimit, SessionInfo, TokenUsage,
    TurnOutcome, TurnSummary, preview, shorten,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use navak_core::request::{RequestDecision, Suggestion};

use super::wire;

/// Why a line could not be turned into events.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// The line is not JSON at all. Only where it broke is shown: the
    /// line is the agent's text and may hold anything.
    #[error("line is not valid JSON ({})", shape(.0))]
    Json(#[source] serde_json::Error),

    /// The line is JSON but not an object with a string `type`.
    #[error("line is not a message object with a `type` field")]
    NotAMessage,

    /// A known message kind did not have the expected shape. Only the
    /// category is shown: serde's own text quotes the values it refused.
    #[error("malformed `{wire_type}` message ({})", shape(.source))]
    Malformed {
        /// The `type` or `type/subtype` of the message.
        wire_type: String,
        /// What serde objected to.
        #[source]
        source: serde_json::Error,
    },
}

/// What went wrong with a line, without any of its text.
fn shape(err: &serde_json::Error) -> String {
    let category = match err.classify() {
        serde_json::error::Category::Io => "read error",
        serde_json::error::Category::Syntax => "syntax error",
        serde_json::error::Category::Data => "unexpected shape",
        serde_json::error::Category::Eof => "cut short",
    };
    if err.line() == 0 {
        category.to_owned()
    } else {
        format!("{category} at line {} column {}", err.line(), err.column())
    }
}

/// What the CLI reported about one user message that was sent with a `uuid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAck {
    /// The `uuid` the message was sent with.
    pub uuid: String,
    /// How far the CLI got with it.
    pub delivery: Delivery,
}

/// Progress of one user message inside the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// Read from stdin and waiting for a turn.
    Queued,
    /// A turn took the message in (`command_lifecycle` `started`, or the
    /// `--replay-user-messages` echo).
    Started,
    /// The turn that took the message in has finished.
    Completed,
    /// The message was dropped or its turn interrupted.
    Cancelled,
    /// A state this build does not know.
    Other(String),
}

impl Delivery {
    /// Whether the CLI is done with the message.
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

/// One item of what a stdout line means: an event, an acknowledgment, or a
/// request for the user.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// Something to show or act on.
    Event(AgentEvent),
    /// Progress of a message Navak sent.
    Ack(UserAck),
    /// The CLI asks whether a tool may run, or puts a question
    /// (`control_request` `can_use_tool`, with `--permission-prompt-tool
    /// stdio`); it waits for the answer.
    Request(Box<ToolRequest>),
    /// The CLI no longer waits for the answer to this request
    /// (`control_cancel_request`, for example after an interrupt).
    RequestCancelled(String),
    /// A `can_use_tool` request with this id that cannot be shown: a field
    /// is missing or of the wrong type, or the input is not an object. The
    /// CLI still waits for its answer, so it has to be refused.
    MalformedRequest(String),
}

/// A `can_use_tool` request of the CLI, as it came (observed on CLI 2.1.302,
/// fixtures `perm_*.jsonl`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolRequest {
    /// Id to answer under.
    #[serde(skip)]
    pub request_id: String,
    /// The tool, e.g. `Bash`, `Edit`, `AskUserQuestion`, `ExitPlanMode`.
    pub tool_name: String,
    /// The tool's name to show.
    #[serde(default)]
    pub display_name: Option<String>,
    /// What the call does.
    #[serde(default)]
    pub description: Option<String>,
    /// The `tool_use` block the request is about.
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// The tool's input.
    #[serde(default)]
    pub input: Value,
    /// Rule changes the CLI offers to remember the answer with.
    #[serde(default)]
    pub permission_suggestions: Vec<Value>,
    /// The path outside the allowed folders that made the CLI ask.
    #[serde(default)]
    pub blocked_path: Option<String>,
    /// Why the CLI asks; text or an object, kept as text.
    #[serde(default)]
    pub decision_reason: Option<Value>,
    /// Set for tools that always need the user (`AskUserQuestion`,
    /// `ExitPlanMode`), whatever the permission mode.
    #[serde(default)]
    pub requires_user_interaction: bool,
    /// The decisions an answer may carry, as the adapter worked them out
    /// ([`ToolRequest::described`]); empty: refusals only.
    #[serde(skip)]
    pub allowed_decisions: Vec<RequestDecision>,
    /// `permission_suggestions` with labels and scopes, in the same order.
    #[serde(skip)]
    pub suggestions: Vec<Suggestion>,
}

impl ToolRequest {
    /// The request with [`Self::allowed_decisions`] and
    /// [`Self::suggestions`] worked out from what the CLI sent.
    pub fn described(mut self) -> Self {
        self.allowed_decisions = super::answer::allowed_decisions(super::answer::Asked {
            tool_name: &self.tool_name,
            input: &self.input,
            suggestions: &self.permission_suggestions,
        });
        self.suggestions = self
            .permission_suggestions
            .iter()
            .map(super::answer::describe_suggestion)
            .collect();
        self
    }
}

/// `terminal_reason` of a turn whose `result` line could not be read; the
/// same value the Codex adapter reports, so consumers handle both alike.
pub(crate) const UNREADABLE_TURN_END: &str = crate::codex::parse::UNREADABLE_TURN_END;

/// Whether a line that failed to parse is a `result` message: its top-level
/// object has `"type": "result"`. Such a line still ends the turn, see
/// [`unreadable_turn_end`].
///
/// The line may be cut short or broken anywhere, so this walks it by hand,
/// tracking nesting and strings, and looks only at keys of the outermost
/// object: a `"type":"result"` inside a nested object or inside text the
/// model wrote must not end a turn.
pub(crate) fn is_turn_end_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        match byte {
            b'"' => {
                let Some(end) = string_end(bytes, i) else {
                    return false;
                };
                if depth == 1 && bytes.get(i..end) == Some(b"\"type\"".as_slice()) {
                    // `end` follows an ASCII quote, so it is a char boundary.
                    let value = line
                        .get(end..)
                        .unwrap_or_default()
                        .trim_start()
                        .strip_prefix(':')
                        .map(str::trim_start);
                    if value.is_some_and(|value| value.starts_with("\"result\"")) {
                        return true;
                    }
                }
                i = end;
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    false
}

/// Index just past the closing quote of the string opening at `start`, or
/// `None` when the line ends inside it.
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    loop {
        match *bytes.get(i)? {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
}

/// The end of a turn whose `result` line could not be read. The turn is
/// reported as failed rather than left running: a turn that never ends
/// stalls the queue, blocks hibernation and keeps scheduled runs open.
pub(crate) fn unreadable_turn_end(session_id: Option<String>) -> AgentEvent {
    AgentEvent::TurnCompleted(TurnSummary {
        outcome: TurnOutcome::Failed,
        result: None,
        terminal_reason: Some(UNREADABLE_TURN_END.to_owned()),
        duration_ms: 0,
        total_cost_usd: None,
        session_id,
        turn_id: None,
        usage: None,
        duration_api_ms: None,
        num_turns: None,
        id: None,
    })
}

/// Like [`parse_line`], keeping acknowledgments of sent messages, in line order.
///
/// # Errors
/// Same as [`parse_line`].
pub fn parse_output_line(line: &str) -> Result<Vec<Output>, ParseError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(line).map_err(ParseError::Json)?;
    parse_output_value(value)
}

/// Like [`parse_value`], keeping acknowledgments of sent messages.
///
/// # Errors
/// Same as [`parse_value`].
pub fn parse_output_value(value: Value) -> Result<Vec<Output>, ParseError> {
    match value.get("type").and_then(Value::as_str) {
        Some("control_request")
            if value.pointer("/request/subtype").and_then(Value::as_str)
                == Some("can_use_tool") =>
        {
            const WIRE_TYPE: &str = "control_request/can_use_tool";
            let Some(request_id) = value.get("request_id").and_then(Value::as_str) else {
                // Without an id there is nothing to answer under.
                return Err(ParseError::Malformed {
                    wire_type: WIRE_TYPE.to_owned(),
                    source: serde::de::Error::missing_field("request_id"),
                });
            };
            let request_id = request_id.to_owned();
            let body = value.get("request").cloned().unwrap_or(Value::Null);
            let request = match decode::<ToolRequest>(body, WIRE_TYPE) {
                Ok(request) if request.input.is_object() => request,
                Ok(_) => return Ok(vec![Output::MalformedRequest(request_id)]),
                Err(err) => {
                    tracing::warn!(%err, "a request of the agent cannot be shown");
                    return Ok(vec![Output::MalformedRequest(request_id)]);
                }
            };
            return Ok(vec![Output::Request(Box::new(
                ToolRequest {
                    request_id,
                    ..request
                }
                .described(),
            ))]);
        }
        Some("control_cancel_request") => {
            #[derive(Deserialize)]
            struct Line {
                request_id: String,
            }
            let line: Line = decode(value, "control_cancel_request")?;
            return Ok(vec![Output::RequestCancelled(line.request_id)]);
        }
        _ => {}
    }
    let ack = user_ack(&value)?;
    let mut out: Vec<Output> = ack.into_iter().map(Output::Ack).collect();
    match parse_value(value) {
        Ok(events) => out.extend(events.into_iter().map(Output::Event)),
        // The echo still says the turn took the message in; dropping that
        // with an unreadable body would leave the message waiting forever.
        Err(err) if !out.is_empty() => {
            tracing::warn!(%err, "keeping the acknowledgment of an unreadable claude line");
        }
        Err(err) => return Err(err),
    }
    Ok(out)
}

/// The acknowledgment a line carries, if any.
fn user_ack(value: &Value) -> Result<Option<UserAck>, ParseError> {
    match value.get("type").and_then(Value::as_str) {
        Some("command_lifecycle") => {
            let lifecycle: wire::CommandLifecycle = decode(value.clone(), "command_lifecycle")?;
            let delivery = match lifecycle.state.as_str() {
                "queued" => Delivery::Queued,
                "started" => Delivery::Started,
                "completed" => Delivery::Completed,
                "cancelled" => Delivery::Cancelled,
                _ => Delivery::Other(lifecycle.state),
            };
            Ok(Some(UserAck {
                uuid: lifecycle.command_uuid,
                delivery,
            }))
        }
        Some("user") => Ok(replay_uuid(value).map(|uuid| UserAck {
            uuid,
            delivery: Delivery::Started,
        })),
        _ => Ok(None),
    }
}

/// The `uuid` of a `user` message that echoes a line read from stdin.
///
/// The CLI also echoes lines of its own (the note after a model change)
/// under uuids nobody sent; telling those apart is up to whoever sent the
/// uuids, never up to the text, which the user may have written.
fn replay_uuid(value: &Value) -> Option<String> {
    let marker: wire::ReplayMarker = serde_json::from_value(value.clone()).ok()?;
    if marker.is_replay { marker.uuid } else { None }
}

/// Parses one stdout line of the CLI. Blank lines yield no events.
///
/// # Errors
/// Fails when the line is not a JSON object with a `type`, or when a known
/// message kind is missing a field Navak relies on.
///
/// # Examples
/// ```
/// use navak_agents::claude::parse_line;
/// use navak_core::event::AgentEvent;
///
/// let line = r#"{"type":"system","subtype":"status","status":"requesting","session_id":"s"}"#;
/// let events = parse_line(line).unwrap();
/// assert_eq!(events, vec![AgentEvent::Status { status: "requesting".into() }]);
/// ```
pub fn parse_line(line: &str) -> Result<Vec<AgentEvent>, ParseError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(line).map_err(ParseError::Json)?;
    parse_value(value)
}

/// Like [`parse_line`], for a message that is already decoded.
///
/// # Errors
/// Same as [`parse_line`], minus JSON syntax errors.
pub fn parse_value(value: Value) -> Result<Vec<AgentEvent>, ParseError> {
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or(ParseError::NotAMessage)?
        .to_owned();
    let subtype = value
        .get("subtype")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let wire_type = match &subtype {
        Some(sub) => format!("{kind}/{sub}"),
        None => kind.clone(),
    };

    match (kind.as_str(), subtype.as_deref()) {
        ("system", Some("init")) => {
            let init: wire::SystemInit = decode(value, &wire_type)?;
            Ok(vec![AgentEvent::SessionStarted(Box::new(session_info(
                init,
            )))])
        }
        ("system", Some("status")) => {
            let status: wire::SystemStatus = decode(value, &wire_type)?;
            // A null status has been seen in other clients' logs when a phase ends;
            // it carries no marker to show, so it produces nothing.
            Ok(status
                .status
                .map(|status| AgentEvent::Status { status })
                .into_iter()
                .collect())
        }
        ("system", Some("compact_boundary")) => Ok(vec![AgentEvent::ContextCompacted]),
        ("stream_event", _) => {
            let envelope: wire::StreamEventEnvelope = decode(value, &wire_type)?;
            Ok(stream_event(envelope).into_iter().collect())
        }
        ("assistant", _) => {
            let envelope: wire::AssistantEnvelope = decode(value, &wire_type)?;
            Ok(vec![assistant_message(envelope, &wire_type)?])
        }
        // Progress reports of sent messages; see [`parse_output_value`].
        ("command_lifecycle", _) => Ok(Vec::new()),
        ("user", _) if replay_uuid(&value).is_some() => {
            let envelope: wire::UserEnvelope = decode(value, &wire_type)?;
            Ok(vec![user_message(envelope.message.content, envelope.uuid)])
        }
        ("user", _) => {
            let envelope: wire::UserEnvelope = decode(value, &wire_type)?;
            let results = tool_results(
                envelope.message.content,
                envelope.parent_tool_use_id.as_deref(),
                envelope.uuid.as_deref(),
                envelope.tool_use_result.as_ref(),
                &wire_type,
            )?;
            // User messages without tool results are echoes of prompts or
            // markers like "[Request interrupted by user for tool use]".
            if results.is_empty() {
                Ok(vec![AgentEvent::Unknown { wire_type }])
            } else {
                Ok(results)
            }
        }
        ("result", _) => {
            let result: wire::ResultMessage = decode(value, &wire_type)?;
            Ok(vec![AgentEvent::TurnCompleted(turn_summary(result))])
        }
        // Sent after a turn's `result` when the session was started with
        // suggestions on; see `SpawnOptions::prompt_suggestions`.
        ("prompt_suggestion", _) => Ok(value
            .get("suggestion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| AgentEvent::PromptSuggestion {
                text: navak_core::event::clip(text, navak_core::event::MAX_SUGGESTION_BYTES),
                // The CLI does not say which turn; the session's actor knows.
                turn_id: None,
            })
            .into_iter()
            .collect()),
        ("rate_limit_event", _) => {
            let update = value.get("rate_limit_info").map(|info| {
                super::limits::from_stream_event(info, navak_core::limits::received_now())
            });
            let envelope: wire::RateLimitEnvelope = decode(value, &wire_type)?;
            let limits = rate_limits(envelope.rate_limit_info);
            let mut events: Vec<AgentEvent> = if limits.is_empty() {
                vec![AgentEvent::Unknown { wire_type }]
            } else {
                limits.into_iter().map(AgentEvent::RateLimit).collect()
            };
            if let Some(update) = update.filter(|update| !update.is_empty()) {
                events.push(AgentEvent::LimitsUpdated(update));
            }
            Ok(events)
        }
        _ => Ok(vec![AgentEvent::Unknown { wire_type }]),
    }
}

fn decode<T: DeserializeOwned>(value: Value, wire_type: &str) -> Result<T, ParseError> {
    serde_json::from_value(value).map_err(|source| ParseError::Malformed {
        wire_type: wire_type.to_owned(),
        source,
    })
}

fn session_info(init: wire::SystemInit) -> SessionInfo {
    SessionInfo {
        session_id: init.session_id,
        model: init.model,
        permission_mode: init.permission_mode,
        cwd: init.cwd,
        cli_version: init.claude_code_version,
        tools: init.tools,
        mcp_servers: init
            .mcp_servers
            .into_iter()
            .map(|server| McpServerState {
                name: server.name,
                status: server.status,
            })
            .collect(),
        slash_commands: init.slash_commands.map(command_names),
        skills: init.skills.map(command_names),
        terminal_slash_commands: init.terminal_slash_commands.map(command_names),
    }
}

/// Most command names kept from one `init`; a huge plugin set must not grow
/// every `session_started` event without bound.
pub const MAX_COMMAND_NAMES: usize = 1000;

/// Longest command name kept, in bytes; longer ones are not something a
/// user types.
pub const MAX_COMMAND_NAME_BYTES: usize = 128;

/// The string entries of a reported name list, capped. Anything else in the
/// list (a newer CLI could send objects) is skipped instead of failing the
/// whole `init`.
fn command_names(values: Vec<Value>) -> Vec<String> {
    values
        .into_iter()
        .filter_map(|value| match value {
            Value::String(name) => Some(name),
            _ => None,
        })
        .filter(|name| !name.is_empty() && name.len() <= MAX_COMMAND_NAME_BYTES)
        .take(MAX_COMMAND_NAMES)
        .collect()
}

fn stream_event(envelope: wire::StreamEventEnvelope) -> Option<AgentEvent> {
    // Sub-agent deltas are forwarded with their owner so a client can route
    // them away from the main answer instead of losing them.
    let parent_tool_use_id = envelope.parent_tool_use_id;
    match envelope.event {
        wire::StreamEvent::ContentBlockStart {
            content_block: wire::StartedBlock::ToolUse { id, name },
        } => Some(AgentEvent::ToolCallStarted {
            id,
            tool_kind: Some(super::tools::kind_of(&name)),
            name,
            parent_tool_use_id,
            // The arguments stream after the start; they come complete
            // with the `ToolUse` block.
            canonical: None,
        }),
        wire::StreamEvent::ContentBlockDelta { delta } => match delta {
            wire::Delta::Text { text } => Some(AgentEvent::TextDelta {
                text,
                parent_tool_use_id,
            }),
            wire::Delta::Thinking { thinking } => Some(AgentEvent::ThinkingDelta {
                text: thinking,
                parent_tool_use_id,
            }),
            wire::Delta::InputJson { partial_json } => Some(AgentEvent::ToolInputDelta {
                partial_json,
                parent_tool_use_id,
            }),
            wire::Delta::Other => None,
        },
        wire::StreamEvent::ContentBlockStart { .. } | wire::StreamEvent::Other => None,
    }
}

pub(crate) fn assistant_message(
    envelope: wire::AssistantEnvelope,
    wire_type: &str,
) -> Result<AgentEvent, ParseError> {
    let blocks = envelope
        .message
        .content
        .into_iter()
        .map(|block| content_block(block, wire_type))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(AgentEvent::AssistantMessage {
        blocks,
        parent_tool_use_id: envelope.parent_tool_use_id,
        id: envelope.uuid,
        usage: envelope.message.usage.map(token_usage),
    })
}

fn token_usage(usage: wire::Usage) -> TokenUsage {
    TokenUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
    }
}

/// A message the user sent: its text blocks joined, its pictures by
/// reference. Content is a plain string or an array of blocks.
pub(crate) fn user_message(content: Value, uuid: Option<String>) -> AgentEvent {
    let (text, images) = match &content {
        Value::String(text) => (text.clone(), Vec::new()),
        Value::Array(blocks) => {
            let text = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            let prefix = format!("u:{}", uuid.as_deref().unwrap_or_default());
            (text, images_of(blocks, &prefix))
        }
        _ => (String::new(), Vec::new()),
    };
    let (text, truncated) = preview(text);
    AgentEvent::UserMessage {
        id: uuid,
        text,
        truncated,
        images,
    }
}

/// Pictures among `blocks`, each named `<prefix>:<n>` with `n` its place
/// among the pictures; the engine finds the bytes again by that name.
fn images_of(blocks: &[Value], prefix: &str) -> Vec<ImageRef> {
    blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
        .enumerate()
        .map(|(n, block)| image_ref(block, format!("{prefix}:{n}")))
        .collect()
}

fn image_ref(block: &Value, id: String) -> ImageRef {
    let source = block.get("source");
    let field = |name: &str| source.and_then(|s| s.get(name)).and_then(Value::as_str);
    let media_type = field("media_type").unwrap_or("application/octet-stream");
    let data = field("data").filter(|_| field("type") == Some("base64"));
    let size = data.and_then(crate::image::dimensions);
    ImageRef {
        id,
        media_type: media_type.to_owned(),
        bytes: data.map(crate::image::decoded_len).unwrap_or(0),
        width: size.map(|s| s.width),
        height: size.map(|s| s.height),
    }
}

/// Bytes of an assistant text or thinking block kept from its start; the
/// end keeps [`BLOCK_TAIL_BYTES`]. A block has no field to say it was cut, so
/// the cut is marked in the text itself.
pub(crate) const BLOCK_HEAD_BYTES: usize = 96 * 1024;
/// Bytes of an assistant text or thinking block kept from its end.
pub(crate) const BLOCK_TAIL_BYTES: usize = 32 * 1024;
/// Longest string kept inside a tool call's arguments.
pub(crate) const INPUT_STRING_BYTES: usize = 64 * 1024;

/// `text` cut to its first `head` and last `tail` bytes with a visible mark
/// between them.
pub(crate) fn cut_text(text: String, head: usize, tail: usize) -> String {
    let total = text.len();
    match shorten(text, head, tail) {
        (kept, Some(cut)) => {
            let head_end = usize::try_from(cut.head_bytes).unwrap_or(kept.len());
            let removed = total - kept.len();
            format!(
                "{}\n…[{removed} bytes cut]…\n{}",
                &kept[..head_end],
                &kept[head_end..]
            )
        }
        (kept, None) => kept,
    }
}

/// `input` with every string longer than `max` bytes cut, so one tool call
/// (a file written whole) cannot make a message larger than a frame.
pub(crate) fn cut_input(input: Value, max: usize) -> Value {
    match input {
        Value::String(text) if text.len() > max => {
            Value::String(cut_text(text, max * 3 / 4, max / 4))
        }
        Value::Array(items) => Value::Array(items.into_iter().map(|v| cut_input(v, max)).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(k, v)| (k, cut_input(v, max)))
                .collect(),
        ),
        other => other,
    }
}

pub(crate) fn content_block(block: Value, wire_type: &str) -> Result<ContentBlock, ParseError> {
    let block_type = block
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(match block_type.as_str() {
        "text" => {
            let text: wire::TextBlock = decode(block, wire_type)?;
            ContentBlock::Text {
                text: cut_text(text.text, BLOCK_HEAD_BYTES, BLOCK_TAIL_BYTES),
            }
        }
        "thinking" => {
            let thinking: wire::ThinkingBlock = decode(block, wire_type)?;
            ContentBlock::Thinking {
                text: cut_text(thinking.thinking, BLOCK_HEAD_BYTES, BLOCK_TAIL_BYTES),
            }
        }
        "tool_use" => {
            let tool: wire::ToolUseBlock = decode(block, wire_type)?;
            ContentBlock::ToolUse {
                id: tool.id,
                tool_kind: Some(super::tools::kind_of(&tool.name)),
                canonical: super::tools::canonical(&tool.name, &tool.input),
                name: tool.name,
                input: cut_input(tool.input, INPUT_STRING_BYTES),
            }
        }
        _ => ContentBlock::Other {
            wire_type: block_type,
        },
    })
}

/// The tool results of one user record. `structured` is the record's
/// structured tool result; it is read only when the record answers exactly
/// one call, since it does not say which call it belongs to.
pub(crate) fn tool_results(
    content: Value,
    parent_tool_use_id: Option<&str>,
    uuid: Option<&str>,
    structured: Option<&Value>,
    wire_type: &str,
) -> Result<Vec<AgentEvent>, ParseError> {
    let Value::Array(blocks) = content else {
        return Ok(Vec::new());
    };
    let results = blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        .count();
    let structured = structured.filter(|_| results == 1);
    blocks
        .into_iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        .map(|block| {
            let mut result: wire::ToolResultBlock = decode(block, wire_type)?;
            let images = match &result.content {
                Value::Array(inner) => images_of(inner, &format!("t:{}", result.tool_use_id)),
                _ => Vec::new(),
            };
            let (content, truncated) = preview(take_text(&mut result.content));
            let tasks = structured
                .filter(|_| !result.is_error)
                .and_then(super::tasks::task_report)
                .map(Box::new);
            Ok(AgentEvent::ToolResult {
                tool_use_id: result.tool_use_id,
                content,
                is_error: result.is_error,
                parent_tool_use_id: parent_tool_use_id.map(str::to_owned),
                id: uuid.map(str::to_owned),
                truncated,
                images,
                tasks,
                // A result does not name its tool; the call carries the kind.
                tool_kind: None,
            })
        })
        .collect()
}

/// Tool output arrives as a plain string or as an array of content blocks.
/// Only text survives here; pictures travel as [`ImageRef`]s.
pub(crate) fn flatten_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// [`flatten_text`] that moves a lone text out instead of copying it: tool
/// output reaches megabytes, and a copy next to the parsed record doubles
/// what reading its transcript line costs.
fn take_text(content: &mut Value) -> String {
    match content {
        Value::String(text) => std::mem::take(text),
        Value::Array(blocks) => {
            let mut texts = blocks
                .iter_mut()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| match block.get_mut("text") {
                    Some(Value::String(text)) => Some(text),
                    _ => None,
                });
            match (texts.next(), texts.next()) {
                (None, _) => String::new(),
                (Some(only), None) => std::mem::take(only),
                _ => flatten_text(content),
            }
        }
        _ => String::new(),
    }
}

/// Classifies how a turn ended.
///
/// The recordings show an interrupt (control request `interrupt` while a tool
/// runs) ending as `subtype: error_during_execution`, `is_error: true`,
/// `terminal_reason: aborted_tools`. The CLI names its abort reasons
/// `aborted_*`, so any such reason counts as an interrupt. A `success` result
/// that still sets `is_error` (e.g. an API error text) counts as a failure.
fn outcome(result: &wire::ResultMessage) -> TurnOutcome {
    let aborted = result
        .terminal_reason
        .as_deref()
        .is_some_and(|reason| reason.starts_with("aborted"));
    if result.subtype == "success" && !result.is_error {
        TurnOutcome::Completed
    } else if aborted {
        TurnOutcome::Interrupted
    } else {
        TurnOutcome::Failed
    }
}

fn turn_summary(result: wire::ResultMessage) -> TurnSummary {
    TurnSummary {
        outcome: outcome(&result),
        result: result.result,
        terminal_reason: result.terminal_reason,
        duration_ms: result.duration_ms,
        total_cost_usd: result.total_cost_usd,
        session_id: Some(result.session_id).filter(|id| !id.is_empty()),
        turn_id: None,
        usage: result.usage.map(token_usage),
        duration_api_ms: result.duration_api_ms,
        num_turns: result.num_turns,
        id: result.uuid,
    }
}

/// One event per reported window. The top-level `status` is the only status
/// the CLI sends, so every window carries it. The window named by
/// `rateLimitType` comes first and falls back to the top-level numbers.
fn rate_limits(info: wire::RateLimitInfo) -> Vec<RateLimit> {
    let wire::RateLimitInfo {
        status,
        rate_limit_type,
        resets_at,
        utilization,
        mut unified_windows,
    } = info;
    let mut limits = Vec::with_capacity(unified_windows.len() + 1);
    if let Some(primary) = rate_limit_type {
        let window = unified_windows.remove(&primary);
        limits.push(RateLimit {
            window: primary,
            status: status.clone(),
            utilization: window.as_ref().and_then(|w| w.utilization).or(utilization),
            resets_at: window.as_ref().and_then(|w| w.resets_at).or(resets_at),
        });
    }
    limits.extend(unified_windows.into_iter().map(|(name, window)| RateLimit {
        window: name,
        status: status.clone(),
        utilization: window.utilization,
        resets_at: window.resets_at,
    }));
    limits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Vec<AgentEvent> {
        match parse_line(line) {
            Ok(events) => events,
            Err(err) => panic!("parse failed: {err}"),
        }
    }

    fn summary(line: &str) -> TurnSummary {
        match parse(line).as_slice() {
            [AgentEvent::TurnCompleted(summary)] => summary.clone(),
            other => panic!("expected one TurnCompleted, got {other:?}"),
        }
    }

    #[test]
    fn blank_line_yields_no_events() {
        assert!(parse("   ").is_empty());
    }

    #[test]
    fn non_json_line_is_an_error() {
        assert!(matches!(parse_line("not json"), Err(ParseError::Json(_))));
    }

    #[test]
    fn json_array_is_not_a_message() {
        assert!(matches!(parse_line("[1,2]"), Err(ParseError::NotAMessage)));
    }

    #[test]
    fn object_without_type_is_not_a_message() {
        assert!(matches!(
            parse_line(r#"{"subtype":"init"}"#),
            Err(ParseError::NotAMessage)
        ));
    }

    #[test]
    fn a_malformed_line_should_not_carry_its_values_into_the_error() {
        let err = parse_line(
            r#"{"type":"system","subtype":"init","session_id":"s","tools":"private-marker-7"}"#,
        )
        .unwrap_err();

        assert!(
            !err.to_string().contains("private-marker-7"),
            "the error text repeats a value of the line: {err}"
        );
    }

    #[test]
    fn a_request_with_an_id_but_a_broken_body_should_still_come_through_to_be_refused() {
        let missing_tool = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","input":{}}}"#;

        let out = parse_output_line(missing_tool);

        assert!(
            out.as_ref().is_ok_and(|out| !out.is_empty()),
            "a broken request was dropped while the agent waits for its answer: {out:?}"
        );
        assert_eq!(
            out.unwrap(),
            vec![Output::MalformedRequest("r1".to_owned())]
        );
    }

    #[test]
    fn a_request_whose_input_is_not_an_object_should_not_be_offered_for_approval() {
        let text_input = r#"{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":"make"}}"#;
        let no_input = r#"{"type":"control_request","request_id":"r3","request":{"subtype":"can_use_tool","tool_name":"Bash"}}"#;

        for line in [text_input, no_input] {
            let out = parse_output_line(line).unwrap();
            assert!(
                !matches!(out.as_slice(), [Output::Request(_)]),
                "a call without an input object became an approvable request: {out:?}"
            );
            assert!(matches!(out.as_slice(), [Output::MalformedRequest(_)]));
        }
    }

    #[test]
    fn init_without_session_id_is_malformed() {
        assert!(matches!(
            parse_line(r#"{"type":"system","subtype":"init"}"#),
            Err(ParseError::Malformed { wire_type, .. }) if wire_type == "system/init"
        ));
    }

    #[test]
    fn compact_boundary_becomes_context_compacted() {
        let line = r#"{"type":"system","subtype":"compact_boundary","session_id":"s","compact_metadata":{"trigger":"auto","pre_tokens":1}}"#;
        assert_eq!(parse(line), vec![AgentEvent::ContextCompacted]);
    }

    #[test]
    fn unknown_system_subtype_keeps_type_and_subtype() {
        let line = r#"{"type":"system","subtype":"task_started","session_id":"s"}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::Unknown {
                wire_type: "system/task_started".into()
            }]
        );
    }

    #[test]
    fn unknown_type_without_subtype_keeps_type() {
        let line = r#"{"type":"control_response","response":{"subtype":"success"}}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::Unknown {
                wire_type: "control_response".into()
            }]
        );
    }

    #[test]
    fn null_status_yields_no_events() {
        let line = r#"{"type":"system","subtype":"status","status":null,"session_id":"s"}"#;
        assert!(parse(line).is_empty());
    }

    #[test]
    fn thinking_delta_becomes_thinking_delta() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}},"parent_tool_use_id":null}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::ThinkingDelta {
                text: "hmm".into(),
                parent_tool_use_id: None,
            }]
        );
    }

    #[test]
    fn signature_delta_yields_no_events() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"x"}}}"#;
        assert!(parse(line).is_empty());
    }

    #[test]
    fn unknown_stream_event_yields_no_events() {
        let line = r#"{"type":"stream_event","event":{"type":"brand_new_event"}}"#;
        assert!(parse(line).is_empty());
    }

    #[test]
    fn text_block_start_yields_no_events() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}"#;
        assert!(parse(line).is_empty());
    }

    #[test]
    fn sub_agent_text_delta_keeps_its_parent() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}},"parent_tool_use_id":"toolu_1"}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::TextDelta {
                text: "x".into(),
                parent_tool_use_id: Some("toolu_1".into()),
            }]
        );
    }

    #[test]
    fn sub_agent_tool_start_keeps_its_parent() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_2","name":"Read","input":{}}},"parent_tool_use_id":"toolu_1"}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::ToolCallStarted {
                id: "toolu_2".into(),
                name: "Read".into(),
                parent_tool_use_id: Some("toolu_1".into()),
                tool_kind: Some(navak_core::event::ToolKind::Read),
                canonical: None,
            }]
        );
    }

    #[test]
    fn a_complete_tool_call_should_carry_its_kind_and_shared_input() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test","description":"run"}}]}}"#;

        let events = parse(line);
        let [AgentEvent::AssistantMessage { blocks, .. }] = events.as_slice() else {
            panic!("not one message");
        };

        let [
            ContentBlock::ToolUse {
                tool_kind,
                canonical,
                input,
                ..
            },
        ] = blocks.as_slice()
        else {
            panic!("not one call");
        };
        assert_eq!(
            (
                *tool_kind,
                canonical.as_ref().and_then(|c| c.command.as_deref()),
                input["description"].as_str()
            ),
            (
                Some(navak_core::event::ToolKind::Shell),
                Some("cargo test"),
                Some("run")
            )
        );
    }

    #[test]
    fn sub_agent_input_delta_keeps_its_parent() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"a\""}},"parent_tool_use_id":"toolu_1"}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::ToolInputDelta {
                partial_json: "{\"a\"".into(),
                parent_tool_use_id: Some("toolu_1".into()),
            }]
        );
    }

    #[test]
    fn sub_agent_tool_result_keeps_its_parent() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2","content":"ok"}]},"parent_tool_use_id":"toolu_1"}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::ToolResult {
                tool_use_id: "toolu_2".into(),
                content: "ok".into(),
                is_error: false,
                parent_tool_use_id: Some("toolu_1".into()),
                id: None,
                truncated: None,
                images: Vec::new(),
                tasks: None,
                tool_kind: None,
            }]
        );
    }

    #[test]
    fn assistant_thinking_and_unknown_blocks_are_mapped() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"plan","signature":"sig"},{"type":"redacted_thinking","data":"x"}]},"parent_tool_use_id":"toolu_9"}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::AssistantMessage {
                blocks: vec![
                    ContentBlock::Thinking {
                        text: "plan".into()
                    },
                    ContentBlock::Other {
                        wire_type: "redacted_thinking".into()
                    },
                ],
                parent_tool_use_id: Some("toolu_9".into()),
                id: None,
                usage: None,
            }]
        );
    }

    #[test]
    fn tool_result_array_content_is_flattened_to_text() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"a"},{"type":"image","source":{}},{"type":"text","text":"b"}]}]}}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::ToolResult {
                tool_use_id: "t1".into(),
                content: "a\nb".into(),
                is_error: false,
                parent_tool_use_id: None,
                id: None,
                truncated: None,
                images: vec![ImageRef {
                    id: "t:t1:0".into(),
                    media_type: "application/octet-stream".into(),
                    bytes: 0,
                    width: None,
                    height: None,
                }],
                tasks: None,
                tool_kind: None,
            }]
        );
    }

    #[test]
    fn every_tool_result_block_becomes_an_event() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"1"},{"type":"tool_result","tool_use_id":"b","content":"2","is_error":true}]}}"#;
        assert_eq!(parse(line).len(), 2);
    }

    #[test]
    fn replayed_user_message_is_an_ack_and_a_user_message() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]},"session_id":"s","parent_tool_use_id":null,"uuid":"u-1","isReplay":true}"#;
        assert_eq!(
            parse_output_line(line).unwrap(),
            vec![
                Output::Ack(UserAck {
                    uuid: "u-1".into(),
                    delivery: Delivery::Started
                }),
                Output::Event(AgentEvent::UserMessage {
                    id: Some("u-1".into()),
                    text: "hi".into(),
                    truncated: None,
                    images: Vec::new(),
                }),
            ]
        );
    }

    const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

    #[test]
    fn user_message_pictures_should_become_references_with_their_size() {
        let line = format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"text","text":"look"}},{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{PNG_3X2}"}}}}]}},"uuid":"u-2","isReplay":true}}"#
        );
        let events = parse(&line);
        let [AgentEvent::UserMessage { text, images, .. }] = events.as_slice() else {
            panic!("expected one user message, got {events:?}");
        };
        assert_eq!(text, "look");
        assert_eq!(
            images,
            &vec![ImageRef {
                id: "u:u-2:0".into(),
                media_type: "image/png".into(),
                bytes: 74,
                width: Some(3),
                height: Some(2),
            }]
        );
    }

    #[test]
    fn long_tool_output_should_keep_its_ends_and_say_how_long_it_was() {
        let body = format!("{}{}", "a".repeat(20_000), "z".repeat(10_000));
        let line = format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t9","content":"{body}"}}]}},"uuid":"r-1"}}"#
        );
        let events = parse(&line);
        let [
            AgentEvent::ToolResult {
                content,
                truncated: Some(cut),
                id,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("expected one cut tool result, got {events:?}");
        };
        assert_eq!(cut.total_bytes, 30_000);
        assert_eq!(content.len(), 16 * 1024);
        assert!(content.starts_with('a') && content.ends_with('z'));
        assert_eq!(id.as_deref(), Some("r-1"));
    }

    #[test]
    fn tool_result_pictures_should_be_named_after_the_call() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"shot"},{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"AAAA"}}]}]}}"#;
        let events = parse(line);
        let [AgentEvent::ToolResult { images, .. }] = events.as_slice() else {
            panic!("expected one tool result, got {events:?}");
        };
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].id, "t:t1:0");
        assert_eq!((images[0].bytes, images[0].width), (3, None));
    }

    #[test]
    fn result_tokens_and_message_usage_should_be_kept() {
        let result = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":4,"num_turns":2,"session_id":"s","uuid":"res-1","usage":{"input_tokens":3,"output_tokens":7,"cache_read_input_tokens":11,"cache_creation_input_tokens":13}}"#;
        let summary = summary(result);
        assert_eq!(
            summary.usage,
            Some(TokenUsage {
                input_tokens: 3,
                output_tokens: 7,
                cache_read_input_tokens: 11,
                cache_creation_input_tokens: 13,
            })
        );
        assert_eq!(
            (summary.duration_api_ms, summary.num_turns, summary.id),
            (Some(4), Some(2), Some("res-1".to_owned()))
        );
        let message = r#"{"type":"assistant","uuid":"a-1","message":{"content":[{"type":"text","text":"x"}],"usage":{"input_tokens":1,"output_tokens":2}}}"#;
        let events = parse(message);
        let [AgentEvent::AssistantMessage { id, usage, .. }] = events.as_slice() else {
            panic!("expected one message, got {events:?}");
        };
        assert_eq!(id.as_deref(), Some("a-1"));
        assert_eq!(usage.map(|u| u.context_tokens()), Some(1));
    }

    #[test]
    fn command_lifecycle_states_become_acks() {
        let states: Vec<_> = ["queued", "started", "completed", "cancelled", "odd"]
            .into_iter()
            .map(|state| {
                let line = format!(
                    r#"{{"type":"command_lifecycle","command_uuid":"c","state":"{state}","uuid":"x","session_id":"s"}}"#
                );
                parse_output_line(&line).unwrap()
            })
            .collect();
        let ack = |delivery| {
            vec![Output::Ack(UserAck {
                uuid: "c".into(),
                delivery,
            })]
        };
        assert_eq!(
            states,
            vec![
                ack(Delivery::Queued),
                ack(Delivery::Started),
                ack(Delivery::Completed),
                ack(Delivery::Cancelled),
                ack(Delivery::Other("odd".into())),
            ]
        );
    }

    #[test]
    fn lifecycle_yields_no_events_and_the_echo_only_the_message() {
        let lifecycle = r#"{"type":"command_lifecycle","command_uuid":"c","state":"queued"}"#;
        let echo = r#"{"type":"user","message":{"content":"hi"},"uuid":"u","isReplay":true}"#;
        assert!(parse(lifecycle).is_empty());
        assert!(
            matches!(parse(echo).as_slice(), [AgentEvent::UserMessage { text, .. }] if text == "hi")
        );
    }

    #[test]
    fn a_replayed_message_should_be_acknowledged_whatever_its_text() {
        // The user may well paste a command's output: the echo of that
        // message still answers it. Lines the CLI echoes on its own carry
        // uuids nobody sent and are told apart by whoever sent the uuids.
        let line = r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>pasted output</local-command-stdout>"},"session_id":"s","uuid":"ours-1","isReplay":true}"#;

        let acks: Vec<_> = parse_output_line(line)
            .unwrap()
            .into_iter()
            .filter_map(|output| match output {
                Output::Ack(ack) => Some(ack.uuid),
                _ => None,
            })
            .collect();

        assert_eq!(acks, ["ours-1"]);
    }

    #[test]
    fn user_message_with_uuid_but_no_replay_flag_is_not_an_ack() {
        let line = r#"{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]},"uuid":"u"}"#;
        assert_eq!(
            parse_output_line(line).unwrap(),
            vec![Output::Event(AgentEvent::Unknown {
                wire_type: "user".into()
            })]
        );
    }

    #[test]
    fn user_text_message_is_unknown() {
        let line = r#"{"type":"user","message":{"role":"user","content":"hello"}}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::Unknown {
                wire_type: "user".into()
            }]
        );
    }

    #[test]
    fn success_result_is_completed() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","terminal_reason":"completed","duration_ms":5,"total_cost_usd":0.5,"session_id":"s"}"#;
        assert_eq!(summary(line).outcome, TurnOutcome::Completed);
    }

    #[test]
    fn aborted_error_result_is_interrupted() {
        let line = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","duration_ms":5,"session_id":"s"}"#;
        assert_eq!(summary(line).outcome, TurnOutcome::Interrupted);
    }

    #[test]
    fn error_result_without_abort_is_failed() {
        let line = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"terminal_reason":"max_turns","duration_ms":5,"session_id":"s"}"#;
        assert_eq!(summary(line).outcome, TurnOutcome::Failed);
    }

    #[test]
    fn success_result_flagged_as_error_is_failed() {
        let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error","duration_ms":5,"session_id":"s"}"#;
        assert_eq!(summary(line).outcome, TurnOutcome::Failed);
    }

    #[test]
    fn result_with_null_missing_or_odd_fields_should_still_end_the_turn() {
        // No `session_id`, null duration and counter, a string where a
        // number belongs: none of these may cost the end of the turn.
        let line = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":null,"total_cost_usd":"n/a","num_turns":"x","usage":{"input_tokens":null,"output_tokens":4}}"#;
        let out = parse_line(line);
        assert!(
            matches!(out.as_deref(), Ok([AgentEvent::TurnCompleted(_)])),
            "a readable turn end was dropped: {out:?}"
        );
        let summary = summary(line);
        assert_eq!(summary.outcome, TurnOutcome::Completed);
        assert_eq!(summary.duration_ms, 0);
        assert_eq!(summary.session_id, None);
        assert_eq!(summary.total_cost_usd, None);
        assert_eq!(summary.num_turns, None);
        let usage = summary.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (0, 4));
    }

    #[test]
    fn result_with_null_usage_should_still_end_the_turn() {
        let line = r#"{"type":"result","subtype":"error_during_execution","is_error":null,"terminal_reason":"aborted_tools","usage":null,"session_id":"s"}"#;
        let out = parse_line(line);
        assert!(
            matches!(out.as_deref(), Ok([AgentEvent::TurnCompleted(_)])),
            "a readable turn end was dropped: {out:?}"
        );
        assert_eq!(summary(line).outcome, TurnOutcome::Interrupted);
    }

    #[test]
    fn a_broken_line_that_is_a_turn_end_should_be_told_apart() {
        assert!(is_turn_end_line(
            r#" { "type" : "result", "subtype":"success","duration_ms":"#
        ));
        assert!(is_turn_end_line(r#"{"type":"result"}"#));
        // The CLI does not promise key order.
        assert!(is_turn_end_line(
            r#"{"duration_ms":5,"usage":{"type":"x"},"type":"result","session_id":"s"#
        ));
        // Another kind, or `result` only deeper inside or inside text, is not
        // a turn end.
        assert!(!is_turn_end_line(r#"{"type":"results","x":1"#));
        assert!(!is_turn_end_line(
            r#"{"type":"assistant","message":{"type":"result","#
        ));
        assert!(!is_turn_end_line(
            r#"{"type":"assistant","text":"\"type\":\"result\"","#
        ));
        assert!(!is_turn_end_line("not json"));
    }

    #[test]
    fn the_echo_of_a_sent_line_should_be_acknowledged_even_if_its_body_is_malformed() {
        let line = r#"{"type":"user","isReplay":true,"uuid":"ours-1","message":5}"#;
        let out = parse_output_line(line);
        assert!(
            matches!(
                out.as_deref(),
                Ok([Output::Ack(UserAck { uuid, delivery: Delivery::Started })]) if uuid == "ours-1"
            ),
            "the start of the turn was lost: {out:?}"
        );
    }

    #[test]
    fn rate_limit_emits_primary_window_first_then_others() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":10,"rateLimitType":"seven_day","unifiedWindows":{"five_hour":{"utilization":0.5,"resetsAt":5},"seven_day":{"utilization":0.1,"resetsAt":10}}}}"#;
        let windows: Vec<_> = parse(line)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::RateLimit(limit) => Some(limit.window),
                _ => None,
            })
            .collect();
        assert_eq!(windows, vec!["seven_day", "five_hour"]);
    }

    #[test]
    fn rate_limit_without_unified_windows_uses_top_level_numbers() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":10,"rateLimitType":"five_hour","utilization":0.9}}"#;
        assert_eq!(
            parse(line).first(),
            Some(&AgentEvent::RateLimit(RateLimit {
                window: "five_hour".into(),
                status: "allowed_warning".into(),
                utilization: Some(0.9),
                resets_at: Some(10),
            }))
        );
    }

    #[test]
    fn rate_limit_event_ends_with_the_shared_limits_update() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":10,"rateLimitType":"five_hour","utilization":1.0}}"#;
        let last = parse(line).pop();
        assert!(matches!(
            last,
            Some(AgentEvent::LimitsUpdated(update))
                if update.windows.len() == 1
                    && update.rejection.as_ref().is_some_and(|r| r.resets_at == Some(10))
        ));
    }

    #[test]
    fn a_malformed_rate_limit_event_still_fails_as_before() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":5}}"#;
        assert!(parse_line(line).is_err());
    }

    #[test]
    fn rate_limit_without_any_window_is_unknown() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::Unknown {
                wire_type: "rate_limit_event".into()
            }]
        );
    }

    fn task_reports(line: &str) -> Vec<Option<navak_core::event::TaskReport>> {
        parse(line)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolResult { tasks, .. } => Some(tasks.map(|report| *report)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_task_result_should_carry_its_report() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"Task #1 created successfully: Шаг"}]},"tool_use_result":{"task":{"id":"1","subject":"Шаг"}}}"#;

        let reports = task_reports(line);

        assert_eq!(reports.len(), 1);
        let report = reports[0].clone().unwrap();
        assert_eq!(report.tasks[0].id.as_deref(), Some("1"));
        assert_eq!(report.tasks[0].subject.as_deref(), Some("Шаг"));
    }

    #[test]
    fn a_structured_result_shared_by_two_results_should_be_given_to_neither() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"a"},{"type":"tool_result","tool_use_id":"t2","content":"b"}]},"tool_use_result":{"task":{"id":"1","subject":"s"}}}"#;

        assert_eq!(task_reports(line), [None, None]);
    }

    #[test]
    fn a_failed_task_call_should_carry_no_report() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"boom","is_error":true}]},"tool_use_result":{"task":{"id":"1","subject":"s"}}}"#;

        assert_eq!(task_reports(line), [None]);
    }

    #[test]
    fn a_prompt_suggestion_should_be_trimmed_and_cut_and_an_empty_one_dropped() {
        let line = r#"{"type":"prompt_suggestion","suggestion":"  run the tests \n","uuid":"u","session_id":"s"}"#;
        assert_eq!(
            parse(line),
            vec![AgentEvent::PromptSuggestion {
                text: "run the tests".into(),
                turn_id: None,
            }]
        );
        assert_eq!(
            parse(r#"{"type":"prompt_suggestion","suggestion":"   "}"#),
            vec![]
        );
        assert_eq!(parse(r#"{"type":"prompt_suggestion"}"#), vec![]);
        let long = format!(
            r#"{{"type":"prompt_suggestion","suggestion":"{}"}}"#,
            "я".repeat(5000)
        );
        let events = parse(&long);
        let [AgentEvent::PromptSuggestion { text, .. }] = events.as_slice() else {
            panic!("no suggestion");
        };
        assert!(text.len() <= navak_core::event::MAX_SUGGESTION_BYTES);
    }
}
