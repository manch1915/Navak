//! Sending a call a person approved in the Outbox: the gateway calls the tool itself, once,
//! on the same path as a client's call (the server's queue, its lease, the call log), and
//! says plainly whether the request reached the server.
//!
//! Before anything is sent, the server must still be served with the same setup (its
//! program, arguments and environment, or its address), and its tool must still be listed
//! with the fingerprint it had when the call was held ([`crate::held_call_fingerprint`]): another
//! program under the same name, or a tool that now takes other arguments, may do something
//! else with the same ones.
//!
//! What comes back tells apart what never left ([`ApprovedError::ToolChanged`],
//! [`ApprovedError::NotSent`]) from what may have left ([`ApprovedError::TimedOut`],
//! [`ApprovedError::OutcomeUnknown`], an error of the server). The caller decides what to
//! do with each; nothing here is ever repeated.

use std::fmt;
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use navak_core::mcp::{CallOutcome, ServerName, ServerSpec};
use navak_outbox::ToolHints;
use rmcp::model::{CallToolRequestParams, CallToolResult, JsonObject, ServerResult, Tool};
use tokio_util::sync::CancellationToken;

use crate::catalog::Catalog;
use crate::gateway::Gateway;
use crate::outbound::{hints_of, tool_fingerprint};
use crate::slot::{CatalogPin, Dispatch, Failure, Lease, Slot};

/// The client id approved calls are made under, in the queue and the call log.
pub const OUTBOX_CLIENT: &str = "navak-outbox";

/// An approved call to send.
pub struct ApprovedCall {
    /// The server.
    pub server: ServerName,
    /// The tool.
    pub tool: String,
    /// The arguments, as approved. Never logged.
    pub arguments: Option<JsonObject>,
    /// The opaque fingerprint supplied by the Outbound gate when the call was held.
    /// OAuth holds include the grant generation and safety hints. A missing fingerprint refuses the call.
    pub fingerprint: Option<String>,
    /// How long the call may take, waiting in the server's queue included.
    pub timeout: Duration,
}

impl fmt::Debug for ApprovedCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovedCall")
            .field("server", &self.server)
            .field("tool", &self.tool)
            .field(
                "arguments",
                &self
                    .arguments
                    .as_ref()
                    .map(|a| format!("<{} fields>", a.len())),
            )
            .field("fingerprint", &self.fingerprint)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Why an approved call did not come back with the tool's answer.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovedError {
    /// The server is not served any more, or the tool is gone or takes other arguments
    /// than when the call was held. Nothing was sent.
    #[error("the tool changed since the call was held: {0}")]
    ToolChanged(&'static str),
    /// The server could not be started or reached, or turned the call away before it was
    /// sent (a full queue, a wait past the time limit). Nothing was sent.
    #[error("the call was not sent: {0}")]
    NotSent(String),
    /// The call was sent and no answer came in time; the server was told to cancel it,
    /// but it may have done it.
    #[error("the call was sent and not answered in time")]
    TimedOut,
    /// The call was sent and no answer came back (the connection broke, the server
    /// stopped, it answered with something else than a tool result): it may have been done.
    #[error("the call was sent and its outcome is unknown: {0}")]
    OutcomeUnknown(String),
    /// The server answered with a JSON-RPC error. `message` is the server's own text and
    /// may quote the arguments: mask it before keeping it, never log it.
    #[error("the server answered with error {code}")]
    Server {
        /// The JSON-RPC error code.
        code: i32,
        /// The server's text.
        message: String,
    },
}

// The server's text may quote the arguments: `Debug` shows only its size.
impl fmt::Debug for ApprovedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server { code, message } => f
                .debug_struct("Server")
                .field("code", code)
                .field("message_bytes", &message.len())
                .finish(),
            other => write!(f, "{other}"),
        }
    }
}

/// Identity and safety hints of the connector tool shown during approval.
#[derive(Clone)]
pub struct PinnedTool {
    /// Opaque binding to the server, credentials, tool schema and safety hints.
    pub fingerprint: String,
    /// The tool's actual catalog annotations, for the caller's action classifier.
    pub hints: ToolHints,
    view: CatalogPin,
    slot: Arc<Slot>,
    credentials: String,
}

impl PinnedTool {
    /// Whether this exact server takes its credential from the named store
    /// entry at startup. HTTP header and Windows environment names ignore case.
    pub fn binds_secret(&self, stdio_env: &str, http_header: &str) -> bool {
        use navak_core::mcp::Transport;
        match &self.slot.spec().transport {
            Transport::Stdio { secret_env, .. } => {
                secret_env.iter().any(|n| n.eq_ignore_ascii_case(stdio_env))
            }
            Transport::Http { secret_headers, .. } => secret_headers
                .iter()
                .any(|n| n.eq_ignore_ascii_case(http_header)),
        }
    }
}

/// Polls the upstream enqueue operation only while the owner's current policy allows it.
pub type DispatchPolicy<'a> = dyn Fn(&mut dyn FnMut()) + Sync + 'a;

#[derive(Clone, Copy)]
struct ProfileScope<'a> {
    gateway: &'a Gateway,
    session: &'a str,
    profile: &'a str,
}

impl ProfileScope<'_> {
    fn check(self, spec: &ServerSpec) -> Result<(), ApprovedError> {
        self.gateway
            .with_profile_server(self.session, self.profile, spec, || ())
            .ok_or(ApprovedError::ToolChanged(
                "the session's profile no longer grants this server",
            ))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ApprovedScope<'a> {
    profile: ProfileScope<'a>,
    policy: &'a DispatchPolicy<'a>,
    tool: &'a str,
    pinned: &'a PinnedTool,
}

impl ApprovedScope<'_> {
    /// An earlier poll may already have queued bytes. Keep an ambiguous outcome
    /// if the profile was revoked after that poll.
    pub(crate) async fn dispatch<T>(
        self,
        slot: &Slot,
        lease: &Lease,
        send: impl Future<Output = T>,
        sent: &mut bool,
    ) -> Option<T> {
        let approved_credentials = Some(self.pinned.credentials.as_str());
        if lease.credential_revision.as_deref() != approved_credentials
            || slot.credential_revision().await.as_deref() != approved_credentials
        {
            return None;
        }
        let mut send = std::pin::pin!(send);
        poll_fn(|cx| {
            let mut result = Poll::Ready(None);
            let _ = self.profile.gateway.with_profile_server(
                self.profile.session,
                self.profile.profile,
                slot.spec(),
                || {
                    let _ = slot.with_dispatch_catalog(
                        &self.pinned.view,
                        lease.oauth_generation,
                        |current| {
                            if Arc::ptr_eq(current, &self.pinned.view.catalog)
                                || same_tool(&self.pinned.view.catalog, current, self.tool)
                            {
                                (self.policy)(&mut || {
                                    *sent = true;
                                    result = send.as_mut().poll(cx).map(Some);
                                });
                            }
                        },
                    );
                },
            );
            result
        })
        .await
    }
}

fn listed<'a>(catalog: &'a Catalog, tool: &str) -> Option<&'a Tool> {
    catalog.tools.iter().find(|t| t.name == tool)
}

fn same_tool(approved: &Catalog, current: &Catalog, tool: &str) -> bool {
    let (Some(was), Some(now)) = (listed(approved, tool), listed(current, tool)) else {
        return false;
    };
    was.input_schema == now.input_schema
        && hints_of(&approved.tools, tool) == hints_of(&current.tools, tool)
}

pub(crate) fn hint_bits(hints: ToolHints) -> String {
    [hints.read_only, hints.destructive, hints.open_world]
        .into_iter()
        .map(|value| match value {
            Some(true) => '1',
            Some(false) => '0',
            None => '-',
        })
        .collect()
}

impl Gateway {
    /// Captures the server program and tool schema the owner will approve for a reply.
    ///
    /// # Errors
    /// The session lacks access, discovery failed, or the program cannot be pinned.
    pub async fn pin_tool(
        &self,
        session: &str,
        profile: &str,
        server: &ServerName,
        tool: &str,
        timeout: Duration,
    ) -> Result<PinnedTool, ApprovedError> {
        let scope = ProfileScope {
            gateway: self,
            session,
            profile,
        };
        let slot = self.approved_slot(server)?;
        self.pin_scoped(&slot, tool, timeout, scope).await
    }

    /// Makes one approved call while the session still has access to this server.
    ///
    /// # Errors
    /// See [`Gateway::call_approved`]. A change of profile before dispatch refuses the call.
    pub async fn call_approved_for_profile(
        &self,
        session: &str,
        profile: &str,
        call: ApprovedCall,
        policy: &DispatchPolicy<'_>,
    ) -> Result<CallToolResult, ApprovedError> {
        self.send_approved(
            call,
            Some((
                ProfileScope {
                    gateway: self,
                    session,
                    profile,
                },
                policy,
            )),
        )
        .await
    }

    /// Sends one approved call; see the module's documentation. Called once per approval:
    /// it never repeats a call, whatever happened to it.
    ///
    /// # Errors
    /// [`ApprovedError`]: what kept the tool's answer from coming back, and whether the
    /// call may have reached the server.
    pub async fn call_approved(
        &self,
        call: ApprovedCall,
    ) -> std::result::Result<CallToolResult, ApprovedError> {
        self.send_approved(call, None).await
    }

    fn approved_slot(&self, server: &ServerName) -> Result<Arc<Slot>, ApprovedError> {
        self.registry()
            .slot(server.as_str())
            .ok_or(ApprovedError::ToolChanged(
                "the server is not served any more",
            ))
    }

    async fn approval_catalog(
        &self,
        slot: &Slot,
        timeout: Duration,
    ) -> Result<CatalogPin, ApprovedError> {
        match tokio::time::timeout(timeout, slot.pin_catalog()).await {
            Ok(Ok(catalog)) => Ok(catalog),
            Ok(Err(err)) => Err(ApprovedError::NotSent(
                self.mask_text(&format!("the tools of the server could not be read: {err}")),
            )),
            Err(_) => Err(ApprovedError::NotSent(
                "the tools of the server could not be read in time".into(),
            )),
        }
    }

    async fn pin_scoped(
        &self,
        slot: &Arc<Slot>,
        tool: &str,
        timeout: Duration,
        scope: ProfileScope<'_>,
    ) -> Result<PinnedTool, ApprovedError> {
        scope.check(slot.spec())?;
        if crate::spec::fetches_at_start(slot.spec()) {
            return Err(ApprovedError::ToolChanged(
                "the connector downloads its program at startup",
            ));
        }
        let view = self.approval_catalog(slot, timeout).await?;
        let catalog = &view.catalog;
        let schema = tool_fingerprint(
            listed(catalog, tool).ok_or(ApprovedError::ToolChanged("the tool is unavailable"))?,
        );
        let hints = hints_of(&catalog.tools, tool);
        let checked = Arc::clone(slot);
        let program = tokio::task::spawn_blocking(move || checked.applied_program_fingerprint())
            .await
            .ok()
            .flatten()
            .ok_or(ApprovedError::ToolChanged("the connector program changed"))?;
        let credentials = slot
            .credential_revision()
            .await
            .ok_or(ApprovedError::ToolChanged(
                "the connector credentials cannot be pinned",
            ))?;
        scope.check(slot.spec())?;
        if slot.spec().oauth
            && slot
                .with_dispatch_catalog(&view, view.account, |_| ())
                .is_none()
        {
            return Err(ApprovedError::ToolChanged(
                "the connector account or catalog changed",
            ));
        }
        Ok(PinnedTool {
            fingerprint: format!("{program}:{credentials}.{schema}:{}", hint_bits(hints)),
            hints,
            view,
            slot: Arc::clone(slot),
            credentials,
        })
    }

    async fn send_approved(
        &self,
        call: ApprovedCall,
        approval: Option<(ProfileScope<'_>, &DispatchPolicy<'_>)>,
    ) -> Result<CallToolResult, ApprovedError> {
        let ApprovedCall {
            server,
            tool,
            arguments,
            fingerprint,
            timeout,
        } = call;
        let expected = fingerprint.ok_or(ApprovedError::ToolChanged(
            "the tool was not listed when the call was held",
        ))?;
        if let Some(service) = crate::grant::LocalService::ALL
            .into_iter()
            .find(|s| expected.starts_with(s.prefix()))
        {
            // Only the original session's Outbox hold can carry a local epoch fingerprint.
            if approval.is_some() || server.as_str() != service.name() {
                return Err(ApprovedError::ToolChanged(
                    "unexpected local artifact identity",
                ));
            }
            return self
                .approved_artifact(service, &tool, arguments, &expected, timeout)
                .await;
        }
        let slot = self.approved_slot(&server)?;
        let changed = ApprovedError::ToolChanged("the server or tool changed after approval");
        let pin;
        let held_view;
        let (scope, catalog) = if let Some((profile, policy)) = approval {
            pin = self.pin_scoped(&slot, &tool, timeout, profile).await?;
            if expected != pin.fingerprint {
                return Err(changed);
            }
            (
                Some(ApprovedScope {
                    profile,
                    policy,
                    tool: &tool,
                    pinned: &pin,
                }),
                None,
            )
        } else {
            held_view = self.approval_catalog(&slot, timeout).await?;
            let listed = listed(&held_view.catalog, &tool)
                .ok_or(ApprovedError::ToolChanged("the tool is unavailable"))?;
            if expected != held_view.held_fingerprint(slot.spec(), listed) {
                return Err(changed);
            }
            (None, Some(&held_view))
        };

        let mut params = CallToolRequestParams::new(tool.clone());
        if let Some(arguments) = arguments {
            params = params.with_arguments(arguments);
        }
        let cancel = CancellationToken::new();
        let mut dispatch = Dispatch::default();
        let result = {
            let call = slot.call_tool_direct(
                OUTBOX_CLIENT,
                params,
                &cancel,
                &mut dispatch,
                scope,
                catalog,
            );
            tokio::pin!(call);
            tokio::select! {
                result = &mut call => result,
                () = tokio::time::sleep(timeout) => {
                    // Cancelled on the usual path: a sent call is cancelled at the server
                    // and the server stays reserved until it confirms.
                    cancel.cancel();
                    call.await
                }
            }
        };
        let gave_up = cancel.is_cancelled();
        // An `exclusive` server is not kept for the Outbox after its call.
        slot.scheduler().release(OUTBOX_CLIENT);
        match result {
            Ok(ServerResult::CallToolResult(result)) => Ok(result),
            Ok(_) => Err(ApprovedError::OutcomeUnknown(
                "the server answered with something else than a tool result".to_owned(),
            )),
            Err(Failure::Protocol(err)) => Err(ApprovedError::Server {
                code: err.code.0,
                message: err.message.to_string(),
            }),
            Err(Failure::Gateway(message)) if !dispatch.sent => {
                Err(ApprovedError::NotSent(if gave_up {
                    "the server did not take the call in time".to_owned()
                } else {
                    self.mask_text(&message)
                }))
            }
            Err(Failure::Gateway(_))
                if gave_up || dispatch.outcome == Some(CallOutcome::Timeout) =>
            {
                Err(ApprovedError::TimedOut)
            }
            Err(Failure::Gateway(message)) => {
                Err(ApprovedError::OutcomeUnknown(self.mask_text(&message)))
            }
        }
    }
}
