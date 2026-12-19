//! The stand-in engine's model providers: `providers.list` answers a
//! made-up set (Claude Code connected and the default, Codex not signed in,
//! one custom provider at its limit and one whose key was refused),
//! `providers.test` answers by the provider's state, `providers.save` keeps a
//! provider without its key, `providers.delete` counts and drops one and
//! `providers.set_default` moves the default. Each change prints a
//! `PROVIDERS op=` line with ids only, never a key.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use navak_core::model::{AgentCapabilities, AgentKind};
use navak_core::provider::{
    AuthHeader, CheckOutcome, Compat, LimitsData, ModelSource, ProviderId, ProviderKind,
    ProviderModel, ProviderOptions, ProviderProblem, ProviderSpec, ProviderState, ProviderStatus,
};
use navak_ipc::{
    ProviderCheck, ProviderDeletion, ProviderInfo, ProviderList, ProviderSaved, ProviderTarget,
    Reply, RpcError, SaveProvider,
};

fn state(status: ProviderStatus, problem: Option<ProviderProblem>) -> ProviderState {
    ProviderState {
        status,
        problem,
        checked_at: None,
        resume_at: None,
    }
}

fn builtin(agent: AgentKind, name: &str, status: ProviderState) -> ProviderInfo {
    ProviderInfo {
        id: ProviderId::builtin(agent),
        name: name.to_owned(),
        kind: ProviderKind::Builtin,
        runtime: agent,
        compat: None,
        base_url: None,
        has_key: false,
        key_version: None,
        key_target: None,
        models: Vec::new(),
        default_model: None,
        state: status,
        capabilities: AgentCapabilities::default(),
        limits: LimitsData::default(),
        reviewer: false,
        revision: 0,
        spec: None,
    }
}

fn model(id: &str) -> ProviderModel {
    ProviderModel {
        id: id.to_owned(),
        display_name: None,
        context_window: None,
        effort_levels: Vec::new(),
        images: None,
        source: ModelSource::Manual,
    }
}

fn new_key_version() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("{:016x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn custom(spec: ProviderSpec, key_version: Option<String>, status: ProviderState) -> ProviderInfo {
    ProviderInfo {
        id: spec.id.clone(),
        name: spec.name.clone(),
        kind: ProviderKind::Custom,
        runtime: spec.compat.runtime(),
        compat: Some(spec.compat),
        base_url: Some(spec.base_url.clone()),
        has_key: key_version.is_some(),
        key_version,
        key_target: None,
        models: Vec::new(),
        default_model: Some(spec.main_model.clone()),
        state: status,
        capabilities: AgentCapabilities::default(),
        limits: LimitsData::None,
        reviewer: false,
        revision: spec.revision,
        spec: Some(Box::new(spec)),
    }
}

fn spec(id: &str, name: &str, url: &str, models: &[&str]) -> ProviderSpec {
    ProviderSpec {
        id: ProviderId::parse(id).unwrap_or_else(|_| ProviderId::builtin(AgentKind::Claude)),
        name: name.to_owned(),
        compat: Compat::Anthropic,
        base_url: url.to_owned(),
        auth: AuthHeader::Bearer,
        models: models.iter().map(|id| model(id)).collect(),
        main_model: models.first().map(|m| (*m).to_owned()).unwrap_or_default(),
        fast_model: None,
        subagent_model: None,
        models_url: None,
        options: ProviderOptions::default(),
        reviewer: false,
        revision: 1,
        created_at: 0,
        updated_at: 0,
    }
}

fn seed(codex_missing: bool, all_connected: bool, builtin_only: bool) -> Vec<ProviderInfo> {
    let mut providers = vec![
        builtin(
            AgentKind::Claude,
            "Claude Code",
            state(ProviderStatus::Connected, None),
        ),
        builtin(
            AgentKind::Codex,
            "Codex",
            state(
                ProviderStatus::SignedOut,
                Some(ProviderProblem::NotSignedIn),
            ),
        ),
        custom(
            spec(
                "p-ledger-relay",
                "ledger-app relay",
                "https://llm.ledger-app.test/anthropic",
                &["ledger-large", "ledger-small"],
            ),
            Some(new_key_version()),
            state(
                ProviderStatus::LimitReached,
                Some(ProviderProblem::RateLimited),
            ),
        ),
        custom(
            spec(
                "p-night-proxy",
                "Night proxy",
                "http://127.0.0.1:8787",
                &["night-1"],
            ),
            Some(new_key_version()),
            state(ProviderStatus::Unavailable, Some(ProviderProblem::BadKey)),
        ),
    ];
    if all_connected {
        for provider in &mut providers {
            provider.state = state(ProviderStatus::Connected, None);
        }
    }
    if builtin_only {
        providers.truncate(2);
    }
    if codex_missing {
        // As the engine says it on a machine without `codex`: not connected, no error.
        providers[1].state = state(
            ProviderStatus::NotInstalled,
            Some(ProviderProblem::CliNotFound),
        );
    }
    providers
}

/// The made-up providers and the default.
pub(crate) struct Providers(Mutex<(Vec<ProviderInfo>, ProviderId)>);

impl Providers {
    /// The made-up set; `codex_missing` (`--codex-missing 1`) says Codex is not
    /// installed, `all_connected` (`--providers-ok 1`) that every provider works,
    /// `builtin_only` (with `--acp-agent 1`) leaves the custom ones out, so the added
    /// agent shows on the first screen.
    pub(crate) fn new(codex_missing: bool, all_connected: bool, builtin_only: bool) -> Self {
        Self(Mutex::new((
            seed(codex_missing, all_connected, builtin_only),
            ProviderId::builtin(AgentKind::Claude),
        )))
    }

    /// A synthetic OpenAI-compatible endpoint for the voice consent screenshot.
    pub(crate) fn add_voice_fixture(&mut self) {
        let mut speech = spec(
            "p-speech-studio",
            "Speech Studio",
            "https://speech.example.test/v1",
            &["fixture-chat"],
        );
        speech.compat = Compat::OpenAiResponses;
        self.0
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .push(custom(
                speech,
                Some(new_key_version()),
                ProviderState::connected(),
            ));
    }

    /// `providers.list`.
    pub(crate) fn list(&self) -> Reply {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Reply::Providers(ProviderList {
            providers: held.0.clone(),
            default: held.1.clone(),
        })
    }

    /// `providers.test`: by the stored state; a draft always works.
    pub(crate) fn test(&self, target: &ProviderTarget) -> Reply {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let problem = target
            .id
            .as_ref()
            .and_then(|id| held.0.iter().find(|p| &p.id == id))
            .and_then(|p| p.state.problem);
        let (outcome, http_status) = match problem {
            Some(ProviderProblem::BadKey) => (CheckOutcome::BadKey, Some(401)),
            Some(ProviderProblem::RateLimited) => (CheckOutcome::RateLimited, Some(429)),
            Some(_) => (CheckOutcome::Other, None),
            None => (CheckOutcome::Ok, Some(200)),
        };
        println!("PROVIDERS op=test outcome={outcome:?}");
        Reply::ProviderCheck(ProviderCheck {
            outcome,
            http_status,
            model: None,
            latency_ms: Some(184),
        })
    }

    /// `providers.save`: keeps it without the key.
    pub(crate) fn save(&self, save: &SaveProvider) -> Reply {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let id = save.id.clone().unwrap_or_else(|| {
            let slug: String = save
                .name
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(20)
                .collect::<String>()
                .to_ascii_lowercase();
            ProviderId::parse(&format!("p-{slug}"))
                .unwrap_or_else(|_| ProviderId::builtin(AgentKind::Claude))
        });
        let mut stored = spec(id.as_str(), &save.name, &save.base_url, &[]);
        stored.models = save.models.clone();
        stored.main_model = save.main_model.clone();
        let key_version = if save.key.is_some() {
            Some(new_key_version())
        } else {
            held.0
                .iter()
                .find(|p| p.id == id)
                .and_then(|p| p.key_version.clone())
        };
        let info = custom(stored, key_version, state(ProviderStatus::Unknown, None));
        held.0.retain(|p| p.id != id);
        held.0.push(info.clone());
        println!("PROVIDERS op=save id={}", id.as_str());
        Reply::ProviderSaved(Box::new(ProviderSaved {
            provider: info,
            live_sessions: 0,
        }))
    }

    /// `providers.delete`.
    pub(crate) fn delete(&self, id: &ProviderId, confirm: bool) -> Result<Reply, RpcError> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !held
            .0
            .iter()
            .any(|p| &p.id == id && p.kind == ProviderKind::Custom)
        {
            return Err(RpcError::bad_request("no such custom provider"));
        }
        if confirm {
            held.0.retain(|p| &p.id != id);
            println!("PROVIDERS op=delete id={}", id.as_str());
        }
        Ok(Reply::ProviderDeletion(ProviderDeletion {
            sessions: 2,
            tasks: 1,
            deleted: confirm,
        }))
    }

    /// `providers.set_default`.
    pub(crate) fn set_default(&self, id: &ProviderId) -> Reply {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.1 = id.clone();
        println!("PROVIDERS op=default id={}", id.as_str());
        Reply::Done
    }
}

/// The agents the user added (ACP), when `--acp-agent 1` asks for one: OpenCode,
/// added with the owner's word to run unchecked. `agents.acp_remove` forgets it.
pub(crate) struct AcpAgents(Mutex<Vec<navak_ipc::AgentInfo>>);

impl AcpAgents {
    /// One added agent, or none.
    pub(crate) fn new(one: bool) -> Self {
        let opencode = AgentKind::parse("opencode").ok().filter(|_| one);
        Self(Mutex::new(
            opencode
                .map(|agent| navak_ipc::AgentInfo {
                    agent,
                    capabilities: AgentCapabilities::default(),
                    cli_found: Some(true),
                    cli_problem: None,
                    name: Some("OpenCode".to_owned()),
                    command: Some(r"C:\Users\me\AppData\Roaming\npm\opencode.cmd acp".to_owned()),
                    unguarded: Some(true),
                })
                .into_iter()
                .collect(),
        ))
    }

    /// The added agents.
    pub(crate) fn list(&self) -> Vec<navak_ipc::AgentInfo> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `agents.acp_remove`.
    pub(crate) fn remove(&self, agent: AgentKind) -> Reply {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let before = held.len();
        held.retain(|info| info.agent != agent);
        println!("AGENTS op=remove id={agent}");
        Reply::Flag(held.len() != before)
    }
}
