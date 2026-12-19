//! From recorded audio to text for the input field.
//!
//! Nothing in this module takes a path or opens a file: the phrase lives in memory only and is
//! zeroed as soon as the recognizer is done with it.

use crate::capture::Captured;
use crate::dictionary::Replacements;
use crate::error::Result;
use crate::recognizer::Recognizer;
use crate::resample::to_mono_16k;
use crate::vad::EnergyVad;

/// Recognized text, ready to be inserted into the input field.
///
/// It is deliberately just text: the owner reads and edits it before sending. Nothing in this
/// crate can send a message.
#[derive(Clone, PartialEq, Eq)]
pub struct Transcript {
    /// The text with the dictionary applied and edges trimmed.
    pub text: String,
}

impl std::fmt::Debug for Transcript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Transcript")
    }
}

/// The processing chain: resample → silence detection → recognizer → dictionary.
#[derive(Debug, Clone, Default)]
pub struct Pipeline {
    vad: EnergyVad,
    dictionary: Replacements,
}

impl Pipeline {
    /// A chain with the given silence detector and dictionary.
    pub fn new(vad: EnergyVad, dictionary: Replacements) -> Self {
        Self { vad, dictionary }
    }

    /// Swaps the dictionary, for example after the settings file changed.
    pub fn set_dictionary(&mut self, dictionary: Replacements) {
        self.dictionary = dictionary;
    }

    /// Recognizes one phrase. `None` means there was no speech (or nothing was recognized), so
    /// the input field stays as it is.
    ///
    /// # Errors
    /// Format errors from resampling and errors of the recognizer.
    pub fn process(
        &self,
        captured: Captured,
        recognizer: &mut dyn Recognizer,
    ) -> Result<Option<Transcript>> {
        if captured.rate == crate::TARGET_RATE && captured.channels == 1 {
            return self.recognize(&captured.samples, recognizer);
        }
        let samples = to_mono_16k(&captured.samples, captured.rate, captured.channels)?;
        drop(captured);
        let mono = Captured {
            samples,
            rate: crate::TARGET_RATE,
            channels: 1,
        };
        self.recognize(&mono.samples, recognizer)
    }

    fn recognize(
        &self,
        mono: &[f32],
        recognizer: &mut dyn Recognizer,
    ) -> Result<Option<Transcript>> {
        let Some(range) = self.vad.speech_range(mono) else {
            return Ok(None);
        };
        let heard = recognizer.transcribe(&mono[range], &self.dictionary.prompt())?;
        let text = self.dictionary.apply(heard.trim());
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        Ok(Some(Transcript {
            text: text.to_owned(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictionary::Replacement;
    use crate::error::VoiceError;
    use crate::recognizer::FakeRecognizer;
    use std::f32::consts::PI;

    fn phrase(rate: u32, channels: u16) -> Captured {
        let mut samples = vec![0.0; rate as usize * channels as usize / 2];
        for i in 0..rate as usize {
            let s = (2.0 * PI * 200.0 * i as f32 / rate as f32).sin() * 0.3;
            for _ in 0..channels {
                samples.push(s);
            }
        }
        samples.extend(vec![0.0; rate as usize * channels as usize / 2]);
        Captured {
            samples,
            rate,
            channels,
        }
    }

    fn pipeline() -> Pipeline {
        Pipeline::new(
            EnergyVad::default(),
            Replacements::new(vec![Replacement {
                from: "навак".into(),
                to: "Navak".into(),
                case_sensitive: false,
            }]),
        )
    }

    #[test]
    fn transcript_debug_hides_the_owners_words() {
        let transcript = Transcript {
            text: "synthetic phrase".into(),
        };
        assert_eq!(format!("{transcript:?}"), "Transcript");
    }

    #[test]
    fn speech_goes_through_recognizer_and_dictionary() {
        let mut rec = FakeRecognizer::always("  открой навак ");
        let t = pipeline().process(phrase(48_000, 2), &mut rec).unwrap();
        assert_eq!(t.unwrap().text, "открой Navak");
        assert_eq!(rec.last_prompt.as_deref(), Some("Navak"));
        // The recognizer got 16 kHz audio trimmed to speech: 1 s of tone + 2 × 200 ms padding.
        let n = rec.calls[0];
        assert!((n as i64 - 22_400).abs() <= 960, "{n} samples");
    }

    #[test]
    fn silence_never_reaches_the_recognizer() {
        let mut rec = FakeRecognizer::always("галлюцинация");
        let silent = Captured {
            samples: vec![0.0; 48_000],
            rate: 48_000,
            channels: 1,
        };
        assert_eq!(pipeline().process(silent, &mut rec).unwrap(), None);
        assert!(rec.calls.is_empty());
    }

    #[test]
    fn empty_recognition_is_none() {
        let mut rec = FakeRecognizer::always("   ");
        assert_eq!(
            pipeline().process(phrase(16_000, 1), &mut rec).unwrap(),
            None
        );
    }

    #[test]
    fn recognizer_error_is_returned() {
        let mut rec = FakeRecognizer::default();
        rec.push_reply(Err(VoiceError::Recognizer("boom".into())));
        let err = pipeline().process(phrase(16_000, 1), &mut rec).unwrap_err();
        assert!(matches!(err, VoiceError::Recognizer(_)));
    }

    #[test]
    fn bad_format_is_an_error() {
        let mut rec = FakeRecognizer::always("x");
        let bad = Captured {
            samples: vec![0.1; 10],
            rate: 0,
            channels: 1,
        };
        assert!(matches!(
            pipeline().process(bad, &mut rec),
            Err(VoiceError::Format { .. })
        ));
    }
}
