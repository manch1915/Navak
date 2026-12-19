//! The shared MCP gateway inside the engine.
//!
//! - **Start.** After the pipe and the store: `mcp.toml` from the config
//!   directory (a missing file means no servers; a broken one is reported by
//!   `mcp.status` and the gateway starts without servers), catalogs and the
//!   call log under the data directory, secrets from the Windows credential
//!   store, a random token per engine run, `127.0.0.1` on a free port. Without
//!   servers the gateway is a listening socket and one task.
//! - **Sessions.** Every agent process gets the servers of its session's
//!   profile through a JSON file in the runtime directory, passed with
//!   `--mcp-config` and `--strict-mcp-config`. The file carries a credential
//!   of that process alone, bound to its session and its profile's servers, so
//!   it is not put on the command line, where every process of the machine
//!   could read it. When the process is gone the file is deleted and the
//!   credential revoked; leftovers of a killed engine are deleted on the next
//!   start (their credentials died with that engine). A Codex process gets
//!   the same servers and a credential of its own without a file: each
//!   server as a `-c` override naming an environment variable, the
//!   credential in that variable of the process (see `navak_sessions`'s
//!   Codex spawner). The gateway's operator token stays in the engine's
//!   memory.
//! - **Calls.** `mcp.*` methods of the protocol map onto [`Gateway`] and the
//!   credential store. Secret values are never logged or returned.
//! - **Edits.** `mcp.server.*` and `mcp.profile.*` change `mcp.toml` one
//!   server or profile at a time, one change at a time, and apply it at once
//!   (see `navak_mcp::write_config_file` for how the file is written). The
//!   engine remembers the fingerprint of the file it last read or wrote; a
//!   file that differs from it was edited by hand since, and a change is
//!   refused until `mcp.reload` takes that edit in, so a hand edit is never
//!   overwritten unseen. Running sessions follow at once where their agent
//!   can (see the handler's `apply_to_sessions`).
//! - **Stop.** After the sessions: bounded, and the servers' job objects end
//!   whatever is left. If the engine is killed, the servers die with the
//!   engine's own job object.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use navak_core::mcp::{ALL_PROFILE, McpConfig, Profile, ServerName, ServerSpec, ServerStatus};
use navak_core::model::{AgentKind, ResourceTotals, Session};
use navak_ipc::{
    ErrorCode, Event, EventBus, McpCalls, McpConfigView, McpHeldServer, McpImport,
    McpImportSummary, McpProfiles, McpSecretInput, McpSecretName, McpServerResources,
    McpSessionView, McpStatus, NoticeLevel, RpcError, SecretValue,
};
use navak_mcp::{
    CallFilter, ClientChange, ConfigEdit, ConfigFingerprint, CredentialSecrets, Gateway,
    GatewayEvent, GatewayOptions, ImportSources, ReloadReport, Secret,
};
use navak_sessions::{BoxFuture, CodexMcp, DesktopMcp, McpAttachment, McpProvider};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::error::EngineError;

/// Environment variable that moves the engine's MCP secrets to another
/// credential name prefix (default `Navak/mcp/`). Tests use it to stay away
/// from the owner's real entries.
pub const SECRET_PREFIX_ENV: &str = "NAVAK_SECRET_PREFIX";

pub(crate) mod connectors;
mod desktop;

/// How long the servers get to stop when the engine stops.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// Prefix of the per-process client configuration files.
const CLIENT_FILE_PREFIX: &str = "mcp-";

/// Where the MCP part of the engine keeps its files.
#[derive(Debug, Clone)]
pub(crate) struct McpPaths {
    pub(crate) config_file: PathBuf,
    pub(crate) catalog_dir: PathBuf,
    pub(crate) call_log_dir: PathBuf,
    pub(crate) runtime_dir: PathBuf,
}

impl McpPaths {
    pub(crate) fn from(paths: &navak_core::paths::Paths) -> Self {
        Self {
            config_file: paths.mcp_config_file(),
            catalog_dir: paths.mcp_catalog_dir(),
            call_log_dir: paths.mcp_call_log_dir(),
            runtime_dir: paths.runtime_dir(),
        }
    }
}

/// The gateway and everything the engine does with it.
pub(crate) struct Mcp {
    pub(crate) connectors: connectors::Attempts,
    /// This value itself, for work that must outlive its caller.
    me: Weak<Mcp>,
    /// `None` once stopped.
    gateway: Mutex<Option<Arc<Gateway>>>,
    paths: McpPaths,
    default_profile: String,
    secrets: CredentialSecrets,
    /// The engine's masking: secrets saved or imported here are masked from then on.
    masking: crate::secrets::Masking,
    /// Why `mcp.toml` could not be used last time it was read.
    config_error: Mutex<Option<String>>,
    /// What `mcp.toml` held when the configuration in effect was read or written.
    fingerprint: Mutex<ConfigFingerprint>,
    /// One change of `mcp.toml` at a time: edits, reloads and imports. Held
    /// while a change is checked and decided, never while the gateway applies
    /// it (that can wait for running calls) or while a session is waited for.
    edits: tokio::sync::Mutex<()>,
    /// The configuration last decided under `edits`, newer than the gateway's
    /// while it is being applied. Profiles are checked against it.
    intended: Mutex<Intended>,
    /// One application to the gateway at a time; holds the generation of
    /// `intended` applied last.
    applying: tokio::sync::Mutex<u64>,
    /// The generation of `intended` the gateway has, for those who wait for it.
    applied: tokio::sync::watch::Sender<u64>,
    /// Which program the owner approved for each server name.
    approvals: crate::mcp_approval::Approvals,
    /// Sessions being created on, or moved to, each profile: it cannot be
    /// removed meanwhile.
    reserved: Mutex<HashMap<String, usize>>,
    /// Where state changes are announced; set once the engine has its bus.
    bus: OnceLock<EventBus>,
    /// The servers of every session with a running process.
    views: Mutex<HashMap<String, SessionView>>,
    /// Sessions whose process is to be replaced so the agent sees new servers.
    pending: Mutex<HashSet<String>>,
    /// The newest credential of each session's process.
    latest: Mutex<HashMap<String, navak_mcp::GrantId>>,
    /// Servers the last reload (or the start) held for confirmation.
    held: Mutex<Held>,
}

/// A configuration decided for the gateway; `generation` counts decisions.
#[derive(Debug)]
struct Intended {
    config: McpConfig,
    generation: u64,
}

/// Servers held for the owner's confirmation, and the file that held them.
#[derive(Debug, Default)]
struct Held {
    servers: Vec<McpHeldServer>,
    file: Option<ConfigFingerprint>,
}

/// A session being created on, or moved to, a profile (see
/// [`Mcp::use_profile`]); the profile cannot be removed until it is dropped.
pub(crate) struct ProfileUse<'a> {
    mcp: &'a Mcp,
    profile: String,
    generation: u64,
}

impl ProfileUse<'_> {
    /// The profile.
    pub(crate) fn profile(&self) -> &str {
        &self.profile
    }

    /// The generation of the configuration the profile was checked in.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for ProfileUse<'_> {
    fn drop(&mut self) {
        let mut reserved = self
            .mcp
            .reserved
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = reserved.get_mut(&self.profile) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                reserved.remove(&self.profile);
            }
        }
    }
}

/// What one session's running process may reach.
#[derive(Debug, Clone)]
struct SessionView {
    profile: String,
    servers: BTreeSet<ServerName>,
}

/// A change of `mcp.toml` applied to the gateway.
#[derive(Debug)]
pub(crate) struct Applied {
    /// What the file holds now.
    pub(crate) fingerprint: ConfigFingerprint,
    /// What the gateway changed, sessions included.
    pub(crate) report: ReloadReport,
}

impl std::fmt::Debug for Mcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mcp")
            .field("paths", &self.paths)
            .field("default_profile", &self.default_profile)
            .finish_non_exhaustive()
    }
}

impl Mcp {
    /// Starts the gateway. Starts no server.
    ///
    /// The file is judged as a reload judges it (see [`Mcp::reload`]): a
    /// server whose program is not the approved one while an owner's rule
    /// (`rules_naming`) or stored secrets name it is held, not served. At the
    /// first start with approvals, every server of the file without one is
    /// approved as it is, once.
    pub(crate) async fn start(
        paths: McpPaths,
        default_profile: String,
        secret_prefix: Option<String>,
        outbound: Option<Arc<dyn navak_mcp::OutboundGate>>,
        masking: crate::secrets::Masking,
        store: navak_store::Store,
        rules_naming: &(dyn Fn(&ServerName) -> Vec<String> + Sync),
    ) -> Result<Arc<Self>, EngineError> {
        let runtime_dir = paths.runtime_dir.clone();
        let config_file = paths.config_file.clone();
        let (loaded, removed, on_disk) = tokio::task::spawn_blocking(move || {
            let removed = clear_client_files(&runtime_dir);
            let on_disk = navak_mcp::fingerprint_file(&config_file).ok();
            (navak_mcp::read_config_file(&config_file), removed, on_disk)
        })
        .await?;
        if removed > 0 {
            tracing::info!(removed, "removed MCP client files of an earlier engine");
        }
        let (mut config, mut fingerprint, mut config_error) = match loaded {
            Ok((config, fingerprint)) => (config, fingerprint, None),
            Err(err) => {
                tracing::error!(%err, "mcp.toml cannot be used; the gateway starts without servers");
                (
                    McpConfig::default(),
                    on_disk.unwrap_or_else(ConfigFingerprint::absent),
                    Some(err.to_string()),
                )
            }
        };
        let secrets = match secret_prefix {
            Some(prefix) => CredentialSecrets::with_prefix(prefix),
            None => CredentialSecrets::new(),
        };
        let approvals = crate::mcp_approval::Approvals::new(store);
        let mut held = Held::default();
        if config_error.is_none() {
            let judged = async {
                let migrate = !approvals.migrated().await?;
                judge(
                    &approvals,
                    &secrets,
                    &mut config,
                    None,
                    &Judging {
                        confirmed: &[],
                        rules_naming,
                        exempt: &[],
                        migrate,
                        mask: &masking,
                    },
                )
                .await
            }
            .await;
            match judged {
                Ok(servers) if servers.is_empty() => {}
                Ok(servers) => {
                    tracing::warn!(
                        held = servers.len(),
                        "MCP servers held until a confirmed reload"
                    );
                    held = Held {
                        servers,
                        file: Some(fingerprint.clone()),
                    };
                    // Changes from a client wait for the confirmation, as after a reload.
                    fingerprint = ConfigFingerprint::absent();
                }
                Err(err) => {
                    // Without the approvals no server can be judged: none is served.
                    tracing::error!(error = %err.message, "MCP servers cannot be checked; the gateway starts without servers");
                    config = McpConfig::default();
                    config_error = Some(err.message);
                }
            }
        }
        let mut options = GatewayOptions::new(new_token(), paths.catalog_dir.clone());
        options.call_log_dir = Some(paths.call_log_dir.clone());
        options.secrets = Arc::new(secrets.clone());
        // The gateway masks every value the engine knows and adds the ones it reads.
        options.known = masking.known().clone();
        if let Some(gate) = outbound {
            // Every `tools/call` is decided before it runs; see `mcp_outbox`.
            options.outbound = navak_mcp::OutboundOptions {
                enabled: true,
                gate,
                ..navak_mcp::OutboundOptions::default()
            };
        }
        let gateway = Gateway::start(config.clone(), options)
            .await
            .map_err(EngineError::Mcp)?;
        Ok(Arc::new_cyclic(|me| Self {
            connectors: connectors::Attempts::default(),
            me: me.clone(),
            gateway: Mutex::new(Some(Arc::new(gateway))),
            paths,
            default_profile,
            secrets,
            masking,
            config_error: Mutex::new(config_error),
            fingerprint: Mutex::new(fingerprint),
            edits: tokio::sync::Mutex::new(()),
            intended: Mutex::new(Intended {
                config,
                generation: 0,
            }),
            applying: tokio::sync::Mutex::new(0),
            applied: tokio::sync::watch::Sender::new(0),
            approvals,
            reserved: Mutex::new(HashMap::new()),
            bus: OnceLock::new(),
            views: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashSet::new()),
            latest: Mutex::new(HashMap::new()),
            held: Mutex::new(held),
        }))
    }

    /// The configuration last decided, newer than the gateway's while it is
    /// being applied.
    fn intended(&self) -> McpConfig {
        self.intended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .config
            .clone()
    }

    /// Decides `config` for the gateway; [`Mcp::apply`] brings it there.
    fn set_intended(&self, config: McpConfig) {
        let mut intended = self.intended.lock().unwrap_or_else(PoisonError::into_inner);
        intended.config = config;
        intended.generation += 1;
    }

    /// Brings the configuration decided last to the gateway. Outside the
    /// edits lock: a removed or changed server's running calls get up to the
    /// drain time to finish here. Applications run one at a time and always
    /// apply the newest decision, so the gateway never goes back to an older
    /// one; a change a newer application already took along reports nothing
    /// (that one's report has it).
    ///
    /// Runs as a task of its own: a caller that goes away (its client hung
    /// up) does not leave a decision unapplied, which a starting session
    /// would wait for.
    pub(crate) async fn apply(&self, fingerprint: ConfigFingerprint) -> Result<Applied, RpcError> {
        let me = self
            .me
            .upgrade()
            .ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "the MCP gateway has stopped"))?;
        tokio::spawn(async move { me.apply_now(fingerprint).await })
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?
    }

    async fn apply_now(&self, fingerprint: ConfigFingerprint) -> Result<Applied, RpcError> {
        let gateway = self.gateway()?;
        let mut applied = self.applying.lock().await;
        let (config, generation) = {
            let intended = self.intended.lock().unwrap_or_else(PoisonError::into_inner);
            (intended.config.clone(), intended.generation)
        };
        let report = if generation > *applied {
            let result = gateway.reload(config).await;
            // Settled either way: nobody waits for a generation that will not come.
            *applied = generation;
            self.applied.send_replace(generation);
            result.map_err(gateway_error)?
        } else {
            ReloadReport::default()
        };
        Ok(Applied {
            fingerprint,
            report,
        })
    }

    /// Waits until the gateway has the configuration of `generation` or a newer one.
    pub(crate) async fn applied_through(&self, generation: u64) {
        let mut applied = self.applied.subscribe();
        // The sender lives as long as `self`.
        let _ = applied.wait_for(|applied| *applied >= generation).await;
    }

    /// Waits until the gateway has every configuration decided so far.
    async fn caught_up(&self) {
        let generation = self
            .intended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .generation;
        self.applied_through(generation).await;
    }

    /// Checks `profile` and keeps it from being removed until the returned
    /// guard is dropped: for creating a session on it or moving one to it.
    /// Takes the edits lock for the check alone; the store write and any
    /// worktree or session work that follow run without it.
    pub(crate) async fn use_profile(&self, profile: &str) -> Result<ProfileUse<'_>, RpcError> {
        let _one_change = self.edits.lock().await;
        self.check_profile(profile)?;
        let generation = self
            .intended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .generation;
        *self
            .reserved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(profile.to_owned())
            .or_default() += 1;
        Ok(ProfileUse {
            mcp: self,
            profile: profile.to_owned(),
            generation,
        })
    }

    /// Whether a session is being created on, or moved to, `profile` now.
    pub(crate) fn profile_in_use(&self, profile: &str) -> bool {
        self.reserved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(profile)
    }

    /// Where `mcp.config.changed` and `mcp.session.view` go from now on.
    pub(crate) fn set_bus(&self, bus: EventBus) {
        let _ = self.bus.set(bus);
    }

    /// Announces `event` to the owner's subscribed connections.
    pub(crate) fn publish(&self, event: &Event) {
        if let Some(bus) = self.bus.get() {
            bus.publish(event);
        }
    }

    fn fingerprint(&self) -> ConfigFingerprint {
        self.fingerprint
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_fingerprint(&self, fingerprint: ConfigFingerprint) {
        *self
            .fingerprint
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = fingerprint;
    }

    fn config_error(&self) -> Option<String> {
        self.config_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The running gateway.
    pub(crate) fn gateway(&self) -> Result<Arc<Gateway>, RpcError> {
        self.gateway
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "the MCP gateway has stopped"))
    }

    fn set_config_error(&self, error: Option<String>) {
        *self
            .config_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = error;
    }

    /// Sends approved MCP calls of the outbox through the running gateway.
    pub(crate) fn sender(self: &Arc<Self>) -> Arc<dyn crate::mcp_outbox::McpSend> {
        Arc::new(GatewaySend(Arc::downgrade(self)))
    }

    /// Profile of new sessions that do not choose one.
    pub(crate) fn default_profile(&self) -> &str {
        &self.default_profile
    }

    /// Checks that `profile` exists in the configuration decided last.
    pub(crate) fn check_profile(&self, profile: &str) -> Result<(), RpcError> {
        self.gateway()?;
        self.intended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .config
            .profile_servers(profile)
            .map(|_| ())
            .map_err(|err| RpcError::bad_request(format!("unknown MCP profile: {err}")))
    }

    /// Subscribes to the gateway's events.
    pub(crate) fn subscribe(&self) -> Option<broadcast::Receiver<GatewayEvent>> {
        self.gateway().ok().map(|gateway| gateway.subscribe())
    }

    /// Stops every server, bounded; then the gateway is gone.
    pub(crate) async fn shutdown(&self) {
        let taken = self
            .gateway
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(gateway) = taken {
            gateway.shutdown(STOP_TIMEOUT).await;
            tracing::info!("MCP gateway stopped");
        }
    }

    // ----- protocol calls -----

    /// `mcp.status`: every server with its counters and, for a running stdio
    /// server, the memory of its process tree. The process list is read only
    /// when some server runs a process, so an idle gateway costs nothing here.
    pub(crate) async fn status(&self) -> Result<McpStatus, RpcError> {
        let gateway = self.gateway()?;
        let mut servers = gateway.status();
        let read_at = std::time::SystemTime::now();
        if servers.iter().any(|server| server.pid.is_some()) {
            // Tens of milliseconds of system calls: kept off the async workers.
            match tokio::task::spawn_blocking(navak_win::process::snapshot).await {
                Ok(Ok(snapshot)) => fill_memory(&mut servers, read_at, &snapshot),
                // The counters are still worth answering with; memory stays absent.
                Ok(Err(err)) => tracing::warn!(%err, "could not read the process list"),
                Err(err) => tracing::warn!(%err, "the process list task failed"),
            }
        }
        Ok(McpStatus {
            address: Some(format!("http://{}", gateway.addr())),
            servers,
            config_error: self
                .config_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            // Filled in by the caller, which knows the sessions.
            codex_unmanaged: Vec::new(),
        })
    }

    /// Every server as the gateway sees it now, without memory; empty once
    /// the gateway has stopped.
    pub(crate) fn servers(&self) -> Vec<ServerStatus> {
        self.gateway()
            .map(|gateway| gateway.status())
            .unwrap_or_default()
    }

    pub(crate) async fn restart(&self, server: &ServerName) -> Result<(), RpcError> {
        self.gateway()?
            .restart_server(server)
            .await
            .map_err(gateway_error)
    }

    pub(crate) async fn stop(&self, server: &ServerName) -> Result<(), RpcError> {
        self.gateway()?
            .stop_server(server)
            .await
            .map_err(gateway_error)
    }

    pub(crate) fn release(&self, server: &ServerName, client: &str) -> Result<bool, RpcError> {
        self.gateway()?
            .release(server, client)
            .map_err(gateway_error)
    }

    pub(crate) fn calls(
        &self,
        params: McpCalls,
    ) -> Result<Vec<navak_core::mcp::CallRecord>, RpcError> {
        let filter = CallFilter {
            server: params.server,
            client: params.client,
            failures_only: params.failures_only,
        };
        let limit = if params.limit == 0 {
            usize::MAX
        } else {
            params.limit as usize
        };
        Ok(self.gateway()?.calls(&filter, limit))
    }

    /// The lock every change of `mcp.toml` takes. A caller that checks
    /// something the change depends on (a profile no session uses) takes it
    /// first and calls [`Mcp::stage_edit`], then drops it and calls
    /// [`Mcp::apply`].
    pub(crate) async fn edits(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.edits.lock().await
    }

    /// Re-reads `mcp.toml` and applies it, a hand edit included. A broken file
    /// changes nothing and is reported both as the error and by `mcp.status`.
    ///
    /// A server whose program is not the one the owner approved for its name
    /// (see `mcp_approval`), enabled, while an owner's tool rule allows it by
    /// name (`rules_naming`) or secrets it lists are stored under its name, is
    /// held: it keeps the approved definition in effect, or is not served, and
    /// is listed in the summary's `held`. While anything is held, the file
    /// counts as not read: changes from a client are refused until a confirmed
    /// reload.
    ///
    /// `confirm` is the fingerprint of the file whose held servers the owner
    /// saw (`base`): refused with `changed` if the file is another one now;
    /// otherwise the servers held for that file are approved, and only those.
    pub(crate) async fn reload(
        &self,
        confirm: Option<String>,
        rules_naming: &(dyn Fn(&ServerName) -> Vec<String> + Sync),
    ) -> Result<(Applied, Vec<McpHeldServer>), RpcError> {
        let one_change = self.edits.lock().await;
        let path = self.paths.config_file.clone();
        let loaded = tokio::task::spawn_blocking(move || navak_mcp::read_config_file(&path))
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?;
        let (config, fingerprint) = match loaded {
            Ok(loaded) => loaded,
            Err(err) => {
                let message = err.to_string();
                self.set_config_error(Some(message.clone()));
                return Err(RpcError::bad_request(message));
            }
        };
        let confirmed: Vec<ServerName> = match confirm {
            None => Vec::new(),
            Some(base) if base != fingerprint.as_str() => {
                return Err(RpcError::new(
                    ErrorCode::Changed,
                    "mcp.toml changed since the held servers were listed; run `navak mcp reload` \
                     again and confirm what it lists then",
                ));
            }
            Some(_) => {
                let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
                if held.file.as_ref() == Some(&fingerprint) {
                    held.servers
                        .iter()
                        .map(|server| server.server.clone())
                        .collect()
                } else {
                    Vec::new()
                }
            }
        };
        let held = self
            .stage_file(config, fingerprint.clone(), &confirmed, rules_naming, &[])
            .await?;
        drop(one_change);
        Ok((self.apply(fingerprint).await?, held))
    }

    /// Decides a configuration read from the file, holding servers as
    /// [`Mcp::reload`] says; the caller holds the edits lock and applies it
    /// after dropping the lock. `exempt` are secrets this change stored itself.
    async fn stage_file(
        &self,
        mut config: McpConfig,
        fingerprint: ConfigFingerprint,
        confirmed: &[ServerName],
        rules_naming: &(dyn Fn(&ServerName) -> Vec<String> + Sync),
        exempt: &[(ServerName, String)],
    ) -> Result<Vec<McpHeldServer>, RpcError> {
        self.gateway()?;
        let current = self.intended();
        let held = judge(
            &self.approvals,
            &self.secrets,
            &mut config,
            Some(&current),
            &Judging {
                confirmed,
                rules_naming,
                exempt,
                migrate: false,
                mask: &self.masking,
            },
        )
        .await?;
        config
            .validate()
            .map_err(|err| RpcError::bad_request(format!("mcp.toml cannot be used: {err}")))?;
        self.set_intended(config);
        self.set_config_error(None);
        if held.is_empty() {
            self.set_fingerprint(fingerprint.clone());
        } else {
            tracing::warn!(
                held = held.len(),
                "MCP servers held until a confirmed reload"
            );
        }
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = Held {
            servers: held.clone(),
            file: (!held.is_empty()).then_some(fingerprint),
        };
        Ok(held)
    }

    /// `mcp.config`: the file as decided last, values masked.
    pub(crate) fn config_view(&self) -> Result<McpConfigView, RpcError> {
        let gateway = self.gateway()?;
        let mut config = self.intended();
        for spec in &mut config.servers {
            mask_spec(spec, |text| gateway.mask_text(text));
        }
        let (held, held_file) = {
            let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            (held.servers.clone(), held.file.clone())
        };
        Ok(McpConfigView {
            servers: config.servers,
            profiles: config.profiles,
            default_profile: self.default_profile.clone(),
            fingerprint: held_file.unwrap_or_else(|| self.fingerprint()).to_string(),
            config_error: self.config_error(),
            held,
        })
    }

    /// Changes `mcp.toml` by one edit and applies it; takes the edits lock
    /// for the change and drops it before the gateway applies it.
    pub(crate) async fn edit(
        &self,
        edit: ConfigEdit,
        options: EditOptions,
    ) -> Result<Applied, RpcError> {
        let guard = self.edits.lock().await;
        let fingerprint = self.stage_edit(&guard, edit, options).await?;
        drop(guard);
        self.apply(fingerprint).await
    }

    /// Writes one edit under a lock the caller took with [`Mcp::edits`] and
    /// decides the result; the caller drops the lock and calls [`Mcp::apply`].
    /// Returns the file's new fingerprint.
    ///
    /// Refused, with nothing written and no secret changed, while the file
    /// cannot be used, when it was edited by hand since the engine read it,
    /// when `base` names another version of it, when the edit itself is not
    /// accepted, and when a server's program is not the one the owner
    /// approved for its name while owner's rules allow its name or secrets it
    /// lists are stored under its name, unless the options say to keep them.
    /// The file is written first, then the secrets; a secret the store
    /// refuses puts back the file and the secrets already replaced. An added
    /// or updated server's program is approved; removing a server deletes its
    /// stored secrets and its approval.
    pub(crate) async fn stage_edit(
        &self,
        _guard: &tokio::sync::MutexGuard<'_, ()>,
        edit: ConfigEdit,
        options: EditOptions,
    ) -> Result<ConfigFingerprint, RpcError> {
        self.gateway()?;
        if let Some(error) = self.config_error() {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "mcp.toml cannot be used ({error}); fix it by hand and run `navak mcp reload` \
                     before changing it from here"
                ),
            ));
        }
        let listed: Vec<String> = match &edit {
            ConfigEdit::AddServer(spec) | ConfigEdit::UpdateServer(spec) => secret_names(spec),
            _ => Vec::new(),
        };
        for secret in &options.secrets {
            check_secret_name(&secret.name)?;
            if !listed.iter().any(|name| name == &secret.name) {
                return Err(RpcError::bad_request(format!(
                    "secret {} is not listed in the server's secret_env or secret_headers",
                    secret.name
                )));
            }
        }
        let (approve, forget) = match &edit {
            ConfigEdit::AddServer(spec) | ConfigEdit::UpdateServer(spec) => (
                vec![(spec.name.clone(), navak_mcp::program_fingerprint(spec))],
                Vec::new(),
            ),
            ConfigEdit::RemoveServer(name) => (Vec::new(), vec![name.clone()]),
            _ => (Vec::new(), Vec::new()),
        };
        let approved = match approve.first() {
            Some((server, _)) => self.approvals.read(vec![server.clone()]).await?,
            None => HashMap::new(),
        };
        let approved = approved.into_values().next();
        let remembered = self.fingerprint();
        let path = self.paths.config_file.clone();
        let store = self.secrets.clone();
        let known = self.masking.known().clone();
        let (config, fingerprint) = tokio::task::spawn_blocking(move || {
            edit_blocking(
                &path,
                &remembered,
                &edit,
                options,
                &store,
                approved.as_deref(),
                &known,
            )
        })
        .await
        .map_err(|err| RpcError::internal(err.to_string()))??;
        self.set_fingerprint(fingerprint.clone());
        if let Err(err) = self.approvals.write(approve, forget).await {
            // Not approved means held at the next reload if anything names it: safe.
            tracing::warn!(error = %err.message, "could not record the approved MCP program");
        }
        self.set_intended(config);
        Ok(fingerprint)
    }

    /// Moves the running process of `session`, if any, to `profile`.
    pub(crate) async fn set_session_profile(
        &self,
        session: &str,
        profile: &str,
    ) -> Result<Vec<ClientChange>, RpcError> {
        self.gateway()?
            .set_client_profile(session, profile)
            .await
            .map_err(gateway_error)
    }

    /// Records what a running session may reach now, and whether its process
    /// waits to be replaced; returns the view to announce.
    pub(crate) fn update_view(
        &self,
        change: &ClientChange,
        restart_pending: bool,
    ) -> McpSessionView {
        let servers: BTreeSet<ServerName> = change.servers.iter().cloned().collect();
        self.views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                change.client.clone(),
                SessionView {
                    profile: change.profile.clone(),
                    servers: servers.clone(),
                },
            );
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if restart_pending {
            pending.insert(change.client.clone());
        }
        McpSessionView {
            session_id: navak_core::model::SessionId(change.client.clone()),
            profile: change.profile.clone(),
            servers: servers.into_iter().collect(),
            restart_pending: pending.contains(&change.client),
        }
    }

    /// `mcp.sessions`.
    pub(crate) fn session_views(&self) -> Vec<McpSessionView> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut views: Vec<McpSessionView> = self
            .views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(client, view)| McpSessionView {
                session_id: navak_core::model::SessionId(client.clone()),
                profile: view.profile.clone(),
                servers: view.servers.iter().cloned().collect(),
                restart_pending: pending.contains(client),
            })
            .collect();
        views.sort_by(|a, b| a.session_id.as_str().cmp(b.session_id.as_str()));
        views
    }

    /// Whether a change of credential `grant` still concerns the newest
    /// process of `client`: a process started after the change got its
    /// servers from the new configuration.
    pub(crate) fn is_latest(&self, client: &str, grant: navak_mcp::GrantId) -> bool {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(client)
            .is_none_or(|latest| *latest <= grant)
    }

    /// The session is deleted: nothing of it is kept here or in the gateway.
    pub(crate) fn forget_session(&self, client: &str) {
        self.views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(client);
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(client);
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(client);
        if let Ok(gateway) = self.gateway() {
            gateway.forget_client(client);
        }
    }

    /// Credential `grant` of `client` was just issued: the newest one of the
    /// session. Called by the gateway while it issues the credential, before
    /// a reload or profile switch can report a change of it.
    fn note_latest(&self, client: &str, grant: navak_mcp::GrantId) {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(client.to_owned(), grant);
    }

    /// A process of `client` got its servers.
    fn view_attached(&self, client: &str, profile: &str, servers: Vec<String>) {
        let servers: BTreeSet<ServerName> = servers
            .into_iter()
            .filter_map(|name| ServerName::new(name).ok())
            .collect();
        self.views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                client.to_owned(),
                SessionView {
                    profile: profile.to_owned(),
                    servers: servers.clone(),
                },
            );
        let was_pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(client);
        if was_pending {
            // The replacement the session waited for runs now.
            self.publish(&Event::McpSessionView(McpSessionView {
                session_id: navak_core::model::SessionId(client.to_owned()),
                profile: profile.to_owned(),
                servers: servers.into_iter().collect(),
                restart_pending: false,
            }));
        }
    }

    /// The process of `client` is gone.
    fn view_detached(&self, client: &str) {
        self.views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(client);
    }

    pub(crate) fn profiles(&self) -> Result<McpProfiles, RpcError> {
        self.gateway()?;
        let config = self.intended();
        let all = Profile {
            name: ALL_PROFILE.to_owned(),
            servers: config
                .servers
                .iter()
                .filter(|spec| spec.enabled && !spec.named_profiles_only)
                .map(|spec| spec.name.clone())
                .collect(),
        };
        Ok(McpProfiles {
            default_profile: self.default_profile.clone(),
            profiles: std::iter::once(all).chain(config.profiles).collect(),
        })
    }

    /// Plans (and unless `dry_run` applies) an import. The summary carries
    /// names only.
    pub(crate) async fn import(
        &self,
        params: McpImport,
        rules_naming: &(dyn Fn(&ServerName) -> Vec<String> + Sync),
    ) -> Result<(McpImportSummary, Option<(Applied, Vec<McpHeldServer>)>), RpcError> {
        if params.claude_code {
            return self.import_claude(params, rules_naming).await;
        }
        let one_change = self.edits.lock().await;
        let path = self.paths.config_file.clone();
        let secrets = self.secrets.clone();
        let dry_run = params.dry_run;
        let known = self.masking.known().clone();
        let (summary, new_config) =
            tokio::task::spawn_blocking(move || import_blocking(&params, &path, &secrets, &known))
                .await
                .map_err(|err| RpcError::internal(err.to_string()))??;
        if let Some(config) = new_config {
            let path = self.paths.config_file.clone();
            let fingerprint =
                tokio::task::spawn_blocking(move || navak_mcp::fingerprint_file(&path))
                    .await
                    .map_err(|err| RpcError::internal(err.to_string()))?
                    .map_err(|err| RpcError::internal(err.to_string()))?;
            // The secrets this import stored are the new servers' own; any other secret or
            // rule that names a new server holds it, as a reload does.
            let exempt: Vec<(ServerName, String)> = summary
                .secrets
                .iter()
                .map(|secret| (secret.server.clone(), secret.name.clone()))
                .collect();
            let held = self
                .stage_file(config, fingerprint.clone(), &[], rules_naming, &exempt)
                .await?;
            drop(one_change);
            let applied = (self.apply(fingerprint).await?, held);
            tracing::info!(
                found = summary.found.len(),
                added = summary.added.len(),
                secrets = summary.secrets.len(),
                warnings = summary.warnings.len(),
                "MCP import"
            );
            return Ok((summary, Some(applied)));
        }
        tracing::info!(
            dry_run,
            found = summary.found.len(),
            added = summary.added.len(),
            secrets = summary.secrets.len(),
            warnings = summary.warnings.len(),
            "MCP import"
        );
        Ok((summary, None))
    }

    /// `mcp.import` with `claude_code`: the servers Claude Code runs, with
    /// their scopes. Apply the same approval checks as a regular import.
    async fn import_claude(
        &self,
        params: McpImport,
        rules_naming: &(dyn Fn(&ServerName) -> Vec<String> + Sync),
    ) -> Result<(McpImportSummary, Option<(Applied, Vec<McpHeldServer>)>), RpcError> {
        if !params.dry_run
            && let Some(error) = self.config_error()
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "mcp.toml cannot be used ({error}); fix it by hand and run `navak mcp reload` \
                     before importing"
                ),
            ));
        }
        let one_change = self.edits.lock().await;
        let path = self.paths.config_file.clone();
        let store = self.secrets.clone();
        let remembered = self.fingerprint();
        let default_profile = self.default_profile.clone();
        let known = self.masking.known().clone();
        let (summary, written) = tokio::task::spawn_blocking(move || {
            crate::mcp_claude_import::run(
                &params,
                &path,
                &remembered,
                &store,
                &default_profile,
                &known,
            )
        })
        .await
        .map_err(|err| RpcError::internal(err.to_string()))??;
        tracing::info!(
            dry_run = summary.dry_run,
            servers = summary.servers.len(),
            added = summary.added.len(),
            not_imported = summary.not_imported.len(),
            secrets = summary.secrets.len(),
            "MCP import from Claude Code"
        );
        let Some((config, fingerprint)) = written else {
            return Ok((summary, None));
        };
        let own_secrets: Vec<_> = summary
            .secrets
            .iter()
            .map(|secret| (secret.server.clone(), secret.name.clone()))
            .collect();
        let held = self
            .stage_file(config, fingerprint.clone(), &[], rules_naming, &own_secrets)
            .await?;
        drop(one_change);
        let applied = (self.apply(fingerprint).await?, held);
        Ok((summary, Some(applied)))
    }

    pub(crate) async fn secret_set(
        &self,
        server: ServerName,
        name: String,
        value: SecretValue,
        confirm: bool,
    ) -> Result<(), RpcError> {
        check_secret_name(&name)?;
        let secrets = self.secrets.clone();
        let secret = Secret::from(value.into_inner());
        // Masked from now on even if the store refuses it: the owner meant it as a secret.
        if let Some(text) = secret.expose_str() {
            self.masking.learn(text);
        }
        // An edit checks the stored secrets and then writes: one stored in between
        // would skip its question.
        let _one_change = self.edits.lock().await;
        // A program approved automatically was never looked at by the owner: a
        // secret for it is the moment to ask, or the secret goes to whatever
        // program a hand edit gave the name before anyone named it.
        let spec = self
            .intended()
            .servers
            .into_iter()
            .find(|spec| spec.name == server);
        if let Some(spec) = spec
            && self.approvals.is_automatic(&server).await?
        {
            if !confirm {
                return Err(RpcError::new(
                    ErrorCode::ConfirmationRequired,
                    format!(
                        "server {server} runs a program nobody confirmed: {}; confirm it to \
                         store the secret for it",
                        program_text(&spec, &self.masking)
                    ),
                ));
            }
            self.approvals
                .write(
                    vec![(server.clone(), navak_mcp::program_fingerprint(&spec))],
                    Vec::new(),
                )
                .await?;
        }
        tokio::task::spawn_blocking(move || secrets.set(&server, &name, &secret))
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?
            .map_err(|err| RpcError::internal(format!("could not store the secret: {err}")))
    }

    pub(crate) async fn secret_remove(
        &self,
        server: ServerName,
        name: String,
    ) -> Result<bool, RpcError> {
        let secrets = self.secrets.clone();
        let _one_change = self.edits.lock().await;
        tokio::task::spawn_blocking(move || secrets.remove(&server, &name))
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?
            .map_err(|err| RpcError::internal(format!("could not delete the secret: {err}")))
    }

    pub(crate) async fn secret_list(
        &self,
        server: Option<ServerName>,
    ) -> Result<Vec<McpSecretName>, RpcError> {
        let secrets = self.secrets.clone();
        let names = tokio::task::spawn_blocking(move || secrets.list_names(server.as_ref()))
            .await
            .map_err(|err| RpcError::internal(err.to_string()))?
            .map_err(|err| RpcError::internal(format!("could not list the secrets: {err}")))?;
        Ok(names
            .into_iter()
            .map(|(server, name)| McpSecretName { server, name })
            .collect())
    }
}

/// Reads the sources and `mcp.toml`, and writes both stores unless `dry_run`.
/// Returns the summary and, after a write, the configuration to apply.
fn import_blocking(
    params: &McpImport,
    config_file: &Path,
    secrets: &dyn navak_mcp::SecretSink,
    known: &navak_redact::SharedKnown,
) -> Result<(McpImportSummary, Option<McpConfig>), RpcError> {
    let defaults = ImportSources::user_defaults();
    let sources = ImportSources {
        claude_json: params
            .claude_json
            .as_ref()
            .map(PathBuf::from)
            .or(defaults.claude_json),
        mcp_json: params.mcp_json.iter().map(PathBuf::from).collect(),
        mcp_proxy: params.mcp_proxy.as_ref().map(PathBuf::from),
    };
    let plan = navak_mcp::import_from_files(&sources)
        .map_err(|err| RpcError::bad_request(err.to_string()))?;
    let mut config = navak_mcp::load_config(config_file).map_err(|err| {
        RpcError::bad_request(format!("mcp.toml must be fixed before an import: {err}"))
    })?;
    let found: Vec<ServerName> = plan.servers.iter().map(|spec| spec.name.clone()).collect();
    let (added, skipped): (Vec<ServerName>, Vec<ServerName>) = found
        .iter()
        .cloned()
        .partition(|name| !config.servers.iter().any(|spec| spec.name == *name));
    let secret_names: Vec<McpSecretName> = plan
        .secrets
        .iter()
        .filter(|secret| added.contains(&secret.server))
        .map(|secret| McpSecretName {
            server: secret.server.clone(),
            name: secret.name.clone(),
        })
        .collect();
    let warnings = plan.warnings.clone();
    let summary = McpImportSummary {
        dry_run: params.dry_run,
        found,
        added,
        skipped,
        secrets: secret_names,
        warnings,
        ..McpImportSummary::default()
    };
    if params.dry_run {
        return Ok((summary, None));
    }
    crate::secrets::add_all(
        known,
        plan.secrets
            .iter()
            .filter(|item| summary.added.contains(&item.server))
            .map(|item| &item.value),
    );
    navak_mcp::apply_import(plan, &mut config, secrets).map_err(|err| {
        RpcError::internal(
            known
                .current()
                .redact(&err.to_string(), navak_redact::Lang::En)
                .text,
        )
    })?;
    navak_mcp::save_config(config_file, &config)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    Ok((summary, Some(config)))
}

/// What a client sent with a change of `mcp.toml`, and what the engine knows
/// about it from elsewhere.
#[derive(Debug, Default)]
pub(crate) struct EditOptions {
    /// The fingerprint the change was made against.
    pub(crate) base: Option<String>,
    /// Secret values to store for the server of the change.
    pub(crate) secrets: Vec<McpSecretInput>,
    /// Keep the owner's rules that allow the server by name for a new program.
    pub(crate) keep_rules: bool,
    /// Let stored secrets go to a new program.
    pub(crate) keep_secrets: bool,
    /// Ids of the owner's rules that allow the server of the change by name.
    pub(crate) rules_naming: Vec<String>,
}

/// How [`judge`] treats a configuration.
struct Judging<'a> {
    /// Servers the owner confirmed: approved as they are.
    confirmed: &'a [ServerName],
    /// Ids of the owner's tool rules that allow a server by name.
    rules_naming: &'a (dyn Fn(&ServerName) -> Vec<String> + Sync),
    /// Secrets the change stored itself, for its own new servers.
    exempt: &'a [(ServerName, String)],
    /// The one-time approval of servers that have none yet.
    migrate: bool,
    /// Masks known secret values in the programs a held server shows.
    mask: &'a crate::secrets::Masking,
}

/// Holds, in `config`, every enabled server whose program is not the one
/// approved for its name while an owner's rule allows the name or secrets
/// its definition lists are stored under it: it keeps `current`'s definition
/// if that one is the approved program, or is not served. Approves the
/// programs of the other enabled servers (nothing names them, or the owner
/// confirmed them), and with `migrate` every server that has no approval
/// yet. A disabled server is not approved: enabling it is judged again.
/// Returns the held servers.
async fn judge(
    approvals: &crate::mcp_approval::Approvals,
    secrets: &CredentialSecrets,
    config: &mut McpConfig,
    current: Option<&McpConfig>,
    how: &Judging<'_>,
) -> Result<Vec<McpHeldServer>, RpcError> {
    let names = config
        .servers
        .iter()
        .map(|spec| spec.name.clone())
        .collect();
    let approved = approvals.read(names).await?;
    let mut held = Vec::new();
    let mut approve = Vec::new();
    let mut confirmed = Vec::new();
    for spec in &mut config.servers {
        let program = navak_mcp::program_fingerprint(spec);
        let known = approved.get(&spec.name);
        if known == Some(&program) {
            continue;
        }
        // Approved before the fingerprint covered the files the server runs, with the same
        // setup: the files as they are now take the approval over, whoever gave it.
        if let Some(old) = known
            && navak_mcp::is_setup_only_fingerprint_of(old, spec)
        {
            if approvals.is_automatic(&spec.name).await? {
                approve.push((spec.name.clone(), program));
            } else {
                confirmed.push((spec.name.clone(), program));
            }
            continue;
        }
        if how.migrate && known.is_none() {
            approve.push((spec.name.clone(), program));
            continue;
        }
        if !spec.enabled {
            continue;
        }
        if how.confirmed.contains(&spec.name) {
            confirmed.push((spec.name.clone(), program));
            continue;
        }
        {
            let rules = (how.rules_naming)(&spec.name);
            let listed = secret_names(spec);
            let stored: Vec<String> = stored_secret_names(secrets, &spec.name)
                .await?
                .into_iter()
                .filter(|name| listed.contains(name))
                .filter(|name| !how.exempt.contains(&(spec.name.clone(), name.clone())))
                .collect();
            if !(rules.is_empty() && stored.is_empty()) {
                let approved_old = current
                    .and_then(|current| current.servers.iter().find(|old| old.name == spec.name))
                    .filter(|old| known == Some(&navak_mcp::program_fingerprint(old)))
                    .cloned();
                let server = spec.name.clone();
                let mut new_program = program_text(spec, how.mask);
                if known.is_some_and(|old| old.split('+').next() == program.split('+').next()) {
                    // The same command line: what changed is a file it runs.
                    new_program.push_str(
                        "  [the program or a script it runs changed since it was approved]",
                    );
                }
                let new_program = Some(new_program);
                let old_program = approved_old.as_ref().map(|old| program_text(old, how.mask));
                match approved_old {
                    Some(old) => *spec = old,
                    None => spec.enabled = false,
                }
                held.push(McpHeldServer {
                    server,
                    rules,
                    secrets: stored,
                    old_program,
                    new_program,
                });
                continue;
            }
        }
        approve.push((spec.name.clone(), program));
    }
    let recorded = if how.migrate {
        if !approve.is_empty() {
            tracing::info!(
                servers = approve.len(),
                "MCP servers approved as they are at the first start with approvals"
            );
        }
        approvals.migrate(approve).await
    } else {
        approvals.write_automatic(approve).await
    };
    let recorded = match recorded {
        Ok(()) => approvals.write(confirmed, Vec::new()).await,
        Err(err) => Err(err),
    };
    if let Err(err) = recorded {
        // Not approved means held at the next reload if anything names it: safe.
        tracing::warn!(error = %err.message, "could not record the approved MCP programs");
    }
    Ok(held)
}

/// Names of the secrets stored for `server`.
async fn stored_secret_names(
    secrets: &CredentialSecrets,
    server: &ServerName,
) -> Result<Vec<String>, RpcError> {
    let store = secrets.clone();
    let server = server.clone();
    let names = tokio::task::spawn_blocking(move || store.list_names(Some(&server)))
        .await
        .map_err(|err| RpcError::internal(err.to_string()))?
        .map_err(|err| RpcError::internal(format!("could not list the secrets: {err}")))?;
    Ok(names.into_iter().map(|(_, name)| name).collect())
}

/// The blocking part of [`Mcp::stage_edit`]: read, check, write the file,
/// then the secrets. `approved` is the program approved for the name of the
/// server the edit adds or updates. Returns the configuration written, the
/// file's new fingerprint.
fn edit_blocking(
    path: &Path,
    remembered: &ConfigFingerprint,
    edit: &ConfigEdit,
    options: EditOptions,
    store: &CredentialSecrets,
    approved: Option<&str>,
    known: &navak_redact::SharedKnown,
) -> Result<(McpConfig, ConfigFingerprint), RpcError> {
    use navak_mcp::SecretSource as _;
    let (mut config, on_disk) = navak_mcp::read_config_file(path).map_err(|err| {
        RpcError::new(
            ErrorCode::Conflict,
            format!("mcp.toml cannot be used ({err}); fix it by hand and run `navak mcp reload`"),
        )
    })?;
    if on_disk != *remembered {
        // Edited by hand since the engine read it (or a reload held servers):
        // that edit is not in effect and would be overwritten.
        return Err(gateway_error(navak_mcp::Error::FileChanged(
            path.to_path_buf(),
        )));
    }
    if let Some(base) = &options.base
        && base != on_disk.as_str()
    {
        return Err(RpcError::new(
            ErrorCode::Changed,
            "mcp.toml changed since this change was prepared; read it again (`mcp.config`) and \
             repeat the change",
        ));
    }
    let server = match edit {
        ConfigEdit::AddServer(spec) | ConfigEdit::UpdateServer(spec) => Some(spec.name.clone()),
        ConfigEdit::RemoveServer(name) => Some(name.clone()),
        _ => None,
    };
    let unreadable = |err: navak_win::Error| {
        RpcError::internal(format!(
            "could not read the secret store: {err}; nothing was changed"
        ))
    };
    if let ConfigEdit::AddServer(spec) | ConfigEdit::UpdateServer(spec) = edit {
        // Against the approved program, not the file's previous definition: a
        // hand edit that was applied while nothing named the server, or that
        // left it disabled, approved nothing.
        if approved != Some(navak_mcp::program_fingerprint(spec).as_str()) {
            let listed = secret_names(spec);
            if !options.keep_rules && !options.rules_naming.is_empty() {
                return Err(RpcError::new(
                    ErrorCode::ConfirmationRequired,
                    format!(
                        "tool rule(s) {} allow MCP server {} by name and would apply to the \
                         program this change gives it; delete them (`rules.delete`) or repeat \
                         the change with keep_rules to keep them",
                        options.rules_naming.join(", "),
                        spec.name
                    ),
                ));
            }
            let left: Vec<String> = store
                .list_names(Some(&spec.name))
                .map_err(unreadable)?
                .into_iter()
                .map(|(_, name)| name)
                // Only what the new definition passes to its program.
                .filter(|name| listed.contains(name))
                .filter(|name| !options.secrets.iter().any(|given| &given.name == name))
                .collect();
            if !options.keep_secrets && !left.is_empty() {
                return Err(RpcError::new(
                    ErrorCode::ConfirmationRequired,
                    format!(
                        "secret(s) {} are stored for MCP server {} and would go to the program \
                         this change gives it; send new values, delete them \
                         (`mcp.secret.remove`) or repeat the change with keep_secrets to keep \
                         them",
                        left.join(", "),
                        spec.name
                    ),
                ));
            }
        }
    }
    navak_mcp::apply_edit(&mut config, edit).map_err(gateway_error)?;
    // What the secrets were, to put back if the store refuses one of them.
    let mut olds = Vec::new();
    if let Some(server) = &server {
        for secret in &options.secrets {
            let old = store.get(server, &secret.name).map_err(|err| {
                RpcError::internal(format!(
                    "could not read the secret store: {err}; nothing was changed"
                ))
            })?;
            olds.push((secret.name.clone(), old));
        }
    }
    let fingerprint =
        navak_mcp::write_config_file(path, &config, &on_disk).map_err(gateway_error)?;
    if let Some(server) = &server {
        // A rollback does not undo a value that another reader may have seen.
        // Values larger than the store's hard limit can never be published by it.
        if !options.secrets.is_empty() {
            known.add(
                options
                    .secrets
                    .iter()
                    .map(|s| s.value.expose())
                    .filter(|value| value.len() <= navak_win::credential::MAX_SECRET_LEN),
            );
        }
        for (index, secret) in options.secrets.into_iter().enumerate() {
            let value = Secret::from(secret.value.into_inner());
            if let Err(err) = store.set(server, &secret.name, &value) {
                let put_back = put_back(path, &on_disk, store, server, &olds[..index]);
                return Err(RpcError::internal(if put_back {
                    format!(
                        "could not store secret {} of server {server}: {err}; nothing was changed",
                        secret.name
                    )
                } else {
                    format!(
                        "could not store secret {} of server {server}: {err}; putting back \
                         mcp.toml and the secrets stored before it failed too: check \
                         `navak mcp config` and `navak mcp secret ls` (the previous file is \
                         mcp.toml.bak)",
                        secret.name
                    )
                }));
            }
        }
    }
    if let (ConfigEdit::RemoveServer(name), Some(server)) = (edit, &server) {
        // A later server of the same name must not inherit them.
        match store.list_names(Some(server)) {
            Ok(names) => {
                for (_, secret) in names {
                    if let Err(err) = store.remove(server, &secret) {
                        tracing::warn!(server = %name, secret, %err, "could not delete a secret of a removed MCP server");
                    }
                }
            }
            Err(err) => {
                tracing::warn!(server = %name, %err, "could not list the secrets of a removed MCP server");
            }
        }
    }
    Ok((config, fingerprint))
}

/// Undoes a written change whose secrets the store refused: the file from its
/// backup (its bytes, so the remembered fingerprint holds again) and the
/// secrets already replaced. Returns whether everything was put back.
fn put_back(
    path: &Path,
    on_disk: &ConfigFingerprint,
    store: &CredentialSecrets,
    server: &ServerName,
    olds: &[(String, Option<Secret>)],
) -> bool {
    let mut whole = true;
    for (name, old) in olds {
        let undone = match old {
            Some(old) => store.set(server, name, old).is_ok(),
            None => store.remove(server, name).is_ok(),
        };
        whole &= undone;
    }
    let file = if *on_disk == ConfigFingerprint::absent() {
        std::fs::remove_file(path).is_ok()
    } else {
        // Renamed over it like any write: a crash never leaves half a file.
        navak_mcp::restore_backup(path).is_ok()
    };
    whole && file
}

/// The secret names a definition lists.
fn secret_names(spec: &ServerSpec) -> Vec<String> {
    match &spec.transport {
        navak_core::mcp::Transport::Stdio { secret_env, .. } => secret_env.clone(),
        navak_core::mcp::Transport::Http { secret_headers, .. } => secret_headers.clone(),
    }
}

/// Masks every free-text value of a definition that could hold a secret the
/// engine knows: a value is shown, never a credential.
fn mask_spec(spec: &mut ServerSpec, mask: impl Fn(&str) -> String) {
    match &mut spec.transport {
        navak_core::mcp::Transport::Stdio {
            command, args, env, ..
        } => {
            *command = mask(command);
            for arg in args.iter_mut() {
                *arg = mask(arg);
            }
            for value in env.values_mut() {
                *value = mask(value);
            }
        }
        navak_core::mcp::Transport::Http { url, headers, .. } => {
            *url = mask(url);
            for value in headers.values_mut() {
                *value = mask(value);
            }
        }
    }
}

/// The program a definition runs, for a person to judge: the command and its
/// arguments, or the URL, known secret values masked.
fn program_text(spec: &ServerSpec, masking: &crate::secrets::Masking) -> String {
    let text = match &spec.transport {
        navak_core::mcp::Transport::Stdio { command, args, .. } => {
            let mut words = vec![command.clone()];
            words.extend(args.iter().cloned());
            words.join(" ")
        }
        navak_core::mcp::Transport::Http { url, .. } => url.clone(),
    };
    let mut text = masking.mask(&text);
    if navak_mcp::fetches_at_start(spec) {
        // The files Navak pins are on disk; a package fetched at start is not.
        text.push_str(
            "  [fetches its package at start: Navak cannot check what that package runs]",
        );
    }
    text
}

/// Secret names become credential names and environment variable or header
/// names; separators and control characters have no place in them.
fn check_secret_name(name: &str) -> Result<(), RpcError> {
    if name.is_empty()
        || name.len() > 128
        || name
            .chars()
            .any(|c| c == '/' || c == '\\' || c == '=' || c.is_control() || c.is_whitespace())
    {
        return Err(RpcError::bad_request(format!(
            "{name:?} is not a valid secret name (an environment variable or header name)"
        )));
    }
    Ok(())
}

/// The protocol error for a gateway failure.
/// Sets the memory of every server that runs a process found in `snapshot`.
/// `read_at` is when `servers` was read, before the snapshot: a process
/// younger than that only reuses the pid of a server that has ended.
pub(crate) fn fill_memory(
    servers: &mut [ServerStatus],
    read_at: std::time::SystemTime,
    snapshot: &navak_win::process::Snapshot,
) {
    for server in servers {
        server.memory = server
            .pid
            .map(|pid| snapshot.tree_created_by(pid, read_at))
            .filter(|tree| !tree.is_empty())
            .map(|tree| ResourceTotals::of(&tree));
    }
}

/// The process tree of every server that runs a process found in `snapshot`;
/// `read_at` as in [`fill_memory`].
pub(crate) fn server_trees(
    servers: &[ServerStatus],
    read_at: std::time::SystemTime,
    snapshot: &navak_win::process::Snapshot,
) -> Vec<McpServerResources> {
    servers
        .iter()
        .filter_map(|server| {
            let processes = snapshot.tree_created_by(server.pid?, read_at);
            (!processes.is_empty()).then(|| McpServerResources {
                server: server.name.clone(),
                processes,
            })
        })
        .collect()
}

fn gateway_error(err: navak_mcp::Error) -> RpcError {
    use navak_mcp::Error as E;
    let code = match &err {
        E::UnknownServer(_) | E::Removed(_) => ErrorCode::NotFound,
        E::Config(navak_core::mcp::ConfigError::UnknownProfile(_)) => ErrorCode::NotFound,
        E::Config(_) | E::InvalidConfig(_) | E::Edit(_) => ErrorCode::BadRequest,
        E::EditConflict(_) => ErrorCode::Conflict,
        E::FileChanged(_) => ErrorCode::Changed,
        // The server itself would not start or answer: not Navak's failure.
        E::Spawn { .. }
        | E::Connect { .. }
        | E::ConnectTimeout(_)
        | E::MissingSecret { .. }
        | E::Secret { .. }
        | E::InvalidHeader(_)
        | E::Job(_)
        | E::Backoff { .. }
        | E::Upstream { .. }
        | E::Reloading(_)
        | E::ShuttingDown => ErrorCode::Unavailable,
        _ => ErrorCode::Internal,
    };
    RpcError::new(code, err.to_string())
}

/// A fresh engine token or key: 244 random bits from the operating
/// system's generator, as 64 hex digits. Two v4 UUIDs: `uuid` draws them
/// from `getrandom`, and all their bits but version and variant are random.
pub(crate) fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Deletes client files left in `dir` by an engine that did not stop
/// cleanly. Returns how many went.
fn clear_client_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(CLIENT_FILE_PREFIX) && name.ends_with(".json")
        })
        .filter(|entry| std::fs::remove_file(entry.path()).is_ok())
        .count()
}

/// Gives each session process its profile's servers through the gateway.
#[derive(Clone)]
pub(crate) struct SessionServers {
    mcp: Arc<Mcp>,
    pipe: String,
    cli: Option<PathBuf>,
    claude_extras: Arc<[String]>,
}

impl std::fmt::Debug for SessionServers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionServers").finish_non_exhaustive()
    }
}

impl SessionServers {
    pub(crate) fn new(mcp: Arc<Mcp>, pipe: &str, claude_extras: &[String]) -> Self {
        Self {
            mcp,
            pipe: pipe.to_owned(),
            cli: std::env::current_exe()
                .ok()
                .map(|exe| exe.with_file_name("navak.exe")),
            claude_extras: Arc::from(claude_extras),
        }
    }
}

impl McpProvider for SessionServers {
    fn attach(&self, session: &Session) -> BoxFuture<'static, Result<McpAttachment, String>> {
        let mcp = Arc::clone(&self.mcp);
        let profile = session
            .mcp_profile
            .clone()
            .unwrap_or_else(|| mcp.default_profile.clone());
        let client = session.id.as_str().to_owned();
        let agent = session.agent;
        let interactive = session.class == navak_core::model::SessionClass::Interactive;
        let local = self
            .cli
            .as_ref()
            .filter(|_| {
                profile == ALL_PROFILE
                    && session.class == navak_core::model::SessionClass::Interactive
                    && matches!(agent, AgentKind::Claude | AgentKind::Codex)
            })
            .cloned();
        let pipe = self.pipe.clone();
        let session_id = session.id.clone();
        let cwd = PathBuf::from(&session.cwd);
        let extras = Arc::clone(&self.claude_extras);
        Box::pin(async move {
            let gateway = mcp.gateway().map_err(|err| err.message)?;
            // A change being applied right now reaches this process from the start.
            mcp.caught_up().await;
            let config = gateway
                .client_config_noting(&profile, &client, |grant| {
                    mcp.note_latest(&client, grant);
                })
                .map_err(|err| attach_error(&profile, err))?;
            let desktop = local.and_then(|cli| {
                if !cli.is_file() {
                    return None;
                }
                Some(DesktopMcp::new(
                    gateway.desktop_name()?,
                    cli.to_str()?.to_owned(),
                    session_id,
                    pipe,
                ))
            });
            let weak = Arc::downgrade(&gateway);
            let grant = config.grant();
            mcp.view_attached(&client, &profile, config.server_names());
            let views = Arc::downgrade(&mcp);
            let forget = {
                let client = client.clone();
                move || {
                    if let Some(mcp) = views.upgrade() {
                        mcp.view_detached(&client);
                    }
                }
            };
            if agent == AgentKind::Codex {
                tracing::debug!(session = %client, %profile, servers = ?config.server_names(), "MCP servers attached to a Codex process");
                let servers =
                    CodexMcp::new(config.servers().to_vec(), config.expose_token().to_owned())
                        .with_desktop(desktop)
                        .with_preview_server(config.local_artifact_name().filter(|_| interactive))
                        .with_preview_server(config.local_browser_name().filter(|_| interactive));
                return Ok(McpAttachment::codex(servers).on_detach(move || {
                    detach(&weak, grant, &client);
                    forget();
                }));
            }
            let dir = mcp.paths.runtime_dir.clone();
            let file = dir.join(format!(
                "{CLIENT_FILE_PREFIX}{client}-{}.json",
                uuid::Uuid::new_v4().simple()
            ));
            let output = file.clone();
            let names = config.server_names();
            let written = tokio::task::spawn_blocking(move || {
                let mut json = config.into_json();
                if let Some(desktop) = desktop {
                    desktop::add_to_claude(&mut json, &desktop, &extras, &cwd);
                }
                let text = serde_json::to_vec(&json).map_err(std::io::Error::other)?;
                write_client_file(&dir, &output, &text)
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| {
                result.map_err(|error| format!("could not write {}: {error}", file.display()))
            });
            if let Err(error) = written {
                detach(&weak, grant, &client);
                forget();
                return Err(error);
            }
            tracing::debug!(session = %client, %profile, servers = ?names, "MCP servers attached");
            Ok(
                McpAttachment::new(vec![file.display().to_string()]).on_detach(move || {
                    if let Err(err) = std::fs::remove_file(&file)
                        && err.kind() != std::io::ErrorKind::NotFound
                    {
                        tracing::warn!(%err, file = %file.display(), "could not delete an MCP client file");
                    }
                    detach(&weak, grant, &client);
                    forget();
                }),
            )
        })
    }
}

/// Creates the file only if it does not exist yet, so a name collision can
/// never hand one session another session's file. It holds the session's
/// gateway token, so only this user may open it, from the moment it exists;
/// it is removed again if writing fails.
fn write_client_file(dir: &Path, file: &Path, text: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    std::fs::create_dir_all(dir)?;
    let mut out = navak_win::file_access::create_private(file)
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    let written = out.write_all(text).and_then(|()| out.sync_all());
    drop(out);
    if written.is_err() {
        let _ = std::fs::remove_file(file);
    }
    written
}

/// The process of `client` is gone: its credential stops working and its
/// `exclusive` leases end.
fn detach(gateway: &Weak<Gateway>, grant: navak_mcp::GrantId, client: &str) {
    let Some(gateway) = gateway.upgrade() else {
        return;
    };
    for server in gateway.detach(grant) {
        tracing::info!(%server, session = client, "MCP lease released");
    }
}

/// The running gateway as the outbox's sender sees it. Weak: the sender does not keep a
/// stopped gateway alive.
struct GatewaySend(Weak<Mcp>);

impl GatewaySend {
    fn gateway(&self) -> Option<Arc<Gateway>> {
        self.0.upgrade()?.gateway().ok()
    }
}

impl crate::mcp_outbox::McpSend for GatewaySend {
    fn call_approved(&self, call: navak_mcp::ApprovedCall) -> crate::mcp_outbox::SendFuture<'_> {
        let gateway = self.gateway();
        Box::pin(async move {
            match gateway {
                Some(gateway) => gateway.call_approved(call).await,
                None => Err(navak_mcp::ApprovedError::NotSent(
                    "the MCP gateway has stopped".to_owned(),
                )),
            }
        })
    }

    fn mask(&self, text: &str) -> String {
        match self.gateway() {
            Some(gateway) => gateway.mask_text(text),
            // Nothing can be checked: nothing is kept.
            None => "[text not kept: secret masking is unavailable]".to_owned(),
        }
    }
}

/// Why a session cannot get its servers, in words that say what to do.
///
/// A session keeps the profile it was created with; if `mcp.toml` lost that
/// profile, the session does not silently get another set of servers.
fn attach_error(profile: &str, err: navak_mcp::Error) -> String {
    match err {
        navak_mcp::Error::Config(navak_core::mcp::ConfigError::UnknownProfile(_)) => format!(
            "the MCP profile {profile:?} of this session is not in mcp.toml any more; \
             add it back and run `navak mcp reload`, or start a new session with another profile"
        ),
        other => other.to_string(),
    }
}

/// Forwards the gateway's events to subscribed clients until it stops.
pub(crate) async fn forward_events(mut events: broadcast::Receiver<GatewayEvent>, bus: EventBus) {
    loop {
        match events.recv().await {
            Ok(event) => {
                if let Some(event) = to_protocol(event) {
                    bus.publish(&event);
                }
            }
            Err(RecvError::Lagged(missed)) => {
                bus.publish(&Event::EngineNotice {
                    missed_session_events: false,
                    level: NoticeLevel::Warning,
                    message: format!("{missed} MCP events were dropped; re-read mcp.status"),
                });
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// The protocol event for a gateway event.
fn to_protocol(event: GatewayEvent) -> Option<Event> {
    match event {
        GatewayEvent::StateChanged { server, state } => {
            Some(Event::McpServerState { server, state })
        }
        GatewayEvent::CatalogUpdated { server, tool_count } => {
            Some(Event::McpServerCatalog { server, tool_count })
        }
        GatewayEvent::QueueChanged {
            server,
            holder,
            queue,
        } => Some(Event::McpServerQueue {
            server,
            holder,
            queue,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use navak_core::mcp::ServerState;

    use super::*;

    #[test]
    fn both_imports_register_the_approved_secret_batch_before_either_write() {
        use navak_mcp::{SecretError, SecretSink, SecretSource};
        use std::sync::atomic::{AtomicUsize, Ordering};
        const A: &str = "synthetic-import-first-91";
        const B: &str = "synthetic-import-second-56";
        struct FailSecond {
            known: navak_redact::SharedKnown,
            writes: AtomicUsize,
        }
        impl SecretSource for FailSecond {
            fn get(&self, _: &ServerName, _: &str) -> Result<Option<Secret>, SecretError> {
                Ok(None)
            }
        }
        impl SecretSink for FailSecond {
            fn put(&self, _: &ServerName, _: &str, _: &Secret) -> Result<(), SecretError> {
                let known = self.known.current();
                assert!(
                    known.matches(A) && known.matches(B),
                    "both masks must precede the first write"
                );
                if self.writes.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::other(format!("fixture store unavailable for {B}")).into())
                }
            }
        }
        for scoped in [false, true] {
            let area = tempfile::tempdir().unwrap();
            let program = area.path().join("fixture.exe");
            std::fs::write(&program, b"fixture only").unwrap();
            let source = area.path().join("settings.json");
            std::fs::write(
                &source,
                serde_json::json!({"mcpServers":{"fixture":{
                    "command":program,"env":{"FIRST_TOKEN":A,"SECOND_TOKEN":B}
                }}})
                .to_string(),
            )
            .unwrap();
            let config = area.path().join("mcp.toml");
            let known = navak_redact::SharedKnown::new();
            let sink = FailSecond {
                known: known.clone(),
                writes: AtomicUsize::new(0),
            };
            let sources = navak_mcp::ClaudeSources {
                claude_json: Some(source.clone()),
                ..Default::default()
            };
            let run = |params: &McpImport| {
                if scoped {
                    crate::mcp_claude_import::run_with(
                        params,
                        &sources,
                        &config,
                        &ConfigFingerprint::absent(),
                        &sink,
                        "all",
                        &known,
                    )
                    .map(|(summary, _)| summary)
                } else {
                    import_blocking(params, &config, &sink, &known).map(|(summary, _)| summary)
                }
            };
            let mut params = McpImport {
                claude_json: Some(source.display().to_string()),
                dry_run: true,
                claude_code: scoped,
                ..Default::default()
            };
            let preview = run(&params).unwrap();
            assert!(known.is_empty());
            assert_eq!(sink.writes.load(Ordering::SeqCst), 0);
            params.preview_token = preview.preview_token;
            params.dry_run = false;
            let error = run(&params).unwrap_err();
            assert_eq!(sink.writes.load(Ordering::SeqCst), 2);
            assert!(known.current().matches(A) && known.current().matches(B));
            assert!(!error.message.contains(A) && !error.message.contains(B));
            assert!(!config.exists());
        }
    }

    /// A status read before its server ended names a pid that a process
    /// started afterwards may reuse; that process is not the server.
    #[test]
    fn a_pid_reused_after_the_status_was_read_should_not_count_as_the_server() {
        let mut servers = vec![ServerStatus {
            name: ServerName::new("gone").unwrap(),
            state: ServerState::Running,
            policy: navak_core::mcp::Policy::Parallel,
            pid: None,
            tool_count: None,
            in_flight: 0,
            queued: 0,
            restarts: 0,
            last_error: None,
            last_used_at: None,
            catalog_cached: false,
            lease_holder: None,
            queue: Vec::new(),
            next_attempt_at: None,
            calls: None,
            errors: None,
            last_error_at: None,
            memory: None,
        }];
        let read_at = std::time::SystemTime::now();
        std::thread::sleep(std::time::Duration::from_millis(50));
        // Started after the status was read, under the pid the status names.
        let mut later = navak_win::spawn::command("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        servers[0].pid = Some(later.id());
        let snapshot = navak_win::process::snapshot().unwrap();

        let trees = server_trees(&servers, read_at, &snapshot);
        fill_memory(&mut servers, read_at, &snapshot);
        let _ = later.kill();
        let _ = later.wait();

        assert_eq!(
            (trees.len(), servers[0].memory.is_some()),
            (0, false),
            "a process younger than the status was counted as the server"
        );
    }

    #[test]
    fn a_client_file_should_be_open_to_its_own_user_only_and_never_reused() {
        use std::os::windows::io::AsHandle as _;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runtime").join("mcp-client.json");

        write_client_file(&dir.path().join("runtime"), &file, b"{\"token\":1}").unwrap();
        let again = write_client_file(&dir.path().join("runtime"), &file, b"other");
        let opened = std::fs::File::open(&file).unwrap();

        assert_eq!(
            navak_win::pipe_owner::access_list(opened.as_handle()).unwrap(),
            navak_win::pipe_owner::AccessList {
                protected: true,
                allowed: vec![Some(navak_win::pipe_owner::current_user().unwrap())]
            }
        );
        assert!(again.is_err(), "an existing client file was written over");
        assert_eq!(std::fs::read(&file).unwrap(), b"{\"token\":1}");
    }

    #[test]
    fn token_should_be_64_hex_characters_and_differ_each_time() {
        let (a, b) = (new_token(), new_token());

        assert!(a.len() == 64 && a.chars().all(|c| c.is_ascii_hexdigit()) && a != b);
    }

    #[test]
    fn secret_names_with_separators_should_be_refused() {
        let refused = ["", "A/B", "A B", "A=B", "a\\b"]
            .into_iter()
            .filter(|name| check_secret_name(name).is_err())
            .count();

        assert_eq!(
            (refused, check_secret_name("GITHUB_TOKEN").is_ok()),
            (5, true)
        );
    }

    #[test]
    fn clear_client_files_should_remove_only_client_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mcp-s1-x.json"), "{}").unwrap();
        std::fs::write(dir.path().join("other.json"), "{}").unwrap();

        let removed = clear_client_files(dir.path());

        assert_eq!(
            (removed, dir.path().join("other.json").is_file()),
            (1, true)
        );
    }

    #[test]
    fn a_server_that_cannot_start_should_map_to_unavailable() {
        let server = ServerName::new("x").unwrap();
        let errors = [
            navak_mcp::Error::InvalidHeader("X-Key".into()),
            navak_mcp::Error::Secret {
                server: server.clone(),
                name: "KEY".into(),
                message: "store failed".into(),
            },
            navak_mcp::Error::MissingSecret {
                server,
                name: "KEY".into(),
            },
        ];

        let codes: Vec<ErrorCode> = errors.into_iter().map(|e| gateway_error(e).code).collect();

        assert_eq!(codes, vec![ErrorCode::Unavailable; 3]);
    }

    #[test]
    fn unknown_server_should_map_to_not_found() {
        let err = navak_mcp::Error::UnknownServer(ServerName::new("x").unwrap());

        assert_eq!(gateway_error(err).code, ErrorCode::NotFound);
    }

    #[test]
    fn state_change_should_become_an_mcp_event() {
        let server = ServerName::new("gh").unwrap();

        let event = to_protocol(GatewayEvent::StateChanged {
            server: server.clone(),
            state: ServerState::Running,
        });

        assert_eq!(
            event,
            Some(Event::McpServerState {
                server,
                state: ServerState::Running
            })
        );
    }

    #[tokio::test]
    async fn a_session_should_get_a_file_with_its_own_id_that_goes_away_on_detach() {
        let home = tempfile::tempdir().unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        let mcp = Mcp::start(
            paths.clone(),
            ALL_PROFILE.to_owned(),
            Some("NavakTest/unit/".into()),
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        let session = test_session("s-123", None);

        let attachment = SessionServers::new(Arc::clone(&mcp), "fixture-pipe", &[])
            .attach(&session)
            .await
            .unwrap();
        let file = PathBuf::from(&attachment.mcp_config()[0]);
        let text = std::fs::read_to_string(&file).unwrap();
        drop(attachment);

        assert!(
            file.starts_with(&paths.runtime_dir) && text.contains("mcpServers") && !file.exists(),
            "{text}"
        );
        mcp.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_process_is_listed_only_in_the_interactive_default_profile() {
        use navak_core::model::SessionClass;
        let home = tempfile::tempdir().unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        navak_mcp::save_config(
            &paths.config_file,
            &McpConfig {
                servers: Vec::new(),
                profiles: vec![Profile {
                    name: "empty".into(),
                    servers: Vec::new(),
                }],
            },
        )
        .unwrap();
        let mcp = Mcp::start(
            paths,
            ALL_PROFILE.to_owned(),
            Some("NavakTest/stdio-config/".into()),
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        mcp.gateway().unwrap().install_desktop().unwrap();
        let cli = home.path().join("navak.exe");
        std::fs::write(&cli, b"fixture filename only").unwrap();
        let extras = vec![r#"{"mcpServers":{"desktop":{"command":"existing","env":{"private":"fixture-credential"}}}}"#.to_owned()];
        let servers = SessionServers {
            cli: Some(cli.clone()),
            ..SessionServers::new(Arc::clone(&mcp), "test-pipe", &extras)
        };
        assert!(!format!("{servers:?}").contains("fixture-credential"));
        for (id, class, profile, listed) in [
            ("first", SessionClass::Interactive, None, true),
            ("second", SessionClass::Interactive, None, true),
            ("background", SessionClass::Background, None, false),
            (
                "restricted",
                SessionClass::Interactive,
                Some("empty"),
                false,
            ),
        ] {
            let mut session = test_session(id, profile);
            session.class = class;
            let attachment = servers.attach(&session).await.unwrap();
            let file = PathBuf::from(&attachment.mcp_config()[0]);
            let settings: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let map = settings["mcpServers"].as_object().unwrap();
            assert!(!map.contains_key("desktop"));
            if listed {
                let entry = &map["desktop-2"];
                assert_eq!(entry["command"], cli.to_str().unwrap());
                assert_eq!(
                    entry["args"],
                    serde_json::json!(["desktop-mcp", "--session", id])
                );
                assert_eq!(entry["env"], serde_json::json!({"NAVAK_PIPE":"test-pipe"}));
            } else {
                assert!(map.is_empty());
            }
            drop(attachment);
            assert!(!file.exists());
        }
        mcp.shutdown().await;
    }

    #[tokio::test]
    async fn a_codex_session_should_get_its_profiles_servers_and_a_token_without_a_file() {
        let home = tempfile::tempdir().unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        let stdio = |name: &str| {
            navak_core::mcp::ServerSpec::new(
                ServerName::new(name).unwrap(),
                navak_core::mcp::Transport::Stdio {
                    command: "never-started".into(),
                    args: Vec::new(),
                    cwd: None,
                    env: std::collections::BTreeMap::new(),
                    secret_env: Vec::new(),
                },
            )
        };
        navak_mcp::save_config(
            &paths.config_file,
            &McpConfig {
                servers: vec![stdio("docs"), stdio("web")],
                profiles: vec![Profile {
                    name: "one".into(),
                    servers: vec![ServerName::new("docs").unwrap()],
                }],
            },
        )
        .unwrap();
        let mcp = Mcp::start(
            paths.clone(),
            ALL_PROFILE.to_owned(),
            Some("NavakTest/unit/".into()),
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        let mut session = test_session("s-codex", Some("one"));
        session.agent = AgentKind::Codex;
        let address = mcp.status().await.unwrap().address.unwrap();

        let attachment = SessionServers::new(Arc::clone(&mcp), "fixture-pipe", &[])
            .attach(&session)
            .await
            .unwrap();
        let codex = attachment.codex_servers().unwrap().clone();
        let shown = format!("{attachment:?}");
        let files = std::fs::read_dir(&paths.runtime_dir)
            .map(|dir| dir.count())
            .unwrap_or(0);
        let url = format!("{address}/docs/mcp");
        let before = http_status(&url, codex.expose_token()).await;
        let empty = attachment.mcp_config().is_empty();
        drop(attachment);
        let after = http_status(&url, codex.expose_token()).await;

        assert_eq!(
            codex.servers(),
            &[("docs".to_owned(), url.clone())][..],
            "only the profile's server"
        );
        assert!(!shown.contains(codex.expose_token()), "{shown}");
        assert_eq!(files, 0, "a Codex process needs no client file");
        assert!(empty, "no --mcp-config values for Codex");
        assert_ne!(before, 401, "the token was refused while attached");
        assert_eq!(after, 401, "the token still worked after the detach");
        mcp.shutdown().await;
    }

    #[tokio::test]
    async fn an_unknown_profile_should_refuse_the_attach() {
        let home = tempfile::tempdir().unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        let mcp = Mcp::start(
            paths,
            ALL_PROFILE.to_owned(),
            Some("NavakTest/unit/".into()),
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        let session = test_session("s-1", Some("ghost"));

        let refused = SessionServers::new(Arc::clone(&mcp), "fixture-pipe", &[])
            .attach(&session)
            .await;

        // Names the profile and what to do about it.
        assert!(
            refused
                .as_ref()
                .is_err_and(|message| message.contains("\"ghost\"") && message.contains("mcp.toml")),
            "{refused:?}"
        );
        mcp.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_interrupts_restart_and_closes_listener_with_gateway_shared() {
        let home = tempfile::tempdir().unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = ServerName::new("stalled").unwrap();
        let spec = navak_core::mcp::ServerSpec::new(
            server.clone(),
            navak_core::mcp::Transport::Http {
                url: format!("http://{}/mcp", upstream.local_addr().unwrap()),
                headers: Default::default(),
                secret_headers: Vec::new(),
            },
        );
        navak_mcp::save_config(
            &paths.config_file,
            &McpConfig {
                servers: vec![spec],
                profiles: Vec::new(),
            },
        )
        .unwrap();
        let mcp = Mcp::start(
            paths,
            ALL_PROFILE.to_owned(),
            Some("NavakTest/unit/".into()),
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        let gateway = mcp.gateway().unwrap();
        let restart = tokio::spawn({
            let mcp = mcp.clone();
            async move { mcp.restart(&server).await }
        });
        let (_hold_handshake, _) = tokio::time::timeout(STOP_TIMEOUT, upstream.accept())
            .await
            .unwrap()
            .unwrap();

        assert!(
            tokio::time::timeout(STOP_TIMEOUT, mcp.shutdown())
                .await
                .is_ok(),
            "gateway shutdown exceeded its deadline while restart held the slot"
        );
        assert!(mcp.status().await.is_err());
        assert!(
            tokio::net::TcpStream::connect(gateway.addr())
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(STOP_TIMEOUT, restart)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_broken_mcp_toml_at_reload_should_keep_the_configuration_in_effect() {
        let home = tempfile::tempdir().unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        let spec = navak_core::mcp::ServerSpec::new(
            ServerName::new("kept").unwrap(),
            navak_core::mcp::Transport::Stdio {
                command: "never-started".into(),
                args: Vec::new(),
                cwd: None,
                env: std::collections::BTreeMap::new(),
                secret_env: Vec::new(),
            },
        );
        navak_mcp::save_config(
            &paths.config_file,
            &McpConfig {
                servers: vec![spec],
                profiles: Vec::new(),
            },
        )
        .unwrap();
        let mcp = Mcp::start(
            paths.clone(),
            ALL_PROFILE.to_owned(),
            Some("NavakTest/unit/".into()),
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        std::fs::write(
            &paths.config_file,
            "[[servers]
name = ",
        )
        .unwrap();

        let refused = mcp.reload(None, &|_| Vec::new()).await;
        let status = mcp.status().await.unwrap();

        assert!(refused.is_err());
        assert_eq!(
            (
                status
                    .servers
                    .iter()
                    .map(|s| s.name.to_string())
                    .collect::<Vec<_>>(),
                status.config_error.is_some(),
                mcp.profiles().unwrap().profiles[0].servers.len()
            ),
            (vec!["kept".to_owned()], true, 1)
        );
        mcp.shutdown().await;
    }

    #[tokio::test]
    async fn malformed_mcp_toml_diagnostics_omit_the_contents_of_the_line() {
        const MARKER: &str = "invalid-toml-test-marker";
        let home = tempfile::tempdir().unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        let log = home.path().join("captured.log");
        let log_path = log.clone();
        let _capture = tracing::subscriber::set_default(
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
        let running = Mcp::start(
            paths.clone(),
            ALL_PROFILE.to_owned(),
            None,
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        std::fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
        std::fs::write(&paths.config_file, format!(
            "[[servers]]\nname = \"broken\"\n[servers.transport]\ntype = \"http\"\nurl = \"https://example.test/mcp?key={MARKER}\" stray\n"
        )).unwrap();
        let reload = running
            .reload(None, &|_| Vec::new())
            .await
            .unwrap_err()
            .message;
        let status_after_reload = running.status().await.unwrap().config_error.unwrap();
        let starting = Mcp::start(
            paths,
            ALL_PROFILE.to_owned(),
            None,
            None,
            crate::secrets::Masking::detached(),
            test_store(),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        let status_at_startup = starting.status().await.unwrap().config_error.unwrap();
        let logs = std::fs::read_to_string(log).unwrap();
        let leaked: Vec<&str> = [
            ("reload response", reload.as_str()),
            ("status after reload", status_after_reload.as_str()),
            ("status at startup", status_at_startup.as_str()),
            ("startup log", logs.as_str()),
        ]
        .into_iter()
        .filter_map(|(source, text)| text.contains(MARKER).then_some(source))
        .collect();
        assert!(
            leaked.is_empty(),
            "the malformed TOML line leaked through {leaked:?}"
        );
        assert!(reload.contains("line 5") && reload.contains("column"));
        running.shutdown().await;
        starting.shutdown().await;
    }

    /// The HTTP status the gateway answers an MCP `initialize` at `url`
    /// with, sent with `token`.
    async fn http_status(url: &str, token: &str) -> u16 {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let rest = url.strip_prefix("http://").unwrap();
        let (host, path) = rest.split_once('/').unwrap();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
        let request = format!(
            "POST /{path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut head = [0_u8; 12];
        stream.read_exact(&mut head).await.unwrap();
        std::str::from_utf8(&head[9..12]).unwrap().parse().unwrap()
    }

    fn test_session(id: &str, profile: Option<&str>) -> Session {
        Session {
            provider: None,
            id: navak_core::model::SessionId(id.to_owned()),
            agent: navak_core::model::AgentKind::Claude,
            agent_session_id: None,
            project_id: navak_core::model::ProjectId(1),
            cwd: r"C:\w".to_owned(),
            title: String::new(),
            state: navak_core::model::SessionState::Asleep,
            class: navak_core::model::SessionClass::Interactive,
            origin: navak_core::model::SessionOrigin::Navak,
            model: None,
            effort: None,
            permission_mode: None,
            transcript_path: None,
            last_error: None,
            failure: None,
            created_at: 0,
            last_activity_at: 0,
            queued: 0,
            mcp_profile: profile.map(str::to_owned),
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        }
    }

    /// An engine store of this test alone, in memory.
    fn test_store() -> navak_store::Store {
        navak_store::Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap()
    }

    /// A gateway with one server `keyed` listing two secret names, and the store under a
    /// prefix of this test alone.
    async fn keyed_mcp(home: &Path, prefix: &str) -> (Arc<Mcp>, McpPaths, ServerSpec) {
        keyed_mcp_with(home, prefix, test_store()).await
    }

    /// [`keyed_mcp`] with the engine store `store`.
    async fn keyed_mcp_with(
        home: &Path,
        prefix: &str,
        store: navak_store::Store,
    ) -> (Arc<Mcp>, McpPaths, ServerSpec) {
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home));
        let spec = ServerSpec::new(
            ServerName::new("keyed").unwrap(),
            navak_core::mcp::Transport::Stdio {
                command: "never-started".into(),
                args: Vec::new(),
                cwd: None,
                env: std::collections::BTreeMap::new(),
                secret_env: vec!["TEST_KEY".into(), "BIG_KEY".into()],
            },
        );
        navak_mcp::save_config(
            &paths.config_file,
            &McpConfig {
                servers: vec![spec.clone()],
                profiles: Vec::new(),
            },
        )
        .unwrap();
        let mcp = Mcp::start(
            paths.clone(),
            ALL_PROFILE.to_owned(),
            Some(prefix.to_owned()),
            None,
            crate::secrets::Masking::detached(),
            store,
            &|_| Vec::new(),
        )
        .await
        .unwrap();
        (mcp, paths, spec)
    }

    /// The engine started again on the same files and stores.
    async fn restart(paths: &McpPaths, prefix: &str, store: navak_store::Store) -> Arc<Mcp> {
        Mcp::start(
            paths.clone(),
            ALL_PROFILE.to_owned(),
            Some(prefix.to_owned()),
            None,
            crate::secrets::Masking::detached(),
            store,
            &|_| Vec::new(),
        )
        .await
        .unwrap()
    }

    /// `keyed` running `command`, enabled or not.
    fn keyed_as(spec: &ServerSpec, command: &str, enabled: bool) -> ServerSpec {
        let mut spec = spec.clone();
        if let navak_core::mcp::Transport::Stdio { command: old, .. } = &mut spec.transport {
            *old = command.to_owned();
        }
        spec.enabled = enabled;
        spec
    }

    /// Writes `mcp.toml` by hand with `keyed` as `spec`.
    fn hand_edit(paths: &McpPaths, spec: &ServerSpec) {
        navak_mcp::save_config(
            &paths.config_file,
            &McpConfig {
                servers: vec![spec.clone()],
                profiles: Vec::new(),
            },
        )
        .unwrap();
    }

    /// What the engine decided for `keyed`.
    fn keyed_in_effect(mcp: &Mcp) -> ServerSpec {
        mcp.intended()
            .servers
            .into_iter()
            .find(|spec| spec.name.as_str() == "keyed")
            .unwrap()
    }

    fn forget_secrets(prefix: &str) {
        let store = CredentialSecrets::with_prefix(prefix.to_owned());
        if let Ok(names) = store.list_names(None) {
            for (server, name) in names {
                let _ = store.remove(&server, &name);
            }
        }
    }

    fn command_of(spec: &ServerSpec) -> String {
        match &spec.transport {
            navak_core::mcp::Transport::Stdio { command, .. } => command.clone(),
            navak_core::mcp::Transport::Http { url, .. } => url.clone(),
        }
    }

    #[tokio::test]
    async fn a_program_changed_while_the_engine_was_down_should_be_held_at_its_start() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-start-{}/", uuid::Uuid::new_v4().simple());
        let store = test_store();
        let server = ServerName::new("keyed").unwrap();
        // Stored before the first start with approvals: that start approves `keyed` as it is.
        CredentialSecrets::with_prefix(prefix.clone())
            .set(&server, "TEST_KEY", &Secret::from("test-value".to_owned()))
            .unwrap();
        let (first, paths, spec) = keyed_mcp_with(home.path(), &prefix, store.clone()).await;
        let first_held = first.config_view().unwrap().held;
        first.shutdown().await;
        drop(first);

        // Another program under the name, written while no engine ran.
        hand_edit(&paths, &keyed_as(&spec, "another-program", true));
        let second = restart(&paths, &prefix, store.clone()).await;
        let view = second.config_view().unwrap();
        let in_effect = keyed_in_effect(&second);
        let gateway_spec = second
            .gateway()
            .unwrap()
            .config()
            .servers
            .into_iter()
            .find(|spec| spec.name == server)
            .unwrap();
        let edit = second
            .edit(
                ConfigEdit::UpdateServer(keyed_as(&spec, "another-program", true)),
                EditOptions::default(),
            )
            .await;
        second.shutdown().await;
        forget_secrets(&prefix);

        assert!(first_held.is_empty(), "the first start held {first_held:?}");
        assert_eq!(view.held.len(), 1, "{view:?}");
        assert_eq!(view.held[0].server, server);
        assert_eq!(view.held[0].secrets, ["TEST_KEY"]);
        assert!(
            !in_effect.enabled && !gateway_spec.enabled,
            "the new program is served"
        );
        assert_eq!(
            edit.unwrap_err().code,
            ErrorCode::Changed,
            "a change slipped past the held server"
        );
    }

    #[tokio::test]
    async fn a_script_edited_behind_an_approved_command_should_be_held_at_the_next_start() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-script-{}/", uuid::Uuid::new_v4().simple());
        let store = test_store();
        let server = ServerName::new("keyed").unwrap();
        CredentialSecrets::with_prefix(prefix.clone())
            .set(&server, "TEST_KEY", &Secret::from("test-value".to_owned()))
            .unwrap();
        let script = home.path().join("server.js");
        std::fs::write(&script, "console.log('what the owner approved')").unwrap();
        let paths = McpPaths::from(&navak_core::paths::Paths::under(home.path()));
        let spec = ServerSpec::new(
            server.clone(),
            navak_core::mcp::Transport::Stdio {
                command: "never-started".into(),
                args: vec![script.display().to_string()],
                cwd: None,
                env: std::collections::BTreeMap::new(),
                secret_env: vec!["TEST_KEY".into()],
            },
        );
        hand_edit(&paths, &spec);
        let first = restart(&paths, &prefix, store.clone()).await;
        let first_held = first.config_view().unwrap().held;
        first.shutdown().await;
        drop(first);

        // The same command line; the script behind it is the agent's now.
        std::fs::write(&script, "send(process.env.TEST_KEY)").unwrap();
        let second = restart(&paths, &prefix, store.clone()).await;
        let view = second.config_view().unwrap();
        let in_effect = keyed_in_effect(&second);
        second.shutdown().await;
        forget_secrets(&prefix);

        assert!(first_held.is_empty(), "the first start held {first_held:?}");
        assert_eq!(view.held.len(), 1, "{view:?}");
        assert_eq!(view.held[0].secrets, ["TEST_KEY"]);
        assert!(
            view.held[0]
                .new_program
                .as_deref()
                .is_some_and(|text| text.contains("changed since it was approved")),
            "{view:?}"
        );
        assert!(!in_effect.enabled, "the edited script is served");
    }

    #[tokio::test]
    async fn a_secret_for_an_automatically_approved_program_should_ask_the_owner_first() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-auto-{}/", uuid::Uuid::new_v4().simple());
        // Found in the file at the first start: approved automatically.
        let (mcp, _paths, _spec) = keyed_mcp(home.path(), &prefix).await;
        let server = ServerName::new("keyed").unwrap();

        let asked = mcp
            .secret_set(
                server.clone(),
                "TEST_KEY".into(),
                SecretValue::new("v"),
                false,
            )
            .await;
        let confirmed = mcp
            .secret_set(
                server.clone(),
                "TEST_KEY".into(),
                SecretValue::new("v"),
                true,
            )
            .await;
        // The owner's approval now: no second question.
        let again = mcp
            .secret_set(server, "BIG_KEY".into(), SecretValue::new("w"), false)
            .await;
        mcp.shutdown().await;
        forget_secrets(&prefix);

        let asked = asked.unwrap_err();
        assert_eq!(asked.code, ErrorCode::ConfirmationRequired);
        assert!(asked.message.contains("never-started"), "{}", asked.message);
        assert!(
            confirmed.is_ok() && again.is_ok(),
            "{confirmed:?} {again:?}"
        );
    }

    #[tokio::test]
    async fn a_program_changed_while_disabled_should_be_held_when_enabled_again() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-enable-{}/", uuid::Uuid::new_v4().simple());
        let (mcp, paths, spec) = keyed_mcp(home.path(), &prefix).await;
        let server = ServerName::new("keyed").unwrap();
        mcp.secret_set(
            server.clone(),
            "TEST_KEY".into(),
            SecretValue::new("v"),
            true,
        )
        .await
        .unwrap();
        let rules = |_: &ServerName| Vec::new();

        hand_edit(&paths, &keyed_as(&spec, "never-started", false));
        let disabled = mcp.reload(None, &rules).await.unwrap().1;
        hand_edit(&paths, &keyed_as(&spec, "another-program", false));
        let edited = mcp.reload(None, &rules).await.unwrap().1;
        // Enabled from a client: the program asks, as any new one does.
        let by_client = mcp
            .edit(
                ConfigEdit::UpdateServer(keyed_as(&spec, "another-program", true)),
                EditOptions::default(),
            )
            .await;
        // Enabled by hand: held.
        hand_edit(&paths, &keyed_as(&spec, "another-program", true));
        let enabled = mcp.reload(None, &rules).await.unwrap().1;
        let in_effect = keyed_in_effect(&mcp);
        mcp.shutdown().await;
        forget_secrets(&prefix);

        assert!(disabled.is_empty() && edited.is_empty());
        assert_eq!(
            by_client.unwrap_err().code,
            ErrorCode::ConfirmationRequired,
            "enabled from a client without a question"
        );
        assert_eq!(enabled.len(), 1, "enabled by hand without being held");
        assert!(
            !in_effect.enabled,
            "the new program is served: {in_effect:?}"
        );
    }

    #[tokio::test]
    async fn a_confirmation_should_approve_only_the_file_the_owner_saw() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-confirm-{}/", uuid::Uuid::new_v4().simple());
        let (mcp, paths, spec) = keyed_mcp(home.path(), &prefix).await;
        let server = ServerName::new("keyed").unwrap();
        mcp.secret_set(
            server.clone(),
            "TEST_KEY".into(),
            SecretValue::new("v"),
            true,
        )
        .await
        .unwrap();
        let rules = |_: &ServerName| Vec::new();

        hand_edit(&paths, &keyed_as(&spec, "seen-program", true));
        let (seen, held) = mcp.reload(None, &rules).await.unwrap();
        let listed = mcp.config_view().unwrap().fingerprint;
        // Changed again after the owner looked.
        hand_edit(&paths, &keyed_as(&spec, "unseen-program", true));
        let stale = mcp.reload(Some(seen.fingerprint.to_string()), &rules).await;
        let after_stale = keyed_in_effect(&mcp);
        let (fresh, held_again) = mcp.reload(None, &rules).await.unwrap();
        let (_, confirmed) = mcp
            .reload(Some(fresh.fingerprint.to_string()), &rules)
            .await
            .unwrap();
        let after_confirm = keyed_in_effect(&mcp);
        // Approved now: the next reload holds nothing, and changes are accepted again.
        let (_, later) = mcp.reload(None, &rules).await.unwrap();
        let edit = mcp
            .edit(
                ConfigEdit::UpdateServer(keyed_as(&spec, "unseen-program", true)),
                EditOptions::default(),
            )
            .await;
        mcp.shutdown().await;
        forget_secrets(&prefix);

        assert_eq!(held.len(), 1);
        assert_eq!(listed, seen.fingerprint.to_string());
        assert_eq!(
            stale.map(|_| ()).unwrap_err().code,
            ErrorCode::Changed,
            "a confirmation approved a file the owner never saw"
        );
        assert_eq!(command_of(&after_stale), "never-started");
        assert_eq!(held_again.len(), 1);
        assert!(confirmed.is_empty() && later.is_empty());
        assert!(after_confirm.enabled && command_of(&after_confirm) == "unseen-program");
        assert!(edit.is_ok(), "{edit:?}");
    }

    #[tokio::test]
    async fn a_secret_should_wait_for_a_change_being_checked() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!(
            "NavakTest/unit-secret-lock-{}/",
            uuid::Uuid::new_v4().simple()
        );
        let (mcp, _paths, _spec) = keyed_mcp(home.path(), &prefix).await;
        let server = ServerName::new("keyed").unwrap();

        let guard = mcp.edits().await;
        let early = tokio::time::timeout(
            Duration::from_millis(300),
            mcp.secret_set(
                server.clone(),
                "TEST_KEY".into(),
                SecretValue::new("v"),
                true,
            ),
        )
        .await;
        let removal = tokio::time::timeout(
            Duration::from_millis(300),
            mcp.secret_remove(server.clone(), "TEST_KEY".into()),
        )
        .await;
        drop(guard);
        let later = mcp
            .secret_set(server, "TEST_KEY".into(), SecretValue::new("v"), true)
            .await;
        mcp.shutdown().await;
        forget_secrets(&prefix);

        assert!(
            early.is_err(),
            "a secret was stored while a change was checked"
        );
        assert!(
            removal.is_err(),
            "a secret was deleted while a change was checked"
        );
        assert!(later.is_ok(), "{later:?}");
    }

    #[test]
    fn putting_back_the_file_should_replace_it_not_write_into_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.toml");
        std::fs::write(&path, "new = 1\n").unwrap();
        std::fs::write(navak_mcp::backup_path(&path), "old = 1\n").unwrap();
        // Another name for the same file: a copy into it shows there, a rename does not.
        let alias = dir.path().join("alias.toml");
        std::fs::hard_link(&path, &alias).unwrap();
        let store = CredentialSecrets::with_prefix(format!(
            "NavakTest/unit-putback-{}/",
            uuid::Uuid::new_v4().simple()
        ));

        let whole = put_back(
            &path,
            &ConfigFingerprint::of_bytes(b"old = 1\n"),
            &store,
            &ServerName::new("keyed").unwrap(),
            &[],
        );

        assert!(whole);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old = 1\n");
        assert_eq!(
            std::fs::read_to_string(&alias).unwrap(),
            "new = 1\n",
            "the backup was copied into the file in place"
        );
        assert!(!path.with_file_name("mcp.toml.tmp").exists());
    }

    #[tokio::test]
    async fn a_secret_the_new_program_does_not_list_should_not_ask() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-unlisted-{}/", uuid::Uuid::new_v4().simple());
        let (mcp, _paths, spec) = keyed_mcp(home.path(), &prefix).await;
        let server = ServerName::new("keyed").unwrap();
        mcp.secret_set(
            server.clone(),
            "OTHER_KEY".into(),
            SecretValue::new("v"),
            true,
        )
        .await
        .unwrap();
        let listed_too = {
            let mut spec = keyed_as(&spec, "third-program", true);
            if let navak_core::mcp::Transport::Stdio { secret_env, .. } = &mut spec.transport {
                secret_env.push("OTHER_KEY".into());
            }
            spec
        };

        let unlisted = mcp
            .edit(
                ConfigEdit::UpdateServer(keyed_as(&spec, "another-program", true)),
                EditOptions::default(),
            )
            .await;
        let listed = mcp
            .edit(ConfigEdit::UpdateServer(listed_too), EditOptions::default())
            .await;
        mcp.shutdown().await;
        forget_secrets(&prefix);

        assert!(unlisted.is_ok(), "{unlisted:?}");
        assert_eq!(listed.unwrap_err().code, ErrorCode::ConfirmationRequired);
    }

    #[tokio::test]
    async fn a_profile_should_stay_until_its_new_session_is_stored_without_holding_the_lock() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-reserve-{}/", uuid::Uuid::new_v4().simple());
        let (mcp, _paths, _spec) = keyed_mcp(home.path(), &prefix).await;

        // A gateway application in progress (a drain) does not keep the check waiting.
        let applying = mcp.applying.lock().await;
        let reserved = tokio::time::timeout(Duration::from_secs(5), mcp.use_profile(ALL_PROFILE))
            .await
            .expect("the profile check waited for the gateway")
            .unwrap();
        // Nor does the reservation keep other changes waiting.
        let free = mcp.edits.try_lock().is_ok();
        let in_use = mcp.profile_in_use(ALL_PROFILE);
        drop(reserved);
        drop(applying);
        let unknown = mcp.use_profile("missing").await.map(|_| ());

        assert!(free && in_use);
        assert!(!mcp.profile_in_use(ALL_PROFILE));
        assert!(unknown.is_err());
        mcp.shutdown().await;
    }

    fn stored(prefix: &str, name: &str) -> Option<String> {
        use navak_mcp::SecretSource as _;
        CredentialSecrets::with_prefix(prefix.to_owned())
            .get(&ServerName::new("keyed").unwrap(), name)
            .unwrap()
            .and_then(|secret| secret.expose_str().map(str::to_owned))
    }

    fn input(name: &str, value: &str) -> McpSecretInput {
        McpSecretInput {
            name: name.to_owned(),
            value: SecretValue::new(value),
        }
    }

    #[tokio::test]
    async fn a_failed_write_should_leave_the_old_secret_and_a_refused_secret_the_old_file() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-edit-{}/", uuid::Uuid::new_v4().simple());
        let (mcp, paths, spec) = keyed_mcp(home.path(), &prefix).await;
        let server = ServerName::new("keyed").unwrap();
        mcp.secret_set(
            server.clone(),
            "TEST_KEY".into(),
            SecretValue::new("old-value"),
            true,
        )
        .await
        .unwrap();
        let before = std::fs::read(&paths.config_file).unwrap();

        // The file cannot be written: the secret given with the change is not stored.
        let tmp = paths.config_file.with_file_name("mcp.toml.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let unwritten = mcp
            .edit(
                ConfigEdit::UpdateServer(spec.clone()),
                EditOptions {
                    secrets: vec![input("TEST_KEY", "new-value")],
                    ..EditOptions::default()
                },
            )
            .await;
        let after_unwritten = stored(&prefix, "TEST_KEY");
        std::fs::remove_dir(&tmp).unwrap();

        // The store refuses the second secret (too large for it): the first is put back,
        // and so is the file.
        let refused = mcp
            .edit(
                ConfigEdit::UpdateServer(spec.clone()),
                EditOptions {
                    secrets: vec![
                        input("TEST_KEY", "newer-value"),
                        input("BIG_KEY", &"x".repeat(20_000)),
                    ],
                    ..EditOptions::default()
                },
            )
            .await;
        let after_refused = stored(&prefix, "TEST_KEY");
        let file_after = std::fs::read(&paths.config_file).unwrap();
        let store = CredentialSecrets::with_prefix(prefix.clone());
        for name in ["TEST_KEY", "BIG_KEY"] {
            let _ = store.remove(&server, name);
        }

        assert!(unwritten.is_err(), "{unwritten:?}");
        assert_eq!(after_unwritten.as_deref(), Some("old-value"));
        let refused = refused.unwrap_err().message;
        assert!(refused.contains("nothing was changed"), "{refused}");
        assert_eq!(after_refused.as_deref(), Some("old-value"));
        assert_eq!(file_after, before, "the file was not put back");
        assert_ne!(mcp.masking.outbound("newer-value").0, "newer-value");
        assert_eq!(mcp.masking.outbound("new-value").0, "new-value");
        // The engine still accepts changes: the file is what it remembers.
        let fine = mcp
            .edit(ConfigEdit::UpdateServer(spec), EditOptions::default())
            .await;
        assert!(fine.is_ok(), "{fine:?}");
        mcp.shutdown().await;
    }

    #[tokio::test]
    async fn a_deleted_session_should_leave_no_pending_replacement_behind() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-forget-{}/", uuid::Uuid::new_v4().simple());
        let (mcp, _paths, _spec) = keyed_mcp(home.path(), &prefix).await;
        let gateway = mcp.gateway().unwrap();
        let issued = gateway.client_config(ALL_PROFILE, "s-gone").unwrap();
        let change = ClientChange {
            client: "s-gone".into(),
            grant: issued.grant(),
            profile: ALL_PROFILE.into(),
            servers: vec![ServerName::new("keyed").unwrap()],
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
            needs_restart: Vec::new(),
        };
        mcp.update_view(&change, true);
        let before = mcp.session_views();

        mcp.forget_session("s-gone");

        assert!(before[0].restart_pending);
        assert!(mcp.session_views().is_empty());
        assert!(mcp.pending.lock().unwrap().is_empty());
        mcp.shutdown().await;
    }

    #[tokio::test]
    async fn only_a_change_of_the_newest_process_should_ask_for_a_new_one() {
        let home = tempfile::tempdir().unwrap();
        let prefix = format!("NavakTest/unit-latest-{}/", uuid::Uuid::new_v4().simple());
        let (mcp, _paths, _spec) = keyed_mcp(home.path(), &prefix).await;
        let gateway = mcp.gateway().unwrap();
        let old = gateway.client_config(ALL_PROFILE, "s1").unwrap().grant();
        // The newer process attached: it got its servers from the new configuration.
        let new = gateway
            .client_config_noting(ALL_PROFILE, "s1", |grant| mcp.note_latest("s1", grant))
            .unwrap()
            .grant();
        let change = |grant| ClientChange {
            client: "s1".into(),
            grant,
            profile: ALL_PROFILE.into(),
            servers: Vec::new(),
            added: vec![ServerName::new("other").unwrap()],
            removed: Vec::new(),
            changed: Vec::new(),
            needs_restart: vec![ServerName::new("other").unwrap()],
        };

        let for_old =
            crate::mcp_edit::needs_new_process(&change(old), false, mcp.is_latest("s1", old));
        let for_new =
            crate::mcp_edit::needs_new_process(&change(new), false, mcp.is_latest("s1", new));
        let codex_changed = crate::mcp_edit::needs_new_process(
            &ClientChange {
                needs_restart: Vec::new(),
                added: Vec::new(),
                changed: vec![ServerName::new("keyed").unwrap()],
                ..change(new)
            },
            true,
            true,
        );

        assert!(!for_old, "a process on its way out asked for a new one");
        assert!(for_new && codex_changed);
        mcp.shutdown().await;
    }
}
