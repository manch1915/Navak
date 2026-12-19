use super::*;
use navak_core::model::SessionId;

pub(super) async fn fixture() -> (navak_store::Store, SessionManager) {
    let store = navak_store::Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap();
    let manager = SessionManager::new(
        store.clone(),
        navak_sessions::ManagerConfig::new("unused.exe"),
    )
    .await
    .unwrap();
    (store, manager)
}

pub(super) fn view(manager: &SessionManager, peer: u64, id: u64) -> Arc<View> {
    session_view(manager, peer, id, SessionId("fixture".into()))
}

pub(super) fn session_view(
    manager: &SessionManager,
    peer: u64,
    id: u64,
    session: SessionId,
) -> Arc<View> {
    let (controls, _) = mpsc::channel(1);
    let (_, finished) = watch::channel(None);
    Arc::new(View {
        recorder: Default::default(),
        key: Key(ConnectionId(peer), id),
        session: ViewSession::new(manager, session).unwrap(),
        stop: CancellationToken::new(),
        controls,
        finished,
    })
}

#[tokio::test]
async fn close_before_slow_open_reserves_a_tombstone_for_that_connection_only() {
    let (_, manager) = fixture().await;
    let mut state = State::default();
    state.close(Key(ConnectionId(1), 7));
    assert!(state.reserve(view(&manager, 1, 7)).is_err());
    assert!(state.reserve(view(&manager, 1, 4)).is_err());
    state.reserve(view(&manager, 2, 1)).unwrap();
    state.ready = true;
    assert!(state.close(Key(ConnectionId(1), 9)).is_empty());
    assert!(state.is_current(Key(ConnectionId(2), 1)));
    assert!(state.ready);
    assert!(state.reserve(view(&manager, 1, 10)).is_err());
}

#[tokio::test]
async fn replacement_requires_new_layout_and_stale_close_cannot_hide_it() {
    let (_, manager) = fixture().await;
    let mut state = State::default();
    let old = view(&manager, 2, 1);
    state.reserve(old.clone()).unwrap();
    state.running = Some(old.clone());
    state.ready = true;
    let replacement = view(&manager, 2, 2);
    state.reserve(replacement.clone()).unwrap();
    assert!(old.stop.is_cancelled());
    assert!(!state.ready);
    let retiring = state.close(old.key);
    assert_eq!(retiring.len(), 1);
    assert!(Arc::ptr_eq(&retiring[0], &old));
    assert!(!replacement.stop.is_cancelled());
    assert!(state.is_current(replacement.key));
}

#[tokio::test]
async fn page_controls_require_the_ready_view_on_the_same_connection() {
    let (_, manager) = fixture().await;
    let views = BrowserViews::new(std::path::PathBuf::new());
    let mut active = view(&manager, 1, 4);
    let (controls, mut received) = mpsc::channel(1);
    Arc::get_mut(&mut active).unwrap().controls = controls;
    views.state().reserve(active.clone()).unwrap();
    assert!(
        views
            .control(active.key, PageCommand::Reload)
            .await
            .is_err()
    );
    views.state().ready = true;
    for stale_key in [Key(ConnectionId(2), 4), Key(ConnectionId(1), 3)] {
        assert!(views.control(stale_key, PageCommand::Reload).await.is_err());
        let result = views
            .request(stale_key, |ack| {
                Control::Navigate(PreviewNavigateAction::Read, ack)
            })
            .await;
        assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
        let tabs = views
            .request(stale_key, |ack| Control::Tabs(PreviewTabAction::Read, ack))
            .await;
        assert_eq!(tabs.unwrap_err().code, ErrorCode::Conflict);
    }
    let wanted = navak_ipc::PreviewViewport::Phone;
    let (applied, ()) = tokio::join!(
        views.control(active.key, PageCommand::Viewport(wanted)),
        async {
            let Control::Page(PageCommand::Viewport(preset), ack) = received.recv().await.unwrap()
            else {
                panic!("expected viewport");
            };
            assert_eq!(preset, wanted);
            ack.send(Ok(())).unwrap();
        }
    );
    applied.unwrap();
}

#[tokio::test]
async fn only_a_full_live_control_queue_reports_a_pending_action() {
    let (_, manager) = fixture().await;
    let views = BrowserViews::new(std::path::PathBuf::new());
    let mut active = view(&manager, 1, 4);
    let (controls, mut received) = mpsc::channel(1);
    Arc::get_mut(&mut active).unwrap().controls = controls;
    views.state().reserve(active.clone()).unwrap();
    views.state().ready = true;

    let (ack, first) = oneshot::channel();
    assert!(
        active
            .controls
            .try_send(Control::Page(PageCommand::Reload, ack))
            .is_ok()
    );
    let read = || {
        views.request(active.key, |ack| {
            Control::Navigate(PreviewNavigateAction::Read, ack)
        })
    };
    assert_eq!(
        read().await.unwrap_err(),
        RpcError::conflict("preview action pending")
    );

    let Control::Page(PageCommand::Reload, acknowledge) = received.try_recv().unwrap() else {
        panic!("expected the original reload");
    };
    acknowledge.send(Ok(())).unwrap();
    first.await.unwrap().unwrap();
    let (unanswered, ()) = tokio::join!(read(), async { drop(received.recv().await.unwrap()) });
    assert_eq!(unanswered.unwrap_err(), stale());
    drop(received);
    assert_eq!(read().await.unwrap_err(), stale());
}

#[tokio::test]
async fn replacing_a_view_discards_navigation_and_tab_replies_already_in_flight() {
    let (_, manager) = fixture().await;
    let views = BrowserViews::new(std::path::PathBuf::new());
    let old = view(&manager, 1, 4);
    views.state().reserve(old.clone()).unwrap();
    views.state().ready = true;
    let replacement = view(&manager, 1, 5);
    views.state().reserve(replacement).unwrap();
    views.state().ready = true;
    let (ack, received) = oneshot::channel();
    let navigation = PreviewNavigation {
        address: Some("/prior-project".into()),
        can_back: true,
        can_forward: false,
        rejected: false,
    };
    assert_eq!(
        views
            .return_current(old.key, navigation, ack)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert!(received.await.is_err());

    let (ack, received) = oneshot::channel();
    let tabs = PreviewTabs {
        active: 1,
        items: vec![1],
        rejected: false,
    };
    assert_eq!(
        views.return_current(old.key, tabs, ack).unwrap_err().code,
        ErrorCode::Conflict
    );
    assert!(received.await.is_err());
}

#[tokio::test]
async fn failed_open_replies_while_the_helper_is_still_closing() {
    let (reply, mut window) = oneshot::channel();
    let mut pending = Some(reply);
    let (closed, closing) = oneshot::channel();
    let finish = End::after_run(Err(unavailable()), &mut pending, async {
        closing.await.expect("cleanup result")
    });
    tokio::pin!(finish);
    tokio::select! {
        biased;
        _ = &mut finish => panic!("cleanup has not finished"),
        () = std::future::ready(()) => {}
    }
    let error = window.try_recv().expect("opening failure").unwrap_err();
    assert_eq!(error.code, ErrorCode::Unavailable);

    closed.send(Err(stale())).unwrap();
    let end = finish.await;
    assert_eq!(end.open.unwrap_err().code, ErrorCode::Unavailable);
    assert_eq!(end.clean.unwrap_err().code, ErrorCode::Conflict);
}

#[tokio::test]
async fn close_waits_for_running_job_and_cancels_the_queued_replacement() {
    let (_, manager) = fixture().await;
    let mut state = State::default();
    let (done, finished) = watch::channel(None);
    let mut old = view(&manager, 1, 1);
    Arc::get_mut(&mut old).unwrap().finished = finished;
    state.reserve(old.clone()).unwrap();
    state.running = Some(old.clone());
    let new = view(&manager, 1, 2);
    state.reserve(new.clone()).unwrap();
    let closing = state.close(new.key);
    assert_eq!(closing.len(), 2);
    assert!(new.stop.is_cancelled() && old.stop.is_cancelled());
    assert!(!state.is_current(new.key));
    let wait = old.wait();
    tokio::pin!(wait);
    tokio::select! { biased; _ = &mut wait => panic!("released the running job early"), _ = std::future::ready(()) => {} }
    done.send_replace(Some(Ok(())));
    wait.await.unwrap();
    assert!(state.reserve(view(&manager, 1, 2)).is_err());
}

#[tokio::test]
async fn session_revoke_queued_open_and_delayed_result_are_bound_to_their_session() {
    use navak_core::model::{AgentKind, NewSession, SessionClass};
    let (store, manager) = fixture().await;
    let (a, b) = store
        .call(|db| {
            let project = NewSession {
                cwd: r"C:\fixture".into(),
                agent: AgentKind::Codex,
                class: SessionClass::Interactive,
                provider: None,
                title: None,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            };
            Ok((
                db.create_session(&project)?.id,
                db.create_session(&project)?.id,
            ))
        })
        .await
        .unwrap();
    let views = BrowserViews::new(std::path::PathBuf::new());
    let active = session_view(&manager, 1, 1, a.clone());
    {
        let mut state = views.state();
        state.reserve(active.clone()).unwrap();
        state.running = Some(active.clone());
        state.ready = true;
    }
    // Park a successful reply after its last asynchronous project check.
    let (checked, check_done) = oneshot::channel();
    let (resume, released) = oneshot::channel();
    let (ack, delivered) = oneshot::channel();
    let (_, result) = tokio::join!(
        async {
            check_done.await.unwrap();
            manager.delete(&a).await.unwrap();
            resume.send(()).unwrap();
        },
        async {
            active.session.project(&manager).await.unwrap();
            checked.send(()).unwrap();
            released.await.unwrap();
            views.return_current(
                active.key,
                PreviewTabs {
                    active: 1,
                    items: vec![1],
                    rejected: false,
                },
                ack,
            )
        }
    );
    assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
    assert!(delivered.await.is_err());

    let pending = session_view(&manager, 1, 2, b.clone());
    views.state().reserve(pending.clone()).unwrap();
    assert!(views.state().is_current(pending.key));
    let held = views.exclusive.acquire().await.unwrap();
    let waiter = pending.session.while_open(&pending.stop, async {
        tokio::select! { biased; () = pending.stop.cancelled() => false, _ = views.exclusive.acquire() => true }
    });
    tokio::pin!(waiter);
    tokio::select! { biased; _ = &mut waiter => panic!("new session inherited old revocation"), _ = std::future::ready(()) => {} }
    manager.delete(&b).await.unwrap();
    drop(held);
    assert!(!waiter.await, "revoked view acquired the helper");
}

#[tokio::test]
async fn session_revoke_late_sleep_write_preserves_a_new_open_until_deletion() {
    use navak_core::model::{AgentKind, NewSession, SessionClass, SessionState};
    let (store, manager) = fixture().await;
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().to_string_lossy().into_owned();
    let (a, b) = store
        .call(move |db| {
            let new = NewSession {
                cwd,
                agent: AgentKind::Codex,
                class: SessionClass::Interactive,
                provider: None,
                title: None,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            };
            Ok((db.create_session(&new)?.id, db.create_session(&new)?.id))
        })
        .await
        .unwrap();
    let other = ViewSession::new(&manager, b).unwrap();
    assert_eq!(other.project(&manager).await.unwrap(), folder.path());

    let id = a.clone();
    store
        .call(move |db| db.set_session_state(&id, SessionState::Idle, None))
        .await
        .unwrap();
    // The actor retired the previous generation at process exit. A new
    // owner gesture can arrive before the asynchronous Asleep write lands.
    let reopened = ViewSession::new(&manager, a.clone()).unwrap();
    assert_eq!(reopened.project(&manager).await.unwrap(), folder.path());
    let id = a.clone();
    store
        .call(move |db| db.set_session_state(&id, SessionState::Asleep, None))
        .await
        .unwrap();
    assert_eq!(reopened.project(&manager).await.unwrap(), folder.path());
    assert_eq!(other.project(&manager).await.unwrap(), folder.path());

    manager.delete(&a).await.unwrap();
    let stop = CancellationToken::new();
    reopened.while_open(&stop, std::future::ready(())).await;
    assert!(stop.is_cancelled());
    assert_eq!(
        reopened.project(&manager).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(other.project(&manager).await.unwrap(), folder.path());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_preview_gateway_admits_only_the_selected_sessions_live_grant() {
    use crate::artifacts::{Artifacts, call_session_tool, connect_session_tools};
    use navak_core::mcp::{ALL_PROFILE, McpConfig};
    use navak_mcp::{Gateway, GatewayOptions};
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;

    let root = tempfile::tempdir().unwrap();
    let (store, manager) = fixture().await;
    let views = BrowserViews::new(root.path().join("records"));
    let create = |class| {
        store.call(move |db| {
            db.create_session(&navak_core::model::NewSession {
                agent: navak_core::model::AgentKind::Codex,
                provider: None,
                cwd: "C:\\fixture".into(),
                title: None,
                class,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            })
            .map(|s| s.id)
        })
    };
    let id = create(navak_core::model::SessionClass::Interactive)
        .await
        .unwrap();
    let other = create(navak_core::model::SessionClass::Interactive)
        .await
        .unwrap();
    let background = create(navak_core::model::SessionClass::Background)
        .await
        .unwrap();
    let mut selected = session_view(&manager, 1, 1, id.clone());
    let (send, mut received) = mpsc::channel(1);
    Arc::get_mut(&mut selected).unwrap().controls = send;
    views.state().reserve(selected).unwrap();
    views.state().ready = true;
    let gateway = Gateway::start(
        McpConfig::default(),
        GatewayOptions::new("synthetic-operator", root.path().join("catalog")),
    )
    .await
    .unwrap();
    let library = Artifacts::new(root.path().to_owned(), crate::secrets::Masking::detached());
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
    let owner = connect_session_tools(&active).await;
    let neighbor =
        connect_session_tools(&gateway.client_config(ALL_PROFILE, other.as_str()).unwrap()).await;
    let unattended = connect_session_tools(
        &gateway
            .client_config(ALL_PROFILE, background.as_str())
            .unwrap(),
    )
    .await;
    assert!(
        !unattended
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|t| matches!(t.name.as_ref(), "browser_layout" | "browser_viewport"))
    );
    views.state().helper_geometry = Some(false);
    assert!(
        !owner
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|t| t.name == "browser_layout")
    );
    assert!(
        call_session_tool(&owner, "browser_layout", json!({}))
            .await
            .0
    );
    assert!(received.try_recv().is_err());
    views.state().helper_geometry = Some(true);
    let tools = owner.list_all_tools().await.unwrap();
    for name in ["browser_layout", "browser_viewport"] {
        assert!(tools.iter().any(|t| t.name == name));
    }
    assert!(
        call_session_tool(&neighbor, "browser_layout", json!({}))
            .await
            .0
    );
    assert!(received.try_recv().is_err());

    let (reply, ()) = tokio::join!(
        call_session_tool(&owner, "browser_viewport", json!({"preset":"phone"})),
        async {
            let Control::Agent(_, ack) = received.recv().await.unwrap() else {
                panic!("unexpected controller action")
            };
            ack.send(Ok(json!({"width":375,"height":812}))).unwrap();
        }
    );
    assert!(!reply.0 && reply.1.contains("375"));

    let (late, ()) = tokio::join!(
        owner.call_tool(CallToolRequestParams::new("browser_layout")),
        async {
            let Control::Agent(op, ack) = received.recv().await.unwrap() else {
                panic!("unexpected controller action")
            };
            let queued_store = op.access.while_granted(std::future::pending::<()>());
            tokio::pin!(queued_store);
            tokio::select! {
                biased;
                _ = &mut queued_store => panic!("the current grant stopped pending work"),
                () = std::future::ready(()) => {},
            }
            gateway.detach(active.grant());
            assert!(
                tokio::time::timeout(Duration::from_secs(3), queued_store)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(op.access.grant.current().is_none());
            let _ = ack.send(Ok(json!({"should_never_arrive":true})));
        }
    );
    assert!(late.is_err());
    assert!(
        owner
            .call_tool(CallToolRequestParams::new("browser_layout"))
            .await
            .is_err()
    );
    assert!(received.try_recv().is_err());
    drop((neighbor, owner, unattended));
    gateway.shutdown(Duration::from_secs(5)).await;
}
