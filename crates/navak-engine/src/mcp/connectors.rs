//! One interactive attempt per catalog entry, owned by the initiating desktop connection.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use navak_core::mcp::{ServerName, ServerSpec, Transport};
use navak_ipc::{
    Call, ConnectionContext, ConnectionId, Connector, ConnectorPhase as Phase, ConnectorStarted,
    ConnectorStatus, ErrorCode, McpServerSave, Reply, RpcError, SecretValue,
};
use navak_mcp::oauth::{
    self,
    authorization::{CallbackListener, PendingAuthorization},
    token::{RegisteredClient, TokenClient, TokenError},
};
use reqwest::Url;
use tokio_util::sync::CancellationToken;

use crate::handler::EngineHandler;
use oauth::slack;

mod callback;

const LINEAR: &str = "https://mcp.linear.app";
const RESOURCE: &str = "https://mcp.linear.app/mcp";
const METADATA: &str = "https://mcp.linear.app/.well-known/oauth-protected-resource/mcp";
const AUTHORIZE: &str = "https://mcp.linear.app/authorize";
const TOKEN: &str = "https://mcp.linear.app/token";
const REGISTER: &str = "https://mcp.linear.app/register";

fn unavailable() -> RpcError {
    RpcError::new(
        ErrorCode::Unavailable,
        "connector authorization unavailable",
    )
}

fn forbidden() -> RpcError {
    navak_ipc::roles::forbidden("mcp.connector")
}

fn status(phase: Phase, attempt: Option<String>) -> ConnectorStatus {
    ConnectorStatus { phase, attempt }
}

fn publication_status(refresh: navak_mcp::oauth::token::RefreshStatus, installed: bool) -> Phase {
    if installed {
        Phase::Connected
    } else if refresh == navak_mcp::oauth::token::RefreshStatus::Stored {
        Phase::Saved
    } else {
        Phase::LoginRequired
    }
}

fn active(phase: Phase) -> bool {
    matches!(phase, Phase::Preparing | Phase::Waiting | Phase::Finishing)
}

fn spec(entry: Connector) -> Result<ServerSpec, RpcError> {
    let (name, url) = match entry {
        Connector::Linear => ("linear", RESOURCE),
        Connector::Slack => ("slack", slack::TRANSPORT),
    };
    let mut spec = ServerSpec::new(
        ServerName::new(name).map_err(|_| unavailable())?,
        Transport::Http {
            url: url.into(),
            headers: Default::default(),
            secret_headers: Vec::new(),
        },
    );
    spec.oauth = true;
    Ok(spec)
}

struct Attempt {
    owner: ConnectionId,
    id: String,
    phase: Phase,
    running: bool,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct Attempts {
    linear: Slot,
    slack: Slot,
}

impl Attempts {
    fn entry(&self, selected: Connector) -> &Slot {
        match selected {
            Connector::Linear => &self.linear,
            Connector::Slack => &self.slack,
        }
    }
}

#[derive(Default)]
struct Slot(Mutex<Option<Attempt>>);

impl Slot {
    fn lock(&self) -> MutexGuard<'_, Option<Attempt>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn finish(&self, id: &str, phase: Phase) {
        if let Some(current) = self.lock().as_mut().filter(|a| a.id == id) {
            if active(current.phase) {
                current.phase = phase;
            }
            current.running = false;
        }
    }
}

async fn complete_configuration<T>(
    operation: impl Future<Output = T>,
    interrupted: impl Future<Output = Phase>,
    stopped: impl FnOnce(Phase),
) -> Result<T, Phase> {
    let mut operation = std::pin::pin!(operation);
    tokio::select! {
        biased;
        result = &mut operation => Ok(result),
        reason = interrupted => {
            stopped(reason);
            // A blocking file write may already hold the edit lock. Its fingerprint and
            // gateway application must finish under the original edit protocol.
            operation.await;
            Err(reason)
        }
    }
}

struct BrowserLogin {
    url: SecretValue,
    pending: PendingAuthorization,
    listener: CallbackListener,
}

struct Prepared {
    browser: Option<BrowserLogin>,
    client: RegisteredClient,
    transport: TokenClient,
}

async fn prepare(selected: &ServerSpec, resume: bool) -> Result<Prepared, RpcError> {
    let is_slack = selected.name.as_str() == "slack";
    let (issuer, location, authorize) = if is_slack {
        (slack::AUDIENCE, slack::METADATA, slack::AUTHORIZE)
    } else {
        (LINEAR, METADATA, AUTHORIZE)
    };
    let metadata = oauth::discover(selected, issuer, Some(location))
        .await
        .map_err(|_| unavailable())?;
    let endpoint = |s: &str| Url::parse(s).map_err(|_| unavailable());
    if metadata.authorization_endpoint != endpoint(authorize)? {
        return Err(unavailable());
    }
    let transport = TokenClient::new().map_err(|_| unavailable())?;
    if is_slack {
        let (client, login) = transport
            .prepare_slack(selected, &metadata, resume)
            .await
            .map_err(|_| unavailable())?;
        let browser = if let Some(login) = login {
            Some(BrowserLogin {
                url: SecretValue::new(login.url.expose_str().ok_or_else(unavailable)?),
                pending: login.pending,
                listener: login.listener,
            })
        } else {
            None
        };
        return Ok(Prepared {
            browser,
            client,
            transport,
        });
    }
    if resume
        && let Some(client) = transport
            .registered(selected, &metadata, &endpoint(TOKEN)?, &endpoint(REGISTER)?)
            .map_err(|_| unavailable())?
        && transport.has_refresh(&client).map_err(|_| unavailable())?
    {
        return Ok(Prepared {
            browser: None,
            client,
            transport,
        });
    }
    let mut registration = transport
        .register_or_restore(selected, &metadata, &endpoint(TOKEN)?, &endpoint(REGISTER)?)
        .await;
    while let Err(TokenError::RegistrationPending(pending)) = registration {
        tokio::time::sleep(Duration::from_millis(500)).await;
        registration = transport.retry_registration(pending).await;
    }
    let (client, listener) = registration.map_err(|_| unavailable())?;
    let (url, pending) = PendingAuthorization::begin(
        &metadata,
        &endpoint(authorize)?,
        selected,
        &client,
        &listener,
    )
    .map_err(|_| unavailable())?;
    let mut url = endpoint(url.expose_str().ok_or_else(unavailable)?)?;
    url.query_pairs_mut().append_pair("scope", "read");
    Ok(Prepared {
        browser: Some(BrowserLogin {
            url: SecretValue::new(String::from(url)),
            pending,
            listener,
        }),
        client,
        transport,
    })
}

impl EngineHandler {
    pub(crate) async fn connector_call(
        &self,
        call: Call,
        ctx: ConnectionContext,
    ) -> Result<Reply, RpcError> {
        let pid = ctx.desktop_pid().ok_or_else(forbidden)?;
        ctx.if_registered_desktop(pid, || ())
            .ok_or_else(forbidden)?;
        if let Call::ConfigureSlack(app) = &call {
            let record = oauth::token::SlackApplication::new(
                app.client_id.expose(),
                app.client_secret.expose(),
            )
            .map_err(|_| RpcError::bad_request("invalid Slack application credentials"))?;
            let transport = TokenClient::new().map_err(|_| unavailable())?;
            let mut locked = self.mcp.connectors.entry(Connector::Slack).lock();
            if locked.as_ref().is_some_and(|a| a.running)
                || self
                    .mcp
                    .gateway()?
                    .oauth_connected(&spec(Connector::Slack)?.name)
            {
                return Err(RpcError::conflict("connection is active"));
            }
            ctx.if_registered_desktop(pid, || transport.configure_slack(record))
                .ok_or_else(forbidden)?
                .map_err(|_| unavailable())?;
            self.mcp.masking.learn(app.client_secret.expose());
            *locked = None;
            return Ok(Reply::ConnectorStatus(status(Phase::Idle, None)));
        }
        let catalog = match &call {
            Call::ConnectorStart(r) | Call::ConnectorStatus(r) => r.connector,
            Call::ConnectorCancel(r) => r.connector,
            _ => return Err(forbidden()),
        };
        if catalog == Connector::Slack
            && (ctx.protocol_minor() < 68
                || !TokenClient::slack_configured().map_err(|_| unavailable())?)
        {
            let state = status(Phase::SetupRequired, None);
            return Ok(if matches!(call, Call::ConnectorStart(_)) {
                Reply::ConnectorStarted(ConnectorStarted {
                    state,
                    authorization_url: None,
                })
            } else {
                Reply::ConnectorStatus(state)
            });
        }
        let spec = spec(catalog)?;
        let slot = self.mcp.connectors.entry(catalog);
        match call {
            Call::ConnectorStart(_) => self
                .start_connector(ctx, pid, catalog)
                .await
                .map(Reply::ConnectorStarted),
            Call::ConnectorCancel(r) => {
                let mut locked = slot.lock();
                let current = locked
                    .as_mut()
                    .filter(|a| a.owner == ctx.id() && a.id == r.attempt)
                    .ok_or_else(|| RpcError::conflict("connector attempt changed"))?;
                ctx.if_registered_desktop(pid, || {
                    if matches!(current.phase, Phase::Preparing | Phase::Waiting) {
                        current.phase = Phase::Cancelled;
                        current.cancel.cancel();
                    }
                })
                .ok_or_else(forbidden)?;
                Ok(Reply::ConnectorStatus(status(
                    current.phase,
                    Some(current.id.clone()),
                )))
            }
            Call::ConnectorStatus(_) => {
                let connected = self.mcp.gateway()?.oauth_connected(&spec.name);
                let locked = slot.lock();
                let state = match locked.as_ref() {
                    Some(a) if a.phase != Phase::Connected => {
                        status(a.phase, (a.owner == ctx.id()).then(|| a.id.clone()))
                    }
                    _ if connected => status(Phase::Connected, None),
                    _ => status(Phase::Idle, None),
                };
                Ok(Reply::ConnectorStatus(state))
            }
            _ => Err(forbidden()),
        }
    }

    async fn start_connector(
        &self,
        ctx: ConnectionContext,
        pid: u32,
        entry: Connector,
    ) -> Result<ConnectorStarted, RpcError> {
        let catalog = spec(entry)?;
        let id = uuid::Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let connected = self.mcp.gateway()?.oauth_connected(&catalog.name);
        let resume;
        {
            let mut locked = self.mcp.connectors.entry(entry).lock();
            if locked.as_ref().is_some_and(|a| a.running) {
                return Err(RpcError::conflict("a connector login is already pending"));
            }
            resume = !connected
                && locked
                    .as_ref()
                    .is_none_or(|a| a.phase != Phase::LoginRequired);
            ctx.if_registered_desktop(pid, || {
                *locked = Some(Attempt {
                    owner: ctx.id(),
                    id: id.clone(),
                    phase: Phase::Preparing,
                    running: true,
                    cancel: cancel.clone(),
                });
            })
            .ok_or_else(forbidden)?;
        }
        let (send, receive) = tokio::sync::oneshot::channel();
        let engine = self.clone();
        let owner = ctx.clone();
        tokio::spawn(async move {
            let phase = engine
                .connector_attempt(&owner, resume, entry, &id, &cancel, send)
                .await;
            engine.mcp.connectors.entry(entry).finish(&id, phase);
        });
        let started = receive.await.map_err(|_| unavailable())??;
        ctx.if_registered_desktop(pid, || started)
            .ok_or_else(forbidden)
    }

    async fn configured_connector(&self, catalog: ServerSpec) -> Result<ServerSpec, RpcError> {
        let gateway = self.mcp.gateway()?;
        if let Some(existing) = gateway
            .config()
            .servers
            .into_iter()
            .find(|s| s.name == catalog.name)
        {
            return if existing.enabled && existing.oauth && existing.transport == catalog.transport
            {
                Ok(existing)
            } else {
                Err(RpcError::conflict(
                    "the configured server differs from the catalog",
                ))
            };
        }
        self.mcp_save_server(
            McpServerSave {
                spec: catalog.clone(),
                secrets: Vec::new(),
                base: None,
                keep_rules: false,
                keep_secrets: false,
            },
            true,
        )
        .await?;
        Ok(catalog)
    }

    async fn connector_attempt(
        &self,
        ctx: &ConnectionContext,
        resume: bool,
        entry: Connector,
        id: &str,
        cancel: &CancellationToken,
        send: tokio::sync::oneshot::Sender<Result<ConnectorStarted, RpcError>>,
    ) -> Phase {
        let Some(pid) = ctx.desktop_pid() else {
            return Phase::Cancelled;
        };
        let Ok(catalog) = spec(entry) else {
            return Phase::Failed;
        };
        let slot = self.mcp.connectors.entry(entry);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        if cancel.is_cancelled() || ctx.if_registered_desktop(pid, || ()).is_none() {
            return Phase::Cancelled;
        }
        let mut reply = Some(send);
        let interrupt = async {
            tokio::select! {
                _ = cancel.cancelled() => Phase::Cancelled,
                _ = ctx.closed() => Phase::Cancelled,
                _ = tokio::time::sleep_until(deadline) => Phase::Expired,
            }
        };
        let configured =
            complete_configuration(self.configured_connector(catalog), interrupt, |phase| {
                if let Some(current) = slot
                    .lock()
                    .as_mut()
                    .filter(|a| a.id == id && active(a.phase))
                {
                    current.phase = phase;
                }
                if let Some(send) = reply.take() {
                    let _ = send.send(Err(unavailable()));
                }
            })
            .await;
        let selected = match configured {
            Ok(Ok(selected)) => selected,
            Ok(Err(error)) => {
                if let Some(send) = reply.take() {
                    let _ = send.send(Err(error));
                }
                return Phase::Failed;
            }
            Err(phase) => return phase,
        };
        let Some(send) = reply else {
            return Phase::Cancelled;
        };
        if ctx.if_registered_desktop(pid, || ()).is_none() {
            return Phase::Cancelled;
        }
        let prepared = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Phase::Cancelled,
            _ = ctx.closed() => return Phase::Cancelled,
            result = tokio::time::timeout_at(deadline, prepare(&selected, resume)) => match result {
                Ok(Ok(p)) => p,
                Ok(Err(error)) => { let _ = send.send(Err(error)); return Phase::Failed; }
                Err(_) => return Phase::Expired,
            }
        };
        let Prepared {
            browser,
            client,
            transport,
        } = prepared;
        let (grant, previous, resumed) = if let Some(BrowserLogin {
            url,
            mut pending,
            listener,
        }) = browser
        {
            {
                let mut locked = slot.lock();
                let Some(current) = locked
                    .as_mut()
                    .filter(|a| a.id == id && a.phase == Phase::Preparing)
                else {
                    return Phase::Cancelled;
                };
                if ctx
                    .if_registered_desktop(pid, || current.phase = Phase::Waiting)
                    .is_none()
                {
                    return Phase::Cancelled;
                }
            }
            if send
                .send(Ok(ConnectorStarted {
                    state: status(Phase::Waiting, Some(id.to_owned())),
                    authorization_url: Some(url),
                }))
                .is_err()
            {
                return Phase::Cancelled;
            }
            let grant = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Phase::Cancelled,
                _ = ctx.closed() => return Phase::Cancelled,
                result = callback::receive(listener, &mut pending) => match result { Ok(grant) => grant, Err(phase) => return phase }
            };
            (Some(grant), Phase::Waiting, None)
        } else {
            (None, Phase::Preparing, Some(send))
        };
        {
            let mut locked = slot.lock();
            let Some(current) = locked
                .as_mut()
                .filter(|a| a.id == id && a.phase == previous)
            else {
                return Phase::Cancelled;
            };
            // The verified owner commits the single-use exchange here. Cancellation has no effect after this point.
            if ctx
                .if_registered_desktop(pid, || current.phase = Phase::Finishing)
                .is_none()
            {
                return Phase::Cancelled;
            }
        }
        if let Some(reply) = resumed
            && reply
                .send(Ok(ConnectorStarted {
                    state: status(Phase::Finishing, Some(id.to_owned())),
                    authorization_url: None,
                }))
                .is_err()
        {
            return Phase::Saved;
        }
        self.finish_connector(ctx, pid, &selected, &client, &transport, grant)
            .await
    }

    async fn finish_connector(
        &self,
        ctx: &ConnectionContext,
        pid: u32,
        selected: &ServerSpec,
        client: &RegisteredClient,
        transport: &TokenClient,
        grant: Option<navak_mcp::oauth::authorization::CodeGrant>,
    ) -> Phase {
        let restoring = grant.is_none();
        let Ok(gateway) = self.mcp.gateway() else {
            return if restoring {
                Phase::Saved
            } else {
                Phase::Failed
            };
        };
        if gateway.prepare_oauth_exchange(selected).await.is_err() {
            return if restoring {
                Phase::Saved
            } else {
                Phase::Failed
            };
        }
        if ctx.if_registered_desktop(pid, || ()).is_none() {
            return if restoring {
                Phase::Saved
            } else {
                Phase::Cancelled
            };
        }
        let exchange = async {
            match grant {
                Some(grant) => transport.exchange(client, grant).await,
                None => transport.refresh(client).await,
            }
        };
        let Ok(mut issued) = tokio::time::timeout(Duration::from_secs(30), exchange).await else {
            return if restoring {
                Phase::LoginRequired
            } else {
                Phase::Failed
            };
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while let Err(TokenError::SavePending(pending)) = issued {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let Ok(result) = tokio::time::timeout_at(deadline, transport.retry_save(pending)).await
            else {
                return Phase::Failed;
            };
            issued = result;
        }
        if let Err(TokenError::RestorePending(pending)) = issued {
            let mut restore = Err(TokenError::RestorePending(pending));
            while let Err(TokenError::RestorePending(pending)) = restore {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let Ok(result) =
                    tokio::time::timeout_at(deadline, transport.retry_restore(pending)).await
                else {
                    return Phase::LoginRequired;
                };
                restore = result;
            }
            return if restore.is_ok() {
                Phase::Saved
            } else {
                Phase::LoginRequired
            };
        }
        let access = match issued {
            Ok(access) => access,
            Err(TokenError::NotSent | TokenError::Busy | TokenError::Storage) if restoring => {
                return Phase::Saved;
            }
            Err(_) if restoring => return Phase::LoginRequired,
            Err(_) => return Phase::Failed,
        };
        let refresh = access.refresh_status();
        let installed = gateway
            .install_oauth_for_desktop(selected, client, access, |publish| {
                let _ = ctx.if_registered_desktop(pid, publish);
            })
            .await
            .is_ok();
        publication_status(refresh, installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_login_reports_what_can_be_recovered_after_desktop_loss() {
        use navak_mcp::oauth::token::RefreshStatus::{Absent, Stored, TooLarge};
        assert_eq!(publication_status(Stored, false), Phase::Saved);
        for refresh in [Absent, TooLarge] {
            assert_eq!(publication_status(refresh, false), Phase::LoginRequired);
        }
        for refresh in [Absent, Stored, TooLarge] {
            assert_eq!(publication_status(refresh, true), Phase::Connected);
        }
    }

    #[tokio::test]
    async fn cancellation_during_a_config_write_keeps_the_next_edit_behind_publication() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.toml");
        std::fs::write(&path, "base").unwrap();
        let fingerprint = tokio::sync::Mutex::new("base".to_owned());
        let (started, writing) = tokio::sync::oneshot::channel();
        let (permit, resume) = std::sync::mpsc::channel();
        let (stopped, visible) = tokio::sync::oneshot::channel();
        let cancel = CancellationToken::new();
        let setup = async {
            let mut current = fingerprint.lock().await;
            let dest = path.clone();
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                resume.recv().unwrap();
                std::fs::write(dest, "linear").unwrap();
            })
            .await
            .unwrap();
            *current = "linear".to_owned();
        };
        let login = complete_configuration(
            setup,
            async {
                cancel.cancelled().await;
                Phase::Cancelled
            },
            |phase| {
                stopped.send(phase).unwrap();
            },
        );
        let subsequent = async {
            writing.await.unwrap();
            cancel.cancel();
            assert_eq!(visible.await.unwrap(), Phase::Cancelled);
            let retained = fingerprint.try_lock().is_err();
            permit.send(()).unwrap();
            let mut current = fingerprint.lock().await;
            assert!(
                retained,
                "a normal edit could enter while the blocking write was pending"
            );
            assert_eq!(*current, "linear");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), *current);
            std::fs::write(&path, "linear + normal edit").unwrap();
            *current = std::fs::read_to_string(&path).unwrap();
        };
        let (result, ()) = tokio::join!(login, subsequent);
        assert_eq!(result, Err(Phase::Cancelled));
        assert_eq!(*fingerprint.lock().await, "linear + normal edit");
    }
}
