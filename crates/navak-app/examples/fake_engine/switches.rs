//! The settings of the stand-in engine's sessions (`sessions.get`,
//! `sessions.configure`, `models.list`, `agents.list`, `mcp.profiles`).
//!
//! Every session starts with model `sonnet`, effort `high`, mode `auto` and
//! the default MCP profile. A change answers the way the engine does for a
//! session with a live process: model and effort now, the permission mode
//! from the next start, the MCP profile always from the next start. Model
//! `haiku` does not take mode `auto`: the agent moves to `default`, as Claude
//! Code does. Profile `gone` is listed but refused, as one deleted in the
//! meantime is. Each change prints a `SWITCH op=` line and publishes
//! `session.updated`, which the real engine sends after the answer.
//!
//! With `--codex 1` three Codex sessions lead the list, each with model
//! `gpt-codex`, effort `medium` and its own preset: `auto`, `full-access`
//! and `auto` again for one that failed because Codex's sandbox is not set
//! up (its `last_error` says so in the engine's words).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use navak_core::mcp::Profile;
use navak_core::model::{
    AgentKind, ModelInfo, ProjectId, Session, SessionId, SessionSettings, SessionState,
    SessionSummary, SettingApplied, SettingsApplied,
};
use navak_ipc::{
    AgentInfo, ConfigureSession, Configured, Event, EventBus, McpProfiles, ModelList, ModelsSource,
    Reply, RpcError,
};

/// The profile the stand-in lists and refuses.
const GONE_PROFILE: &str = "gone";

/// Every session's settings that differ from the starting ones.
#[derive(Debug, Default)]
pub(crate) struct Switches {
    settings: Mutex<HashMap<SessionId, SessionSettings>>,
}

/// The Codex sessions of `--codex 1`: id, title, preset, state.
const CODEX_SESSIONS: [(&str, &str, &str, SessionState); 3] = [
    ("codex-auto", "Codex auto", "auto", SessionState::Idle),
    (
        "codex-full",
        "Codex full access",
        "full-access",
        SessionState::Idle,
    ),
    (
        "codex-sandbox",
        "Codex sandbox",
        "auto",
        SessionState::Failed,
    ),
];

/// What the engine says when Codex's sandbox is not set up
/// (`navak_agents::Error::SandboxNotReady`).
const SANDBOX_ERROR: &str = "Codex's Windows sandbox is not set up (status notConfigured); run `codex` once in a terminal and finish its sandbox setup, or use the full-access mode";

/// The Codex sessions' rows, newest of all.
pub(crate) fn codex_sessions(project: ProjectId, now: i64) -> Vec<SessionSummary> {
    CODEX_SESSIONS
        .iter()
        .enumerate()
        .map(|(n, (id, title, _, state))| SessionSummary {
            provider: None,
            id: SessionId((*id).to_owned()),
            agent: AgentKind::Codex,
            project_id: project,
            title: (*title).to_owned(),
            state: *state,
            attention: None,
            pinned: false,
            archived: false,
            created_at: now + 1_000 - n as i64,
            last_activity_at: now - n as i64,
            preview: None,
        })
        .collect()
}

/// Why a session failed, for the one whose sandbox is not set up.
pub(crate) fn last_error(id: &SessionId) -> Option<String> {
    (id.0 == "codex-sandbox").then(|| SANDBOX_ERROR.to_owned())
}

fn initial() -> SessionSettings {
    SessionSettings {
        model: Some("sonnet".to_owned()),
        effort: Some("high".to_owned()),
        permission_mode: Some("auto".to_owned()),
        mcp_profile: None,
    }
}

/// The starting settings of `session`.
fn initial_of(session: &Session) -> SessionSettings {
    if session.agent != AgentKind::Codex {
        return initial();
    }
    let preset = CODEX_SESSIONS
        .iter()
        .find(|(id, ..)| *id == session.id.0)
        .map_or("auto", |(_, _, preset, _)| *preset);
    SessionSettings {
        model: Some("gpt-codex".to_owned()),
        effort: Some("medium".to_owned()),
        permission_mode: Some(preset.to_owned()),
        mcp_profile: None,
    }
}

fn apply(session: &mut Session, settings: &SessionSettings) {
    session.model = settings.model.clone();
    session.effort = settings.effort.clone();
    session.permission_mode = settings.permission_mode.clone();
    session.mcp_profile = settings.mcp_profile.clone();
}

impl Switches {
    /// `session` with its settings.
    pub(crate) fn session(&self, mut session: Session) -> Session {
        let settings = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
        let own = settings
            .get(&session.id)
            .cloned()
            .unwrap_or_else(|| initial_of(&session));
        apply(&mut session, &own);
        session
    }

    /// `sessions.configure` on `session` (the row before the change).
    pub(crate) fn configure(
        &self,
        bus: &EventBus,
        mut session: Session,
        change: ConfigureSession,
    ) -> Result<Reply, RpcError> {
        let wanted = change.settings;
        if wanted.is_empty() {
            return Err(RpcError::bad_request("nothing to change"));
        }
        if let Some(profile) = &wanted.mcp_profile
            && (profile == GONE_PROFILE || !profiles().profiles.iter().any(|p| &p.name == profile))
        {
            println!(
                "SWITCH op=configure session={} refused=profile",
                session.id.0
            );
            return Err(RpcError::bad_request(format!(
                "unknown MCP profile {profile:?}"
            )));
        }
        let mut settings = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
        let stored = settings
            .entry(session.id.clone())
            .or_insert_with(|| initial_of(&session));
        let mut applied = SettingsApplied::default();
        if let Some(model) = wanted.model {
            stored.model = Some(model);
            applied.model = Some(SettingApplied::Now);
        }
        if let Some(effort) = wanted.effort {
            stored.effort = Some(effort);
            applied.effort = Some(SettingApplied::Now);
        }
        if let Some(mode) = wanted.permission_mode {
            stored.permission_mode = Some(mode);
            applied.permission_mode = Some(SettingApplied::NextStart);
        }
        if let Some(profile) = wanted.mcp_profile {
            stored.mcp_profile = Some(profile);
            applied.mcp_profile = Some(SettingApplied::NextStart);
        }
        // The agent leaves a mode the new model does not take.
        let moved = stored.model.as_deref() == Some("haiku")
            && stored.permission_mode.as_deref() == Some("auto");
        if moved {
            stored.permission_mode = Some("default".to_owned());
        }
        println!(
            "SWITCH op=configure session={} model={} effort={} mode={} mcp={} moved={moved}",
            session.id.0,
            stored.model.as_deref().unwrap_or("-"),
            stored.effort.as_deref().unwrap_or("-"),
            stored.permission_mode.as_deref().unwrap_or("-"),
            stored.mcp_profile.as_deref().unwrap_or("-"),
        );
        apply(&mut session, stored);
        drop(settings);
        bus.publish(&Event::SessionUpdated {
            session: Box::new(session.clone()),
            live_settings: None,
        });
        Ok(Reply::Configured(Configured {
            session: Box::new(session),
            applied,
        }))
    }
}

/// `models.list`; `codex_missing` answers Codex as the engine does when it
/// did not find its CLI.
pub(crate) fn models(agent: AgentKind, codex_missing: bool) -> ModelList {
    if agent == AgentKind::Codex && codex_missing {
        println!("SWITCH op=models n=0 missing=codex");
        return ModelList {
            provider: None,
            agent,
            source: ModelsSource::BuiltIn,
            fetched_at: None,
            note: Some(
                "Codex could not be asked (the CLI was not found); its default model is used"
                    .to_owned(),
            ),
            models: Vec::new(),
        };
    }
    let model = |value: &str, name: &str, levels: &[&str]| ModelInfo {
        value: value.to_owned(),
        display_name: Some(name.to_owned()),
        resolved_model: None,
        description: None,
        effort_levels: levels.iter().map(|l| (*l).to_owned()).collect(),
    };
    let models = match agent {
        AgentKind::Claude => vec![
            model("default", "Default", &["low", "medium", "high", "max"]),
            model("sonnet", "Sonnet", &["low", "medium", "high", "max"]),
            model("opus", "Opus", &["low", "medium", "high", "xhigh", "max"]),
            model("haiku", "Haiku", &[]),
        ],
        AgentKind::Codex => vec![
            model("gpt-codex", "GPT Codex", &["low", "medium", "high"]),
            model("gpt-codex-mini", "GPT Codex mini", &["low", "medium"]),
        ],
        AgentKind::Other(_) => Vec::new(),
    };
    println!("SWITCH op=models n={}", models.len());
    ModelList {
        provider: None,
        agent,
        source: ModelsSource::BuiltIn,
        fetched_at: None,
        note: Some("stand-in".to_owned()),
        models,
    }
}

/// `agents.list`; `no_cli` says no agent's CLI was found, `codex_missing` that
/// Codex's was not.
pub(crate) fn agents(no_cli: bool, codex_missing: bool) -> Vec<AgentInfo> {
    [AgentKind::Claude, AgentKind::Codex]
        .into_iter()
        .map(|agent| {
            let missing = no_cli || (codex_missing && agent == AgentKind::Codex);
            (agent, missing)
        })
        .map(|(agent, missing)| AgentInfo {
            cli_found: missing.then_some(false),
            cli_problem: missing.then_some(navak_ipc::CliProblem::NotFound),
            name: None,
            command: None,
            unguarded: None,
            agent,
            capabilities: agent.capabilities(),
        })
        .collect()
}

/// `mcp.profiles`.
pub(crate) fn profiles() -> McpProfiles {
    let profile = |name: &str, servers: &[&str]| Profile {
        name: name.to_owned(),
        servers: servers
            .iter()
            .filter_map(|s| navak_core::mcp::ServerName::new(*s).ok())
            .collect(),
    };
    McpProfiles {
        default_profile: "default".to_owned(),
        profiles: vec![
            profile("all", &["github", "browser", "postgres"]),
            profile("default", &["github"]),
            profile("web", &["browser"]),
            profile(GONE_PROFILE, &[]),
        ],
    }
}
