//! The desktop owns this child HWND so that an unresponsive preview helper cannot
//! keep drawing over a newly opened GPUI menu.

use std::io;
use std::marker::PhantomData;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

mod palette;
mod palette_object;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GA_ROOT, GCW_ATOM, GUITHREADINFO, GW_CHILD,
    GWLP_USERDATA, GetAncestor, GetClassLongW, GetForegroundWindow, GetGUIThreadInfo, GetParent,
    GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsChild, IsIconic, IsWindowVisible,
    RegisterClassW, SW_HIDE, SWP_DEFERERASE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetTimer,
    SetWindowLongW, SetWindowPos, ShowWindow, WM_TIMER, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_NOACTIVATE,
};

/// Exact class expected by the helper for the installed desktop's viewport.
pub const CLASS_NAME: &str = "NavakPreviewViewport";

const RETIRED: i32 = -1;
const TIMER: usize = 1;
const POSITION_FLAGS: u32 =
    SWP_DEFERERASE | SWP_NOACTIVATE | SWP_NOSENDCHANGING | SWP_NOOWNERZORDER | SWP_NOZORDER;
static NEXT_COOKIE: Mutex<i32> = Mutex::new(1);

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp == TIMER {
        // SAFETY: this callback runs on the window's owner thread. A retired host has
        // been hidden and given up by Rust. Destroy only an empty host, so a hung
        // cross-process child cannot stall the desktop through recursive destruction.
        unsafe {
            if GetWindowLongW(hwnd, GWLP_USERDATA) == RETIRED && GetWindow(hwnd, GW_CHILD).is_null()
            {
                DestroyWindow(hwnd);
            }
        }
        return 0;
    }
    // SAFETY: forward the window procedure's original arguments unchanged.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn class_atom() -> io::Result<u16> {
    static CLASS: OnceLock<Result<u16, i32>> = OnceLock::new();
    (*CLASS.get_or_init(|| {
        let name: Vec<u16> = CLASS_NAME.encode_utf16().chain([0]).collect();
        // SAFETY: the name is terminated, the module handle is borrowed, and the class
        // procedure remains in this desktop executable for the lifetime of the process.
        let atom = unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: GetModuleHandleW(null()),
                lpszClassName: name.as_ptr(),
                ..Default::default()
            };
            RegisterClassW(&class)
        };
        if atom == 0 {
            Err(io::Error::last_os_error().raw_os_error().unwrap_or(1))
        } else {
            Ok(atom)
        }
    }))
    .map_err(io::Error::from_raw_os_error)
}

/// An initially hidden viewport confined to the thread that created its top-level window.
pub struct PreviewHost {
    window: HWND,
    parent: HWND,
    class: u16,
    cookie: i32,
    last: Option<([i32; 4], bool)>,
    palette: Option<palette::Listener>,
    palette_attempted: bool,
    _on_ui_thread: PhantomData<Rc<()>>,
}

impl PreviewHost {
    /// Creates a direct child of the caller's own top-level window. It accepts no
    /// input or messages on behalf of the WebView controller.
    pub fn new(parent: isize) -> io::Result<Self> {
        let parent = parent as HWND;
        // SAFETY: only query this window until both its owning thread/process and
        // top-level identity have been confirmed.
        let owned = unsafe {
            let mut pid = 0;
            !parent.is_null()
                && GetWindowThreadProcessId(parent, &raw mut pid) == GetCurrentThreadId()
                && pid == GetCurrentProcessId()
                && GetAncestor(parent, GA_ROOT) == parent
        };
        if !owned {
            return Err(io::Error::other(
                "preview parent is not the current desktop window",
            ));
        }
        let class = class_atom()?;
        let cookie = {
            let mut next = NEXT_COOKIE
                .lock()
                .map_err(|_| io::Error::other("preview window identities unavailable"))?;
            let value = *next;
            *next = value
                .checked_add(1)
                .ok_or_else(|| io::Error::other("preview window identities exhausted"))?;
            value
        };
        // SAFETY: the low-word class atom was registered above; the parent stays on
        // this UI thread. Omitting WS_VISIBLE keeps the entire child tree hidden.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                class as usize as *const u16,
                null(),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                parent,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: newly created on this thread, with no descendants. Reserve the
        // retirement timer before handing the handle to the helper.
        unsafe {
            SetWindowLongW(window, GWLP_USERDATA, cookie);
            if GetWindowLongW(window, GWLP_USERDATA) != cookie
                || SetTimer(window, TIMER, 500, None) == 0
            {
                let error = io::Error::last_os_error();
                DestroyWindow(window);
                return Err(error);
            }
        }
        Ok(Self {
            window,
            parent,
            class,
            cookie,
            last: None,
            palette: None,
            palette_attempted: false,
            _on_ui_thread: PhantomData,
        })
    }

    /// Opaque HWND sent to the helper as its parent.
    pub fn handle(&self) -> u64 {
        self.window as usize as u64
    }

    /// Whether this placement and all ancestor HWNDs are currently visible.
    pub fn visible(&self) -> bool {
        self.last.is_some_and(|(_, shown)| shown) && self.window_visible()
    }

    /// Reads Windows visibility for the attached viewport and its ancestors.
    pub fn window_visible(&self) -> bool {
        self.attached_to(self.parent)
            // SAFETY: read visibility of the verified, thread-local window.
            && unsafe { IsWindowVisible(self.window) != 0 }
    }

    /// Binds a single palette notification to the installed helper's STA once the
    /// desktop has acknowledged and revealed this particular page.
    pub fn palette_requests(&mut self) -> io::Result<Option<tokio::sync::mpsc::Receiver<()>>> {
        if self.palette_attempted || !self.visible() {
            return Ok(None);
        }
        self.palette_attempted = true;
        let (listener, requests) = palette::Listener::new(self.window)?;
        self.palette = Some(listener);
        Ok(Some(requests))
    }

    /// Returns native focus to GPUI only while this page still owns foreground input.
    pub fn take_palette_focus(&self) -> bool {
        self.visible()
            && self
                .palette
                .as_ref()
                .is_some_and(|listener| listener.take_focus(self.window, self.parent))
    }

    fn owns_window(&self) -> bool {
        // SAFETY: these are read-only identity queries. The cookie and class atom
        // reject a handle reused after Windows destroyed a top-level window.
        unsafe {
            GetWindowThreadProcessId(self.window, null_mut()) == GetCurrentThreadId()
                && GetClassLongW(self.window, GCW_ATOM) == u32::from(self.class)
                && GetWindowLongW(self.window, GWLP_USERDATA) == self.cookie
        }
    }

    fn attached_to(&self, parent: HWND) -> bool {
        self.parent == parent && self.owns_window()
            // SAFETY: both queries operate on the HWND whose ownership we just checked.
            && unsafe { GetParent(self.window) == parent && GetAncestor(self.window, GA_ROOT) == parent }
    }

    /// Places the viewport in physical client coordinates and optionally reveals it.
    /// The caller supplies the current top-level HWND on every placement.
    pub fn place(&mut self, parent: isize, rect: [i32; 4], visible: bool) -> io::Result<()> {
        if !self.attached_to(parent as HWND) {
            return Err(io::Error::other("preview window is no longer attached"));
        }
        if self.last == Some((rect, visible)) {
            return Ok(());
        }
        let [x, y, w, h] = rect;
        if w <= 0 || h <= 0 {
            return Err(io::Error::other("empty preview bounds"));
        }
        let flags = POSITION_FLAGS
            | if visible {
                SWP_SHOWWINDOW
            } else {
                SWP_HIDEWINDOW
            };
        // SAFETY: only the local viewport is moved; its bounds clip every descendant.
        if unsafe { SetWindowPos(self.window, null_mut(), x, y, w, h, flags) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.last = Some((rect, visible));
        Ok(())
    }

    /// Synchronously hides this viewport and its descendants, preserving the helper's parent.
    pub fn hide(&mut self) -> io::Result<()> {
        self.hide_with_foreground(|| {
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: the initialized output is local, and zero requests the foreground input queue.
            if unsafe { GetGUIThreadInfo(0, &raw mut gui) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(gui)
        })
    }

    fn hide_with_foreground(
        &mut self,
        foreground: impl FnOnce() -> io::Result<GUITHREADINFO>,
    ) -> io::Result<()> {
        if let Some((rect, _)) = self.last {
            self.place(self.parent as isize, rect, false)?;
        } else if !self.attached_to(self.parent) {
            return Err(io::Error::other("preview window is no longer attached"));
        }
        // Even if a resize already hid the viewport, its child can retain keyboard focus.
        let gui = foreground()?;
        // SAFETY: the viewport is verified and attached. Only send focus to the
        // current foreground desktop. Clearing our input queue cannot activate a window.
        unsafe {
            let in_view = |hwnd| hwnd == self.window || IsChild(self.window, hwnd) != 0;
            if gui.hwndActive == self.parent
                && in_view(gui.hwndFocus)
                && IsIconic(self.parent) == 0
                && GetForegroundWindow() == self.parent
            {
                SetFocus(self.parent);
                if GetFocus() != self.parent {
                    return Err(io::Error::other("preview could not return keyboard focus"));
                }
            } else if in_view(GetFocus()) {
                SetFocus(null_mut());
                if in_view(GetFocus()) {
                    return Err(io::Error::other("preview still owns keyboard focus"));
                }
            }
        }
        Ok(())
    }
}

impl Drop for PreviewHost {
    fn drop(&mut self) {
        if !self.owns_window() {
            return;
        }
        // SAFETY: the owner thread synchronously hides its own verified HWND before
        // the GPUI event handler or prepaint returns. No helper acknowledgement or
        // cross-process call is involved. USER removes window timers on destruction.
        unsafe {
            if SetWindowPos(
                self.window,
                null_mut(),
                0,
                0,
                0,
                0,
                POSITION_FLAGS | SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE,
            ) == 0
            {
                ShowWindow(self.window, SW_HIDE);
            }
            SetWindowLongW(self.window, GWLP_USERDATA, RETIRED);
            if GetWindow(self.window, GW_CHILD).is_null() {
                DestroyWindow(self.window);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, IsWindow, SendMessageW, SetParent, WS_POPUP, WS_VISIBLE,
    };

    /// A stock HWND on this test thread. The top-level fixture is always hidden.
    struct Fixture(HWND);
    impl Fixture {
        fn new(parent: HWND, style: u32) -> io::Result<Self> {
            let class: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
            // SAFETY: STATIC is a system class; handles belong to this test thread.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    null(),
                    style,
                    0,
                    0,
                    100,
                    100,
                    parent,
                    null_mut(),
                    GetModuleHandleW(null()),
                    null(),
                )
            };
            if hwnd.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(hwnd))
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            // SAFETY: test HWNDs are dropped in child-to-parent order, on their own thread.
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn hidden_or_foreign_children_cannot_supply_palette_notifications() -> io::Result<()> {
        let desktop = Fixture::new(null_mut(), WS_POPUP)?;
        let mut host = PreviewHost::new(desktop.0 as isize)?;
        let _child = Fixture::new(host.window, WS_CHILD | WS_VISIBLE)?;
        host.place(desktop.0 as isize, [0, 0, 40, 40], true)?;
        assert!(host.palette_requests()?.is_none());
        // Even when registering directly, this test executable cannot stand in
        // for the installed helper. The fixture remains hidden throughout.
        assert!(palette::Listener::new(host.window).is_err());
        assert!(!host.take_palette_focus());
        Ok(())
    }

    #[test]
    fn covering_the_viewport_hides_the_same_child_until_a_new_placement() -> io::Result<()> {
        let desktop = Fixture::new(null_mut(), WS_POPUP)?;
        let parent = desktop.0 as isize;
        let mut host = PreviewHost::new(parent)?;
        let child = Fixture::new(host.window, WS_CHILD | WS_VISIBLE)?;
        let rect = [12, 14, 80, 40];
        host.place(parent, rect, true)?;
        host.hide()?;
        host.hide()?;
        // SAFETY: the deliberately hidden desktop owns both descendants for the entire test.
        unsafe {
            assert_eq!(
                GetWindowLongW(host.window, GWL_STYLE) as u32 & WS_VISIBLE,
                0
            );
            assert_eq!(GetParent(child.0), host.window);
        }
        host.place(parent, rect, true)?;
        // SAFETY: the same live subtree is attached after the viewport is revealed.
        unsafe {
            assert_ne!(
                GetWindowLongW(host.window, GWL_STYLE) as u32 & WS_VISIBLE,
                0
            );
            assert_eq!(GetParent(child.0), host.window);
        }
        Ok(())
    }

    #[test]
    fn each_cover_after_a_resize_still_checks_keyboard_focus() -> io::Result<()> {
        let desktop = Fixture::new(null_mut(), WS_POPUP)?;
        let parent = desktop.0 as isize;
        let mut host = PreviewHost::new(parent)?;
        let _child = Fixture::new(host.window, WS_CHILD | WS_VISIBLE)?;
        host.place(parent, [0, 0, 40, 40], true)?;
        host.place(parent, [0, 0, 60, 40], false)?;
        for _ in 0..2 {
            let error = host
                .hide_with_foreground(|| Err(io::Error::from(io::ErrorKind::PermissionDenied)))
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(!host.window_visible());
        }
        let other = Fixture::new(null_mut(), WS_POPUP)?;
        // SAFETY: both top-level fixtures remain hidden and belong to this test thread.
        unsafe { assert_eq!(SetParent(host.window, other.0), desktop.0) };
        assert!(
            host.hide_with_foreground(|| panic!("detached viewport queried input"))
                .is_err()
        );
        // SAFETY: restore ownership before dropping the fixtures in child-to-parent order.
        unsafe { assert_eq!(SetParent(host.window, desktop.0), other.0) };
        Ok(())
    }

    #[test]
    fn closing_hides_viewport_before_its_child_exits() -> io::Result<()> {
        let desktop = Fixture::new(null_mut(), WS_POPUP)?;
        let mut host = PreviewHost::new(desktop.0 as isize)?;
        let hwnd = host.window;
        let child = Fixture::new(hwnd, WS_CHILD | WS_VISIBLE)?;
        assert!(PreviewHost::new(hwnd as isize).is_err());
        // SAFETY: both HWNDs are still owned by this test.
        unsafe {
            assert_eq!(GetParent(hwnd), desktop.0);
            assert_eq!(GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE, 0);
        }
        host.place(desktop.0 as isize, [12, 14, 80, 40], true)?;
        // SAFETY: read the style of the live fixture's viewport.
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
        assert_ne!(style & WS_VISIBLE, 0);
        drop(host);
        // SAFETY: the nested child is still attached. Read the host style without
        // dispatching messages or acknowledging the simulated helper's Close.
        unsafe {
            assert_eq!(GetParent(child.0), hwnd);
            assert_eq!(GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE, 0);
        }
        drop(child);
        // SAFETY: run the retirement tick directly on this thread, before another
        // window can recycle the handle. It must now have destroyed the empty host.
        unsafe {
            SendMessageW(hwnd, WM_TIMER, TIMER, 0);
            assert_eq!(IsWindow(hwnd), 0);
        }
        Ok(())
    }
}
