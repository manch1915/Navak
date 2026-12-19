//! A live, multi-turn Claude Code conversation running as a child process.
//!
//! One `claude` process serves the whole conversation: every user turn is one
//! JSON line on its stdin, and its stdout is turned into [`AgentEvent`]s on a
//! bounded channel. The process (and anything it starts) is placed in a
//! [`Job`] with kill-on-close, so it cannot outlive the [`ClaudeSession`] that
//! owns it, whether the session is shut down, dropped, or Navak crashes.
//!
//! The stdin protocol is not officially documented. It was observed with CLI
//! 2.1.302 (see `tests/fixtures/claude/raw/probe.py`):
//! - a turn is `{"type":"user","message":{"role":"user","content":[{"type":"text","text":…}]}}`;
//! - an interrupt is `{"type":"control_request","request_id":…,"request":{"subtype":"interrupt"}}`,
//!   answered by a `control_response` and a `result` whose `terminal_reason`
//!   starts with `aborted`;
//! - closing stdin makes the process exit cleanly.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use crate::process::{Child, Job};
use navak_core::event::AgentEvent;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::env::{apply_clean_env, apply_kept_only};
use super::parse::{Output, is_turn_end_line, parse_output_line, unreadable_turn_end};
use crate::{Error, Result};

/// Capacity of the event channel. Big enough to absorb a burst of deltas while
/// the consumer renders, small enough that a stalled consumer applies
/// back-pressure to the reader instead of growing memory without bound.
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// How many stdin messages may wait for the writer task.
const WRITE_QUEUE_CAPACITY: usize = 16;

/// How long [`ClaudeSession::shutdown`] waits for a clean exit after closing stdin.
///
/// Generous because a CLI that is closed while still starting up first
/// finishes its startup: start-to-exit with stdin closed at once was measured
/// at 4.3 to 4.7 s on a loaded machine, and a 5 s grace killed it before it
/// could report why it failed.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// How long to wait for the process to disappear after the job was terminated.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// How many of the latest stderr lines a session keeps for error reports.
pub const STDERR_TAIL_LINES: usize = 20;

/// Permission mode of the session, mapped to the CLI's `--permission-mode` values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PermissionMode {
    /// Ask before risky actions. The CLI lists this as `manual` but still
    /// accepts `default`, which is what `system/init` reports back.
    #[default]
    Default,
    /// Apply file edits without asking.
    AcceptEdits,
    /// Read-only planning; no edits or commands.
    Plan,
    /// The CLI decides per action with its own classifier.
    Auto,
    /// Never ask. Only for disposable working directories.
    BypassPermissions,
}

impl PermissionMode {
    /// The value passed to `--permission-mode`, which is also what the CLI
    /// reports in [`navak_core::event::SessionInfo::permission_mode`].
    pub fn as_cli_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    /// The mode stored as `name` in a session (a name of `modes.list`, or
    /// the CLI's `manual` for the default); absent means the default.
    ///
    /// # Errors
    /// [`Error::UnknownMode`] for any other name: an unknown mode is
    /// refused, never taken as some other one.
    pub fn parse(name: Option<&str>) -> Result<Self> {
        Ok(match name {
            None | Some("default" | "manual") => Self::Default,
            Some("acceptEdits") => Self::AcceptEdits,
            Some("plan") => Self::Plan,
            Some("auto") => Self::Auto,
            Some("bypassPermissions") => Self::BypassPermissions,
            Some(other) => return Err(Error::UnknownMode(other.to_owned())),
        })
    }
}

/// Everything needed to start a `claude` conversation process.
///
/// Built with [`SpawnOptions::new`] and adjusted through its public fields.
#[derive(Clone, PartialEq, Eq)]
pub struct SpawnOptions {
    /// The `claude` executable, usually from [`super::locate`].
    pub executable: PathBuf,
    /// Working directory of the agent.
    pub cwd: PathBuf,
    /// `--model`, e.g. `haiku` or a full model id.
    pub model: Option<String>,
    /// `--effort`: `low`, `medium`, `high`, `xhigh` or `max`.
    pub effort: Option<String>,
    /// `--permission-mode`.
    pub permission_mode: PermissionMode,
    /// `--resume`: continue this earlier session.
    pub resume: Option<String>,
    /// `--fork-session`: resume into a copy with a new id. Requires `resume`.
    pub fork: bool,
    /// `--session-id`: use this UUID for a new session.
    pub session_id: Option<String>,
    /// `--mcp-config`: paths of JSON files or inline JSON strings.
    pub mcp_config: Vec<String>,
    /// `--strict-mcp-config`: ignore every MCP server not in `mcp_config`.
    pub strict_mcp_config: bool,
    /// `--setting-sources`: comma-separated `user,project,local`. An empty
    /// string loads none, which also keeps user hooks and plugins out.
    pub setting_sources: Option<String>,
    /// `--replay-user-messages`: echo every user line read from stdin back on
    /// stdout when a turn takes it in. Combined with
    /// [`ClaudeSession::send_user_text_with_uuid`] this tells which turn
    /// answers which message (see [`super::parse::UserAck`]).
    pub replay_user_messages: bool,
    /// `--permission-prompt-tool stdio`: a tool call the permission mode
    /// does not settle, and every `AskUserQuestion` or `ExitPlanMode`, comes
    /// to stdout as [`super::Output::Request`] and waits for
    /// [`Controls::respond`]. Without it the CLI refuses such a call by itself.
    pub permission_prompts: bool,
    /// `--add-dir`: more directories the agent's tools may use, e.g. where
    /// attachments of the session are kept.
    pub add_dirs: Vec<PathBuf>,
    /// Ask the CLI for a guess at the user's next message after each turn
    /// (an extra model request on the user's subscription). Needs both
    /// `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=1` in the environment and an
    /// `initialize` request with `promptSuggestions: true` before the first
    /// message: CLI 2.1.302 sent no suggestion with either one alone. The
    /// suggestion arrives as [`AgentEvent::PromptSuggestion`] after the turn's
    /// end; the CLI skips some turns (the first one of a process in every
    /// recording).
    pub prompt_suggestions: bool,
    /// `--settings`: a settings file (or inline JSON) that applies to this
    /// process only, over the files `setting_sources` loads. Navak's own hooks
    /// come this way, never through the user's or a project's settings.
    pub settings: Option<String>,
    /// Extra environment variables of the process, set after the host's
    /// control variables are removed. The place for a credential the process
    /// needs: unlike the command line, the environment of a process is not
    /// readable by every other process.
    pub env: Vec<(OsString, OsString)>,
    /// Inherit only these names from Navak's environment (compared without regard
    /// to case); `None` inherits all of it but an agent host's control variables.
    /// Set only by a provider launch
    /// ([`super::provider_env::ProviderLaunch::apply`]), so the user's other keys
    /// never reach the CLI; read it with [`inherit_only`](Self::inherit_only).
    pub(crate) inherit_only: Option<Vec<OsString>>,
    /// What a provider launch pinned in these options: [`args`](Self::args) then
    /// refuses them once the pins are undone.
    pub(crate) pinned: Option<super::provider_env::PinGuard>,
    /// Names removed from the process environment after inheritance and before
    /// [`env`](Self::env) is applied.
    pub env_remove: Vec<OsString>,
    /// Extra arguments appended verbatim, for flags Navak does not model yet.
    pub extra_args: Vec<OsString>,
    /// The Navak session the process works for. Its job is listed under this session in
    /// [`navak_win::pipe_peer::agent_jobs`] (under no session when `None`) before the process
    /// runs, so the engine tells everything it starts from the person's own programs.
    pub job_session: Option<String>,
}

// The environment may carry a credential: only its names are shown. Inline
// settings JSON (which holds the provider's address) is shown by size only; a
// settings file path, with any address in it masked.
impl std::fmt::Debug for SpawnOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        let settings = self.settings.as_deref().map(|text| {
            if text.trim_start().starts_with('{') {
                format!("<inline JSON, {} bytes>", text.len())
            } else {
                super::provider_env::mask_urls_in(text)
            }
        });
        f.debug_struct("SpawnOptions")
            .field("executable", &self.executable)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("effort", &self.effort)
            .field("permission_mode", &self.permission_mode)
            .field("resume", &self.resume)
            .field("fork", &self.fork)
            .field("session_id", &self.session_id)
            .field("mcp_config", &self.mcp_config)
            .field("strict_mcp_config", &self.strict_mcp_config)
            .field("setting_sources", &self.setting_sources)
            .field("replay_user_messages", &self.replay_user_messages)
            .field("permission_prompts", &self.permission_prompts)
            .field("add_dirs", &self.add_dirs)
            .field("prompt_suggestions", &self.prompt_suggestions)
            .field("settings", &settings)
            .field("env", &env)
            .field("inherit_only", &self.inherit_only)
            .field("pinned", &self.pinned.is_some())
            .field("env_remove", &self.env_remove)
            .field("extra_args", &self.extra_args)
            .field("job_session", &self.job_session)
            .finish()
    }
}

impl SpawnOptions {
    /// Options with the CLI's defaults for everything but the executable and directory.
    pub fn new(executable: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            cwd: cwd.into(),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Default,
            resume: None,
            fork: false,
            session_id: None,
            mcp_config: Vec::new(),
            strict_mcp_config: false,
            setting_sources: None,
            replay_user_messages: false,
            permission_prompts: false,
            add_dirs: Vec::new(),
            prompt_suggestions: false,
            settings: None,
            env: Vec::new(),
            inherit_only: None,
            pinned: None,
            env_remove: Vec::new(),
            extra_args: Vec::new(),
            job_session: None,
        }
    }

    /// The only names inherited from Navak's environment, when a provider launch
    /// set them; `None` inherits all of it but an agent host's control variables.
    pub fn inherit_only(&self) -> Option<&[OsString]> {
        self.inherit_only.as_deref()
    }

    /// The command-line arguments (without the executable) for these options.
    ///
    /// # Errors
    /// [`Error::InvalidOptions`] when `fork` is set without `resume`, or when a
    /// provider launch pinned these options and the pins were undone since: the
    /// settings replaced, the executable, the working folder or the settings sources
    /// changed, another permission mode, a forbidden extra argument, an environment
    /// entry of the launch changed, or a pinned, key or removed variable (or
    /// `NODE_OPTIONS`, `BUN_OPTIONS`) added to the environment.
    pub fn args(&self) -> Result<Vec<OsString>> {
        if self.fork && self.resume.is_none() {
            return Err(Error::InvalidOptions("fork requires a session to resume"));
        }
        if let Some(why) = self.pinned.as_ref().and_then(|guard| guard.violation(self)) {
            return Err(Error::InvalidOptions(why));
        }
        let mut args: Vec<OsString> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            // stream-json output requires --verbose in print mode.
            "--verbose",
            "--include-partial-messages",
            "--permission-mode",
            self.permission_mode.as_cli_str(),
        ]
        .into_iter()
        .map(OsString::from)
        .collect();

        let mut push = |flag: &str, value: &str| {
            args.push(flag.into());
            args.push(value.into());
        };
        if let Some(model) = &self.model {
            push("--model", model);
        }
        if let Some(effort) = &self.effort {
            push("--effort", effort);
        }
        if let Some(resume) = &self.resume {
            push("--resume", resume);
        }
        if let Some(session_id) = &self.session_id {
            push("--session-id", session_id);
        }
        if let Some(sources) = &self.setting_sources {
            push("--setting-sources", sources);
        }
        if let Some(settings) = &self.settings {
            push("--settings", settings);
        }
        if self.fork {
            args.push("--fork-session".into());
        }
        if self.strict_mcp_config {
            args.push("--strict-mcp-config".into());
        }
        if self.replay_user_messages {
            args.push("--replay-user-messages".into());
        }
        if self.permission_prompts {
            args.push("--permission-prompt-tool".into());
            args.push("stdio".into());
        }
        // `--mcp-config` is variadic and swallows every following word that is
        // not a flag, so each value gets its own flag and nothing positional
        // can follow it by accident.
        for config in &self.mcp_config {
            args.push("--mcp-config".into());
            args.push(config.into());
        }
        // Variadic like `--mcp-config`, so again one flag per value.
        for dir in &self.add_dirs {
            args.push("--add-dir".into());
            args.push(dir.into());
        }
        args.extend(self.extra_args.iter().cloned());
        Ok(args)
    }
}

/// Kills a session's whole process tree at once, from anywhere, without
/// owning the session.
///
/// It holds the job only weakly: the session alone keeps the job open, so a
/// terminator left lying around never keeps the tree alive, and does nothing
/// once the session is gone.
#[derive(Debug, Clone)]
pub struct Terminator(Weak<Job>, #[cfg(target_os = "linux")] rustix::process::Pid);

impl Terminator {
    /// A terminator for `job`, holding it only weakly.
    pub(crate) fn new(job: &Arc<Job>) -> Self {
        Self(
            Arc::downgrade(job),
            #[cfg(target_os = "linux")]
            job.pid,
        )
    }

    /// Terminates every process of the session's job. Returns whether there was
    /// a job to terminate; termination itself is asynchronous.
    pub fn terminate(&self) -> bool {
        match self.0.upgrade() {
            Some(job) => match job.terminate(1) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!(%err, "could not terminate the session's job");
                    false
                }
            },
            None => false,
        }
    }

    /// Whether the original process group has disappeared. A reused group ID
    /// can only delay confirmation until the manager's drain deadline. This
    /// probe never delivers a signal.
    #[cfg(target_os = "linux")]
    pub fn group_is_empty(&self) -> bool {
        rustix::process::test_kill_process_group(self.1) == Err(rustix::io::Errno::SRCH)
    }

    /// The job itself, while the session exists: holding it keeps the job
    /// open (and countable) after the session is gone.
    #[cfg(windows)]
    pub fn hold(&self) -> Option<Arc<Job>> {
        self.0.upgrade()
    }

    /// Processor time and process counts of the session's job, while the
    /// session exists.
    #[cfg(windows)]
    pub fn accounting(&self) -> Option<navak_win::JobAccounting> {
        self.0.upgrade().and_then(|job| job.accounting().ok())
    }
}

/// How [`ClaudeSession::shutdown`] ended the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownOutcome {
    /// The process exited on its own after stdin was closed.
    Exited(ExitStatus),
    /// The process did not exit in time and its job was terminated.
    Killed,
}

/// The latest stderr lines of a `claude` process, shared between the task
/// that reads stderr and whoever wants to explain why the process died.
///
/// Bounded: only the last `capacity` lines are kept, so a chatty CLI cannot
/// grow memory. Cheap to clone; clones see the same lines.
#[derive(Debug, Clone)]
pub struct StderrTail {
    lines: Arc<Mutex<VecDeque<String>>>,
    capacity: usize,
}

impl StderrTail {
    /// An empty buffer that keeps at most `capacity` lines.
    pub fn new(capacity: usize) -> Self {
        Self {
            lines: Arc::new(Mutex::new(VecDeque::with_capacity(capacity))),
            capacity,
        }
    }

    /// Appends one line, dropping the oldest when full.
    pub fn push(&self, line: String) {
        if self.capacity == 0 {
            return;
        }
        // A panic while holding this lock cannot leave the deque invalid, so a
        // poisoned lock is still safe to use.
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() == self.capacity {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// The kept lines, oldest first.
    pub fn lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }
}

/// A request for the writer task: one complete line plus where to report the result.
struct WriteRequest {
    line: Line,
    done: oneshot::Sender<std::io::Result<()>>,
    /// When the caller stops waiting. A line still queued then is dropped
    /// unwritten: the caller was told it failed, so it must not take effect.
    deadline: Option<tokio::time::Instant>,
}

/// A running `claude` conversation.
///
/// Send turns with [`send_user_text`](Self::send_user_text), read the replies
/// from the receiver returned by [`spawn`](Self::spawn), and end it with
/// [`shutdown`](Self::shutdown). Dropping it without `shutdown` kills the
/// whole process tree immediately.
#[derive(Debug)]
pub struct ClaudeSession {
    // Field order is drop order. `job` is declared last on purpose: everything
    // that talks to the process goes first, then closing the job handle kills
    // the process and every descendant (KILL_ON_JOB_CLOSE). Nothing here
    // relies on `child`'s own drop, which on Windows does not kill anything
    // beyond the direct child even with `kill_on_drop`.
    writer: mpsc::Sender<WriteRequest>,
    session_id: watch::Receiver<Option<String>>,
    waiters: ControlWaiters,
    pid: u32,
    stderr_tail: StderrTail,
    reader: JoinHandle<()>,
    stderr: JoinHandle<()>,
    writer_task: JoinHandle<()>,
    child: Child,
    // Shared only weakly, with `Terminator`s: this is the one strong owner.
    job: Arc<Job>,
}

impl ClaudeSession {
    /// Starts `claude` with `options` and returns the session and its event stream.
    ///
    /// The process gets piped stdio, no console window, the host-scrubbed
    /// environment (see [`super::env`]); it starts suspended, is put into a
    /// fresh job object and only then resumed, so nothing it starts can
    /// escape the job. The event channel closes when the process closes its stdout.
    ///
    /// # Errors
    /// [`Error::InvalidOptions`] for contradictory options, [`Error::Spawn`]
    /// when the process cannot start, [`Error::Job`] when it cannot be put
    /// into a job object (the process is killed in that case).
    ///
    /// Async only because it needs the Tokio runtime it is awaited on: the
    /// reader and writer tasks are spawned onto it. Nothing here blocks.
    pub async fn spawn(options: &SpawnOptions) -> Result<(Self, mpsc::Receiver<AgentEvent>)> {
        Self::spawn_mapped(options, |output| match output {
            Output::Event(event) => Some(event),
            // Without a consumer for them, requests are never enabled here.
            Output::Ack(_)
            | Output::Request(_)
            | Output::RequestCancelled(_)
            | Output::MalformedRequest(_) => None,
        })
        .await
    }

    /// Like [`spawn`](Self::spawn), but the stream also carries the CLI's
    /// acknowledgments of user messages sent with a `uuid`
    /// ([`send_user_text_with_uuid`](Self::send_user_text_with_uuid)), in the
    /// order the CLI wrote them relative to the events.
    ///
    /// # Errors
    /// As [`spawn`](Self::spawn).
    pub async fn spawn_with_acks(options: &SpawnOptions) -> Result<(Self, mpsc::Receiver<Output>)> {
        Self::spawn_mapped(options, Some).await
    }

    async fn spawn_mapped<T: Send + 'static>(
        options: &SpawnOptions,
        map: fn(Output) -> Option<T>,
    ) -> Result<(Self, mpsc::Receiver<T>)> {
        let args = options.args()?;
        let mut command = Command::from(crate::process::command(&options.executable));
        command
            .args(&args)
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
            crate::process::Adapter::Claude,
        )?;
        let Some((stdin, stdout, stderr)) = crate::process::take_stdio(&mut child) else {
            let _ = job.terminate(1);
            return Err(spawn_error(std::io::Error::other("stdio was not piped")));
        };

        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let (session_tx, session_rx) = watch::channel(None);
        let (writer, write_rx) = mpsc::channel(WRITE_QUEUE_CAPACITY);
        let stderr_tail = StderrTail::new(STDERR_TAIL_LINES);
        let waiters = ControlWaiters::default();

        if options.prompt_suggestions {
            // The first line on stdin, before any user message, as the Agent
            // SDK sends it. Nobody waits for the answer: the reader swallows
            // an answer without a waiter. The queue is new and empty, so the
            // line always fits.
            let line = initialize_request(&uuid::Uuid::new_v4().to_string(), true);
            let mut text = line.to_string();
            text.push('\n');
            let (done, _) = oneshot::channel();
            if writer
                .try_send(WriteRequest {
                    line: Line::Text(text),
                    done,
                    deadline: None,
                })
                .is_err()
            {
                tracing::warn!(pid, "could not queue the request for prompt suggestions");
            }
        }
        let session = Self {
            writer,
            session_id: session_rx,
            waiters: waiters.clone(),
            pid,
            stderr_tail: stderr_tail.clone(),
            reader: tokio::spawn(read_events(stdout, events_tx, session_tx, map, waiters)),
            stderr: tokio::spawn(log_stderr(stderr, stderr_tail)),
            writer_task: tokio::spawn(write_lines(stdin, write_rx)),
            child,
            job,
        };
        Ok((session, events_rx))
    }

    /// Sends one user turn.
    ///
    /// Returns once the line is written; the reply arrives as events. Cancel
    /// safe: if this future is dropped after the message was queued, the line
    /// is still written whole, so stdin never receives half a message.
    ///
    /// # Errors
    /// [`Error::SessionClosed`] or [`Error::Stdin`] when the process is gone.
    pub async fn send_user_text(&self, text: &str) -> Result<()> {
        self.write_json(&user_message(text, None)).await
    }

    /// Sends one user turn tagged with `uuid`. The CLI reports the message's
    /// progress under that id: `command_lifecycle` always, and an echo when the
    /// session runs with [`SpawnOptions::replay_user_messages`].
    ///
    /// # Errors
    /// Same as [`send_user_text`](Self::send_user_text).
    pub async fn send_user_text_with_uuid(&self, text: &str, uuid: &str) -> Result<()> {
        self.write_json(&user_message(text, Some(uuid))).await
    }

    /// Asks the CLI to stop the current turn.
    ///
    /// Returns after the request is written. The turn then ends with an
    /// [`AgentEvent::TurnCompleted`] whose outcome is `Interrupted`. Sending it
    /// while idle is harmless.
    ///
    /// # Errors
    /// Same as [`send_user_text`](Self::send_user_text).
    pub async fn interrupt(&self) -> Result<()> {
        let request_id = uuid::Uuid::new_v4().to_string();
        self.write_json(&interrupt_request(&request_id)).await
    }

    /// A handle that sends control requests without borrowing the session,
    /// so a caller can wait for the answer while it goes on with other work.
    pub fn controls(&self) -> Controls {
        Controls {
            writer: self.writer.clone(),
            waiters: self.waiters.clone(),
        }
    }

    /// Sends a control request and waits for its answer; see
    /// [`Controls::request`].
    ///
    /// # Errors
    /// As [`Controls::request`].
    pub async fn control(
        &self,
        request: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value> {
        self.controls()
            .request(request, tokio::time::Instant::now() + timeout)
            .await
    }

    /// The CLI's `initialize` answer: its commands, models, permission mode
    /// and more. Sent once, before any user message, as the Agent SDK does.
    ///
    /// # Errors
    /// As [`Controls::request`].
    pub async fn initialize(&self, timeout: Duration) -> Result<serde_json::Value> {
        self.control(json!({"subtype": "initialize", "hooks": null}), timeout)
            .await
    }

    /// The id of the conversation, known once the first `SessionStarted` event
    /// was read. With `fork` it is the new id, not the resumed one.
    pub fn session_id(&self) -> Option<String> {
        self.session_id.borrow().clone()
    }

    /// A watch on the session id, for waiting until it is known.
    pub fn session_id_watch(&self) -> watch::Receiver<Option<String>> {
        self.session_id.clone()
    }

    /// The last [`STDERR_TAIL_LINES`] lines the CLI wrote to stderr, which is
    /// where it explains why it quit (unknown session, bad model, no login).
    ///
    /// The handle stays valid after [`shutdown`](Self::shutdown), when it is
    /// complete: shutdown waits for stderr to close.
    pub fn stderr_tail(&self) -> StderrTail {
        self.stderr_tail.clone()
    }

    /// Process id of the `claude` child.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// A handle that kills this session's process tree without owning the
    /// session, for stopping it while [`shutdown`](Self::shutdown) owns it.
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

    /// Ends the conversation: closes stdin, waits up to `grace` for a clean
    /// exit, then kills the process tree.
    ///
    /// Descendants that outlive a clean exit of `claude` itself are killed too,
    /// because the job is closed when this returns.
    ///
    /// # Errors
    /// [`Error::Wait`] when the process state cannot be queried, [`Error::Job`]
    /// when the job cannot be terminated. The tree is still killed when the
    /// job is dropped on return.
    pub async fn shutdown_with_grace(self, grace: Duration) -> Result<ShutdownOutcome> {
        let Self {
            writer,
            reader,
            stderr,
            writer_task,
            mut child,
            job,
            ..
        } = self;
        // Dropping the only sender ends the writer task, which drops stdin.
        drop(writer);
        let outcome = match tokio::time::timeout(grace, async {
            // A panicked writer still dropped stdin while unwinding.
            let _ = writer_task.await;
            child.wait().await
        })
        .await
        {
            Ok(status) => ShutdownOutcome::Exited(status.map_err(Error::Wait)?),
            Err(_elapsed) => {
                tracing::warn!(pid = ?child.id(), "claude did not exit after stdin closed; killing");
                job.terminate(1).map_err(Error::Job)?;
                // Termination is asynchronous; reap so the PID really is gone.
                let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
                ShutdownOutcome::Killed
            }
        };
        // Both tasks end on their own once the pipes close; awaiting them makes
        // sure every event was delivered before the caller moves on.
        let _ = tokio::time::timeout(KILL_WAIT, async {
            let _ = reader.await;
            let _ = stderr.await;
        })
        .await;
        drop(job);
        Ok(outcome)
    }

    /// Writes one user message made of `blocks` (text and pictures), tagged
    /// with `uuid` like [`ClaudeSession::send_user_text_with_uuid`].
    ///
    /// # Errors
    /// As [`ClaudeSession::send_user_text`].
    pub async fn send_user_blocks_with_uuid(&self, blocks: &[UserBlock], uuid: &str) -> Result<()> {
        let parts = user_line_parts(blocks, Some(uuid)).map_err(Error::Encode)?;
        self.write(Line::Parts(parts)).await
    }

    async fn write_json(&self, message: &serde_json::Value) -> Result<()> {
        let mut line = serde_json::to_string(message).map_err(Error::Encode)?;
        line.push('\n');
        self.write_line(line).await
    }

    async fn write_line(&self, line: String) -> Result<()> {
        self.write(Line::Text(line)).await
    }

    async fn write(&self, line: Line) -> Result<()> {
        let (done, result) = oneshot::channel();
        self.writer
            .send(WriteRequest {
                line,
                done,
                deadline: None,
            })
            .await
            .map_err(|_| Error::SessionClosed)?;
        match result.await {
            Ok(written) => written.map_err(Error::Stdin),
            Err(_) => Err(Error::SessionClosed),
        }
    }
}

/// The stdin line for a user turn, optionally tagged with a `uuid`.
fn user_message(text: &str, uuid: Option<&str>) -> serde_json::Value {
    let mut message = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "text", "text": text }],
        },
    });
    if let (Some(uuid), Some(object)) = (uuid, message.as_object_mut()) {
        object.insert("uuid".to_owned(), json!(uuid));
    }
    message
}

/// One block of a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserBlock {
    /// Text.
    Text(String),
    /// A picture read from a file when the message is written, so its bytes
    /// are never held whole: `media_type` such as `image/png`, and the
    /// file's exact size, which must not change before the write.
    Image {
        /// MIME type of the picture.
        media_type: String,
        /// The file.
        path: PathBuf,
        /// Its size in bytes.
        bytes: u64,
    },
}

/// What the writer task writes as one line.
#[derive(Debug)]
enum Line {
    /// A whole line, newline included.
    Text(String),
    /// A line put together while it is written; see [`user_line_parts`].
    Parts(Vec<Part>),
}

/// A piece of a line.
#[derive(Debug, PartialEq, Eq)]
enum Part {
    /// Text as is.
    Text(String),
    /// A file's bytes, in base64.
    Base64 {
        /// The file.
        path: PathBuf,
        /// Its size, checked before anything is written.
        bytes: u64,
    },
}

/// Bytes of a picture read and encoded at a time: 768 KiB, 1 MiB of base64.
const ENCODE_CHUNK_BYTES: usize = 768 * 1024;

/// The stdin line for a user message of several blocks, as pieces: JSON text
/// around the pictures, which are encoded from their files while the line is
/// written. Neither a picture nor its base64 is ever held whole.
fn user_line_parts(blocks: &[UserBlock], uuid: Option<&str>) -> serde_json::Result<Vec<Part>> {
    let mut parts = Vec::new();
    let mut text = String::from(r#"{"type":"user","message":{"role":"user","content":["#);
    for (n, block) in blocks.iter().enumerate() {
        if n > 0 {
            text.push(',');
        }
        match block {
            UserBlock::Text(body) => {
                text.push_str(r#"{"type":"text","text":"#);
                text.push_str(&serde_json::to_string(body)?);
                text.push('}');
            }
            UserBlock::Image {
                media_type,
                path,
                bytes,
            } => {
                text.push_str(r#"{"type":"image","source":{"type":"base64","media_type":"#);
                text.push_str(&serde_json::to_string(media_type)?);
                text.push_str(r#","data":""#);
                parts.push(Part::Text(std::mem::take(&mut text)));
                parts.push(Part::Base64 {
                    path: path.clone(),
                    bytes: *bytes,
                });
                text.push_str("\"}}");
            }
        }
    }
    text.push_str("]}");
    if let Some(uuid) = uuid {
        text.push_str(r#","uuid":"#);
        text.push_str(&serde_json::to_string(uuid)?);
    }
    text.push_str("}\n");
    parts.push(Part::Text(text));
    Ok(parts)
}

/// Writes one line. Every file of the line is opened and its size checked
/// before the first byte goes out, so a missing or changed picture fails the
/// message instead of leaving half a line on the agent's input.
async fn write_line_to(out: &mut (impl AsyncWrite + Unpin), line: Line) -> std::io::Result<()> {
    let parts = match line {
        Line::Text(text) => {
            out.write_all(text.as_bytes()).await?;
            return out.flush().await;
        }
        Line::Parts(parts) => parts,
    };
    let mut files = Vec::new();
    for part in &parts {
        if let Part::Base64 { path, bytes } = part {
            let file = std::fs::File::open(path)?;
            if file.metadata()?.len() != *bytes {
                return Err(std::io::Error::other("an attached picture changed size"));
            }
            files.push(file);
        }
    }
    let mut files = files.into_iter();
    for part in parts {
        match part {
            Part::Text(text) => out.write_all(text.as_bytes()).await?,
            Part::Base64 { bytes, .. } => {
                let Some(mut file) = files.next() else {
                    return Err(std::io::Error::other("an attached picture is gone"));
                };
                let mut left = bytes;
                while left > 0 {
                    let want = usize::try_from(left)
                        .unwrap_or(ENCODE_CHUNK_BYTES)
                        .min(ENCODE_CHUNK_BYTES);
                    let (back, chunk) = tokio::task::spawn_blocking(move || {
                        let mut chunk = vec![0; want];
                        let read = std::io::Read::read_exact(&mut file, &mut chunk);
                        (file, read.map(|()| crate::base64::encode(&chunk)))
                    })
                    .await
                    .map_err(std::io::Error::other)?;
                    file = back;
                    out.write_all(chunk?.as_bytes()).await?;
                    left -= want as u64;
                }
            }
        }
    }
    out.flush().await
}

/// The stdin line that interrupts the current turn.
/// The environment variable that lets the CLI make prompt suggestions.
const PROMPT_SUGGESTION_ENV: &str = "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION";

/// The environment of the `claude` process: what it inherits, what is removed,
/// then the options' own variables.
fn configure_env(command: &mut std::process::Command, options: &SpawnOptions) {
    match &options.inherit_only {
        Some(keep) => apply_kept_only(command, keep),
        None => apply_clean_env(command),
    }
    for name in &options.env_remove {
        command.env_remove(name);
    }
    command.envs(options.env.iter().map(|(name, value)| (name, value)));
    if options.prompt_suggestions {
        command.env(PROMPT_SUGGESTION_ENV, "1");
    }
}

/// The `initialize` control request; with `prompt_suggestions` it also asks
/// for a suggested next message after each turn.
fn initialize_request(request_id: &str, prompt_suggestions: bool) -> serde_json::Value {
    let mut request = json!({ "subtype": "initialize", "hooks": null });
    if prompt_suggestions && let Some(object) = request.as_object_mut() {
        object.insert("promptSuggestions".to_owned(), json!(true));
    }
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": request,
    })
}

fn interrupt_request(request_id: &str) -> serde_json::Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "interrupt" },
    })
}

/// Owns stdin and writes queued lines one at a time, so a cancelled caller can
/// never leave a partial line behind. Ends (closing stdin) when every sender is gone.
async fn write_lines(
    mut stdin: impl AsyncWrite + Unpin,
    mut requests: mpsc::Receiver<WriteRequest>,
) {
    while let Some(WriteRequest {
        line,
        done,
        deadline,
    }) = requests.recv().await
    {
        if deadline.is_some_and(|at| tokio::time::Instant::now() >= at) {
            // Nothing of it was written, so the stream stays whole.
            let _ = done.send(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the line waited past its deadline",
            )));
            continue;
        }
        let written = write_line_to(&mut stdin, line).await;
        let failed = written.is_err();
        // The caller may have stopped waiting; the write itself still counts.
        let _ = done.send(written);
        if failed {
            break;
        }
    }
}

/// Turns stdout lines into events (and, through `map`, acknowledgments)
/// until stdout closes.
/// Sends control requests to one `claude` process; cheap to clone, and
/// independent of the [`ClaudeSession`] borrow.
#[derive(Debug, Clone)]
pub struct Controls {
    writer: mpsc::Sender<WriteRequest>,
    waiters: ControlWaiters,
}

/// Forgets a waiter when the request ends in any way, answered or not.
struct Waiting<'a> {
    waiters: &'a ControlWaiters,
    request_id: String,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.waiters.forget(&self.request_id);
    }
}

impl Controls {
    /// Answers a request of the CLI ([`super::Output::Request`]):
    /// `{"type":"control_response","response":{"subtype":"success","request_id":…,"response":response}}`.
    /// Only the write is awaited, by `deadline`; the CLI sends no answer back
    /// (it echoes the line, which the reader skips).
    ///
    /// # Errors
    /// [`Error::Stdin`] (`TimedOut`) when the line was not written by the
    /// deadline, [`Error::SessionClosed`] when the process is gone.
    pub async fn respond(
        &self,
        request_id: &str,
        response: serde_json::Value,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        let line = json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response},
        });
        let mut text = serde_json::to_string(&line).map_err(Error::Encode)?;
        text.push('\n');
        let (done, written) = oneshot::channel();
        let write = async {
            self.writer
                .send(WriteRequest {
                    line: Line::Text(text),
                    done,
                    deadline: Some(deadline),
                })
                .await
                .map_err(|_| Error::SessionClosed)?;
            match written.await {
                Ok(result) => result.map_err(Error::Stdin),
                Err(_) => Err(Error::SessionClosed),
            }
        };
        match tokio::time::timeout_at(deadline, write).await {
            Ok(result) => result,
            Err(_) => Err(Error::Stdin(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the agent stopped reading its input",
            ))),
        }
    }

    /// Sends `{"type":"control_request","request_id":…,"request":request}`
    /// and waits for the `control_response` with the same id. Everything —
    /// handing the line to the writer, the write itself and the answer — ends
    /// by `deadline`.
    ///
    /// # Errors
    /// [`Error::Stdin`] (`TimedOut`) when the line was not written by the
    /// deadline: the process stopped reading its input. [`Error::ControlTimeout`]
    /// when it was written and not answered in time. [`Error::Control`] when
    /// the CLI refused, [`Error::SessionClosed`] when the process is gone.
    pub async fn request(
        &self,
        request: serde_json::Value,
        deadline: tokio::time::Instant,
    ) -> Result<serde_json::Value> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let answer = self.waiters.add(&request_id);
        let _waiting = Waiting {
            waiters: &self.waiters,
            request_id: request_id.clone(),
        };
        let line = json!({
            "type": "control_request",
            "request_id": request_id,
            "request": request,
        });
        let mut text = serde_json::to_string(&line).map_err(Error::Encode)?;
        text.push('\n');
        let (done, written) = oneshot::channel();
        let stalled = || {
            Error::Stdin(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the agent stopped reading its input",
            ))
        };
        let write = async {
            self.writer
                .send(WriteRequest {
                    line: Line::Text(text),
                    done,
                    deadline: Some(deadline),
                })
                .await
                .map_err(|_| Error::SessionClosed)?;
            match written.await {
                Ok(result) => result.map_err(Error::Stdin),
                Err(_) => Err(Error::SessionClosed),
            }
        };
        match tokio::time::timeout_at(deadline, write).await {
            Ok(result) => result?,
            Err(_) => return Err(stalled()),
        }
        match tokio::time::timeout_at(deadline, answer).await {
            Ok(Ok(Ok(response))) => Ok(response),
            Ok(Ok(Err(message))) => Err(Error::Control(message)),
            // The reader ended: the process is gone.
            Ok(Err(_)) => Err(Error::SessionClosed),
            Err(_) => Err(Error::ControlTimeout),
        }
    }

    /// Switches the model of the live conversation (`set_model`); the
    /// response already being written finishes on the old one.
    ///
    /// # Errors
    /// As [`request`](Self::request).
    pub async fn set_model(&self, model: &str, deadline: tokio::time::Instant) -> Result<()> {
        self.request(json!({"subtype": "set_model", "model": model}), deadline)
            .await
            .map(drop)
    }

    /// Switches the permission mode of the live conversation
    /// (`set_permission_mode`, with the CLI's mode names).
    ///
    /// # Errors
    /// As [`request`](Self::request).
    pub async fn set_permission_mode(
        &self,
        mode: PermissionMode,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        self.request(
            json!({"subtype": "set_permission_mode", "mode": mode.as_cli_str()}),
            deadline,
        )
        .await
        .map(drop)
    }

    /// Sets the effort level from the next call to the model on
    /// (`apply_flag_settings` with `effortLevel`).
    ///
    /// # Errors
    /// As [`request`](Self::request).
    pub async fn set_effort(&self, effort: &str, deadline: tokio::time::Instant) -> Result<()> {
        self.request(
            json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": effort}}),
            deadline,
        )
        .await
        .map(drop)
    }
}

/// Control requests waiting for their `control_response`, by request id.
#[derive(Debug, Clone, Default)]
struct ControlWaiters(Arc<Mutex<HashMap<String, ControlAnswer>>>);

type ControlAnswer = oneshot::Sender<std::result::Result<serde_json::Value, String>>;

impl ControlWaiters {
    fn add(
        &self,
        request_id: &str,
    ) -> oneshot::Receiver<std::result::Result<serde_json::Value, String>> {
        let (tx, rx) = oneshot::channel();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(request_id.to_owned(), tx);
        rx
    }

    fn forget(&self, request_id: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(request_id);
    }

    /// Takes a `control_response` line, handing it to the request waiting
    /// for it; `false` when the line is not one. A response nobody waits for
    /// (the CLI echoes each answer to its own requests, or a reply came after
    /// its deadline) is taken too: it is plumbing, not part of the feed.
    fn answer(&self, line: &str) -> bool {
        // Cheap test first: most lines are not answers.
        if !line.contains("\"control_response\"") {
            return false;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            return false;
        };
        if value.get("type").and_then(serde_json::Value::as_str) != Some("control_response") {
            return false;
        }
        let Some(response) = value.get("response") else {
            return false;
        };
        let Some(request_id) = response
            .get("request_id")
            .and_then(serde_json::Value::as_str)
        else {
            return false;
        };
        let Some(waiter) = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(request_id)
        else {
            tracing::trace!("a control response nobody waits for");
            return true;
        };
        let answer = if response.get("subtype").and_then(serde_json::Value::as_str) == Some("error")
        {
            Err(response
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown error")
                .chars()
                .take(300)
                .collect())
        } else {
            Ok(response
                .get("response")
                .cloned()
                .unwrap_or(serde_json::Value::Null))
        };
        let _ = waiter.send(answer);
        true
    }
}

async fn read_events<T: Send + 'static>(
    stdout: impl AsyncRead + Unpin,
    events: mpsc::Sender<T>,
    session_id: watch::Sender<Option<String>>,
    map: fn(Output) -> Option<T>,
    waiters: ControlWaiters,
) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    // Once the consumer is gone, keep draining stdout: a full pipe would block
    // the CLI mid-turn and it would never notice stdin closing.
    let mut consumer_alive = true;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(%err, "reading claude stdout failed");
                break;
            }
        }
        let line = String::from_utf8_lossy(&buf);
        if waiters.answer(&line) {
            continue;
        }
        let parsed = match parse_output_line(&line) {
            Ok(parsed) => parsed,
            // A lost turn end would keep the session in a turn forever, so
            // it still ends the turn, as failed. Only the size is logged:
            // the line is the agent's text.
            Err(err) if is_turn_end_line(&line) => {
                tracing::warn!(%err, bytes = line.len(), "unreadable claude turn end");
                let id = session_id.borrow().clone();
                vec![Output::Event(unreadable_turn_end(id))]
            }
            Err(err) => {
                tracing::warn!(%err, "skipping unparseable claude output line");
                continue;
            }
        };
        for output in parsed {
            if let Output::Event(AgentEvent::SessionStarted(info)) = &output {
                session_id.send_replace(Some(info.session_id.clone()));
            }
            if let Output::Event(AgentEvent::Unknown { wire_type }) = &output {
                log_unknown(wire_type, &line);
            }
            let Some(item) = map(output) else {
                continue;
            };
            if consumer_alive && events.send(item).await.is_err() {
                consumer_alive = false;
            }
        }
    }
    // No answer can come any more: waiting requests fail at once.
    waiters
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// Notes a line the parser does not model: its kind and size only. Any
/// kind, known or new, may carry what the user typed or a tool read, so no
/// part of the line itself reaches the log.
fn log_unknown(wire_type: &str, line: &str) {
    let (kind, bytes) = unknown_fields(wire_type, line);
    tracing::debug!(wire_type = kind, bytes, "unknown claude output line");
}

/// The fields [`log_unknown`] writes. The kind comes from the parser and is
/// cut short, since it is the agent's text too.
fn unknown_fields<'a>(wire_type: &'a str, line: &str) -> (&'a str, usize) {
    let mut end = wire_type.len().min(64);
    while !wire_type.is_char_boundary(end) {
        end -= 1;
    }
    (&wire_type[..end], line.len())
}

/// Logs stderr at debug level and keeps its tail; the CLI prints diagnostics
/// there, not protocol.
async fn log_stderr(stderr: impl AsyncRead + Unpin, tail: StderrTail) {
    let mut lines = BufReader::new(stderr);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match lines.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end();
                // Only the size: the agent may print paths or text it was given.
                tracing::debug!(target: "navak_agents::claude::stderr", bytes = line.len(), "stderr line");
                if !line.is_empty() {
                    tail.push(line.to_owned());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unknown_line_should_be_logged_by_kind_and_size_only() {
        let line = r#"{"type":"brand_new","payload":{"text":"SENTINEL-75"}}"#;
        let (kind, bytes) = unknown_fields("brand_new", line);
        assert_eq!((kind, bytes), ("brand_new", line.len()));
        assert!(!format!("{kind} {bytes}").contains("SENTINEL"));
    }

    use super::*;
    use crate::claude::parse::UNREADABLE_TURN_END;
    use navak_core::event::{TurnOutcome, TurnSummary};

    fn strings(options: &SpawnOptions) -> Vec<String> {
        options
            .args()
            .unwrap()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn options() -> SpawnOptions {
        SpawnOptions::new("claude.exe", ".")
    }

    /// The value that follows `flag`, if the flag is present.
    fn value_of(args: &[String], flag: &str) -> Option<String> {
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|i| args.get(i + 1).cloned())
    }

    #[test]
    fn default_args_select_streaming_print_mode() {
        assert_eq!(
            strings(&options()),
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--permission-mode",
                "default",
            ]
        );
    }

    #[test]
    fn permission_modes_map_to_cli_strings() {
        let all = [
            (PermissionMode::Default, "default"),
            (PermissionMode::AcceptEdits, "acceptEdits"),
            (PermissionMode::Plan, "plan"),
            (PermissionMode::Auto, "auto"),
            (PermissionMode::BypassPermissions, "bypassPermissions"),
        ];
        for (mode, expected) in all {
            assert_eq!(mode.as_cli_str(), expected);
        }
    }

    #[test]
    fn model_and_effort_are_passed_as_values() {
        let mut opts = options();
        opts.model = Some("haiku".into());
        opts.effort = Some("low".into());
        let args = strings(&opts);
        assert_eq!(
            (value_of(&args, "--model"), value_of(&args, "--effort")),
            (Some("haiku".into()), Some("low".into()))
        );
    }

    #[test]
    fn resume_with_fork_adds_both_flags() {
        let mut opts = options();
        opts.resume = Some("abc".into());
        opts.fork = true;
        let args = strings(&opts);
        assert!(
            value_of(&args, "--resume").as_deref() == Some("abc")
                && args.iter().any(|arg| arg == "--fork-session")
        );
    }

    #[test]
    fn fork_without_resume_is_rejected() {
        let mut opts = options();
        opts.fork = true;
        assert!(matches!(opts.args(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn settings_should_be_passed_and_the_environment_should_show_only_names() {
        let mut opts = options();
        opts.settings = Some("C:/navak/hooks.json".into());
        opts.env = vec![("NAVAK_HOOK_TOKEN".into(), "secret-token-value".into())];

        assert_eq!(
            value_of(&strings(&opts), "--settings").as_deref(),
            Some("C:/navak/hooks.json")
        );
        let shown = format!("{opts:?}");
        assert!(shown.contains("NAVAK_HOOK_TOKEN"), "{shown}");
        assert!(!shown.contains("secret-token-value"), "{shown}");
        assert!(!strings(&opts).iter().any(|arg| arg.contains("secret")));
    }

    #[cfg(windows)]
    #[test]
    fn the_child_environment_holds_only_what_is_kept() {
        const MARKER: &str = "NAVAK_TEST_PARENT_MARKER";
        const REMOVED: &str = "NAVAK_TEST_REMOVED_MARKER";
        if !crate::test_support::in_child_with(
            "claude::session::tests::the_child_environment_holds_only_what_is_kept",
            &[(MARKER, "parent-only"), (REMOVED, "to-be-removed")],
        ) {
            return;
        }
        let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let names_seen = |opts: &SpawnOptions| -> Vec<String> {
            let mut command = navak_win::spawn::command(&comspec);
            command.args(["/d", "/c", "set"]);
            configure_env(&mut command, opts);
            let output = command.output().unwrap();
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(name, _)| name.to_ascii_uppercase())
                .collect()
        };

        let mut kept = options();
        kept.inherit_only = Some(vec!["PATH".into(), "SystemRoot".into(), "ComSpec".into()]);
        kept.env = vec![("ANTHROPIC_BASE_URL".into(), "http://127.0.0.1:1".into())];
        let seen = names_seen(&kept);
        assert!(seen.iter().any(|n| n == "PATH"), "{seen:?}");
        assert!(seen.iter().any(|n| n == "ANTHROPIC_BASE_URL"), "{seen:?}");
        assert!(
            !seen.iter().any(|n| n == MARKER),
            "a variable outside the kept names reached the child"
        );

        let mut inheriting = options();
        inheriting.env_remove = vec![REMOVED.into()];
        let seen = names_seen(&inheriting);
        assert!(
            seen.iter().any(|n| n == MARKER),
            "without a kept list the parent's variables must reach the child"
        );
        assert!(
            !seen.iter().any(|n| n == REMOVED),
            "a removed variable reached the child"
        );
        let shown = format!("{kept:?}");
        assert!(!shown.contains("127.0.0.1"), "{shown}");
    }

    #[test]
    fn explicit_session_id_is_passed() {
        let mut opts = options();
        opts.session_id = Some("00000000-0000-4000-8000-000000000000".into());
        assert_eq!(
            value_of(&strings(&opts), "--session-id").as_deref(),
            Some("00000000-0000-4000-8000-000000000000")
        );
    }

    #[test]
    fn empty_setting_sources_is_kept_as_an_empty_argument() {
        let mut opts = options();
        opts.setting_sources = Some(String::new());
        assert_eq!(
            value_of(&strings(&opts), "--setting-sources").as_deref(),
            Some("")
        );
    }

    #[test]
    fn every_mcp_config_gets_its_own_flag() {
        let mut opts = options();
        opts.mcp_config = vec!["a.json".into(), r#"{"mcpServers":{}}"#.into()];
        opts.strict_mcp_config = true;
        let args = strings(&opts);
        let flags = args.iter().filter(|arg| *arg == "--mcp-config").count();
        assert!(flags == 2 && args.iter().any(|arg| arg == "--strict-mcp-config"));
    }

    #[test]
    fn extra_args_come_last_and_verbatim() {
        let mut opts = options();
        opts.model = Some("haiku".into());
        opts.extra_args = vec!["--max-turns".into(), "3".into()];
        let args = strings(&opts);
        assert_eq!(&args[args.len() - 2..], ["--max-turns", "3"]);
    }

    #[test]
    fn the_initialize_request_should_ask_for_suggestions_only_when_told() {
        assert_eq!(
            initialize_request("r", true),
            json!({"type": "control_request", "request_id": "r",
                   "request": {"subtype": "initialize", "hooks": null, "promptSuggestions": true}})
        );
        assert_eq!(
            initialize_request("r", false)["request"],
            json!({"subtype": "initialize", "hooks": null})
        );
    }

    #[test]
    fn user_message_matches_the_probed_shape() {
        assert_eq!(
            user_message("hi", None),
            json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]}})
        );
    }

    #[test]
    fn user_message_with_uuid_carries_it_at_the_top_level() {
        assert_eq!(
            user_message("hi", Some("u-1")),
            json!({
                "type": "user",
                "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                "uuid": "u-1"
            })
        );
    }

    async fn written(blocks: &[UserBlock]) -> std::io::Result<String> {
        let parts = user_line_parts(blocks, Some("u-1")).unwrap();
        let mut out: Vec<u8> = Vec::new();
        let result = write_line_to(&mut out, Line::Parts(parts)).await;
        result.map(|()| String::from_utf8(out).unwrap())
    }

    fn picture_file(dir: &std::path::Path, bytes: &[u8]) -> UserBlock {
        let path = dir.join("p.png");
        std::fs::write(&path, bytes).unwrap();
        UserBlock::Image {
            media_type: "image/png".to_owned(),
            path,
            bytes: bytes.len() as u64,
        }
    }

    #[tokio::test]
    async fn a_message_with_a_picture_should_match_the_documented_stream_json_shape() {
        let dir = tempfile::tempdir().unwrap();
        let png = crate::base64::decode("iVBORw0KGgo=").unwrap();
        let blocks = [
            UserBlock::Text("what is \"this\"?".to_owned()),
            picture_file(dir.path(), &png),
        ];

        let line = written(&blocks).await.unwrap();

        assert_eq!(
            line,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"what is \\\"this\\\"?\"},{\"type\":\"image\",\"source\":{\"type\":\"base64\",\"media_type\":\"image/png\",\"data\":\"iVBORw0KGgo=\"}}]},\"uuid\":\"u-1\"}\n"
        );
    }

    #[tokio::test]
    async fn a_picture_larger_than_one_chunk_should_be_encoded_whole_in_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let bytes: Vec<u8> = (0..(2 * ENCODE_CHUNK_BYTES + 5))
            .map(|n| (n % 251) as u8)
            .collect();

        let line = written(&[picture_file(dir.path(), &bytes)]).await.unwrap();

        assert_eq!(line.matches('\n').count(), 1);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        let data = value["message"]["content"][0]["source"]["data"]
            .as_str()
            .unwrap();
        assert_eq!(crate::base64::decode(data).unwrap(), bytes);
    }

    #[tokio::test]
    async fn a_picture_that_changed_size_should_fail_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let UserBlock::Image {
            media_type,
            path,
            bytes,
        } = picture_file(dir.path(), b"12345")
        else {
            unreachable!()
        };
        let changed = UserBlock::Image {
            media_type,
            path,
            bytes: bytes + 1,
        };
        let parts = user_line_parts(&[UserBlock::Text("t".to_owned()), changed], None).unwrap();
        let mut out: Vec<u8> = Vec::new();

        let result = write_line_to(&mut out, Line::Parts(parts)).await;

        assert!(result.is_err());
        assert!(out.is_empty(), "half a line was written");
    }

    #[tokio::test]
    async fn a_text_only_block_line_should_equal_the_text_message() {
        let line = written(&[UserBlock::Text("hi".to_owned())]).await.unwrap();

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            user_message("hi", Some("u-1"))
        );
    }

    #[test]
    fn every_added_directory_gets_its_own_flag() {
        let mut opts = options();
        opts.add_dirs = vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b c")];
        let args = strings(&opts);
        let flags: Vec<_> = args
            .windows(2)
            .filter(|w| w[0] == "--add-dir")
            .map(|w| w[1].clone())
            .collect();
        assert_eq!(flags, [r"C:\a", r"C:\b c"]);
    }

    #[test]
    fn replay_flag_is_passed_when_asked_for() {
        let mut opts = options();
        opts.replay_user_messages = true;
        assert!(
            strings(&opts)
                .iter()
                .any(|arg| arg == "--replay-user-messages")
        );
    }

    #[test]
    fn requests_should_come_over_stdio_only_when_asked_for() {
        let mut opts = options();
        let without = strings(&opts);
        opts.permission_prompts = true;

        assert_eq!(value_of(&without, "--permission-prompt-tool"), None);
        assert_eq!(
            value_of(&strings(&opts), "--permission-prompt-tool").as_deref(),
            Some("stdio")
        );
    }

    #[test]
    fn interrupt_request_matches_the_probed_shape() {
        assert_eq!(
            interrupt_request("r1"),
            json!({"type": "control_request", "request_id": "r1", "request": {"subtype": "interrupt"}})
        );
    }

    #[test]
    fn stderr_tail_keeps_only_the_latest_lines() {
        let tail = StderrTail::new(2);
        for line in ["a", "b", "c"] {
            tail.push(line.into());
        }
        assert_eq!(tail.lines(), ["b", "c"]);
    }

    #[test]
    fn stderr_tail_clones_share_lines() {
        let tail = StderrTail::new(2);
        let writer = tail.clone();
        writer.push("x".into());
        assert_eq!(tail.lines(), ["x"]);
    }

    #[test]
    fn zero_capacity_stderr_tail_keeps_nothing() {
        let tail = StderrTail::new(0);
        tail.push("x".into());
        assert!(tail.lines().is_empty());
    }

    #[tokio::test]
    async fn stderr_lines_are_kept_without_blank_ones() {
        let tail = StderrTail::new(5);
        log_stderr(&b"first\r\n\nsecond\n"[..], tail.clone()).await;
        assert_eq!(tail.lines(), ["first", "second"]);
    }

    fn events_only(output: Output) -> Option<AgentEvent> {
        match output {
            Output::Event(event) => Some(event),
            _ => None,
        }
    }

    #[tokio::test]
    async fn reader_keeps_acks_in_line_order_when_asked() {
        let input = concat!(
            r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
            "\n",
            r#"{"type":"user","message":{"content":"x"},"uuid":"u","isReplay":true}"#,
            "\n",
            r#"{"type":"command_lifecycle","command_uuid":"u","state":"completed"}"#,
            "\n",
        );
        let (tx, mut rx) = mpsc::channel(8);
        let (session_tx, _session_rx) = watch::channel(None);
        read_events(
            input.as_bytes(),
            tx,
            session_tx,
            Some,
            ControlWaiters::default(),
        )
        .await;

        let mut kinds = Vec::new();
        while let Some(output) = rx.recv().await {
            kinds.push(match output {
                Output::Event(_) => "event".to_owned(),
                Output::Ack(ack) => format!("{:?}", ack.delivery),
                Output::Request(_) | Output::RequestCancelled(_) | Output::MalformedRequest(_) => {
                    "request".to_owned()
                }
            });
        }
        // The echo is an acknowledgment followed by the user message itself.
        assert_eq!(kinds, ["event", "Started", "event", "Completed"]);
    }

    #[tokio::test]
    async fn reader_forwards_events_skips_bad_lines_and_records_session_id() {
        let input = concat!(
            r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
            "\n",
            "not json\n",
            r#"{"type":"system","subtype":"status","status":"requesting","session_id":"s1"}"#,
            "\n",
        );
        let (tx, mut rx) = mpsc::channel(8);
        let (session_tx, session_rx) = watch::channel(None);
        read_events(
            input.as_bytes(),
            tx,
            session_tx,
            events_only,
            ControlWaiters::default(),
        )
        .await;

        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        assert!(
            events.len() == 2
                && matches!(events[1], AgentEvent::Status { .. })
                && session_rx.borrow().as_deref() == Some("s1")
        );
    }

    #[tokio::test]
    async fn control_answers_should_reach_their_request_and_stay_out_of_the_events() {
        // Shapes recorded from CLI 2.1.302.
        let input = concat!(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"m","response":{}}}"#,
            "
",
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"p","response":{"mode":"plan"}}}"#,
            "
",
            r#"{"type":"control_response","response":{"subtype":"error","request_id":"x","error":"Unsupported control request subtype: nope"}}"#,
            "
",
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"nobody"}}"#,
            "
",
        );
        let waiters = ControlWaiters::default();
        let model = waiters.add("m");
        let mode = waiters.add("p");
        let refused = waiters.add("x");
        let (tx, mut rx) = mpsc::channel(8);
        let (session_tx, _session_rx) = watch::channel(None);
        read_events(input.as_bytes(), tx, session_tx, events_only, waiters).await;

        let mut forwarded = Vec::new();
        while let Some(event) = rx.recv().await {
            forwarded.push(event);
        }
        assert_eq!(model.await.unwrap(), Ok(json!({})));
        assert_eq!(mode.await.unwrap(), Ok(json!({"mode": "plan"})));
        assert_eq!(
            refused.await.unwrap(),
            Err("Unsupported control request subtype: nope".to_owned())
        );
        // An answer nobody waits for is not an event either.
        assert!(forwarded.is_empty(), "{forwarded:?}");
    }

    #[tokio::test]
    async fn a_turn_end_that_cannot_be_read_should_still_end_the_turn() {
        let input = concat!(
            r#"{"type":"system","subtype":"init","session_id":"s-7","model":"m","cwd":"C:/w","tools":[]}"#,
            "\n",
            // A broken line of another kind is still skipped.
            r#"{"type":"assistant","message":{"content":[{"type":"text","#,
            "\n",
            r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":12,"session_id":"s-"#,
            "\n",
        );
        let (tx, mut rx) = mpsc::channel(8);
        let (session_tx, _session_rx) = watch::channel(None);
        read_events(
            input.as_bytes(),
            tx,
            session_tx,
            events_only,
            ControlWaiters::default(),
        )
        .await;

        let mut forwarded = Vec::new();
        while let Some(event) = rx.recv().await {
            forwarded.push(event);
        }
        let ends: Vec<&TurnSummary> = forwarded
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted(summary) => Some(summary),
                _ => None,
            })
            .collect();
        assert_eq!(ends.len(), 1, "the turn never ended: {forwarded:?}");
        assert_eq!(ends[0].outcome, TurnOutcome::Failed);
        assert_eq!(
            ends[0].terminal_reason.as_deref(),
            Some(UNREADABLE_TURN_END)
        );
        assert_eq!(ends[0].session_id.as_deref(), Some("s-7"));
        assert_eq!(forwarded.len(), 2, "{forwarded:?}");
    }

    #[tokio::test]
    async fn the_echo_of_an_answer_should_stay_out_of_the_events() {
        // The CLI prints the answer to its permission request back as it
        // read it; nobody waits on that id.
        let input = concat!(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"perm-1","response":{"behavior":"allow","updatedInput":{}}}}"#,
            "
",
            r#"{"type":"system","subtype":"status","status":"requesting","session_id":"s"}"#,
            "
",
        );
        let (tx, mut rx) = mpsc::channel(8);
        let (session_tx, _session_rx) = watch::channel(None);
        read_events(
            input.as_bytes(),
            tx,
            session_tx,
            events_only,
            ControlWaiters::default(),
        )
        .await;

        let mut forwarded = Vec::new();
        while let Some(event) = rx.recv().await {
            forwarded.push(event);
        }
        assert!(
            matches!(forwarded.as_slice(), [AgentEvent::Status { .. }]),
            "the echo of an answer reached the session feed: {forwarded:?}"
        );
    }

    fn waiting(controls: &Controls) -> usize {
        controls
            .waiters
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[tokio::test]
    async fn a_control_line_the_process_never_takes_should_fail_by_the_deadline() {
        // A writer that accepts the line and never finishes writing it, like
        // a process that stopped reading its input.
        let (writer, mut lines) = mpsc::channel::<WriteRequest>(1);
        let held = tokio::spawn(async move {
            let mut kept = Vec::new();
            while let Some(request) = lines.recv().await {
                kept.push(request);
            }
        });
        let controls = Controls {
            writer,
            waiters: ControlWaiters::default(),
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(300);

        let result = controls.set_model("sonnet", deadline).await;

        assert!(
            matches!(&result, Err(Error::Stdin(err)) if err.kind() == std::io::ErrorKind::TimedOut),
            "{result:?}"
        );
        assert!(tokio::time::Instant::now() < deadline + Duration::from_millis(200));
        assert_eq!(waiting(&controls), 0);
        held.abort();
    }

    #[tokio::test]
    async fn an_answer_still_queued_at_its_deadline_should_never_reach_the_process() {
        // A pipe far smaller than the line ahead of the answer, read by
        // nobody yet: the writer is stuck on that line, as with a process
        // that stopped reading its input.
        let (stdin, mut process_side) = tokio::io::duplex(64);
        let (writer, lines) = mpsc::channel::<WriteRequest>(4);
        let task = tokio::spawn(write_lines(stdin, lines));
        let (ahead_done, _ahead) = oneshot::channel();
        writer
            .send(WriteRequest {
                line: Line::Text(format!(
                    "{}
",
                    "x".repeat(4096)
                )),
                done: ahead_done,
                deadline: None,
            })
            .await
            .unwrap();
        let controls = Controls {
            writer: writer.clone(),
            waiters: ControlWaiters::default(),
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(200);

        let answered = controls
            .respond("req-1", json!({"behavior": "allow"}), deadline)
            .await;
        // The process reads again only after the caller was told it failed.
        drop((controls, writer));
        let mut seen = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut process_side, &mut seen)
            .await
            .unwrap();
        task.await.unwrap();

        assert!(
            matches!(&answered, Err(Error::Stdin(err)) if err.kind() == std::io::ErrorKind::TimedOut),
            "{answered:?}"
        );
        assert!(
            !seen.contains("control_response"),
            "an answer reported as failed still reached the process"
        );
    }

    #[tokio::test]
    async fn a_control_request_nobody_answers_should_time_out_and_be_forgotten() {
        let (writer, mut lines) = mpsc::channel::<WriteRequest>(1);
        let written = tokio::spawn(async move {
            while let Some(request) = lines.recv().await {
                let _ = request.done.send(Ok(()));
            }
        });
        let controls = Controls {
            writer,
            waiters: ControlWaiters::default(),
        };

        let result = controls
            .set_model(
                "sonnet",
                tokio::time::Instant::now() + Duration::from_millis(300),
            )
            .await;

        assert!(matches!(result, Err(Error::ControlTimeout)), "{result:?}");
        assert_eq!(waiting(&controls), 0);
        written.abort();
    }

    #[tokio::test]
    async fn reader_keeps_draining_after_the_consumer_is_gone() {
        let line = format!(
            "{}\n",
            r#"{"type":"system","subtype":"status","status":"requesting","session_id":"s"}"#
        );
        let input = line.repeat(50);
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let (session_tx, _session_rx) = watch::channel(None);
        // Finishing at all proves it did not block on the dead channel.
        tokio::time::timeout(
            Duration::from_secs(5),
            read_events(
                input.as_bytes(),
                tx,
                session_tx,
                events_only,
                ControlWaiters::default(),
            ),
        )
        .await
        .unwrap();
    }
}
