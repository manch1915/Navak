//! Local dictation from the authenticated desktop window (protocol 1.55).
use std::fmt;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub(crate) const SINCE_MINOR: u32 = 55;

/// A recording belongs to a single open desktop connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DictationRequest {
    /// Open the selected local model and begin recording.
    Start {
        /// Increasing identifier allocated by the requesting window.
        take: NonZeroU64,
        /// Entry selected in local voice settings.
        model: DictationModel,
    },
    /// Stop recording and return the result to the requesting window.
    Finish {
        /// The recording to transcribe.
        take: NonZeroU64,
    },
    /// Discard this take, including any pending transcription.
    Cancel {
        /// The recording or transcription to discard.
        take: NonZeroU64,
    },
}

/// Installed recognition model from the catalog in Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DictationModel {
    /// Quantized Base model.
    #[serde(rename = "base-q5_1")]
    Base,
    /// Quantized Small model.
    #[serde(rename = "small-q5_1")]
    Small,
}

impl DictationModel {
    /// Identifier in the local model catalog.
    pub fn id(self) -> &'static str {
        match self {
            Self::Base => "base-q5_1",
            Self::Small => "small-q5_1",
        }
    }
}

/// Expected outcomes that the desktop displays without exposing backend error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationProblem {
    /// Another take already owns the local microphone.
    Busy,
    /// The local recognition program could not start.
    BackendUnavailable,
    /// The selected model is absent or failed its integrity check.
    ModelUnavailable,
    /// The installed speech detector failed its integrity check or could not be opened.
    DetectorUnavailable,
    /// The capture device could not be opened.
    MicrophoneUnavailable,
    /// The replacement dictionary could not be read.
    DictionaryUnavailable,
    /// The take could not be completed.
    Failed,
}

/// A transcript is delivered only to the window's current recording.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum DictationReply {
    /// Capture has started.
    Recording,
    /// Recognition completed for this take.
    Finished {
        /// Text to insert at the caret. An empty string indicates silence.
        text: String,
    },
    /// The take has ended without returning a phrase.
    Cancelled,
    /// The window can display the corresponding localized recovery message.
    Unavailable {
        /// A bounded failure category.
        reason: DictationProblem,
    },
}

impl fmt::Debug for DictationReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Recording => f.write_str("Recording"),
            Self::Finished { text } => f
                .debug_struct("Finished")
                .field("bytes", &text.len())
                .finish(),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Unavailable { reason } => f.debug_tuple("Unavailable").field(reason).finish(),
        }
    }
}
