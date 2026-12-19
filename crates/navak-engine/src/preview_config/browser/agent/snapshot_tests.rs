use super::*;
use crate::artifacts::{Artifacts, connect_named_session_tools};
use navak_core::mcp::{ALL_PROFILE, McpConfig};
use navak_core::model::{AgentKind, NewSession, SessionClass, SessionState};
use navak_core::request::{RequestAnswer, RequestDecision, RequestId};
use navak_mcp::{Gateway, GatewayOptions};
use rmcp::model::CallToolRequestParams;

async fn pending(manager: &SessionManager, id: &SessionId) -> RequestId {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Some(card) = manager
                .requests(Some(id))
                .into_iter()
                .find(|p| p.tool_name == "browser_snapshot")
            {
                return card.id;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("current owner card")
}

async fn prepare(rx: &mut mpsc::Receiver<Control>, manager: &SessionManager, document: NonZeroU64) {
    let Control::Agent(mut op, ack) = rx.recv().await.unwrap() else {
        panic!("expected a private preflight")
    };
    let Some(SnapshotPhase::Prepare(tx)) = op.snapshot.take() else {
        panic!("content was requested without permission")
    };
    assert!(tx.send((document, manager.clone())).is_ok());
    ack.send(Ok(Value::Null)).unwrap();
}

#[tokio::test]
async fn a_direct_snapshot_call_needs_its_own_owner_and_current_document() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, manager) = super::super::tests::fixture().await;
    struct Rule(Arc<std::sync::atomic::AtomicBool>);
    impl navak_sessions::RequestGate for Rule {
        fn check(
            &self,
            request: navak_sessions::GateRequest,
        ) -> navak_sessions::BoxFuture<'static, navak_sessions::GateVerdict> {
            let deny = self.0.load(std::sync::atomic::Ordering::SeqCst)
                && request.tool_name == "mcp__browser__browser_snapshot";
            Box::pin(async move {
                if deny {
                    navak_sessions::GateVerdict::Refuse("fixture owner refused".into())
                } else {
                    navak_sessions::GateVerdict::Allow
                }
            })
        }
    }
    let denied_by_rule = Arc::new(std::sync::atomic::AtomicBool::new(true));
    manager.set_request_gate(Arc::new(Rule(denied_by_rule.clone())));
    let make = || {
        store.call(|db| {
            let row = db.create_session(&NewSession {
                agent: AgentKind::Codex,
                provider: None,
                cwd: r"C:\fixture".into(),
                title: None,
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            })?;
            db.set_session_state(&row.id, SessionState::Active, None)?;
            Ok(row.id)
        })
    };
    let id = make().await.unwrap();
    let neighbor = make().await.unwrap();
    let views = BrowserViews::new(tmp.path().join("records"));
    let mut view = super::super::tests::session_view(&manager, 11, 1, id.clone());
    let (tx, mut rx) = mpsc::channel(2);
    Arc::get_mut(&mut view).unwrap().controls = tx;
    views.state().reserve(view).unwrap();
    views.state().ready = true;
    let gateway = Gateway::start(
        McpConfig::default(),
        GatewayOptions::new("snapshot-fixture", tmp.path().join("catalog")),
    )
    .await
    .unwrap();
    let library = Artifacts::new(tmp.path().to_owned(), crate::secrets::Masking::detached());
    gateway
        .install_artifacts(library.session_tools(
            store,
            Some(views.clone()),
            None,
            None,
            crate::tool_rules::ToolRules::in_memory(),
        ))
        .unwrap();
    let active = gateway.client_config(ALL_PROFILE, id.as_str()).unwrap();
    let other = gateway
        .client_config(ALL_PROFILE, neighbor.as_str())
        .unwrap();
    let owner = connect_named_session_tools(&active, "browser").await;
    let foreign = connect_named_session_tools(&other, "browser").await;
    let artifacts = connect_named_session_tools(&active, "artifacts").await;
    let call = || CallToolRequestParams::new("browser_snapshot");
    assert!(
        owner
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .all(|t| t.name != "browser_snapshot")
    );
    views.state().helper_snapshot = true;
    assert!(
        owner
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|t| t.name == "browser_snapshot")
    );
    for other in [&foreign, &artifacts] {
        assert!(
            other
                .list_all_tools()
                .await
                .unwrap()
                .iter()
                .all(|t| t.name != "browser_snapshot")
        );
        let res = other.call_tool(call()).await;
        assert!(res.is_err() || res.unwrap().is_error == Some(true));
    }
    assert!(rx.try_recv().is_err());
    let document = NonZeroU64::new(17).unwrap();
    let (blocked, ()) = tokio::join!(
        owner.call_tool(call()),
        prepare(&mut rx, &manager, document)
    );
    assert!(blocked.is_err() && manager.requests(Some(&id)).is_empty() && rx.try_recv().is_err());
    denied_by_rule.store(false, std::sync::atomic::Ordering::SeqCst);
    let (denied, id1) = tokio::join!(owner.call_tool(call()), async {
        prepare(&mut rx, &manager, document).await;
        let p = pending(&manager, &id).await;
        assert!(rx.try_recv().is_err(), "no target read before the decision");
        // The neighbor must reach its own preview authorization while this
        // owner's card is still open. It cannot inspect the first session's tab.
        let other = tokio::time::timeout(
            Duration::from_secs(3),
            foreign.call_tool(CallToolRequestParams::new("browser_layout")),
        )
        .await
        .expect("an outstanding owner card held the shared browser queue")
        .unwrap();
        assert_eq!(other.is_error, Some(true));
        assert!(rx.try_recv().is_err());
        assert!(
            manager
                .answer_request(&p, RequestAnswer::new(RequestDecision::AllowSession))
                .await
                .is_err()
        );
        manager
            .answer_request(&p, RequestAnswer::new(RequestDecision::Deny))
            .await
            .unwrap();
        p
    });
    assert!(denied.is_err());
    assert!(rx.try_recv().is_err());
    let (changed, ()) = tokio::join!(owner.call_tool(call()), async {
        prepare(&mut rx, &manager, document).await;
        let p = pending(&manager, &id).await;
        assert_ne!(p, id1);
        assert!(
            manager
                .answer_request(&id1, RequestAnswer::new(RequestDecision::AllowOnce))
                .await
                .is_err()
        );
        let (obsolete, ()) = tokio::join!(
            manager.answer_request(&p, RequestAnswer::new(RequestDecision::AllowOnce)),
            async {
                let Control::Agent(op, ack) = rx.recv().await.unwrap() else {
                    panic!("expected reviewed call")
                };
                let Some(SnapshotPhase::Read {
                    document: expected, ..
                }) = &op.snapshot
                else {
                    panic!("missing captured document")
                };
                assert_eq!(*expected, document);
                drop(op);
                let _ = ack.send(Err(stale()));
            }
        );
        assert!(obsolete.is_err());
    });
    assert!(changed.is_err());
    let (released, ()) = tokio::join!(owner.call_tool(call()), async {
        prepare(&mut rx, &manager, document).await;
        let p = pending(&manager, &id).await;
        let (ok, ()) = tokio::join!(
            manager.answer_request(&p, RequestAnswer::new(RequestDecision::AllowOnce)),
            async {
                let Control::Agent(mut op, ack) = rx.recv().await.unwrap() else {
                    panic!("expected a confirmed read")
                };
                let Some(SnapshotPhase::Read {
                    document: expected,
                    decision,
                    output,
                    ..
                }) = op.snapshot.take()
                else {
                    panic!("missing exact owner reply")
                };
                assert_eq!(expected, document);
                assert!(decision.confirm());
                assert!(output.finish(&navak_browser_tools::wrap_page_data(
                    "synthetic accessibility",
                    40960
                )));
                let _ = ack.send(Ok(Value::Null));
            }
        );
        assert!(ok.is_ok());
        assert!(
            manager
                .answer_request(&p, RequestAnswer::new(RequestDecision::AllowOnce))
                .await
                .is_err()
        );
    });
    assert!(
        serde_json::to_string(&released.unwrap())
            .unwrap()
            .contains("synthetic accessibility")
    );
    let (revoked, ()) = tokio::join!(owner.call_tool(call()), async {
        prepare(&mut rx, &manager, document).await;
        let p = pending(&manager, &id).await;
        gateway.detach(active.grant());
        tokio::task::yield_now().await;
        assert!(
            manager
                .answer_request(&p, RequestAnswer::new(RequestDecision::AllowOnce))
                .await
                .is_err()
        );
    });
    assert!(revoked.is_err() && rx.try_recv().is_err());
    drop((owner, foreign, artifacts));
    gateway.shutdown(Duration::from_secs(3)).await;
}
