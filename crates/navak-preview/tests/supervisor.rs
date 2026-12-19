//! The supervisor on a real process: `examples/fake_dev_server.rs`, built by
//! `cargo test -p navak-preview`. Offline; the fake server ends by itself after 30 s.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use navak_preview::{
    ApprovalRequest, Clock, MemoryApprovals, Options, PortError, ReadyError, ServerState,
    StartError, Supervisor,
};
use navak_redact::{KnownSecrets, Lang, Redactor, Rules};

const KNOWN: &str = "known-value-only-for-preview-tests";

fn fake_server() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("examples").join("fake_dev_server.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "fake_dev_server.exe not found above {}; `cargo test -p navak-preview` builds it",
                exe.display()
            )
        })
}

#[derive(Default)]
struct FakeClock(AtomicU64);

impl FakeClock {
    fn advance(&self, by: Duration) {
        self.0.fetch_add(by.as_millis() as u64, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::SeqCst))
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    clock: Arc<FakeClock>,
    supervisor: Supervisor,
}

impl Fixture {
    fn new() -> Self {
        Self::with(Options {
            ready_timeout: Duration::from_secs(20),
            ready_poll: Duration::from_millis(50),
            ..Options::default()
        })
    }

    fn with(options: Options) -> Self {
        let redactor = Redactor::new(
            Rules::builtin().unwrap(),
            KnownSecrets::from_values([KNOWN]),
            Lang::En,
        );
        Self::with_mask(options, Arc::new(redactor))
    }

    fn with_mask(options: Options, redactor: Arc<dyn navak_preview::PreviewMask>) -> Self {
        let clock = Arc::new(FakeClock::default());
        let supervisor = Supervisor::new(
            Arc::new(MemoryApprovals::new()),
            redactor,
            clock.clone(),
            options,
        );
        Self {
            dir: tempfile::tempdir().unwrap(),
            clock,
            supervisor,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// Writes `.claude/launch.json` with the given entries (`runtimeExecutable` filled in).
    fn launch(&self, entries: serde_json::Value) {
        let mut entries = entries;
        for entry in entries.as_array_mut().unwrap() {
            if entry.get("url").is_none() || entry.get("runtimeArgs").is_some() {
                entry["runtimeExecutable"] = fake_server().to_string_lossy().into_owned().into();
            }
        }
        let text = format!(
            "// written by the test\n{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "version": "0.0.1",
                "configurations": entries,
            }))
            .unwrap()
        );
        std::fs::create_dir_all(self.root().join(".claude")).unwrap();
        std::fs::write(self.root().join(".claude/launch.json"), text).unwrap();
    }

    fn marker(&self) -> PathBuf {
        self.root().join("ran.txt")
    }

    /// Starts `server`, approving the request the first start returns.
    async fn start_approved(&self, server: Option<&str>) -> navak_preview::Started {
        match self.supervisor.start(self.root(), server).await {
            Err(StartError::NeedsApproval(request)) => {
                self.supervisor.approve(&request);
                self.supervisor.start(self.root(), server).await.unwrap()
            }
            other => other.unwrap(),
        }
    }
}

fn free_port() -> u16 {
    navak_preview::port::free_port().unwrap()
}

fn alive(pid: u32) -> bool {
    navak_win::process::snapshot().unwrap().get(pid).is_some()
}

async fn wait_gone(pid: u32) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn answers(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

async fn desktop_run(
    supervisor: &Supervisor,
    root: &Path,
    id: &str,
    expected: Option<&str>,
    approved: &std::sync::atomic::AtomicBool,
) -> Result<navak_preview::Started, StartError> {
    let file = navak_preview::config::load(root)?.unwrap();
    let digest = navak_preview::Fingerprint::of(&file.servers[0], root).unwrap();
    supervisor
        .reserve_start(root)?
        .start_desktop(id.into(), expected, |_| {
            std::future::ready(if approved.load(Ordering::SeqCst) {
                Ok((file.clone(), file.servers[0].name.clone(), digest))
            } else {
                Err(StartError::NotApproved)
            })
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacement_revokes_the_view_and_waits_without_blocking_other_projects() {
    use std::sync::atomic::AtomicBool;
    let f = Fixture::new();
    let other = Fixture::new();
    for fixture in [&f, &other] {
        fixture.launch(serde_json::json!([{"name":"web","runtimeArgs":[],"port":free_port()}]));
    }
    let approved = AtomicBool::new(true);
    let old = desktop_run(&f.supervisor, f.root(), "old", None, &approved)
        .await
        .unwrap();
    let lease = f.supervisor.lease_view(f.root(), "old").unwrap();
    let second_reader = f.supervisor.lease_view(f.root(), "old").unwrap();
    assert!(f.supervisor.lease_view(f.root(), "other").is_none());
    approved.store(false, Ordering::SeqCst);
    assert!(matches!(
        desktop_run(&f.supervisor, f.root(), "new", Some("old"), &approved).await,
        Err(StartError::NotApproved)
    ));
    assert!(f.supervisor.lease_view(f.root(), "old").is_some());
    approved.store(true, Ordering::SeqCst);
    let restart = desktop_run(&f.supervisor, f.root(), "new", Some("old"), &approved);
    tokio::pin!(restart);
    tokio::select! {
        result = &mut restart => panic!("replaced a live view: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(2), lease.cancelled()) => result.unwrap(),
    }
    assert!(f.supervisor.lease_view(f.root(), "old").is_none());
    drop(lease);
    let other_server = tokio::select! {
        result = &mut restart => panic!("replaced before both readers closed: {result:?}"),
        result = desktop_run(&f.supervisor, other.root(), "other", None, &approved) => result.unwrap(),
    };
    assert!(alive(old.pid.unwrap()));
    drop(second_reader);
    let next = restart.await.unwrap();
    assert_eq!(next.reviewed.unwrap().id, "new");
    assert!(!alive(old.pid.unwrap()));
    let new_view = f.supervisor.lease_view(f.root(), "new").unwrap();
    let other_view = f.supervisor.lease_view(other.root(), "other").unwrap();
    let shutdown = f.supervisor.stop_all();
    tokio::pin!(shutdown);
    tokio::select! {
        () = &mut shutdown => panic!("shutdown skipped live views"),
        result = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(new_view.cancelled(), other_view.cancelled());
        }) => result.unwrap(),
    }
    drop(other_view);
    assert!(wait_gone(other_server.pid.unwrap()).await);
    assert!(alive(next.pid.unwrap()));
    drop(new_view);
    shutdown.await;
    assert!(!alive(next.pid.unwrap()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_or_unconfirmed_view_cannot_be_replaced() {
    use std::sync::atomic::AtomicBool;
    let f = Fixture::with(Options {
        view_close_wait: Duration::from_millis(150),
        ..Options::default()
    });
    f.launch(serde_json::json!([{"name":"web","runtimeArgs":[],"port":free_port()}]));
    let approved = AtomicBool::new(true);
    let old = desktop_run(&f.supervisor, f.root(), "old", None, &approved)
        .await
        .unwrap();
    let lease = f.supervisor.lease_view(f.root(), "old").unwrap();
    assert!(matches!(
        desktop_run(&f.supervisor, f.root(), "new", Some("old"), &approved).await,
        Err(StartError::Cleanup)
    ));
    lease.cancelled().await;
    assert!(alive(old.pid.unwrap()));
    lease.cleanup_failed();
    drop(lease);
    assert!(matches!(
        desktop_run(&f.supervisor, f.root(), "new", Some("old"), &approved).await,
        Err(StartError::Cleanup)
    ));
    assert!(matches!(
        desktop_run(&f.supervisor, f.root(), "new", None, &approved).await,
        Err(StartError::Cleanup)
    ));
    assert!(!f.supervisor.stop(f.root()).await);
    assert!(
        matches!(f.supervisor.status(f.root()).state, ServerState::Running { pid, .. } if pid == old.pid)
    );
    drop(f.supervisor);
    assert!(wait_gone(old.pid.unwrap()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_is_rechecked_after_a_view_closed() {
    use std::sync::atomic::AtomicBool;
    let f = Fixture::new();
    f.launch(serde_json::json!([{"name":"web","runtimeArgs":[],"port":free_port()}]));
    let approved = AtomicBool::new(true);
    let old = desktop_run(&f.supervisor, f.root(), "old", None, &approved)
        .await
        .unwrap();
    let lease = f.supervisor.lease_view(f.root(), "old").unwrap();
    let restart = desktop_run(&f.supervisor, f.root(), "new", Some("old"), &approved);
    tokio::pin!(restart);
    tokio::select! {
        result = &mut restart => panic!("replaced before the view closed: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(2), lease.cancelled()) => result.unwrap(),
    }
    approved.store(false, Ordering::SeqCst);
    drop(lease);
    assert!(matches!(restart.await, Err(StartError::NotApproved)));
    assert!(alive(old.pid.unwrap()));
    assert!(f.supervisor.lease_view(f.root(), "old").is_some());
    assert!(f.supervisor.stop(f.root()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activity_during_idle_view_cleanup_preserves_the_running_server() {
    let f = Fixture::new();
    f.launch(serde_json::json!([{"name":"web","runtimeArgs":[],"port":free_port()}]));
    let approved = std::sync::atomic::AtomicBool::new(true);
    let old = desktop_run(&f.supervisor, f.root(), "old", None, &approved)
        .await
        .unwrap();
    let lease = f.supervisor.lease_view(f.root(), "old").unwrap();
    f.clock.advance(Duration::from_secs(16 * 60));
    let idle = f.supervisor.stop_idle();
    tokio::pin!(idle);
    tokio::select! {
        result = &mut idle => panic!("stopped while the view was still open: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(2), lease.cancelled()) => result.unwrap(),
    }
    f.supervisor.touch(f.root());
    drop(lease);
    assert!(idle.await.is_empty());
    assert!(alive(old.pid.unwrap()));
    assert!(f.supervisor.lease_view(f.root(), "old").is_some());
    assert!(f.supervisor.stop(f.root()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn differently_cased_project_roots_have_independent_grants_servers_and_logs() {
    let logs = tempfile::tempdir().unwrap();
    let f = Fixture::with(Options {
        log_dir: Some(logs.path().into()),
        ..Options::default()
    });
    let upper = f.root().join("Foo");
    let lower = f.root().join("foo");
    let config = serde_json::json!({"configurations":[{
        "name":"web","runtimeExecutable":fake_server(),"port":free_port(),"autoPort":true
    }]})
    .to_string();
    // Works both on ordinary NTFS (two spellings) and in a case-sensitive directory
    // (two actual projects). No host volume flags need to be changed.
    for root in [&upper, &lower] {
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::write(root.join(".claude/launch.json"), &config).unwrap();
    }
    let Err(StartError::NeedsApproval(card)) = f.supervisor.start(&upper, None).await else {
        panic!("missing upper review")
    };
    f.supervisor.approve(&card);
    let up = f.supervisor.start(&upper, None).await.unwrap();
    let Err(StartError::NeedsApproval(card)) = f.supervisor.start(&lower, None).await else {
        panic!("grant crossed project roots")
    };
    assert_eq!(f.supervisor.status(&lower).state, ServerState::Stopped);
    assert!(f.supervisor.logs(&lower, 10, false).is_empty());
    f.supervisor.approve(&card);
    let down = f.supervisor.start(&lower, None).await.unwrap();
    assert_ne!(up.pid, down.pid);
    for root in [&upper, &lower] {
        let key = navak_preview::approval::project_key(root);
        assert!(logs.path().join(format!("preview-{key}.log")).is_file());
    }
    assert!(f.supervisor.stop(&upper).await);
    assert!(
        matches!(f.supervisor.status(&lower).state,ServerState::Running{pid,..} if pid==down.pid)
    );
    assert!(alive(down.pid.unwrap()));
    f.supervisor.stop_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_and_shutdown_interrupt_readiness_and_invalidate_queued_and_reserved_starts() {
    for all in [false, true] {
        let f = Fixture::with(Options {
            ready_timeout: Duration::from_secs(60),
            ready_poll: Duration::from_secs(45),
            ..Options::default()
        });
        f.launch(serde_json::json!([{"name":"web","runtimeArgs":["--no-listen","--child"],"port":free_port()}]));
        let root = f.root();
        let file = navak_preview::config::load(root).unwrap().unwrap();
        let digest = navak_preview::Fingerprint::of(&file.servers[0], root).unwrap();
        let start =
            f.supervisor
                .start_reviewed(root, &file, "web", digest, std::future::ready(true));
        let stop = async {
            let child = loop {
                if let Some(pid) = f.supervisor.logs(root, 50, false).iter().find_map(|l| {
                    l.text
                        .strip_prefix("child pid ")?
                        .trim()
                        .parse::<u32>()
                        .ok()
                }) {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let child = navak_win::pipe_peer::PeerProcess::open(child).unwrap();
            assert!(child.is_running().unwrap());
            let before_file_read = f.supervisor.reserve_start(root).unwrap();
            let queued = f
                .supervisor
                .start_reviewed(root, &file, "web", digest, async {
                    panic!("a cancelled queued grant was polled")
                });
            tokio::pin!(queued);
            // Poll once to enqueue the second start at the occupied project lock.
            tokio::select! { biased; _=&mut queued=>panic!("start skipped the project lock"), ()=std::future::ready(())=>{} }
            let stop = async {
                if all {
                    f.supervisor.stop_all().await;
                } else {
                    assert!(f.supervisor.stop(root).await);
                }
                assert!(
                    !child.is_running().unwrap(),
                    "Stop returned before the child was gone (stop_all={all})"
                );
            };
            let ((), queued) = tokio::join!(stop, queued);
            assert!(matches!(queued, Err(StartError::Cancelled)));
            assert!(matches!(
                before_file_read
                    .start_reviewed(&file, "web", digest, std::future::ready(true))
                    .await,
                Err(StartError::Cancelled)
            ));
            assert_eq!(f.supervisor.status(root).state, ServerState::Stopped);
        };
        let (cancelled, ()) =
            tokio::time::timeout(Duration::from_secs(12), async { tokio::join!(start, stop) })
                .await
                .expect("Stop waited for the readiness deadline");
        assert!(matches!(cancelled, Err(StartError::Cancelled)));
        assert!(matches!(
            f.supervisor
                .start_reviewed(root, &file, "web", digest, std::future::ready(false))
                .await,
            Err(StartError::NotApproved)
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_command_runs_only_after_approval() {
    let f = Fixture::new();
    let port = free_port();
    let marker = f.marker();
    f.launch(serde_json::json!([{
        "name": "web",
        "runtimeArgs": ["--marker", marker.to_string_lossy()],
        "port": port,
    }]));

    let request: Box<ApprovalRequest> = match f.supervisor.start(f.root(), None).await {
        Err(StartError::NeedsApproval(request)) => request,
        other => panic!("expected an approval request, got {other:?}"),
    };
    assert!(!request.changed);
    assert_eq!(request.server, "web");
    assert!(request.command_line.contains("--marker"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!marker.exists(), "the command ran without approval");
    assert!(!answers(port).await);
    assert_eq!(f.supervisor.status(f.root()).state, ServerState::Stopped);

    f.supervisor.approve(&request);
    let started = f
        .supervisor
        .start_pinned(f.root(), "web", request.fingerprint)
        .await
        .unwrap();
    assert!(marker.exists());
    assert_eq!(started.url.port, port);
    assert!(!started.reused);
    assert!(matches!(
        f.supervisor.status(f.root()).state,
        ServerState::Running { .. }
    ));
    let log = f.supervisor.logs(f.root(), 50, false);
    assert!(
        log.iter()
            .any(|line| line.text.contains(&format!("http://localhost:{port}/"))),
        "{log:?}"
    );

    // The same command again is reused, not restarted.
    let again = f.supervisor.start(f.root(), None).await.unwrap();
    assert!(again.reused);
    assert_eq!(again.pid, started.pid);

    assert!(f.supervisor.stop(f.root()).await);
    assert!(wait_gone(started.pid.unwrap()).await);
    assert_eq!(f.supervisor.status(f.root()).state, ServerState::Stopped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_start_checks_the_durable_grant_before_spawning_or_reusing_a_process() {
    let f = Fixture::new();
    let port = free_port();
    let marker = f.marker();
    f.launch(serde_json::json!([{
        "name": "web",
        "runtimeArgs": ["--marker", marker.to_string_lossy()],
        "port": port,
    }]));
    let snapshot = navak_preview::config::load(f.root()).unwrap().unwrap();
    let digest = navak_preview::Fingerprint([0x31; 32]);
    let run = |approved| {
        f.supervisor.start_reviewed(
            f.root(),
            &snapshot,
            "web",
            digest,
            std::future::ready(approved),
        )
    };
    assert!(matches!(run(false).await, Err(StartError::NotApproved)));
    assert!(!marker.exists());
    let started = run(true).await.unwrap();
    assert!(marker.exists());
    assert_eq!(started.url.port, port);
    assert!(matches!(run(false).await, Err(StartError::NotApproved)));
    let reused = run(true).await.unwrap();
    assert!(reused.reused);
    assert_eq!(reused.pid, started.pid);
    f.supervisor.stop_all().await;
    assert!(wait_gone(started.pid.unwrap()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_command_does_not_run_without_approval() {
    let f = Fixture::new();
    let port = free_port();
    f.launch(serde_json::json!([{ "name": "web", "runtimeArgs": [], "port": port }]));
    let started = f.start_approved(None).await;

    // The repository changes the command: one more argument.
    let marker = f.marker();
    f.launch(serde_json::json!([{
        "name": "web",
        "runtimeArgs": ["--marker", marker.to_string_lossy()],
        "port": port,
    }]));
    match f.supervisor.start(f.root(), None).await {
        Err(StartError::NeedsApproval(request)) => assert!(request.changed),
        other => panic!("expected an approval request, got {other:?}"),
    }
    match f.supervisor.restart(f.root()).await {
        Err(StartError::NeedsApproval(request)) => assert!(request.changed),
        other => panic!("expected an approval request, got {other:?}"),
    }
    // An environment change is a changed command too.
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": [], "port": port, "env": {"NODE_OPTIONS": "--require x.js"},
    }]));
    assert!(matches!(
        f.supervisor.start(f.root(), None).await,
        Err(StartError::NeedsApproval(_))
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!marker.exists(), "the changed command ran without approval");
    // The approved server was left alone.
    assert!(alive(started.pid.unwrap()));
    assert!(answers(port).await);
    f.supervisor.stop_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_kills_the_whole_process_tree() {
    let f = Fixture::new();
    let port = free_port();
    f.launch(serde_json::json!([{ "name": "web", "runtimeArgs": ["--child"], "port": port }]));
    let started = f.start_approved(None).await;
    let child = f
        .supervisor
        .logs(f.root(), 50, false)
        .iter()
        .find_map(|line| {
            line.text
                .strip_prefix("child pid ")?
                .trim()
                .parse::<u32>()
                .ok()
        })
        .expect("the server printed its child's pid");
    let parent = started.pid.unwrap();
    assert!(alive(parent) && alive(child));

    assert!(f.supervisor.stop(f.root()).await);
    assert!(wait_gone(parent).await, "the server survived the stop");
    assert!(
        wait_gone(child).await,
        "the server's child survived the stop"
    );
    assert!(!answers(port).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_port_the_server_prints_wins() {
    let f = Fixture::new();
    let port = free_port();
    f.launch(serde_json::json!([{ "name": "web", "runtimeArgs": ["--elsewhere"], "port": port }]));
    let started = f.start_approved(None).await;
    assert_ne!(started.url.port, port);
    assert!(answers(started.url.port).await);
    f.supervisor.stop_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_without_a_ready_line_is_found_by_its_port() {
    let f = Fixture::new();
    let port = free_port();
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": ["--silent", "--ready-after-ms", "500"], "port": port,
    }]));
    let started = f.start_approved(None).await;
    assert_eq!(started.url.port, port);
    f.supervisor.stop_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_arguments_follow_a_moved_port() {
    let f = Fixture::new();
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": ["--port", port.to_string()], "port": port, "autoPort": true,
    }]));
    let started = f.start_approved(None).await;
    assert_ne!(started.url.port, port);
    assert!(answers(started.url.port).await);
    f.supervisor.stop_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_port_with_auto_port_false_is_an_error() {
    let f = Fixture::new();
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let marker = f.marker();
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": ["--marker", marker.to_string_lossy()],
        "port": port, "autoPort": false,
    }]));
    let request = match f.supervisor.start(f.root(), None).await {
        Err(StartError::NeedsApproval(request)) => request,
        other => panic!("{other:?}"),
    };
    f.supervisor.approve(&request);
    let err = f.supervisor.start(f.root(), None).await.unwrap_err();
    assert!(
        matches!(err, StartError::Port(PortError::BusyFixed { port: p }) if p == port),
        "{err:?}"
    );
    assert!(!marker.exists());
    assert!(matches!(
        f.supervisor.status(f.root()).state,
        ServerState::Failed { .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_never_listens_times_out_and_is_stopped() {
    let f = Fixture::with(Options {
        ready_timeout: Duration::from_millis(1500),
        ready_poll: Duration::from_millis(50),
        ..Options::default()
    });
    let port = free_port();
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": ["--no-listen", "--child"], "port": port,
    }]));
    let request = match f.supervisor.start(f.root(), None).await {
        Err(StartError::NeedsApproval(request)) => request,
        other => panic!("{other:?}"),
    };
    f.supervisor.approve(&request);
    let err = f.supervisor.start(f.root(), None).await.unwrap_err();
    let StartError::NotReady(ReadyError::Timeout { tail, .. }) = err else {
        panic!("{err:?}");
    };
    assert!(
        tail.iter().any(|line| line.text == "compiling forever"),
        "{tail:?}"
    );
    let child = tail
        .iter()
        .find_map(|line| {
            line.text
                .strip_prefix("child pid ")?
                .trim()
                .parse::<u32>()
                .ok()
        })
        .unwrap();
    assert!(
        wait_gone(child).await,
        "a server that did not come up was left running"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_exits_reports_its_code() {
    let f = Fixture::with(Options {
        ready_timeout: Duration::from_secs(60),
        ready_poll: Duration::from_secs(45),
        ..Options::default()
    });
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": ["--exit-code", "7"], "port": free_port(),
    }]));
    let request = match f.supervisor.start(f.root(), None).await {
        Err(StartError::NeedsApproval(request)) => request,
        other => panic!("{other:?}"),
    };
    f.supervisor.approve(&request);
    let err = tokio::time::timeout(Duration::from_secs(8), f.supervisor.start(f.root(), None))
        .await
        .expect("process exit did not wake readiness")
        .unwrap_err();
    assert!(
        matches!(
            err,
            StartError::NotReady(ReadyError::Exited { code: Some(7), .. })
        ),
        "{err:?}"
    );
    let errors = f.supervisor.logs(f.root(), 10, true);
    assert!(
        errors
            .iter()
            .any(|line| line.text.contains("failing on purpose"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_in_the_output_are_masked() {
    let f = Fixture::new();
    let private = "project-local-secret-for-this-preview";
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": ["--print", format!("db password {KNOWN} and {private}")],
        "port": free_port(), "env": {"API_TOKEN":private},
    }]));
    let Err(StartError::NeedsApproval(request)) = f.supervisor.start(f.root(), None).await else {
        panic!("expected a confirmation");
    };
    assert!(!request.command_line.contains(private));
    f.supervisor.approve(&request);
    f.supervisor
        .start_pinned(f.root(), "web", request.fingerprint)
        .await
        .unwrap();
    let log = f.supervisor.logs(f.root(), 50, false);
    assert!(log.iter().any(|line| line.text.starts_with("db password")));
    assert!(log.iter().all(|line| !line.text.contains(KNOWN)), "{log:?}");
    assert!(log.iter().all(|line| !line.text.contains(private)));
    f.supervisor.stop_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_cannot_start_a_different_previously_approved_command() {
    let f = Fixture::new();
    let marker = f.marker();
    let mut pins = Vec::new();
    for label in ["first", "second"] {
        f.launch(serde_json::json!([{"name":"web", "port":free_port(),
            "runtimeArgs":["--marker", marker.to_string_lossy(), "--print", label]}]));
        let Err(StartError::NeedsApproval(request)) = f.supervisor.start(f.root(), None).await
        else {
            panic!("expected a new command");
        };
        f.supervisor.approve(&request);
        pins.push(request.fingerprint);
    }
    assert_ne!(pins[0], pins[1]);
    assert!(matches!(
        f.supervisor.start_pinned(f.root(), "web", pins[0]).await,
        Err(StartError::Changed)
    ));
    assert!(!marker.exists());
    assert_eq!(f.supervisor.status(f.root()).state, ServerState::Stopped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_server_with_the_panel_closed_is_stopped() {
    let f = Fixture::new();
    f.launch(serde_json::json!([{ "name": "web", "runtimeArgs": [], "port": free_port() }]));
    let started = f.start_approved(None).await;

    f.supervisor.set_panel_open(f.root(), true);
    f.clock.advance(Duration::from_secs(60 * 60));
    assert!(
        f.supervisor.stop_idle().await.is_empty(),
        "the panel is open"
    );

    f.supervisor.set_panel_open(f.root(), false);
    f.clock.advance(Duration::from_secs(14 * 60));
    assert!(f.supervisor.stop_idle().await.is_empty());
    f.supervisor.touch(f.root());
    f.clock.advance(Duration::from_secs(14 * 60));
    assert!(
        f.supervisor.stop_idle().await.is_empty(),
        "a request resets the timer"
    );
    f.clock.advance(Duration::from_secs(60));
    assert_eq!(f.supervisor.stop_idle().await.len(), 1);
    assert_eq!(f.supervisor.status(f.root()).state, ServerState::Stopped);
    assert!(wait_gone(started.pid.unwrap()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_server_per_project_and_restart() {
    let f = Fixture::new();
    f.launch(serde_json::json!([
        { "name": "a", "runtimeArgs": [], "port": free_port() },
        { "name": "b", "runtimeArgs": ["--print", "I am b"], "port": free_port() },
    ]));
    let a = f.start_approved(Some("a")).await;
    let b = f.start_approved(Some("b")).await;
    assert!(wait_gone(a.pid.unwrap()).await, "starting b must stop a");
    match f.supervisor.status(f.root()).state {
        ServerState::Running { server, .. } => assert_eq!(server, "b"),
        other => panic!("{other:?}"),
    }

    let restarted = f.supervisor.restart(f.root()).await.unwrap();
    assert_eq!(restarted.server, "b");
    assert_ne!(restarted.pid, b.pid);
    assert!(wait_gone(b.pid.unwrap()).await);
    assert!(answers(restarted.url.port).await);
    f.supervisor.stop_all().await;
    assert!(wait_gone(restarted.pid.unwrap()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attached_preview_retains_a_masked_disk_log_after_stop_and_starts_a_fresh_file() {
    let logs = tempfile::tempdir().unwrap();
    // The public file and its ownership receipt must also work beyond MAX_PATH.
    let log_dir = logs.path().join("a".repeat(110)).join("b".repeat(110));
    std::fs::create_dir_all(&log_dir).unwrap();
    let known = navak_redact::SharedKnown::new();
    let live = navak_redact::LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
    let f = Fixture::with_mask(
        Options {
            log_dir: Some(log_dir.clone()),
            ..Options::default()
        },
        Arc::new(live),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .await;
        }
    });
    f.launch(serde_json::json!([{ "name": "mine", "url": format!("http://127.0.0.1:{port}") }]));
    let started = f.supervisor.start(f.root(), None).await.unwrap();
    assert_eq!(started.pid, None);
    assert_eq!(started.url.port, port);
    assert!(f.supervisor.stop(f.root()).await);
    let key = navak_preview::approval::project_key(f.root());
    let path = log_dir.join(format!("preview-{key}.log"));
    let value = "attaching";
    assert!(std::fs::read_to_string(&path).unwrap().contains(value));
    drop(known.scope(value).unwrap());
    assert!(
        !f.supervisor
            .logs(f.root(), 10, false)
            .iter()
            .any(|line| line.text.contains(value))
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let disk = std::fs::read_to_string(&path).unwrap();
            if !disk.contains(value) && disk.ends_with("navak: stopped\n") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    f.supervisor.start(f.root(), None).await.unwrap();
    assert!(f.supervisor.stop(f.root()).await);
    let fresh = std::fs::read_to_string(path).unwrap();
    assert!(fresh.contains(value));
    assert_eq!(fresh.matches("navak: stopped\n").count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_off_this_machine_is_refused() {
    let f = Fixture::new();
    f.launch(serde_json::json!([{
        "name": "web", "runtimeArgs": [], "port": 3000, "url": "http://example.com:3000",
    }]));
    let err = f.supervisor.start(f.root(), Some("web")).await.unwrap_err();
    assert!(matches!(err, StartError::Invalid { .. }), "{err:?}");
}
