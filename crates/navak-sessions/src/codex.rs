//! Codex sessions behind the manager's agent traits.
//!
//! One `codex app-server` per live session ([`CodexSpawner`]): the process
//! starts, shakes hands, checks the Windows sandbox when the session's mode
//! needs it, then starts the session's thread or resumes it
//! (`thread/resume`) when the session already has one. Sleeping closes
//! stdin and lets the process exit, like for Claude Code.
//!
//! The manager speaks the Claude adapter's [`Output`]: events, the
//! acknowledgment of a message taken into a turn, and requests. A small task
//! per process turns Codex's outputs into those:
//! - Codex has one turn per message (`turn/start`), so the message written
//!   last is acknowledged as taken in when its turn starts (or ends, if its
//!   start never came); a message steered into the running turn
//!   (`turn/steer`) is acknowledged when Codex takes it, in stream order, and
//!   one Codex refuses (the turn ended, or another runs) fails with
//!   [`AgentError::SteerRefused`] so the manager can send it again as a turn
//!   of its own;
//! - pictures go to Codex as files (`localImage`): copies the engine makes
//!   in its own folder ([`crate::codex_inputs`]) and deletes with the turn;
//! - Codex announces its thread once (`thread/started`); the manager expects
//!   the session's details at every turn, as Claude Code's `system/init`
//!   gives them, so they are sent with each turn start, naming the session's
//!   permission preset;
//! - an approval request is shown under an id of its own, and the answer
//!   goes back only through [`Requester::answer`] with the request's full
//!   key (`navak_agents::codex::approval` decides what may be sent); a
//!   request the agent withdrew closes, and the ends of turns and processes
//!   close the rest in the manager;
//! - the session's MCP profile reaches Codex through Navak's gateway: each
//!   server as `-c mcp_servers.navak_<name>={url, bearer_token_env_var}`, the
//!   token in the process's environment only. Codex still loads the servers
//!   of its own configuration; once the thread runs, their number is read
//!   (`mcpServerStatus/list`) and offered through [`ProcessControl`].

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use navak_agents::claude::{
    Delivery, Output, ShutdownOutcome, StderrTail, Terminator, ToolRequest, UserAck, UserBlock,
};
use navak_agents::codex::history::{self, Page, PageQuery};
use navak_agents::codex::{
    self, AnswerRefused, ApprovalKey, ApprovalRequest, CodexSession, Preset, Requester, RpcId,
};
use navak_core::event::{AgentEvent, SessionInfo};
use navak_core::model::{JobAccounting, ModelInfo};
use navak_core::request::{RequestAnswer, RequestClosed};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::agent::{
    AgentError, AgentProcess, AnsweredRequest, BoxFuture, LiveChange, ProcessControl, Spawned,
};
use crate::codex_inputs::{InputFiles, copy_pictures};

mod config_write;
use crate::mcp::CodexMcp;
pub use config_write::{ConfigWriteError, ConfigWritten, KEPT_BACKUPS};

/// JSON-RPC "invalid request": how Codex 0.173.0 refuses `turn/steer` when
/// no turn runs or another one does.
const INVALID_REQUEST: i64 = -32600;

/// How long the handshake, the sandbox check and the thread's start or
/// resume may take each.
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// How long Codex gets to answer `turn/start` (it answers before the model
/// works) and `turn/interrupt`.
const TURN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a history page or a model list may take, a short-lived
/// process's start included.
pub const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a short-lived process gets to exit after its stdin closed.
const READ_GRACE: Duration = Duration::from_secs(5);

/// Capacity of the channel from the translating task to the session.
const OUTPUT_CAPACITY: usize = 256;

/// The prefix of the id a Codex request is shown under.
const REQUEST_ID_PREFIX: &str = "codex-";

/// The environment variable that carries the gateway's token to Codex,
/// named in each server's `bearer_token_env_var`.
pub(crate) const MCP_TOKEN_ENV: &str = "NAVAK_MCP_TOKEN";

/// What the names of Navak's servers start with in Codex. A `-c` entry is
/// merged into an entry of the user's `config.toml` with the same name, and
/// a `url` over a `command` makes Codex 0.173.0 drop the whole
/// configuration ("url is not supported for stdio", then defaults): the
/// prefix keeps Navak's servers clear of the user's.
pub(crate) const MCP_NAME_PREFIX: &str = "navak_";

/// How long the list of a thread's MCP servers may take: Codex answers once
/// every server has started or failed, and a server gets 10 s to start by
/// default.
const MCP_LIST_TIMEOUT: Duration = Duration::from_secs(60);

/// What a Codex session's process starts with, from the session's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLaunch {
    /// Responses provider selected for this process.
    pub provider: Option<crate::ProviderPlan>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Model, when the session names one; Codex's default otherwise.
    pub model: Option<String>,
    /// Effort, when the session names one; sent with every turn.
    pub effort: Option<String>,
    /// Permission preset.
    pub preset: Preset,
    /// The thread to resume; a new one is started without it.
    pub resume: Option<String>,
    /// Where copies of the message's pictures are put for Codex to read;
    /// without it pictures are not sent and the text says so.
    pub inputs_dir: Option<PathBuf>,
    /// The servers of the session's MCP profile, through Navak's gateway;
    /// without them Codex has only the servers of its own configuration.
    pub mcp: Option<CodexMcp>,
    /// A one-shot run: started like a short-lived reader (read-only sandbox,
    /// nothing asked, none of the user's MCP servers, plugins or apps), its
    /// thread not kept (`ephemeral`), whatever `preset`, `resume` and `mcp` say.
    pub oneshot: Option<CodexOneShot>,
    /// `-c` values of the outbox's hook, after every other override, so neither Codex's
    /// nor the engine's settings can replace them.
    pub guard_config: Vec<String>,
    /// Environment the hook needs (the session's token).
    pub guard_env: crate::SecretEnv,
    /// The process's own `CODEX_HOME` (see `navak_core::agent_home`); `None` for the
    /// user's own.
    pub home: Option<PathBuf>,
    /// The Navak session the process works for; see
    /// [`crate::SpawnOptions::session`].
    pub session: Option<navak_core::model::SessionId>,
}

/// What a one-shot Codex run adds to its single turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexOneShot {
    /// The JSON schema the turn's final message must follow (`outputSchema`).
    pub output_schema: Option<Value>,
}

/// How every Codex process is started, beyond what each session chooses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexDefaults {
    /// `-c key=value` overrides, in order.
    pub config: Vec<String>,
    /// Features switched off (`--disable`).
    pub disable: Vec<String>,
    /// Extra environment variables.
    pub env: Vec<(OsString, OsString)>,
}

/// Starts `codex app-server` processes for sessions, and short-lived ones
/// to read history and models.
#[derive(Debug, Clone)]
pub struct CodexSpawner {
    executable: PathBuf,
    defaults: CodexDefaults,
}

impl CodexSpawner {
    /// A spawner of the native `codex.exe` at `executable`.
    pub fn new(executable: impl Into<PathBuf>, defaults: CodexDefaults) -> Self {
        Self {
            executable: executable.into(),
            defaults,
        }
    }

    /// The `codex.exe` this spawner starts.
    pub fn executable(&self) -> &std::path::Path {
        &self.executable
    }

    fn options(&self, cwd: PathBuf, home: Option<&std::path::Path>) -> codex::SpawnOptions {
        let mut options = codex::SpawnOptions::new(&self.executable, cwd);
        options.config.clone_from(&self.defaults.config);
        options.disable.clone_from(&self.defaults.disable);
        options.env.clone_from(&self.defaults.env);
        if let Some(home) = home {
            // After the defaults: the last of the names that match without regard to
            // case wins, here and in the process's environment on Windows.
            options.env.push((
                navak_core::agent_home::config_dir_env(navak_core::model::AgentKind::Codex).into(),
                home.as_os_str().to_owned(),
            ));
            // The folder's sign-in stays in it; a system credential store's entry
            // would not follow `CODEX_HOME`.
            options
                .config
                .push(navak_core::agent_home::CODEX_FILE_CREDENTIALS.to_owned());
        }
        options
    }

    /// Options of a short-lived process that only reads: no tool may run in
    /// it, and none of the user's plugins, apps or MCP servers start. `home` is
    /// the process's own `CODEX_HOME`; `None` for the user's own.
    fn reader_options(&self, cwd: PathBuf, home: Option<&std::path::Path>) -> codex::SpawnOptions {
        let mut options = self.options(cwd, home);
        Self::restrict_reader(&mut options);
        let home = options
            .env
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case("CODEX_HOME"))
            .map(|(_, value)| PathBuf::from(value))
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .or_else(|| {
                std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".codex"))
            });
        if let Some(text) =
            home.and_then(|home| std::fs::read_to_string(home.join("config.toml")).ok())
        {
            for (name, by_url) in mcp_server_names(&text) {
                // Only `enabled=false` fails the server's start; the transport
                // kind must stay what the user's entry declares.
                let target = if by_url {
                    "url=\"http://127.0.0.1:1/mcp\""
                } else {
                    "command=\"cmd.exe\""
                };
                options
                    .config
                    .push(format!("mcp_servers.{name}={{{target}, enabled=false}}"));
            }
        }
        options
    }

    fn restrict_reader(options: &mut codex::SpawnOptions) {
        options.config.extend([
            "sandbox_mode=\"read-only\"".to_owned(),
            "approval_policy=\"never\"".to_owned(),
            "plugins={}".to_owned(),
        ]);
        for feature in ["apps", "plugins"] {
            if !options.disable.iter().any(|known| known == feature) {
                options.disable.push(feature.to_owned());
            }
        }
    }

    fn private_reader(
        &self,
        cwd: PathBuf,
        home: &std::path::Path,
        extra: Vec<String>,
    ) -> Result<codex::SpawnOptions, AgentError> {
        let mut options = codex::SpawnOptions::new(&self.executable, cwd);
        Self::restrict_reader(&mut options);
        options.config.extend(extra);
        codex::provider::prepare_reader(home, &mut options)?;
        Ok(options)
    }

    /// Options of a session's process: the defaults, and the session's MCP
    /// servers with their token in the environment, never on the command
    /// line.
    ///
    /// The session's own overrides come after the engine's `[codex] config`
    /// (in Codex the last value of a key wins): the workspace sandbox gets
    /// no extra folders and no network, whatever Codex's or the engine's
    /// settings say, and commands Codex runs see the token's variable empty.
    fn session_options(&self, launch: &CodexLaunch) -> codex::SpawnOptions {
        let mut options = self.options(launch.cwd.clone(), launch.home.as_deref());
        if let Some(mcp) = &launch.mcp {
            if launch.oneshot.is_none() {
                options.preview_servers = mcp
                    .preview_servers
                    .iter()
                    .map(|name| format!("{MCP_NAME_PREFIX}{name}"))
                    .collect();
            }
            for (name, url) in mcp.servers() {
                options.config.push(server_override(name, url));
            }
            if !mcp.servers().is_empty() {
                options
                    .env
                    .push((MCP_TOKEN_ENV.into(), mcp.expose_token().into()));
                // Codex passes its whole environment to the commands it runs
                // unless its `shell_environment_policy` says otherwise; `set`
                // comes after every filter of that policy but `include_only`,
                // which can only drop the variable.
                options
                    .config
                    .push(format!("shell_environment_policy.set.{MCP_TOKEN_ENV}=\"\""));
            }
        }
        options.config.extend([
            "sandbox_workspace_write.network_access=false".to_owned(),
            "sandbox_workspace_write.writable_roots=[]".to_owned(),
        ]);
        options.config.extend(launch.guard_config.iter().cloned());
        options.env.extend(launch.guard_env.0.iter().cloned());
        options.job_session = launch.session.as_ref().map(|id| id.0.clone());
        options
    }

    /// Starts a session's process: handshake, sandbox check, thread.
    pub fn spawn(
        &self,
        mut launch: CodexLaunch,
    ) -> BoxFuture<'static, Result<Spawned, AgentError>> {
        let options = self.launch_options(&mut launch);
        Box::pin(async move { start(options?, launch).await })
    }

    fn launch_options(&self, launch: &mut CodexLaunch) -> Result<codex::SpawnOptions, AgentError> {
        let provider = match &launch.provider {
            Some(crate::ProviderPlan::Codex(provider, _)) if launch.oneshot.is_none() => {
                if launch
                    .model
                    .as_deref()
                    .is_some_and(|model| model != provider.model())
                {
                    return Err(AgentError::InvalidOptions(
                        "the selected model differs from the Responses plan",
                    ));
                }
                launch.model = Some(provider.model().to_owned());
                launch.home = Some(provider.codex_home().to_owned());
                Some(provider)
            }
            Some(crate::ProviderPlan::Codex(..)) => {
                return Err(AgentError::Unsupported(
                    "a diff-only review on a Responses provider",
                ));
            }
            Some(crate::ProviderPlan::Claude(..)) => {
                return Err(AgentError::Unsupported("a Claude Code provider for Codex"));
            }
            None => None,
        };
        let mut options = if launch.oneshot.is_some() {
            // The engine decides how far a one-shot run reaches; nothing of
            // the launch may widen it.
            launch.preset = Preset::ReadOnly;
            launch.resume = None;
            launch.mcp = None;
            launch.inputs_dir = None;
            self.reader_options(launch.cwd.clone(), launch.home.as_deref())
        } else {
            self.session_options(launch)
        };
        if let Some(provider) = provider {
            provider.apply(&mut options)?;
        }
        Ok(options)
    }

    /// Reads a page of a thread's feed with a short-lived process started
    /// in `cwd`, with `home` as its `CODEX_HOME` (`None`: the user's own).
    pub fn history_page(
        &self,
        cwd: PathBuf,
        home: Option<PathBuf>,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        Self::read_history(Ok(self.reader_options(cwd, home.as_deref())), query)
    }

    /// Reads a sleeping Responses thread using its private home and no API credentials.
    pub fn provider_history_page(
        &self,
        cwd: PathBuf,
        home: PathBuf,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        Self::read_history(self.private_reader(cwd, &home, Vec::new()), query)
    }

    fn read_history(
        options: Result<codex::SpawnOptions, AgentError>,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        Box::pin(async move {
            let options = options?;
            if !options.cwd.is_dir() {
                return Err(AgentError::Unsupported(
                    "the session's folder no longer exists",
                ));
            }
            with_short_process(&options, |requester| async move {
                history::read_page(&requester, &query, READ_TIMEOUT).await
            })
            .await
        })
    }

    /// How Codex names and fingerprints the hooks that `hook_config` (`-c` values)
    /// declares: `(key, current_hash)` of every `PreToolUse` hook from the command line,
    /// asked of a short-lived process (`hooks/list`) started in `cwd`. Codex runs a hook
    /// that is not in its own config only once its hash is trusted, and the trust can be
    /// given on the command line too (`hooks.state`), so nothing is written to Codex's
    /// files. Costs no tokens.
    pub fn hook_trust(
        &self,
        cwd: PathBuf,
        hook_config: Vec<String>,
    ) -> BoxFuture<'static, Result<Vec<(String, String)>, AgentError>> {
        self.hook_trust_in(cwd, None, hook_config)
    }

    /// Reads the hook's fingerprint under the private Responses home, or under the
    /// user's normal configuration when `home` is absent. No provider key is needed.
    pub fn hook_trust_in(
        &self,
        cwd: PathBuf,
        home: Option<&std::path::Path>,
        hook_config: Vec<String>,
    ) -> BoxFuture<'static, Result<Vec<(String, String)>, AgentError>> {
        let options = match home {
            Some(home) => self.private_reader(cwd, home, hook_config),
            None => {
                let mut options = self.reader_options(cwd, None);
                options.config.extend(hook_config);
                Ok(options)
            }
        };
        Box::pin(async move {
            let options = options?;
            let cwd = options.cwd.display().to_string();
            with_short_process(&options, |requester| async move {
                let listed = requester
                    .request("hooks/list", json!({ "cwds": [cwd] }), READ_TIMEOUT)
                    .await?;
                Ok(command_line_hooks(&listed))
            })
            .await
        })
    }

    /// The models the signed-in account may pick, asked of a short-lived
    /// process started in `cwd`. Costs no tokens: nothing is sent to a model.
    pub fn models(&self, cwd: PathBuf) -> BoxFuture<'static, Result<Vec<ModelInfo>, AgentError>> {
        let options = self.reader_options(cwd, None);
        Box::pin(async move {
            with_short_process(&options, |requester| async move {
                codex::models::list_models(&requester, READ_TIMEOUT).await
            })
            .await
        })
    }
}

/// The `-c` value that gives Codex one server of Navak's gateway. Server
/// names are `[a-z0-9_-]` ([`navak_core::mcp::ServerName`]), bare TOML keys;
/// the URL is the gateway's own `http://127.0.0.1:<port>/<name>/mcp`.
fn command_line_hooks(listed: &Value) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let entries = listed
        .get("data")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for entry in entries {
        let hooks = entry
            .get("hooks")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for hook in hooks {
            let text = |key: &str| hook.get(key).and_then(Value::as_str);
            if text("source") == Some("sessionFlags")
                && text("eventName") == Some("preToolUse")
                && let (Some(key), Some(hash)) = (text("key"), text("currentHash"))
                && !found.iter().any(|(known, _)| known == key)
            {
                found.push((key.to_owned(), hash.to_owned()));
            }
        }
    }
    found
}

fn server_override(name: &str, url: &str) -> String {
    format!(
        "mcp_servers.{MCP_NAME_PREFIX}{name}={{url={}, bearer_token_env_var=\"{MCP_TOKEN_ENV}\"}}",
        toml_string(url)
    )
}

/// `text` as a TOML basic string.
fn toml_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// The MCP servers declared in a Codex `config.toml`, by name, and whether
/// each is reached by `url`. Only section headers and key names are read:
/// values (commands, tokens, addresses) are never looked at.
fn mcp_server_names(config: &str) -> Vec<(String, bool)> {
    let mut servers: Vec<(String, bool)> = Vec::new();
    let mut current = false;
    for line in config.lines() {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix("[mcp_servers.")
            .and_then(|rest| rest.strip_suffix(']'))
            .filter(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            })
        {
            servers.push((name.to_owned(), false));
            current = true;
        } else if line.starts_with('[') {
            current = false;
        } else if current
            && line
                .split('=')
                .next()
                .is_some_and(|key| key.trim() == "url")
            && let Some(last) = servers.last_mut()
        {
            last.1 = true;
        }
    }
    servers
}

/// Runs `work` against a fresh process, then ends the process.
async fn with_short_process<T, F, Fut>(
    options: &codex::SpawnOptions,
    work: F,
) -> Result<T, AgentError>
where
    F: FnOnce(Requester) -> Fut,
    Fut: std::future::Future<Output = Result<T, AgentError>>,
{
    let (session, outputs) = CodexSession::spawn(options).await?;
    // Nothing of a short-lived process is shown: its outputs are dropped,
    // and a request it might put is refused by the connection.
    drop(outputs);
    let requester = session.connection().requester();
    let result = async {
        requester
            .initialize(env!("CARGO_PKG_VERSION"), START_TIMEOUT)
            .await?;
        work(requester).await
    }
    .await;
    if let Err(err) = session.shutdown_with_grace(READ_GRACE).await {
        tracing::warn!(%err, "a short-lived codex process did not end cleanly");
    }
    result
}

/// Handshake, sandbox check and thread, then the translating task.
async fn start(options: codex::SpawnOptions, launch: CodexLaunch) -> Result<Spawned, AgentError> {
    let (session, outputs) = CodexSession::spawn(&options).await?;
    // On any error below the session is dropped, which kills its tree.
    let requester = session.connection().requester();
    let init = requester
        .initialize(env!("CARGO_PKG_VERSION"), START_TIMEOUT)
        .await?;
    let desktop = match &launch.mcp {
        Some(mcp) if !mcp.servers().is_empty() || mcp.desktop.is_some() => {
            check_mcp_names(&requester, &launch.cwd, mcp).await?
        }
        _ => None,
    };
    #[cfg(windows)]
    if launch.preset.needs_sandbox() {
        let status = codex::models::sandbox_readiness(&requester, START_TIMEOUT).await?;
        if status != "ready" {
            if matches!(&launch.provider, Some(crate::ProviderPlan::Codex(..))) {
                let reported = match status.as_str() {
                    "notConfigured" => "notConfigured",
                    "updateRequired" => "updateRequired",
                    "unavailable" => "unavailable",
                    _ => "unknown",
                };
                return Err(AgentError::ResponsesSandboxNotReady(reported));
            }
            return Err(AgentError::SandboxNotReady(codex_core_text(&status)));
        }
    }
    let oneshot = launch.oneshot.is_some();
    let mut params = json!({
        "cwd": launch.cwd.to_string_lossy(),
        "sandbox": launch.preset.sandbox(),
        // A one-shot run has nobody to ask: what needs more than reading fails.
        "approvalPolicy": if oneshot { "never" } else { launch.preset.approval_policy() },
        "approvalsReviewer": "user",
    });
    if let Some((name, descriptor)) = &desktop {
        set(
            &mut params,
            "config",
            json!({format!("mcp_servers.{name}"): descriptor}),
        );
    }
    if let (Some(model), Some(object)) = (&launch.model, params.as_object_mut()) {
        object.insert("model".to_owned(), json!(model));
    }
    // A saved rollout may remember another account; explicitly override its provider on resume.
    let entry = match &launch.provider {
        Some(crate::ProviderPlan::Codex(plan, _)) => Some(plan.entry()),
        _ => None,
    };
    if let Some(entry) = entry {
        set(&mut params, "modelProvider", json!(entry));
    }
    let answer = match &launch.resume {
        Some(thread_id) => {
            set(&mut params, "threadId", json!(thread_id));
            set(&mut params, "excludeTurns", json!(true));
            requester
                .request("thread/resume", params, START_TIMEOUT)
                .await
                .map_err(|err| match err {
                    // Codex's own words may carry paths or more; only the
                    // kind of failure goes on into the session's error.
                    AgentError::Rpc { message, .. } if message.contains("no rollout found") => {
                        AgentError::Control(format!(
                            "Codex has no saved copy of thread {thread_id}"
                        ))
                    }
                    AgentError::Rpc { code, .. } => AgentError::Control(format!(
                        "Codex could not resume thread {thread_id} (error {code})"
                    )),
                    other => other,
                })?
        }
        None => {
            // A one-shot thread is not kept: it never shows up in Codex's
            // history, nor in a list read from it.
            set(&mut params, "ephemeral", json!(oneshot));
            requester
                .request("thread/start", params, START_TIMEOUT)
                .await?
        }
    };
    if let Some(entry) = entry
        && (answer.get("modelProvider").and_then(Value::as_str) != Some(entry)
            || answer.get("model").and_then(Value::as_str) != launch.model.as_deref()
            || answer.get("approvalPolicy").and_then(Value::as_str)
                != Some(launch.preset.approval_policy()))
    {
        return Err(AgentError::Unsupported(
            "Codex did not confirm the chosen Responses account, model and approval policy",
        ));
    }
    check_sandbox(launch.preset, &launch.cwd, answer.get("sandbox"))?;
    let thread_id = answer
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or(AgentError::Unsupported("the answer names no thread"))?
        .to_owned();
    if launch
        .resume
        .as_deref()
        .is_some_and(|stored| stored != thread_id)
    {
        // A session is one thread: a resume that lands elsewhere would carry
        // the session's next messages into someone else's conversation.
        return Err(AgentError::Unsupported(
            "Codex resumed another thread than the session's",
        ));
    }
    let mut managed: Vec<String> = launch
        .mcp
        .as_ref()
        .map(|mcp| {
            mcp.servers()
                .iter()
                .map(|(name, _)| format!("{MCP_NAME_PREFIX}{name}"))
                .collect()
        })
        .unwrap_or_default();
    if let Some((name, _)) = desktop {
        managed.push(name);
    }
    let unmanaged_mcp = Arc::new(OnceLock::new());
    let mcp_count = tokio::spawn(count_unmanaged_mcp(
        requester.clone(),
        thread_id.clone(),
        managed,
        Arc::clone(&unmanaged_mcp),
    ));
    let info = SessionInfo {
        session_id: thread_id,
        model: answer
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| launch.model.clone())
            .unwrap_or_default(),
        permission_mode: launch.preset.as_str().to_owned(),
        cwd: launch.cwd.to_string_lossy().into_owned(),
        cli_version: answer
            .pointer("/thread/cliVersion")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| cli_version(&init)),
        ..SessionInfo::default()
    };
    let state = Arc::new(State {
        pending_ack: Mutex::new(None),
        keys: Mutex::new(HashMap::new()),
        turn: Mutex::new(TurnSettings {
            model: launch.model,
            effort: launch.effort,
            output_schema: launch.oneshot.and_then(|o| o.output_schema),
        }),
        interrupt_wanted: AtomicBool::new(false),
        info: Mutex::new(info),
        files: Arc::new(InputFiles::new(launch.inputs_dir)),
    });
    let (tx, rx) = mpsc::channel(OUTPUT_CAPACITY);
    let pump = tokio::spawn(translate(
        outputs,
        tx,
        Arc::clone(&state),
        requester.clone(),
    ));
    let control = Arc::new(CodexControl {
        terminator: session.terminator(),
        requester: requester.clone(),
        unmanaged_mcp,
    });
    Ok(Spawned {
        process: Box::new(CodexProcess {
            session,
            requester,
            state,
            pump,
            mcp_count,
            control,
        }),
        events: rx,
    })
}

/// Counts the MCP servers of `thread` that are not among `managed` (the
/// names Navak gave), and keeps the number in `count`. Only the number
/// leaves here: the names and addresses are the user's.
async fn count_unmanaged_mcp(
    requester: Requester,
    thread: String,
    managed: Vec<String>,
    count: Arc<OnceLock<u32>>,
) {
    match codex::mcp::list_server_names(&requester, &thread, MCP_LIST_TIMEOUT).await {
        Ok(names) => {
            let unmanaged = names.iter().filter(|name| !managed.contains(name)).count();
            let unmanaged = u32::try_from(unmanaged).unwrap_or(u32::MAX);
            tracing::debug!(
                unmanaged,
                managed = managed.len(),
                "MCP servers of the Codex thread read"
            );
            let _ = count.set(unmanaged);
        }
        // Only the kind: Codex's words may name the user's servers.
        Err(err) => tracing::debug!(
            kind = error_kind(&err),
            "the MCP servers of the Codex thread could not be read"
        ),
    }
}

/// A word for the kind of an agent error, without its text.
fn error_kind(err: &AgentError) -> &'static str {
    match err {
        AgentError::Rpc { .. } => "refused",
        AgentError::ControlTimeout => "timed out",
        AgentError::SessionClosed => "process gone",
        AgentError::Unsupported(_) => "unexpected answer",
        _ => "failed",
    }
}

/// Stops the start when a layer of Codex's own configuration (the user's
/// `config.toml`, a project's `.codex`, a managed one) already declares a
/// server under a name Navak gives: Codex would merge the two entries, so
/// the user's fields (headers, a command) would ride on Navak's server, or
/// the whole configuration would fail. Only the names are compared; the
/// values Codex returns are not kept or logged.
async fn check_mcp_names(
    requester: &Requester,
    cwd: &std::path::Path,
    mcp: &CodexMcp,
) -> Result<Option<(String, Value)>, AgentError> {
    let answer = requester
        .request(
            "config/read",
            json!({ "includeLayers": true, "cwd": cwd.to_string_lossy() }),
            START_TIMEOUT,
        )
        .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(_) if mcp.servers().is_empty() => return Ok(None),
        Err(err) => {
            return Err(match err {
                AgentError::Rpc { code, .. } => AgentError::Control(format!(
                    "Codex could not read its configuration (error {code})"
                )),
                other => other,
            });
        }
    };
    let taken = colliding_names(&answer, mcp);
    if taken.is_empty() {
        return Ok(mcp
            .desktop
            .as_ref()
            .and_then(|desktop| desktop_override(&answer, desktop)));
    }
    Err(AgentError::Control(format!(
        "the Codex configuration already has MCP server(s) named {}, the name(s) Navak gives          the session's profile; rename them in Codex's config.toml or choose another profile",
        taken.join(", ")
    )))
}

/// Select the stdio name after reading the effective configuration and its layers.
fn desktop_override(answer: &Value, desktop: &crate::DesktopMcp) -> Option<(String, Value)> {
    let layers = answer.get("layers")?.as_array()?;
    let effective = answer.get("config")?.as_object()?;
    let mut occupied = BTreeSet::new();
    for config in std::iter::once(effective).chain(
        layers
            .iter()
            .filter_map(|layer| layer.get("config").and_then(Value::as_object)),
    ) {
        if let Some(servers) = config.get("mcp_servers") {
            occupied.extend(servers.as_object()?.keys().cloned());
        }
    }
    Some((
        desktop.available_name(MCP_NAME_PREFIX, &occupied),
        desktop.descriptor(),
    ))
}

/// The names Navak gives (`navak_<name>`) that a layer of `config/read`'s
/// answer other than the command line's (`sessionFlags`) declares.
fn colliding_names(answer: &Value, mcp: &CodexMcp) -> Vec<String> {
    let managed: Vec<String> = mcp
        .servers()
        .iter()
        .map(|(name, _)| format!("{MCP_NAME_PREFIX}{name}"))
        .collect();
    let mut taken: Vec<String> = answer
        .get("layers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|layer| layer.pointer("/name/type").and_then(Value::as_str) != Some("sessionFlags"))
        .filter_map(|layer| {
            layer
                .pointer("/config/mcp_servers")
                .and_then(Value::as_object)
        })
        .flat_map(|servers| servers.keys())
        .filter(|name| managed.contains(name))
        .cloned()
        .collect();
    taken.sort();
    taken.dedup();
    taken
}

/// Refuses a thread whose effective sandbox, as Codex reports it, gives
/// more than the session's preset: settings of Codex's own (or of the
/// engine's `[codex] config`) can add folders or network to a mode. Paths
/// are not put into the error.
fn check_sandbox(
    preset: Preset,
    cwd: &std::path::Path,
    policy: Option<&Value>,
) -> Result<(), AgentError> {
    if preset == Preset::FullAccess {
        return Ok(());
    }
    let kind = policy
        .and_then(|policy| policy.get("type"))
        .and_then(Value::as_str);
    let network = policy
        .and_then(|policy| policy.get("networkAccess"))
        .and_then(Value::as_bool);
    let wider = match (kind, preset) {
        (Some("readOnly"), _) => network != Some(false),
        (Some("workspaceWrite"), Preset::Auto) => {
            let inside = |root: &Value| {
                root.as_str().is_some_and(|root| {
                    let root = std::path::Path::new(root);
                    let lower = |path: &std::path::Path| path.to_string_lossy().to_lowercase();
                    std::path::Path::new(&lower(root)).starts_with(lower(cwd))
                })
            };
            network != Some(false)
                || !policy
                    .and_then(|policy| policy.get("writableRoots"))
                    .and_then(Value::as_array)
                    .is_some_and(|roots| roots.iter().all(inside))
        }
        _ => true,
    };
    if wider {
        return Err(AgentError::Control(format!(
            "Codex reports a sandbox wider than the session's {} preset (more folders, network or              no sandbox); check the sandbox settings of Codex's config.toml and of [codex] in Navak's",
            preset.as_str()
        )));
    }
    Ok(())
}

/// A short, safe rendering of a status word Codex gave.
#[cfg(any(windows, test))]
fn codex_core_text(status: &str) -> String {
    status
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(40)
        .collect()
}

/// The version in `userAgent` (`navak/0.173.0 (…)`), when there is one.
fn cli_version(init: &Value) -> String {
    init.get("userAgent")
        .and_then(Value::as_str)
        .and_then(|agent| agent.split_whitespace().next())
        .and_then(|first| first.split('/').nth(1))
        .unwrap_or_default()
        .to_owned()
}

fn set(params: &mut Value, key: &str, value: Value) {
    if let Some(object) = params.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
}

/// Model and effort of the next turns.
#[derive(Debug, Default)]
struct TurnSettings {
    model: Option<String>,
    effort: Option<String>,
    /// `outputSchema` of every turn (one-shot runs only).
    output_schema: Option<Value>,
}

/// What the process handle and its translating task share.
#[derive(Debug)]
struct State {
    /// The uuid of the message whose turn has not started yet.
    pending_ack: Mutex<Option<String>>,
    /// Open approval requests by the id they are shown under.
    keys: Mutex<HashMap<String, ApprovalKey>>,
    turn: Mutex<TurnSettings>,
    /// A stop came before Codex named the turn; it is sent once it does.
    interrupt_wanted: AtomicBool,
    /// The session's details, sent with every turn start.
    info: Mutex<SessionInfo>,
    /// Copies of pictures the running turn may still read; shared with a
    /// copying that may outlast its caller.
    files: Arc<InputFiles>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Plain value swaps: a panic cannot leave them half-written.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The id a request is shown under: unique in the engine's process, since
/// the serial number is.
fn shown_id(request: &ApprovalRequest) -> String {
    format!("{REQUEST_ID_PREFIX}{}", request.serial)
}

/// An approval request in the shape the manager shows.
fn tool_request(id: String, request: ApprovalRequest) -> ToolRequest {
    let allowed_decisions = request.allowed_decisions();
    let suggestions = request
        .suggestions
        .iter()
        .map(codex::approval::describe_suggestion)
        .collect();
    let tool_name = request.tool_name().to_owned();
    let needs_owner = request.kind.is_local_preview();
    let mut input = request.input;
    // Allowing a change may grant writing under this folder: it is shown.
    if let (Some(root), Some(object)) = (&request.grant_root, input.as_object_mut()) {
        object.insert("grantRoot".to_owned(), json!(root));
    }
    ToolRequest {
        allowed_decisions,
        suggestions,
        request_id: id,
        tool_name,
        display_name: None,
        description: None,
        tool_use_id: Some(request.item_id),
        input,
        permission_suggestions: request.suggestions,
        blocked_path: request.grant_root,
        decision_reason: request.reason.map(Value::String),
        requires_user_interaction: needs_owner,
    }
}

/// Turns Codex's outputs into the manager's, in order.
async fn translate(
    mut outputs: mpsc::Receiver<codex::Output>,
    tx: mpsc::Sender<Output>,
    state: Arc<State>,
    requester: Requester,
) {
    let mut listening = true;
    // The turn that ended last: a message Codex took into it may be
    // reported only after its end.
    let mut ended: Option<String> = None;
    while let Some(output) = outputs.recv().await {
        let translated = match output {
            // Sent with every turn start instead.
            codex::Output::Event(AgentEvent::SessionStarted(_)) => Vec::new(),
            codex::Output::Event(AgentEvent::TurnCompleted(summary)) => {
                ended.clone_from(&summary.id);
                state.interrupt_wanted.store(false, Ordering::Release);
                // Nothing reads the turn's pictures any more.
                state.files.remove_all();
                let mut out = Vec::new();
                // A turn that ended before its start was reported still took
                // the message in.
                if let Some(uuid) = lock(&state.pending_ack).take() {
                    out.push(Output::Ack(UserAck {
                        uuid,
                        delivery: Delivery::Started,
                    }));
                }
                out.push(Output::Event(AgentEvent::TurnCompleted(summary)));
                out
            }
            codex::Output::Event(event) => vec![Output::Event(event)],
            codex::Output::TurnStarted { thread_id, turn_id } => {
                let mut info = lock(&state.info).clone();
                if info.session_id != thread_id {
                    // Not the session's thread: nothing of it is the session's.
                    tracing::warn!("a turn of another thread in a session's process");
                    continue;
                }
                if let Some(model) = &lock(&state.turn).model {
                    info.model.clone_from(model);
                }
                let mut out = vec![Output::Event(AgentEvent::SessionStarted(Box::new(info)))];
                if let Some(uuid) = lock(&state.pending_ack).take() {
                    out.push(Output::Ack(UserAck {
                        uuid,
                        delivery: Delivery::Started,
                    }));
                }
                if state.interrupt_wanted.swap(false, Ordering::AcqRel) {
                    let requester = requester.clone();
                    tokio::spawn(async move {
                        if let Err(err) = requester.interrupt_turn(&turn_id, TURN_TIMEOUT).await {
                            tracing::warn!(%err, "could not stop a codex turn that started after the stop");
                        }
                    });
                }
                out
            }
            codex::Output::Request(request) => {
                let id = shown_id(&request);
                lock(&state.keys).insert(id.clone(), request.key());
                vec![Output::Request(Box::new(tool_request(id, *request)))]
            }
            codex::Output::RequestClosed {
                id,
                turn_id,
                reason,
            } => {
                let shown = {
                    let mut keys = lock(&state.keys);
                    let found = keys
                        .iter()
                        .find(|(_, key)| key.id == id && key.turn_id == turn_id)
                        .map(|(shown, _)| shown.clone());
                    if let Some(shown) = &found {
                        keys.remove(shown);
                    }
                    found
                };
                // The manager closes the requests of a turn that ended, and
                // all of a process that ended, itself.
                match (shown, reason) {
                    (Some(shown), RequestClosed::CancelledByAgent) => {
                        vec![Output::RequestCancelled(shown)]
                    }
                    _ => Vec::new(),
                }
            }
            // Taken into a turn already over: the turn had it and answered
            // it, so the message is done, with no turn of its own to wait for.
            codex::Output::Steered { tag, turn_id } if ended.as_deref() == Some(&turn_id) => {
                vec![Output::Ack(UserAck {
                    uuid: tag,
                    delivery: Delivery::Completed,
                })]
            }
            codex::Output::Steered { tag, .. } => vec![Output::Ack(UserAck {
                uuid: tag,
                delivery: Delivery::Started,
            })],
            codex::Output::RequestRefused { .. } => Vec::new(),
        };
        for output in translated {
            // Once the session stops listening, keep draining: a full
            // channel would stall the connection mid-turn.
            if listening && tx.send(output).await.is_err() {
                listening = false;
            }
        }
    }
}

/// A live `codex app-server` of a session.
struct CodexProcess {
    session: CodexSession,
    requester: Requester,
    state: Arc<State>,
    pump: JoinHandle<()>,
    /// Reads how many MCP servers Codex loads on its own; ends with the
    /// process at the latest.
    mcp_count: JoinHandle<()>,
    control: Arc<CodexControl>,
}

impl CodexProcess {
    async fn start_turn(&self, input: Vec<Value>, uuid: &str) -> Result<(), AgentError> {
        if self.requester.turn_id().is_some() {
            // Codex takes a message into a running turn only through
            // `turn/steer` (`AgentProcess::steer`).
            self.state.files.remove_tag(uuid);
            return Err(AgentError::Unsupported(
                "a message into a running Codex turn",
            ));
        }
        let mut params = json!({});
        {
            let turn = lock(&self.state.turn);
            if let Some(model) = &turn.model {
                set(&mut params, "model", json!(model));
            }
            if let Some(effort) = &turn.effort {
                set(&mut params, "effort", json!(effort));
            }
            if let Some(schema) = &turn.output_schema {
                set(&mut params, "outputSchema", schema.clone());
            }
        }
        *lock(&self.state.pending_ack) = Some(uuid.to_owned());
        match self.requester.start_turn(input, params, TURN_TIMEOUT).await {
            Ok(_) => Ok(()),
            Err(err) => {
                {
                    let mut pending = lock(&self.state.pending_ack);
                    if pending.as_deref() == Some(uuid) {
                        *pending = None;
                        // No turn will come for a stop to wait for.
                        self.state.interrupt_wanted.store(false, Ordering::Release);
                    }
                }
                if matches!(err, AgentError::Rpc { .. }) {
                    // Refused: no turn will read the pictures.
                    self.state.files.remove_tag(uuid);
                }
                Err(err)
            }
        }
    }

    /// Codex's input for a message: its text, then every picture as a copy
    /// Codex reads (`localImage`), kept under `uuid` until the turn ends.
    async fn input_of(&self, blocks: &[UserBlock], uuid: &str) -> Result<Vec<Value>, AgentError> {
        let mut text = String::new();
        let mut pictures = Vec::new();
        for block in blocks {
            match block {
                UserBlock::Text(part) => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(part);
                }
                UserBlock::Image { path, bytes, .. } => pictures.push((path.clone(), *bytes)),
            }
        }
        if self.state.files.dir().is_none() {
            if !pictures.is_empty() {
                text.push_str(&format!(
                    "\n[{} picture(s) not sent: no folder for them is set up]",
                    pictures.len()
                ));
            }
            return Ok(vec![codex::text_input(&text)]);
        }
        // Each copy is owned under `uuid` as soon as it exists.
        let copies =
            match copy_pictures(Arc::clone(&self.state.files), pictures, uuid.to_owned()).await {
                Ok(copies) => copies,
                Err(err) => {
                    // Only the kind: the error may name the engine's folders.
                    tracing::warn!(kind = ?err.kind(), "a picture for Codex could not be prepared");
                    return Err(AgentError::Unsupported(
                        "a picture of the message could not be prepared for Codex",
                    ));
                }
            };
        let mut input = Vec::with_capacity(copies.len() + 1);
        if !text.is_empty() || copies.is_empty() {
            input.push(codex::text_input(&text));
        }
        for copy in copies {
            input.push(codex::local_image_input(&copy));
        }
        Ok(input)
    }

    /// Puts a message into the running turn (`turn/steer`, naming the turn
    /// Navak knows). Refused, it fails with [`AgentError::SteerRefused`] and
    /// nothing of it stays with Codex.
    async fn steer_turn(&self, input: Vec<Value>, uuid: &str) -> Result<(), AgentError> {
        let Some(turn) = self.requester.turn_id() else {
            self.state.files.remove_tag(uuid);
            return Err(AgentError::SteerRefused);
        };
        if self.requester.open_requests() > 0 {
            // The turn waits for the user's decision; a message joining it
            // now would reach the model beside that decision. It waits in
            // the queue, first, until the request closes.
            self.state.files.remove_tag(uuid);
            return Err(AgentError::SteerRefused);
        }
        match self
            .requester
            .steer_turn(&turn, input, uuid, TURN_TIMEOUT)
            .await
        {
            Ok(_) => Ok(()),
            Err(err) => {
                if let AgentError::Rpc { code, .. } = &err {
                    // Codex answered: nothing of the message is in a turn.
                    self.state.files.remove_tag(uuid);
                    if *code == INVALID_REQUEST {
                        // "no active turn to steer", or another turn runs.
                        return Err(AgentError::SteerRefused);
                    }
                }
                Err(err)
            }
        }
    }
}

impl AgentProcess for CodexProcess {
    fn pid(&self) -> u32 {
        self.session.pid()
    }

    fn send_user_text<'a>(
        &'a self,
        text: &'a str,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.start_turn(vec![codex::text_input(text)], uuid))
    }

    fn send_user_blocks<'a>(
        &'a self,
        blocks: &'a [UserBlock],
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let input = self.input_of(blocks, uuid).await?;
            self.start_turn(input, uuid).await
        })
    }

    fn steer<'a>(
        &'a self,
        text: &'a str,
        blocks: Option<&'a [UserBlock]>,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let input = match blocks {
                Some(blocks) => self.input_of(blocks, uuid).await?,
                None => vec![codex::text_input(text)],
            };
            self.steer_turn(input, uuid).await
        })
    }

    fn interrupt(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async move {
            if self.requester.turn_id().is_none() {
                // A message is written and Codex has not named its turn yet:
                // the turn is stopped as soon as it is named. Without such a
                // message there is nothing to stop, and nothing is kept for
                // a later turn.
                if lock(&self.state.pending_ack).is_some() {
                    self.state.interrupt_wanted.store(true, Ordering::Release);
                }
                return Ok(());
            }
            self.requester.interrupt(TURN_TIMEOUT).await
        })
    }

    fn change(
        &self,
        change: LiveChange,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let _ = deadline;
        // Codex takes model and effort with every `turn/start`: a change
        // holds from the next turn on.
        let result = match change {
            LiveChange::Model(model) => {
                lock(&self.state.turn).model = Some(model);
                Ok(())
            }
            LiveChange::Effort(effort) => {
                lock(&self.state.turn).effort = Some(effort);
                Ok(())
            }
            LiveChange::PermissionMode(_) => Err(AgentError::Unsupported(
                "changing the permission mode of a live Codex process",
            )),
        };
        Box::pin(async move { result })
    }

    fn answer(
        &self,
        request: AnsweredRequest,
        answer: RequestAnswer,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let key = lock(&self.state.keys).get(&request.id).cloned();
        let requester = self.requester.clone();
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let Some(key) = key else {
                return Err(AgentError::CodexAnswer(AnswerRefused::NotOpen(
                    RpcId::Text(request.id),
                )));
            };
            requester.answer(&key, &answer, deadline).await?;
            lock(&state.keys).remove(&request.id);
            Ok(())
        })
    }

    fn stderr_tail(&self) -> StderrTail {
        // Codex logs to stderr whatever it handles (paths, message text):
        // none of it may become the session's stored error, which then
        // reads how the process exited instead.
        StderrTail::new(1)
    }

    fn control(&self) -> Arc<dyn ProcessControl> {
        Arc::clone(&self.control) as Arc<dyn ProcessControl>
    }

    fn session_id(&self) -> Option<String> {
        self.requester.thread_id()
    }

    fn shutdown(
        self: Box<Self>,
        grace: Duration,
    ) -> BoxFuture<'static, Result<ShutdownOutcome, AgentError>> {
        let Self {
            session,
            pump,
            state,
            mcp_count,
            ..
        } = *self;
        mcp_count.abort();
        Box::pin(async move {
            let outcome = session.shutdown_with_grace(grace).await;
            // The process is gone: no turn reads the pictures any more.
            state.files.remove_all();
            // Its input ended with the connection's; it only drains now.
            let mut pump = pump;
            if tokio::time::timeout(READ_GRACE, &mut pump).await.is_err() {
                pump.abort();
            }
            outcome
        })
    }
}

/// Reaches a live Codex process without owning it.
#[derive(Debug)]
struct CodexControl {
    terminator: Terminator,
    requester: Requester,
    /// Set once the thread's MCP servers were read.
    unmanaged_mcp: Arc<OnceLock<u32>>,
}

impl ProcessControl for CodexControl {
    fn terminate(&self) -> bool {
        self.terminator.terminate()
    }

    fn accounting(&self) -> Option<JobAccounting> {
        ProcessControl::accounting(&self.terminator)
    }

    fn hold(&self) -> Option<Arc<dyn ProcessControl>> {
        ProcessControl::hold(&self.terminator)
    }

    fn history_page(&self, query: PageQuery) -> BoxFuture<'static, Result<Page, AgentError>> {
        let requester = self.requester.clone();
        Box::pin(async move { history::read_page(&requester, &query, READ_TIMEOUT).await })
    }

    fn unmanaged_mcp_servers(&self) -> Option<u32> {
        self.unmanaged_mcp.get().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_version_should_come_from_the_user_agent() {
        let init = json!({"userAgent": "navak/0.173.0 (Windows 10.0.19045; x86_64) x"});
        assert_eq!(cli_version(&init), "0.173.0");
        assert_eq!(cli_version(&json!({})), "");
    }

    fn launch(mcp: Option<CodexMcp>) -> CodexLaunch {
        CodexLaunch {
            provider: None,
            home: None,
            cwd: PathBuf::from(r"C:\w"),
            model: None,
            effort: None,
            preset: Preset::Auto,
            resume: None,
            inputs_dir: None,
            mcp,
            oneshot: None,
            guard_config: Vec::new(),
            guard_env: crate::SecretEnv::default(),
            session: None,
        }
    }

    #[test]
    fn an_own_codex_home_should_be_the_last_codex_home_and_keep_its_sign_in_in_a_file() {
        let mut defaults = CodexDefaults::default();
        defaults
            .env
            .push(("codex_home".into(), r"C:\elsewhere".into()));
        let spawner = CodexSpawner::new("codex.exe", defaults);
        let home = PathBuf::from(r"C:\data\homes\x");

        let own = spawner.options(PathBuf::from(r"C:\w"), Some(&home));
        let users = spawner.options(PathBuf::from(r"C:\w"), None);

        let last_home = own
            .env
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case("CODEX_HOME"))
            .map(|(_, value)| value.clone());
        assert_eq!(last_home, Some(home.into_os_string()));
        assert_eq!(
            own.config.last().map(String::as_str),
            Some(navak_core::agent_home::CODEX_FILE_CREDENTIALS)
        );
        assert!(
            !users
                .config
                .iter()
                .any(|c| c == navak_core::agent_home::CODEX_FILE_CREDENTIALS)
        );
    }

    #[test]
    fn only_command_line_pre_tool_use_hooks_should_be_read_from_the_hook_list() {
        // The shape `hooks/list` of Codex 0.173.0 answered with for a `-c` hook.
        let listed = json!({"data": [{"cwd": "C:\\w", "warnings": [], "errors": [], "hooks": [
            {"key": "C:\\<session-flags>\\config.toml:pre_tool_use:0:0",
             "eventName": "preToolUse", "handlerType": "command", "command": "x",
             "source": "sessionFlags", "currentHash": "sha256:ab", "trustStatus": "untrusted"},
            {"key": "C:\\Users\\u\\.codex\\hooks.json:pre_tool_use:0:0",
             "eventName": "preToolUse", "source": "user", "currentHash": "sha256:cd"},
            {"key": "C:\\<session-flags>\\config.toml:stop:0:0",
             "eventName": "stop", "source": "sessionFlags", "currentHash": "sha256:ef"}
        ]}]});

        assert_eq!(
            command_line_hooks(&listed),
            [(
                "C:\\<session-flags>\\config.toml:pre_tool_use:0:0".to_owned(),
                "sha256:ab".to_owned()
            )]
        );
        assert!(command_line_hooks(&json!({})).is_empty());
    }

    #[test]
    fn profile_servers_should_be_on_the_command_line_and_their_token_only_in_the_environment() {
        const TOKEN: &str = "0f3a9c-token-of-this-process";
        let spawner = CodexSpawner::new("codex.exe", CodexDefaults::default());
        let mcp = CodexMcp::new(
            vec![
                (
                    "docs".to_owned(),
                    "http://127.0.0.1:4100/docs/mcp".to_owned(),
                ),
                (
                    "web-1".to_owned(),
                    "http://127.0.0.1:4100/web-1/mcp".to_owned(),
                ),
            ],
            TOKEN.to_owned(),
        );

        let options = spawner.session_options(&launch(Some(mcp)));
        let args: Vec<String> = options
            .args()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let shown = format!("{options:?}");

        assert!(args.iter().all(|arg| !arg.contains(TOKEN)), "{args:?}");
        assert!(!shown.contains(TOKEN), "{shown}");
        assert!(
            args.contains(
                &"mcp_servers.navak_docs={url=\"http://127.0.0.1:4100/docs/mcp\", bearer_token_env_var=\"NAVAK_MCP_TOKEN\"}"
                    .to_owned()
            ) && args.contains(
                &"mcp_servers.navak_web-1={url=\"http://127.0.0.1:4100/web-1/mcp\", bearer_token_env_var=\"NAVAK_MCP_TOKEN\"}"
                    .to_owned()
            ),
            "{args:?}"
        );
        assert_eq!(
            options.env,
            vec![(OsString::from(MCP_TOKEN_ENV), OsString::from(TOKEN))]
        );
    }

    #[test]
    fn a_session_without_servers_should_get_no_mcp_flags_and_no_token() {
        let spawner = CodexSpawner::new("codex.exe", CodexDefaults::default());

        let without = spawner.session_options(&launch(None));
        let empty = spawner.session_options(&launch(Some(CodexMcp::new(
            Vec::new(),
            "unused".to_owned(),
        ))));

        for options in [without, empty] {
            // Only the preset's limits of the workspace sandbox.
            assert_eq!(
                options.config,
                [
                    "sandbox_workspace_write.network_access=false",
                    "sandbox_workspace_write.writable_roots=[]"
                ]
            );
            assert!(options.env.is_empty());
        }
    }

    fn servers(names: &[&str]) -> CodexMcp {
        CodexMcp::new(
            names
                .iter()
                .map(|name| ((*name).to_owned(), format!("http://127.0.0.1:1/{name}/mcp")))
                .collect(),
            "t".to_owned(),
        )
    }

    #[test]
    fn the_desktop_stdio_name_preserves_personal_and_command_line_servers() {
        let desktop = crate::DesktopMcp::new(
            navak_core::mcp::ServerName::new("desktop").unwrap(),
            r"C:\Program Files\Navak\navak.exe".into(),
            navak_core::model::SessionId("interactive".into()),
            r"\\.\pipe\fixture".into(),
        );
        let answer = json!({
            "config": {"mcp_servers": {"navak_desktop": {"url": "https://example.invalid"}}},
            "layers": [{"name": {"type": "sessionFlags"}, "config": {
                "mcp_servers": {"navak_desktop-2": {"command": "personal"}}}}]
        });
        let (name, settings) = desktop_override(&answer, &desktop).unwrap();
        assert_eq!(name, "navak_desktop-3");
        assert_eq!(settings["command"], r"C:\Program Files\Navak\navak.exe");
        assert_eq!(
            settings["args"],
            json!(["desktop-mcp", "--session", "interactive"])
        );
        assert_eq!(settings["env"], json!({"NAVAK_PIPE": r"\\.\pipe\fixture"}));
        assert!(desktop_override(&json!({"config": {}}), &desktop).is_none());
    }

    #[test]
    fn only_layers_other_than_the_command_line_should_count_as_a_collision() {
        let answer = json!({ "layers": [
            { "name": { "type": "sessionFlags" }, "config": { "mcp_servers": { "navak_docs": {}, "navak_web": {} } } },
            { "name": { "type": "user" }, "config": { "mcp_servers": { "navak_web": {}, "docs": {} } } },
            { "name": { "type": "project" }, "config": null },
        ] });

        assert_eq!(
            colliding_names(&answer, &servers(&["docs", "web"])),
            ["navak_web"]
        );
        assert!(colliding_names(&json!({}), &servers(&["docs"])).is_empty());
    }

    #[test]
    fn a_sandbox_wider_than_the_preset_should_be_refused() {
        let cwd = std::path::Path::new(r"C:\Work\Repo");
        let write = |roots: Value, network: bool| json!({ "type": "workspaceWrite", "writableRoots": roots, "networkAccess": network });
        let read = json!({ "type": "readOnly", "networkAccess": false });
        let ok = |preset, policy: Value| check_sandbox(preset, cwd, Some(&policy)).is_ok();

        assert!(ok(Preset::Auto, write(json!([]), false)));
        assert!(ok(Preset::Auto, write(json!([r"c:\work\repo\sub"]), false)));
        assert!(ok(Preset::Auto, read.clone()));
        assert!(ok(Preset::ReadOnly, read));
        assert!(!ok(Preset::Auto, write(json!([]), true)));
        assert!(!ok(Preset::Auto, write(json!([r"C:\Work"]), false)));
        assert!(!ok(Preset::Auto, write(json!([r"C:\Work\Repo2"]), false)));
        assert!(!ok(Preset::Auto, json!({ "type": "dangerFullAccess" })));
        assert!(!ok(Preset::ReadOnly, write(json!([]), false)));
        assert!(!ok(
            Preset::ReadOnly,
            json!({ "type": "readOnly", "networkAccess": true })
        ));
        assert!(check_sandbox(Preset::Auto, cwd, None).is_err());
        assert!(ok(
            Preset::FullAccess,
            json!({ "type": "dangerFullAccess" })
        ));
    }

    #[test]
    fn a_url_should_be_quoted_as_a_toml_string() {
        assert_eq!(toml_string("a\"b\\c\u{1}"), "\"a\\\"b\\\\c\\u0001\"");
    }

    #[test]
    fn a_status_word_should_be_kept_short_and_plain() {
        assert_eq!(codex_core_text("notConfigured"), "notConfigured");
        assert_eq!(codex_core_text("a b\u{202e}c"), "abc");
    }
}
