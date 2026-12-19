//! Thin safe wrappers over the Windows APIs Navak needs.
//!
//! This is the only crate in the workspace allowed to use `unsafe`. Everything Windows-specific
//! sits behind `cfg(windows)`. The Unix desktop window and Linux agent pre-exec hook
//! also use this boundary.

#[cfg(windows)]
pub mod appearance;
#[cfg(all(windows, feature = "approved-window-capture"))]
pub mod approved_capture;
#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod console;
#[cfg(windows)]
pub mod credential;
#[cfg(target_os = "macos")]
pub mod darwin_file_access;
#[cfg(windows)]
pub mod desktop_window;
#[cfg(windows)]
pub mod detach;
#[cfg(windows)]
pub mod file_access;
#[cfg(windows)]
pub mod file_access_copy;
#[cfg(windows)]
pub mod file_links;
#[cfg(windows)]
pub mod file_proof;
#[cfg(windows)]
pub mod file_rename;
#[cfg(windows)]
pub mod file_transaction;
pub mod heap;
#[cfg(windows)]
pub mod job;
#[cfg(windows)]
pub mod junction;
#[cfg(target_os = "linux")]
pub mod linux_owner;
#[cfg(windows)]
pub mod message_loop;
#[cfg(windows)]
pub mod notify_icon;
#[cfg(windows)]
pub mod offline_tls;
#[cfg(windows)]
pub mod pipe_owner;
#[cfg(windows)]
pub mod pipe_peer;
#[cfg(windows)]
pub mod power;
#[cfg(windows)]
pub mod preview_host;
#[cfg(windows)]
pub mod process;
#[cfg(windows)]
pub mod pty;
#[cfg(windows)]
pub mod single_instance;
#[cfg(windows)]
pub mod socket;
#[cfg_attr(not(windows), path = "spawn/portable.rs")]
pub mod spawn;
#[cfg(windows)]
pub mod suspend;
#[cfg(windows)]
pub mod taskbar;
#[cfg(all(
    feature = "unix-desktop-window",
    any(target_os = "linux", target_os = "macos")
))]
pub mod unix_window;
#[cfg(windows)]
pub mod user_env;
#[cfg(windows)]
pub mod webview_policy;
#[cfg(windows)]
pub mod webview_runtime;
#[cfg(windows)]
pub mod window;

#[cfg(windows)]
mod handle;

#[cfg(windows)]
pub use credential::Secret;
#[cfg(windows)]
pub use detach::spawn_detached;
#[cfg(windows)]
pub use job::{Job, JobAccounting};
#[cfg(windows)]
pub use suspend::{CREATE_NO_WINDOW, CREATE_SUSPENDED, resume_process};

/// Failure of a Windows API call made by this crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A Win32 function returned failure; `source` is the OS error it reported.
    #[error("{api} failed: {source}")]
    Os {
        /// Name of the Win32 function that failed, e.g. `"CreateJobObjectW"`.
        api: &'static str,
        /// The OS error reported by `GetLastError` or returned by the function.
        #[source]
        source: std::io::Error,
    },
    /// No running process with this id has any thread that could be resumed.
    #[error("process {pid} has no thread that could be resumed")]
    NoThreads {
        /// The process id that was asked for.
        pid: u32,
    },
    /// An argument was rejected before any Win32 call was made.
    #[error("invalid argument: {reason}")]
    InvalidArgument {
        /// Why the argument was rejected.
        reason: &'static str,
    },
    /// A secret is larger than the credential store accepts.
    #[error("secret is {len} bytes, the credential store accepts at most {max}")]
    SecretTooLarge {
        /// Size of the rejected secret in bytes.
        len: usize,
        /// Largest size the store accepts, in bytes.
        max: usize,
    },
}

impl Error {
    /// Captures the calling thread's last OS error for `api`.
    ///
    /// Must be called right after the failing call, before anything else can overwrite
    /// the thread's last-error value.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn last_os_error(api: &'static str) -> Self {
        Self::Os {
            api,
            source: std::io::Error::last_os_error(),
        }
    }

    /// Wraps an error code returned directly by `api`, as the registry functions do instead of
    /// setting the thread's last error.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn from_code(api: &'static str, code: u32) -> Self {
        Self::Os {
            api,
            // Win32 error codes are small positive values; the cast only reinterprets the type
            // `from_raw_os_error` expects.
            source: std::io::Error::from_raw_os_error(code as i32),
        }
    }
}
