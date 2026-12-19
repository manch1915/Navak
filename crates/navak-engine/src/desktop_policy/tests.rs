use super::*;
use navak_core::{
    desktop::{
        DesktopAction,
        permissions::{AccessLevel, DEFAULT_IDLE_LIMIT, grant_table},
    },
    model::{AgentKind, NewSession},
};
use navak_sessions::{ManagerConfig, SessionManager};
use navak_store::{Db, Store};

mod cards;

impl State {
    fn check_at(
        &mut self,
        path: &Path,
        request: &DesktopCheck,
        at: Instant,
    ) -> Result<Reply, RpcError> {
        self.check_saved(path, request, || Some(at))
    }
}

pub(super) async fn session(root: &Path) -> (SessionManager, SessionId) {
    let cwd = root.to_string_lossy().into_owned();
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let manager = SessionManager::new(store.clone(), ManagerConfig::new("unused.exe"))
        .await
        .unwrap();
    let id = store
        .call(move |db| {
            Ok(db
                .create_session(&NewSession {
                    cwd,
                    agent: AgentKind::Codex,
                    class: SessionClass::Interactive,
                    provider: None,
                    title: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                })?
                .id)
        })
        .await
        .unwrap();
    (manager, id)
}

// Only tests supply verified targets until the native window and its consent card exist.
pub(super) fn consent(
    state: &mut State,
    manager: &SessionManager,
    id: &SessionId,
    reference: &str,
    app: &AppId,
    now: Instant,
) {
    let (mut owner, _) = grant_table(
        state.policy.as_ref().unwrap().categorizer.clone(),
        DEFAULT_IDLE_LIMIT,
    );
    owner.grant(app, AccessLevel::Full, now).unwrap();
    state.targets.insert(
        reference.into(),
        Target {
            snapshot_generation: 0,
            session: id.clone(),
            lifetime: manager.preview_lease(id).unwrap(),
            app: app.clone(),
            processes: None,
            grants: owner,
        },
    );
}

fn request(id: &SessionId, reference: &str, action: DesktopAction) -> DesktopCheck {
    DesktopCheck {
        session_id: id.clone(),
        target: reference.into(),
        action,
    }
}

#[tokio::test]
async fn desktop_rights_end_at_idle_revoke_and_session_retirement() {
    use DesktopAction::*;
    let other = SessionId("other".into());
    let folder = tempfile::tempdir().unwrap();
    let (manager, id) = session(folder.path()).await;
    let path = folder.path().join("config.toml");
    Config::default().save(&path).unwrap();
    let policy = DesktopPolicy::new(path.clone());
    let installation_b = DesktopPolicy::new(path);
    let now = Instant::now();
    let app = AppId::new(r"C:\synthetic\editor.exe", Some("Fixture"));
    let check = request(&id, "consent-1", Snapshot);
    {
        let mut state = policy.state.lock().unwrap();
        for action in [
            Snapshot,
            Screenshot,
            Invoke,
            Toggle,
            Select,
            Expand,
            Scroll,
            Focus,
            LeftClick,
            DoubleClick,
            SetValue,
            Type,
            Key,
            RightClick,
            Drag,
        ] {
            assert!(
                state
                    .check_at(&policy.file, &request(&id, "consent-1", action), now)
                    .is_err()
            );
        }
        let forged = Call::DesktopGrant(navak_ipc::DesktopGrant {
            session_id: id.clone(),
            pending: "consent-1".into(),
        });
        assert!(state.owner(&forged, None).is_err());
        assert!(state.check_at(&policy.file, &check, now).is_err());
        consent(&mut state, &manager, &id, "consent-1", &app, now);
        assert!(state.check_at(&policy.file, &check, now).is_ok());
        assert!(
            state
                .check_at(&policy.file, &request(&id, app.path(), Snapshot), now)
                .is_err()
        );
        assert!(
            state
                .check_at(&policy.file, &request(&other, "consent-1", Snapshot), now)
                .is_err()
        );
        assert!(
            installation_b
                .state
                .lock()
                .unwrap()
                .check_at(&policy.file, &check, now)
                .is_err()
        );
        assert!(
            state
                .check_at(&policy.file, &check, now + DEFAULT_IDLE_LIMIT)
                .is_err()
        );
        let fresh = request(&id, "consent-2", Invoke);
        consent(&mut state, &manager, &id, "consent-2", &app, now);
        assert!(state.check_at(&policy.file, &fresh, now).is_ok());
        let independent = AppId::new("C:/synthetic/other.exe", None);
        consent(&mut state, &manager, &id, "other-app", &independent, now);
        state
            .owner(
                &Call::DesktopRevoke(navak_ipc::DesktopRevoke {
                    session_id: other.clone(),
                    target: "consent-2".into(),
                }),
                None,
            )
            .unwrap();
        assert!(state.check_at(&policy.file, &fresh, now).is_ok());
        state
            .owner(
                &Call::DesktopRevoke(navak_ipc::DesktopRevoke {
                    session_id: id.clone(),
                    target: "consent-2".into(),
                }),
                None,
            )
            .unwrap();
        assert!(state.check_at(&policy.file, &fresh, now).is_err());
        assert!(
            state
                .check_at(&policy.file, &request(&id, "other-app", Snapshot), now)
                .is_ok()
        );
        consent(&mut state, &manager, &id, "consent-3", &app, now);
        assert!(state.check_at(&policy.file, &fresh, now).is_err());
        assert!(
            state
                .check_at(&policy.file, &request(&id, "consent-3", Invoke), now)
                .is_ok()
        );
    }
    manager.delete(&id).await.unwrap();
    assert!(
        policy
            .state
            .lock()
            .unwrap()
            .check_at(&policy.file, &request(&id, "consent-3", Invoke), now)
            .is_err()
    );
}

#[tokio::test]
async fn desktop_policy_applies_saved_bans_and_fails_closed_on_unusable_files() {
    use DesktopAction::*;
    let dir = tempfile::tempdir().unwrap();
    let (manager, id) = session(dir.path()).await;
    let file = dir.path().join("config.toml");
    let app = AppId::new(r"C:\synthetic\editor.exe", Some("Fixture"));
    let now = Instant::now();
    std::fs::write(&file, "[desktop]\nforbidden_apps=['editor.exe']").unwrap();
    let service = DesktopPolicy::new(file.clone());
    let mut state = service.state.lock().unwrap();
    assert_eq!(
        state.policy.as_ref().unwrap().categorizer.categorize(&app),
        Category::Forbidden
    );
    let reload = |state: &mut State, text: &str| {
        std::fs::write(&file, text).unwrap();
        state.owner(&Call::DesktopReload, read_policy(&file))
    };
    reload(&mut state, "[desktop]").unwrap();
    let check = request(&id, "consent-1", Invoke);
    consent(&mut state, &manager, &id, "consent-1", &app, now);
    assert!(state.check_at(&file, &check, now).is_ok());
    reload(&mut state, "[desktop]\nforbidden_apps=['editor.exe']").unwrap();
    reload(&mut state, "[desktop]").unwrap();
    assert!(state.check_at(&file, &check, now).is_err());
    consent(&mut state, &manager, &id, "unsignalled", &app, now);
    std::fs::write(&file, "[desktop]\n# edited").unwrap();
    assert!(
        state
            .check_at(&file, &request(&id, "unsignalled", Snapshot), now)
            .is_err()
    );
    for bad in [
        "[desktop",
        "[desktop]\nforbiden_apps=[]",
        "[desktop]\nforbidden_apps=[7]",
    ] {
        consent(&mut state, &manager, &id, "bad", &app, now);
        assert!(reload(&mut state, bad).is_err());
        reload(&mut state, "[desktop]").unwrap();
        assert!(
            state
                .check_at(&file, &request(&id, "bad", Invoke), now)
                .is_err()
        );
    }
    for (name, action) in [("chrome.exe", SetValue), ("cmd.exe", Type)] {
        let target = AppId::new(&format!(r"C:\synthetic\{name}"), None);
        consent(&mut state, &manager, &id, name, &target, now);
        assert!(
            state
                .check_at(&file, &request(&id, name, Snapshot), now)
                .is_ok()
        );
        assert!(
            state
                .check_at(&file, &request(&id, name, action), now)
                .is_err()
        );
    }
    std::fs::remove_file(&file).unwrap();
    assert!(
        state
            .owner(&Call::DesktopReload, read_policy(&file))
            .is_err()
    );
    assert!(state.targets.is_empty());
}

#[tokio::test]
async fn session_service_over_the_local_pipe_is_denied_for_sleep_and_forged_decisions() {
    use navak_ipc::{
        Client, ClientConfig, ClientError, EventBus, Handler, Server, ServerConfig,
        roles::{ClientRole, RoleResolver},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Service(SessionId);
    impl RoleResolver for Service {
        fn role(
            &self,
            _: &tokio::net::windows::named_pipe::NamedPipeServer,
            _: std::time::SystemTime,
        ) -> ClientRole {
            ClientRole::Agent {
                session: Some(self.0.clone()),
            }
        }
    }
    struct Endpoint(DesktopPolicy, SessionManager, AtomicUsize);
    impl Handler for Endpoint {
        async fn handle(&self, call: Call, ctx: ConnectionContext) -> Result<Reply, RpcError> {
            self.2.fetch_add(1, Ordering::SeqCst);
            match call {
                Call::DesktopCheck(request) => self.0.check(&self.1, ctx, request).await,
                _ => self.0.owner(ctx, call).await,
            }
        }
    }
    let folder = tempfile::tempdir().unwrap();
    let (manager, id) = session(folder.path()).await;
    let file = folder.path().join("config.toml");
    let config = Config::default();
    config.save(&file).unwrap();
    let service = DesktopPolicy::new(file);
    consent(
        &mut service.state.lock().unwrap(),
        &manager,
        &id,
        "ref",
        &AppId::new("C:/synthetic/editor.exe", None),
        Instant::now(),
    );
    let handler = Arc::new(Endpoint(service, manager, AtomicUsize::new(0)));
    let pipe = format!(r"\\.\pipe\navak-policy-{}", uuid::Uuid::new_v4());
    let mut server = ServerConfig::new("fixture");
    server.pipe_name.clone_from(&pipe);
    server.roles = Some(Arc::new(Service(id.clone())));
    let bound = Server::bind(server, EventBus::new()).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(bound.serve(handler.clone(), async {
        let _ = stopped.await;
    }));
    let mut client = ClientConfig::new("synthetic-service", "fixture");
    client.pipe_name = pipe;
    let client = Client::connect_with(client).await.unwrap();
    let denied = |r| {
        assert!(
            matches!(r, Err(ClientError::Rpc(e)) if e.code == roles::forbidden("desktop.check").code)
        )
    };
    denied(
        client
            .desktop_check(request(&id, "ref", DesktopAction::Invoke))
            .await,
    );
    assert_eq!(handler.2.load(Ordering::SeqCst), 1);
    denied(
        client
            .desktop_check(request(
                &SessionId("other".into()),
                "ref",
                DesktopAction::Invoke,
            ))
            .await,
    );
    denied(
        client
            .desktop_grant(navak_ipc::DesktopGrant {
                session_id: id.clone(),
                pending: "card".into(),
            })
            .await,
    );
    denied(
        client
            .desktop_revoke(navak_ipc::DesktopRevoke {
                session_id: id.clone(),
                target: "ref".into(),
            })
            .await,
    );
    denied(client.desktop_reload().await);
    assert_eq!(handler.2.load(Ordering::SeqCst), 1);
    drop(client);
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();

    // The real resolver identifies this fixture by its kernel-reported executable path.
    // It has no GUI; its only entry point here is one exact test that calls the engine.
    let exe = folder.path().join("navak-app.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let mut server = ServerConfig::new("fixture");
    server.pipe_name = format!(r"\\.\pipe\navak-owner-policy-{}", uuid::Uuid::new_v4());
    let pipe = server.pipe_name.clone();
    server.roles = Some(Arc::new(roles::JobRoles::new(
        navak_win::pipe_peer::InstallDirs::new([folder.path().to_owned()]),
    )));
    let bound = Server::bind(server, EventBus::new()).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(bound.serve(handler.clone(), async {
        let _ = stopped.await;
    }));
    let session_id = id.0.clone();
    let output = tokio::task::spawn_blocking(move || {
        navak_win::spawn::command(exe)
            .args([
                "--ignored",
                "--exact",
                "desktop_policy::tests::registered_owner_fixture",
            ])
            .env("NAVAK_POLICY_TEST_PIPE", pipe)
            .env("NAVAK_POLICY_TEST_SESSION", session_id)
            .env("NAVAK_TEST_OFFSCREEN", "1")
            .output()
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(handler.2.load(Ordering::SeqCst), 4);
    assert!(
        handler
            .0
            .state
            .lock()
            .unwrap()
            .check_at(
                &handler.0.file,
                &request(&id, "ref", DesktopAction::Snapshot),
                Instant::now()
            )
            .is_err()
    );
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
#[ignore = "runs as the temporary installed peer of the named-pipe test"]
async fn registered_owner_fixture() {
    use navak_ipc::{Client, ClientConfig, ClientError};
    let Ok(pipe) = std::env::var("NAVAK_POLICY_TEST_PIPE") else {
        return;
    };
    let id = SessionId(std::env::var("NAVAK_POLICY_TEST_SESSION").unwrap());
    let mut config = ClientConfig::new("fixture", "0");
    config.pipe_name = pipe;
    let client = Client::connect_with(config).await.unwrap();
    client.desktop_reload().await.unwrap();
    client
        .desktop_revoke(navak_ipc::DesktopRevoke {
            session_id: id.clone(),
            target: "ref".into(),
        })
        .await
        .unwrap();
    assert!(matches!(client.desktop_grant(navak_ipc::DesktopGrant {
        session_id: id, pending: "ref".into()
    }).await, Err(ClientError::Rpc(e)) if e.code == roles::forbidden("desktop.grant").code));
}

#[tokio::test]
async fn revoke_covers_extended_drive_and_unc_spellings_for_the_same_publisher() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, id) = session(dir.path()).await;
    let file = dir.path().join("config.toml");
    Config::default().save(&file).unwrap();
    let service = DesktopPolicy::new(file.clone());
    let mut state = service.state.lock().unwrap();
    let now = Instant::now();
    for (ordinary, extended) in [
        (r"C:\fixture\app.exe", r"\\?\C:\fixture\app.exe"),
        (r"\\host\share\app.exe", r"\\?\UNC\host\share\app.exe"),
    ] {
        for (reference, path, publisher) in [
            ("normal", ordinary, "A"),
            ("extended", extended, "A"),
            ("other-signer", extended, "B"),
        ] {
            consent(
                &mut state,
                &manager,
                &id,
                reference,
                &AppId::new(path, Some(publisher)),
                now,
            );
        }
        state.revoke(&navak_ipc::DesktopRevoke {
            session_id: id.clone(),
            target: "normal".into(),
        });
        let check = |key| request(&id, key, DesktopAction::Snapshot);
        assert!(state.check_at(&file, &check("extended"), now).is_err());
        assert!(state.check_at(&file, &check("other-signer"), now).is_ok());
    }
}
