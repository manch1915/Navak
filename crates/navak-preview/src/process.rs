//! Starting the dev server in its own job object, without a console window.
//!
//! The child starts suspended, joins a fresh job (`KILL_ON_JOB_CLOSE`) and only then runs, so
//! nothing it starts (`cmd` → `node` → workers) can escape the job. Stopping terminates the
//! job: the whole tree goes at once. Dropping a [`Spawned`] closes the job and has the same
//! effect, so a crashed engine leaves no server behind.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use navak_win::pipe_peer::new_agent_job;
use navak_win::{CREATE_SUSPENDED, Job, resume_process};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::logbuf::{LogSink, LogStream, MAX_LINE_BYTES};

/// Exit state: `None` while running, `Some(code)` once ended.
pub(crate) type ExitState = Option<Option<i32>>;

/// What to start.
pub(crate) struct SpawnSpec<'a> {
    pub(crate) project: &'a Path,
    pub(crate) program: &'a str,
    pub(crate) args: &'a [String],
    pub(crate) cwd: &'a Path,
    pub(crate) env: &'a BTreeMap<String, String>,
    pub(crate) port: u16,
}

/// Why the server could not be started.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SpawnError {
    #[error("the preview working directory is unavailable or outside the project")]
    WorkingDirectory,
    #[error("cannot start {program}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot put the server into a job object: {0}")]
    Job(#[source] navak_win::Error),
}

/// A running server process tree.
pub(crate) struct Spawned {
    pub(crate) pid: u32,
    job: std::sync::Arc<Job>,
    exit: watch::Receiver<ExitState>,
    pumps: Vec<JoinHandle<()>>,
}

/// Starts `spec` with its output going into `logs`.
pub(crate) fn spawn(spec: &SpawnSpec<'_>, logs: &LogSink) -> Result<Spawned, SpawnError> {
    let spawn_error = |source| SpawnError::Spawn {
        program: spec.program.to_owned(),
        source,
    };
    // Pinned directories rule out junctions and keep the selected cwd stable across CreateProcess.
    let project = navak_files::Root::new(spec.project).map_err(|_| SpawnError::WorkingDirectory)?;
    let cwd = navak_files::Root::new(spec.cwd).map_err(|_| SpawnError::WorkingDirectory)?;
    if !cwd.path().starts_with(project.path()) {
        return Err(SpawnError::WorkingDirectory);
    }
    let held = cwd.hold().map_err(|_| SpawnError::WorkingDirectory)?;
    let launch_path = held
        .launch_path()
        .map_err(|_| SpawnError::WorkingDirectory)?;
    // Listed as an agent's before the server runs: the command comes from the project's
    // launch file, which an agent may have written.
    let job = new_agent_job(None).map_err(SpawnError::Job)?;
    let mut command = Command::from(navak_win::spawn::command(resolve_program(spec.program)));
    command
        .args(spec.args)
        .current_dir(&launch_path)
        .envs(spec.env)
        .env("PORT", spec.port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(navak_win::spawn::no_window_flags(CREATE_SUSPENDED))
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(spawn_error)?;
    let Some(pid) = child.id() else {
        return Err(spawn_error(std::io::Error::other("process exited at once")));
    };
    if let Err(err) = job.assign_pid(pid) {
        let _ = child.start_kill();
        return Err(SpawnError::Job(err));
    }
    if held.check_unchanged().is_err() {
        let _ = job.terminate(1);
        return Err(SpawnError::WorkingDirectory);
    }
    if let Err(err) = resume_process(pid) {
        let _ = job.terminate(1);
        return Err(spawn_error(std::io::Error::other(format!(
            "could not resume the suspended process: {err}"
        ))));
    }
    let mut pumps = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        pumps.push(tokio::spawn(pump(stdout, LogStream::Stdout, logs.clone())));
    }
    if let Some(stderr) = child.stderr.take() {
        pumps.push(tokio::spawn(pump(stderr, LogStream::Stderr, logs.clone())));
    }
    let (tx, exit) = watch::channel(None);
    tokio::spawn(async move {
        let code = child.wait().await.ok().and_then(|status| status.code());
        let _ = tx.send(Some(code));
    });
    Ok(Spawned {
        pid,
        job,
        exit,
        pumps,
    })
}

impl Spawned {
    pub(crate) fn job(&self) -> &navak_win::Job {
        &self.job
    }

    /// `Some(code)` once the main process has ended.
    pub(crate) fn exited(&self) -> ExitState {
        *self.exit.borrow()
    }

    /// A receiver that sees the exit.
    pub(crate) fn exit_watch(&self) -> watch::Receiver<ExitState> {
        self.exit.clone()
    }

    /// Kills the whole tree and returns true only after its exit and empty job are confirmed.
    pub(crate) async fn kill(self, wait: Duration) -> bool {
        let terminated = self.job.terminate(1).is_ok();
        self.confirm_shutdown(terminated, wait).await
    }

    async fn confirm_shutdown(mut self, terminated: bool, wait: Duration) -> bool {
        if !terminated {
            // Dropping the job still asks Windows to terminate its members. Once its handle
            // is closed, a root exit cannot prove that every descendant has gone.
            return false;
        }
        tokio::time::timeout(wait, async move {
            if self.exit.wait_for(Option::is_some).await.is_err() {
                return false;
            }
            for pump in self.pumps {
                let _ = pump.await;
            }
            // A descendant can close both output pipes while it still belongs to the job.
            loop {
                match self.job.accounting() {
                    Ok(info) if info.active_processes == 0 => return true,
                    Ok(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                    Err(_) => return false,
                }
            }
        })
        .await
        .unwrap_or(false)
    }

    #[cfg(test)]
    pub(super) fn empty_fixture(exit: ExitState) -> Self {
        Self {
            pid: 0,
            job: std::sync::Arc::new(Job::new().unwrap()),
            exit: watch::channel(exit).1,
            pumps: Vec::new(),
        }
    }
}

/// A complete line can exceed the display limit, but the redactor must see it whole.
/// Discard larger lines as one record so a secret split between reads never reaches disk.
const MAX_INPUT_BYTES: usize = 8 * MAX_LINE_BYTES;

async fn pump(reader: impl AsyncRead + Unpin, stream: LogStream, logs: LogSink) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let bytes = match reader.fill_buf().await {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let eof = bytes.is_empty();
        let newline = bytes.iter().position(|b| *b == b'\n');
        let end = newline.unwrap_or(bytes.len());
        if !oversized {
            oversized = line.len() + end > MAX_INPUT_BYTES;
            if !oversized {
                line.extend_from_slice(&bytes[..end]);
            }
        }
        reader.consume(end + usize::from(newline.is_some()));
        if newline.is_some() || eof {
            if oversized {
                logs.push(stream, "[long line omitted]");
            } else if !eof || !line.is_empty() {
                logs.push(stream, &String::from_utf8_lossy(&line));
            }
            if eof {
                break;
            }
            line.clear();
            oversized = false;
        }
    }
}

/// Finds the program a launch entry names.
///
/// `Command` finds `node.exe` from `node` but not the `npm.cmd` shim from `npm`, and launch
/// files say `npm` almost everywhere. A bare name without extension is looked up on `PATH`
/// with every `PATHEXT` extension, as `cmd.exe` would. Anything else, or a name not found, is
/// returned as given and the spawn reports the error. The standard library quotes the
/// arguments of a `.cmd` shim safely for `cmd.exe`.
fn resolve_program(program: &str) -> PathBuf {
    let path = Path::new(program);
    if path.components().count() != 1 || path.extension().is_some() {
        return path.to_path_buf();
    }
    let extensions = std::env::var_os("PATHEXT")
        .unwrap_or_else(|| OsString::from(".COM;.EXE;.BAT;.CMD"))
        .to_string_lossy()
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let Some(dirs) = std::env::var_os("PATH") else {
        return path.to_path_buf();
    };
    for dir in std::env::split_paths(&dirs) {
        for ext in &extensions {
            let candidate = dir.join(format!("{program}{}", ext.to_ascii_lowercase()));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_root_exit_cannot_confirm_a_failed_job_termination() {
        let child = Spawned::empty_fixture(Some(Some(0)));
        assert!(!child.confirm_shutdown(false, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn the_log_masks_whole_lines_and_omits_oversized_output() {
        use crate::logbuf::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};
        use navak_redact::{KnownSecrets, Lang, Redactor, Rules};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let secret = "fixture-part-one_fixture-part-two";
        let mask = Redactor::new(
            Rules::builtin().unwrap(),
            KnownSecrets::from_values([secret]),
            Lang::En,
        );
        let logs = LogSink::new(
            Arc::new(mask),
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
            Some(&path),
        );
        let prefix = ".".repeat(MAX_LINE_BYTES - "fixture-part-one".len());
        let oversized = "z".repeat(MAX_INPUT_BYTES);
        let input = format!("{prefix}{secret}\n{oversized}{secret}\r\nready");
        pump(input.as_bytes(), LogStream::Stdout, logs.clone()).await;
        let rows = logs.tail(5, false);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].text, "[long line omitted]");
        assert_eq!(rows[2].text, "ready");
        let written = std::fs::read_to_string(path).unwrap();
        for part in ["fixture-part-one", "fixture-part-two"] {
            assert!(!written.contains(part));
            assert!(rows.iter().all(|row| !row.text.contains(part)));
        }
    }

    #[test]
    fn a_path_or_a_name_with_extension_is_kept() {
        assert_eq!(
            resolve_program(r".\serve.exe"),
            PathBuf::from(r".\serve.exe")
        );
        assert_eq!(resolve_program("tool.cmd"), PathBuf::from("tool.cmd"));
        assert_eq!(
            resolve_program("surely-not-a-program-anywhere"),
            PathBuf::from("surely-not-a-program-anywhere")
        );
    }

    #[test]
    fn cmd_is_found_on_path() {
        let found = resolve_program("cmd");
        assert!(
            found
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with("cmd.exe"),
            "{}",
            found.display()
        );
    }
}
