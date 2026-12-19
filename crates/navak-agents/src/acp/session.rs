//! An ACP agent process with a [`Connection`] to it.
//!
//! The process starts without a console window, suspended until it is in a
//! fresh [`Job`] with kill-on-close, then resumed, so neither it nor anything
//! it starts (shells, MCP servers, language servers) can outlive the session.
//!
//! The environment is built from scratch by default: the system variables a
//! Windows program needs ([`system_env`]) plus what the caller adds. Nothing
//! else of Navak's own environment reaches the agent, so keys of other
//! services the user keeps in variables do not leak into the agent and the
//! commands it runs.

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

/// How long [`AcpSession::shutdown`] waits for a clean exit after stdin closes.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// How long to wait for the process to disappear after the job was terminated.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// How many of the latest stderr lines a session keeps.
pub const STDERR_TAIL_LINES: usize = 20;

/// Bytes of one stderr line kept at most.
const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;

/// Variables of Navak's environment an agent gets when the environment is
/// built from scratch: what Windows programs, shells and Node or Bun
/// runtimes need to run, find the user's folders and their own sign-in.
const SYSTEM_VARIABLES: &[&str] = &[
    "SystemRoot",
    "windir",
    "SystemDrive",
    "ComSpec",
    "PATH",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "PUBLIC",
    "ALLUSERSPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "OS",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_IDENTIFIER",
    "PSModulePath",
];

/// The system variables of this process that an agent gets
/// ([`SpawnOptions::inherit_env`] off), with their values.
pub fn system_env() -> Vec<(OsString, OsString)> {
    SYSTEM_VARIABLES
        .iter()
        .filter_map(|name| Some((OsString::from(name), std::env::var_os(name)?)))
        .collect()
}

/// How to start an ACP agent.
///
/// `Debug` shows the names of the extra environment variables, not their
/// values: one may carry a credential.
#[derive(Clone)]
pub struct SpawnOptions {
    /// The agent's executable.
    pub executable: PathBuf,
    /// Its arguments, e.g. `["acp"]` for OpenCode.
    pub args: Vec<OsString>,
    /// Working directory of the process.
    pub cwd: PathBuf,
    /// Extra environment variables, set after the system ones.
    pub env: Vec<(OsString, OsString)>,
    /// Keep Navak's whole environment instead of only [`system_env`]. Off
    /// by default.
    pub inherit_env: bool,
    /// Longest line read from the agent; see [`DEFAULT_MAX_LINE_BYTES`].
    pub max_line_bytes: usize,
    /// The Navak session the process works for. Its job is listed under this session in
    /// [`navak_win::pipe_peer::agent_jobs`] (under no session when `None`) before the process
    /// runs, so the engine tells everything it starts from the person's own programs.
    pub job_session: Option<String>,
}

impl std::fmt::Debug for SpawnOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("SpawnOptions")
            .field("executable", &self.executable)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &env)
            .field("inherit_env", &self.inherit_env)
            .field("max_line_bytes", &self.max_line_bytes)
            .field("job_session", &self.job_session)
            .finish()
    }
}

impl SpawnOptions {
    /// Options for `executable args…` in `cwd`, with the environment built
    /// from scratch.
    pub fn new(
        executable: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<OsString>>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Self {
            executable: executable.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: cwd.into(),
            env: Vec::new(),
            inherit_env: false,
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
            job_session: None,
        }
    }

    /// The process's environment as given to it.
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut env = if self.inherit_env {
            std::env::vars_os().collect()
        } else {
            system_env()
        };
        for (name, value) in &self.env {
            // Windows names are case-insensitive: the later one wins.
            env.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            env.push((name.clone(), value.clone()));
        }
        env
    }
}

/// A running ACP agent.
///
/// Talk to it through [`connection`](Self::connection); read what it says
/// from the receiver [`spawn`](Self::spawn) returns; end it with
/// [`shutdown`](Self::shutdown). Dropping it kills the whole process tree.
#[derive(Debug)]
pub struct AcpSession {
    // Field order is drop order: the job goes last, and closing it kills
    // the tree (KILL_ON_JOB_CLOSE).
    connection: Connection,
    pid: u32,
    stderr_tail: StderrTail,
    stderr: JoinHandle<()>,
    child: Child,
    job: Arc<Job>,
}

impl AcpSession {
    /// Starts the agent and returns the session and its outputs. Nothing
    /// is sent yet: call [`super::Requester::initialize`] first.
    ///
    /// # Errors
    /// [`Error::Spawn`] when the process cannot start, [`Error::Job`] when it
    /// cannot be put into a job object (it is killed then).
    pub async fn spawn(options: &SpawnOptions) -> Result<(Self, mpsc::Receiver<Output>)> {
        let mut command = Command::from(crate::process::command(&options.executable));
        command
            .args(&options.args)
            .current_dir(&options.cwd)
            .env_clear()
            .envs(options.environment())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let spawn_error = |source| Error::Spawn {
            program: options.executable.clone(),
            source,
        };
        let (mut child, job, pid) = crate::process::spawn(
            command,
            &options.executable,
            options.job_session.as_deref(),
            crate::process::Adapter::Acp,
        )?;
        let Some((stdin, stdout, stderr)) = crate::process::take_stdio(&mut child) else {
            let _ = job.terminate(1);
            return Err(spawn_error(std::io::Error::other("stdio was not piped")));
        };
        let (connection, outputs) = Connection::start(stdin, stdout, options.max_line_bytes);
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

    /// Process id of the agent.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The last stderr lines (logs, not protocol).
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
    /// process tree. Every output is delivered before this returns, and
    /// nothing the agent started is left running.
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
                tracing::warn!(pid = ?child.id(), "the agent did not exit after stdin closed; killing");
                job.terminate(1).map_err(Error::Job)?;
                let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
                ShutdownOutcome::Killed
            }
        };
        // What the agent started may still run after it exited on its own.
        let _ = job.terminate(0);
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

/// Keeps the tail of stderr; only sizes reach the log, since the agent may
/// print paths or text it was given.
async fn log_stderr(stderr: impl tokio::io::AsyncRead + Unpin, tail: StderrTail) {
    let mut lines = tokio::io::BufReader::new(stderr);
    let mut buf = Vec::new();
    loop {
        match crate::codex::rpc::read_bounded_line(&mut lines, &mut buf, MAX_STDERR_LINE_BYTES)
            .await
        {
            Ok(crate::codex::rpc::LineRead::Eof) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end();
                tracing::debug!(target: "navak_agents::acp::stderr", bytes = line.len(), "stderr line");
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
    fn the_environment_should_hold_only_system_variables_and_the_extra_ones() {
        let mut options = SpawnOptions::new("agent.exe", ["acp"], ".");
        options.env = vec![("XDG_CONFIG_HOME".into(), "C:\\cfg".into())];
        let env = options.environment();
        assert!(env.iter().all(|(name, _)| {
            name == "XDG_CONFIG_HOME"
                || SYSTEM_VARIABLES
                    .iter()
                    .any(|system| name.eq_ignore_ascii_case(system))
        }));
        assert!(env.iter().any(|(name, _)| name == "XDG_CONFIG_HOME"));
        assert!(!format!("{options:?}").contains("C:\\\\cfg"));
    }

    #[test]
    fn an_extra_variable_should_replace_a_system_one_whatever_its_case() {
        let mut options = SpawnOptions::new("agent.exe", ["acp"], ".");
        options.env = vec![("temp".into(), "C:\\mine".into())];
        let temps: Vec<_> = options
            .environment()
            .into_iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("TEMP"))
            .collect();
        assert_eq!(
            temps,
            [(OsString::from("temp"), OsString::from("C:\\mine"))]
        );
    }

    #[tokio::test]
    async fn a_missing_executable_should_fail_to_spawn() {
        let options = SpawnOptions::new("C:\\no\\such\\agent.exe", ["acp"], ".");
        assert!(matches!(
            AcpSession::spawn(&options).await,
            Err(Error::Spawn { .. })
        ));
    }
}
