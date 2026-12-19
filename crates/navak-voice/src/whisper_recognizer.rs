//! Recognition with whisper.cpp through `whisper-rs`.
//!
//! Uses the whisper-rs 0.16 API. Building this backend also requires the Windows native
//! dependencies described in WIRING.md.

use std::path::Path;

use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperVadContext,
    WhisperVadContextParams, WhisperVadParams,
};

use crate::error::{Result, VoiceError};
use crate::recognizer::Recognizer;

/// whisper.cpp with a model loaded once at process start and kept until the process exits.
pub struct WhisperRecognizer {
    ctx: WhisperContext,
    language: Option<String>,
    threads: i32,
    detector: Option<WhisperVadContext>,
}

fn rec_err(e: impl std::fmt::Display) -> VoiceError {
    VoiceError::Recognizer(e.to_string())
}

impl WhisperRecognizer {
    /// Loads the model at `model`. `language` is an ISO code such as `"ru"`, or `None` to detect
    /// it per phrase (unreliable on short phrases, so settings default to `"ru"`).
    ///
    /// # Errors
    /// [`VoiceError::Recognizer`] when the model cannot be loaded.
    pub fn load(model: &Path, language: Option<&str>) -> Result<Self> {
        let path = model
            .to_str()
            .ok_or_else(|| VoiceError::Recognizer("model path is not valid UTF-8".into()))?;
        let ctx = WhisperContext::new_with_params(path, WhisperContextParameters::default())
            .map_err(rec_err)?;
        Ok(Self::new(ctx, language))
    }

    /// Loads an already verified model without reopening a mutable path.
    ///
    /// # Errors
    /// [`VoiceError::Recognizer`] when the supplied model cannot be loaded.
    pub fn from_buffer(model: &[u8], language: Option<&str>) -> Result<Self> {
        let ctx =
            WhisperContext::new_from_buffer_with_params(model, WhisperContextParameters::default())
                .map_err(rec_err)?;
        Ok(Self::new(ctx, language))
    }

    fn new(ctx: WhisperContext, language: Option<&str>) -> Self {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(8) as i32)
            .unwrap_or(4);
        Self {
            ctx,
            language: language.map(|l| l.replace('\0', "")),
            threads,
            detector: None,
        }
    }

    /// Whether recognition currently includes the loaded Silero speech detector.
    #[must_use]
    pub fn has_detector(&self) -> bool {
        self.detector.is_some()
    }

    /// Loads a standalone Silero context. The caller must hold the verified path stable
    /// through this call; whisper.cpp loads the weights synchronously.
    ///
    /// # Errors
    /// [`VoiceError::Recognizer`] if the path or model cannot be read by whisper.cpp.
    pub fn load_detector(&mut self, path: &Path) -> Result<()> {
        let path = path
            .to_str()
            .filter(|p| !p.contains('\0'))
            .ok_or_else(|| rec_err("invalid detector path"))?;
        let mut params = WhisperVadContextParams::default();
        params.set_n_threads(self.threads);
        self.detector = Some(WhisperVadContext::new(path, params).map_err(rec_err)?);
        Ok(())
    }
}

impl Recognizer for WhisperRecognizer {
    fn transcribe(&mut self, samples: &[f32], prompt: &str) -> Result<String> {
        if let Some(detector) = &mut self.detector {
            let segments = detector
                .segments_from_samples(WhisperVadParams::default(), samples)
                .map_err(rec_err)?;
            if segments.num_segments() == 0 {
                return Ok(String::new());
            }
        }
        let mut state = self.ctx.create_state().map_err(rec_err)?;
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(self.threads);
        params.set_language(self.language.as_deref());
        // `set_initial_prompt` panics on a NUL byte; the dictionary strips them, this is a guard.
        let prompt = prompt.replace('\0', "");
        if !prompt.is_empty() {
            params.set_initial_prompt(&prompt);
        }
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        // One phrase is one context: do not carry text between presses.
        params.set_no_context(true);
        state.full(params, samples).map_err(rec_err)?;
        let mut text = String::new();
        for segment in state.as_iter() {
            text.push_str(segment.to_str().map_err(rec_err)?);
        }
        Ok(text.trim().to_owned())
    }
}
