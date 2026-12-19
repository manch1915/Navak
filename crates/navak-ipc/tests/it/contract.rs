//! Contract tests: a real server with a fake handler and real clients over a
//! uniquely named pipe per test.
#![cfg(windows)]
// Shared helpers live outside `#[test]` functions, where clippy's test exemption does not
// reach; panicking there is still the right way to fail a test.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use navak_core::event::{AgentEvent, FeedItem};
use navak_core::mcp::{ServerName, ServerState};
use navak_core::model::{
    AgentKind, Attention, AttentionReason, QueueItem, QueueItemId, QueueStatus, Session,
    SessionClass, SessionId, SessionOrigin, SessionState, SessionSummary, SummaryOrder,
};
use navak_ipc::{
    Call, Client, ClientConfig, ClientError, ConnectionContext, DEFAULT_MAX_FRAME_BYTES,
    EngineStatus, ErrorCode, Event, EventBus, Handler, ImageData, ListSummaries, McpStatus,
    NoticeLevel, PROTOCOL_VERSION, Reply, RescanSummary, RpcError, SecretValue, ServeError, Server,
    ServerConfig, SessionCounts, StreamPosition, SummaryPage, SummaryView, ToolOutput,
    TranscriptPage,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);

fn unique_pipe(test: &str) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\navak-test-{}-{}-{test}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn sid(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

fn session(id: &str) -> Session {
    Session {
        provider: None,
        id: sid(id),
        agent: AgentKind::Claude,
        agent_session_id: None,
        project_id: navak_core::model::ProjectId(1),
        cwd: "C:\\work".to_owned(),
        title: "t".to_owned(),
        state: SessionState::Idle,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: None,
        effort: None,
        permission_mode: None,
        transcript_path: None,
        last_error: None,
        failure: None,
        created_at: 0,
        last_activity_at: 0,
        queued: 0,
        mcp_profile: None,
        custom_title: None,
        pinned: false,
        archived: false,
        unread_since: None,
        worktree: None,
        handoff_from: None,
    }
}

fn summary(id: &str) -> SessionSummary {
    SessionSummary {
        provider: None,
        id: sid(id),
        agent: AgentKind::Claude,
        project_id: navak_core::model::ProjectId(1),
        title: "Починить сборку".to_owned(),
        state: SessionState::Idle,
        attention: Some(Attention {
            reason: AttentionReason::TurnFinished,
            since: 5,
        }),
        pinned: true,
        archived: false,
        created_at: 1,
        last_activity_at: 5,
        preview: Some("Готово".to_owned()),
    }
}

struct FakeEngine {
    stop: Arc<Notify>,
    /// Told when a connection that called `files.watch` ends.
    watcher_gone: Arc<Notify>,
}

impl Handler for FakeEngine {
    async fn handle(&self, call: Call, ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            // The change goes to this connection alone, before the answer; the end of the
            // connection is noticed.
            Call::FilesWatch(w) => {
                ctx.send_event(&Event::FilesChanged {
                    session_id: w.session_id,
                    path: w.path,
                    names: vec!["a.txt".to_owned()],
                    rescan: false,
                });
                let gone = Arc::clone(&self.watcher_gone);
                tokio::spawn(async move {
                    ctx.closed().await;
                    gone.notify_one();
                });
                Ok(Reply::Done)
            }
            Call::EngineStatus => Ok(Reply::EngineStatus(EngineStatus {
                engine_version: "9.9.9".to_owned(),
                pid: std::process::id(),
                uptime_ms: 5,
                sessions: SessionCounts {
                    idle: 2,
                    ..SessionCounts::default()
                },
                live_process_limit: 4,
                ..EngineStatus::default()
            })),
            Call::EngineShutdown => {
                self.stop.notify_one();
                Ok(Reply::Done)
            }
            Call::SessionsGet(r) if r.id.as_str() == "missing" => {
                Err(RpcError::not_found(format!("no session {}", r.id)))
            }
            Call::SessionsGet(r) => Ok(Reply::Session(Box::new(session(r.id.as_str())))),
            Call::SessionsSend(m) => Ok(Reply::QueueItem(QueueItem {
                id: QueueItemId(1),
                session_id: m.id,
                position: 0,
                text: m.text,
                status: QueueStatus::Queued,
                created_at: 0,
                attachments: Vec::new(),
                delivery: m.delivery.unwrap_or_default(),
                delivered_at: None,
                taken_at: None,
            })),
            // Echoes what arrived, so a test can see every parameter crossed the wire.
            Call::SessionsSummaries(q) => Ok(Reply::SummaryPage(SummaryPage {
                summaries: vec![summary("s1")],
                next_cursor: Some(format!(
                    "{:?}|{:?}|{}|{}|{}",
                    q.view,
                    q.order,
                    q.query.unwrap_or_default(),
                    q.cursor.unwrap_or_default(),
                    q.limit
                )),
                total: 1,
                revision: 9,
            })),
            Call::SessionsPin(p) => {
                let mut s = session(p.id.as_str());
                s.pinned = p.pinned;
                Ok(Reply::Session(Box::new(s)))
            }
            Call::SessionsArchive(a) if a.id.as_str() == "busy" => Err(RpcError::new(
                ErrorCode::Conflict,
                "session busy is working",
            )),
            Call::SessionsArchive(a) => {
                let mut s = session(a.id.as_str());
                s.archived = a.archived;
                Ok(Reply::Session(Box::new(s)))
            }
            Call::SessionsRename(r) => {
                let mut s = session(r.id.as_str());
                s.custom_title.clone_from(&r.title);
                if let Some(title) = r.title {
                    s.title = title;
                }
                Ok(Reply::Session(Box::new(s)))
            }
            Call::SessionsMarkRead(r) => Ok(Reply::Session(Box::new(session(r.id.as_str())))),
            Call::McpStatus => Ok(Reply::McpStatus(McpStatus {
                address: Some("http://127.0.0.1:1".to_owned()),
                servers: Vec::new(),
                config_error: None,
                codex_unmanaged: Vec::new(),
            })),
            // Echoes the length only: a value never comes back from the engine.
            Call::McpSecretSet(set) if set.value.expose() == "s3cret" => Ok(Reply::Done),
            Call::McpSecretSet(_) => Err(RpcError::bad_request("value did not arrive intact")),
            Call::McpSecretRemove(name) => Ok(Reply::Flag(name.name == "TOKEN")),
            // Deliberately the wrong type, to exercise the server's check.
            Call::ProjectsList => Ok(Reply::Done),
            // Slow, to exercise concurrency and timeouts.
            Call::HistoryRescan => {
                tokio::time::sleep(Duration::from_millis(400)).await;
                Ok(Reply::Rescan(RescanSummary {
                    scanned: 3,
                    ..RescanSummary::default()
                }))
            }
            // Echo the parameters back through the result, so a test sees
            // every field crossed the wire.
            Call::SessionsTranscript(q) => Ok(Reply::Transcript(TranscriptPage {
                items: vec![FeedItem {
                    at: Some(5),
                    seq: None,
                    event: AgentEvent::UserMessage {
                        id: Some(format!("{}|{:?}|{}", q.id, q.before, q.limit)),
                        text: "hi".to_owned(),
                        truncated: None,
                        images: Vec::new(),
                    },
                }],
                next_cursor: Some("older".to_owned()),
                live: Some(StreamPosition {
                    epoch: "e".to_owned(),
                    seq: 4,
                }),
            })),
            Call::SessionsToolOutput(q) => Ok(Reply::ToolOutput(ToolOutput {
                tool_use_id: q.tool_use_id,
                content: format!("all of it for {}", q.id),
                is_error: false,
                truncated: None,
            })),
            Call::SessionsImage(q) if q.image_id == "huge" => Err(RpcError::new(
                ErrorCode::TooLarge,
                "the picture is 9 MB; the limit is 5 MB",
            )),
            Call::SessionsImage(q) => Ok(Reply::Image(ImageData {
                image_id: q.image_id,
                media_type: "image/png".to_owned(),
                data: "QUJD".to_owned(),
            })),
            other => Err(RpcError::bad_request(format!(
                "fake does not implement {}",
                other.method()
            ))),
        }
    }
}

struct Harness {
    pipe: String,
    bus: EventBus,
    stop: Arc<Notify>,
    watcher_gone: Arc<Notify>,
    server: JoinHandle<Result<(), ServeError>>,
}

impl Harness {
    fn start(test: &str) -> Self {
        Self::start_with(test, |_| {})
    }

    fn start_with(test: &str, tweak: impl FnOnce(&mut ServerConfig)) -> Self {
        let pipe = unique_pipe(test);
        let mut config = ServerConfig::new("9.9.9");
        config.pipe_name = pipe.clone();
        tweak(&mut config);
        let bus = EventBus::new();
        let stop = Arc::new(Notify::new());
        let server = Server::bind(config, bus.clone()).unwrap();
        let watcher_gone = Arc::new(Notify::new());
        let handler = Arc::new(FakeEngine {
            stop: Arc::clone(&stop),
            watcher_gone: Arc::clone(&watcher_gone),
        });
        let signal = Arc::clone(&stop);
        let server = tokio::spawn(server.serve(handler, async move { signal.notified().await }));
        Self {
            pipe,
            bus,
            stop,
            watcher_gone,
            server,
        }
    }

    fn client_config(&self) -> ClientConfig {
        let mut config = ClientConfig::new("contract-test", "0.0.1");
        config.pipe_name = self.pipe.clone();
        config
    }

    async fn client(&self) -> Client {
        Client::connect_with(self.client_config()).await.unwrap()
    }

    async fn raw(&self) -> Raw {
        Raw::open(&self.pipe)
    }

    async fn wait_for_connections(&self, count: usize) {
        timeout(WAIT, async {
            while self.bus.connection_count() != count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn stop(self) {
        self.stop.notify_one();
        timeout(WAIT, self.server).await.unwrap().unwrap().unwrap();
    }
}

/// A hand-driven client for cases the real client refuses to produce.
struct Raw {
    reader: BufReader<tokio::io::ReadHalf<NamedPipeClient>>,
    writer: tokio::io::WriteHalf<NamedPipeClient>,
}

impl Raw {
    fn open(pipe: &str) -> Self {
        let pipe = ClientOptions::new().open(pipe).unwrap();
        let (reader, writer) = tokio::io::split(pipe);
        Self {
            reader: BufReader::new(reader),
            writer,
        }
    }

    async fn send(&mut self, line: &str) {
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.write_all(b"\n").await.unwrap();
    }

    /// The next line as JSON, or `None` at end of stream.
    async fn recv(&mut self) -> Option<Value> {
        let mut line = String::new();
        match timeout(WAIT, self.reader.read_line(&mut line))
            .await
            .unwrap()
        {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    async fn hello(&mut self) {
        self.send(&hello_line(PROTOCOL_VERSION.major)).await;
        let welcome = self.recv().await.unwrap();
        assert!(welcome.get("result").is_some(), "{welcome}");
    }
}

fn hello_line(major: u32) -> String {
    hello_line_with(major, 0)
}

fn hello_line_with(major: u32, minor: u32) -> String {
    json!({"id":1,"method":"hello","params":{
        "protocol_version":{"major":major,"minor":minor},
        "client_name":"raw","client_version":"0"}})
    .to_string()
}

fn notice(message: &str) -> Event {
    Event::EngineNotice {
        missed_session_events: false,
        level: NoticeLevel::Info,
        message: message.to_owned(),
    }
}

#[tokio::test]
async fn handshake_should_return_the_engine_identity() {
    let harness = Harness::start("handshake");

    let client = harness.client().await;

    let welcome = client.welcome().clone();
    assert_eq!(
        (
            welcome.protocol_version,
            welcome.engine_version.as_str(),
            welcome.pid
        ),
        (PROTOCOL_VERSION, "9.9.9", std::process::id())
    );
    harness.stop().await;
}

#[tokio::test]
async fn handshake_should_reject_another_major_version_and_close() {
    let harness = Harness::start("version");
    let mut raw = harness.raw().await;

    raw.send(&hello_line(PROTOCOL_VERSION.major + 1)).await;

    let reply = raw.recv().await.unwrap();
    assert_eq!(
        (&reply["id"], &reply["error"]["code"]),
        (&json!(1), &json!("unsupported_version"))
    );
    assert_eq!(raw.recv().await, None);
    harness.stop().await;
}

#[tokio::test]
async fn first_request_other_than_hello_should_be_rejected() {
    let harness = Harness::start("nohello");
    let mut raw = harness.raw().await;

    raw.send(r#"{"id":4,"method":"engine.status"}"#).await;

    let reply = raw.recv().await.unwrap();
    assert_eq!(reply["error"]["code"], json!("handshake_required"));
    harness.stop().await;
}

#[tokio::test]
async fn connect_should_report_engine_not_running_when_no_pipe_exists() {
    let mut config = ClientConfig::new("contract-test", "0");
    config.pipe_name = unique_pipe("absent");

    let result = Client::connect_with(config).await;

    assert!(matches!(result, Err(ClientError::EngineNotRunning { .. })));
}

#[tokio::test]
async fn call_should_return_the_handler_result() {
    let harness = Harness::start("call");
    let client = harness.client().await;

    let status = client.status().await.unwrap();

    assert_eq!((status.sessions.idle, status.live_process_limit), (2, 4));
    harness.stop().await;
}

#[tokio::test]
async fn handler_error_should_reach_the_client_with_its_code() {
    let harness = Harness::start("errors");
    let client = harness.client().await;

    let err = client.session(sid("missing")).await.unwrap_err();

    let ClientError::Rpc(err) = err else {
        panic!("expected an engine error, got {err:?}");
    };
    assert_eq!(err.code, ErrorCode::NotFound);
    harness.stop().await;
}

#[tokio::test]
async fn result_of_the_wrong_type_should_become_internal() {
    let harness = Harness::start("wrongtype");
    let client = harness.client().await;

    let err = client.projects().await.unwrap_err();

    assert!(matches!(
        err,
        ClientError::Rpc(RpcError {
            code: ErrorCode::Internal,
            ..
        })
    ));
    harness.stop().await;
}

#[tokio::test]
async fn unknown_method_should_get_an_error_and_keep_the_connection() {
    let harness = Harness::start("unknown");
    let mut raw = harness.raw().await;
    raw.hello().await;

    raw.send(r#"{"id":5,"method":"future.thing","params":{}}"#)
        .await;
    let unknown = raw.recv().await.unwrap();
    raw.send(r#"{"id":6,"method":"engine.status"}"#).await;
    let status = raw.recv().await.unwrap();

    assert_eq!(
        (
            &unknown["id"],
            &unknown["error"]["code"],
            &status["id"],
            status.get("result").is_some()
        ),
        (&json!(5), &json!("unknown_method"), &json!(6), true)
    );
    harness.stop().await;
}

#[tokio::test]
async fn invalid_json_should_get_bad_request_with_id_zero() {
    let harness = Harness::start("badjson");
    let mut raw = harness.raw().await;
    raw.hello().await;

    raw.send("{not json").await;

    let reply = raw.recv().await.unwrap();
    assert_eq!(
        (&reply["id"], &reply["error"]["code"]),
        (&json!(0), &json!("bad_request"))
    );
    harness.stop().await;
}

#[tokio::test]
async fn events_should_reach_only_subscribers() {
    let harness = Harness::start("events");
    let only_a = harness.client().await;
    let all = harness.client().await;
    let none = harness.client().await;
    let mut only_a_events = only_a.events();
    let mut all_events = all.events();
    let mut none_events = none.events();
    only_a.subscribe(Some(sid("a"))).await.unwrap();
    all.subscribe(None).await.unwrap();

    harness.bus.publish(&Event::QueueChanged {
        transition: None,
        session_id: sid("b"),
    });
    harness.bus.publish(&Event::QueueChanged {
        transition: None,
        session_id: sid("a"),
    });

    let first_of_a = timeout(WAIT, only_a_events.next()).await.unwrap();
    let all_received = [
        timeout(WAIT, all_events.next()).await.unwrap(),
        timeout(WAIT, all_events.next()).await.unwrap(),
    ];
    let none_received = timeout(Duration::from_millis(300), none_events.next()).await;
    assert_eq!(
        (first_of_a, all_received, none_received.is_err()),
        (
            Some(Event::QueueChanged {
                transition: None,
                session_id: sid("a")
            }),
            [
                Some(Event::QueueChanged {
                    transition: None,
                    session_id: sid("b")
                }),
                Some(Event::QueueChanged {
                    transition: None,
                    session_id: sid("a")
                }),
            ],
            true
        )
    );
    harness.stop().await;
}

#[tokio::test]
async fn unsubscribe_should_stop_events() {
    let harness = Harness::start("unsubscribe");
    let client = harness.client().await;
    let mut events = client.events();
    client.subscribe(None).await.unwrap();
    client.unsubscribe(None).await.unwrap();

    let delivered = harness.bus.publish(&notice("x"));

    let received = timeout(Duration::from_millis(300), events.next()).await;
    assert_eq!((delivered, received.is_err()), (0, true));
    harness.stop().await;
}

#[tokio::test]
async fn two_clients_should_be_served_at_once() {
    let harness = Harness::start("two");
    let first = harness.client().await;
    let second = harness.client().await;

    let (a, b) = tokio::join!(
        first.send(sid("s1"), "one", false),
        second.send(sid("s2"), "two", true)
    );

    assert_eq!(
        (a.unwrap().text, b.unwrap().text),
        ("one".to_owned(), "two".to_owned())
    );
    harness.stop().await;
}

#[tokio::test]
async fn a_slow_call_should_not_block_other_calls_on_the_same_connection() {
    let harness = Harness::start("multiplex");
    let client = harness.client().await;

    let slow = client.rescan_history();
    let fast = async {
        let status = client.status().await;
        (status, tokio::time::Instant::now())
    };
    let ((summary, slow_done), (status, fast_done)) =
        tokio::join!(async { (slow.await, tokio::time::Instant::now()) }, fast);

    assert!(summary.is_ok() && status.is_ok() && fast_done < slow_done);
    harness.stop().await;
}

#[tokio::test]
async fn call_should_time_out_and_leave_the_client_usable() {
    let harness = Harness::start("timeout");
    let client = harness.client().await;

    let err = client
        .call_with_timeout::<RescanSummary>(Call::HistoryRescan, Duration::from_millis(50))
        .await
        .unwrap_err();
    let after = client.status().await;

    assert!(
        matches!(
            err,
            ClientError::Timeout {
                method: "history.rescan",
                ..
            }
        ) && after.is_ok()
    );
    harness.stop().await;
}

#[tokio::test]
async fn second_server_on_the_same_pipe_should_fail_as_already_running() {
    let harness = Harness::start("single");
    let mut config = ServerConfig::new("9.9.9");
    config.pipe_name = harness.pipe.clone();

    let second = Server::bind(config, EventBus::new());

    assert!(matches!(second, Err(ServeError::AlreadyRunning { .. })));
    harness.stop().await;
}

#[tokio::test]
async fn oversized_frame_should_be_rejected_and_close_the_connection() {
    let harness = Harness::start_with("oversize", |c| c.max_frame_bytes = 1024);
    let mut raw = harness.raw().await;
    raw.hello().await;

    let text = "x".repeat(4096);
    raw.send(&format!(
        r#"{{"id":2,"method":"sessions.send","params":{{"id":"s","text":"{text}"}}}}"#
    ))
    .await;

    let reply = raw.recv().await.unwrap();
    assert_eq!(
        (&reply["id"], &reply["error"]["code"], raw.recv().await),
        (&json!(0), &json!("frame_too_large"), None)
    );
    harness.stop().await;
}

#[tokio::test]
async fn client_should_refuse_to_send_an_oversized_frame() {
    let harness = Harness::start("clientlimit");
    let mut config = harness.client_config();
    config.max_frame_bytes = 1024;
    let client = Client::connect_with(config).await.unwrap();

    let err = client
        .send(sid("s"), "x".repeat(4096), false)
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ClientError::Frame(navak_ipc::FrameError::TooLarge { .. })
    ));
    harness.stop().await;
}

#[tokio::test]
async fn client_disconnect_should_not_disturb_others() {
    let harness = Harness::start("disconnect");
    let leaving = harness.client().await;
    let staying = harness.client().await;
    let mut events = staying.events();
    leaving.subscribe(None).await.unwrap();
    staying.subscribe(None).await.unwrap();

    drop(leaving);
    harness.wait_for_connections(1).await;
    harness.bus.publish(&notice("still here"));

    let event = timeout(WAIT, events.next()).await.unwrap();
    let status = staying.status().await;
    assert_eq!((event, status.is_ok()), (Some(notice("still here")), true));
    harness.stop().await;
}

#[tokio::test]
async fn slow_client_should_be_disconnected_without_holding_up_others() {
    let harness = Harness::start_with("slow", |c| {
        c.queue_capacity = 8;
        c.write_timeout = Duration::from_millis(500);
    });
    let mut slow = harness.raw().await;
    slow.hello().await;
    slow.send(r#"{"id":2,"method":"events.subscribe"}"#).await;
    assert!(slow.recv().await.unwrap().get("result").is_some());
    let fast = harness.client().await;
    let mut fast_events = fast.events();
    fast.subscribe(None).await.unwrap();

    // The slow client never reads; the fast one keeps up. 64 KiB per event
    // outgrows the pipe buffer and the 8-line queue within a few events.
    let payload = "y".repeat(64 * 1024);
    let published = 40;
    let mut fast_received = 0;
    for i in 0..published {
        harness.bus.publish(&notice(&format!("{i}{payload}")));
        if timeout(WAIT, fast_events.next()).await.unwrap().is_some() {
            fast_received += 1;
        }
    }
    let mut slow_received = 0;
    while slow.recv().await.is_some() {
        slow_received += 1;
    }

    assert_eq!(
        (
            fast_received,
            slow_received < published,
            harness.bus.connection_count()
        ),
        (published, true, 1)
    );
    harness.stop().await;
}

#[tokio::test]
async fn shutdown_call_should_stop_the_server_and_close_clients() {
    let harness = Harness::start("shutdown");
    let client = harness.client().await;
    let mut events = client.events();
    client.subscribe(None).await.unwrap();
    let pipe = harness.pipe.clone();

    client.shutdown_engine().await.unwrap();
    timeout(WAIT, harness.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let stream_end = timeout(WAIT, events.next()).await.unwrap();
    let after = client.status().await;
    let mut config = ServerConfig::new("9.9.9");
    config.pipe_name = pipe;
    let rebind = Server::bind(config, EventBus::new());
    assert!(
        stream_end.is_none() && matches!(after, Err(ClientError::Disconnected)) && rebind.is_ok()
    );
}

#[tokio::test]
async fn mcp_calls_should_reach_the_handler_and_carry_the_secret_value() {
    let harness = Harness::start("mcp");
    let client = harness.client().await;
    let server = ServerName::new("gh").unwrap();

    let status = client.mcp_status().await.unwrap();
    client
        .mcp_secret_set(server.clone(), "TOKEN", SecretValue::new("s3cret"))
        .await
        .unwrap();
    let removed = client
        .mcp_secret_remove(server.clone(), "TOKEN")
        .await
        .unwrap();
    let missing = client.mcp_secret_remove(server, "OTHER").await.unwrap();

    assert_eq!(
        (status.address.as_deref(), removed, missing),
        (Some("http://127.0.0.1:1"), true, false)
    );
}

#[tokio::test]
async fn mcp_events_should_reach_a_connection_with_any_subscription() {
    let harness = Harness::start("mcp-events");
    let client = harness.client().await;
    let mut events = client.events();
    client.subscribe(Some(sid("some-session"))).await.unwrap();
    let event = Event::McpServerState {
        server: ServerName::new("gh").unwrap(),
        state: ServerState::Running,
    };

    harness.bus.publish(&event);
    let got = timeout(WAIT, events.next()).await.unwrap();

    assert_eq!(got, Some(event));
}

#[tokio::test]
async fn sessions_summaries_should_carry_every_parameter_and_the_page() {
    let harness = Harness::start("summaries");
    let client = harness.client().await;

    let page = client
        .session_summaries(ListSummaries {
            view: SummaryView::Archived,
            order: SummaryOrder::Created,
            query: Some("сборк".to_owned()),
            cursor: Some("c.1.x".to_owned()),
            limit: 7,
            ..ListSummaries::default()
        })
        .await
        .unwrap();

    assert_eq!(
        (page.summaries, page.next_cursor.as_deref(), page.revision),
        (
            vec![summary("s1")],
            Some("Archived|Created|сборк|c.1.x|7"),
            9
        )
    );
    harness.stop().await;
}

#[tokio::test]
async fn list_marks_should_reach_the_handler_and_return_the_session() {
    let harness = Harness::start("marks");
    let client = harness.client().await;

    let pinned = client.pin_session(sid("a"), true).await.unwrap();
    let archived = client.archive_session(sid("a"), true).await.unwrap();
    let renamed = client
        .rename_session(sid("a"), Some("Мой заголовок".to_owned()))
        .await
        .unwrap();
    let read = client.mark_read(sid("a")).await.unwrap();
    let busy = client.archive_session(sid("busy"), true).await;

    assert_eq!(
        (
            pinned.pinned,
            archived.archived,
            renamed.custom_title.as_deref(),
            read.id,
            matches!(busy, Err(ClientError::Rpc(e)) if e.code == ErrorCode::Conflict)
        ),
        (true, true, Some("Мой заголовок"), sid("a"), true)
    );
    harness.stop().await;
}

#[tokio::test]
async fn the_summary_subscription_should_get_list_changes_and_no_session_stream() {
    let harness = Harness::start("summary-sub");
    let list = harness.client().await;
    let all = harness.client().await;
    let mut list_events = list.events();
    let mut all_events = all.events();
    list.subscribe_summaries().await.unwrap();
    all.subscribe(None).await.unwrap();
    let changed = Event::SummaryChanged {
        revision: 3,
        summary: Box::new(summary("a")),
    };
    let removed = Event::SummaryRemoved {
        revision: 4,
        session_id: sid("a"),
    };

    harness.bus.publish(&Event::QueueChanged {
        transition: None,
        session_id: sid("a"),
    });
    harness.bus.publish(&changed);
    harness.bus.publish(&removed);
    let list_got = [
        timeout(WAIT, list_events.next()).await.unwrap(),
        timeout(WAIT, list_events.next()).await.unwrap(),
    ];
    let all_first = timeout(WAIT, all_events.next()).await.unwrap();
    let all_more = timeout(Duration::from_millis(300), all_events.next()).await;

    assert_eq!(
        (list_got, all_first, all_more.is_err()),
        (
            [Some(changed), Some(removed)],
            Some(Event::QueueChanged {
                transition: None,
                session_id: sid("a")
            }),
            true
        )
    );
    harness.stop().await;
}

#[tokio::test]
async fn summaries_unsubscribe_should_stop_list_changes() {
    let harness = Harness::start("summary-unsub");
    let client = harness.client().await;
    let mut events = client.events();
    client.subscribe_summaries().await.unwrap();
    client.unsubscribe_summaries().await.unwrap();

    let delivered = harness.bus.publish(&Event::SummaryReset { revision: 1 });

    let received = timeout(Duration::from_millis(300), events.next()).await;
    assert_eq!((delivered, received.is_err()), (0, true));
    harness.stop().await;
}

#[tokio::test]
async fn a_1_3_client_should_be_served_and_never_see_list_changes() {
    let harness = Harness::start("v1-3-client");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 3)).await;
    let welcome = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"events.subscribe"}"#).await;
    let subscribed = raw.recv().await.unwrap();
    raw.send(r#"{"id":3,"method":"sessions.get","params":{"id":"a"}}"#)
        .await;
    let got = raw.recv().await.unwrap();

    harness.bus.publish(&Event::SummaryReset { revision: 1 });
    harness.bus.publish(&notice("after"));
    let next = raw.recv().await.unwrap();

    assert_eq!(
        (
            &welcome["result"]["protocol_version"],
            &subscribed["result"],
            &got["result"]["id"],
            got["result"].get("pinned").is_none(),
            &next["event"]
        ),
        (
            &json!(navak_ipc::PROTOCOL_VERSION),
            &Value::Null,
            &json!("a"),
            true,
            &json!("engine.notice")
        )
    );
    harness.stop().await;
}

// ----- the session feed (protocol 1.5) -----

fn delta(session: &str, text: &str) -> Event {
    Event::SessionEvent {
        session_id: sid(session),
        event: AgentEvent::TextDelta {
            text: text.to_owned(),
            parent_tool_use_id: None,
        },
        seq: None,
        at: None,
    }
}

/// Written with raw lines only, so it also ran against the engine before
/// `events.resume` existed (and failed there with `unknown_method`).
#[tokio::test]
async fn events_resume_should_send_the_missed_events_before_its_answer() {
    let harness = Harness::start("resume-raw");
    for text in ["a", "b", "c"] {
        harness.bus.publish(&delta("s1", text));
    }
    let mut raw = harness.raw().await;
    raw.hello().await;
    let epoch = harness.bus.epoch().to_owned();
    raw.send(
        &json!({"id":2,"method":"events.resume","params":{"session_id":"s1","after":{"epoch":epoch,"seq":1}}})
            .to_string(),
    )
    .await;
    let first = raw.recv().await.unwrap();
    let second = raw.recv().await.unwrap();
    let answer = raw.recv().await.unwrap();
    harness.bus.publish(&delta("s1", "d"));
    let live = raw.recv().await.unwrap();

    let texts: Vec<(&Value, &Value)> = [&first, &second, &live]
        .iter()
        .map(|line| (&line["data"]["seq"], &line["data"]["event"]["text"]))
        .collect();
    assert_eq!(
        texts,
        [
            (&json!(2), &json!("b")),
            (&json!(3), &json!("c")),
            (&json!(4), &json!("d"))
        ]
    );
    assert_eq!(
        (
            &answer["id"],
            &answer["result"]["replayed"],
            &answer["result"]["gap"]
        ),
        (&json!(2), &json!(2), &json!(false))
    );
    assert!(live["data"]["at"].as_i64().is_some_and(|at| at > 0));
    harness.stop().await;
}

#[tokio::test]
async fn a_reconnecting_client_should_continue_after_its_last_event() {
    let harness = Harness::start("resume-client");
    let client = harness.client().await;
    let mut events = client.events();
    let resumed = client.resume_events(sid("s1"), None).await.unwrap();
    harness.bus.publish(&delta("s1", "a"));
    harness.bus.publish(&delta("s1", "b"));
    let mut last = resumed.position.clone();
    for _ in 0..2 {
        if let Some(Event::SessionEvent { seq: Some(seq), .. }) =
            timeout(WAIT, events.next()).await.unwrap()
        {
            last.seq = seq;
        }
    }
    drop(events);
    drop(client);
    harness.wait_for_connections(0).await;
    harness.bus.publish(&delta("s1", "c"));

    let client = harness.client().await;
    let mut events = client.events();
    let again = client.resume_events(sid("s1"), Some(last)).await.unwrap();
    let Some(Event::SessionEvent { seq, event, .. }) = timeout(WAIT, events.next()).await.unwrap()
    else {
        panic!("no replayed event");
    };
    assert_eq!((again.gap, again.replayed, seq), (false, 1, Some(3)));
    assert!(matches!(event, AgentEvent::TextDelta { text, .. } if text == "c"));
    harness.stop().await;
}

#[tokio::test]
async fn resuming_from_another_engine_run_should_report_a_gap() {
    let harness = Harness::start("resume-gap");
    harness.bus.publish(&delta("s1", "a"));
    let client = harness.client().await;
    let old = StreamPosition {
        epoch: "an-earlier-run".to_owned(),
        seq: 1,
    };
    let resumed = client.resume_events(sid("s1"), Some(old)).await.unwrap();
    assert_eq!(
        (resumed.gap, resumed.replayed, resumed.position.seq),
        (true, 0, 1)
    );
    harness.stop().await;
}

#[tokio::test]
async fn a_huge_session_event_should_still_arrive_within_one_frame() {
    let harness = Harness::start("huge-event");
    let mut raw = harness.raw().await;
    raw.hello().await;
    raw.send(r#"{"id":2,"method":"events.subscribe","params":{"session_id":"s1"}}"#)
        .await;
    raw.recv().await.unwrap();
    let delivered = harness
        .bus
        .publish(&delta("s1", &"x".repeat(3 * DEFAULT_MAX_FRAME_BYTES)));
    let line = raw.recv().await.unwrap();
    let text = line["data"]["event"]["text"].as_str().unwrap();
    assert_eq!(delivered, 1);
    assert!(text.len() < DEFAULT_MAX_FRAME_BYTES && text.ends_with("bytes cut]"));
    assert_eq!(line["data"]["seq"], json!(1));
    harness.stop().await;
}

#[tokio::test]
async fn feed_methods_should_carry_their_parameters_and_results() {
    let harness = Harness::start("feed-methods");
    let client = harness.client().await;
    let page = client
        .transcript(sid("s1"), Some("c1".to_owned()), 50)
        .await
        .unwrap();
    let output = client
        .tool_output(sid("s1"), "toolu_1".to_owned())
        .await
        .unwrap();
    let image = client
        .image(sid("s1"), "t:toolu_1:0".to_owned())
        .await
        .unwrap();
    let huge = client.image(sid("s1"), "huge".to_owned()).await;

    assert!(matches!(
        &page.items[0].event,
        AgentEvent::UserMessage { id: Some(id), .. } if id == "s1|Some(\"c1\")|50"
    ));
    assert_eq!(
        (page.next_cursor.as_deref(), page.live.map(|p| p.seq)),
        (Some("older"), Some(4))
    );
    assert_eq!(
        (output.tool_use_id.as_str(), output.content.as_str()),
        ("toolu_1", "all of it for s1")
    );
    assert_eq!(
        (image.media_type.as_str(), image.data.as_str()),
        ("image/png", "QUJD")
    );
    assert!(matches!(huge, Err(ClientError::Rpc(err)) if err.code == ErrorCode::TooLarge));
    harness.stop().await;
}

/// The `AgentEvent` of protocol 1.4, as the window built against it decodes
/// session events: the variants whose fields grew in 1.5.
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[expect(dead_code, reason = "fields exist to be decoded")]
enum AgentEventV14 {
    TextDelta {
        text: String,
        parent_tool_use_id: Option<String>,
    },
    AssistantMessage {
        blocks: Vec<Value>,
        parent_tool_use_id: Option<String>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
        parent_tool_use_id: Option<String>,
    },
    TurnCompleted(TurnSummaryV14),
}

#[derive(Debug, serde::Deserialize)]
#[expect(dead_code, reason = "fields exist to be decoded")]
struct TurnSummaryV14 {
    outcome: String,
    result: Option<String>,
    terminal_reason: Option<String>,
    duration_ms: u64,
    total_cost_usd: Option<f64>,
    session_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[expect(dead_code, reason = "fields exist to be decoded")]
struct SessionEventV14 {
    session_id: String,
    event: AgentEventV14,
}

#[tokio::test]
async fn a_1_4_client_should_still_read_every_event_it_knows() {
    use navak_core::event::{TokenUsage, Truncation, TurnOutcome, TurnSummary};

    let harness = Harness::start("v1-4-client");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 4)).await;
    let welcome = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"events.subscribe"}"#).await;
    let subscribed = raw.recv().await.unwrap();
    let usage = TokenUsage {
        input_tokens: 1,
        output_tokens: 2,
        ..TokenUsage::default()
    };
    let new_shapes = [
        AgentEvent::TextDelta {
            text: "a".to_owned(),
            parent_tool_use_id: None,
        },
        AgentEvent::AssistantMessage {
            blocks: Vec::new(),
            parent_tool_use_id: None,
            id: Some("m1".to_owned()),
            usage: Some(usage),
        },
        AgentEvent::ToolResult {
            tool_use_id: "t".to_owned(),
            content: "out".to_owned(),
            is_error: false,
            parent_tool_use_id: None,
            id: Some("r1".to_owned()),
            truncated: Some(Truncation {
                total_bytes: 9,
                head_bytes: 1,
            }),
            images: Vec::new(),
            tasks: None,
            tool_kind: None,
        },
        AgentEvent::TurnCompleted(TurnSummary {
            outcome: TurnOutcome::Completed,
            result: None,
            terminal_reason: None,
            duration_ms: 3,
            total_cost_usd: None,
            session_id: Some("agent".to_owned()),
            turn_id: None,
            usage: Some(usage),
            duration_api_ms: Some(2),
            num_turns: Some(1),
            id: Some("t1".to_owned()),
        }),
        AgentEvent::UserMessage {
            id: None,
            text: "hi".to_owned(),
            truncated: None,
            images: Vec::new(),
        },
    ];
    for event in new_shapes {
        harness.bus.publish(&Event::SessionEvent {
            session_id: sid("s1"),
            event,
            seq: None,
            at: None,
        });
    }
    let mut decoded = Vec::new();
    for _ in 0..5 {
        let line = raw.recv().await.unwrap();
        assert_eq!(line["event"], json!("session.event"));
        decoded.push(serde_json::from_value::<SessionEventV14>(line["data"].clone()).is_ok());
    }

    assert_eq!(
        (
            &welcome["result"]["protocol_version"],
            &subscribed["result"]
        ),
        (&json!(navak_ipc::PROTOCOL_VERSION), &Value::Null)
    );
    // The new kind is unknown to 1.4 and becomes `Event::Unknown` there;
    // every kind it knows still decodes.
    assert_eq!(decoded, [true, true, true, true, false]);
    harness.stop().await;
}

// ----- review round -----

#[tokio::test]
async fn a_catch_up_longer_than_the_outgoing_queue_should_arrive_whole() {
    let harness = Harness::start("resume-long");
    for n in 0..1500 {
        harness.bus.publish(&delta("s1", &format!("d{n}")));
    }
    let mut config = harness.client_config();
    config.event_buffer = 4096;
    let client = Client::connect_with(config).await.unwrap();
    let mut events = client.events();
    let start = StreamPosition {
        epoch: harness.bus.epoch().to_owned(),
        seq: 0,
    };
    let resumed = client.resume_events(sid("s1"), Some(start)).await;
    let mut seqs = Vec::new();
    while let Ok(Some(Event::SessionEvent { seq: Some(seq), .. })) =
        timeout(Duration::from_millis(500), events.next()).await
    {
        seqs.push(seq);
    }
    assert!(resumed.is_ok(), "resume failed: {resumed:?}");
    assert_eq!(seqs, (1..=1500).collect::<Vec<u64>>());
    harness.stop().await;
}

#[tokio::test]
async fn a_small_event_buffer_should_not_stall_resume() {
    let harness = Harness::start("resume-small-inbox");
    for n in 0..3 {
        harness.bus.publish(&delta("s1", &format!("d{n}")));
    }
    let mut config = harness.client_config();
    config.event_buffer = 1;
    let client = Client::connect_with(config).await.unwrap();
    let mut events = client.events();
    let start = StreamPosition {
        epoch: harness.bus.epoch().to_owned(),
        seq: 0,
    };
    let outcome = timeout(
        Duration::from_secs(3),
        client.resume_events_draining(&mut events, sid("s1"), Some(start)),
    )
    .await;
    let Ok(Ok((_, arrived))) = outcome else {
        panic!("resume did not answer while the event buffer was full: {outcome:?}");
    };
    let seqs: Vec<u64> = arrived
        .iter()
        .filter_map(|event| match event {
            Event::SessionEvent { seq, .. } => *seq,
            _ => None,
        })
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
    harness.stop().await;
}

/// An engine that speaks protocol 1.5: it answers `hello` with 1.5 and
/// `sessions.send` with a queued message, and records every method it got.
async fn engine_1_5(pipe: &str, methods: Arc<std::sync::Mutex<Vec<String>>>) -> JoinHandle<()> {
    old_engine(5, pipe, methods).await
}

/// An engine that speaks protocol 1.`minor`, as [`engine_1_5`] does.
async fn old_engine(
    minor: u32,
    pipe: &str,
    methods: Arc<std::sync::Mutex<Vec<String>>>,
) -> JoinHandle<()> {
    let server = navak_ipc::server::create_instance(pipe, true).unwrap();
    tokio::spawn(async move {
        server.connect().await.unwrap();
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            methods.lock().unwrap().push(method.clone());
            let result = match method.as_str() {
                "hello" => {
                    json!({"protocol_version":{"major":1,"minor":minor},"engine_version":"0.1.0","pid":1})
                }
                "browser.host_state" => {
                    let mut expected = json!({"stopped":false,"receipt":null});
                    if minor >= 76 {
                        expected["family"] = json!("firefox");
                    }
                    assert_eq!(request["params"], expected);
                    json!({"stop":null})
                }
                "desktop.apps" => {
                    assert!(minor >= 78);
                    assert_eq!(
                        request["params"],
                        json!({"session_id":"s","after_pid":7,"include_titles":false})
                    );
                    json!({"apps":[{"process_id":12,"application":"fixture.exe","category":"other"}]})
                }
                "desktop.snapshot" => {
                    assert!(minor >= 77);
                    assert_eq!(
                        request["params"],
                        json!({"session_id":"s","target":"fixture"})
                    );
                    json!({"text":"public fixture"})
                }
                "browser.status" => {
                    let mut status = json!({"stopped":false,"hosts":1,"confirmed":0});
                    if minor >= 76 {
                        status["ports"] = json!([{"family":"firefox","capabilities":["stop"]}]);
                    }
                    status
                }
                "sessions.send" => {
                    json!({"id":1,"session_id":"s","position":0,"text":"t","status":"queued","created_at":0})
                }
                "sessions.send_picked" => {
                    assert_eq!(
                        request["params"],
                        json!({
                            "message":{"id":"s","text":"t","steer":false,"client_message_id":"op"},
                            "picks":[{"tag":"main","selector":":root"}]
                        })
                    );
                    json!({"id":1,"session_id":"s","position":0,"text":"t","status":"queued",
                           "created_at":0,"already_accepted":true})
                }
                "pairing.offer" => {
                    assert_eq!(request["params"], json!({"origin":"https://box.test"}));
                    json!({"id":"fixture","code":"fixture","expires_at":1000,"qr_width":1,"qr_modules":[true]})
                }
                "pairing.list" => {
                    assert!(request.get("params").is_none());
                    json!({"origin":"https://box.test", "pairings":[]})
                }
                "pairing.confirm" => {
                    assert_eq!(
                        request["params"],
                        json!({"id":"fixture","key_fingerprint":"printed",
                        "check_code":"09","scopes":["read","approve"]})
                    );
                    Value::Null
                }
                "pairing.refuse" => {
                    assert_eq!(request["params"], json!({"id":"fixture"}));
                    Value::Null
                }
                "devices.list" => {
                    assert_eq!(request["params"], json!({}));
                    json!({"devices":[], "next_cursor":null})
                }
                "devices.revoke" => {
                    assert_eq!(request["params"], json!({"id":"fixture"}));
                    json!({"revoked":false})
                }
                "preview.tabs" => {
                    assert_eq!(request["params"], json!({"view_id":7,"action":"read"}));
                    json!({"active":2,"items":[4,2],"rejected":false})
                }
                "preview.record" => {
                    assert_eq!(
                        request["params"],
                        json!({"view_id":7,"tab":2,"ticket":9,"frames":0,"action":"start"})
                    );
                    json!({"state":"active","frames":0})
                }
                "preview.pick" => {
                    let mut expected = json!({"view_id":7,"tab":2,"ticket":9,"action":"start"});
                    if minor >= 60 {
                        expected["retained"] = json!([{"tag":"main","selector":":root"}]);
                    }
                    assert_eq!(request["params"], expected);
                    json!({"state":"pending","tab":2,"ticket":9})
                }
                "voice.dictate" => {
                    assert_eq!(request["params"], json!({"action":"cancel","take":9}));
                    json!({"state":"cancelled"})
                }
                "artifacts.library" => {
                    let mut params =
                        json!({"action":"render_page","id":"note","version":1,"index":0});
                    if minor >= 53 {
                        params["theme"] = json!("dark");
                    }
                    assert_eq!(request["params"], params);
                    json!({"view":"rendered_page","id":"note","version":1,"index":0,"more":false,"base64":"AQ=="})
                }
                _ => Value::Null,
            };
            let reply = json!({"id": request["id"], "result": result});
            let mut out = serde_json::to_vec(&reply).unwrap();
            out.push(b'\n');
            write.write_all(&out).await.unwrap();
        }
    })
}

#[tokio::test]
async fn attachments_for_a_1_5_engine_should_fail_before_anything_is_sent() {
    let pipe = format!(r"\\.\pipe\navak-test-v15-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = engine_1_5(&pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let with_files = client
        .send_with(
            SessionId("s".to_owned()),
            "look",
            false,
            vec!["a".repeat(32)],
        )
        .await;
    let text_only = client.send(SessionId("s".to_owned()), "plain", false).await;
    drop(client);
    let _ = engine.await;

    assert!(
        matches!(
            with_files,
            Err(navak_ipc::ClientError::UnsupportedVersion { .. })
        ),
        "{with_files:?}"
    );
    assert!(text_only.is_ok(), "{text_only:?}");
    assert_eq!(*methods.lock().unwrap(), ["hello", "sessions.send"]);
}

#[tokio::test]
async fn what_a_1_6_engine_cannot_do_should_fail_before_anything_is_sent() {
    let pipe = format!(r"\\.\pipe\navak-test-v16-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(6, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    let id = || SessionId("s".to_owned());

    let steer = client.steer_queued(QueueItemId(1)).await;
    let configure = client
        .configure(id(), navak_core::model::SessionSettings::default())
        .await;
    let models = client.models(navak_core::model::AgentKind::Claude).await;
    let going_on = client.interrupt_with(id(), true).await;
    let stop = client.interrupt(id()).await;
    let steered_send = client
        .send_as(
            id(),
            "now",
            navak_core::model::DeliveryMode::Steer,
            Vec::new(),
        )
        .await;
    drop(client);
    let _ = engine.await;

    for refused in [
        steer.map(drop),
        configure.map(drop),
        models.map(drop),
        going_on,
    ] {
        assert!(
            matches!(
                refused,
                Err(navak_ipc::ClientError::UnsupportedVersion { .. })
            ),
            "{refused:?}"
        );
    }
    assert!(
        stop.is_ok() && steered_send.is_ok(),
        "{stop:?} {steered_send:?}"
    );
    assert_eq!(
        *methods.lock().unwrap(),
        ["hello", "sessions.interrupt", "sessions.send"]
    );
}

#[tokio::test]
async fn a_picture_as_a_file_should_not_be_asked_of_a_1_9_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v19-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(9, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let as_file = client
        .image_file(SessionId("s".to_owned()), "t:x:0".to_owned())
        .await;
    drop(client);
    let _ = engine.await;

    assert!(
        matches!(
            as_file,
            Err(navak_ipc::ClientError::UnsupportedVersion { .. })
        ),
        "{as_file:?}"
    );
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn sessions_kill_should_not_be_asked_of_a_1_10_engine_but_its_snapshot_still_reads() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-10-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(10, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let kill = client.kill(SessionId("s".to_owned())).await;
    drop(client);
    let _ = engine.await;

    assert!(
        matches!(kill, Err(navak_ipc::ClientError::UnsupportedVersion { .. })),
        "{kill:?}"
    );
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    // And the snapshot of a 1.10 engine, without any field of 1.11, still reads.
    let old: navak_ipc::ResourceSnapshot = serde_json::from_value(json!({
        "engine":{"pid":1,"parent_pid":0,"name":"navak-engine.exe",
                  "working_set_bytes":1,"private_bytes":2},
        "sessions":[{"session_id":"s","processes":[]}]
    }))
    .unwrap();
    assert_eq!(
        (old.mcp.len(), old.total, old.took_us, old.sessions[0].job),
        (0, None, None, None)
    );
}

#[tokio::test]
async fn a_queue_filter_should_not_be_asked_of_a_1_12_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-queue-v1-12-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(12, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    // Such an engine would ignore the filter and send the whole history.
    let open = client.queue_open(SessionId("s".to_owned())).await;
    let recent = client.queue_recent(SessionId("s".to_owned())).await;
    drop(client);
    let _ = engine.await;

    assert!(
        matches!(open, Err(navak_ipc::ClientError::UnsupportedVersion { .. })),
        "{open:?}"
    );
    assert!(
        matches!(
            recent,
            Err(navak_ipc::ClientError::UnsupportedVersion { .. })
        ),
        "{recent:?}"
    );
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn a_request_input_should_not_be_asked_of_a_1_12_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-12-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(12, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let input = client
        .request_input(navak_core::request::RequestId("r".to_owned()))
        .await;
    drop(client);
    let _ = engine.await;

    assert!(
        matches!(
            input,
            Err(navak_ipc::ClientError::UnsupportedVersion { .. })
        ),
        "{input:?}"
    );
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn a_repeatable_send_should_not_be_asked_of_a_1_11_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-11-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(11, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let sent = client
        .send_once(
            SessionId("s".to_owned()),
            "hi",
            navak_core::model::DeliveryMode::AfterTurn,
            Vec::new(),
            "6a1f0c2e",
        )
        .await;
    drop(client);
    let _ = engine.await;

    // Such an engine would ignore the id and queue a repeat a second time.
    assert!(
        matches!(sent, Err(navak_ipc::ClientError::UnsupportedVersion { .. })),
        "{sent:?}"
    );
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn prepare_update_should_not_be_asked_of_a_1_13_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-13-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(13, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let prepared = client.prepare_update(None).await;
    let live = client.has_live_settings();
    drop(client);
    let _ = engine.await;

    // Such an engine answers `unknown_method`; the client says why first.
    match prepared {
        Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
            assert!(
                message.contains("engine.prepare_update needs 1.14"),
                "{message}"
            );
        }
        other => panic!("expected a refusal before sending, got {other:?}"),
    }
    assert!(!live);
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn modes_list_should_not_be_asked_of_a_1_14_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-14-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(14, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let modes = client.modes(navak_core::model::AgentKind::Codex).await;
    drop(client);
    let _ = engine.await;

    // Such an engine answers `unknown_method`; the client says why first.
    match modes {
        Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
            assert!(message.contains("modes.list needs 1.15"), "{message}");
        }
        other => panic!("expected a refusal before sending, got {other:?}"),
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.18 -----

#[tokio::test]
async fn files_and_handoff_should_not_be_asked_of_a_1_17_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-17-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(17, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let watch = client.files_watch(sid("s1"), "").await;
    let handoff = client
        .handoff_preview(sid("s1"), navak_core::model::AgentKind::Codex)
        .await;
    drop(client);
    let _ = engine.await;

    for (result, needs) in [
        (watch, "files.watch needs 1.18"),
        (handoff.map(|_| ()), "sessions.handoff needs 1.18"),
    ] {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains(needs), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn a_watch_should_reach_only_its_connection_and_its_end_should_be_noticed() {
    let harness = Harness::start("files-watch");
    let watching = harness.client().await;
    let other = harness.client().await;
    let mut watched_events = watching.events();
    let mut other_events = other.events();
    other.subscribe(None).await.unwrap();

    watching.files_watch(sid("s1"), "src").await.unwrap();
    let first = timeout(WAIT, watched_events.next()).await.unwrap();
    let leaked = timeout(Duration::from_millis(300), other_events.next()).await;

    assert_eq!(
        first,
        Some(Event::FilesChanged {
            session_id: sid("s1"),
            path: "src".to_owned(),
            names: vec!["a.txt".to_owned()],
            rescan: false,
        })
    );
    assert!(leaked.is_err(), "another connection got {leaked:?}");

    drop(watched_events);
    drop(watching);
    timeout(WAIT, harness.watcher_gone.notified())
        .await
        .expect("the engine never heard that the connection ended");
    drop(other);
    harness.stop().await;
}

// ----- added in protocol 1.19 -----

#[tokio::test]
async fn terminals_should_not_be_asked_of_a_1_18_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-18-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(18, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let open = client
        .terminal_open(navak_ipc::OpenTerminal {
            session_id: sid("s1"),
            cols: 80,
            rows: 24,
            shell: None,
        })
        .await;
    let list = client.terminals(None).await;
    drop(client);
    let _ = engine.await;

    for (result, needs) in [
        (open.map(|_| ()), "terminals.open needs 1.19"),
        (list.map(|_| ()), "terminals.list needs 1.19"),
    ] {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains(needs), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.20 -----

#[tokio::test]
async fn reviews_should_not_be_asked_of_a_1_19_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-19-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(19, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let estimate = client
        .review_estimate(navak_ipc::ReviewEstimateQuery {
            provider: None,
            session_id: sid("s1"),
            target: None,
            base: None,
            agent_a: None,
            agent_b: None,
            timeout_seconds: None,
        })
        .await;
    let start = client.review_start("e1").await;
    let list = client.reviews(navak_ipc::ReviewsQuery::default()).await;
    drop(client);
    let _ = engine.await;

    for (result, needs) in [
        (estimate.map(|_| ()), "reviews.estimate needs 1.20"),
        (start.map(|_| ()), "reviews.start needs 1.20"),
        (list.map(|_| ()), "reviews.list needs 1.20"),
    ] {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains(needs), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.21 -----

#[tokio::test]
async fn outbox_should_not_be_asked_of_a_1_20_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-20-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(20, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let list = client.outbox(navak_ipc::OutboxQuery::default()).await;
    let get = client.outbox_entry("o1").await;
    let decide = client
        .outbox_decide(navak_ipc::DecideOutbox {
            id: "o1".to_owned(),
            decision: navak_ipc::OutboxDecision::Approve,
            operation_id: "op1".to_owned(),
            expected_revision: None,
        })
        .await;
    let edit = client
        .outbox_edit(navak_ipc::EditOutbox {
            id: "o1".to_owned(),
            text: "t".to_owned(),
            translation: None,
        })
        .await;
    drop(client);
    let _ = engine.await;

    for (result, needs) in [
        (list.map(|_| ()), "outbox.list needs 1.21"),
        (get.map(|_| ()), "outbox.get needs 1.21"),
        (decide.map(|_| ()), "outbox.decide needs 1.21"),
        (edit.map(|_| ()), "outbox.edit needs 1.21"),
    ] {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains(needs), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.22 -----

#[tokio::test]
async fn a_decision_on_a_revision_should_not_be_sent_to_a_1_21_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-21-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(21, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let decide = client
        .outbox_decide(navak_ipc::DecideOutbox {
            id: "o1".to_owned(),
            decision: navak_ipc::OutboxDecision::Approve,
            operation_id: "op1".to_owned(),
            expected_revision: Some(0),
        })
        .await;
    drop(client);
    let _ = engine.await;

    match decide {
        Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
            assert!(message.contains("needs 1.22"), "{message}");
        }
        other => panic!("expected a refusal before sending, got {other:?}"),
    }
    // A 1.21 engine would ignore the revision and approve whatever the entry says now.
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.23 -----

#[tokio::test]
async fn hook_check_should_not_be_sent_to_a_1_22_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-22-hook-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(22, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let checked = client
        .hook_check(navak_ipc::HookCheck {
            token: "t".to_owned(),
            tool_name: "Bash".to_owned(),
            tool_input: json!({"command": "git push"}),
            tool_use_id: None,
            permission_mode: None,
            session_id: None,
        })
        .await;
    drop(client);
    let _ = engine.await;

    match checked {
        Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
            assert!(message.contains("needs 1.23"), "{message}");
        }
        other => panic!("expected a refusal before sending, got {other:?}"),
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.24 -----

#[tokio::test]
async fn schedule_methods_should_not_be_sent_to_a_1_23_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-23-schedule-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(23, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let listed = client.schedule_list().await.map(|_| ());
    let started = client.schedule_run_now(1).await.map(|_| ());
    drop(client);
    let _ = engine.await;

    for result in [listed, started] {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains("needs 1.24"), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.25 -----

#[tokio::test]
async fn search_should_not_be_sent_to_a_1_24_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-24-search-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(24, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let found = client.search(navak_ipc::SearchQuery::default()).await;
    let status = client.search_status().await;
    drop(client);
    let _ = engine.await;

    for refused in [found.map(|_| ()), status.map(|_| ())] {
        match refused {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains("needs 1.25"), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.26 -----

#[tokio::test]
async fn limits_get_should_not_be_sent_to_a_1_25_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-25-limits-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(25, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let result = client.limits_get().await.map(|_| ());
    drop(client);
    let _ = engine.await;

    match result {
        Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
            assert!(message.contains("needs 1.26"), "{message}");
        }
        other => panic!("expected a refusal before sending, got {other:?}"),
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.27 -----

#[tokio::test]
async fn rules_should_not_be_sent_to_a_1_26_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-26-rules-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(26, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let listed = client.rules_list().await.map(|_| ());
    let remembered = client
        .answer_request_remembering(
            navak_core::request::RequestId("r".to_owned()),
            navak_core::request::RequestAnswer::new(
                navak_core::request::RequestDecision::AllowOnce,
            ),
            navak_ipc::RememberScope::Session,
        )
        .await;
    drop(client);
    let _ = engine.await;

    for result in [listed, remembered] {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains("needs 1.27"), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.28 -----

#[tokio::test]
async fn engine_subscription_and_retry_should_not_be_sent_to_a_1_27_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-27-engine-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(27, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let subscribed = client.subscribe_engine().await;
    let unsubscribed = client.unsubscribe_engine().await;
    let retried = client
        .outbox_retry(navak_ipc::RetryOutbox {
            id: "o1".to_owned(),
            operation_id: "op".to_owned(),
            may_have_left_ok: false,
            expected_revision: None,
        })
        .await
        .map(|_| ());
    let by_conversation = client
        .list_sessions(navak_ipc::ListSessions {
            agent_session_id: Some("conv".to_owned()),
            ..navak_ipc::ListSessions::default()
        })
        .await
        .map(|_| ());
    let has = client.has_engine_events();
    drop(client);
    let _ = engine.await;

    for result in [subscribed, unsubscribed, retried, by_conversation] {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains("needs 1.28"), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert!(!has);
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn an_engine_subscriber_without_a_feed_should_get_the_outbox_of_any_session_once() {
    let harness = Harness::start("engine-sub");
    let engine_only = harness.client().await;
    let both = harness.client().await;
    let mut engine_events = engine_only.events();
    let mut both_events = both.events();
    engine_only.subscribe_engine().await.unwrap();
    both.subscribe(Some(sid("s1"))).await.unwrap();
    both.subscribe_engine().await.unwrap();
    let entry: navak_ipc::OutboxEntry = serde_json::from_value(json!({
        "id": "o1", "session_id": "s1", "class": "git_push", "recipient": "origin",
        "text": "git push", "source": "agent", "idempotency_key": "k", "state": "pending",
        "edited": false, "revision": 0, "created_at": 1
    }))
    .unwrap();
    let added = Event::OutboxAdded {
        entry: Box::new(entry),
    };

    harness.bus.publish(&Event::QueueChanged {
        transition: None,
        session_id: sid("s1"),
    });
    harness.bus.publish(&added);
    let engine_got = timeout(WAIT, engine_events.next()).await.unwrap();
    let both_first = timeout(WAIT, both_events.next()).await.unwrap();
    let both_second = timeout(WAIT, both_events.next()).await.unwrap();
    let engine_more = timeout(Duration::from_millis(300), engine_events.next()).await;
    let both_more = timeout(Duration::from_millis(300), both_events.next()).await;

    assert_eq!(engine_got, Some(added.clone()));
    assert_eq!(
        (both_first, both_second),
        (
            Some(Event::QueueChanged {
                transition: None,
                session_id: sid("s1")
            }),
            Some(added)
        )
    );
    assert!(engine_more.is_err() && both_more.is_err());
    harness.stop().await;
}

// ----- added in protocol 1.33 -----

#[tokio::test]
async fn providers_should_not_be_sent_to_a_1_32_engine() {
    let pipe = format!(
        r"\\.\pipe\navak-test-v1-32-providers-{}",
        std::process::id()
    );
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(32, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    let provider = navak_core::provider::ProviderId::parse("p-deepseek").unwrap();
    let new = navak_core::model::NewSession {
        agent: AgentKind::Claude,
        cwd: r"C:\w".to_owned(),
        title: None,
        class: SessionClass::Interactive,
        model: None,
        effort: None,
        permission_mode: None,
        mcp_profile: None,
        provider: Some(provider.clone()),
    };

    let results = [
        client.providers_list().await.map(|_| ()),
        client.providers_refresh(None).await.map(|_| ()),
        client
            .providers_set_key(provider.clone(), SecretValue::new("sk-live-provider-123"))
            .await,
        client.providers_set_default(provider.clone()).await,
        client
            .set_session_provider(navak_ipc::SetSessionProvider {
                id: sid("s1"),
                provider: provider.clone(),
                model: None,
                confirm: true,
            })
            .await
            .map(|_| ()),
        client
            .provider_models_list(AgentKind::Claude, provider.clone())
            .await
            .map(|_| ()),
        // An older engine would ignore the provider and run the session on the user's
        // own sign-in: the client refuses before sending.
        client.create_session(new).await.map(|_| ()),
    ];
    let has = client.has_providers();
    drop(client);
    let _ = engine.await;

    for result in results {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains("needs 1.33"), "{message}");
                assert!(!message.contains("sk-live-provider-123"), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert!(!has);
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.34 -----

#[tokio::test]
async fn skills_should_not_be_sent_to_a_1_33_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-33-skills-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(33, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let results = [
        client.skills_list(None).await.map(|_| ()),
        client
            .skills_set_state(navak_ipc::SetSkillState {
                agent: AgentKind::Claude,
                name: "pdf".to_owned(),
                state: "off".to_owned(),
                scope: None,
                cwd: None,
                skill_md: None,
            })
            .await,
        client.skills_search("pdf".to_owned()).await.map(|_| ()),
        client
            .skills_preview(navak_ipc::PreviewSkill {
                repo: "anthropics/skills".to_owned(),
                skill: Some("pdf".to_owned()),
                path: None,
                commit: None,
                cwd: None,
            })
            .await
            .map(|_| ()),
        client
            .skills_install(navak_ipc::InstallSkill {
                preview_id: "p1".to_owned(),
                hash: "h".to_owned(),
                agent: AgentKind::Claude,
                scope: navak_ipc::SkillScope::User,
                cwd: None,
                overwrite: false,
                accept_risks: false,
            })
            .await
            .map(|_| ()),
    ];
    let has = client.has_skills();
    drop(client);
    let _ = engine.await;

    for result in results {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains("needs 1.34"), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert!(!has);
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

// ----- added in protocol 1.35 -----

#[tokio::test]
async fn notes_should_not_be_sent_to_a_1_34_engine() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-34-notes-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(34, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();

    let results = [
        client
            .notes_list(navak_ipc::ListNotes::default())
            .await
            .map(|_| ()),
        client
            .notes_search(navak_ipc::SearchNotes {
                query: "x".to_owned(),
                limit: None,
            })
            .await
            .map(|_| ()),
        client.notes_read("a.md".to_owned()).await.map(|_| ()),
        client
            .notes_capture(navak_ipc::CaptureNote {
                text: "token sk-live-notes-123".to_owned(),
                ..navak_ipc::CaptureNote::default()
            })
            .await
            .map(|_| ()),
    ];
    let has = client.has_notes();
    let skills = client.has_skills();
    drop(client);
    let _ = engine.await;

    for result in results {
        match result {
            Err(navak_ipc::ClientError::UnsupportedVersion { message }) => {
                assert!(message.contains("needs 1.35"), "{message}");
                assert!(!message.contains("sk-live-notes-123"), "{message}");
            }
            other => panic!("expected a refusal before sending, got {other:?}"),
        }
    }
    assert!(!has);
    assert!(skills);
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
}

#[tokio::test]
async fn document_preview_sends_the_theme_only_from_1_53() {
    for minor in [52, 53] {
        let pipe = format!(
            r"\\.\pipe\navak-test-v1-{minor}-theme-{}",
            std::process::id()
        );
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("test", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let page = client
            .artifact_library(navak_ipc::ArtifactLibraryRequest::RenderPage {
                id: "note".into(),
                version: 1,
                index: 0,
                theme: Some(navak_ipc::ArtifactPageTheme::Dark),
            })
            .await
            .unwrap();
        assert!(matches!(
            page,
            navak_ipc::ArtifactLibraryReply::RenderedPage { .. }
        ));
        drop(client);
        engine.await.unwrap();
        assert_eq!(*methods.lock().unwrap(), ["hello", "artifacts.library"]);
    }
}

#[tokio::test]
async fn preview_navigation_requires_1_53_on_both_ends() {
    let pipe = format!(r"\\.\pipe\navak-test-v1-52-nav-{}", std::process::id());
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(52, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    let result = client
        .preview_navigate(navak_ipc::PreviewNavigateRequest {
            view_id: 1,
            action: navak_ipc::PreviewNavigateAction::Visit {
                address: "/private-fixture".into(),
            },
        })
        .await;
    assert!(
        matches!(result, Err(navak_ipc::ClientError::UnsupportedVersion { message }) if message.contains("preview.navigate needs 1.53") && !message.contains("private-fixture"))
    );
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);

    let harness = Harness::start("v1-52-preview-nav");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 52)).await;
    let _ = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"preview.navigate","params":{"view_id":1,"action":"read"}}"#)
        .await;
    assert_eq!(
        raw.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    harness.stop().await;
}

#[tokio::test]
async fn desktop_apps_requires_1_78_and_preserves_older_handshakes() {
    for minor in [76, 77, 78] {
        let pipe = unique_pipe(&format!("desktop-apps-{minor}"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("local-inventory", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let r = client
            .desktop_apps(navak_ipc::DesktopAppsRequest {
                session_id: SessionId("s".into()),
                after_pid: 7,
                include_titles: false,
            })
            .await;
        if minor < 78 {
            assert!(matches!(r, Err(ClientError::UnsupportedVersion { .. })));
        } else {
            let page = r.unwrap();
            assert_eq!(page.apps.len(), 1);
            assert!(page.apps[0].title.is_none());
        }
        drop(client);
        engine.await.unwrap();
        assert_eq!(
            *methods.lock().unwrap(),
            if minor < 78 {
                vec!["hello"]
            } else {
                vec!["hello", "desktop.apps"]
            }
        );
    }
}

#[tokio::test]
async fn desktop_snapshot_is_sent_only_at_1_77() {
    for minor in [76, 77] {
        let pipe = unique_pipe(&format!("snapshot-{minor}"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("snapshot-fixture", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let reply = client
            .desktop_snapshot(navak_ipc::DesktopSnapshotRequest {
                session_id: SessionId("s".into()),
                target: "fixture".into(),
            })
            .await;
        if minor == 76 {
            assert!(matches!(reply, Err(ClientError::UnsupportedVersion { .. })));
        } else {
            assert_eq!(reply.unwrap().text, "public fixture");
        }
        drop(client);
        engine.await.unwrap();
        assert_eq!(
            *methods.lock().unwrap(),
            if minor == 76 {
                vec!["hello"]
            } else {
                vec!["hello", "desktop.snapshot"]
            }
        );
    }
}

#[tokio::test]
async fn native_port_capabilities_negotiate_with_old_engines() {
    for minor in 70..=76 {
        let pipe = unique_pipe(&format!("native-port-{minor}"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("synthetic-port-fixture", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let poll = client
            .browser_host_state(navak_ipc::HostStopState {
                stopped: false,
                receipt: None,
                family: Some(navak_ipc::NativeBrowserFamily::Firefox),
            })
            .await;
        let status = client.browser_status().await;
        if minor < 71 {
            assert!(matches!(poll, Err(ClientError::UnsupportedVersion { .. })));
            assert!(matches!(
                status,
                Err(ClientError::UnsupportedVersion { .. })
            ));
        } else {
            assert!(poll.unwrap().stop.is_none());
            let status = status.unwrap();
            assert_eq!(status.hosts, 1);
            if minor < 76 {
                assert_eq!(status.ports, None)
            } else {
                assert_eq!(
                    status.ports.unwrap(),
                    [navak_ipc::NativePortStatus {
                        family: navak_ipc::NativeBrowserFamily::Firefox,
                        capabilities: vec![navak_ipc::NativePortCapability::Stop]
                    }]
                );
            }
        }
        drop(client);
        engine.await.unwrap();
        let expected = if minor < 71 {
            vec!["hello"]
        } else {
            vec!["hello", "browser.host_state", "browser.status"]
        };
        assert_eq!(*methods.lock().unwrap(), expected);
    }
}

#[tokio::test]
async fn preview_tabs_require_1_54_on_both_ends() {
    for minor in [53, 54] {
        let pipe = unique_pipe(&format!("v1-{minor}-preview-tabs"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("test", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let result = client
            .preview_tabs(navak_ipc::PreviewTabsRequest {
                view_id: 7,
                action: navak_ipc::PreviewTabAction::Read,
            })
            .await;
        drop(client);
        engine.await.unwrap();
        if minor == 53 {
            assert!(
                matches!(result, Err(ClientError::UnsupportedVersion { message }) if message.contains("preview.tabs needs 1.54"))
            );
            assert_eq!(*methods.lock().unwrap(), ["hello"]);
        } else {
            assert_eq!(
                result.unwrap(),
                navak_ipc::PreviewTabs {
                    active: 2,
                    items: vec![4, 2],
                    rejected: false
                }
            );
            assert_eq!(*methods.lock().unwrap(), ["hello", "preview.tabs"]);
        }
    }

    let harness = Harness::start("v1-53-preview-tabs");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 53)).await;
    let _ = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"preview.tabs","params":{"view_id":7,"action":"read"}}"#)
        .await;
    assert_eq!(
        raw.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    harness.stop().await;
}

#[tokio::test]
async fn dictation_requires_1_55_on_both_ends() {
    let request = navak_ipc::DictationRequest::Cancel {
        take: 9.try_into().unwrap(),
    };
    for minor in [54, 55] {
        let pipe = unique_pipe(&format!("v1-{minor}-dictation"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("test", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let result = client.dictate(request).await;
        drop(client);
        engine.await.unwrap();
        if minor == 54 {
            assert!(matches!(
                result,
                Err(ClientError::UnsupportedVersion { .. })
            ));
            assert_eq!(*methods.lock().unwrap(), ["hello"]);
        } else {
            assert_eq!(result.unwrap(), navak_ipc::DictationReply::Cancelled);
            assert_eq!(*methods.lock().unwrap(), ["hello", "voice.dictate"]);
        }
    }
    let harness = Harness::start("v1-54-dictation");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 54)).await;
    let _ = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"voice.dictate","params":{"action":"cancel","take":9}}"#)
        .await;
    assert_eq!(
        raw.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    harness.stop().await;
}

#[tokio::test]
async fn preview_record_requires_1_58_and_a_registered_desktop() {
    use navak_ipc::{PreviewRecordAction, PreviewRecordRequest};
    let req = PreviewRecordRequest {
        view_id: 7u64.try_into().unwrap(),
        tab: 2u32.try_into().unwrap(),
        ticket: 9u64.try_into().unwrap(),
        frames: 0,
        action: PreviewRecordAction::Start,
    };
    for minor in [57, 58] {
        let pipe = unique_pipe(&format!("recording-v1-{minor}"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, methods.clone()).await;
        let mut config = ClientConfig::new("test", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let result = client.preview_record(req).await;
        drop(client);
        engine.await.unwrap();
        if minor == 57 {
            assert!(matches!(
                result,
                Err(ClientError::UnsupportedVersion { .. })
            ));
            assert_eq!(*methods.lock().unwrap(), ["hello"]);
        } else {
            assert!(result.unwrap().answers(req));
            assert_eq!(*methods.lock().unwrap(), ["hello", "preview.record"]);
        }
    }
    for (minor, code) in [(57, "unsupported_version"), (58, "forbidden")] {
        let harness = Harness::start("recording-non-desktop");
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        let _ = raw.recv().await.unwrap();
        raw.send(r#"{"id":2,"method":"preview.record","params":{"view_id":7,"tab":2,"ticket":9,"action":"start","frames":0}}"#).await;
        assert_eq!(raw.recv().await.unwrap()["error"]["code"], code);
        harness.stop().await;
    }
}

#[tokio::test]
async fn a_preview_selection_needs_1_56_on_each_peer() {
    let request: navak_ipc::PreviewPickRequest = serde_json::from_value(json!({
        "view_id":7, "tab":2, "ticket":9, "action":"start",
        "retained":[{"tag":"main","selector":":root"}]
    }))
    .unwrap();
    for minor in [55, 56, 59, 60] {
        let pipe = unique_pipe(&format!("v1-{minor}-preview-pick"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("test", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let result = client.preview_pick(request.clone()).await;
        drop(client);
        engine.await.unwrap();
        if minor == 55 {
            assert!(matches!(
                result,
                Err(ClientError::UnsupportedVersion { .. })
            ));
            assert_eq!(*methods.lock().unwrap(), ["hello"]);
        } else {
            assert!(result.unwrap().answers(&request));
            assert_eq!(*methods.lock().unwrap(), ["hello", "preview.pick"]);
        }
    }
    let harness = Harness::start("v1-55-preview-pick");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 55)).await;
    let _ = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"preview.pick","params":{"view_id":7,"tab":2,"ticket":9,"action":"read"}}"#).await;
    assert_eq!(
        raw.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    harness.stop().await;
    let harness = Harness::start("v1-59-preview-draft");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 59)).await;
    let _ = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"preview.pick","params":{"view_id":7,"tab":2,"ticket":9,"action":"start","retained":[]}}"#).await;
    assert_eq!(
        raw.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    harness.stop().await;
}

// ----- added in protocol 1.36 -----

/// The engine events of protocol 1.35 as a client built against it decodes them: the
/// ones it knows, and anything else as unknown.
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "event", content = "data")]
enum EventV135 {
    #[serde(rename = "engine.notice")]
    EngineNotice { message: String },
    #[serde(untagged)]
    Unknown { event: String },
}

#[tokio::test]
async fn a_1_35_client_should_skip_the_fingerprints_and_read_what_follows() {
    let harness = Harness::start("v1-35-client");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 35)).await;
    let _welcome = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"engine.subscribe"}"#).await;
    let subscribed = raw.recv().await.unwrap();

    harness.bus.publish(&Event::SecretsFingerprints(Box::new(
        navak_ipc::KnownFingerprints {
            feed_rules: true,
            fingerprints: navak_ipc::FingerprintData(json!({"salt": vec![1u8; 32],
                    "entries": [{"probe": 3, "len": 24, "tag": vec![2u8; 16], "kind": 0}]})),
        },
    )));
    harness.bus.publish(&Event::EngineNotice {
        missed_session_events: false,
        level: navak_ipc::NoticeLevel::Info,
        message: "after".to_owned(),
    });
    let first = raw.recv().await.unwrap();
    let second = raw.recv().await.unwrap();

    assert_eq!(subscribed["result"], Value::Null);
    match serde_json::from_value::<EventV135>(first).unwrap() {
        EventV135::Unknown { event } => assert_eq!(event, "secrets.fingerprints"),
        other => panic!("{other:?}"),
    }
    match serde_json::from_value::<EventV135>(second).unwrap() {
        EventV135::EngineNotice { message } => assert_eq!(message, "after"),
        other => panic!("{other:?}"),
    }
    harness.stop().await;
}

#[tokio::test]
async fn sending_picks_requires_1_60_on_both_peers_and_a_verified_desktop() {
    let params = json!({
        "message":{"id":"s","text":"t","client_message_id":"op"},
        "picks":[{"tag":"main","selector":":root"}]
    });
    for (minor, server_error) in [(59, "unsupported_version"), (60, "forbidden")] {
        let pipe = unique_pipe("send-picked-client");
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("navak-app", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let request: navak_ipc::SendPicked = serde_json::from_value(params.clone()).unwrap();
        let result = client.send_picked(request.message, request.picks).await;
        drop(client);
        engine.await.unwrap();
        if minor < 60 {
            assert!(matches!(
                result,
                Err(ClientError::UnsupportedVersion { .. })
            ));
            assert_eq!(*methods.lock().unwrap(), ["hello"]);
        } else {
            assert!(result.unwrap().already_accepted);
            assert_eq!(*methods.lock().unwrap(), ["hello", "sessions.send_picked"]);
        }

        let harness = Harness::start("send-picked-no-desktop");
        let mut raw = harness.raw().await;
        let hello = json!({"id":1,"method":"hello","params":{
            "protocol_version":{"major":1,"minor":minor},"client_name":"navak-app","client_version":"0"
        }});
        raw.send(&hello.to_string()).await;
        let _welcome = raw.recv().await.unwrap();
        raw.send(&json!({"id":2,"method":"sessions.send_picked","params":params}).to_string())
            .await;
        assert_eq!(raw.recv().await.unwrap()["error"]["code"], server_error);
        harness.stop().await;
    }
}

#[tokio::test]
async fn pairing_owner_methods_require_1_59_on_both_peers() {
    use navak_ipc::{PairingConfirm, PairingScope};
    for minor in [58, 59] {
        let pipe = unique_pipe(&format!("v1-{minor}-pairing"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("test", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let offer = client.pairing_offer("https://box.test").await;
        let list = client.pairing_list().await;
        let confirm = client
            .pairing_confirm(PairingConfirm {
                id: "fixture".into(),
                key_fingerprint: "printed".into(),
                check_code: "09".into(),
                scopes: vec![PairingScope::Read, PairingScope::Approve],
            })
            .await;
        let refuse = client.pairing_refuse("fixture").await;
        drop(client);
        engine.await.unwrap();
        if minor == 58 {
            for result in [offer.map(|_| ()), list.map(|_| ()), confirm, refuse] {
                assert!(matches!(
                    result,
                    Err(ClientError::UnsupportedVersion { .. })
                ));
            }
            assert_eq!(*methods.lock().unwrap(), ["hello"]);
        } else {
            assert_eq!(offer.unwrap().qr_modules, [true]);
            assert_eq!(list.unwrap().origin.as_deref(), Some("https://box.test"));
            confirm.unwrap();
            refuse.unwrap();
            assert_eq!(
                *methods.lock().unwrap(),
                [
                    "hello",
                    "pairing.offer",
                    "pairing.list",
                    "pairing.confirm",
                    "pairing.refuse"
                ]
            );
        }
    }
    for (minor, code) in [(58, "unsupported_version"), (59, "forbidden")] {
        let harness = Harness::start("pairing-non-desktop");
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        let _welcome = raw.recv().await.unwrap();
        for request in [
            r#"{"id":2,"method":"pairing.offer","params":{"origin":"https://box.test"}}"#,
            r#"{"id":3,"method":"pairing.list"}"#,
            r#"{"id":4,"method":"pairing.confirm","params":{"id":"fixture","key_fingerprint":"printed","check_code":"09","scopes":[]}}"#,
            r#"{"id":5,"method":"pairing.refuse","params":{"id":"fixture"}}"#,
        ] {
            raw.send(request).await;
            assert_eq!(raw.recv().await.unwrap()["error"]["code"], code);
        }
        harness.stop().await;
    }
}

#[tokio::test]
async fn device_management_requires_1_57_on_both_peers() {
    for minor in [56, 57] {
        let pipe = unique_pipe(&format!("v1-{minor}-devices"));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = old_engine(minor, &pipe, Arc::clone(&methods)).await;
        let mut config = ClientConfig::new("test", "0");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        let page = client.devices_list(None).await;
        let revoked = client.devices_revoke("fixture").await;
        drop(client);
        engine.await.unwrap();
        if minor == 56 {
            assert!(matches!(page, Err(ClientError::UnsupportedVersion { .. })));
            assert!(matches!(
                revoked,
                Err(ClientError::UnsupportedVersion { .. })
            ));
            assert_eq!(*methods.lock().unwrap(), ["hello"]);
        } else {
            assert!(page.unwrap().devices.is_empty());
            assert!(!revoked.unwrap().revoked);
            assert_eq!(
                *methods.lock().unwrap(),
                ["hello", "devices.list", "devices.revoke"]
            );
        }
    }
    let harness = Harness::start("v1-56-devices");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 56)).await;
    let _ = raw.recv().await.unwrap();
    for request in [
        r#"{"id":2,"method":"devices.list"}"#,
        r#"{"id":3,"method":"devices.revoke","params":{"id":"fixture"}}"#,
    ] {
        raw.send(request).await;
        assert_eq!(
            raw.recv().await.unwrap()["error"]["code"],
            "unsupported_version"
        );
    }
    harness.stop().await;
}

#[tokio::test]
async fn theme_exchange_requires_1_63_on_both_peers() {
    let pipe = unique_pipe("theme-old-engine");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(62, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    assert!(matches!(
        client.sync_theme(Default::default()).await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);

    let harness = Harness::start("theme-old-client");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 62)).await;
    let _welcome = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"sync.theme"}"#).await;
    assert_eq!(
        raw.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    harness.stop().await;
}

#[tokio::test]
async fn slack_app_credentials_require_minor_68_and_a_desktop_peer() {
    let pipe = unique_pipe("slack-old");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(67, &pipe, Arc::clone(&methods)).await;
    let mut cfg = ClientConfig::new("test", "0");
    cfg.pipe_name = pipe;
    let client = Client::connect_with(cfg).await.unwrap();
    let app = navak_ipc::SlackApplication {
        client_id: navak_ipc::SecretValue::new("fixture-client"),
        client_secret: navak_ipc::SecretValue::new("fixture-secret"),
    };
    assert!(matches!(
        client.configure_slack(app).await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    let harness = Harness::start("slack-window");
    for (minor, expected) in [(67, "unsupported_version"), (68, "forbidden")] {
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        raw.recv().await.unwrap();
        raw.send(r#"{"id":2,"method":"mcp.connector.slack.configure","params":{"client_id":"fixture-client","client_secret":"fixture-secret"}}"#).await;
        let reply = raw.recv().await.unwrap();
        assert_eq!(reply["error"]["code"], expected);
        assert!(!reply.to_string().contains("fixture-secret"));
    }
    harness.stop().await;
}

#[tokio::test]
async fn colour_invitations_require_minor_66_without_changing_theme_only_support() {
    let pipe = unique_pipe("appearance-peer-old");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(65, &pipe, Arc::clone(&methods)).await;
    let mut cfg = ClientConfig::new("test", "0");
    cfg.pipe_name = pipe;
    let client = Client::connect_with(cfg).await.unwrap();
    assert!(matches!(
        client
            .theme_peer(navak_ipc::ThemePeerRequest::OfferColors {
                origin: "https://local.test".into()
            })
            .await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    let harness = Harness::start("appearance-peer-old-window");
    for (minor, expected) in [(65, "unsupported_version"), (66, "forbidden")] {
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        let _ = raw.recv().await.unwrap();
        raw.send(r#"{"id":2,"method":"sync.theme_peer","params":{"action":"offer_colors","origin":"https://local.test"}}"#).await;
        assert_eq!(raw.recv().await.unwrap()["error"]["code"], expected);
    }
    harness.stop().await;
}

#[tokio::test]
async fn theme_peer_management_requires_minor_64_on_both_ends() {
    let pipe = unique_pipe("theme-peer-old");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(63, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    assert!(matches!(
        client.theme_peer(navak_ipc::ThemePeerRequest::Status).await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    let harness = Harness::start("theme-peer-role");
    for (minor, code) in [(63, "unsupported_version"), (64, "forbidden")] {
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        let _ = raw.recv().await.unwrap();
        raw.send(r#"{"id":2,"method":"sync.theme_peer","params":{"action":"status"}}"#)
            .await;
        assert_eq!(raw.recv().await.unwrap()["error"]["code"], code);
    }
    harness.stop().await;
}

#[tokio::test]
async fn plugin_session_feed_checks_both_protocol_versions_and_the_owner_role() {
    let pipe = unique_pipe("session-feed-old-engine");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let old = old_engine(79, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    let request = navak_ipc::PluginRequest::InSession {
        id: "test-plugin".into(),
        review: "test-review".into(),
        session: navak_core::model::SessionId("11111111-1111-4111-8111-111111111111".into()),
        operation: navak_ipc::SessionPluginAction::Panel("feed".into()),
    };
    assert!(matches!(
        client.plugins(request.clone()).await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    old.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    let call = serde_json::json!({"id": 2, "method": "plugins.manage", "params": request});
    let current = Harness::start("session-feed-versions");
    let mut owner = current.raw().await;
    owner.send(&hello_line_with(1, 79)).await;
    let _ = owner.recv().await.unwrap();
    owner.send(&call.to_string()).await;
    assert_eq!(
        owner.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    drop(owner);
    current.stop().await;

    // Use the production role resolver with an empty install directory.
    // The process opening the named pipe is outside that installation.
    let install = tempfile::tempdir().unwrap();
    let foreign = Harness::start_with("session-feed-foreign-client", |config| {
        let dirs = navak_win::pipe_peer::InstallDirs::new([install.path().to_owned()]);
        config.roles = Some(Arc::new(navak_ipc::roles::JobRoles::new(dirs)));
    });
    let mut caller = foreign.raw().await;
    caller.send(&hello_line_with(1, 80)).await;
    let welcome = caller.recv().await.unwrap();
    assert!(welcome.get("result").is_some(), "{welcome}");
    caller.send(&call.to_string()).await;
    assert_eq!(caller.recv().await.unwrap()["error"]["code"], "forbidden");
    drop(caller);
    foreign.stop().await;
}

#[tokio::test]
async fn activated_commands_require_minor_72_on_both_ends() {
    use navak_ipc::PluginRequest;
    let pipe = unique_pipe("palette-old-engine");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(71, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    let harness = Harness::start("palette-old-client");
    for request in [
        PluginRequest::ListCommands {
            id: "one".into(),
            review: "old".into(),
        },
        PluginRequest::RunCommand {
            id: "two".into(),
            review: "old".into(),
            command: "check".into(),
        },
    ] {
        assert!(matches!(
            client.plugins(request.clone()).await,
            Err(ClientError::UnsupportedVersion { .. })
        ));
        for minor in [69, 70, 71] {
            let mut raw = harness.raw().await;
            raw.send(&hello_line_with(1, minor)).await;
            let _ = raw.recv().await.unwrap();
            let call = serde_json::json!({"id":2,"method":"plugins.manage","params":request});
            raw.send(&call.to_string()).await;
            assert_eq!(
                raw.recv().await.unwrap()["error"]["code"],
                "unsupported_version"
            );
        }
    }
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    harness.stop().await;
}

#[tokio::test]
async fn installed_panel_requires_minor_69_on_both_ends() {
    let pipe = unique_pipe("plugin-panel-old-engine");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(68, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    assert!(matches!(
        client
            .plugins(navak_ipc::PluginRequest::RenderPanel {
                id: "hello".into(),
                review: "old".into(),
                panel: "greeting".into(),
            })
            .await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    assert!(matches!(
        client
            .plugins(navak_ipc::PluginRequest::ListPanels {
                id: "hello".into(),
                review: "old".into()
            })
            .await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    let harness = Harness::start("plugin-panel-old-client");
    for minor in [65, 66, 67, 68] {
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        let _ = raw.recv().await.unwrap();
        raw.send(r#"{"id":2,"method":"plugins.manage","params":{"action":"render_panel","id":"hello","review":"old","panel":"greeting"}}"#).await;
        assert_eq!(
            raw.recv().await.unwrap()["error"]["code"],
            "unsupported_version"
        );
        raw.send(r#"{"id":3,"method":"plugins.manage","params":{"action":"list_panels","id":"hello","review":"old"}}"#).await;
        assert_eq!(
            raw.recv().await.unwrap()["error"]["code"],
            "unsupported_version"
        );
    }
    harness.stop().await;
}

#[tokio::test]
async fn plugin_management_requires_minor_65_on_both_ends() {
    let pipe = unique_pipe("plugins-old-engine");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(64, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    assert!(matches!(
        client
            .plugins(navak_ipc::PluginRequest::List { after: None })
            .await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);
    let harness = Harness::start("plugins-old-client");
    let mut raw = harness.raw().await;
    raw.send(&hello_line_with(1, 64)).await;
    let _welcome = raw.recv().await.unwrap();
    raw.send(r#"{"id":2,"method":"plugins.manage","params":{"action":"list"}}"#)
        .await;
    assert_eq!(
        raw.recv().await.unwrap()["error"]["code"],
        "unsupported_version"
    );
    harness.stop().await;
}

#[tokio::test]
async fn desktop_policy_requires_minor_67_and_an_authenticated_peer() {
    let pipe = unique_pipe("desktop-policy-client-version");
    let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = old_engine(66, &pipe, Arc::clone(&methods)).await;
    let mut config = ClientConfig::new("test", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    assert!(matches!(
        client.desktop_reload().await,
        Err(ClientError::UnsupportedVersion { .. })
    ));
    drop(client);
    engine.await.unwrap();
    assert_eq!(*methods.lock().unwrap(), ["hello"]);

    let harness = Harness::start("desktop-policy-peer");
    for (minor, expected) in [(66, "unsupported_version"), (67, "forbidden")] {
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        let _ = raw.recv().await.unwrap();
        for request in [
            r#"{"id":2,"method":"desktop.check","params":{"session_id":"s","target":"fixture","action":"invoke"}}"#,
            r#"{"id":3,"method":"desktop.grant","params":{"session_id":"s","pending":"card"}}"#,
            r#"{"id":4,"method":"desktop.revoke","params":{"session_id":"s","target":"fixture"}}"#,
            r#"{"id":5,"method":"desktop.reload"}"#,
        ] {
            raw.send(request).await;
            assert_eq!(raw.recv().await.unwrap()["error"]["code"], expected);
        }
    }
    harness.stop().await;
}

#[tokio::test]
async fn desktop_card_gate_requires_protocol_170_and_an_installed_window() {
    let harness = Harness::start("desktop-card-peer");
    for (minor, expected) in [(69, "unsupported_version"), (70, "forbidden")] {
        let mut raw = harness.raw().await;
        raw.send(&hello_line_with(1, minor)).await;
        let _ = raw.recv().await.unwrap();
        for request in [
            r#"{"id":2,"method":"desktop.card.next"}"#,
            r#"{"id":3,"method":"desktop.card.decide","params":{"session_id":"s","id":"card","revision":2,"level":"view"}}"#,
            r#"{"id":4,"method":"desktop.request_access","params":{"session_id":"s","process_id":12,"level":"view"}}"#,
        ] {
            raw.send(request).await;
            assert_eq!(raw.recv().await.unwrap()["error"]["code"], expected);
        }
    }
}
