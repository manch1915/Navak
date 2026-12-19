//! Local push-to-talk dictation for Navak.
//!
//! The owner holds a key (or the microphone button), speaks and lets go. The phrase is kept in
//! memory only, converted to 16 kHz mono, trimmed by an energy-based silence detector, handed to a
//! [`Recognizer`] and cleaned up by the [`Replacements`] dictionary. The result is a [`Transcript`]
//! meant to be inserted into the input field: nothing in this crate sends it anywhere.
//!
//! Audio never touches the disk: there is no path parameter anywhere in the processing chain and
//! the sample buffers are zeroed once they are no longer needed.
//!
//! Real backends sit behind features that are off by default: `whisper` (whisper.cpp) and
//! `capture` (microphone through `cpal`). Everything else builds and is tested without them.

mod buffer;
mod capture;
mod dictionary;
mod error;
mod idle;
mod model;
mod pipeline;
mod ptt;
mod recognizer;
mod resample;
mod vad;
pub mod wire;

#[cfg(all(windows, feature = "capture"))]
mod cpal_capture;
#[cfg(feature = "whisper")]
mod whisper_recognizer;

pub use buffer::{MAX_RECORDING_SECS, PcmBuffer};
pub use capture::{Captured, FakeCapture, MicCapture};
pub use dictionary::{Replacement, Replacements, replacements_path};
pub use error::{Result, VoiceError};
pub use idle::{DEFAULT_IDLE_EXIT, IdleTimer};
pub use model::{MODELS, ModelSpec, SILERO, model_path, models_dir};
pub use pipeline::{Pipeline, Transcript};
pub use ptt::{Action, Dictation, Input, Outcome, State, step};
pub use recognizer::{FakeRecognizer, Recognizer};
pub use resample::{TARGET_RATE, to_mono_16k};
pub use vad::{EnergyVad, VadConfig};

#[cfg(all(windows, feature = "capture"))]
pub use cpal_capture::CpalCapture;
#[cfg(feature = "whisper")]
pub use whisper_recognizer::WhisperRecognizer;
