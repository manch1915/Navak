//! Agent-neutral events.
//!
//! Every adapter translates the wire format of its CLI into these types, so the
//! rest of Navak never depends on how a particular agent talks.

use serde::{Deserialize, Serialize};

/// Something an agent session reported.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    /// The agent process is ready. Repeated at the start of every turn by some CLIs.
    SessionStarted(Box<SessionInfo>),
    /// A short machine-readable progress marker, e.g. `requesting`.
    Status {
        /// The marker as reported by the agent.
        status: String,
    },
    /// A piece of the visible answer, in arrival order.
    TextDelta {
        /// The new text.
        text: String,
        /// Set when the event belongs to a sub-agent started by this tool call;
        /// `None` for the main conversation.
        parent_tool_use_id: Option<String>,
    },
    /// A piece of the agent's reasoning, in arrival order.
    ThinkingDelta {
        /// The new text.
        text: String,
        /// Set when the event belongs to a sub-agent started by this tool call;
        /// `None` for the main conversation.
        parent_tool_use_id: Option<String>,
    },
    /// The agent began calling a tool; its arguments follow as [`AgentEvent::ToolInputDelta`].
    ToolCallStarted {
        /// Identifier that links the call to its later result.
        id: String,
        /// Tool name, in the agent's own vocabulary; a label, not something
        /// to decide by (see `tool_kind`).
        name: String,
        /// Set when the event belongs to a sub-agent started by this tool call;
        /// `None` for the main conversation.
        parent_tool_use_id: Option<String>,
        /// What sort of tool it is, the same for every agent. Absent from an
        /// engine older than protocol 1.15; a client then falls back to the
        /// name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_kind: Option<ToolKind>,
        /// The arguments that matter for showing the call, in a form shared
        /// by every agent; absent when they were not known yet (Claude Code
        /// streams them afterwards, see `ContentBlock::ToolUse`). Added in
        /// protocol 1.15.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        canonical: Option<Box<ToolInput>>,
    },
    /// A fragment of the JSON arguments of the tool call in progress.
    ToolInputDelta {
        /// Raw JSON fragment; fragments concatenate to the full arguments.
        partial_json: String,
        /// Set when the event belongs to a sub-agent started by this tool call;
        /// `None` for the main conversation.
        parent_tool_use_id: Option<String>,
    },
    /// A complete agent message with every block finalized.
    ///
    /// Claude Code reports one message per content block, each with its own
    /// record id, so one model answer may arrive as several of these.
    AssistantMessage {
        /// Blocks in the order the agent produced them.
        blocks: Vec<ContentBlock>,
        /// Set when the message belongs to a sub-agent started by this tool call.
        parent_tool_use_id: Option<String>,
        /// The agent's record id, the same in the live stream and in the
        /// transcript, so a client can tell a message it already shows. Added
        /// in protocol 1.5.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Tokens of the model request that produced the message, as the agent
        /// reported them. Added in protocol 1.5.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TokenUsage>,
    },
    /// The outcome of a tool call.
    ToolResult {
        /// Identifier of the call this result answers.
        tool_use_id: String,
        /// Text output of the tool. Since protocol 1.5 a long output is cut to
        /// its start and end (see `truncated`); the whole text is available
        /// with `sessions.tool_output`.
        content: String,
        /// Whether the tool reported a failure.
        is_error: bool,
        /// Set when the event belongs to a sub-agent started by this tool call;
        /// `None` for the main conversation.
        parent_tool_use_id: Option<String>,
        /// Record id of the message that carried the result. Added in protocol 1.5.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Present when `content` is only the start and the end of the output.
        /// Added in protocol 1.5.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        truncated: Option<Truncation>,
        /// Pictures the tool returned, by reference. Added in protocol 1.5.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
        /// What a task-list tool (`TaskCreate`, `TaskUpdate`, `TodoWrite`)
        /// reported about the tasks it touched, bounded (see [`TaskReport`]);
        /// absent for every other tool and for failed calls. Added in
        /// protocol 1.9.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        // Boxed: rare, and inline it would grow every event.
        tasks: Option<Box<TaskReport>>,
        /// What sort of tool produced the result, when the adapter knows it
        /// here (Codex does; Claude Code's results do not name their tool,
        /// and a client takes the kind from the call with `tool_use_id`).
        /// Added in protocol 1.15.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_kind: Option<ToolKind>,
    },
    /// A message the user sent, as the agent took it in. Added in protocol 1.5;
    /// an older peer receives the whole `session.event` as an unknown event.
    UserMessage {
        /// The agent's record id of the message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The text, cut like the content of a tool result when long.
        text: String,
        /// Present when `text` is only the start and the end of the message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        truncated: Option<Truncation>,
        /// Attached pictures, by reference.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
    },
    /// The turn is over and the session is ready for the next message.
    TurnCompleted(TurnSummary),
    /// The current state of a subscription usage window.
    RateLimit(RateLimit),
    /// What one message of the agent said about its subscription limits, in
    /// the shared shape of [`crate::limits`]. Sent alongside
    /// [`AgentEvent::RateLimit`]; the session layer does not pass it on yet.
    LimitsUpdated(crate::limits::LimitsUpdate),
    /// The agent compacted its context; earlier messages were summarized.
    ContextCompacted,
    /// The agent's guess at the user's next message, offered after a turn
    /// when the session runs with suggestions on. Neither a feed item nor in
    /// the transcript: the engine sends it to clients as its own
    /// `session.prompt_suggestion` event, never inside `session.event`.
    /// Added in protocol 1.9.
    PromptSuggestion {
        /// The suggested text, at most [`MAX_SUGGESTION_BYTES`].
        text: String,
        /// The agent's record id of the end of the turn the suggestion
        /// follows ([`TurnSummary::id`]), when the agent gave one. Added in
        /// protocol 1.11.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    /// A message this build does not understand. Kept so nothing is silently lost.
    Unknown {
        /// The `type` (and `subtype`, when present) of the unrecognized message.
        wire_type: String,
    },
}

/// What the agent reported about itself when it became ready.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Identifier used to resume the conversation later.
    pub session_id: String,
    /// Model the session runs on.
    pub model: String,
    /// Permission mode in effect, in the agent's own vocabulary.
    pub permission_mode: String,
    /// Working directory of the agent process.
    pub cwd: String,
    /// Version of the agent CLI.
    pub cli_version: String,
    /// Names of the tools available to the agent.
    pub tools: Vec<String>,
    /// MCP servers the agent connected to, with their connection state.
    pub mcp_servers: Vec<McpServerState>,
    /// Names of the slash commands the agent accepts, skills included, as it
    /// reported them; absent when the agent did not report the list (an
    /// empty list is a report too). Added in protocol 1.6, like the two
    /// lists below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash_commands: Option<Vec<String>>,
    /// Names of the skills among them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// Commands that only work in the agent's own terminal interface; a
    /// client hides them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_slash_commands: Option<Vec<String>>,
}

/// Connection state of one MCP server as seen by the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerState {
    /// Server name.
    pub name: String,
    /// State in the agent's own vocabulary, e.g. `connected` or `failed`.
    pub status: String,
}

/// One finalized block of an assistant message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Visible text.
    Text {
        /// The text.
        text: String,
    },
    /// Reasoning text.
    Thinking {
        /// The text.
        text: String,
    },
    /// A tool call with complete arguments.
    ToolUse {
        /// Identifier that links the call to its result.
        id: String,
        /// Tool name.
        name: String,
        /// Arguments as JSON.
        input: serde_json::Value,
        /// What sort of tool it is, the same for every agent. Added in
        /// protocol 1.15; absent from older engines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_kind: Option<ToolKind>,
        /// The arguments that matter for showing the call, in a form shared
        /// by every agent; `input` stays as the agent gave it. Added in
        /// protocol 1.15.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        canonical: Option<Box<ToolInput>>,
    },
    /// A block type this build does not model.
    Other {
        /// The wire `type` of the block.
        wire_type: String,
    },
}

/// What sort of tool a call is, the same for every agent: Claude Code's
/// `Bash` and Codex's `commandExecution` are both [`ToolKind::Shell`]. A
/// client decides how to show a call by this and keeps the name as a label.
/// Added in protocol 1.15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Runs a command in a shell.
    Shell,
    /// Changes files: edits, writes, patches.
    Edit,
    /// Reads a file.
    Read,
    /// Looks for files or for text in them.
    Search,
    /// A tool of an MCP server.
    Mcp,
    /// Fetches a page or searches the web.
    Web,
    /// Keeps the agent's plan or task list.
    Plan,
    /// Anything else, including a kind a newer engine names and this build
    /// does not know.
    #[serde(other)]
    Other,
}

/// Bytes each text of a [`ToolInput`] keeps at most; the whole arguments
/// stay in the call's `input`.
pub const MAX_CANONICAL_TEXT_BYTES: usize = 2048;

/// The arguments of a tool call that a client shows, in one form for every
/// agent; fields the call does not have stay absent. Every text is cut to
/// [`MAX_CANONICAL_TEXT_BYTES`]. Added in protocol 1.15.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInput {
    /// The command line of a [`ToolKind::Shell`] call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The file a call reads or changes; the first one when it touches several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// How many files the call changes, when it changes more than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u32>,
    /// What a [`ToolKind::Search`] call looks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// The page a [`ToolKind::Web`] call fetches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What a [`ToolKind::Web`] call searches for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// The MCP server of a [`ToolKind::Mcp`] call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The tool's own name on its MCP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

impl ToolInput {
    /// Whether no field is set; such an input is not sent.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `text` cut to [`MAX_CANONICAL_TEXT_BYTES`], for a field.
    pub fn text(text: &str) -> Option<String> {
        Some(clip(text, MAX_CANONICAL_TEXT_BYTES))
    }

    /// `self` boxed, or `None` when empty.
    pub fn boxed(self) -> Option<Box<Self>> {
        (!self.is_empty()).then(|| Box::new(self))
    }
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    /// The agent finished on its own.
    Completed,
    /// The turn was stopped on request before it finished.
    Interrupted,
    /// The turn failed.
    Failed,
}

/// Summary delivered when a turn ends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary {
    /// How the turn ended.
    pub outcome: TurnOutcome,
    /// Final answer text, when the agent produced one.
    pub result: Option<String>,
    /// The agent's own label for why the turn stopped.
    pub terminal_reason: Option<String>,
    /// Wall-clock duration reported by the agent.
    pub duration_ms: u64,
    /// Cumulative session cost at API list prices, when the agent reports it.
    pub total_cost_usd: Option<f64>,
    /// The agent's conversation the turn belongs to, when the agent names
    /// it. On the wire an absent one is an empty string, as every engine
    /// before protocol 1.16 sent the field.
    #[serde(
        default,
        serialize_with = "none_as_empty",
        deserialize_with = "empty_as_none"
    )]
    pub session_id: Option<String>,
    /// The agent's own id of the turn, when it has one (Codex's `turnId`;
    /// Claude Code numbers no turns). Added in protocol 1.16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// Tokens of the whole turn, as the agent reported them. Added in protocol 1.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Time spent waiting for the model, when reported. Added in protocol 1.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_api_ms: Option<u64>,
    /// Model requests the turn took, when reported. Added in protocol 1.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_turns: Option<u32>,
    /// The agent's record id of the turn's end. Added in protocol 1.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

// Older peers require the field as a string.
fn none_as_empty<S: serde::Serializer>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value.as_deref().unwrap_or(""))
}

fn empty_as_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let text = Option::<String>::deserialize(deserializer)?;
    Ok(text.filter(|text| !text.is_empty()))
}

/// Token counts of one model request or of a whole turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenUsage {
    /// Input tokens that were neither read from nor written to the cache.
    pub input_tokens: u64,
    /// Output tokens, thinking included.
    pub output_tokens: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read_input_tokens: u64,
    /// Input tokens written to the prompt cache.
    pub cache_creation_input_tokens: u64,
}

impl TokenUsage {
    /// Every input token of the request: what the context held.
    pub fn context_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_input_tokens)
            .saturating_add(self.cache_creation_input_tokens)
    }
}

/// A picture attached to a message or returned by a tool. Events carry only
/// this reference; the bytes are read with `sessions.image`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRef {
    /// Opaque id of the picture within its session.
    pub id: String,
    /// MIME type, e.g. `image/png`.
    pub media_type: String,
    /// Size of the decoded picture in bytes; `0` when it is not embedded.
    pub bytes: u64,
    /// Width in pixels, when the header could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height in pixels, when the header could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// How a long text was shortened: the event keeps its first `head_bytes`
/// and, right after them, as many of its last bytes as fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Truncation {
    /// Size of the whole text in bytes.
    pub total_bytes: u64,
    /// Bytes of the kept start; the kept end follows right after them.
    pub head_bytes: u64,
}

/// Bytes of a long text an event keeps from its start.
pub const PREVIEW_HEAD_BYTES: usize = 12 * 1024;
/// Bytes of a long text an event keeps from its end.
pub const PREVIEW_TAIL_BYTES: usize = 4 * 1024;

/// Cuts `text` to its first `head` and last `tail` bytes (on character
/// boundaries) when it is longer than both together.
///
/// # Examples
/// ```
/// use navak_core::event::shorten;
///
/// let (kept, cut) = shorten("abcdefghij".to_owned(), 2, 3);
/// assert_eq!(kept, "abhij");
/// assert_eq!(cut.map(|c| (c.total_bytes, c.head_bytes)), Some((10, 2)));
/// assert_eq!(shorten("short".to_owned(), 2, 3).1, None);
/// ```
///
/// With a [`set_cut_guard`] in place, neither cut point falls inside a range the guard
/// names (a secret value the process knows): such a range is kept whole or left out
/// whole, so what is kept never holds a piece of it that no longer matches.
pub fn shorten(text: String, head: usize, tail: usize) -> (String, Option<Truncation>) {
    shorten_with(text, head, tail, cut_guard().as_deref())
}

/// [`shorten`] with `guard` instead of the process's [`set_cut_guard`].
pub fn shorten_with(
    text: String,
    head: usize,
    tail: usize,
    guard: Option<&CutGuard>,
) -> (String, Option<Truncation>) {
    if text.len() <= head.saturating_add(tail) {
        return (text, None);
    }
    let mut head_end = head;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - tail;
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if let Some(guard) = guard {
        for range in guard(&text) {
            // A range across the end of the head leaves the head; one across the start
            // of the tail leaves the tail. Ranges come from the same text, so their ends
            // are on character boundaries.
            if range.start < head_end && head_end < range.end {
                head_end = range.start;
            }
            if range.start < tail_start && tail_start < range.end {
                tail_start = range.end;
            }
        }
        tail_start = tail_start.max(head_end);
    }
    let mut kept = String::with_capacity(head_end + (text.len() - tail_start));
    kept.push_str(&text[..head_end]);
    kept.push_str(&text[tail_start..]);
    let cut = Truncation {
        total_bytes: text.len() as u64,
        head_bytes: head_end as u64,
    };
    (kept, Some(cut))
}

/// Names the byte ranges of a text that a cut must not split: see [`set_cut_guard`].
pub type CutGuard = dyn Fn(&str) -> Vec<std::ops::Range<usize>> + Send + Sync;

static CUT_GUARD: std::sync::RwLock<Option<std::sync::Arc<CutGuard>>> =
    std::sync::RwLock::new(None);

/// Makes every later [`shorten`], [`preview`], [`clip`] and [`guarded_end`] of this
/// process keep the ranges `guard` names whole. The engine passes the finder of the secret values it knows, so
/// a value is never cut in two: a piece of a value matches nothing that masks it later.
/// Replaces an earlier guard.
pub fn set_cut_guard(guard: std::sync::Arc<CutGuard>) {
    let mut slot = CUT_GUARD
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(guard);
}

/// The end to cut `text` at, at most `end`: moved back to the start of a range the
/// [`set_cut_guard`] names when `end` falls inside one, so the kept start holds either a
/// whole value or none of it. `end` must be on a character boundary.
pub fn guarded_end(text: &str, end: usize) -> usize {
    guarded_end_with(text, end, cut_guard().as_deref())
}

/// [`guarded_end`] with `guard` instead of the process's [`set_cut_guard`].
pub fn guarded_end_with(text: &str, end: usize, guard: Option<&CutGuard>) -> usize {
    let Some(guard) = guard else {
        return end;
    };
    let mut end = end;
    for range in guard(text) {
        if range.start < end && end < range.end {
            end = range.start;
        }
    }
    end
}

/// Replaces the text of a title or a line the process stores and shows outside a feed:
/// see [`set_text_mask`].
pub type TextMask = dyn Fn(&str) -> String + Send + Sync;

static TEXT_MASK: std::sync::RwLock<Option<std::sync::Arc<TextMask>>> =
    std::sync::RwLock::new(None);

/// Makes every later [`mask_text`] of this process pass text through `mask`. The engine
/// passes its masking (the rules and the secret values it knows), so a session's title
/// is stored and shown with a label in place of a key pasted into the first message.
/// Replaces an earlier mask.
pub fn set_text_mask(mask: std::sync::Arc<TextMask>) {
    let mut slot = TEXT_MASK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(mask);
}

/// The process's text mask ([`set_text_mask`]), if one is set.
pub fn text_mask() -> Option<std::sync::Arc<TextMask>> {
    TEXT_MASK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The process's cut guard ([`set_cut_guard`]), if one is set.
pub fn cut_guard() -> Option<std::sync::Arc<CutGuard>> {
    CUT_GUARD
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Cuts a long text to the preview an event carries.
pub fn preview(text: String) -> (String, Option<Truncation>) {
    shorten(text, PREVIEW_HEAD_BYTES, PREVIEW_TAIL_BYTES)
}

/// [`preview`] with `guard` instead of the process's [`set_cut_guard`].
pub fn preview_with(text: String, guard: Option<&CutGuard>) -> (String, Option<Truncation>) {
    shorten_with(text, PREVIEW_HEAD_BYTES, PREVIEW_TAIL_BYTES, guard)
}

/// Tasks one [`TaskReport`] carries at most; the rest are only counted.
pub const MAX_REPORTED_TASKS: usize = 100;
/// Bytes a task's text or active form keeps at most.
pub const MAX_TASK_TEXT_BYTES: usize = 512;
/// Bytes a task id or an unknown status keeps at most.
pub const MAX_TASK_ID_BYTES: usize = 64;
/// Bytes a prompt suggestion keeps at most.
pub const MAX_SUGGESTION_BYTES: usize = 2048;

/// What one call of a task-list tool did to the list, as the tool's own
/// structured result said, bounded so a runaway list cannot bloat the feed.
///
/// Fields the result does not carry stay absent: the client takes them from
/// the call's arguments (`TaskUpdate` reports only the id and the status
/// change; `TaskCreate` does not echo the active form).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskReport {
    /// What happened.
    pub op: TaskOp,
    /// The tasks touched: one for `created` and `updated`, the whole new list
    /// for `replaced`, at most [`MAX_REPORTED_TASKS`].
    #[serde(default)]
    pub tasks: Vec<TaskEntry>,
    /// How many tasks did not fit and were left out (from the end).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted: u32,
}

/// What a task-list call did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOp {
    /// A task was added (`TaskCreate`).
    Created,
    /// A task changed (`TaskUpdate`).
    Updated,
    /// The whole list was written anew (`TodoWrite`).
    Replaced,
    /// An operation this build does not know.
    #[serde(untagged)]
    Other(String),
}

/// One task as a task-list tool reported it. Every text is cut to its
/// bound on a character boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEntry {
    /// The agent's id of the task; `TodoWrite` lists have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// What the task is, e.g. "Run the tests".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Where the task stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    /// The present-tense wording shown while the task runs, e.g. "Running the tests".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
}

/// Where a task stands, in the agent's vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Not started.
    Pending,
    /// Being worked on.
    InProgress,
    /// Done.
    Completed,
    /// Removed from the list.
    Deleted,
    /// A status this build does not know, kept verbatim (bounded).
    #[serde(untagged)]
    Other(String),
}

impl TaskStatus {
    /// The status for the agent's word; unknown words are kept, cut to
    /// [`MAX_TASK_ID_BYTES`].
    pub fn from_wire(word: &str) -> Self {
        match word {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "deleted" => Self::Deleted,
            other => Self::Other(clip(other, MAX_TASK_ID_BYTES)),
        }
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// The first at most `max` bytes of `text`, cut on a character boundary and, with a
/// [`set_cut_guard`] in place, never inside a range it names.
///
/// # Examples
/// ```
/// use navak_core::event::clip;
///
/// assert_eq!(clip("ёжик", 3), "ё");
/// assert_eq!(clip("short", 10), "short");
/// ```
pub fn clip(text: &str, max: usize) -> String {
    clip_with(text, max, cut_guard().as_deref())
}

/// [`clip`] with `guard` instead of the process's [`set_cut_guard`].
pub fn clip_with(text: &str, max: usize, guard: Option<&CutGuard>) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = guarded_end_with(text, end, guard);
    text[..end].to_owned()
}

/// One entry of a session's feed: an event with when it happened.
///
/// Pages of a transcript and the live stream use the same [`AgentEvent`]s,
/// so a client builds its feed with one code path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    /// When the agent recorded it (Unix ms), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<crate::model::Timestamp>,
    /// Its number in the engine's live stream, for an item the engine took
    /// from memory because the transcript did not have it yet; absent for
    /// items read from the transcript file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// What happened.
    pub event: AgentEvent,
}

impl AgentEvent {
    /// The identity of a finished feed item: the same message read from the
    /// transcript and received live has the same key. `None` for streaming
    /// pieces, markers and items without an id.
    pub fn item_key(&self) -> Option<String> {
        match self {
            Self::UserMessage { id: Some(id), .. }
            | Self::AssistantMessage { id: Some(id), .. } => Some(format!("m:{id}")),
            Self::ToolResult { tool_use_id, .. } => Some(format!("r:{tool_use_id}")),
            Self::TurnCompleted(TurnSummary { id: Some(id), .. }) => Some(format!("t:{id}")),
            _ => None,
        }
    }

    /// Whether the event is a finished feed item rather than a streaming
    /// piece or a status marker.
    pub fn is_feed_item(&self) -> bool {
        matches!(
            self,
            Self::UserMessage { .. }
                | Self::AssistantMessage { .. }
                | Self::ToolResult { .. }
                | Self::TurnCompleted(_)
                | Self::ContextCompacted
        )
    }
}

/// State of one subscription usage window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RateLimit {
    /// Window name in the agent's vocabulary, e.g. `five_hour` or `seven_day`.
    pub window: String,
    /// Whether requests are currently allowed, in the agent's vocabulary.
    pub status: String,
    /// Share of the window already used, from 0.0 to 1.0, when reported.
    pub utilization: Option<f64>,
    /// Unix time in seconds when the window resets, when reported.
    pub resets_at: Option<i64>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Names every place `value` occurs, as the engine's guard names its known values.
    fn guard_of(value: &'static str) -> impl Fn(&str) -> Vec<std::ops::Range<usize>> {
        move |text: &str| {
            text.match_indices(value)
                .map(|(at, v)| at..at + v.len())
                .collect()
        }
    }

    #[test]
    fn clip_should_never_keep_a_piece_of_a_guarded_value() {
        let value = "zz-made-up-guarded-value-0001";
        let guard = guard_of(value);
        let text = format!("start {value} end");
        for max in 0..=text.len() {
            let kept = clip_with(&text, max, Some(&guard));
            assert!(kept.len() <= max);
            assert!(
                kept.contains(value) || !kept.contains("zz"),
                "max {max}: {kept}"
            );
        }
        // Without a guard, as before: the cut lands where it falls.
        assert_eq!(clip_with(&text, 10, None), "start zz-m");
    }

    #[test]
    fn shorten_should_keep_a_guarded_value_whole_or_leave_it_out() {
        let value = "zz-made-up-guarded-value-0002";
        let guard = guard_of(value);
        let text = format!("{}{value}{}", "a".repeat(10), "b".repeat(60));
        let (kept, cut) = shorten_with(text.clone(), 20, 30, Some(&guard));
        assert!(cut.is_some());
        assert_eq!(kept, format!("{}{}", "a".repeat(10), "b".repeat(30)));
        let (unguarded, _) = shorten_with(text, 20, 30, None);
        assert!(unguarded.contains("zz-made-u"), "{unguarded}");
    }

    fn summary(session_id: Option<&str>, turn_id: Option<&str>) -> TurnSummary {
        TurnSummary {
            outcome: TurnOutcome::Completed,
            result: None,
            terminal_reason: None,
            duration_ms: 1,
            total_cost_usd: None,
            session_id: session_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            usage: None,
            duration_api_ms: None,
            num_turns: None,
            id: None,
        }
    }

    #[test]
    fn a_turn_without_a_session_should_still_send_the_string_older_peers_require() {
        let wire = serde_json::to_value(summary(None, Some("turn-1"))).unwrap();

        assert_eq!(wire["session_id"], json!(""));
        assert_eq!(wire["turn_id"], json!("turn-1"));
        assert_eq!(
            serde_json::from_value::<TurnSummary>(wire).unwrap(),
            summary(None, Some("turn-1"))
        );
    }

    #[test]
    fn a_turn_of_a_1_15_engine_should_read_with_its_session_and_no_turn_id() {
        let old = json!({"outcome": "completed", "result": null, "terminal_reason": null,
            "duration_ms": 1, "total_cost_usd": null, "session_id": "abc"});

        let read: TurnSummary = serde_json::from_value(old).unwrap();
        let sent = serde_json::to_value(summary(Some("abc"), None)).unwrap();

        assert_eq!(read, summary(Some("abc"), None));
        assert!(sent.get("turn_id").is_none());
    }
}
