//! Exercise the manager and its owned Linux process group with the local fake Codex.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{AgentKind, KillOutcome, NewSession, SessionClass, SessionState};
use navak_sessions::{CodexDefaults, CodexSpawner, ManagerConfig, ManagerEvent, SessionManager};
use navak_store::{Db, Store};
use tokio::process::Command;
use tokio::sync::broadcast::Receiver;

async fn until(events: &mut Receiver<ManagerEvent>, condition: impl Fn(ManagerEvent) -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if condition(events.recv().await.unwrap()) {
                break;
            }
        }
    })
    .await
    .expect("manager event deadline");
}

async fn answer(events: &mut Receiver<ManagerEvent>) {
    until(events, |event| matches!(event, ManagerEvent::Agent {
        event: AgentEvent::TurnCompleted(ref summary), ..
    } if summary.outcome == TurnOutcome::Completed && summary.result.as_deref() == Some("echo: hello"))).await;
}

async fn descendant_stopped(pid_file: &Path) {
    let pid: u32 = std::fs::read_to_string(pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(stat) if stat.rsplit_once(") ").unwrap().1.starts_with("Z ") => break,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Ok(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(err) => panic!("descendant status: {err}"),
            }
        }
    })
    .await
    .expect("descendant still running");
}

#[tokio::test]
async fn owned_group_lifecycle() {
    let test = std::env::current_exe().unwrap();
    let built = test
        .ancestors()
        .map(|dir| dir.join("examples/fake_codex"))
        .find(|p| p.is_file())
        .expect("build the fake_codex example");
    let temp = tempfile::tempdir().unwrap();
    let exe = temp.path().join("codex");
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let manager = SessionManager::with_spawner(
        store,
        ManagerConfig::new(PathBuf::from("unused")),
        Arc::new(CodexSpawner::new(&exe, CodexDefaults::default())),
    )
    .await
    .unwrap();
    let mut events = manager.subscribe();
    let session = manager.create(codex_session(temp.path())).await.unwrap();
    let id = &session.id;
    // No executable yet: a failed spawn must release the slot.
    manager.send(id, "unavailable", false).await.unwrap();
    until(&mut events, |e| {
        matches!(
            e,
            ManagerEvent::StateChanged {
                state: SessionState::Failed,
                ..
            }
        )
    })
    .await;
    std::fs::copy(&built, &exe).unwrap();
    let mut control = Command::new(&exe)
        .arg("--fixture-sleeper")
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    std::fs::write(exe.with_extension("spawn-child"), "").unwrap();
    manager.send(id, "hello", false).await.unwrap();
    answer(&mut events).await;
    let pid_file = exe.with_extension("child-pid");
    let child_pid = std::fs::read_to_string(&pid_file).unwrap();
    let stat = std::fs::read_to_string(format!("/proc/{child_pid}/stat")).unwrap();
    assert!(!stat.rsplit_once(") ").unwrap().1.starts_with("Z "));
    assert_eq!(manager.kill(id).await.unwrap(), KillOutcome::Killed);
    assert_eq!(manager.kill(id).await.unwrap(), KillOutcome::NotRunning);
    descendant_stopped(&pid_file).await;

    std::fs::remove_file(&pid_file).unwrap();
    manager.send(id, "crash", false).await.unwrap();
    until(&mut events, |e| {
        matches!(
            e,
            ManagerEvent::StateChanged {
                state: SessionState::Failed,
                ..
            }
        )
    })
    .await;
    let reason = manager
        .session(id)
        .await
        .unwrap()
        .last_error
        .unwrap_or_default();
    assert!(
        reason.contains("exited unexpectedly") && !reason.contains("sentinel"),
        "{reason}"
    );
    descendant_stopped(&pid_file).await;

    manager.send(id, "hello", false).await.unwrap();
    answer(&mut events).await;
    manager.sleep(id).await.unwrap();
    descendant_stopped(&pid_file).await;
    assert!(
        std::fs::read_to_string(exe.with_extension("log"))
            .unwrap()
            .lines()
            .any(|line| line == "exit")
    );
    assert!(control.try_wait().unwrap().is_none());
    control.kill().await.unwrap();
    control.wait().await.unwrap();
    assert!(manager.shutdown().await.not_stopped.is_empty());

    // A cancellation handle captured by a previous actor must be harmless
    // even while the replacement process is running.
    use navak_agents::codex::{CodexSession, SpawnOptions};
    let options = SpawnOptions::new(&exe, temp.path());
    let (previous, _) = CodexSession::spawn(&options).await.unwrap();
    let stale = previous.terminator();
    previous.shutdown().await.unwrap();
    let (replacement, _) = CodexSession::spawn(&options).await.unwrap();
    stale.terminate();
    let exit = replacement.shutdown().await.unwrap();
    assert!(
        matches!(exit, navak_agents::claude::ShutdownOutcome::Exited(status) if status.success())
    );
}

fn codex_session(dir: &Path) -> NewSession {
    NewSession {
        provider: None,
        agent: AgentKind::Codex,
        cwd: dir.display().to_string(),
        title: None,
        class: SessionClass::Interactive,
        model: Some("fake-model".into()),
        effort: None,
        permission_mode: None,
        mcp_profile: None,
    }
}

async fn open_manager(dir: &Path) -> SessionManager {
    SessionManager::with_spawner(
        Store::open(dir.join("manager.sqlite")).unwrap(),
        ManagerConfig::new(PathBuf::from("unused")),
        Arc::new(CodexSpawner::new(
            dir.join("codex"),
            CodexDefaults::default(),
        )),
    )
    .await
    .unwrap()
}

// Keep a real session active until the independent test process stops its manager.
async fn foreground_owner(dir: PathBuf) {
    let manager = open_manager(&dir).await;
    let id = manager.create(codex_session(&dir)).await.unwrap().id;
    std::fs::write(dir.join("session-id"), &id.0).unwrap();
    manager.send(&id, "sleep:120", false).await.unwrap();
    std::future::pending::<()>().await;
}

struct FixtureProcess {
    state: String,
    parent: u32,
    group: u32,
    session: u32,
}

// Read only the named fixture processes. Field indices start after comm.
fn process_stat(pid: u32) -> Option<FixtureProcess> {
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => panic!("fixture stat: {err}"),
    };
    let mut fields = stat.rsplit_once(") ").unwrap().1.split_whitespace();
    Some(FixtureProcess {
        state: fields.next().unwrap().to_owned(),
        parent: fields.next().unwrap().parse().unwrap(),
        group: fields.next().unwrap().parse().unwrap(),
        session: fields.next().unwrap().parse().unwrap(),
    })
}

#[tokio::test]
#[ignore = "requires disposable Linux guest with a reaping init"]
async fn foreground_owner_exit() {
    use navak_core::model::{QueueStatus, SessionId};
    let credentials = std::fs::read_to_string("/proc/self/status").unwrap();
    let field = |name: &str| {
        credentials
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap()
            .trim()
    };
    assert_eq!(
        field("Uid:").split_whitespace().collect::<Vec<_>>(),
        ["65534"; 4]
    );
    assert_eq!(
        field("Gid:").split_whitespace().collect::<Vec<_>>(),
        ["65534"; 4]
    );
    assert!(field("Groups:").is_empty());
    assert_eq!(u64::from_str_radix(field("CapEff:"), 16).unwrap(), 0);
    if let Some(dir) = std::env::var_os("NAVAK_OWNER_FIXTURE") {
        foreground_owner(PathBuf::from(dir)).await;
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let exe = dir.join("codex");
    let test = std::env::current_exe().unwrap();
    let built = test
        .ancestors()
        .map(|dir| dir.join("examples/fake_codex"))
        .find(|path| path.is_file())
        .unwrap();
    std::fs::copy(built, &exe).unwrap();
    std::fs::write(exe.with_extension("spawn-child"), "").unwrap();
    let setup_started = std::time::Instant::now();
    let mut owner = Command::new(test)
        .args(["--exact", "foreground_owner_exit", "--ignored"])
        .env("NAVAK_OWNER_FIXTURE", dir)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // Opening a cold SQLite database also runs migrations. As with the other
    // manager constructors in this guest, the guest watchdog bounds setup.
    // Start the agent deadline and the independent sleeper after setup.
    let session_id = dir.join("session-id");
    while !session_id.is_file() {
        assert!(
            owner.try_wait().unwrap().is_none(),
            "manager exited during setup"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    eprintln!("manager_setup_ms={}", setup_started.elapsed().as_millis());
    let mut control = Command::new(&exe)
        .arg("--fixture-sleeper")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let turn_started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(30), async {
        while !std::fs::read_to_string(exe.with_extension("log"))
            .unwrap_or_default()
            .lines()
            .any(|l| l == "tick")
        {
            assert!(owner.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("active fixture turn after manager setup");
    eprintln!("active_turn_ms={}", turn_started.elapsed().as_millis());
    let descendant: u32 = std::fs::read_to_string(exe.with_extension("child-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let child = process_stat(descendant).unwrap();
    assert_ne!(child.state, "Z");
    let agent = child.parent;
    let leader = process_stat(agent).unwrap();
    let parent = leader.parent;
    let group = leader.group;
    let sid = leader.session;
    assert_ne!(leader.state, "Z");
    assert_eq!(Some(parent), owner.id());
    for pid in [agent, descendant] {
        assert_eq!(std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(), exe);
    }
    assert_eq!((group, sid), (child.group, child.session));
    assert_ne!(group, process_stat(parent).unwrap().group);
    assert_ne!(process_stat(control.id().unwrap()).unwrap().group, group);
    eprintln!(
        "manager={parent} active_agent={agent} descendant={descendant} pgid={group} sid={sid} control={}",
        control.id().unwrap()
    );
    // SIGKILL via the child handle. No destructors in the manager can run.
    owner.kill().await.unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(owner.wait().await.unwrap().signal(), Some(9));
    // Reopen the durable store before waiting for the old process group.
    let recovered = open_manager(dir).await;
    let id = SessionId(std::fs::read_to_string(session_id).unwrap());
    assert_eq!(
        recovered.session(&id).await.unwrap().state,
        SessionState::Asleep
    );
    assert_eq!(
        recovered.queue(&id).await.unwrap()[0].status,
        QueueStatus::Interrupted
    );
    let stopped =
        || [agent, descendant].map(|pid| process_stat(pid).is_none_or(|s| s.state == "Z"));
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while stopped() != [true, true] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let status = stopped();
    assert!(control.try_wait().unwrap().is_none());
    eprintln!(
        "agent_stopped={} descendant_stopped={} control_alive=true",
        status[0], status[1]
    );
    assert_eq!(status, [true, true]);
    assert_eq!(sid, agent, "the agent leads its own Unix session");
    assert_ne!(sid, process_stat(control.id().unwrap()).unwrap().session);

    let mut events = recovered.subscribe();
    let peer = recovered.create(codex_session(dir)).await.unwrap().id;
    recovered.send(&peer, "hello", false).await.unwrap();
    answer(&mut events).await;
    let peer_child: u32 = std::fs::read_to_string(exe.with_extension("child-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let peer_agent = process_stat(peer_child).unwrap().parent;
    recovered.send(&id, "hello", false).await.unwrap();
    answer(&mut events).await;
    recovered.sleep(&id).await.unwrap();
    assert_eq!(process_stat(peer_child).unwrap().parent, peer_agent);
    assert_ne!(process_stat(peer_agent).unwrap().state, "Z");
    recovered.send(&peer, "hello", false).await.unwrap();
    answer(&mut events).await;
    recovered.sleep(&peer).await.unwrap();
    assert!(control.try_wait().unwrap().is_none());
    control.kill().await.unwrap();
    assert!(recovered.shutdown().await.not_stopped.is_empty());
}
