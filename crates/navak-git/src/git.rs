//! Running the system `git` as a child process.
//!
//! Arguments always travel as a list, never through a shell, and every child is started
//! through `navak_win::spawn`, so no console window flashes. Git is told not to prompt: no
//! terminal prompt for credentials, stdin closed unless the call feeds it, and no
//! `GIT_ASK_YESNO` helper inherited (Git for Windows would run it when a file is locked
//! during removal).
//!
//! Every call has a time limit. Git starts suspended inside its own job object, so when the
//! limit passes the whole tree goes at once: git and whatever it started (a hook, `sh`, a
//! `sleep` in that hook). Closing the job at the end of a call also ends anything git left
//! running behind it. A commit has its own, longer limit ([`Git::commit_timeout`]).

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use navak_win::Job;
use navak_win::spawn::NoWindow as _;

use crate::Error;

/// Longest stderr kept in an [`Error::Git`], in bytes.
const MAX_STDERR: usize = 2048;
/// Stderr read and kept before shortening; the rest is read and dropped.
const STDERR_KEEP: usize = 64 * 1024;
/// Default for [`Git::timeout`].
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Default for [`Git::commit_timeout`]: a `pre-commit` hook that runs a test suite often
/// needs minutes, far more than any other call.
pub const DEFAULT_COMMIT_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a stopped tree gets to be gone before the call gives up waiting for it.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// Options placed before every subcommand.
///
/// `core.fsmonitor` in a repository's config may name a program, which git would then run;
/// a repository the user only opened must not get to run code through Navak's own status
/// calls. Off also means no `fsmonitor--daemon` is left behind.
pub(crate) const GLOBAL_ARGS: [&str; 2] = ["-c", "core.fsmonitor=false"];

/// How to run `git`: which program, which extra environment and how long a call may take.
///
/// The default runs `git` from `PATH` with the user's own configuration. Tests point
/// `GIT_CONFIG_GLOBAL` at an empty file and set `GIT_CONFIG_NOSYSTEM` through [`Git::env`],
/// so the user's settings cannot change their outcome.
///
/// All methods that use it block until git exits or the time limit passes; call them off
/// the UI thread (for example in `tokio::task::spawn_blocking`).
#[derive(Debug, Clone)]
pub struct Git {
    program: PathBuf,
    env: Vec<(OsString, OsString)>,
    timeout: Duration,
    commit_timeout: Duration,
}

impl Default for Git {
    fn default() -> Self {
        Self::new()
    }
}

/// A finished git run whose exit code the caller wants to inspect itself.
pub(crate) struct Run {
    pub(crate) code: i32,
    pub(crate) stdout: Vec<u8>,
    /// Whether stdout went past the limit of the call and the rest was dropped.
    pub(crate) stdout_cut: bool,
    pub(crate) stderr: String,
}

/// What a call feeds git and how much output it keeps.
#[derive(Default)]
pub(crate) struct Input<'a> {
    /// Bytes written to git's stdin; `None` closes stdin.
    pub(crate) stdin: Option<&'a [u8]>,
    /// Stdout kept at most, in bytes; `None` keeps all of it.
    pub(crate) max_stdout: Option<usize>,
}

/// How a call with a time limit ended.
pub(crate) enum Outcome {
    /// Git exited by itself.
    Done(Run),
    /// The limit passed and the tree was ended.
    TimedOut(Stopped),
}

/// What is known about a tree ended at its time limit.
pub(crate) struct Stopped {
    /// Taken just before the tree was ended: nothing it made can be newer.
    pub(crate) at: SystemTime,
    /// Whether every process of the tree was seen gone afterwards.
    pub(crate) ended: bool,
}

enum Event {
    Stdout(Vec<u8>, bool),
    Stderr(Vec<u8>),
    Exit(io::Result<ExitStatus>),
}

impl Git {
    /// `git` from `PATH`.
    pub fn new() -> Self {
        Self::with_program("git")
    }

    /// A specific git executable.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            env: Vec::new(),
            timeout: DEFAULT_TIMEOUT,
            commit_timeout: DEFAULT_COMMIT_TIMEOUT,
        }
    }

    /// Adds an environment variable to every git run.
    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The longest one git call may take, hooks included ([`DEFAULT_TIMEOUT`] unless set).
    /// Past it git and everything it started are ended and the call fails with
    /// [`Error::Timeout`].
    #[must_use]
    pub fn timeout(mut self, limit: Duration) -> Self {
        self.timeout = limit;
        self
    }

    /// The longest a commit may take, its hooks included ([`DEFAULT_COMMIT_TIMEOUT`] unless
    /// set). Separate from [`Git::timeout`] because a `pre-commit` hook may run a whole test
    /// suite. Past it the commit fails with [`Error::CommitTimeout`].
    #[must_use]
    pub fn commit_timeout(mut self, limit: Duration) -> Self {
        self.commit_timeout = limit;
        self
    }

    pub(crate) fn commit_limit(&self) -> Duration {
        self.commit_timeout
    }

    /// Runs git in `cwd` (or the current directory) and returns its exit code and output.
    pub(crate) fn run<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
    ) -> Result<Run, Error> {
        self.run_with(cwd, args, Input::default())
    }

    /// As [`Git::run`], with stdin and an output limit.
    pub(crate) fn run_with<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
        input: Input<'_>,
    ) -> Result<Run, Error> {
        match self.exec(cwd, args, input, self.timeout)? {
            Outcome::Done(run) => Ok(run),
            Outcome::TimedOut(_) => Err(Error::Timeout {
                command: subcommand(args),
                seconds: self.timeout.as_secs(),
            }),
        }
    }

    /// As [`Git::run_with`] with its own time limit; a timeout is an outcome here, so the
    /// caller can clean up after the ended tree.
    pub(crate) fn exec<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
        input: Input<'_>,
        limit: Duration,
    ) -> Result<Outcome, Error> {
        let mut command = navak_win::spawn::command(&self.program);
        command
            .no_window_with(navak_win::CREATE_SUSPENDED)
            .args(GLOBAL_ARGS)
            .args(args)
            .stdin(if input.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env_remove("GIT_ASK_YESNO")
            // Status must not take the index lock an agent's own git may need.
            .env("GIT_OPTIONAL_LOCKS", "0");
        // Inherited variables that would redirect git to another repository.
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
        ] {
            command.env_remove(key);
        }
        for (key, value) in &self.env {
            command.env(key, value);
        }
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }

        // Made first so a failure here starts nothing, and listed as an agent's before git
        // runs: it starts the repository's hooks, which an agent may have written.
        let job = navak_win::pipe_peer::new_agent_job(None)
            .map_err(|e| Error::Spawn(io::Error::other(e.to_string())))?;
        let mut child = command.spawn().map_err(Error::Spawn)?;
        if let Err(error) = job.assign(&child) {
            stop(&mut child);
            return Err(Error::Spawn(io::Error::other(error.to_string())));
        }
        if let Err(error) = navak_win::resume_process(child.id()) {
            let _ = job.terminate(1);
            stop(&mut child);
            return Err(Error::Spawn(io::Error::other(error.to_string())));
        }
        let deadline = Instant::now() + limit;
        let (tx, rx) = mpsc::channel::<Event>();

        if let (Some(data), Some(mut pipe)) = (input.stdin, child.stdin.take()) {
            let data = data.to_vec();
            // A git that does not read stdin closes the pipe on exit; the write then fails
            // and the thread ends.
            thread::spawn(move || {
                let _ = pipe.write_all(&data);
            });
        }
        let mut pending = 1;
        if let Some(stdout) = child.stdout.take() {
            let tx = tx.clone();
            let limit = input.max_stdout.unwrap_or(usize::MAX);
            thread::spawn(move || {
                let (bytes, cut) = read_capped(stdout, limit);
                let _ = tx.send(Event::Stdout(bytes, cut));
            });
            pending += 1;
        }
        if let Some(stderr) = child.stderr.take() {
            let tx = tx.clone();
            thread::spawn(move || {
                let (bytes, _) = read_capped(stderr, STDERR_KEEP);
                let _ = tx.send(Event::Stderr(bytes));
            });
            pending += 1;
        }
        thread::spawn(move || {
            let _ = tx.send(Event::Exit(child.wait()));
        });

        let mut stdout = (Vec::new(), false);
        let mut stderr = Vec::new();
        let mut status = None;
        while pending > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Event::Stdout(bytes, cut)) => stdout = (bytes, cut),
                Ok(Event::Stderr(bytes)) => stderr = bytes,
                Ok(Event::Exit(result)) => status = Some(result.map_err(Error::Spawn)?),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // The reader and waiter threads end on their own once the job's
                    // processes are gone and the pipes close.
                    let at = SystemTime::now();
                    let ended = job.terminate(1).is_ok() && wait_until_empty(&job, STOP_WAIT);
                    return Ok(Outcome::TimedOut(Stopped { at, ended }));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            pending -= 1;
        }
        let code = status.and_then(|s| s.code()).unwrap_or(-1);
        Ok(Outcome::Done(Run {
            code,
            stdout: stdout.0,
            stdout_cut: stdout.1,
            stderr: shorten(&String::from_utf8_lossy(&stderr)),
        }))
    }

    /// Runs git and fails with [`Error::Git`] on a non-zero exit; returns stdout.
    pub(crate) fn ok<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
    ) -> Result<Vec<u8>, Error> {
        self.ok_with(cwd, args, Input::default())
    }

    /// As [`Git::ok`], with stdin and an output limit.
    pub(crate) fn ok_with<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
        input: Input<'_>,
    ) -> Result<Vec<u8>, Error> {
        let run = self.run_with(cwd, args, input)?;
        if run.code != 0 {
            return Err(failed(args, run));
        }
        Ok(run.stdout)
    }

    /// As [`Git::ok`], with stdout as trimmed UTF-8.
    pub(crate) fn text<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
    ) -> Result<String, Error> {
        let out = self.ok(cwd, args)?;
        String::from_utf8(out)
            .map(|text| text.trim().to_owned())
            .map_err(|_| Error::Parse {
                command: subcommand(args),
            })
    }
}

/// The [`Error::Git`] for a run that exited non-zero.
pub(crate) fn failed<S: AsRef<OsStr>>(args: &[S], run: Run) -> Error {
    Error::Git {
        command: subcommand(args),
        status: run.code,
        stderr: run.stderr,
    }
}

/// Waits until the terminated job holds no process (termination is asynchronous); false
/// when that cannot be confirmed within `limit`.
fn wait_until_empty(job: &Job, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
        match job.accounting() {
            Ok(counts) if counts.active_processes == 0 => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Reads `source` to the end, keeping at most `limit` bytes; the flag says whether more
/// came. Reading on keeps git from blocking on a full pipe.
fn read_capped(mut source: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut cut = false;
    let mut buf = [0_u8; 64 * 1024];
    loop {
        match source.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = limit.saturating_sub(kept.len());
                if n > room {
                    cut = true;
                }
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    (kept, cut)
}

/// The first two non-option arguments, for error messages (`worktree add`, `status`).
pub(crate) fn subcommand<S: AsRef<OsStr>>(args: &[S]) -> String {
    args.iter()
        .map(|arg| arg.as_ref().to_string_lossy())
        .filter(|arg| !arg.starts_with('-'))
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shorten(text: &str) -> String {
    let text = text.trim();
    if text.len() <= MAX_STDERR {
        return text.to_owned();
    }
    let mut end = MAX_STDERR;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_subcommand_should_skip_options() {
        assert_eq!(
            subcommand(&["worktree", "add", "--lock", "x"]),
            "worktree add"
        );
        assert_eq!(subcommand(&["--version"]), "");
    }

    #[test]
    fn long_stderr_should_be_cut_on_a_char_boundary() {
        let long = "я".repeat(MAX_STDERR);
        let short = shorten(&long);
        assert!(short.len() <= MAX_STDERR + '…'.len_utf8());
        assert!(short.ends_with('…'));
    }

    #[test]
    fn capped_reads_should_keep_the_limit_and_say_so() {
        let data = vec![7_u8; 100_000];
        let (kept, cut) = read_capped(&data[..], 70_000);
        assert_eq!(kept.len(), 70_000);
        assert!(cut);
        let (kept, cut) = read_capped(&data[..], usize::MAX);
        assert_eq!(kept.len(), 100_000);
        assert!(!cut);
    }

    #[test]
    fn every_call_should_turn_the_fsmonitor_off() {
        assert_eq!(GLOBAL_ARGS, ["-c", "core.fsmonitor=false"]);
    }
}
