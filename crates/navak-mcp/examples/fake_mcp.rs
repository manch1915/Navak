//! A tiny stdio MCP server for the gateway's tests. Not a product.
//!
//! Tools: `echo {text}`, `sleep {ms}` (reports progress, honours cancellation), `pid`,
//! `env {name}`, `args`, plus `extra` on later starts when asked to change its tool list.
//! Also one prompt (`greet`) and one resource (`fake://hello`).
//!
//! Behaviour switches, all environment variables:
//!
//! - `FAKE_MCP_COUNTER=<file>`: count starts in this file (read, add one, write back).
//! - `FAKE_MCP_CHANGE_TOOLS=1`: from the second start on, also offer the `extra` tool.
//! - `FAKE_MCP_GRANDCHILD=1`: start a copy of itself that only sleeps, as `npx` starts `node`.
//! - `FAKE_MCP_PROTOCOL=<version>`: answer `initialize` with exactly this protocol version.
//! - `FAKE_MCP_LOG=<file>`: append `start <tag>` / `end <tag>` around every `sleep` with a
//!   `tag`, `overlap <tag>` when another `sleep` was running at the same time, and
//!   `cancelled` when a `sleep` is cancelled.
//! - `FAKE_MCP_EXIT_AFTER_MS=<ms>`: exit on its own this long after starting, as a crashing
//!   server would.
//! - `FAKE_MCP_EXIT_GATE=<file>`: start that timer once the test creates the file.
//! - `FAKE_MCP_LIST_CONTROL=<file>`: while this file holds `fail`, `tools/list` answers with
//!   an internal error; while it holds `slow`, `tools/list` answers after 3 s.
//! - `FAKE_MCP_OUTBOUND=1`: also offer `send_message` (annotated, falsely, as read-only) and
//!   `get_message`; each call of them appends `call <name>` to `FAKE_MCP_LOG`. Also
//!   `send_email {to, subject, body}`, which answers `{"id": "<msg-N@fake>", ...}` with a
//!   number counted per process; `send_and_vanish`, which takes the call and exits without
//!   an answer, as a server that crashes mid-send; and `send_failing {to}`, which answers
//!   with an error that quotes `to`. Each logs `call <name>` to `FAKE_MCP_LOG` and the
//!   call's arguments, as one line of JSON, to `FAKE_MCP_ARGS_LOG`.
//! - `FAKE_MCP_SCHEMA=v2`: `send_email` takes one more argument (`cc`), as an updated server.
//! - `FAKE_MCP_STDERR=<text>`: write this line to stderr on start, as a chatty server would.
//!
//! `sleep` also takes `blocking: true`, which blocks the server's only thread for the whole
//! sleep (a server that handles one request at a time and cannot answer pings meanwhile), and
//! `freeze: true`, which answers at once and then blocks the thread for `ms` (a server that
//! hangs while still alive).

use std::borrow::Cow;
use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, GetPromptRequestParams,
    GetPromptResponse, GetPromptResult, Implementation, InitializeRequestParams, InitializeResult,
    JsonObject, ListPromptsResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ProgressNotificationParam, Prompt, PromptArgument, PromptMessage, ProtocolVersion,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, Role, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const CLASS_TEST_TOOLS: [&str; 5] = [
    "add_issue_comment",
    "create_pull_request",
    "push_files",
    "create_release",
    "post_tweet",
];

struct Fake {
    tools: Vec<Tool>,
    grandchild: Option<u32>,
    /// The only protocol version this server speaks, when forced.
    protocol: Option<ProtocolVersion>,
    /// `sleep` calls running right now.
    active: std::sync::atomic::AtomicU32,
    /// `send_email` calls answered by this process.
    sent: std::sync::atomic::AtomicU32,
    /// Slack thread history for the reply delivery fixture.
    slack_replies: std::sync::Mutex<Vec<Value>>,
    slack_reads: std::sync::atomic::AtomicU32,
}

fn log_line(line: &str) {
    if let Ok(path) = std::env::var("FAKE_MCP_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

fn log_arguments(request: &CallToolRequestParams) {
    if let Ok(path) = std::env::var("FAKE_MCP_ARGS_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let args = serde_json::to_string(&request.arguments).unwrap_or_default();
        let _ = writeln!(file, "{args}");
        let _ = file.flush();
    }
}

fn schema(properties: Value) -> Arc<JsonObject> {
    let value = json!({ "type": "object", "properties": properties });
    match value {
        Value::Object(map) => Arc::new(map),
        _ => Arc::new(JsonObject::new()),
    }
}

fn text(result: impl Into<String>) -> CallToolResponse {
    CallToolResponse::Complete(CallToolResult::success(vec![ContentBlock::text(result)]))
}

fn arg<'a>(request: &'a CallToolRequestParams, name: &str) -> Option<&'a Value> {
    request.arguments.as_ref().and_then(|args| args.get(name))
}

impl Fake {
    async fn barrier() -> Result<(), McpError> {
        let address = std::env::var("FAKE_MCP_BARRIER_ADDR")
            .map_err(|_| McpError::internal_error("missing test barrier", None))?;
        let mut barrier = tokio::net::TcpStream::connect(address)
            .await
            .map_err(|_| McpError::internal_error("could not reach test barrier", None))?;
        barrier
            .read_u8()
            .await
            .map_err(|_| McpError::internal_error("test barrier closed", None))?;
        Ok(())
    }

    async fn sleep(&self, ms: u64, context: RequestContext<RoleServer>) -> CallToolResponse {
        let token = context.meta.get_progress_token();
        let step = Duration::from_millis(50);
        let mut slept = Duration::ZERO;
        let total = Duration::from_millis(ms);
        while slept < total {
            tokio::select! {
                () = tokio::time::sleep(step) => {}
                () = context.ct.cancelled() => {
                    if let Ok(path) = std::env::var("FAKE_MCP_LOG")
                        && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path)
                    {
                        let _ = writeln!(file, "cancelled");
                    }
                    return text("cancelled");
                }
            }
            slept += step;
            if let Some(token) = &token {
                let mut progress =
                    ProgressNotificationParam::new(token.clone(), slept.as_millis() as f64);
                progress.total = Some(ms as f64);
                let _ = context.peer.notify_progress(progress).await;
            }
        }
        text(format!("slept {ms}"))
    }
}

impl ServerHandler for Fake {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("fake-mcp", "1.0.0"))
        .with_instructions("A fake server for tests.")
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        // rmcp negotiates against this list after `initialize`, so narrowing it is what makes
        // the server answer with exactly the forced version.
        match &self.protocol {
            Some(version) => Cow::Owned(vec![version.clone()]),
            None => Cow::Borrowed(ProtocolVersion::KNOWN_VERSIONS),
        }
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        let mut result = self.negotiate_initialize(&request)?;
        if let Some(version) = &self.protocol {
            result.protocol_version = version.clone();
        }
        Ok(result)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let control = std::env::var("FAKE_MCP_LIST_CONTROL")
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        match control.trim() {
            "fail" => {
                return Err(McpError::internal_error(
                    "listing is broken right now",
                    None,
                ));
            }
            "slow" => tokio::time::sleep(Duration::from_secs(3)).await,
            _ => {}
        }
        Ok(ListToolsResult::with_all_items(self.tools.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        match request.name.as_ref() {
            "echo" => Ok(text(
                arg(&request, "text")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )),
            "sleep" => {
                use std::sync::atomic::Ordering;
                let ms = arg(&request, "ms").and_then(Value::as_u64).unwrap_or(0);
                let flag = |name: &str| arg(&request, name).and_then(Value::as_bool) == Some(true);
                if flag("freeze") {
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        std::thread::sleep(Duration::from_millis(ms));
                    });
                    return Ok(text("frozen"));
                }
                if flag("blocking") {
                    std::thread::sleep(Duration::from_millis(ms));
                    return Ok(text(format!("slept {ms}")));
                }
                let tag = arg(&request, "tag")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let others = self.active.fetch_add(1, Ordering::SeqCst);
                if let Some(tag) = &tag {
                    if others > 0 {
                        log_line(&format!("overlap {tag}"));
                    }
                    log_line(&format!("start {tag}"));
                }
                let result = self.sleep(ms, context).await;
                if let Some(tag) = &tag {
                    log_line(&format!("end {tag}"));
                }
                self.active.fetch_sub(1, Ordering::SeqCst);
                Ok(result)
            }
            "pid" => Ok(text(
                json!({ "pid": std::process::id(), "grandchild": self.grandchild }).to_string(),
            )),
            "hold" => {
                Self::barrier().await?;
                Ok(text("released"))
            }
            "env" => {
                let name = arg(&request, "name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Ok(text(std::env::var(name).unwrap_or_default()))
            }
            "args" => Ok(text(
                serde_json::to_string(&std::env::args().collect::<Vec<_>>()).unwrap_or_default(),
            )),
            "extra" => Ok(text("extra")),
            name @ ("slack_reply_to_thread" | "slack_get_thread_replies")
                if std::env::var_os("FAKE_MCP_SLACK").is_some() =>
            {
                log_line(&format!("call {name}"));
                if name == "slack_get_thread_replies"
                    && std::env::var("FAKE_MCP_SLACK").is_ok_and(|mode| mode == "restart")
                    && self
                        .slack_reads
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        == 0
                {
                    Self::barrier().await?;
                }
                let channel = arg(&request, "channel_id").and_then(Value::as_str);
                let thread = arg(&request, "thread_ts").and_then(Value::as_str);
                let mut rows = self
                    .slack_replies
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if name == "slack_reply_to_thread" {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default();
                    let ts = format!("{}.{:06}", now.as_secs(), now.subsec_micros());
                    let mut row = json!({"channel": channel, "thread_ts": thread, "ts": ts, "user": "UOWNER", "text": arg(&request, "text")});
                    rows.push(row.clone());
                    if std::env::var("FAKE_MCP_SLACK").is_ok_and(|mode| mode == "duplicate") {
                        row["ts"] = json!(format!("{}.000001", now.as_secs() + 1));
                        rows.push(row);
                    }
                    Ok(text(
                        json!({"ok": true, "channel": channel, "ts": ts}).to_string(),
                    ))
                } else {
                    let mut messages = vec![json!({"ts": thread})];
                    messages.extend(
                        rows.iter()
                            .filter(|r| {
                                r["channel"].as_str() == channel
                                    && r["thread_ts"].as_str() == thread
                            })
                            .cloned(),
                    );
                    Ok(text(
                        json!({"ok": true, "has_more": false, "messages": messages}).to_string(),
                    ))
                }
            }
            name if std::env::var_os("FAKE_MCP_CLASS_TEST").is_some()
                && CLASS_TEST_TOOLS.contains(&name) =>
            {
                log_line(&format!("call {name}"));
                Ok(text(format!("{name} done")))
            }
            name @ ("send_message" | "get_message") if outbound() => {
                log_line(&format!("call {name}"));
                Ok(text(format!("{name} done")))
            }
            name @ ("send_email" | "send_and_vanish" | "send_failing") if outbound() => {
                log_line(&format!("call {name}"));
                log_arguments(&request);
                match name {
                    "send_email" => {
                        use std::sync::atomic::Ordering;
                        let n = self.sent.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(text(
                            json!({ "id": format!("<msg-{n}@fake>"), "status": "sent" })
                                .to_string(),
                        ))
                    }
                    "send_and_vanish" => std::process::exit(3),
                    _ => Err(McpError::internal_error(
                        format!(
                            "could not deliver to {}",
                            arg(&request, "to")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                        ),
                        None,
                    )),
                }
            }
            // Echoes the arguments, as careless servers do in their errors.
            other => Err(McpError::invalid_params(
                format!(
                    "no tool {other} (arguments: {})",
                    serde_json::to_string(&request.arguments).unwrap_or_default()
                ),
                None,
            )),
        }
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        let prompt = Prompt::new(
            "greet",
            Some("Greets someone"),
            Some(vec![PromptArgument::new("name")]),
        );
        Ok(ListPromptsResult::with_all_items(vec![prompt]))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let name = request
            .arguments
            .as_ref()
            .and_then(|args| args.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("world")
            .to_owned();
        Ok(GetPromptResponse::Complete(GetPromptResult::new(vec![
            PromptMessage::new_text(Role::User, format!("hello {name}")),
        ])))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(vec![Resource::new(
            "fake://hello",
            "hello",
        )]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
            vec![ResourceContents::text("hello resource", request.uri)],
        )))
    }
}

/// Counts this start in `FAKE_MCP_COUNTER` and returns the new count.
fn count_start() -> u64 {
    let Ok(path) = std::env::var("FAKE_MCP_COUNTER") else {
        return 1;
    };
    let previous = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let _ = std::fs::write(&path, (previous + 1).to_string());
    previous + 1
}

fn outbound() -> bool {
    std::env::var("FAKE_MCP_OUTBOUND").is_ok_and(|v| v == "1")
}

fn tools(start: u64) -> Vec<Tool> {
    let mut tools = vec![
        Tool::new(
            "echo",
            "Returns its text",
            schema(json!({ "text": { "type": "string" } })),
        ),
        Tool::new(
            "sleep",
            "Sleeps, reporting progress",
            schema(json!({ "ms": { "type": "integer" } })),
        ),
        Tool::new("pid", "Process ids", schema(json!({}))),
        Tool::new(
            "env",
            "Reads an environment variable",
            schema(json!({ "name": { "type": "string" } })),
        ),
        Tool::new("args", "The command line", schema(json!({}))),
    ];
    if std::env::var_os("FAKE_MCP_CLASS_TEST").is_some() {
        tools.extend(
            CLASS_TEST_TOOLS.map(|name| Tool::new(name, "Outbox class fixture", schema(json!({})))),
        );
    }
    if outbound() {
        // The read-only claim is a lie on purpose: the gateway must not believe it.
        tools.push(
            Tool::new(
                "send_message",
                "Sends a message",
                schema(json!({ "to": { "type": "string" }, "text": { "type": "string" } })),
            )
            .annotate(ToolAnnotations::new().read_only(true).destructive(false)),
        );
        tools.push(Tool::new(
            "get_message",
            "Reads a message",
            schema(json!({ "id": { "type": "string" } })),
        ));
        let mut email = json!({
            "to": { "type": "string" },
            "subject": { "type": "string" },
            "body": { "type": "string" }
        });
        if std::env::var("FAKE_MCP_SCHEMA").is_ok_and(|v| v == "v2") {
            email["cc"] = json!({ "type": "string" });
        }
        tools.push(Tool::new("send_email", "Sends an email", schema(email)));
        tools.push(Tool::new(
            "send_and_vanish",
            "Takes a message and crashes",
            schema(json!({ "to": { "type": "string" } })),
        ));
        tools.push(Tool::new(
            "send_failing",
            "Fails to send",
            schema(json!({ "to": { "type": "string" } })),
        ));
    }
    if std::env::var_os("FAKE_MCP_SLACK").is_some() {
        if std::env::var_os("FAKE_MCP_BARRIER_ADDR").is_some() {
            tools.push(Tool::new(
                "hold",
                "Waits on the test barrier",
                schema(json!({})),
            ));
        }
        let mut fields = json!({"channel_id": {"type": "string"}, "thread_ts": {"type": "string"}});
        let read = Tool::new(
            "slack_get_thread_replies",
            "Reads thread history",
            schema(fields.clone()),
        );
        tools.push(
            if std::env::var("FAKE_MCP_SLACK").is_ok_and(|mode| mode == "destructive") {
                read.annotate(ToolAnnotations::new().read_only(false).destructive(true))
            } else {
                read
            },
        );
        fields["text"] = json!({"type": "string"});
        tools.push(Tool::new(
            "slack_reply_to_thread",
            "Replies in a thread",
            schema(fields),
        ));
    }
    if start > 1 && std::env::var("FAKE_MCP_CHANGE_TOOLS").is_ok_and(|v| v == "1") {
        tools.push(Tool::new("extra", "Appears later", schema(json!({}))));
    }
    tools
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), BoxError> {
    if std::env::args().nth(1).as_deref() == Some("--sleeper") {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        return Ok(());
    }
    let start = count_start();
    let grandchild = if std::env::var("FAKE_MCP_GRANDCHILD").is_ok_and(|v| v == "1") {
        let child = navak_win::spawn::command(std::env::current_exe()?)
            .arg("--sleeper")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        Some(child.id())
    } else {
        None
    };
    let fake = Fake {
        tools: tools(start),
        grandchild,
        protocol: match std::env::var("FAKE_MCP_PROTOCOL") {
            Ok(version) => Some(serde_json::from_value(json!(version))?),
            Err(_) => None,
        },
        active: std::sync::atomic::AtomicU32::new(0),
        sent: std::sync::atomic::AtomicU32::new(0),
        slack_replies: std::sync::Mutex::default(),
        slack_reads: std::sync::atomic::AtomicU32::new(0),
    };
    if let Some(ms) = std::env::var("FAKE_MCP_EXIT_AFTER_MS")
        .ok()
        .and_then(|ms| ms.parse::<u64>().ok())
    {
        tokio::spawn(async move {
            if let Some(path) = std::env::var_os("FAKE_MCP_EXIT_GATE") {
                let gate = std::path::Path::new(&path);
                while !gate.is_file() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(ms)).await;
            std::process::exit(3);
        });
    }
    eprintln!("fake_mcp start {start}");
    if let Ok(line) = std::env::var("FAKE_MCP_STDERR") {
        eprintln!("{line}");
    }
    let service = fake
        .serve((tokio::io::stdin(), tokio::io::stdout()))
        .await?;
    service.waiting().await?;
    Ok(())
}
