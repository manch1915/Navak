//! Engine-owned inherited pipes and kill-on-close job for the installed preview helper.

pub(super) mod capture;

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use navak_core::paths::{HOME_OVERRIDE_ENV, Paths};
use navak_ipc::{
    ErrorCode, PREVIEW_ADDRESS_BYTES, PreviewBlock, PreviewNavigateAction, PreviewNavigation,
    PreviewPickAction, PreviewPickReply, PreviewPickRequest, PreviewTabAction, PreviewTabs,
    RpcError,
};
use navak_win::pipe_peer::{PeerProcess, new_agent_job};
use navak_win::webview_policy::{self, Profile, ProfileDir};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{Instant, timeout};

use super::{Outcome, unavailable};

#[cfg(test)]
#[path = "process/tests.rs"]
mod lifecycle_tests;

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REPLY: usize = 256;
const MAX_PICK_REPLY: usize = 16 * 1024;
// Accept bounded JSON escapes even if every address byte needs a six-byte escape.
const MAX_NAV_REPLY: usize = 6 * PREVIEW_ADDRESS_BYTES + MAX_REPLY;

pub(super) struct Prepared {
    command: Command,
    profile: ProfileDir,
    _image: File,
}

fn blocked(reason: PreviewBlock) -> RpcError {
    RpcError::new(
        ErrorCode::PreviewBlocked(reason),
        "preview startup check failed",
    )
}

fn startup_error(error: webview_policy::Error) -> RpcError {
    match error {
        webview_policy::Error::PolicyOverride => blocked(PreviewBlock::Policy),
        webview_policy::Error::DebugPort => blocked(PreviewBlock::DebugPort),
        webview_policy::Error::Profile => blocked(PreviewBlock::Profile),
        webview_policy::Error::Io(_) => unavailable(),
    }
}

pub(super) fn prepare(rich: bool) -> Result<Prepared, RpcError> {
    webview_policy::check_registry(None).map_err(startup_error)?;
    let paths = Paths::from_env().map_err(|_| unavailable())?;
    let executable = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| unavailable())?;
    let install = executable.parent().ok_or_else(unavailable)?;
    let home_override = std::env::var_os(HOME_OVERRIDE_ENV).is_some_and(|v| !v.is_empty());
    prepare_at(install, &paths, home_override, rich)
}

fn prepare_at(
    install: &Path,
    paths: &Paths,
    home_override: bool,
    rich: bool,
) -> Result<Prepared, RpcError> {
    let image = pin_image(install)?;
    let profile = ProfileDir::prepare(paths, install, Profile::Owner).map_err(startup_error)?;
    let mut command = Command::from(webview_policy::helper_command(install));
    command
        .env("NAVAK_PREVIEW_PICK_FRAGMENT_V1", "1")
        .env(
            "NAVAK_PREVIEW_PICK_DETAILS_V1",
            if rich { "1" } else { "0" },
        )
        .current_dir(install)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(navak_win::spawn::no_window_flags(
            navak_win::CREATE_SUSPENDED,
        ))
        .kill_on_drop(true);
    let pid = std::process::id();
    command.env_remove(super::agent_wire::CAPABILITY_ENV);
    command.env_remove(super::agent_wire::SNAPSHOT_ENV);
    if let Some(created) = PeerProcess::open(pid)
        .and_then(|p| p.created_at())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
    {
        command.env(
            super::agent_wire::CAPABILITY_ENV,
            super::agent_wire::capability_marker(pid, created.as_millis()),
        );
        command.env(
            super::agent_wire::SNAPSHOT_ENV,
            super::agent_wire::capability_marker(pid, created.as_millis()),
        );
    }
    if home_override {
        command.env(
            HOME_OVERRIDE_ENV,
            paths.data_dir().parent().ok_or_else(unavailable)?,
        );
    }
    Ok(Prepared {
        command,
        profile,
        _image: image,
    })
}

fn pin_image(install: &Path) -> Result<File, RpcError> {
    let path = install.join("navak-browser.exe");
    // Open the entry itself without following a final link, and keep write/delete sharing
    // denied until CreateProcess has mapped it. The directory comes only from this engine.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000)
        .open(&path)
        .map_err(|_| unavailable())?;
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file()
        || metadata.file_attributes() & 0x400 != 0
        || path.canonicalize().map_err(|_| unavailable())?.parent() != Some(install)
    {
        return Err(unavailable());
    }
    Ok(file)
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Frame<'a> {
    Open {
        parent_hwnd: u64,
        parent_pid: u32,
        origin: &'a str,
        rect: [i32; 4],
        profile: &'static str,
        udf: &'a Path,
    },
    Layout {
        rect: [i32; 4],
        visible: bool,
    },
    AgentOpen,
    AgentDocument,
    AgentAbort,
    AgentClose,
    AgentStep {
        document: std::num::NonZeroU64,
        step: super::agent_wire::Step,
    },
    Ping,
    NavRead,
    NavBack,
    NavForward,
    #[serde(rename = "pin_document")]
    PinDocument {
        tab: u32,
        document: std::num::NonZeroU64,
    },
    #[serde(rename = "release_document")]
    ReleaseDocument {
        tab: u32,
        document: std::num::NonZeroU64,
    },
    #[serde(rename = "frame_document")]
    Document {
        tab: u32,
    },
    #[serde(rename = "capture_frame")]
    Capture {
        document: std::num::NonZeroU64,
        tab: u32,
    },
    PickStart {
        tab: u32,
        ticket: u64,
    },
    PickRead {
        tab: u32,
        ticket: u64,
    },
    PickCancel {
        tab: u32,
        ticket: u64,
    },
    TabRead,
    TabNew,
    TabSelect {
        tab: u32,
    },
    TabClose {
        tab: u32,
    },
    Visit {
        address: std::borrow::Cow<'a, str>,
    },
    Reload,
    Viewport {
        preset: navak_ipc::PreviewViewport,
    },
    Close,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Reply {
    AgentAborted {},
    Agent {
        data: super::agent_wire::Data,
    },
    Ready {
        browser_pid: u32,
        #[serde(default)]
        agent_geometry_v1: bool,
        #[serde(default)]
        agent_snapshot_v1: bool,
    },
    Pong {},
    Applied {},
    Navigation(PreviewNavigation),
    Tabs(PreviewTabs),
    Picker(PreviewPickReply),
    #[serde(rename = "document_pinned")]
    DocumentPinned {
        tab: u32,
        document: std::num::NonZeroU64,
    },
    #[serde(rename = "document_released")]
    DocumentReleased {
        tab: u32,
        document: std::num::NonZeroU64,
    },
    #[serde(rename = "frame_document")]
    FrameDocument {
        tab: u32,
        document: std::num::NonZeroU64,
    },
    Frame {
        document: std::num::NonZeroU64,
        tab: u32,
        png: capture::PrivatePng,
    },
    Closed {},
    Error {
        #[serde(deserialize_with = "read_failure_code")]
        code: String,
    },
}

fn read_failure_code<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let code = String::deserialize(de)?;
    Ok(match code.as_str() {
        "controller" | "parent" | "profile" | "debug_port" | "origin" | "navigation"
        | "environment" | "runtime" | "browser_exit" | "protocol" | "timeout" => code,
        _ => "unexpected".into(),
    })
}

/// Return only a path for the helper to resolve against its own pinned origin.
pub(super) fn visit_path<'a>(address: &'a str, origin: &str) -> Option<std::borrow::Cow<'a, str>> {
    use std::borrow::Cow;
    if address.len() > PREVIEW_ADDRESS_BYTES
        || address.contains('\\')
        || address.chars().any(char::is_control)
    {
        return None;
    }
    let path = if address.starts_with('/') {
        Cow::Borrowed(address)
    } else {
        let (_, rest) = address.split_once("://")?;
        let tail = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
        let absolute_origin = &address[..address.len() - tail.len()];
        // Rust integer parsing also accepts a leading '+', which is not a URL port.
        if absolute_origin.contains('+')
            || navak_preview::LocalUrl::parse(absolute_origin)
                .ok()?
                .to_url()
                != origin
        {
            return None;
        }
        if tail.starts_with('/') {
            Cow::Borrowed(tail)
        } else {
            Cow::Owned(format!("/{tail}"))
        }
    };
    PreviewNavigation::is_local_path(&path).then_some(path)
}

fn navigation_frame<'a>(action: &'a PreviewNavigateAction, origin: &str) -> (Frame<'a>, bool) {
    match action {
        PreviewNavigateAction::Read => (Frame::NavRead, false),
        PreviewNavigateAction::Back => (Frame::NavBack, false),
        PreviewNavigateAction::Forward => (Frame::NavForward, false),
        PreviewNavigateAction::Visit { address } => match visit_path(address, origin) {
            Some(address) => (Frame::Visit { address }, false),
            None => (Frame::NavRead, true),
        },
    }
}

fn tab_frame(action: PreviewTabAction) -> Frame<'static> {
    match action {
        PreviewTabAction::Read => Frame::TabRead,
        PreviewTabAction::New => Frame::TabNew,
        PreviewTabAction::Select { tab } => Frame::TabSelect { tab },
        PreviewTabAction::Close { tab } => Frame::TabClose { tab },
    }
}

enum BrowserProcess {
    NotStarted,
    Opening,
    Identified(PeerProcess),
    Unverifiable,
}

pub(super) struct Helper {
    child: Child,
    job: Arc<navak_win::Job>,
    browser: BrowserProcess,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    partial_reply: Vec<u8>,
    agent_aligned: bool,
    agent_supported: bool,
    snapshot_supported: bool,
    udf: PathBuf,
}

impl Helper {
    pub(super) fn spawn(mut prepared: Prepared) -> Result<Self, RpcError> {
        let job = new_agent_job(None).map_err(|_| unavailable())?;
        let mut child = prepared.command.spawn().map_err(|_| unavailable())?;
        let pid = child.id().ok_or_else(unavailable)?;
        // Keep the live child/process object while registering this suspended PID.
        job.assign_pid(pid).map_err(|_| unavailable())?;
        let input = child.stdin.take().ok_or_else(unavailable)?;
        let output = BufReader::new(child.stdout.take().ok_or_else(unavailable)?);
        navak_win::resume_process(pid).map_err(|_| unavailable())?;
        Ok(Self {
            child,
            job,
            browser: BrowserProcess::NotStarted,
            partial_reply: Vec::new(),
            agent_aligned: true,
            agent_supported: false,
            snapshot_supported: false,
            input,
            output,
            udf: prepared.profile.udf().to_owned(),
        })
    }

    async fn send(&mut self, frame: Frame<'_>) -> Outcome {
        let mut bytes = serde_json::to_vec(&frame).map_err(|_| unavailable())?;
        if bytes.len() >= 16 * 1024 {
            return Err(unavailable());
        }
        bytes.push(b'\n');
        timeout(IO_TIMEOUT, async {
            self.input.write_all(&bytes).await?;
            self.input.flush().await
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())
    }

    async fn reply(&mut self, limit: Duration) -> Result<Reply, RpcError> {
        self.reply_with_limit(limit, MAX_REPLY).await
    }

    async fn reply_with_limit(&mut self, limit: Duration, max: usize) -> Result<Reply, RpcError> {
        read_reply_before(&mut self.output, &mut self.partial_reply, max, limit)
            .await
            .map_err(|_| unavailable())
    }

    fn identify_browser(&mut self, pid: u32) -> Outcome {
        match &self.browser {
            BrowserProcess::Identified(process) if process.pid() == pid => {}
            BrowserProcess::Opening | BrowserProcess::NotStarted => {
                // Retain a read-only handle even for a runtime we must refuse. An empty
                // helper job alone cannot prove that such a browser has left the profile.
                self.browser = BrowserProcess::Unverifiable;
                let process = PeerProcess::open(pid).map_err(|_| unavailable())?;
                self.browser = BrowserProcess::Identified(process);
            }
            _ => {
                self.browser = BrowserProcess::Unverifiable;
                return Err(unavailable());
            }
        }
        match &self.browser {
            BrowserProcess::Identified(process) if process.is_in(&self.job).unwrap_or(false) => {
                Ok(())
            }
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn open(
        &mut self,
        parent_hwnd: u64,
        parent_pid: u32,
        origin: &str,
        rect: [i32; 4],
    ) -> Outcome {
        let udf = self.udf.clone();
        self.browser = BrowserProcess::Opening;
        self.send(Frame::Open {
            parent_hwnd,
            parent_pid,
            origin,
            rect,
            profile: Profile::Owner.name(),
            udf: &udf,
        })
        .await
        .inspect_err(|_| tracing::warn!(reason = "open_write", "preview: page could not open"))?;
        let ready = read_reply_before(
            &mut self.output,
            &mut self.partial_reply,
            MAX_REPLY,
            Duration::from_secs(18),
        )
        .await
        .map_err(|reason| {
            tracing::warn!(reason, "preview: page could not open");
            unavailable()
        })?;
        match ready {
            Reply::Ready {
                browser_pid,
                agent_geometry_v1,
                agent_snapshot_v1,
            } => {
                self.identify_browser(browser_pid).inspect_err(|_| {
                    tracing::warn!(reason = "runtime_identity", "preview: page could not open")
                })?;
                self.agent_supported = agent_geometry_v1;
                self.snapshot_supported = agent_geometry_v1 && agent_snapshot_v1;
                Ok(())
            }
            Reply::Error { code } => {
                let reason = code.as_str();
                tracing::warn!(reason, "preview: page could not open");
                Err(match reason {
                    "profile" => blocked(PreviewBlock::Profile),
                    "debug_port" => blocked(PreviewBlock::DebugPort),
                    _ => unavailable(),
                })
            }
            _ => {
                tracing::warn!(reason = "unexpected_reply", "preview: page could not open");
                Err(unavailable())
            }
        }
    }

    pub(super) async fn layout(&mut self, rect: [i32; 4], visible: bool) -> Outcome {
        self.send(Frame::Layout { rect, visible }).await?;
        self.ping().await
    }

    pub(super) fn supports_agent(&self) -> bool {
        self.agent_supported
    }
    pub(super) fn supports_snapshot(&self) -> bool {
        self.snapshot_supported
    }

    async fn agent_exchange(
        &mut self,
        operation: &super::agent::Operation,
        frame: Frame<'_>,
    ) -> Result<super::agent_wire::Data, RpcError> {
        if !operation.is_current() {
            return Err(super::stale());
        }
        if !self.agent_supported || !self.agent_aligned {
            return Err(unavailable());
        }
        // A dropped write or read leaves the byte stream ambiguous. Only consuming
        // the exact response (and any abort acknowledgement) permits further work.
        let snapshot = matches!(
            frame,
            Frame::AgentStep {
                step: super::agent_wire::Step::Snapshot,
                ..
            }
        );
        if snapshot && !self.snapshot_supported {
            return Err(unavailable());
        }
        let max = if snapshot {
            super::snapshot_wire::MAX_FRAME
        } else {
            MAX_NAV_REPLY
        };
        tokio::select! {
            biased;
            () = operation.ended() => return Err(super::stale()),
            sent = async {
                self.agent_aligned = false;
                self.send(frame).await
            } => sent?,
        }
        let reply = read_agent_reply(
            &mut self.output,
            &mut self.partial_reply,
            max,
            operation.ended(),
        )
        .await
        .map_err(|reason| {
            tracing::warn!(reason, "preview: private controller reply failed");
            unavailable()
        })?;
        let Some(reply) = reply else {
            // Drain the interrupted response and its abort acknowledgement before using the pipe again.
            self.send(Frame::AgentAbort).await?;
            drain_agent_abort(&mut self.output, &mut self.partial_reply, max)
                .await
                .map_err(|_| unavailable())?;
            self.agent_aligned = true;
            return Err(super::stale());
        };
        match reply {
            Reply::Agent { data } => {
                self.agent_aligned = true;
                Ok(data)
            }
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn open_agent(
        &mut self,
        operation: &super::agent::Operation,
    ) -> Result<std::num::NonZeroU64, RpcError> {
        match self.agent_exchange(operation, Frame::AgentOpen).await? {
            super::agent_wire::Data::Document { revision } => Ok(revision),
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn close_agent(&mut self) -> Outcome {
        if !self.agent_aligned {
            return Err(unavailable());
        }
        self.send(Frame::AgentClose).await?;
        match self.reply(IO_TIMEOUT).await? {
            Reply::Agent {
                data: super::agent_wire::Data::Applied {},
            } => Ok(()),
            _ => Err(unavailable()),
        }
    }
    pub(super) async fn agent_document(
        &mut self,
        operation: &super::agent::Operation,
    ) -> Result<std::num::NonZeroU64, RpcError> {
        if !self.snapshot_supported {
            return Err(unavailable());
        }
        match self.agent_exchange(operation, Frame::AgentDocument).await? {
            super::agent_wire::Data::Document { revision } => Ok(revision),
            _ => Err(unavailable()),
        }
    }
    pub(super) async fn pin_agent_snapshot(
        &mut self,
        document: std::num::NonZeroU64,
    ) -> Result<bool, RpcError> {
        if !self.snapshot_supported || !self.agent_aligned {
            return Err(unavailable());
        }
        self.agent_aligned = false;
        self.send(Frame::AgentStep {
            document,
            step: super::agent_wire::Step::PinSnapshot,
        })
        .await?;
        match self.reply(IO_TIMEOUT).await? {
            Reply::Agent {
                data: super::agent_wire::Data::Applied {},
            } => {
                self.agent_aligned = true;
                Ok(true)
            }
            Reply::Agent {
                data: super::agent_wire::Data::Expired {},
            } => {
                self.agent_aligned = true;
                Ok(false)
            }
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn agent_step(
        &mut self,
        operation: &super::agent::Operation,
        document: std::num::NonZeroU64,
        step: super::agent_wire::Step,
    ) -> Result<super::agent_wire::Data, RpcError> {
        self.agent_exchange(operation, Frame::AgentStep { document, step })
            .await
    }

    pub(super) async fn ping(&mut self) -> Outcome {
        self.send(Frame::Ping).await?;
        if self.reply(IO_TIMEOUT).await? != (Reply::Pong {}) {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(super) async fn reload(&mut self) -> Outcome {
        self.apply(Frame::Reload, Duration::from_secs(18)).await
    }

    pub(super) async fn navigate(
        &mut self,
        action: &PreviewNavigateAction,
        origin: &str,
    ) -> Result<PreviewNavigation, RpcError> {
        let (frame, refused) = navigation_frame(action, origin);
        self.send(frame).await?;
        match self
            .reply_with_limit(Duration::from_secs(18), MAX_NAV_REPLY)
            .await?
        {
            Reply::Navigation(mut state) => {
                state.rejected |= refused;
                Ok(state)
            }
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn pick(
        &mut self,
        request: PreviewPickRequest,
    ) -> Result<PreviewPickReply, RpcError> {
        let tab = request.tab.get();
        let ticket = request.ticket.get();
        let frame = match request.action {
            PreviewPickAction::Start => Frame::PickStart { tab, ticket },
            PreviewPickAction::Read => Frame::PickRead { tab, ticket },
            PreviewPickAction::Cancel => Frame::PickCancel { tab, ticket },
        };
        self.send(frame).await?;
        // Only the selected-element reply may carry its bounded markup and styles.
        match self
            .reply_with_limit(Duration::from_secs(7), MAX_PICK_REPLY)
            .await?
        {
            Reply::Picker(state) if state.answers(&request) => Ok(state),
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn tabs(&mut self, action: PreviewTabAction) -> Result<PreviewTabs, RpcError> {
        self.send(tab_frame(action)).await?;
        match self.reply(Duration::from_secs(18)).await? {
            Reply::Tabs(state) => Ok(state),
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn viewport(&mut self, preset: navak_ipc::PreviewViewport) -> Outcome {
        self.apply(Frame::Viewport { preset }, Duration::from_secs(7))
            .await
    }

    async fn apply(&mut self, frame: Frame<'_>, limit: Duration) -> Outcome {
        self.send(frame).await?;
        match self.reply(limit).await? {
            Reply::Applied {} => Ok(()),
            _ => Err(unavailable()),
        }
    }

    pub(super) async fn close(mut self) -> Outcome {
        // A cancelled open or ping can have one reply already in flight. The only final
        // acknowledgement is "closed", which the helper emits after BrowserProcessExited.
        let graceful = timeout(webview_policy::CLOSE_GRACE, async {
            // A dying helper can finish writing its PID even after its input closed.
            let _ = self.send(Frame::Close).await;
            let _ = self.input.shutdown().await;
            for _ in 0..2 {
                match self
                    .reply_with_limit(
                        webview_policy::CLOSE_GRACE,
                        MAX_NAV_REPLY.max(MAX_PICK_REPLY),
                    )
                    .await?
                {
                    Reply::Closed {} => {
                        self.child
                            .wait()
                            .await
                            .map_err(|_| unavailable())?
                            .success()
                            .then_some(())
                            .ok_or_else(unavailable)?;
                        if matches!(self.browser, BrowserProcess::Opening) {
                            self.browser = BrowserProcess::NotStarted;
                        }
                        return Ok(());
                    }
                    Reply::Ready { browser_pid, .. } => {
                        let _ = self.identify_browser(browser_pid);
                    }
                    Reply::Agent { .. }
                    | Reply::AgentAborted {}
                    | Reply::Pong {}
                    | Reply::Applied {}
                    | Reply::Navigation(_)
                    | Reply::Tabs(_)
                    | Reply::Picker(_)
                    | Reply::FrameDocument { .. }
                    | Reply::Frame { .. }
                    | Reply::DocumentPinned { .. }
                    | Reply::DocumentReleased { .. } => {}
                    // A cancelled Open can leave its refusal ahead of the close
                    // acknowledgement. A refusal alone never proves exit.
                    Reply::Error { .. } if matches!(self.browser, BrowserProcess::Opening) => {}
                    Reply::Error { .. } => return Err(unavailable()),
                }
            }
            Err(unavailable())
        })
        .await;
        if !matches!(graceful, Ok(Ok(()))) {
            tracing::debug!("preview helper close unconfirmed; checking its job");
        }
        if self.has_exited()? {
            return Ok(());
        }
        self.job.terminate(1).map_err(|_| unavailable())?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.has_exited()? {
            if Instant::now() >= deadline {
                return Err(unavailable());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }

    fn has_exited(&self) -> Result<bool, RpcError> {
        if self
            .job
            .accounting()
            .map_err(|_| unavailable())?
            .active_processes
            != 0
        {
            return Ok(false);
        }
        // The reported BrowserProcessId must also have exited. Its retained handle can
        // never refer to a reused PID. Termination applies only to the owned job.
        match &self.browser {
            BrowserProcess::Identified(browser) => browser
                .is_running()
                .map(|running| !running)
                .map_err(|_| unavailable()),
            BrowserProcess::NotStarted => Ok(true),
            BrowserProcess::Opening | BrowserProcess::Unverifiable => Err(unavailable()),
        }
    }
}

async fn read_agent_reply(
    input: &mut (impl tokio::io::AsyncBufRead + Unpin),
    bytes: &mut Vec<u8>,
    max: usize,
    ended: impl std::future::Future<Output = ()>,
) -> Result<Option<Reply>, &'static str> {
    // CDP work has its own deadline. The short pipe timeout still governs writes, pings and aborts.
    let limit = super::agent_wire::ACTION_TIMEOUT + Duration::from_secs(3);
    tokio::select! {
        biased;
        () = ended => Ok(None),
        reply = read_reply_before(input, bytes, max, limit) => match reply {
            Err("reply_timeout") => {
                tracing::warn!(reason="reply_timeout","preview: private controller reply was late");
                Ok(None)
            }
            other => other.map(Some),
        },
    }
}

async fn drain_agent_abort(
    input: &mut (impl tokio::io::AsyncBufRead + Unpin),
    bytes: &mut Vec<u8>,
    max: usize,
) -> Result<(), &'static str> {
    if !matches!(
        read_reply_before(input, bytes, max, IO_TIMEOUT).await?,
        Reply::Agent { .. }
    ) {
        return Err("unexpected_agent_reply");
    }
    if read_reply_before(input, bytes, MAX_REPLY, IO_TIMEOUT).await? != (Reply::AgentAborted {}) {
        return Err("unexpected_abort_ack");
    }
    Ok(())
}

async fn read_reply_before(
    input: &mut (impl tokio::io::AsyncBufRead + Unpin),
    bytes: &mut Vec<u8>,
    max: usize,
    limit: Duration,
) -> Result<Reply, &'static str> {
    timeout(limit, read_reply(input, bytes, max))
        .await
        .map_err(|_| "reply_timeout")?
}

async fn read_reply(
    input: &mut (impl tokio::io::AsyncBufRead + Unpin),
    bytes: &mut Vec<u8>,
    max: usize,
) -> Result<Reply, &'static str> {
    // read_until preserves bytes appended before cancellation. The close path resumes
    // the same bounded line, including a Ready interrupted between the PID and newline.
    input
        .take((max + 1).saturating_sub(bytes.len()) as u64)
        .read_until(b'\n', bytes)
        .await
        .map_err(|_| "reply_io")?;
    if bytes.len() > max {
        return Err("reply_size");
    }
    if bytes.last() != Some(&b'\n') {
        return Err("reply_eof");
    }
    let reply = serde_json::from_slice(bytes)
        .map_err(|_| "reply_format")
        .and_then(|reply| {
            let snapshot = matches!(
                &reply,
                Reply::Agent {
                    data: super::agent_wire::Data::Snapshot { .. }
                }
            );
            if (matches!(reply, Reply::Frame { .. }) && max != capture::MAX_LINE)
                || (snapshot && max != super::snapshot_wire::MAX_FRAME)
                || (bytes.len() > MAX_REPLY
                    && !matches!(reply, Reply::Navigation(_) | Reply::Frame { .. })
                    && !snapshot
                    && !(matches!(reply, Reply::Picker(_))
                        && (max == MAX_PICK_REPLY || max == MAX_NAV_REPLY.max(MAX_PICK_REPLY))))
            {
                Err("reply_format")
            } else {
                Ok(reply)
            }
        });
    bytes.clear();
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_an_interrupted_snapshot_accepts_its_oversized_reply_before_abort_ack() {
        let row = serde_json::json!({"id":"1","parent":null,"children":[],"backend":1,"bounds":null,
            "ignored":true,"role":"RootWebArea","name":"","flags":0});
        let nodes = vec![row; 64];
        let frame =
            serde_json::json!({"op":"agent","data":{"kind":"snapshot","tree":{"nodes":nodes}}});
        let mut bytes = serde_json::to_vec(&frame).unwrap();
        bytes.extend_from_slice(b"\n{\"op\":\"agentaborted\"}\n{\"op\":\"pong\"}\n");
        let (prefix, suffix) = bytes.split_at(MAX_REPLY / 2);
        let mut partial = prefix.to_vec();
        let mut reader = suffix;
        drain_agent_abort(
            &mut reader,
            &mut partial,
            super::super::snapshot_wire::MAX_FRAME,
        )
        .await
        .unwrap();
        assert_eq!(
            read_reply(&mut reader, &mut partial, MAX_REPLY)
                .await
                .unwrap(),
            Reply::Pong {}
        );
        let mut partial = prefix.to_vec();
        let mut ordinary = suffix;
        assert!(
            drain_agent_abort(&mut ordinary, &mut partial, MAX_NAV_REPLY)
                .await
                .is_err()
        );
        let small =
            b"{\"op\":\"agent\",\"data\":{\"kind\":\"snapshot\",\"tree\":{\"nodes\":[]}}}\n";
        assert!(
            read_reply(&mut small.as_slice(), &mut Vec::new(), MAX_NAV_REPLY)
                .await
                .is_err()
        );
    }

    #[test]
    fn helper_frames_resolve_against_the_opened_origin_or_read_the_prior_state() {
        use PreviewNavigateAction::{Back, Forward, Read, Visit};
        use serde_json::{json, to_value};
        let origin = "http://localhost:80/";
        for (action, expected) in [
            (Read, json!({"op":"navread"})),
            (Back, json!({"op":"navback"})),
            (Forward, json!({"op":"navforward"})),
            (
                Visit {
                    address: "/docs?q=1#anchor".into(),
                },
                json!({"op":"visit", "address":"/docs?q=1#anchor"}),
            ),
            (
                Visit {
                    address: "HTTP://LOCALHOST/docs".into(),
                },
                json!({"op":"visit", "address":"/docs"}),
            ),
            (
                Visit {
                    address: "http://localhost:80?q=1".into(),
                },
                json!({"op":"visit", "address":"/?q=1"}),
            ),
        ] {
            let (frame, refused) = navigation_frame(&action, origin);
            assert!(!refused);
            assert_eq!(to_value(frame).unwrap(), expected);
        }
        let too_long = format!("/{}", "é".repeat(PREVIEW_ADDRESS_BYTES / 2));
        for address in [
            "",
            "relative",
            "//localhost/x",
            "/\\host",
            "/a\rb",
            "/a\u{0085}b",
            "file:///path",
            "https://localhost/x",
            "http://localhost:81/x",
            "http://localhost:+80/x",
            "http://127.0.0.1/x",
            "http://localhost.evil/x",
            "http://owner@localhost/x",
            "http://localhost//new-authority",
            &too_long,
        ] {
            let action = Visit {
                address: address.into(),
            };
            let (frame, refused) = navigation_frame(&action, origin);
            assert!(refused);
            assert_eq!(to_value(frame).unwrap(), json!({"op":"navread"}));
        }
    }

    #[test]
    fn tab_commands_carry_only_an_operation_and_the_selected_id() {
        use PreviewTabAction::{Close, New, Read, Select};
        use serde_json::{json, to_value};
        for (action, expected) in [
            (Read, json!({"op":"tabread"})),
            (New, json!({"op":"tabnew"})),
            (Select { tab: 2 }, json!({"op":"tabselect","tab":2})),
            (Close { tab: 2 }, json!({"op":"tabclose","tab":2})),
        ] {
            assert_eq!(to_value(tab_frame(action)).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn tab_replies_require_distinct_ids_and_an_open_active_tab() {
        use serde_json::json;
        async fn read(frame: serde_json::Value) -> Result<Reply, RpcError> {
            let mut line = serde_json::to_vec(&frame).unwrap();
            line.push(b'\n');
            read_reply(&mut line.as_slice(), &mut Vec::new(), MAX_REPLY)
                .await
                .map_err(|_| unavailable())
        }

        let ids = vec![2, u32::MAX, 7, 1, 8, 9];
        let frame = json!({"op":"tabs","items":ids,"active":u32::MAX,"rejected":true});
        assert_eq!(
            read(frame).await.unwrap(),
            Reply::Tabs(PreviewTabs {
                items: ids,
                active: u32::MAX,
                rejected: true
            })
        );
        for (active, items) in [
            (1, vec![]),
            (1, vec![1, 2, 3, 4, 5, 6, 7]),
            (2, vec![2, 1, 2]),
            (1, vec![1, 0]),
            (3, vec![1, 2]),
            (0, vec![0]),
        ] {
            let frame = json!({"op":"tabs","active":active,"items":items,"rejected":false});
            assert_eq!(read(frame).await.unwrap_err().code, ErrorCode::Unavailable);
        }
        for bad in [
            json!({"op":"tabs","items":[1],"active":1}),
            json!({"op":"tabs","items":[1],"active":1,"rejected":false,"title":"private-fixture"}),
        ] {
            assert_eq!(read(bad).await.unwrap_err().code, ErrorCode::Unavailable);
        }
    }

    #[tokio::test]
    async fn navigation_replies_only_expose_a_bounded_relative_path_and_history_flags() {
        use serde_json::json;
        let mut state = json!({"op":"navigation","address":"/fixture?q=private-fixture#anchor","can_back":true,"can_forward":false,"rejected":false});
        async fn read(frame: &serde_json::Value) -> Result<Reply, RpcError> {
            let mut line = serde_json::to_vec(frame).unwrap();
            line.push(b'\n');
            read_reply(&mut line.as_slice(), &mut Vec::new(), MAX_NAV_REPLY)
                .await
                .map_err(|_| unavailable())
        }
        let valid = read(&state).await.unwrap();
        assert!(!format!("{valid:?}").contains("private-fixture"));
        assert!(
            matches!(valid, Reply::Navigation(s) if s.can_back && s.address.as_deref() == Some("/fixture?q=private-fixture#anchor"))
        );
        for address in ["/a\\b", "//elsewhere", "http://localhost/", "/a\nb"] {
            state["address"] = json!(address);
            assert!(read(&state).await.is_err());
        }
        state["address"] = json!(format!("/{}", "é".repeat(PREVIEW_ADDRESS_BYTES / 2)));
        assert!(matches!(read(&state).await.unwrap(), Reply::Navigation(s) if s.address.is_none()));
        state["address"] = serde_json::Value::Null;
        assert!(matches!(read(&state).await.unwrap(), Reply::Navigation(s) if s.address.is_none()));
        for field in ["address", "can_back", "can_forward", "rejected"] {
            let mut missing = state.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(read(&missing).await.is_err());
        }
        state["extra"] = json!(true);
        assert!(read(&state).await.is_err());
        let failure = json!({"op":"error","code":"private-fixture"});
        assert!(!format!("{:?}", read(&failure).await.unwrap()).contains("private-fixture"));
        let large_old_reply = json!({"op":"error","code":"x".repeat(MAX_REPLY)});
        assert!(read(&large_old_reply).await.is_err());
    }

    #[tokio::test]
    async fn opening_distinguishes_timeout_incomplete_and_invalid_replies_without_their_contents() {
        let (_writer, reader) = tokio::io::duplex(64);
        let mut bytes = Vec::new();
        assert_eq!(
            read_reply_before(
                &mut BufReader::new(reader),
                &mut bytes,
                MAX_REPLY,
                Duration::ZERO
            )
            .await
            .unwrap_err(),
            "reply_timeout"
        );
        for (mut line, reason) in [
            (b"private-fixture".as_slice(), "reply_eof"),
            (b"private-fixture\n", "reply_format"),
        ] {
            assert_eq!(
                read_reply(&mut line, &mut Vec::new(), MAX_REPLY)
                    .await
                    .unwrap_err(),
                reason
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_private_step_can_finish_after_the_short_pipe_timeout() {
        let (mut writer, reader) = tokio::io::duplex(128);
        let producer = tokio::spawn(async move {
            tokio::time::sleep(IO_TIMEOUT + Duration::from_millis(200)).await;
            writer
                .write_all(b"{\"op\":\"agent\",\"data\":{\"kind\":\"applied\"}}\n")
                .await
                .unwrap();
        });
        let reply = read_agent_reply(
            &mut BufReader::new(reader),
            &mut Vec::new(),
            MAX_NAV_REPLY,
            std::future::pending(),
        )
        .await
        .unwrap();
        assert_eq!(
            reply,
            Some(Reply::Agent {
                data: super::super::agent_wire::Data::Applied {}
            })
        );
        producer.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_a_private_call_leaves_its_partial_reply_available_for_abort() {
        let (mut writer, reader) = tokio::io::duplex(128);
        let mut input = BufReader::new(reader);
        let mut bytes = Vec::new();
        writer.write_all(b"{\"op\":").await.unwrap();
        let cancellation = tokio_util::sync::CancellationToken::new();
        let cancel_on_drop = cancellation.clone().drop_guard();
        let mut waiting = Box::pin(read_agent_reply(
            &mut input,
            &mut bytes,
            MAX_NAV_REPLY,
            cancellation.cancelled(),
        ));
        // Poll the unfinished frame before dropping the request's cancellation guard.
        assert!(
            tokio::time::timeout(Duration::ZERO, waiting.as_mut())
                .await
                .is_err()
        );
        drop(cancel_on_drop);
        assert!(waiting.await.unwrap().is_none());
        assert_eq!(bytes, br#"{"op":"#);
        writer
            .write_all(b"\"agent\",\"data\":{\"kind\":\"expired\"}}\n{\"op\":\"agentaborted\"}\n")
            .await
            .unwrap();
        assert_eq!(
            read_reply(&mut input, &mut bytes, MAX_NAV_REPLY)
                .await
                .unwrap(),
            Reply::Agent {
                data: super::super::agent_wire::Data::Expired {}
            }
        );
        assert_eq!(
            read_reply(&mut input, &mut bytes, MAX_REPLY).await.unwrap(),
            Reply::AgentAborted {}
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_overdue_private_reply_is_drained_before_the_next_owner_ping() {
        let (client, peer) = tokio::io::duplex(256);
        let (from_helper, mut send) = tokio::io::split(client);
        let (from_engine, mut reply) = tokio::io::split(peer);
        let peer_task = tokio::spawn(async move {
            let mut commands = BufReader::new(from_engine).lines();
            reply.write_all(b"{\"op\":").await.unwrap();
            assert_eq!(
                commands.next_line().await.unwrap().unwrap(),
                serde_json::to_string(&Frame::AgentAbort).unwrap()
            );
            reply
                .write_all(
                    b"\"agent\",\"data\":{\"kind\":\"expired\"}}\n{\"op\":\"agentaborted\"}\n",
                )
                .await
                .unwrap();
            assert_eq!(
                commands.next_line().await.unwrap().unwrap(),
                serde_json::to_string(&Frame::Ping).unwrap()
            );
            reply.write_all(b"{\"op\":\"pong\"}\n").await.unwrap();
        });
        let mut input = BufReader::new(from_helper);
        let mut partial = Vec::new();
        assert!(
            read_agent_reply(
                &mut input,
                &mut partial,
                MAX_NAV_REPLY,
                std::future::pending()
            )
            .await
            .unwrap()
            .is_none()
        );
        assert_eq!(partial, br#"{"op":"#);
        send.write_all(b"{\"op\":\"agentabort\"}\n").await.unwrap();
        drain_agent_abort(&mut input, &mut partial, MAX_NAV_REPLY)
            .await
            .unwrap();
        send.write_all(b"{\"op\":\"ping\"}\n").await.unwrap();
        assert_eq!(
            read_reply_before(&mut input, &mut partial, MAX_REPLY, IO_TIMEOUT)
                .await
                .unwrap(),
            Reply::Pong {}
        );
        peer_task.await.unwrap();
    }

    #[test]
    fn preview_geometry_is_negotiated_independently_of_the_desktop_ipc() {
        let old = serde_json::from_str::<Reply>(r#"{"op":"ready","browser_pid":5}"#).unwrap();
        let new = serde_json::from_str::<Reply>(
            r#"{"op":"ready","browser_pid":5,"agent_geometry_v1":true}"#,
        )
        .unwrap();
        assert!(matches!(
            old,
            Reply::Ready {
                agent_geometry_v1: false,
                agent_snapshot_v1: false,
                ..
            }
        ));
        assert!(matches!(
            new,
            Reply::Ready {
                agent_geometry_v1: true,
                agent_snapshot_v1: false,
                ..
            }
        ));
        assert!(
            serde_json::from_str::<Reply>(
                r#"{"op":"ready","browser_pid":5,"agent_geometry_v1":"true"}"#
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn closing_can_finish_reading_an_interrupted_ready_frame() {
        let (mut writer, reader) = tokio::io::duplex(128);
        let mut reader = BufReader::new(reader);
        let mut bytes = Vec::new();
        writer
            .write_all(br#"{"op":"ready","browser_pid":"#)
            .await
            .unwrap();
        assert!(
            timeout(
                Duration::from_millis(30),
                read_reply(&mut reader, &mut bytes, MAX_REPLY)
            )
            .await
            .is_err()
        );
        assert!(!bytes.is_empty());
        writer.write_all(b"42}\n").await.unwrap();
        assert_eq!(
            read_reply(&mut reader, &mut bytes, MAX_REPLY)
                .await
                .unwrap(),
            Reply::Ready {
                browser_pid: 42,
                agent_geometry_v1: false,
                agent_snapshot_v1: false,
            }
        );
        assert!(bytes.is_empty());
    }

    #[tokio::test]
    async fn control_replies_are_bounded_and_strict() {
        for invalid in [
            vec![b'x'; MAX_REPLY + 1],
            br#"{"op":"ready"}"#.to_vec(),
            b"{\"op\":\"pong\",\"extra\":true}\n".to_vec(),
            b"{\"op\":\"unknown\"}\n".to_vec(),
        ] {
            assert!(
                read_reply(&mut invalid.as_slice(), &mut Vec::new(), MAX_REPLY)
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            read_reply(
                &mut &b"{\"op\":\"closed\"}\n"[..],
                &mut Vec::new(),
                MAX_REPLY
            )
            .await
            .unwrap(),
            Reply::Closed {}
        );
    }

    #[tokio::test]
    #[ignore = "requires NAVAK_PREVIEW_TEST_INSTALL pointing at the packaged helper directory"]
    async fn packaged_helper_refuses_a_foreign_pipe_creator_before_opening_a_profile() {
        let install = PathBuf::from(std::env::var_os("NAVAK_PREVIEW_TEST_INSTALL").unwrap())
            .canonicalize()
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::under(home.path());
        fs::create_dir_all(paths.data_dir()).unwrap();
        let mut helper = Helper::spawn(prepare_at(&install, &paths, true, true).unwrap()).unwrap();
        let job = helper.job.clone();
        let udf = helper.udf.clone();
        // The helper must identify the pipe creator before starting the blocking reader.
        // A foreign caller receives this refusal without writing an Open frame.
        assert!(
            matches!(helper.reply(Duration::from_secs(5)).await.unwrap(), Reply::Error { code } if code == "controller")
        );
        helper.close().await.unwrap();
        assert_eq!(job.accounting().unwrap().active_processes, 0);
        assert!(!udf.join("EBWebView").exists());
    }
}
