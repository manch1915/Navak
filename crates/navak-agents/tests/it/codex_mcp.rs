//! The MCP servers of a Codex thread (`mcpServerStatus/list`), read from a
//! real, sanitized recording (`mcp_status.jsonl`, made by `record.py` with
//! Codex 0.173.0 in a Codex home of its own: two made-up servers of "the
//! user" in its `config.toml` and one given with `-c`, as Navak gives its
//! gateway's servers), and through the connection page by page.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use navak_agents::codex::mcp::{list_server_names, server_names_of};
use navak_agents::codex::{Connection, Incoming, RpcId, classify};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const WAIT: Duration = Duration::from_secs(5);

/// The result of our request `id` in a recording.
fn result(name: &str, id: i64) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codex")
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .lines()
        .map(|line| classify(line).unwrap())
        .find_map(|message| match message {
            Incoming::Response { id: got, result } if got == RpcId::Number(id) => Some(result),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name}: no answer to request {id}"))
}

#[test]
fn the_recorded_list_should_name_the_users_servers_and_the_one_given_with_c() {
    let (mut names, next) = server_names_of(result("mcp_status", 3)).unwrap();
    names.sort();

    assert_eq!(names, ["navak_docs", "user_docs", "user_tool"]);
    assert_eq!(next, None);
}

/// Answers `mcpServerStatus/list` with the recorded servers, one per page,
/// and returns the requests it got.
async fn serve_pages(
    server_in: tokio::io::DuplexStream,
    mut server_out: tokio::io::DuplexStream,
    pages: Vec<Value>,
) -> Vec<Value> {
    let mut input = BufReader::new(server_in);
    let mut asked = Vec::new();
    for (n, entry) in pages.iter().enumerate() {
        let mut line = String::new();
        tokio::time::timeout(WAIT, input.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let next = (n + 1 < pages.len()).then(|| format!("page{}", n + 1));
        let answer = json!({
            "id": request["id"],
            "result": { "data": [entry], "nextCursor": next }
        });
        asked.push(request);
        server_out
            .write_all(format!("{answer}\n").as_bytes())
            .await
            .unwrap();
    }
    asked
}

#[tokio::test]
async fn every_page_of_the_list_should_be_read_for_the_thread() {
    let recorded = result("mcp_status", 3)["data"].as_array().unwrap().clone();
    let (client_in, server_in) = tokio::io::duplex(1 << 16);
    let (server_out, client_out) = tokio::io::duplex(1 << 16);
    let (connection, _outputs) = Connection::start(client_in, client_out, 1 << 20);
    let server = tokio::spawn(serve_pages(server_in, server_out, recorded));

    let names = list_server_names(&connection.requester(), "thread-1", WAIT)
        .await
        .unwrap();
    let asked = server.await.unwrap();

    assert_eq!(names, ["navak_docs", "user_docs", "user_tool"]);
    let cursors: Vec<Option<&str>> = asked
        .iter()
        .map(|request| request["params"]["cursor"].as_str())
        .collect();
    assert_eq!(cursors, [None, Some("page1"), Some("page2")]);
    assert!(
        asked
            .iter()
            .all(|request| request["method"] == "mcpServerStatus/list"
                && request["params"]["threadId"] == "thread-1"),
        "{asked:?}"
    );
}
