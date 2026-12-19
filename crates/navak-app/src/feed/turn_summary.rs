//! What a finished turn did, in one line, and the agent's suggestion of the
//! next message.
//!
//! [`digest`] reads the items of one turn: the `turn_completed` gives the
//! outcome, time, tokens and model requests; the tool calls and results of
//! the main conversation give the number of calls and failures; the
//! arguments of the editing tools give the files changed (`docs/ipc.md`,
//! «Итог хода»). Files a shell command changed are not known to anyone,
//! so they are not counted.
//!
//! [`Suggestions`] keeps the `session.prompt_suggestion`s of sessions. A
//! suggestion belongs to one turn: it is offered only while that turn is the
//! session's latest and no other has started, so a late one, one of another
//! session or one of a turn before never reaches the field. Nothing here
//! sends anything: taking a suggestion only gives its text.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use navak_core::event::{AgentEvent, ContentBlock, FeedItem, TurnOutcome};
use navak_core::model::SessionId;
use serde_json::Value;

/// Tools whose arguments name the file they change.
const EDIT_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// Sessions whose suggestions are kept at once; more push the oldest out.
const KEPT_SESSIONS: usize = 32;

/// What one turn did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnDigest {
    /// Whether the turn ended well.
    pub completed: bool,
    /// Wall-clock time of the turn.
    pub duration_ms: u64,
    /// Every token of the turn, when the agent reported them.
    pub tokens: Option<u64>,
    /// Model requests the turn took, when reported.
    pub requests: Option<u32>,
    /// Tool calls of the main conversation.
    pub tool_calls: u32,
    /// Of them, the ones that failed.
    pub tool_errors: u32,
    /// Distinct files the editing tools changed.
    pub files: u32,
    /// The start of the turn is in history not loaded: the counts are
    /// short.
    pub partial: bool,
}

/// The digest of the turn that `items[end]` (a `turn_completed`) closes.
/// `has_older` says whether history before `items[0]` exists unloaded.
/// `None` when `items[end]` is not the end of a turn.
pub fn digest(items: &[FeedItem], end: usize, has_older: bool) -> Option<TurnDigest> {
    let AgentEvent::TurnCompleted(summary) = &items.get(end)?.event else {
        return None;
    };
    let mut out = TurnDigest {
        completed: matches!(summary.outcome, TurnOutcome::Completed),
        duration_ms: summary.duration_ms,
        tokens: summary
            .usage
            .map(|usage| usage.context_tokens().saturating_add(usage.output_tokens)),
        requests: summary.num_turns,
        ..TurnDigest::default()
    };
    let mut files: HashSet<&str> = HashSet::new();
    let mut reached_start = true;
    for item in items[..end].iter().rev() {
        match &item.event {
            AgentEvent::TurnCompleted(_) | AgentEvent::ContextCompacted => {
                reached_start = false;
                break;
            }
            AgentEvent::AssistantMessage {
                blocks,
                parent_tool_use_id: None,
                ..
            } => {
                for block in blocks {
                    if let ContentBlock::ToolUse { name, input, .. } = block {
                        out.tool_calls = out.tool_calls.saturating_add(1);
                        if EDIT_TOOLS.contains(&name.as_str())
                            && let Some(path) = edited_path(input)
                        {
                            files.insert(path);
                        }
                    }
                }
            }
            AgentEvent::ToolResult {
                is_error: true,
                parent_tool_use_id: None,
                ..
            } => out.tool_errors = out.tool_errors.saturating_add(1),
            _ => {}
        }
    }
    out.files = u32::try_from(files.len()).unwrap_or(u32::MAX);
    out.partial = reached_start && has_older;
    Some(out)
}

fn edited_path(input: &Value) -> Option<&str> {
    ["file_path", "notebook_path"]
        .iter()
        .filter_map(|key| input.get(key).and_then(Value::as_str))
        .find(|path| !path.is_empty())
}

/// The session's latest finished turn, as the loaded items show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatestTurn<'a> {
    /// The record id of the latest `turn_completed`, when it has one.
    pub id: Option<&'a str>,
    /// Whether nothing came after it: no new message, no new turn.
    pub closed: bool,
}

impl<'a> LatestTurn<'a> {
    /// The latest turn of `items`.
    pub fn of(items: &'a [FeedItem]) -> Self {
        for (index, item) in items.iter().enumerate().rev() {
            if let AgentEvent::TurnCompleted(summary) = &item.event {
                return Self {
                    id: summary.id.as_deref(),
                    closed: index + 1 == items.len(),
                };
            }
        }
        Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Held {
    /// The turn it follows.
    turn: Arc<str>,
    text: Arc<str>,
    /// When it came, to push out the oldest.
    order: u64,
}

/// The suggestions of sessions. See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct Suggestions {
    held: HashMap<SessionId, Held>,
    next: u64,
}

impl Suggestions {
    /// Keeps a suggestion that came for `session`. `turn_id` is the turn it
    /// follows, when the engine said; without it the suggestion belongs to
    /// the latest turn of `latest` when that is the shown session's and
    /// closed, and is dropped otherwise. Returns whether it was kept.
    pub fn offer(
        &mut self,
        session: &SessionId,
        text: &str,
        turn_id: Option<&str>,
        latest: Option<LatestTurn<'_>>,
    ) -> bool {
        if text.trim().is_empty() {
            self.held.remove(session);
            return false;
        }
        let turn = match (turn_id, latest) {
            (Some(turn), _) => turn,
            (
                None,
                Some(LatestTurn {
                    id: Some(turn),
                    closed: true,
                }),
            ) => turn,
            _ => {
                self.held.remove(session);
                return false;
            }
        };
        self.next += 1;
        self.held.insert(
            session.clone(),
            Held {
                turn: Arc::from(turn),
                text: Arc::from(text),
                order: self.next,
            },
        );
        if self.held.len() > KEPT_SESSIONS
            && let Some(oldest) = self
                .held
                .iter()
                .min_by_key(|(_, held)| held.order)
                .map(|(id, _)| id.clone())
        {
            self.held.remove(&oldest);
        }
        true
    }

    /// The suggestion to offer for `session` now that its latest turn is
    /// `latest`: only one for that very turn, with no turn after it.
    pub fn current(&self, session: &SessionId, latest: LatestTurn<'_>) -> Option<&Arc<str>> {
        let held = self.held.get(session)?;
        (latest.closed && latest.id == Some(&*held.turn)).then_some(&held.text)
    }

    /// Takes the suggestion of `session` if [`Self::current`] offers it;
    /// it is offered no more.
    pub fn take(&mut self, session: &SessionId, latest: LatestTurn<'_>) -> Option<Arc<str>> {
        let text = self.current(session, latest)?.clone();
        self.held.remove(session);
        Some(text)
    }

    /// Forgets the suggestion of `session`: a new turn began.
    pub fn forget(&mut self, session: &SessionId) {
        self.held.remove(session);
    }

    /// Number of sessions with a suggestion kept.
    pub fn len(&self) -> usize {
        self.held.len()
    }

    /// Whether no suggestion is kept.
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::feed::tests::{answer, call, items, result, turn_end, user};

    fn session(id: &str) -> SessionId {
        SessionId(id.to_owned())
    }

    fn turn_with_edits() -> Vec<FeedItem> {
        items(vec![
            user("u1", "first"),
            call("c0", "t0", "Bash", json!({ "command": "ls" })),
            result("t0", "", false),
            turn_end(Some("end-1")),
            user("u2", "поправь два файла"),
            call("c1", "t1", "Edit", json!({ "file_path": "src/a.rs" })),
            result("t1", "", false),
            call("c2", "t2", "Write", json!({ "file_path": "src/b.rs" })),
            result("t2", "", false),
            call("c3", "t3", "Edit", json!({ "file_path": "src/a.rs" })),
            result("t3", "no match", true),
            call(
                "c4",
                "t4",
                "NotebookEdit",
                json!({ "notebook_path": "n.ipynb" }),
            ),
            result("t4", "", false),
            answer("a", "готово"),
            turn_end(Some("end-2")),
        ])
    }

    #[test]
    fn a_turn_counts_its_own_calls_failures_and_distinct_files() {
        let feed = turn_with_edits();
        let digest = digest(&feed, feed.len() - 1, false).unwrap_or_default();
        assert_eq!(digest.tool_calls, 4);
        assert_eq!(digest.tool_errors, 1);
        assert_eq!(digest.files, 3);
        assert_eq!(digest.duration_ms, 8_400);
        assert_eq!(digest.tokens, Some(330));
        assert_eq!(digest.requests, Some(2));
        assert!(digest.completed);
        assert!(!digest.partial);
    }

    #[test]
    fn the_first_turn_loaded_is_partial_only_when_older_history_exists() {
        let feed = turn_with_edits();
        let first = digest(&feed, 3, false).unwrap_or_default();
        assert_eq!(first.tool_calls, 1);
        assert!(!first.partial);
        assert!(digest(&feed, 3, true).is_some_and(|d| d.partial));
        // The second turn starts after the first one's end: whole.
        assert!(digest(&feed, feed.len() - 1, true).is_some_and(|d| !d.partial));
    }

    #[test]
    fn only_the_end_of_a_turn_has_a_digest() {
        let feed = turn_with_edits();
        assert!(digest(&feed, 0, false).is_none());
        assert!(digest(&feed, 99, false).is_none());
    }

    #[test]
    fn a_suggestion_is_offered_only_for_the_latest_closed_turn_of_its_session() {
        let feed = turn_with_edits();
        let latest = LatestTurn::of(&feed);
        assert_eq!(
            latest,
            LatestTurn {
                id: Some("end-2"),
                closed: true
            }
        );
        let mut suggestions = Suggestions::default();
        assert!(suggestions.offer(&session("a"), "запусти тесты", Some("end-2"), None));
        let offered = suggestions.current(&session("a"), latest);
        assert_eq!(offered.map(|text| &**text), Some("запусти тесты"));
        // Another session never sees it.
        assert!(suggestions.current(&session("b"), latest).is_none());
    }

    #[test]
    fn a_suggestion_of_an_earlier_turn_is_not_offered() {
        let feed = turn_with_edits();
        let mut suggestions = Suggestions::default();
        suggestions.offer(&session("a"), "старое", Some("end-1"), None);
        assert!(
            suggestions
                .current(&session("a"), LatestTurn::of(&feed))
                .is_none()
        );
    }

    #[test]
    fn a_new_message_after_the_turn_withdraws_the_suggestion() {
        let mut feed = turn_with_edits();
        let mut suggestions = Suggestions::default();
        suggestions.offer(&session("a"), "дальше", Some("end-2"), None);
        feed.extend(items(vec![user("u3", "своё")]));
        let latest = LatestTurn::of(&feed);
        assert!(!latest.closed);
        assert!(suggestions.take(&session("a"), latest).is_none());
    }

    #[test]
    fn without_a_turn_id_it_binds_to_the_latest_closed_turn_or_is_dropped() {
        let feed = turn_with_edits();
        let mut suggestions = Suggestions::default();
        assert!(suggestions.offer(&session("a"), "x", None, Some(LatestTurn::of(&feed))));
        assert!(
            suggestions
                .current(&session("a"), LatestTurn::of(&feed))
                .is_some()
        );
        let open = items(vec![user("u", "q")]);
        assert!(!suggestions.offer(&session("a"), "y", None, Some(LatestTurn::of(&open))));
        assert!(!suggestions.offer(&session("b"), "y", None, None));
        assert!(
            suggestions
                .current(&session("a"), LatestTurn::of(&feed))
                .is_none()
        );
    }

    #[test]
    fn a_taken_suggestion_is_gone_and_blank_ones_are_not_kept() {
        let feed = turn_with_edits();
        let latest = LatestTurn::of(&feed);
        let mut suggestions = Suggestions::default();
        assert!(!suggestions.offer(&session("a"), "  \n", Some("end-2"), None));
        suggestions.offer(&session("a"), "дальше", Some("end-2"), None);
        assert!(suggestions.take(&session("a"), latest).is_some());
        assert!(suggestions.take(&session("a"), latest).is_none());
    }

    #[test]
    fn many_sessions_keep_only_the_newest_suggestions() {
        let mut suggestions = Suggestions::default();
        for n in 0..(KEPT_SESSIONS + 5) {
            suggestions.offer(&session(&n.to_string()), "x", Some("t"), None);
        }
        assert_eq!(suggestions.len(), KEPT_SESSIONS);
        let latest = LatestTurn {
            id: Some("t"),
            closed: true,
        };
        assert!(suggestions.current(&session("0"), latest).is_none());
        let newest = (KEPT_SESSIONS + 4).to_string();
        assert!(suggestions.current(&session(&newest), latest).is_some());
    }
}
