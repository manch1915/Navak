use super::*;

#[tokio::test]
async fn phone_tool_result_needs_a_current_device_and_session_grant_and_masks_only_the_remote_copy()
{
    use navak_core::{config::Config, event::AgentEvent, model::SessionId, paths::Paths};
    let (devices, store, credentials) = paired_phones();
    let auth = &credentials[0];
    let mut reader = store
        .list()
        .unwrap()
        .into_iter()
        .find(|d| d.name == "One")
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    let config_file = paths.config_file();
    std::fs::create_dir_all(paths.config_dir()).unwrap();
    // A real project marker stops visibility checks before the surrounding checkout.
    let project = visible_project();
    let cwd = project.path().display().to_string();
    let id = store
        .call_blocking(move |db| {
            Ok(db
                .create_session(&NewSession {
                    cwd,
                    agent: AgentKind::Codex,
                    title: None,
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                    provider: None,
                })?
                .id
                .0)
        })
        .unwrap();
    let session = SessionId(id.clone());
    let bus = EventBus::new();
    let masking = Masking::detached();
    let mut source = Source::new(masking.clone(), None, None)
        .with_provider_paths(paths)
        .with_tool_bus(bus.clone());
    let change_mask = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let revoke_at_publish = Arc::new(std::sync::atomic::AtomicBool::new(false));
    source.before_publish = Some(Arc::new({
        let change_mask = change_mask.clone();
        let revoke_at_publish = revoke_at_publish.clone();
        let store = store.clone();
        let device = reader.id.clone();
        let masking = masking.clone();
        move || {
            if revoke_at_publish.swap(false, std::sync::atomic::Ordering::SeqCst) {
                store.revoke(&device, 1).unwrap();
            }
            if change_mask.swap(false, std::sync::atomic::Ordering::SeqCst) {
                masking.learn("second-synthetic-mask");
            }
        }
    }));
    let unavailable = Phone::start(
        devices.clone().with_phone_reads(
            Source::new(Masking::without_rules(), None, None)
                .with_provider_paths(Paths::under(temp.path()))
                .with_tool_bus(bus.clone()),
        ),
    )
    .await;
    let desktop = devices.clone();
    let devices = devices.with_phone_reads(source);
    let phone = Phone::start(devices.clone()).await;
    let read = || phone.read("phone.tool_result", auth, &json!({"id":id}));
    let mut config = Config::default();
    config.remote.enabled = true;
    config.save(&config_file).unwrap();
    assert_eq!(read().send().await.unwrap().status(), StatusCode::FORBIDDEN);
    config
        .remote
        .tool_results
        .insert(reader.id.as_str().to_owned(), vec![id.clone()]);
    config.save(&config_file).unwrap();
    let empty = read().send().await.unwrap();
    assert_eq!(empty.status(), StatusCode::OK);
    assert_eq!(body(empty).await, json!({"text":null}));
    assert_eq!(
        unavailable
            .read("phone.tool_result", auth, &json!({"id":id}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    unavailable.close().await;
    let fixture = "invented-fixture-needle";
    let publish = |content: &str, extra: Value| {
        let mut fields = json!({"kind":"tool_result","tool_use_id":"private-call","content":content,
            "is_error":false,"parent_tool_use_id":null,"tool_kind":"shell"});
        fields
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let event: AgentEvent = serde_json::from_value(fields).unwrap();
        bus.publish(&navak_ipc::Event::SessionEvent {
            session_id: session.clone(),
            event,
            seq: None,
            at: None,
        });
    };
    publish(fixture, json!({}));
    assert_eq!(
        body(read().send().await.unwrap()).await,
        json!({"text":fixture})
    );
    change_mask.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(read().send().await.unwrap().status(), StatusCode::CONFLICT);
    masking.learn(fixture);
    publish("nested", json!({"parent_tool_use_id":"parent"}));
    publish("derived input", json!({"tool_kind":"edit"}));
    publish(
        "image caption",
        json!({"images":[{"id":"private-image","media_type":"image/png","bytes":1}]}),
    );
    publish(&"z".repeat(16385), json!({}));
    publish(
        "cut",
        json!({"truncated":{"total_bytes":9999,"head_bytes":2}}),
    );
    assert_eq!(
        body(read().send().await.unwrap()).await,
        json!({"text":"[redacted]"})
    );
    let prefix = "x ".repeat(1022);
    let full = format!("{prefix}{fixture}");
    let mut server_config = ServerConfig::new("fixture");
    let mut client_config = navak_ipc::ClientConfig::new("fixture", "0");
    client_config.pipe_name = format!(r"\\.\pipe\navak-test-result-{}", uuid::Uuid::new_v4());
    server_config.pipe_name.clone_from(&client_config.pipe_name);
    let server = Server::bind(server_config, bus.clone()).unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(server.serve(
        Arc::new(DesktopHandler(desktop)),
        stop.clone().cancelled_owned(),
    ));
    let client = navak_ipc::Client::connect_with(client_config)
        .await
        .unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    publish(&full, json!({}));
    assert_eq!(
        body(read().send().await.unwrap()).await,
        json!({"text":prefix})
    );
    let local = tokio::time::timeout(Duration::from_secs(5), events.next())
        .await
        .unwrap();
    assert!(
        matches!(local, Some(navak_ipc::Event::SessionEvent { event: AgentEvent::ToolResult { content, .. }, .. }) if content == full)
    );
    drop(client);
    stop.cancel();
    task.await.unwrap().unwrap();
    assert_eq!(
        phone
            .read("phone.tool_result", &credentials[1], &json!({"id":id}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    // The engine has already rendered the text and checked the device credential.
    // Remove just this session's sharing permission before HTTP releases the page.
    let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let _client = std::net::TcpStream::connect(socket.local_addr().unwrap()).unwrap();
    let connection = crate::devices::reads::ReadConnection::new(socket.accept().unwrap().0);
    let token = device_credential(read().build().unwrap().headers()).unwrap();
    let prepared = devices
        .phone_read(
            crate::devices::reads::Operation::ToolResult,
            &token,
            &serde_json::to_vec(&json!({"id":id})).unwrap(),
            &connection,
        )
        .unwrap();
    config.remote.tool_results.clear();
    config.save(&config_file).unwrap();
    let slot = Arc::new(tokio::sync::Semaphore::new(1))
        .try_acquire_owned()
        .unwrap();
    assert!(matches!(
        prepared.release(slot).await,
        Err(crate::devices::reads::ReadError::Forbidden)
    ));
    config
        .remote
        .tool_results
        .insert(reader.id.as_str().to_owned(), vec![id.clone()]);
    config.remote.enabled = false;
    config.save(&config_file).unwrap();
    assert_eq!(read().send().await.unwrap().status(), StatusCode::FORBIDDEN);
    config.remote.enabled = true;
    config.save(&config_file).unwrap();
    store
        .call_blocking(move |db| db.archive_session(&session))
        .unwrap();
    assert_eq!(read().send().await.unwrap().status(), StatusCode::NOT_FOUND);
    store.delete(&reader.id).unwrap();
    reader.scopes = [Scope::Send, Scope::Approve].into_iter().collect();
    store.insert(reader.clone()).unwrap();
    assert_eq!(read().send().await.unwrap().status(), StatusCode::FORBIDDEN);
    store.delete(&reader.id).unwrap();
    reader.scopes = [Scope::Read].into_iter().collect();
    store.insert(reader).unwrap();
    let reopened = SessionId(id.clone());
    store
        .call_blocking(move |db| db.unarchive_session(&reopened))
        .unwrap();
    revoke_at_publish.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        read().send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    phone.close().await;
}
