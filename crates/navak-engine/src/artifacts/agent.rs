//! Agent access is scoped to the session carried by the authenticated gateway grant.

use navak_artifacts::ArtifactKind;
use navak_core::model::SessionId;
use navak_mcp::{
    ArtifactBackend, ArtifactFuture, ArtifactRequest, ArtifactSession, DeliveredPickReader,
};
use navak_store::Store;
use serde_json::json;

use super::*;

/// Only the session-authenticated gateway backend needs access to delivery receipts.
struct SessionTools {
    rules: crate::tool_rules::ToolRules,
    library: Artifacts,
    sessions: Store,
    preview: Option<crate::preview_config::browser::BrowserViews>,
    servers: Option<crate::preview_config::runtime::AgentServers>,
    native: Option<crate::browser_stop::BrowserStop>,
}

impl Artifacts {
    pub(crate) fn session_tools(
        &self,
        sessions: Store,
        preview: Option<crate::preview_config::browser::BrowserViews>,
        servers: Option<crate::preview_config::runtime::AgentServers>,
        native: Option<crate::browser_stop::BrowserStop>,
        rules: crate::tool_rules::ToolRules,
    ) -> Arc<dyn ArtifactBackend> {
        Arc::new(SessionTools {
            rules,
            library: self.clone(),
            sessions,
            preview,
            servers,
            native,
        })
    }
}

impl ArtifactBackend for SessionTools {
    fn native_browser(&self) -> Option<&dyn navak_mcp::NativeBrowser> {
        self.native
            .as_ref()
            .map(|native| native as &dyn navak_mcp::NativeBrowser)
    }

    fn call(&self, session: ArtifactSession, request: ArtifactRequest) -> ArtifactFuture<'_> {
        self.library.call(session, request)
    }

    fn local_preview(&self) -> Option<&dyn navak_mcp::LocalPreview> {
        self.preview
            .as_ref()
            .map(|_| self as &dyn navak_mcp::LocalPreview)
    }

    fn delivered_picks(&self) -> Option<&dyn DeliveredPickReader> {
        Some(self)
    }
}

impl navak_mcp::LocalPreview for SessionTools {
    fn snapshot_supported(&self, session: Option<&str>) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|views| views.snapshot_supported(session))
            && self.library.masking.live().is_some()
            && self.rules.checked_policy().is_some()
    }
    fn snapshot(
        &self,
        grant: ArtifactSession,
        options: navak_mcp::SnapshotArgs,
        result: navak_mcp::PendingSnapshot,
    ) -> ArtifactFuture<'_> {
        Box::pin(async move {
            let views = self.preview.as_ref().ok_or("local preview unavailable")?;
            views
                .snapshot_tool(
                    grant,
                    options,
                    self.sessions.clone(),
                    self.library
                        .masking
                        .live()
                        .ok_or("local preview unavailable")?,
                    result,
                    self.rules.clone(),
                )
                .await
                .map_err(|_| "local preview unavailable")
        })
    }
    fn interactive(
        &self,
        grant: ArtifactSession,
    ) -> std::pin::Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async move {
            if self
                .preview
                .as_ref()
                .is_none_or(|views| !views.geometry_installed())
            {
                return false;
            }
            let Some(id) = grant.current().map(|id| SessionId(id.to_owned())) else {
                return false;
            };
            let eligible = self
                .sessions
                .call(move |db| {
                    db.session(&id)
                        .map(|row| row.class == navak_core::model::SessionClass::Interactive)
                })
                .await
                .unwrap_or(false);
            eligible && grant.current().is_some()
        })
    }

    fn has_devserver(&self) -> bool {
        self.servers.is_some()
    }

    fn devserver(
        &self,
        grant: ArtifactSession,
        request: navak_core::preview::DevserverRequest,
    ) -> ArtifactFuture<'_> {
        Box::pin(async move {
            self.servers
                .as_ref()
                .ok_or("devserver unavailable")?
                .call(self.sessions.clone(), grant, request)
                .await
        })
    }

    fn preview(&self, grant: ArtifactSession, tool: navak_mcp::PreviewTool) -> ArtifactFuture<'_> {
        Box::pin(async move {
            let views = self.preview.as_ref().ok_or("local preview unavailable")?;
            views
                .agent_tool(grant, tool, self.sessions.clone())
                .await
                .map_err(|_| "local preview unavailable")
        })
    }
}

impl DeliveredPickReader for SessionTools {
    fn browser_picked(&self, session: ArtifactSession) -> ArtifactFuture<'_> {
        Box::pin(async move {
            let pick = self
                .sessions
                .call(move |db| {
                    let Some(owner) = session.current() else {
                        return Ok(None);
                    };
                    db.latest_delivered_pick_with_revision(&SessionId(owner.to_owned()))
                })
                .await
                .map_err(|_| "delivered selection unavailable")?;
            project_pick(&self.library.masking, pick)
        })
    }
}

fn project_pick(
    masking: &Masking,
    pick: Option<(navak_core::preview::PreviewPickedElement, Option<String>)>,
) -> Result<serde_json::Value, &'static str> {
    masking.known().with_current(|known| {
        let pick = pick.map(|(mut pick, revision)| {
            if pick.has_named_selector() {
                let current = masking.pick_revision(masking.known().generation());
                pick.mask_selector(|name| {
                    revision.as_deref() == Some(&current) && !known.matches(name)
                });
            }
            pick
        });
        serde_json::to_value(pick).map_err(|_| "delivered selection unavailable")
    })
}

impl ArtifactBackend for Artifacts {
    fn call(&self, session: ArtifactSession, request: ArtifactRequest) -> ArtifactFuture<'_> {
        Box::pin(async move {
            self.with_store(move |store, masking| {
                // Revoked or narrowed while waiting for a previous operation.
                let owner = session
                    .current()
                    .ok_or_else(|| RpcError::bad_request("session unavailable"))?;
                let owned = |id: &str| {
                    let item = store.get(id).map_err(store_error)?;
                    if item.session_id.as_deref() == Some(owner) {
                        Ok(())
                    } else {
                        Err(RpcError::not_found("artifact not found"))
                    }
                };
                let reply = match request {
                    ArtifactRequest::Create {
                        title,
                        kind,
                        content,
                    } => {
                        let kind = ArtifactKind::parse(&kind)
                            .map_err(|_| RpcError::bad_request("unsupported artifact kind"))?;
                        let item = store
                            .create_guarded(&title, kind, &content, Some(owner), || {
                                session.write_permit()
                            })
                            .map_err(write_error)?;
                        return Ok(json!({"id":item.id,"version":1}));
                    }
                    ArtifactRequest::Update { id, content } => {
                        owned(&id)?;
                        let version = store
                            .update_guarded(&id, &content, || session.write_permit())
                            .map_err(write_error)?;
                        return Ok(json!({"id":id,"version":version.n}));
                    }
                    ArtifactRequest::List { offset } => execute(
                        store,
                        masking,
                        ArtifactLibraryRequest::List {
                            session_id: Some(SessionId(owner.into())),
                            trash: false,
                            offset,
                        },
                    )?,
                    ArtifactRequest::Get { id, version } => {
                        owned(&id)?;
                        execute(store, masking, ArtifactLibraryRequest::Read { id, version })?
                    }
                };
                let Prepared::Reply(reply) = reply else {
                    return Err(RpcError::internal("unexpected artifact operation"));
                };
                serde_json::to_value(reply)
                    .map_err(|_| RpcError::internal("could not encode artifact data"))
            })
            .await
            .map_err(|err| match err.code {
                ErrorCode::BadRequest => "invalid artifact arguments or inactive session",
                ErrorCode::NotFound => "artifact or version not found",
                ErrorCode::LimitReached | ErrorCode::TooLarge => "artifact limit reached",
                _ => "artifact library unavailable",
            })
        })
    }
}

fn write_error(error: ArtifactError) -> RpcError {
    match error {
        ArtifactError::AccessDenied => RpcError::bad_request("session unavailable"),
        ArtifactError::InvalidTitle => RpcError::bad_request("invalid artifact title"),
        ArtifactError::TooManyVersions { .. } | ArtifactError::TooLarge { .. } => {
            RpcError::new(ErrorCode::LimitReached, "artifact limit reached")
        }
        other => store_error(other),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use navak_core::mcp::{ALL_PROFILE, McpConfig, Profile};
    use navak_mcp::{ClientMcpConfig, Gateway, GatewayOptions};
    use rmcp::model::CallToolRequestParams;
    use rmcp::service::RunningService;
    use rmcp::transport::StreamableHttpClientTransport;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
    use rmcp::{RoleClient, ServiceExt as _};
    use serde_json::Value;
    use std::time::Duration;

    #[test]
    fn stored_selector_names_require_the_original_live_mask_revision() {
        let masking = Masking::detached();
        let generation = masking.known().generation();
        let revision = masking.pick_revision(generation);
        let restart = Masking::detached();
        assert_eq!(restart.known().generation(), generation);
        let make = |selector: &str, stamp: Option<String>| {
            let pick = serde_json::from_value(json!({"tag":"main","selector":":root","details":{
                "selector":selector,"html":"<main></main>","html_truncated":false,"computed":null
            }}))
            .unwrap();
            Some((pick, stamp))
        };
        let selectors = [
            r"#fixture\3a name",
            r"[data-testid=fixture\3a name]",
            r":root > main.fixture\3a name",
        ];
        for selector in selectors {
            assert_eq!(
                project_pick(&masking, make(selector, Some(revision.clone()))).unwrap()["details"]
                    ["selector"],
                selector
            );
            assert_eq!(
                project_pick(&masking, make(selector, None)).unwrap()["details"]["selector"],
                ":root"
            );
            assert_eq!(
                project_pick(&restart, make(selector, Some(revision.clone()))).unwrap()["details"]
                    ["selector"],
                ":root"
            );
        }
        let temporary = masking.known().scope("fixture:name").unwrap();
        for selector in selectors {
            assert_eq!(
                project_pick(&masking, make(selector, Some(revision.clone()))).unwrap()["details"]
                    ["selector"],
                ":root"
            );
        }
        drop(temporary);
        for selector in selectors {
            assert_eq!(
                project_pick(&masking, make(selector, Some(revision.clone()))).unwrap()["details"]
                    ["selector"],
                ":root"
            );
        }
    }

    pub(crate) async fn connect(config: &ClientMcpConfig) -> RunningService<RoleClient, ()> {
        connect_named(config, "artifacts").await
    }
    pub(crate) async fn connect_named(
        config: &ClientMcpConfig,
        wanted: &str,
    ) -> RunningService<RoleClient, ()> {
        let (_, url) = config
            .servers()
            .iter()
            .find(|(name, _)| name == wanted)
            .expect("installed fixture endpoint");
        let mut http = StreamableHttpClientTransportConfig::with_uri(url.clone());
        http.auth_header = Some(config.expose_token().into());
        ().serve(StreamableHttpClientTransport::from_config(http))
            .await
            .unwrap()
    }

    pub(crate) async fn call(
        agent: &RunningService<RoleClient, ()>,
        name: &'static str,
        args: Value,
    ) -> (bool, String) {
        let Value::Object(args) = args else {
            panic!("tool arguments must be an object")
        };
        let reply = agent
            .call_tool(CallToolRequestParams::new(name).with_arguments(args))
            .await
            .unwrap();
        let json = serde_json::to_value(reply).unwrap();
        (
            json["isError"].as_bool().unwrap_or(false),
            json["content"][0]["text"].as_str().unwrap().to_owned(),
        )
    }

    async fn data(
        agent: &RunningService<RoleClient, ()>,
        name: &'static str,
        args: Value,
    ) -> Value {
        let (error, body) = call(agent, name, args).await;
        assert!(!error, "{body}");
        let mut value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["type"], "artifact_data");
        value["data"].take()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gateway_browser_picked_reads_only_the_granted_sessions_delivered_element() {
        use navak_core::model::{AgentKind, DeliveryMode, NewSession, SessionClass};
        let tmp = tempfile::tempdir().unwrap();
        let mut db = navak_store::Db::open_in_memory().unwrap();
        let draft = NewSession {
            agent: AgentKind::Codex,
            cwd: "C:\\fixture".into(),
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
            provider: None,
        };
        let a = db.create_session(&draft).unwrap().id;
        let b = db.create_session(&draft).unwrap().id;
        let element = json!({"tag":"button","selector":":root > :nth-child(2)","inner":"<span>…"});
        let pick = serde_json::from_value(element.clone()).unwrap();
        let item = db
            .push_queue_item_once_with_picks(
                &a,
                "owner selection",
                &[],
                &[pick],
                DeliveryMode::AfterTurn,
                None,
            )
            .unwrap()
            .item
            .id;
        db.claim_queue_item(item).unwrap().unwrap();
        let store = Store::spawn(db).unwrap();
        let gateway = Gateway::start(
            McpConfig::default(),
            GatewayOptions::new("fixture-operator", tmp.path().join("catalog")),
        )
        .await
        .unwrap();
        let library = Artifacts::new(tmp.path().into(), Masking::detached());
        gateway
            .install_artifacts(library.session_tools(
                store.clone(),
                None,
                None,
                None,
                crate::tool_rules::ToolRules::in_memory(),
            ))
            .unwrap();
        let grant = gateway.client_config(ALL_PROFILE, a.as_str()).unwrap();
        let agent = connect(&grant).await;
        let other = connect(&gateway.client_config(ALL_PROFILE, b.as_str()).unwrap()).await;
        let tool = agent
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .find(|tool| tool.name == "browser_picked")
            .unwrap();
        assert_eq!(
            Value::Object((*tool.input_schema).clone()),
            json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
        );
        for credential in ["fixture-operator", "fixture-unissued"] {
            let mut http =
                StreamableHttpClientTransportConfig::with_uri(grant.servers()[0].1.clone());
            http.auth_header = Some(credential.into());
            assert!(
                ().serve(StreamableHttpClientTransport::from_config(http))
                    .await
                    .is_err()
            );
        }
        assert_eq!(data(&agent, "browser_picked", json!({})).await, Value::Null);
        store
            .call(move |db| db.mark_queue_item_delivered(item, 99))
            .await
            .unwrap();
        assert_eq!(data(&agent, "browser_picked", json!({})).await, element);
        assert_eq!(data(&other, "browser_picked", json!({})).await, Value::Null);
        let legacy_session = a.clone();
        let native = json!({"state":"picked","tab":2,"ticket":3,"element":element});
        store
            .call(move |db| {
                use navak_ipc::PreviewPickReply;
                let native: PreviewPickReply = serde_json::from_value(native).unwrap();
                let PreviewPickReply::Picked { element, .. } = native.for_peer(61) else {
                    panic!("expected the old desktop selection");
                };
                let op = Some(("legacy-selection", navak_store::RepeatWindow::default()));
                let deliver = |db: &mut navak_store::Db| {
                    db.push_queue_item_once_with_picks(
                        &legacy_session,
                        "legacy selection",
                        &[],
                        std::slice::from_ref(&element),
                        DeliveryMode::AfterTurn,
                        op,
                    )
                };
                let item = deliver(db)?.item.id;
                assert!(db.claim_queue_item(item)?.is_some());
                db.mark_queue_item_delivered(item, 100)?;
                assert!(deliver(db)?.already_accepted);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            data(&agent, "browser_picked", json!({})).await,
            json!({"tag":"button","selector":":root > :nth-child(2)"})
        );
        for extra in [
            json!({"session_id":a.as_str()}),
            json!({"selector":":root"}),
            json!({"tab":1}),
        ] {
            let Value::Object(args) = extra else {
                unreachable!()
            };
            assert!(
                other
                    .call_tool(CallToolRequestParams::new("browser_picked").with_arguments(args))
                    .await
                    .is_err()
            );
        }
        gateway.detach(grant.grant());
        assert!(
            agent
                .call_tool(CallToolRequestParams::new("browser_picked"))
                .await
                .is_err()
        );
        drop((agent, other));
        gateway.shutdown(Duration::from_secs(5)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gateway_artifacts_are_versioned_masked_and_scoped_to_the_issued_session() {
        let tmp = tempfile::tempdir().unwrap();
        let masking = Masking::detached();
        let secret = "private-fixture-value";
        masking.learn(secret);
        let library = Artifacts::new(tmp.path().into(), masking);
        let config = McpConfig {
            servers: vec![],
            profiles: vec![Profile {
                name: "empty".into(),
                servers: vec![],
            }],
        };
        let gateway = Gateway::start(
            config,
            GatewayOptions::new("test-operator-credential", tmp.path().join("catalog")),
        )
        .await
        .unwrap();
        gateway
            .install_artifacts(Arc::new(library.clone()))
            .unwrap();
        assert!(
            gateway
                .client_config("empty", "limited")
                .unwrap()
                .servers()
                .is_empty()
        );
        let grant = gateway.client_config(ALL_PROFILE, "first").unwrap();
        let agent = connect(&grant).await;
        let names: Vec<_> = agent
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect();
        assert_eq!(names, ["create", "update", "list", "get"]);
        let first = data(
            &agent,
            "create",
            json!({"title":format!("Notes {secret}"),"kind":"markdown","content":"first"}),
        )
        .await;
        let id = first["id"].as_str().unwrap();
        assert_eq!(first["version"], 1);
        let second = data(
            &agent,
            "update",
            json!({"id":id,"content":format!("Привет {secret}")}),
        )
        .await;
        assert_eq!(second["version"], 2);
        let list = data(&agent, "list", json!({})).await;
        assert_eq!(list["items"][0]["id"], id);
        assert_eq!(list["items"][0]["latest"], 2);
        assert!(!list.to_string().contains(secret));
        let preview = data(&agent, "get", json!({"id":id,"version":2})).await;
        assert!(preview["text"].as_str().unwrap().starts_with("Привет "));
        assert!(!preview["text"].as_str().unwrap().contains(secret));
        assert_eq!(preview["version"], 2);
        let other = connect(&gateway.client_config(ALL_PROFILE, "second").unwrap()).await;
        assert_eq!(data(&other, "list", json!({})).await["items"], json!([]));
        assert!(call(&other, "get", json!({"id":id})).await.0);
        assert!(
            call(&other, "update", json!({"id":id,"content":"other"}))
                .await
                .0
        );
        let owner = library
            .apply(ArtifactLibraryRequest::List {
                session_id: Some(SessionId("first".into())),
                trash: false,
                offset: 0,
            })
            .await
            .unwrap();
        assert!(
            matches!(owner, ArtifactLibraryReply::Page{items,..} if items.len()==1 && items[0].latest==2)
        );
        gateway.set_client_profile("first", "empty").await.unwrap();
        assert!(
            agent
                .call_tool(CallToolRequestParams::new("list"))
                .await
                .is_err()
        );
        gateway.detach(grant.grant());
        drop((other, agent));
        gateway.shutdown(Duration::from_secs(5)).await;
    }
}
