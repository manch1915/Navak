//! `models.list`: the models of an agent and their effort levels.
//!
//! The CLI is the source: Claude Code answers its `initialize` control
//! request with the models the user's account can use, so a short-lived
//! process is asked once and its answer kept for a day. It sends no message,
//! so it costs no tokens, and starts with no MCP servers and no settings
//! files, so no user hook or plugin runs for it. When it cannot be asked,
//! the list built into Navak answers, marked as such, well inside a client's
//! call; a failed attempt is not repeated for a while.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_agents::claude::SpawnOptions;
use navak_agents::claude::models;
use navak_core::model::{AgentKind, Timestamp};
use navak_ipc::{ModelList, ModelsSource, RpcError};
use tokio::sync::Mutex;

use crate::agent_cli::{AgentCli, LocatingSpawner};

/// How long an answer of the CLI is used before it is asked again.
const FRESH_FOR: Duration = Duration::from_secs(24 * 3600);

/// How long the CLI gets to start and answer.
const ASK_TIMEOUT: Duration = Duration::from_secs(10);

/// The whole attempt, closing the process included: a client's call lasts
/// 30 s, and the fallback has to reach it inside that.
const ASK_DEADLINE: Duration = Duration::from_secs(15);

/// How long the built-in list answers after a failed attempt before the CLI
/// is asked again.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// Where the built-in list comes from.
const BUILT_IN_NOTE: &str = "the aliases Claude Code 2.1.302 listed on 03.12.2026";

/// The model lists, asked of the CLI at most once a day.
#[derive(Debug)]
pub(crate) struct Models {
    cli: Arc<AgentCli>,
    /// Starts the short-lived Codex process that is asked.
    spawner: LocatingSpawner,
    /// Working directory of the asking process: the engine's data folder.
    dir: PathBuf,
    cached: Mutex<Option<Cached>>,
    codex: Mutex<Option<Cached>>,
}

/// The last answer and how long it stands.
#[derive(Debug)]
struct Cached {
    until: Instant,
    list: ModelList,
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl Models {
    pub(crate) fn new(cli: Arc<AgentCli>, spawner: LocatingSpawner, dir: PathBuf) -> Self {
        Self {
            cli,
            spawner,
            dir,
            cached: Mutex::new(None),
            codex: Mutex::new(None),
        }
    }

    /// Codex's models, asked of a short-lived `codex app-server`
    /// (`model/list`, no tokens spent) and kept like Claude Code's. Codex has
    /// no list built into Navak: when it cannot be asked the list is empty,
    /// with a note why.
    async fn list_codex(&self) -> ModelList {
        let mut cached = self.codex.lock().await;
        if let Some(cached) = cached.as_ref()
            && Instant::now() < cached.until
        {
            return cached.list.clone();
        }
        let asked = match self.spawner.codex() {
            Ok(codex) => tokio::time::timeout(ASK_DEADLINE, codex.models(self.dir.clone()))
                .await
                .unwrap_or(Err(navak_agents::Error::ControlTimeout))
                .map_err(|err| match err {
                    navak_agents::Error::ControlTimeout => Problem::Silent,
                    navak_agents::Error::Spawn { .. } => Problem::NotStarted,
                    _ => Problem::BadAnswer,
                }),
            Err(_) => Err(Problem::NotFound),
        };
        let (list, fresh_for) = match asked {
            Ok(models) if !models.is_empty() => (
                ModelList {
                    provider: None,
                    agent: AgentKind::Codex,
                    source: ModelsSource::Cli,
                    fetched_at: Some(now_ms()),
                    note: None,
                    models,
                },
                FRESH_FOR,
            ),
            other => {
                let problem = other.err().unwrap_or(Problem::BadAnswer);
                if matches!(problem, Problem::NotFound) {
                    // Codex not installed is the usual state, not a problem to log.
                    tracing::debug!("Codex is not installed; its models are not listed");
                } else {
                    tracing::warn!(
                        problem = problem.kind(),
                        "could not ask Codex for its models"
                    );
                }
                (
                    ModelList {
                        provider: None,
                        agent: AgentKind::Codex,
                        source: ModelsSource::BuiltIn,
                        fetched_at: None,
                        note: Some(format!(
                            "Codex could not be asked ({}); its default model is used",
                            problem.kind()
                        )),
                        models: Vec::new(),
                    },
                    RETRY_AFTER,
                )
            }
        };
        *cached = Some(Cached {
            until: Instant::now() + fresh_for,
            list: list.clone(),
        });
        list
    }

    /// Answers `models.list`.
    pub(crate) async fn list(&self, agent: AgentKind) -> Result<ModelList, RpcError> {
        if agent == AgentKind::Codex {
            return Ok(self.list_codex().await);
        }
        // Held while asking: a second caller waits for the same answer,
        // or the same fallback, instead of starting a second process.
        let mut cached = self.cached.lock().await;
        if let Some(cached) = cached.as_ref()
            && Instant::now() < cached.until
        {
            return Ok(cached.list.clone());
        }
        // On time out the attempt is dropped, and its process with it.
        let asked = tokio::time::timeout(ASK_DEADLINE, self.ask())
            .await
            .unwrap_or(Err(Problem::Silent));
        let (list, fresh_for) = match asked {
            Ok(list) => (list, FRESH_FOR),
            Err(problem) => {
                // The kind only: the CLI's own words may name local files.
                tracing::warn!(
                    problem = problem.kind(),
                    "could not ask the agent CLI for its models"
                );
                let list = ModelList {
                    provider: None,
                    agent,
                    source: ModelsSource::BuiltIn,
                    fetched_at: None,
                    note: Some(format!(
                        "{BUILT_IN_NOTE}; the CLI could not be asked ({})",
                        problem.kind()
                    )),
                    models: models::built_in(),
                };
                (list, RETRY_AFTER)
            }
        };
        *cached = Some(Cached {
            until: Instant::now() + fresh_for,
            list: list.clone(),
        });
        Ok(list)
    }

    async fn ask(&self) -> Result<ModelList, Problem> {
        let executable = self.cli.executable().map_err(|_| Problem::NotFound)?;
        let options = probe_options(executable, &self.dir);
        let models = models::ask_cli(&options, ASK_TIMEOUT)
            .await
            .map_err(|err| match err {
                navak_agents::Error::ControlTimeout => Problem::Silent,
                navak_agents::Error::Spawn { .. } => Problem::NotStarted,
                _ => Problem::BadAnswer,
            })?;
        if models.is_empty() {
            return Err(Problem::BadAnswer);
        }
        Ok(ModelList {
            provider: None,
            agent: AgentKind::Claude,
            source: ModelsSource::Cli,
            fetched_at: Some(now_ms()),
            note: None,
            models,
        })
    }
}

/// Why the CLI could not be asked, without its own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Problem {
    NotFound,
    NotStarted,
    Silent,
    BadAnswer,
}

impl Problem {
    fn kind(self) -> &'static str {
        match self {
            Self::NotFound => "the CLI was not found",
            Self::NotStarted => "the CLI did not start",
            Self::Silent => "the CLI did not answer in time",
            Self::BadAnswer => "the CLI gave no usable list",
        }
    }
}

/// How the asking process starts: less than any session gets. No MCP
/// servers, and no settings files, so no hook, plugin or status line of the
/// user's runs; the list itself comes from the account, not from settings.
fn probe_options(executable: PathBuf, dir: &std::path::Path) -> SpawnOptions {
    let mut options = SpawnOptions::new(executable, dir);
    options.strict_mcp_config = true;
    options.mcp_config = vec![r#"{"mcpServers":{}}"#.to_owned()];
    options.setting_sources = Some(String::new());
    options
}
