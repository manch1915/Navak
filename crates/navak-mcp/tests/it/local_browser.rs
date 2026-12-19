//! The engine-local browser has its own scoped token epoch and a serial queue.
use crate::common::*;

use navak_core::mcp::{ALL_PROFILE, Policy, Profile};
use navak_mcp::{
    ArtifactBackend, ArtifactFuture, ArtifactRequest, ArtifactSession, ClientMcpConfig,
    LocalPreview, PreviewTool,
};
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
};

struct TestPreview {
    block_first: AtomicBool,
    entered: tokio::sync::Notify,
}

impl ArtifactBackend for TestPreview {
    fn call(&self, _: ArtifactSession, _: ArtifactRequest) -> ArtifactFuture<'_> {
        Box::pin(async { Err("library fixture") })
    }
    fn native_browser(&self) -> Option<&dyn navak_mcp::NativeBrowser> {
        Some(self)
    }
    fn delivered_picks(&self) -> Option<&dyn navak_mcp::DeliveredPickReader> {
        Some(self)
    }
    fn local_preview(&self) -> Option<&dyn LocalPreview> {
        Some(self)
    }
}
impl navak_mcp::DeliveredPickReader for TestPreview {
    fn browser_picked(&self, session: ArtifactSession) -> ArtifactFuture<'_> {
        Box::pin(async move {
            Ok(match session.current() {
                Some("first") => json!({"tag":"button","selector":":root > :nth-child(2)"}),
                Some("second") => Value::Null,
                _ => return Err("unavailable"),
            })
        })
    }
}
impl navak_mcp::NativeBrowser for TestPreview {
    fn eligible(
        &self,
        session: ArtifactSession,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async move { matches!(session.current(), Some("paired" | "combined")) })
    }

    fn call(&self, _: ArtifactSession, _: navak_mcp::NativeBrowserRequest) -> ArtifactFuture<'_> {
        panic!("listing tools must not issue a native browser operation")
    }
}
impl LocalPreview for TestPreview {
    fn snapshot_supported(&self, session: Option<&str>) -> bool {
        matches!(session, None | Some("combined" | "snapshot"))
    }
    fn interactive(
        &self,
        session: ArtifactSession,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async move {
            session
                .current()
                .is_some_and(|id| !matches!(id, "background" | "paired"))
        })
    }
    fn preview(&self, session: ArtifactSession, _: PreviewTool) -> ArtifactFuture<'_> {
        Box::pin(async move {
            let id = session.current().ok_or("expired")?;
            if id == "first" && self.block_first.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                return std::future::pending().await;
            }
            let width = match id {
                "first" => 375,
                "second" => 768,
                _ => return Err("unavailable"),
            };
            Ok(json!({"width":width}))
        })
    }
}

async fn open(
    config: &ClientMcpConfig,
    name: &str,
) -> Result<RunningService<RoleClient, ()>, String> {
    let (_, address) = config
        .servers()
        .iter()
        .find(|(listed, _)| listed == name)
        .ok_or_else(|| format!("missing registered service {name}"))?;
    let mut http = StreamableHttpClientTransportConfig::with_uri(address.clone());
    http.auth_header = Some(config.expose_token().to_owned());
    ().serve(StreamableHttpClientTransport::from_config(http))
        .await
        .map_err(|error| error.to_string())
}

async fn width(client: &RunningService<RoleClient, ()>) -> Result<u64, String> {
    let call = client
        .call_tool(CallToolRequestParams::new("browser_layout"))
        .await
        .map_err(|error| error.to_string())?;
    let text = call
        .content
        .first()
        .and_then(|block| block.as_text())
        .ok_or("missing text response")?;
    let body: Value = serde_json::from_str(&text.text).map_err(|error| error.to_string())?;
    if body["type"] != "browser_data" {
        return Err("expected browser_data response".into());
    }
    body["data"]["width"]
        .as_u64()
        .ok_or_else(|| "missing viewport width".into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_browser_queue_is_visible_sessions_keep_their_tabs_and_a_stalled_call_expires()
-> Result<(), String> {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path(), vec![]).await;
    let backend = Arc::new(TestPreview {
        block_first: AtomicBool::new(true),
        entered: Default::default(),
    });
    gateway.install_artifacts(backend.clone()).unwrap();
    let first = gateway.client_config(ALL_PROFILE, "first").unwrap();
    let second = gateway.client_config(ALL_PROFILE, "second").unwrap();
    assert_eq!(first.local_browser_name(), Some("browser"));
    assert_eq!(first.local_artifact_name(), Some("artifacts"));
    let a = open(&first, "browser").await?;
    let b = open(&second, "browser").await?;
    assert_eq!(
        a.peer_info().unwrap().server_info.as_ref().unwrap().name,
        "browser"
    );
    let names: Vec<_> = a
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(
        names,
        ["browser_layout", "browser_viewport", "browser_picked"]
    );
    for (client, expected) in [
        (
            &a,
            json!({"tag":"button","selector":":root > :nth-child(2)"}),
        ),
        (&b, Value::Null),
    ] {
        let item = client
            .call_tool(CallToolRequestParams::new("browser_picked"))
            .await
            .unwrap();
        let reply = serde_json::to_value(item).unwrap();
        let shown: Value =
            serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(shown["data"], expected);
    }
    let foreign = json!({"session":"other"}).as_object().unwrap().clone();
    assert!(
        a.call_tool(CallToolRequestParams::new("browser_picked").with_arguments(foreign))
            .await
            .is_err()
    );
    assert!(
        a.call_tool(CallToolRequestParams::new("list"))
            .await
            .is_err()
    );
    let waiting = tokio::spawn(async move { width(&a).await });
    tokio::time::timeout(Duration::from_secs(10), backend.entered.notified())
        .await
        .unwrap();
    let next = tokio::spawn(async move { width(&b).await });
    wait_for(
        "second browser session queued",
        Duration::from_secs(10),
        || {
            gateway.status().iter().any(|s| {
                s.name.as_str() == "browser"
                    && s.policy == Policy::Serial
                    && s.in_flight == 1
                    && s.queue.iter().any(|q| q.client == "second")
            })
        },
    )
    .await;
    let stalled = tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(stalled.contains("browser call timed out"), "{stalled}");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), next)
            .await
            .unwrap()
            .unwrap(),
        Ok(768)
    );
    assert_eq!(width(&open(&first, "browser").await?).await, Ok(375));
    gateway.detach(first.grant());
    gateway.detach(second.grant());
    gateway.shutdown(Duration::from_secs(5)).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_grant_cannot_be_recovered_from_a_namesake_or_background_client()
-> Result<(), String> {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path(), vec![]).await;
    gateway
        .install_artifacts(Arc::new(TestPreview {
            block_first: AtomicBool::new(false),
            entered: Default::default(),
        }))
        .unwrap();
    let initial = gateway.client_config(ALL_PROFILE, "first").unwrap();
    let local = open(&initial, "browser").await?;
    assert_eq!(width(&local).await, Ok(375));
    let background = gateway.client_config(ALL_PROFILE, "background").unwrap();
    let bg = open(&background, "browser").await?;
    assert!(bg.list_all_tools().await.unwrap().is_empty());
    assert!(width(&bg).await.is_err());
    let mut external = ServerSpec::new(
        name("browser"),
        Transport::Stdio {
            command: dir.path().join("disabled.exe").display().to_string(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            secret_env: Vec::new(),
        },
    );
    external.enabled = false;
    let config = McpConfig {
        servers: vec![external],
        profiles: vec![Profile {
            name: "restricted".into(),
            servers: vec![],
        }],
    };
    gateway.reload(config).await.unwrap();
    let same_name = gateway.client_config(ALL_PROFILE, "second").unwrap();
    assert_eq!(same_name.local_browser_name(), None);
    assert!(same_name.local_artifact_name().is_some());
    let hidden = gateway.client_config("restricted", "hidden").unwrap();
    assert!(hidden.servers().is_empty());
    assert!(local.list_all_tools().await.is_err());
    gateway.reload(McpConfig::default()).await.unwrap();
    let path = "/_/browser/mcp";
    let header = format!("Bearer {}", same_name.expose_token());
    assert_eq!(
        raw_status(&gateway, path, &[("Authorization", &header)]).await,
        404
    );
    assert_eq!(
        raw_status(
            &gateway,
            path,
            &[("Authorization", &format!("Bearer {TOKEN}"))]
        )
        .await,
        404
    );
    assert_eq!(
        width(
            &open(
                &gateway.client_config(ALL_PROFILE, "second").unwrap(),
                "browser"
            )
            .await?
        )
        .await,
        Ok(768)
    );
    gateway.shutdown(Duration::from_secs(5)).await;
    Ok(())
}

#[tokio::test]
async fn catalog_preserves_separate_preview_snapshot_and_paired_tab_permissions()
-> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let gateway = start_gateway(dir.path(), vec![]).await;
    gateway
        .install_artifacts(Arc::new(TestPreview {
            block_first: AtomicBool::new(false),
            entered: Default::default(),
        }))
        .map_err(|e| e.to_string())?;

    for (session, geometry, snapshot, native) in [
        ("combined", true, true, true),
        ("snapshot", true, true, false),
        ("paired", false, false, true),
        ("first", true, false, false),
        ("background", false, false, false),
    ] {
        let config = gateway
            .client_config(ALL_PROFILE, session)
            .map_err(|e| e.to_string())?;
        let client = open(&config, "browser").await?;
        let tools = client.list_all_tools().await.map_err(|e| e.to_string())?;
        for (name, available) in [
            ("browser_viewport", geometry),
            ("browser_snapshot", snapshot),
            ("browser_tabs", native),
            ("browser_open", native),
        ] {
            assert_eq!(
                tools.iter().filter(|tool| tool.name == name).count(),
                usize::from(available),
                "{session} tool {name}"
            );
        }
        gateway.detach(config.grant());
    }
    gateway.shutdown(Duration::from_secs(5)).await;
    Ok(())
}
