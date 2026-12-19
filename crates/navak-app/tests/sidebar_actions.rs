//! End-to-end: the panel's actions reach the real engine and outlast
//! restarts of the window and of the engine.
//!
//! Real binaries only: the `navak-app` window driven by its `--act` check
//! (the same handlers its keys run), the `navak-engine` it connects to, and
//! the engine's fake agent (`crates/navak-engine/examples/fake_agent.rs`) in
//! place of `claude`, so nothing spends a subscription. Sessions are created
//! through the engine without sending anything, so no agent starts until the
//! conflict check needs a working one. The test has its own home and pipe and
//! never touches the user's engine or sessions.
//!
//! The window is started with `--no-focus --no-engine-start` and ends itself
//! with the `quit` step; what it saw comes from its `ACT` lines.

#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking"
)]

#[path = "common/project.rs"]
mod project;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_core::model::{AgentKind, NewSession, Session, SessionClass, SessionId, SessionState};
use navak_ipc::{Client, ClientConfig};

/// Upper bound for engine-side waits.
const WAIT: Duration = Duration::from_secs(30);
/// Upper bound for one window run: start, connect, steps, exit. A debug
/// build of the window is slow to show its first frame on a loaded machine.
const WINDOW_RUN: Duration = Duration::from_secs(150);
/// What `stderr` of the window says when no window can be opened here.
const NO_WINDOW: &str = "failed to open the window";
/// A turn long enough to still run while a window starts and tries to
/// archive its session.
const LONG_TURN: &str = "sleep:60 long turn";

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

fn pids_named(exe: &Path) -> Vec<u32> {
    let name = exe.file_name().unwrap().to_string_lossy().to_lowercase();
    navak_win::process::snapshot()
        .unwrap()
        .processes()
        .filter(|p| p.name.to_lowercase() == name)
        .map(|p| p.pid)
        .collect()
}

fn kill(pid: u32) {
    let _ = navak_win::spawn::command("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// One isolated installation; dropping it ends every process it started.
struct Env {
    home: tempfile::TempDir,
    pipe: String,
    id: String,
    fake: PathBuf,
    _project: tempfile::TempDir,
    work: PathBuf,
    engine: Option<Child>,
    windows: Vec<Child>,
}

impl Env {
    fn new(name: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let id = unique();
        let fake = home.path().join(format!("fake-act-{name}-{id}.exe"));
        std::fs::copy(built("examples/fake_agent.exe"), &fake).unwrap();
        let project = project::visible_project();
        let work = project.path().join("work");
        let history = home.path().join("history");
        let config = home.path().join("config");
        for dir in [&work, &history, &config] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            config.join("config.toml"),
            format!(
                "schema_version = 4\n\
                 [sessions]\nidle_sleep_seconds = 3600\n\
                 [claude]\npath = '{fake}'\n\
                 [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
                 [notifications]\nenabled = false\n\
                 [tray]\nenabled = false\n\
                 [search]\nenabled = false\n",
                fake = fake.display(),
                history = history.display(),
            ),
        )
        .unwrap();
        Self {
            home,
            pipe: format!(r"\\.\pipe\navak-test-act-{name}-{id}"),
            id,
            fake,
            _project: project,
            work,
            engine: None,
            windows: Vec::new(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = navak_win::spawn::command(program);
        command
            .current_dir(&self.work)
            .stdin(Stdio::null())
            .env("NAVAK_HOME", self.home.path())
            .env(navak_ipc::PIPE_ENV, &self.pipe)
            .env("NAVAK_SECRET_PREFIX", format!("NavakTest/act-{}/", self.id))
            .env("NAVAK_AUTOSTART_VALUE", format!("NavakTest-{}", self.id));
        command
    }

    async fn try_client(&self) -> Result<Client, navak_ipc::ClientError> {
        let mut config = ClientConfig::new("navak-act-e2e", "0");
        config.pipe_name.clone_from(&self.pipe);
        config.connect_timeout = Duration::from_secs(5);
        Client::connect_with(config).await
    }

    async fn client(&self) -> Client {
        tokio::time::timeout(WAIT, self.try_client())
            .await
            .expect("connecting timed out")
            .unwrap()
    }

    async fn start_engine(&mut self) {
        let mut command = self.command(&built("navak-engine.exe"));
        command
            .arg("--foreground")
            .stdout(Stdio::null())
            .stderr(File::create(self.path("engine-stderr.txt")).unwrap());
        self.engine = Some(command.spawn().unwrap());
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.engine.as_mut().and_then(|e| e.try_wait().unwrap()) {
                panic!(
                    "engine exited at once with {status}: {}",
                    self.read("engine-stderr.txt")
                );
            }
            if let Ok(Ok(client)) = tokio::time::timeout(WAIT, self.try_client()).await
                && let Ok(Ok(_)) = tokio::time::timeout(WAIT, client.status()).await
            {
                return;
            }
            assert!(Instant::now() < deadline, "the engine did not answer");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Asks the engine to stop and waits until its process has exited.
    async fn stop_engine(&mut self) {
        let client = self.client().await;
        tokio::time::timeout(WAIT, client.shutdown_engine())
            .await
            .expect("shutdown timed out")
            .unwrap();
        let engine = self.engine.as_mut().unwrap();
        let deadline = Instant::now() + WAIT;
        while engine.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the engine did not stop");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.engine = None;
    }

    async fn create(&self, client: &Client, title: &str) -> Session {
        let new = NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: self.work.display().to_string(),
            title: Some(title.to_owned()),
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        };
        tokio::time::timeout(WAIT, client.create_session(new))
            .await
            .expect("creating timed out")
            .unwrap()
    }

    /// Runs the window with `--act=<steps>,quit` and returns its `ACT`
    /// lines; `None` when no window can be opened on this machine.
    async fn run_window(&mut self, run: &str, steps: &str) -> Option<Vec<String>> {
        let out = format!("window-{run}-stdout.txt");
        let err = format!("window-{run}-stderr.txt");
        let mut command = self.command(&window_exe());
        command
            .args(["--no-focus", "--offscreen", "--no-engine-start"])
            .arg(format!("--act={steps},quit"))
            .stdout(File::create(self.path(&out)).unwrap())
            .stderr(File::create(self.path(&err)).unwrap());
        self.windows.push(command.spawn().unwrap());
        let deadline = Instant::now() + WINDOW_RUN;
        let status = loop {
            let window = self.windows.last_mut().unwrap();
            if let Some(status) = window.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "window run {run} did not finish within {WINDOW_RUN:?}; it printed:\n{}\nstderr: {}",
                self.read(&out),
                self.read(&err)
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let stderr = self.read(&err);
        if !status.success() && stderr.contains(NO_WINDOW) {
            eprintln!("SKIPPED: no window can be opened here: {stderr}");
            return None;
        }
        assert!(
            status.success(),
            "window run {run} exited with {status}: {stderr}"
        );
        let lines: Vec<String> = self
            .read(&out)
            .lines()
            .filter(|line| line.starts_with("ACT "))
            .map(str::to_owned)
            .collect();
        assert!(
            lines.last().is_some_and(|line| line == "ACT done"),
            "window run {run} did not finish its steps: {lines:#?}"
        );
        Some(lines)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        for child in self.windows.iter_mut().chain(self.engine.as_mut()) {
            let _ = child.kill();
            let _ = child.wait();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = pids_named(&self.fake);
            if left.is_empty() || Instant::now() >= deadline {
                break;
            }
            left.into_iter().for_each(kill);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The line a step printed.
fn step<'a>(lines: &'a [String], name: &str) -> &'a str {
    let prefix = format!("ACT step={name} ");
    lines
        .iter()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no line for step {name}: {lines:#?}"))
}

/// The rows a `dump` step printed.
fn rows(lines: &[String]) -> Vec<&str> {
    lines
        .iter()
        .filter(|line| line.starts_with("ACT row "))
        .map(String::as_str)
        .collect()
}

async fn stored(client: &Client, id: &SessionId) -> Session {
    tokio::time::timeout(WAIT, client.session(id.clone()))
        .await
        .expect("reading timed out")
        .unwrap()
}

const RENAMED: &str = "Альфа после правки";

/// Pinned, renamed and archived, as the engine keeps it.
fn assert_kept(session: &Session) {
    assert!(session.pinned, "{session:?}");
    assert!(session.archived, "{session:?}");
    assert_eq!(session.custom_title.as_deref(), Some(RENAMED));
    assert_eq!(session.title, RENAMED);
}

/// The window, opened anew, shows the session in the archive as it was left.
async fn a_fresh_window_sees_it(env: &mut Env, run: &str) -> bool {
    let Some(lines) = env.run_window(run, "view:archived,first,dump").await else {
        return false;
    };
    let line = step(&lines, "first");
    assert!(
        line.contains(&format!("target=\"{RENAMED}\" pinned=true archived=true")),
        "{line}"
    );
    assert!(line.contains("view=archived"), "{line}");
    assert_eq!(
        rows(&lines),
        [format!(
            "ACT row title=\"{RENAMED}\" pinned=true archived=true waiting=false"
        )],
        "the archive holds just that session"
    );
    true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pin_rename_and_archive_from_the_panel_should_outlast_restarts() {
    let mut env = Env::new("outlast");
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha").await;
    let beta = env.create(&client, "Beta").await;

    let Some(lines) = env
        .run_window(
            "act",
            &format!("pick:Alpha,pin,rename:{RENAMED},archive,dump"),
        )
        .await
    else {
        return;
    };
    assert!(
        step(&lines, "pin").contains("outcome=ok target=\"Alpha\" pinned=true archived=false"),
        "{lines:#?}"
    );
    assert!(
        step(&lines, &format!("rename:{RENAMED}"))
            .contains(&format!("outcome=ok target=\"{RENAMED}\" pinned=true")),
        "{lines:#?}"
    );
    let archive = step(&lines, "archive");
    assert!(
        archive.contains(&format!(
            "outcome=ok target=\"{RENAMED}\" pinned=true archived=true"
        )),
        "{archive}"
    );
    assert!(
        archive.contains("selected=\"Beta\""),
        "the selection moved to the neighbour: {archive}"
    );
    assert_eq!(
        rows(&lines),
        ["ACT row title=\"Beta\" pinned=false archived=false waiting=false"],
        "the active view no longer shows the archived session"
    );
    assert_kept(&stored(&client, &alpha.id).await);
    let untouched = stored(&client, &beta.id).await;
    assert!(!untouched.pinned && !untouched.archived);

    // The window restarted, the engine the same.
    if !a_fresh_window_sees_it(&mut env, "after-window-restart").await {
        return;
    }

    // The engine restarted: the state is in its database.
    drop(client);
    env.stop_engine().await;
    env.start_engine().await;
    let client = env.client().await;
    assert_kept(&stored(&client, &alpha.id).await);
    if !a_fresh_window_sees_it(&mut env, "after-engine-restart").await {
        return;
    }

    // A session in the middle of a turn is not archived: the engine says
    // `conflict`, the window says why, and nothing changes.
    tokio::time::timeout(WAIT, client.send(beta.id.clone(), LONG_TURN, false))
        .await
        .expect("sending timed out")
        .unwrap();
    let deadline = Instant::now() + WAIT;
    while !matches!(
        stored(&client, &beta.id).await.state,
        SessionState::Waking | SessionState::Active
    ) {
        assert!(Instant::now() < deadline, "the turn did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let Some(lines) = env.run_window("conflict", "pick:Beta,archive").await else {
        return;
    };
    let refused = step(&lines, "archive");
    assert!(refused.contains("outcome=error:busy"), "{refused}");
    assert!(
        refused.contains("target=\"Beta\" pinned=false archived=false"),
        "{refused}"
    );
    assert!(refused.contains("message=\""), "{refused}");
    assert!(!stored(&client, &beta.id).await.archived);
}
