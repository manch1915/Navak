//! The outbox's hook in every agent process: a check before each command runs, whatever
//! the agent's permission mode and its own rules say.
//!
//! The permission point (`permission_gate`) sees only the commands an agent asks about.
//! In modes where it does not ask (Claude Code's `bypassPermissions` and `auto`, Codex's
//! `full-access`, Codex's sandbox, the owner's `allow` rules of either CLI) a command
//! never reaches it. So every process a session starts carries a `PreToolUse` hook that
//! runs this engine's own executable (`navak-engine --hook pre-tool-use`) before each
//! shell command; the hook asks the engine over the pipe (`hook.check`) and refuses an
//! outward command after putting it in the outbox.
//!
//! - **Claude Code** gets a settings file of Navak's (`--settings`, in Navak's data
//!   folder) with the hook, `onFailure: "block"` (a hook that cannot run refuses the
//!   call) and `disableAllHooks: false` (a project cannot switch it off). A hook's
//!   `deny` holds in every permission mode and before every `allow` rule.
//! - **Codex** gets the hook on its command line (`-c hooks.PreToolUse=...`), with the
//!   hooks feature on, and the hook's trust (`-c hooks.state=...`): Codex runs a hook
//!   that is not in its own files only once its hash is trusted. The hash is asked of a
//!   short-lived Codex (`hooks/list`) once per Codex executable and drive. Nothing is
//!   written to `~/.claude` or `~/.codex`.
//! - The hook finds the engine through the pipe name in its environment and proves it
//!   belongs to a session with a token the engine made for that session's process
//!   ([`navak_ipc::HOOK_TOKEN_ENV`]); `hook.check` answers no other token. Every process
//!   gets a new token, which stops being answered once the process is gone. The token is
//!   never on a command line or in a log.
//! - **Claude Code on a custom provider** clears every variable that looks like a
//!   credential from its hooks' environment, the token's included, and takes its
//!   settings inline only (the provider's pins are merged into them). Its process gets a
//!   ticket instead: a file in the engine's runtime folder, created readable only by the
//!   user (its access list is given when the file is made, so it never has the folder's
//!   entries), named at random, that holds the token; its path goes in
//!   [`navak_ipc::HOOK_TICKET_ENV`], set in the process and pinned in the inline
//!   settings with the pipe's name and the session's id ([`navak_ipc::HOOK_SESSION_ENV`]),
//!   so a project's settings cannot point the hook elsewhere. Such a token is bound to
//!   its session: `hook.check` refuses it without that session's id or with another
//!   one's, so a ticket given another session's token is refused, not judged by the
//!   other session's project. The file is deleted when the process is gone, and every
//!   ticket left by an earlier engine when the engine starts. A ticket that cannot be
//!   written fails the start: such a session never runs without the hook.
//!
//! The owner's tool rules that deny go to the CLI too, for what the hook does not see
//! (`navak_outbox::claude_deny_rules`, `navak_outbox::codex_deny_config`): Claude Code
//! gets them as `permissions.deny` in the same settings file (one file per set of
//! denials, named by its content), Codex as `-c` values after the hook's. They are read
//! when a process starts; a rule changed later acts through the hook and the permission
//! point until the next start.
//!
//! When Codex's hook cannot be set up (an older Codex, a failed probe), a Codex session
//! runs only `read-only`, unless `[outbox] allow_unguarded_modes` lets it run its mode
//! unchecked, and then its runtime says so.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use navak_agents::codex::Preset;
use navak_core::model::{AgentKind, Session, SessionId};
use navak_sessions::{BoxFuture, CommandGuard, LaunchGuard, ProcessHold, SecretEnv};
use serde_json::json;

use crate::agent_cli::LocatingSpawner;
use crate::tool_rules::ToolRules;

/// The arguments that make the engine's executable run as the hook.
pub const HOOK_ARGS: [&str; 2] = ["--hook", "pre-tool-use"];

/// Seconds an agent gives the hook. Longer than the hook's own wait for the engine
/// ([`navak_ipc::hook_client::HOOK_WAIT`]), so the hook answers first.
const HOOK_TIMEOUT_SECS: u64 = 30;

/// Claude Code's tools that run commands (`Monitor` runs one in the background), and its
/// tools that write files: those are checked only for Navak's own folders.
const CLAUDE_MATCHER: &str = "Bash|PowerShell|Monitor|Edit|MultiEdit|Write|NotebookEdit";

/// The name Codex gives every shell-like tool in hooks, and its file edits: those are
/// checked only for Navak's own folders.
const CODEX_MATCHER: &str = "Bash|apply_patch";

/// The start of the name of every hook ticket file in the runtime folder.
const TICKET_PREFIX: &str = "hook-ticket-";

/// Why a Codex mode does not start without the hook.
fn unguarded_refused(preset: &str, why: &str) -> String {
    format!(
        "Navak could not set up its check of Codex's commands ({why}), and in the \
         {preset:?} mode Codex runs commands nobody confirms, so a push or a message could \
         leave without the outbox. Use the \"read-only\" mode, update Codex, or set \
         [outbox] allow_unguarded_modes = true to run it unchecked."
    )
}

/// The trust of Codex's hook: the `(key, hash)` pairs `hooks.state` must name.
type Trusted = Vec<(String, String)>;

/// The trust of Codex's hook, or why it is not known.
type CodexTrust = Result<Trusted, String>;

/// Known trust by Codex executable and drive.
type TrustCache = HashMap<(PathBuf, String, bool), Trusted>;

struct Inner {
    /// The engine's executable, which the hook runs.
    program: PathBuf,
    /// The engine's pipe, for the hook.
    pipe: String,
    /// Claude Code's settings file with the hook, or why it could not be written.
    claude_settings: Result<String, String>,
    /// Where settings files are written.
    dir: PathBuf,
    /// Where hook tickets are written: the engine's runtime folder.
    tickets: PathBuf,
    /// The tool rules, for the denials each process starts with.
    tool_rules: ToolRules,
    spawner: LocatingSpawner,
    allow_unguarded: bool,
    /// Token → whom it was given to; one per live process.
    tokens: Mutex<HashMap<String, Issued>>,
    /// Codex's hook trust by executable and drive, once known.
    codex_trust: tokio::sync::Mutex<TrustCache>,
    /// The last probe of Codex's hook failed: why.
    codex_failed: Mutex<Option<String>>,
}

/// Gives every agent process the outbox's hook and answers who a hook token belongs to.
/// Cheap to clone.
#[derive(Clone)]
pub(crate) struct HookGuard(Arc<Inner>);

impl std::fmt::Debug for HookGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookGuard")
            .field("program", &self.0.program)
            .finish_non_exhaustive()
    }
}

impl HookGuard {
    /// A guard whose hook runs `program`, reaching the engine at `pipe`; Claude Code's
    /// settings file is written into `dir`, hook tickets into `tickets`.
    pub(crate) fn new(
        program: PathBuf,
        pipe: String,
        dir: &Path,
        tickets: &Path,
        spawner: LocatingSpawner,
        allow_unguarded: bool,
        tool_rules: ToolRules,
    ) -> Self {
        let claude_settings = write_claude_settings(&program, dir, &[]);
        if let Err(err) = &claude_settings {
            tracing::error!(error = %err, "outbox: the hook settings of Claude Code could not be written; Claude Code sessions will not start");
        }
        Self(Arc::new(Inner {
            program,
            pipe,
            claude_settings,
            dir: dir.to_path_buf(),
            tickets: tickets.to_path_buf(),
            tool_rules,
            spawner,
            allow_unguarded,
            tokens: Mutex::new(HashMap::new()),
            codex_trust: tokio::sync::Mutex::new(HashMap::new()),
            codex_failed: Mutex::new(None),
        }))
    }

    /// The session a hook token was given to, for a hook of the process of `claimed`
    /// (the session the engine named for the process, when it named one). `None` for an
    /// unknown token, a token of a process that is gone, a token given to another session
    /// than `claimed`, and a bound token without `claimed`.
    pub(crate) fn session_of(
        &self,
        token: &str,
        claimed: Option<&SessionId>,
    ) -> Option<(SessionId, AgentKind)> {
        if token.is_empty() {
            return None;
        }
        let issued = self
            .0
            .tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(token)
            .cloned()?;
        match claimed {
            Some(claimed) if *claimed != issued.session => None,
            None if issued.bound => None,
            _ => Some((issued.session, issued.agent)),
        }
    }

    /// A new token for one process of `session`, answered until the lease is dropped
    /// (with the process). A `bound` token is answered only to a hook that names
    /// `session` too.
    fn issue(&self, session: &SessionId, agent: AgentKind, bound: bool) -> (String, TokenLease) {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        self.0
            .tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                token.clone(),
                Issued {
                    session: session.clone(),
                    agent,
                    bound,
                },
            );
        let lease = TokenLease {
            inner: Arc::clone(&self.0),
            token: token.clone(),
        };
        (token, lease)
    }

    fn env(&self, token: String) -> SecretEnv {
        SecretEnv(vec![
            (
                OsString::from(navak_ipc::HOOK_TOKEN_ENV),
                OsString::from(token),
            ),
            (
                OsString::from(navak_ipc::PIPE_ENV),
                OsString::from(&self.0.pipe),
            ),
        ])
    }

    /// The `-c` value of Codex's hook.
    fn codex_hook(&self) -> String {
        let command = codex_command_line(&self.0.program);
        format!(
            "hooks.PreToolUse=[{{matcher={},hooks=[{{type=\"command\",command={},timeout={HOOK_TIMEOUT_SECS},onFailure=\"block\"}}]}}]",
            toml_string(CODEX_MATCHER),
            toml_string(&command),
        )
    }

    /// The trust of Codex's hook for a process started in `cwd`.
    async fn codex_trust(&self, cwd: &Path, private_home: bool) -> CodexTrust {
        let spawner = self.0.spawner.codex().map_err(|err| err.to_string())?;
        let exe = spawner.executable().to_path_buf();
        let drive = cwd
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let mut cache = self.0.codex_trust.lock().await;
        let cache_key = (exe, drive, private_home);
        if let Some(known) = cache.get(&cache_key) {
            return Ok(known.clone());
        }
        // A custom account's hook probe needs neither sign-in nor session history.
        let home = private_home
            .then(tempfile::tempdir)
            .transpose()
            .map_err(|err| err.to_string())?;
        let found = spawner
            .hook_trust_in(
                cwd.to_path_buf(),
                home.as_ref().map(tempfile::TempDir::path),
                vec![self.codex_hook()],
            )
            .await
            .map_err(|err| format!("Codex did not list the hook: {err}"))?;
        if found.is_empty() {
            return Err("this Codex does not run hooks given on its command line".to_owned());
        }
        if found
            .iter()
            .any(|(key, hash)| key.contains('\'') || !hash.is_ascii())
        {
            return Err("Codex named the hook in a way Navak cannot repeat".to_owned());
        }
        cache.insert(cache_key, found.clone());
        Ok(found)
    }

    /// The owner's denials for `session`'s next process: Claude Code's
    /// `permissions.deny` entries and Codex's `-c` values.
    fn denials(&self, session: &Session) -> (Vec<String>, Vec<String>) {
        let policy = self.0.tool_rules.policy();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let context = navak_outbox::Context {
            agent: session.agent.as_str(),
            project: Some(&session.cwd),
            session: Some(&session.id.0),
            now,
        };
        (
            navak_outbox::claude_deny_rules(&policy, &context),
            navak_outbox::codex_deny_config(&policy, &context),
        )
    }

    /// Claude Code's settings file for a process that starts with `deny`: the shared one
    /// without denials, otherwise one named by its content.
    async fn claude_settings_for(&self, deny: Vec<String>) -> Result<String, String> {
        let shared = self.0.claude_settings.clone().map_err(|err| {
            format!("Navak could not prepare its check of Claude Code's commands: {err}")
        })?;
        if deny.is_empty() {
            return Ok(shared);
        }
        let program = self.0.program.clone();
        let dir = self.0.dir.clone();
        tokio::task::spawn_blocking(move || write_claude_settings(&program, &dir, &deny))
            .await
            .map_err(|err| err.to_string())?
            // Without the file the process would start without the owner's denials.
            .map_err(|err| format!("Navak could not prepare the denials of its tool rules: {err}"))
    }

    /// The guard of Claude Code on a custom provider: the hook and the denials inline,
    /// the token in a ticket file, bound to the session (see the module's documentation).
    async fn guard_custom_claude(
        &self,
        session: &SessionId,
        deny: Vec<String>,
    ) -> Result<CommandGuard, String> {
        let (token, lease) = self.issue(session, AgentKind::Claude, true);
        let dir = self.0.tickets.clone();
        let ticket = tokio::task::spawn_blocking(move || write_ticket(&dir, &token))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| {
                format!("Navak could not prepare its check of the session's commands: {err}")
            })?;
        let path = ticket.0.display().to_string();
        let mut settings = claude_settings_json(&self.0.program, &deny);
        let mut env = serde_json::Map::new();
        env.insert(navak_ipc::PIPE_ENV.to_owned(), json!(self.0.pipe));
        env.insert(navak_ipc::HOOK_TICKET_ENV.to_owned(), json!(path));
        env.insert(navak_ipc::HOOK_SESSION_ENV.to_owned(), json!(session.0));
        settings["env"] = serde_json::Value::Object(env);
        Ok(CommandGuard {
            env: SecretEnv(vec![
                (
                    OsString::from(navak_ipc::PIPE_ENV),
                    OsString::from(&self.0.pipe),
                ),
                (
                    OsString::from(navak_ipc::HOOK_TICKET_ENV),
                    OsString::from(&path),
                ),
                (
                    OsString::from(navak_ipc::HOOK_SESSION_ENV),
                    OsString::from(&session.0),
                ),
            ]),
            claude_settings: Some(settings.to_string()),
            codex_config: Vec::new(),
            unguarded: false,
            hold: Some(ProcessHold::new((ticket, lease))),
        })
    }

    async fn guard_codex(&self, session: &Session) -> Result<CommandGuard, String> {
        let preset =
            Preset::parse(session.permission_mode.as_deref()).map_err(|e| e.to_string())?;
        let (_, denials) = self.denials(session);
        match self
            .codex_trust(
                Path::new(&session.cwd),
                session.provider.as_ref().is_some_and(|p| p.is_custom()),
            )
            .await
        {
            Ok(trust) => {
                let (token, lease) = self.issue(&session.id, AgentKind::Codex, false);
                *self
                    .0
                    .codex_failed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                let state: Vec<String> = trust
                    .iter()
                    .map(|(key, hash)| format!("'{key}'={{trusted_hash={}}}", toml_string(hash)))
                    .collect();
                Ok(CommandGuard {
                    env: self.env(token),
                    claude_settings: None,
                    codex_config: [
                        "features.hooks=true".to_owned(),
                        self.codex_hook(),
                        format!("hooks.state={{{}}}", state.join(",")),
                    ]
                    .into_iter()
                    .chain(denials)
                    .collect(),
                    unguarded: false,
                    hold: Some(ProcessHold::new(lease)),
                })
            }
            Err(why) => {
                tracing::warn!(session = %session.id, reason = %why, "outbox: Codex's hook could not be set up");
                *self
                    .0
                    .codex_failed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(why.clone());
                let unguarded = self.without_hook(preset, &why)?;
                Ok(CommandGuard {
                    env: SecretEnv::default(),
                    claude_settings: None,
                    codex_config: denials,
                    unguarded,
                    hold: None,
                })
            }
        }
    }

    /// Whether a Codex process may run `preset` without the hook: `Ok(true)` when it
    /// runs unchecked by the owner's leave, `Ok(false)` for `read-only`.
    fn without_hook(&self, preset: Preset, why: &str) -> Result<bool, String> {
        match preset {
            Preset::ReadOnly => Ok(false),
            _ if self.0.allow_unguarded => Ok(true),
            _ => Err(unguarded_refused(preset.as_str(), why)),
        }
    }
}

impl LaunchGuard for HookGuard {
    fn guard(&self, session: &Session) -> BoxFuture<'static, Result<CommandGuard, String>> {
        let this = self.clone();
        let session = session.clone();
        Box::pin(async move {
            match session.agent {
                AgentKind::Claude => {
                    let (deny, _) = this.denials(&session);
                    if on_custom_provider(&session) {
                        return this.guard_custom_claude(&session.id, deny).await;
                    }
                    let settings = this.claude_settings_for(deny).await?;
                    let (token, lease) = this.issue(&session.id, AgentKind::Claude, false);
                    Ok(CommandGuard {
                        env: this.env(token),
                        claude_settings: Some(settings),
                        codex_config: Vec::new(),
                        unguarded: false,
                        hold: Some(ProcessHold::new(lease)),
                    })
                }
                AgentKind::Codex => this.guard_codex(&session).await,
                // ACP has no hook to carry the guard: the session runs unguarded, and the
                // agent's own permission requests are what reaches the owner.
                AgentKind::Other(_) => Ok(CommandGuard {
                    env: Default::default(),
                    claude_settings: None,
                    codex_config: Vec::new(),
                    unguarded: true,
                    hold: None,
                }),
            }
        })
    }

    fn check_mode(
        &self,
        agent: AgentKind,
        mode: Option<String>,
    ) -> BoxFuture<'static, Result<(), String>> {
        let failed = self
            .0
            .codex_failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let this = self.clone();
        Box::pin(async move {
            if agent != AgentKind::Codex {
                return Ok(());
            }
            let preset = Preset::parse(mode.as_deref()).map_err(|e| e.to_string())?;
            // Only a probe that failed refuses here; the next start probes again and
            // refuses then if it still fails.
            match failed {
                Some(why) => this.without_hook(preset, &why).map(|_| ()),
                None => Ok(()),
            }
        })
    }
}

/// Whether `session` runs on a provider other than the built-in one of its agent.
fn on_custom_provider(session: &Session) -> bool {
    session
        .provider
        .as_ref()
        .is_some_and(|provider| provider.builtin_agent() != Some(session.agent))
}

/// Whom a hook token was given to.
#[derive(Debug, Clone)]
struct Issued {
    session: SessionId,
    agent: AgentKind,
    /// Answered only to a hook that names `session`.
    bound: bool,
}

/// A token in use by one process; the token stops being answered when this is dropped,
/// that is when the process is gone or never started.
struct TokenLease {
    inner: Arc<Inner>,
    token: String,
}

impl Drop for TokenLease {
    fn drop(&mut self) {
        self.inner
            .tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.token);
    }
}

/// A hook ticket file; deleted when dropped, that is when its process is gone.
#[derive(Debug)]
struct Ticket(PathBuf);

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(&self.0)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, "outbox: a hook ticket could not be deleted");
        }
    }
}

/// Writes `token` into a new ticket file in `dir`, created readable only by the current
/// user: its access list is given when the file is made. Nothing is left behind on
/// failure.
fn write_ticket(dir: &Path, token: &str) -> std::io::Result<Ticket> {
    use std::io::Write as _;
    std::fs::create_dir_all(dir)?;
    let name = format!(
        "{TICKET_PREFIX}{}{}.txt",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let path = dir.join(name);
    let mut file = navak_win::file_access::create_private(&path)
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    // From here the file is removed on every early return.
    let ticket = Ticket(path);
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    Ok(ticket)
}

/// Deletes the hook tickets an earlier engine left in `dir`; how many.
pub(crate) fn clear_tickets(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(TICKET_PREFIX)
        })
        .filter(|entry| std::fs::remove_file(entry.path()).is_ok())
        .count()
}

/// The executable the hook runs: this engine's own, or, when the engine runs inside
/// another program (a test), `navak-engine.exe` beside it or one folder up.
pub(crate) fn hook_program() -> PathBuf {
    let current = std::env::current_exe().unwrap_or_default();
    let is_engine = |path: &Path| {
        path.file_stem()
            .is_some_and(|stem| stem.eq_ignore_ascii_case("navak-engine"))
    };
    if is_engine(&current) {
        return current;
    }
    let beside = current.with_file_name("navak-engine.exe");
    if beside.is_file() {
        return beside;
    }
    current
        .parent()
        .and_then(Path::parent)
        .map(|up| up.join("navak-engine.exe"))
        .filter(|up| up.is_file())
        // A program that is not the engine: the hook fails, and a failing hook
        // refuses every command (`onFailure: "block"`).
        .unwrap_or(current)
}

/// Codex runs this hook in PowerShell on Windows. Set the executable extension in
/// the hook process so that native invocation inherits stdin and returns the engine's
/// actual exit code even in a minimal launch environment.
fn codex_command_line(program: &Path) -> String {
    let path = program.to_string_lossy().replace('\'', "''");
    let args = HOOK_ARGS.join(" ");
    format!(
        "$ErrorActionPreference='Stop'; $env:PATHEXT='.EXE'; & '{path}' {args}; exit $LASTEXITCODE"
    )
}

/// FNV-1a of `text`: stable across runs, unlike the standard hasher.
fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// A TOML basic string.
fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What Claude Code reads from `--settings`: the hook before every command, and the
/// owner's denials it can enforce itself.
pub(crate) fn claude_settings_json(program: &Path, deny: &[String]) -> serde_json::Value {
    let mut settings = json!({
        // A project's settings may not switch Navak's hook off.
        "disableAllHooks": false,
        "hooks": {
            "PreToolUse": [{
                "matcher": CLAUDE_MATCHER,
                "hooks": [{
                    "type": "command",
                    // Run as given, without a shell: the path needs no quoting.
                    "command": program.display().to_string(),
                    "args": HOOK_ARGS,
                    "timeout": HOOK_TIMEOUT_SECS,
                    "onFailure": "block",
                }],
            }],
        },
    });
    if !deny.is_empty() {
        settings["permissions"] = json!({ "deny": deny });
    }
    settings
}

/// Writes Claude Code's settings file into `dir`; its path. Without denials the file is
/// the shared `claude-outbox-hook.json`; with them, a file named by its content, so two
/// processes with different denials never share one.
fn write_claude_settings(program: &Path, dir: &Path, deny: &[String]) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let text = serde_json::to_string_pretty(&claude_settings_json(program, deny))
        .map_err(|err| err.to_string())?;
    let path = if deny.is_empty() {
        dir.join("claude-outbox-hook.json")
    } else {
        dir.join(format!("claude-outbox-hook-{:016x}.json", fnv(&text)))
    };
    std::fs::write(&path, text).map_err(|err| err.to_string())?;
    Ok(path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_settings_should_hold_a_blocking_hook_for_every_command_tool() {
        let settings =
            claude_settings_json(Path::new(r"C:\Program Files\Navak\navak-engine.exe"), &[]);

        let hook = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(
            hook["matcher"],
            "Bash|PowerShell|Monitor|Edit|MultiEdit|Write|NotebookEdit"
        );
        assert_eq!(hook["hooks"][0]["onFailure"], "block");
        assert_eq!(
            hook["hooks"][0]["command"],
            r"C:\Program Files\Navak\navak-engine.exe"
        );
        assert_eq!(hook["hooks"][0]["args"], json!(["--hook", "pre-tool-use"]));
        assert_eq!(settings["disableAllHooks"], false);
        assert_eq!(settings.get("permissions"), None);
    }

    #[test]
    fn denials_should_go_into_a_settings_file_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let program = Path::new(r"C:\Navak\navak-engine.exe");
        let deny = vec!["Bash(git push)".to_owned(), "WebFetch".to_owned()];

        let shared = write_claude_settings(program, dir.path(), &[]).unwrap();
        let own = write_claude_settings(program, dir.path(), &deny).unwrap();
        let again = write_claude_settings(program, dir.path(), &deny).unwrap();

        assert_ne!(shared, own);
        assert_eq!(own, again);
        let read: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
        assert_eq!(
            read["permissions"]["deny"],
            json!(["Bash(git push)", "WebFetch"])
        );
        assert_eq!(
            read["hooks"]["PreToolUse"][0]["hooks"][0]["onFailure"],
            "block"
        );
    }

    #[test]
    fn a_ticket_should_hold_the_token_and_go_with_its_process() {
        let dir = tempfile::tempdir().unwrap();
        let token = "0123456789abcdef0123456789abcdef";

        let ticket = write_ticket(dir.path(), token).unwrap();
        let path = ticket.0.clone();
        let read = navak_ipc::hook_client::session_token(None, Some(path.clone().into()));
        // `icacls` prints one `<who>:(<rights>)` line per entry, `(I)` for an inherited one.
        let listed = navak_win::spawn::command("icacls")
            .arg(&path)
            .output()
            .unwrap();
        let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
        let entries: Vec<&str> = listed.lines().filter(|line| line.contains(":(")).collect();
        let hold = ProcessHold::new(ticket);
        let held = path.is_file();
        drop(hold);

        assert_eq!(read.as_deref(), Some(token));
        assert!(
            entries.len() == 1 && !entries[0].contains("(I)"),
            "only the current user may open a ticket: {listed}"
        );
        assert!(held && !path.exists());
    }

    /// A guard whose agents cannot be found (none is started here).
    fn test_guard(dir: &Path) -> HookGuard {
        let cli = Arc::new(crate::agent_cli::AgentCli::locate(Some(
            &dir.join("missing-claude.exe"),
        )));
        let codex = Arc::new(crate::agent_cli::AgentCli::locate_codex(Some(
            &dir.join("missing-codex.exe"),
        )));
        let spawner = LocatingSpawner::new(cli, codex, navak_sessions::CodexDefaults::default());
        HookGuard::new(
            dir.join("navak-engine.exe"),
            r"\\.\pipe\navak-test-unused".to_owned(),
            &dir.join("hooks"),
            &dir.join("runtime"),
            spawner,
            false,
            ToolRules::load(&dir.join("settings"), Arc::new(|_| {})),
        )
    }

    fn test_session(id: &str, provider: Option<&str>) -> Session {
        use navak_core::model::{ProjectId, SessionClass, SessionOrigin, SessionState};
        Session {
            provider: provider.map(|p| navak_core::provider::ProviderId::parse(p).unwrap()),
            id: SessionId(id.to_owned()),
            agent: AgentKind::Claude,
            agent_session_id: None,
            project_id: ProjectId(1),
            cwd: r"C:\src\shop".to_owned(),
            title: String::new(),
            state: SessionState::Asleep,
            class: SessionClass::Interactive,
            origin: SessionOrigin::Navak,
            model: None,
            effort: None,
            permission_mode: None,
            transcript_path: None,
            last_error: None,
            failure: None,
            created_at: 0,
            last_activity_at: 0,
            queued: 0,
            mcp_profile: None,
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        }
    }

    /// The token a guard gave its process: from the environment, or from the ticket.
    fn token_of(guard: &CommandGuard) -> String {
        let value = |name: &str| {
            guard
                .env
                .0
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        navak_ipc::hook_client::session_token(
            value(navak_ipc::HOOK_TOKEN_ENV).map(|v| v.to_string_lossy().into_owned()),
            value(navak_ipc::HOOK_TICKET_ENV),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn every_process_should_get_its_own_token_and_lose_it_when_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let guard = test_guard(dir.path());
        let session = test_session("s-1", None);

        let first = guard.guard(&session).await.unwrap();
        let second = guard.guard(&session).await.unwrap();
        let (one, two) = (token_of(&first), token_of(&second));
        let both_known = (
            guard.session_of(&one, None).is_some(),
            guard.session_of(&two, None).is_some(),
        );
        drop(first);

        assert_ne!(one, two);
        assert_eq!(both_known, (true, true));
        assert_eq!(
            guard.session_of(&one, None),
            None,
            "the first process is gone"
        );
        assert_eq!(
            guard.session_of(&two, None),
            Some((session.id.clone(), AgentKind::Claude))
        );
    }

    #[tokio::test]
    async fn a_ticket_token_should_be_answered_only_for_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let guard = test_guard(dir.path());
        let mine = test_session("s-mine", Some("p-fake"));
        let other = test_session("s-other", Some("p-fake"));

        let launched = guard.guard(&mine).await.unwrap();
        let theirs = guard.guard(&other).await.unwrap();
        let (token, their_token) = (token_of(&launched), token_of(&theirs));
        let settings: serde_json::Value =
            serde_json::from_str(launched.claude_settings.as_deref().unwrap()).unwrap();

        // The session's id is pinned for the hook next to the ticket.
        assert_eq!(
            settings["env"][navak_ipc::HOOK_SESSION_ENV],
            json!(mine.id.0)
        );
        assert_eq!(
            guard.session_of(&token, Some(&mine.id)),
            Some((mine.id.clone(), AgentKind::Claude))
        );
        // The ticket of this process given the other session's token: refused.
        assert_eq!(guard.session_of(&their_token, Some(&mine.id)), None);
        // A hook that names no session cannot use a bound token.
        assert_eq!(guard.session_of(&token, None), None);
    }

    #[test]
    fn tickets_of_an_earlier_engine_should_be_cleared_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let old = write_ticket(dir.path(), "abc").unwrap();
        let kept = dir.path().join("mcp-client-1.json");
        std::fs::write(&kept, "{}").unwrap();
        let path = old.0.clone();
        // An engine that died left the file behind.
        std::mem::forget(old);

        let cleared = clear_tickets(dir.path());

        assert_eq!(cleared, 1);
        assert!(!path.exists() && kept.exists());
    }

    #[test]
    fn codex_hook_quotes_its_executable_and_propagates_its_exit_status() {
        for (path, quoted) in [
            (r"C:\Navak\navak-engine.exe", r"'C:\Navak\navak-engine.exe'"),
            (
                r"C:\Program Files\O'Neil\navak-engine.exe",
                r"'C:\Program Files\O''Neil\navak-engine.exe'",
            ),
        ] {
            assert_eq!(
                codex_command_line(Path::new(path)),
                format!(
                    "$ErrorActionPreference='Stop'; $env:PATHEXT='.EXE'; & {quoted} --hook pre-tool-use; exit $LASTEXITCODE"
                )
            );
        }
    }

    #[test]
    fn a_toml_string_should_escape_quotes_and_backslashes() {
        assert_eq!(
            toml_string(r#""C:\a b\e.exe" --x"#),
            r#""\"C:\\a b\\e.exe\" --x""#
        );
    }
}
