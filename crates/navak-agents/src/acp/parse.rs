//! `session/update` notifications and the end of a prompt turn → [`Output`]s.
//!
//! Built from recordings of OpenCode 1.19.6 (`tests/fixtures/acp/`,
//! `docs/protocol-acp.md`) and the ACP v1 schema. Every update type the
//! schema lists is either translated, kept as session state, or reported as
//! [`AgentEvent::Unknown`]; a type, field or stop reason this build does not
//! know never stops the reader.
//!
//! - `agent_message_chunk`, `agent_thought_chunk` → [`AgentEvent::TextDelta`],
//!   [`AgentEvent::ThinkingDelta`], and one [`AgentEvent::AssistantMessage`]
//!   per message once it is over (another message, a tool call, the end of
//!   the turn or of a replay);
//! - `user_message_chunk` (history replayed by `session/load`) →
//!   [`AgentEvent::UserMessage`];
//! - `tool_call` → [`AgentEvent::ToolCallStarted`]; the call's input arrives
//!   in later updates (OpenCode sends only `cwd` first), so the
//!   [`ContentBlock::ToolUse`] with the input follows when the call starts
//!   running, and [`AgentEvent::ToolResult`] when it completes or fails;
//! - `usage_update` → [`Output::Usage`]; `config_option_update`,
//!   `current_mode_update` → [`Output::Config`]; `available_commands_update`
//!   → [`Output::Commands`];
//! - `plan`, `plan_update`, `plan_removed`, `session_info_update` are dropped
//!   quietly; anything else is [`AgentEvent::Unknown`].

use std::collections::HashMap;
use std::time::Instant;

use navak_core::event::{
    AgentEvent, ContentBlock, SessionInfo, ToolInput, ToolKind, TurnSummary, clip, preview,
};
use navak_core::request::RequestClosed;
use serde_json::Value;

use super::config::SessionConfig;
use super::permission::PermissionRequest;
use super::wire::{ContextUsage, StopReason, token_usage};
use crate::codex::rpc::{RpcError, RpcId};

/// Bytes of text the translator keeps at most across the message being
/// written and the latest finished one; the rest is cut.
pub const MAX_RETAINED_BYTES: usize = 4 * 1024 * 1024;

/// Tool calls followed at once; a call beyond this is shown but its input
/// and result are not tracked.
pub const MAX_OPEN_TOOL_CALLS: usize = 256;

/// Largest tool input carried by an event, in bytes of JSON; a bigger one
/// is replaced by its size.
pub const MAX_EVENT_INPUT_BYTES: usize = 64 * 1024;

/// Commands kept from `available_commands_update` at most.
const MAX_COMMANDS: usize = 256;

/// Bytes of an id, name or type word kept at most.
const MAX_WORD_BYTES: usize = 256;

/// The `terminal_reason` of a turn whose process ended before it did.
pub const PROCESS_EXITED: &str = "process_exited";

/// The `terminal_reason` of a turn whose connection was closed because the
/// agent stopped reading its stdin.
pub const AGENT_NOT_READING: &str = "agent_not_reading";

/// The `terminal_reason` of a turn the agent answered with an error.
pub const PROMPT_ERROR: &str = "error";

/// Update types that carry nothing Navak shows; dropped without a trace.
const IGNORED: &[&str] = &["plan", "plan_update", "plan_removed", "session_info_update"];

/// One thing a line from the agent means.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// Something to show.
    Event(AgentEvent),
    /// The agent asks the user and waits; answer with
    /// [`super::Requester::answer`].
    Permission(Box<PermissionRequest>),
    /// A request stopped waiting without an answer from the user.
    RequestClosed {
        /// The request.
        id: RpcId,
        /// Why.
        reason: RequestClosed,
    },
    /// A request of the agent Navak does not serve (`fs/*`, `terminal/*`,
    /// anything unknown) was refused on the spot.
    RequestRefused {
        /// The request.
        id: RpcId,
        /// Its method, cut to a bound.
        method: String,
    },
    /// The session's settings changed (models, modes, effort).
    Config(SessionConfig),
    /// The context's size and the session's cost.
    Usage(ContextUsage),
    /// The commands the agent takes (`/name`), replacing earlier ones.
    Commands(Vec<AgentCommand>),
}

/// A command the agent offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    /// Its name, without the slash.
    pub name: String,
    /// What it does.
    pub description: String,
    /// A hint for its argument, when it takes one.
    pub input_hint: Option<String>,
}

/// A message still being written.
#[derive(Debug)]
struct Partial {
    message_id: Option<String>,
    thinking: bool,
    text: String,
    cut: bool,
}

/// A tool call between its start and its end.
#[derive(Debug)]
struct ToolEntry {
    name: String,
    kind: ToolKind,
    /// The input, or `{"omittedBytes": n}` when larger than
    /// [`MAX_EVENT_INPUT_BYTES`]: never more than an event carries.
    input: Value,
    /// Bytes of JSON `input` holds.
    kept_bytes: usize,
    /// `input` stands for a larger one that was dropped.
    input_cut: bool,
    /// What a client shows of the call, from the whole input.
    canonical: Option<Box<ToolInput>>,
    /// The first of the call's `locations`, its path cut like a canonical
    /// text: what the canonical form falls back on for a file.
    location: Value,
    /// The call with its input was reported.
    announced: bool,
}

impl ToolEntry {
    /// Keeps `input` up to the bound of an event.
    fn keep(&mut self, input: &Value) {
        let bytes = input.to_string().len();
        self.input_cut = bytes > MAX_EVENT_INPUT_BYTES;
        self.input = if self.input_cut {
            serde_json::json!({ "omittedBytes": bytes })
        } else {
            input.clone()
        };
        self.kept_bytes = if self.input_cut {
            self.input.to_string().len()
        } else {
            bytes
        };
    }
}

/// Turns ACP updates into [`Output`]s; one per session.
#[derive(Debug, Default)]
pub struct Translator {
    session_id: Option<String>,
    partial: Option<Partial>,
    /// Text of the latest finished answer of the turn.
    last_text: Option<String>,
    tools: HashMap<String, ToolEntry>,
    config: SessionConfig,
    /// The session's cost in dollars, from the latest `usage_update`.
    cost_usd: Option<f64>,
    /// When the turn in progress began.
    turn_began: Option<Instant>,
    /// Names of the MCP servers the session was opened with: the agent
    /// names their tools `<server>_<tool>`.
    mcp_servers: Vec<String>,
}

impl Translator {
    /// A translator with no session yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The agent's session, once one is open.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Bytes of text and tool input the translator holds now.
    pub fn retained_bytes(&self) -> usize {
        self.partial
            .as_ref()
            .map_or(0, |partial| partial.text.len())
            + self.last_text.as_ref().map_or(0, String::len)
            + self
                .tools
                .values()
                .map(|entry| entry.kept_bytes)
                .sum::<usize>()
    }

    /// The session's settings as last reported.
    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// Whether a turn is in progress.
    pub fn in_turn(&self) -> bool {
        self.turn_began.is_some()
    }

    /// A session was opened (`session/new`, `session/load`,
    /// `session/resume`): `result` is the agent's answer. Returns
    /// [`AgentEvent::SessionStarted`] and the settings.
    pub fn session_opened(
        &mut self,
        session_id: &str,
        result: &Value,
        base: SessionInfo,
    ) -> Vec<Output> {
        let mut out = self.flush();
        self.session_id = Some(session_id.to_owned());
        self.mcp_servers = base
            .mcp_servers
            .iter()
            .map(|server| server.name.clone())
            .collect();
        if let Some(config) = SessionConfig::from_value(result) {
            self.config = config;
        }
        let current = |option: Option<&super::config::ConfigOption>| {
            option
                .and_then(super::config::ConfigOption::current)
                .unwrap_or("")
                .to_owned()
        };
        let info = SessionInfo {
            session_id: session_id.to_owned(),
            model: current(self.config.model()),
            permission_mode: current(self.config.mode()),
            ..base
        };
        out.push(Output::Event(AgentEvent::SessionStarted(Box::new(info))));
        out.push(Output::Config(self.config.clone()));
        out
    }

    /// The settings changed by an answer to `session/set_config_option`.
    pub fn config_changed(&mut self, result: &Value) -> Vec<Output> {
        match SessionConfig::from_value(result) {
            Some(config) if config != self.config => {
                self.config = config;
                vec![Output::Config(self.config.clone())]
            }
            _ => Vec::new(),
        }
    }

    /// A `session/prompt` was sent: a turn begins.
    pub fn turn_began(&mut self) {
        self.turn_began = Some(Instant::now());
        self.last_text = None;
    }

    /// A `session/prompt` never reached the agent: no turn runs.
    pub fn turn_abandoned(&mut self) {
        self.turn_began = None;
    }

    /// The answer to `session/prompt` came: the turn is over. `answer` is
    /// the result, or the error the agent answered with.
    pub fn turn_ended(&mut self, answer: std::result::Result<&Value, &RpcError>) -> Vec<Output> {
        let mut out = self.flush();
        let duration_ms = self.turn_began.take().map_or(0, |began| {
            u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        self.tools.clear();
        let (outcome, reason, usage, result) = match answer {
            Ok(result) => {
                let stop = StopReason::from_wire(result["stopReason"].as_str().unwrap_or(""));
                (
                    stop.outcome(),
                    stop.as_str().to_owned(),
                    token_usage(&result["usage"]),
                    self.last_text.take(),
                )
            }
            Err(error) => (
                navak_core::event::TurnOutcome::Failed,
                PROMPT_ERROR.to_owned(),
                None,
                Some(error.message.clone()),
            ),
        };
        out.push(Output::Event(AgentEvent::TurnCompleted(TurnSummary {
            outcome,
            result,
            terminal_reason: Some(reason),
            duration_ms,
            total_cost_usd: self.cost_usd,
            session_id: self.session_id.clone(),
            turn_id: None,
            usage,
            duration_api_ms: None,
            num_turns: None,
            id: None,
        })));
        out
    }

    /// The replay of a loaded session's history is over.
    pub fn replay_ended(&mut self) -> Vec<Output> {
        self.tools.clear();
        self.flush()
    }

    /// The process ended: a turn in progress ends as failed with
    /// [`PROCESS_EXITED`].
    pub fn process_ended(&mut self) -> Vec<Output> {
        self.connection_lost(PROCESS_EXITED)
    }

    /// The connection ended: a turn in progress ends as failed, `reason`
    /// in its `terminal_reason`.
    pub fn connection_lost(&mut self, reason: &str) -> Vec<Output> {
        if !self.in_turn() {
            return self.flush();
        }
        let mut out = self.turn_ended(Err(&RpcError {
            code: 0,
            message: String::new(),
        }));
        if let Some(Output::Event(AgentEvent::TurnCompleted(summary))) = out.last_mut() {
            summary.terminal_reason = Some(reason.to_owned());
            summary.result = None;
        }
        out
    }

    /// Translates the `params` of one `session/update`.
    pub fn session_update(&mut self, params: &Value) -> Vec<Output> {
        let update = &params["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or("");
        match kind {
            "agent_message_chunk" => self.chunk(update, false),
            "agent_thought_chunk" => self.chunk(update, true),
            "user_message_chunk" => self.user_chunk(update),
            "tool_call" => self.tool_call(update, true),
            "tool_call_update" => self.tool_call(update, false),
            "usage_update" => {
                let Some(usage) = ContextUsage::from_update(update) else {
                    return vec![unknown(kind)];
                };
                if let Some(cost) = usage.cost_usd() {
                    self.cost_usd = Some(cost);
                }
                vec![Output::Usage(usage)]
            }
            "config_option_update" => match SessionConfig::from_value(update) {
                Some(config) => {
                    self.config = config;
                    vec![Output::Config(self.config.clone())]
                }
                None => vec![unknown(kind)],
            },
            "current_mode_update" => match update["currentModeId"].as_str() {
                Some(mode) => {
                    self.config.set_current_mode(mode);
                    vec![Output::Config(self.config.clone())]
                }
                None => vec![unknown(kind)],
            },
            "available_commands_update" => vec![Output::Commands(commands(update))],
            kind if IGNORED.contains(&kind) => Vec::new(),
            kind => vec![unknown(kind)],
        }
    }

    fn chunk(&mut self, update: &Value, thinking: bool) -> Vec<Output> {
        let content = &update["content"];
        let Some(text) = content_text(content) else {
            let block = content["type"].as_str().unwrap_or("");
            return vec![unknown(&format!(
                "{}:{block}",
                update["sessionUpdate"].as_str().unwrap_or("")
            ))];
        };
        let message_id = update["messageId"]
            .as_str()
            .map(|id| clip(id, MAX_WORD_BYTES));
        let mut out = Vec::new();
        let same = self.partial.as_ref().is_some_and(|partial| {
            partial.thinking == thinking
                && (message_id.is_none() || partial.message_id == message_id)
        });
        if !same {
            out.extend(self.flush());
            self.partial = Some(Partial {
                message_id,
                thinking,
                text: String::new(),
                cut: false,
            });
        }
        if let Some(partial) = self.partial.as_mut() {
            let room = MAX_RETAINED_BYTES
                .saturating_sub(partial.text.len())
                .saturating_sub(self.last_text.as_ref().map_or(0, String::len));
            if !partial.cut {
                if text.len() <= room {
                    partial.text.push_str(text);
                } else {
                    partial.text.push_str(&clip(text, room));
                    partial.cut = true;
                }
            }
        }
        out.push(Output::Event(if thinking {
            AgentEvent::ThinkingDelta {
                text: text.to_owned(),
                parent_tool_use_id: None,
            }
        } else {
            AgentEvent::TextDelta {
                text: text.to_owned(),
                parent_tool_use_id: None,
            }
        }));
        out
    }

    fn user_chunk(&mut self, update: &Value) -> Vec<Output> {
        let mut out = self.flush();
        match content_text(&update["content"]) {
            Some(text) => {
                let (text, truncated) = preview(text.to_owned());
                out.push(Output::Event(AgentEvent::UserMessage {
                    id: update["messageId"]
                        .as_str()
                        .map(|id| clip(id, MAX_WORD_BYTES)),
                    text,
                    truncated,
                    images: Vec::new(),
                }));
            }
            None => out.push(unknown(&format!(
                "user_message_chunk:{}",
                update["content"]["type"].as_str().unwrap_or("")
            ))),
        }
        out
    }

    /// Ends the message being written, as one [`AgentEvent::AssistantMessage`].
    fn flush(&mut self) -> Vec<Output> {
        let Some(partial) = self.partial.take() else {
            return Vec::new();
        };
        if partial.text.is_empty() {
            return Vec::new();
        }
        let block = if partial.thinking {
            ContentBlock::Thinking { text: partial.text }
        } else {
            let text = partial.text.clone();
            self.last_text = Some(partial.text);
            ContentBlock::Text { text }
        };
        vec![Output::Event(AgentEvent::AssistantMessage {
            blocks: vec![block],
            parent_tool_use_id: None,
            id: partial.message_id,
            usage: None,
        })]
    }

    fn tool_call(&mut self, update: &Value, created: bool) -> Vec<Output> {
        let Some(id) = update["toolCallId"].as_str() else {
            return vec![unknown(update["sessionUpdate"].as_str().unwrap_or(""))];
        };
        let id = clip(id, MAX_WORD_BYTES);
        let mut out = self.flush();
        if created || !self.tools.contains_key(&id) {
            // A call seen first in an update is still a call.
            let name = update["name"]
                .as_str()
                .or_else(|| update["title"].as_str())
                .unwrap_or("tool");
            let kind = self.kind_of(update["kind"].as_str(), name);
            let input = update.get("rawInput").unwrap_or(&Value::Null);
            let locations = update.get("locations").unwrap_or(&Value::Null);
            let canonical = self.canonical_of(kind, name, input, locations);
            out.push(Output::Event(AgentEvent::ToolCallStarted {
                id: id.clone(),
                name: clip(name, MAX_WORD_BYTES),
                parent_tool_use_id: None,
                tool_kind: Some(kind),
                canonical: canonical.clone(),
            }));
            if self.tools.len() < MAX_OPEN_TOOL_CALLS {
                let mut entry = ToolEntry {
                    name: clip(name, MAX_WORD_BYTES),
                    kind,
                    input: Value::Null,
                    kept_bytes: 0,
                    input_cut: false,
                    canonical,
                    location: first_location(locations),
                    announced: false,
                };
                entry.keep(input);
                self.tools.insert(id.clone(), entry);
            }
        } else if let Some(entry) = self.tools.get_mut(&id) {
            if let Some(kind) = update["kind"].as_str() {
                entry.kind = kind_of(&self.mcp_servers, Some(kind), &entry.name);
            }
            if let Some(locations) = update.get("locations").filter(|value| !value.is_null()) {
                entry.location = first_location(locations);
            }
            let locations = &entry.location;
            match update.get("rawInput").filter(|input| !input.is_null()) {
                Some(input) => {
                    entry.canonical =
                        canonical_of(&self.mcp_servers, entry.kind, &entry.name, input, locations);
                    entry.keep(input);
                }
                // The kept input is whole: the canonical form follows the
                // kind. A cut one keeps what was worked out from the whole.
                None if !entry.input_cut && update.get("kind").is_some() => {
                    entry.canonical = canonical_of(
                        &self.mcp_servers,
                        entry.kind,
                        &entry.name,
                        &entry.input,
                        locations,
                    );
                }
                None => {}
            }
        }
        let status = update["status"].as_str().unwrap_or("");
        if matches!(status, "in_progress" | "completed" | "failed")
            && let Some(entry) = self.tools.get_mut(&id).filter(|entry| !entry.announced)
        {
            entry.announced = true;
            out.push(Output::Event(AgentEvent::AssistantMessage {
                blocks: vec![ContentBlock::ToolUse {
                    id: id.clone(),
                    name: entry.name.clone(),
                    input: entry.input.clone(),
                    tool_kind: Some(entry.kind),
                    canonical: entry.canonical.clone(),
                }],
                parent_tool_use_id: None,
                id: Some(id.clone()),
                usage: None,
            }));
        }
        if matches!(status, "completed" | "failed") {
            let kind = self.tools.remove(&id).map(|entry| entry.kind);
            let (content, truncated) = preview(tool_output(update));
            out.push(Output::Event(AgentEvent::ToolResult {
                tool_use_id: id,
                content,
                is_error: status == "failed",
                parent_tool_use_id: None,
                id: None,
                truncated,
                images: Vec::new(),
                tasks: None,
                tool_kind: kind,
            }));
        }
        out
    }
}

impl Translator {
    fn kind_of(&self, kind: Option<&str>, name: &str) -> ToolKind {
        kind_of(&self.mcp_servers, kind, name)
    }

    fn canonical_of(
        &self,
        kind: ToolKind,
        name: &str,
        input: &Value,
        locations: &Value,
    ) -> Option<Box<ToolInput>> {
        canonical_of(&self.mcp_servers, kind, name, input, locations)
    }
}

/// The MCP server and tool a tool name `<server>_<tool>` stands for, when
/// `<server>` is one the session was opened with.
fn mcp_tool<'a>(servers: &[String], name: &'a str) -> Option<(&'a str, &'a str)> {
    servers.iter().find_map(|server| {
        let tool = name.strip_prefix(server.as_str())?.strip_prefix('_')?;
        (!tool.is_empty()).then_some((&name[..server.len()], tool))
    })
}

fn kind_of(servers: &[String], kind: Option<&str>, name: &str) -> ToolKind {
    match tool_kind(kind, Some(name)) {
        ToolKind::Other if mcp_tool(servers, name).is_some() => ToolKind::Mcp,
        known => known,
    }
}

fn canonical_of(
    servers: &[String],
    kind: ToolKind,
    name: &str,
    input: &Value,
    locations: &Value,
) -> Option<Box<ToolInput>> {
    if kind == ToolKind::Mcp {
        let (server, tool) = mcp_tool(servers, name)?;
        return ToolInput {
            server: ToolInput::text(server),
            tool: ToolInput::text(tool),
            ..ToolInput::default()
        }
        .boxed();
    }
    canonical_input(kind, input, locations)
}

/// The first location of a call, its path cut to a canonical text;
/// `null` when there is none.
fn first_location(locations: &Value) -> Value {
    locations
        .as_array()
        .and_then(|list| list.first())
        .and_then(|first| first["path"].as_str())
        .and_then(ToolInput::text)
        .map_or(Value::Null, |path| serde_json::json!([{ "path": path }]))
}

/// The text of a text content block.
fn content_text(content: &Value) -> Option<&str> {
    (content["type"].as_str() == Some("text"))
        .then(|| content["text"].as_str())
        .flatten()
}

/// The output of a finished tool call: the text of its content, else its
/// `rawOutput`.
fn tool_output(update: &Value) -> String {
    let mut parts = Vec::new();
    for item in update["content"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("content") => {
                if let Some(text) = content_text(&item["content"]) {
                    parts.push(text.to_owned());
                }
            }
            Some("diff") => {
                let path = item["path"].as_str().unwrap_or("");
                parts.push(format!(
                    "{path}\n{}",
                    item["newText"].as_str().unwrap_or("")
                ));
            }
            Some("terminal") => {
                parts.push(format!(
                    "[terminal {}]",
                    item["terminalId"].as_str().unwrap_or("")
                ));
            }
            _ => {}
        }
    }
    if !parts.is_empty() {
        return parts.join("\n");
    }
    let raw = &update["rawOutput"];
    for field in ["output", "error"] {
        if let Some(text) = raw[field].as_str() {
            return text.to_owned();
        }
    }
    match raw {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn commands(update: &Value) -> Vec<AgentCommand> {
    update["availableCommands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|command| {
            Some(AgentCommand {
                name: clip(command["name"].as_str()?, MAX_WORD_BYTES),
                description: clip(command["description"].as_str().unwrap_or(""), 1024),
                input_hint: command["input"]["hint"]
                    .as_str()
                    .map(|hint| clip(hint, MAX_WORD_BYTES)),
            })
        })
        .take(MAX_COMMANDS)
        .collect()
}

fn unknown(kind: &str) -> Output {
    Output::Event(AgentEvent::Unknown {
        wire_type: format!("session/update:{}", clip(kind, 64)),
    })
}

/// What sort of tool an ACP `kind` is; `name` decides what the kind leaves
/// open (`other`, `think`, absent).
pub(crate) fn tool_kind(kind: Option<&str>, name: Option<&str>) -> ToolKind {
    match kind {
        Some("execute") => ToolKind::Shell,
        Some("edit" | "delete" | "move") => ToolKind::Edit,
        Some("read") => ToolKind::Read,
        Some("search") => ToolKind::Search,
        Some("fetch") => ToolKind::Web,
        _ => match name.map(str::to_ascii_lowercase).as_deref() {
            Some("todowrite" | "todoread") => ToolKind::Plan,
            _ => ToolKind::Other,
        },
    }
}

/// The arguments of a call that a client shows, from its `rawInput` and
/// `locations`.
pub(crate) fn canonical_input(
    kind: ToolKind,
    input: &Value,
    locations: &Value,
) -> Option<Box<ToolInput>> {
    let field = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| input[*name].as_str())
            .and_then(ToolInput::text)
    };
    let location = || {
        locations
            .as_array()
            .and_then(|list| list.first())
            .and_then(|first| first["path"].as_str())
            .and_then(ToolInput::text)
    };
    let mut canonical = ToolInput::default();
    match kind {
        ToolKind::Shell => canonical.command = field(&["command", "cmd"]),
        ToolKind::Edit | ToolKind::Read => {
            canonical.file_path = field(&["filePath", "file_path", "path"]).or_else(location);
        }
        ToolKind::Search => {
            canonical.pattern = field(&["pattern", "query", "regex"]);
        }
        ToolKind::Web => {
            canonical.url = field(&["url"]);
            canonical.query = field(&["query"]);
        }
        ToolKind::Mcp | ToolKind::Plan | ToolKind::Other => {}
    }
    canonical.boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn update(update: Value) -> Value {
        json!({ "sessionId": "ses_1", "update": update })
    }

    #[test]
    fn an_unknown_update_should_be_reported_not_dropped() {
        let mut translator = Translator::new();
        let out = translator.session_update(&update(json!({ "sessionUpdate": "telepathy" })));
        assert_eq!(
            out,
            [Output::Event(AgentEvent::Unknown {
                wire_type: "session/update:telepathy".to_owned()
            })]
        );
        assert!(
            translator
                .session_update(&update(json!({ "sessionUpdate": "plan", "entries": [] })))
                .is_empty()
        );
    }

    #[test]
    fn a_tool_call_should_be_announced_with_the_input_that_came_later() {
        let mut translator = Translator::new();
        translator.turn_began();
        let started = translator.session_update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "bash",
            "kind": "execute", "status": "pending", "rawInput": { "cwd": "C:\\w" }
        })));
        assert!(matches!(
            &started[..],
            [Output::Event(AgentEvent::ToolCallStarted {
                tool_kind: Some(ToolKind::Shell),
                canonical: None,
                ..
            })]
        ));
        let running = translator.session_update(&update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "in_progress",
            "rawInput": { "command": "echo hi", "cwd": "C:\\w" }
        })));
        let Some(Output::Event(AgentEvent::AssistantMessage { blocks, .. })) = running.first()
        else {
            panic!("no tool use: {running:?}");
        };
        let ContentBlock::ToolUse { canonical, .. } = &blocks[0] else {
            panic!("not a tool use");
        };
        assert_eq!(
            canonical.as_ref().and_then(|input| input.command.clone()),
            Some("echo hi".to_owned())
        );
        let done = translator.session_update(&update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "failed",
            "content": [{ "type": "content", "content": { "type": "text", "text": "refused" } }]
        })));
        assert!(matches!(
            &done[..],
            [Output::Event(AgentEvent::ToolResult { is_error: true, content, .. })] if content == "refused"
        ));
    }

    #[test]
    fn a_huge_tool_input_should_be_kept_only_up_to_the_event_limit() {
        let mut translator = Translator::new();
        translator.turn_began();
        let command = "x".repeat(2 * 1024 * 1024);
        let raw_bytes = json!({ "command": command }).to_string().len();
        translator.session_update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "bash",
            "kind": "execute", "status": "pending", "rawInput": { "command": command }
        })));
        assert!(
            translator.retained_bytes() <= MAX_EVENT_INPUT_BYTES,
            "a tool input should be kept within the event limit, not whole: {} bytes held",
            translator.retained_bytes()
        );
        let running = translator.session_update(&update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "in_progress"
        })));
        let Some(Output::Event(AgentEvent::AssistantMessage { blocks, .. })) = running.first()
        else {
            panic!("no tool use: {running:?}");
        };
        let ContentBlock::ToolUse {
            input, canonical, ..
        } = &blocks[0]
        else {
            panic!("not a tool use");
        };
        assert_eq!(input["omittedBytes"].as_u64(), Some(raw_bytes as u64));
        assert_eq!(
            canonical
                .as_ref()
                .and_then(|input| input.command.as_ref().map(String::len)),
            Some(navak_core::event::MAX_CANONICAL_TEXT_BYTES)
        );
    }
}
