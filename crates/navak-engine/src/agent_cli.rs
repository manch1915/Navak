//! Finding the agent CLI, and starting it once found.
//!
//! A missing CLI must not keep the engine from starting: clients still list
//! history and manage queues. [`LocatingSpawner`] therefore wraps the real
//! spawner and looks for the executable again whenever a session needs one
//! while it is missing, so installing the CLI later fixes sessions without a
//! restart. Until then a wake fails with the locator's error, which the
//! session manager stores as the session's last error.

pub(crate) mod login;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use navak_agents::claude::locate;
use navak_agents::codex::history::{Page, PageQuery};
use navak_ipc::{AgentCliStatus, CliProblem};
use navak_sessions::{
    AgentError, AgentOptions, AgentSpawner, BoxFuture, ClaudeSpawner, CodexDefaults, CodexSpawner,
    SpawnOptions, Spawned,
};

/// Environment variable naming the `codex.exe` the engine uses instead of
/// looking for one. Tests point it at a fake or at nothing, so they never
/// start the owner's real Codex.
pub const CODEX_PATH_ENV: &str = "NAVAK_CODEX";

/// How an agent CLI is looked for.
type Locator = fn(Option<&Path>) -> Result<PathBuf, AgentError>;

fn no_cli(_: Option<&Path>) -> Result<PathBuf, AgentError> {
    Err(AgentError::Unsupported(
        "an ACP agent starts by its own command, not a CLI Navak looks for",
    ))
}

/// The CLI of an ACP agent where a built-in agent's is asked for: never found.
pub(crate) static NO_CLI: std::sync::LazyLock<AgentCli> =
    std::sync::LazyLock::new(|| AgentCli::locate_with(None, no_cli, "acp"));

/// What the engine knows about an agent CLI.
#[derive(Debug)]
pub(crate) struct AgentCli {
    explicit: Option<PathBuf>,
    found: Mutex<Result<PathBuf, Missing>>,
    locator: Locator,
    name: &'static str,
}

/// Why the CLI is missing: the locator's words for `engine.status` and the
/// code for `agents.list`.
#[derive(Debug, Clone)]
struct Missing {
    text: String,
    code: CliProblem,
}

impl Missing {
    fn of(err: &AgentError) -> Self {
        Self {
            text: err.to_string(),
            code: match err {
                AgentError::ExplicitPathMissing(_) => CliProblem::ConfiguredPathMissing,
                AgentError::NotFound { .. } => CliProblem::NotFound,
                _ => CliProblem::Other,
            },
        }
    }
}

impl AgentCli {
    /// Looks for Claude Code now: at `explicit` when configured, otherwise
    /// in the places the CLI's installers use.
    pub(crate) fn locate(explicit: Option<&Path>) -> Self {
        Self::locate_with(explicit, locate, "claude")
    }

    /// Looks for the native `codex.exe` now, in the places npm puts it.
    /// Only a path is kept: nothing runs until a Codex session needs it.
    pub(crate) fn locate_codex(explicit: Option<&Path>) -> Self {
        Self::locate_with(explicit, navak_agents::codex::locate, "codex")
    }

    fn locate_with(explicit: Option<&Path>, locator: Locator, name: &'static str) -> Self {
        let found = locator(explicit).map_err(|err| Missing::of(&err));
        match &found {
            Ok(path) => tracing::info!(cli = name, file = ?path.file_name(), "agent CLI found"),
            // Codex is a provider the user may simply not have: its absence is the usual
            // state, shown as "not connected" by `providers.list`, not a problem.
            Err(_) if name == "codex" || name == "acp" => tracing::debug!(
                cli = name,
                "agent CLI not found; it shows as not connected until it is installed"
            ),
            Err(_) => {
                // The problem names the folders looked in; it is shown to the
                // user through `engine.status`, not kept in the journal.
                tracing::warn!(
                    cli = name,
                    "agent CLI not found; its sessions cannot start until it is installed"
                )
            }
        }
        Self {
            explicit: explicit.map(Path::to_path_buf),
            found: Mutex::new(found),
            locator,
            name,
        }
    }

    /// The executable, looking again when it was missing.
    pub(crate) fn executable(&self) -> Result<PathBuf, AgentError> {
        if let Ok(path) = &*self.lock() {
            return Ok(path.clone());
        }
        let result = (self.locator)(self.explicit.as_deref());
        *self.lock() = match &result {
            Ok(path) => {
                tracing::info!(cli = self.name, file = ?path.file_name(), "agent CLI found");
                Ok(path.clone())
            }
            Err(err) => Err(Missing::of(err)),
        };
        result
    }

    /// For `agents.list`: whether the CLI is there, looking again when it
    /// was missing, and the code of why not.
    pub(crate) fn availability(&self) -> (bool, Option<CliProblem>) {
        if self.executable().is_ok() {
            return (true, None);
        }
        match &*self.lock() {
            Ok(_) => (true, None),
            Err(missing) => (false, Some(missing.code)),
        }
    }

    /// The path, or why there is none, for `engine.status`.
    pub(crate) fn status(&self) -> AgentCliStatus {
        match &*self.lock() {
            Ok(path) => AgentCliStatus {
                path: Some(path.display().to_string()),
                problem: None,
            },
            Err(missing) => AgentCliStatus {
                path: None,
                problem: Some(missing.text.clone()),
            },
        }
    }

    /// Path to give the manager's configuration; replaced at every spawn.
    pub(crate) fn placeholder(&self) -> PathBuf {
        match &*self.lock() {
            Ok(path) => path.clone(),
            Err(_) => PathBuf::from(self.name),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Result<PathBuf, Missing>> {
        // A plain value swap cannot leave the slot half-written.
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Starts the real CLIs at the paths their [`AgentCli`] currently knows.
#[derive(Debug, Clone)]
pub(crate) struct LocatingSpawner {
    cli: Arc<AgentCli>,
    codex: Arc<AgentCli>,
    codex_defaults: CodexDefaults,
    acp: Arc<crate::acp_agents::AcpAgents>,
}

impl LocatingSpawner {
    pub(crate) fn new(
        cli: Arc<AgentCli>,
        codex: Arc<AgentCli>,
        codex_defaults: CodexDefaults,
    ) -> Self {
        Self {
            cli,
            codex,
            codex_defaults,
            acp: Arc::default(),
        }
    }

    /// Starts the agents the user added from `acp`.
    pub(crate) fn with_acp(mut self, acp: Arc<crate::acp_agents::AcpAgents>) -> Self {
        self.acp = acp;
        self
    }

    /// A Codex spawner at the path known now.
    pub(crate) fn codex(&self) -> Result<CodexSpawner, AgentError> {
        self.codex
            .executable()
            .map(|path| CodexSpawner::new(path, self.codex_defaults.clone()))
    }
}

impl AgentSpawner for LocatingSpawner {
    fn spawn(&self, mut options: SpawnOptions) -> BoxFuture<'static, Result<Spawned, AgentError>> {
        let found = match &mut options.agent {
            AgentOptions::Claude(claude) => self.cli.executable().map(|path| {
                claude.executable = path;
                Box::new(ClaudeSpawner) as Box<dyn AgentSpawner>
            }),
            AgentOptions::Codex(_) => self
                .codex()
                .map(|codex| Box::new(codex) as Box<dyn AgentSpawner>),
            AgentOptions::Acp(acp) => match self.acp.launch(&acp.agent) {
                Some((executable, args)) => {
                    acp.executable = executable;
                    acp.args = args;
                    Ok(Box::new(navak_sessions::AcpSpawner) as Box<dyn AgentSpawner>)
                }
                None => Err(AgentError::Control(format!(
                    "agent {} is not added, or its program is not on this machine",
                    acp.agent
                ))),
            },
        };
        match found {
            Ok(spawner) => spawner.spawn(options),
            Err(err) => Box::pin(async move { Err(err) }),
        }
    }

    fn codex_history(
        &self,
        cwd: PathBuf,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        match self.codex() {
            Ok(codex) => codex.history_page(cwd, None, query),
            Err(err) => Box::pin(async move { Err(err) }),
        }
    }

    fn codex_history_in(
        &self,
        cwd: PathBuf,
        home: Option<PathBuf>,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        match self.codex() {
            Ok(codex) => codex.history_page(cwd, home, query),
            Err(err) => Box::pin(async move { Err(err) }),
        }
    }

    fn codex_provider_history(
        &self,
        cwd: PathBuf,
        home: PathBuf,
        query: PageQuery,
    ) -> BoxFuture<'static, Result<Page, AgentError>> {
        match self.codex() {
            Ok(codex) => codex.provider_history_page(cwd, home, query),
            Err(err) => Box::pin(async move { Err(err) }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_should_name_the_problem_when_the_configured_path_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cli = AgentCli::locate(Some(&dir.path().join("nope.exe")));

        let status = cli.status();

        assert!(
            status.path.is_none() && status.problem.is_some_and(|p| p.contains("nope.exe")),
            "{:?}",
            cli.status()
        );
    }

    #[test]
    fn executable_should_find_a_cli_installed_after_start() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude.exe");
        let cli = AgentCli::locate(Some(&exe));
        std::fs::write(&exe, b"").unwrap();

        let found = cli.executable().unwrap();

        assert_eq!((found, cli.status().problem), (exe, None));
    }

    #[test]
    fn availability_should_give_the_code_and_find_a_cli_installed_later() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("codex.exe");
        let cli = AgentCli::locate_codex(Some(&exe));

        let before = cli.availability();
        std::fs::write(&exe, b"").unwrap();
        let after = cli.availability();

        assert_eq!(
            (before, after),
            (
                (false, Some(CliProblem::ConfiguredPathMissing)),
                (true, None)
            )
        );
    }

    #[test]
    fn status_should_report_the_path_when_found() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude.exe");
        std::fs::write(&exe, b"").unwrap();

        let status = AgentCli::locate(Some(&exe)).status();

        assert_eq!(status.path, Some(exe.display().to_string()));
    }

    #[test]
    fn the_journal_should_not_hold_the_folders_of_the_cli() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("profile-sentinel");
        std::fs::create_dir_all(&folder).unwrap();
        let exe = folder.join("codex.exe");
        let log = dir.path().join("captured.log");
        let log_path = log.clone();
        // A second dispatcher is kept alive beside the recording one: with a
        // single one registered, a callsite first reached by another test's
        // thread is cached as never enabled and its lines are lost here.
        let _beside = tracing::Dispatch::new(tracing_subscriber::fmt().finish());
        let capture = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || {
                    std::fs::File::options()
                        .append(true)
                        .create(true)
                        .open(&log_path)
                        .unwrap()
                })
                .finish(),
        );

        let missing = AgentCli::locate(Some(&exe));
        std::fs::write(&exe, b"").unwrap();
        missing.executable().unwrap();
        AgentCli::locate(Some(&exe));
        drop(capture);

        let journal = std::fs::read_to_string(&log).unwrap();
        assert_eq!(journal.matches("agent CLI").count(), 3, "{journal}");
        assert!(!journal.contains("profile-sentinel"), "{journal}");
    }
}
