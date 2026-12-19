//! A single manual preview window. The engine owns its job and both inherited pipes.
#![windows_subsystem = "windows"]

#[path = "../../../../../crates/navak-engine/src/preview_config/browser/agent_wire.rs"]
mod agent_wire;
mod authority;
#[path = "../../../../../crates/navak-browser-tools/src/methods/allowlist.rs"]
mod cdp_allowlist;
mod cdp_method;
#[path = "../../../../../crates/navak-core/src/preview/details.rs"]
mod details;
#[path = "../../../../../crates/navak-core/src/preview/fragment.rs"]
mod fragment;
mod opening;
mod policy;
#[path = "../../../../../crates/navak-win/src/webview_policy/profile_store.rs"]
mod profile_store;
mod shortcut;
#[allow(
    dead_code,
    reason = "this helper constructs the shared projection; the engine renders it"
)]
#[path = "../../../../../crates/navak-engine/src/preview_config/browser/snapshot_wire.rs"]
mod snapshot_wire;
mod view;
mod viewport;
mod wire;

use std::fmt;
use std::io;
use std::num::{NonZeroU32, NonZeroU64};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;
use wire::{LocalOrigin, Profile, Reply, Request};

// Only fixed error codes cross the channel. Paths, URLs and OS messages remain local.
#[derive(Debug)]
struct Refused(&'static str);
impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Refused {}
#[derive(Debug)]
struct Closed;
impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("closed")
    }
}
impl std::error::Error for Closed {}

fn check_parent(parent: HWND, pid: u32) -> Result<()> {
    let mut actual = 0;
    let mut root_pid = 0;
    let mut class = [0u16; 64];
    // SAFETY: query only. No ownership of the foreign HWND is assumed.
    ensure!(
        pid != 0
            && !parent.is_invalid()
            && unsafe {
                GetWindowThreadProcessId(parent, Some(&mut actual)) != 0 && actual == pid && {
                    let root = GetAncestor(parent, GA_ROOT);
                    let len = GetClassNameW(parent, &mut class);
                    root != parent
                        && !root.is_invalid()
                        && GetParent(parent).is_ok_and(|direct| direct == root)
                        && GetWindowThreadProcessId(root, Some(&mut root_pid)) != 0
                        && root_pid == pid
                        && len > 0
                        && class[..len as usize]
                            .iter()
                            .copied()
                            .eq("NavakPreviewViewport".encode_utf16())
                }
            },
        Refused("parent")
    );
    Ok(())
}

fn verify_udf(udf: &Path) -> Result<profile_store::Directory> {
    let data = match std::env::var_os("NAVAK_HOME").filter(|v| !v.is_empty()) {
        Some(root) => PathBuf::from(root).join("data"),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA").context("missing data directory")?)
            .join("Navak"),
    };
    let executable = std::env::current_exe()?.canonicalize()?;
    let install = executable.parent().ok_or(Refused("profile"))?;
    profile_store::Directory::open(&data, install, Some(udf)).map_err(|err| match err {
        profile_store::Error::Profile => Refused("profile").into(),
        profile_store::Error::DebugPort => Refused("debug_port").into(),
        profile_store::Error::Io(e) => e.into(),
    })
}

struct Control {
    input: Receiver<Result<Request, ()>>,
    controller: authority::Controller,
    parent: HWND,
    pid: u32,
    rect: [i32; 4],
    visible: bool,
    hide_epoch: u64,
    dirty: bool,
    ping_pending: bool,
    accepts_actions: bool,
    abort_agent: bool,
    action: Option<Action>,
}

enum Action {
    Owner(OwnerAction),
    Agent(AgentAction),
}

enum OwnerAction {
    Frame(FrameAction, NonZeroU64, Option<u64>),
    Pick(PickAction, NonZeroU32, NonZeroU64),
    Reload,
    Viewport(wire::Preset),
    Navigation(NavigationAction),
    Tabs(TabAction),
}

#[derive(Clone, Copy)]
enum FrameAction {
    Document,
    Pin(NonZeroU64),
    Capture(NonZeroU64),
}

impl FrameAction {
    fn reply(
        self,
        tab: NonZeroU64,
        document: NonZeroU64,
        png: impl FnOnce() -> Result<String>,
    ) -> Result<Reply> {
        match self {
            Self::Document => Ok(Reply::FrameDocument { tab, document }),
            Self::Pin(expected) => {
                ensure!(document == expected, Refused("capture"));
                Ok(Reply::DocumentPinned { tab, document })
            }
            Self::Capture(expected) => {
                ensure!(document == expected, Refused("capture"));
                Ok(Reply::Frame {
                    tab,
                    document,
                    png: png()?,
                })
            }
        }
    }
}

#[derive(Clone, Copy)]
enum PickAction {
    Start,
    Read,
    Cancel,
}

enum AgentAction {
    Open,
    Document,
    Close,
    Step(NonZeroU64, agent_wire::Step),
}

enum TabAction {
    Read,
    New,
    Select(u32),
    Close(u32),
}

enum NavigationAction {
    Read,
    Back,
    Forward,
    Visit(String),
}
impl Control {
    fn poll(&mut self) -> Result<()> {
        self.controller.verify()?;
        check_parent(self.parent, self.pid)?;
        for _ in 0..8 {
            match self.input.try_recv() {
                Ok(Ok(Request::Ping {})) if !self.ping_pending => self.ping_pending = true,
                Ok(Ok(Request::Layout { rect, visible })) if wire::valid_rect(rect) => {
                    if !visible || rect[2] == 0 || rect[3] == 0 {
                        self.hide_epoch = self.hide_epoch.wrapping_add(1);
                    }
                    self.rect = rect;
                    self.visible = visible;
                    self.dirty = true;
                }
                Ok(Ok(Request::AgentAbort {})) if !self.abort_agent => self.abort_agent = true,
                Ok(Ok(Request::AgentOpen {})) => {
                    self.queue_action(Action::Agent(AgentAction::Open))?
                }
                Ok(Ok(Request::AgentDocument {})) if self.controller.snapshot_requested() => {
                    self.queue_action(Action::Agent(AgentAction::Document))?
                }
                Ok(Ok(Request::AgentClose {})) => {
                    self.queue_action(Action::Agent(AgentAction::Close))?
                }
                Ok(Ok(Request::AgentStep { document, step })) => {
                    if matches!(
                        step,
                        agent_wire::Step::EnableAccessibility
                            | agent_wire::Step::Snapshot
                            | agent_wire::Step::PinSnapshot
                    ) {
                        ensure!(self.controller.snapshot_requested(), Refused("protocol"));
                    }
                    self.queue_action(Action::Agent(AgentAction::Step(document, step)))?
                }
                Ok(Ok(Request::Reload {})) => self.queue(OwnerAction::Reload)?,
                Ok(Ok(Request::CaptureFrame { tab, document })) => {
                    self.queue_frame(FrameAction::Capture(document), tab)?
                }
                Ok(Ok(Request::PinDocument { tab, document })) => {
                    self.queue_frame(FrameAction::Pin(document), tab)?
                }
                Ok(Ok(Request::FrameDocument { tab })) => {
                    self.queue_frame(FrameAction::Document, tab)?
                }
                Ok(Ok(Request::Pickstart { tab, ticket })) => {
                    self.queue(OwnerAction::Pick(PickAction::Start, tab, ticket))?
                }
                Ok(Ok(Request::Pickread { tab, ticket })) => {
                    self.queue(OwnerAction::Pick(PickAction::Read, tab, ticket))?
                }
                Ok(Ok(Request::Pickcancel { tab, ticket })) => {
                    self.queue(OwnerAction::Pick(PickAction::Cancel, tab, ticket))?
                }
                Ok(Ok(Request::Tabread {})) => self.queue(OwnerAction::Tabs(TabAction::Read))?,
                Ok(Ok(Request::Tabnew {})) => self.queue(OwnerAction::Tabs(TabAction::New))?,
                Ok(Ok(Request::Tabselect { tab })) => {
                    self.queue(OwnerAction::Tabs(TabAction::Select(tab)))?
                }
                Ok(Ok(Request::Tabclose { tab })) => {
                    self.queue(OwnerAction::Tabs(TabAction::Close(tab)))?
                }
                Ok(Ok(Request::Navread {})) => {
                    self.queue(OwnerAction::Navigation(NavigationAction::Read))?
                }
                Ok(Ok(Request::Navback {})) => {
                    self.queue(OwnerAction::Navigation(NavigationAction::Back))?
                }
                Ok(Ok(Request::Navforward {})) => {
                    self.queue(OwnerAction::Navigation(NavigationAction::Forward))?
                }
                Ok(Ok(Request::Visit { address })) => {
                    self.queue(OwnerAction::Navigation(NavigationAction::Visit(address)))?
                }
                Ok(Ok(Request::Viewport { preset })) => {
                    self.queue(OwnerAction::Viewport(preset))?
                }
                Ok(Ok(Request::Close {})) | Err(TryRecvError::Disconnected) => bail!(Closed),
                Err(TryRecvError::Empty) => break,
                _ => bail!(Refused("protocol")),
            }
        }
        Ok(())
    }

    /// The engine serializes this private exchange. An interrupted exchange destroys
    /// the controller; no queued navigation can resume after a lost pin.
    fn wait_release(
        &self,
        tab: NonZeroU64,
        document: NonZeroU64,
        fault: &std::cell::Cell<bool>,
    ) -> Result<()> {
        let expires = Instant::now() + Duration::from_secs(5);
        loop {
            // A silent live engine must not freeze the page indefinitely. This
            // error is fatal to the controller, so it cannot load another page.
            ensure!(Instant::now() < expires, Refused("runtime"));
            self.controller.verify()?;
            check_parent(self.parent, self.pid)?;
            ensure!(!fault.get(), Refused("runtime"));
            match self.input.try_recv() {
                Ok(Ok(Request::ReleaseDocument {
                    tab: target,
                    document: revision,
                })) if target == tab && revision == document => return Ok(()),
                Ok(Ok(Request::Close {})) | Err(TryRecvError::Disconnected) => bail!(Closed),
                Err(TryRecvError::Empty) => pump(Duration::from_millis(10)),
                _ => bail!(Refused("protocol")),
            }
        }
    }

    fn queue(&mut self, action: OwnerAction) -> Result<()> {
        self.queue_action(Action::Owner(action))
    }

    fn queue_action(&mut self, action: Action) -> Result<()> {
        ensure!(
            self.accepts_actions && self.action.is_none() && !self.ping_pending,
            Refused("protocol")
        );
        self.action = Some(action);
        Ok(())
    }

    fn queue_frame(&mut self, action: FrameAction, tab: NonZeroU64) -> Result<()> {
        let visible = self.visible && self.rect[2] > 0 && self.rect[3] > 0;
        self.queue(OwnerAction::Frame(
            action,
            tab,
            visible.then_some(self.hide_epoch),
        ))
    }

    fn poll_runtime(&mut self, fault: &std::cell::Cell<bool>) -> Result<()> {
        ensure!(!fault.get(), Refused("runtime"));
        self.poll()
    }
}

fn pump(timeout: Duration) {
    let mut msg = MSG::default();
    // SAFETY: current STA only. A bounded batch also services the engine pipe during a busy page.
    unsafe {
        MsgWaitForMultipleObjectsEx(
            None,
            timeout.as_millis() as u32,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        );
        for _ in 0..32 {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn wait<T>(rx: &Receiver<T>, end: Instant, mut poll: impl FnMut() -> Result<()>) -> Result<T> {
    loop {
        poll()?;
        match rx.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Disconnected) => bail!(Refused("runtime")),
            Err(TryRecvError::Empty) => {}
        }
        let remaining = end.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), Refused("timeout"));
        pump(remaining.min(Duration::from_millis(30)));
    }
}

fn run() -> Result<opening::Exit> {
    ensure!(std::env::args_os().len() == 1, Refused("protocol"));
    // SAFETY: std owns the live standard handles; GetFileType only queries them.
    ensure!(
        unsafe {
            GetFileType(HANDLE(io::stdin().as_raw_handle())) == FILE_TYPE_PIPE
                && GetFileType(HANDLE(io::stdout().as_raw_handle())) == FILE_TYPE_PIPE
        },
        Refused("protocol")
    );
    browser_proto::artifact_policy::check_environment().map_err(|_| Refused("environment"))?;
    // Query both creators before the reader can block in ReadFile on the synchronous input
    // pipe. Windows otherwise delays the PID query until the engine sends another frame.
    let engine = authority::Engine::connect(
        HANDLE(io::stdin().as_raw_handle()),
        HANDLE(io::stdout().as_raw_handle()),
    )
    .map_err(|_| Refused("controller"))?;
    let tid = unsafe { GetCurrentThreadId() };
    // SAFETY: initialize this thread's message queue before the reader can post to it.
    unsafe {
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
    }
    let input = wire::reader(move || unsafe {
        let _ = PostThreadMessageW(tid, WM_APP, WPARAM(0), LPARAM(0));
    });
    let frame = input
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| Refused("init"))?
        .map_err(|_| Refused("protocol"))?;
    let Request::Open {
        parent_hwnd,
        parent_pid,
        origin,
        rect,
        profile,
        udf,
    } = frame
    else {
        bail!(Refused("protocol"))
    };
    ensure!(wire::valid_rect(rect), Refused("protocol"));
    let controller = engine
        .with_window(parent_pid)
        .map_err(|_| Refused("controller"))?;
    let parent = HWND(usize::try_from(parent_hwnd).map_err(|_| Refused("parent"))? as *mut _);
    check_parent(parent, parent_pid)?;
    let origin = LocalOrigin::parse(&origin).map_err(|_| Refused("origin"))?;
    let udf = verify_udf(&udf)?;
    let mut control = Control {
        input,
        controller,
        parent,
        pid: parent_pid,
        rect,
        visible: false,
        hide_epoch: 0,
        dirty: true,
        ping_pending: false,
        accepts_actions: false,
        abort_agent: false,
        action: None,
    };
    // SAFETY: one STA owns one initially hidden child, using the parent's DPI context.
    unsafe {
        let dpi = GetWindowDpiAwarenessContext(parent);
        ensure!(
            !dpi.0.is_null() && !SetThreadDpiAwarenessContext(dpi).0.is_null(),
            Refused("parent")
        );
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = (|| {
            let [x, y, width, height] = rect;
            let host = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                x,
                y,
                width,
                height,
                Some(parent),
                None::<HMENU>,
                None,
                None,
            )?;
            let result = (|| {
                check_parent(parent, parent_pid)?;
                ensure!(GetParent(host)? == parent, Refused("parent"));
                view::open(host, udf.path.clone(), profile, origin, &mut control)
            })();
            let _ = DestroyWindow(host);
            result
        })();
        CoUninitialize();
        result
    }
}

fn main() {
    if !opening::Exit::report(run(), wire::emit) {
        std::process::exit(1);
    }
}
