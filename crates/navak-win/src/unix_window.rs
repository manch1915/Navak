//! Safe controller interface for the GTK and AppKit event loops in `navak-desktop-ui`.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::ExitCode;
use std::ptr;

/// All callbacks run on the operating system's main thread.
pub trait WindowHandler {
    /// Start a turn in the selected project.
    fn send(&mut self, folder: &Path, prompt: &str) -> Result<(), String>;
    /// Take the completed response or error, if one is ready.
    fn poll(&mut self) -> Option<Result<String, String>>;
    /// Stop the current turn and forget the conversation.
    fn reset(&mut self);
    /// Stop the current turn.
    fn stop(&mut self);
}

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn WindowHandler>>> = const { RefCell::new(None) };
}

unsafe extern "C" {
    fn navak_window_main(smoke: c_int) -> c_int;
}

#[cfg(target_os = "linux")]
fn on_main_thread() -> bool {
    // SAFETY: these calls read the caller's kernel thread and process IDs.
    unsafe { libc::gettid() == libc::getpid() }
}

#[cfg(target_os = "macos")]
fn on_main_thread() -> bool {
    // SAFETY: pthread_main_np has no arguments and reports the caller's thread.
    unsafe { libc::pthread_main_np() != 0 }
}

/// Run the native window with an owned controller. Calls from a background thread
/// or from inside an existing window return failure.
///
/// The desktop binary supplies `navak_window_main`. Keeping this call generic lets
/// other users of this crate link without the window's native library.
pub fn run<H: WindowHandler + 'static>(handler: H, smoke: bool) -> ExitCode {
    if !on_main_thread() {
        return ExitCode::FAILURE;
    }
    let installed = HANDLER.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return false;
        };
        if slot.is_some() {
            return false;
        }
        *slot = Some(Box::new(handler));
        true
    });
    if !installed {
        return ExitCode::FAILURE;
    }
    // SAFETY: the bundled window.h entry runs synchronously on the main thread.
    // Its callbacks can access the owned controller until the event loop returns.
    let code = unsafe { navak_window_main(i32::from(smoke)) };
    if let Some(mut handler) = HANDLER.take() {
        handler.reset();
    }
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn with_handler<R>(f: impl FnOnce(&mut dyn WindowHandler) -> R) -> Option<R> {
    HANDLER.with(|slot| {
        let mut slot = slot.try_borrow_mut().ok()?;
        Some(f(slot.as_deref_mut()?))
    })
}

fn text(value: String) -> *mut c_char {
    CString::new(value.replace('\0', "�")).map_or(ptr::null_mut(), CString::into_raw)
}

#[unsafe(no_mangle)]
extern "C" fn navak_compose(folder: *const c_char, message: *const c_char) -> *mut c_char {
    if folder.is_null() || message.is_null() {
        return text("Choose a project and enter a message.".into());
    }
    // SAFETY: both native call sites pass non-null NUL-terminated strings valid during this call.
    let (folder, message) = unsafe { (CStr::from_ptr(folder), CStr::from_ptr(message)) };
    let path = Path::new(std::ffi::OsStr::from_bytes(folder.to_bytes()));
    let Ok(prompt) = message.to_str() else {
        return text("The message must be valid UTF-8.".into());
    };
    match with_handler(|handler| handler.send(path, prompt)) {
        Some(Ok(())) => ptr::null_mut(),
        Some(Err(error)) => text(error),
        None => text("The window controller is unavailable.".into()),
    }
}

#[unsafe(no_mangle)]
extern "C" fn navak_receive(success: *mut c_int) -> *mut c_char {
    if success.is_null() {
        return ptr::null_mut();
    }
    let Some(result) = with_handler(|handler| handler.poll()).flatten() else {
        return ptr::null_mut();
    };
    // SAFETY: native callers provide a writable int on their stack.
    unsafe { *success = i32::from(result.is_ok()) };
    text(result.unwrap_or_else(|e| e))
}

#[unsafe(no_mangle)]
extern "C" fn navak_clear() {
    with_handler(|handler| handler.reset());
}

#[unsafe(no_mangle)]
extern "C" fn navak_interrupt() {
    with_handler(|handler| handler.stop());
}

#[unsafe(no_mangle)]
extern "C" fn navak_release_text(value: *mut c_char) {
    if !value.is_null() {
        // SAFETY: native callers release each string returned by text() once.
        drop(unsafe { CString::from_raw(value) });
    }
}
