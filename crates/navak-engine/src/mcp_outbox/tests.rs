//! Calls of MCP tools in the outbox, end to end inside the engine: a real gateway with the
//! engine's gate, `navak-mcp`'s fake server (`examples/fake_mcp.rs`, built by
//! `cargo build -p navak-mcp --examples`), an MCP client standing in for the agent, the
//! outbox on an in-memory store and the sender.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use navak_core::mcp::{McpConfig, ServerName, ServerSpec, Transport};
use navak_core::model::{NewSession, SessionClass};
use navak_core::outbox::{OutboxActor, OutboxStep};
use navak_ipc::{
    DecideOutbox, EditOutbox, ErrorCode, Event, OutboxDecision, OutboxQuery, RetryOutbox,
};
use navak_mcp::GatewayOptions;
use navak_store::Db;
use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::json;

use super::*;
use crate::outbox_exec::{SendSettings, Sender};

const OPERATOR: &str = "test-operator-credential-0123";
/// A GitHub token in the shape the masking rules know.
const TOKEN_VALUE: &str = "ghp_TestOnly2TestOnly2TestOnly2TestOnly2";

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

fn fake_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("examples").join("fake_mcp.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "fake_mcp.exe not found above {}; run `cargo build -p navak-mcp --examples`",
                exe.display()
            )
        })
}

fn mailer(dir: &Path, extra: &[(&str, &str)]) -> ServerSpec {
    let mut env = std::collections::BTreeMap::new();
    env.insert("FAKE_MCP_OUTBOUND".to_owned(), "1".to_owned());
    env.insert(
        "FAKE_MCP_LOG".to_owned(),
        dir.join("mailer.log").display().to_string(),
    );
    env.insert(
        "FAKE_MCP_ARGS_LOG".to_owned(),
        dir.join("mailer.args").display().to_string(),
    );
    for (key, value) in extra {
        env.insert((*key).to_owned(), (*value).to_owned());
    }
    ServerSpec::new(
        ServerName::new("mailer").unwrap(),
        Transport::Stdio {
            command: fake_exe().display().to_string(),
            args: vec!["--fake".to_owned()],
            cwd: None,
            env,
            secret_env: Vec::new(),
        },
    )
}

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    outbox: Outbox,
    gateway: Arc<Gateway>,
    session: SessionId,
    events: Arc<Mutex<Vec<Event>>>,
    sender: Sender,
}

async fn session_in(store: &Store) -> SessionId {
    store
        .call(|db| {
            db.create_session(&NewSession {
                provider: None,
                agent: AgentKind::Claude,
                cwd: r"C:\p".to_owned(),
                title: Some("t".to_owned()),
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            })
        })
        .await
        .unwrap()
        .id
}

/// The engine's pieces around one gateway. `rules` is the owner's rule file, if any;
/// `gate_store` puts the outbox on another store than the sessions (it cannot write).
async fn fixture_with(rules: Option<&str>, broken_outbox: bool) -> Fixture {
    fixture_serving(rules, broken_outbox, |dir| vec![mailer(dir, &[])]).await
}

async fn fixture_serving(
    rules: Option<&str>,
    broken_outbox: bool,
    servers: impl FnOnce(&Path) -> Vec<ServerSpec>,
) -> Fixture {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let session = session_in(&store).await;
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let outbox_store = if broken_outbox {
        Store::spawn(Db::open_in_memory().unwrap()).unwrap()
    } else {
        store.clone()
    };
    let outbox = Outbox::with_publish(
        outbox_store,
        Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())),
    );
    let tool_rules = match rules {
        Some(text) => {
            std::fs::write(dir.path().join(crate::tool_rules::RULES_FILE), text).unwrap();
            ToolRules::load(dir.path(), Arc::new(|_| {}))
        }
        None => ToolRules::in_memory(),
    };
    let gate = McpOutboxGate::new(outbox.clone(), store.clone(), tool_rules);
    let mut options = GatewayOptions::new(OPERATOR, dir.path().join("catalogs"));
    // As in the engine: one set of known values for the outbox and the gateway.
    options.known = outbox.masking().known().clone();
    options.outbound = navak_mcp::OutboundOptions {
        enabled: true,
        gate: Arc::new(gate),
        ..navak_mcp::OutboundOptions::default()
    };
    let gateway = Arc::new(
        Gateway::start(
            McpConfig {
                servers: servers(dir.path()),
                profiles: Vec::new(),
            },
            options,
        )
        .await
        .unwrap(),
    );
    let sender = Sender::new(
        outbox.clone(),
        SendSettings {
            timeout: Duration::from_secs(20),
            env: Vec::new(),
            work_dir: dir.path().join("push-dirs"),
        },
    )
    .with_mcp(gateway.clone() as Arc<dyn McpSend>);
    Fixture {
        dir,
        store,
        outbox,
        gateway,
        session,
        events,
        sender,
    }
}

async fn fixture() -> Fixture {
    fixture_with(None, false).await
}

impl Fixture {
    /// The agent of the session, connected to the mailer through the gateway.
    async fn agent(&self) -> Client {
        let mut config = StreamableHttpClientTransportConfig::with_uri(
            self.gateway.url(&ServerName::new("mailer").unwrap()),
        );
        config.auth_header = Some(OPERATOR.to_owned());
        config.custom_headers.insert(
            http::HeaderName::from_static("x-navak-session"),
            http::HeaderValue::from_str(&self.session.0).unwrap(),
        );
        ().serve(StreamableHttpClientTransport::from_config(config))
            .await
            .unwrap()
    }

    /// Calls `tool` as the agent; the text it gets and whether it is an error.
    async fn call(&self, tool: &str, args: Value) -> (String, bool) {
        Self::call_with(self.agent().await, tool, args).await
    }

    async fn call_in_session(
        config: &navak_mcp::ClientMcpConfig,
        server: &str,
        tool: &str,
        args: Value,
    ) -> (String, bool) {
        let (_, url) = config
            .servers()
            .iter()
            .find(|(name, _)| name == server)
            .unwrap();
        let mut http = StreamableHttpClientTransportConfig::with_uri(url.clone());
        http.auth_header = Some(config.expose_token().into());
        let client = ().serve(StreamableHttpClientTransport::from_config(http)).await.unwrap();
        Self::call_with(client, tool, args).await
    }

    async fn call_with(client: Client, tool: &str, args: Value) -> (String, bool) {
        let Value::Object(args) = args else {
            panic!("arguments must be an object")
        };
        let result = client
            .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
            .await
            .unwrap();
        client.cancel().await.unwrap();
        let value = serde_json::to_value(&result).unwrap();
        (
            value["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            value["isError"].as_bool().unwrap_or(false),
        )
    }

    async fn entries(&self) -> Vec<OutboxEntry> {
        self.outbox
            .list(OutboxQuery::default())
            .await
            .unwrap()
            .entries
    }

    async fn only_entry(&self) -> OutboxEntry {
        let entries = self.entries().await;
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries.into_iter().next().unwrap()
    }

    async fn approve(&self, id: &str, op: &str) -> Result<(), navak_ipc::RpcError> {
        self.outbox
            .decide(DecideOutbox {
                id: id.to_owned(),
                decision: OutboxDecision::Approve,
                operation_id: op.to_owned(),
                expected_revision: Some(self.entry(id).await.revision),
            })
            .await
            .map(|_| ())
    }

    async fn entry(&self, id: &str) -> OutboxEntry {
        self.outbox.get(id.to_owned()).await.unwrap().entry
    }

    /// The arguments the fake server received, one per call that reached it.
    fn received(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("mailer.args"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn published(&self) -> String {
        format!("{:?}", self.events.lock().unwrap())
            + &self
                .events
                .lock()
                .unwrap()
                .iter()
                .map(|e| serde_json::to_string(e).unwrap())
                .collect::<String>()
    }

    async fn shutdown(self) {
        self.gateway.shutdown(Duration::from_secs(5)).await;
    }
}

fn email() -> Value {
    json!({ "to": "boss@example.org", "subject": "report", "body": "numbers attached" })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_grant_should_hold_each_mcp_outbox_class_before_delivery() {
    let f = fixture_serving(None, false, |dir| {
        ["gmail", "slack", "github", "bluesky"]
            .map(|name| {
                let mut spec = mailer(dir, &[("FAKE_MCP_CLASS_TEST", "1")]);
                spec.name = ServerName::new(name).unwrap();
                spec
            })
            .into()
    })
    .await;
    let config = f
        .gateway
        .client_config(navak_core::mcp::ALL_PROFILE, &f.session.0)
        .unwrap();
    let cases = [
        ("gmail", "send_email", "message"),
        ("slack", "send_message", "message"),
        ("github", "add_issue_comment", "comment"),
        ("github", "create_pull_request", "pull_request"),
        ("github", "push_files", "git_push"),
        ("github", "create_release", "publish"),
        ("bluesky", "post_tweet", "post"),
    ];
    for (server, tool, class) in cases {
        let args = match tool {
            "send_email" => email(),
            "send_message" => json!({"to":"fixture","text":"fixture"}),
            _ => json!({}),
        };
        let (message, refused) = Fixture::call_in_session(&config, server, tool, args).await;
        assert!(
            refused && message.contains("waits for a person"),
            "{server}/{tool}: {message}"
        );
        let entries = f.entries().await;
        let matches: Vec<_> = entries
            .iter()
            .filter(|entry| {
                entry
                    .mcp
                    .as_ref()
                    .is_some_and(|call| call.server == server && call.tool == tool)
            })
            .collect();
        assert_eq!(matches.len(), 1);
        let entry = matches[0];
        assert_eq!(entry.session_id, f.session);
        assert_eq!(entry.class, class);
        assert_eq!(entry.state, OutboxState::Pending);
        assert!(message.contains(&entry.id));
    }
    assert_eq!(f.entries().await.len(), cases.len());
    let (text, refused) =
        Fixture::call_in_session(&config, "gmail", "get_message", json!({"id":"control"})).await;
    assert!(!refused && text.contains("get_message done"));
    let log = std::fs::read_to_string(f.dir.path().join("mailer.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("call "))
            .collect::<Vec<_>>(),
        ["call get_message"]
    );
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outward_call_should_wait_in_the_outbox_and_run_once_only_after_approval() {
    let f = fixture().await;

    let (text, is_error) = f.call("send_email", email()).await;

    assert!(is_error && text.contains("waits for a person"), "{text}");
    let entry = f.only_entry().await;
    assert!(text.contains(&entry.id), "{text}");
    assert_eq!(
        (entry.state, entry.class.as_str(), entry.cwd.as_deref()),
        (OutboxState::Pending, "message", None)
    );
    assert_eq!(
        entry.mcp,
        Some(navak_core::outbox::OutboxMcp {
            server: "mailer".into(),
            tool: "send_email".into()
        })
    );
    assert_eq!(entry.recipient, "to: boss@example.org");
    assert_eq!(serde_json::from_str::<Value>(&entry.text).unwrap(), email());
    assert!(
        f.received().is_empty(),
        "nothing reaches the server before approval"
    );

    f.approve(&entry.id, "op-1").await.unwrap();
    f.sender.send(entry.id.clone()).await;

    let done = f.entry(&entry.id).await;
    assert_eq!((done.state, done.failure), (OutboxState::Sent, None));
    let result = done.result.unwrap();
    assert_eq!(result.check, OutboxCheck::ServerId);
    assert_eq!(result.sent_id.as_deref(), Some("<msg-1@fake>"));
    assert!(
        result.output_tail.contains("sent"),
        "{}",
        result.output_tail
    );
    assert_eq!(f.received(), [email()]);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_approvals_and_two_senders_should_send_the_call_once() {
    let f = fixture().await;
    f.call("send_email", email()).await;
    let entry = f.only_entry().await;

    let (a, b) = tokio::join!(
        f.approve(&entry.id, "window-a"),
        f.approve(&entry.id, "window-b")
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    tokio::join!(
        f.sender.send(entry.id.clone()),
        f.sender.send(entry.id.clone())
    );

    assert_eq!(f.entry(&entry.id).await.state, OutboxState::Sent);
    assert_eq!(f.received().len(), 1);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_between_the_mark_and_the_call_should_send_nothing() {
    let f = fixture().await;
    f.call("send_email", email()).await;
    let entry = f.only_entry().await;
    f.approve(&entry.id, "op-1").await.unwrap();
    f.outbox.begin_sending(entry.id.clone()).await.unwrap();

    // The next engine on the same database.
    let next = Outbox::with_publish(f.store.clone(), Arc::new(|_: &Event| {}));
    next.recover().await;
    f.sender.send(entry.id.clone()).await;

    let after = f.entry(&entry.id).await;
    assert_eq!(
        (after.state, after.failure),
        (OutboxState::Failed, Some(OutboxFailure::Interrupted))
    );
    assert!(f.received().is_empty());
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_repeating_the_call_should_find_one_entry_and_never_a_second_send() {
    let f = fixture().await;
    f.call("send_email", email()).await;
    // The same arguments in another order are the same call.
    let reordered =
        json!({ "body": "numbers attached", "to": "boss@example.org", "subject": "report" });
    let (again, _) = f.call("send_email", reordered.clone()).await;
    let entry = f.only_entry().await;
    assert!(
        again.contains("already") && again.contains(&entry.id),
        "{again}"
    );
    let added = f
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, Event::OutboxAdded { .. }))
        .count();
    assert_eq!(added, 1);

    f.approve(&entry.id, "op-1").await.unwrap();
    f.sender.send(entry.id.clone()).await;
    let (after_sent, is_error) = f.call("send_email", reordered).await;

    assert!(
        is_error && after_sent.contains("sent already"),
        "{after_sent}"
    );
    assert_eq!(f.entries().await.len(), 1);
    assert_eq!(f.received().len(), 1);
    // Another message is another call.
    f.call(
        "send_email",
        json!({ "to": "boss@example.org", "body": "other" }),
    )
    .await;
    assert_eq!(f.entries().await.len(), 2);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_that_changed_after_the_hold_should_be_refused_unsent() {
    let f = fixture().await;
    f.call("send_email", email()).await;
    let entry = f.only_entry().await;
    f.gateway
        .reload(McpConfig {
            servers: vec![mailer(f.dir.path(), &[("FAKE_MCP_SCHEMA", "v2")])],
            profiles: Vec::new(),
        })
        .await
        .unwrap();

    f.approve(&entry.id, "op-1").await.unwrap();
    f.sender.send(entry.id.clone()).await;

    let after = f.entry(&entry.id).await;
    assert_eq!(
        (after.state, after.failure),
        (OutboxState::Failed, Some(OutboxFailure::ToolChanged))
    );
    assert!(f.received().is_empty());
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_whose_answer_never_came_should_be_may_have_left_and_retried_only_with_the_flag() {
    let f = fixture().await;
    f.call("send_and_vanish", json!({ "to": "a@b.c" })).await;
    let entry = f.only_entry().await;
    f.approve(&entry.id, "op-1").await.unwrap();

    f.sender.send(entry.id.clone()).await;

    let after = f.entry(&entry.id).await;
    assert_eq!(
        (after.state, after.failure),
        (OutboxState::Failed, Some(OutboxFailure::OutcomeUnknown))
    );
    assert_eq!(f.received().len(), 1);
    let unconfirmed = f
        .outbox
        .retry(RetryOutbox {
            id: entry.id.clone(),
            operation_id: "retry-1".into(),
            may_have_left_ok: false,
            expected_revision: None,
        })
        .await
        .unwrap_err();
    assert_eq!(unconfirmed.code, ErrorCode::ConfirmationRequired);
    assert_eq!(f.entry(&entry.id).await.state, OutboxState::Failed);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rule_that_denies_should_refuse_before_the_outbox_and_one_that_allows_should_not_lift_a_hold()
 {
    let rules = "version = 1\n\
        [[rule]]\nid = 'no-mail'\naction = 'deny'\nmcp = 'mailer/send_email'\n\
        [[rule]]\nid = 'send-ok'\naction = 'allow'\nmcp = 'mailer/send_message'\n";
    let f = fixture_with(Some(rules), false).await;

    let (denied, denied_error) = f.call("send_email", email()).await;
    let (held, _) = f
        .call("send_message", json!({ "to": "a@b.c", "text": "hi" }))
        .await;

    assert!(denied_error && denied.contains("refused"), "{denied}");
    assert!(held.contains("waits for a person"), "{held}");
    let entries = f.entries().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].mcp.as_ref().map(|m| m.tool.as_str()),
        Some("send_message")
    );
    assert!(f.received().is_empty());
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_tool_should_be_held_a_safe_one_run_and_an_owners_allow_should_let_it_run() {
    let f = fixture().await;

    let (held, _) = f.call("echo", json!({ "text": "hello" })).await;
    let (read, read_error) = f.call("get_message", json!({ "id": "m1" })).await;

    assert!(held.contains("waits for a person"), "{held}");
    assert_eq!(f.only_entry().await.class, "unknown");
    assert!(!read_error && read == "get_message done", "{read}");
    f.shutdown().await;

    let rules = "version = 1\n[[rule]]\nid = 'echo-ok'\naction = 'allow'\nmcp = 'mailer/echo'\n";
    let f = fixture_with(Some(rules), false).await;
    let (ran, ran_error) = f.call("echo", json!({ "text": "hello" })).await;
    assert!(!ran_error && ran == "hello", "{ran}");
    assert!(f.entries().await.is_empty());
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outbox_that_cannot_take_the_call_should_refuse_it() {
    let f = fixture_with(None, true).await;

    let (text, is_error) = f.call("send_email", email()).await;

    assert!(is_error && text.contains("refused"), "{text}");
    assert!(f.entries().await.is_empty());
    assert!(f.received().is_empty());
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_in_the_arguments_should_be_masked_in_view_and_whole_when_sent() {
    let f = fixture().await;
    let args = json!({ "to": TOKEN_VALUE, "subject": "key", "body": format!("use {TOKEN_VALUE}") });

    f.call("send_email", args.clone()).await;
    let entry = f.only_entry().await;
    f.approve(&entry.id, "op-1").await.unwrap();
    f.sender.send(entry.id.clone()).await;

    let done = f.entry(&entry.id).await;
    let shown = format!(
        "{} {} {}",
        done.text,
        done.recipient,
        serde_json::to_string(&done).unwrap()
    );
    assert!(!shown.contains(TOKEN_VALUE), "{shown}");
    assert!(
        done.text.contains("‹secret: github-token›"),
        "{}",
        done.text
    );
    assert!(!f.published().contains(TOKEN_VALUE));
    assert_eq!(done.state, OutboxState::Sent);
    assert_eq!(f.received(), [args]);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_known_value_learned_after_start_should_be_masked_in_the_entry_and_sent_whole() {
    // Fake and plain: no rule takes it for a key.
    let value = "plain-owner-mail-value";
    let basic = "cGxhaW4tb3duZXItbWFpbC12YWx1ZQ==";
    let f = fixture().await;
    f.outbox.masking().learn(value);
    let args = json!({
        "to": "boss@example.org",
        "subject": format!("pass {value}"),
        "body": format!("Authorization: Basic {basic}"),
    });

    f.call("send_email", args.clone()).await;
    let entry = f.only_entry().await;
    f.approve(&entry.id, "op-1").await.unwrap();
    f.sender.send(entry.id.clone()).await;

    let done = f.entry(&entry.id).await;
    let shown = serde_json::to_string(&done).unwrap();
    for leaked in [value, "cGxhaW4tb3duZXI"] {
        assert!(!shown.contains(leaked), "{shown}");
        assert!(!f.published().contains(leaked));
    }
    assert_eq!(
        done.text.matches("known-secret").count(),
        2,
        "{}",
        done.text
    );
    assert_eq!(done.state, OutboxState::Sent);
    assert_eq!(f.received(), [args]);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_of_another_field_should_keep_a_known_value_and_send_it_whole() {
    let value = "plain-owner-mail-value";
    let f = fixture().await;
    f.outbox.masking().learn(value);
    let args =
        json!({ "to": "boss@example.org", "subject": "key", "body": format!("use {value}") });
    f.call("send_email", args).await;
    let entry = f.only_entry().await;
    let mut view: Value = serde_json::from_str(&entry.text).unwrap();
    assert!(
        view["body"].as_str().unwrap().contains("known-secret"),
        "{}",
        entry.text
    );

    view["subject"] = json!("the key");
    let edited = f
        .outbox
        .edit(EditOutbox {
            id: entry.id.clone(),
            text: view.to_string(),
            translation: None,
        })
        .await
        .unwrap();
    f.approve(&entry.id, "op-1").await.unwrap();
    f.sender.send(entry.id.clone()).await;

    assert!(edited.edited && !edited.text.contains(value));
    assert_eq!(
        f.received(),
        [json!({ "to": "boss@example.org", "subject": "the key", "body": format!("use {value}") })]
    );
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_arguments_should_be_shown_unchanged_with_known_values_set() {
    let f = fixture().await;
    f.outbox.masking().learn("plain-owner-mail-value");
    let body = "fn total(items: &[Item]) -> u64 { items.iter().map(|i| i.price).sum() }";
    let args = json!({ "to": "boss@example.org", "subject": "code", "body": body });

    f.call("send_email", args).await;
    let entry = f.only_entry().await;

    let view: Value = serde_json::from_str(&entry.text).unwrap();
    assert_eq!(view["body"], json!(body), "{}", entry.text);
    assert!(!entry.text.contains("secret"), "{}", entry.text);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_persons_edit_should_be_what_is_sent_keeping_a_masked_secret_and_be_logged() {
    let f = fixture().await;
    let args =
        json!({ "to": "boss@example.org", "subject": "key", "body": format!("use {TOKEN_VALUE}") });
    f.call("send_email", args).await;
    let entry = f.only_entry().await;
    let mut view: Value = serde_json::from_str(&entry.text).unwrap();

    // A masked secret changed in place cannot be told from what it was.
    let mut in_place = view.clone();
    in_place["body"] = json!(format!("{} please", view["body"].as_str().unwrap()));
    let refused = f
        .outbox
        .edit(EditOutbox {
            id: entry.id.clone(),
            text: in_place.to_string(),
            translation: None,
        })
        .await
        .unwrap_err();
    let not_object = f
        .outbox
        .edit(EditOutbox {
            id: entry.id.clone(),
            text: "send it".into(),
            translation: None,
        })
        .await
        .unwrap_err();
    view["subject"] = json!("the key");
    view["to"] = json!("team@example.test");
    let edited = f
        .outbox
        .edit(EditOutbox {
            id: entry.id.clone(),
            text: view.to_string(),
            translation: None,
        })
        .await
        .unwrap();
    f.approve(&entry.id, "op-1").await.unwrap();
    f.sender.send(entry.id.clone()).await;

    assert_eq!(refused.code, ErrorCode::BadRequest);
    assert_eq!(not_object.code, ErrorCode::BadRequest);
    assert!(edited.edited && !edited.text.contains(TOKEN_VALUE));
    assert_eq!(edited.recipient, "to: team@example.test");
    let mut older_row = edited.clone();
    older_row.recipient = "to: old@example.test".into();
    assert_eq!(f.outbox.shown(older_row).recipient, edited.recipient);
    assert_eq!(
        f.received(),
        [
            json!({ "to": "team@example.test", "subject": "the key", "body": format!("use {TOKEN_VALUE}") })
        ]
    );
    let detail = f.outbox.get(entry.id.clone()).await.unwrap();
    assert_eq!(detail.entry.recipient, edited.recipient);
    assert!(
        detail
            .log
            .iter()
            .any(|r| r.step == OutboxStep::Edit && r.actor == OutboxActor::Owner)
    );
    assert_eq!(detail.entry.result.unwrap().revision, 1);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_error_of_the_server_should_be_recorded_masked() {
    let f = fixture().await;
    f.call("send_failing", json!({ "to": TOKEN_VALUE })).await;
    let entry = f.only_entry().await;
    f.approve(&entry.id, "op-1").await.unwrap();

    f.sender.send(entry.id.clone()).await;

    let done = f.entry(&entry.id).await;
    assert_eq!(
        (done.state, done.failure),
        (OutboxState::Failed, Some(OutboxFailure::SendFailed))
    );
    let tail = done.result.unwrap().output_tail;
    assert!(tail.contains("could not deliver"), "{tail}");
    assert!(!tail.contains(TOKEN_VALUE), "{tail}");
    f.shutdown().await;
}

#[test]
fn an_edited_recipient_is_masked_before_clipping_and_may_be_cleared() {
    let mask = |value: &str| value.replace("private address", "[masked]");
    assert_eq!(
        edited_recipient(r##"{"to":"private address","channel":"#updates"}"##, &mask).as_deref(),
        Some("channel: #updates; to: [masked]")
    );
    assert_eq!(
        edited_recipient(r#"{"body":"hi"}"#, &mask).as_deref(),
        Some("")
    );
}

#[test]
fn late_masks_merge_only_at_the_original_path_and_refuse_hidden_keys() {
    let late = |s: &str| {
        s.contains("fixture-private")
            .then(|| s.replace("fixture-private", "‹secret: known-secret›"))
    };
    let mask = |s: &str| late(s).unwrap_or_else(|| s.into());
    let shown = r#"{"old":"fixture-private","safe":"before"}"#;
    let sent = r#"{"old":"original-for-sending","safe":"before"}"#;
    assert!(
        merge_edit(
            "{}",
            shown,
            r#"{"missing":"original-for-sending"}"#,
            &mask,
            &late
        )
        .is_err()
    );
    for kept in ["fixture-private", "‹secret: known-secret›"] {
        let change = json!({"old":kept,"safe":"after"});
        let (raw, view) = merge_edit(&change.to_string(), shown, sent, &mask, &late).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&raw).unwrap(),
            json!({"old":"original-for-sending","safe":"after"})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&view).unwrap()["old"],
            "‹secret: known-secret›"
        );
    }
    assert!(
        merge_edit(
            r#"{"new":"‹secret: known-secret›"}"#,
            shown,
            sent,
            &mask,
            &late
        )
        .is_err()
    );
    for old in [
        r#"{"fixture-private":0}"#,
        r#"{"x":{"‹secret: field›":0}}"#,
        r#"{"broken":"#,
    ] {
        assert!(merge_edit("{}", old, sent, &mask, &late).is_err());
    }
}

#[test]
fn an_edit_should_keep_unchanged_masked_values_and_mask_new_ones() {
    let mask = |text: &str| text.replace("s3cret", "‹secret: x›");
    let shown = r#"{"a":"‹secret: x›","b":["x",{"c":"‹secret: x›"}],"n":1}"#;
    let sent = r#"{"a":"s3cret","b":["x",{"c":"s3cret"}],"n":1}"#;

    let (to_send, to_show) = merge_edit(
        r#"{"a":"‹secret: x›","b":["y",{"c":"‹secret: x›"}],"n":2,"d":"new s3cret"}"#,
        shown,
        sent,
        &mask,
        &|_| None,
    )
    .unwrap();

    assert_eq!(
        serde_json::from_str::<Value>(&to_send).unwrap(),
        json!({"a":"s3cret","b":["y",{"c":"s3cret"}],"n":2,"d":"new s3cret"})
    );
    assert!(!to_show.contains("s3cret"), "{to_show}");
    // Moved to another place, or edited in place: refused.
    assert!(merge_edit(r#"{"z":"‹secret: x›"}"#, shown, sent, &mask, &|_| None).is_err());
    assert!(merge_edit(r#"{"a":"‹secret: x›!"}"#, shown, sent, &mask, &|_| None).is_err());
    assert!(merge_edit("[1]", shown, sent, &mask, &|_| None).is_err());
}

#[test]
fn the_id_of_what_was_sent_should_be_found_at_the_top_or_in_a_wrapper() {
    assert_eq!(
        id_in(&json!({"status": "ok", "message_id": "<a@b>"})),
        Some("<a@b>".into())
    );
    assert_eq!(
        id_in(&json!({"message": {"ts": 1712.5}})),
        Some("1712.5".into())
    );
    assert_eq!(id_in(&json!({"ok": true})), None);
    assert_eq!(id_in(&json!("id")), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_a_rule_of_the_owner_denies_after_the_hold_should_not_be_sent() {
    let f = fixture().await;
    f.call("send_email", email()).await;
    let entry = f.only_entry().await;
    // The owner forbids it after it was held.
    let settings = f.dir.path().join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join(crate::tool_rules::RULES_FILE),
        "version = 1
[[rule]]
id = 'no-mail'
action = 'deny'
mcp = 'mailer/send_email'
",
    )
    .unwrap();
    f.outbox
        .set_tool_rules(ToolRules::load(&settings, Arc::new(|_| {})));

    let approved = f.approve(&entry.id, "op-1").await;
    f.sender.send(entry.id.clone()).await;

    let done = f.entry(&entry.id).await;
    assert!(approved.is_ok(), "{approved:?}");
    assert!(f.received().is_empty(), "a denied call reached the server");
    assert_eq!(
        (done.state, done.failure),
        (OutboxState::Failed, Some(OutboxFailure::DeniedByRule))
    );
    assert!(
        done.result
            .as_ref()
            .is_some_and(|r| r.output_tail.contains("no-mail")),
        "{:?}",
        done.result
    );
    f.shutdown().await;
}

#[test]
fn an_edit_under_a_secret_field_should_be_shown_masked_whatever_it_looks_like() {
    let mask = |text: &str| text.to_owned();
    let shown = r#"{"to":"a@b.c","password":"‹secret: secret-field›"}"#;
    let sent = r#"{"to":"a@b.c","password":"old plain words"}"#;

    let (to_send, to_show) = merge_edit(
        r#"{"to":"a@b.c","password":"new plain words","api_key":"k-123"}"#,
        shown,
        sent,
        &mask,
        &|_| None,
    )
    .unwrap();
    let (kept, kept_shown) = merge_edit(shown, shown, sent, &mask, &|_| None).unwrap();

    assert_eq!(
        serde_json::from_str::<Value>(&to_send).unwrap(),
        json!({"to":"a@b.c","password":"new plain words","api_key":"k-123"})
    );
    assert!(!to_show.contains("new plain words"), "{to_show}");
    assert!(!to_show.contains("k-123"), "{to_show}");
    assert_eq!(
        serde_json::from_str::<Value>(&kept).unwrap(),
        json!({"to":"a@b.c","password":"old plain words"})
    );
    assert!(!kept_shown.contains("old plain words"), "{kept_shown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn artifact_owner_rules_deny_or_hold_before_writing_and_approve_the_same_session() {
    let rules = "version = 1\n[[rule]]\nid='ask-create'\naction='ask'\nmcp='artifacts/create'\n[[rule]]\nid='deny-update'\naction='deny'\nmcp='artifacts/update'\n";
    let f = fixture_serving(Some(rules), false, |_| vec![]).await;
    let library = crate::artifacts::Artifacts::new(f.dir.path().into(), f.outbox.masking().clone());
    f.gateway
        .install_artifacts(Arc::new(library.clone()))
        .unwrap();
    let config = f
        .gateway
        .client_config(navak_core::mcp::ALL_PROFILE, &f.session.0)
        .unwrap();
    let mut http = StreamableHttpClientTransportConfig::with_uri(config.servers()[0].1.clone());
    http.auth_header = Some(config.expose_token().into());
    let client = ().serve(StreamableHttpClientTransport::from_config(http)).await.unwrap();
    async fn invoke(client: &Client, tool: &'static str, args: Value) -> Value {
        let Value::Object(args) = args else {
            unreachable!()
        };
        serde_json::to_value(
            client
                .call_tool(CallToolRequestParams::new(tool).with_arguments(args))
                .await
                .unwrap(),
        )
        .unwrap()
    }
    let args = json!({"title":"note","kind":"markdown","content":"first"});
    let held = invoke(&client, "create", args).await;
    assert_eq!(held["isError"], true);
    let held = f.only_entry().await;
    assert_eq!(held.state, OutboxState::Pending);
    let query = || navak_ipc::ArtifactLibraryRequest::List {
        session_id: Some(f.session.clone()),
        trash: false,
        offset: 0,
    };
    assert!(
        matches!(library.apply(query()).await.unwrap(), navak_ipc::ArtifactLibraryReply::Page{items,..} if items.is_empty())
    );
    f.approve(&held.id, "approve-local").await.unwrap();
    f.sender.send(held.id.clone()).await;
    assert_eq!(f.entry(&held.id).await.state, OutboxState::Sent);
    let navak_ipc::ArtifactLibraryReply::Page { items, .. } = library.apply(query()).await.unwrap()
    else {
        unreachable!()
    };
    assert_eq!(items.len(), 1);
    let refused = invoke(
        &client,
        "update",
        json!({"id":items[0].id,"content":"second"}),
    )
    .await;
    assert_eq!(refused["isError"], true);
    assert!(
        refused["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("refused")
    );
    assert!(
        matches!(library.apply(query()).await.unwrap(), navak_ipc::ArtifactLibraryReply::Page{items,..} if items.len()==1 && items[0].latest==1)
    );
    let visible = invoke(&client, "list", json!({})).await;
    assert_ne!(visible["isError"], true);
    assert_eq!(f.entries().await.len(), 1);

    let held_again = invoke(
        &client,
        "create",
        json!({"title":"another","kind":"markdown","content":"later"}),
    )
    .await;
    assert_eq!(held_again["isError"], true);
    let stale = f
        .entries()
        .await
        .into_iter()
        .find(|e| e.state == OutboxState::Pending)
        .unwrap();
    let replacement = ServerSpec::new(
        ServerName::new("artifacts").unwrap(),
        Transport::Http {
            url: "http://127.0.0.1:1/mcp".into(),
            headers: Default::default(),
            secret_headers: Vec::new(),
        },
    );
    f.gateway
        .reload(McpConfig {
            servers: vec![replacement],
            profiles: vec![],
        })
        .await
        .unwrap();
    f.gateway.reload(McpConfig::default()).await.unwrap();
    f.approve(&stale.id, "approve-stale").await.unwrap();
    f.sender.send(stale.id.clone()).await;
    assert_eq!(
        f.entry(&stale.id).await.failure,
        Some(OutboxFailure::ToolChanged)
    );
    assert!(
        matches!(library.apply(query()).await.unwrap(), navak_ipc::ArtifactLibraryReply::Page{items,..} if items.len()==1)
    );
    drop(client);
    f.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_default_local_read_honors_owner_ask_and_deny_rules() {
    use navak_mcp::{
        ArtifactBackend, ArtifactFuture, ArtifactRequest, ArtifactSession, DeliveredPickReader,
        LocalPreview, PreviewTool,
    };
    use std::sync::atomic::{AtomicU32, Ordering};
    struct Preview(AtomicU32);
    impl ArtifactBackend for Preview {
        fn call(&self, _: ArtifactSession, _: ArtifactRequest) -> ArtifactFuture<'_> {
            Box::pin(async { Err("unsupported") })
        }
        fn local_preview(&self) -> Option<&dyn LocalPreview> {
            Some(self)
        }
        fn delivered_picks(&self) -> Option<&dyn DeliveredPickReader> {
            Some(self)
        }
    }
    impl LocalPreview for Preview {
        fn interactive(
            &self,
            grant: ArtifactSession,
        ) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
            Box::pin(async move { grant.current().is_some() })
        }
        fn preview(&self, grant: ArtifactSession, tool: PreviewTool) -> ArtifactFuture<'_> {
            Box::pin(async move {
                grant.current().ok_or("expired")?;
                if matches!(tool, PreviewTool::Viewport { .. }) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({"width":375}))
            })
        }
    }
    impl DeliveredPickReader for Preview {
        fn browser_picked(&self, _: ArtifactSession) -> ArtifactFuture<'_> {
            Box::pin(async { Ok(Value::Null) })
        }
    }
    let rules = "version=1\n[[rule]]\nid='ask-size'\naction='ask'\nmcp='browser/browser_viewport'\n[[rule]]\nid='deny-pick'\naction='deny'\nmcp='browser/browser_picked'\n";
    let f = fixture_serving(Some(rules), false, |_| vec![]).await;
    let backend = Arc::new(Preview(AtomicU32::new(0)));
    f.gateway.install_artifacts(backend.clone()).unwrap();
    let config = f
        .gateway
        .client_config(navak_core::mcp::ALL_PROFILE, &f.session.0)
        .unwrap();
    let (dimensions, failed) =
        Fixture::call_in_session(&config, "browser", "browser_layout", json!({})).await;
    assert!(!failed);
    assert_eq!(
        serde_json::from_str::<Value>(&dimensions).unwrap()["data"]["width"],
        375
    );
    assert!(f.entries().await.is_empty());
    let (_, denied) =
        Fixture::call_in_session(&config, "browser", "browser_picked", json!({})).await;
    assert!(denied && f.entries().await.is_empty());
    let (_, held) = Fixture::call_in_session(
        &config,
        "browser",
        "browser_viewport",
        json!({"preset":"phone"}),
    )
    .await;
    assert!(held);
    let card = f.only_entry().await;
    assert_eq!(card.state, OutboxState::Pending);
    assert_eq!(backend.0.load(Ordering::SeqCst), 0);
    f.approve(&card.id, "confirm-size").await.unwrap();
    f.sender.send(card.id.clone()).await;
    assert_eq!(f.entry(&card.id).await.state, OutboxState::Sent);
    assert_eq!(backend.0.load(Ordering::SeqCst), 1);
    f.shutdown().await;
}
