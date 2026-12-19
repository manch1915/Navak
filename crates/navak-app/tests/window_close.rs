//! End-to-end: closing the window does not stop the engine or its sessions.
//!
//! Real binaries only: the `navak-app` window, the `navak-engine` it connects
//! to, and the engine's fake agent (`crates/navak-engine/examples/fake_agent.rs`)
//! in place of `claude`, so nothing spends a subscription. Each test has its
//! own home, pipe and privately named copy of the fake agent, so it never
//! touches the user's engine, sessions or processes, nor another test's.
//!
//! The window is started with `--no-focus --no-engine-start`: it shows up
//! without taking focus from whoever works at this machine, and it never starts
//! an engine of its own. Whether it connected is read from the engine's own
//! debug log ("client connected", client `navak-app`): the protocol has no
//! list of connections, and the log is the engine's view, not the window's.
//!
//! The engine binary and the fake agent are taken from the folder of the
//! window binary, where `cargo test --workspace` builds them.

#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking"
)]

use std::fs::File;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{
    AgentKind, NewSession, QueueItem, QueueItemId, QueueStatus, Session, SessionClass, SessionId,
    SessionState,
};
use navak_ipc::{Client, ClientConfig, Event, EventStream};

/// Upper bound for engine-side waits; passing runs return as soon as the
/// condition holds.
const WAIT: Duration = Duration::from_secs(30);

/// Upper bound for the window to start and connect. A debug build of the
/// window is slow to show its first frame while other tests build or run.
const WINDOW_WAIT: Duration = Duration::from_secs(90);

/// How long the window may take to exit once asked to close.
const WINDOW_EXIT: Duration = Duration::from_secs(15);

/// The fixture keeps this turn active until the engine observes the window disconnect.
const HELD_TURN: &str = "wait-for-release";

/// What `stderr` of the window says when no window can be opened here.
const NO_WINDOW: &str = "failed to open the window";

/// How the window goes away.
#[derive(Debug, Clone, Copy)]
enum Close {
    /// `WM_CLOSE` to its window (`taskkill` without `/F`): the normal close.
    Graceful,
    /// `TerminateProcess`: no destructor and no shutdown path runs.
    Kill,
}

fn window_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_navak-app"))
}

/// A file `cargo test --workspace` builds next to the window binary.
fn built(relative: &str) -> PathBuf {
    let path = window_exe().parent().unwrap().join(relative);
    assert!(
        path.is_file(),
        "{} is missing; run the tests with `cargo test --workspace` so the engine and its examples are built",
        path.display()
    );
    path
}

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{}-{nanos}", std::process::id())
}

/// Live pids whose executable has the file name of `exe`.
fn pids_named(exe: &Path) -> Vec<u32> {
    let name = exe.file_name().unwrap().to_string_lossy().to_lowercase();
    navak_win::process::snapshot()
        .unwrap()
        .processes()
        .filter(|p| p.name.to_lowercase() == name)
        .map(|p| p.pid)
        .collect()
}

/// Fails the test when `work` does not finish within [`WAIT`].
async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, work)
        .await
        .unwrap_or_else(|_| panic!("timed out after {WAIT:?}: {what}"))
}

/// Polls `check` until it returns `Some`, for at most `limit`.
async fn eventually<T, F, Fut>(what: &str, limit: Duration, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + limit;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {limit:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// One isolated installation: home, pipe, fake agent, and the processes this
/// test started. Dropping it ends all of them, also when the test panics.
struct Env {
    home: tempfile::TempDir,
    pipe: String,
    id: String,
    fake: PathBuf,
    work: PathBuf,
    engine: Option<Child>,
    window: Option<Child>,
    /// An engine the window started: it answered on this test's private
    /// pipe, so it is this test's to end.
    launched_engine: Option<u32>,
}

impl Env {
    fn new(name: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let id = unique();
        // A private name: the processes of this copy are this test's alone.
        let fake = home.path().join(format!("fake-app-{name}-{id}.exe"));
        std::fs::copy(built("examples/fake_agent.exe"), &fake).unwrap();
        let work = home.path().join("work");
        let history = home.path().join("history");
        let config = home.path().join("config");
        for dir in [&work, &history, &config] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Debug log level: the engine logs every client that connects.
        std::fs::write(
            config.join("config.toml"),
            format!(
                "schema_version = 4\n\
                 [sessions]\nidle_sleep_seconds = 3600\n\
                 [claude]\npath = '{fake}'\n\
                 [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
                 [notifications]\nenabled = false\n\
                 [tray]\nenabled = false\n\
                 [search]\nenabled = false\n\
                 [log]\nlevel = 'debug'\n",
                fake = fake.display(),
                history = history.display(),
            ),
        )
        .unwrap();
        Self {
            home,
            pipe: format!(r"\\.\pipe\navak-test-app-{name}-{id}"),
            id,
            fake,
            work,
            engine: None,
            window: None,
            launched_engine: None,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    /// The environment of every process this test starts: never the user's
    /// home, pipe, stored secrets or sign-in entry.
    fn command(&self, program: &Path) -> Command {
        let mut command = navak_win::spawn::command(program);
        command
            .current_dir(&self.work)
            .stdin(Stdio::null())
            .env("NAVAK_HOME", self.home.path())
            .env(navak_ipc::PIPE_ENV, &self.pipe)
            .env("NAVAK_SECRET_PREFIX", format!("NavakTest/app-{}/", self.id))
            .env("NAVAK_AUTOSTART_VALUE", format!("NavakTest-{}", self.id));
        command
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    async fn try_client(&self) -> Result<Client, navak_ipc::ClientError> {
        let mut config = ClientConfig::new("navak-app-e2e", "0");
        config.pipe_name.clone_from(&self.pipe);
        config.connect_timeout = Duration::from_secs(5);
        Client::connect_with(config).await
    }

    async fn client(&self) -> Client {
        within("connecting to the engine", self.try_client())
            .await
            .unwrap()
    }

    async fn start_engine(&mut self) -> u32 {
        let mut command = self.command(&built("navak-engine.exe"));
        command
            .arg("--foreground")
            .stdout(Stdio::null())
            .stderr(File::create(self.path("engine-stderr.txt")).unwrap());
        self.engine = Some(command.spawn().unwrap());
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.engine_exit() {
                panic!(
                    "engine exited at once with {status}: {}",
                    self.read("engine-stderr.txt")
                );
            }
            if let Ok(Ok(client)) = tokio::time::timeout(WAIT, self.try_client()).await
                && let Ok(Ok(status)) = tokio::time::timeout(WAIT, client.status()).await
            {
                return status.pid;
            }
            assert!(
                Instant::now() < deadline,
                "the engine did not answer within {WAIT:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn engine_exit(&mut self) -> Option<ExitStatus> {
        self.engine.as_mut().and_then(|e| e.try_wait().unwrap())
    }

    /// Everything the engine logged so far (the log rolls over daily).
    fn engine_log(&self) -> String {
        let Ok(entries) = std::fs::read_dir(self.home.path().join("data").join("logs")) else {
            return String::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("engine"))
            })
            .collect();
        files.sort();
        files
            .iter()
            .filter_map(|file| std::fs::read_to_string(file).ok())
            .collect()
    }

    /// Connection ids the engine logged with `message` for the window's client name.
    fn logged_connections(&self, message: &str, window_only: bool) -> Vec<String> {
        self.engine_log()
            .lines()
            .filter(|line| line.contains(message))
            .filter(|line| {
                !window_only
                    || line
                        .split_whitespace()
                        .any(|token| token == r#"client="navak-app""#)
            })
            .filter_map(|line| {
                line.split_whitespace()
                    .find_map(|token| token.strip_prefix("connection="))
                    .map(str::to_owned)
            })
            .collect()
    }

    /// Starts the window and waits until the engine has logged its
    /// connection. `None` when this machine cannot open a window at all
    /// (no interactive desktop): the test is then skipped, not failed.
    /// With `launch_engine` the window may start the engine itself.
    async fn start_window(&mut self, launch_engine: bool) -> Option<String> {
        let mut command = self.command(&window_exe());
        command
            .args(["--no-focus", "--offscreen"])
            .args((!launch_engine).then_some("--no-engine-start"))
            .stdout(File::create(self.path("window-stdout.txt")).unwrap())
            .stderr(File::create(self.path("window-stderr.txt")).unwrap());
        self.window = Some(command.spawn().unwrap());
        let deadline = Instant::now() + WINDOW_WAIT;
        loop {
            if let Some(connection) = self
                .logged_connections("client connected", true)
                .into_iter()
                .next()
            {
                return Some(connection);
            }
            let exited = self.window.as_mut().and_then(|w| w.try_wait().unwrap());
            if let Some(status) = exited {
                let stderr = self.read("window-stderr.txt");
                if stderr.contains(NO_WINDOW) {
                    eprintln!(
                        "SKIPPED: no window can be opened in this environment (no interactive desktop?): {stderr}"
                    );
                    return None;
                }
                panic!("the window exited with {status} before connecting: {stderr}");
            }
            assert!(
                Instant::now() < deadline,
                "the window did not connect to the engine within {WINDOW_WAIT:?}; window stderr: {}",
                self.read("window-stderr.txt")
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Closes the window and waits until it has exited and the engine has
    /// seen its connection end, so later checks run after the engine handled
    /// the disconnection.
    async fn close_window(&mut self, how: Close, connection: &str) {
        let window = self.window.as_mut().unwrap();
        match how {
            Close::Graceful => {
                // Without `/F`, taskkill posts WM_CLOSE to the process's windows.
                let output = navak_win::spawn::command("taskkill")
                    .args(["/PID", &window.id().to_string()])
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "taskkill could not ask the window to close: {} {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let deadline = Instant::now() + WINDOW_EXIT;
                let status = loop {
                    if let Some(status) = window.try_wait().unwrap() {
                        break status;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "the window did not exit within {WINDOW_EXIT:?} of WM_CLOSE"
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                };
                assert!(
                    status.success(),
                    "the window exited with {status} after WM_CLOSE: {}",
                    self.read("window-stderr.txt")
                );
            }
            Close::Kill => {
                window.kill().unwrap();
                window.wait().unwrap();
            }
        }
        eventually(
            "the engine to log that the window disconnected",
            WAIT,
            || async {
                self.logged_connections("client disconnected", false)
                    .iter()
                    .any(|c| c == connection)
                    .then_some(())
            },
        )
        .await;
    }

    /// Engine processes the live window started (its process tree tells
    /// real children from processes that merely reuse an old parent pid).
    fn engines_started_by_window(&self) -> Vec<u32> {
        let Some(window) = &self.window else {
            return Vec::new();
        };
        let snapshot = navak_win::process::snapshot().unwrap();
        navak_win::process::tree(window.id(), &snapshot)
            .into_iter()
            .filter(|p| p.name.eq_ignore_ascii_case("navak-engine.exe"))
            .map(|p| p.pid)
            .collect()
    }

    fn new_session(&self) -> NewSession {
        NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: self.work.display().to_string(),
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        }
    }

    /// Lines the fake agents wrote, without their pid prefix.
    fn fake_log(&self) -> Vec<String> {
        std::fs::read_to_string(self.fake.with_extension("log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, rest)| rest.to_owned()))
            .collect()
    }

    /// How many times an agent process was started.
    fn agent_starts(&self) -> usize {
        self.fake_log()
            .iter()
            .filter(|line| line.starts_with("start "))
            .count()
    }

    /// The messages the agents received, in arrival order.
    fn delivered(&self) -> Vec<String> {
        self.fake_log()
            .into_iter()
            .filter_map(|line| line.strip_prefix("user ").map(str::to_owned))
            .collect()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Only processes this test started: the window, the engine (also one
        // the window started, found while the window still lives), and the
        // privately named fake agents (normally gone with the engine's job).
        let window_alive = self
            .window
            .as_mut()
            .is_some_and(|w| matches!(w.try_wait(), Ok(None)));
        let mut launched: Vec<u32> = self.launched_engine.into_iter().collect();
        if window_alive {
            launched.extend(self.engines_started_by_window());
        }
        for child in [self.window.as_mut(), self.engine.as_mut()]
            .into_iter()
            .flatten()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        for pid in launched {
            let _ = navak_win::spawn::command("taskkill")
                .args(["/PID", &pid.to_string(), "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = pids_named(&self.fake);
            if left.is_empty() || Instant::now() >= deadline {
                break;
            }
            for pid in left {
                let _ = navak_win::spawn::command("taskkill")
                    .args(["/PID", &pid.to_string(), "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // The home folder goes with `self.home` once nothing runs from it.
    }
}

async fn queue_item(client: &Client, session: &SessionId, id: QueueItemId) -> QueueItem {
    within("reading the queue", client.queue(session.clone()))
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.id == id)
        .unwrap()
}

async fn wait_item(client: &Client, session: &SessionId, id: QueueItemId, status: QueueStatus) {
    eventually(
        &format!("message #{} to be {status:?}", id.0),
        WAIT,
        || async { (queue_item(client, session, id).await.status == status).then_some(()) },
    )
    .await;
}

async fn wait_state(client: &Client, session: &SessionId, state: SessionState) -> Session {
    eventually(&format!("the session to be {state:?}"), WAIT, || async {
        let found = within("reading the session", client.session(session.clone()))
            .await
            .unwrap();
        (found.state == state).then_some(found)
    })
    .await
}

/// The root process of the session's agent tree, as the engine reports it.
async fn agent_pid(client: &Client, session: &SessionId) -> u32 {
    within("reading resources", client.resources())
        .await
        .unwrap()
        .sessions
        .into_iter()
        .find(|s| &s.session_id == session)
        .and_then(|s| s.processes.first().map(|p| p.pid))
        .unwrap_or_else(|| {
            panic!("the engine reports no agent process for {session:?}: the session was stopped")
        })
}

/// The summary of the next completed turn of `session`.
async fn turn_completed(
    events: &mut EventStream,
    session: &SessionId,
) -> navak_core::event::TurnSummary {
    within("the turn to complete", async {
        loop {
            match events.next().await {
                Some(Event::SessionEvent {
                    session_id,
                    event: AgentEvent::TurnCompleted(summary),
                    ..
                }) if &session_id == session => return summary,
                Some(_) => {}
                None => panic!(
                    "the engine closed the test's own connection before the turn completed: it is stopping"
                ),
            }
        }
    })
    .await
}

/// The whole scenario: a live session, the window connected, the window
/// closed `how`, optionally in the middle of a turn; then the engine, the
/// session and its agent process must be the same ones, and still work.
async fn window_close_keeps_the_session(name: &str, how: Close, during_turn: bool) {
    let mut env = Env::new(name);
    let engine_pid = env.start_engine().await;
    let client = env.client().await;
    let session = within(
        "creating a session",
        client.create_session(env.new_session()),
    )
    .await
    .unwrap();
    let first = within("sending", client.send(session.id.clone(), "before", false))
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;
    let agent = agent_pid(&client, &session.id).await;

    let Some(connection) = env.start_window(false).await else {
        return;
    };

    let mut delivered = vec!["before".to_owned()];
    let slow = if during_turn {
        let events = client.events();
        within("subscribing", client.subscribe(Some(session.id.clone())))
            .await
            .unwrap();
        let slow = within("sending", client.send(session.id.clone(), HELD_TURN, false))
            .await
            .unwrap();
        wait_item(&client, &session.id, slow.id, QueueStatus::Sending).await;
        eventually("the fixture to hold the active turn", WAIT, || async {
            env.fake_log()
                .iter()
                .any(|line| line == "waiting for release")
                .then_some(())
        })
        .await;
        delivered.push(HELD_TURN.to_owned());
        Some((slow, events))
    } else {
        None
    };

    env.close_window(how, &connection).await;

    if let Some((slow, mut events)) = slow {
        // Otherwise the turn ended before the window did and nothing is shown.
        assert_eq!(
            queue_item(&client, &session.id, slow.id).await.status,
            QueueStatus::Sending,
            "the slow turn was over before the window closed"
        );
        std::fs::write(env.fake.with_added_extension("release-turn"), b"").unwrap();
        let summary = turn_completed(&mut events, &session.id).await;
        let expected = format!("echo: {HELD_TURN}");
        assert_eq!(
            (summary.outcome, summary.result.as_deref()),
            (TurnOutcome::Completed, Some(expected.as_str())),
            "the turn running while the window closed did not finish normally"
        );
        wait_item(&client, &session.id, slow.id, QueueStatus::Done).await;
    }

    assert!(
        env.engine_exit().is_none(),
        "the engine exited after the window closed: {}",
        env.read("engine-stderr.txt")
    );
    the_session_survived(&env, engine_pid, &session.id, agent, delivered).await;
}

/// After the window is gone: the same engine answers a new connection, the
/// session keeps the same agent process, and it answers a new message.
async fn the_session_survived(
    env: &Env,
    engine_pid: u32,
    session: &SessionId,
    agent: u32,
    mut delivered: Vec<String>,
) {
    // A new connection: the engine still accepts clients, and it is the same process.
    let fresh = env.client().await;
    let status = within("engine status", fresh.status()).await.unwrap();
    assert_eq!(status.pid, engine_pid, "a different engine answers");
    let stored = wait_state(&fresh, session, SessionState::Idle).await;
    assert_eq!(&stored.id, session);
    assert_eq!(
        agent_pid(&fresh, session).await,
        agent,
        "the session's agent process was replaced"
    );
    assert!(
        pids_named(&env.fake).contains(&agent),
        "agent process {agent} is gone"
    );

    let after = within("sending", fresh.send(session.clone(), "after", false))
        .await
        .unwrap();
    wait_item(&fresh, session, after.id, QueueStatus::Done).await;
    delivered.push("after".to_owned());
    assert_eq!(env.delivered(), delivered);
    assert_eq!(
        (env.agent_starts(), agent_pid(&fresh, session).await),
        (1, agent),
        "the agent was restarted instead of kept alive"
    );
}

/// The window starts the engine itself (none runs yet) and is then closed
/// `how`: the engine it started must outlive it, with the session made
/// through it and that session's agent.
async fn window_started_engine_outlives_the_window(name: &str, how: Close) {
    let mut env = Env::new(name);
    let Some(connection) = env.start_window(true).await else {
        return;
    };
    let client = env.client().await;
    let engine_pid = within("engine status", client.status()).await.unwrap().pid;
    env.launched_engine = Some(engine_pid);
    assert_eq!(
        env.engines_started_by_window(),
        [engine_pid],
        "the engine on the pipe is not the one the window started"
    );
    let session = within(
        "creating a session",
        client.create_session(env.new_session()),
    )
    .await
    .unwrap();
    let first = within("sending", client.send(session.id.clone(), "before", false))
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;
    let agent = agent_pid(&client, &session.id).await;

    env.close_window(how, &connection).await;

    assert!(
        pids_named(&built("navak-engine.exe")).contains(&engine_pid),
        "the engine the window started ({engine_pid}) died with the window"
    );
    the_session_survived(
        &env,
        engine_pid,
        &session.id,
        agent,
        vec!["before".to_owned()],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_window_should_leave_an_idle_session_alive() {
    window_close_keeps_the_session("close-idle", Close::Graceful, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killing_the_window_should_leave_an_idle_session_alive() {
    window_close_keeps_the_session("kill-idle", Close::Kill, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_window_during_a_turn_should_let_the_turn_finish() {
    window_close_keeps_the_session("close-turn", Close::Graceful, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killing_the_window_during_a_turn_should_let_the_turn_finish() {
    window_close_keeps_the_session("kill-turn", Close::Kill, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_window_should_leave_the_engine_it_started_running() {
    window_started_engine_outlives_the_window("launch-close", Close::Graceful).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn killing_the_window_should_leave_the_engine_it_started_running() {
    window_started_engine_outlives_the_window("launch-kill", Close::Kill).await;
}
