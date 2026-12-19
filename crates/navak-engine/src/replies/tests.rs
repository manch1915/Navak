use std::sync::Mutex;
use std::time::Duration;

use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_core::outbox::OutboxState;
use navak_ipc::{DecideOutbox, OutboxDecision, ReplyFact};
use navak_store::Db;

use super::*;
use crate::outbox_exec::{SendSettings, Sender};

use navak_core::mcp::{ALL_PROFILE, McpConfig, ServerName, ServerSpec, Transport};
use navak_mcp::{Gateway, GatewayOptions};
use std::path::Path;
use tokio::io::AsyncWriteExt as _;

fn config(dir: &Path, mode: &str) -> McpConfig {
    let exe = std::env::current_exe()
        .unwrap()
        .ancestors()
        .find_map(|p| {
            let binary = p.join("examples").join("fake_mcp.exe");
            binary.is_file().then_some(binary)
        })
        .expect("build the navak-mcp example fake_mcp first");
    let mut spec = ServerSpec::new(
        ServerName::new("slack").unwrap(),
        Transport::Stdio {
            command: exe.display().to_string(),
            args: vec![],
            cwd: None,
            env: [
                ("FAKE_MCP_SLACK".to_owned(), mode.to_owned()),
                (
                    "FAKE_MCP_LOG".to_owned(),
                    dir.join("calls.log").display().to_string(),
                ),
            ]
            .into(),
            secret_env: vec!["SLACK_BOT_TOKEN".to_owned()],
        },
    );
    if let Ok(address) = std::fs::read_to_string(dir.join("barrier.addr")) {
        if let Transport::Stdio { env, .. } = &mut spec.transport {
            env.insert("FAKE_MCP_BARRIER_ADDR".into(), address);
        }
        spec.policy = navak_core::mcp::Policy::Serial;
    }
    McpConfig {
        servers: vec![spec],
        profiles: vec![],
    }
}

fn calls(dir: &Path, tool: &str) -> usize {
    let log = std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
    log.lines()
        .filter(|line| *line == format!("call {tool}"))
        .count()
}

fn draft() -> ReplyDraft {
    ReplyDraft {
        channel: "slack".to_owned(),
        recipient: "C123".to_owned(),
        thread: Some("1700000000.000001".to_owned()),
        language: "en".to_owned(),
        text: "Hello Anna, I can start on Monday.".to_owned(),
        translation_ru: Some("Здравствуйте, Анна, могу начать в понедельник.".to_owned()),
        facts: vec![ReplyFact {
            claim: "start on Monday".to_owned(),
            source: "notes/calendar.md".to_owned(),
        }],
        proofread_notes: Some("checked the day".to_owned()),
    }
}

/// Draft → facts checked → approved → held in the outbox → the owner approves the entry →
/// the channel got exactly one message, and the check found it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_should_wait_in_the_outbox_and_leave_once_after_the_owner_approves() {
    scenario("normal", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_mcp_server_must_not_receive_the_approved_text() {
    scenario("normal", true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_copy_in_the_thread_is_reported_without_another_send() {
    scenario("duplicate", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rule_changed_while_waiting_in_the_gateway_queue_blocks_dispatch() {
    scenario("queued", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_checks_the_acknowledged_reply_without_sending_again() {
    scenario("restart", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_edit_during_channel_discovery_invalidates_the_loaded_send() {
    scenario("stale", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_destructive_history_tool_refuses_the_route_before_either_tool_can_run() {
    scenario("destructive", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revision_changed_during_approval_leaves_no_card_or_approved_send() {
    scenario("hold-race", false).await;
}

async fn scenario(mode: &str, replace: bool) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let listener = if matches!(mode, "restart" | "queued") {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::fs::write(
            dir.path().join("barrier.addr"),
            listener.local_addr().unwrap().to_string(),
        )
        .unwrap();
        Some(listener)
    } else {
        None
    };
    let path = dir.path().join("navak.db");
    let mut db = Db::open(&path).unwrap();
    let session = db
        .create_session(&NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: r"C:\p".to_owned(),
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        })
        .unwrap()
        .id;
    drop(db);
    let store = Store::spawn(Db::open(&path).unwrap()).unwrap();
    let events = Arc::new(Mutex::new(Vec::<Event>::new()));
    let sink = Arc::clone(&events);
    let publish: Publish = Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone()));
    let outbox = Outbox::with_publish(store.clone(), Arc::clone(&publish));
    outbox.recover().await;
    let secret_store = Arc::new(navak_mcp::MemorySecrets::new());
    secret_store.insert(
        ServerName::new("slack").unwrap(),
        "SLACK_BOT_TOKEN",
        "local-test-value",
    );
    let mut options = GatewayOptions::new(
        "test-local-operator-for-replies",
        dir.path().join("catalogs"),
    );
    options.secrets = secret_store;
    let gateway = Arc::new(
        Gateway::start(config(dir.path(), mode), options)
            .await
            .unwrap(),
    );
    std::fs::create_dir(dir.path().join("pipelines")).unwrap();
    std::fs::write(
        dir.path().join("pipelines/channels.toml"),
        include_str!("../../../../docs/examples/slack-channels.toml"),
    )
    .unwrap();
    let rules = crate::tool_rules::ToolRules::in_memory();
    let connect = || {
        Replies::new(store.clone(), outbox.clone(), Arc::clone(&publish))
            .unwrap()
            .with_channels(
                dir.path(),
                Arc::clone(&gateway),
                ALL_PROFILE,
                rules.clone(),
                Duration::from_secs(20),
            )
    };
    let replies = connect();
    // Re-create the sender's component to exercise durable pins rather than process-local state.
    let sender = Sender::new(
        outbox.clone(),
        SendSettings {
            timeout: Duration::from_secs(30),
            env: Vec::new(),
            work_dir: dir.path().join("push"),
        },
    )
    .with_replies(Some(connect()));

    let started = replies.start(session.clone(), draft()).await.unwrap();
    assert_eq!(started.stage, "draft");
    // Approval before the owner checked the facts is refused.
    let early = replies
        .advance(
            started.id.clone(),
            ReplyAction::Approve {
                digest: started.digest.clone(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(early.code, ErrorCode::BadRequest);
    replies
        .advance(started.id.clone(), ReplyAction::CheckFacts)
        .await
        .unwrap();
    if mode == "hold-race" {
        let mut competing = replies.stored(started.id.clone()).await.unwrap();
        let mut approving = load(&competing, &replies.template).unwrap();
        approving
            .approve(Actor::Owner, approving.digest(), now_secs())
            .unwrap();
        let previous = std::mem::replace(&mut competing.data, save_data(&approving).unwrap());
        replies
            .advance(
                started.id.clone(),
                ReplyAction::Edit {
                    text: "Updated draft".into(),
                    translation_ru: Some("Новый черновик".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            replies
                .hold(&competing, &approving, previous)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        assert!(
            store
                .call(|db| db.outbox_ids_in(OutboxState::Pending))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(outbox.approved_ids().await.unwrap().is_empty());
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .all(|e| !matches!(e, Event::OutboxAdded { .. }))
        );
        assert_eq!(calls(dir.path(), "slack_reply_to_thread"), 0);
        gateway.shutdown(Duration::from_secs(3)).await;
        return;
    }
    let approval = replies
        .advance(
            started.id.clone(),
            ReplyAction::Approve {
                digest: started.digest.clone(),
            },
        )
        .await;
    if mode == "destructive" {
        assert_eq!(approval.unwrap_err().code, ErrorCode::BadRequest);
        assert!(replies.get(started.id).await.unwrap().outbox_id.is_none());
        assert_eq!(calls(dir.path(), "slack_reply_to_thread"), 0);
        assert_eq!(calls(dir.path(), "slack_get_thread_replies"), 0);
        gateway.shutdown(Duration::from_secs(3)).await;
        return;
    }
    let approved = approval.unwrap();
    assert_eq!(approved.stage, "approved");
    let entry_id = approved.outbox_id.clone().unwrap();

    // Held: nothing sent until the owner approves the entry.
    let held = outbox.get(entry_id.clone()).await.unwrap().entry;
    assert_eq!(held.source, TextSource::Owner);
    assert_eq!(
        (held.state, held.class.as_str()),
        (OutboxState::Pending, "message")
    );
    sender.send(entry_id.clone()).await;
    assert!(held.recipient.contains("C123") && held.recipient.contains("1700000000.000001"));
    assert!(
        held.recipient.contains("slack_reply_to_thread")
            && held.recipient.contains("slack_get_thread_replies")
    );
    assert_eq!(calls(dir.path(), "slack_reply_to_thread"), 0);
    if replace {
        gateway.reload(config(dir.path(), "changed")).await.unwrap();
    }

    outbox
        .decide(DecideOutbox {
            id: entry_id.clone(),
            decision: OutboxDecision::Approve,
            operation_id: "op-1".to_owned(),
            expected_revision: Some(held.revision),
        })
        .await
        .unwrap();
    if mode == "stale" {
        let stale = replies.stored(started.id.clone()).await.unwrap();
        let mut old_run = load(&stale, &replies.template).unwrap();
        let prepared = replies
            .prepare(&stale.session_id, &old_run)
            .await
            .unwrap()
            .unwrap();
        let edited = replies
            .advance(
                started.id.clone(),
                ReplyAction::Edit {
                    text: "The owner edited the draft.".into(),
                    translation_ru: Some("Новая версия".into()),
                },
            )
            .await
            .unwrap();
        let refused = replies
            .send_once(stale.clone(), &mut old_run, prepared, held.revision)
            .await
            .unwrap();
        assert_eq!(refused.failure, Some(OutboxFailure::SendFailed));
        let previous = stale.data.clone();
        assert!(
            !store
                .call(move |db| db.advance_reply(&stale, &previous))
                .await
                .unwrap()
        );
        assert_eq!(replies.get(started.id).await.unwrap().text, edited.text);
        assert_eq!(calls(dir.path(), "slack_reply_to_thread"), 0);
        gateway.shutdown(Duration::from_secs(3)).await;
        return;
    }
    if let Some(listener) = listener {
        let holder = if mode == "queued" {
            let gateway = Arc::clone(&gateway);
            Some(tokio::spawn(async move {
                let name = ServerName::new("slack").unwrap();
                let timeout = Duration::from_secs(20);
                let pin = gateway
                    .pin_tool(&session.0, ALL_PROFILE, &name, "hold", timeout)
                    .await
                    .unwrap();
                gateway
                    .call_approved_for_profile(
                        &session.0,
                        ALL_PROFILE,
                        navak_mcp::ApprovedCall {
                            server: name,
                            tool: "hold".into(),
                            arguments: None,
                            fingerprint: Some(pin.fingerprint),
                            timeout,
                        },
                        &|poll| poll(),
                    )
                    .await
                    .unwrap()
            }))
        } else {
            None
        };
        let take_barrier = || async {
            tokio::time::timeout(Duration::from_secs(20), listener.accept())
                .await
                .unwrap()
                .unwrap()
                .0
        };
        let mut blocker = if holder.is_some() {
            Some(take_barrier().await)
        } else {
            None
        };
        let dispatch = {
            let sender = sender.clone();
            let id = entry_id.clone();
            tokio::spawn(async move { sender.send(id).await })
        };
        if let Some(holder) = holder {
            tokio::time::timeout(Duration::from_secs(20), async {
                while !gateway.status().iter().any(|s| s.queued > 0) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            rules.save("version = 1\n[[rule]]\nid = 'stop-reply'\naction = 'deny'\nmcp = 'slack/slack_reply_to_thread'").await.unwrap();
            blocker.as_mut().unwrap().write_all(&[1]).await.unwrap();
            holder.await.unwrap();
            dispatch.await.unwrap();
        } else {
            let mut barrier = take_barrier().await;
            let ack = outbox.get(entry_id.clone()).await.unwrap().entry;
            let sent = replies.get(started.id.clone()).await.unwrap();
            assert_eq!(sent.stage, "sent");
            assert_eq!(sent.sent_id, ack.result.unwrap().sent_id);
            dispatch.abort();
            assert!(dispatch.await.unwrap_err().is_cancelled());
            barrier.write_all(&[1]).await.unwrap();
            outbox.recover().await;
            connect().recover_checks().await;
            assert_eq!(
                outbox
                    .get(entry_id.clone())
                    .await
                    .unwrap()
                    .entry
                    .result
                    .unwrap()
                    .check,
                OutboxCheck::RemoteMatches
            );
        }
    } else {
        sender.send(entry_id.clone()).await;
    }
    // A second pass over the same entry sends nothing.
    sender.send(entry_id.clone()).await;

    let done = outbox.get(entry_id).await.unwrap().entry;
    if mode == "queued" {
        assert_eq!(done.state, OutboxState::Failed);
        assert_eq!(calls(dir.path(), "slack_reply_to_thread"), 0);
        assert_eq!(calls(dir.path(), "slack_get_thread_replies"), 0);
    } else if replace {
        assert_eq!(done.failure, Some(OutboxFailure::ToolChanged));
        assert_eq!(calls(dir.path(), "slack_reply_to_thread"), 0);
        assert_eq!(calls(dir.path(), "slack_get_thread_replies"), 0);
    } else {
        assert_eq!((done.state, done.failure), (OutboxState::Sent, None));
        assert_eq!(calls(dir.path(), "slack_reply_to_thread"), 1);
        assert_eq!(
            calls(dir.path(), "slack_get_thread_replies"),
            if mode == "restart" { 2 } else { 1 }
        );
        let view = replies.get(started.id.clone()).await.unwrap();
        let stage = if mode == "duplicate" {
            "delivery_failed"
        } else {
            "verified"
        };
        assert_eq!(view.stage, stage);
        assert!(view.sent_id.is_some());
        let stages: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::ReplyChanged(v) => Some(v.stage.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(stages, ["draft", "draft", "approved", stage]);
    }
    gateway.shutdown(Duration::from_secs(3)).await;
}
