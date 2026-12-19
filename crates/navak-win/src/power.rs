//! Hearing that the computer woke from sleep or hibernation.
//!
//! `PowerRegisterSuspendResumeNotification` with a callback needs no window and no message
//! loop: the system calls the callback on a thread of its own. Only
//! `PBT_APMRESUMEAUTOMATIC` is passed on: the system sends it on every resume, with or
//! without a person at the keyboard, while `PBT_APMRESUMESUSPEND` comes only in addition
//! to it when someone is there. Passing on both would wake the listener twice.

use std::ffi::c_void;
use std::panic::AssertUnwindSafe;

use windows_sys::Win32::System::Power::{
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification,
    PowerUnregisterSuspendResumeNotification,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC};

use crate::Error;

/// What runs on a resume.
type Callback = Box<dyn Fn() + Send + Sync + 'static>;

/// A registration for resume notifications; unregistered when dropped.
pub struct ResumeWatch {
    handle: *mut c_void,
    // Both are read by the system's thread until the registration ends in `drop`, so they
    // live in boxes of their own whose addresses never change.
    _params: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
    _callback: Box<Callback>,
}

// SAFETY: the handle is an opaque registration token the system accepts from any thread,
// and the callback it calls is `Send + Sync`.
unsafe impl Send for ResumeWatch {}
// SAFETY: as above; `&ResumeWatch` gives no access to either.
unsafe impl Sync for ResumeWatch {}

impl std::fmt::Debug for ResumeWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResumeWatch").finish_non_exhaustive()
    }
}

/// Calls `callback` every time the computer resumes from sleep or hibernation, on a thread
/// of the system's: it must return quickly and never block.
///
/// # Errors
/// [`Error::Os`] when the system refuses the registration.
pub fn on_resume(callback: impl Fn() + Send + Sync + 'static) -> Result<ResumeWatch, Error> {
    let callback: Box<Callback> = Box::new(Box::new(callback));
    let context: *const Callback = &*callback;
    let mut params = Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
        Callback: Some(resumed),
        Context: context.cast_mut().cast::<c_void>(),
    });
    let recipient: *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS = &mut *params;
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: `recipient` points to a parameter block that lives in `params` for as long as
    // the registration does (the returned watch keeps it and unregisters before dropping
    // it), and `handle` is a valid place for the registration handle.
    let code = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            recipient.cast::<c_void>(),
            &mut handle,
        )
    };
    if code != 0 {
        return Err(Error::Os {
            api: "PowerRegisterSuspendResumeNotification",
            source: std::io::Error::from_raw_os_error(i32::try_from(code).unwrap_or(i32::MAX)),
        });
    }
    Ok(ResumeWatch {
        handle,
        _params: params,
        _callback: callback,
    })
}

impl Drop for ResumeWatch {
    fn drop(&mut self) {
        // SAFETY: `handle` came from a successful registration and is unregistered once,
        // here; the parameter block and the callback it points to are dropped only after
        // this returns.
        unsafe {
            PowerUnregisterSuspendResumeNotification(self.handle as isize);
        }
    }
}

/// The system's call on a power change.
///
/// # Safety
/// `context` is the `Callback` the registration was made with, alive until it ends.
unsafe extern "system" fn resumed(
    context: *const c_void,
    kind: u32,
    _setting: *const c_void,
) -> u32 {
    if kind == PBT_APMRESUMEAUTOMATIC && !context.is_null() {
        // SAFETY: the context is the boxed callback of the registration (see above).
        let callback = unsafe { &*context.cast::<Callback>() };
        // A panic must not cross into the system's thread.
        let _ = std::panic::catch_unwind(AssertUnwindSafe(callback));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_resume_should_register_and_unregister_without_calling_back() {
        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::clone(&called);
        let watch = on_resume(move || seen.store(true, std::sync::atomic::Ordering::SeqCst));

        assert!(watch.is_ok());
        drop(watch);
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    }
}
