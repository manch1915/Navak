//! What fills a session's context, as far as the window can tell.
//!
//! The agent reports one number per model request: the input tokens of the
//! whole context. How they split is not reported, so the split is an
//! estimate from the feed: the text of what the window holds since the last
//! compaction, by kind (conversation, files read, command output, MCP
//! answers), at about four bytes a token. What the feed cannot account for
//! (the agent's instructions, tool definitions, anything older than the
//! page loaded) is the first category. The figures are labelled as an
//! estimate in the card.

use std::collections::HashMap;

use navak_core::event::{AgentEvent, ContentBlock, FeedItem, ToolKind};
use navak_core::model::AgentKind;

/// Bytes of text per token, roughly, for English and code.
const BYTES_PER_TOKEN: u64 = 4;

/// A category of the context, in the order the card lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    /// Instructions, tool definitions and what the feed does not hold.
    System,
    /// Files read, searched and edited.
    Files,
    /// Output of commands.
    Commands,
    /// Answers of MCP tools.
    Mcp,
    /// What the user and the agent wrote.
    Conversation,
}

/// The categories in the card's order.
pub const CATEGORIES: [Category; 5] = [
    Category::System,
    Category::Files,
    Category::Commands,
    Category::Mcp,
    Category::Conversation,
];

/// One category with its share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    /// Which.
    pub category: Category,
    /// Whole percent of the used context; all shares add up to 100.
    pub percent: u8,
}

/// The context of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextUse {
    /// Tokens in the context at the last model request.
    pub used: u64,
    /// The model's context window.
    pub window: u64,
    /// Categories with a share above zero, in [`CATEGORIES`] order.
    pub shares: Vec<Share>,
}

impl ContextUse {
    /// Whole percent of the window used, at most 100.
    pub fn percent(&self) -> u8 {
        if self.window == 0 {
            return 0;
        }
        let percent = self.used.saturating_mul(100) / self.window;
        u8::try_from(percent.min(100)).unwrap_or(100)
    }
}

/// A custom model can report the tokens in a request without identifying
/// its context capacity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionContext {
    Window(ContextUse),
    Tokens(u64),
}

pub(super) fn for_session(
    items: &[FeedItem],
    subscription: Option<AgentKind>,
) -> Option<SessionContext> {
    if let Some(agent @ (AgentKind::Claude | AgentKind::Codex)) = subscription {
        return estimate(items, agent).map(SessionContext::Window);
    }
    items
        .iter()
        .rev()
        .take_while(|item| !matches!(item.event, AgentEvent::SessionStarted(_)))
        .find_map(|item| match &item.event {
            AgentEvent::AssistantMessage {
                parent_tool_use_id: None,
                usage: Some(usage),
                ..
            } => Some(SessionContext::Tokens(usage.context_tokens())),
            _ => None,
        })
}

/// The context window of a model: a million tokens for a model named so,
/// otherwise the agent's usual window.
pub fn window_of(agent: AgentKind, model: Option<&str>) -> u64 {
    let model = model.unwrap_or_default().to_ascii_lowercase();
    if model.contains("[1m]") || model.contains("-1m") {
        return 1_000_000;
    }
    match agent {
        AgentKind::Claude => 200_000,
        // The input part of Codex's window.
        AgentKind::Codex => 272_000,
        // Unknown for another agent: the most common window today.
        AgentKind::Other(_) => 200_000,
    }
}

/// The context of the feed's session; `None` before the agent reported any
/// usage.
pub fn estimate(items: &[FeedItem], agent: AgentKind) -> Option<ContextUse> {
    let mut used = None;
    let mut model: Option<&str> = None;
    let mut kinds: HashMap<&str, Category> = HashMap::new();
    let mut bytes: HashMap<Category, u64> = HashMap::new();
    for item in items {
        match &item.event {
            AgentEvent::SessionStarted(info) => model = Some(info.model.as_str()),
            AgentEvent::ContextCompacted => bytes.clear(),
            AgentEvent::UserMessage { text, .. } => {
                add(&mut bytes, Category::Conversation, text.len() as u64);
            }
            AgentEvent::AssistantMessage {
                blocks,
                parent_tool_use_id: None,
                usage,
                ..
            } => {
                if let Some(usage) = usage {
                    used = Some(usage.context_tokens());
                }
                for block in blocks {
                    match block {
                        ContentBlock::Text { text } | ContentBlock::Thinking { text } => {
                            add(&mut bytes, Category::Conversation, text.len() as u64);
                        }
                        ContentBlock::ToolUse {
                            id,
                            name,
                            input,
                            tool_kind,
                            ..
                        } => {
                            kinds.insert(id.as_str(), category_of(*tool_kind, name));
                            add(
                                &mut bytes,
                                Category::Conversation,
                                input.to_string().len() as u64,
                            );
                        }
                        ContentBlock::Other { .. } => {}
                    }
                }
            }
            AgentEvent::ToolResult {
                tool_use_id,
                content,
                parent_tool_use_id: None,
                truncated,
                tool_kind,
                ..
            } => {
                let size = truncated
                    .as_ref()
                    .map_or(content.len() as u64, |cut| cut.total_bytes);
                // Codex names the kind on the result; Claude Code only on the call.
                let category = match tool_kind {
                    Some(kind) => category_of(Some(*kind), ""),
                    None => kinds
                        .get(tool_use_id.as_str())
                        .copied()
                        .unwrap_or(Category::Conversation),
                };
                add(&mut bytes, category, size);
            }
            _ => {}
        }
    }
    let used = used.filter(|used| *used > 0)?;
    let window = window_of(agent, model).max(used);
    let tokens: Vec<(Category, u64)> = CATEGORIES
        .iter()
        .map(|category| {
            let held = bytes.get(category).copied().unwrap_or(0);
            (*category, held.div_ceil(BYTES_PER_TOKEN))
        })
        .collect();
    Some(ContextUse {
        used,
        window,
        shares: shares(used, &tokens),
    })
}

fn add(bytes: &mut HashMap<Category, u64>, category: Category, size: u64) {
    let slot = bytes.entry(category).or_default();
    *slot = slot.saturating_add(size);
}

/// The category of a tool's answer, by its kind or, from an older engine,
/// by Claude Code's tool name.
pub fn category_of(kind: Option<ToolKind>, name: &str) -> Category {
    match kind {
        Some(ToolKind::Shell) => Category::Commands,
        Some(ToolKind::Read | ToolKind::Edit | ToolKind::Search) => Category::Files,
        Some(ToolKind::Mcp) => Category::Mcp,
        Some(ToolKind::Web | ToolKind::Plan) => Category::Conversation,
        Some(ToolKind::Other) | None => match name {
            "Bash" | "PowerShell" => Category::Commands,
            "Read" | "Edit" | "MultiEdit" | "Write" | "Grep" | "Glob" | "NotebookRead"
            | "NotebookEdit" => Category::Files,
            _ if name.starts_with("mcp__") => Category::Mcp,
            _ => Category::Conversation,
        },
    }
}

/// Shares of `used` tokens: the feed's estimates as they are, what they
/// leave to [`Category::System`]; estimates above `used` (a page that
/// still holds what a compaction dropped) are scaled down to fit. Rounded
/// by largest remainder, so they add up to 100; zero shares are left out.
pub fn shares(used: u64, estimated: &[(Category, u64)]) -> Vec<Share> {
    if used == 0 {
        return Vec::new();
    }
    let known: u64 = estimated
        .iter()
        .filter(|(category, _)| *category != Category::System)
        .map(|(_, tokens)| *tokens)
        .fold(0, u64::saturating_add);
    let (scale_num, scale_den) = if known > used { (used, known) } else { (1, 1) };
    let mut tokens: Vec<(Category, u64)> = CATEGORIES
        .iter()
        .map(|category| {
            let held = estimated
                .iter()
                .find(|(c, _)| c == category)
                .map_or(0, |(_, t)| *t);
            let held = if *category == Category::System {
                0
            } else {
                // u128: tokens times tokens may pass u64.
                (u128::from(held) * u128::from(scale_num) / u128::from(scale_den)) as u64
            };
            (*category, held)
        })
        .collect();
    let counted: u64 = tokens.iter().map(|(_, t)| *t).sum();
    if let Some(system) = tokens.iter_mut().find(|(c, _)| *c == Category::System) {
        system.1 = used.saturating_sub(counted);
    }
    // Largest remainder over the hundredths.
    let mut parts: Vec<(Category, u64, u64)> = tokens
        .iter()
        .map(|(category, t)| {
            let exact = u128::from(*t) * 100;
            let whole = (exact / u128::from(used)) as u64;
            let rest = (exact % u128::from(used)) as u64;
            (*category, whole, rest)
        })
        .collect();
    let given: u64 = parts.iter().map(|(_, whole, _)| *whole).sum();
    let mut left = 100u64.saturating_sub(given);
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(parts[i].2));
    for i in order {
        if left == 0 {
            break;
        }
        if parts[i].2 > 0 {
            parts[i].1 += 1;
            left -= 1;
        }
    }
    parts
        .into_iter()
        .filter(|(_, whole, _)| *whole > 0)
        .map(|(category, whole, _)| Share {
            category,
            percent: u8::try_from(whole).unwrap_or(100),
        })
        .collect()
}
