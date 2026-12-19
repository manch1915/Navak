//! A simple silence detector based on frame energy.
//!
//! It only trims silence at the edges and rejects phrases with no speech at all, so whisper does
//! not "hear" words in a silent buffer. A model-based detector (Silero) can replace it later
//! behind the same call; see WIRING.md.

use crate::resample::TARGET_RATE;

/// Tuning of [`EnergyVad`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadConfig {
    /// Frame length in milliseconds.
    pub frame_ms: u32,
    /// A frame with RMS level above this (in dBFS) counts as speech.
    pub threshold_dbfs: f32,
    /// Speech shorter than this in total is treated as a click or a cough, not a phrase.
    pub min_speech_ms: u32,
    /// Audio kept before the first and after the last speech frame, so word edges are not clipped.
    pub padding_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            frame_ms: 30,
            threshold_dbfs: -45.0,
            min_speech_ms: 150,
            padding_ms: 200,
        }
    }
}

/// Energy-based voice activity detector for 16 kHz mono audio.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnergyVad {
    config: VadConfig,
}

impl EnergyVad {
    /// A detector with the given tuning.
    pub fn new(config: VadConfig) -> Self {
        Self { config }
    }

    /// The range of `samples` that holds speech, padded on both sides,
    /// or `None` when there is not enough speech to be worth recognizing.
    pub fn speech_range(&self, samples: &[f32]) -> Option<std::ops::Range<usize>> {
        let frame = ms_to_samples(self.config.frame_ms).max(1);
        let threshold = db_to_amplitude(self.config.threshold_dbfs);
        let mut first = None;
        let mut last = 0;
        let mut speech_frames = 0usize;
        for (i, chunk) in samples.chunks(frame).enumerate() {
            if rms(chunk) > threshold {
                first.get_or_insert(i);
                last = i;
                speech_frames += 1;
            }
        }
        let first = first?;
        if speech_frames * frame < ms_to_samples(self.config.min_speech_ms) {
            return None;
        }
        let pad = ms_to_samples(self.config.padding_ms);
        let start = (first * frame).saturating_sub(pad);
        let end = ((last + 1) * frame + pad).min(samples.len());
        Some(start..end)
    }
}

fn ms_to_samples(ms: u32) -> usize {
    (u64::from(ms) * u64::from(TARGET_RATE) / 1000) as usize
}

fn db_to_amplitude(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn rms(chunk: &[f32]) -> f32 {
    if chunk.is_empty() {
        return 0.0;
    }
    (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn tone(secs: f32, amp: f32) -> Vec<f32> {
        let n = (TARGET_RATE as f32 * secs) as usize;
        (0..n)
            .map(|i| (2.0 * PI * 220.0 * i as f32 / TARGET_RATE as f32).sin() * amp)
            .collect()
    }

    fn silence(secs: f32) -> Vec<f32> {
        vec![0.0; (TARGET_RATE as f32 * secs) as usize]
    }

    #[test]
    fn pure_silence_has_no_speech() {
        assert_eq!(EnergyVad::default().speech_range(&silence(2.0)), None);
    }

    #[test]
    fn faint_noise_has_no_speech() {
        // About -66 dBFS, well under the threshold.
        let noise: Vec<f32> = (0..32_000)
            .map(|i| if i % 2 == 0 { 0.0005 } else { -0.0005 })
            .collect();
        assert_eq!(EnergyVad::default().speech_range(&noise), None);
    }

    #[test]
    fn short_click_is_not_a_phrase() {
        let mut s = silence(1.0);
        s.extend(tone(0.05, 0.5));
        s.extend(silence(1.0));
        assert_eq!(EnergyVad::default().speech_range(&s), None);
    }

    #[test]
    fn speech_is_trimmed_with_padding() {
        let mut s = silence(1.0);
        s.extend(tone(1.0, 0.3));
        s.extend(silence(1.0));
        let r = EnergyVad::default().speech_range(&s).unwrap();
        let pad = 3_200; // 200 ms
        // Edges land on frame boundaries (480 samples), so allow one frame of slack.
        assert!(
            (r.start as i64 - (16_000 - pad) as i64).abs() <= 480,
            "{r:?}"
        );
        assert!((r.end as i64 - (32_000 + pad) as i64).abs() <= 480, "{r:?}");
    }

    #[test]
    fn padding_never_leaves_the_buffer() {
        let s = tone(0.5, 0.3);
        let r = EnergyVad::default().speech_range(&s).unwrap();
        assert_eq!(r, 0..s.len());
    }
}
