//! Local Unix engine commands and read-only catalog queries.
#[cfg(target_os = "linux")]
mod control;
use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use clap::{Parser, Subcommand};
use navak_core::paths::Paths;
use navak_ipc::framing::{decode_object, encode_frame, read_frame};
use navak_ipc::{
    Call, EngineStatus, Hello, LINUX_DIAGNOSTIC_FRAME_BYTES, Outcome, PROTOCOL_VERSION, Request,
    Response, Welcome, unix_socket_path,
};
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;

#[derive(Parser)]
#[command(name = "navak", version, about = "Inspect the local Navak engine")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the resolved configuration, data, log and runtime paths.
    Paths,
    /// Copy credentials for the offline profile migration tool.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    ImportSkiffCredentials {
        source: std::path::PathBuf,
        destination: std::path::PathBuf,
        old_prefix: String,
        new_prefix: String,
    },
    /// List sessions, most recently active first.
    #[cfg(target_os = "linux")]
    Sessions(crate::session_list::SessionsArgs),
    /// Manage or inspect the local engine.
    Engine {
        #[command(subcommand)]
        command: EngineCommand,
    },
}

#[derive(Subcommand)]
enum EngineCommand {
    /// Start the installed engine unless this profile already has one.
    #[cfg(target_os = "linux")]
    Start {
        /// Run in this terminal until the engine is stopped.
        #[arg(long)]
        foreground: bool,
    },
    /// Stop this profile's installed engine and wait for its exit.
    #[cfg(target_os = "linux")]
    Stop,
    /// Configure startup at the next graphical login.
    #[cfg(target_os = "macos")]
    Autostart {
        #[arg(value_name = "on|off|status")]
        mode: crate::launch_agent::Mode,
    },
    /// Query the engine's read-only diagnostics socket.
    Status {
        #[arg(long)]
        json: bool,
    },
}

const TIMEOUT: Duration = Duration::from_secs(3);
// Match the Windows client's call timeout for database-backed queries.
#[cfg(target_os = "linux")]
const CATALOG_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("navak: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<ExitCode> {
    match command {
        #[cfg(target_os = "linux")]
        Command::ImportSkiffCredentials {
            source,
            destination,
            old_prefix,
            new_prefix,
        } => {
            navak_credentials::import_profile(&source, &destination, &old_prefix, &new_prefix)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(target_os = "linux")]
        Command::Engine {
            command: action @ (EngineCommand::Start { .. } | EngineCommand::Stop),
        } => {
            let paths = Paths::from_env()?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            if let EngineCommand::Start { foreground } = action {
                runtime.block_on(control::start(&paths, foreground))
            } else {
                runtime.block_on(control::stop(&paths))
            }
        }
        #[cfg(target_os = "macos")]
        Command::Engine {
            command: EngineCommand::Autostart { mode },
        } => {
            let home = std::env::var_os("HOME").context("HOME is required")?;
            if matches!(mode, crate::launch_agent::Mode::On) {
                // launchd doesn't inherit this terminal's NAVAK_HOME override.
                let profile = Paths::macos_profile(Path::new(&home));
                std::os::unix::net::SocketAddr::from_pathname(unix_socket_path(&profile))
                    .context("login engine socket path is too long for macOS")?;
            }
            let engine = std::env::current_exe()?.with_file_name("navak-engine");
            let enabled = crate::launch_agent::configure(Path::new(&home), &engine, mode)?;
            println!("autostart {}", if enabled { "on" } else { "off" });
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(target_os = "linux")]
        Command::Sessions(args) => {
            let path = unix_socket_path(&Paths::from_env()?);
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(sessions_at(&path, args))
        }
        Command::Paths => {
            let paths = Paths::from_env()?;
            println!("config: {}", paths.config_file().display());
            println!("mcp:    {}", paths.mcp_config_file().display());
            println!("data:   {}", paths.data_dir().display());
            println!("logs:   {}", paths.logs_dir().display());
            println!("socket: {}", unix_socket_path(&paths).display());
            Ok(ExitCode::SUCCESS)
        }
        Command::Engine {
            command: EngineCommand::Status { json },
        } => {
            let paths = Paths::from_env()?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let status = runtime.block_on(timed_status(&unix_socket_path(&paths), TIMEOUT))?;
            if json {
                let result = match &status {
                    Some(status) => {
                        serde_json::json!({ "running": true, "status": status, "resources": null })
                    }
                    None => serde_json::json!({ "running": false }),
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else if let Some(status) = &status {
                println!(
                    "Navak engine {}, PID {}, uptime {} ms",
                    status.engine_version.escape_debug(),
                    status.pid,
                    status.uptime_ms
                );
                if status.session_service == Some(false) {
                    println!("Session service unavailable");
                }
            } else {
                println!("the Navak engine is not running");
            }
            Ok(if status.is_some() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(3)
            })
        }
    }
}

async fn timed_status(path: &Path, timeout: Duration) -> Result<Option<EngineStatus>> {
    tokio::time::timeout(
        timeout,
        status_at(path, rustix::process::geteuid().as_raw()),
    )
    .await
    .context("engine status timed out")?
}

async fn status_at(path: &Path, owner: u32) -> Result<Option<EngineStatus>> {
    let Some((mut stream, welcome)) = connect(path, owner).await? else {
        return Ok(None);
    };
    let status: EngineStatus = request(&mut stream, 2, Call::EngineStatus).await?;
    ensure!(
        status.pid == welcome.pid,
        "engine status does not match its welcome"
    );
    Ok(Some(status))
}

async fn connect(path: &Path, owner: u32) -> Result<Option<(BufReader<UnixStream>, Welcome)>> {
    let stream = match UnixStream::connect(path).await {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e).context("connecting to the Unix engine socket"),
    };
    let peer = stream.peer_cred()?;
    ensure!(
        peer.uid() == owner,
        "Unix engine socket belongs to another user"
    );
    let peer_pid = peer
        .pid()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
        .context("Unix engine socket peer PID is unavailable")?;
    let mut stream = BufReader::new(stream);
    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        client_name: "navak-cli".into(),
        client_version: env!("CARGO_PKG_VERSION").into(),
    };
    let welcome: Welcome = request(&mut stream, 1, Call::Hello(hello)).await?;
    ensure!(
        welcome.pid == peer_pid,
        "engine welcome does not match the socket peer PID"
    );
    ensure!(
        PROTOCOL_VERSION.is_compatible_with(welcome.protocol_version),
        "incompatible engine protocol"
    );
    Ok(Some((stream, welcome)))
}

#[cfg(target_os = "linux")]
async fn sessions_at(path: &Path, args: crate::session_list::SessionsArgs) -> Result<ExitCode> {
    let Some((mut stream, welcome)) =
        tokio::time::timeout(TIMEOUT, connect(path, rustix::process::geteuid().as_raw()))
            .await
            .context("session list handshake timed out")??
    else {
        eprintln!("the Navak engine is not running");
        return Ok(ExitCode::from(3));
    };
    ensure!(
        args.agent_session_id.is_none() || welcome.protocol_version.minor >= 28,
        "sessions.list agent_session_id requires protocol 1.28"
    );
    let json = args.json;
    let filtered = args.project.is_some();
    let minor = welcome.protocol_version.minor;
    let mut last_id = 1;
    let mut projects = if filtered {
        project_catalog(&mut stream, minor, &mut last_id).await?
    } else {
        Vec::new()
    };
    let filter = crate::session_list::filter(args, &projects)?;
    let page = list_pages(&mut stream, filter, &mut last_id).await?;
    if !json && !filtered && !page.sessions.is_empty() {
        // Read names after the sessions so projects created during session pagination are included.
        projects = project_catalog(&mut stream, minor, &mut last_id).await?;
        let mut needed: std::collections::HashSet<_> =
            page.sessions.iter().map(|s| s.project_id).collect();
        for project in &projects {
            needed.remove(&project.id);
        }
        ensure!(
            needed.is_empty(),
            "the project catalog changed while listing sessions; retry the command"
        );
    }
    crate::session_list::print_page(page, projects, json)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(target_os = "linux")]
fn oversized(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<navak_ipc::RpcError>()
        .is_some_and(|rpc| rpc.code == navak_ipc::ErrorCode::FrameTooLarge)
}

#[cfg(target_os = "linux")]
async fn project_catalog(
    stream: &mut BufReader<UnixStream>,
    minor: u32,
    last_id: &mut u64,
) -> Result<Vec<navak_core::model::Project>> {
    use navak_core::model::Project;
    use navak_ipc::{MAX_PROJECT_PAGE_ROWS, PROJECTS_PAGE_MINOR, ProjectPage, ProjectPageRequest};
    *last_id += 1;

    match tokio::time::timeout(
        CATALOG_TIMEOUT,
        request(stream, *last_id, Call::ProjectsList),
    )
    .await
    .context("project list timed out")?
    {
        Ok(projects) => return Ok(projects),
        Err(e) if oversized(&e) => {
            ensure!(
                minor >= PROJECTS_PAGE_MINOR,
                "project catalog exceeds 64 KiB; update the engine to protocol 1.75 for paged project names"
            );
        }
        Err(e) => return Err(e),
    }
    let mut params = ProjectPageRequest {
        limit: MAX_PROJECT_PAGE_ROWS,
        cursor: None,
    };
    let mut projects = Vec::new();
    loop {
        *last_id += 1;
        let reply = tokio::time::timeout(
            CATALOG_TIMEOUT,
            request::<ProjectPage>(stream, *last_id, Call::ProjectsPage(params.clone())),
        )
        .await
        .context("project page timed out")?;
        let page = match reply {
            Ok(page) => page,
            Err(e) if oversized(&e) => {
                ensure!(
                    params.limit > 1,
                    "one project entry exceeds the 64 KiB diagnostic frame"
                );
                params.limit = params.limit.div_ceil(2);
                continue;
            }
            Err(e) => return Err(e),
        };
        ensure!(
            page.projects.len() <= params.limit as usize,
            "engine returned too many projects"
        );
        let mut after = params.cursor.map(|c| c.after.0);
        let upper = params.cursor.or(page.next).map(|c| c.through.0);
        for item in &page.projects {
            ensure!(
                after.is_none_or(|previous| item.id.0 > previous)
                    && upper.is_none_or(|end| item.id.0 <= end),
                "invalid project page order"
            );
            after = Some(item.id.0);
        }
        if let Some(next) = page.next {
            ensure!(
                !page.projects.is_empty()
                    && Some(next.after.0) == after
                    && next.through.0 > next.after.0
                    && Some(next.through.0) == upper,
                "invalid project page continuation"
            );
        }
        projects.extend(page.projects);
        params.cursor = page.next;
        if params.cursor.is_none() {
            Project::qualify_names(&mut projects);
            return Ok(projects);
        }
    }
}

/// Assemble the requested CLI page even when the socket needs several bounded frames.
#[cfg(target_os = "linux")]
async fn list_pages(
    stream: &mut BufReader<UnixStream>,
    mut filter: navak_ipc::ListSessions,
    last_id: &mut u64,
) -> Result<navak_ipc::SessionPage> {
    use navak_ipc::SessionPage;
    let wanted = if filter.limit == 0 {
        u32::MAX
    } else {
        filter.limit
    };
    let mut size = wanted.min(128);
    let mut result = SessionPage {
        sessions: Vec::new(),
        total: 0,
        runtime: Vec::new(),
    };
    loop {
        *last_id += 1;
        filter.limit = size.min(wanted - filter.offset);
        let page = tokio::time::timeout(
            CATALOG_TIMEOUT,
            request::<SessionPage>(stream, *last_id, Call::SessionsList(filter.clone())),
        )
        .await
        .context("session list timed out")?;
        match page {
            Err(e) if filter.limit > 1 && oversized(&e) => {
                size = filter.limit.div_ceil(2);
            }
            Err(e) => return Err(e),
            Ok(page) => {
                let count = u32::try_from(page.sessions.len())?;
                ensure!(
                    count <= filter.limit,
                    "engine returned more sessions than requested"
                );
                result.total = page.total;
                result.sessions.extend(page.sessions);
                result.runtime.extend(page.runtime);
                filter.offset += count;
                if count < filter.limit
                    || filter.offset == wanted
                    || u64::from(filter.offset) >= result.total
                {
                    return Ok(result);
                }
            }
        }
    }
}

async fn request<T: serde::de::DeserializeOwned>(
    stream: &mut BufReader<UnixStream>,
    id: u64,
    call: Call,
) -> Result<T> {
    let frame = encode_frame(&Request { id, call }, LINUX_DIAGNOSTIC_FRAME_BYTES)?;
    stream.get_mut().write_all(&frame).await?;
    let mut bytes = Vec::new();
    if !read_frame(stream, &mut bytes, LINUX_DIAGNOSTIC_FRAME_BYTES).await? {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "engine closed before replying",
        )
        .into());
    }
    let response: Response = decode_object(&bytes, LINUX_DIAGNOSTIC_FRAME_BYTES)?;
    ensure!(response.id == id, "unexpected response id");
    match response.outcome {
        Outcome::Result(value) => {
            serde_json::from_value(value).context("invalid diagnostic result")
        }
        Outcome::Error(error) => {
            Err(navak_ipc::RpcError::new(error.code, "engine rejected the request").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt as _;
    use tokio::net::UnixListener;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_older_catalog_server_keeps_small_lists_and_reports_oversize() -> Result<()> {
        use navak_core::model::{Project, ProjectId};
        use navak_ipc::{ErrorCode, Reply, RpcError};
        for too_large in [false, true] {
            let (client, peer) = UnixStream::pair()?;
            let server = async move {
                let mut peer = BufReader::new(peer);
                let mut frame = Vec::new();
                read_frame(&mut peer, &mut frame, LINUX_DIAGNOSTIC_FRAME_BYTES).await?;
                let req: Request = decode_object(&frame, LINUX_DIAGNOSTIC_FRAME_BYTES)?;
                ensure!(matches!(req.call, Call::ProjectsList));
                let response = if too_large {
                    Response::error(
                        req.id,
                        RpcError::new(ErrorCode::FrameTooLarge, "large fixture"),
                    )
                } else {
                    Response::ok(
                        req.id,
                        &Reply::Projects(vec![Project {
                            id: ProjectId(1),
                            name: "small".into(),
                            path: "/fixture/small".into(),
                            hidden: None,
                        }]),
                    )?
                };
                peer.get_mut()
                    .write_all(&encode_frame(&response, LINUX_DIAGNOSTIC_FRAME_BYTES)?)
                    .await?;
                Ok::<_, anyhow::Error>(())
            };
            let mut client = BufReader::new(client);
            let mut id = 1;
            let (sent, result) = tokio::join!(server, project_catalog(&mut client, 74, &mut id));
            sent?;
            assert_eq!(id, 2);
            if too_large {
                assert!(result.unwrap_err().to_string().contains("protocol 1.75"));
            } else {
                assert_eq!(result?[0].name, "small");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn checks_server_uid_before_sending_hello() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mock.sock");
        let listener = UnixListener::bind(&path)?;
        let other_uid = rustix::process::geteuid().as_raw() ^ 1;
        let err = status_at(&path, other_uid).await.unwrap_err();
        ensure!(err.to_string().contains("another user"));
        let (mut peer, _) = listener.accept().await?;
        let mut byte = [0];
        assert_eq!(peer.read(&mut byte).await?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn refuses_a_consistent_but_incorrect_diagnostic_pid() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mock.sock");
        let listener = UnixListener::bind(&path)?;
        let server = async {
            let (peer, _) = listener.accept().await?;
            let mut peer = BufReader::new(peer);
            let mut frame = Vec::new();
            ensure!(read_frame(&mut peer, &mut frame, LINUX_DIAGNOSTIC_FRAME_BYTES).await?);
            let hello = decode_object::<Request>(&frame, LINUX_DIAGNOSTIC_FRAME_BYTES)?;
            assert!(matches!(hello.call, Call::Hello(_)));
            let claimed = std::process::id() + 1;
            let welcome = Welcome {
                protocol_version: PROTOCOL_VERSION,
                engine_version: "fixture".into(),
                pid: claimed,
            };
            let welcome = Response::ok(hello.id, &navak_ipc::Reply::Welcome(welcome))?;
            peer.get_mut()
                .write_all(&encode_frame(&welcome, LINUX_DIAGNOSTIC_FRAME_BYTES)?)
                .await?;
            let asked = read_frame(&mut peer, &mut frame, LINUX_DIAGNOSTIC_FRAME_BYTES).await?;
            if asked {
                let request = decode_object::<Request>(&frame, LINUX_DIAGNOSTIC_FRAME_BYTES)?;
                assert!(matches!(request.call, Call::EngineStatus));
                let status = EngineStatus {
                    pid: claimed,
                    engine_version: "fixture".into(),
                    ..EngineStatus::default()
                };
                let reply = Response::ok(request.id, &navak_ipc::Reply::EngineStatus(status))?;
                peer.get_mut()
                    .write_all(&encode_frame(&reply, LINUX_DIAGNOSTIC_FRAME_BYTES)?)
                    .await?;
            }
            Ok::<_, anyhow::Error>(asked)
        };
        let (result, second_request) = tokio::join!(timed_status(&path, TIMEOUT), server);
        assert!(result.unwrap_err().to_string().contains("socket peer PID"));
        assert!(!second_request?);
        Ok(())
    }

    #[tokio::test]
    async fn refuses_an_unrelated_response_id() -> Result<()> {
        let (stream, mut peer) = UnixStream::pair()?;
        peer.write_all(b"{\"id\":7,\"result\":null}\n").await?;
        let result =
            request::<EngineStatus>(&mut BufReader::new(stream), 2, Call::EngineStatus).await;
        assert!(result.unwrap_err().to_string().contains("response id"));
        Ok(())
    }

    #[tokio::test]
    async fn a_silent_peer_cannot_hold_the_console_open() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mock.sock");
        let _listener = UnixListener::bind(&path)?;
        let err = timed_status(&path, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        Ok(())
    }

    #[tokio::test]
    async fn refuses_a_frame_above_the_server_limit() -> Result<()> {
        let (stream, mut peer) = UnixStream::pair()?;
        let writer = tokio::spawn(async move {
            let mut frame = vec![b' '; LINUX_DIAGNOSTIC_FRAME_BYTES + 1];
            frame.push(b'\n');
            peer.write_all(&frame).await
        });
        let err = request::<EngineStatus>(&mut BufReader::new(stream), 2, Call::EngineStatus)
            .await
            .unwrap_err();
        assert!(matches!(
            err.downcast_ref::<navak_ipc::FrameError>(),
            Some(navak_ipc::FrameError::TooLarge { .. })
        ));
        let _ = writer.await?;
        Ok(())
    }
}
