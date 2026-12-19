#![cfg_attr(windows, windows_subsystem = "windows")]

//! Private stdio child of the engine. One process serves one signed installation.
use navak_plugins::{
    CallError, CommandDecl, PackageLimits, PanelTree, Sandbox, SandboxError, TrustedPublisher,
    TrustedPublishers, WasmtimeRuntime, install_files, verify_package,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};

const MAX_REQUEST: usize = 32 * 1024;
const MAX_RESPONSE: usize = 512 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    version: u8,
    id: String,
    digest: String,
    publisher: TrustedPublisher,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Activate,
    RunCommand {
        command: String,
        #[serde(default)]
        args: Option<String>,
    },
    RenderPanel {
        panel: String,
        state: String,
    },
    Close,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Reply<'a> {
    Ready,
    GuestFailed,
    FeedBuffered,
    OutboxPropose {
        request: &'a navak_plugins::outbox_propose::Proposal,
    },
    HttpBuffered,
    HttpFetch {
        url: &'a str,
    },
    ReadSession {
        session: &'a str,
    },
    SendToSession {
        session: &'a str,
        text: &'a str,
    },
    Storage {
        call: &'a navak_plugins::StorageCall,
    },
    Commands {
        commands: &'a [CommandDecl],
    },
    Panel {
        panel: PanelTree,
    },
    CommandFinished,
    Closed,
}

/// Length and payload are both read exactly. A clean EOF is only valid between calls.
fn frame(reader: &mut impl Read, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut size = [0; 4];
    loop {
        match reader.read(&mut size[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    reader.read_exact(&mut size[1..])?;
    let size = u32::from_le_bytes(size) as usize;
    if size == 0 || size > limit {
        return Err(invalid());
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data)?;
    Ok(Some(data))
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn reply(writer: &mut impl Write, value: &Reply<'_>) -> io::Result<()> {
    let data = serde_json::to_vec(value).map_err(|_| invalid())?;
    if data.len() > MAX_RESPONSE {
        return Err(invalid());
    }
    writer.write_all(&(data.len() as u32).to_le_bytes())?;
    writer.write_all(&data)?;
    writer.flush()
}

// A WIT import runs synchronously while the outer command loop is not reading stdin.
#[derive(Debug)]
struct ParentStorage;

impl ParentStorage {
    fn call(
        &self,
        call: navak_plugins::StorageCall,
    ) -> Result<navak_plugins::StorageAnswer, navak_plugins::StorageError> {
        use navak_plugins::StorageError::{Limit, Unavailable};
        if !call.fits_entry() {
            return Err(Limit);
        }
        reply(&mut io::stdout().lock(), &Reply::Storage { call: &call })
            .map_err(|_| Unavailable)?;
        let bytes = frame(&mut io::stdin().lock(), navak_plugins::STORAGE_FRAME_BYTES)
            .map_err(|_| Unavailable)?
            .ok_or(Unavailable)?;
        serde_json::from_slice(&bytes).map_err(|_| Unavailable)
    }
}

#[derive(Debug)]
struct ParentFeed;

#[derive(Debug)]
struct ParentOutbox;

impl navak_plugins::outbox_propose::OutboxProposer for ParentOutbox {
    fn propose(
        &self,
        request: &navak_plugins::outbox_propose::Proposal,
    ) -> navak_plugins::outbox_propose::ProposalAnswer {
        use navak_plugins::outbox_propose::ProposalAnswer;
        let submit = || -> io::Result<ProposalAnswer> {
            reply(&mut io::stdout().lock(), &Reply::OutboxPropose { request })?;
            let bytes = frame(&mut io::stdin().lock(), 128)?.ok_or_else(invalid)?;
            serde_json::from_slice(&bytes).map_err(|_| invalid())
        };
        submit().unwrap_or(ProposalAnswer::Unavailable)
    }
}

#[derive(Debug)]
struct ParentSender;

impl navak_plugins::session_send::SessionSender for ParentSender {
    fn send(&self, session: &str, text: &str) -> navak_plugins::session_send::SendAnswer {
        use navak_plugins::session_send::SendAnswer;
        let submit = || -> io::Result<SendAnswer> {
            reply(
                &mut io::stdout().lock(),
                &Reply::SendToSession { session, text },
            )?;
            let bytes = frame(&mut io::stdin().lock(), 128)?.ok_or_else(invalid)?;
            serde_json::from_slice(&bytes).map_err(|_| invalid())
        };
        submit().unwrap_or(SendAnswer::Unavailable)
    }
}

impl navak_plugins::session_feed::SessionFeed for ParentFeed {
    fn read(&self, session: &str) -> navak_plugins::session_feed::FeedAnswer {
        use navak_plugins::session_feed::{FEED_FRAME_BYTES, FeedAnswer};
        let read = || -> io::Result<FeedAnswer> {
            reply(&mut io::stdout().lock(), &Reply::ReadSession { session })?;
            let bytes = frame(&mut io::stdin().lock(), FEED_FRAME_BYTES)?.ok_or_else(invalid)?;
            let answer: FeedAnswer = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if matches!(answer, FeedAnswer::Page { .. }) && !released(Reply::FeedBuffered)? {
                return Ok(FeedAnswer::Denied);
            }
            Ok(answer)
        };
        read().unwrap_or(FeedAnswer::Unavailable)
    }
}

// The trusted host drains the body and frame header before the engine releases one byte.
fn released(buffered: Reply<'_>) -> io::Result<bool> {
    let mut input = io::stdin().lock();
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    if u32::from_le_bytes(size) != 1 {
        return Err(invalid());
    }
    reply(&mut io::stdout().lock(), &buffered)?;
    let mut decision = [0; 1];
    input.read_exact(&mut decision)?;
    match decision[0] {
        b'1' => Ok(true),
        b'0' => Ok(false),
        _ => Err(invalid()),
    }
}

#[derive(Debug)]
struct ParentHttp;

impl navak_plugins::http_fetch::HttpFetcher for ParentHttp {
    fn fetch(&self, url: &str) -> navak_plugins::http_fetch::FetchAnswer {
        use navak_plugins::http_fetch::{FETCH_FRAME_BYTES, FetchAnswer, MAX_BODY_BYTES};
        let read = || -> io::Result<FetchAnswer> {
            reply(&mut io::stdout().lock(), &Reply::HttpFetch { url })?;
            let bytes = frame(&mut io::stdin().lock(), FETCH_FRAME_BYTES)?.ok_or_else(invalid)?;
            let answer: FetchAnswer = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if let FetchAnswer::Body { text } = &answer {
                if !released(Reply::HttpBuffered)? {
                    return Ok(FetchAnswer::Denied);
                }
                if text.len() > MAX_BODY_BYTES {
                    return Ok(FetchAnswer::Limit);
                }
            }
            Ok(answer)
        };
        read().unwrap_or(FetchAnswer::Unavailable)
    }
}

impl navak_plugins::PrivateStorage for ParentStorage {
    fn get(&self, key: String) -> Result<Option<String>, navak_plugins::StorageError> {
        use navak_plugins::{StorageAnswer, StorageCall, StorageError};
        match self.call(StorageCall::Get { key })? {
            StorageAnswer::Value { value } => Ok(value),
            StorageAnswer::Error { error } => Err(error),
            StorageAnswer::Stored => Err(StorageError::Unavailable),
        }
    }

    fn set(&self, key: String, value: String) -> Result<(), navak_plugins::StorageError> {
        use navak_plugins::{StorageAnswer, StorageCall, StorageError};
        match self.call(StorageCall::Set { key, value })? {
            StorageAnswer::Stored => Ok(()),
            StorageAnswer::Error { error } => Err(error),
            StorageAnswer::Value { .. } => Err(StorageError::Unavailable),
        }
    }
}

// The engine may disable the installation on this signal. A policy refusal, a
// transport failure or an unavailable runtime must never be charged to the guest.
fn guest<T>(writer: &mut impl Write, result: Result<T, SandboxError>) -> io::Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(
            SandboxError::Call(CallError::Load(_) | CallError::Plugin(_))
            | SandboxError::NotDeclared(_),
        ) => Err(invalid()),
        Err(
            SandboxError::Call(CallError::Trap(_) | CallError::MemoryLimit | CallError::Timeout)
            | SandboxError::UndeclaredCommand(_)
            | SandboxError::InvalidCommandRegistration
            | SandboxError::Panel(_),
        ) => {
            reply(writer, &Reply::GuestFailed)?;
            Err(invalid())
        }
    }
}

fn run(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<()> {
    let header = frame(reader, MAX_REQUEST)?.ok_or_else(invalid)?;
    let open: Open = serde_json::from_slice(&header).map_err(|_| invalid())?;
    if !matches!(open.version, 1 | 2 | 4..=7) || open.digest.len() != 64 {
        return Err(invalid());
    }
    let limits = PackageLimits::default();
    let bytes = frame(reader, limits.max_package_bytes as usize)?.ok_or_else(invalid)?;
    if format!("{:x}", Sha256::digest(&bytes)) != open.digest {
        return Err(invalid());
    }
    let trust = TrustedPublishers::from_entries(&[open.publisher]).map_err(|_| invalid())?;
    let package = verify_package(&bytes, &trust, &limits).map_err(|_| invalid())?;
    drop(bytes);
    if package.manifest().id != open.id {
        return Err(invalid());
    }
    if package.manifest().permissions.installed_host_version() != Some(open.version) {
        return Err(invalid());
    }
    let runtime = match open.version {
        1 if package.manifest().permissions.is_empty() => WasmtimeRuntime::panel_only(),
        2 => WasmtimeRuntime::with_storage_channel(&package, std::sync::Arc::new(ParentStorage))
            .map_err(|_| invalid())?,
        4..=7 => {
            let rights = &package.manifest().permissions;
            let storage = package.manifest().permissions.storage.then(|| {
                std::sync::Arc::new(ParentStorage)
                    as std::sync::Arc<dyn navak_plugins::PrivateStorage>
            });
            let reader = rights.read_session.then(|| {
                std::sync::Arc::new(ParentFeed)
                    as std::sync::Arc<dyn navak_plugins::session_feed::SessionFeed>
            });
            let sender = rights.send_to_session.then(|| {
                std::sync::Arc::new(ParentSender)
                    as std::sync::Arc<dyn navak_plugins::session_send::SessionSender>
            });
            let http = (!rights.http_hosts.is_empty()).then(|| {
                std::sync::Arc::new(ParentHttp)
                    as std::sync::Arc<dyn navak_plugins::http_fetch::HttpFetcher>
            });
            let outbox = rights.outbox_propose.then(|| {
                std::sync::Arc::new(ParentOutbox)
                    as std::sync::Arc<dyn navak_plugins::outbox_propose::OutboxProposer>
            });
            WasmtimeRuntime::with_installed_channels(
                &package,
                navak_plugins::InstalledChannels {
                    storage,
                    feed: reader,
                    sender,
                    http,
                    outbox,
                },
            )
            .map_err(|_| invalid())?
        }
        _ => return Err(invalid()),
    };
    let files = tempfile::Builder::new().prefix("navak-plugin-").tempdir()?;
    let installed = install_files(&package, files.path()).map_err(|_| invalid())?;
    let mut sandbox = guest(
        writer,
        Sandbox::load(
            &runtime,
            installed,
            package.manifest().clone(),
            package.wasm_sha256().to_owned(),
        ),
    )?;
    drop(package);
    reply(writer, &Reply::Ready)?;
    let mut activated = None;
    while let Some(data) = frame(reader, MAX_REQUEST)? {
        let request: Request = serde_json::from_slice(&data).map_err(|_| invalid())?;
        let result = match request {
            Request::Activate => {
                let commands = match activated.as_ref() {
                    Some(commands) => commands,
                    None => activated.insert(guest(writer, sandbox.activate())?),
                };
                Reply::Commands { commands }
            }
            Request::RunCommand { command, args } => {
                if !matches!(open.version, 4..=7) && args.is_some() {
                    return Err(invalid());
                }
                let commands = activated.as_deref().ok_or_else(invalid)?;
                if !commands.iter().any(|entry| entry.id == command) {
                    return Err(invalid());
                }
                guest(
                    writer,
                    sandbox.run_command(&command, args.as_deref().unwrap_or("{}")),
                )?;
                Reply::CommandFinished
            }
            Request::RenderPanel { .. } if activated.is_none() => return Err(invalid()),
            Request::RenderPanel { panel, state } => Reply::Panel {
                panel: guest(writer, sandbox.render_panel(&panel, &state))?,
            },
            Request::Close => {
                reply(writer, &Reply::Closed)?;
                break;
            }
        };
        reply(writer, &result)?;
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    if run(&mut io::stdin(), &mut io::stdout()).is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        // Source paths, guest errors and request data are private to the process.
        std::process::ExitCode::FAILURE
    }
}
