//! Private, single-flight protocol between the engine and its dictation child.
//! Each message is one UTF-8 JSON object terminated by an LF byte.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Protocol revision reported before any microphone or model access.
pub const VERSION: u8 = 1;
/// Maximum encoded size of either message, excluding its trailing LF.
pub const MAX_FRAME_BYTES: usize = 65_536;

/// A command never carries text, audio or file names.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Action authorized by the engine.
    pub op: Operation,
}

/// Operations supported on a single session.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// Open the microphone for one press.
    Start,
    /// Close the microphone at the recording limit; retain the phrase for a manual release.
    Seal,
    /// Release the microphone and return editable text.
    Finish,
    /// Discard the current phrase.
    Cancel,
}

/// Classifications that can safely be returned even when a backend error contains private data.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Malformed or oversized request.
    InvalidRequest,
    /// Command is out of sequence.
    InvalidState,
    /// This build lacks a supported capture or recognition backend.
    BackendUnavailable,
    /// The selected model has not been installed.
    ModelMissing,
    /// Unknown model or an unreadable, corrupted or unsupported file.
    InvalidModel,
    /// The installed optional speech detector failed integrity checking or native loading.
    InvalidDetector,
    /// The owner's replacement dictionary could not be loaded.
    DictionaryUnavailable,
    /// The default input device could not be opened.
    MicrophoneUnavailable,
    /// Capturing the phrase failed.
    CaptureFailed,
    /// The local recognizer could not process the phrase.
    RecognitionFailed,
    /// Text, after JSON escaping, cannot fit in one frame.
    ResultTooLarge,
    /// An unexpected internal failure.
    InternalError,
}

/// A single response. Only a successful finish can carry the owner's words.
#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    /// Stdio is ready to receive a command.
    Ready {
        /// Protocol revision.
        version: u8,
    },
    /// The microphone has opened.
    Started {},
    /// The microphone has closed and the phrase is still held.
    Sealed {},
    /// Release completed.
    Finished {
        /// Editable phrase, empty when no speech was recognized.
        text: String,
    },
    /// Audio and any undelivered result have been discarded.
    Cancelled {},
    /// No backend details, paths or owner text cross this boundary.
    Error {
        /// Public cause of failure.
        code: ErrorCode,
    },
}

impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready { version } => f.debug_tuple("Ready").field(version).finish(),
            Self::Started {} => f.write_str("Started"),
            Self::Sealed {} => f.write_str("Sealed"),
            Self::Finished { .. } => f.write_str("Finished"),
            Self::Cancelled {} => f.write_str("Cancelled"),
            Self::Error { code } => f.debug_tuple("Error").field(code).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_reply_reject_extra_fields_and_unknown_operations() {
        for frame in [
            r#"{"op":"start","path":"x"}"#,
            r#"{"op":"start","op":"finish"}"#,
            r#"{"op":"install"}"#,
        ] {
            assert!(serde_json::from_str::<Request>(frame).is_err());
        }
        for frame in [
            r#"{"type":"started","text":"x"}"#,
            r#"{"type":"finished"}"#,
            r#"{"type":"error","code":"other"}"#,
        ] {
            assert!(serde_json::from_str::<Reply>(frame).is_err());
        }
    }

    #[test]
    fn finished_debug_contains_no_owner_text() {
        let reply = Reply::Finished {
            text: "private sample".into(),
        };
        assert_eq!(format!("{reply:?}"), "Finished");
    }
}
