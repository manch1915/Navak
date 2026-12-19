use super::*;
use navak_core::mcp::{ALL_PROFILE, McpConfig};
use navak_mcp::{ClientMcpConfig, Gateway, GatewayOptions};
use rmcp::{
    RoleClient, ServiceExt as _,
    model::CallToolRequestParams,
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};

async fn client(config: &ClientMcpConfig, name: &str) -> RunningService<RoleClient, ()> {
    let (_, url) = config.servers().iter().find(|(n, _)| n == name).unwrap();
    let mut http = StreamableHttpClientTransportConfig::with_uri(url.clone());
    http.auth_header = Some(config.expose_token().into());
    ().serve(StreamableHttpClientTransport::from_config(http))
        .await
        .unwrap()
}

async fn call(client: &RunningService<RoleClient, ()>, args: Value) -> Option<Value> {
    let reply = client
        .call_tool(
            CallToolRequestParams::new("devserver").with_arguments(args.as_object()?.clone()),
        )
        .await
        .ok()?;
    let model = serde_json::to_value(reply).ok()?;
    if model["isError"] == true {
        return None;
    }
    let body: Value = serde_json::from_str(model["content"][0]["text"].as_str()?).ok()?;
    (body["type"] == "browser_data").then(|| body["data"].clone())
}

async fn approve(outbox: &Outbox, id: &str, rev: u32, key: &str) {
    outbox
        .decide_from_peer(
            DecideOutbox {
                id: id.into(),
                expected_revision: Some(rev),
                decision: OutboxDecision::Approve,
                operation_id: key.into(),
            },
            true,
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_service_controls_only_its_reviewed_run_and_releases_masked_error_logs_separately()
-> Result<(), Box<dyn std::error::Error>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project");
    std::fs::create_dir_all(root.join(".navak"))?;
    let port = navak_preview::port::free_port()?;
    let program = serde_json::to_string(&fixture_binary()?)?;
    let marker = temp.path().join("server-started");
    std::fs::write(
        root.join(navak_preview::config::LAUNCH_TOML),
        format!(
            "[[server]]\nname='local'\ncommand={program}\nargs=['--print','Error public-fixture: fixture-late-secret','--lifetime','60','--ready-after-ms','1500','--marker',{}]\nport={port}\nauto_port=false\n",
            serde_json::to_string(&marker)?
        ),
    )?;
    let store = Store::spawn(navak_store::Db::open_in_memory()?)?;
    let owner = project_session(&store, &root).await?;
    let neighbor = project_session(&store, &root).await?;
    let ids = [owner.clone(), neighbor.clone()];
    store
        .call(move |db| {
            for id in &ids {
                db.set_session_state(id, navak_core::model::SessionState::Active, None)?;
            }
            Ok(())
        })
        .await?;
    let outbox = Outbox::with_publish(store.clone(), Arc::new(|_| {}));
    let servers = Servers::new(temp.path(), outbox.masking());
    let rules = crate::tool_rules::ToolRules::load(temp.path(), Arc::new(|_| {}));
    let mut options = GatewayOptions::new("fixture-operator", temp.path().join("catalog"));
    options.outbound = navak_mcp::OutboundOptions {
        enabled: true,
        gate: Arc::new(crate::mcp_outbox::McpOutboxGate::new(
            outbox.clone(),
            store.clone(),
            rules.clone(),
        )),
        ..Default::default()
    };
    let gateway = Gateway::start(McpConfig::default(), options).await?;
    let views = preview_config::browser::BrowserViews::new(temp.path().join("pictures"));
    let library =
        crate::artifacts::Artifacts::new(temp.path().join("artifacts"), outbox.masking().clone());
    gateway.install_artifacts(library.session_tools(
        store.clone(),
        Some(views),
        Some(AgentServers::new(servers.clone(), outbox.clone())),
        None,
        rules.clone(),
    ))?;
    let access = gateway.client_config(ALL_PROFILE, owner.as_str())?;
    let agent = client(&access, "browser").await;
    let other = client(
        &gateway.client_config(ALL_PROFILE, neighbor.as_str())?,
        "browser",
    )
    .await;
    let artifacts = client(&access, "artifacts").await;
    assert!(
        agent
            .list_all_tools()
            .await?
            .iter()
            .any(|t| t.name == "devserver")
    );
    assert!(
        artifacts
            .list_all_tools()
            .await?
            .iter()
            .all(|t| t.name != "devserver")
    );
    assert!(call(&artifacts, json!({"action":"status"})).await.is_none());
    let status = call(&agent, json!({"action":"status"})).await.unwrap();
    assert_eq!(status, json!({"state":"stopped","selections":[]}));
    let PreviewConfigReply::Found { entries, .. } =
        preview_config::read_project(&root, &owner, outbox.masking())
    else {
        panic!("missing launch")
    };
    let Some(PreviewEntry::Server {
        selection: Some(choice),
        ..
    }) = entries.first()
    else {
        panic!("missing selection")
    };
    let start = json!({"action":"start","selection":choice});
    assert!(call(&agent, start.clone()).await.is_none());
    let review = preview_config::review::request(
        &store,
        &outbox,
        PreviewReviewRequest {
            session_id: owner.clone(),
            selection: choice.clone(),
            operation_id: "fixture-review".into(),
        },
    )
    .await?;
    approve(
        &outbox,
        &review.id,
        review.revision,
        "fixture-launch-approve",
    )
    .await;
    assert_eq!(
        call(&agent, json!({"action":"status"})).await.unwrap()["selections"],
        json!([choice])
    );
    {
        let foreign = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))?;
        // An independently listening local process cannot stand in for our reviewed child.
        assert!(call(&agent, start.clone()).await.is_none());
        assert_eq!(foreign.local_addr()?.port(), port);
    }
    let run = call(&agent, start.clone()).await.unwrap();
    assert_eq!(run["port"], port);
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let stop = json!({"action":"stop","selection":choice,"run_id":run_id});
    let log =
        |errors| json!({"action":"logs","selection":choice,"run_id":run_id,"errors_only":errors});
    assert!(call(&other, stop.clone()).await.is_none());
    assert!(call(&other, log(true)).await.is_none());
    assert!(
        call(
            &agent,
            json!({"action":"start","selection":choice,"program":"invalid"})
        )
        .await
        .is_none()
    );
    assert!(
        call(
            &agent,
            json!({"action":"logs","selection":choice,"run_id":run_id,"port":port})
        )
        .await
        .is_none()
    );
    rules
        .save("version=1\n[[rule]]\nid='review-devserver'\naction='ask'\nmcp='browser/devserver'\n")
        .await?;
    let held = call(&agent, log(true)).await.unwrap();
    assert_eq!(held["state"], "needs_log_review");
    assert!(held.get("lines").is_none());
    let card_id = held["card_id"].as_str().unwrap().to_owned();
    let stored = store
        .call({
            let id = card_id.clone();
            move |db| db.outbox_entry(&id)
        })
        .await?;
    assert_eq!(stored.class, navak_store::PREVIEW_LOG_CLASS);
    assert!(!stored.text.contains("fixture-late-secret"));
    let _secret = outbox
        .masking()
        .known()
        .scope("fixture-late-secret")
        .unwrap();
    approve(&outbox, &card_id, stored.revision, "fixture-logs-approve").await;
    let lines = call(&agent, log(true)).await.unwrap();
    let visible = lines["lines"].as_array().unwrap();
    assert!(!visible.is_empty() && visible.len() <= 20);
    assert!(
        visible
            .iter()
            .all(|l| l["text"].as_str().unwrap().contains("Error public-fixture"))
    );
    assert!(!lines.to_string().contains("fixture-late-secret"));
    assert_eq!(
        call(&agent, log(false)).await.unwrap()["state"],
        "needs_log_review"
    );
    let repeat = call(&agent, log(true)).await.unwrap();
    assert_eq!(repeat["state"], "needs_log_review");
    assert_ne!(repeat["card_id"], card_id);
    let saved_id = card_id.clone();
    let consumed = store.call(move |db| db.outbox_entry(&saved_id)).await?;
    assert!(consumed.result.is_none() && !consumed.text.contains("public-fixture"));
    rules
        .save(
            "version=1\n[[rule]]\nid='review-devserver'\naction='deny'\nmcp='browser/devserver'\n",
        )
        .await?;
    assert!(call(&agent, log(true)).await.is_none());
    rules.delete("review-devserver").await?;
    assert_eq!(
        call(&agent, stop.clone()).await.unwrap()["state"],
        "stopped"
    );
    let next = call(&agent, start.clone()).await.unwrap();
    assert_ne!(next["run_id"], run_id);
    assert!(call(&agent, stop).await.is_none());
    assert!(call(&agent, log(true)).await.is_none());
    assert_eq!(
        call(&agent, json!({"action":"status"})).await.unwrap()["run_id"],
        next["run_id"]
    );
    assert_eq!(
        call(
            &agent,
            json!({"action":"logs","run_id":next["run_id"],"selection":choice,"errors_only":true})
        )
        .await
        .unwrap()["state"],
        "needs_log_review"
    );
    assert!(call(&other, log(true)).await.is_none());
    let stop_next = json!({"action":"stop","selection":choice,"run_id":next["run_id"]});
    assert!(call(&agent, stop_next).await.is_some());
    std::fs::remove_file(&marker)?;
    let (withdrawn, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(call(&agent, start.clone()), async {
            while !marker.is_file() {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            gateway.detach(access.grant());
        })
    })
    .await?;
    assert!(withdrawn.is_none());
    let fresh = client(
        &gateway.client_config(ALL_PROFILE, owner.as_str())?,
        "browser",
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if call(&fresh, json!({"action":"status"}))
                .await
                .is_some_and(|s| s["state"] == "stopped")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await?;
    assert!(
        call(&fresh, start).await.is_some(),
        "cancelled startup blocked a later run"
    );
    // Prepare a short handoff, then let an actual stop mark this run closing.
    // The stop must wait for the lease; the response must refuse as soon as closing is visible.
    let active = servers.view_origin(root.clone())?;
    let supervisor = servers.supervisor.as_ref().unwrap();
    let observer = supervisor.lease_view(&root, &active.reviewed.id).unwrap();
    let handoff =
        super::super::agent::LogHandoff::pin(supervisor, &root, &active.reviewed, || Some(()))
            .unwrap();
    let stopping = supervisor.stop_reviewed_if(
        &root,
        &active.reviewed,
        || std::future::ready(true),
        || Some(()),
    );
    let (stopped, reply) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(stopping, async move {
            observer.cancelled().await;
            drop(observer);
            handoff.publish(|| Some("stale synthetic tail"))
        })
    })
    .await?;
    assert!(
        stopped && reply.is_none(),
        "closing run released prepared data"
    );
    servers.shutdown().await;
    gateway.shutdown(Duration::from_secs(3)).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawing_a_queued_start_before_spawn_preserves_the_vacant_slot()
-> Result<(), Box<dyn std::error::Error>> {
    use tokio::sync::{Notify, oneshot};
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project");
    std::fs::create_dir_all(root.join(".navak"))?;
    let marker = temp.path().join("must-not-exist");
    let port = navak_preview::port::free_port()?;
    let program = serde_json::to_string(&fixture_binary()?)?;
    std::fs::write(
        root.join(navak_preview::config::LAUNCH_TOML),
        format!(
            "[[server]]\nname='pending'\ncommand={program}\nport={port}\nargs=['--marker',{}]\n",
            serde_json::to_string(&marker)?
        ),
    )?;
    let store = Store::spawn(navak_store::Db::open_in_memory()?)?;
    let outbox = Outbox::with_publish(store.clone(), Arc::new(|_| {}));
    let servers = Servers::new(temp.path(), outbox.masking());
    let supervisor = servers.supervisor.as_ref().unwrap();
    let session = project_session(&store, &root).await?;
    let config = navak_preview::config::load(&root)?.unwrap();
    let selection =
        preview_config::review::selection(&session, &root, config.source, &config.servers[0])
            .unwrap();
    let entered = Notify::new();
    let (signal, closed) = oneshot::channel::<()>();
    let attempt = supervisor.reserve_start(&root)?;
    let (choice, owner, project, arrived) = (&selection, &session, &root, &entered);
    let review = move |expected: Option<Fingerprint>| async move {
        if expected.is_some() {
            arrived.notify_one();
            std::future::pending::<()>().await;
        }
        let launch = preview_config::review::selected_launch(owner, project, choice)
            .map_err(|_| StartError::Changed)?;
        Ok((launch.file, launch.name, launch.digest))
    };
    let call = attempt.start_if_vacant(
        uuid::Uuid::new_v4().to_string(),
        selection.clone(),
        review,
        || Some(()),
        async move {
            let _ = closed.await;
        },
        |action| async move { action.execute() },
    );
    let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(call, async {
            entered.notified().await;
            let _ = signal.send(());
        })
    })
    .await?;
    assert!(result.is_err());
    assert!(!marker.exists());
    assert!(!matches!(
        supervisor.status(&root).state,
        ServerState::Running { .. }
    ));
    // A different cancellation can arrive after preparing the command but before
    // its database dispatch actually runs. Even an already-released stop is observable.
    let (enqueued, wait_for_queue) = oneshot::channel::<()>();
    let (release, wait_for_release) = oneshot::channel::<()>();
    let attempt = supervisor.reserve_start(&root)?;
    let check = |_| {
        std::future::ready(
            preview_config::review::selected_launch(&session, &root, &selection)
                .map(|l| (l.file, l.name, l.digest))
                .map_err(|_| StartError::Changed),
        )
    };
    let held = attempt.start_if_vacant(
        uuid::Uuid::new_v4().to_string(),
        selection.clone(),
        check,
        || Some(()),
        std::future::pending(),
        move |action| async move {
            let _ = enqueued.send(());
            wait_for_release.await.unwrap();
            let result = action.execute();
            assert!(matches!(&result, Err(StartError::Cancelled)));
            result
        },
    );
    let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(held, async {
            wait_for_queue.await.unwrap();
            drop(supervisor.reserve_stop(&root).unwrap());
            let _ = release.send(());
        })
    })
    .await?;
    assert!(matches!(result, Err(StartError::Cancelled)) && !marker.exists());
    servers.shutdown().await;
    Ok(())
}
