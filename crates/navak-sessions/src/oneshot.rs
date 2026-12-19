//! One-shot runs: a single read-only turn of an agent, its final text, and the
//! process gone.
//!
//! Used by the engine's review of a diff by two agents. A one-shot run is not a
//! session: nothing of it reaches the store, the session list or the agent's own
//! history, and the process lives only as long as the returned future. What the
//! agent may do is fixed here, never by a caller:
//!
//! - Claude Code runs in `plan` mode, with no settings files (so no allow rules,
//!   hooks or plugins of the user's), no MCP servers, web tools switched off and
//!   nothing kept on disk (`--no-session-persistence`); any permission it asks
//!   for is refused on the spot.
//! - Codex runs as a short-lived reader: read-only sandbox, approval policy
//!   `never`, none of the user's MCP servers, plugins or apps, and an ephemeral
//!   thread; the turn's final message follows the given `outputSchema`.
//!
//! The turn ends the run: its final text is returned once the turn completes.
//! A run longer than its deadline, or an answer longer than its limit, fails;
//! dropping the future (a cancelled review) kills the whole process tree, since
//! each agent process lives in its own job object.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use navak_agents::claude::Output;
use navak_core::event::{AgentEvent, ContentBlock, TurnOutcome};
use navak_core::model::AgentKind;
use navak_core::request::{RequestAnswer, RequestDecision};
use serde_json::Value;

use crate::agent::{
    AgentError, AgentOptions, AgentProcess, AgentSpawner, AnsweredRequest, ClaudeOptions,
    CodexOptions, SpawnOptions,
};
use crate::codex::CodexOneShot;

/// How long a finished one-shot process gets to exit before it is killed.
const ONESHOT_GRACE: Duration = Duration::from_secs(3);

/// How long the answer to a refused request may take to be written.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// What the agent reads when it asks for a permission in a one-shot run.
const REFUSAL: &str = "This is a read-only review run: nothing may be changed, run or fetched. \
                       Answer from what you can read.";

/// Claude Code tools that reach outside the machine; refused by name, beside
/// `plan` mode, so no setting can let them run.
const CLAUDE_WEB_TOOLS: &str = "WebFetch,WebSearch";

/// Claude Code's executable placeholder: a locating spawner puts the path it
/// knows in its place.
const CLAUDE_PLACEHOLDER: &str = "claude";

/// A one-shot run.
#[derive(Debug, Clone, PartialEq)]
pub struct OneShot {
    /// Which agent.
    pub agent: AgentKind,
    /// The folder the agent reads.
    pub cwd: PathBuf,
    /// The whole prompt, sent as the turn's only message.
    pub prompt: String,
    /// The JSON schema of the answer, for an agent that can hold its final
    /// message to one (Codex `outputSchema`); others get the prompt only.
    pub output_schema: Option<Value>,
    /// Model; the agent's default without it.
    pub model: Option<String>,
    /// Longest answer kept, in bytes of UTF-8; a longer one fails the run.
    pub max_output_bytes: usize,
    /// How long the whole run may take, start included.
    pub timeout: Duration,
    /// The custom provider the run goes to, planned by the caller; `None` for the
    /// agent's own sign-in. A run on a custom provider runs in Claude Code's `default`
    /// permission mode (its key scrub forces it), with all tools disabled. The process
    /// starts in an empty directory with a temporary profile and reads only the prompt.
    pub provider: Option<crate::ProviderPlan>,
}

/// The answer of a one-shot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneShotReply {
    /// The turn's final text.
    pub text: String,
    /// How many requests for a permission were refused.
    pub refused_requests: u32,
}

/// Why a one-shot run gave no answer.
#[derive(Debug, thiserror::Error)]
pub enum OneShotError {
    /// The agent could not be started or failed.
    #[error("{0}")]
    Agent(#[from] AgentError),
    /// The run took longer than its deadline; the process was killed.
    #[error("the agent did not answer within {0:?}")]
    TimedOut(Duration),
    /// The answer grew past the limit; the process was killed.
    #[error("the agent's answer is longer than {0} bytes")]
    TooLarge(usize),
    /// The process ended before its turn did.
    #[error("the agent's process ended before its answer")]
    Ended,
    /// The turn ended without completing (interrupted or failed).
    #[error("the agent's turn ended without an answer ({0})")]
    Incomplete(&'static str),
}

/// Runs `run` with `spawner` and returns the agent's final text.
///
/// # Errors
/// [`OneShotError`]; whatever the error, the agent's process tree is gone when
/// this returns.
pub async fn run_oneshot(
    spawner: &dyn AgentSpawner,
    run: OneShot,
) -> Result<OneShotReply, OneShotError> {
    run.run_with_hold(spawner, None, std::convert::identity)
        .await
}

impl OneShot {
    /// Runs the read-only turn, keeping the confirmed provider configuration
    /// stable until the process receives its prompt. `prepare` runs after spawning,
    /// immediately before the prompt is written, so it can apply the latest masking.
    ///
    /// # Errors
    /// Returns the same errors as [`run_oneshot`].
    pub async fn run_with_hold(
        self,
        spawner: &dyn AgentSpawner,
        hold: Option<crate::ProcessHold>,
        prepare: impl FnOnce(String) -> String,
    ) -> Result<OneShotReply, OneShotError> {
        let timeout = self.timeout;
        match tokio::time::timeout(timeout, run_inner(spawner, self, hold, prepare)).await {
            Ok(result) => result,
            // The future and the process it owned were dropped: its job kills the tree.
            Err(_) => Err(OneShotError::TimedOut(timeout)),
        }
    }
}

/// The spawn options of a one-shot run; see the module's documentation.
pub fn oneshot_options(run: &OneShot) -> SpawnOptions {
    let (permission_mode, agent) = match run.agent {
        AgentKind::Claude => (
            "plan",
            AgentOptions::Claude(ClaudeOptions {
                executable: PathBuf::from(CLAUDE_PLACEHOLDER),
                mcp_config: vec![r#"{"mcpServers":{}}"#.to_owned()],
                strict_mcp_config: true,
                setting_sources: Some(String::new()),
                replay_user_messages: false,
                permission_prompts: true,
                add_dirs: Vec::new(),
                prompt_suggestions: false,
                settings: run
                    .provider
                    .as_ref()
                    .map(|_| r#"{"disableAllHooks":true}"#.to_owned()),
                env: crate::SecretEnv::default(),
                extra_args: {
                    let mut args = vec![
                        "--no-session-persistence".into(),
                        "--disallowedTools".into(),
                        CLAUDE_WEB_TOOLS.into(),
                    ];
                    // A configured endpoint may receive the supplied diff only.
                    if run.provider.is_some() {
                        args.extend([
                            "--tools".into(),
                            "".into(),
                            "--disable-slash-commands".into(),
                        ]);
                    }
                    args
                },
                provider: run.provider.clone(),
            }),
        ),
        AgentKind::Codex => (
            "read-only",
            AgentOptions::Codex(CodexOptions {
                provider: run.provider.clone(),
                home: None,
                inputs_dir: None,
                mcp: None,
                oneshot: Some(CodexOneShot {
                    output_schema: run.output_schema.clone(),
                }),
                guard_config: Vec::new(),
                env: crate::SecretEnv::default(),
            }),
        ),
        // Refused by `run_inner`: nothing keeps an ACP agent read-only.
        AgentKind::Other(id) => (
            "",
            AgentOptions::Acp(crate::acp::AcpOptions {
                agent: id.as_str().to_owned(),
                ..Default::default()
            }),
        ),
    };
    SpawnOptions {
        cwd: run.cwd.clone(),
        model: run.model.clone(),
        effort: None,
        permission_mode: Some(permission_mode.to_owned()),
        resume: None,
        agent,
        // A run of no session: its processes are an agent's, with no session of their own.
        session: None,
    }
}

async fn run_inner(
    spawner: &dyn AgentSpawner,
    run: OneShot,
    hold: Option<crate::ProcessHold>,
    prepare: impl FnOnce(String) -> String,
) -> Result<OneShotReply, OneShotError> {
    if run.agent == AgentKind::Codex && run.provider.is_some() {
        // Never run on the user's own Codex sign-in instead.
        return Err(OneShotError::Agent(AgentError::Unsupported(
            "a one-shot run of Codex on a custom provider",
        )));
    }
    if !run.agent.is_builtin() {
        return Err(OneShotError::Agent(AgentError::Unsupported(
            "a one-shot run of an ACP agent: nothing keeps it read-only",
        )));
    }
    let mut options = oneshot_options(&run);
    let _isolated = if run.provider.is_some() {
        let dir = tempfile::Builder::new()
            .prefix("navak-review-")
            .tempdir()
            .map_err(|e| {
                AgentError::Control(format!("could not create an isolated review folder: {e}"))
            })?;
        let home = dir.path().join("profile");
        options.cwd = dir.path().join("work");
        for folder in [&home, &options.cwd] {
            std::fs::create_dir(folder).map_err(|e| {
                AgentError::Control(format!("could not prepare the isolated review folder: {e}"))
            })?;
        }
        let AgentOptions::Claude(claude) = &mut options.agent else {
            return Err(AgentError::Unsupported("custom review runtime").into());
        };
        // A TEMP under a checkout must not make the CLI discover that repository.
        claude.env.0.push((
            "GIT_CEILING_DIRECTORIES".into(),
            dir.path().as_os_str().to_owned(),
        ));
        for name in [
            "CLAUDE_CONFIG_DIR",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            claude
                .env
                .0
                .push((name.into(), home.as_os_str().to_owned()));
        }
        for name in [
            "CLAUDE_CODE_DISABLE_CLAUDE_MDS",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT",
        ] {
            claude.env.0.push((name.into(), "1".into()));
        }
        Some(dir)
    } else {
        None
    };
    let spawned = spawner.spawn(options).await?;
    let process = spawned.process;
    let mut events = spawned.events;
    let tag = uuid::Uuid::new_v4().to_string();
    let result = async {
        let prompt = prepare(run.prompt);
        process.send_user_text(&prompt, &tag).await?;
        drop(hold);
        read_turn(process.as_ref(), &mut events, run.max_output_bytes).await
    }
    .await;
    if let Err(err) = process.shutdown(ONESHOT_GRACE).await {
        tracing::debug!(%err, "a one-shot agent process did not end cleanly");
    }
    result
}

/// Reads the turn until it ends; refuses every request on the way.
async fn read_turn(
    process: &dyn AgentProcess,
    events: &mut tokio::sync::mpsc::Receiver<Output>,
    max_bytes: usize,
) -> Result<OneShotReply, OneShotError> {
    let mut last_text: Option<String> = None;
    let mut seen_bytes = 0_usize;
    let mut refused = 0_u32;
    loop {
        let Some(output) = events.recv().await else {
            return Err(OneShotError::Ended);
        };
        match output {
            Output::Event(AgentEvent::AssistantMessage {
                blocks,
                parent_tool_use_id: None,
                ..
            }) => {
                let text: Vec<&str> = blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if text.is_empty() {
                    continue;
                }
                let text = text.join("\n");
                seen_bytes = seen_bytes.saturating_add(text.len());
                if seen_bytes > max_bytes.saturating_mul(4) || text.len() > max_bytes {
                    return Err(OneShotError::TooLarge(max_bytes));
                }
                last_text = Some(text);
            }
            Output::Event(AgentEvent::TurnCompleted(summary)) => {
                match summary.outcome {
                    TurnOutcome::Completed => {}
                    TurnOutcome::Interrupted => {
                        return Err(OneShotError::Incomplete("interrupted"));
                    }
                    TurnOutcome::Failed => return Err(OneShotError::Incomplete("failed")),
                }
                let text = summary
                    .result
                    .filter(|result| !result.trim().is_empty())
                    .or(last_text)
                    .unwrap_or_default();
                if text.len() > max_bytes {
                    return Err(OneShotError::TooLarge(max_bytes));
                }
                return Ok(OneShotReply {
                    text,
                    refused_requests: refused,
                });
            }
            Output::Request(request) => {
                refused = refused.saturating_add(1);
                refuse(
                    process,
                    AnsweredRequest {
                        id: request.request_id,
                        tool_name: request.tool_name,
                        input: Arc::new(request.input),
                        suggestions: request.permission_suggestions,
                    },
                )
                .await;
            }
            Output::MalformedRequest(id) => {
                refused = refused.saturating_add(1);
                refuse(
                    process,
                    AnsweredRequest {
                        id,
                        tool_name: String::new(),
                        input: Arc::new(Value::Null),
                        suggestions: Vec::new(),
                    },
                )
                .await;
            }
            Output::Event(_) | Output::Ack(_) | Output::RequestCancelled(_) => {}
        }
    }
}

/// Refuses a request; an agent that does not take a plain refusal for it has
/// its turn stopped instead, which ends the run without an answer.
async fn refuse(process: &dyn AgentProcess, request: AnsweredRequest) {
    let deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
    let mut deny = RequestAnswer::new(RequestDecision::Deny);
    deny.message = Some(REFUSAL.to_owned());
    let denied = process.answer(request.clone(), deny, deadline).await;
    if let Err(err) = denied {
        tracing::debug!(%err, "a one-shot request did not take a refusal; stopping the turn");
        let stop = process
            .answer(
                request,
                RequestAnswer::new(RequestDecision::Cancel),
                deadline,
            )
            .await;
        if stop.is_err() {
            // Nothing else can answer it: the turn ends by the run's deadline.
            let _ = process.interrupt().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(agent: AgentKind) -> OneShot {
        OneShot {
            agent,
            cwd: PathBuf::from(r"C:\w"),
            prompt: "p".to_owned(),
            output_schema: Some(serde_json::json!({"type": "object"})),
            model: None,
            max_output_bytes: 10,
            timeout: Duration::from_secs(1),
            provider: None,
        }
    }

    #[test]
    fn claude_should_run_in_plan_mode_without_settings_servers_web_or_saved_history() {
        let options = oneshot_options(&run(AgentKind::Claude));
        let cli = options.claude_cli().unwrap();
        let args: Vec<String> = cli
            .args()
            .unwrap()
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let value = |flag: &str| {
            args.iter()
                .position(|a| a == flag)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };

        assert_eq!(value("--permission-mode").as_deref(), Some("plan"));
        assert_eq!(value("--setting-sources").as_deref(), Some(""));
        assert_eq!(
            value("--mcp-config").as_deref(),
            Some(r#"{"mcpServers":{}}"#)
        );
        assert_eq!(
            value("--disallowedTools").as_deref(),
            Some("WebFetch,WebSearch")
        );
        for flag in [
            "--strict-mcp-config",
            "--no-session-persistence",
            "--permission-prompt-tool",
        ] {
            assert!(args.iter().any(|a| a == flag), "{flag} missing in {args:?}");
        }
        assert!(value("--resume").is_none());
    }

    #[test]
    fn codex_should_run_read_only_as_a_one_shot_with_the_schema() {
        let launch = oneshot_options(&run(AgentKind::Codex))
            .codex_launch()
            .unwrap();

        assert_eq!(launch.preset, navak_agents::codex::Preset::ReadOnly);
        assert_eq!(launch.resume, None);
        assert_eq!(launch.mcp, None);
        assert_eq!(
            launch.oneshot,
            Some(CodexOneShot {
                output_schema: Some(serde_json::json!({"type": "object"}))
            })
        );
    }
}
