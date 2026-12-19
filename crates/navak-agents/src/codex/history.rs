//! A thread's history and the list of threads, asked of `codex app-server`.
//!
//! Codex keeps its threads itself (rollout files and a state database under
//! its home folder) and documents the files as an implementation detail, so
//! Navak reads them through the server: `thread/items/list` for the pages of
//! a session's feed and `thread/list` to find threads. A live session asks
//! its own process; a sleeping one asks a short-lived process (the caller
//! starts it).
//!
//! A page's items come from [`Translator::saved_item`], the same translation
//! a live turn's items get, so an item read here and one received live have
//! the same key. Turn ends are not in the item list; like Claude Code in
//! `-p` mode, a session's finished turn shows its end only live.

use std::time::Duration;

use navak_core::event::FeedItem;
use serde::Deserialize;
use serde_json::{Value, json};

use super::connection::Requester;
use super::parse::Translator;
use crate::{Error, Result};

/// Longest cursor Navak passes back to Codex, in bytes.
pub const MAX_CURSOR_BYTES: usize = 1024;

/// Threads one [`list_threads`] call asks for at most.
pub const MAX_THREADS_PER_PAGE: usize = 100;

/// What page of a thread's feed to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageQuery {
    /// The thread.
    pub thread_id: String,
    /// The `next_cursor` of the newer page; `None` for the newest.
    pub cursor: Option<String>,
    /// Feed items wanted at most.
    pub limit: usize,
}

/// One page of a thread's feed, oldest first.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// The items.
    pub items: Vec<FeedItem>,
    /// Where the older page starts; `None` at the start of the thread.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemsPage {
    #[serde(default)]
    data: Vec<ItemEntry>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemEntry {
    item: Value,
    #[serde(default)]
    started_at_ms: Option<i64>,
    #[serde(default)]
    completed_at_ms: Option<i64>,
}

/// Whether `cursor` can be passed back to Codex: printable ASCII within
/// [`MAX_CURSOR_BYTES`].
pub fn is_cursor(cursor: &str) -> bool {
    !cursor.is_empty()
        && cursor.len() <= MAX_CURSOR_BYTES
        && cursor.bytes().all(|b| b.is_ascii_graphic())
}

/// The `thread/items/list` parameters of `query`. A Codex item gives at most
/// two feed items (a tool call and its result), so half the limit of Codex
/// items keeps the page within `limit`.
pub fn page_params(query: &PageQuery) -> Value {
    let items = query.limit.div_ceil(2).max(1);
    let mut params = json!({
        "threadId": query.thread_id,
        "limit": items,
        "sortDirection": "desc",
    });
    if let (Some(cursor), Some(object)) = (&query.cursor, params.as_object_mut()) {
        object.insert("cursor".to_owned(), json!(cursor));
    }
    params
}

/// The feed page of a `thread/items/list` answer (newest first, as asked).
///
/// # Errors
/// [`Error::Unsupported`] when the answer is not a page of items, or names
/// an older page by a cursor that cannot be passed back to Codex.
pub fn page_of(answer: Value) -> Result<Page> {
    let page: ItemsPage = serde_json::from_value(answer)
        .map_err(|_| Error::Unsupported("the answer is not a page of items"))?;
    if page
        .next_cursor
        .as_deref()
        .is_some_and(|cursor| !is_cursor(cursor))
    {
        // Without the cursor the page would read as the start of the
        // thread, hiding every older page.
        return Err(Error::Unsupported(
            "Codex gave a continuation that cannot be handed back",
        ));
    }
    let mut items = Vec::new();
    for entry in page.data.into_iter().rev() {
        let at = entry.completed_at_ms.or(entry.started_at_ms);
        items.extend(
            Translator::saved_item(entry.item)
                .into_iter()
                .map(|event| FeedItem {
                    at,
                    seq: None,
                    event,
                }),
        );
    }
    Ok(Page {
        items,
        next_cursor: page.next_cursor,
    })
}

/// Reads one page of a thread's feed.
///
/// # Errors
/// [`Error::InvalidOptions`] for a cursor Navak would not pass on; as
/// [`Requester::request`] otherwise (an unknown thread is [`Error::Rpc`]).
pub async fn read_page(
    requester: &Requester,
    query: &PageQuery,
    timeout: Duration,
) -> Result<Page> {
    if query
        .cursor
        .as_deref()
        .is_some_and(|cursor| !is_cursor(cursor))
    {
        return Err(Error::InvalidOptions(
            "not a cursor of a Codex history page",
        ));
    }
    let answer = requester
        .request("thread/items/list", page_params(query), timeout)
        .await?;
    page_of(answer)
}

/// What threads to look for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadQuery {
    /// Only threads started in this folder (exact path).
    pub cwd: Option<String>,
    /// Only threads whose title contains this text.
    pub search: Option<String>,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Threads wanted, up to [`MAX_THREADS_PER_PAGE`].
    pub limit: usize,
}

/// One thread Codex keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadInfo {
    /// The thread id, what `thread/resume` takes.
    pub id: String,
    /// Usually the first user message.
    pub preview: String,
    /// The folder it was started in.
    pub cwd: Option<String>,
    /// The model it last ran on.
    pub model: Option<String>,
    /// When it was created, Unix seconds.
    pub created_at: i64,
    /// When it last changed, Unix seconds.
    pub updated_at: i64,
}

/// A page of threads, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPage {
    /// The threads.
    pub threads: Vec<ThreadInfo>,
    /// Where the next page starts.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadsAnswer {
    #[serde(default)]
    data: Vec<ThreadEntry>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadEntry {
    id: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
}

/// The `thread/list` parameters of `query`.
pub fn threads_params(query: &ThreadQuery) -> Value {
    let mut params = json!({
        "limit": query.limit.clamp(1, MAX_THREADS_PER_PAGE),
        "sortKey": "updated_at",
    });
    if let Some(object) = params.as_object_mut() {
        if let Some(cwd) = &query.cwd {
            object.insert("cwd".to_owned(), json!(cwd));
        }
        if let Some(search) = &query.search {
            object.insert("searchTerm".to_owned(), json!(search));
        }
        if let Some(cursor) = &query.cursor {
            object.insert("cursor".to_owned(), json!(cursor));
        }
    }
    params
}

/// The threads of a `thread/list` answer.
///
/// # Errors
/// [`Error::Unsupported`] when the answer is not a list of threads, or names
/// the next one by a cursor that cannot be passed back to Codex.
pub fn threads_of(answer: Value) -> Result<ThreadPage> {
    let answer: ThreadsAnswer = serde_json::from_value(answer)
        .map_err(|_| Error::Unsupported("the answer is not a list of threads"))?;
    if answer
        .next_cursor
        .as_deref()
        .is_some_and(|cursor| !is_cursor(cursor))
    {
        return Err(Error::Unsupported(
            "Codex gave a continuation that cannot be handed back",
        ));
    }
    Ok(ThreadPage {
        threads: answer
            .data
            .into_iter()
            .map(|entry| ThreadInfo {
                id: entry.id,
                preview: entry.preview,
                cwd: entry.cwd,
                model: entry.model,
                created_at: entry.created_at,
                updated_at: entry.updated_at,
            })
            .collect(),
        next_cursor: answer.next_cursor,
    })
}

/// Lists the threads Codex keeps (`thread/list`), most recently changed first.
///
/// # Errors
/// [`Error::InvalidOptions`] for a cursor Navak would not pass on; as
/// [`Requester::request`] otherwise.
pub async fn list_threads(
    requester: &Requester,
    query: &ThreadQuery,
    timeout: Duration,
) -> Result<ThreadPage> {
    if query
        .cursor
        .as_deref()
        .is_some_and(|cursor| !is_cursor(cursor))
    {
        return Err(Error::InvalidOptions("not a cursor of a Codex thread list"));
    }
    let answer = requester
        .request("thread/list", threads_params(query), timeout)
        .await?;
    threads_of(answer)
}

/// Removes a thread from Codex's history (`thread/delete`).
///
/// # Errors
/// As [`Requester::request`].
pub async fn delete_thread(
    requester: &Requester,
    thread_id: &str,
    timeout: Duration,
) -> Result<()> {
    requester
        .request("thread/delete", json!({ "threadId": thread_id }), timeout)
        .await
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::event::{AgentEvent, ContentBlock};

    #[test]
    fn a_page_should_turn_items_into_feed_items_oldest_first() {
        let answer = json!({
            "data": [
                {"turnId": "t1", "item": {"type": "agentMessage", "id": "msg_2", "text": "done"},
                 "startedAtMs": 20, "completedAtMs": 21},
                {"turnId": "t1", "item": {"type": "commandExecution", "id": "exec-1",
                    "command": "echo hi", "cwd": "C:\\w", "status": "completed",
                    "exitCode": 0, "aggregatedOutput": "hi"},
                 "startedAtMs": 10, "completedAtMs": 11},
                {"turnId": "t1", "item": {"type": "userMessage", "id": "u-1",
                    "content": [{"type": "text", "text": "hello"}]},
                 "startedAtMs": 5, "completedAtMs": null},
                {"turnId": "t1", "item": {"type": "plan", "id": "p-1"},
                 "startedAtMs": 6, "completedAtMs": 6}
            ],
            "nextCursor": "abc=="
        });

        let page = page_of(answer).unwrap();

        let keys: Vec<_> = page
            .items
            .iter()
            .map(|item| (item.at, item.event.item_key()))
            .collect();
        assert_eq!(
            keys,
            [
                (Some(5), Some("m:u-1".to_owned())),
                (Some(11), Some("m:exec-1".to_owned())),
                (Some(11), Some("r:exec-1".to_owned())),
                (Some(21), Some("m:msg_2".to_owned())),
            ]
        );
        assert!(matches!(
            &page.items[3].event,
            AgentEvent::AssistantMessage { blocks, .. }
                if blocks == &[ContentBlock::Text { text: "done".to_owned() }]
        ));
        assert_eq!(page.next_cursor.as_deref(), Some("abc=="));
    }

    #[test]
    fn page_params_should_ask_newest_first_within_the_limit() {
        let query = PageQuery {
            thread_id: "th".to_owned(),
            cursor: Some("c1".to_owned()),
            limit: 201,
        };
        assert_eq!(
            page_params(&query),
            json!({"threadId": "th", "limit": 101, "sortDirection": "desc", "cursor": "c1"})
        );
    }

    #[test]
    fn a_cursor_with_spaces_or_too_long_should_not_be_passed_on() {
        assert!(is_cursor("eyJ0IjoxfQ=="));
        assert!(!is_cursor(""));
        assert!(!is_cursor("a b"));
        assert!(!is_cursor(&"x".repeat(MAX_CURSOR_BYTES + 1)));
    }

    #[test]
    fn a_continuation_that_cannot_be_handed_back_should_fail_the_page_not_end_the_feed() {
        let long = "x".repeat(MAX_CURSOR_BYTES + 1);
        for cursor in ["has space", long.as_str()] {
            let page = page_of(json!({"data": [], "nextCursor": cursor}));

            assert!(
                matches!(page, Err(Error::Unsupported(_))),
                "older pages hidden behind {cursor:.20}: {page:?}"
            );
        }
        let last = page_of(json!({"data": [], "nextCursor": null})).unwrap();
        assert_eq!(last.next_cursor, None);
    }

    #[test]
    fn threads_should_be_read_from_a_list_answer() {
        let answer = json!({"data": [{"id": "019a", "preview": "fix it", "cwd": "C:\\w",
            "model": "m", "createdAt": 1, "updatedAt": 2, "status": {"type": "notLoaded"}}],
            "nextCursor": null, "readStates": null, "backwardsCursor": null});
        let page = threads_of(answer).unwrap();
        assert_eq!(page.threads.len(), 1);
        assert_eq!(page.threads[0].preview, "fix it");
        assert_eq!(
            threads_params(&ThreadQuery {
                cwd: Some("C:\\w".to_owned()),
                limit: 500,
                ..ThreadQuery::default()
            }),
            json!({"limit": 100, "sortKey": "updated_at", "cwd": "C:\\w"})
        );
    }
}
