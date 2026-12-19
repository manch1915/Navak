//! A typed handshake and read-only queries. Unrecognized calls never
//! enter the Windows method dispatcher and their parameters are not interpreted.
use navak_ipc::framing::{decode_object, encode_frame, read_frame};
use navak_ipc::{
    AgentCliStatus, Call, EngineStatus, ErrorCode, FrameError, Reply, Request, Response, RpcError,
    Welcome,
};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;

use navak_ipc::LINUX_DIAGNOSTIC_FRAME_BYTES as LIMIT;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const METHODS: &[&str] = &[
    "hello",
    "engine.status",
    #[cfg(target_os = "linux")]
    "projects.list",
    #[cfg(target_os = "linux")]
    "projects.page",
    #[cfg(target_os = "linux")]
    "sessions.list",
];
#[derive(Deserialize)]
struct Header {
    id: u64,
    method: String,
}

fn error(id: u64, code: ErrorCode, message: &str) -> Response {
    Response::error(id, RpcError::new(code, message))
}
fn answer(id: u64, reply: Reply) -> Response {
    Response::ok(id, &reply)
        .unwrap_or_else(|_| error(id, ErrorCode::Internal, "could not encode diagnostics"))
}

async fn request(
    frame: &[u8],
    client_minor: &mut Option<u32>,
    since: Instant,
    _database: &std::path::Path,
) -> (Response, bool) {
    let Ok(header) = decode_object::<Header>(frame, LIMIT) else {
        return (error(0, ErrorCode::BadRequest, "invalid request"), false);
    };
    let id = header.id;
    if client_minor.is_none() && header.method != "hello" {
        return (
            error(id, ErrorCode::HandshakeRequired, "hello is required"),
            false,
        );
    }
    if !METHODS.contains(&header.method.as_str()) {
        return (
            error(
                id,
                ErrorCode::UnknownMethod,
                "method unavailable on this endpoint",
            ),
            true,
        );
    }
    #[cfg(target_os = "linux")]
    if header.method == "projects.page"
        && client_minor.is_some_and(|v| v < navak_ipc::PROJECTS_PAGE_MINOR)
    {
        return (
            error(
                id,
                ErrorCode::UnsupportedVersion,
                "projects.page requires protocol 1.75",
            ),
            true,
        );
    }
    let Ok(request) = decode_object::<Request>(frame, LIMIT) else {
        return (
            error(id, ErrorCode::BadRequest, "invalid parameters"),
            false,
        );
    };
    match request.call {
        Call::Hello(hello) if client_minor.is_none() => match hello.accepted_protocol() {
            Some(protocol_version) => {
                *client_minor = Some(hello.protocol_version.minor);
                (
                    answer(
                        id,
                        Reply::Welcome(Welcome {
                            protocol_version,
                            engine_version: VERSION.into(),
                            pid: std::process::id(),
                        }),
                    ),
                    true,
                )
            }
            None => (
                error(
                    id,
                    ErrorCode::UnsupportedVersion,
                    "incompatible protocol major version",
                ),
                false,
            ),
        },
        Call::Hello(_) => (
            error(
                id,
                ErrorCode::HandshakeRequired,
                "hello was already completed",
            ),
            false,
        ),
        #[cfg(target_os = "linux")]
        Call::ProjectsPage(ref page)
            if !(1..=navak_ipc::MAX_PROJECT_PAGE_ROWS).contains(&page.limit)
                || page.cursor.is_some_and(|c| c.through.0 <= c.after.0) =>
        {
            (
                error(
                    id,
                    ErrorCode::BadRequest,
                    "invalid projects.page limit or cursor",
                ),
                true,
            )
        }
        #[cfg(target_os = "linux")]
        call @ (Call::SessionsList(_) | Call::ProjectsList | Call::ProjectsPage(_)) => {
            let path = _database.to_owned();
            let result = tokio::task::spawn_blocking(move || read_catalog(call, &path)).await;
            match result {
                Ok(Ok(reply)) => (answer(id, reply), true),
                _ => (
                    error(
                        id,
                        ErrorCode::Internal,
                        "could not read the session catalog",
                    ),
                    true,
                ),
            }
        }
        Call::EngineStatus => {
            let response = answer(
                id,
                Reply::EngineStatus(EngineStatus {
                    engine_version: VERSION.into(),
                    pid: std::process::id(),
                    uptime_ms: u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX),
                    live_process_limit: 0,
                    supported_methods: Some(
                        METHODS
                            .iter()
                            .copied()
                            .filter(|&method| {
                                method != "projects.page"
                                    || client_minor
                                        .is_some_and(|v| v >= navak_ipc::PROJECTS_PAGE_MINOR)
                            })
                            .map(str::to_owned)
                            .collect(),
                    ),
                    session_service: Some(false),
                    agent_cli: Some(AgentCliStatus {
                        path: None,
                        problem: Some("Session management is unavailable".into()),
                    }),
                    ..Default::default()
                }),
            );
            (response, true)
        }
        _ => (
            error(
                id,
                ErrorCode::UnknownMethod,
                "method unavailable on this endpoint",
            ),
            false,
        ),
    }
}

pub(super) async fn connection(stream: UnixStream, since: Instant, database: std::path::PathBuf) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut bytes = Vec::new();
    let mut client_minor = None;
    loop {
        let idle = Duration::from_secs(if client_minor.is_some() { 60 } else { 10 });
        let (response, keep) =
            match tokio::time::timeout(idle, read_frame(&mut reader, &mut bytes, LIMIT)).await {
                Ok(Ok(true)) => request(&bytes, &mut client_minor, since, &database).await,
                Ok(Err(FrameError::TooLarge { .. })) => (
                    error(
                        0,
                        ErrorCode::FrameTooLarge,
                        "diagnostic frame exceeds 64 KiB",
                    ),
                    false,
                ),
                _ => break,
            };
        let frame = match encode_frame(&response, LIMIT) {
            Ok(frame) => frame,
            Err(_) => {
                let message = match &response.outcome {
                    navak_ipc::Outcome::Result(body)
                        if body
                            .get("projects")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|items| items.len() == 1) =>
                    {
                        "one project entry exceeds the 64 KiB diagnostic frame"
                    }
                    _ => "response exceeds 64 KiB",
                };
                let oversized = error(response.id, ErrorCode::FrameTooLarge, message);
                let Ok(frame) = encode_frame(&oversized, LIMIT) else {
                    break;
                };
                frame
            }
        };
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), write.write_all(&frame)).await,
            Ok(Ok(()))
        ) || !keep
        {
            break;
        }
    }
}

#[cfg(target_os = "linux")]
fn read_catalog(
    call: Call,
    path: &std::path::Path,
) -> Result<Reply, Box<dyn std::error::Error + Send + Sync>> {
    use navak_store::catalog::Catalog;
    let mut catalog = path
        .try_exists()?
        .then(|| Catalog::open(path))
        .transpose()?;
    match call {
        Call::ProjectsList => Ok(Reply::Projects(
            catalog
                .map(|db| db.projects((LIMIT / 16) as u32))
                .transpose()?
                .unwrap_or_default(),
        )),
        Call::ProjectsPage(params) => {
            let after = params.cursor.map(|c| c.after);
            let through = params.cursor.map(|c| c.through);
            let (projects, upper) = catalog
                .as_mut()
                .map(|db| db.project_page(after, through, params.limit))
                .transpose()?
                .unwrap_or_default();
            let next = projects.last().and_then(|last| {
                upper.map(|through| navak_ipc::ProjectPageCursor {
                    after: last.id,
                    through,
                })
            });
            Ok(Reply::ProjectPage(navak_ipc::ProjectPage {
                projects,
                next,
            }))
        }
        Call::SessionsList(params) => {
            // Even a project has more than 16 bytes of required JSON fields;
            // a session has more than 128. At these ceilings the encoder must
            // return FrameTooLarge, without loading an unbounded result set.
            let mut filter = crate::session_filter::session_filter(params);
            filter.limit = filter.limit.min((LIMIT / 128) as u32);
            let (sessions, total) = catalog
                .as_mut()
                .map(|db| db.page(&filter))
                .transpose()?
                .unwrap_or_default();
            Ok(Reply::SessionPage(navak_ipc::SessionPage {
                sessions,
                total,
                runtime: Vec::new(),
            }))
        }
        _ => Err("invalid catalog query".into()),
    }
}
