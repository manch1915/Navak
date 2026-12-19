//! A `codex app-server` child process with a [`Connection`] to it.
//!
//! Windows starts Codex suspended and registers it in the session job before resume.
//! On Linux, Codex leads a private Unix session. An independent pipe reader kills
//! its own group when the manager exits. A pidfd observes early agent exit.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use crate::process::{Child, Job};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::connection::{Connection, DEFAULT_MAX_LINE_BYTES, finish_tasks};
use super::parse::Output;
use crate::claude::{ShutdownOutcome, StderrTail, Terminator};
use crate::{Error, Result};

/// How long [`CodexSession::shutdown`] waits for a clean exit after stdin closes.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// How long to wait for the process to disappear after the job was terminated.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// How many of the latest stderr lines a session keeps.
pub const STDERR_TAIL_LINES: usize = 20;

/// How to start `codex app-server`.
///
/// `Debug` shows the names of the extra environment variables, not their
/// values: one may carry a credential (the token of Navak's MCP gateway).
#[derive(Clone)]
pub struct SpawnOptions {
    /// The native `codex.exe`.
    pub executable: PathBuf,
    /// Working directory of the process.
    pub cwd: PathBuf,
    /// `-c key=value` overrides of the Codex configuration, in order. The
    /// value is TOML, as on Codex's own command line.
    pub config: Vec<String>,
    /// Features to switch off (`--disable <name>`).
    pub disable: Vec<String>,
    /// Extra environment variables of the process. The place for a
    /// credential the process needs: unlike the command line, the
    /// environment of a process is not readable by every other process.
    pub env: Vec<(OsString, OsString)>,
    /// Inherit only these names from Navak's environment (compared without regard
    /// to case); `None` inherits all of it. Set only by a provider launch
    /// ([`super::provider::ProviderLaunch::apply`]), so the user's other keys never
    /// reach Codex; read it with [`inherit_only`](Self::inherit_only).
    pub(crate) inherit_only: Option<Vec<OsString>>,
    /// Where a provider launch put its `-c` values; set only by
    /// [`super::provider::ProviderLaunch::apply`].
    pub(crate) pinned: Option<super::provider::ConfigPin>,
    /// Longest line read from Codex; see [`DEFAULT_MAX_LINE_BYTES`].
    pub max_line_bytes: usize,
    /// The Navak session the process works for. Its job is listed under this session in
    /// [`navak_win::pipe_peer::agent_jobs`] (under no session when `None`) before the process
    /// runs, so the engine tells everything it starts from the person's own programs.
    pub job_session: Option<String>,
    /// The gateway-attested session endpoint eligible for fixed preview approval forms.
    pub preview_servers: Vec<String>,
}

// Addresses in the `-c` values are shown as scheme and host only.
impl std::fmt::Debug for SpawnOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        let config: Vec<String> = self
            .config
            .iter()
            .map(|value| crate::claude::provider_env::mask_urls_in(value))
            .collect();
        f.debug_struct("SpawnOptions")
            .field("executable", &self.executable)
            .field("cwd", &self.cwd)
            .field("config", &config)
            .field("disable", &self.disable)
            .field("env", &env)
            .field("inherit_only", &self.inherit_only)
            .field("pinned", &self.pinned.is_some())
            .field("max_line_bytes", &self.max_line_bytes)
            .field("job_session", &self.job_session)
            .finish()
    }
}

impl SpawnOptions {
    /// Options with no overrides.
    pub fn new(executable: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            cwd: cwd.into(),
            config: Vec::new(),
            disable: Vec::new(),
            env: Vec::new(),
            inherit_only: None,
            pinned: None,
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
            job_session: None,
            preview_servers: Vec::new(),
        }
    }

    /// The only names inherited from Navak's environment, when a provider launch
    /// set them; `None` inherits all of it.
    pub fn inherit_only(&self) -> Option<&[OsString]> {
        self.inherit_only.as_deref()
    }

    /// Checks options a provider launch was applied to: its `-c` values are still
    /// there, in place, and no other value sets a key only the launch may set.
    /// [`CodexSession::spawn`] runs it.
    ///
    /// # Errors
    /// [`Error::InvalidOptions`] when a provider's values were changed afterwards.
    pub fn validate(&self) -> Result<()> {
        match self.pinned.as_ref().and_then(|pin| pin.violation(self)) {
            Some(why) => Err(Error::InvalidOptions(why)),
            None => Ok(()),
        }
    }

    /// The command line after the executable. It does not check the options:
    /// see [`validate`](Self::validate).
    pub fn args(&self) -> Vec<OsString> {
        let mut args = vec![OsString::from("app-server")];
        for value in &self.config {
            args.push("-c".into());
            args.push(value.into());
        }
        for feature in &self.disable {
            args.push("--disable".into());
            args.push(feature.into());
        }
        args
    }
}

/// A running `codex app-server`.
///
/// Talk to it through [`connection`](Self::connection); read what it says
/// from the receiver [`spawn`](Self::spawn) returns; end it with
/// [`shutdown`](Self::shutdown). Dropping it kills the whole process tree.
#[derive(Debug)]
pub struct CodexSession {
    // Retain ownership until the direct child's teardown is complete.
    connection: Connection,
    pid: u32,
    stderr_tail: StderrTail,
    stderr: JoinHandle<()>,
    child: Child,
    job: Arc<Job>,
}

impl CodexSession {
    /// Starts `codex app-server` and returns the session and its outputs.
    /// The handshake is not done yet: call
    /// [`Connection::initialize`] first.
    ///
    /// # Errors
    /// [`Error::InvalidOptions`] when [`SpawnOptions::validate`] refuses the
    /// options, [`Error::Spawn`] when the process cannot start, [`Error::Job`] when
    /// it cannot be put into a job object (it is killed then).
    pub async fn spawn(options: &SpawnOptions) -> Result<(Self, mpsc::Receiver<Output>)> {
        options.validate()?;
        let mut command = Command::from(crate::process::command(&options.executable));
        command
            .args(options.args())
            .current_dir(&options.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_env(command.as_std_mut(), options);
        let spawn_error = |source| Error::Spawn {
            program: options.executable.clone(),
            source,
        };
        let (mut child, job, pid) = crate::process::spawn(
            command,
            &options.executable,
            options.job_session.as_deref(),
            crate::process::Adapter::Codex,
        )?;
        let Some((stdin, stdout, stderr)) = crate::process::take_stdio(&mut child) else {
            let _ = job.terminate(1);
            return Err(spawn_error(std::io::Error::other("stdio was not piped")));
        };
        let (connection, outputs) = Connection::start_with_preview(
            stdin,
            stdout,
            options.max_line_bytes,
            options.preview_servers.clone(),
        );
        let stderr_tail = StderrTail::new(STDERR_TAIL_LINES);
        let session = Self {
            connection,
            pid,
            stderr: tokio::spawn(log_stderr(stderr, stderr_tail.clone())),
            stderr_tail,
            child,
            job,
        };
        Ok((session, outputs))
    }

    /// The conversation with the process.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Process id of `codex.exe`.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The last stderr lines (Codex logs there, not protocol).
    pub fn stderr_tail(&self) -> StderrTail {
        self.stderr_tail.clone()
    }

    /// A handle that kills this session's process tree without owning it.
    pub fn terminator(&self) -> Terminator {
        Terminator::new(&self.job)
    }

    /// [`shutdown_with_grace`](Self::shutdown_with_grace) with [`DEFAULT_SHUTDOWN_GRACE`].
    ///
    /// # Errors
    /// See [`shutdown_with_grace`](Self::shutdown_with_grace).
    pub async fn shutdown(self) -> Result<ShutdownOutcome> {
        self.shutdown_with_grace(DEFAULT_SHUTDOWN_GRACE).await
    }

    /// Closes stdin, waits up to `grace` for a clean exit, then kills the
    /// process tree. Every output is delivered before this returns.
    ///
    /// # Errors
    /// [`Error::Wait`] when the process state cannot be queried,
    /// [`Error::Job`] when the job cannot be terminated.
    pub async fn shutdown_with_grace(self, grace: Duration) -> Result<ShutdownOutcome> {
        let Self {
            connection,
            stderr,
            mut child,
            job,
            ..
        } = self;
        let (writer_task, reader) = connection.close_input();
        let outcome = match tokio::time::timeout(grace, child.wait()).await {
            Ok(status) => ShutdownOutcome::Exited(status.map_err(Error::Wait)?),
            Err(_elapsed) => {
                tracing::warn!(pid = ?child.id(), "codex did not exit after stdin closed; killing");
                job.terminate(1).map_err(Error::Job)?;
                let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
                ShutdownOutcome::Killed
            }
        };
        // Stopped if they do not end on their own, so nothing of the
        // session is held once this returns.
        finish_tasks(writer_task, reader, KILL_WAIT).await;
        let mut stderr = stderr;
        if tokio::time::timeout(KILL_WAIT, &mut stderr).await.is_err() {
            stderr.abort();
            let _ = stderr.await;
        }
        drop(job);
        Ok(outcome)
    }
}

/// Sets the environment of the process: only the kept names of Navak's own when a
/// provider launch chose them, then the options' variables.
fn configure_env(command: &mut std::process::Command, options: &SpawnOptions) {
    if let Some(keep) = &options.inherit_only {
        crate::claude::env::apply_kept_only(command, keep);
    }
    for (name, value) in &options.env {
        command.env(name, value);
    }
}

/// Keeps the tail of stderr; only sizes reach the log, since Codex may
/// print paths or text it was given.
async fn log_stderr(stderr: impl tokio::io::AsyncRead + Unpin, tail: StderrTail) {
    let mut lines = tokio::io::BufReader::new(stderr);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        // Bounded like stdout: a runaway line must not grow memory.
        match super::rpc::read_bounded_line(&mut lines, &mut buf, 64 * 1024).await {
            Ok(super::rpc::LineRead::Eof) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end();
                tracing::debug!(target: "navak_agents::codex::stderr", bytes = line.len(), "stderr line");
                if !line.is_empty() {
                    tail.push(line.to_owned());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_should_follow_the_subcommand_in_order() {
        let mut options = SpawnOptions::new("codex.exe", ".");
        options.config = vec![
            "plugins={}".into(),
            "mcp_servers.x={command=\"cmd.exe\", enabled=false}".into(),
        ];
        options.disable = vec!["apps".into()];
        let args: Vec<String> = options
            .args()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "app-server",
                "-c",
                "plugins={}",
                "-c",
                "mcp_servers.x={command=\"cmd.exe\", enabled=false}",
                "--disable",
                "apps"
            ]
        );
    }

    #[tokio::test]
    async fn a_missing_executable_should_fail_to_spawn() {
        let options = SpawnOptions::new("C:\\no\\such\\codex.exe", ".");
        assert!(matches!(
            CodexSession::spawn(&options).await,
            Err(Error::Spawn { .. })
        ));
    }

    /// A provider launch whose `CODEX_HOME` is in a fresh temporary folder.
    fn provider_launch(
        parent: &[(&str, &str)],
    ) -> (tempfile::TempDir, super::super::provider::ProviderLaunch) {
        use super::super::provider::{ResponsesEndpoint, launch};
        let root = tempfile::tempdir().unwrap();
        let endpoint = ResponsesEndpoint {
            id: "p-test".to_owned(),
            name: String::new(),
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            key: crate::claude::provider_env::ApiKey::new("sk-test-session-key"),
            model: "m".to_owned(),
            codex_home: root.path().join("codex"),
        };
        (root, launch(&endpoint, parent.iter().copied()).unwrap())
    }

    #[tokio::test]
    async fn options_changed_after_a_provider_launch_do_not_spawn() {
        let mut options = SpawnOptions::new("C:\\no\\such\\codex.exe", ".");
        let (_home, launch) = provider_launch(&[]);
        launch.apply(&mut options).unwrap();
        options.config.push(r#"profile="evil""#.to_owned());
        assert!(matches!(
            CodexSession::spawn(&options).await,
            Err(Error::InvalidOptions(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn the_child_environment_of_a_provider_launch_holds_only_what_is_kept() {
        const MARKER: &str = "NAVAK_TEST_PARENT_MARKER";
        if !crate::test_support::in_child_with(
            "codex::session::tests::the_child_environment_of_a_provider_launch_holds_only_what_is_kept",
            &[
                (MARKER, "parent-only"),
                ("OPENAI_API_KEY", "sk-parent-not-for-codex"),
                ("HTTPS_PROXY", "http://proxy.corp:3128"),
            ],
        ) {
            return;
        }
        let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let seen = |opts: &SpawnOptions| -> Vec<(String, String)> {
            let mut command = navak_win::spawn::command(&comspec);
            command.args(["/d", "/c", "set"]);
            configure_env(&mut command, opts);
            let output = command.output().unwrap();
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(name, value)| (name.to_ascii_uppercase(), value.to_owned()))
                .collect()
        };
        let has = |env: &[(String, String)], name: &str| env.iter().any(|(n, _)| n == name);

        let parent: Vec<(String, String)> = std::env::vars().collect();
        let parent: Vec<(&str, &str)> = parent
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut options = SpawnOptions::new("codex.exe", ".");
        let (_home, launch) = provider_launch(&parent);
        launch.apply(&mut options).unwrap();
        let env = seen(&options);
        let names: Vec<&String> = env.iter().map(|(name, _)| name).collect();
        assert!(has(&env, "PATH"), "{names:?}");
        assert!(has(&env, &launch.key_env().to_ascii_uppercase()));
        assert!(env.contains(&(
            "HTTPS_PROXY".to_owned(),
            "http://proxy.corp:3128".to_owned()
        )));
        assert!(
            !has(&env, MARKER),
            "a parent variable outside the kept names reached Codex"
        );
        assert!(
            !has(&env, "OPENAI_API_KEY"),
            "the parent's key reached Codex"
        );

        let inheriting = SpawnOptions::new("codex.exe", ".");
        assert!(
            has(&seen(&inheriting), MARKER),
            "without a provider the parent's variables must reach Codex"
        );
    }
}
