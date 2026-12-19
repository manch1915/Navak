//! The error type for locating and checking agent CLIs.

use std::path::PathBuf;

/// Convenience alias for results produced by this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong while finding, probing or driving an agent CLI.
///
/// Parsing the event stream has its own error, [`crate::claude::parse::ParseError`],
/// because a bad line is a per-line condition, not a failure of the adapter.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The path configured by the user does not point at a file.
    #[error("configured executable {} does not exist", .0.display())]
    ExplicitPathMissing(PathBuf),

    /// No executable was found in any known location.
    #[error("{program} executable not found; looked in {} places", searched.len())]
    NotFound {
        /// Program that was looked for.
        program: &'static str,
        /// Every candidate path that was checked, in order.
        searched: Vec<PathBuf>,
    },

    /// The executable could not be started.
    #[error("could not run {}: {source}", program.display())]
    Spawn {
        /// Executable that was started.
        program: PathBuf,
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },

    /// The executable ran but reported failure.
    // Deliberately without stderr: some subcommands print account details there.
    #[error("`{command}` exited with {status}")]
    CommandFailed {
        /// The subcommand, e.g. `claude --version`.
        command: String,
        /// Exit status as printed by the OS.
        status: String,
    },

    /// `--version` printed something that does not start with a version number.
    #[error("unrecognised version output: {0:?}")]
    VersionOutput(String),

    /// `auth status` did not print the expected JSON.
    #[error("unrecognised auth status output: {0}")]
    AuthStatusOutput(#[source] serde_json::Error),

    /// The spawn options contradict each other, e.g. a fork without a session to resume.
    #[error("invalid spawn options: {0}")]
    InvalidOptions(&'static str),

    /// The permission mode is not one the agent has; it is refused rather
    /// than replaced by another.
    #[error("unknown permission mode {0:?}")]
    UnknownMode(String),

    /// The child process could not be put into its job object, so its lifetime
    /// could not be tied to Navak; the process was killed instead.
    #[cfg(windows)]
    #[error("could not attach the agent process to a job object: {0}")]
    Job(#[source] navak_win::Error),
    #[cfg(target_os = "linux")]
    /// The owned process group could not be signalled.
    #[error("could not control the agent process group: {0}")]
    Job(#[source] std::io::Error),

    /// A message could not be serialized for the agent's stdin.
    #[error("could not encode a message for the agent: {0}")]
    Encode(#[source] serde_json::Error),

    /// Writing to the agent's stdin failed, usually because it exited.
    #[error("could not write to the agent's stdin: {0}")]
    Stdin(#[source] std::io::Error),

    /// The session's stdin is already closed; no more messages can be sent.
    #[error("the agent session is closed")]
    SessionClosed,

    /// The agent refused a control request (a model or mode change), with
    /// its own words.
    #[error("the agent refused the request: {0}")]
    Control(String),

    /// The agent did not answer a control request in time.
    #[error("the agent did not answer the request in time")]
    ControlTimeout,

    /// The agent cannot do this at all.
    #[error("the agent cannot do this: {0}")]
    Unsupported(&'static str),

    /// An answer to a request of the agent cannot be sent as given.
    #[error(transparent)]
    Answer(#[from] crate::claude::answer::AnswerError),

    /// The agent answered a request with an error (JSON-RPC agents such as
    /// Codex). Only the code is shown: the agent's words may quote paths or
    /// text it was given; they are kept in `message`, cut to a bound.
    #[error("the agent refused the request (code {code})")]
    Rpc {
        /// JSON-RPC error code.
        code: i64,
        /// The agent's explanation.
        message: String,
    },

    /// The line was handed to the agent's stdin but its writing did not
    /// finish in time: the agent may or may not have received it.
    #[error("the agent may not have received the message")]
    WriteUncertain,

    /// The agent's answer was a line longer than Navak reads.
    #[error("the agent's answer was too long to read ({0} bytes)")]
    LineTooLong(usize),

    /// An answer to a Codex approval request was not sent: no such request
    /// is open, or the answer does not fit it.
    #[error(transparent)]
    CodexAnswer(#[from] crate::codex::AnswerRefused),

    /// An answer to an ACP permission request was not sent: no such
    /// request is open, or the answer does not fit it.
    #[error(transparent)]
    AcpAnswer(crate::acp::AnswerRefused),

    /// Codex's Windows sandbox is not set up, so a session whose mode runs
    /// commands in it cannot start. Navak does not set it up itself.
    #[error(
        "Codex's Windows sandbox is not set up (status {0}); run `codex` once in a terminal and finish its sandbox setup, or use the full-access mode"
    )]
    SandboxNotReady(String),
    /// A Responses launch uses its own Codex profile and needs its sandbox there.
    #[error(
        "Codex's Windows sandbox is not set up (status {0}) in the isolated profile for this Responses provider. Prepare the Windows sandbox for that profile before retrying the session."
    )]
    ResponsesSandboxNotReady(&'static str),

    /// A message meant for the running turn was not taken in: the turn
    /// ended, or another one runs. Nothing of the message reached the agent,
    /// so it can go again as a turn of its own.
    #[error("the turn the message was meant for is no longer running")]
    SteerRefused,

    /// Waiting for the agent process to exit failed.
    #[error("could not wait for the agent process: {0}")]
    Wait(#[source] std::io::Error),

    /// A launch on a provider of the user's own was refused: its pinned settings
    /// would not hold. The text never carries the key.
    #[error(transparent)]
    Provider(#[from] crate::claude::provider_env::EndpointError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::model::FailureCode;

    // A session's failure code is read from the text of these errors; a
    // change of their words must fail here, not silently lose the code.
    #[test]
    fn the_words_of_errors_with_a_code_should_give_that_code() {
        let codes: Vec<_> = [
            Error::SandboxNotReady("notConfigured".to_owned()),
            Error::ResponsesSandboxNotReady("notConfigured"),
            Error::NotFound {
                program: "codex",
                searched: vec![PathBuf::from("a")],
            },
            Error::ExplicitPathMissing(PathBuf::from(r"C:\nope\claude.exe")),
            Error::SessionClosed,
        ]
        .iter()
        .map(|err| FailureCode::of_last_error(Some(&err.to_string())))
        .collect();

        assert_eq!(
            codes,
            [
                Some(FailureCode::CodexSandboxNotReady),
                Some(FailureCode::CodexSandboxNotReady),
                Some(FailureCode::AgentNotFound),
                Some(FailureCode::AgentNotFound),
                None
            ]
        );
    }
}
