//! Translation of `codex app-server` notifications and server requests into
//! Navak's agent-neutral events.
//!
//! Unlike Claude Code's stream, Codex reports items with ids and a start and
//! an end (`item/started`, `item/completed`), so the translation keeps a
//! little state per turn ([`Translator`]): the inputs of tool items (an
//! approval request names only the item), the text of answers and reasoning
//! still being written (a steered or interrupted answer never completes),
//! the streamed output of commands, and the last answer for the turn's
//! summary. All of it shares one byte budget and one entry ceiling and is
//! dropped when the turn ends.
//!
//! Mapping (observed on 0.173.0, `tests/fixtures/codex/`):
//! - `thread/started` → [`AgentEvent::SessionStarted`];
//! - `item/agentMessage/delta` → [`AgentEvent::TextDelta`], reasoning deltas →
//!   [`AgentEvent::ThinkingDelta`];
//! - completed `userMessage`, `agentMessage`, `reasoning` items →
//!   [`AgentEvent::UserMessage`] and [`AgentEvent::AssistantMessage`];
//! - `commandExecution`, `fileChange`, `mcpToolCall` items → a tool call
//!   ([`AgentEvent::ToolCallStarted`] and an `AssistantMessage` with the
//!   call) when they start and an [`AgentEvent::ToolResult`] when they end,
//!   each with its [`ToolKind`] (`shell`, `edit`, `mcp`) and the shared
//!   [`ToolInput`] (command line; first file and file count; server and tool);
//! - `turn/completed` → [`AgentEvent::TurnCompleted`], after the final
//!   answer it carries when that answer's own `item/completed` was missed;
//! - `thread/compacted` → [`AgentEvent::ContextCompacted`];
//! - notifications Navak has no use for yet are dropped by name; any other
//!   method becomes [`AgentEvent::Unknown`].
//!
//! An approval request becomes answerable only when it can be shown whole
//! and belongs to the thread and turn in progress: a command with its
//! command line, folder and every scope field it carries; a file change with
//! the changes of its own started item. Anything else is refused.

use std::collections::{HashMap, HashSet};

use navak_core::event::{
    AgentEvent, ContentBlock, RateLimit, SessionInfo, TokenUsage, ToolInput, ToolKind, TurnOutcome,
    TurnSummary, clip, preview,
};
use navak_core::request::{MAX_REQUEST_FULL_INPUT_BYTES, RequestClosed};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::approval::{
    ApprovalKind, ApprovalRequest, COMMAND_APPROVAL, FILE_CHANGE_APPROVAL, command_suggestions,
    refusal,
};
use super::rpc::{Reply, RpcId};
use super::wire;

/// Items (tools and unfinished texts) a turn tracks at most.
const MAX_TRACKED_ITEMS: usize = 4096;

/// Bytes the translation holds at most, over all retained tool inputs,
/// unfinished texts and command outputs.
pub const MAX_RETAINED_BYTES: usize = 4 * 1024 * 1024;

/// Bytes of one unfinished answer or reasoning kept to report it when its
/// turn ends.
const MAX_PARTIAL_TEXT_BYTES: usize = 256 * 1024;

/// Bytes of one command's streamed output kept for its result.
const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

/// Bytes of a tool input an event carries; a larger one is summarized.
pub const MAX_EVENT_INPUT_BYTES: usize = 64 * 1024;

/// Bytes of a method name kept in an [`AgentEvent::Unknown`].
const MAX_WIRE_TYPE_BYTES: usize = 64;

/// What ends a text that was cut short.
pub const CUT_MARK: &str = "…";

/// The label of a turn that ended because the process did.
pub const PROCESS_EXITED: &str = "process_exited";

/// The label of a turn whose end Codex reported in a line Navak could not read.
pub const UNREADABLE_TURN_END: &str = "unreadable_turn_end";

/// Fields of a command approval request Navak shows by name; any other
/// field with a value is shown under `other`.
const COMMAND_FIELDS: &[&str] = &[
    "kind",
    "threadId",
    "turnId",
    "itemId",
    "startedAtMs",
    "approvalId",
    "environmentId",
    "reason",
    "networkApprovalContext",
    "command",
    "cwd",
    "commandActions",
    "additionalPermissions",
    "proposedExecpolicyAmendment",
    "proposedNetworkPolicyAmendments",
    "availableDecisions",
];

/// Notifications that carry nothing Navak shows yet. Dropped quietly; any
/// other unknown method becomes [`AgentEvent::Unknown`].
const IGNORED: &[&str] = &[
    "thread/status/changed",
    "thread/settings/updated",
    "thread/name/updated",
    "account/updated",
    "remoteControl/status/changed",
    "turn/moderationMetadata",
    "turn/diff/updated",
    "turn/plan/updated",
    "item/commandExecution/terminalInteraction",
    "item/fileChange/outputDelta",
    "item/fileChange/patchUpdated",
    "item/reasoning/summaryPartAdded",
    "item/mcpToolCall/progress",
    "mcpServer/startupStatus/updated",
    "skills/changed",
    "warning",
    "configWarning",
    "deprecationNotice",
    "hook/started",
    "hook/completed",
    "model/rerouted",
];

/// One thing a line from Codex means.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// Something to show.
    Event(AgentEvent),
    /// A turn began; its id is what `turn/interrupt` and `turn/steer` name.
    TurnStarted {
        /// The thread.
        thread_id: String,
        /// The new turn.
        turn_id: String,
    },
    /// Codex asks the user and waits; answer with the request's key.
    Request(Box<ApprovalRequest>),
    /// A request stopped waiting without an answer from the user.
    RequestClosed {
        /// The request.
        id: RpcId,
        /// Its turn.
        turn_id: String,
        /// Why.
        reason: RequestClosed,
    },
    /// Codex took a message sent with [`super::Requester::steer_turn`] into
    /// the turn in progress. Comes in stream order: before that turn's end,
    /// unless Codex reported the end first; then it comes after the end of
    /// the turn it names, and that turn had the message.
    Steered {
        /// The turn the message went into.
        turn_id: String,
        /// The tag the caller gave the message.
        tag: String,
    },
    /// A server request Navak does not show was refused on the spot.
    RequestRefused {
        /// The request.
        id: RpcId,
        /// Its method, cut to a bound.
        method: String,
    },
}

/// What to do with a server request.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestAction {
    /// Show it to the user and wait for the answer.
    Ask(Box<ApprovalRequest>),
    /// Answer at once with this refusal.
    Refuse(Reply),
}

/// The turn in progress.
#[derive(Debug, Default)]
struct TurnState {
    id: String,
    /// The text of the latest completed answer.
    last_text: Option<String>,
    /// The thread's token count before the turn's first model request, and
    /// its latest count; their difference is the turn's usage.
    tokens: Option<(wire::TokenBreakdown, wire::TokenBreakdown)>,
}

/// A tool item between its start and its end.
#[derive(Debug)]
struct ToolEntry {
    preview: Option<(String, ApprovalKind)>,
    /// The item type, e.g. `fileChange`.
    kind: String,
    /// The turn the item started in, as Codex said.
    turn_id: Option<String>,
    /// The input, when it fit the budget; a file change without it cannot
    /// be approved.
    input: Option<Value>,
    input_bytes: usize,
    /// Streamed command output, bounded.
    output: String,
    output_cut: bool,
}

/// An answer or reasoning still being written.
#[derive(Debug, Default)]
struct Partial {
    text: String,
    cut: bool,
    thinking: bool,
}

/// Turns Codex messages into [`Output`]s; one per process.
#[derive(Debug, Default)]
pub struct Translator {
    preview_servers: Vec<String>,
    thread_id: Option<String>,
    turn: Option<TurnState>,
    /// The turn that ended last, so a repeated end is not reported again.
    last_completed: Option<String>,
    tools: HashMap<String, ToolEntry>,
    partial: HashMap<String, Partial>,
    /// Answers of this turn already shown complete.
    completed_messages: HashSet<String>,
    /// Bytes held in `tools` and `partial`.
    retained: usize,
    /// The rate limit windows last reported, so an unchanged one (Codex
    /// repeats them after every model request) is not reported again.
    rate_limits: Vec<RateLimit>,
}

impl Translator {
    pub(super) fn with_preview(servers: impl IntoIterator<Item = String>) -> Self {
        Self {
            preview_servers: servers.into_iter().collect(),
            ..Self::default()
        }
    }
    /// A translator that has seen nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The thread the process works on.
    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    /// The turn in progress, when there is one.
    pub fn turn_id(&self) -> Option<&str> {
        self.turn.as_ref().map(|turn| turn.id.as_str())
    }

    /// Bytes the translation holds now (tool inputs, unfinished texts,
    /// streamed output); never more than [`MAX_RETAINED_BYTES`].
    pub fn retained_bytes(&self) -> usize {
        self.retained
    }

    /// Codex answered `thread/start`, `thread/resume` or `thread/fork` with
    /// this thread: it is the one this process works on from now on.
    pub fn thread_acknowledged(&mut self, thread_id: &str) {
        self.thread_id = Some(thread_id.to_owned());
    }

    /// Codex answered `turn/start` with this turn. It counts as in progress
    /// from now on, even before `turn/started`, so a process that dies in
    /// between still ends it; a turn that already ended stays ended.
    pub fn turn_acknowledged(&mut self, turn_id: &str) {
        if self.turn.is_none() && self.last_completed.as_deref() != Some(turn_id) {
            self.begin_turn(turn_id);
        }
    }

    /// Translates one notification.
    pub fn notification(&mut self, method: &str, params: Value) -> Vec<Output> {
        if let Some(thread) = params.get("threadId").and_then(Value::as_str)
            && self.thread_id.as_deref().is_some_and(|ours| ours != thread)
        {
            // Another thread of the same process; this session follows one.
            tracing::debug!(
                method = clip(method, MAX_WIRE_TYPE_BYTES),
                "notification of another thread"
            );
            return Vec::new();
        }
        match method {
            "thread/started" => self.thread_started(params),
            "turn/started" => self.turn_started(params),
            "turn/completed" => match parsed::<wire::TurnEnvelope>(method, params) {
                Some(completed) => self.turn_completed(completed),
                // The end of a turn that cannot be read still ends it.
                None => self.turn_lost(UNREADABLE_TURN_END),
            },
            "item/started" => self.item_started(params),
            "item/completed" => self.item_completed(params),
            "item/agentMessage/delta" => self.text_delta(params, false),
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                self.text_delta(params, true)
            }
            "item/commandExecution/outputDelta" => {
                self.output_delta(params);
                Vec::new()
            }
            "error" => match parsed::<wire::ErrorNotification>(method, params) {
                Some(error) if error.will_retry => vec![Output::Event(AgentEvent::Status {
                    status: "retrying".to_owned(),
                })],
                // The final error comes again in `turn/completed`.
                _ => Vec::new(),
            },
            "thread/compacted" => vec![Output::Event(AgentEvent::ContextCompacted)],
            "thread/tokenUsage/updated" => {
                self.token_usage(params);
                Vec::new()
            }
            "account/rateLimits/updated" => {
                let update =
                    super::limits::from_notification(&params, navak_core::limits::received_now());
                let mut out = self.rate_limits(params);
                if !update.is_empty() {
                    out.push(Output::Event(AgentEvent::LimitsUpdated(update)));
                }
                out
            }
            // Closing the request is the session's business: it knows which are open.
            "serverRequest/resolved" => Vec::new(),
            method if IGNORED.contains(&method) => Vec::new(),
            method => vec![unknown(method)],
        }
    }

    /// Decides what to do with a server request: show an approval request
    /// that can be shown whole and belongs to the turn in progress, or
    /// refuse.
    pub fn server_request(&mut self, id: RpcId, method: &str, params: Value) -> RequestAction {
        let request = match method {
            COMMAND_APPROVAL => self.command_request(id, params),
            FILE_CHANGE_APPROVAL => self.file_request(id, params),
            "mcpServer/elicitation/request" => self.preview_request(id, params),
            _ => return RequestAction::Refuse(refusal(method)),
        };
        match request {
            Some(request) => RequestAction::Ask(Box::new(request)),
            None => RequestAction::Refuse(super::approval::decline_request(method)),
        }
    }

    /// The feed events of one saved item of a thread (`thread/items/list`),
    /// the same a live turn gives for it when it completes: a message, or a
    /// tool call with its result. Items Navak does not show give nothing.
    pub fn saved_item(item: Value) -> Vec<AgentEvent> {
        Self::new()
            .item_completed(json!({ "item": item }))
            .into_iter()
            .filter_map(|output| match output {
                Output::Event(AgentEvent::ToolCallStarted { .. } | AgentEvent::Unknown { .. }) => {
                    None
                }
                Output::Event(event) => Some(event),
                _ => None,
            })
            .collect()
    }

    /// The process ended. A turn still in progress ends `failed`, so nobody
    /// waits for it.
    pub fn process_ended(&mut self) -> Vec<Output> {
        self.turn_lost(PROCESS_EXITED)
    }

    /// The turn in progress ended without a readable `turn/completed`: it
    /// ends `failed` with `reason`, keeping what was shown of it.
    pub fn turn_lost(&mut self, reason: &str) -> Vec<Output> {
        let Some(turn) = self.turn.take() else {
            return Vec::new();
        };
        let mut out = self.flush_partial();
        self.release_tools();
        self.last_completed = Some(turn.id.clone());
        out.push(Output::Event(AgentEvent::TurnCompleted(TurnSummary {
            outcome: TurnOutcome::Failed,
            result: turn.last_text,
            terminal_reason: Some(reason.to_owned()),
            duration_ms: 0,
            total_cost_usd: None,
            session_id: self.thread_id.clone(),
            turn_id: Some(turn.id.clone()),
            usage: None,
            duration_api_ms: None,
            num_turns: None,
            id: Some(turn.id),
        })));
        out
    }

    fn in_scope(&self, thread_id: &str, turn_id: &str) -> bool {
        self.thread_id.as_deref() == Some(thread_id) && self.turn_id() == Some(turn_id)
    }

    fn preview_request(&self, id: RpcId, params: Value) -> Option<ApprovalRequest> {
        let server = params["serverName"].as_str()?;
        if !self.preview_servers.iter().any(|s| s == server) {
            return None;
        }
        if !params.as_object()?.keys().all(|k| {
            matches!(
                k.as_str(),
                "threadId"
                    | "turnId"
                    | "serverName"
                    | "environmentId"
                    | "mode"
                    | "_meta"
                    | "message"
                    | "requestedSchema"
            )
        }) {
            return None;
        }
        let thread = params["threadId"].as_str()?;
        let turn = params["turnId"].as_str()?;
        let meta = &params["_meta"];
        if !self.in_scope(thread, turn)
            || !params["environmentId"].is_null()
            || params["mode"] != "form"
            || params["requestedSchema"] != serde_json::json!({"type":"object","properties":{}})
            || meta["codex_approval_kind"] != "mcp_tool_call"
        {
            return None;
        }
        if !meta.as_object()?.keys().all(|k| {
            matches!(
                k.as_str(),
                "codex_approval_kind"
                    | "persist"
                    | "tool_name"
                    | "tool_params"
                    | "tool_params_display"
                    | "tool_description"
            )
        }) {
            return None;
        }
        let args = &meta["tool_params"];
        let kind = preview_kind(&meta["tool_name"], args)?;
        let description = match kind {
            ApprovalKind::BrowserTabs => navak_core::mcp::BROWSER_TABS_DESCRIPTION,
            ApprovalKind::BrowserOpen => navak_core::mcp::BROWSER_OPEN_DESCRIPTION,
            ApprovalKind::PreviewLayout => navak_core::mcp::BROWSER_LAYOUT_DESCRIPTION,
            ApprovalKind::PreviewViewport => navak_core::mcp::BROWSER_VIEWPORT_DESCRIPTION,
            ApprovalKind::PreviewPicked => navak_core::mcp::BROWSER_PICKED_DESCRIPTION,
            ApprovalKind::PreviewDevserver => navak_core::mcp::DEVSERVER_DESCRIPTION,
            _ => return None,
        };
        if meta
            .get("tool_description")
            .is_some_and(|value| value.as_str() != Some(description))
        {
            return None;
        }
        // Native tab ownership and server lifecycle are exclusive to the registered browser endpoint.
        if (kind.is_native_tab() || kind == ApprovalKind::PreviewDevserver)
            && server != "navak_browser"
        {
            return None;
        }
        let display = match kind {
            ApprovalKind::BrowserTabs
            | ApprovalKind::PreviewLayout
            | ApprovalKind::PreviewPicked => serde_json::json!([]),
            ApprovalKind::BrowserOpen | ApprovalKind::PreviewDevserver => {
                let fields = args.as_object()?;
                let rows = meta["tool_params_display"].as_array()?;
                if rows.len()!=fields.len() || !fields.iter().all(|(name,value)| {
                    let text=value.as_str().map_or_else(||value.to_string(),str::to_owned);
                    rows.iter().any(|row| row == &serde_json::json!({"name":name,"display_name":name,"value":text})
                        || row == &serde_json::json!({"name":name,"display_name":name,"value":value}))
                }) {return None;}
                meta["tool_params_display"].clone()
            }
            ApprovalKind::PreviewViewport => {
                serde_json::json!([{"name":"preset","value":args["preset"],"display_name":"preset"}])
            }
            _ => return None,
        };
        if meta["tool_params_display"] != display {
            return None;
        }
        // Elicitations carry no item id. Only a unique, independently observed
        // live call under this grant, thread and turn can back the owner card.
        let mut matching = self.tools.iter().filter(|(_, entry)| {
            entry
                .preview
                .as_ref()
                .is_some_and(|(origin, operation)| origin == server && *operation == kind)
                && entry.turn_id.as_deref() == Some(turn)
                && entry.input.as_ref() == Some(args)
        });
        let (item, _) = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        Some(ApprovalRequest {
            id,
            kind,
            thread_id: thread.into(),
            turn_id: turn.into(),
            item_id: item.clone(),
            command_kind: None,
            approval_id: None,
            input: args.clone(),
            reason: None,
            grant_root: None,
            suggestions: Vec::new(),
            available: None,
            serial: 0,
        })
    }

    fn command_request(&self, id: RpcId, params: Value) -> Option<ApprovalRequest> {
        let fields = params.as_object()?.clone();
        let asked = parsed::<wire::CommandApproval>(COMMAND_APPROVAL, params)?;
        if !self.in_scope(&asked.thread_id, &asked.turn_id) {
            tracing::info!("declining a command request outside the turn in progress");
            return None;
        }
        // Input to a terminal or a command an organization requires a human
        // for: not something Navak can show as a command.
        if !matches!(asked.kind.as_deref(), None | Some("command")) {
            return None;
        }
        let command = asked
            .command
            .as_deref()
            .filter(|text| !text.trim().is_empty())?;
        let cwd = asked
            .cwd
            .as_deref()
            .filter(|text| !text.trim().is_empty())?;
        let mut input = Map::new();
        input.insert("command".to_owned(), json!(command));
        input.insert("cwd".to_owned(), json!(cwd));
        input.insert(
            "commandActions".to_owned(),
            asked.command_actions.clone().unwrap_or(Value::Null),
        );
        for key in [
            "networkApprovalContext",
            "additionalPermissions",
            "proposedNetworkPolicyAmendments",
        ] {
            if let Some(value) = fields.get(key).filter(|value| !value.is_null()) {
                input.insert(key.to_owned(), value.clone());
            }
        }
        if let Some(environment) = fields
            .get("environmentId")
            .filter(|value| !value.is_null() && value.as_str() != Some("local"))
        {
            input.insert("environmentId".to_owned(), environment.clone());
        }
        let other: Map<String, Value> = fields
            .into_iter()
            .filter(|(key, value)| !value.is_null() && !COMMAND_FIELDS.contains(&key.as_str()))
            .collect();
        if !other.is_empty() {
            input.insert("other".to_owned(), Value::Object(other));
        }
        let input = Value::Object(input);
        if input.to_string().len() > MAX_REQUEST_FULL_INPUT_BYTES {
            return None;
        }
        Some(ApprovalRequest {
            suggestions: command_suggestions(
                asked.available_decisions.as_deref(),
                asked.proposed_execpolicy_amendment.as_deref(),
                asked.proposed_network_policy_amendments.as_deref(),
            ),
            id,
            kind: ApprovalKind::Command,
            thread_id: asked.thread_id,
            turn_id: asked.turn_id,
            item_id: asked.item_id,
            command_kind: asked.kind,
            approval_id: asked.approval_id,
            input,
            reason: asked.reason,
            grant_root: None,
            available: asked.available_decisions,
            serial: 0,
        })
    }

    fn file_request(&self, id: RpcId, params: Value) -> Option<ApprovalRequest> {
        let asked = parsed::<wire::FileChangeApproval>(FILE_CHANGE_APPROVAL, params)?;
        if !self.in_scope(&asked.thread_id, &asked.turn_id) {
            tracing::info!("declining a file change request outside the turn in progress");
            return None;
        }
        // The request names only the item: the changes are those of the
        // `fileChange` item started in the same turn, held whole.
        let entry = self.tools.get(&asked.item_id)?;
        if entry.kind != "fileChange" || entry.turn_id.as_deref() != Some(asked.turn_id.as_str()) {
            return None;
        }
        let input = entry.input.clone()?;
        let has_changes = input
            .get("changes")
            .and_then(Value::as_array)
            .is_some_and(|changes| !changes.is_empty());
        if !has_changes {
            return None;
        }
        Some(ApprovalRequest {
            id,
            kind: ApprovalKind::FileChange,
            thread_id: asked.thread_id,
            turn_id: asked.turn_id,
            item_id: asked.item_id,
            command_kind: None,
            approval_id: None,
            input,
            reason: asked.reason,
            grant_root: asked.grant_root,
            suggestions: Vec::new(),
            available: None,
            serial: 0,
        })
    }

    fn thread_started(&mut self, params: Value) -> Vec<Output> {
        let Some(started) = parsed::<wire::ThreadStarted>("thread/started", params) else {
            return Vec::new();
        };
        let thread = started.thread;
        if self
            .thread_id
            .as_deref()
            .is_some_and(|ours| ours != thread.id.as_str())
        {
            // The process may run other threads (a subagent, another
            // client); this session stays with the one it started or resumed.
            tracing::debug!("another thread started in the session's process");
            return Vec::new();
        }
        self.thread_id = Some(thread.id.clone());
        vec![Output::Event(AgentEvent::SessionStarted(Box::new(
            SessionInfo {
                session_id: thread.id,
                model: thread.model.unwrap_or_default(),
                // Codex reports its sandbox and approval policy in the answer
                // to `thread/start`, not here.
                permission_mode: String::new(),
                cwd: thread.cwd.unwrap_or_default(),
                cli_version: thread.cli_version.unwrap_or_default(),
                ..SessionInfo::default()
            },
        )))]
    }

    fn begin_turn(&mut self, turn_id: &str) {
        self.release_partial();
        self.release_tools();
        self.completed_messages.clear();
        self.turn = Some(TurnState {
            id: turn_id.to_owned(),
            last_text: None,
            tokens: None,
        });
    }

    fn turn_started(&mut self, params: Value) -> Vec<Output> {
        let Some(started) = parsed::<wire::TurnEnvelope>("turn/started", params) else {
            return Vec::new();
        };
        let turn_id = started.turn.id;
        if self.last_completed.as_deref() == Some(turn_id.as_str()) {
            // Late news of a turn that already ended.
            return Vec::new();
        }
        if self.turn_id() != Some(turn_id.as_str()) {
            self.begin_turn(&turn_id);
        }
        vec![Output::TurnStarted {
            thread_id: started.thread_id,
            turn_id,
        }]
    }

    fn turn_completed(&mut self, completed: wire::TurnEnvelope) -> Vec<Output> {
        let turn = completed.turn;
        if self.last_completed.as_deref() == Some(turn.id.as_str()) {
            // Reported already.
            return Vec::new();
        }
        let current = self.turn_id().map(|current| current == turn.id);
        if current == Some(false) {
            // The end of some other turn while this one runs: a session runs
            // one turn at a time, and reporting it would end the running one
            // for whoever counts turns. Dropped.
            tracing::debug!("the end of a turn that is not the current one");
            return Vec::new();
        }
        let (mut last_text, usage) = self.turn.take().map_or((None, None), |state| {
            (state.last_text, turn_usage(state.tokens))
        });
        let mut out = Vec::new();
        // The final answer travels with the turn's end too; show it when its
        // own `item/completed` was missed.
        for item in &turn.items {
            if item_type(item) != "agentMessage" {
                continue;
            }
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            if self.completed_messages.contains(id) {
                continue;
            }
            if let Some(partial) = self.partial.remove(id) {
                self.retained -= partial.text.len();
            }
            let text = string_field(item, "text");
            last_text = Some(text.clone());
            out.push(Output::Event(AgentEvent::AssistantMessage {
                blocks: vec![ContentBlock::Text { text }],
                parent_tool_use_id: None,
                id: Some(id.to_owned()),
                usage: None,
            }));
        }
        out.extend(self.flush_partial());
        self.release_tools();
        self.completed_messages.clear();
        self.last_completed = Some(turn.id.clone());
        let mut end = summary(turn, last_text, completed.thread_id);
        if let Output::Event(AgentEvent::TurnCompleted(summary)) = &mut end {
            summary.usage = usage;
            // Before the turn's end, so whoever starts the next turn on it
            // already knows the limit is used up.
            if let Some(update) = summary.terminal_reason.as_deref().and_then(|label| {
                super::limits::from_turn_error(label, navak_core::limits::received_now())
            }) {
                out.push(Output::Event(AgentEvent::LimitsUpdated(update)));
            }
        }
        out.push(end);
        out
    }

    /// Keeps the thread's token counts for the turn in progress.
    fn token_usage(&mut self, params: Value) {
        let Some(updated) = parsed::<wire::TokenUsageUpdated>("thread/tokenUsage/updated", params)
        else {
            return;
        };
        let Some(turn) = &mut self.turn else {
            return;
        };
        if updated
            .turn_id
            .as_deref()
            .is_some_and(|id| id != turn.id.as_str())
        {
            return;
        }
        let usage = updated.token_usage;
        turn.tokens = Some(match turn.tokens {
            Some((base, _)) => (base, usage.total),
            // Before the turn's first request the thread had its total less
            // that request.
            None => (minus(usage.total, usage.last), usage.total),
        });
    }

    /// The windows of `account/rateLimits/updated` that changed.
    fn rate_limits(&mut self, params: Value) -> Vec<Output> {
        let Some(updated) = parsed::<wire::RateLimitsUpdated>("account/rateLimits/updated", params)
        else {
            return Vec::new();
        };
        let snapshot = updated.rate_limits;
        let status = if snapshot
            .rate_limit_reached_type
            .as_ref()
            .is_some_and(|reached| !reached.is_null())
        {
            "rejected"
        } else {
            "allowed"
        };
        let mut out = Vec::new();
        for window in [snapshot.primary, snapshot.secondary].into_iter().flatten() {
            let limit = RateLimit {
                window: window_name(snapshot.limit_id.as_deref(), window.window_duration_mins),
                status: status.to_owned(),
                utilization: Some((window.used_percent / 100.0).clamp(0.0, 1.0)),
                resets_at: window.resets_at,
            };
            if self.rate_limits.contains(&limit) {
                continue;
            }
            self.rate_limits
                .retain(|known| known.window != limit.window);
            if self.rate_limits.len() < MAX_RATE_LIMIT_WINDOWS {
                self.rate_limits.push(limit.clone());
            }
            out.push(Output::Event(AgentEvent::RateLimit(limit)));
        }
        out
    }

    /// Answers and reasoning that were cut off (steered, interrupted,
    /// process gone) as far as they got, so the feed keeps what the user
    /// saw; a text cut at the budget ends with [`CUT_MARK`].
    fn flush_partial(&mut self) -> Vec<Output> {
        let mut pending: Vec<(String, Partial)> = self.partial.drain().collect();
        self.retained -= pending
            .iter()
            .map(|(_, partial)| partial.text.len())
            .sum::<usize>();
        pending.sort_by(|a, b| a.0.cmp(&b.0));
        pending
            .into_iter()
            .filter(|(_, partial)| !partial.text.is_empty() || partial.cut)
            .map(|(id, partial)| {
                let mut text = partial.text;
                if partial.cut {
                    text.push_str(CUT_MARK);
                }
                let block = if partial.thinking {
                    ContentBlock::Thinking { text }
                } else {
                    ContentBlock::Text { text }
                };
                Output::Event(AgentEvent::AssistantMessage {
                    blocks: vec![block],
                    parent_tool_use_id: None,
                    id: Some(id),
                    usage: None,
                })
            })
            .collect()
    }

    fn release_partial(&mut self) {
        self.retained -= self
            .partial
            .drain()
            .map(|(_, partial)| partial.text.len())
            .sum::<usize>();
    }

    fn release_tools(&mut self) {
        self.retained -= self
            .tools
            .drain()
            .map(|(_, entry)| entry.input_bytes + entry.output.len())
            .sum::<usize>();
    }

    fn tracked(&self) -> usize {
        self.tools.len() + self.partial.len()
    }

    fn text_delta(&mut self, params: Value, thinking: bool) -> Vec<Output> {
        let Some(delta) = parsed::<wire::Delta>("item/agentMessage/delta", params) else {
            return Vec::new();
        };
        let room_for_new = self.tracked() < MAX_TRACKED_ITEMS;
        if self.partial.contains_key(&delta.item_id) || room_for_new {
            let partial = self
                .partial
                .entry(delta.item_id)
                .or_insert_with(|| Partial {
                    thinking,
                    ..Partial::default()
                });
            push_bounded(
                &mut partial.text,
                &mut partial.cut,
                &delta.delta,
                MAX_PARTIAL_TEXT_BYTES,
                &mut self.retained,
            );
        }
        let event = if thinking {
            AgentEvent::ThinkingDelta {
                text: delta.delta,
                parent_tool_use_id: None,
            }
        } else {
            AgentEvent::TextDelta {
                text: delta.delta,
                parent_tool_use_id: None,
            }
        };
        vec![Output::Event(event)]
    }

    fn output_delta(&mut self, params: Value) {
        let Some(delta) = parsed::<wire::Delta>("item/commandExecution/outputDelta", params) else {
            return;
        };
        if let Some(entry) = self.tools.get_mut(&delta.item_id) {
            push_bounded(
                &mut entry.output,
                &mut entry.output_cut,
                &delta.delta,
                MAX_TOOL_OUTPUT_BYTES,
                &mut self.retained,
            );
        }
    }

    fn item_started(&mut self, params: Value) -> Vec<Output> {
        let current_item = params["threadId"]
            .as_str()
            .zip(params["turnId"].as_str())
            .is_some_and(|(thread, turn)| self.in_scope(thread, turn))
            && params["item"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty());
        let Some(envelope) = parsed::<wire::ItemEnvelope>("item/started", params) else {
            return Vec::new();
        };
        let item = envelope.item;
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_owned) else {
            return Vec::new();
        };
        let kind = item_type(&item).to_owned();
        match tool_call(&kind, &item) {
            Some((name, input)) => {
                let bytes = input.to_string().len();
                let events = tool_call_events(&id, name, &input, bytes, &kind, &item);
                if let Some(previous) = self.tools.get_mut(&id) {
                    // A repeated id cannot attest which arguments a later form describes.
                    previous.preview = None;
                } else if self.tracked() < MAX_TRACKED_ITEMS {
                    // Held only whole and within the budget; a file change
                    // whose input is not held cannot be approved.
                    let keep = bytes <= MAX_REQUEST_FULL_INPUT_BYTES
                        && self.retained + bytes <= MAX_RETAINED_BYTES;
                    if keep {
                        self.retained += bytes;
                    }
                    self.tools.insert(
                        id,
                        ToolEntry {
                            preview: item["server"]
                                .as_str()
                                .filter(|server| {
                                    kind == "mcpToolCall"
                                        && self
                                            .preview_servers
                                            .iter()
                                            .any(|trusted| trusted.as_str() == *server)
                                })
                                .and_then(|server| {
                                    let operation = preview_kind(&item["tool"], &input)?;
                                    if operation.is_native_tab()
                                        && (server != "navak_browser" || !current_item)
                                    {
                                        return None;
                                    }
                                    Some((server.to_owned(), operation))
                                }),
                            kind,
                            turn_id: envelope.turn_id,
                            input: keep.then_some(input),
                            input_bytes: if keep { bytes } else { 0 },
                            output: String::new(),
                            output_cut: false,
                        },
                    );
                }
                events
            }
            None => Vec::new(),
        }
    }

    fn item_completed(&mut self, params: Value) -> Vec<Output> {
        let Some(envelope) = parsed::<wire::ItemEnvelope>("item/completed", params) else {
            return Vec::new();
        };
        let item = envelope.item;
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_owned) else {
            return Vec::new();
        };
        let kind = item_type(&item);
        match kind {
            "userMessage" => {
                let text = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|parts| {
                        parts
                            .iter()
                            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                            .filter_map(|part| part.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let (text, truncated) = preview(text);
                vec![Output::Event(AgentEvent::UserMessage {
                    id: Some(id),
                    text,
                    truncated,
                    images: Vec::new(),
                })]
            }
            "agentMessage" => {
                if let Some(partial) = self.partial.remove(&id) {
                    self.retained -= partial.text.len();
                }
                if self.completed_messages.len() < MAX_TRACKED_ITEMS {
                    self.completed_messages.insert(id.clone());
                }
                let text = string_field(&item, "text");
                if let Some(turn) = &mut self.turn {
                    turn.last_text = Some(text.clone());
                }
                vec![Output::Event(AgentEvent::AssistantMessage {
                    blocks: vec![ContentBlock::Text { text }],
                    parent_tool_use_id: None,
                    id: Some(id),
                    usage: None,
                })]
            }
            "reasoning" => {
                if let Some(partial) = self.partial.remove(&id) {
                    self.retained -= partial.text.len();
                }
                let joined = |field: &str| {
                    item.get(field)
                        .and_then(Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default()
                };
                let summary = joined("summary");
                let text = if summary.is_empty() {
                    joined("content")
                } else {
                    summary
                };
                if text.is_empty() {
                    return Vec::new();
                }
                vec![Output::Event(AgentEvent::AssistantMessage {
                    blocks: vec![ContentBlock::Thinking { text }],
                    parent_tool_use_id: None,
                    id: Some(id),
                    usage: None,
                })]
            }
            kind => match tool_call(kind, &item) {
                Some((name, input)) => {
                    let mut out = Vec::new();
                    let entry = self.tools.remove(&id);
                    if let Some(entry) = &entry {
                        self.retained -= entry.input_bytes + entry.output.len();
                    } else {
                        // Completed without a start we saw (history, a resumed turn).
                        let bytes = input.to_string().len();
                        out = tool_call_events(&id, name, &input, bytes, kind, &item);
                    }
                    let (mut content, is_error) = tool_result(kind, &item);
                    if content.is_empty()
                        && let Some(entry) = entry
                    {
                        // Output Codex only streamed.
                        content = entry.output;
                        if entry.output_cut {
                            content.push_str(CUT_MARK);
                        }
                    }
                    let (content, truncated) = preview(content);
                    out.push(Output::Event(AgentEvent::ToolResult {
                        tool_use_id: id,
                        content,
                        is_error,
                        parent_tool_use_id: None,
                        id: None,
                        truncated,
                        images: Vec::new(),
                        tasks: None,
                        tool_kind: Some(tool_kind(kind)),
                    }));
                    out
                }
                None => vec![unknown(&format!("item/{kind}"))],
            },
        }
    }
}

/// Appends `text` to `target` within its own `cap` and the shared budget;
/// what does not fit is cut on a character boundary, `cut` is set, and
/// nothing is appended after that, so a kept text never has a hole.
fn push_bounded(target: &mut String, cut: &mut bool, text: &str, cap: usize, retained: &mut usize) {
    if *cut {
        return;
    }
    let room = cap
        .saturating_sub(target.len())
        .min(MAX_RETAINED_BYTES.saturating_sub(*retained));
    if text.len() <= room {
        target.push_str(text);
        *retained += text.len();
        return;
    }
    let mut end = room;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    target.push_str(&text[..end]);
    *retained += end;
    *cut = true;
}

/// The events of a tool call: its start and the call with its input, the
/// input summarized when larger than [`MAX_EVENT_INPUT_BYTES`].
fn tool_call_events(
    id: &str,
    name: String,
    input: &Value,
    bytes: usize,
    item_kind: &str,
    item: &Value,
) -> Vec<Output> {
    let tool_kind = Some(tool_kind(item_kind));
    let canonical = canonical(item_kind, item);
    vec![
        Output::Event(AgentEvent::ToolCallStarted {
            id: id.to_owned(),
            name: name.clone(),
            parent_tool_use_id: None,
            tool_kind,
            canonical: canonical.clone(),
        }),
        Output::Event(AgentEvent::AssistantMessage {
            blocks: vec![ContentBlock::ToolUse {
                id: id.to_owned(),
                name,
                input: event_input(input, bytes),
                tool_kind,
                canonical,
            }],
            parent_tool_use_id: None,
            id: Some(id.to_owned()),
            usage: None,
        }),
    ]
}

/// A tool input for an event: as it is when small, otherwise its file list
/// with the size of each diff, or only its size.
fn event_input(input: &Value, bytes: usize) -> Value {
    if bytes <= MAX_EVENT_INPUT_BYTES {
        return input.clone();
    }
    if let Some(changes) = input.get("changes").and_then(Value::as_array) {
        let slim: Vec<Value> = changes
            .iter()
            .map(|change| {
                json!({
                    "path": change.get("path"),
                    "kind": change.get("kind"),
                    "diffBytes": change.get("diff").and_then(Value::as_str).map_or(0, str::len),
                })
            })
            .collect();
        let summary = json!({ "changes": slim, "omittedBytes": bytes });
        if summary.to_string().len() <= MAX_EVENT_INPUT_BYTES {
            return summary;
        }
    }
    json!({ "omittedBytes": bytes })
}

/// Rate limit windows remembered at most.
const MAX_RATE_LIMIT_WINDOWS: usize = 16;

/// `total` less `last`, never below zero.
fn minus(total: wire::TokenBreakdown, last: wire::TokenBreakdown) -> wire::TokenBreakdown {
    wire::TokenBreakdown {
        input_tokens: total.input_tokens.saturating_sub(last.input_tokens),
        cached_input_tokens: total
            .cached_input_tokens
            .saturating_sub(last.cached_input_tokens),
        cache_write_input_tokens: total
            .cache_write_input_tokens
            .saturating_sub(last.cache_write_input_tokens),
        output_tokens: total.output_tokens.saturating_sub(last.output_tokens),
    }
}

/// The tokens of a turn from the thread's counts before and after it.
/// Codex counts cached input inside `inputTokens`; Navak counts it apart.
fn turn_usage(tokens: Option<(wire::TokenBreakdown, wire::TokenBreakdown)>) -> Option<TokenUsage> {
    let (base, latest) = tokens?;
    let turn = minus(latest, base);
    Some(TokenUsage {
        input_tokens: turn
            .input_tokens
            .saturating_sub(turn.cached_input_tokens)
            .saturating_sub(turn.cache_write_input_tokens),
        output_tokens: turn.output_tokens,
        cache_read_input_tokens: turn.cached_input_tokens,
        cache_creation_input_tokens: turn.cache_write_input_tokens,
    })
}

/// The name of a rate limit window, in the words Claude Code uses for the
/// same windows where they match (`five_hour`, `seven_day`); a bucket other
/// than Codex's main one is named in front.
fn window_name(limit_id: Option<&str>, minutes: Option<u64>) -> String {
    let window = match minutes {
        Some(300) => "five_hour".to_owned(),
        Some(10_080) => "seven_day".to_owned(),
        Some(minutes) => format!("{minutes}_minutes"),
        None => "window".to_owned(),
    };
    match limit_id {
        None | Some("codex") => window,
        Some(bucket) => format!("{}:{window}", clip(bucket, MAX_WIRE_TYPE_BYTES)),
    }
}

/// The [`TurnSummary`] of a `turn/completed`.
fn summary(turn: wire::Turn, last_text: Option<String>, thread_id: String) -> Output {
    let outcome = match turn.status.as_str() {
        "completed" => TurnOutcome::Completed,
        "interrupted" => TurnOutcome::Interrupted,
        _ => TurnOutcome::Failed,
    };
    let error_label = turn
        .error
        .as_ref()
        .and_then(|error| error.codex_error_info.as_ref())
        .and_then(|info| match info {
            Value::String(label) => Some(label.clone()),
            Value::Object(map) => map.keys().next().cloned(),
            _ => None,
        });
    let result = last_text.or_else(|| turn.error.as_ref().map(|error| error.message.clone()));
    Output::Event(AgentEvent::TurnCompleted(TurnSummary {
        outcome,
        result,
        terminal_reason: Some(error_label.unwrap_or(turn.status)),
        duration_ms: turn.duration_ms.unwrap_or(0),
        total_cost_usd: None,
        session_id: Some(thread_id).filter(|id| !id.is_empty()),
        turn_id: Some(turn.id.clone()),
        usage: None,
        duration_api_ms: None,
        num_turns: None,
        id: Some(turn.id),
    }))
}

fn item_type(item: &Value) -> &str {
    item.get("type").and_then(Value::as_str).unwrap_or("")
}

fn string_field(item: &Value, field: &str) -> String {
    item.get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The [`ToolKind`] of a Codex item type that Navak shows as a tool.
fn tool_kind(item_kind: &str) -> ToolKind {
    match item_kind {
        "commandExecution" => ToolKind::Shell,
        "fileChange" => ToolKind::Edit,
        "mcpToolCall" => ToolKind::Mcp,
        _ => ToolKind::Other,
    }
}

/// The shared form of a tool item's arguments; `None` when none is shown.
fn canonical(item_kind: &str, item: &Value) -> Option<Box<ToolInput>> {
    let text = |field: &str| {
        item.get(field)
            .and_then(Value::as_str)
            .and_then(ToolInput::text)
    };
    let mut out = ToolInput::default();
    match item_kind {
        "commandExecution" => out.command = text("command"),
        "fileChange" => {
            let changes = item.get("changes").and_then(Value::as_array);
            out.file_path = changes
                .and_then(|changes| changes.first())
                .and_then(|change| change.get("path"))
                .and_then(Value::as_str)
                .and_then(ToolInput::text);
            out.files = changes
                .map(Vec::len)
                .filter(|&count| count > 1)
                .map(|count| u32::try_from(count).unwrap_or(u32::MAX));
        }
        "mcpToolCall" => {
            out.server = text("server");
            out.tool = text("tool");
        }
        _ => {}
    }
    out.boxed()
}

fn preview_kind(name: &Value, args: &Value) -> Option<ApprovalKind> {
    let fields = args.as_object()?;
    match name.as_str()? {
        "browser_tabs" if fields.is_empty() => Some(ApprovalKind::BrowserTabs),
        "browser_open"
            if fields.len() == 2
                && ["port", "grant"].iter().all(|k| {
                    fields
                        .get(*k)
                        .and_then(Value::as_str)
                        .is_some_and(navak_core::mcp::is_native_browser_id)
                }) =>
        {
            Some(ApprovalKind::BrowserOpen)
        }
        "browser_layout" if fields.is_empty() => Some(ApprovalKind::PreviewLayout),
        "devserver"
            if serde_json::from_value::<navak_core::preview::DevserverRequest>(args.clone())
                .is_ok_and(|r| r.valid()) =>
        {
            Some(ApprovalKind::PreviewDevserver)
        }
        "browser_picked" if fields.is_empty() => Some(ApprovalKind::PreviewPicked),
        "browser_viewport"
            if fields.len() == 1
                && matches!(
                    args["preset"].as_str(),
                    Some("phone" | "tablet" | "responsive")
                ) =>
        {
            Some(ApprovalKind::PreviewViewport)
        }
        _ => None,
    }
}

/// The name and input of a tool item, for the item types Navak shows as tools.
fn tool_call(kind: &str, item: &Value) -> Option<(String, Value)> {
    match kind {
        "commandExecution" => Some((
            kind.to_owned(),
            serde_json::json!({
                "command": item.get("command"),
                "cwd": item.get("cwd"),
                "commandActions": item.get("commandActions"),
            }),
        )),
        "fileChange" => Some((
            kind.to_owned(),
            serde_json::json!({ "changes": item.get("changes") }),
        )),
        "mcpToolCall" => {
            let server = string_field(item, "server");
            let tool = string_field(item, "tool");
            Some((
                format!("mcp__{server}__{tool}"),
                item.get("arguments").cloned().unwrap_or(Value::Null),
            ))
        }
        _ => None,
    }
}

/// The text and failure flag of a finished tool item.
fn tool_result(kind: &str, item: &Value) -> (String, bool) {
    let status = string_field(item, "status");
    let failed = status != "completed";
    match kind {
        "commandExecution" => {
            let output = string_field(item, "aggregatedOutput");
            let exit_code = item.get("exitCode").and_then(Value::as_i64);
            let content = if output.is_empty() && failed {
                status
            } else {
                output
            };
            (content, failed || exit_code.is_some_and(|code| code != 0))
        }
        "fileChange" => {
            let changes = item
                .get("changes")
                .and_then(Value::as_array)
                .map(|changes| {
                    changes
                        .iter()
                        .map(|change| {
                            let kind = change
                                .pointer("/kind/type")
                                .or_else(|| change.get("kind"))
                                .and_then(Value::as_str)
                                .unwrap_or("change");
                            format!("{kind} {}", string_field(change, "path"))
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let content = if failed {
                format!("{status}\n{changes}")
            } else {
                changes
            };
            (content.trim_end().to_owned(), failed)
        }
        _ => {
            let error = item
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let text = item
                .pointer("/result/content")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            match error {
                Some(error) => (error, true),
                None => (text, failed),
            }
        }
    }
}

fn unknown(method: &str) -> Output {
    let wire_type = clip(method, MAX_WIRE_TYPE_BYTES);
    tracing::debug!(wire_type, "unknown codex message");
    Output::Event(AgentEvent::Unknown { wire_type })
}

/// `params` as `T`, or `None` with a note naming only the method: the values
/// are the agent's text.
fn parsed<T: DeserializeOwned>(method: &str, params: Value) -> Option<T> {
    match serde_json::from_value(params) {
        Ok(value) => Some(value),
        Err(err) => {
            tracing::warn!(
                method = clip(method, MAX_WIRE_TYPE_BYTES),
                line = err.line(),
                column = err.column(),
                "malformed codex message"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn started_thread() -> Translator {
        let mut translator = Translator::new();
        translator.notification(
            "thread/started",
            json!({"thread": {"id": "t1", "model": "m", "cwd": "C:\\w", "cliVersion": "0.173.0"}}),
        );
        translator
    }

    fn turn_started(translator: &mut Translator, turn: &str) {
        translator.notification(
            "turn/started",
            json!({"threadId": "t1", "turn": {"id": turn, "status": "inProgress"}}),
        );
    }

    #[test]
    fn an_unknown_method_should_be_kept_as_unknown_and_a_known_quiet_one_dropped() {
        let mut translator = started_thread();
        assert_eq!(
            translator.notification("brand/new", json!({"x": 1})),
            [Output::Event(AgentEvent::Unknown {
                wire_type: "brand/new".into()
            })]
        );
        assert!(
            translator
                .notification("thread/tokenUsage/updated", json!({"threadId": "t1"}))
                .is_empty()
        );
        let long = "x".repeat(500);
        let out = translator.notification(&long, Value::Null);
        let [Output::Event(AgentEvent::Unknown { wire_type })] = out.as_slice() else {
            panic!("not unknown");
        };
        assert_eq!(wire_type.len(), MAX_WIRE_TYPE_BYTES);
    }

    #[test]
    fn a_malformed_known_message_should_yield_nothing() {
        let mut translator = started_thread();
        assert!(
            translator
                .notification("item/agentMessage/delta", json!({"threadId": "t1"}))
                .is_empty()
        );
        assert!(
            translator
                .notification("turn/completed", json!(5))
                .is_empty()
        );
    }

    #[test]
    fn notifications_of_another_thread_should_be_ignored() {
        let mut translator = started_thread();
        let delta = json!({"threadId": "t2", "turnId": "u", "itemId": "i", "delta": "x"});
        assert!(
            translator
                .notification("item/agentMessage/delta", delta)
                .is_empty()
        );
    }

    #[test]
    fn a_turn_cut_by_the_end_of_the_process_should_end_failed_with_its_partial_answer() {
        let mut translator = started_thread();
        assert!(
            translator.process_ended().is_empty(),
            "no turn, nothing to end"
        );
        turn_started(&mut translator, "u1");
        translator.notification(
            "item/agentMessage/delta",
            json!({"threadId": "t1", "turnId": "u1", "itemId": "msg", "delta": "hal"}),
        );
        let out = translator.process_ended();
        assert_eq!(out.len(), 2);
        assert!(matches!(
            &out[0],
            Output::Event(AgentEvent::AssistantMessage { blocks, .. })
                if blocks == &[ContentBlock::Text { text: "hal".into() }]
        ));
        let Output::Event(AgentEvent::TurnCompleted(summary)) = &out[1] else {
            panic!("no turn end");
        };
        assert_eq!(summary.outcome, TurnOutcome::Failed);
        assert_eq!(summary.terminal_reason.as_deref(), Some(PROCESS_EXITED));
        assert_eq!(summary.id.as_deref(), Some("u1"));
        assert_eq!(translator.turn_id(), None);
        assert!(translator.process_ended().is_empty(), "ended once");
    }

    #[test]
    fn an_unfinished_answer_should_be_kept_only_up_to_its_bound() {
        let mut translator = started_thread();
        turn_started(&mut translator, "u1");
        let chunk = "y".repeat(100_000);
        for _ in 0..5 {
            translator.notification(
                "item/agentMessage/delta",
                json!({"threadId": "t1", "turnId": "u1", "itemId": "msg", "delta": chunk}),
            );
        }
        let out = translator.process_ended();
        let Output::Event(AgentEvent::AssistantMessage { blocks, .. }) = &out[0] else {
            panic!("no partial answer");
        };
        let [ContentBlock::Text { text }] = blocks.as_slice() else {
            panic!("not text");
        };
        assert!(text.len() <= MAX_PARTIAL_TEXT_BYTES + CUT_MARK.len());
        assert!(text.ends_with(CUT_MARK));
    }

    #[test]
    fn a_tool_completed_without_a_start_should_still_show_its_call_first() {
        let mut translator = started_thread();
        turn_started(&mut translator, "u1");
        let out = translator.notification(
            "item/completed",
            json!({"threadId": "t1", "turnId": "u1", "item": {
                "type": "mcpToolCall", "id": "call-1", "server": "docs", "tool": "search",
                "arguments": {"q": "x"}, "status": "completed",
                "result": {"content": [{"type": "text", "text": "found"}]}
            }}),
        );
        assert!(
            matches!(&out[0], Output::Event(AgentEvent::ToolCallStarted { name, .. }) if name == "mcp__docs__search")
        );
        assert!(matches!(
            out.last(),
            Some(Output::Event(AgentEvent::ToolResult { content, is_error: false, .. })) if content == "found"
        ));
    }

    /// The kind and shared input of every event a tool item produces.
    fn tool_kinds(out: &[Output]) -> Vec<(Option<ToolKind>, Option<ToolInput>)> {
        out.iter()
            .filter_map(|output| match output {
                Output::Event(AgentEvent::ToolCallStarted {
                    tool_kind,
                    canonical,
                    ..
                }) => Some((*tool_kind, canonical.as_deref().cloned())),
                Output::Event(AgentEvent::AssistantMessage { blocks, .. }) => {
                    match blocks.as_slice() {
                        [
                            ContentBlock::ToolUse {
                                tool_kind,
                                canonical,
                                ..
                            },
                        ] => Some((*tool_kind, canonical.as_deref().cloned())),
                        _ => None,
                    }
                }
                Output::Event(AgentEvent::ToolResult { tool_kind, .. }) => Some((*tool_kind, None)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_command_should_be_a_shell_call_with_its_command_line() {
        let mut translator = started_thread();
        turn_started(&mut translator, "u1");

        let out = translator.notification(
            "item/completed",
            json!({"threadId": "t1", "turnId": "u1", "item": {
                "type": "commandExecution", "id": "c1", "command": "dir /b", "cwd": "C:\\w",
                "status": "completed", "aggregatedOutput": "a", "exitCode": 0
            }}),
        );

        let shell = Some(ToolInput {
            command: Some("dir /b".to_owned()),
            ..ToolInput::default()
        });
        assert_eq!(
            tool_kinds(&out),
            [
                (Some(ToolKind::Shell), shell.clone()),
                (Some(ToolKind::Shell), shell),
                (Some(ToolKind::Shell), None)
            ]
        );
    }

    #[test]
    fn a_file_change_should_be_an_edit_of_its_first_file_with_the_file_count() {
        let mut translator = started_thread();
        turn_started(&mut translator, "u1");

        let out = translator.notification(
            "item/started",
            json!({"threadId": "t1", "turnId": "u1", "item": {
                "type": "fileChange", "id": "f1", "status": "inProgress", "changes": [
                    {"path": "C:\\w\\a.rs", "kind": {"type": "update"}, "diff": "@@"},
                    {"path": "C:\\w\\b.rs", "kind": {"type": "add"}, "diff": "+"}
                ]
            }}),
        );

        let edit = Some(ToolInput {
            file_path: Some("C:\\w\\a.rs".to_owned()),
            files: Some(2),
            ..ToolInput::default()
        });
        assert_eq!(
            tool_kinds(&out),
            [
                (Some(ToolKind::Edit), edit.clone()),
                (Some(ToolKind::Edit), edit)
            ]
        );
    }

    #[test]
    fn an_mcp_call_should_name_its_server_and_tool() {
        let mut translator = started_thread();
        turn_started(&mut translator, "u1");

        let out = translator.notification(
            "item/started",
            json!({"threadId": "t1", "turnId": "u1", "item": {
                "type": "mcpToolCall", "id": "m1", "server": "docs", "tool": "search",
                "arguments": {"q": "x"}, "status": "inProgress"
            }}),
        );

        assert_eq!(
            tool_kinds(&out).first().cloned(),
            Some((
                Some(ToolKind::Mcp),
                Some(ToolInput {
                    server: Some("docs".to_owned()),
                    tool: Some("search".to_owned()),
                    ..ToolInput::default()
                })
            ))
        );
    }

    #[test]
    fn a_malformed_approval_request_should_be_declined_and_an_unknown_one_refused() {
        let mut translator = started_thread();
        assert_eq!(
            translator.server_request(RpcId::Number(1), COMMAND_APPROVAL, json!({"x": 1})),
            RequestAction::Refuse(super::super::approval::decline())
        );
        assert!(matches!(
            translator.server_request(RpcId::Number(2), "item/tool/requestUserInput", json!({})),
            RequestAction::Refuse(Reply::Error { .. })
        ));
    }
}

#[cfg(test)]
mod preview_approval_tests {
    use super::*;
    use crate::codex::approval::Approvals;
    use navak_core::request::{RequestAnswer, RequestDecision};
    use serde_json::json;

    fn item(id: &str, args: Value) -> Value {
        json!({"threadId":"t","turnId":"r","item":{"type":"mcpToolCall","id":id,"server":"navak_artifacts","tool":"browser_viewport","arguments":args}})
    }
    fn form() -> Value {
        json!({"threadId":"t","turnId":"r","environmentId":null,"mode":"form","serverName":"navak_artifacts",
        "requestedSchema":{"type":"object","properties":{}},"message":"fixed fixture","_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"browser_viewport","tool_params":{"preset":"phone"},"tool_params_display":[{"name":"preset","value":"phone","display_name":"preset"}],"persist":["session","always"]}})
    }
    fn start(server: Option<&str>) -> Translator {
        let mut p = Translator::with_preview(server.map(str::to_owned));
        p.thread_acknowledged("t");
        p.turn_acknowledged("r");
        p.notification("item/started", item("first", json!({"preset":"phone"})));
        p
    }
    const METHOD: &str = "mcpServer/elicitation/request";

    #[test]
    fn only_the_unique_observed_call_on_the_managed_server_can_open_a_preview_card() {
        let mut p = start(Some("navak_artifacts"));
        for (pointer, wrong) in [
            ("/threadId", json!("other")),
            ("/turnId", json!("old")),
            ("/serverName", json!("other")),
            ("/_meta/tool_params", json!({"preset":"tablet"})),
            (
                "/_meta/tool_params",
                json!({"preset":"phone","method":"anything"}),
            ),
            ("/_meta/tool_params_display", json!([])),
            (
                "/requestedSchema/properties",
                json!({"password":{"type":"string"}}),
            ),
            ("/mode", json!("url")),
        ] {
            let mut changed = form();
            *changed.pointer_mut(pointer).unwrap() = wrong;
            assert_eq!(
                p.server_request(RpcId::Number(1), METHOD, changed),
                RequestAction::Refuse(refusal(METHOD))
            );
        }
        for server in [None, Some("user_endpoint")] {
            assert_eq!(
                start(server).server_request(RpcId::Number(1), METHOD, form()),
                RequestAction::Refuse(refusal(METHOD))
            );
        }
        p.notification("item/started", item("same-args", json!({"preset":"phone"})));
        assert_eq!(
            p.server_request(RpcId::Number(1), METHOD, form()),
            RequestAction::Refuse(refusal(METHOD))
        );
    }
    #[test]
    fn devserver_form_matches_only_the_registered_browser_and_the_fixed_operation() {
        let mut translator =
            Translator::with_preview(["navak_artifacts".to_owned(), "navak_browser".to_owned()]);
        translator.thread_acknowledged("t");
        translator.turn_acknowledged("r");
        let args = json!({"action":"status"});
        let mut started = item("dev", args.clone());
        started["item"]["tool"] = json!("devserver");
        started["item"]["server"] = json!("navak_browser");
        translator.notification("item/started", started);
        let mut asked = form();
        asked["serverName"] = json!("navak_browser");
        asked["_meta"]["tool_name"] = json!("devserver");
        asked["_meta"]["tool_params"] = args;
        asked["_meta"]["tool_params_display"] =
            json!([{"name":"action","display_name":"action","value":"status"}]);
        let RequestAction::Ask(request) =
            translator.server_request(RpcId::Number(1), METHOD, asked.clone())
        else {
            panic!("missing devserver card")
        };
        assert_eq!(request.kind, ApprovalKind::PreviewDevserver);
        assert_eq!(request.item_id, "dev");
        asked["serverName"] = json!("navak_artifacts");
        assert_eq!(
            translator.server_request(RpcId::Number(2), METHOD, asked.clone()),
            RequestAction::Refuse(refusal(METHOD))
        );
        asked["serverName"] = json!("navak_browser");
        asked["_meta"]["tool_params"]["url"] = json!("http://localhost:1/");
        assert_eq!(
            translator.server_request(RpcId::Number(3), METHOD, asked),
            RequestAction::Refuse(refusal(METHOD))
        );
    }

    #[test]
    fn browser_picked_form_requires_the_exact_managed_call_and_empty_arguments() {
        let mut translator = Translator::with_preview(Some("navak_browser".to_owned()));
        translator.thread_acknowledged("t");
        translator.turn_acknowledged("r");
        let mut started = item("pick", json!({}));
        started["item"]["server"] = json!("navak_browser");
        started["item"]["tool"] = json!("browser_picked");
        translator.notification("item/started", started);
        let mut requested = form();
        requested["serverName"] = json!("navak_browser");
        requested["_meta"]["tool_name"] = json!("browser_picked");
        requested["_meta"]["tool_params"] = json!({});
        requested["_meta"]["tool_params_display"] = json!([]);
        let RequestAction::Ask(request) =
            translator.server_request(RpcId::Number(1), METHOD, requested.clone())
        else {
            panic!("the delivered selection was refused")
        };
        assert_eq!(request.item_id, "pick");
        assert_eq!(request.kind, ApprovalKind::PreviewPicked);
        let mut book = Approvals::new();
        let key = book.open(*request).key();
        assert!(
            book.take(&key, &RequestAnswer::new(RequestDecision::AllowSession))
                .is_err()
        );
        assert_eq!(
            book.take(&key, &RequestAnswer::new(RequestDecision::AllowOnce))
                .unwrap()
                .1,
            json!({"action":"accept","content":null,"_meta":null})
        );
        requested["_meta"]["tool_params"] = json!({"session":"other"});
        assert_eq!(
            translator.server_request(RpcId::Number(2), METHOD, requested),
            RequestAction::Refuse(refusal(METHOD))
        );
    }

    #[test]
    fn browser_approval_is_bound_to_the_managed_server_that_started_the_item() {
        let mut p =
            Translator::with_preview(["navak_artifacts".to_owned(), "navak_browser".to_owned()]);
        p.thread_acknowledged("t");
        p.turn_acknowledged("r");
        let args = json!({"preset":"phone"});
        p.notification("item/started", item("library", args.clone()));
        let mut browser = form();
        browser["serverName"] = json!("navak_browser");
        assert_eq!(
            p.server_request(RpcId::Number(1), METHOD, browser.clone()),
            RequestAction::Refuse(refusal(METHOD))
        );
        let mut second = item("browser", args);
        second["item"]["server"] = json!("navak_browser");
        p.notification("item/started", second);
        let RequestAction::Ask(b) = p.server_request(RpcId::Number(2), METHOD, browser) else {
            panic!("browser card missing")
        };
        let RequestAction::Ask(a) = p.server_request(RpcId::Number(3), METHOD, form()) else {
            panic!("library card missing")
        };
        assert_eq!(
            (b.item_id.as_str(), a.item_id.as_str()),
            ("browser", "library")
        );
    }

    fn stock_native_tab_request(tool: &str) {
        // Captured from Codex 0.177.4 with a read-only session and loopback Responses and MCP fixtures.
        let frames: Vec<Value> = include_str!("../../tests/fixtures/codex/native_tab_forms.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let item = frames
            .iter()
            .find(|f| f["method"] == "item/started" && f["params"]["item"]["tool"] == tool)
            .unwrap();
        let form = frames
            .iter()
            .find(|f| f["method"] == METHOD && f["params"]["_meta"]["tool_name"] == tool)
            .unwrap();
        let mut p = Translator::with_preview(Some("navak_browser".into()));
        let thread = item["params"]["threadId"].as_str().unwrap();
        let turn = item["params"]["turnId"].as_str().unwrap();
        p.thread_acknowledged(thread);
        p.turn_acknowledged(turn);
        p.notification("item/started", item["params"].clone());
        let id = serde_json::from_value(form["id"].clone()).unwrap();
        let RequestAction::Ask(request) = p.server_request(id, METHOD, form["params"].clone())
        else {
            panic!("stock Codex form did not open an owner request for {tool}")
        };
        assert_eq!(request.tool_name(), tool);
        assert_eq!(
            request.item_id,
            item["params"]["item"]["id"].as_str().unwrap()
        );
        assert_eq!((&*request.thread_id, &*request.turn_id), (thread, turn));
        assert_eq!(request.input, item["params"]["item"]["arguments"]);
        assert!(request.kind.is_local_preview());
    }

    #[test]
    fn stock_codex_browser_tabs_reaches_the_owner_card() {
        stock_native_tab_request("browser_tabs");
    }

    #[test]
    fn stock_codex_browser_open_reaches_the_owner_card() {
        stock_native_tab_request("browser_open");
    }

    fn native_tab_frames(tool: &str, args: &Value) -> (Value, Value) {
        let mut started = item("native-item", args.clone());
        started["item"]["server"] = json!("navak_browser");
        started["item"]["tool"] = json!(tool);
        let mut asked = form();
        asked["serverName"] = json!("navak_browser");
        let meta = &mut asked["_meta"];
        meta["tool_name"] = json!(tool);
        meta["tool_params"] = args.clone();
        meta["tool_params_display"] = json!(
            args.as_object()
                .unwrap()
                .iter()
                .rev()
                .map(|(name, value)| json!({"name":name,"display_name":name,"value":value}))
                .collect::<Vec<_>>()
        );
        meta["tool_description"] = json!(if tool == "browser_tabs" {
            navak_core::mcp::BROWSER_TABS_DESCRIPTION
        } else {
            navak_core::mcp::BROWSER_OPEN_DESCRIPTION
        });
        (started, asked)
    }

    #[test]
    fn native_browser_forms_bind_the_issued_server_turn_item_and_one_owner_decision() {
        let port = "cb0db1a1-ac53-482a-a716-72bf3960d26c";
        let grant = "559b8aa8-50dc-4ea4-9ec1-b7c1a5b266be";
        for (tool, args) in [
            ("browser_tabs", json!({})),
            ("browser_open", json!({"port":port,"grant":grant})),
        ] {
            let (started, asked) = native_tab_frames(tool, &args);
            let refused = RequestAction::Refuse(refusal(METHOD));
            let mut p =
                Translator::with_preview(["navak_browser".into(), "navak_artifacts".into()]);
            p.thread_acknowledged("t");
            p.turn_acknowledged("r");
            assert_eq!(
                p.server_request(RpcId::Number(1), METHOD, asked.clone()),
                refused
            );
            let mut missing_thread = started.clone();
            missing_thread["item"]["id"] = json!("unbound");
            missing_thread.as_object_mut().unwrap().remove("threadId");
            p.notification("item/started", missing_thread);
            assert_eq!(
                p.server_request(RpcId::Number(1), METHOD, asked.clone()),
                refused
            );
            p.notification("item/started", started.clone());
            for (pointer, bad) in [
                ("/threadId", json!("other")),
                ("/turnId", json!("other")),
                ("/serverName", json!("navak_artifacts")),
                ("/serverName", json!("external")),
                (
                    "/_meta/tool_description",
                    json!(navak_core::mcp::BROWSER_LAYOUT_DESCRIPTION),
                ),
                (
                    "/_meta/tool_params_display",
                    json!([{"name":"session","value":"other","display_name":"session"}]),
                ),
            ] {
                let mut changed = asked.clone();
                *changed.pointer_mut(pointer).unwrap() = bad;
                assert_eq!(p.server_request(RpcId::Number(2), METHOD, changed), refused);
            }
            if tool == "browser_open" {
                let (_, other) = native_tab_frames(tool, &json!({"port":grant,"grant":port}));
                assert_eq!(p.server_request(RpcId::Number(2), METHOD, other), refused);
            }
            let mut legacy = asked.clone();
            legacy["_meta"]
                .as_object_mut()
                .unwrap()
                .remove("tool_description");
            let RequestAction::Ask(declined) = p.server_request(RpcId::Number(2), METHOD, legacy)
            else {
                panic!("missing optional description refused the supported form")
            };
            let mut denied = Approvals::new();
            let key = denied.open(*declined).key();
            assert_eq!(
                denied
                    .take(&key, &RequestAnswer::new(RequestDecision::Deny))
                    .unwrap()
                    .1,
                json!({"action":"decline","content":null,"_meta":null})
            );
            let RequestAction::Ask(request) =
                p.server_request(RpcId::Number(3), METHOD, asked.clone())
            else {
                panic!("native browser owner form was refused")
            };
            assert_eq!(request.tool_name(), tool);
            assert_eq!(request.item_id, "native-item");
            assert_eq!(request.input, args);
            assert!(request.kind.is_local_preview());
            let mut book = Approvals::new();
            let key = book.open(*request).key();
            assert!(
                book.take(&key, &RequestAnswer::new(RequestDecision::AllowSession))
                    .is_err()
            );
            assert_eq!(
                book.take(&key, &RequestAnswer::new(RequestDecision::AllowOnce))
                    .unwrap()
                    .1,
                json!({"action":"accept","content":null,"_meta":null})
            );
            assert!(
                book.take(&key, &RequestAnswer::new(RequestDecision::AllowOnce))
                    .is_err()
            );
            let mut duplicate = started.clone();
            duplicate["item"]["id"] = json!("second");
            p.notification("item/started", duplicate.clone());
            assert_eq!(
                p.server_request(RpcId::Number(4), METHOD, asked.clone()),
                refused
            );
            p.notification("item/completed", duplicate);
            p.notification("item/completed", started);
            assert_eq!(p.server_request(RpcId::Number(5), METHOD, asked), refused);
        }
    }

    #[test]
    fn native_browser_forms_refuse_wrong_shapes_and_unissued_or_other_endpoints() {
        let p = "cb0db1a1-ac53-482a-a716-72bf3960d26c";
        let g = "559b8aa8-50dc-4ea4-9ec1-b7c1a5b266be";
        for (tool, args, server, issued) in [
            (
                "browser_tabs",
                json!({"session":"other"}),
                "navak_browser",
                true,
            ),
            ("browser_tabs", json!({}), "navak_artifacts", true),
            ("browser_tabs", json!({}), "navak_browser", false),
            (
                "browser_open",
                json!({"port":p,"grant":g}),
                "navak_artifacts",
                true,
            ),
            (
                "browser_open",
                json!({"port":p,"grant":g}),
                "navak_browser",
                false,
            ),
            (
                "browser_open",
                json!({"port":p,"grant":g,"url":"about:blank"}),
                "navak_browser",
                true,
            ),
            (
                "browser_open",
                json!({"port":p,"grant":g,"session":"other"}),
                "navak_browser",
                true,
            ),
            ("browser_open", json!({"port":p}), "navak_browser", true),
            (
                "browser_open",
                json!({"port":p.to_ascii_uppercase(),"grant":g}),
                "navak_browser",
                true,
            ),
            (
                "browser_open",
                json!({"port":p,"grant":g.replace('-', "")}),
                "navak_browser",
                true,
            ),
        ] {
            let mut translator = Translator::with_preview(issued.then(|| server.to_owned()));
            translator.thread_acknowledged("t");
            translator.turn_acknowledged("r");
            let (mut observed, mut asked) = native_tab_frames(tool, &args);
            observed["item"]["server"] = json!(server);
            asked["serverName"] = json!(server);
            translator.notification("item/started", observed);
            assert_eq!(
                translator.server_request(RpcId::Number(1), METHOD, asked),
                RequestAction::Refuse(refusal(METHOD))
            );
        }
    }

    #[test]
    fn optional_preview_descriptions_must_match_the_issued_tools_catalog() {
        for (tool, args, display, description, other) in [
            (
                "browser_viewport",
                json!({"preset":"phone"}),
                json!([{"name":"preset","value":"phone","display_name":"preset"}]),
                navak_core::mcp::BROWSER_VIEWPORT_DESCRIPTION,
                navak_core::mcp::BROWSER_LAYOUT_DESCRIPTION,
            ),
            (
                "browser_layout",
                json!({}),
                json!([]),
                navak_core::mcp::BROWSER_LAYOUT_DESCRIPTION,
                navak_core::mcp::BROWSER_VIEWPORT_DESCRIPTION,
            ),
            (
                "browser_picked",
                json!({}),
                json!([]),
                navak_core::mcp::BROWSER_PICKED_DESCRIPTION,
                navak_core::mcp::BROWSER_LAYOUT_DESCRIPTION,
            ),
            (
                "devserver",
                json!({"action":"status"}),
                json!([{"name":"action","display_name":"action","value":"status"}]),
                navak_core::mcp::DEVSERVER_DESCRIPTION,
                navak_core::mcp::BROWSER_VIEWPORT_DESCRIPTION,
            ),
        ] {
            let mut p = Translator::with_preview(Some("navak_browser".into()));
            p.thread_acknowledged("t");
            p.turn_acknowledged("r");
            let mut call = item("live", args.clone());
            call["item"]["tool"] = json!(tool);
            call["item"]["server"] = json!("navak_browser");
            p.notification("item/started", call);
            let mut allowed = form();
            allowed["serverName"] = json!("navak_browser");
            allowed["_meta"]["tool_name"] = json!(tool);
            allowed["_meta"]["tool_params"] = args;
            allowed["_meta"]["tool_params_display"] = display;
            assert!(matches!(
                p.server_request(RpcId::Number(1), METHOD, allowed.clone()),
                RequestAction::Ask(_)
            ));
            allowed["_meta"]["tool_description"] = json!(description);
            assert!(matches!(
                p.server_request(RpcId::Number(2), METHOD, allowed.clone()),
                RequestAction::Ask(_)
            ));
            for wrong in [json!(other), json!("different"), Value::Null, json!({})] {
                let mut changed = allowed.clone();
                changed["_meta"]["tool_description"] = wrong;
                assert_eq!(
                    p.server_request(RpcId::Number(3), METHOD, changed),
                    RequestAction::Refuse(refusal(METHOD))
                );
            }
            allowed["_meta"]["unexpected"] = json!(description);
            assert_eq!(
                p.server_request(RpcId::Number(4), METHOD, allowed),
                RequestAction::Refuse(refusal(METHOD))
            );
        }
    }

    #[test]
    fn preview_forms_use_single_answers_and_a_closed_serial_cannot_answer_another_call() {
        let mut p = start(Some("navak_artifacts"));
        let mut book = Approvals::new();
        for decision in [
            RequestDecision::Deny,
            RequestDecision::AllowOnce,
            RequestDecision::Cancel,
        ] {
            let RequestAction::Ask(ask) = p.server_request(RpcId::Number(4), METHOD, form()) else {
                panic!("missing preview card")
            };
            assert_eq!(ask.item_id, "first");
            let key = book.open(*ask).key();
            let mut altered = RequestAnswer::new(RequestDecision::AllowOnce);
            altered.updated_input = Some(json!({"preset":"tablet"}));
            assert!(book.take(&key, &altered).is_err());
            assert!(
                book.take(&key, &RequestAnswer::new(RequestDecision::AllowSession))
                    .is_err()
            );
            let (_, result) = book.take(&key, &RequestAnswer::new(decision)).unwrap();
            let action = match decision {
                RequestDecision::Deny => "decline",
                RequestDecision::AllowOnce => "accept",
                _ => "cancel",
            };
            assert_eq!(result, json!({"action":action,"content":null,"_meta":null}));
            assert!(
                book.take(&key, &RequestAnswer::new(RequestDecision::AllowOnce))
                    .is_err()
            );
        }
        let RequestAction::Ask(first) = p.server_request(RpcId::Number(0), METHOD, form()) else {
            panic!()
        };
        let withdrawn = book.open(*first).key();
        book.resolved(&withdrawn.id).unwrap();
        let RequestAction::Ask(second) = p.server_request(RpcId::Number(0), METHOD, form()) else {
            panic!()
        };
        let fresh = book.open(*second).key();
        assert_ne!(fresh, withdrawn);
        assert!(
            book.take(&withdrawn, &RequestAnswer::new(RequestDecision::AllowOnce))
                .is_err()
        );
        book.take(&fresh, &RequestAnswer::new(RequestDecision::Deny))
            .unwrap();
    }
}
