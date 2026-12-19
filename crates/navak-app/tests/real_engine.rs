//! End-to-end checks of the window against the real engine: the palette, the
//! focus ring, the MCP panel, the session's MCP profile, the resource panel,
//! a new Codex session, the changes panel (diff, comments, commit), the
//! files panel, the handoff of a session to Codex and a session's terminal.
//!
//! Real binaries only: the `navak-app` window driven by its scripted checks
//! (`--act`, `--palette-act`, `--panel-act`, `--switches-act`: the handlers and
//! key map its keys run), the `navak-engine` it connects to, the engine's fake
//! agent (`crates/navak-engine/examples/fake_agent.rs`) in place of `claude`,
//! `navak-sessions`' fake Codex (`crates/navak-sessions/examples/fake_codex.rs`)
//! in place of `codex` and `navak-mcp`'s fake MCP server
//! (`crates/navak-mcp/examples/fake_mcp.rs`).
//! Nothing spends a subscription. Each test has its own home, pipe, privately
//! named copies of the fakes and credential namespace, and never touches the
//! user's engine, sessions or processes; dropping its [`Env`] ends every
//! process it started, and only those.
//!
//! The window is started with `--no-focus --no-engine-start`. Where the test
//! acts on the engine while the window runs (killing an MCP server, putting a
//! session to sleep), it waits for a line the window printed first, and the
//! window waits for the outcome with an `until:` step.
//!
//! Every test ends with a `CHECK ok <name> …` line (`--nocapture` shows it).
//! The binaries come from the folder of the window binary, where
//! `cargo test --workspace` builds them.

#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking"
)]

#[path = "common/project.rs"]
mod project;

use std::fs::File;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_core::mcp::{ServerName, ServerState};
use navak_core::model::{
    AgentKind, NewSession, QueueItemId, QueueStatus, Session, SessionClass, SessionId, SessionState,
};
use navak_ipc::{Client, ClientConfig};

/// Upper bound for engine-side waits.
const WAIT: Duration = Duration::from_secs(30);
/// Upper bound for one window run: start, connect, steps, exit. A debug
/// build of the window is slow to show its first frame on a loaded machine.
const WINDOW_RUN: Duration = Duration::from_secs(180);
/// What `stderr` of the window says when no window can be opened here.
const NO_WINDOW: &str = "failed to open the window";

/// One window at a time across the tests of this file: each starts an
/// engine, agents and a debug window, and several at once only slow each
/// other into their time limits.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn window_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_navak-app"))
}

/// A file `cargo test --workspace` builds next to the window binary.
fn built(relative: &str) -> PathBuf {
    let path = window_exe().parent().unwrap().join(relative);
    assert!(
        path.is_file(),
        "{} is missing; run the tests with `cargo test --workspace` so the engine and the examples are built",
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

/// Fails the test when `work` does not finish within [`WAIT`].
async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, work)
        .await
        .unwrap_or_else(|_| panic!("timed out after {WAIT:?}: {what}"))
}

/// Polls `check` until it returns `Some`, for at most [`WAIT`].
async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {WAIT:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The value of `key` in a `key=value` line.
fn field<'l>(line: &'l str, key: &str) -> Option<&'l str> {
    line.split(' ')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

/// A window run under way.
struct Run {
    index: usize,
    name: String,
    /// The prefix of its check's lines: `PALETTE`, `PANEL`, `SWITCH`.
    prefix: &'static str,
}

/// Exercise the installed offline renderer through the engine without opening the desktop window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs navak-artifact-render.exe and artifact-lib beside the test engine"]
async fn rendered_document_pixels_match_the_masked_reference() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use navak_artifacts::{ArtifactKind, ArtifactStore, Limits};
    use navak_ipc::{ArtifactLibraryReply, ArtifactLibraryRequest, ArtifactPageTheme};

    let mut env = Env::new("artifact-mask-pixels");
    let store = ArtifactStore::open(env.path("data/artifacts"), Limits::default()).unwrap();
    let ids = [
        "Bearer fixture-render-only-0123456789\n\nPublic QA marker one",
        "Bearer ‹secret: bearer-token›\n\nPublic QA marker one",
        "Visible control instead of the masked label\n\nPublic QA marker one",
    ]
    .map(|source| {
        store
            .create("QA note", ArtifactKind::Markdown, source, None)
            .unwrap()
            .id
    });
    drop(store);
    env.start_engine().await;
    let client = env.client().await;
    let render = async |id| {
        let reply = client
            .artifact_library(ArtifactLibraryRequest::RenderPage {
                id,
                version: 1,
                index: 0,
                theme: Some(ArtifactPageTheme::Light),
            })
            .await
            .unwrap();
        let ArtifactLibraryReply::RenderedPage { base64, .. } = reply else {
            panic!("expected a rendered document");
        };
        let mut leases = std::fs::read_dir(env.path("data/artifacts/renderer-temp-v1")).unwrap();
        assert!(
            leases.all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("run-")),
            "the engine returned pixels before clearing the temporary renderer profile"
        );
        image::load_from_memory_with_format(
            &STANDARD.decode(base64).unwrap(),
            image::ImageFormat::Png,
        )
        .unwrap()
        .to_rgba8()
    };
    let [source, reference, control] = ids;
    let actual = render(source).await;
    let expected = render(reference).await;
    let changed = render(control).await;
    assert!(
        actual == expected,
        "rendered pixels must match the pre-masked reference"
    );
    assert!(
        actual != changed,
        "changing visible text must change the rendered pixels"
    );
}

/// One isolated installation; dropping it ends every process it started.
struct Env {
    home: tempfile::TempDir,
    pipe: String,
    id: String,
    fake: PathBuf,
    fake_mcp: Option<PathBuf>,
    /// The fake Codex the engine starts (`NAVAK_CODEX`), when asked for.
    fake_codex: Option<PathBuf>,
    _project: tempfile::TempDir,
    work: PathBuf,
    engine: Option<Child>,
    windows: Vec<Child>,
}

impl Env {
    fn new(name: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let id = unique();
        let fake = home.path().join(format!("fake-real-{name}-{id}.exe"));
        std::fs::copy(built("examples/fake_agent.exe"), &fake).unwrap();
        let project = project::visible_project();
        let work = project.path().join("work");
        let history = home.path().join("history");
        let config = home.path().join("config");
        for dir in [&work, &history, &config] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for name in ["claude-config", "codex-config"] {
            let dir = home.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("signed-in.fake"), "").unwrap();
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
        for folder in ["AppData/Roaming", "AppData/Local"] {
            std::fs::create_dir_all(home.path().join(folder)).unwrap();
        }
        Self {
            home,
            pipe: format!(r"\\.\pipe\navak-test-real-{name}-{id}"),
            id,
            fake,
            fake_mcp: None,
            fake_codex: None,
            _project: project,
            work,
            engine: None,
            windows: Vec::new(),
        }
    }

    /// Two servers, `alpha` and `beta`, both the fake MCP server; profile
    /// `one` holds `alpha`, profile `two` both.
    fn with_mcp(&mut self) {
        let fake = self
            .home
            .path()
            .join(format!("fake-mcp-real-{}.exe", self.id));
        std::fs::copy(built("examples/fake_mcp.exe"), &fake).unwrap();
        let server = |name: &str| {
            format!(
                "[[servers]]\nname = \"{name}\"\nidle_stop_seconds = 0\n\
                 [servers.transport]\ntype = \"stdio\"\ncommand = '{}'\n\n",
                fake.display()
            )
        };
        let text = format!(
            "{}{}[[profiles]]\nname = \"one\"\nservers = [\"alpha\"]\n\n\
             [[profiles]]\nname = \"two\"\nservers = [\"alpha\", \"beta\"]\n",
            server("alpha"),
            server("beta"),
        );
        std::fs::write(self.home.path().join("config").join("mcp.toml"), text).unwrap();
        self.fake_mcp = Some(fake);
    }

    /// The engine starts the fake Codex for Codex sessions.
    fn with_codex(&mut self) {
        let fake = self
            .home
            .path()
            .join(format!("fake-codex-real-{}.exe", self.id));
        std::fs::copy(built("examples/fake_codex.exe"), &fake).unwrap();
        self.fake_codex = Some(fake);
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
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("APPDATA", self.path("AppData/Roaming"))
            .env("LOCALAPPDATA", self.path("AppData/Local"))
            .env("NAVAK_TEST_TERMINAL_NO_PROFILE", "1")
            .env("NAVAK_HOME", self.home.path())
            .env("CLAUDE_CONFIG_DIR", self.path("claude-config"))
            .env("CODEX_HOME", self.path("codex-config"))
            .env("NAVAK_CODEX", self.path("missing-codex.exe"))
            .env(navak_ipc::PIPE_ENV, &self.pipe)
            .env(
                "NAVAK_SECRET_PREFIX",
                format!("NavakTest/real-{}/", self.id),
            )
            .env("NAVAK_AUTOSTART_VALUE", format!("NavakTest-{}", self.id));
        if let Some(codex) = &self.fake_codex {
            command.env("NAVAK_CODEX", codex);
        }
        command
    }

    async fn try_client(&self) -> Result<Client, navak_ipc::ClientError> {
        let mut config = ClientConfig::new("navak-real-e2e", "0");
        config.pipe_name.clone_from(&self.pipe);
        config.connect_timeout = Duration::from_secs(5);
        Client::connect_with(config).await
    }

    async fn client(&self) -> Client {
        within("connecting", self.try_client()).await.unwrap()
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
        within("shutdown", client.shutdown_engine()).await.unwrap();
        let engine = self.engine.as_mut().unwrap();
        let deadline = Instant::now() + WAIT;
        while engine.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the engine did not stop");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.engine = None;
    }

    async fn create(&self, client: &Client, title: &str, profile: Option<&str>) -> Session {
        let new = NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: self.work.display().to_string(),
            title: Some(title.to_owned()),
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: profile.map(str::to_owned),
        };
        within("creating", client.create_session(new))
            .await
            .unwrap()
    }

    /// Sends `text` and waits until the agent answered it and is idle.
    async fn send_and_wait(&self, client: &Client, session: &SessionId, text: &str) {
        let item = within("sending", client.send(session.clone(), text, false))
            .await
            .unwrap();
        wait_item(client, session, item.id, QueueStatus::Done).await;
        wait_state(client, session, SessionState::Idle).await;
    }

    /// Lines the fake agents wrote, without their pid prefix.
    fn fake_log(&self) -> Vec<String> {
        std::fs::read_to_string(self.fake.with_extension("log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, rest)| rest.to_owned()))
            .collect()
    }

    fn agent_starts(&self) -> usize {
        self.fake_log()
            .iter()
            .filter(|line| line.starts_with("start "))
            .count()
    }

    /// The servers each agent start was given, in start order.
    fn mcp_servers_per_start(&self) -> Vec<Vec<String>> {
        self.fake_log()
            .iter()
            .filter_map(|line| line.strip_prefix("mcp-config "))
            .map(|text| {
                let value: serde_json::Value = serde_json::from_str(text).unwrap();
                value["mcpServers"]
                    .as_object()
                    .map(|servers| servers.keys().cloned().collect())
                    .unwrap_or_default()
            })
            .collect()
    }

    /// Starts the window with `args` (after `--no-focus --no-engine-start`).
    fn start_window(&mut self, name: &str, prefix: &'static str, args: &[String]) -> Run {
        let mut command = self.command(&window_exe());
        command
            .args(["--no-focus", "--offscreen", "--no-engine-start"])
            .args(args)
            .stdout(File::create(self.path(&format!("window-{name}-stdout.txt"))).unwrap())
            .stderr(File::create(self.path(&format!("window-{name}-stderr.txt"))).unwrap());
        self.windows.push(command.spawn().unwrap());
        Run {
            index: self.windows.len() - 1,
            name: name.to_owned(),
            prefix,
        }
    }

    fn output(&self, run: &Run) -> String {
        self.read(&format!("window-{}-stdout.txt", run.name))
    }

    fn errors(&self, run: &Run) -> String {
        self.read(&format!("window-{}-stderr.txt", run.name))
    }

    /// `None` when no window can be opened on this machine; panics when the
    /// window ended otherwise.
    fn ended(&mut self, run: &Run) -> Option<Option<std::process::ExitStatus>> {
        let status = self.windows[run.index].try_wait().unwrap();
        if let Some(status) = status
            && !status.success()
            && self.errors(run).contains(NO_WINDOW)
        {
            eprintln!(
                "SKIPPED: no window can be opened here: {}",
                self.errors(run)
            );
            return None;
        }
        Some(status)
    }

    /// Waits until the window printed a check line holding every one of
    /// `parts`; returns it. `None` when no window can be opened here.
    async fn wait_line(&mut self, run: &Run, parts: &[&str]) -> Option<String> {
        let deadline = Instant::now() + WINDOW_RUN;
        loop {
            let found = self
                .output(run)
                .lines()
                .filter(|line| line.starts_with(run.prefix))
                .find(|line| parts.iter().all(|part| line.contains(part)))
                .map(str::to_owned);
            if let Some(line) = found {
                return Some(line);
            }
            if let Some(status) = self.ended(run)? {
                panic!(
                    "window run {} exited with {status} before printing {parts:?}:\n{}\nstderr: {}",
                    run.name,
                    self.output(run),
                    self.errors(run)
                );
            }
            assert!(
                Instant::now() < deadline,
                "window run {} printed no line with {parts:?} within {WINDOW_RUN:?}:\n{}\nstderr: {}",
                run.name,
                self.output(run),
                self.errors(run)
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits for the window to end its steps and exit; returns its check
    /// lines, after checking that every expectation held. `None` when no
    /// window can be opened here.
    async fn finish(&mut self, run: &Run) -> Option<Vec<String>> {
        let deadline = Instant::now() + WINDOW_RUN;
        let status = loop {
            if let Some(status) = self.ended(run)? {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "window run {} did not finish within {WINDOW_RUN:?}:\n{}\nstderr: {}",
                run.name,
                self.output(run),
                self.errors(run)
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let output = self.output(run);
        assert!(
            status.success(),
            "window run {} exited with {status}:\n{output}\nstderr: {}",
            run.name,
            self.errors(run)
        );
        let lines: Vec<String> = output
            .lines()
            .filter(|line| line.starts_with(run.prefix))
            .map(str::to_owned)
            .collect();
        let done = format!("{} done", run.prefix);
        let passed = format!("{} failed=0", run.prefix);
        assert!(
            lines.contains(&done) && lines.contains(&passed),
            "window run {} missed expectations or did not finish its steps:\n{}",
            run.name,
            lines.join("\n")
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
            let mut left = pids_named(&self.fake);
            if let Some(fake_mcp) = &self.fake_mcp {
                left.extend(pids_named(fake_mcp));
            }
            if let Some(fake_codex) = &self.fake_codex {
                left.extend(pids_named(fake_codex));
            }
            if left.is_empty() || Instant::now() >= deadline {
                break;
            }
            left.into_iter().for_each(kill);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

async fn stored(client: &Client, id: &SessionId) -> Session {
    within("reading the session", client.session(id.clone()))
        .await
        .unwrap()
}

async fn wait_state(client: &Client, id: &SessionId, state: SessionState) -> Session {
    eventually(&format!("the session to be {state:?}"), || async {
        let found = stored(client, id).await;
        (found.state == state).then_some(found)
    })
    .await
}

async fn wait_item(client: &Client, session: &SessionId, id: QueueItemId, status: QueueStatus) {
    eventually(&format!("message #{} to be {status:?}", id.0), || async {
        within("reading the queue", client.queue(session.clone()))
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.id == id)
            .is_some_and(|item| item.status == status)
            .then_some(())
    })
    .await;
}

/// The root process of the session's agent, as the engine reports it.
async fn agent_pid(client: &Client, session: &SessionId) -> Option<u32> {
    within("reading resources", client.resources())
        .await
        .unwrap()
        .sessions
        .into_iter()
        .find(|s| &s.session_id == session)
        .and_then(|s| s.processes.first().map(|p| p.pid))
}

fn server(name: &str) -> ServerName {
    ServerName::new(name).unwrap()
}

async fn server_status(client: &Client, name: &str) -> navak_core::mcp::ServerStatus {
    within("reading mcp.status", client.mcp_status())
        .await
        .unwrap()
        .servers
        .into_iter()
        .find(|s| s.name.as_str() == name)
        .unwrap()
}

/// "MCP healthy/total" the way the status bar counts it, from `mcp.status`.
async fn engine_summary(client: &Client) -> String {
    let status = within("reading mcp.status", client.mcp_status())
        .await
        .unwrap();
    let healthy = status
        .servers
        .iter()
        .filter(|s| !matches!(s.state, ServerState::Failed | ServerState::Backoff))
        .count();
    format!("{healthy}/{}", status.servers.len())
}

/// The steps of a chain, joined.
fn chain(steps: &[&str]) -> String {
    steps.join(",")
}

/// PLAN: «Окно. Сессии и контекстные команды в палитре». A session chosen in
/// the palette is opened, "pin" from the palette pins the selected one, and
/// the pin outlasts a restart of the window and one of the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_from_the_palette_should_outlast_window_and_engine_restarts() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("palette");
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", None).await;
    let beta = env.create(&client, "Beta", None).await;

    let steps = chain(&[
        "until:palette=closed",
        // To the session, from the palette.
        "focus:field",
        "key:ctrl-k",
        "until:palette=open",
        "type:@Beta",
        "wait:10",
        "session:Beta",
        "until:palette=closed",
        "expect:focus=field",
        &format!("expect:selected={}", beta.id.as_str().to_lowercase()),
        "expect:pinned=false",
        "dump",
        // An action on the selected session, from the palette.
        "key:ctrl-shift-p",
        "until:palette=open",
        // Picked from the whole list: a typed query would depend on the
        // interface language of the machine the test runs on.
        "pick:sidebar::TogglePin",
        "until:pinned=true",
        &format!("expect:selected={}", beta.id.as_str().to_lowercase()),
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "pin",
        "PALETTE",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--palette-act={steps}"),
        ],
    );
    let Some(lines) = env.finish(&run).await else {
        return;
    };
    assert!(
        lines.iter().any(|l| l.contains("last=sidebar::togglepin")),
        "{lines:#?}"
    );
    let pinned = stored(&client, &beta.id).await;
    assert!(pinned.pinned, "the engine keeps no pin: {pinned:?}");
    assert!(
        !stored(&client, &alpha.id).await.pinned,
        "the other session was pinned"
    );

    // A fresh window, then a fresh engine and window: the session shows pinned.
    let reopen = chain(&[
        "until:palette=closed",
        "key:ctrl-k",
        "until:palette=open",
        "type:@Beta",
        "wait:10",
        "session:Beta",
        "until:palette=closed",
        &format!("expect:selected={}", beta.id.as_str().to_lowercase()),
        "expect:pinned=true",
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "after-window-restart",
        "PALETTE",
        &[format!("--palette-act={reopen}")],
    );
    let Some(_) = env.finish(&run).await else {
        return;
    };
    drop(client);
    env.stop_engine().await;
    env.start_engine().await;
    let client = env.client().await;
    assert!(stored(&client, &beta.id).await.pinned);
    let run = env.start_window(
        "after-engine-restart",
        "PALETTE",
        &[format!("--palette-act={reopen}")],
    );
    let Some(_) = env.finish(&run).await else {
        return;
    };
    println!("CHECK ok palette pin=engine,window-restart,engine-restart");
}

/// PLAN: «Окно. Полный обход клавишами». `F6` goes round the window (list,
/// feed, field, right-hand panel when open, status bar) and back, and
/// `Shift+F6` the other way, with a real engine and an open session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_focus_ring_should_go_round_and_back_on_the_real_engine() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("ring");
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", None).await;
    env.send_and_wait(&client, &alpha.id, "hello").await;

    let steps = chain(&[
        "until:palette=closed",
        "focus:panel",
        "expect:focus=panel",
        "dump",
        // Without the right-hand panel: four stops, forwards and back.
        "key:f6",
        "expect:focus=feed",
        "key:f6",
        "expect:focus=field",
        "key:f6",
        "expect:focus=status",
        "key:f6",
        "expect:focus=panel",
        "key:shift-f6",
        "expect:focus=status",
        "key:shift-f6",
        "expect:focus=field",
        "key:shift-f6",
        "expect:focus=feed",
        "key:shift-f6",
        "expect:focus=panel",
        // With it: five stops.
        "key:ctrl-alt-b",
        "until:side=open",
        "expect:focus=side",
        "focus:panel",
        "key:f6",
        "expect:focus=feed",
        "key:f6",
        "expect:focus=field",
        "key:f6",
        "expect:focus=side",
        "key:f6",
        "expect:focus=status",
        "key:f6",
        "expect:focus=panel",
        "key:shift-f6",
        "expect:focus=status",
        "key:shift-f6",
        "expect:focus=side",
        "key:shift-f6",
        "expect:focus=field",
        "key:shift-f6",
        "expect:focus=feed",
        "key:shift-f6",
        "expect:focus=panel",
        // The palette and the keys screen from a stop give focus back to it.
        "key:f6",
        "key:ctrl-k",
        "until:palette=open",
        "key:escape",
        "until:palette=closed",
        "expect:focus=feed",
        "key:ctrl-/",
        "until:keys=open",
        "key:escape",
        "until:keys=closed",
        "expect:focus=feed",
        "key:ctrl-alt-b",
        "until:side=closed",
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "ring",
        "PALETTE",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--palette-act={steps}"),
        ],
    );
    let Some(lines) = env.finish(&run).await else {
        return;
    };
    let stops = lines
        .iter()
        .filter(|l| l.contains("step=Key(\"f6\")"))
        .count()
        + lines
            .iter()
            .filter(|l| l.contains("step=Key(\"shift-f6\")"))
            .count();
    println!("CHECK ok ring presses={stops}");
}

/// PLAN: «Окно. Перезапуск сквозняком» and the "MCP n/m" of «Окно. Профили и
/// строка состояния». A killed server shows `backoff` with its countdown and
/// comes back to `running`; "Restart" in the panel runs `mcp.restart` and
/// ends in `running`; the status bar count follows `mcp.status`; the session's
/// agent is neither restarted nor given a new configuration.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_server_should_back_off_and_return_and_restart_from_the_panel() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("mcp");
    env.with_mcp();
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", None).await;
    env.send_and_wait(&client, &alpha.id, "hello").await;
    let agent = agent_pid(&client, &alpha.id)
        .await
        .expect("an agent process");
    within("starting alpha", client.mcp_restart(server("alpha")))
        .await
        .unwrap();
    let first = eventually("alpha to run", || async {
        let status = server_status(&client, "alpha").await;
        (status.state == ServerState::Running)
            .then_some(status)
            .and_then(|status| status.pid.map(|pid| (pid, status.restarts)))
    })
    .await;
    assert_eq!(engine_summary(&client).await, "2/2");

    let steps = chain(&[
        "until:mcp=ready",
        "expect:summary=2/2",
        "dump",
        "key:ctrl-alt-m",
        "until:open=mcp",
        "server:alpha",
        "until:state=running",
        "dump",
        // The test kills the server's process here.
        // The one-second countdown may last just one rendered frame.
        // Check its state and server count together on the captured line below.
        "until:countdown=1",
        "dump",
        "until:state=running",
        "expect:summary=2/2",
        "dump",
        // "Restart" from the keyboard.
        // A restart of the fake server is over within a frame or two, so
        // only its outcome is waited for.
        "key:r",
        "until:outcome=done(restart)",
        "until:state=running",
        "expect:summary=2/2",
        "dump",
        "key:escape",
        "until:open=-",
        "quit",
    ]);
    let run = env.start_window(
        "mcp",
        "PANEL",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--panel-act={steps}"),
        ],
    );
    let Some(_) = env
        .wait_line(
            &run,
            &["step=Dump", "open=mcp", "server=alpha", "state=running"],
        )
        .await
    else {
        return;
    };
    kill(first.0);
    let Some(lines) = env.finish(&run).await else {
        return;
    };
    let countdown = lines
        .iter()
        .find(|l| l.contains("until(countdown=1)"))
        .expect("the countdown line");
    assert_eq!(field(countdown, "state"), Some("backoff"), "{countdown}");
    assert_eq!(field(countdown, "summary"), Some("1/2"), "{countdown}");
    assert_eq!(field(countdown, "server"), Some("alpha"), "{countdown}");

    let after = server_status(&client, "alpha").await;
    assert_eq!(after.state, ServerState::Running, "{after:?}");
    assert!(
        after.restarts >= first.1 + 2 && after.pid.is_some_and(|pid| pid != first.0),
        "a return after the crash and a restart from the panel: {after:?}, first {first:?}"
    );
    let last = lines
        .iter()
        .rev()
        .find(|l| field(l, "summary").is_some_and(|s| s != "-"))
        .unwrap();
    assert_eq!(
        field(last, "summary").map(str::to_owned),
        Some(engine_summary(&client).await),
        "the status bar count differs from mcp.status: {last}"
    );
    // The session did not reconnect: same agent, started once, one configuration.
    assert_eq!(agent_pid(&client, &alpha.id).await, Some(agent));
    assert_eq!(env.agent_starts(), 1, "{:#?}", env.fake_log());
    assert_eq!(env.mcp_servers_per_start().len(), 1);
    println!(
        "CHECK ok mcp backoff=seen countdown=1 restarts={} summary={}",
        after.restarts,
        field(last, "summary").unwrap_or("-")
    );
}

/// PLAN: «Профиль MCP у сессии» and «Окно. Профили и строка состояния». The
/// profile chosen in the window goes to the engine through
/// `sessions.configure`, the switch says it applies on waking, and after a
/// sleep and a wake the agent gets the other set of servers; the note goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_profile_should_reach_the_agent_after_sleep_and_wake() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("profile");
    env.with_mcp();
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", Some("one")).await;
    env.send_and_wait(&client, &alpha.id, "hello").await;
    assert_eq!(env.mcp_servers_per_start(), [vec!["alpha".to_owned()]]);

    let steps = chain(&[
        "until:mcp=one",
        "focus",
        "key:ctrl-shift-s",
        "until:menu=mcp",
        "row:mcp:two",
        "key:enter",
        "until:mcp=two",
        "expect:note_mcp=OnWake",
        "dump",
        // The test puts the session to sleep and wakes it here.
        "until:note_mcp=-",
        "expect:mcp=two",
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "profile",
        "SWITCH",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--switches-act={steps}"),
        ],
    );
    let Some(_) = env
        .wait_line(&run, &["step=Dump", "mcp=two", "note_mcp=OnWake"])
        .await
    else {
        return;
    };
    let changed = stored(&client, &alpha.id).await;
    assert_eq!(changed.mcp_profile.as_deref(), Some("two"));
    assert_eq!(
        env.agent_starts(),
        1,
        "the profile change restarted the agent"
    );

    within("sleeping", client.sleep(alpha.id.clone()))
        .await
        .unwrap();
    wait_state(&client, &alpha.id, SessionState::Asleep).await;
    env.send_and_wait(&client, &alpha.id, "after").await;
    let Some(_) = env.finish(&run).await else {
        return;
    };
    assert_eq!(
        env.mcp_servers_per_start(),
        [
            vec!["alpha".to_owned()],
            vec!["alpha".to_owned(), "beta".to_owned()]
        ],
        "the agent after waking did not get profile two"
    );
    println!("CHECK ok profile before=one after=two servers=alpha,beta");
}

/// PLAN M5, «Адаптер Codex», 1.8. `Ctrl+N` lists the agents, Codex is
/// chosen by its id (the interface language of the machine does not
/// matter), then the project folder; the window opens the new Codex
/// session, its list row and header carry Codex's mark, its switches offer
/// the three presets and no MCP profile, and `full-access` takes a second
/// press before the engine stores it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_session_should_be_created_from_the_window_and_take_a_preset() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("codex");
    env.with_codex();
    env.start_engine().await;
    let client = env.client().await;
    // A Claude session gives the work folder its project.
    let alpha = env.create(&client, "Alpha", None).await;

    let palette = chain(&[
        "until:palette=closed",
        "key:ctrl-n",
        "until:picker=new-session-agents",
        "expect:new_session=agent",
        "dump",
        "pick:agent:codex",
        "until:picker=new-session-folders",
        "expect:new_session=folder:codex",
        "dump",
        "pick:folder",
        "until:palette=closed",
        "until:agent=codex",
        "expect:new_session=closed",
        "dump",
    ]);
    let switches = chain(&[
        "until:agent=codex",
        "expect:mode=auto",
        "expect:shown=3",
        "expect:full_access=false",
        "dump",
        "focus",
        "key:ctrl-shift-m",
        "until:menu=mode",
        "expect:rows=read-only/auto*/full-access",
        "dump",
        "row:full-access",
        "key:enter",
        "expect:armed=true",
        "expect:pending=-",
        "dump",
        "key:enter",
        "until:mode=full-access",
        "until:pending=-",
        "expect:full_access=true",
        "dump",
        // Codex has no MCP profile switch: its key opens nothing.
        "key:ctrl-shift-s",
        "expect:menu=-",
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "codex",
        "SWITCH",
        &[
            format!("--palette-act={palette}"),
            format!("--switches-act={switches}"),
        ],
    );
    let Some(_) = env.finish(&run).await else {
        return;
    };
    let output = env.output(&run);
    assert!(
        output.lines().any(|l| l == "PALETTE failed=0")
            && output.lines().any(|l| l == "PALETTE done"),
        "the palette's steps missed:\n{output}"
    );
    let every: navak_ipc::ListSessions = serde_json::from_str("{}").unwrap();
    let sessions = within("listing", client.list_sessions(every))
        .await
        .unwrap()
        .sessions;
    let codex: Vec<&Session> = sessions
        .iter()
        .filter(|s| s.agent == AgentKind::Codex)
        .collect();
    assert_eq!(codex.len(), 1, "{sessions:#?}");
    let codex = codex[0];
    assert_eq!(
        std::path::Path::new(&codex.cwd),
        env.work.as_path(),
        "created in another folder"
    );
    assert_eq!(codex.permission_mode.as_deref(), Some("full-access"));
    assert!(output.contains(&format!("selected={}", codex.id.as_str().to_lowercase())));
    assert_ne!(codex.id, alpha.id);
    println!("CHECK ok codex agent=codex folder=work preset=full-access second_press=true");
}

/// PLAN M5, «Общий интерфейс агента», 2.6. A command the fake Codex ran
/// (approved here through the engine) shows in the window's feed as a
/// command card with its command line: the summary goes by the engine's
/// tool kind, not by Codex's item name `commandExecution`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_command_should_show_as_a_command_card_in_the_feed() {
    use navak_core::request::{RequestAnswer, RequestDecision};

    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("codex-feed");
    env.with_codex();
    env.start_engine().await;
    let client = env.client().await;
    let new = NewSession {
        provider: None,
        agent: AgentKind::Codex,
        cwd: env.work.display().to_string(),
        title: Some("Gamma".to_owned()),
        class: SessionClass::Interactive,
        model: None,
        effort: None,
        permission_mode: None,
        mcp_profile: None,
    };
    let session = within("creating", client.create_session(new))
        .await
        .unwrap();
    // `ask`: the fake asks to run `echo hi` and runs it once allowed.
    let item = within("sending", client.send(session.id.clone(), "ask", false))
        .await
        .unwrap();
    let request = eventually("the command's approval request", || async {
        client
            .requests(Some(session.id.clone()))
            .await
            .ok()?
            .into_iter()
            .next()
    })
    .await;
    within(
        "allowing",
        client.answer_request(request.id, RequestAnswer::new(RequestDecision::AllowOnce)),
    )
    .await
    .unwrap();
    wait_item(&client, &session.id, item.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;

    let run = env.start_window(
        "codex-feed",
        "FEED",
        &[
            "--act=pick:Gamma".to_owned(),
            "--feed-act=until:command,dump,quit".to_owned(),
        ],
    );
    let Some(line) = env.wait_line(&run, &["FEED step=Dump"]).await else {
        return;
    };
    let tools = field(&line, "tools").unwrap_or_default();
    assert!(
        tools.split('|').any(|tool| tool == "command:echo_hi"),
        "no command card for `echo hi`: {line}"
    );
    println!("CHECK ok codex-feed tools={tools}");
}

/// PLAN: «Окно. Сквозной тест» of the resource panel. "Kill" on a session in
/// the panel ends its agent; the window keeps answering, the list drops the
/// session's processes, and the engine keeps the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_from_the_resource_panel_should_end_the_agent_and_keep_the_window_going() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("kill");
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", None).await;
    env.send_and_wait(&client, &alpha.id, "hello").await;
    let agent = agent_pid(&client, &alpha.id)
        .await
        .expect("an agent process");
    assert!(pids_named(&env.fake).contains(&agent));

    let steps = chain(&[
        "until:mcp=ready",
        "key:ctrl-alt-u",
        "until:open=resources",
        "until:sessions=1",
        "session",
        &format!("expect:group=session:{}", alpha.id.as_str().to_lowercase()),
        "dump",
        "key:delete",
        "until:confirming=true",
        "expect:confirm_on=cancel",
        "dump",
        "key:tab",
        "expect:confirm_on=kill",
        "dump",
        "key:enter",
        "until:res_outcome=killed(killed)",
        "until:sessions=0",
        "dump",
        // The window still answers: the order changes on the next key.
        "key:o",
        "expect:sort=cpu",
        "dump",
        "key:escape",
        "until:open=-",
        "quit",
    ]);
    let run = env.start_window(
        "kill",
        "PANEL",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--panel-act={steps}"),
        ],
    );
    let Some(_) = env.finish(&run).await else {
        return;
    };
    eventually("the agent process to end", || async {
        (!pids_named(&env.fake).contains(&agent)).then_some(())
    })
    .await;
    let after = stored(&client, &alpha.id).await;
    assert!(!after.state.has_process(), "{after:?}");
    assert_eq!(agent_pid(&client, &alpha.id).await, None);
    println!("CHECK ok kill agent={agent} state={:?}", after.state);
}

/// Runs git in `dir` with a configuration of its own; panics when it fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = navak_win::spawn::command("git")
        .args(["-c", "core.autocrlf=false", "-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// PLAN 6.5 and 9.4, «сквозной сценарий». The agent edits a file of a
/// repository; from the changes panel the owner accepts the hunk, comments
/// on a line and sends the comment, then commits from the git tab. The
/// hunk is in the index with the engine's "accepted" mark, the agent got
/// the comment as one message naming the file and line, and the
/// repository has the commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hunk_should_be_accepted_commented_and_committed_from_the_changes_panel() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("changes");
    let work = env.work.clone();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["config", "user.name", "Navak Test"]);
    git(&work, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(work.join("a.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
    git(&work, &["add", "a.txt"]);
    git(&work, &["commit", "-q", "-m", "start"]);
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", None).await;
    env.send_and_wait(&client, &alpha.id, "append:a.txt:six")
        .await;
    assert!(git(&work, &["status", "--porcelain"]).contains("a.txt"));

    let steps = chain(&[
        "key:ctrl-alt-d",
        "until:files=1",
        "expect:open=diff",
        "expect:focus=diff",
        "dump",
        // The cursor stands on the hunk's header: accept it.
        "key:a",
        "until:files=0",
        "key:s",
        "until:files=1",
        "expect:target=staged",
        "key:down",
        "expect:mark=accepted",
        "dump",
        // The added line is the last of the hunk.
        "key:down",
        "key:down",
        "key:down",
        "expect:row=added",
        "dump",
        "key:c",
        "expect:composing=true",
        "dump",
        "comment:please rename this line",
        "until:comments=1",
        "key:ctrl-enter",
        "until:notice=sent",
        "expect:comments=0",
        "dump",
        "key:ctrl-alt-c",
        "until:open=git",
        "until:staged=true",
        "message:test: commit from the panel",
        "key:ctrl-enter",
        "until:notice=committed",
        "until:staged=false",
        "dump",
        "key:ctrl-alt-c",
        "until:open=-",
        "quit",
    ]);
    let run = env.start_window(
        "changes",
        "CHANGES",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--changes-act={steps}"),
        ],
    );
    let Some(_) = env.finish(&run).await else {
        return;
    };
    let log = git(&work, &["log", "--format=%s", "-n", "2"]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        ["test: commit from the panel", "start"]
    );
    assert_eq!(git(&work, &["status", "--porcelain"]).trim(), "");
    let comment = eventually("the comment to reach the agent", || async {
        env.fake_log()
            .into_iter()
            .find(|line| line.starts_with("user ") && line.contains("please rename this line"))
    })
    .await;
    assert!(comment.contains("a.txt:6"), "{comment}");
    assert!(comment.contains("> six"), "{comment}");
    println!("CHECK ok changes hunk=accepted comment=a.txt:6 commit=made");
}

/// PLAN M5, 7.4, «сквозной сценарий». The files panel of a session in a
/// repository: the folder is listed and watched, a directory found by the
/// quick search opens and is watched, a file opens in the viewer with its
/// lines, a file created by someone else appears in the open directory, and
/// closing the directory and the panel ends the watches.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_files_panel_should_list_open_show_and_follow_a_new_file() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("files");
    let work = env.work.clone();
    git(&work, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::create_dir_all(work.join("target")).unwrap();
    std::fs::write(
        work.join("src").join("main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    std::fs::write(work.join("README.md"), "# Work\n").unwrap();
    std::fs::write(work.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(work.join("target").join("out.bin"), [0u8, 1, 2]).unwrap();
    env.start_engine().await;
    let client = env.client().await;
    env.create(&client, "Alpha", None).await;

    let steps = chain(&[
        "key:ctrl-alt-e",
        "until:has=src",
        "expect:open=tree",
        "expect:focus=tree",
        "expect:watched=1",
        "expect:git=true",
        "dump",
        "search:src",
        "expect:name=src",
        "key:right",
        "until:has=main.rs",
        "expect:watched=2",
        "dump",
        "key:down",
        "expect:name=main.rs",
        "key:enter",
        "until:viewer=text",
        "expect:lines=3",
        "expect:focus=viewer",
        "dump",
        "key:escape",
        "expect:open=tree",
        "expect:focus=tree",
        "say:watching",
        "until:has=new.txt",
        "dump",
        "key:left",
        "expect:name=src",
        "key:left",
        "expect:watched=1",
        "dump",
        "key:ctrl-alt-e",
        "expect:open=-",
        "expect:watched=0",
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "files",
        "FILES",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--files-act={steps}"),
        ],
    );
    let Some(_) = env.wait_line(&run, &["FILES say=watching"]).await else {
        return;
    };
    // Someone else writes into the open directory.
    std::fs::write(work.join("src").join("new.txt"), "fresh\n").unwrap();
    let Some(lines) = env.finish(&run).await else {
        return;
    };
    let seen = lines
        .iter()
        .find(|line| line.contains("until(has=new.txt)"))
        .cloned()
        .unwrap_or_default();
    assert!(seen.contains("new.txt"), "{lines:#?}");
    println!("CHECK ok files tree=listed dir=watched viewer=lines:3 new=new.txt unwatched=all");
}

/// PLAN M5, 4.3, «сквозной сценарий». A Claude session is handed over to
/// the fake Codex from the window: the palette's agents, the engine's
/// summary in the dialog, an edit, «Hand over» pressed and pressed again;
/// one Codex session appears, taken over from the first, the window opens
/// it, and its header names the session it came from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_should_be_handed_over_to_codex_once_from_the_window() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("handoff");
    env.with_codex();
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", None).await;
    env.send_and_wait(&client, &alpha.id, "hello there").await;

    let steps = chain(&[
        "key:ctrl-alt-t",
        "until:step=agent",
        "agent:codex",
        "until:step=preview",
        "expect:problem=-",
        "dump",
        "edit:_continue_from_the_summary",
        "confirm",
        "twice",
        "until:step=closed",
        "until:front_agent=codex",
        "until:from=Alpha",
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "handoff",
        "HANDOFF",
        &[
            "--act=pick:Alpha".to_owned(),
            format!("--handoff-act={steps}"),
        ],
    );
    let Some(_) = env.finish(&run).await else {
        return;
    };
    let every: navak_ipc::ListSessions = serde_json::from_str("{}").unwrap();
    let sessions = within("listing", client.list_sessions(every))
        .await
        .unwrap()
        .sessions;
    let codex: Vec<&Session> = sessions
        .iter()
        .filter(|s| s.agent == AgentKind::Codex)
        .collect();
    assert_eq!(
        codex.len(),
        1,
        "one Codex session, whatever the presses: {sessions:#?}"
    );
    let codex = stored(&client, &codex[0].id).await;
    assert_eq!(codex.handoff_from.as_ref(), Some(&alpha.id));
    assert_eq!(
        std::path::Path::new(&codex.cwd),
        env.work.as_path(),
        "handed over into another folder"
    );
    let queue = within("the queue", client.queue(codex.id.clone()))
        .await
        .unwrap();
    assert_eq!(queue.len(), 1, "the summary is queued once: {queue:#?}");
    assert!(
        queue[0].text.contains("_continue_from_the_summary"),
        "the edited text did not go: {:?}",
        queue[0].text.chars().take(200).collect::<String>()
    );
    println!(
        "CHECK ok handoff from=claude to=codex sessions=1 handoff_from={}",
        alpha.id.as_str()
    );
}

/// PLAN M5, 8.5, «сквозной сценарий». A terminal of a session from the
/// window: the panel opens with a shell, a `cmd` terminal opens beside it,
/// a command typed through the window's keys runs and its output shows, the
/// size follows the panel's, and closing the terminal kills it while the
/// other one lives on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_terminal_should_open_run_a_command_resize_and_close_from_the_window() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut env = Env::new("term");
    env.start_engine().await;
    let client = env.client().await;
    let alpha = env.create(&client, "Alpha", None).await;

    let steps = chain(&[
        "key:ctrl-`",
        "until:tabs=1",
        "until:based=true",
        "expect:focus=grid",
        "expect:open=true",
        "dump",
        "new:cmd",
        "until:shell=cmd",
        "until:based=true",
        "expect:tabs=2",
        // `^-` is a plain `-` to cmd: the output differs from what was typed.
        "type:echo+navak^-term^-ok",
        "key:enter",
        "until:has=navak-term-ok",
        "dump",
        "resize:100x30",
        "until:cols=100",
        "expect:rows=30",
        "dump",
        "key:ctrl-shift-w",
        "until:tabs=1",
        "until:based=true",
        "expect:shell=powershell",
        "dump",
        "key:ctrl-`",
        "expect:open=false",
        "dump",
        "quit",
    ]);
    let run = env.start_window(
        "term",
        "TERM",
        &["--act=pick:Alpha".to_owned(), format!("--term-act={steps}")],
    );
    let Some(lines) = env.finish(&run).await else {
        return;
    };
    let listed = within("the terminals", client.terminals(Some(alpha.id.clone())))
        .await
        .unwrap();
    assert_eq!(
        listed.terminals.len(),
        1,
        "the closed terminal is gone, the hidden one lives: {listed:?}"
    );
    assert!(
        listed
            .terminals
            .iter()
            .all(|terminal| terminal.shell != navak_ipc::TerminalShell::Cmd),
        "{listed:?}"
    );
    let seen = lines
        .iter()
        .find(|line| line.contains("until(has=navak-term-ok)"))
        .cloned()
        .unwrap_or_default();
    assert!(seen.contains("shell=cmd"), "{lines:#?}");
    println!("CHECK ok term open=powershell,cmd echo=seen resize=100x30 close=killed hidden=alive");
}
