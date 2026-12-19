//! Errors of the dictation chain.

use std::path::PathBuf;

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, VoiceError>;

/// What can go wrong between pressing the key and getting text back.
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    /// The microphone could not be opened or stopped.
    #[error("microphone: {0}")]
    Capture(String),
    /// The recognizer failed on a phrase.
    #[error("recognizer: {0}")]
    Recognizer(String),
    /// The audio format cannot be converted (zero rate or zero channels).
    #[error("unsupported audio format: {rate} Hz, {channels} channels")]
    Format {
        /// Sample rate reported by the device.
        rate: u32,
        /// Channel count reported by the device.
        channels: u16,
    },
    /// The replacement dictionary could not be read.
    #[error("cannot read {path}: {source}")]
    DictionaryRead {
        /// File that failed.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The replacement dictionary is not valid TOML or has an invalid rule.
    #[error("invalid dictionary {path}: {message}")]
    DictionaryParse {
        /// File that failed.
        path: PathBuf,
        /// Parser message (contains no audio and no transcript).
        message: String,
    },
}
