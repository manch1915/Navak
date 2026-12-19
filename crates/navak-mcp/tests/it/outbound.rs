//! The decision point before `tools/call`: every call reaches the gate with its class, a held
//! or refused call never reaches the server, and any failure at the point refuses the call.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::sync::Mutex;

use common::*;
use navak_mcp::{
    CallFilter, GateDecision, GateError, GateFuture, OutboundCall, OutboundClass, OutboundGate,
    OutboundOptions,
};

/// What the gate saw: tool, class, recipients shown on the card.
type Seen = Arc<Mutex<Vec<(String, String, Vec<String>)>>>;

/// Holds every outward or unknown call, lets safe ones through, and remembers what it saw.
struct HoldOutward(Seen);

impl OutboundGate for HoldOutward {
    fn decide(&self, call: OutboundCall) -> GateFuture<'_> {
        let class = call.verdict.class().clone();
        let recipients = call
            .verdict
            .card
            .recipients
            .iter()
            .map(|f| f.value.clone())
            .collect();
        self.0
            .lock()
            .unwrap()
            .push((call.tool, class.name().to_owned(), recipients));
        Box::pin(async move {
            Ok(if class == OutboundClass::Safe {
                GateDecision::Allow
            } else {
                GateDecision::Hold {
                    note: Some("Outbox entry 7.".into()),
                }
            })
        })
    }
}

struct Failing;

impl OutboundGate for Failing {
    fn decide(&self, _call: OutboundCall) -> GateFuture<'_> {
        Box::pin(async { Err(GateError("store is closed".into())) })
    }
}

struct Panicking;

impl OutboundGate for Panicking {
    fn decide(&self, _call: OutboundCall) -> GateFuture<'_> {
        Box::pin(async { panic!("gate bug") })
    }
}

struct Never;

impl OutboundGate for Never {
    fn decide(&self, _call: OutboundCall) -> GateFuture<'_> {
        Box::pin(std::future::pending())
    }
}

fn outbound_spec(dir: &Path) -> ServerSpec {
    fake_spec(
        dir,
        "mailer",
        &[
            ("FAKE_MCP_OUTBOUND", "1"),
            (
                "FAKE_MCP_LOG",
                &dir.join("mailer.log").display().to_string(),
            ),
        ],
    )
}

async fn gateway_with(dir: &Path, outbound: OutboundOptions) -> Gateway {
    let mut options = test_options(dir);
    options.outbound = outbound;
    start_gateway_options(vec![outbound_spec(dir)], options).await
}

fn enabled(gate: Arc<dyn OutboundGate>) -> OutboundOptions {
    OutboundOptions {
        enabled: true,
        gate,
        ..OutboundOptions::default()
    }
}

const SECRET_TEXT: &str = "the-quarterly-numbers-8f2a";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_should_reach_the_gate_with_its_class_and_never_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let seen: Seen = Arc::default();
    let gateway = gateway_with(dir.path(), enabled(Arc::new(HoldOutward(seen.clone())))).await;
    let (client, _) = connect(&gateway, "mailer").await;

    // A read goes through, with its class.
    let read = call(&client, "get_message", json!({ "id": "m1" })).await;
    assert_eq!(read, "get_message done");

    // A send is held, although the server claims the tool is read-only.
    let held = call_result(
        &client,
        "send_message",
        json!({ "to": "boss@example.org", "text": SECRET_TEXT }),
    )
    .await;
    assert_eq!(held["isError"], json!(true));
    let text = text_of(&held);
    assert!(text.contains("waits for a person"), "{text}");
    assert!(text.contains("Outbox entry 7."), "{text}");
    assert!(!text.contains(SECRET_TEXT));

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            ("get_message".into(), "safe".into(), vec![]),
            (
                "send_message".into(),
                "message".into(),
                vec!["boss@example.org".into()]
            ),
        ]
    );
    let log = log_lines(&dir.path().join("mailer.log"));
    assert_eq!(log, vec!["call get_message".to_owned()]);

    // The call log knows the call was held and nothing of its arguments.
    let calls = gateway.calls(&CallFilter::default(), 10);
    let send = calls
        .iter()
        .find(|c| c.name.as_deref() == Some("send_message"))
        .unwrap();
    assert_eq!(send.outcome, navak_core::mcp::CallOutcome::Rejected);
    assert!(!format!("{calls:?}").contains(SECRET_TEXT));

    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resources_and_prompts_of_a_server_that_acts_outward_should_not_be_served() {
    let dir = tempfile::tempdir().unwrap();
    let seen: Seen = Arc::default();
    let gateway = gateway_with(dir.path(), enabled(Arc::new(HoldOutward(seen)))).await;
    let (client, _) = connect(&gateway, "mailer").await;

    let read = client
        .read_resource(ReadResourceRequestParams::new("fake://hello"))
        .await;
    let mut args = serde_json::Map::new();
    args.insert("name".into(), json!(SECRET_TEXT));
    let prompt = client
        .get_prompt(GetPromptRequestParams::new("greet").with_arguments(args))
        .await;

    let read = format!("{read:?}");
    assert!(
        read.contains("acts outside") || read.contains("act outside"),
        "{read}"
    );
    assert!(!read.contains("hello resource"), "{read}");
    let prompt = format!("{prompt:?}");
    assert!(prompt.contains("act outside"), "{prompt}");
    assert!(!prompt.contains(SECRET_TEXT), "{prompt}");

    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

async fn assert_refused(outbound: OutboundOptions) {
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_with(dir.path(), outbound).await;
    let (client, _) = connect(&gateway, "mailer").await;
    for tool in ["get_message", "send_message"] {
        let result = call_result(&client, tool, json!({ "text": SECRET_TEXT })).await;
        assert_eq!(result["isError"], json!(true), "{tool}");
        let text = text_of(&result);
        assert!(text.contains("refused"), "{tool}: {text}");
        assert!(!text.contains(SECRET_TEXT));
    }
    assert!(log_lines(&dir.path().join("mailer.log")).is_empty());
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_gate_should_refuse_the_call() {
    assert_refused(enabled(Arc::new(Failing))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panicking_gate_should_refuse_the_call() {
    assert_refused(enabled(Arc::new(Panicking))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gate_that_never_answers_should_refuse_the_call() {
    let mut options = enabled(Arc::new(Never));
    options.timeout = Duration::from_millis(200);
    assert_refused(options).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rules_that_do_not_load_should_refuse_every_call() {
    let mut options = enabled(Arc::new(navak_mcp::AllowAll));
    options.extra_rules = Some("version = 2".into());
    assert_refused(options).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_denied_call_should_not_reach_the_server() {
    struct DenyAll;
    impl OutboundGate for DenyAll {
        fn decide(&self, _call: OutboundCall) -> GateFuture<'_> {
            Box::pin(async {
                Ok(GateDecision::Deny {
                    reason: Some("The owner turned this off.".into()),
                })
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_with(dir.path(), enabled(Arc::new(DenyAll))).await;
    let (client, _) = connect(&gateway, "mailer").await;
    let result = call_result(&client, "send_message", json!({})).await;
    assert_eq!(result["isError"], json!(true));
    assert!(text_of(&result).contains("The owner turned this off."));
    assert!(log_lines(&dir.path().join("mailer.log")).is_empty());
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_point_should_be_off_by_default() {
    assert!(!OutboundOptions::default().enabled);
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_with(dir.path(), OutboundOptions::default()).await;
    let (client, _) = connect(&gateway, "mailer").await;
    assert_eq!(
        call(&client, "send_message", json!({ "to": "a@b.c" })).await,
        "send_message done"
    );
    assert_eq!(
        log_lines(&dir.path().join("mailer.log")),
        vec!["call send_message".to_owned()]
    );
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allow_all_should_pass_every_call() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_with(dir.path(), enabled(Arc::new(navak_mcp::AllowAll))).await;
    let (client, _) = connect(&gateway, "mailer").await;
    assert_eq!(
        call(&client, "send_message", json!({})).await,
        "send_message done"
    );
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_added_by_a_reload_should_have_its_calls_classified_and_held() {
    let dir = tempfile::tempdir().unwrap();
    let seen: Seen = Arc::default();
    let mut options = test_options(dir.path());
    options.outbound = enabled(Arc::new(HoldOutward(seen.clone())));
    let gateway = start_gateway_options(Vec::new(), options).await;

    gateway
        .reload(McpConfig {
            servers: vec![outbound_spec(dir.path())],
            profiles: Vec::new(),
        })
        .await
        .unwrap();
    let (client, _) = connect(&gateway, "mailer").await;
    let held = call_result(
        &client,
        "send_message",
        json!({ "to": "boss@example.org", "text": "hello" }),
    )
    .await;

    assert_eq!(held["isError"], json!(true), "{held}");
    assert_eq!(seen.lock().unwrap()[0].1, "message");
    assert!(log_lines(&dir.path().join("mailer.log")).is_empty());
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}
