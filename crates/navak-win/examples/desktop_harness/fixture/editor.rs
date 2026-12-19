//! Classic Win10 Notepad and the synthetic editor share this exact process, window and UIA path.
mod process;

use super::{ParentWindow, PrivateDesktop, collect, create, frame, wide};
use crate::{Result, check, win_error};
use navak_desktop::{tree::Rect, uia::UiaTreeSource};
use navak_win::{Job, desktop_window::with_unique_process_window, pipe_peer::PeerProcess};
use process::Child;
use std::os::windows::ffi::OsStringExt as _;
use std::{
    fs,
    path::{Path, PathBuf},
    ptr, thread,
    time::{Duration, Instant},
};
use uiautomation::{UIAutomation, patterns::UIValuePattern, types::Handle};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    System::StationsAndDesktops::{DESKTOP_READOBJECTS, OpenInputDesktop},
    UI::{
        Shell::{CSIDL_SYSTEM, SHGetFolderPathW},
        WindowsAndMessaging::{
            DispatchMessageW, ES_MULTILINE, FindWindowExW, GetForegroundWindow, GetMessageW,
            GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId, MSG, SM_CXVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
            ShowWindow, WS_CAPTION, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            WS_VISIBLE,
        },
    },
};

const DOCUMENT: &str = "note.txt";
const RECEIPT: &str = "result.txt";
const UPDATED: &str = "Navak updated this synthetic document using the public UIA Value pattern.";

fn token(dir: &Path) -> Result<&str> {
    let name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("missing fixture directory")?;
    let suffix = name
        .strip_prefix("navak-editor-")
        .ok_or("unexpected fixture directory")?;
    check(
        !suffix.is_empty()
            && suffix.len() <= 32
            && suffix.bytes().all(|b| b.is_ascii_alphanumeric()),
        "invalid fixture directory",
    )?;
    Ok(name)
}

fn document_dir(name: &str) -> Result<PathBuf> {
    // The launcher supplies only its random ASCII directory name. The child never
    // uses a caller-supplied path and does not hold this directory as its working directory.
    let part = Path::new(name);
    check(token(part)? == name, "invalid fixture directory name")?;
    let root = std::env::temp_dir();
    check(
        fs::canonicalize(&root)? == fs::canonicalize(std::env::current_dir()?)?,
        "unexpected worker directory",
    )?;
    Ok(root.join(name))
}

fn seed(name: &str) -> String {
    format!("Navak {name}")
}

fn private(desktop: &PrivateDesktop) -> Result<()> {
    // SAFETY: open the current input desktop for a handle/name comparison only.
    let input = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if input.is_null() {
        return Err(win_error("OpenInputDesktop").into());
    }
    let input = PrivateDesktop(input, true);
    let distinct = PrivateDesktop::name(input.0)? != PrivateDesktop::name(desktop.0)?;
    input.close()?;
    check(distinct, "test desktop is displayed")
}

pub(crate) fn run(system: bool) -> Result<()> {
    // SAFETY: only compare a foreground HWND, without inspecting its contents.
    let foreground = unsafe { GetForegroundWindow() };
    check(!foreground.is_null(), "foreground window unavailable")?;
    let desktop = PrivateDesktop::create()?;
    private(&desktop)?;
    let temp = tempfile::Builder::new().prefix("navak-editor-").tempdir()?;
    let name = token(temp.path())?;
    fs::write(temp.path().join(DOCUMENT), seed(name))?;
    let job = Job::new()?;
    let mode = if system {
        "--notepad-worker"
    } else {
        "--synthetic-editor-worker"
    };
    let root = temp.path().parent().ok_or("missing temporary root")?;
    let probe = Child::start(
        &job,
        &desktop,
        &std::env::current_exe()?,
        &format!("{mode} {name}"),
        root,
    )?;
    let status = probe.status(20_000);
    let cleanup = process::drain(&job);
    drop(probe);
    cleanup?;
    let receipt = fs::read_to_string(temp.path().join(RECEIPT)).unwrap_or_default();
    // After a forced exit, Windows may briefly retain the process's working directory.
    // Remove only the directory we created, including on the watchdog's error path.
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match fs::remove_dir_all(temp.path()) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) if Instant::now() >= until => return Err(error.into()),
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    }
    check(
        // SAFETY: the supervisor only queries the foreground HWND on its original desktop.
        unsafe { GetForegroundWindow() } == foreground,
        "foreground window changed",
    )?;
    private(&desktop)?;
    desktop.close()?;
    let code = status?.ok_or("editor probe exceeded 20 seconds")?;
    if code != 0 {
        return Err(format!("editor probe failed ({code}): {receipt}").into());
    }
    check(
        receipt.starts_with("PID "),
        "editor probe did not return its measurements",
    )?;
    println!("{receipt}. Private job empty. Foreground unchanged.");
    Ok(())
}

fn windows_version_value(name: &str) -> Result<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };
    let mut text = [0u16; 32];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: read only a fixed value from the native machine version key into this bounded buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    check(status == 0, "Windows version unavailable")?;
    let end = text
        .iter()
        .position(|&c| c == 0)
        .ok_or("invalid Windows version")?;
    Ok(String::from_utf16(&text[..end])?)
}

fn notepad() -> Result<PathBuf> {
    let build = windows_version_value("CurrentBuildNumber")?.parse::<u32>()?;
    check(
        (10240..22000).contains(&build) && windows_version_value("InstallationType")? == "Client",
        "this probe requires classic Notepad on Windows 10",
    )?;
    // SHGetFolderPathW resolves the system directory without consulting PATH or the current directory.
    let mut buf = [0u16; 260];
    // SAFETY: the system folder identifier is fixed; buf has the documented MAX_PATH capacity.
    let hr = unsafe {
        SHGetFolderPathW(
            ptr::null_mut(),
            CSIDL_SYSTEM as i32,
            ptr::null_mut(),
            0,
            buf.as_mut_ptr(),
        )
    };
    check(hr == 0, "Windows system folder unavailable")?;
    let end = buf
        .iter()
        .position(|&c| c == 0)
        .ok_or("invalid system directory")?;
    let path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..end])).join("notepad.exe");
    check(
        path.is_absolute() && path.is_file(),
        "classic system Notepad unavailable",
    )?;
    Ok(path)
}

pub(crate) fn worker(system: bool, name: &str) -> Result<()> {
    let desktop = PrivateDesktop::current_fixture()?;
    private(&desktop)?;
    desktop.attach_thread()?;
    let dir = document_dir(name)?;
    let original = seed(name);
    check(
        fs::metadata(dir.join(DOCUMENT))?.len() == original.len() as u64
            && fs::read(dir.join(DOCUMENT))? == original.as_bytes(),
        "unexpected synthetic document",
    )?;
    let job = Job::new()?;
    let result = (|| -> Result<String> {
        let (exe, arg) = if system {
            (notepad()?, format!(r"{name}\{DOCUMENT}"))
        } else {
            (
                std::env::current_exe()?,
                format!("--synthetic-editor-target {name}"),
            )
        };
        let child = Child::start(&job, &desktop, &exe, &arg, &std::env::current_dir()?)?;
        let peer = PeerProcess::open(child.pid)?;
        check(
            child.status(0)?.is_none()
                && peer.is_running()?
                && job.contains(&peer)?
                && fs::canonicalize(peer.image_path()?)? == fs::canonicalize(exe)?,
            "unexpected editor process",
        )?;
        inspect(&desktop, &peer, &original)
    })();
    let cleanup = process::drain(&job);
    let result = result.and_then(|value| cleanup.map(|()| value));
    let status = match &result {
        Ok(text) => text.clone(),
        Err(error) => error.to_string(),
    };
    fs::write(dir.join(RECEIPT), status)?;
    result.map(|_| ())
}

fn offscreen_x() -> Result<i32> {
    // SAFETY: these global metrics do not inspect other windows.
    let (left, width) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
        )
    };
    check(width > 0, "virtual desktop unavailable")?;
    left.checked_add(width)
        .and_then(|x| x.checked_add(1024))
        .ok_or_else(|| "invalid screen bounds".into())
}

fn bounds(hwnd: HWND) -> Result<Rect> {
    let mut r = RECT::default();
    // SAFETY: callers verify the original child process, HWND and desktop before reading bounds.
    if unsafe { GetWindowRect(hwnd, &raw mut r) } == 0 {
        return Err(win_error("GetWindowRect").into());
    }
    Ok(Rect::from_edges(r.left, r.top, r.right, r.bottom))
}

struct Editor<'a> {
    peer: &'a PeerProcess,
    root: HWND,
    edit: HWND,
}

impl Editor<'_> {
    fn checked(&self) -> Result<HWND> {
        check(
            with_unique_process_window(self.peer, |hwnd| hwnd)? == self.root as isize,
            "editor window was replaced",
        )?;
        let class = wide("Edit");
        let (mut root_pid, mut edit_pid) = (0, 0);
        // SAFETY: restrict both child lookups to this held process's unique original window.
        let (first, next, root_thread, edit_thread) = unsafe {
            (
                FindWindowExW(self.root, ptr::null_mut(), class.as_ptr(), ptr::null()),
                FindWindowExW(self.root, self.edit, class.as_ptr(), ptr::null()),
                GetWindowThreadProcessId(self.root, &raw mut root_pid),
                GetWindowThreadProcessId(self.edit, &raw mut edit_pid),
            )
        };
        check(
            first == self.edit
                && next.is_null()
                && root_pid == self.peer.pid()
                && edit_pid == root_pid
                && root_thread != 0
                && root_thread == edit_thread,
            "editor identity changed",
        )?;
        Ok(self.root)
    }

    fn frame(&self) -> Result<navak_desktop::ports::Frame> {
        frame::capture_checked(bounds(self.checked()?)?, || self.checked())
    }
}

fn inspect(desktop: &PrivateDesktop, peer: &PeerProcess, original: &str) -> Result<String> {
    let tree_client = UiaTreeSource::new()?;
    let until = Instant::now() + Duration::from_secs(7);
    let class = wide("Edit");
    let (editor, tree, tree_time) = loop {
        check(
            peer.is_running()? && Instant::now() < until,
            "classic editor did not expose the synthetic document on its private desktop",
        )?;
        if let Ok(root) = with_unique_process_window(peer, |hwnd| hwnd as HWND) {
            // SAFETY: root belongs to the held process on this private desktop; no global window search.
            let edit = unsafe { FindWindowExW(root, ptr::null_mut(), class.as_ptr(), ptr::null()) };
            if !edit.is_null() {
                let editor = Editor { peer, root, edit };
                editor.checked()?;
                let started = Instant::now();
                if let Ok(tree) = tree_client.window_tree_for_process(root as isize, peer.pid()) {
                    let elapsed = started.elapsed();
                    let mut nodes = Vec::new();
                    collect(&tree.root, &mut nodes);
                    if nodes.iter().any(|n| {
                        n.role == "edit" && !n.password && n.value.as_deref() == Some(original)
                    }) {
                        break (editor, tree, elapsed);
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(35));
    };
    let mut nodes = Vec::new();
    collect(&tree.root, &mut nodes);
    let mut found = nodes
        .iter()
        .filter(|n| n.role == "edit" && !n.password && n.value.as_deref() == Some(original));
    let matched = found.next().ok_or("no public cached edit")?;
    check(
        found.next().is_none()
            && !matched.runtime_id.is_empty()
            && tree.window.pid == peer.pid()
            && tree.window.hwnd == editor.root as isize,
        "ambiguous cached editor",
    )?;
    let x = offscreen_x()?;
    private(desktop)?;
    let root = editor.checked()?;
    // SAFETY: move only this verified HWND, avoiding activation and z-order changes.
    if unsafe {
        SetWindowPos(
            root,
            ptr::null_mut(),
            x,
            96,
            560,
            320,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    } == 0
    {
        return Err(win_error("SetWindowPos").into());
    }
    check(
        bounds(editor.checked()?)?.x >= x,
        "editor did not move offscreen",
    )?;
    let automation = UIAutomation::new()?;
    let element = automation.element_from_handle(Handle::from(editor.edit as isize))?;
    let value = element.get_pattern::<UIValuePattern>()?;
    check(
        element.get_process_id()? == peer.pid()
            && element.get_runtime_id()? == matched.runtime_id
            && !element.is_password()?
            && !value.is_readonly()?
            && value.get_value()? == original,
        "unexpected edit pattern",
    )?;
    let before = editor.frame()?;
    editor.checked()?;
    value.set_value(UPDATED)?;
    check(
        value.get_value()? == UPDATED,
        "Value.SetValue did not read back",
    )?;
    editor.checked()?;
    let refreshed = tree_client.window_tree_for_process(editor.edit as isize, peer.pid())?;
    check(
        refreshed.root.runtime_id == matched.runtime_id
            && refreshed.root.value.as_deref() == Some(UPDATED),
        "cached UIA did not read the update",
    )?;
    let after = editor.frame()?;
    let edit = bounds(editor.edit)?;
    check(
        before.source == after.source && before.bgra.len() == after.bgra.len(),
        "editor frame changed size",
    )?;
    let width = after.source.width as usize;
    let changed = before
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(after.bgra.as_chunks::<4>().0.iter())
        .enumerate()
        .filter(|(i, (a, b))| {
            a != b
                && edit.contains(
                    after.source.x + (i % width) as i32,
                    after.source.y + (i / width) as i32,
                )
        })
        .count();
    check(changed >= 16, "PrintWindow did not show the edit")?;
    editor.checked()?;
    private(desktop)?;
    Ok(format!(
        "PID {}, HWND {:#x}. UIA {} nodes in {} microseconds. SetValue read back. PrintWindow {}x{}, {} changed edit pixels",
        peer.pid(),
        editor.root as usize,
        nodes.len(),
        tree_time.as_micros(),
        after.source.width,
        after.source.height,
        changed
    ))
}

pub(crate) fn synthetic_target(name: &str) -> Result<()> {
    let desktop = PrivateDesktop::current_fixture()?;
    private(&desktop)?;
    desktop.attach_thread()?;
    let dir = document_dir(name)?;
    let expected = seed(name);
    check(
        fs::metadata(dir.join(DOCUMENT))?.len() == expected.len() as u64,
        "invalid synthetic document size",
    )?;
    let initial = fs::read_to_string(dir.join(DOCUMENT))?;
    check(initial == expected, "foreign synthetic document")?;
    let parent = ParentWindow(create(
        "STATIC",
        "Navak synthetic editor",
        ptr::null_mut(),
        WS_POPUP | WS_CAPTION,
        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        [offscreen_x()?, 96, 560, 320],
    )?);
    create(
        "EDIT",
        &initial,
        parent.0,
        WS_CHILD | WS_VISIBLE | ES_MULTILINE as u32,
        0,
        [8, 8, 500, 220],
    )?;
    // SAFETY: only this new synthetic window is shown. The supervisor owns its whole process group.
    unsafe {
        ShowWindow(parent.0, SW_SHOWNOACTIVATE);
        let mut message = MSG::default();
        loop {
            match GetMessageW(&raw mut message, ptr::null_mut(), 0, 0) {
                -1 => return Err(win_error("GetMessageW").into()),
                0 => return Ok(()),
                _ => {
                    DispatchMessageW(&message);
                }
            }
        }
    }
}
