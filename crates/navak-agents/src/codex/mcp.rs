//! The MCP servers a Codex thread has (`mcpServerStatus/list`).
//!
//! Only server names are read. Codex's answer also carries addresses,
//! tools and server descriptions of the user's own servers; none of that is
//! kept, and the names themselves are for counting, not for logs.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::connection::Requester;
use crate::{Error, Result};

/// Pages read at most: the answer is paged by Codex, this only stops a
/// server that never ends it.
const MAX_PAGES: usize = 16;

/// Names kept at most, across pages.
const MAX_SERVERS: usize = 1000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListAnswer {
    #[serde(default)]
    data: Vec<Entry>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Entry {
    #[serde(default)]
    name: String,
}

/// The server names of one `mcpServerStatus/list` answer and the cursor of
/// the next page.
///
/// # Errors
/// [`Error::Unsupported`] when the answer is not a list of servers.
pub fn server_names_of(answer: Value) -> Result<(Vec<String>, Option<String>)> {
    let answer: ListAnswer = serde_json::from_value(answer)
        .map_err(|_| Error::Unsupported("the answer is not a list of MCP servers"))?;
    let names = answer
        .data
        .into_iter()
        .map(|entry| entry.name)
        .filter(|name| !name.is_empty())
        .collect();
    Ok((
        names,
        answer.next_cursor.filter(|cursor| !cursor.is_empty()),
    ))
}

/// The names of every MCP server `thread` has, the user's own and those
/// given with `-c` alike. Codex answers once the servers have started (or
/// failed to), so this may take as long as the slowest server's start;
/// `timeout` bounds each page.
///
/// # Errors
/// What the request fails with, or [`Error::Unsupported`] for an answer
/// that is not a list of servers.
pub async fn list_server_names(
    requester: &Requester,
    thread: &str,
    timeout: Duration,
) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut params = json!({ "threadId": thread, "detail": "toolsAndAuthOnly" });
        if let (Some(cursor), Some(object)) = (&cursor, params.as_object_mut()) {
            object.insert("cursor".to_owned(), json!(cursor));
        }
        let answer = requester
            .request("mcpServerStatus/list", params, timeout)
            .await?;
        let (page, next) = server_names_of(answer)?;
        names.extend(page);
        names.truncate(MAX_SERVERS);
        match next {
            Some(next) if names.len() < MAX_SERVERS && cursor.as_deref() != Some(&next) => {
                cursor = Some(next);
            }
            _ => break,
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_without_a_list_should_be_refused() {
        assert!(server_names_of(json!({"data": 3})).is_err());
    }

    #[test]
    fn names_and_cursor_should_be_read_and_empty_ones_dropped() {
        let (names, next) = server_names_of(json!({
            "data": [{"name": "a", "tools": {}}, {"name": ""}, {"name": "b"}],
            "nextCursor": "c2"
        }))
        .unwrap();

        assert_eq!(
            (names, next),
            (vec!["a".to_owned(), "b".to_owned()], Some("c2".to_owned()))
        );
    }
}
