//! Desktop process initialization and selection of a window held by the consent authority.
use crate::{Error, pipe_peer::PeerProcess};
use std::collections::BTreeMap;
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::{
    Foundation::{GetLastError, HWND, LPARAM, SetLastError},
    UI::WindowsAndMessaging::{
        EnumWindows, GA_ROOT, GetAncestor, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible,
    },
};

/// Activates the DPI setting in the executable manifest for a headless desktop process.
/// Windows applies that setting when USER32 initializes, even when no window is created.
///
/// # Errors
/// Returns the loader error if the system library cannot be loaded or its reference released.
pub fn activate_manifest_dpi() -> Result<(), Error> {
    // SAFETY: the library name is static and NUL-terminated. The search is restricted to System32.
    let module = unsafe {
        LoadLibraryExW(
            windows_sys::w!("user32.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(Error::last_os_error("LoadLibraryExW(user32)"));
    }
    // SAFETY: this releases exactly our successful load. We retain no entry points from the DLL.
    if unsafe { FreeLibrary(module) } == 0 {
        return Err(Error::last_os_error("FreeLibrary(user32)"));
    }
    Ok(())
}

fn unavailable() -> Error {
    Error::InvalidArgument {
        reason: "expected one visible window of the held process",
    }
}
#[derive(Default)]
struct Selection {
    pid: u32,
    first: Option<(isize, u32)>,
    ambiguous: bool,
}

unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> i32 {
    // SAFETY: EnumWindows calls us synchronously with the Selection borrowed by unique().
    let selection = unsafe { &mut *(data as *mut Selection) };
    let mut pid = 0;
    // SAFETY: window is the enumerated HWND and pid is writable.
    let thread = unsafe { GetWindowThreadProcessId(window, &raw mut pid) };
    if thread == 0 || pid != selection.pid {
        return 1;
    }
    // SAFETY: these queries take the verified target's HWND and do not inspect window contents.
    if unsafe { IsWindowVisible(window) } == 0 || unsafe { GetAncestor(window, GA_ROOT) } != window
    {
        return 1;
    }
    let item = (window as isize, thread);
    if selection.first.is_some_and(|old| old != item) {
        selection.ambiguous = true;
        return 0;
    }
    selection.first = Some(item);
    1
}

fn unique(process: &PeerProcess) -> Result<(isize, u32), Error> {
    if !process.is_running()? || !crate::pipe_owner::desktop_readable(process.as_handle())? {
        return Err(unavailable());
    }
    let mut selection = Selection {
        pid: process.pid(),
        ..Default::default()
    };
    // SAFETY: this enumerates top-level windows on the caller's own desktop. The callback checks
    // the OS PID before reading even visibility and only retains one matching HWND and thread ID.
    let ok = unsafe {
        SetLastError(0);
        EnumWindows(Some(collect), (&raw mut selection) as LPARAM)
    };
    // SAFETY: take the status of EnumWindows on the same thread immediately.
    if selection.ambiguous || (ok == 0 && unsafe { GetLastError() } != 0) {
        return Err(unavailable());
    }
    if !process.is_running()? {
        return Err(unavailable());
    }
    selection.first.ok_or_else(unavailable)
}

/// Runs a reader on the single visible top-level window belonging to the held process.
/// The caller and the target must be on the same desktop.
///
/// # Errors
///
/// An unavailable, ambiguous or changed target is refused.
pub fn with_unique_process_window<T>(
    process: &PeerProcess,
    read: impl FnOnce(isize) -> T,
) -> Result<T, Error> {
    let window = unique(process)?;
    let result = read(window.0);
    if unique(process)? != window {
        return Err(unavailable());
    }
    Ok(result)
}

/// A held running process and the unique window observed on the caller's desktop.
/// Discovery reads only process identity and window ownership/visibility.
pub struct DesktopWindow {
    process: PeerProcess,
    image: PathBuf,
    window: (isize, u32),
}

impl DesktopWindow {
    /// Held process ID.
    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    /// Native process image, for trusted categorization inside the engine.
    pub fn image(&self) -> &Path {
        &self.image
    }

    /// Re-enumerates ownership to reject a changed or newly ambiguous desktop window.
    pub fn still_unique(&self) -> bool {
        unique(&self.process).ok() == Some(self.window)
    }

    /// The identified window still belongs to the same live process and thread.
    pub fn current(&self) -> bool {
        let hwnd = self.window.0 as HWND;
        let mut pid = 0;
        // SAFETY: only the OS validates the saved HWND; pid is writable.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &raw mut pid) };
        if pid != self.pid() || thread != self.window.1 {
            return false;
        }
        // SAFETY: these are non-mutating queries about the previously identified window.
        let visible_root =
            unsafe { GetAncestor(hwnd, GA_ROOT) == hwnd && IsWindowVisible(hwnd) != 0 };
        if !visible_root
            || !self.process.is_running().unwrap_or(false)
            || !crate::pipe_owner::desktop_readable(self.process.as_handle()).unwrap_or(false)
        {
            return false;
        }
        // SAFETY: recheck the same HWND and writable PID after the token and geometry checks.
        unsafe {
            GetWindowThreadProcessId(hwnd, &raw mut pid) == self.window.1 && pid == self.pid()
        }
    }

    /// Whether the consent handle and candidate still identify the same running process.
    pub fn matches(&self, granted: &PeerProcess) -> bool {
        self.pid() == granted.pid()
            && granted.is_running().unwrap_or(false)
            && self
                .process
                .created_at()
                .ok()
                .is_some_and(|time| granted.created_at().ok() == Some(time))
            && self.current()
    }

    /// Reads a complete bounded caption from the unique window of the supplied consent handle.
    /// An oversized caption is omitted as a whole.
    ///
    /// # Errors
    /// Refuses an ambiguous or changed window or process before or after the read.
    pub fn granted_title(&self, granted: &PeerProcess) -> Result<Option<String>, Error> {
        if !self.matches(granted) || unique(granted)? != self.window {
            return Err(unavailable());
        }
        // The extra terminator space distinguishes an ordinary string from a possibly truncated one.
        let mut buf = vec![0_u16; 8193];
        let hwnd = self.window.0 as HWND;
        // SAFETY: this HWND was matched to the held consent process, and buf is writable
        // for every UTF-16 unit advertised to GetWindowTextW.
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), 8193) };
        if !self.matches(granted) || unique(granted)? != self.window {
            return Err(unavailable());
        }
        let n = usize::try_from(n).map_err(|_| unavailable())?;
        Ok((n > 0 && n < buf.len() - 1)
            .then(|| String::from_utf16(&buf[..n]).ok())
            .flatten())
    }
}

struct Owners {
    after: u32,
    seen: usize,
    overflow: bool,
    windows: BTreeMap<u32, Vec<(isize, u32)>>,
}

unsafe extern "system" fn collect_owners(hwnd: HWND, data: LPARAM) -> i32 {
    // SAFETY: EnumWindows synchronously borrows the caller's Owners for this callback.
    let owners = unsafe { &mut *(data as *mut Owners) };
    owners.seen += 1;
    if owners.seen > 8192 {
        owners.overflow = true;
        return 0;
    }
    let mut pid = 0;
    // SAFETY: hwnd came from EnumWindows and pid points to local writable storage.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &raw mut pid) };
    if pid > owners.after && thread != 0 {
        owners
            .windows
            .entry(pid)
            .or_default()
            .push((hwnd as isize, thread));
    }
    1
}

/// Finds up to `limit` eligible processes in ascending PID order on this calling
/// thread's desktop. The eligibility predicate receives the executable image only.
///
/// # Errors
/// Returns an error if Windows cannot enumerate this desktop or its bounded inventory overflows.
pub fn process_windows(
    after: u32,
    limit: usize,
    eligible: impl Fn(&Path) -> bool,
) -> Result<Vec<DesktopWindow>, Error> {
    let mut owners = Owners {
        after,
        seen: 0,
        overflow: false,
        windows: BTreeMap::new(),
    };
    // SAFETY: the synchronous callback borrows owners for this call and does not keep its pointer.
    let ok = unsafe { EnumWindows(Some(collect_owners), (&raw mut owners) as LPARAM) };
    if ok == 0 || owners.overflow {
        return Err(unavailable());
    }
    let mut result = Vec::new();
    for (pid, windows) in owners.windows {
        if result.len() >= limit {
            break;
        }
        let Ok(process) = PeerProcess::open(pid) else {
            continue;
        };
        if !process.is_running().unwrap_or(false)
            || !crate::pipe_owner::desktop_readable(process.as_handle()).unwrap_or(false)
        {
            continue;
        }
        let mut visible = windows.into_iter().filter(|(value, tid)| {
            let hwnd = *value as HWND;
            let mut now = 0;
            // SAFETY: these queries use only the enumerated handle and a local writable PID.
            unsafe {
                GetWindowThreadProcessId(hwnd, &raw mut now) == *tid
                    && now == pid
                    && GetAncestor(hwnd, GA_ROOT) == hwnd
                    && IsWindowVisible(hwnd) != 0
            }
        });
        let Some(window) = visible.next() else {
            continue;
        };
        if visible.next().is_some() {
            continue;
        }
        let Ok(image) = process.image_path() else {
            continue;
        };
        if !eligible(&image) {
            continue;
        }
        let candidate = DesktopWindow {
            process,
            image,
            window,
        };
        if candidate.current() {
            result.push(candidate);
        }
    }
    Ok(result)
}
