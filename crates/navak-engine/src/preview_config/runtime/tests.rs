use super::*;
use crate::{outbox::Outbox, preview_config};
use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_ipc::{
    DecideOutbox, OutboxDecision, PreviewConfigReply, PreviewEntry, PreviewReviewRequest,
};

fn fixture_binary() -> std::io::Result<PathBuf> {
    std::env::current_exe()?
        .ancestors()
        .map(|dir| dir.join("examples").join("fake_dev_server.exe"))
        .find(|path| path.is_file())
        .ok_or_else(|| std::io::Error::other("build the workspace examples"))
}

async fn project_session(
    store: &Store,
    root: &Path,
) -> Result<SessionId, Box<dyn std::error::Error>> {
    let cwd = root.to_string_lossy().into_owned();
    let session = store
        .call(move |db| {
            db.create_session(&NewSession {
                agent: AgentKind::Codex,
                provider: None,
                cwd,
                title: None,
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            })
        })
        .await?;
    Ok(session.id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_requires_confirmed_cleanup_when_the_preview_root_has_exited()
-> Result<(), Box<dyn std::error::Error>> {
    use navak_win::pipe_peer::PeerProcess;
    use navak_win::process::{Terminated, snapshot, terminate_if_created};

    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project");
    std::fs::create_dir_all(root.join(".navak"))?;
    let fixture = temp.path().join("dev-server.exe");
    std::fs::copy(fixture_binary()?, &fixture)?;
    let binary = serde_json::to_string(&fixture)?;
    let port = navak_preview::port::free_port()?;
    let config = format!(
        "[[server]]\nname='web'\ncommand={binary}\nport={port}\nargs=['--child','--lifetime','120']\n"
    );
    std::fs::write(root.join(navak_preview::config::LAUNCH_TOML), config)?;
    let store = Store::spawn(navak_store::Db::open_in_memory()?)?;
    let stop = Request::Stop {
        session_id: project_session(&store, &root).await?,
    };
    let outbox = Outbox::with_publish(store.clone(), Arc::new(|_| {}));
    let servers = Servers::new(temp.path(), outbox.masking());
    assert_eq!(
        servers.apply(&store, stop.clone(), true).await?,
        Reply::Stopped
    );

    let supervisor = servers.supervisor.as_ref().unwrap();
    let file = navak_preview::config::load(&root)?.unwrap();
    let digest = Fingerprint::of(&file.servers[0], &root).unwrap();
    let run = supervisor
        .reserve_start(&root)?
        .start_desktop("fixture".into(), None, |_| {
            std::future::ready(Ok((file.clone(), "web".into(), digest)))
        })
        .await?;
    let lease = supervisor.lease_view(&root, "fixture").unwrap();
    assert_eq!(lease.if_current(|| true), Some(true));
    let root_pid = run.pid.unwrap();
    let held_root = PeerProcess::open(root_pid)?;
    let image = fixture.canonicalize()?;
    assert_eq!(held_root.image_path()?.canonicalize()?, image);
    let child = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(pid) = supervisor.logs(&root, 50, false).iter().find_map(|line| {
                line.text
                    .strip_prefix("child pid ")?
                    .trim()
                    .parse::<u32>()
                    .ok()
            }) {
                break PeerProcess::open(pid);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    assert_eq!(child.image_path()?.canonicalize()?, image);
    assert_eq!(
        terminate_if_created(root_pid, snapshot()?.created(root_pid).unwrap())?,
        Terminated::Ended
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(supervisor.status(&root).state, ServerState::Exited { .. }) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert!(
        lease
            .if_current(|| panic!("stopped preview released a result"))
            .is_none()
    );
    lease.cleanup_failed();
    drop(lease);
    assert!(child.is_running()?);
    assert_eq!(
        servers.apply(&store, stop, true).await.unwrap_err().code,
        navak_ipc::ErrorCode::Conflict
    );
    assert!(child.is_running()?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reviewed_project_starts_once_and_the_desktop_can_stop_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir_all(root.join(".navak")).unwrap();
    let marker = root.join("started.txt");
    let binary = fixture_binary().unwrap();
    let port = navak_preview::port::free_port().unwrap();
    let path = root.join(navak_preview::config::LAUNCH_TOML);
    let credential = "cli-only-\"synthetic-marker";
    let private_fragment = "synthetic-marker";
    let config = format!(
        "[[server]]\nname='web {credential}'\ncommand={}\nargs=['--marker',{},'--token','{credential}','--print','{credential}','--port','4200']\nport={port}\nauto_port=false\nenv={{PORT='4300'}}\n",
        serde_json::to_string(&binary).unwrap(),
        serde_json::to_string(&marker).unwrap(),
    );
    std::fs::write(&path, &config).unwrap();

    let store = Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap();
    let session = project_session(&store, &root).await.unwrap();
    let outbox = Outbox::with_publish(store.clone(), Arc::new(|_| {}));
    let servers = Servers::new(temp.path(), outbox.masking());
    let token = || {
        let PreviewConfigReply::Found { entries, .. } =
            preview_config::read_project(&root, &session, outbox.masking())
        else {
            panic!("missing project configuration");
        };
        assert!(
            !serde_json::to_string(&entries)
                .unwrap()
                .contains(private_fragment)
        );
        let PreviewEntry::Server {
            selection: Some(selection),
            ..
        } = entries.into_iter().next().unwrap()
        else {
            panic!("missing preview selection");
        };
        selection
    };
    let request = |selection| Request::Start {
        session_id: session.clone(),
        selection,
    };
    let selected = token();
    let start = request(selected.clone());
    let status = Request::Status {
        session_id: session.clone(),
    };
    assert_eq!(
        servers.apply(&store, start.clone(), true).await.unwrap(),
        Reply::NeedsReview
    );
    let held = preview_config::review::request(
        &store,
        &outbox,
        PreviewReviewRequest {
            session_id: session.clone(),
            selection: selected,
            operation_id: "review-1".into(),
        },
    )
    .await
    .unwrap();
    assert!(!marker.exists());
    let card = outbox.get(held.id.clone()).await.unwrap().entry.text;
    assert!(!card.contains(private_fragment));
    let fields: serde_json::Value = serde_json::from_str(&card).unwrap();
    assert_eq!(fields["args"][7], port.to_string());
    assert_eq!(
        fields["env"],
        serde_json::json!([["PORT", port.to_string()]])
    );
    outbox
        .decide_from_peer(
            DecideOutbox {
                id: held.id,
                expected_revision: Some(held.revision),
                decision: OutboxDecision::Approve,
                operation_id: "click-1".into(),
            },
            true,
        )
        .await
        .unwrap();
    assert!(!marker.exists());
    let running = servers.apply(&store, start.clone(), true).await.unwrap();
    assert!(matches!(&running, Reply::Running { port: p, restart: Some(_) } if *p == port));
    assert!(marker.exists());
    let tail = servers.supervisor.as_ref().unwrap().logs(&root, 30, false);
    assert!(!tail.is_empty());
    assert!(
        tail.iter()
            .all(|line| !line.text.contains(private_fragment))
    );
    let logs = temp.path().join("logs/preview");
    let file = logs.join(format!(
        "preview-{}.log",
        navak_preview::approval::project_key(&root)
    ));
    let ready_line = format!("http://localhost:{port}/");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match std::fs::read_to_string(&file) {
                Ok(text) => {
                    assert!(!text.contains(private_fragment));
                    if text.contains(&ready_line) {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("could not read the project log: {error}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the project log must publish the ready line");
    std::fs::write(&path, format!("{config}ready='changed'\n")).unwrap();
    assert_eq!(
        servers.apply(&store, start, true).await.unwrap_err().code,
        navak_ipc::ErrorCode::Conflict
    );
    assert_eq!(
        servers.apply(&store, request(token()), true).await.unwrap(),
        Reply::NeedsReview
    );
    assert_eq!(
        servers.apply(&store, status.clone(), true).await.unwrap(),
        running
    );
    assert_eq!(
        servers
            .apply(
                &store,
                Request::Stop {
                    session_id: session
                },
                true
            )
            .await
            .unwrap(),
        Reply::Stopped
    );
    assert_eq!(
        servers.apply(&store, status, true).await.unwrap(),
        Reply::Stopped
    );
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_replaces_only_the_selected_live_run_and_preserves_it_on_refusal()
-> Result<(), Box<dyn std::error::Error>> {
    use navak_ipc::ErrorCode;
    use navak_win::pipe_peer::PeerProcess;

    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project");
    std::fs::create_dir_all(root.join(".navak"))?;
    let port = navak_preview::port::free_port()?;
    let binary = serde_json::to_string(&fixture_binary()?)?;
    let config = format!(
        "[[server]]\nname='first'\ncommand={binary}\nport={port}\n[[server]]\nname='second'\ncommand={binary}\nport={port}\nauto_port=false\n"
    );
    let path = root.join(navak_preview::config::LAUNCH_TOML);
    std::fs::write(&path, &config)?;
    let store = Store::spawn(navak_store::Db::open_in_memory()?)?;
    let session = project_session(&store, &root).await?;
    let other_session = project_session(&store, &root).await?;
    let outbox = Outbox::with_publish(store.clone(), Arc::new(|_| {}));
    let servers = Servers::new(temp.path(), outbox.masking());
    let PreviewConfigReply::Found { entries, .. } =
        preview_config::read_project(&root, &session, outbox.masking())
    else {
        panic!("missing test entries");
    };
    let choices: Vec<_> = entries
        .into_iter()
        .filter_map(|row| match row {
            PreviewEntry::Server { selection, .. } => selection,
            _ => None,
        })
        .collect();
    let [first, second] = choices.as_slice() else {
        panic!("expected two selections");
    };
    let held = preview_config::review::request(
        &store,
        &outbox,
        PreviewReviewRequest {
            session_id: session.clone(),
            selection: second.clone(),
            operation_id: "fixture-review".into(),
        },
    )
    .await?;
    outbox
        .decide_from_peer(
            DecideOutbox {
                id: held.id.clone(),
                expected_revision: Some(held.revision),
                decision: OutboxDecision::Approve,
                operation_id: "fixture-approve".into(),
            },
            true,
        )
        .await?;
    let start = Request::Start {
        session_id: session.clone(),
        selection: second.clone(),
    };
    let status = Request::Status {
        session_id: session.clone(),
    };
    let restart = |target| Request::Restart {
        session_id: session.clone(),
        target,
    };
    let target = |reply: Reply| match reply {
        Reply::Running {
            port: live,
            restart: Some(target),
        } if live == port => target,
        reply => panic!("expected a running fixture, got {reply:?}"),
    };
    let child = || {
        let ServerState::Running { pid: Some(pid), .. } =
            servers.supervisor.as_ref().unwrap().status(&root).state
        else {
            panic!("missing fixture process");
        };
        PeerProcess::open(pid)
    };
    let old = target(servers.apply(&store, start.clone(), true).await?);
    let first_origin = servers.view_origin(root.clone())?;
    let first_run = servers
        .check_agent_run(&store, &session, &first_origin)
        .await?;
    assert!(servers.current_agent_lease(&first_run).is_some());
    assert!(
        servers
            .check_agent_run(&store, &other_session, &first_origin)
            .await
            .is_err()
    );
    let old_process = child()?;
    assert_eq!(&old.selection, second);
    assert_eq!(target(servers.apply(&store, start, true).await?), old);
    assert_eq!(
        servers.apply(&store, status.clone(), false).await?,
        Reply::Running {
            port,
            restart: None
        }
    );
    assert!(
        servers
            .apply(&store, restart(old.clone()), false)
            .await
            .is_err()
    );
    let other = target(
        servers
            .apply(
                &store,
                Request::Status {
                    session_id: other_session,
                },
                true,
            )
            .await?,
    );
    assert_eq!(other.run_id, old.run_id);
    assert_ne!(other.selection, old.selection);

    let wrong = PreviewRestartTarget {
        selection: first.clone(),
        ..old.clone()
    };
    assert_eq!(
        servers
            .apply(&store, restart(wrong), true)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    std::fs::write(&path, format!("{config}ready='different'\n"))?;
    assert_eq!(
        servers
            .apply(&store, restart(old.clone()), true)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert!(old_process.is_running()?);
    assert!(
        servers
            .check_agent_run(&store, &session, &first_origin)
            .await
            .is_err()
    );
    assert_eq!(
        target(servers.apply(&store, status.clone(), true).await?),
        old
    );
    std::fs::write(&path, &config)?;

    let request = restart(old.clone());
    let (one, two) = tokio::join!(
        servers.apply(&store, request.clone(), true),
        servers.apply(&store, request.clone(), true)
    );
    let next = match (one, two) {
        (Ok(reply), Err(err)) | (Err(err), Ok(reply)) if err.code == ErrorCode::Conflict => {
            target(reply)
        }
        replies => panic!("expected one restart and one stale request, got {replies:?}"),
    };
    assert!(
        servers
            .check_agent_run(&store, &session, &first_origin)
            .await
            .is_err()
    );
    let replacement = servers.view_origin(root.clone())?;
    assert!(servers.current_agent_lease(&first_run).is_none());
    let next_run = servers
        .check_agent_run(&store, &session, &replacement)
        .await?;
    assert!(servers.current_agent_lease(&next_run).is_some());
    assert_ne!(next.run_id, old.run_id);
    assert_eq!(next.selection, old.selection);
    assert!(!old_process.is_running()?);
    let new_process = child()?;
    assert_eq!(
        servers.apply(&store, request, true).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    let owner = session.clone();
    assert!(
        store
            .call(move |db| db.revoke_preview_card(&owner, &held.id))
            .await?
    );
    let owner = session.clone();
    assert!(
        store
            .call(move |db| {
                db.with_preview_permissions::<()>(
                    &owner,
                    std::slice::from_ref(&next_run.target),
                    || panic!("a live socket must not release a result after the card is revoked"),
                )
            })
            .await?
            .is_none()
    );
    assert!(
        servers
            .check_agent_run(&store, &session, &replacement)
            .await
            .is_err()
    );
    assert_eq!(
        servers.apply(&store, restart(next.clone()), true).await?,
        Reply::NeedsReview
    );
    assert_eq!(target(servers.apply(&store, status, true).await?), next);
    assert!(new_process.is_running()?);
    servers.shutdown().await;
    assert!(!new_process.is_running()?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an installed offscreen app/engine/helper, stock Codex and the fixture dev-server example"]
async fn installed_codex_reads_its_approved_private_viewport()
-> Result<(), Box<dyn std::error::Error>> {
    installed_preview_case(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the installed private snapshot helper, offscreen window, fixture server and stock Codex"]
async fn installed_codex_reads_only_its_confirmed_accessibility_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    installed_preview_case(true).await
}

async fn installed_preview_case(snapshot: bool) -> Result<(), Box<dyn std::error::Error>> {
    use std::path::Path;
    let install = PathBuf::from(
        std::env::var_os("NAVAK_PREVIEW_AGENT_INSTALL").ok_or("missing disposable installation")?,
    )
    .canonicalize()?;
    for name in [
        "navak.exe",
        "navak-engine.exe",
        "navak-app.exe",
        "navak-browser.exe",
    ] {
        assert!(install.join(name).is_file());
    }
    let codex =
        PathBuf::from(std::env::var_os("NAVAK_PREVIEW_STOCK_CODEX").ok_or("missing stock Codex")?)
            .canonicalize()?;
    // The normal project sidebar hides every directory with a .tmp-prefixed component.
    let temp = tempfile::Builder::new()
        .prefix("navak-preview-agent-")
        .tempdir()?;
    let root = temp.path().join("project");
    let home = temp.path().join("home");
    std::fs::create_dir_all(root.join(".navak"))?;
    std::fs::create_dir_all(home.join("data"))?;
    let fixture = root.join("fake_dev_server.exe");
    std::fs::copy(fixture_binary()?, &fixture)?;
    let port = navak_preview::port::free_port()?;
    let config = format!(
        "[[server]]\nname='Fixture'\ncommand={}\nargs=['--lifetime','150','--viewport-log',{}]\nport={port}\nauto_port=false\n",
        serde_json::to_string(&fixture)?,
        serde_json::to_string(&root.join("viewport-events"))?
    );
    let config = if snapshot {
        format!("{config}env={{SNAPSHOT_FIXTURE_TOKEN='fixture-known-snapshot-marker'}}\n")
    } else {
        config
    };
    std::fs::write(root.join(navak_preview::config::LAUNCH_TOML), config)?;
    let store = Store::spawn(navak_store::Db::open(home.join("data/navak.db"))?)?;
    let cwd = root.to_string_lossy().into_owned();
    let child_temp_roots = ["tmp", "temp", "localappdata/Temp"].map(|name| temp.path().join(name));
    assert!(
        navak_sessions::folders::FolderCache::with_temp_roots(child_temp_roots)
            .visible_plain_project_name(&cwd),
        "fixture must appear in the installed project's sidebar"
    );
    let row = store
        .call(move |db| {
            db.create_session(&NewSession {
                agent: AgentKind::Codex,
                provider: None,
                cwd,
                title: Some("LocalPreviewAgentFixture".into()),
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            })
        })
        .await?;
    let outbox = Outbox::with_publish(store.clone(), Arc::new(|_| {}));
    let PreviewConfigReply::Found { entries, .. } =
        preview_config::read_project(&root, &row.id, outbox.masking())
    else {
        return Err("missing synthetic project".into());
    };
    let selection = entries
        .into_iter()
        .find_map(|e| match e {
            PreviewEntry::Server { selection, .. } => selection,
            _ => None,
        })
        .ok_or("missing selection")?;
    // This decision belongs only to the fresh test store and to the fixed example
    // copied above. The production review, revision and grant checks all run.
    let held = preview_config::review::request(
        &store,
        &outbox,
        PreviewReviewRequest {
            session_id: row.id.clone(),
            selection,
            operation_id: "fixture-review".into(),
        },
    )
    .await?;
    outbox
        .decide_from_peer(
            DecideOutbox {
                id: held.id,
                expected_revision: Some(held.revision),
                decision: OutboxDecision::Approve,
                operation_id: "fixture-owner".into(),
            },
            true,
        )
        .await?;
    drop((outbox, store));
    let runner =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/installed_preview_agent.cjs");
    let code = tokio::process::Command::from(navak_win::spawn::command("node"))
        .arg(runner)
        .arg(temp.path())
        .arg(install)
        .arg(codex)
        .arg(row.id.as_str())
        .arg(if snapshot { "snapshot" } else { "geometry" })
        .kill_on_drop(true)
        .status()
        .await?;
    assert!(code.success(), "installed preview fixture failed");
    Ok(())
}

#[cfg(windows)]
mod devserver;
