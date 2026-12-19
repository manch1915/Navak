//! A test environment for the engine: an isolated home, a unique pipe, and a
//! private copy of the fake agent, so tests never touch the user's data, pipe
//! or running engine, and never see each other's processes.

#![allow(dead_code, reason = "not every test file uses every helper")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use std::fs::File;
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_core::model::{
    AgentKind, NewSession, QueueItem, QueueItemId, QueueStatus, Session, SessionClass, SessionId,
    SessionState,
};
use navak_ipc::{Client, ClientConfig, Event, EventStream};

/// Upper bound for waits; passing runs return as soon as the condition holds.
pub(crate) const WAIT: Duration = Duration::from_secs(30);

/// The engine binary under test.
pub(crate) fn engine_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_navak-engine"))
}

/// The `navak` CLI, built by `cargo test --workspace` next to the engine.
pub(crate) fn cli_exe() -> PathBuf {
    let cli = engine_exe().with_file_name("navak.exe");
    if let Err(problem) = checked_cli(&cli, &cli_sources()) {
        panic!("{problem}");
    }
    cli
}

/// The source folders the CLI is built from.
pub(crate) fn cli_sources() -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    ["navak-cli", "navak-ipc", "navak-core"]
        .iter()
        .map(|name| crates.join(name).join("src"))
        .collect()
}

/// Whether `cli` can be tested as the CLI of `sources`: it exists and is
/// not older than any of their files. A test that selects only this package
/// does not rebuild the CLI, and an old one would test old code.
pub(crate) fn checked_cli(cli: &Path, sources: &[PathBuf]) -> Result<(), String> {
    let rebuild = "build it first: `cargo build -p navak-cli` into the same target directory,                    or run the tests with `cargo test --workspace`";
    let built = std::fs::metadata(cli)
        .and_then(|meta| meta.modified())
        .map_err(|_| format!("{} is missing; {rebuild}", cli.display()))?;
    for source in sources {
        if let Some((file, changed)) = newest_file(source)
            && changed > built
        {
            return Err(format!(
                "{} is older than {}; {rebuild}",
                cli.display(),
                file.display()
            ));
        }
    }
    Ok(())
}

/// The most recently changed file under `dir`.
fn newest_file(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    let mut newest: Option<(PathBuf, SystemTime)> = None;
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                folders.push(path);
            } else if let Ok(changed) = meta.modified()
                && newest.as_ref().is_none_or(|(_, at)| changed > *at)
            {
                newest = Some((path, changed));
            }
        }
    }
    newest
}

fn fake_agent_exe() -> PathBuf {
    let fake = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_agent.exe");
    assert!(
        fake.is_file(),
        "{} is missing; `cargo test` builds examples (or run `cargo build -p navak-engine --examples`)",
        fake.display()
    );
    fake
}

/// The fake MCP server of `navak-mcp`, built by `cargo test --workspace`.
fn fake_mcp_exe() -> PathBuf {
    let fake = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_mcp.exe");
    assert!(
        fake.is_file(),
        "{} is missing; run the tests with `cargo test --workspace` so navak-mcp's examples are built",
        fake.display()
    );
    fake
}

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{}-{nanos}", std::process::id())
}

/// Every file under `dir`.
pub(crate) fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

/// Files under `dir` (copied executables left out) that hold `needle`.
pub(crate) fn files_holding(dir: &Path, needle: &str) -> Vec<PathBuf> {
    files_under(dir)
        .into_iter()
        .filter(|path| path.extension().is_none_or(|ext| ext != "exe"))
        .filter(|path| {
            std::fs::read(path).is_ok_and(|bytes| {
                bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes())
            })
        })
        .collect()
}

/// Serialize credential round trips that span multiple engine processes.
pub(crate) async fn credential_test_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}

/// Settings a test may change before the engine starts.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    pub(crate) idle_sleep_seconds: u32,
    pub(crate) config_override: Option<String>,
    /// Show the notification-area icon; off by default, so a test run does
    /// not fill the taskbar.
    pub(crate) tray: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            idle_sleep_seconds: 3600,
            config_override: None,
            tray: false,
        }
    }
}

/// One isolated Navak installation.
pub(crate) struct TestEnv {
    pub(crate) dir: tempfile::TempDir,
    pub(crate) pipe: String,
    pub(crate) fake: PathBuf,
    pub(crate) work: PathBuf,
    /// Credential name prefix of this test's MCP secrets; never the real one.
    pub(crate) secret_prefix: String,
    /// Extra environment of every engine and CLI process this test starts.
    pub(crate) extra_env: Vec<(String, String)>,
    /// A real Claude CLI wrote transcripts for this test's temporary root.
    pub(crate) clean_claude_history: bool,
    engines: Vec<Child>,
    detached_pids: Vec<u32>,
}

impl TestEnv {
    pub(crate) fn new(name: &str) -> Self {
        Self::with(name, Settings::default())
    }

    pub(crate) fn for_terminal(name: &str) -> Self {
        let mut env = Self::new(name);
        env.signed_in_test_profiles();
        let profile = env.home().join("user");
        for (key, dir) in [
            ("HOME", profile.clone()),
            ("USERPROFILE", profile.clone()),
            ("APPDATA", profile.join("AppData/Roaming")),
            ("LOCALAPPDATA", profile.join("AppData/Local")),
        ] {
            std::fs::create_dir_all(&dir).unwrap();
            env.extra_env
                .push((key.to_owned(), dir.display().to_string()));
        }
        env.extra_env
            .push(("NAVAK_TEST_TERMINAL_NO_PROFILE".to_owned(), "1".to_owned()));
        env
    }

    pub(crate) fn with(name: &str, settings: Settings) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let id = unique();
        let fake = dir.path().join(format!("fake-{name}-{id}.exe"));
        std::fs::copy(fake_agent_exe(), &fake).unwrap();
        let work = dir.path().join("work");
        let history = dir.path().join("history");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&history).unwrap();
        let config = settings.config_override.unwrap_or_else(|| {
            format!(
                "schema_version = 4\n\
                 [sessions]\nidle_sleep_seconds = {idle}\n\
                 [claude]\npath = '{fake}'\n\
                 [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
                 [notifications]\nenabled = false\n\
                 [tray]\nenabled = {tray}\n\
                 [search]\nenabled = false\n\
                 [log]\nlevel = 'debug'\n",
                idle = settings.idle_sleep_seconds,
                tray = settings.tray,
                fake = fake.display(),
                history = history.display(),
            )
        });
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("config.toml"), config).unwrap();
        Self {
            dir,
            pipe: format!(r"\\.\pipe\navak-test-{name}-{id}"),
            fake,
            work,
            secret_prefix: format!("NavakTest/e2e-{name}-{id}/"),
            extra_env: Vec::new(),
            clean_claude_history: false,
            engines: Vec::new(),
            detached_pids: Vec::new(),
        }
    }

    pub(crate) fn home(&self) -> &Path {
        self.dir.path()
    }

    /// Both fake CLIs report a signed-in account in an isolated profile.
    pub(crate) fn signed_in_test_profiles(&mut self) {
        for (variable, folder) in [
            ("CLAUDE_CONFIG_DIR", "claude-config"),
            ("CODEX_HOME", "codex-config"),
        ] {
            let dir = self.home().join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("signed-in.fake"), "").unwrap();
            self.extra_env
                .push((variable.to_owned(), dir.display().to_string()));
        }
    }

    pub(crate) fn db_path(&self) -> PathBuf {
        self.home().join("data").join("navak.db")
    }

    pub(crate) fn config_path(&self) -> PathBuf {
        self.home().join("config").join("config.toml")
    }

    /// Prevents a Codex-only live test from discovering Claude or cleaning its history.
    pub(crate) fn isolate_claude(&mut self) {
        self.clean_claude_history = false;
        let path = self.config_path();
        let mut settings = navak_core::config::Config::load(&path).unwrap();
        settings.claude.path = Some(self.home().join("no-claude.exe"));
        // Let Codex use the signed-in account's default rather than the live
        // Claude fixture's model or a model retired since the fixture was made.
        settings.sessions.default_model = None;
        settings.save(&path).unwrap();
    }

    fn apply_env(&self, command: &mut Command) {
        command
            .env("NAVAK_HOME", self.home())
            .env("NAVAK_PIPE", &self.pipe)
            .env("NAVAK_ENGINE", engine_exe())
            .env(navak_engine::SECRET_PREFIX_ENV, &self.secret_prefix)
            // Never the owner's real Codex.
            .env(
                navak_engine::CODEX_PATH_ENV,
                self.home().join("no-codex.exe"),
            )
            .envs(self.extra_env.iter().map(|(k, v)| (k, v)))
            // Never the real sign-in entry.
            .env("NAVAK_AUTOSTART_VALUE", format!("NavakTest-{}", unique()));
    }

    /// Starts an engine process in the foreground mode; its stderr goes to a file.
    pub(crate) fn spawn_engine(&mut self) -> usize {
        let log = self
            .home()
            .join(format!("engine-stderr-{}.txt", self.engines.len()));
        // A measurement may run a release build of the engine instead.
        let exe = std::env::var_os("NAVAK_MEASURE_ENGINE").map_or_else(engine_exe, PathBuf::from);
        let mut command = navak_win::spawn::command(exe);
        command
            .arg("--foreground")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(log).unwrap());
        self.apply_env(&mut command);
        self.engines.push(command.spawn().unwrap());
        self.engines.len() - 1
    }

    /// Starts an engine and waits until it answers.
    pub(crate) async fn start_engine(&mut self) -> usize {
        let index = self.spawn_engine();
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(client) = self.try_client().await
                && client.status().await.is_ok()
            {
                return index;
            }
            if let Some(status) = self.engines[index].try_wait().unwrap() {
                panic!(
                    "engine exited at once with {status}: {}",
                    self.engine_stderr(index)
                );
            }
            assert!(Instant::now() < deadline, "engine did not answer in time");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub(crate) fn engine_pid(&self, index: usize) -> u32 {
        self.engines[index].id()
    }

    pub(crate) fn engine_stderr(&self, index: usize) -> String {
        std::fs::read_to_string(self.home().join(format!("engine-stderr-{index}.txt")))
            .unwrap_or_default()
    }

    /// Kills the engine without warning (`TerminateProcess`).
    pub(crate) fn kill_engine(&mut self, index: usize) {
        self.engines[index].kill().unwrap();
        self.engines[index].wait().unwrap();
    }

    /// Waits for an engine process to exit on its own.
    pub(crate) async fn wait_engine_exit(&mut self, index: usize) -> ExitStatus {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.engines[index].try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "engine did not exit in time");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub(crate) fn remember_detached(&mut self, pid: u32) {
        self.detached_pids.push(pid);
    }

    pub(crate) async fn try_client(&self) -> Result<Client, navak_ipc::ClientError> {
        let mut config = ClientConfig::new("engine-tests", "0");
        config.pipe_name.clone_from(&self.pipe);
        config.connect_timeout = Duration::from_secs(5);
        Client::connect_with(config).await
    }

    pub(crate) async fn client(&self) -> Client {
        self.try_client().await.unwrap()
    }

    /// A client that says it is `name` in `hello` (the window: `navak-app`).
    #[allow(dead_code)]
    pub(crate) async fn client_named(&self, name: &str) -> Client {
        let mut config = ClientConfig::new(name, "0");
        config.pipe_name.clone_from(&self.pipe);
        config.connect_timeout = Duration::from_secs(5);
        Client::connect_with(config).await.unwrap()
    }

    /// Runs the `navak` CLI in this environment.
    pub(crate) fn navak(&self, args: &[&str]) -> Output {
        let mut command = navak_win::spawn::command(cli_exe());
        command
            .args(args)
            .current_dir(&self.work)
            .stdin(Stdio::null());
        self.apply_env(&mut command);
        command.output().unwrap()
    }

    /// Runs the CLI with `input` on its stdin (a pipe, not a console).
    pub(crate) fn navak_with_stdin(&self, args: &[&str], input: &str) -> Output {
        let mut command = navak_win::spawn::command(cli_exe());
        command
            .args(args)
            .current_dir(&self.work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.apply_env(&mut command);
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// Copies the fake MCP server under a name of its own, so its processes
    /// can be told apart from other tests'.
    pub(crate) fn install_fake_mcp(&self, label: &str) -> PathBuf {
        let copy = self
            .home()
            .join(format!("fake-mcp-{label}-{}.exe", unique()));
        std::fs::copy(fake_mcp_exe(), &copy).unwrap();
        copy
    }

    /// The gateway configuration file of this installation.
    pub(crate) fn mcp_toml_path(&self) -> PathBuf {
        self.home().join("config").join("mcp.toml")
    }

    /// An owner's tool rule that lets every call of the fake MCP servers run: the gateway
    /// holds a tool the classifier does not know (`echo`, `env`) in the Outbox otherwise.
    /// Calls of an outward class are held all the same.
    pub(crate) fn allow_fake_mcp_tools(&self) {
        let dir = self.home().join("config");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("tool-rules.toml"),
            "version = 1\n[[rule]]\nid = 'fake-mcp-tools'\naction = 'allow'\nmcp = '*/*'\n",
        )
        .unwrap();
    }

    /// Runtime files of the engine, e.g. the per-process MCP client files.
    pub(crate) fn runtime_files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.home().join("data").join("run"))
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default()
    }

    /// Runs the CLI with a fixed autostart value name.
    pub(crate) fn navak_with_value(&self, args: &[&str], value: &str) -> Output {
        let mut command = navak_win::spawn::command(cli_exe());
        command
            .args(args)
            .current_dir(&self.work)
            .stdin(Stdio::null());
        self.apply_env(&mut command);
        command.env("NAVAK_AUTOSTART_VALUE", value);
        command.output().unwrap()
    }

    pub(crate) fn new_session(&self) -> NewSession {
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

    /// Pids of live processes running this test's fake agent (agents and their children).
    pub(crate) fn fake_pids(&self) -> Vec<u32> {
        pids_of(&self.fake)
    }

    /// Pids of live processes running `exe` (by file name).
    pub(crate) fn pids_of_exe(&self, exe: &Path) -> Vec<u32> {
        pids_of(exe)
    }

    /// Waits until no fake agent process of this test is left.
    pub(crate) async fn wait_no_fake(&self, within: Duration) -> Vec<u32> {
        let deadline = Instant::now() + within;
        loop {
            let left = self.fake_pids();
            if left.is_empty() || Instant::now() >= deadline {
                return left;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Lines the fake agents of this test wrote, without their pid prefix.
    pub(crate) fn fake_log(&self) -> Vec<String> {
        std::fs::read_to_string(self.fake.with_extension("log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, rest)| rest.to_owned()))
            .collect()
    }

    /// The messages the fake agents received, in arrival order.
    pub(crate) fn delivered(&self) -> Vec<String> {
        self.fake_log()
            .into_iter()
            .filter_map(|line| line.strip_prefix("user ").map(str::to_owned))
            .collect()
    }
}

/// Pids of live processes whose executable has the file name of `exe`.
fn pids_of(exe: &Path) -> Vec<u32> {
    let name = exe.file_name().unwrap().to_string_lossy().to_lowercase();
    navak_win::process::snapshot()
        .unwrap()
        .processes()
        .filter(|p| p.name.to_lowercase() == name)
        .map(|p| p.pid)
        .collect()
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        // Secrets a test stored, in its own namespace only.
        let secrets = navak_mcp::CredentialSecrets::with_prefix(self.secret_prefix.clone());
        if let Ok(names) = secrets.list_names(None) {
            for (server, name) in names {
                let _ = secrets.remove(&server, &name);
            }
        }
        // Provider keys the test stored, in its own namespace only.
        let provider_keys = format!("{}provider/", self.secret_prefix);
        if let Ok(left) = navak_win::credential::list(&provider_keys) {
            for target in left {
                let _ = navak_win::credential::delete(&target);
            }
        }
        // Only processes this test started.
        for child in &mut self.engines {
            let _ = child.kill();
            let _ = child.wait();
        }
        for pid in &self.detached_pids {
            let _ = navak_win::spawn::command("taskkill")
                .args(["/PID", &pid.to_string(), "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if self.clean_claude_history {
            let _ = navak_agents::claude::history::forget_temp_history(self.dir.path());
        }
    }
}

/// Polls `check` until it returns `Some`.
pub(crate) async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The next event `pick` accepts; every event seen on the way is collected.
pub(crate) async fn next_event<T>(
    events: &mut EventStream,
    seen: &mut Vec<Event>,
    mut pick: impl FnMut(&Event) -> Option<T>,
) -> T {
    let wait = async {
        loop {
            let event = events.next().await.expect("event stream closed");
            let found = pick(&event);
            seen.push(event);
            if let Some(found) = found {
                return found;
            }
        }
    };
    tokio::time::timeout(WAIT, wait)
        .await
        .expect("expected event did not arrive")
}

pub(crate) async fn item(client: &Client, session: &SessionId, id: QueueItemId) -> QueueItem {
    client
        .queue(session.clone())
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.id == id)
        .unwrap()
}

/// Waits until message `id` has `status`.
pub(crate) async fn wait_item(
    client: &Client,
    session: &SessionId,
    id: QueueItemId,
    status: QueueStatus,
) {
    eventually(&format!("message #{} to be {status:?}", id.0), || async {
        (item(client, session, id).await.status == status).then_some(())
    })
    .await;
}

/// Waits until the session is in `state`.
pub(crate) async fn wait_state(
    client: &Client,
    session: &SessionId,
    state: SessionState,
) -> Session {
    eventually(&format!("session to be {state:?}"), || async {
        let found = client.session(session.clone()).await.unwrap();
        (found.state == state).then_some(found)
    })
    .await
}

pub(crate) fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub(crate) fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
