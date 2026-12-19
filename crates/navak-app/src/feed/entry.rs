//! What the feed is made of: entries, their identities and their place on
//! the line of a turn.
//!
//! An entry keeps no text of its own once it is finished: it points at the
//! item of [`navak_ipc::FeedState`] it came from (by a stable ordinal) and
//! the view borrows the text from there. Only blocks still streaming own
//! their text.

use std::sync::Arc;

use navak_core::event::{ImageRef, ToolInput, ToolKind as AgentKind, Truncation, TurnSummary};
use serde_json::Value;

use super::summary::{ToolSummary, summarize, summarize_by_kind};

/// Stable handle of an entry: the same message keeps it across a reload of
/// the transcript, a page of history added on top, and the moment a
/// streaming block becomes the finished message. A virtual list can use it
/// as the element id; expansion and the reading position are kept by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryId(pub(crate) u32);

impl EntryId {
    /// A handle for a row drawn outside a feed (the gallery's samples).
    pub const fn sample(n: u32) -> Self {
        Self(n)
    }

    /// The number behind the handle, unique within one [`super::Feed`].
    pub fn get(self) -> u32 {
        self.0
    }
}

/// Which kind of finished item an [`EntryKey::Item`] names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemKind {
    /// A user or agent message (`m:` keys).
    Message,
    /// The end of a turn (`t:` keys).
    TurnEnd,
}

/// What an entry is, independent of where it sits in the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EntryKey {
    /// Block `block` of the finished item with the agent's record `id`.
    Item {
        /// Message or turn end.
        kind: ItemKind,
        /// The agent's record id.
        id: Arc<str>,
        /// Index of the block within an agent message; `0` otherwise.
        block: u16,
    },
    /// The card of one tool call and its result, by the call's id.
    Tool(Arc<str>),
    /// An item the agent gave no id: the `nth` after the entry `after`
    /// (`None`: before every keyed entry loaded so far).
    After {
        /// The nearest keyed entry above.
        after: Option<EntryId>,
        /// How many keyless entries stand between it and this one.
        nth: u32,
    },
    /// A block still streaming, before its finished message arrives.
    Live(u64),
}

impl EntryKey {
    /// Whether the key names the same entry after any reload: an item or a
    /// tool call rather than a position or a stream.
    pub fn is_stable(&self) -> bool {
        matches!(self, Self::Item { .. } | Self::Tool(_))
    }
}

/// Where an entry sits on the line that joins the steps of a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeRole {
    /// Alone: no line above or below.
    Only,
    /// Opens a turn: the line goes down from it.
    First,
    /// Between two steps of a turn: the line passes through.
    Middle,
    /// Closes a turn, or is the newest step so far: the line ends at it.
    Last,
}

impl NodeRole {
    pub(super) fn from_ends(starts: bool, ends: bool) -> Self {
        match (starts, ends) {
            (true, true) => Self::Only,
            (true, false) => Self::First,
            (false, false) => Self::Middle,
            (false, true) => Self::Last,
        }
    }

    /// Whether the line comes into the node from above.
    pub fn line_above(self) -> bool {
        matches!(self, Self::Middle | Self::Last)
    }

    /// Whether the line leaves the node downwards.
    pub fn line_below(self) -> bool {
        matches!(self, Self::First | Self::Middle)
    }
}

/// An entry's turn and place on its line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    /// The turn, named by its first entry.
    pub turn: EntryId,
    /// Where the entry sits on the turn's line.
    pub role: NodeRole,
}

/// Block `block` of the item with ordinal `item`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BlockRef {
    pub(super) item: i64,
    pub(super) block: u16,
}

/// Where a text entry's text lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Source {
    /// In a finished agent message.
    Final(BlockRef),
    /// Streaming: the text received so far.
    Live(String),
}

/// A tool call still streaming its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LiveCall {
    pub(super) name: String,
    pub(super) input: String,
    /// The kind the call started with (protocol 1.15).
    pub(super) kind: Option<AgentKind>,
    /// The shared arguments, when the agent knew them at the start (Codex).
    pub(super) canonical: Option<Box<ToolInput>>,
}

/// A tool call and its result as one card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Card {
    /// The `tool_use` block, once its message arrived.
    pub(super) call: Option<BlockRef>,
    /// The call while it streams.
    pub(super) live: Option<Box<LiveCall>>,
    /// Ordinal of the `tool_result` item.
    pub(super) result: Option<i64>,
    /// Tool calls a sub-agent started by this call made so far.
    pub(super) steps: u32,
}

/// What an entry shows, by reference to its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Body {
    User(i64),
    Text(Source),
    Thinking(Source),
    Tool(Card),
    TurnEnd(i64),
    Compacted(i64),
    Unknown(BlockRef),
}

impl Body {
    pub(super) fn is_live(&self) -> bool {
        match self {
            Self::Text(source) | Self::Thinking(source) => matches!(source, Source::Live(_)),
            Self::Tool(card) => card.live.is_some() && card.call.is_none() && card.result.is_none(),
            _ => false,
        }
    }

    /// Whether the entry opens a turn by itself.
    pub(super) fn opens_turn(&self) -> bool {
        matches!(self, Self::User(_) | Self::Compacted(_))
    }

    /// Whether the entry after this one opens a new turn.
    pub(super) fn closes_turn(&self) -> bool {
        matches!(self, Self::TurnEnd(_) | Self::Compacted(_))
    }
}

/// One row of the list as the model keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) id: EntryId,
    pub(super) body: Body,
    pub(super) turn: EntryId,
    pub(super) role: NodeRole,
}

/// A row ready to draw, borrowing its text from the model.
#[derive(Clone, Debug, PartialEq)]
pub enum EntryView<'a> {
    /// What the user sent.
    User {
        /// The text, possibly only its start and end.
        text: &'a str,
        /// Present when `text` is shortened.
        truncated: Option<Truncation>,
        /// Attached pictures, by reference.
        images: &'a [ImageRef],
    },
    /// Visible answer text of the agent, markdown.
    AgentText {
        /// The text so far.
        text: &'a str,
        /// Still growing.
        streaming: bool,
    },
    /// The agent's reasoning.
    Thinking {
        /// The text so far.
        text: &'a str,
        /// Still growing.
        streaming: bool,
    },
    /// A tool call with its result.
    Tool(ToolCard<'a>),
    /// The summary that closes a turn: duration and tokens.
    TurnEnd(&'a TurnSummary),
    /// The agent compacted its context here.
    Compacted,
    /// A block this build does not model.
    Unknown {
        /// The block's wire type.
        wire_type: &'a str,
    },
}

/// A tool call and its result, ready to draw as one card.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCard<'a> {
    /// The call id that links the call and its result.
    pub id: &'a str,
    /// Tool name; `None` when only the result is loaded (its call is on an
    /// older page).
    pub name: Option<&'a str>,
    /// What sort of tool it is, the same for every agent; `None` from an
    /// engine older than protocol 1.15, then the name decides.
    pub kind: Option<AgentKind>,
    /// The arguments that matter for showing the call, in the form shared
    /// by every agent (protocol 1.15).
    pub canonical: Option<&'a ToolInput>,
    /// Arguments, once the call is finished.
    pub input: Option<&'a Value>,
    /// Arguments received so far while the call streams (raw JSON).
    pub partial_input: Option<&'a str>,
    /// The result, once it arrived.
    pub result: Option<ToolOutcome<'a>>,
    /// Tool calls the sub-agent started by this call made so far.
    pub sub_steps: u32,
    /// The call is still streaming.
    pub streaming: bool,
    /// From the call to its result, when both carry a time.
    pub duration_ms: Option<i64>,
}

impl ToolCard<'_> {
    /// The one-line summary of the collapsed card.
    pub fn summary(&self) -> ToolSummary {
        let name = self.name.unwrap_or_default();
        match self.kind {
            Some(kind) => summarize_by_kind(
                kind,
                self.canonical,
                name,
                self.input,
                self.result.as_ref(),
                self.sub_steps,
            ),
            None => summarize(name, self.input, self.result.as_ref(), self.sub_steps),
        }
    }

    /// Whether the tool reported a failure.
    pub fn is_error(&self) -> bool {
        self.result.as_ref().is_some_and(|r| r.is_error)
    }

    /// Whether the call is finished and still waits for its result.
    pub fn is_running(&self) -> bool {
        self.result.is_none()
    }
}

/// The outcome of a tool call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutcome<'a> {
    /// Text output, possibly only its start and end.
    pub content: &'a str,
    /// The tool reported a failure.
    pub is_error: bool,
    /// Present when `content` is shortened; the whole output is read with
    /// `sessions.tool_output`.
    pub truncated: Option<Truncation>,
    /// Pictures the tool returned, by reference.
    pub images: &'a [ImageRef],
}
