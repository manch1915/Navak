use super::*;
use navak_core::mcp::{ALL_PROFILE, McpConfig};
use navak_mcp::{ArtifactBackend, ArtifactRequest, ClientMcpConfig, Gateway, GatewayOptions};
use rmcp::{
    RoleClient, ServiceExt as _,
    model::CallToolRequestParams,
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use std::sync::Arc;
use tokio::sync::mpsc;

struct Capture {
    controller: BrowserStop,
    issued: mpsc::UnboundedSender<ArtifactSession>,
}
impl ArtifactBackend for Capture {
    fn native_browser(&self) -> Option<&dyn NativeBrowser> {
        Some(self)
    }
    fn call(&self, _: ArtifactSession, _: ArtifactRequest) -> ArtifactFuture<'_> {
        Box::pin(async { Err("not used") })
    }
}
impl NativeBrowser for Capture {
    fn eligible(
        &self,
        caller: ArtifactSession,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
        self.controller.eligible(caller)
    }
    fn call(&self, caller: ArtifactSession, action: NativeBrowserRequest) -> ArtifactFuture<'_> {
        Box::pin(async move {
            let result = self.controller.call(caller.clone(), action).await?;
            self.issued.send(caller).map_err(|_| "receiver closed")?;
            Ok(result)
        })
    }
}

async fn client(config: &ClientMcpConfig, name: &str) -> RunningService<RoleClient, ()> {
    let url = &config.servers().iter().find(|(n, _)| n == name).unwrap().1;
    let mut options = StreamableHttpClientTransportConfig::with_uri(url.clone());
    options.auth_header = Some(config.expose_token().to_owned());
    ().serve(StreamableHttpClientTransport::from_config(options))
        .await
        .unwrap()
}

async fn call(client: &RunningService<RoleClient, ()>, name: &'static str, args: Value) -> bool {
    let request =
        CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    client
        .call_tool(request)
        .await
        .is_ok_and(|r| !r.is_error.unwrap_or(false))
}

#[tokio::test]
async fn native_tabs_use_the_original_browser_credential_and_correlate_each_open() {
    let temp = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new("fixture-operator", temp.path().join("catalog"));
    options.outbound.enabled = false;
    let gate = Gateway::start(McpConfig::default(), options).await.unwrap();
    let (issued, mut callers) = mpsc::unbounded_channel();

    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let sessions = store
        .call(|db| {
            use navak_core::model::{AgentKind, NewSession, SessionState};
            let mut ids = Vec::new();
            for class in [
                SessionClass::Interactive,
                SessionClass::Interactive,
                SessionClass::Background,
            ] {
                let id = db
                    .create_session(&NewSession {
                        agent: AgentKind::Codex,
                        provider: None,
                        cwd: "C:/fixture".to_owned(),
                        title: None,
                        class,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        mcp_profile: None,
                    })?
                    .id;
                db.set_session_state(&id, SessionState::Active, None)?;
                ids.push(id);
            }
            Ok(ids)
        })
        .await
        .unwrap();
    let browser = BrowserStop::with_store(store.clone());
    gate.install_artifacts(Arc::new(Capture {
        controller: browser.clone(),
        issued,
    }))
    .unwrap();
    let ca = gate
        .client_config(ALL_PROFILE, sessions[0].as_str())
        .unwrap();
    let cb = gate
        .client_config(ALL_PROFILE, sessions[1].as_str())
        .unwrap();
    let a = client(&ca, "browser").await;
    let b = client(&cb, "browser").await;
    let artifacts = client(&ca, "artifacts").await;
    let catalog = a.list_all_tools().await.unwrap();
    assert_eq!(
        catalog.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(),
        ["browser_tabs", "browser_open"]
    );
    assert!(!call(&artifacts, "browser_tabs", json!({})).await);
    assert!(!call(&a, "browser_tabs", json!({"session":"session-b"})).await);
    let grant = token();
    let port = token();
    assert!(
        !call(
            &a,
            "browser_open",
            json!({"port":port,"grant":grant,"url":"about:blank"})
        )
        .await
    );
    assert!(!call(&a, "browser_open", json!({"port":"wrong","grant":grant})).await);
    assert!(!call(&a, "browser_open", json!({"port":port,"grant":grant})).await);
    assert!(call(&a, "browser_tabs", json!({})).await);
    let ga = callers.recv().await.unwrap();
    assert!(call(&b, "browser_tabs", json!({})).await);
    let gb = callers.recv().await.unwrap();
    assert!(!ga.same_epoch(&gb));
    assert!(browser.eligible(ga.clone()).await);
    assert_eq!(
        browser
            .call(ga.clone(), NativeBrowserRequest::List {})
            .await
            .unwrap(),
        json!({"ports":[],"tabs":[]})
    );
    assert!(
        browser
            .call(
                ga.clone(),
                NativeBrowserRequest::Open {
                    port: port.clone(),
                    grant: grant.clone()
                }
            )
            .await
            .is_err()
    );
    let cc = gate
        .client_config(ALL_PROFILE, sessions[2].as_str())
        .unwrap();
    let bg = client(&cc, "browser").await;
    assert!(bg.list_all_tools().await.unwrap().is_empty());
    assert!(!call(&bg, "browser_tabs", json!({})).await);
    assert!(callers.try_recv().is_err());
    let mut table = PortTabs::default();
    table.negotiate(Some(&grant));
    let ia = token();
    let ib = token();
    let (txa, mut wa) = oneshot::channel();
    let (txb, mut wb) = oneshot::channel();
    table.begin(ga.clone(), ia.clone(), txa).unwrap();
    table.begin(gb.clone(), ib.clone(), txb).unwrap();
    let ac = table.next().unwrap();
    let bc = table.next().unwrap();
    assert!(table.next().is_none());
    assert_ne!(ac.group, bc.group);
    assert_eq!(ac.delivery, ia);
    assert_eq!(bc.delivery, ib);
    assert!(!table.accepts(&navak_ipc::BrowserTabReport {
        grant: token(),
        event: BrowserTabEvent::Opened {
            delivery: ia.clone(),
            tab: 61
        }
    }));
    assert!(!table.accepts(&navak_ipc::BrowserTabReport {
        grant: grant.clone(),
        event: BrowserTabEvent::Opened {
            delivery: ia.clone(),
            tab: 0
        }
    }));
    assert!(table.accepts(&navak_ipc::BrowserTabReport {
        grant: grant.clone(),
        event: BrowserTabEvent::Opened {
            delivery: ia.clone(),
            tab: 61
        }
    }));
    table.apply(BrowserTabEvent::Opened {
        delivery: token(),
        tab: 61,
    });
    assert!(wa.try_recv().is_err() && wb.try_recv().is_err());
    table.apply(BrowserTabEvent::Opened {
        delivery: ib.clone(),
        tab: 62,
    });
    assert_eq!(wb.try_recv().unwrap(), Ok(()));
    assert!(wa.try_recv().is_err());
    assert_eq!(table.owns_ready(&ga, &ib), None);
    assert_eq!(table.owns_ready(&gb, &ib), Some(62));
    table.accepted(&ib);
    table.apply(BrowserTabEvent::Opened {
        delivery: ia.clone(),
        tab: 61,
    });
    assert_eq!(wa.try_recv().unwrap(), Ok(()));
    assert_eq!(table.tab_list(&ac.group), [61]);
    assert_eq!(table.tab_list(&bc.group), [62]);
    table.apply(BrowserTabEvent::Moved {
        tab: 61,
        from: Some(bc.group.clone()),
        to: None,
    });
    assert_eq!(table.owns_ready(&ga, &ia), Some(61));
    table.apply(BrowserTabEvent::Moved {
        tab: 61,
        from: Some(ac.group.clone()),
        to: Some(bc.group.clone()),
    });
    table.cancel(&ia);
    assert!(table.next().is_none());
    assert!(table.tab_list(&ac.group).is_empty());
    assert_eq!(table.tab_list(&bc.group), [61, 62]);
    table.apply(BrowserTabEvent::Moved {
        tab: 61,
        from: Some(bc.group.clone()),
        to: None,
    });
    assert_eq!(table.tab_list(&bc.group), [62]);
    // An issued open whose caller disappears releases exactly that late tab.
    let abandoned = token();
    let (tx, rx) = oneshot::channel();
    table.begin(ga.clone(), abandoned.clone(), tx).unwrap();
    assert_eq!(table.next().unwrap().delivery, abandoned);
    drop(rx);
    table.cancel(&abandoned);
    table.apply(BrowserTabEvent::Opened {
        delivery: abandoned,
        tab: 63,
    });
    let cleanup = table.next().unwrap();
    assert_eq!(cleanup.group, ac.group);
    assert_eq!(cleanup.action, BrowserTabAction::ReleaseTab { tab: 63 });
    assert!(table.next().is_none());
    table.apply(BrowserTabEvent::Applied {
        delivery: cleanup.delivery,
    });
    assert_eq!(table.tab_list(&bc.group), [62]);
    let sleeping = sessions[0].clone();
    store
        .call(move |db| {
            db.set_session_state(&sleeping, navak_core::model::SessionState::Asleep, None)
        })
        .await
        .unwrap();
    assert!(ga.current().is_some());
    assert!(!browser.eligible(ga.clone()).await);
    assert!(
        browser
            .call(ga.clone(), NativeBrowserRequest::List {})
            .await
            .is_err()
    );
    assert!(!call(&a, "browser_tabs", json!({})).await);
    assert!(callers.try_recv().is_err());
    gate.detach(ca.grant());
    assert!(ga.current().is_none());
    assert!(gb.current().is_some());
    let waking = sessions[0].clone();
    store
        .call(move |db| {
            db.set_session_state(&waking, navak_core::model::SessionState::Active, None)
        })
        .await
        .unwrap();
    let next_a = gate
        .client_config(ALL_PROFILE, sessions[0].as_str())
        .unwrap();
    let new_client = client(&next_a, "browser").await;
    assert!(call(&new_client, "browser_tabs", json!({})).await);
    let next_epoch = callers.recv().await.unwrap();
    assert!(!ga.same_epoch(&next_epoch));
    assert!(table.group(&next_epoch).is_none());
    table.retire(&ac.group);
    assert_eq!(table.next().unwrap().action, BrowserTabAction::ReleaseGroup);
    table.negotiate(None);
    assert!(table.tab_list(&bc.group).is_empty());
    assert!(table.next().is_none());
    check_stop_while_open_is_pending(&browser, next_epoch, &new_client).await;
    gate.shutdown(std::time::Duration::from_secs(5)).await;
}

async fn check_stop_while_open_is_pending(
    browser: &BrowserStop,
    session: ArtifactSession,
    client: &RunningService<RoleClient, ()>,
) {
    let id = ConnectionId(901);
    browser
        .host_state(
            id,
            navak_ipc::BROWSER_TABS_MINOR,
            navak_ipc::HostStopState {
                family: Some(navak_ipc::NativeBrowserFamily::Chromium),
                stopped: false,
                receipt: None,
            },
            std::future::pending(),
        )
        .unwrap();
    let grant = token();
    let delivery = token();
    let (send, waiting) = oneshot::channel();
    {
        let mut state = browser.lock();
        let host = state.hosts.get_mut(&id).unwrap();
        host.tabs.negotiate(Some(&grant));
        host.tabs.begin(session, delivery.clone(), send).unwrap();
        assert_eq!(host.tabs.next().unwrap().delivery, delivery);
        state.latch_stop();
        let retired = &mut state.hosts.get_mut(&id).unwrap().tabs;
        assert!(!retired.accepts(&navak_ipc::BrowserTabReport {
            grant: grant.clone(),
            event: BrowserTabEvent::Opened { delivery, tab: 93 },
        }));
        assert!(retired.next().is_none());
    }
    assert_eq!(waiting.await.unwrap(), Err("stopped_by_user"));
    for (name, args) in [
        ("browser_tabs", json!({})),
        ("browser_open", json!({"port":token(),"grant":grant})),
    ] {
        let request =
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
        let reply = client.call_tool(request).await.unwrap();
        assert_eq!(reply.is_error, Some(true));
        assert_eq!(reply.content.len(), 1);
        assert_eq!(reply.content[0].as_text().unwrap().text, "stopped_by_user");
    }
}

#[test]
fn version_81_keeps_stop_and_pairing_while_82_accepts_ownership_reports() {
    let grant = token();
    let report = navak_ipc::BrowserTabReport {
        grant: grant.clone(),
        event: BrowserTabEvent::Closed { tab: 41 },
    };
    let request = BrowserHostSync {
        stop: navak_ipc::HostStopState {
            stopped: true,
            receipt: Some("receipt".into()),
            family: Some(navak_ipc::NativeBrowserFamily::Chromium),
        },
        confirm: Some(navak_ipc::BrowserPairTicket {
            id: grant,
            code: "12345678".into(),
        }),
        tabs_capable: true,
        recovery: None,
        tab_event: Some(report.clone()),
    };
    let mut old = request.clone();
    assert!(take_tab_report(&mut old, 81).is_none());
    assert!(!old.tabs_capable);
    assert_eq!(old.stop, request.stop);
    assert_eq!(old.confirm, request.confirm);
    let mut current = request;
    assert_eq!(take_tab_report(&mut current, 82), Some(report));
    assert!(current.tabs_capable);
}
