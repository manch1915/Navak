//! The fake API over real HTTP: scripts, key checks, faults, the log and the proxy.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::Duration;

use navak_fake_llm::{
    FakeLlm, Fault, KeyCheck, KeyHeader, Options, ProxyOptions, RecordingProxy, ReplyKind,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const KEY: &str = "test-key-7f3a9c";

/// A raw HTTP/1.1 exchange: status, lower-cased headers and the body as read
/// until the server closed (a cut stream returns what arrived).
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: &Value,
) -> Reply {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n",
        body.len()
    );
    if let Some(auth) = auth {
        request.push_str(auth);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(&body);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw)).await;
    assert!(read.is_ok(), "the server did not finish the reply");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.contains("chunked"));
    let body = if chunked {
        unchunk(rest)
    } else {
        rest.to_owned()
    };
    Reply {
        status,
        headers,
        body,
    }
}

/// The data of a chunked body, as far as it goes.
fn unchunk(mut rest: &str) -> String {
    let mut out = String::new();
    while let Some((size, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 || after.len() < size {
            out.push_str(&after[..after.len().min(size)]);
            break;
        }
        out.push_str(&after[..size]);
        rest = after[size..].trim_start_matches("\r\n");
    }
    out
}

fn bearer() -> Option<&'static str> {
    Some("authorization: Bearer test-key-7f3a9c")
}

fn options() -> Options {
    Options {
        key: Some(KEY.to_owned()),
        command: Some("echo hi".to_owned()),
        ..Options::default()
    }
}

fn messages_request(stream: bool) -> Value {
    json!({
        "model": "fake-model",
        "stream": stream,
        "tools": [{ "name": "Bash", "input_schema": {} }],
        "messages": [{ "role": "user", "content": "run it" }],
    })
}

/// The `data:` payloads of a server-sent event stream.
fn events(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

#[tokio::test]
async fn messages_stream_calls_the_tool_when_it_is_offered() {
    let server = FakeLlm::start(options()).await.unwrap();
    let reply = send(
        server.addr(),
        "POST",
        "/v1/messages",
        bearer(),
        &messages_request(true),
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("text/event-stream"));
    let events = events(&reply.body);
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert_eq!(events[1]["content_block"]["name"], "Bash");
    let input: Value =
        serde_json::from_str(events[3]["delta"]["partial_json"].as_str().unwrap()).unwrap();
    assert_eq!(input["command"], "echo hi");
    assert_eq!(events[5]["delta"]["stop_reason"], "tool_use");
}

#[tokio::test]
async fn messages_answer_the_tool_result_with_the_final_text() {
    let server = FakeLlm::start(options()).await.unwrap();
    let request = json!({
        "model": "fake-model",
        "stream": false,
        "tools": [{ "name": "Bash" }],
        "messages": [
            { "role": "user", "content": "run it" },
            { "role": "assistant", "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": {} }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "hi" }] },
        ],
    });
    let reply = send(server.addr(), "POST", "/v1/messages", bearer(), &request).await;
    assert_eq!(reply.status, 200);
    let message = reply.json();
    assert_eq!(message["content"][0]["text"], "fake done");
    assert_eq!(message["stop_reason"], "end_turn");
    let log = server.requests();
    assert_eq!(log[0].reply, ReplyKind::FinalText);
    assert_eq!(log[0].tool_output.as_deref(), Some("hi"));
}

#[tokio::test]
async fn without_the_tool_the_reply_is_plain_text() {
    let server = FakeLlm::start(options()).await.unwrap();
    let request = json!({ "model": "m", "messages": [{ "role": "user", "content": "hi" }] });
    let reply = send(server.addr(), "POST", "/v1/messages", bearer(), &request).await;
    assert_eq!(reply.json()["content"][0]["text"], "fake reply");
}

#[tokio::test]
async fn tool_calls_stop_after_the_limit() {
    let server = FakeLlm::start(Options {
        max_tool_calls: 1,
        ..options()
    })
    .await
    .unwrap();
    for _ in 0..2 {
        send(
            server.addr(),
            "POST",
            "/v1/messages",
            bearer(),
            &messages_request(false),
        )
        .await;
    }
    let replies: Vec<ReplyKind> = server.requests().into_iter().map(|r| r.reply).collect();
    assert_eq!(replies, [ReplyKind::ToolCall, ReplyKind::Text]);
}

#[tokio::test]
async fn a_wrong_or_missing_key_gets_401() {
    let server = FakeLlm::start(options()).await.unwrap();
    let wrong = send(
        server.addr(),
        "POST",
        "/v1/messages",
        Some("x-api-key: other"),
        &messages_request(false),
    )
    .await;
    let missing = send(
        server.addr(),
        "POST",
        "/v1/messages",
        None,
        &messages_request(false),
    )
    .await;
    assert_eq!(wrong.status, 401);
    assert_eq!(wrong.json()["error"]["type"], "authentication_error");
    assert_eq!(missing.status, 401);
    let checks: Vec<KeyCheck> = server.requests().into_iter().map(|r| r.key).collect();
    assert_eq!(checks, [KeyCheck::Mismatched, KeyCheck::Missing]);
}

#[tokio::test]
async fn the_key_in_x_api_key_is_accepted() {
    let server = FakeLlm::start(options()).await.unwrap();
    let reply = send(
        server.addr(),
        "POST",
        "/v1/messages",
        Some("x-api-key: test-key-7f3a9c"),
        &messages_request(false),
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(
        server.requests()[0].key,
        KeyCheck::Matched(KeyHeader::XApiKey)
    );
}

#[tokio::test]
async fn the_key_or_a_watched_secret_in_the_body_is_reported_and_masked() {
    let server = FakeLlm::start(Options {
        watch: vec![("hook".to_owned(), "hook-secret-1".to_owned())],
        record_bodies: true,
        ..options()
    })
    .await
    .unwrap();
    let request = json!({
        "model": "fake-model",
        "messages": [
            { "role": "user", "content": "x" },
            { "role": "assistant", "content": [{ "type": "tool_use", "id": "t", "name": "Bash", "input": {} }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t",
              "content": "TOKEN=test-key-7f3a9c HOOK=hook-secret-1" }] },
        ],
    });
    send(server.addr(), "POST", "/v1/messages", bearer(), &request).await;
    let record = &server.requests()[0];
    assert!(record.key_elsewhere);
    assert_eq!(record.leaked, ["hook"]);
    assert_eq!(
        record.tool_output.as_deref(),
        Some("TOKEN=<key> HOOK=<hook>")
    );
    let body = record.body.as_deref().unwrap();
    assert!(
        !body.contains(KEY) && !body.contains("hook-secret-1"),
        "{body}"
    );
}

#[tokio::test]
async fn a_key_in_the_query_is_reported_and_masked_in_the_logged_path() {
    let server = FakeLlm::start(options()).await.unwrap();
    send(
        server.addr(),
        "GET",
        "/v1/models?api_key=test-key-7f3a9c",
        bearer(),
        &Value::Null,
    )
    .await;
    let record = &server.requests()[0];
    assert_eq!(record.path, "/v1/models?api_key=<key>");
    assert!(
        record.key_elsewhere,
        "a key in the URL must count as a leak"
    );
}

#[tokio::test]
async fn the_log_holds_headers_with_the_key_masked() {
    let server = FakeLlm::start(options()).await.unwrap();
    send(
        server.addr(),
        "POST",
        "/v1/messages",
        bearer(),
        &messages_request(false),
    )
    .await;
    let record = &server.requests()[0];
    assert!(
        record
            .header_names
            .iter()
            .any(|name| name == "authorization")
    );
    assert_eq!(record.key, KeyCheck::Matched(KeyHeader::Bearer));
    assert!(!record.key_elsewhere);
    assert!(
        record
            .headers
            .contains(&("authorization".to_owned(), "Bearer <key>".to_owned()))
    );
    assert!(record.body_complete);
    assert_eq!(
        record.body_len,
        messages_request(false).to_string().len() as u64
    );
    let shown = format!("{record:?}");
    assert!(!shown.contains(KEY), "{shown}");
}

#[tokio::test]
async fn count_tokens_and_models_answer() {
    let server = FakeLlm::start(Options {
        models: vec!["m-1".to_owned(), "m-2".to_owned()],
        ..options()
    })
    .await
    .unwrap();
    let count = send(
        server.addr(),
        "POST",
        "/v1/messages/count_tokens",
        bearer(),
        &json!({ "model": "m-1", "messages": [] }),
    )
    .await;
    assert!(count.json()["input_tokens"].as_u64().unwrap() > 0);
    for path in ["/v1/models", "/models"] {
        let models = send(server.addr(), "GET", path, bearer(), &Value::Null).await;
        let listed = models.json();
        let ids: Vec<&str> = listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["m-1", "m-2"], "{path}");
    }
}

#[tokio::test]
async fn an_unknown_model_gets_404() {
    let server = FakeLlm::start(Options {
        models: vec!["m-1".to_owned()],
        ..options()
    })
    .await
    .unwrap();
    let reply = send(
        server.addr(),
        "POST",
        "/v1/messages",
        bearer(),
        &messages_request(false),
    )
    .await;
    assert_eq!(reply.status, 404);
    assert_eq!(reply.json()["error"]["type"], "not_found_error");
}

#[tokio::test]
async fn faults_replace_replies_and_count_down() {
    let server = FakeLlm::start(options()).await.unwrap();
    let cases = [
        (Fault::Unauthorized, 401),
        (Fault::ModelNotFound, 404),
        (
            Fault::RateLimited {
                retry_after: Some(7),
            },
            429,
        ),
        (Fault::RateLimited { retry_after: None }, 429),
        (Fault::Unavailable, 503),
        (
            Fault::Redirect {
                location: "http://127.0.0.2:9/v1/messages".to_owned(),
            },
            302,
        ),
    ];
    for (fault, status) in cases {
        server.set_fault(fault.clone(), Some(1));
        let reply = send(
            server.addr(),
            "POST",
            "/v1/messages",
            bearer(),
            &messages_request(false),
        )
        .await;
        assert_eq!(reply.status, status, "{fault:?}");
        match fault {
            Fault::RateLimited {
                retry_after: Some(_),
            } => {
                assert_eq!(reply.header("retry-after"), Some("7"));
            }
            Fault::RateLimited { retry_after: None } => {
                assert_eq!(reply.header("retry-after"), None)
            }
            Fault::Redirect { location } => {
                assert_eq!(reply.header("location"), Some(location.as_str()));
            }
            _ => {}
        }
    }
    let after = send(
        server.addr(),
        "POST",
        "/v1/messages",
        bearer(),
        &messages_request(false),
    )
    .await;
    assert_eq!(after.status, 200, "a fault for one request must not stay");
}

#[tokio::test]
async fn a_cut_stream_ends_without_its_final_events() {
    let server = FakeLlm::start(options()).await.unwrap();
    server.set_fault(Fault::CutStream, None);
    let reply = send(
        server.addr(),
        "POST",
        "/v1/messages",
        bearer(),
        &messages_request(true),
    )
    .await;
    assert_eq!(reply.status, 200);
    assert!(reply.body.contains("message_start"), "{}", reply.body);
    assert!(!reply.body.contains("message_stop"), "{}", reply.body);
    let responses = send(
        server.addr(),
        "POST",
        "/responses",
        bearer(),
        &json!({ "model": "m", "stream": true, "input": [] }),
    )
    .await;
    assert!(responses.body.contains("response.created"));
    assert!(!responses.body.contains("response.completed"));
}

#[tokio::test]
async fn responses_stream_calls_the_shell_tool_and_then_finishes() {
    let server = FakeLlm::start(options()).await.unwrap();
    let tools = json!([{
        "type": "function",
        "name": "shell_command",
        "parameters": { "type": "object", "properties": { "command": { "type": "string" } } },
    }]);
    for path in ["/responses", "/v1/responses"] {
        let request = json!({
            "model": "fake-model",
            "stream": true,
            "tools": tools,
            "input": [{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "go" }] }],
        });
        let reply = send(server.addr(), "POST", path, bearer(), &request).await;
        assert_eq!(reply.status, 200, "{path}");
        let events = events(&reply.body);
        let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            [
                "response.created",
                "response.in_progress",
                "response.output_item.added",
                "response.function_call_arguments.delta",
                "response.function_call_arguments.done",
                "response.output_item.done",
                "response.completed"
            ],
            "{path}"
        );
        let item = &events[5]["item"];
        assert_eq!(item["type"], "function_call");
        assert_eq!(item["name"], "shell_command");
        let arguments: Value = serde_json::from_str(item["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(arguments["command"], "echo hi");
        let numbers: Vec<u64> = events
            .iter()
            .map(|e| e["sequence_number"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, (0..7).collect::<Vec<_>>());
        assert!(
            events[6]["response"]["usage"]["total_tokens"]
                .as_u64()
                .unwrap()
                > 0
        );
    }
    let answer = json!({
        "model": "fake-model",
        "stream": true,
        "tools": tools,
        "input": [
            { "type": "message", "role": "user", "content": [] },
            { "type": "function_call", "call_id": "c1", "name": "shell_command", "arguments": "{}" },
            { "type": "function_call_output", "call_id": "c1", "output": "hi" },
        ],
    });
    let reply = send(server.addr(), "POST", "/responses", bearer(), &answer).await;
    let events = events(&reply.body);
    let done = events
        .iter()
        .find(|e| e["type"] == "response.output_text.done")
        .unwrap();
    assert_eq!(done["text"], "fake done");
}

#[tokio::test]
async fn responses_errors_use_the_openai_shape() {
    let server = FakeLlm::start(options()).await.unwrap();
    let reply = send(
        server.addr(),
        "POST",
        "/responses",
        None,
        &json!({ "model": "m" }),
    )
    .await;
    assert_eq!(reply.status, 401);
    assert_eq!(reply.json()["error"]["code"], "invalid_api_key");
}

#[tokio::test]
async fn the_proxy_records_and_refuses_foreign_hosts() {
    let proxy = RecordingProxy::start(ProxyOptions {
        tunnel_loopback: true,
    })
    .await
    .unwrap();
    let addr: SocketAddr = proxy.url().trim_start_matches("http://").parse().unwrap();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"CONNECT api.anthropic.com:443 HTTP/1.1\r\nhost: api.anthropic.com:443\r\n\r\n")
        .await
        .unwrap();
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains(" 403 "));
    let plain = send(addr, "GET", "http://example.com/x", None, &Value::Null).await;
    assert_eq!(plain.status, 403);
    let log = proxy.requests();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].target, "api.anthropic.com:443");
    assert!(!log[0].allowed);
    assert_eq!(log[1].target, "example.com:80");
}

#[tokio::test]
async fn the_proxy_tunnels_to_loopback() {
    let server = FakeLlm::start(options()).await.unwrap();
    let proxy = RecordingProxy::start(ProxyOptions {
        tunnel_loopback: true,
    })
    .await
    .unwrap();
    let addr: SocketAddr = proxy.url().trim_start_matches("http://").parse().unwrap();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let connect = format!("CONNECT {0} HTTP/1.1\r\nhost: {0}\r\n\r\n", server.addr());
    stream.write_all(connect.as_bytes()).await.unwrap();
    let mut buf = [0u8; 256];
    let n = stream.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains(" 200 "));
    stream
        .write_all(b"GET /v1/models HTTP/1.1\r\nhost: x\r\nconnection: close\r\nauthorization: Bearer test-key-7f3a9c\r\n\r\n")
        .await
        .unwrap();
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut rest)).await;
    assert!(String::from_utf8_lossy(&rest).contains("fake-model"));
    assert!(proxy.requests()[0].allowed);
}

#[tokio::test]
async fn a_paced_stream_sends_its_events_apart_and_counts_them() {
    let server = FakeLlm::start(options()).await.unwrap();
    server.set_fault(
        Fault::Paced {
            events: 3,
            pause: Duration::from_millis(20),
            pad: 300,
        },
        Some(1),
    );
    let started = std::time::Instant::now();
    let reply = send(
        server.addr(),
        "POST",
        "/v1/messages",
        bearer(),
        &messages_request(true),
    )
    .await;
    assert!(started.elapsed() >= Duration::from_millis(80));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("text/event-stream"));
    let events = events(&reply.body);
    let kinds: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["message_start", "ping", "ping", "ping", "message_stop"]
    );
    let ping = reply
        .body
        .split(
            "

",
        )
        .nth(1)
        .unwrap();
    assert!(ping.len() + 2 >= 300, "{}", ping.len());
    let stats = server.streams();
    assert_eq!(stats.events_sent, 5);
    assert_eq!((stats.finished, stats.dropped), (1, 0));
}

#[tokio::test]
async fn a_paced_stream_left_by_its_client_counts_as_dropped() {
    let server = FakeLlm::start(options()).await.unwrap();
    server.set_fault(
        Fault::Paced {
            events: 1000,
            pause: Duration::from_millis(10),
            pad: 0,
        },
        Some(1),
    );
    let mut stream = TcpStream::connect(server.addr()).await.unwrap();
    let body = messages_request(true).to_string();
    let request = format!(
        "POST /v1/messages HTTP/1.1
host: x
authorization: Bearer {KEY}
content-length: {}

{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut first = [0u8; 64];
    let _ = stream.read(&mut first).await.unwrap();
    drop(stream);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while server.streams().dropped == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "{:?}",
            server.streams()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(server.streams().events_sent < 1000);
    assert_eq!(server.streams().finished, 0);
}

#[tokio::test]
async fn a_given_reply_is_sent_as_is() {
    let server = FakeLlm::start(options()).await.unwrap();
    server.set_fault(
        Fault::Reply {
            status: 400,
            headers: vec![
                ("x-should-retry".to_owned(), "false".to_owned()),
                ("set-cookie".to_owned(), "a=b".to_owned()),
            ],
            body: "{\"type\":\"error\"}".to_owned(),
        },
        Some(1),
    );
    let reply = send(
        server.addr(),
        "POST",
        "/v1/messages",
        bearer(),
        &messages_request(false),
    )
    .await;
    assert_eq!(reply.status, 400);
    assert_eq!(reply.header("x-should-retry"), Some("false"));
    assert_eq!(reply.header("set-cookie"), Some("a=b"));
    assert_eq!(reply.body, "{\"type\":\"error\"}");
    assert_eq!(server.requests()[0].reply, ReplyKind::Fault(400));
}

#[tokio::test]
async fn a_hanging_request_gets_no_answer_and_is_logged() {
    let server = FakeLlm::start(options()).await.unwrap();
    server.set_fault(Fault::Hang, Some(1));
    let mut stream = TcpStream::connect(server.addr()).await.unwrap();
    let request = format!(
        "POST /v1/messages HTTP/1.1
host: x
authorization: Bearer {KEY}
content-length: 2

{{}}"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = [0u8; 16];
    let read = tokio::time::timeout(Duration::from_millis(300), stream.read(&mut buf)).await;
    assert!(read.is_err(), "the server answered");
    assert_eq!(server.requests()[0].reply, ReplyKind::Fault(0));
}

#[tokio::test]
async fn a_body_cut_off_by_the_client_is_logged_as_incomplete() {
    let server = FakeLlm::start(options()).await.unwrap();
    let mut stream = TcpStream::connect(server.addr()).await.unwrap();
    let request = format!(
        "POST /v1/messages HTTP/1.1
host: x
authorization: Bearer {KEY}
content-length: 100

{{\"a\":"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(stream);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while server.requests().is_empty() {
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let record = &server.requests()[0];
    assert!(!record.body_complete);
    assert_eq!(record.body_len, 5);
}
