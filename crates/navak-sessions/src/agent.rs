//! The agent process behind a small trait, so the session logic can be tested
//! with a scripted fake and run with the real `claude` CLI.
//!
//! Trait objects rather than generics: the manager is built once per engine,
//! the indirection costs nothing measurable next to a process, and it keeps the
//! type parameters out of every public signature.

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use navak_agents::claude::answer::{Asked, response};
use navak_agents::claude::{
    ClaudeSession, Output, PermissionMode, ShutdownOutcome, SpawnOptions as ClaudeCli, StderrTail,
    Terminator, UserBlock,
};
use navak_agents::codex::Preset;
use navak_agents::codex::history::{Page, PageQuery};
use navak_core::model::JobAccounting;

use crate::codex::{CodexLaunch, CodexOneShot, CodexSpawner};
use crate::mcp::CodexMcp;
use navak_core::request::RequestAnswer;
use tokio::sync::mpsc;

/// A boxed, sendable future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors of the agent layer; the real adapter's error type is reused as is.
pub type AgentError = navak_agents::Error;

/// A started agent process and the stream of what it reports.
///
/// The stream carries events and the agent's acknowledgments of messages,
/// in the order the agent wrote them. It closes when the process closes its
/// output, which is how the manager notices a process that died on its own.
pub struct Spawned {
    /// The process.
    pub process: Box<dyn AgentProcess>,
    /// Its events and acknowledgments, in order.
    pub events: mpsc::Receiver<Output>,
}

impl std::fmt::Debug for Spawned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spawned")
            .field("pid", &self.process.pid())
            .finish_non_exhaustive()
    }
}

/// What starting any agent's process takes. What only one agent has is in
/// [`AgentOptions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnOptions {
    /// Working directory of the agent.
    pub cwd: PathBuf,
    /// Model alias or id; the agent's default without it.
    pub model: Option<String>,
    /// Effort level; the agent's default without it.
    pub effort: Option<String>,
    /// Permission mode in the agent's vocabulary (a name of `modes.list`);
    /// the agent's default without it. A name the agent does not have is
    /// refused ([`AgentError::UnknownMode`]), never taken as another mode.
    pub permission_mode: Option<String>,
    /// The agent's conversation to continue; a new one without it.
    pub resume: Option<String>,
    /// What only this agent takes; also says which agent it is.
    pub agent: AgentOptions,
    /// The Navak session the process works for: the engine counts every process in its
    /// job as that session's agent. `None` for a process of no session (a one-shot run).
    pub session: Option<navak_core::model::SessionId>,
}

/// The part of [`SpawnOptions`] only one agent takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentOptions {
    /// Claude Code.
    Claude(ClaudeOptions),
    /// Codex.
    Codex(CodexOptions),
    /// Any other agent, through ACP.
    Acp(crate::acp::AcpOptions),
}

/// What only Claude Code takes: its flags beyond the common options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeOptions {
    /// The `claude` executable.
    pub executable: PathBuf,
    /// `--mcp-config` values.
    pub mcp_config: Vec<String>,
    /// `--strict-mcp-config`.
    pub strict_mcp_config: bool,
    /// `--setting-sources`.
    pub setting_sources: Option<String>,
    /// `--replay-user-messages`.
    pub replay_user_messages: bool,
    /// `--permission-prompt-tool stdio`.
    pub permission_prompts: bool,
    /// `--add-dir` values.
    pub add_dirs: Vec<PathBuf>,
    /// Ask for a guess at the next message after each turn.
    pub prompt_suggestions: bool,
    /// `--settings`: the outbox's hook ([`crate::CommandGuard::claude_settings`]).
    pub settings: Option<String>,
    /// Extra environment of the process.
    pub env: crate::SecretEnv,
    /// Arguments appended verbatim.
    pub extra_args: Vec<OsString>,
    /// The session's custom provider: applied last, over everything above, and the
    /// command line is refused when anything undoes it. `None` for the agent's own
    /// sign-in.
    pub provider: Option<crate::ProviderPlan>,
}

/// What only Codex takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexOptions {
    /// Custom Responses launch. Absent for the built-in account.
    pub provider: Option<crate::ProviderPlan>,
    /// Where copies of a message's pictures are put for Codex to read.
    pub inputs_dir: Option<PathBuf>,
    /// The servers of the session's MCP profile, through Navak's gateway.
    pub mcp: Option<CodexMcp>,
    /// A one-shot run ([`crate::run_oneshot`]): read-only whatever the
    /// permission mode, no thread kept, nothing asked, no MCP servers.
    pub oneshot: Option<CodexOneShot>,
    /// `-c` values of the outbox's hook ([`crate::CommandGuard::codex_config`]), after
    /// every other override.
    pub guard_config: Vec<String>,
    /// Extra environment of the process.
    pub env: crate::SecretEnv,
    /// The process's own `CODEX_HOME` (see `navak_core::agent_home`); `None` for the
    /// user's own.
    pub home: Option<PathBuf>,
}

impl SpawnOptions {
    /// The Claude Code command line for these options.
    ///
    /// # Errors
    /// [`AgentError::UnknownMode`] for a mode Claude Code does not have;
    /// [`AgentError::Unsupported`] for options of another agent.
    pub fn claude_cli(self) -> Result<ClaudeCli, AgentError> {
        let claude = match self.agent {
            AgentOptions::Claude(claude) => claude,
            AgentOptions::Codex(_) => return Err(AgentError::Unsupported("Codex sessions")),
            AgentOptions::Acp(_) => return Err(AgentError::Unsupported("ACP agents' sessions")),
        };
        let mut cli = ClaudeCli::new(claude.executable, self.cwd);
        cli.model = self.model;
        cli.effort = self.effort;
        cli.permission_mode = PermissionMode::parse(self.permission_mode.as_deref())?;
        cli.resume = self.resume;
        cli.mcp_config = claude.mcp_config;
        cli.strict_mcp_config = claude.strict_mcp_config;
        cli.setting_sources = claude.setting_sources;
        cli.replay_user_messages = claude.replay_user_messages;
        cli.permission_prompts = claude.permission_prompts;
        cli.add_dirs = claude.add_dirs;
        cli.prompt_suggestions = claude.prompt_suggestions;
        cli.settings = claude.settings;
        cli.env = claude.env.0;
        cli.extra_args = claude.extra_args;
        cli.job_session = self.session.map(|id| id.0);
        match claude.provider {
            None => {}
            Some(crate::ProviderPlan::Claude(launch, _)) => launch.apply(&mut cli)?,
            Some(crate::ProviderPlan::Codex(..)) => {
                return Err(AgentError::Unsupported("a Codex provider for Claude Code"));
            }
        }
        Ok(cli)
    }

    /// The Codex launch for these options.
    ///
    /// # Errors
    /// [`AgentError::UnknownMode`] for a mode that is not a Codex preset;
    /// [`AgentError::Unsupported`] for options of another agent.
    pub fn codex_launch(self) -> Result<CodexLaunch, AgentError> {
        let AgentOptions::Codex(codex) = self.agent else {
            return Err(AgentError::Unsupported("sessions of another agent"));
        };
        let preset = Preset::parse(self.permission_mode.as_deref())
            .map_err(|err| AgentError::UnknownMode(err.0))?;
        if matches!(codex.provider, Some(crate::ProviderPlan::Claude(..))) {
            return Err(AgentError::Unsupported("a Claude Code provider for Codex"));
        }
        Ok(CodexLaunch {
            provider: codex.provider,
            cwd: self.cwd,
            model: self.model,
            effort: self.effort,
            preset,
            resume: self.resume,
            inputs_dir: codex.inputs_dir,
            mcp: codex.mcp,
            oneshot: codex.oneshot,
            guard_config: codex.guard_config,
            guard_env: codex.env,
            home: codex.home,
            session: self.session,
        })
    }
}

/// A setting changed in a live process, without restarting it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveChange {
    /// Another model; the response being written finishes on the old one.
    Model(String),
    /// Another effort level, from the next call to the model.
    Effort(String),
    /// Another permission mode, in the agent's vocabulary (a name of
    /// `modes.list`); an agent refuses a name it does not have.
    PermissionMode(String),
}

/// What an answer needs of the request it answers, as the agent sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct AnsweredRequest {
    /// The agent's id of the request.
    pub id: String,
    /// The tool asked about.
    pub tool_name: String,
    /// The whole input asked about. Shared with the manager's list of open
    /// requests, so `requests.input` serves it without a second copy.
    pub input: Arc<serde_json::Value>,
    /// The agent's suggestions, as they came.
    pub suggestions: Vec<serde_json::Value>,
}

/// Reaches a process tree without owning the process: to kill it while its
/// shutdown runs elsewhere, and to read its job's accounting while the
/// session's actor is busy.
pub trait ProcessControl: std::fmt::Debug + Send + Sync + 'static {
    /// Kills the whole tree now. Returns whether there was anything to kill.
    fn terminate(&self) -> bool;

    /// Processor time and process counts of the tree's job object, if it runs
    /// in one and the process still exists.
    fn accounting(&self) -> Option<JobAccounting>;

    /// Whether shutdown has drained all processes the control tracks.
    fn is_drained(&self) -> bool {
        self.accounting()
            .is_none_or(|job| job.active_processes == 0)
    }

    /// A handle that keeps the job open and countable after the process and
    /// its session are gone, so a kill can wait until the job is empty.
    fn hold(&self) -> Option<Arc<dyn ProcessControl>>;

    /// A page of the session's feed read from the live process, for agents
    /// that keep their history themselves (Codex). Others answer
    /// [`AgentError::Unsupported`].
    fn history_page(&self, query: PageQuery) -> BoxFuture<'static, Result<Page, AgentError>> {
        let _ = query;
        Box::pin(async { Err(AgentError::Unsupported("reading history from the process")) })
    }

    /// How many MCP servers the process loads on its own, beside those
    /// Navak gave it, once known. Claude Code runs with
    /// `--strict-mcp-config` and loads none: `None`. A Codex process loads
    /// the servers of the user's Codex configuration.
    fn unmanaged_mcp_servers(&self) -> Option<u32> {
        None
    }
}

/// A session's job kept open by a kill until it counts no process.
#[cfg(windows)]
#[derive(Debug)]
struct HeldJob(Arc<navak_win::Job>);

#[cfg(windows)]
impl ProcessControl for HeldJob {
    fn terminate(&self) -> bool {
        self.0.terminate(1).is_ok()
    }

    fn accounting(&self) -> Option<JobAccounting> {
        self.0.accounting().ok().map(|job| JobAccounting {
            cpu_time_ms: job.cpu_time_ms(),
            active_processes: job.active_processes,
            total_processes: job.total_processes,
        })
    }

    fn hold(&self) -> Option<Arc<dyn ProcessControl>> {
        Some(Arc::new(Self(Arc::clone(&self.0))))
    }
}

impl ProcessControl for Terminator {
    #[cfg(target_os = "linux")]
    fn is_drained(&self) -> bool {
        self.group_is_empty()
    }

    fn terminate(&self) -> bool {
        Terminator::terminate(self)
    }

    #[cfg(target_os = "linux")]
    fn accounting(&self) -> Option<JobAccounting> {
        None
    }

    #[cfg(windows)]
    fn accounting(&self) -> Option<JobAccounting> {
        Terminator::accounting(self).map(|job| JobAccounting {
            cpu_time_ms: job.cpu_time_ms(),
            active_processes: job.active_processes,
            total_processes: job.total_processes,
        })
    }

    #[cfg(target_os = "linux")]
    fn hold(&self) -> Option<Arc<dyn ProcessControl>> {
        Some(Arc::new(self.clone()))
    }

    #[cfg(windows)]
    fn hold(&self) -> Option<Arc<dyn ProcessControl>> {
        Terminator::hold(self).map(|job| Arc::new(HeldJob(job)) as Arc<dyn ProcessControl>)
    }
}

/// Starts agent processes.
pub trait AgentSpawner: Send + Sync + 'static {
    /// Starts a process of the agent `options.agent` names. A spawner
    /// without that agent answers [`AgentError::Unsupported`].
    fn spawn(&self, options: SpawnOptions) -> BoxFuture<'static, Result<Spawned, AgentError>>;

    /// Reads a page of a sleeping Codex session's feed with a short-lived
    /// process started in `cwd`.
    fn codex_history(
        &self,
        cwd: PathBuf,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        let _ = (cwd, query);
        Box::pin(async { Err(AgentError::Unsupported("Codex sessions")) })
    }

    /// [`codex_history`](Self::codex_history) of a session run with its own
    /// `CODEX_HOME`: the short-lived process runs with `home` as its `CODEX_HOME`,
    /// where the session's threads are. `None` is the user's own folder.
    fn codex_history_in(
        &self,
        cwd: PathBuf,
        home: Option<PathBuf>,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        match home {
            None => self.codex_history(cwd, query),
            Some(_) => Box::pin(async {
                Err(AgentError::Unsupported(
                    "Codex sessions with their own CODEX_HOME",
                ))
            }),
        }
    }

    /// Reads a sleeping Responses session's thread from its private home, without a
    /// provider key or a model turn. A spawner without a private reader refuses.
    fn codex_provider_history(
        &self,
        _cwd: PathBuf,
        _home: PathBuf,
        _query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        Box::pin(async { Err(AgentError::Unsupported("private Codex history")) })
    }
}

impl AgentSpawner for CodexSpawner {
    fn spawn(&self, options: SpawnOptions) -> BoxFuture<'static, Result<Spawned, AgentError>> {
        match options.codex_launch() {
            Ok(launch) => CodexSpawner::spawn(self, launch),
            Err(err) => Box::pin(async move { Err(err) }),
        }
    }

    fn codex_history(
        &self,
        cwd: PathBuf,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        self.history_page(cwd, None, query)
    }

    fn codex_history_in(
        &self,
        cwd: PathBuf,
        home: Option<PathBuf>,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        self.history_page(cwd, home, query)
    }

    fn codex_provider_history(
        &self,
        cwd: PathBuf,
        home: PathBuf,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        self.provider_history_page(cwd, home, query)
    }
}

/// One running agent process.
///
/// Dropping it must kill the process and everything it started.
pub trait AgentProcess: Send + Sync + 'static {
    /// Operating-system id of the root process.
    fn pid(&self) -> u32;

    /// Writes one user message tagged with `uuid`, under which the agent
    /// acknowledges it ([`Output::Ack`]).
    fn send_user_text<'a>(
        &'a self,
        text: &'a str,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>>;

    /// Writes one user message of several blocks (text and pictures),
    /// tagged with `uuid` like [`AgentProcess::send_user_text`].
    fn send_user_blocks<'a>(
        &'a self,
        blocks: &'a [UserBlock],
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>>;

    /// Writes a message meant for the running turn: `text`, or `blocks`
    /// when it has attachments. An agent that queues such lines itself
    /// (Claude Code) takes it like any other; one that must be told
    /// (Codex) answers [`AgentError::SteerRefused`] when the turn is no
    /// longer running, and then nothing of the message reached it.
    fn steer<'a>(
        &'a self,
        text: &'a str,
        blocks: Option<&'a [UserBlock]>,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        match blocks {
            Some(blocks) => self.send_user_blocks(blocks, uuid),
            None => self.send_user_text(text, uuid),
        }
    }

    /// Asks the agent to stop the running turn.
    fn interrupt(&self) -> BoxFuture<'_, Result<(), AgentError>>;

    /// Changes a setting of the live process; the future ends with the
    /// agent's answer, or by `deadline`. It borrows nothing, so the caller
    /// can wait for it while it handles other work. An agent that cannot
    /// answers [`AgentError::Unsupported`].
    fn change(
        &self,
        change: LiveChange,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let _ = (change, deadline);
        Box::pin(async { Err(AgentError::Unsupported("changing a live process")) })
    }

    /// Answers a request of the agent ([`Output::Request`]); the future ends
    /// once the answer is written, or by `deadline`. An answer that cannot be
    /// sent as given fails with [`AgentError::Answer`] before anything is
    /// written.
    fn answer(
        &self,
        request: AnsweredRequest,
        answer: RequestAnswer,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let _ = (request, answer, deadline);
        Box::pin(async { Err(AgentError::Unsupported("answering requests")) })
    }

    /// The latest stderr lines; complete once [`AgentProcess::shutdown`] returned.
    fn stderr_tail(&self) -> StderrTail;

    /// A handle on the process tree that outlives the borrow: it kills the
    /// tree even while [`AgentProcess::shutdown`] owns the process.
    fn control(&self) -> Arc<dyn ProcessControl>;

    /// The agent's conversation id as soon as the process announced it, even
    /// before the event carrying it is read from [`Spawned::events`].
    fn session_id(&self) -> Option<String>;

    /// Ends the process: a clean exit within `grace`, otherwise a kill.
    fn shutdown(
        self: Box<Self>,
        grace: Duration,
    ) -> BoxFuture<'static, Result<ShutdownOutcome, AgentError>>;
}

/// The real spawner: the `claude` CLI through [`ClaudeSession`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeSpawner;

impl AgentSpawner for ClaudeSpawner {
    fn spawn(&self, options: SpawnOptions) -> BoxFuture<'static, Result<Spawned, AgentError>> {
        Box::pin(async move {
            // A provider's launch reads the project's and the user's settings files.
            let cli = tokio::task::spawn_blocking(move || options.claude_cli())
                .await
                .map_err(|_| AgentError::InvalidOptions("the launch was cancelled"))??;
            let (session, events) = ClaudeSession::spawn_with_acks(&cli).await?;
            Ok(Spawned {
                process: Box::new(ClaudeProcess(session)),
                events,
            })
        })
    }
}

struct ClaudeProcess(ClaudeSession);

impl AgentProcess for ClaudeProcess {
    fn pid(&self) -> u32 {
        self.0.pid()
    }

    fn send_user_text<'a>(
        &'a self,
        text: &'a str,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.0.send_user_text_with_uuid(text, uuid))
    }

    fn send_user_blocks<'a>(
        &'a self,
        blocks: &'a [UserBlock],
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.0.send_user_blocks_with_uuid(blocks, uuid))
    }

    fn interrupt(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(self.0.interrupt())
    }

    fn change(
        &self,
        change: LiveChange,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let controls = self.0.controls();
        Box::pin(async move {
            match change {
                LiveChange::Model(model) => controls.set_model(&model, deadline).await,
                LiveChange::Effort(effort) => controls.set_effort(&effort, deadline).await,
                LiveChange::PermissionMode(mode) => {
                    let mode = PermissionMode::parse(Some(&mode))?;
                    controls.set_permission_mode(mode, deadline).await
                }
            }
        })
    }

    fn answer(
        &self,
        request: AnsweredRequest,
        answer: RequestAnswer,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let controls = self.0.controls();
        Box::pin(async move {
            let body = response(
                Asked {
                    tool_name: &request.tool_name,
                    input: &request.input,
                    suggestions: &request.suggestions,
                },
                &answer,
            )?;
            controls.respond(&request.id, body, deadline).await
        })
    }

    fn stderr_tail(&self) -> StderrTail {
        self.0.stderr_tail()
    }

    fn control(&self) -> Arc<dyn ProcessControl> {
        Arc::new(self.0.terminator())
    }

    fn session_id(&self) -> Option<String> {
        self.0.session_id()
    }

    fn shutdown(
        self: Box<Self>,
        grace: Duration,
    ) -> BoxFuture<'static, Result<ShutdownOutcome, AgentError>> {
        Box::pin(self.0.shutdown_with_grace(grace))
    }
}
