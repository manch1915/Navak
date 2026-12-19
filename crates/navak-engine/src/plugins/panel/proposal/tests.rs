use super::*;

const ID: &str = "art-0123456789abcdef";
const OP: &str = "85db17d2-f20c-474d-ad08-cc89301e62ac";
fn request(payload: serde_json::Value) -> Proposal {
    Proposal {
        kind: "artifact_publish".into(),
        summary: "untrusted label".into(),
        payload_json: payload.to_string(),
    }
}

#[test]
fn only_a_typed_local_artifact_reference_can_be_proposed() {
    let args = serde_json::json!({"artifact_id":ID,"version":2,"operation":OP});
    let valid = request(args.clone());
    let parsed = publication(&valid).ok().unwrap();
    assert_eq!(
        (
            parsed.artifact_id.as_str(),
            parsed.version,
            parsed.operation.as_str()
        ),
        (ID, 2, OP)
    );
    for (field, value) in [
        ("url", serde_json::json!("https://different.test/")),
        ("shell", serde_json::json!("text")),
        ("session", serde_json::json!("other")),
        ("source", serde_json::json!("owner")),
        ("version", serde_json::json!(0)),
        ("version", serde_json::json!(-1)),
        ("version", serde_json::json!("2")),
        ("artifact_id", serde_json::json!("../other")),
        ("operation", serde_json::json!(OP.to_uppercase())),
    ] {
        let mut body = args.clone();
        body[field] = value;
        assert!(matches!(
            publication(&request(body)),
            Err(ProposalAnswer::Denied)
        ));
    }
    let mut duplicate = request(args.clone());
    duplicate.payload_json =
        format!(r#"{{"artifact_id":"{ID}","artifact_id":"{ID}","version":2,"operation":"{OP}"}}"#);
    assert!(matches!(
        publication(&duplicate),
        Err(ProposalAnswer::Denied)
    ));
    for route in ["git_push", "message", "mcp", "preview_launch"] {
        let mut req = request(args.clone());
        req.kind = route.into();
        assert!(matches!(publication(&req), Err(ProposalAnswer::Denied)));
    }
    let mut huge = request(args);
    huge.payload_json = " ".repeat(65537);
    assert!(matches!(publication(&huge), Err(ProposalAnswer::Limit)));
}

mod approval;
mod installed;

struct Registered(
    Plugins,
    tokio::sync::mpsc::UnboundedSender<navak_ipc::ConnectionContext>,
);
async fn install(
    service: &Plugins,
    dir: &Path,
    signer: &navak_update::testing::TestKey,
    id: &str,
    allowed: bool,
    wasm: &[u8],
) -> PluginInfo {
    use crate::plugins::tests::{package, target};
    let file = dir.join(format!("{id}.navakplugin"));
    let manifest = format!(
        "format=1\nid='{id}'\nname='Proposal fixture'\nversion='1.0.0'\napi='0.1.0'\npublisher='tester'\n[[commands]]\nid='check'\ntitle='Check'\n[[panels]]\nid='count'\ntitle='Count'\n[permissions]\noutbox_propose={allowed}\n[limits]\ncall_timeout_ms=2000\n"
    );
    std::fs::write(&file, package(signer, manifest.as_bytes(), wasm)).unwrap();
    let path = file.to_str().unwrap().to_owned();
    let seen = target(service, PluginRequest::Inspect { path: path.clone() }).await;
    let saved = target(
        service,
        PluginRequest::Install {
            path,
            review: seen.review,
        },
    )
    .await;
    target(
        service,
        PluginRequest::SetEnabled {
            id: id.into(),
            review: saved.review,
            enabled: true,
        },
    )
    .await
}
impl navak_ipc::Handler for Registered {
    async fn handle(
        &self,
        call: navak_ipc::Call,
        owner: navak_ipc::ConnectionContext,
    ) -> Result<navak_ipc::Reply, RpcError> {
        let navak_ipc::Call::Plugins(request) = call else {
            return Err(unavailable());
        };
        owner.if_registered_owner(|| ()).ok_or_else(unavailable)?;
        self.1.send(owner.clone()).map_err(|_| unavailable())?;
        self.0
            .apply_connected(request, owner)
            .await
            .map(|r| navak_ipc::Reply::Plugins(Box::new(r)))
    }
}

struct SyntheticKey(String);
impl Drop for SyntheticKey {
    fn drop(&mut self) {
        if let Ok(keys) = navak_win::credential::list(&self.0) {
            for key in keys {
                let _ = navak_win::credential::delete(&key);
            }
        }
    }
}

#[tokio::test]
async fn a_registered_command_proposes_the_reviewed_destination_without_sending() {
    exercise(None, false).await;
}

#[tokio::test]
#[ignore = "requires matching installed host and NAVAK_PLUGIN_PROPOSAL_WASM built from outbox_propose.wat"]
async fn the_installed_wit_command_holds_one_reviewed_publication() {
    let f = std::env::var_os("NAVAK_PLUGIN_PROPOSAL_WASM").expect("missing WIT proposal fixture");
    exercise(Some(std::fs::read(f).unwrap()), false).await;
}

#[tokio::test]
#[ignore = "requires the matching installed WIT host and NAVAK_PLUGIN_PROPOSAL_WASM"]
async fn owner_approval_sends_only_the_plugin_reviewed_version_once() {
    let f = std::env::var_os("NAVAK_PLUGIN_PROPOSAL_WASM").expect("missing proposal WIT fixture");
    exercise(Some(std::fs::read(f).unwrap()), true).await;
}

async fn exercise(wasm: Option<Vec<u8>>, approve: bool) {
    use crate::artifacts::{Artifacts, publication::Publications};
    use crate::outbox::Outbox;
    use crate::plugins::panel::session_send::{Target, WriteCall};
    use crate::plugins::tests::target;
    use navak_core::model::{AgentKind, NewSession, SessionClass};
    use navak_core::outbox::OutboxState;
    use navak_ipc::{Client, ClientConfig, EventBus, SecretValue, Server, ServerConfig};
    use std::time::Instant;
    let dir = tempfile::tempdir().unwrap();
    let key = SyntheticKey(format!(
        "NavakTest/PluginProposal/{}/",
        uuid::Uuid::new_v4()
    ));
    let store = Store::open(dir.path().join("engine.sqlite")).unwrap();
    // The real owner gate omits TEMP and .tmp folders from session projects.
    let project = tempfile::Builder::new()
        .prefix("proposal-project-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    std::fs::create_dir(project.path().join(".git")).unwrap();
    let cwd = project.path().to_str().unwrap().to_owned();
    let session = store
        .call(move |db| {
            Ok(db
                .create_session(&NewSession {
                    agent: AgentKind::Codex,
                    cwd,
                    title: None,
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                    provider: None,
                })?
                .id)
        })
        .await
        .unwrap();
    let masking = crate::secrets::Masking::detached();
    let outbox = Outbox::new(store.clone(), Arc::new(|_| {}), masking.clone());
    let artifacts = Artifacts::new(dir.path().to_owned(), masking.clone());
    let publications = Publications::new(artifacts, store.clone(), outbox.clone(), Some(&key.0));
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}/dav", listener.local_addr().unwrap());
    publications
        .configure(
            base.clone(),
            None,
            Some(SecretValue::new("local-fixture-token")),
        )
        .await
        .unwrap();
    let library = navak_artifacts::ArtifactStore::open(
        dir.path().join("artifacts"),
        navak_artifacts::Limits::default(),
    )
    .unwrap();
    let artifact = library
        .create(
            "Synthetic report",
            navak_artifacts::ArtifactKind::Markdown,
            "A local body.",
            Some(session.as_str()),
        )
        .unwrap();
    drop(library);
    if approve {
        crate::outbox_exec::Sender::new(
            outbox.clone(),
            crate::outbox_exec::SendSettings {
                timeout: Duration::from_secs(5),
                env: Vec::new(),
                work_dir: dir.path().join("outbox"),
            },
        )
        .with_publications(publications.clone())
        .start()
        .await;
    }
    let service = Plugins::new(store.clone(), dir.path(), masking).with_publications(publications);
    let signer = navak_update::testing::TestKey::generate().unwrap();
    std::fs::write(
        dir.path().join("plugins.toml"),
        format!(
            "[[publishers]]\nid='tester'\npublic_key='{}'",
            signer.public_base64()
        ),
    )
    .unwrap();
    let installed = wasm.is_some();
    let component = wasm
        .map(|mut wasm| {
            let marker = b"art-1111111111111111";
            let mut matches = wasm
                .windows(marker.len())
                .enumerate()
                .filter_map(|(i, w)| (w == marker).then_some(i));
            let offset = matches
                .next()
                .expect("missing signed fixture artifact field");
            assert!(matches.next().is_none());
            assert_eq!(artifact.id.len(), marker.len());
            wasm[offset..offset + marker.len()].copy_from_slice(artifact.id.as_bytes());
            wasm
        })
        .unwrap_or_else(|| b"\0asm\x0d\0\x01\0".to_vec());
    let enabled = install(&service, dir.path(), &signer, "proposer", true, &component).await;
    let unprivileged = install(&service, dir.path(), &signer, "reader", false, &component).await;
    let pipe = format!(r"\\.\pipe\navak-plugin-proposal-{}", uuid::Uuid::new_v4());
    let mut config = ServerConfig::new("fixture");
    config.pipe_name.clone_from(&pipe);
    config.roles = Some(Arc::new(navak_ipc::roles::JobRoles::of_install()));
    let server = Server::bind(config, EventBus::new()).unwrap();
    let (ctx, mut contexts) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(
        server.serve(Arc::new(Registered(service.clone(), ctx)), async {
            let _ = stopped.await;
        }),
    );
    let mut config = ClientConfig::new("fixture", "1");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    client
        .plugins(PluginRequest::List { after: None })
        .await
        .unwrap();
    let owner = contexts.recv().await.unwrap();
    if installed {
        installed::check(
            &client,
            &store,
            &session,
            &enabled,
            &unprivileged,
            &base,
            &artifact.id,
        )
        .await;
        assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        if approve {
            let library = navak_artifacts::ArtifactStore::open(
                dir.path().join("artifacts"),
                navak_artifacts::Limits::default(),
            )
            .unwrap();
            let newer = library
                .update(&artifact.id, "Revised after the card was held.")
                .unwrap();
            assert_eq!(newer.n, 2);
            drop(library);
            approval::publish(
                &client,
                &store,
                &outbox,
                &session,
                &enabled,
                listener,
                &artifact.id,
            )
            .await;
        }
        let _ = stop.send(());
        worker.await.unwrap().unwrap();
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut channel = SessionChannel {
        service: service.clone(),
        package: "proposer".into(),
        review: enabled.review.clone(),
        session: session.clone(),
        owner: owner.clone(),
        write_call: None,
        deadline,
        pin: Arc::new(service.panels.clone().try_acquire_owned().unwrap()),
    };
    let req = request(serde_json::json!({"artifact_id":artifact.id,"version":1,"operation":OP}));
    // The same import during activation, discovery or rendering has no command token.
    assert!(matches!(
        channel.propose(&req).await,
        ProposalAnswer::Denied
    ));
    channel.write_call = Some(
        WriteCall::start(
            Target::prepare(&service, session).await.unwrap(),
            std::process::id(),
            Duration::from_secs(30),
            deadline,
        )
        .unwrap(),
    );
    channel.package = "reader".into();
    channel.review = unprivileged.review;
    assert!(matches!(
        channel.propose(&req).await,
        ProposalAnswer::Denied
    ));
    channel.package = "proposer".into();
    channel.review.clone_from(&enabled.review);
    let ProposalAnswer::Held { id } = channel.propose(&req).await else {
        panic!("missing pending proposal")
    };
    assert!(matches!(channel.propose(&req).await,ProposalAnswer::Held{id:ref again} if *again==id));
    let observed = store
        .call(move |db| {
            Ok((
                db.outbox_entry(&id)?,
                db.artifact_publication(&id)?,
                db.outbox_log(&id)?.len(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(observed.0.state, OutboxState::Pending);
    assert_eq!(
        observed.0.recipient,
        format!("{base}/{}-v1.md", artifact.id)
    );
    assert!(
        observed.0.text.contains(&observed.0.recipient)
            && !observed.0.text.contains("untrusted label")
    );
    assert!(observed.1.is_none() && observed.2 == 1);
    drop(client);
    tokio::time::timeout(Duration::from_secs(3), owner.closed())
        .await
        .unwrap();
    assert!(matches!(
        channel.propose(&req).await,
        ProposalAnswer::Denied
    ));
    target(
        &service,
        PluginRequest::SetEnabled {
            id: "proposer".into(),
            review: enabled.review,
            enabled: false,
        },
    )
    .await;
    assert!(matches!(
        channel.propose(&req).await,
        ProposalAnswer::Denied
    ));
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    let _ = stop.send(());
    worker.await.unwrap().unwrap();
}
