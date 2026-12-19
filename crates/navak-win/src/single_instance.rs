//! One window per installation, and a way to ask that window to show itself.
//!
//! The window claims a named mutex when it starts. A second window, or the
//! engine's notification-area icon, finds the mutex and, instead of starting
//! another window, signals a named event the first window waits on.
//!
//! Why an event and not a broadcast registered message: the window's message
//! loop belongs to the UI framework, which offers no hook for unknown
//! messages, while an event needs only one plain thread that waits on it.
//! A broadcast would also reach every top-level window on the desktop.
//!
//! Both names come from a `scope` string: the engine's pipe name, which
//! already differs per user and per test (`NAVAK_PIPE`), so a test never
//! touches the owner's window.
//!
//! The window creates the event before it claims the mutex. Whoever sees the
//! mutex can therefore count on the event being there.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenMutexW,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use crate::Error;

/// Longest readable part of a name; the rest of the scope is covered by its hash.
const MAX_READABLE: usize = 96;

/// The kernel object names of one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    /// The mutex the running window holds.
    pub mutex: String,
    /// The auto-reset event that asks the window to show itself.
    pub show: String,
}

/// The names [`acquire`], [`request_show`] and [`is_window_running`] use for `scope`.
///
/// Names live in the session's `Local\` namespace. The scope is reduced to
/// letters, digits, `-`, `_` and `.`, cut to a readable length, and followed
/// by a hash of the whole scope, so two scopes never share a name.
pub fn names(scope: &str) -> Names {
    let readable: String = scope
        .trim_start_matches(r"\\.\pipe\")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_READABLE)
        .collect();
    let key = format!("{readable}.{:016x}", fnv1a(scope.as_bytes()));
    Names {
        mutex: format!(r"Local\Navak.Window.{key}"),
        show: format!(r"Local\Navak.Window.Show.{key}"),
    }
}

/// The result of [`acquire`].
#[derive(Debug)]
pub enum Acquired {
    /// This process is the window of the scope; keep the value alive while
    /// the window runs.
    First(WindowInstance),
    /// Another window of the scope runs and was asked to show itself; this
    /// process should exit without opening a window.
    AlreadyRunning,
}

/// The claim of the one window of a scope. Dropping it releases the claim.
#[derive(Debug)]
pub struct WindowInstance {
    _mutex: OwnedHandle,
    show: Arc<OwnedHandle>,
}

/// Claims the window of `scope`, or, if another process holds it, asks that
/// window to show itself.
///
/// # Errors
/// [`Error::Os`] if the event or the mutex cannot be created or signalled.
pub fn acquire(scope: &str) -> Result<Acquired, Error> {
    let names = names(scope);
    let show_name = wide(&names.show)?;
    let mutex_name = wide(&names.mutex)?;
    // SAFETY: null security attributes give a default, non-inheritable
    // handle; `show_name` is a live NUL-terminated UTF-16 string. An existing
    // event of that name is opened instead, which is what a second window wants.
    let show = owned(
        unsafe { CreateEventW(std::ptr::null(), 0, 0, show_name.as_ptr()) },
        "CreateEventW",
    )?;
    // SAFETY: as above; the mutex is not owned initially, only its existence
    // marks the claim.
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
    // SAFETY: no preconditions; read right after the call it describes.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let mutex = owned(mutex, "CreateMutexW")?;
    if existed {
        drop(mutex);
        signal(&show)?;
        return Ok(Acquired::AlreadyRunning);
    }
    Ok(Acquired::First(WindowInstance {
        _mutex: mutex,
        show: Arc::new(show),
    }))
}

impl WindowInstance {
    /// Calls `on_show` on a thread of its own each time someone asks the
    /// window to show itself, until the returned listener is dropped.
    ///
    /// `on_show` should only hand the request to the UI thread; it runs off it.
    ///
    /// # Errors
    /// [`Error::Os`] if the stop event or the thread cannot be created.
    pub fn listen(
        &self,
        mut on_show: impl FnMut() + Send + 'static,
    ) -> Result<ShowListener, Error> {
        // SAFETY: an anonymous manual-reset event, default security, not inheritable.
        let stop = Arc::new(owned(
            unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) },
            "CreateEventW",
        )?);
        let show = Arc::clone(&self.show);
        let stop_for_thread = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("navak-show-listener".into())
            .spawn(move || {
                let handles: [HANDLE; 2] = [
                    show.as_raw_handle() as HANDLE,
                    stop_for_thread.as_raw_handle() as HANDLE,
                ];
                loop {
                    // SAFETY: both handles stay open for the whole loop: the
                    // thread owns clones of the `Arc`s that close them.
                    let woke = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if woke == WAIT_OBJECT_0 {
                        on_show();
                    } else {
                        // The stop event, or a failed wait: either way, done.
                        return;
                    }
                }
            })
            .map_err(|source| Error::Os {
                api: "CreateThread",
                source,
            })?;
        Ok(ShowListener {
            stop,
            thread: Some(thread),
        })
    }

    /// Waits up to `timeout` for one request to show the window. Returns
    /// whether one came. For callers that wait on their own thread instead
    /// of using [`listen`](Self::listen).
    ///
    /// # Errors
    /// [`Error::Os`] if the wait fails.
    pub fn wait_show(&self, timeout: Duration) -> Result<bool, Error> {
        let millis = u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1);
        // SAFETY: the event handle is open for as long as `self` lives.
        let woke = unsafe { WaitForSingleObject(self.show.as_raw_handle() as HANDLE, millis) };
        match woke {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(Error::last_os_error("WaitForSingleObject")),
        }
    }
}

/// The thread started by [`WindowInstance::listen`]. Dropping it stops and
/// joins the thread.
#[derive(Debug)]
pub struct ShowListener {
    stop: Arc<OwnedHandle>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ShowListener {
    fn drop(&mut self) {
        // SAFETY: the stop event is open while `self.stop` lives.
        let stopped = unsafe { SetEvent(self.stop.as_raw_handle() as HANDLE) } != 0;
        if let Some(thread) = self.thread.take()
            && stopped
        {
            let _ = thread.join();
        }
    }
}

/// What [`request_show`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowRequest {
    /// A window of the scope runs and was asked to show itself.
    Sent,
    /// No window of the scope runs.
    NoWindow,
}

/// Asks the running window of `scope` to show itself, if there is one.
///
/// Before signalling, the caller allows any process to take the foreground,
/// so the window may come to the front: Windows lets a process that just got
/// the user's click (such as the notification-area icon's) pass that right on.
///
/// # Errors
/// [`Error::Os`] if the event exists but cannot be signalled.
pub fn request_show(scope: &str) -> Result<ShowRequest, Error> {
    if !is_window_running(scope)? {
        return Ok(ShowRequest::NoWindow);
    }
    let name = wide(&names(scope).show)?;
    // SAFETY: `name` is a live NUL-terminated UTF-16 string; the handle is
    // not inheritable. A missing event is a null handle, checked below.
    let show = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if show.is_null() {
        // The window is between releasing its event and its mutex: it is
        // closing, so there is nothing to show.
        return Ok(ShowRequest::NoWindow);
    }
    let show = owned(show, "OpenEventW")?;
    signal(&show)?;
    Ok(ShowRequest::Sent)
}

/// Whether a window of `scope` holds its mutex now.
///
/// # Errors
/// None in practice: [`names`] never yields a name the call would refuse.
pub fn is_window_running(scope: &str) -> Result<bool, Error> {
    let name = wide(&names(scope).mutex)?;
    // SAFETY: `name` is a live NUL-terminated UTF-16 string; only the right to
    // wait is asked for, which is enough to learn that the mutex exists.
    let mutex = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if mutex.is_null() {
        return Ok(false);
    }
    drop(owned(mutex, "OpenMutexW")?);
    Ok(true)
}

fn signal(show: &OwnedHandle) -> Result<(), Error> {
    // SAFETY: no pointers; failing (we hold no foreground right to pass on)
    // only means the window may flash in the taskbar instead of coming forward.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    // SAFETY: the handle is a live event handle with modify rights.
    if unsafe { SetEvent(show.as_raw_handle() as HANDLE) } == 0 {
        return Err(Error::last_os_error("SetEvent"));
    }
    Ok(())
}

fn owned(handle: HANDLE, api: &'static str) -> Result<OwnedHandle, Error> {
    if handle.is_null() {
        return Err(Error::last_os_error(api));
    }
    // SAFETY: a fresh non-null handle returned by `api`, owned by nobody else.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Serialize a credential's conditional writers across desktop sessions of this user.
/// The existence of the non-inheritable handle is the claim. A busy writer never waits.
pub(crate) fn claim_credential_write(target: &str) -> Result<Option<OwnedHandle>, Error> {
    let user = crate::pipe_owner::current_user()?;
    let name = wide(&format!(
        r"Global\Navak.CredentialWrite.{:016x}.{:016x}",
        fnv1a(user.as_bytes()),
        fnv1a(target.to_lowercase().as_bytes())
    ))?;
    // SAFETY: default security, no initial ownership and a live NUL-terminated object name.
    let raw = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    // SAFETY: read immediately after CreateMutexW, before any other Windows call.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let handle = owned(raw, "CreateMutexW")?;
    Ok((!existed).then_some(handle))
}

fn wide(text: &str) -> Result<Vec<u16>, Error> {
    if text.contains('\0') {
        return Err(Error::InvalidArgument {
            reason: "an instance scope contains a NUL character",
        });
    }
    Ok(OsStr::new(text).encode_wide().chain([0]).collect())
}

/// 64-bit FNV-1a: stable across builds, unlike the standard hasher.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scope(name: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!(r"\\.\pipe\navak-test-{name}-{}-{nanos}", std::process::id())
    }

    #[test]
    fn names_should_differ_per_scope_and_stay_in_the_local_namespace() {
        let a = names(r"\\.\pipe\navak-DOMAIN-user");
        let b = names(r"\\.\pipe\navak-test-x-1");

        assert_ne!(a, b);
        assert!(
            a.mutex
                .starts_with(r"Local\Navak.Window.navak-DOMAIN-user.")
        );
        assert!(a.show.starts_with(r"Local\Navak.Window.Show."));
        assert!(!a.mutex[6..].contains('\\'), "{}", a.mutex);
    }

    #[test]
    fn names_should_keep_long_scopes_apart_by_their_hash() {
        let long = "x".repeat(300);
        let a = names(&format!("{long}a"));
        let b = names(&format!("{long}b"));

        assert_ne!(a.mutex, b.mutex);
        assert!(a.mutex.len() < 160, "{}", a.mutex.len());
    }

    #[test]
    fn a_scope_without_a_window_should_report_no_window() {
        let scope = scope("none");

        assert!(!is_window_running(&scope).unwrap());
        assert_eq!(request_show(&scope).unwrap(), ShowRequest::NoWindow);
    }

    #[test]
    fn the_second_acquire_should_ask_the_first_window_to_show() {
        let scope = scope("second");
        let Acquired::First(first) = acquire(&scope).unwrap() else {
            panic!("the first acquire should win");
        };

        let second = acquire(&scope).unwrap();

        assert!(matches!(second, Acquired::AlreadyRunning));
        assert!(first.wait_show(Duration::from_secs(5)).unwrap());
        assert!(!first.wait_show(Duration::from_millis(50)).unwrap());
    }

    #[test]
    fn request_show_should_reach_the_listener_and_the_claim_should_end_on_drop() {
        let scope = scope("listen");
        let Acquired::First(window) = acquire(&scope).unwrap() else {
            panic!("the first acquire should win");
        };
        let (tx, rx) = mpsc::channel();
        let listener = window.listen(move || tx.send(()).unwrap()).unwrap();

        let sent = request_show(&scope).unwrap();
        let heard = rx.recv_timeout(Duration::from_secs(5));
        drop(listener);
        drop(window);

        assert_eq!(sent, ShowRequest::Sent);
        assert!(heard.is_ok());
        assert!(!is_window_running(&scope).unwrap());
        assert!(matches!(acquire(&scope).unwrap(), Acquired::First(_)));
    }
}
