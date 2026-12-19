//! The embedded terminal: a program on a Windows pseudoconsole (ConPTY) inside a job object,
//! its output parsed into a screen with bounded scrollback, snapshots of that screen on
//! request, and change events limited in rate.
//!
//! [`Screen`] is the parser and works anywhere; [`Session`] (Windows only) runs a program on
//! a pseudoconsole and keeps a [`Screen`] of its output.

pub mod screen;
#[cfg(windows)]
pub mod session;

#[cfg(windows)]
pub use navak_win::pty::{Conpty, ConptyVariant};
pub use screen::{
    Color, Cursor, DEFAULT_HISTORY_LINES, Line, MAX_HISTORY_LINES, Run, Screen, Snapshot, Style,
};
#[cfg(windows)]
pub use session::{Session, SessionOptions, TermEvent, default_shell};

/// Why a terminal operation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A Windows call failed: creating the job, the pseudoconsole or the process, or a resize.
    #[error(transparent)]
    Windows(#[from] navak_win::Error),
    /// A session thread could not be started.
    #[error("cannot start a terminal thread: {0}")]
    Thread(#[source] std::io::Error),
    /// The session has ended and takes no more input or resizes.
    #[error("the terminal session has ended")]
    Closed,
    /// The program has not read the input already queued; nothing more is taken until it
    /// does.
    #[error("the terminal's program is not reading its input")]
    Full,
}
