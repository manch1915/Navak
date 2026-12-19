//! The switches under the message field: what the session runs with (model,
//! effort, permission mode, MCP profile), what can be chosen, and changes.
//! Plain data and the calls; the bridge runs them in [`super::link`] in the
//! order they came, like the queue's operations.

use navak_core::model::{AgentKind, Session, SessionId, SessionSettings};
use navak_core::provider::ProviderId;
use navak_ipc::{
    AgentInfo, Client, ClientError, Configured, LiveSettings, McpProfiles, ModeList, ModelList,
    ProviderInfo, SetSessionProvider,
};

use super::actions::{ActionError, RequestId};

/// What to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchOp {
    /// `agents.list`, `mcp.profiles`, `modes.list` of each listed agent and
    /// then `sessions.get`: the session's settings and what the agent, mode
    /// and profile switches offer. Only the session is required; an engine
    /// without the others leaves them empty.
    Read,
    /// `models.list`: the models of an agent. Asked for when the model menu
    /// first opens, because the engine may start the agent's CLI to answer.
    Models(AgentKind),
    /// Models of exactly this account (protocol 1.33).
    AccountModels(AgentKind, ProviderId),
    /// An explicitly confirmed change of account and model in one operation.
    Move {
        /// Destination account of the session's existing runtime.
        provider: ProviderId,
        /// The selected model on that account.
        model: String,
    },
    /// `sessions.configure`: change settings of the session.
    Configure(SessionSettings),
    /// `sessions.runtime`: whether the session's agent runs unguarded by
    /// the outbox (protocol 1.23). Asked when a process starts or the mode
    /// changes: the `session.runtime` event does not carry it.
    Runtime,
}

impl SwitchOp {
    /// The engine method whose failure fails the operation.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Read => "sessions.get",
            Self::Models(_) | Self::AccountModels(..) => "models.list",
            Self::Move { .. } => "sessions.set_provider",
            Self::Configure(_) => "sessions.configure",
            Self::Runtime => "sessions.runtime",
        }
    }
}

/// One operation for the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchRequest {
    /// Matches the answer to the request.
    pub request: RequestId,
    /// The session it is about.
    pub session: SessionId,
    /// What to do.
    pub op: SwitchOp,
}

/// What [`SwitchOp::Read`] brought.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchSnapshot {
    /// Locally stored accounts. Absent on engines before protocol 1.33.
    pub providers: Option<Vec<ProviderInfo>>,
    /// The session as the engine stores it.
    pub session: Session,
    /// What its live process runs with (protocol 1.14); `None` without a
    /// process or from an older engine.
    pub live_settings: Option<LiveSettings>,
    /// The agents the engine knows, with what it can do with them; empty
    /// when it did not say.
    pub agents: Vec<AgentInfo>,
    /// The MCP profiles; `None` when the engine did not say.
    pub profiles: Option<McpProfiles>,
    /// The permission modes of each listed agent (protocol 1.15); empty
    /// from an older engine, which has no `modes.list`.
    pub modes: Vec<ModeList>,
    /// The agent runs in a mode where the outbox cannot hold its commands
    /// (protocol 1.23); `false` from an older engine.
    pub outbox_unguarded: bool,
}

/// The answer to a [`SwitchRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchReply {
    /// A read.
    Read(Box<SwitchSnapshot>),
    /// The models of an agent.
    Models(Box<ModelList>),
    /// A change the engine made, and when each part takes effect.
    Configured(Box<Configured>),
    /// The row after a confirmed change of account and model.
    Moved(Box<Session>),
    /// Whether the agent runs unguarded by the outbox.
    Runtime {
        /// `outbox_unguarded` of `sessions.runtime`.
        outbox_unguarded: bool,
    },
}

/// Runs one operation on `client`.
pub(super) async fn perform(
    client: &Client,
    request: &SwitchRequest,
) -> Result<SwitchReply, ClientError> {
    let session = request.session.clone();
    match &request.op {
        SwitchOp::Read => {
            // The session is read last. Events that come while the read
            // runs reach the window before its answer; read first, the row
            // would be older than a change announced during the other two
            // calls and would roll it back.
            let agents = client.agents().await.unwrap_or_else(|error| {
                tracing::debug!(%error, "no agent list");
                Vec::new()
            });
            let profiles = client
                .mcp_profiles()
                .await
                .map_err(|error| tracing::debug!(%error, "no MCP profiles"))
                .ok();
            // Built into the engine: no CLI starts to answer. An engine
            // older than 1.15 is not asked (the client refuses locally).
            let mut modes = Vec::new();
            for info in &agents {
                match client.modes(info.agent).await {
                    Ok(list) => modes.push(list),
                    Err(error) => tracing::debug!(%error, "no mode list"),
                }
            }
            // Reads saved descriptions and cached states; never contacts an endpoint.
            let providers = if client.has_providers() {
                Some(
                    client
                        .providers_list()
                        .await
                        .map(|list| list.providers)
                        .unwrap_or_else(|error| {
                            tracing::debug!(%error, "no provider list");
                            Vec::new()
                        }),
                )
            } else {
                None
            };
            let outbox_unguarded = unguarded(client, session.clone()).await;
            let view = client.session_view(session).await?;
            Ok(SwitchReply::Read(Box::new(SwitchSnapshot {
                providers,
                session: view.session,
                live_settings: view.live_settings,
                agents,
                profiles,
                modes,
                outbox_unguarded,
            })))
        }
        SwitchOp::Models(agent) => client
            .models(*agent)
            .await
            .map(|list| SwitchReply::Models(Box::new(list))),
        SwitchOp::AccountModels(agent, provider) => client
            .provider_models_list(*agent, provider.clone())
            .await
            .map(|list| SwitchReply::Models(Box::new(list))),
        SwitchOp::Move { provider, model } => client
            .set_session_provider(SetSessionProvider {
                id: session,
                provider: provider.clone(),
                model: Some(model.clone()),
                confirm: true,
            })
            .await
            .map(|row| SwitchReply::Moved(Box::new(row))),
        SwitchOp::Configure(settings) => client
            .configure(session, settings.clone())
            .await
            .map(|configured| SwitchReply::Configured(Box::new(configured))),
        SwitchOp::Runtime => {
            client
                .session_runtime(session)
                .await
                .map(|runtime| SwitchReply::Runtime {
                    outbox_unguarded: runtime.outbox_unguarded,
                })
        }
    }
}

/// `outbox_unguarded` of the session; `false` when the engine has no
/// runtime to tell (before 1.2) or the call fails: the mark only adds a
/// warning, its absence takes nothing away.
async fn unguarded(client: &Client, session: SessionId) -> bool {
    match client.session_runtime(session).await {
        Ok(runtime) => runtime.outbox_unguarded,
        Err(error) => {
            tracing::debug!(%error, "no session runtime");
            false
        }
    }
}

/// Classifies a failed operation; the error itself is logged by the caller.
pub(crate) fn classify(error: &ClientError) -> ActionError {
    match error {
        ClientError::Frame(_) => ActionError::TooLarge,
        ClientError::UnsupportedVersion { .. } => ActionError::Rejected,
        other => ActionError::from_error(other),
    }
}

#[cfg(test)]
mod tests {
    use navak_ipc::{ErrorCode, RpcError};

    use super::*;

    #[test]
    fn every_operation_names_its_method() {
        let methods = [
            SwitchOp::Read,
            SwitchOp::Models(AgentKind::Claude),
            SwitchOp::AccountModels(AgentKind::Claude, ProviderId::builtin(AgentKind::Claude)),
            SwitchOp::Move {
                provider: ProviderId::builtin(AgentKind::Claude),
                model: "main".to_owned(),
            },
            SwitchOp::Configure(SessionSettings::default()),
            SwitchOp::Runtime,
        ]
        .map(|op| op.method());
        assert_eq!(
            methods,
            [
                "sessions.get",
                "models.list",
                "models.list",
                "sessions.set_provider",
                "sessions.configure",
                "sessions.runtime"
            ]
        );
    }

    #[test]
    fn a_second_change_meanwhile_reads_as_busy() {
        let conflict = ClientError::Rpc(RpcError::new(ErrorCode::Conflict, "raw"));
        assert_eq!(classify(&conflict), ActionError::Busy);
        let refused = ClientError::Rpc(RpcError::new(ErrorCode::BadRequest, "raw"));
        assert_eq!(classify(&refused), ActionError::Rejected);
    }
}
