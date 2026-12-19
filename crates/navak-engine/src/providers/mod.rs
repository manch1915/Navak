//! Model providers: where a session's model comes from and who pays for it.
//!
//! The built-in providers are the agents' own sign-ins (`claude`, `codex`); the engine
//! knows them from the CLIs and stores nothing of them. A custom provider (`p-…`) is an
//! API the user added: its description is a row of the database, its key an entry of
//! the Windows credential store bound to the origin of its address
//! (`navak_providers::key`). This module answers `providers.*` and
//! `sessions.set_provider`, checks a new session's provider, and plans every process of
//! a session on a custom provider ([`launch`]).
//!
//! Rules kept here:
//! - No reply, event, log line or error carries a key. A key comes in once from a client
//!   and goes straight to the credential store; it is read again only to start a
//!   process or to check the provider on the user's request, never when the engine
//!   starts or a list is shown.
//! - A key is never sent to an address it was not entered for: a change of the origin
//!   without a new key is refused, and a key stored for another origin is never handed
//!   out.
//! - Nothing falls back to the user's own sign-in: a session, a check or a model list on
//!   a provider that cannot serve it fails with the reason.

pub(crate) mod launch;
pub(crate) mod ops;
mod speech;
pub(crate) mod state;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use navak_core::model::{AgentKind, ModelInfo, NewSession, Session, Timestamp};
use navak_core::provider::{
    CheckOutcome, LimitsData, ProviderId, ProviderKind, ProviderModel, ProviderSpec,
};
use navak_ipc::{
    DeleteProvider, ErrorCode, Event, EventBus, ModelList, ModelsSource, ProviderCheck,
    ProviderDeletion, ProviderInfo, ProviderList, ProviderModels, ProviderSaved, ProviderTarget,
    RpcError, SaveProvider, SetProviderKey, SetSessionProvider,
};
use navak_providers::{BoundKey, Endpoint, KeyError, NetClient, ProviderKeys, Secret};
use navak_sessions::SessionManager;
use navak_store::Store;

use crate::agent_cli::AgentCli;
use crate::agent_cli::login::{LoginState, login_state};
use crate::handler::{sessions_error, store_error};
use state::KeyState;

/// How long a sign-in check of a built-in provider is trusted.
const LOGIN_TTL: Duration = Duration::from_secs(5 * 60);

/// What `providers.save` answers when the address moved to another origin without a key.
const ADDRESS_NEEDS_KEY: &str =
    "the address moved to another host or port: enter the key again for the new address";

/// What a request that needs the key answers when none is stored for the address.
const NO_KEY: &str = "no key is stored for this provider's address; enter the key first";

/// Answers `providers.*`, checks the providers of new sessions and plans processes on
/// custom providers. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Providers(Arc<Inner>);

impl std::fmt::Debug for Providers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Providers")
            .field("keys", &self.0.keys.prefix())
            .finish_non_exhaustive()
    }
}

struct Inner {
    paths: navak_core::paths::Paths,
    relay: OnceLock<Result<navak_providers::Relay, navak_providers::RelayError>>,
    store: Store,
    manager: SessionManager,
    bus: EventBus,
    keys: ProviderKeys,
    cli: Arc<AgentCli>,
    codex_cli: Arc<AgentCli>,
    default_model: Option<String>,
    /// The engine's masking: a key saved here is masked everywhere from then on.
    masking: crate::secrets::Masking,
    /// Made on first use: building the TLS setup costs a little.
    net: OnceLock<Result<NetClient, String>>,
    cache: Mutex<Cache>,
    /// One change of a provider (description or key) at a time.
    writes: tokio::sync::Mutex<()>,
    /// Starts of processes on custom providers take the read side from the confirmation
    /// of their plan until the process counts as live; every change of a provider
    /// (description, key, deletion) takes the write side. So a change never slips between
    /// a confirmed plan and its process, and a deletion sees a started process as live.
    launches: Arc<tokio::sync::RwLock<()>>,
}

/// What the engine remembers between calls; none of it a key.
#[derive(Default)]
struct Cache {
    /// What the credential store holds for each custom provider, once read.
    keys: HashMap<ProviderId, KeyState>,
    /// Recognition requests are abandoned when their destination or consent changes.
    speech_requests: HashMap<ProviderId, tokio_util::sync::CancellationToken>,
    /// The last connection check of each custom provider, and when.
    checks: HashMap<ProviderId, (CheckOutcome, Timestamp)>,
    /// The last sign-in check of each built-in provider: what it said, when (for its
    /// age) and when (for clients).
    logins: HashMap<AgentKind, (LoginState, Instant, Timestamp)>,
}

impl Cache {
    fn cancel_speech(&mut self, id: &ProviderId) {
        if let Some(requests) = self.speech_requests.remove(id) {
            requests.cancel();
        }
    }
}

impl Providers {
    pub(crate) fn masking(&self) -> &crate::secrets::Masking {
        &self.0.masking
    }

    /// A review or handoff can send data to a subscription only after checking its login.
    pub(crate) async fn checked_builtin_state(
        &self,
        agent: AgentKind,
    ) -> navak_core::provider::ProviderState {
        let login = self.check_login(agent, false).await;
        let mut state = self.builtin_state(agent);
        if state.status == navak_core::provider::ProviderStatus::Connected
            && login != Some(LoginState::SignedIn)
        {
            state.status = navak_core::provider::ProviderStatus::Unknown;
        }
        state
    }

    /// The providers, with keys under `keys`' prefix.
    // Every argument is a separate engine part; called once, from `Engine::bind`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        paths: navak_core::paths::Paths,
        store: Store,
        manager: SessionManager,
        bus: EventBus,
        keys: ProviderKeys,
        cli: Arc<AgentCli>,
        codex_cli: Arc<AgentCli>,
        default_model: Option<String>,
        masking: crate::secrets::Masking,
    ) -> Self {
        Self(Arc::new(Inner {
            paths,
            relay: OnceLock::new(),
            store,
            manager,
            bus,
            keys,
            cli,
            codex_cli,
            default_model,
            masking,
            net: OnceLock::new(),
            cache: Mutex::new(Cache::default()),
            writes: tokio::sync::Mutex::new(()),
            launches: Arc::new(tokio::sync::RwLock::new(())),
        }))
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        // Map operations only; poison cannot leave a map half changed.
        self.0.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn net(&self) -> Result<&NetClient, RpcError> {
        self.0
            .net
            .get_or_init(|| NetClient::new().map_err(|err| err.to_string()))
            .as_ref()
            .map_err(|err| RpcError::internal(err.clone()))
    }

    fn cli_of(&self, agent: AgentKind) -> &AgentCli {
        match agent {
            AgentKind::Claude => &self.0.cli,
            AgentKind::Codex => &self.0.codex_cli,
            AgentKind::Other(_) => &crate::agent_cli::NO_CLI,
        }
    }

    // ----- reading -----

    /// A custom provider's description; `NotFound` when there is none.
    async fn spec(&self, id: &ProviderId) -> Result<ProviderSpec, RpcError> {
        let wanted = id.clone();
        self.0
            .store
            .call(move |db| db.provider(&wanted))
            .await
            .map_err(store_error)?
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no provider `{id}`")))
    }

    /// What the credential store holds for `id`: read once, then remembered until the
    /// key changes through the engine (or `providers.refresh` reads it again).
    async fn key_state(&self, id: &ProviderId) -> KeyState {
        if let Some(known) = self.cache().keys.get(id) {
            return known.clone();
        }
        let keys = self.0.keys.clone();
        let wanted = id.clone();
        let read =
            tokio::task::spawn_blocking(move || keys.stored_origin_version(wanted.as_str())).await;
        let known = match read {
            Ok(Ok(None)) => KeyState::Missing,
            Ok(Ok(Some((origin, revision)))) => KeyState::Stored { origin, revision },
            Ok(Err(err)) => {
                tracing::warn!(provider = %id, %err, "providers: the stored key could not be read");
                KeyState::Unreadable
            }
            Err(_) => KeyState::Unreadable,
        };
        self.cache().keys.insert(id.clone(), known.clone());
        known
    }

    pub(crate) fn builtin_state(&self, agent: AgentKind) -> navak_core::provider::ProviderState {
        let (found, problem) = self.cli_of(agent).availability();
        let login = self
            .cache()
            .logins
            .get(&agent)
            .map(|(state, _, at)| (*state, *at));
        let hold = self
            .0
            .manager
            .is_limit_held(agent)
            .then(|| self.0.manager.limit_resume_at(agent));
        state::builtin(
            (!found).then(|| problem.unwrap_or(navak_ipc::CliProblem::Other)),
            login,
            hold,
        )
    }

    fn builtin_info(&self, agent: AgentKind) -> ProviderInfo {
        ProviderInfo {
            id: ProviderId::builtin(agent),
            name: match agent {
                AgentKind::Claude => "Claude Code",
                AgentKind::Codex => "Codex",
                AgentKind::Other(id) => id.as_str(),
            }
            .to_owned(),
            kind: ProviderKind::Builtin,
            runtime: agent,
            compat: None,
            base_url: None,
            has_key: false,
            key_version: None,
            key_target: None,
            // The agent's own models come from `models.list`, which asks its CLI.
            models: Vec::new(),
            default_model: self.0.default_model.clone(),
            state: self.builtin_state(agent),
            capabilities: agent.capabilities(),
            limits: LimitsData::Reported,
            reviewer: agent == AgentKind::Codex,
            revision: 0,
            spec: None,
        }
    }

    pub(crate) async fn custom_info(&self, spec: ProviderSpec) -> ProviderInfo {
        let runtime = spec.runtime();
        let key = self.key_state(&spec.id).await;
        let (found, problem) = self.cli_of(runtime).availability();
        let origin = ops::endpoint_of(&spec)
            .ok()
            .map(|endpoint| endpoint.origin().as_str().to_owned());
        let last_check = self.cache().checks.get(&spec.id).copied();
        let state = state::custom(
            (!found).then(|| problem.unwrap_or(navak_ipc::CliProblem::Other)),
            origin.as_deref(),
            &key,
            last_check,
        );
        ProviderInfo {
            id: spec.id.clone(),
            name: spec.name.clone(),
            kind: ProviderKind::Custom,
            runtime,
            compat: Some(spec.compat),
            base_url: Some(spec.base_url.clone()),
            has_key: matches!(key, KeyState::Stored { .. }),
            key_version: match &key {
                KeyState::Stored {
                    origin: stored,
                    revision,
                } if Some(stored.as_str()) == origin.as_deref() => Some(format!("{revision:016x}")),
                _ => None,
            },
            key_target: self.0.keys.target(spec.id.as_str()).ok(),
            models: spec.models.iter().map(model_info).collect(),
            default_model: Some(spec.main_model.clone()),
            state,
            capabilities: navak_core::model::AgentCapabilities {
                live_model_switch: false,
                ..runtime.capabilities()
            },
            limits: LimitsData::None,
            reviewer: spec.reviewer,
            revision: spec.revision,
            spec: Some(Box::new(spec)),
        }
    }

    /// One provider as a client sees it.
    async fn info(&self, id: &ProviderId) -> Result<ProviderInfo, RpcError> {
        match id.builtin_agent() {
            Some(agent) => Ok(self.builtin_info(agent)),
            None => {
                let spec = self.spec(id).await?;
                Ok(self.custom_info(spec).await)
            }
        }
    }

    /// `providers.list`.
    pub(crate) async fn list(&self) -> Result<ProviderList, RpcError> {
        let (specs, chosen) = self
            .0
            .store
            .call(|db| Ok((db.providers()?, db.default_provider()?)))
            .await
            .map_err(store_error)?;
        let mut providers = vec![
            self.builtin_info(AgentKind::Claude),
            self.builtin_info(AgentKind::Codex),
        ];
        for spec in specs {
            providers.push(self.custom_info(spec).await);
        }
        let default = chosen
            .filter(|id| providers.iter().any(|p| &p.id == id))
            .unwrap_or_else(|| ProviderId::builtin(AgentKind::Claude));
        Ok(ProviderList { providers, default })
    }

    fn publish_changed(&self, info: ProviderInfo) {
        self.0.bus.publish(&Event::ProvidersChanged {
            provider: Box::new(info),
        });
    }

    async fn announce(&self, id: &ProviderId) {
        if let Ok(info) = self.info(id).await {
            self.publish_changed(info);
        }
    }

    /// Asks the CLI of `agent` whether it is signed in, unless it was asked less than
    /// [`LOGIN_TTL`] ago (or `force`).
    async fn check_login(&self, agent: AgentKind, force: bool) -> Option<LoginState> {
        let fresh = self
            .cache()
            .logins
            .get(&agent)
            .filter(|(_, at, _)| at.elapsed() < LOGIN_TTL)
            .map(|(state, _, _)| *state);
        if let Some(state) = fresh.filter(|_| !force) {
            return Some(state);
        }
        let exe = self.cli_of(agent).executable().ok()?;
        let (state, why) = login_state(&exe, agent, None).await;
        if let Some(why) = why {
            tracing::debug!(?agent, why, "providers: the sign-in could not be checked");
        }
        self.cache()
            .logins
            .insert(agent, (state, Instant::now(), ops::now_ms()));
        Some(state)
    }

    /// `providers.refresh`: the sign-in of the built-in providers is checked again (at
    /// most once in [`LOGIN_TTL`]), the stored keys of custom ones read again.
    pub(crate) async fn refresh(&self, id: Option<ProviderId>) -> Result<ProviderList, RpcError> {
        let ids: Vec<ProviderId> = match id {
            Some(id) => {
                // An unknown id is an error, not an empty refresh.
                self.info(&id).await?;
                vec![id]
            }
            None => self
                .list()
                .await?
                .providers
                .into_iter()
                .map(|p| p.id)
                .collect(),
        };
        for id in &ids {
            match id.builtin_agent() {
                Some(agent) => {
                    self.check_login(agent, false).await;
                }
                None => {
                    self.cache().keys.remove(id);
                }
            }
            self.announce(id).await;
        }
        self.list().await
    }

    /// A custom provider's description, `None` when there is none.
    pub(crate) async fn stored(&self, id: &ProviderId) -> Result<Option<ProviderSpec>, RpcError> {
        let wanted = id.clone();
        self.0
            .store
            .call(move |db| db.provider(&wanted))
            .await
            .map_err(store_error)
    }

    // ----- changing -----

    /// Sessions of `id` that have a process now.
    async fn live_sessions(&self, id: &ProviderId) -> Result<u32, RpcError> {
        let live = self.0.manager.live_session_ids();
        if live.is_empty() {
            return Ok(0);
        }
        let wanted = id.clone();
        let count = self
            .0
            .store
            .call(move |db| {
                Ok(live
                    .iter()
                    .filter_map(|session| db.session(session).ok())
                    .filter(|session| session.provider.as_ref() == Some(&wanted))
                    .count())
            })
            .await
            .map_err(store_error)?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    async fn store_key(&self, id: &ProviderId, key: BoundKey) -> Result<(), RpcError> {
        let keys = self.0.keys.clone();
        let target = id.clone();
        // Masked from now on even if the store refuses it: the owner meant it as a key.
        if let Some(text) = key.secret().expose_str() {
            self.0.masking.learn(text);
        }
        tokio::task::spawn_blocking(move || keys.set(target.as_str(), &key))
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?
            .map_err(key_error)?;
        let mut cache = self.cache();
        cache.keys.remove(id);
        cache.cancel_speech(id);
        cache.checks.remove(id);
        Ok(())
    }

    /// `providers.save`.
    pub(crate) async fn save(&self, save: SaveProvider) -> Result<ProviderSaved, RpcError> {
        let _writing = self.0.writes.lock().await;
        let _no_start = self.0.launches.write().await;
        let existing = match &save.id {
            Some(id) if id.builtin_agent().is_some() || !id.is_custom() => {
                return Err(RpcError::bad_request(
                    "only a custom provider (`p-…`) can be changed",
                ));
            }
            Some(id) => Some(self.spec(id).await?),
            None => None,
        };
        let id = match &existing {
            Some(spec) => spec.id.clone(),
            None => {
                // Never an id a deleted provider had: its sessions and tasks still name it.
                let name = save.name.clone();
                self.0
                    .store
                    .call(move |db| {
                        let used = |id: &str| {
                            ProviderId::parse(id)
                                .ok()
                                .is_none_or(|id| db.provider_id_used(&id).unwrap_or(true))
                        };
                        Ok(ops::slug(&name, &used))
                    })
                    .await
                    .map_err(store_error)?
                    .ok_or_else(|| RpcError::bad_request("no free id for this name"))?
            }
        };
        let checked = ops::check_save(&save, id.clone())?;
        if let Some(old) = &existing {
            let old_origin = ops::endpoint_of(old)
                .ok()
                .map(|endpoint| endpoint.origin().clone());
            if old_origin.as_ref() != Some(checked.endpoint.origin()) && save.key.is_none() {
                return Err(RpcError::bad_request(ADDRESS_NEEDS_KEY));
            }
        }
        // Checked before anything is written, so a key that cannot be sent leaves the
        // provider as it was.
        let key = save
            .key
            .map(|key| BoundKey::entered_for(&checked.endpoint, Secret::from(key.into_inner())))
            .transpose()
            .map_err(key_error)?;
        let spec = checked.spec;
        let expected = match &existing {
            Some(_) => save.expected_revision,
            None => None,
        };
        let now = ops::now_ms();
        let (stored, _) = self
            .0
            .store
            .call(move |db| db.save_provider(&spec, expected, now))
            .await
            .map_err(store_error)?;
        {
            let mut cache = self.cache();
            cache.cancel_speech(&id);
            cache.checks.remove(&id);
        }
        if existing.is_none() {
            // Nothing a failed deletion may have left under this name stays with the
            // new provider.
            self.remove_key(&id).await?;
        }
        if let Some(key) = key {
            self.store_key(&id, key).await?;
        }
        let live_sessions = self.live_sessions(&id).await?;
        let provider = self.custom_info(stored).await;
        self.publish_changed(provider.clone());
        Ok(ProviderSaved {
            provider,
            live_sessions,
        })
    }

    /// A custom provider by id, refusing a built-in one with `what`.
    async fn custom_spec(&self, id: &ProviderId, what: &str) -> Result<ProviderSpec, RpcError> {
        if id.builtin_agent().is_some() {
            return Err(RpcError::bad_request(format!(
                "a built-in provider {what}: it uses the agent's own sign-in"
            )));
        }
        self.spec(id).await
    }

    /// `providers.set_key`: the key is bound to the origin of the address stored now.
    pub(crate) async fn set_key(&self, set: SetProviderKey) -> Result<(), RpcError> {
        let _writing = self.0.writes.lock().await;
        let _no_start = self.0.launches.write().await;
        let spec = self.custom_spec(&set.id, "has no key").await?;
        let endpoint = ops::endpoint_of(&spec).map_err(|err| {
            RpcError::bad_request(format!(
                "the provider's address cannot be used ({err}); change it first"
            ))
        })?;
        let key = BoundKey::entered_for(&endpoint, Secret::from(set.key.into_inner()))
            .map_err(key_error)?;
        self.store_key(&set.id, key).await?;
        self.announce(&set.id).await;
        Ok(())
    }

    /// `providers.clear_key`.
    pub(crate) async fn clear_key(&self, id: ProviderId) -> Result<(), RpcError> {
        let _writing = self.0.writes.lock().await;
        // A session that confirmed its plan starts first and keeps the key it read, as a
        // live one does; any later start finds the key gone.
        let _no_start = self.0.launches.write().await;
        self.custom_spec(&id, "has no key").await?;
        self.remove_key(&id).await?;
        self.announce(&id).await;
        Ok(())
    }

    async fn remove_key(&self, id: &ProviderId) -> Result<(), RpcError> {
        let keys = self.0.keys.clone();
        let target = id.clone();
        tokio::task::spawn_blocking(move || keys.remove(target.as_str()))
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?
            .map_err(key_error)?;
        let mut cache = self.cache();
        cache.keys.insert(id.clone(), KeyState::Missing);
        cache.cancel_speech(id);
        cache.checks.remove(id);
        Ok(())
    }

    /// `providers.delete`.
    pub(crate) async fn delete(
        &self,
        delete: DeleteProvider,
    ) -> Result<ProviderDeletion, RpcError> {
        let _writing = self.0.writes.lock().await;
        // A start in progress finishes first and is counted as live below; a later one
        // finds the provider gone.
        let _no_start = self.0.launches.write().await;
        let id = delete.id;
        self.custom_spec(&id, "cannot be deleted").await?;
        let wanted = id.clone();
        let (sessions, tasks) = self
            .0
            .store
            .call(move |db| db.provider_usage(&wanted))
            .await
            .map_err(store_error)?;
        let mut deletion = ProviderDeletion {
            sessions,
            tasks,
            deleted: false,
        };
        if !delete.confirm {
            return Ok(deletion);
        }
        if self.live_sessions(&id).await? > 0 {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "sessions of this provider are running; put them to sleep first",
            ));
        }
        let wanted = id.clone();
        self.0
            .store
            .call(move |db| db.delete_provider(&wanted))
            .await
            .map_err(store_error)?;
        // The description is gone first: a session cannot start on it any more, whether
        // the key goes or not.
        if let Err(err) = self.remove_key(&id).await {
            self.cache().cancel_speech(&id);
            tracing::warn!(provider = %id, error = %err.message, "providers: the key of a deleted provider could not be removed");
        }
        {
            let mut cache = self.cache();
            cache.keys.remove(&id);
            cache.checks.remove(&id);
        }
        self.0
            .bus
            .publish(&Event::ProvidersRemoved { id: id.clone() });
        deletion.deleted = true;
        Ok(deletion)
    }

    /// `providers.set_default`.
    pub(crate) async fn set_default(&self, id: ProviderId) -> Result<(), RpcError> {
        self.info(&id).await?;
        let chosen = id.clone();
        self.0
            .store
            .call(move |db| db.set_default_provider(Some(&chosen)))
            .await
            .map_err(store_error)?;
        self.announce(&id).await;
        Ok(())
    }

    // ----- checks and model lists -----

    /// The stored key of `id` for `endpoint`'s origin.
    async fn stored_key(&self, id: &ProviderId, endpoint: &Endpoint) -> Result<BoundKey, RpcError> {
        let keys = self.0.keys.clone();
        let target = id.clone();
        let origin = endpoint.origin().clone();
        let read = tokio::task::spawn_blocking(move || keys.get(target.as_str(), &origin))
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?;
        match read {
            Ok(Some(key)) => Ok(key),
            Ok(None) => Err(RpcError::bad_request(NO_KEY)),
            Err(KeyError::AddressMismatch) => Err(RpcError::bad_request(ADDRESS_NEEDS_KEY)),
            Err(err) => Err(key_error(err)),
        }
    }

    /// The endpoint, key and model a `providers.test` or `providers.models` of a custom
    /// provider uses, and the stored provider it is of (none for a new draft).
    async fn target(
        &self,
        target: ProviderTarget,
    ) -> Result<(Endpoint, BoundKey, String, Option<ProviderId>), RpcError> {
        match (target.id, target.draft) {
            (Some(id), None) => {
                let spec = self.custom_spec(&id, "is checked by its sign-in").await?;
                let endpoint = ops::endpoint_of(&spec).map_err(|err| {
                    RpcError::bad_request(format!("the provider's address cannot be used: {err}"))
                })?;
                let key = self.stored_key(&id, &endpoint).await?;
                Ok((endpoint, key, spec.main_model, Some(id)))
            }
            (None, Some(draft)) => {
                let draft = *draft;
                let stored = match &draft.id {
                    Some(id) => Some(self.custom_spec(id, "is checked by its sign-in").await?.id),
                    None => None,
                };
                let placeholder = ProviderId::parse("p-draft")
                    .map_err(|err| RpcError::internal(err.to_string()))?;
                let checked = ops::check_save(&draft, stored.clone().unwrap_or(placeholder))?;
                let key = match (draft.key, &stored) {
                    (Some(key), _) => {
                        BoundKey::entered_for(&checked.endpoint, Secret::from(key.into_inner()))
                            .map_err(key_error)?
                    }
                    // The stored key, only for the origin it was entered for.
                    (None, Some(id)) => self.stored_key(id, &checked.endpoint).await?,
                    (None, None) => {
                        return Err(RpcError::bad_request("a draft needs its key to be checked"));
                    }
                };
                Ok((checked.endpoint, key, checked.spec.main_model, None))
            }
            _ => Err(RpcError::bad_request(
                "name either a stored provider (`id`) or a draft, not both",
            )),
        }
    }

    /// `providers.test`: a built-in provider by its sign-in, a custom one by a request
    /// of one token. The answer's body is neither returned nor logged.
    pub(crate) async fn test(&self, target: ProviderTarget) -> Result<ProviderCheck, RpcError> {
        if let Some(agent) = target.id.as_ref().and_then(ProviderId::builtin_agent) {
            let started = Instant::now();
            let state = self.check_login(agent, true).await;
            let id = ProviderId::builtin(agent);
            self.announce(&id).await;
            return Ok(ProviderCheck {
                outcome: match state {
                    Some(LoginState::SignedIn) => CheckOutcome::Ok,
                    _ => CheckOutcome::Other,
                },
                http_status: None,
                model: None,
                latency_ms: Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
            });
        }
        let (endpoint, key, model, stored) = self.target(target).await?;
        let report = self
            .net()?
            .check(&endpoint, &key, &model)
            .await
            .map_err(|err| RpcError::bad_request(format!("the check was not sent: {err}")))?;
        let outcome = ops::outcome(report.outcome);
        if let Some(id) = stored {
            self.cache()
                .checks
                .insert(id.clone(), (outcome, ops::now_ms()));
            self.announce(&id).await;
        }
        Ok(ProviderCheck {
            outcome,
            http_status: report.http_status,
            model: Some(report.model),
            latency_ms: Some(u64::try_from(report.latency.as_millis()).unwrap_or(u64::MAX)),
        })
    }

    /// `providers.models`: the provider's own model list, read and not stored.
    pub(crate) async fn models(&self, target: ProviderTarget) -> Result<ProviderModels, RpcError> {
        if target
            .id
            .as_ref()
            .is_some_and(|id| id.builtin_agent().is_some())
        {
            return Err(RpcError::bad_request(
                "a built-in provider lists its models through `models.list`",
            ));
        }
        let (endpoint, key, _, _) = self.target(target).await?;
        let listed = self.net()?.models(&endpoint, &key).await.map_err(|err| {
            RpcError::new(
                ErrorCode::Unavailable,
                format!("the model list could not be read: {err}"),
            )
        })?;
        Ok(ProviderModels {
            models: listed
                .models
                .into_iter()
                .map(|model| ProviderModel {
                    id: model.id,
                    display_name: model.display_name,
                    context_window: None,
                    effort_levels: Vec::new(),
                    images: None,
                    source: navak_core::provider::ModelSource::Api,
                })
                .collect(),
            fetched_at: ops::now_ms(),
        })
    }

    /// `models.list` with a custom provider: the models of its description.
    pub(crate) async fn model_list(
        &self,
        id: &ProviderId,
        agent: AgentKind,
    ) -> Result<ModelList, RpcError> {
        let spec = self.spec(id).await?;
        if spec.runtime() != agent {
            return Err(RpcError::bad_request(format!(
                "the provider `{id}` does not run sessions of this agent"
            )));
        }
        let from_api = spec
            .models
            .iter()
            .any(|model| model.source == navak_core::provider::ModelSource::Api);
        Ok(ModelList {
            agent,
            source: if from_api {
                ModelsSource::Provider
            } else {
                ModelsSource::Manual
            },
            fetched_at: None,
            note: None,
            models: spec.models.iter().map(model_info).collect(),
            provider: Some(id.clone()),
        })
    }

    // ----- sessions -----

    /// Checks the provider of a session about to be created and fills what follows from
    /// it: a custom provider must run the session's agent, speak a wire API this engine
    /// starts and offer the model asked for (its main model when none is). Claude uses
    /// its default permission mode; Codex keeps its selected preset. Built-ins are stored as none.
    pub(crate) async fn prepare_session(&self, new: &mut NewSession) -> Result<(), RpcError> {
        let Some(id) = new.provider.clone() else {
            return Ok(());
        };
        if let Some(agent) = id.builtin_agent() {
            if agent != new.agent {
                return Err(RpcError::bad_request(format!(
                    "the provider `{id}` does not run sessions of this agent"
                )));
            }
            new.provider = None;
            return Ok(());
        }
        let spec = self
            .spec(&id)
            .await
            .map_err(|err| RpcError::bad_request(format!("no provider `{id}`: {}", err.message)))?;
        check_runs(&spec, new.agent)?;
        check_custom_mode(new.agent, new.permission_mode.as_deref())?;
        if new.agent == AgentKind::Claude {
            new.permission_mode = None;
        }
        match new.model.as_deref() {
            None => new.model = Some(spec.main_model),
            Some(model) if ops::offers(&spec, model) => {}
            Some(model) => {
                return Err(RpcError::bad_request(format!(
                    "the provider `{id}` does not offer the model {model}"
                )));
            }
        }
        Ok(())
    }

    /// `sessions.set_provider`.
    pub(crate) async fn set_session_provider(
        &self,
        set: SetSessionProvider,
    ) -> Result<Session, RpcError> {
        if !set.confirm {
            return Err(RpcError::bad_request(
                "moving a session to another provider sends its conversation to another company; confirm it",
            ));
        }
        let session = self
            .0
            .manager
            .session(&set.id)
            .await
            .map_err(sessions_error)?;
        let (stored, model) = match set.provider.builtin_agent() {
            Some(agent) if agent == session.agent => {
                (None, set.model.or_else(|| self.0.default_model.clone()))
            }
            Some(_) => {
                return Err(RpcError::bad_request(format!(
                    "the provider `{}` does not run sessions of this agent",
                    set.provider
                )));
            }
            None => {
                let spec = self.spec(&set.provider).await?;
                check_runs(&spec, session.agent)?;
                let model = match set.model {
                    None => spec.main_model,
                    Some(model) if ops::offers(&spec, &model) => model,
                    Some(model) => {
                        return Err(RpcError::bad_request(format!(
                            "the provider `{}` does not offer the model {model}",
                            set.provider
                        )));
                    }
                };
                (Some(set.provider.clone()), Some(model))
            }
        };
        // The effort of one provider's model means nothing to another's.
        self.0
            .manager
            .set_provider(&set.id, stored, model, None)
            .await
            .map_err(sessions_error)
    }

    /// Whether custom provider `id` can take a session of `agent` now: it exists, runs
    /// the agent, and a key is stored for its address. Reads the credential store only
    /// when this engine has not read it for the provider yet.
    pub(crate) async fn ready(&self, id: &ProviderId, agent: AgentKind) -> bool {
        if let Some(builtin) = id.builtin_agent() {
            return builtin == agent
                && self.builtin_state(agent).status
                    == navak_core::provider::ProviderStatus::Connected;
        }
        let Ok(spec) = self.spec(id).await else {
            return false;
        };
        if check_runs(&spec, agent).is_err() {
            return false;
        }
        if ops::endpoint_of(&spec).is_err() {
            return false;
        }
        let info = self.custom_info(spec).await;
        info.state.status == navak_core::provider::ProviderStatus::Connected
    }

    /// Checks a scheduled task's provider; the built-in one is stored as none.
    pub(crate) async fn prepare_task(
        &self,
        task: &mut navak_core::schedule::TaskDraft,
    ) -> Result<(), RpcError> {
        let Some(id) = task.provider.clone() else {
            return Ok(());
        };
        if let Some(agent) = id.builtin_agent() {
            if agent != task.agent {
                return Err(RpcError::bad_request(format!(
                    "the provider `{id}` does not run sessions of this agent"
                )));
            }
            task.provider = None;
            return Ok(());
        }
        let spec = match self.spec(&id).await {
            Ok(spec) => spec,
            Err(err) if err.code == ErrorCode::NotFound && task.id.is_some() => {
                // The owner may edit the schedule or prompt of an existing task
                // after removing its provider. Its runs stay on that account.
                if let Some(task_id) = task.id {
                    let saved = self
                        .0
                        .store
                        .call(move |db| db.schedule_task(task_id))
                        .await
                        .map_err(store_error)?;
                    if saved.provider.as_ref() == Some(&id)
                        && saved.agent == task.agent
                        && saved.model == task.model
                        && saved.permission_mode == task.permission_mode
                    {
                        return Ok(());
                    }
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        check_runs(&spec, task.agent)?;
        check_custom_mode(task.agent, task.permission_mode.as_deref())?;
        if let Some(model) = task.model.as_deref()
            && !ops::offers(&spec, model)
        {
            return Err(RpcError::bad_request(format!(
                "the provider `{id}` does not offer the model {model}"
            )));
        }
        Ok(())
    }
}

/// Why a permission mode other than `default` is refused on a custom provider.
const CUSTOM_MODE: &str = "a session on a custom provider runs only in the default permission mode: Claude Code forces it while it keeps the provider's key from the commands it runs";

fn check_custom_mode(agent: AgentKind, mode: Option<&str>) -> Result<(), RpcError> {
    if agent == AgentKind::Codex {
        navak_agents::codex::Preset::parse(mode)
            .map_err(|err| RpcError::bad_request(err.to_string()))?;
    } else if mode.is_some_and(|value| value != "default") {
        return Err(RpcError::bad_request(CUSTOM_MODE));
    }
    Ok(())
}

/// Refuses a custom provider that cannot run a session of `agent` in this engine.
pub(crate) fn check_runs(spec: &ProviderSpec, agent: AgentKind) -> Result<(), RpcError> {
    if spec.runtime() != agent {
        return Err(RpcError::bad_request(format!(
            "the provider `{}` does not run sessions of this agent",
            spec.id
        )));
    }
    Ok(())
}

fn model_info(model: &ProviderModel) -> ModelInfo {
    ModelInfo {
        value: model.id.clone(),
        display_name: model.display_name.clone(),
        resolved_model: None,
        description: None,
        effort_levels: model.effort_levels.clone(),
    }
}

/// The protocol error for a key that could not be stored or read; the text never holds
/// the key.
fn key_error(err: KeyError) -> RpcError {
    match err {
        KeyError::Store(_) | KeyError::Corrupt => RpcError::new(
            ErrorCode::Unavailable,
            format!("the credential store: {err}"),
        ),
        _ => RpcError::bad_request(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_error_should_never_carry_the_key() {
        let key = "sk-test-should-not-show-0123";
        let endpoint = Endpoint::new(
            navak_providers::Compat::Anthropic,
            navak_providers::ApiUrl::parse("https://api.x.test", Default::default()).unwrap(),
        );
        let err = BoundKey::entered_for(&endpoint, Secret::from(format!("{key} with space")))
            .unwrap_err();

        let rpc = key_error(err);

        assert_eq!(rpc.code, ErrorCode::BadRequest);
        assert!(!rpc.message.contains(key), "{}", rpc.message);
    }
}
