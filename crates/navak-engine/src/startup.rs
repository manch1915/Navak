//! Keep the local diagnostic channel available until the complete mask set can be loaded.

use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_ipc::{
    AgentCliStatus, Call, ConnectionContext, EngineStatus, ErrorCode, Handler, Reply, RpcError,
    Server,
};
use navak_win::credential::Secret;
use tokio::sync::watch;

use crate::error::EngineError;
use crate::secrets::Masking;
use crate::telegram::Token;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Vault {
    Mcp,
    Provider,
    Telegram,
}

impl Vault {
    fn label(self) -> &'static str {
        match self {
            Self::Mcp => "MCP credentials",
            Self::Provider => "provider keys",
            Self::Telegram => "Telegram credential",
        }
    }
}

struct Diagnostics {
    since: Instant,
    problem: watch::Receiver<Vault>,
    stop: watch::Sender<bool>,
}

impl Handler for Diagnostics {
    async fn handle(&self, call: Call, ctx: ConnectionContext) -> Result<Reply, RpcError> {
        if !ctx.role().is_owner() {
            return Err(navak_ipc::roles::forbidden(call.method()));
        }
        match call {
            Call::EngineStatus => Ok(Reply::EngineStatus(EngineStatus {
                engine_version: env!("CARGO_PKG_VERSION").into(),
                pid: std::process::id(),
                uptime_ms: u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX),
                supported_methods: Some(
                    ["hello", "engine.status", "engine.shutdown"]
                        .map(str::to_owned)
                        .into(),
                ),
                session_service: Some(false),
                agent_cli: Some(AgentCliStatus {
                    path: None,
                    problem: Some(format!(
                        "waiting for {} in Windows Credential Manager; startup retries automatically",
                        self.problem.borrow().label()
                    )),
                }),
                ..Default::default()
            })),
            Call::EngineShutdown => {
                self.stop.send_replace(true);
                Ok(Reply::Done)
            }
            _ => Err(RpcError::new(
                ErrorCode::Unavailable,
                "waiting for masking credentials",
            )),
        }
    }
}

pub(crate) async fn load(
    server: Server,
    mcp: navak_mcp::CredentialSecrets,
    prefix: Option<String>,
    masking: Masking,
    stopping: Option<watch::Receiver<bool>>,
) -> Result<(Server, Vec<Secret>, Option<Token>), EngineError> {
    let read = || {
        let (mcp, prefix, masking) = (mcp.clone(), prefix.clone(), masking.clone());
        tokio::task::spawn_blocking(move || {
            let mut values =
                crate::secrets::read_store(&mcp, &navak_providers::ProviderKeys::new())?;
            values.extend(
                navak_mcp::oauth::token::TokenClient::slack_mask().map_err(|_| Vault::Mcp)?,
            );
            // The credential outlives the settings database and may occur in past output.
            // Learning it must not depend on whether the bot is enabled.
            let token = Token::load(prefix.as_deref(), &masking).map_err(|_| Vault::Telegram)?;
            let token = token.present().then_some(token);
            Ok::<_, Vault>((values, token))
        })
    };
    let problem = match read().await? {
        Ok((values, token)) => return Ok((server, values, token)),
        Err(problem) => problem,
    };
    let Some(mut stopping) = stopping else {
        return Err(EngineError::CredentialsUnavailable(problem.label()));
    };
    tracing::warn!(
        store = problem.label(),
        "startup is waiting for masking credentials"
    );
    let (problems, problem) = watch::channel(problem);
    let (stop, mut stopped) = watch::channel(false);
    let handler = Arc::new(Diagnostics {
        since: Instant::now(),
        problem,
        stop,
    });
    let retry = async {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            match read().await? {
                Ok(snapshot) => return Ok(snapshot),
                Err(issue) => {
                    problems.send_replace(issue);
                }
            }
        }
    };
    let mut result = Err(EngineError::StartupStopped);
    let server = server
        .serve_startup(handler, async {
            tokio::select! {
                biased;
                _ = stopped.wait_for(|requested| *requested) => {
                    // Allow the request handler to queue its shutdown acknowledgment.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                _ = stopping.wait_for(|requested| *requested) => {}
                snapshot = retry => result = snapshot,
            }
        })
        .await?;
    // A shutdown can also have reached a client in the final drain of the diagnostic phase.
    if *stopped.borrow() {
        return Err(EngineError::StartupStopped);
    }
    let (values, token) = result?;
    Ok((server, values, token))
}
