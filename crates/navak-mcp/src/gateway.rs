//! The public face of the gateway: start it, ask for status, stop or restart servers, apply
//! an edited configuration, read the call log, shut it down.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_core::mcp::{CallRecord, McpConfig, Policy, ServerName, ServerSpec, ServerStatus};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::calllog::{CallFilter, CallLog, DEFAULT_MAX_LOG_BYTES};
use crate::catalog::{Catalog, CatalogStore, Changes};
use crate::config::ClientMcpConfig;
use crate::event::GatewayEvent;
use crate::front::{ConnectionLimits, Front, serve};
use crate::grant::{GrantId, Grants, IssuedServices, LocalService};
use crate::outbound::{Outbound, OutboundOptions};
use crate::redact::{LearningSecrets, LogRedactor};
use crate::registry::Registry;
use crate::secret::{NoSecrets, SecretSource};
use crate::slot::{Shared, Slot};
use crate::{Error, Result};

/// Events buffered per subscriber before the slowest one starts missing them.
const EVENT_CAPACITY: usize = 64;
/// Shortest accepted token, in bytes.
const MIN_TOKEN_LEN: usize = 16;
/// Default life of an idle client session. Generous, because a client that loses its
/// session has to notice and initialize again, and sessions cost a few kilobytes.
pub const DEFAULT_SESSION_KEEP_ALIVE: Duration = Duration::from_secs(60 * 60);

/// How running servers are watched and restarted. The same for every server of a gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Supervision {
    /// How often a running server is probed with a real request. Zero turns probing off.
    pub probe_interval: Duration,
    /// How long a probe may take before it counts as a miss.
    pub probe_timeout: Duration,
    /// Consecutive misses that count as a crash.
    pub probe_misses: u32,
    /// Delay before the first restart attempt after a failure; doubles with each further one.
    pub backoff_base: Duration,
    /// Longest delay between attempts.
    pub backoff_max: Duration,
    /// A server that ran this long before failing starts over at `backoff_base`.
    pub healthy_after: Duration,
    /// Consecutive failures after which the gateway stops retrying on its own.
    pub max_failures: u32,
    /// Longest a catalog discovery (every `*/list` of a running server) may take.
    pub discovery_timeout: Duration,
    /// When a reload changes or removes a server, how long requests already running on it
    /// may still take before its process is stopped under them. New requests are refused
    /// from the start of the reload, with a message saying they were not sent.
    pub reload_drain: Duration,
}

impl Default for Supervision {
    fn default() -> Self {
        Self {
            probe_interval: Duration::from_secs(30),
            probe_timeout: Duration::from_secs(10),
            probe_misses: 2,
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(300),
            healthy_after: Duration::from_secs(120),
            max_failures: 8,
            discovery_timeout: Duration::from_secs(60),
            reload_drain: Duration::from_secs(10),
        }
    }
}

/// How the gateway is started.
pub struct GatewayOptions {
    /// Address to listen on. Must be a loopback address; port `0` picks a free port.
    pub bind: SocketAddr,
    /// The operator credential: a bearer token that opens every server and takes the client
    /// id from `X-Navak-Session`. Random per gateway instance, at least 16 bytes, never
    /// written to a client file. Agent sessions get credentials of their own from
    /// [`Gateway::client_config`].
    pub token: String,
    /// Directory holding the cached catalogs, one JSON file per server.
    pub catalog_dir: PathBuf,
    /// Where secret environment variables and headers come from.
    pub secrets: Arc<dyn SecretSource>,
    /// Directory of the call log file; `None` keeps the log in memory only.
    pub call_log_dir: Option<PathBuf>,
    /// Size at which the call log file is rotated.
    pub call_log_max_bytes: u64,
    /// How long an idle client session survives.
    pub session_keep_alive: Duration,
    /// Health probes and restart backoff.
    pub supervision: Supervision,
    /// The decision point before `tools/call`. Off by default.
    pub outbound: OutboundOptions,
    /// Bounds on the connections of the HTTP side.
    pub connections: ConnectionLimits,
    /// Secret values masked in the call log, the status and the gateway's own log lines.
    /// Every value the gateway reads from [`GatewayOptions::secrets`] is added to it, so
    /// the owner of the set (the engine) masks those values too.
    pub known: navak_redact::SharedKnown,
}

impl GatewayOptions {
    /// Options listening on `127.0.0.1` at a free port, with no secrets and the call log in
    /// memory only.
    pub fn new(token: impl Into<String>, catalog_dir: impl Into<PathBuf>) -> Self {
        Self {
            bind: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            token: token.into(),
            catalog_dir: catalog_dir.into(),
            secrets: Arc::new(NoSecrets),
            call_log_dir: None,
            call_log_max_bytes: DEFAULT_MAX_LOG_BYTES,
            session_keep_alive: DEFAULT_SESSION_KEEP_ALIVE,
            supervision: Supervision::default(),
            outbound: OutboundOptions::default(),
            connections: ConnectionLimits::default(),
            known: navak_redact::SharedKnown::new(),
        }
    }
}

impl fmt::Debug for GatewayOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayOptions")
            .field("bind", &self.bind)
            .field("token", &"<redacted>")
            .field("catalog_dir", &self.catalog_dir)
            .field("call_log_dir", &self.call_log_dir)
            .field("supervision", &self.supervision)
            .field("outbound", &self.outbound)
            .field("connections", &self.connections)
            .finish_non_exhaustive()
    }
}

/// What [`Gateway::reload`] changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReloadReport {
    /// Servers served now that were not before.
    pub added: Vec<ServerName>,
    /// Servers no longer served; they were stopped.
    pub removed: Vec<ServerName>,
    /// Servers whose spec changed; they were stopped and start again on the next call.
    pub changed: Vec<ServerName>,
    /// Servers left untouched.
    pub unchanged: Vec<ServerName>,
    /// Every connected agent process whose view changed, and how.
    pub clients: Vec<ClientChange>,
}

/// How the servers one agent process sees changed with a reload or a profile switch.
///
/// The process keeps its credential. Servers it lost are refused to it at once and its
/// clients are told to re-read their lists (`notifications/*/list_changed`); a server whose
/// definition changed is answered by the new definition from the next request on. A server it
/// gained is open to it at once, but if its address was not in the configuration the process
/// was started with ([`needs_restart`](Self::needs_restart)), the agent cannot know it until it
/// starts again with a new configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientChange {
    /// The client id the credential stands for: a Navak session id.
    pub client: String,
    /// The credential: newer credentials have larger ids, so a caller can tell a change of
    /// the process it last started from one of a process on its way out.
    pub grant: GrantId,
    /// The profile the credential follows now.
    pub profile: String,
    /// Every server it may reach now.
    pub servers: Vec<ServerName>,
    /// Servers it may reach now and could not before.
    pub added: Vec<ServerName>,
    /// Servers it could reach before and may not now.
    pub removed: Vec<ServerName>,
    /// Servers it reaches before and after whose definition changed.
    pub changed: Vec<ServerName>,
    /// Added servers whose address the agent process was never given.
    pub needs_restart: Vec<ServerName>,
}

/// A running gateway.
///
/// Dropping it without [`Gateway::shutdown`] still stops everything: the listener and the
/// sessions end, and every server process tree dies with its job object.
pub struct Gateway {
    front: Arc<Front>,
    desktop: std::sync::OnceLock<Arc<crate::DesktopSlot>>,
    addr: SocketAddr,
    grants: Arc<Grants>,
    registry: Arc<Registry>,
    shared: Arc<Shared>,
    config: Mutex<McpConfig>,
    /// Profiles clients were moved to by [`Gateway::set_client_profile`]. Held while a
    /// credential is issued and while credentials are recomputed, so a credential issued
    /// at the same time as a reload or a profile switch never keeps the old set.
    issuing: Mutex<HashMap<String, String>>,
    /// Serializes reloads.
    reloading: tokio::sync::Mutex<()>,
    closing: CancellationToken,
    listener: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let servers: Vec<ServerName> = self
            .registry
            .slots()
            .iter()
            .map(|slot| slot.name().clone())
            .collect();
        f.debug_struct("Gateway")
            .field("addr", &self.addr)
            .field("servers", &servers)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    /// Loads cached catalogs and starts listening. Starts no server.
    ///
    /// Disabled servers are left out entirely: their endpoints answer 404.
    ///
    /// # Errors
    ///
    /// - [`Error::InvalidConfig`] if the token is too short or the address is not loopback.
    /// - [`Error::Config`] if the configuration is inconsistent.
    /// - [`Error::Bind`] if the address cannot be bound.
    pub async fn start(config: McpConfig, options: GatewayOptions) -> Result<Self> {
        if options.token.len() < MIN_TOKEN_LEN {
            return Err(Error::InvalidConfig(format!(
                "the token must be at least {MIN_TOKEN_LEN} bytes"
            )));
        }
        if !options.bind.ip().is_loopback() {
            return Err(Error::InvalidConfig(format!(
                "the gateway listens on loopback only, not {}",
                options.bind.ip()
            )));
        }
        config.validate()?;
        // rmcp's HTTP client panics when no rustls provider is installed; install ours before
        // any upstream or embedding code builds one.
        crate::tls::ensure_provider();
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let closing = CancellationToken::new();
        // Compiled once here; every logged text and every value read from the store meet it.
        let redact = Arc::new(LogRedactor::new(options.known));
        let shared = Arc::new(Shared {
            secrets: Arc::new(LearningSecrets::new(options.secrets, redact.clone())),
            store: CatalogStore::new(options.catalog_dir),
            events,
            closing: closing.clone(),
            calls: CallLog::new(
                options.call_log_dir,
                options.call_log_max_bytes,
                redact.clone(),
            ),
            outbound: Outbound::new(options.outbound, redact.clone()),
            redact,
            supervision: options.supervision,
        });
        let registry = Registry::new(closing.clone(), options.session_keep_alive);
        for spec in config.servers.iter().filter(|spec| spec.enabled) {
            registry.insert(new_slot(&shared, &registry, spec.clone()).await);
        }
        let listener = TcpListener::bind(options.bind)
            .await
            .map_err(|source| Error::Bind {
                addr: options.bind,
                source,
            })?;
        let addr = listener.local_addr().map_err(|source| Error::Bind {
            addr: options.bind,
            source,
        })?;
        let grants = Arc::new(Grants::new(options.token));
        let front = Arc::new(Front::new(grants.clone(), registry.clone()));
        let listener = tokio::spawn(serve(
            listener,
            front.clone(),
            closing.clone(),
            options.connections,
        ));
        tracing::info!(%addr, servers = registry.slots().len(), "MCP gateway listening");
        Ok(Self {
            front,
            desktop: std::sync::OnceLock::new(),
            addr,
            grants,
            registry,
            shared,
            config: Mutex::new(config),
            issuing: Mutex::new(HashMap::new()),
            reloading: tokio::sync::Mutex::new(()),
            closing,
            listener: Mutex::new(Some(listener)),
        })
    }

    /// Registers the session-local stdio desktop service before issuing agent configurations.
    /// There is no HTTP endpoint for this slot.
    ///
    /// # Errors
    /// Returns an error for a duplicate registration.
    pub fn install_desktop(&self) -> Result<Arc<crate::DesktopSlot>> {
        let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
        let name = crate::DesktopSlot::available_name(&self.config(), None)?;
        let slot = Arc::new(crate::DesktopSlot::new(
            name,
            self.shared.events.clone(),
            self.closing.clone(),
        ));
        self.desktop
            .set(Arc::clone(&slot))
            .map_err(|_| Error::InvalidConfig("desktop service already installed".into()))?;
        Ok(slot)
    }

    /// The current catalog name of the registered local service.
    pub fn desktop_name(&self) -> Option<ServerName> {
        self.desktop.get().map(|slot| slot.name())
    }

    /// Installs the engine-owned artifact service before issuing session configurations.
    ///
    /// # Errors
    ///
    /// Returns an error if the service has already been installed.
    pub fn install_artifacts(&self, backend: Arc<dyn crate::ArtifactBackend>) -> Result<()> {
        let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
        if self.front.artifacts.get().is_some() {
            return Err(Error::InvalidConfig(
                "artifact service already installed".into(),
            ));
        }
        for service in LocalService::ALL {
            if service == LocalService::Browser
                && backend.local_preview().is_none()
                && backend.native_browser().is_none()
            {
                continue;
            }
            let name =
                ServerName::new(service.name()).map_err(|e| Error::InvalidConfig(e.to_string()))?;
            let endpoint = crate::artifacts::ArtifactEndpoint::new(
                service,
                name,
                backend.clone(),
                self.shared.outbound.clone(),
                self.closing.child_token(),
                self.shared.events.clone(),
            );
            let slot = match service {
                LocalService::Artifacts => &self.front.artifacts,
                LocalService::Browser => &self.front.browser,
            };
            slot.set(endpoint).map_err(|_| {
                Error::InvalidConfig("engine-local service already installed".into())
            })?;
        }
        Ok(())
    }

    fn local_name(
        &self,
        kind: LocalService,
        config: &McpConfig,
        profile: &str,
    ) -> Option<&ServerName> {
        let service = self.front.local(kind)?;
        (service.available.load(std::sync::atomic::Ordering::Acquire)
            && profile == navak_core::mcp::ALL_PROFILE
            && !config.servers.iter().any(|s| s.name == service.name))
        .then_some(&service.name)
    }

    pub(crate) async fn approved_artifact(
        &self,
        service: LocalService,
        tool: &str,
        arguments: Option<rmcp::model::JsonObject>,
        fingerprint: &str,
        timeout: std::time::Duration,
    ) -> std::result::Result<rmcp::model::CallToolResult, crate::ApprovedError> {
        let endpoint = self
            .front
            .local(service)
            .filter(|e| e.available.load(std::sync::atomic::Ordering::Acquire))
            .ok_or(crate::ApprovedError::ToolChanged(
                "local artifact service unavailable",
            ))?;
        let _permit = endpoint
            .admission
            .try_acquire()
            .map_err(|_| crate::ApprovedError::NotSent("artifact library is busy".into()))?;
        endpoint
            .handler
            .approved(self.grants.live(), tool, arguments, fingerprint, timeout)
            .await
    }

    /// The address the gateway listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The URL clients use for `server`: `http://127.0.0.1:<port>/<server>/mcp`.
    pub fn url(&self, server: &ServerName) -> String {
        format!("http://{}/{server}/mcp", self.addr)
    }

    /// The configuration in effect.
    pub fn config(&self) -> McpConfig {
        self.config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A snapshot of every served server, ordered by name.
    pub fn status(&self) -> Vec<ServerStatus> {
        let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut status: Vec<_> = self
            .registry
            .slots()
            .iter()
            .map(|slot| slot.status())
            .collect();
        if let Some(slot) = self.desktop.get() {
            let local = slot.status();
            if local.lease_holder.is_some() || local.in_flight != 0 || !local.queue.is_empty() {
                status.push(local);
                status.sort_by(|a, b| a.name.cmp(&b.name));
            }
        }
        if let Some(local) = self
            .front
            .browser
            .get()
            .filter(|e| e.available.load(std::sync::atomic::Ordering::Acquire))
            .and_then(|e| e.handler.status())
        {
            status.push(local);
            status.sort_by(|a, b| a.name.cmp(&b.name));
        }
        status
    }

    /// Subscribes to state, catalog and queue changes.
    pub fn subscribe(&self) -> broadcast::Receiver<GatewayEvent> {
        self.shared.events.subscribe()
    }

    /// The newest call records matching `filter`, newest first, at most `limit`.
    pub fn calls(&self, filter: &CallFilter, limit: usize) -> Vec<CallRecord> {
        self.shared.calls.recent(filter, limit)
    }

    /// Whether this exact server currently has a usable OAuth grant.
    pub fn oauth_connected(&self, name: &ServerName) -> bool {
        self.slot(name)
            .is_ok_and(|slot| slot.spec().oauth && slot.catalog_accessible())
    }

    /// Install the committed access only on the original server configuration. The owner
    /// checks its live desktop registration while running the short publication closure.
    pub async fn install_oauth_for_desktop(
        &self,
        selected: &ServerSpec,
        client: &crate::oauth::token::RegisteredClient,
        access: crate::oauth::token::AccessToken,
        publish: impl FnOnce(Box<dyn FnOnce() + '_>) + Send,
    ) -> Result<()> {
        let _serial = self.reloading.lock().await;
        let slot = self.slot(&selected.name)?;
        if slot.spec() != selected {
            return Err(crate::upstream::oauth::unavailable(selected));
        }
        let http = crate::upstream::oauth::OAuthHttp::from_builder(
            selected,
            client.clone(),
            access,
            reqwest::Client::builder(),
            &self.shared.redact,
        )?;
        slot.replace_oauth_if(Some(http), publish).await
    }

    /// Retire the previous account before exchanging another login for this exact server.
    pub async fn prepare_oauth_exchange(&self, selected: &ServerSpec) -> Result<()> {
        let _serial = self.reloading.lock().await;
        let slot = self.slot(&selected.name)?;
        if !selected.oauth || slot.spec() != selected {
            return Err(crate::upstream::oauth::unavailable(selected));
        }
        if slot.catalog_accessible() {
            slot.replace_oauth(None).await?;
        }
        Ok(())
    }

    /// Install or replace the owner's access after a code exchange or refresh.
    /// The next request uses the named connector's new account.
    pub async fn install_oauth_access(
        &self,
        name: &ServerName,
        client: &crate::oauth::token::RegisteredClient,
        access: crate::oauth::token::AccessToken,
    ) -> Result<()> {
        self.install_oauth_with_client(name, client, access, reqwest::Client::builder())
            .await
    }

    pub(crate) async fn install_oauth_with_client(
        &self,
        name: &ServerName,
        client: &crate::oauth::token::RegisteredClient,
        access: crate::oauth::token::AccessToken,
        http: reqwest::ClientBuilder,
    ) -> Result<()> {
        let _serial = self.reloading.lock().await;
        let slot = self.slot(name)?;
        let http = crate::upstream::oauth::OAuthHttp::from_builder(
            slot.spec(),
            client.clone(),
            access,
            http,
            &self.shared.redact,
        )?;
        slot.replace_oauth(Some(http)).await
    }

    /// Revoke access for subsequent requests and close the named OAuth session.
    pub async fn clear_oauth_access(&self, name: &ServerName) -> Result<()> {
        let _serial = self.reloading.lock().await;
        self.slot(name)?.replace_oauth(None).await
    }

    /// Stops a server now; its process tree is gone when this returns. The next request
    /// starts it again, and connected clients keep their sessions.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownServer`] if no served server has this name.
    pub async fn stop_server(&self, name: &ServerName) -> Result<()> {
        self.slot(name)?.stop().await;
        Ok(())
    }

    /// Stops a server and starts it again, forgetting earlier failures and backoff.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownServer`] for an unknown name, or the start failure.
    pub async fn restart_server(&self, name: &ServerName) -> Result<()> {
        self.slot(name)?.restart().await
    }

    /// Ends the `exclusive` lease `client` holds on `server`. Returns whether it held one.
    ///
    /// A request of `client` that is still running keeps the server until it finishes; nobody
    /// else is admitted before that.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownServer`] for an unknown name.
    pub fn release(&self, server: &ServerName, client: &str) -> Result<bool> {
        let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = self.desktop.get()
            && slot.name() == *server
            && self.registry.slot(server.as_str()).is_none()
        {
            return Ok(slot.release(client));
        }
        Ok(self.slot(server)?.scheduler().release(client))
    }

    /// The `--mcp-config` object giving one agent process the servers of `profile`
    /// ([`ALL_PROFILE`](navak_core::mcp::ALL_PROFILE) for every enabled server).
    ///
    /// It carries a new credential bound to `client_id` and to the servers of `profile`: other
    /// servers answer it 404, and every request with it counts as `client_id`. The set follows
    /// the profile: a reload that edits the profile or its servers, or
    /// [`Gateway::set_client_profile`], widens or narrows it (see [`ClientChange`]). Revoke it
    /// with [`Gateway::detach`] when the process is gone.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] if no profile has this name.
    pub fn client_config(&self, profile: &str, client_id: &str) -> Result<ClientMcpConfig> {
        self.client_config_noting(profile, client_id, |_| ())
    }

    /// [`Gateway::client_config`] that calls `issued` with the new credential before any
    /// reload or profile switch can see it: a caller that tracks the newest credential of each
    /// client records it there, so a change reported for an older credential is never taken
    /// for one of this process. `issued` must not call into the gateway.
    ///
    /// # Errors
    ///
    /// As [`Gateway::client_config`].
    pub fn client_config_noting(
        &self,
        profile: &str,
        client_id: &str,
        issued: impl FnOnce(GrantId),
    ) -> Result<ClientMcpConfig> {
        let issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
        // A switch that ran while the caller read the session's profile wins.
        let profile = issuing.get(client_id).map_or(profile, String::as_str);
        let config = self.config();
        let specs = config.profile_servers(profile)?;
        let mut names: BTreeSet<ServerName> = specs.iter().map(|spec| spec.name.clone()).collect();
        let mut servers: Vec<(String, String)> = specs
            .iter()
            .map(|spec| (spec.name.to_string(), self.url(&spec.name)))
            .collect();
        // Preserve explicitly configured services of this name and the scope of named profiles.
        // A distinct internal path keeps an old process bound to the service it was given.
        let artifacts = self.local_name(LocalService::Artifacts, &config, profile);
        let browser = self.local_name(LocalService::Browser, &config, profile);
        for (kind, name) in [
            (LocalService::Artifacts, artifacts),
            (LocalService::Browser, browser),
        ] {
            if let Some(name) = name {
                names.insert(name.clone());
                servers.push((
                    name.to_string(),
                    format!("http://{}{}", self.addr, kind.path()),
                ));
            }
        }
        servers.sort_by(|a, b| a.0.cmp(&b.0));
        let (token, grant) = self.grants.issue_for(
            client_id,
            Some(profile.to_owned()),
            names,
            IssuedServices {
                artifacts: artifacts.is_some(),
                browser: browser.is_some(),
            },
        );
        issued(grant);
        drop(issuing);
        Ok(ClientMcpConfig::build(
            servers
                .iter()
                .map(|(name, url)| (name.as_str(), url.clone())),
            &token,
            grant,
            artifacts.map(ServerName::as_str),
            browser.map(ServerName::as_str),
        ))
    }

    /// The process a [`ClientMcpConfig`] was made for is gone: its credential stops working
    /// at once, and, unless another live credential stands for the same client, every
    /// `exclusive` lease of that client ends (after its running requests, see
    /// [`Gateway::release`]). Returns the servers whose lease ended.
    pub fn detach(&self, grant: GrantId) -> Vec<ServerName> {
        let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(client) = self.grants.revoke(grant) else {
            return Vec::new();
        };
        self.registry.forget_grant(grant);
        if self.grants.has_client(&client) {
            return Vec::new();
        }
        let mut released: Vec<_> = self
            .registry
            .slots()
            .into_iter()
            .filter(|slot| slot.spec().policy == Policy::Exclusive)
            .filter(|slot| slot.scheduler().release(&client))
            .map(|slot| slot.name().clone())
            .collect();
        if let Some(slot) = self.desktop.get()
            && slot.release(&client)
        {
            released.push(slot.name());
        }
        released
    }

    /// Applies an edited configuration without restarting the gateway or changing its address.
    ///
    /// Unchanged servers keep running. Removed and disabled servers are stopped and their
    /// endpoints answer 404 to new clients. A server whose spec changed is stopped and starts
    /// again with the new spec on its next call; its connected clients keep their sessions.
    /// Requests running on a changed or removed server get
    /// [`Supervision::reload_drain`] to finish first; new requests to it are refused meanwhile,
    /// with a message saying they were not sent. Every credential issued for a profile then
    /// follows the new configuration ([`ReloadReport::clients`]), and the clients that see a
    /// different set of servers or a redefined server are told to re-read their lists.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] if the new configuration is inconsistent; nothing changes then.
    pub async fn reload(&self, config: McpConfig) -> Result<ReloadReport> {
        config.validate()?;
        let _one_reload = self.reloading.lock().await;
        let desktop_name = if let Some(slot) = self.desktop.get() {
            let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
            // A session prepared during the reload may still have the earlier HTTP servers.
            // Move away from all names in both configurations before adding any external slot.
            slot.update_name(crate::DesktopSlot::available_name(
                &config,
                Some(&self.config()),
            )?);
            Some(crate::DesktopSlot::available_name(&config, None)?)
        } else {
            None
        };
        // Withdraw the local identity before publishing any external slot of the same name.
        let available = |kind: LocalService| {
            !config
                .servers
                .iter()
                .any(|spec| spec.name.as_str() == kind.name())
        };
        {
            let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
            for kind in LocalService::ALL {
                if !available(kind)
                    && let Some(endpoint) = self.front.local(kind)
                {
                    endpoint
                        .available
                        .store(false, std::sync::atomic::Ordering::Release);
                    for grant in self.grants.live() {
                        grant.set_local(kind, false);
                    }
                }
            }
        }
        let mut report = ReloadReport::default();
        let mut gone: Vec<(ServerName, Option<Arc<Catalog>>)> = Vec::new();
        let mut stops = JoinSet::new();
        let wanted: Vec<&ServerSpec> = config.servers.iter().filter(|spec| spec.enabled).collect();
        for slot in self.registry.slots() {
            if !wanted.iter().any(|spec| spec.name == *slot.name()) {
                report.removed.push(slot.name().clone());
                if let Some(old) = self.registry.remove(slot.name()) {
                    gone.push((old.name().clone(), old.cached_catalog()));
                    stops.spawn(async move { old.retire(true).await });
                }
            }
        }
        let mut replacing = Vec::new();
        for spec in wanted {
            match self.registry.slot(spec.name.as_str()) {
                // The same setup over edited files is a new server: its slot would refuse to
                // start for good.
                Some(current) if current.spec() == spec && current.runs_files_as_applied() => {
                    report.unchanged.push(spec.name.clone());
                }
                Some(current) => {
                    report.changed.push(spec.name.clone());
                    gone.push((spec.name.clone(), current.cached_catalog()));
                    let old = current.clone();
                    stops.spawn(async move { old.retire(false).await });
                    replacing.push((current, spec.clone()));
                }
                None => {
                    report.added.push(spec.name.clone());
                    self.registry
                        .insert(new_slot(&self.shared, &self.registry, spec.clone()).await);
                }
            }
        }
        // Narrowed before anything waits: a server a profile lost is refused from now on,
        // not only once a busy changed server has drained. Widening waits for the end.
        let befores = {
            let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
            *self.config.lock().unwrap_or_else(PoisonError::into_inner) = config.clone();
            if let (Some(slot), Some(name)) = (self.desktop.get(), desktop_name) {
                slot.update_name(name);
            }
            self.narrow(&config)
        };
        // Drained and stopped together, so one slow call does not hold up the others.
        while stops.join_next().await.is_some() {}
        for (current, spec) in replacing {
            let slot = new_slot(&self.shared, &self.registry, spec).await;
            // Clients listed the old catalog; the first one of the new spec is
            // compared with it, and they hear about any difference.
            slot.set_baseline(current.cached_catalog());
            self.registry.replace(slot);
        }
        let (clients, mut notices) = {
            let _issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
            for kind in LocalService::ALL {
                if let Some(endpoint) = self.front.local(kind) {
                    endpoint
                        .available
                        .store(available(kind), std::sync::atomic::Ordering::Release);
                }
            }
            self.regrant(&config, &report.changed, None, &befores)
        };
        report.clients = clients;
        // Everyone who listed a server that is gone or redefined re-reads it.
        notices.extend(gone.into_iter().map(|(name, catalog)| Notice {
            server: name,
            grant: None,
            changes: Changes::all_of(catalog.as_deref()),
        }));
        self.send_notices(notices);
        tracing::info!(?report, "MCP configuration reloaded");
        Ok(report)
    }

    /// Moves every live credential of `client` to `profile`: from now on they open the servers
    /// of that profile, follow its edits, and their clients are told about servers that left
    /// or came back. Returns one entry per credential.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] if no profile has this name; nothing changes then.
    pub async fn set_client_profile(
        &self,
        client: &str,
        profile: &str,
    ) -> Result<Vec<ClientChange>> {
        let _one_reload = self.reloading.lock().await;
        let config = self.config();
        config.profile_servers(profile)?;
        let (clients, notices) = {
            let mut issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
            issuing.insert(client.to_owned(), profile.to_owned());
            self.regrant(&config, &[], Some((client, profile)), &HashMap::new())
        };
        self.send_notices(notices);
        Ok(clients)
    }

    /// Forgets the profile `client` was moved to: its session is gone.
    pub fn forget_client(&self, client: &str) {
        self.issuing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(client);
    }

    /// Takes from every credential that follows a profile the servers `config` no longer
    /// gives it, and returns what each opened before.
    fn narrow(&self, config: &McpConfig) -> HashMap<GrantId, BTreeSet<ServerName>> {
        let mut befores = HashMap::new();
        for grant in self.grants.live() {
            let Some(profile) = grant.profile() else {
                continue;
            };
            let mut now: BTreeSet<ServerName> = config
                .profile_servers(&profile)
                .map(|specs| specs.iter().map(|spec| spec.name.clone()).collect())
                .unwrap_or_default();
            for kind in LocalService::ALL {
                now.extend(self.local_name(kind, config, &profile).cloned());
            }
            befores.insert(grant.id, grant.keep_only(&now));
        }
        befores
    }

    /// Recomputes the servers of every live credential that follows a profile, or with
    /// `target` only those of one client, moved to another profile. `befores` holds what
    /// credentials opened before an earlier [`Gateway::narrow`] of the same change.
    fn regrant(
        &self,
        config: &McpConfig,
        changed: &[ServerName],
        target: Option<(&str, &str)>,
        befores: &HashMap<GrantId, BTreeSet<ServerName>>,
    ) -> (Vec<ClientChange>, Vec<Notice>) {
        let mut clients = Vec::new();
        let mut notices = Vec::new();
        for grant in self.grants.live() {
            let profile = match target {
                Some((client, profile)) if grant.client == client => profile.to_owned(),
                Some(_) => continue,
                None => match grant.profile() {
                    Some(profile) => profile,
                    // A fixed set: nothing follows it.
                    None => continue,
                },
            };
            // A profile that is gone opens nothing; the engine refuses to remove one in use.
            let mut now: BTreeSet<ServerName> = config
                .profile_servers(&profile)
                .map(|specs| specs.iter().map(|spec| spec.name.clone()).collect())
                .unwrap_or_default();
            for kind in LocalService::ALL {
                let name = self.local_name(kind, config, &profile);
                now.extend(name.cloned());
                grant.set_local(kind, name.is_some());
            }
            let moved = target.map(|_| profile.clone());
            let current = grant.set(moved, now.clone());
            let before = befores.get(&grant.id).cloned().unwrap_or(current);
            let added: Vec<ServerName> = now.difference(&before).cloned().collect();
            let removed: Vec<ServerName> = before.difference(&now).cloned().collect();
            let changed: Vec<ServerName> = changed
                .iter()
                .filter(|name| before.contains(*name) && now.contains(*name))
                .cloned()
                .collect();
            let needs_restart: Vec<ServerName> = added
                .iter()
                .filter(|name| !grant.known.contains(*name))
                .cloned()
                .collect();
            if target.is_none() && added.is_empty() && removed.is_empty() && changed.is_empty() {
                continue;
            }
            // Servers it lost that are still served (a removed one is announced to all), and
            // servers it got back whose address it has.
            for name in removed
                .iter()
                .filter(|name| self.registry.serves(name.as_str()))
                .chain(added.iter().filter(|name| grant.known.contains(*name)))
            {
                let catalog = self
                    .registry
                    .slot(name.as_str())
                    .and_then(|slot| slot.cached_catalog());
                notices.push(Notice {
                    server: name.clone(),
                    grant: Some(grant.id),
                    changes: Changes::all_of(catalog.as_deref()),
                });
            }
            clients.push(ClientChange {
                client: grant.client.clone(),
                grant: grant.id,
                profile,
                servers: now.iter().cloned().collect(),
                added,
                removed,
                changed,
                needs_restart,
            });
        }
        (clients, notices)
    }

    /// Sends list-changed notifications in the background: a slow client must not hold up a
    /// reload, and a notification only asks the client to read its lists again.
    fn send_notices(&self, notices: Vec<Notice>) {
        if notices.is_empty() {
            return;
        }
        let registry = self.registry.clone();
        let closing = self.closing.clone();
        tokio::spawn(async move {
            let send = async {
                // One notice per server and listener, the changes of all merged.
                let mut merged: BTreeMap<(ServerName, Option<GrantId>), Changes> = BTreeMap::new();
                for notice in notices {
                    let entry = merged.entry((notice.server, notice.grant)).or_default();
                    entry.tools |= notice.changes.tools;
                    entry.resources |= notice.changes.resources;
                    entry.prompts |= notice.changes.prompts;
                }
                for ((server, grant), changes) in merged {
                    if !changes.any() {
                        continue;
                    }
                    let audience = registry.audience(&server);
                    match grant {
                        Some(grant) => audience.notify_grant(grant, changes).await,
                        None => audience.notify(changes).await,
                    }
                }
            };
            tokio::select! {
                biased;
                () = closing.cancelled() => {}
                () = send => {}
            }
        });
    }

    /// Stops accepting requests and ends client sessions even if IPC calls still hold the
    /// gateway. The listener and all server shutdowns share one `timeout`.
    pub async fn shutdown(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        self.closing.cancel();
        self.grants.revoke_all();
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let all = async {
            let mut stops = JoinSet::new();
            for slot in self.registry.slots() {
                stops.spawn(async move { slot.stop().await });
            }
            if let Some(listener) = listener {
                let _ = listener.await;
            }
            // Dropping the set on timeout aborts unfinished stops and drops their job objects.
            while stops.join_next().await.is_some() {}
        };
        if tokio::time::timeout_at(deadline, all).await.is_err() {
            tracing::warn!("MCP gateway did not stop within {timeout:?}");
        }
        self.shared.calls.shutdown(deadline).await;
    }

    /// `text` whole with its secrets masked: the gateway's rules and every secret value it
    /// has read for a server. For what a person reads (a held call, an answer of a server);
    /// nothing is cut.
    pub fn mask_text(&self, text: &str) -> String {
        self.shared.redact.redact_whole(text)
    }

    pub(crate) fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Orders a single upstream dispatch poll against changes to the session's
    /// profile and its server list. No lock is kept while the connection waits.
    pub(crate) fn with_profile_server<T>(
        &self,
        session: &str,
        profile: &str,
        spec: &ServerSpec,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        let issuing = self.issuing.lock().unwrap_or_else(PoisonError::into_inner);
        if self.closing.is_cancelled() || issuing.get(session).is_some_and(|p| p != profile) {
            return None;
        }
        let config = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        config
            .profile_servers(profile)
            .ok()?
            .contains(&spec)
            .then(action)
    }

    fn slot(&self, name: &ServerName) -> Result<Arc<Slot>> {
        self.registry
            .slot(name.as_str())
            .ok_or_else(|| Error::UnknownServer(name.clone()))
    }
}

/// A list-changed notification to send: to every listener of `server`, or only to those of
/// one credential.
struct Notice {
    server: ServerName,
    grant: Option<GrantId>,
    changes: Changes,
}

async fn new_slot(shared: &Arc<Shared>, registry: &Registry, spec: ServerSpec) -> Arc<Slot> {
    let hash = crate::spec::identity_hash(&spec);
    let catalog = if spec.oauth {
        None
    } else {
        shared.store.load(&spec.name, &hash).await
    };
    let audience = registry.audience(&spec.name);
    Slot::new(spec, shared.clone(), audience, catalog)
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.closing.cancel();
        self.grants.revoke_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::mcp::Transport;

    #[tokio::test]
    async fn desktop_publication_requires_the_original_configuration_and_live_lease() {
        use crate::oauth::{
            ConnectorMetadata,
            token::{AccessToken, RegisteredClient},
        };
        let dir = tempfile::tempdir().unwrap();
        let mut spec = ServerSpec::new(
            ServerName::new("linear").unwrap(),
            Transport::Http {
                url: "https://mcp.example.test/mcp".into(),
                headers: Default::default(),
                secret_headers: Vec::new(),
            },
        );
        spec.oauth = true;
        let gateway = Gateway::start(
            McpConfig {
                servers: vec![spec.clone()],
                profiles: Vec::new(),
            },
            GatewayOptions::new("test-operator-credential", dir.path()),
        )
        .await
        .unwrap();
        let token = reqwest::Url::parse("https://issuer.example.test/token").unwrap();
        let metadata = ConnectorMetadata {
            resource: "https://mcp.example.test/mcp".into(),
            issuer: "https://issuer.example.test".into(),
            token_endpoint: token.clone(),
            authorization_endpoint: reqwest::Url::parse("https://issuer.example.test/authorize")
                .unwrap(),
            registration_endpoint: None,
            authorization_response_iss_parameter_supported: false,
        };
        let client = RegisteredClient::provisioned(&spec, &metadata, &token, "fixture").unwrap();
        let bearer = || AccessToken::upstream_fixture(&client, "fixture-access", None);
        assert!(
            gateway
                .install_oauth_for_desktop(&spec, &client, bearer(), |_| {})
                .await
                .is_err()
        );
        assert!(!gateway.oauth_connected(&spec.name));
        let mut stale = spec.clone();
        stale.idle_stop_seconds += 1;
        assert!(
            gateway
                .install_oauth_for_desktop(&stale, &client, bearer(), |_| panic!(
                    "stale configuration reached publication"
                ))
                .await
                .is_err()
        );
        gateway
            .install_oauth_for_desktop(&spec, &client, bearer(), |publish| publish())
            .await
            .unwrap();
        assert!(gateway.oauth_connected(&spec.name));
        gateway.clear_oauth_access(&spec.name).await.unwrap();
        assert!(!gateway.oauth_connected(&spec.name));
        gateway.shutdown(Duration::from_secs(1)).await;
    }

    #[tokio::test]
    async fn a_new_credential_should_be_noted_before_a_reload_or_switch_can_see_it() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::start(
            McpConfig::default(),
            GatewayOptions::new("test-operator-credential", dir.path()),
        )
        .await
        .unwrap();
        let mut noted = None;

        let config = gateway
            .client_config_noting(navak_core::mcp::ALL_PROFILE, "s1", |grant| {
                // A reload's regrant and a profile switch take this lock: they wait.
                let locked = gateway.issuing.try_lock().is_err();
                noted = Some((grant, locked));
            })
            .unwrap();

        assert_eq!(noted, Some((config.grant(), true)));
    }

    #[tokio::test]
    async fn a_call_to_a_removed_server_is_not_told_to_retry() {
        let dir = tempfile::tempdir().unwrap();
        let name = ServerName::new("removed-test").unwrap();
        let spec = ServerSpec::new(
            name.clone(),
            Transport::Http {
                url: "http://127.0.0.1:1/mcp".into(),
                headers: Default::default(),
                secret_headers: Vec::new(),
            },
        );
        let gateway = Gateway::start(
            McpConfig {
                servers: vec![spec],
                profiles: Vec::new(),
            },
            GatewayOptions::new("test-operator-credential", dir.path()),
        )
        .await
        .unwrap();
        let old = gateway.slot(&name).unwrap();
        gateway.reload(McpConfig::default()).await.unwrap();
        let error = old
            .acquire(None, &CancellationToken::new())
            .await
            .err()
            .map(|err| err.to_string())
            .unwrap_or_default();
        assert!(
            error.contains("removed") && !error.contains("try again"),
            "misleading error for a removed server: {error}"
        );
    }

    #[tokio::test]
    async fn reload_keeps_replacement_unpublished_until_old_slot_stops() {
        let dir = tempfile::tempdir().unwrap();
        let name = ServerName::new("reload-test").unwrap();
        let mut spec = ServerSpec::new(
            name.clone(),
            Transport::Http {
                url: "http://127.0.0.1:1/mcp".into(),
                headers: Default::default(),
                secret_headers: Vec::new(),
            },
        );
        let mut config = McpConfig {
            servers: vec![spec.clone()],
            profiles: Vec::new(),
        };
        let gateway = Gateway::start(
            config.clone(),
            GatewayOptions::new("test-operator-credential", dir.path()),
        )
        .await
        .unwrap();
        let old = gateway.slot(&name).unwrap();
        let run = old.hold_run_for_test().await;
        spec.policy = Policy::Serial;
        config.servers = vec![spec];

        let (report, ()) = tokio::join!(gateway.reload(config), async {
            tokio::time::timeout(Duration::from_secs(5), old.wait_until_retired_for_test())
                .await
                .unwrap();
            let visible = gateway.slot(&name).unwrap();
            assert!(
                Arc::ptr_eq(&old, &visible),
                "replacement slot is visible while the old slot cannot stop"
            );
            drop(run);
        });
        assert_eq!(report.unwrap().changed, std::slice::from_ref(&name));
        assert!(!Arc::ptr_eq(&old, &gateway.slot(&name).unwrap()));
    }
}
