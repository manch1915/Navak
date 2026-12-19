//! What a client session sees: an MCP server that answers from the catalog and forwards
//! everything else to the real server through its [`Slot`].

use std::sync::{Arc, Mutex, PoisonError, Weak};

use navak_core::mcp::{ANONYMOUS_CLIENT, CallKind, ServerName};
use rmcp::ErrorData as McpError;
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResponse, CallToolResult, ClientRequest,
    CompleteRequest, CompleteRequestParams, CompleteResult, ContentBlock, DiscoverResult,
    GetPromptRequest, GetPromptRequestParams, GetPromptResponse, InitializeRequestParams,
    InitializeResult, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
    ListToolsResult, PaginatedRequestParams, PromptsCapability, ProtocolVersion,
    ReadResourceRequest, ReadResourceRequestParams, ReadResourceResponse, ResourcesCapability,
    ServerCapabilities, ServerConfig, ServerResult, SubscriptionFilter, ToolsCapability,
};
use rmcp::service::{NotificationContext, RequestContext, RoleServer, SubscriptionContext};

use crate::catalog::Catalog;
use crate::grant::{Caller, GrantId};
use crate::outbound::{Passage, hints_of};
use crate::registry::Registry;
use crate::slot::{CallInfo, CatalogPin, ClientId, Failure, Slot, to_mcp};

/// Header naming the Navak session of a request made with the operator credential. Session
/// credentials carry their identity and the header is ignored for them.
pub(crate) const SESSION_HEADER: &str = "x-navak-session";

/// One client session's view of one server.
///
/// The slot is looked up by name on every request, so a reloaded server is picked up without
/// the client reconnecting. So is the caller's right to it: a session whose profile lost the
/// server, or whose server was removed, reads empty lists and gets a refusal for every call.
pub(crate) struct ProxyHandler {
    registry: Weak<Registry>,
    name: ServerName,
    /// The session credential this endpoint belongs to; `None` for the operator's.
    grant: Option<GrantId>,
    /// Client id this session announced at `initialize`, counted by the scheduler while the
    /// session is open.
    client: Mutex<Option<String>>,
}

impl ProxyHandler {
    pub(crate) fn new(registry: Weak<Registry>, name: ServerName, grant: Option<GrantId>) -> Self {
        Self {
            registry,
            name,
            grant,
            client: Mutex::new(None),
        }
    }

    /// Why the caller of `context` may not use this server now, if it may not: the server was
    /// taken out of its session's profile, or out of the configuration.
    fn hidden(&self, context: &RequestContext<RoleServer>) -> Option<String> {
        let reachable =
            caller_of(context).is_none_or(|caller| caller.may_reach(self.name.as_str()));
        let served = self
            .registry
            .upgrade()
            .is_some_and(|registry| registry.serves(self.name.as_str()));
        if !served {
            Some(format!(
                "MCP server {} was removed from Navak's MCP configuration; the request was not \
                 sent",
                self.name
            ))
        } else if !reachable {
            Some(format!(
                "MCP server {} is no longer in this session's MCP profile; the request was not \
                 sent",
                self.name
            ))
        } else {
            None
        }
    }

    /// Refuses a resource read, a prompt or a completion of a server whose tool calls the
    /// outbox checks, when the server acts outside this machine
    /// ([`crate::outbound::Outbound::guards_reads`]): such a request passes no check of its
    /// own. A catalog that cannot be read refuses too.
    async fn read_target(&self) -> Result<(Arc<Slot>, Option<CatalogPin>), McpError> {
        let slot = self.slot()?;
        let outbound = slot.outbound();
        let catalog = if outbound.is_some() {
            slot.pin_catalog().await.ok()
        } else if slot.spec().oauth {
            Some(slot.pin_catalog().await.map_err(|err| to_mcp(&err))?)
        } else {
            None
        };
        if let Some(outbound) = outbound
            && catalog
                .as_ref()
                .is_none_or(|pin| outbound.guards_reads(slot.name(), &pin.catalog.tools))
        {
            return Err(McpError::invalid_request(
                format!(
                    "Navak did not send this request: MCP server {} has tools that act outside \
                     this machine, and Navak checks only its tool calls, so its resources, \
                     prompts and completions are not served. Use its tools instead.",
                    slot.name()
                ),
                None,
            ));
        }
        Ok((slot, catalog))
    }

    /// The listeners of this server name, kept across reloads and removal.
    fn audience(&self) -> Option<Arc<crate::audience::Audience>> {
        self.registry
            .upgrade()
            .map(|registry| registry.audience(&self.name))
    }

    fn slot(&self) -> Result<Arc<Slot>, McpError> {
        self.with_slot(Arc::clone)
    }

    fn with_slot<T>(&self, f: impl FnOnce(&Arc<Slot>) -> T) -> Result<T, McpError> {
        self.registry
            .upgrade()
            .and_then(|registry| registry.with_slot(self.name.as_str(), f))
            .ok_or_else(|| {
                McpError::internal_error(
                    format!("MCP server {} is not served any more", self.name),
                    None,
                )
            })
    }

    async fn catalog(&self) -> Result<Arc<Catalog>, McpError> {
        self.slot()?.catalog().await.map_err(|err| to_mcp(&err))
    }

    async fn forward(
        &self,
        slot: &Slot,
        catalog: Option<&CatalogPin>,
        call: CallInfo,
        request: ClientRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<ServerResult, Failure> {
        if let Some(why) = self.hidden(context) {
            return Err(Failure::Gateway(why));
        }
        slot.forward(&client_id(context), call, request, context, catalog)
            .await
    }
}

impl Drop for ProxyHandler {
    fn drop(&mut self) {
        // The session is over: an `exclusive` lease held only through it ends now.
        let client = self
            .client
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(client) = client {
            let _ = self.with_slot(|slot| slot.scheduler().session_closed(&client));
        }
    }
}

/// Who sent the request of `context`, as the front established it.
fn caller_of(context: &RequestContext<RoleServer>) -> Option<&Caller> {
    context
        .extensions
        .get::<http::request::Parts>()?
        .extensions
        .get::<Caller>()
}

/// The client behind `context`: the session of its credential, or for the operator
/// credential the `X-Navak-Session` header.
fn client_id(context: &RequestContext<RoleServer>) -> ClientId {
    let parts = context.extensions.get::<http::request::Parts>()?;
    match parts.extensions.get::<Caller>()? {
        Caller::Session(grant) => Some(grant.client.clone()),
        Caller::Operator => {
            let value = parts.headers.get(SESSION_HEADER)?.to_str().ok()?;
            Some(value.to_owned())
        }
    }
}

/// A gateway failure as the model sees it: a tool result marked as an error, which clients
/// show to the model, instead of a protocol error, which they usually hide.
fn tool_failure(failure: Failure) -> Result<CallToolResponse, McpError> {
    match failure {
        Failure::Gateway(message) => Ok(CallToolResponse::Complete(CallToolResult::error(vec![
            ContentBlock::text(message),
        ]))),
        Failure::Protocol(err) => Err(err),
    }
}

fn protocol_failure(failure: Failure) -> McpError {
    match failure {
        Failure::Gateway(message) => McpError::internal_error(message, None),
        Failure::Protocol(err) => err,
    }
}

/// The capabilities the gateway announces for a server.
///
/// Only what is relayed: tools, resources and prompts with list-changed notifications (the
/// gateway sends them when it notices a change: to the session of a client with
/// `initialize`, and on the `subscriptions/listen` stream of a client on 2026-07-28), and
/// completions if the server has them.
/// Logging, resource subscriptions, tasks and other extensions are not relayed, so they are
/// not announced.
fn relayed_capabilities(upstream: &ServerCapabilities) -> ServerCapabilities {
    let mut caps = ServerCapabilities::default();
    if upstream.tools.is_some() {
        let mut tools = ToolsCapability::default();
        tools.list_changed = Some(true);
        caps.tools = Some(tools);
    }
    if upstream.resources.is_some() {
        let mut resources = ResourcesCapability::default();
        resources.list_changed = Some(true);
        caps.resources = Some(resources);
    }
    if upstream.prompts.is_some() {
        let mut prompts = PromptsCapability::default();
        prompts.list_changed = Some(true);
        caps.prompts = Some(prompts);
    }
    caps.completions = upstream.completions.clone();
    caps
}

impl ServerHandler for ProxyHandler {
    fn get_info(&self) -> ServerConfig {
        let mut config = ServerConfig::default();
        if let Some(catalog) = self.slot().ok().and_then(|slot| slot.cached_catalog()) {
            config.capabilities = relayed_capabilities(&catalog.capabilities);
            config.instructions = catalog.instructions.clone();
            if let Some(server_info) = &catalog.server_info {
                config.server_info = server_info.clone();
            }
        }
        // The version is negotiated per client in `initialize`; this is only the fallback for
        // a client that asks for a version without a handshake.
        config.protocol_version = ProtocolVersion::LATEST_WITH_INITIALIZE;
        config
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        // Answered from the catalog; only a server that was never seen is started here. A
        // server the caller lost is not started for it.
        let hidden = self.hidden(&context).is_some();
        if !hidden {
            self.catalog().await?;
        }
        let client = client_id(&context).unwrap_or_else(|| ANONYMOUS_CLIENT.to_owned());
        let previous = self
            .client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(client.clone());
        if previous.is_none() && !hidden {
            self.with_slot(|slot| slot.scheduler().session_opened(&client))?;
        }
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

    /// The first request of a client on protocol 2026-07-28 (Claude Code 2.1), in place of
    /// `initialize`. Such a client lists tools only if the capabilities returned here have
    /// them, so, like `initialize`, it reads the catalog first, starting a server that was
    /// never seen before.
    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, McpError> {
        if self.hidden(&context).is_none() {
            self.catalog().await?;
        }
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        ))
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if let Some(audience) = self.audience() {
            audience.add_session(self.grant, context.peer);
        }
    }

    /// A client on 2026-07-28 has no session to notify: it opens `subscriptions/listen` and
    /// hears list changes there. rmcp narrows this to what the client asked for and what the
    /// capabilities announce.
    fn accepted_subscription_filter(
        &self,
        _requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        Some(
            SubscriptionFilter::builder()
                .tools_list_changed()
                .resources_list_changed()
                .prompts_list_changed()
                .build(),
        )
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), McpError> {
        let audience = self.audience().ok_or_else(|| {
            McpError::internal_error(
                format!("MCP server {} is not served any more", self.name),
                None,
            )
        })?;
        let _listening = audience.listen(self.grant, context.sink().clone());
        drop(audience);
        context.cancelled().await;
        Ok(())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        if self.hidden(&context).is_some() {
            return Ok(ListToolsResult::with_all_items(Vec::new()));
        }
        let catalog = self.catalog().await?;
        Ok(ListToolsResult::with_all_items(catalog.tools.clone()))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        if self.hidden(&context).is_some() {
            return Ok(ListResourcesResult::with_all_items(Vec::new()));
        }
        let catalog = self.catalog().await?;
        Ok(ListResourcesResult::with_all_items(
            catalog.resources.clone(),
        ))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        if self.hidden(&context).is_some() {
            return Ok(ListResourceTemplatesResult::with_all_items(Vec::new()));
        }
        let catalog = self.catalog().await?;
        Ok(ListResourceTemplatesResult::with_all_items(
            catalog.resource_templates.clone(),
        ))
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        if self.hidden(&context).is_some() {
            return Ok(ListPromptsResult::with_all_items(Vec::new()));
        }
        let catalog = self.catalog().await?;
        Ok(ListPromptsResult::with_all_items(catalog.prompts.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if let Some(why) = self.hidden(&context) {
            return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                ContentBlock::text(why),
            ])));
        }
        let slot = self.slot()?;
        let outbound = slot.outbound();
        let pin = if slot.spec().oauth {
            Some(slot.pin_catalog().await.map_err(|err| to_mcp(&err))?)
        } else if outbound.is_some() {
            slot.pin_catalog().await.ok()
        } else {
            None
        };
        if let Some(outbound) = outbound {
            let client = client_id(&context);
            let hints = pin
                .as_ref()
                .map(|pin| hints_of(&pin.catalog.tools, &request.name))
                .unwrap_or_default();
            let fingerprint = pin.as_ref().and_then(|pin| {
                pin.catalog
                    .tools
                    .iter()
                    .find(|tool| tool.name == request.name)
                    .map(|tool| pin.held_fingerprint(slot.spec(), tool))
            });
            let passage = outbound
                .check(
                    slot.name(),
                    &request.name,
                    request.arguments.as_ref(),
                    hints,
                    client.clone(),
                    fingerprint,
                )
                .await;
            if let Passage::Stop { message, held } = passage {
                slot.record_stopped(&client, &request.name, held);
                return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text(message),
                ])));
            }
        }
        let call = CallInfo {
            kind: CallKind::Tool,
            name: Some(request.name.to_string()),
        };
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(request));
        match self
            .forward(&slot, pin.as_ref(), call, request, &context)
            .await
        {
            Ok(ServerResult::CallToolResult(result)) => Ok(CallToolResponse::Complete(result)),
            Ok(ServerResult::InputRequiredResult(result)) => {
                Ok(CallToolResponse::InputRequired(result))
            }
            Ok(ServerResult::CreateTaskResult(result)) => Ok(CallToolResponse::Task(result)),
            Ok(_) => Err(unexpected()),
            Err(failure) => tool_failure(failure),
        }
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        if let Some(why) = self.hidden(&context) {
            return Err(McpError::invalid_request(why, None));
        }
        let (slot, pin) = self.read_target().await?;
        let call = CallInfo {
            kind: CallKind::Resource,
            name: None,
        };
        let request = ClientRequest::ReadResourceRequest(ReadResourceRequest::new(request));
        match self
            .forward(&slot, pin.as_ref(), call, request, &context)
            .await
            .map_err(protocol_failure)?
        {
            ServerResult::ReadResourceResult(result) => Ok(ReadResourceResponse::Complete(result)),
            ServerResult::InputRequiredResult(result) => {
                Ok(ReadResourceResponse::InputRequired(result))
            }
            _ => Err(unexpected()),
        }
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        if let Some(why) = self.hidden(&context) {
            return Err(McpError::invalid_request(why, None));
        }
        let (slot, pin) = self.read_target().await?;
        let call = CallInfo {
            kind: CallKind::Prompt,
            name: Some(request.name.clone()),
        };
        let request = ClientRequest::GetPromptRequest(GetPromptRequest::new(request));
        match self
            .forward(&slot, pin.as_ref(), call, request, &context)
            .await
            .map_err(protocol_failure)?
        {
            ServerResult::GetPromptResult(result) => Ok(GetPromptResponse::Complete(result)),
            ServerResult::InputRequiredResult(result) => {
                Ok(GetPromptResponse::InputRequired(result))
            }
            _ => Err(unexpected()),
        }
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, McpError> {
        if let Some(why) = self.hidden(&context) {
            return Err(McpError::invalid_request(why, None));
        }
        let (slot, pin) = self.read_target().await?;
        let call = CallInfo {
            kind: CallKind::Completion,
            name: None,
        };
        let request = ClientRequest::CompleteRequest(CompleteRequest::new(request));
        match self
            .forward(&slot, pin.as_ref(), call, request, &context)
            .await
            .map_err(protocol_failure)?
        {
            ServerResult::CompleteResult(result) => Ok(result),
            _ => Err(unexpected()),
        }
    }
}

fn unexpected() -> McpError {
    McpError::internal_error("the server answered with an unexpected result type", None)
}
