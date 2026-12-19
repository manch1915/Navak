//! Approved calls of the Outbox: a held call carries what is needed to send it later (the
//! tool's fingerprint, the arguments whole, a masked view), and the gateway sends it once,
//! only to the same tool, and says whether it may have left.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::sync::Mutex;

use common::*;
use navak_mcp::{
    ApprovedCall, ApprovedError, CallFilter, GateDecision, GateFuture, OUTBOX_CLIENT, OutboundCall,
    OutboundGate, OutboundOptions,
};

/// A GitHub token in the shape the masking rules know.
const TOKEN_VALUE: &str = "ghp_TestOnly2TestOnly2TestOnly2TestOnly2";

#[derive(Clone)]
struct Held {
    tool: String,
    arguments: Option<rmcp::model::JsonObject>,
    shown: Option<rmcp::model::JsonObject>,
    recipients: Vec<String>,
    fingerprint: Option<String>,
}

/// Holds every call and remembers it.
struct HoldAll(Arc<Mutex<Vec<Held>>>);

impl OutboundGate for HoldAll {
    fn decide(&self, call: OutboundCall) -> GateFuture<'_> {
        self.0.lock().unwrap().push(Held {
            tool: call.tool,
            arguments: call.arguments,
            shown: call.shown_arguments,
            recipients: call.shown_recipients,
            fingerprint: call.tool_fingerprint,
        });
        Box::pin(async { Ok(GateDecision::Hold { note: None }) })
    }
}

fn mailer(dir: &Path, extra: &[(&str, &str)]) -> ServerSpec {
    let log = dir.join("mailer.log").display().to_string();
    let args = dir.join("mailer.args").display().to_string();
    let mut env = vec![
        ("FAKE_MCP_OUTBOUND", "1"),
        ("FAKE_MCP_LOG", log.as_str()),
        ("FAKE_MCP_ARGS_LOG", args.as_str()),
    ];
    env.extend_from_slice(extra);
    fake_spec(dir, "mailer", &env)
}

struct Fixture {
    dir: tempfile::TempDir,
    gateway: Gateway,
    held: Arc<Mutex<Vec<Held>>>,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let held = Arc::new(Mutex::new(Vec::new()));
    let mut options = test_options(dir.path());
    options.outbound = OutboundOptions {
        enabled: true,
        gate: Arc::new(HoldAll(held.clone())),
        ..OutboundOptions::default()
    };
    let gateway = start_gateway_options(vec![mailer(dir.path(), &[])], options).await;
    Fixture { dir, gateway, held }
}

impl Fixture {
    /// Makes the call as a client would; it is held. Returns what the gate saw.
    async fn hold(&self, tool: &str, args: Value) -> Held {
        let (client, _) = connect(&self.gateway, "mailer").await;
        let result = call_result(&client, tool, args).await;
        assert!(text_of(&result).contains("waits for a person"));
        client.cancel().await.unwrap();
        let held = self.held.lock().unwrap();
        held.iter().rev().find(|h| h.tool == tool).cloned().unwrap()
    }

    fn approved(&self, held: &Held, timeout: Duration) -> ApprovedCall {
        ApprovedCall {
            server: name("mailer"),
            tool: held.tool.clone(),
            arguments: held.arguments.clone(),
            fingerprint: held.fingerprint.clone(),
            timeout,
        }
    }

    fn sent_arguments(&self) -> Vec<Value> {
        log_lines(&self.dir.path().join("mailer.args"))
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn calls_of(&self, tool: &str) -> usize {
        log_lines(&self.dir.path().join("mailer.log"))
            .iter()
            .filter(|line| **line == format!("call {tool}"))
            .count()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_should_show_masked_arguments_and_the_approved_one_should_send_them_whole_once()
{
    let f = fixture().await;
    let args = json!({
        "to": "boss@example.org",
        "subject": "keys",
        "body": format!("the token is {TOKEN_VALUE}"),
    });
    let held = f.hold("send_email", args.clone()).await;

    let shown = Value::Object(held.shown.clone().unwrap()).to_string();
    assert!(!shown.contains(TOKEN_VALUE), "{shown}");
    assert!(shown.contains("‹secret: github-token›"), "{shown}");
    assert_eq!(held.recipients, ["to: boss@example.org"]);
    assert!(held.fingerprint.is_some());
    assert_eq!(
        f.calls_of("send_email"),
        0,
        "a held call never reaches the server"
    );

    let result = f
        .gateway
        .call_approved(f.approved(&held, Duration::from_secs(20)))
        .await
        .unwrap();

    let text = serde_json::to_value(&result).unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(text.contains("<msg-1@fake>"), "{text}");
    assert_eq!(f.sent_arguments(), [args]);
    let calls = f.gateway.calls(&CallFilter::default(), 10);
    let sent = calls
        .iter()
        .find(|c| c.name.as_deref() == Some("send_email") && c.client.is_some())
        .unwrap();
    assert_eq!(sent.client.as_deref(), Some(OUTBOX_CLIENT));
    assert!(!format!("{calls:?}").contains(TOKEN_VALUE));
    f.gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_value_under_a_secret_key_should_be_masked_in_the_view_even_when_it_looks_plain() {
    let f = fixture().await;
    let args = json!({
        "to": "a@b.c",
        "password": "correct horse battery",
        "account": { "apiKey": "plainkey123", "user": "alex" },
        "headers": [{ "Authorization": "Basic Zm9vOmJhcg" }],
        "max_tokens": 50,
        "body": "hello",
    });
    let held = f.hold("send_email", args.clone()).await;

    let shown = Value::Object(held.shown.clone().unwrap());
    let text = shown.to_string();
    for plain in ["correct horse battery", "plainkey123", "Basic Zm9vOmJhcg"] {
        assert!(!text.contains(plain), "{plain} is shown: {text}");
    }
    assert!(text.contains("‹secret: secret-field›"), "{text}");
    // Keys that only look alike, and values that are not under a secret key, stay.
    assert_eq!(shown["max_tokens"], json!(50));
    assert_eq!(shown["body"], json!("hello"));
    assert_eq!(shown["account"]["user"], json!("alex"));
    // What is sent is the arguments whole.
    assert_eq!(Value::Object(held.arguments.unwrap()), args);
    f.gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_that_changed_or_left_should_get_nothing() {
    let f = fixture().await;
    let held = f
        .hold("send_email", json!({ "to": "a@b.c", "body": "hi" }))
        .await;

    // Not known when held: never sent.
    let mut unknown = f.approved(&held, Duration::from_secs(20));
    unknown.fingerprint = None;
    let unknown = f.gateway.call_approved(unknown).await.unwrap_err();

    // The server now takes another argument.
    let changed_spec = mailer(f.dir.path(), &[("FAKE_MCP_SCHEMA", "v2")]);
    f.gateway
        .reload(McpConfig {
            servers: vec![changed_spec],
            profiles: Vec::new(),
        })
        .await
        .unwrap();
    let changed = f
        .gateway
        .call_approved(f.approved(&held, Duration::from_secs(20)))
        .await
        .unwrap_err();

    // The server left the configuration.
    f.gateway.reload(McpConfig::default()).await.unwrap();
    let gone = f
        .gateway
        .call_approved(f.approved(&held, Duration::from_secs(20)))
        .await
        .unwrap_err();

    for err in [&unknown, &changed, &gone] {
        assert!(
            matches!(err, ApprovedError::ToolChanged(_)),
            "{err:?} should be a changed tool"
        );
    }
    assert!(f.sent_arguments().is_empty());
    f.gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_waiting_for_the_server_should_follow_the_sessions_current_profile() {
    use navak_core::mcp::{Policy, Profile};

    let dir = tempfile::tempdir().unwrap();
    let server = name("mailer");
    let mut spec = mailer(dir.path(), &[]);
    spec.policy = Policy::Exclusive;
    spec.lease_idle_seconds = 0;
    let gateway = Arc::new(
        Gateway::start(
            McpConfig {
                servers: vec![spec],
                profiles: vec![
                    Profile {
                        name: "mail".into(),
                        servers: vec![server.clone()],
                    },
                    Profile {
                        name: "offline".into(),
                        servers: vec![],
                    },
                ],
            },
            test_options(dir.path()),
        )
        .await
        .unwrap(),
    );
    let timeout = Duration::from_secs(20);
    assert!(
        gateway
            .pin_tool("reply", "offline", &server, "send_email", timeout)
            .await
            .is_err()
    );
    let fingerprint = gateway
        .pin_tool("reply", "mail", &server, "send_email", timeout)
        .await
        .unwrap();
    let approved = || ApprovedCall {
        server: server.clone(),
        tool: "send_email".into(),
        arguments: json!({"to":"reader@example.test","body":"hello"})
            .as_object()
            .cloned(),
        fingerprint: Some(fingerprint.fingerprint.clone()),
        timeout,
    };
    let (holder, _) = connect_session(&gateway, "mailer", "editing").await;
    assert_eq!(call(&holder, "echo", json!({"text": "hold"})).await, "hold");
    let waiting = {
        let gateway = Arc::clone(&gateway);
        let request = approved();
        tokio::spawn(async move {
            gateway
                .call_approved_for_profile("reply", "mail", request, &|poll| poll())
                .await
        })
    };
    tokio::time::timeout(timeout, async {
        while status(&gateway, "mailer").queue.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    gateway
        .set_client_profile("reply", "offline")
        .await
        .unwrap();
    assert!(gateway.release(&server, "editing").unwrap());
    assert!(matches!(
        waiting.await.unwrap(),
        Err(ApprovedError::NotSent(_))
    ));
    assert!(log_lines(&dir.path().join("mailer.args")).is_empty());

    gateway.set_client_profile("reply", "mail").await.unwrap();
    gateway
        .call_approved_for_profile("reply", "mail", approved(), &|poll| poll())
        .await
        .unwrap();
    assert_eq!(log_lines(&dir.path().join("mailer.args")).len(), 1);
    holder.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_reply_should_use_the_account_of_its_live_connection() {
    use navak_core::mcp::ALL_PROFILE;

    let dir = tempfile::tempdir().unwrap();
    let server = name("mailer");
    let mut spec = mailer(dir.path(), &[]);
    let Transport::Stdio { secret_env, .. } = &mut spec.transport else {
        unreachable!()
    };
    secret_env.push("MAIL_ACCOUNT".into());
    let store = Arc::new(MemorySecrets::new());
    store.insert(server.clone(), "MAIL_ACCOUNT", "first-local-account");
    let gateway = start_gateway_with(dir.path(), vec![spec], Arc::clone(&store)).await;
    let timeout = Duration::from_secs(20);
    let pin = || gateway.pin_tool("reply", ALL_PROFILE, &server, "send_email", timeout);
    let send = |fingerprint| {
        gateway.call_approved_for_profile(
            "reply",
            ALL_PROFILE,
            ApprovedCall {
                server: server.clone(),
                tool: "send_email".into(),
                arguments: json!({"to":"reader@example.test","body":"hello"})
                    .as_object()
                    .cloned(),
                fingerprint: Some(fingerprint),
                timeout,
            },
            &|poll| poll(),
        )
    };

    let before = pin().await.unwrap();
    assert!(before.binds_secret("mail_account", "Authorization"));
    store.insert(server.clone(), "MAIL_ACCOUNT", "second-local-account");
    let after = pin().await.unwrap();
    assert_ne!(before.fingerprint, after.fingerprint);
    // The credential store changed, but the running connection is still the first account.
    assert!(matches!(
        send(after.fingerprint.clone()).await,
        Err(ApprovedError::NotSent(_))
    ));
    gateway.restart_server(&server).await.unwrap();
    assert!(matches!(
        send(before.fingerprint).await,
        Err(ApprovedError::ToolChanged(_))
    ));
    assert!(log_lines(&dir.path().join("mailer.args")).is_empty());
    send(after.fingerprint).await.unwrap();
    assert_eq!(log_lines(&dir.path().join("mailer.args")).len(), 1);
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_set_up_differently_under_the_same_name_should_get_nothing() {
    let f = fixture().await;
    let held = f
        .hold("send_email", json!({ "to": "a@b.c", "body": "hi" }))
        .await;

    // Another program setup under the same name, listing the very same tool.
    let other = f.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut swapped = mailer(&other, &[]);
    swapped.name = name("mailer");
    f.gateway
        .reload(McpConfig {
            servers: vec![swapped],
            profiles: Vec::new(),
        })
        .await
        .unwrap();
    let err = f
        .gateway
        .call_approved(f.approved(&held, Duration::from_secs(20)))
        .await
        .unwrap_err();

    assert!(
        matches!(err, ApprovedError::ToolChanged(_)),
        "{err:?} should be a changed server"
    );
    assert!(
        log_lines(&other.join("mailer.args")).is_empty(),
        "the other server got the approved call"
    );
    assert!(f.sent_arguments().is_empty());
    f.gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_dies_after_taking_the_call_should_leave_the_outcome_unknown() {
    let f = fixture().await;
    let held = f.hold("send_and_vanish", json!({ "to": "a@b.c" })).await;

    let err = f
        .gateway
        .call_approved(f.approved(&held, Duration::from_secs(20)))
        .await
        .unwrap_err();

    assert!(matches!(err, ApprovedError::OutcomeUnknown(_)), "{err:?}");
    assert_eq!(f.sent_arguments(), [json!({ "to": "a@b.c" })]);
    f.gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_past_its_time_should_be_timed_out_and_an_error_answer_kept_apart() {
    let f = fixture().await;
    let slow = f.hold("sleep", json!({ "ms": 5000 })).await;
    let failing = f.hold("send_failing", json!({ "to": TOKEN_VALUE })).await;

    let timed_out = f
        .gateway
        .call_approved(f.approved(&slow, Duration::from_millis(400)))
        .await
        .unwrap_err();
    let refused = f
        .gateway
        .call_approved(f.approved(&failing, Duration::from_secs(20)))
        .await
        .unwrap_err();

    assert_eq!(timed_out, ApprovedError::TimedOut);
    let ApprovedError::Server { message, .. } = &refused else {
        panic!("{refused:?} should be the server's error");
    };
    assert!(
        message.contains(TOKEN_VALUE),
        "the server's own text is kept whole"
    );
    assert!(!f.gateway.mask_text(message).contains(TOKEN_VALUE));
    assert!(!format!("{refused:?} {refused}").contains(TOKEN_VALUE));
    f.gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_cannot_start_should_be_reported_as_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = mailer(dir.path(), &[]);
    if let Transport::Stdio { command, .. } = &mut spec.transport {
        *command = dir.path().join("missing.exe").display().to_string();
    }
    let gateway = start_gateway_options(vec![spec], test_options(dir.path())).await;

    let err = gateway
        .call_approved(ApprovedCall {
            server: name("mailer"),
            tool: "send_email".into(),
            arguments: None,
            fingerprint: Some("0000000000000000".into()),
            timeout: Duration::from_secs(10),
        })
        .await
        .unwrap_err();

    assert!(matches!(err, ApprovedError::NotSent(_)), "{err:?}");
    gateway.shutdown(Duration::from_secs(5)).await;
}
