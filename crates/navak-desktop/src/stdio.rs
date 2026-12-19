//! The desktop MCP worker. Its named pipe peer belongs to the calling session's OS job.
use std::{io, time::Duration};

use navak_core::{desktop::permissions::AccessLevel, model::SessionId};
use navak_ipc::{Client, DesktopAccessRequest, DesktopAppsRequest, DesktopSnapshotRequest};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorCode,
        Implementation, JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
        ServerConfig, Tool,
    },
    service::{RequestContext, RoleServer, ServiceExt},
    transport::async_rw::AsyncRwTransport,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Idle time after a completed tool call before the adapter retires its worker.
pub const IDLE_STOP: Duration = Duration::from_secs(120);
/// Line limit for the local desktop transport, including the final newline.
pub const MAX_FRAME: usize = 65_536;

/// Tool descriptions for the negotiated engine version. Listing them requires no worker.
pub fn offered_tools(minor: u32) -> Vec<Value> {
    let mut tools = vec![json!({"name":"desktop_request_access",
        "description":"Request owner consent for one local application process.",
        "inputSchema":navak_core::desktop::request_access_schema()})];
    if minor >= 77 {
        tools.push(json!({"name":"desktop_snapshot",
            "description":"Read masked text from the unique visible window of the approved target.",
            "inputSchema":navak_core::desktop::snapshot_schema()}));
    }
    if minor >= navak_ipc::APPS_MINOR {
        tools.push(json!({"name":"desktop_apps",
            "description":"List eligible local applications by PID. Explicit title reads require an existing owner grant.",
            "inputSchema":navak_core::desktop::apps_schema()}));
    }
    tools
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Access {
    process_id: u32,
    level: AccessLevel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    target: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Apps {
    after_pid: u32,
    include_titles: bool,
}

struct Desktop {
    client: Client,
    session: SessionId,
}

fn arguments<T: serde::de::DeserializeOwned>(
    args: Option<JsonObject>,
    message: &'static str,
) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(args.unwrap_or_default()))
        .map_err(|_| ErrorData::invalid_params(message, None))
}

fn text(message: impl Into<String>) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(message.into())]);
    result.is_error = None;
    result
}

fn refused(message: &'static str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

impl ServerHandler for Desktop {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("navak-desktop", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = offered_tools(self.client.welcome().protocol_version.minor);
        let tools: Vec<Tool> = schema
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<_, _>>()
            .map_err(|_| ErrorData::internal_error("Desktop tool schema unavailable", None))?;
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let session_id = self.session.clone();
        let result = match request.name.as_ref() {
            "desktop_apps" => {
                let args: Apps = arguments(
                    request.arguments,
                    "Invalid desktop application list request",
                )?;
                match self
                    .client
                    .desktop_apps(DesktopAppsRequest {
                        session_id,
                        after_pid: args.after_pid,
                        include_titles: args.include_titles,
                    })
                    .await
                {
                    Ok(page) => {
                        let data = serde_json::to_string(&page).map_err(|_| {
                            ErrorData::internal_error("Desktop application list unavailable", None)
                        })?;
                        text(navak_core::desktop::wrap_untrusted(
                            "local applications",
                            &data,
                        ))
                    }
                    Err(navak_ipc::ClientError::Rpc(error))
                        if error.code == navak_ipc::ErrorCode::Conflict =>
                    {
                        refused("Desktop reader queue is busy")
                    }
                    Err(_) => refused("Desktop application list unavailable or access refused"),
                }
            }
            "desktop_snapshot" => {
                let args: Snapshot =
                    arguments(request.arguments, "Invalid desktop snapshot request")?;
                if args.target.is_empty() || args.target.len() > 128 {
                    return Err(ErrorData::invalid_params(
                        "Invalid desktop snapshot target",
                        None,
                    ));
                }
                match self
                    .client
                    .desktop_snapshot(DesktopSnapshotRequest {
                        session_id,
                        target: args.target,
                    })
                    .await
                {
                    Ok(data) => text(data.text),
                    Err(navak_ipc::ClientError::Rpc(error))
                        if error.code == navak_ipc::ErrorCode::Conflict =>
                    {
                        refused(
                            "Desktop reader queue is busy. Retry after the current session releases it.",
                        )
                    }
                    Err(_) => refused("Desktop snapshot unavailable or access refused"),
                }
            }
            "desktop_request_access" => {
                let args: Access = arguments(request.arguments, "Invalid desktop request")?;
                match self
                    .client
                    .desktop_request_access(DesktopAccessRequest {
                        session_id,
                        process_id: args.process_id,
                        level: args.level,
                    })
                    .await
                {
                    Ok(Some(grant)) => {
                        text(format!("Granted {} · target {}", grant.level, grant.target))
                    }
                    Ok(None) => refused("Desktop access declined or expired"),
                    Err(_) => refused("Desktop request refused"),
                }
            }
            _ => {
                return Err(ErrorData::new(
                    ErrorCode::METHOD_NOT_FOUND,
                    "Unknown method or tool",
                    None,
                ));
            }
        };
        Ok(CallToolResponse::Complete(result))
    }
}

/// Serves tools over a private stdio connection until the transport closes.
///
/// # Errors
/// Returns a content-free error if initialization or the service task fails.
pub async fn serve(client: Client, session: SessionId) -> io::Result<()> {
    let transport = AsyncRwTransport::new(tokio::io::stdin(), tokio::io::stdout())
        .with_max_line_length(MAX_FRAME - 1);
    let end = Box::pin(Desktop { client, session }.serve(transport))
        .await
        .map_err(|_| io::Error::other("desktop worker initialization failed"))?
        .waiting()
        .await
        .map_err(|_| io::Error::other("desktop worker ended unexpectedly"))?;
    if matches!(end, rmcp::service::QuitReason::JoinError(_)) {
        return Err(io::Error::other("desktop worker task failed"));
    }
    Ok(())
}
