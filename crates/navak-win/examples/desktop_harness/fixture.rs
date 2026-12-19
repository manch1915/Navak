use std::ptr;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_desktop::tree::{Rect, UiNode};
use navak_desktop::uia::{UiTreeSource, UiaTreeSource};
use uiautomation::{UIAutomation, patterns::UIValuePattern, types::Handle};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_CREATEMENU, DESKTOP_CREATEWINDOW, DESKTOP_ENUMERATE,
    DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, GetThreadDesktop, HDESK, SetThreadDesktop,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, ES_PASSWORD, GetForegroundWindow,
    GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW,
    SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN, SW_SHOWNOACTIVATE, ShowWindow, WS_CAPTION, WS_CHILD,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};

use super::{Result, check, frame, win_error};

#[cfg(feature = "approved-window-capture")]
pub(super) mod approved;
pub(super) mod editor;

const PUBLIC_TEXT: &str = "Visible fixture value";
const PRIVATE_TEXT: &str = "Masked fixture digits";
const LABEL: &str = "Private fixture label";

pub(super) struct Report {
    pub(super) nodes: usize,
    pub(super) tree_time: Duration,
    pub(super) frame: frame::Counts,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

struct PrivateDesktop(HDESK, bool);

// SAFETY: Desktop handles can be used by multiple threads. Both threads borrow the desktop
// in a scope and exit before the handle is closed.
unsafe impl Sync for PrivateDesktop {}

impl PrivateDesktop {
    fn name(handle: HDESK) -> Result<String> {
        use windows_sys::Win32::System::StationsAndDesktops::{
            GetUserObjectInformationW, UOI_NAME,
        };
        let mut buf = [0u16; 256];
        let mut bytes = 0;
        // SAFETY: the desktop is borrowed and the output spans the indicated number of bytes.
        if unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_NAME,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &raw mut bytes,
            )
        } == 0
        {
            return Err(win_error("GetUserObjectInformationW").into());
        }
        let end = buf
            .iter()
            .position(|&c| c == 0)
            .ok_or("invalid desktop name")?;
        Ok(String::from_utf16(&buf[..end])?)
    }

    fn current_fixture() -> Result<Self> {
        // SAFETY: this handle is borrowed from the current thread.
        let handle = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        check(
            !handle.is_null() && Self::name(handle)?.starts_with("NavakDesktopHarness-"),
            "snapshot target needs the private harness desktop",
        )?;
        Ok(Self(handle, false))
    }
    fn create() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = wide(&format!(
            "NavakDesktopHarness-{}-{stamp}",
            std::process::id()
        ));
        let access = DESKTOP_CREATEWINDOW
            | DESKTOP_CREATEMENU
            | DESKTOP_ENUMERATE
            | DESKTOP_READOBJECTS
            | DESKTOP_WRITEOBJECTS;
        // SAFETY: The name is terminated; null selects the default device and security attributes.
        let handle = unsafe {
            CreateDesktopW(
                name.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                access,
                ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(win_error("CreateDesktopW").into());
        }
        Ok(Self(handle, true))
    }

    fn close(mut self) -> Result<()> {
        if !self.1 {
            self.0 = ptr::null_mut();
            return Ok(());
        }
        // SAFETY: The scoped GUI and reader threads have exited and no longer use this handle.
        if unsafe { CloseDesktop(self.0) } == 0 {
            return Err(win_error("CloseDesktop").into());
        }
        self.0 = ptr::null_mut();
        Ok(())
    }

    fn attach_thread(&self) -> Result<()> {
        // SAFETY: Called on a fresh worker before it creates a window, hook or COM client.
        if unsafe { SetThreadDesktop(self.0) } == 0 {
            return Err(win_error("SetThreadDesktop").into());
        }
        // SAFETY: The current thread ID is valid and the returned desktop handle is borrowed.
        let attached = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        check(attached == self.0, "private desktop mismatch")?;
        // SAFETY: Only this worker's coordinate space changes, before measuring any bounds.
        if unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
            .is_null()
        {
            return Err(win_error("SetThreadDpiAwarenessContext").into());
        }
        Ok(())
    }
}

/// Runs only the two named snapshot regressions on a new, never-displayed desktop.
pub(super) fn snapshot_suite() -> Result<()> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{
            CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION,
            STARTUPINFOW, TerminateProcess, WaitForSingleObject,
        },
    };
    let exe = std::fs::canonicalize(
        std::env::var_os("NAVAK_SNAPSHOT_POLICY_TEST_BINARY")
            .ok_or("missing policy test binary")?,
    )?;
    let name = exe
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid test binary")?;
    check(
        name == "snapshot-tests.exe"
            || (name.starts_with("navak_engine-") && name.ends_with(".exe")),
        "expected the engine test binary",
    )?;
    let application: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let desktop = PrivateDesktop::create()?;
    let mut desktop_name = wide(&PrivateDesktop::name(desktop.0)?);
    let tests = [
        "desktop_policy::snapshot::content_tests::selection_requires_exactly_one_visible_window_of_the_held_process",
        "desktop_policy::tests::cards::a_registered_owner_opens_and_lowers_a_real_local_process_request",
    ];
    let fixture =
        std::env::var_os("NAVAK_SNAPSHOT_APP_FIXTURE").ok_or("missing isolated target fixture")?;
    check(
        std::fs::canonicalize(fixture)? == std::fs::canonicalize(std::env::current_exe()?)?,
        "use this example as the snapshot fixture",
    )?;
    for key in ["NAVAK_CARD_FAKE_CODEX", "NAVAK_CARD_MCP_CLI"] {
        check(
            std::env::var_os(key).is_some_and(|p| std::path::Path::new(&p).is_file()),
            "missing synthetic session or MCP binary",
        )?;
    }
    let list = navak_win::spawn::command(&exe)
        .args(["--list", "--format", "terse"])
        .output()?;
    let names = std::str::from_utf8(&list.stdout)?;
    check(
        list.status.success()
            && tests
                .iter()
                .all(|name| names.lines().any(|line| line == format!("{name}: test"))),
        "missing snapshot regression",
    )?;
    for test in tests {
        let mut cmd = wide(&format!(
            "\"{}\" --ignored --exact {test} --test-threads=1",
            exe.display()
        ));
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop_name.as_mut_ptr(),
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: buffers remain live through process creation. Only fixed test selectors
        // are used and no handles are inherited from the fixture launcher.
        if unsafe {
            CreateProcessW(
                application.as_ptr(),
                cmd.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_NO_WINDOW,
                ptr::null(),
                ptr::null(),
                &startup,
                &raw mut info,
            )
        } == 0
        {
            return Err(win_error("CreateProcessW").into());
        }
        // SAFETY: CreateProcessW returned an owned handle to the child process.
        let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
        // SAFETY: hThread is the separate owned handle to the primary thread.
        let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
        drop(thread);
        // SAFETY: wait only for our own test process.
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 90_000) } != WAIT_OBJECT_0 {
            // SAFETY: constrain cleanup to the child just created.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            return Err("snapshot fixture timed out".into());
        }
        let mut status = 0;
        // SAFETY: the process has exited; status is writable.
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut status) } == 0 {
            return Err(win_error("GetExitCodeProcess").into());
        }
        if status != 0 {
            return Err(format!("snapshot fixture failed {test} ({status})").into());
        }
        println!("Snapshot fixture passed {test}");
    }
    desktop.close()
}

impl Drop for PrivateDesktop {
    fn drop(&mut self) {
        if self.1 && !self.0.is_null() {
            // SAFETY: An early return left the owned desktop open after the scoped workers exited.
            unsafe { CloseDesktop(self.0) };
        }
    }
}

struct ParentWindow(HWND);
impl Drop for ParentWindow {
    fn drop(&mut self) {
        // SAFETY: The creating GUI thread owns this parent and all of its child controls.
        unsafe { DestroyWindow(self.0) };
    }
}

/// A token created only from a window this fixture just made. The parent stays alive
/// while the reader runs. The integer representation crosses the thread boundary.
#[derive(Clone, Copy)]
pub(super) struct FixtureWindow {
    handle: isize,
    owner_thread: u32,
}

impl FixtureWindow {
    fn new(hwnd: HWND, owner_thread: u32) -> Self {
        Self {
            handle: hwnd as isize,
            owner_thread,
        }
    }

    pub(super) fn checked(self) -> Result<HWND> {
        let hwnd = self.handle as HWND;
        let mut pid = 0;
        // SAFETY: The HWND came from our GUI thread. The output pointer addresses a live u32.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        check(
            !hwnd.is_null() && thread == self.owner_thread && pid == std::process::id(),
            "window no longer belongs to the fixture",
        )?;
        Ok(hwnd)
    }

    pub(super) fn bounds(self) -> Result<Rect> {
        let hwnd = self.checked()?;
        let mut r = RECT::default();
        // SAFETY: The window is owned by this fixture and the SDK RECT is writable.
        if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
            return Err(win_error("GetWindowRect").into());
        }
        Ok(Rect::from_edges(r.left, r.top, r.right, r.bottom))
    }
}

fn create(
    class: &str,
    title: &str,
    parent: HWND,
    style: u32,
    ex: u32,
    area: [i32; 4],
) -> Result<HWND> {
    let class = wide(class);
    let title = wide(title);
    let [x, y, w, h] = area;
    // SAFETY: These are built-in classes. Both strings remain valid during the call.
    // The parent is null or our live window on this GUI thread; no menu or custom data is supplied.
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            class.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            w,
            h,
            parent,
            ptr::null_mut(),
            GetModuleHandleW(ptr::null()),
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return Err(win_error("CreateWindowExW").into());
    }
    Ok(hwnd)
}

pub(super) fn run() -> Result<Report> {
    // SAFETY: Only compare the foreground handle; no properties of that window are accessed.
    let before = unsafe { GetForegroundWindow() };
    let desktop = PrivateDesktop::create()?;
    let result = thread::scope(|scope| scope.spawn(|| gui(&desktop, None, inspect)).join());
    let closed = desktop.close();
    // SAFETY: Same handle-only foreground check after all fixture windows have been destroyed.
    let after = unsafe { GetForegroundWindow() };
    check(
        after == before,
        "foreground window changed during the fixture",
    )?;
    closed?;
    result.map_err(|_| "fixture GUI thread panicked")?
}

fn gui<R: Send>(
    desktop: &PrivateDesktop,
    pause: Option<&std::sync::atomic::AtomicU8>,
    inspect: impl FnOnce(FixtureWindow, FixtureWindow, FixtureWindow) -> Result<R> + Send,
) -> Result<R> {
    desktop.attach_thread()?;
    // SAFETY: The SDK constants query physical virtual-screen geometry for this DPI-aware thread.
    let (left, width) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
        )
    };
    check(width > 0, "virtual screen width unavailable")?;
    let right = left
        .checked_add(width)
        .ok_or("virtual desktop edge out of range")?;
    let x = right
        .checked_add(1024)
        .ok_or("virtual desktop edge out of range")?;
    let parent = ParentWindow(create(
        "STATIC",
        "Navak synthetic window",
        ptr::null_mut(),
        WS_POPUP | WS_CAPTION,
        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        [x, 96, 470, 180],
    )?);
    let child = WS_CHILD | WS_VISIBLE;
    let public = create("EDIT", PUBLIC_TEXT, parent.0, child, 0, [15, 10, 240, 28])?;
    create("STATIC", LABEL, parent.0, child, 0, [270, 50, 160, 25])?;
    let password = create(
        "EDIT",
        PRIVATE_TEXT,
        parent.0,
        child | ES_PASSWORD as u32,
        0,
        [15, 52, 240, 28],
    )?;
    // SAFETY: Retrieves only the current GUI thread ID.
    let tid = unsafe { GetCurrentThreadId() };
    let window = FixtureWindow::new(parent.0, tid);
    let public = FixtureWindow::new(public, tid);
    let password = FixtureWindow::new(password, tid);
    check(
        window.bounds()?.x > right,
        "fixture position is not offscreen",
    )?;
    // SAFETY: The verified parent is offscreen on this thread's private desktop.
    unsafe { ShowWindow(parent.0, SW_SHOWNOACTIVATE) };
    check(
        window.bounds()?.x > right,
        "fixture intersects the virtual desktop",
    )?;
    thread::scope(|scope| {
        let reader = scope.spawn(move || {
            desktop.attach_thread()?;
            inspect(window, public, password)
        });
        // UI Automation and PrintWindow send synchronous messages to the creating thread.
        // Polling the join handle also releases the GUI when the reader returns an error.
        while !reader.is_finished() {
            if let Some(p) = pause.filter(|p| p.load(std::sync::atomic::Ordering::Acquire) != 0) {
                p.store(2, std::sync::atomic::Ordering::Release);
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            let mut msg = MSG::default();
            // SAFETY: PeekMessageW writes a valid MSG from this thread's own queue.
            while unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                // SAFETY: Dispatch the message just retrieved on the same GUI thread.
                unsafe { DispatchMessageW(&msg) };
            }
            thread::sleep(Duration::from_millis(2));
        }
        reader
            .join()
            .map_err(|_| "fixture reader thread panicked")?
    })
}

/// An offscreen target for the session MCP regression. EOF closes its own windows.
pub(super) fn serve_snapshot_target(count: usize, separate: bool) -> Result<()> {
    use std::io::{Read as _, Write as _};
    // This fixture runs on the same private desktop as the test engine. An
    // ordinary interactive desktop is never used to create these windows.
    let desktop = if separate {
        PrivateDesktop::create()?
    } else {
        PrivateDesktop::current_fixture()?
    };
    // SAFETY: compare only the foreground handle; never inspect that window.
    let before = unsafe { GetForegroundWindow() };
    let result = thread::scope(|scope| {
        scope
            .spawn(|| -> Result<()> {
                desktop.attach_thread()?;
                // SAFETY: virtual-screen metrics for this private desktop and DPI context.
                let (left, width) = unsafe {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    )
                };
                check(width > 0, "virtual screen unavailable")?;
                let right = left
                    .checked_add(width)
                    .ok_or("virtual bounds unavailable")?;
                let x = right
                    .checked_add(1024)
                    .ok_or("virtual bounds unavailable")?;
                let mut windows = Vec::new();
                for _ in 0..count {
                    let parent = ParentWindow(create(
                        "STATIC",
                        "Snapshot fixture public m9-private-known-window",
                        ptr::null_mut(),
                        WS_POPUP | WS_CAPTION,
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                        [x, 96, 470, 180],
                    )?);
                    create(
                        "EDIT",
                        "Readable fixture text",
                        parent.0,
                        WS_CHILD | WS_VISIBLE,
                        0,
                        [15, 10, 240, 28],
                    )?;
                    create(
                        "EDIT",
                        "unpublished-password-value",
                        parent.0,
                        WS_CHILD | WS_VISIBLE | ES_PASSWORD as u32,
                        0,
                        [15, 52, 240, 28],
                    )?;
                    // SAFETY: the HWND is on this worker's isolated desktop.
                    let held = FixtureWindow::new(parent.0, unsafe { GetCurrentThreadId() });
                    check(
                        held.bounds()?.x > right,
                        "snapshot fixture is not offscreen",
                    )?;
                    // SAFETY: show only our verified offscreen no-activate top-level window.
                    unsafe { ShowWindow(parent.0, SW_SHOWNOACTIVATE) };
                    windows.push(parent);
                }
                println!("SNAPSHOT_READY");
                std::io::stdout().flush()?;
                thread::scope(|scope| {
                    let done = scope.spawn(|| {
                        let mut b = [0];
                        std::io::stdin().read(&mut b)
                    });
                    while !done.is_finished() {
                        let mut msg = MSG::default();
                        // SAFETY: pump only this GUI worker's own queue.
                        while unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) }
                            != 0
                        {
                            // SAFETY: dispatch the same message just fetched on this thread.
                            unsafe { DispatchMessageW(&msg) };
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                    done.join()
                        .map_err(|_| "snapshot fixture input thread stopped")??;
                    Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
                })?;
                drop(windows);
                Ok(())
            })
            .join()
    });
    desktop.close()?;
    check(
        // SAFETY: the call borrows no input, and only the returned handle value is compared.
        unsafe { GetForegroundWindow() } == before,
        "snapshot fixture changed foreground",
    )?;
    result.map_err(|_| "snapshot fixture thread stopped")?
}

fn collect<'a>(node: &'a UiNode, nodes: &mut Vec<&'a UiNode>) {
    nodes.push(node);
    for child in &node.children {
        collect(child, nodes);
    }
}

fn inspect(
    window: FixtureWindow,
    public: FixtureWindow,
    password: FixtureWindow,
) -> Result<Report> {
    let client = UiaTreeSource::new()?;
    let hwnd = window.checked()? as isize;
    let pid = std::process::id();
    for other in [0, pid.wrapping_add(1)] {
        check(
            matches!(
                client.window_tree_for_process(hwnd, other),
                Err(navak_desktop::DesktopError::WindowUnavailable)
            ),
            "a caller with a different process identity received a UI tree",
        )?;
    }
    let start = Instant::now();
    let tree = client.window_tree_for_process(hwnd, pid)?;
    let tree_time = start.elapsed();
    check(
        tree.window.pid == std::process::id(),
        "UIA tree has a different owner",
    )?;
    let mut nodes = Vec::new();
    collect(&tree.root, &mut nodes);
    let open = nodes
        .iter()
        .find(|n| n.role == "edit" && n.value.as_deref() == Some(PUBLIC_TEXT))
        .ok_or("public edit value missing")?;
    let private = nodes
        .iter()
        .find(|n| n.role == "edit" && n.password)
        .ok_or("protected edit missing")?;
    check(
        !open.password
            && !private.name.is_empty()
            && private.value.is_none()
            && private.children.is_empty(),
        "unexpected edit accessibility data",
    )?;
    check(
        nodes
            .iter()
            .all(|n| n.name != PRIVATE_TEXT && n.value.as_deref() != Some(PRIVATE_TEXT)),
        "protected content reached the tree",
    )?;
    check(
        open.rect == public.bounds()? && private.rect == password.bounds()?,
        "UIA edit bounds differ from the fixture controls",
    )?;
    let root = client.window_tree(password.checked()? as isize)?;
    check(
        root.root.password
            && root.root.name.is_empty()
            && root.window.title.is_empty()
            && root.root.value.is_none()
            && root.root.children.is_empty(),
        "protected root kept private data",
    )?;
    let frame = frame::verify(window, open.rect, private.rect)?;

    // Exercise the Value pattern only on the ordinary edit this fixture created.
    let automation = UIAutomation::new()?;
    let element = automation.element_from_handle(Handle::from(public.checked()? as isize))?;
    let public_id = element.get_runtime_id()?;
    let other = automation.element_from_handle(Handle::from(password.checked()? as isize))?;
    let protected_id = other.get_runtime_id()?;
    check(
        !public_id.is_empty() && !protected_id.is_empty() && public_id != protected_id,
        "the fixture controls do not have distinct runtime identities",
    )?;
    check(
        open.runtime_id == public_id && private.runtime_id == protected_id,
        "cached control identities differ from direct UIA",
    )?;
    let value = element.get_pattern::<UIValuePattern>()?;
    check(
        !element.is_password()? && !value.is_readonly()? && value.get_value()? == PUBLIC_TEXT,
        "public fixture edit does not match its initial value",
    )?;
    const UPDATED: &str = "Updated fixture text";
    value.set_value(UPDATED)?;
    let refreshed = client.window_tree(public.checked()? as isize)?;
    check(
        refreshed.root.runtime_id == public_id
            && refreshed.window.pid == std::process::id()
            && !refreshed.root.password
            && refreshed.root.value.as_deref() == Some(UPDATED),
        "changed value did not reach the fresh UIA tree",
    )?;
    Ok(Report {
        nodes: nodes.len(),
        tree_time,
        frame,
    })
}
