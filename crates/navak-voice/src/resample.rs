//! Conversion of whatever the device gives to the 16 kHz mono that whisper expects.

use crate::error::{Result, VoiceError};

/// Sample rate of the recognizer input.
pub const TARGET_RATE: u32 = 16_000;

/// Mixes interleaved `channels` down to mono and resamples from `rate` to [`TARGET_RATE`].
///
/// Downsampling averages the input samples that fall into each output step (a box filter),
/// which removes most of what would otherwise fold back below 8 kHz; speech carries little
/// energy up there, so this is enough and keeps the conversion allocation-light and dependency-free.
///
/// # Errors
/// [`VoiceError::Format`] when `rate` or `channels` is zero.
pub fn to_mono_16k(interleaved: &[f32], rate: u32, channels: u16) -> Result<Vec<f32>> {
    if rate == 0 || channels == 0 {
        return Err(VoiceError::Format { rate, channels });
    }
    let channels = usize::from(channels);
    let frames = interleaved.len() / channels;
    if frames == 0 {
        return Ok(Vec::new());
    }
    if rate == TARGET_RATE && channels == 1 {
        return Ok(interleaved.to_vec());
    }
    // Mix directly from the recording. Only the returned 16 kHz buffer holds a copy of speech.
    let mono = |frame: usize| {
        if channels == 1 {
            return interleaved[frame];
        }
        let start = frame * channels;
        interleaved[start..start + channels].iter().sum::<f32>() / channels as f32
    };
    if rate == TARGET_RATE {
        return Ok((0..frames).map(mono).collect());
    }
    let ratio = f64::from(rate) / f64::from(TARGET_RATE);
    let out_len = ((frames as f64) / ratio).floor() as usize;
    let last = frames - 1;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let center = i as f64 * ratio;
        let sample = if ratio > 1.0 {
            // Average the input span this output sample stands for.
            let start = center.floor() as usize;
            let end = ((center + ratio).floor() as usize).clamp(start + 1, frames);
            (start..end).map(mono).sum::<f32>() / (end - start) as f32
        } else {
            let idx = center.floor() as usize;
            let frac = (center - idx as f64) as f32;
            let a = mono(idx.min(last));
            let b = mono((idx + 1).min(last));
            a + (b - a) * frac
        };
        out.push(sample);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn sine(freq: f32, rate: u32, secs: f32, channels: u16) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        let mut v = Vec::with_capacity(n * channels as usize);
        for i in 0..n {
            let s = (2.0 * PI * freq * i as f32 / rate as f32).sin() * 0.5;
            for _ in 0..channels {
                v.push(s);
            }
        }
        v
    }

    /// Frequency estimated from upward zero crossings.
    fn estimate_freq(samples: &[f32], rate: u32) -> f32 {
        let crossings = samples
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        crossings as f32 * rate as f32 / samples.len() as f32
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0_f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn sine_48k_stereo_keeps_pitch_length_and_level() {
        let input = sine(440.0, 48_000, 1.0, 2);
        let out = to_mono_16k(&input, 48_000, 2).unwrap();
        assert_eq!(out.len(), 16_000);
        let f = estimate_freq(&out, TARGET_RATE);
        assert!((f - 440.0).abs() < 5.0, "estimated {f} Hz");
        let p = peak(&out);
        assert!((0.47..=0.5).contains(&p), "peak {p}");
    }

    #[test]
    fn sine_44_1k_mono_keeps_pitch() {
        let input = sine(1000.0, 44_100, 2.0, 1);
        let out = to_mono_16k(&input, 44_100, 1).unwrap();
        assert!((out.len() as i64 - 32_000).abs() <= 1, "len {}", out.len());
        let f = estimate_freq(&out, TARGET_RATE);
        assert!((f - 1000.0).abs() < 5.0, "estimated {f} Hz");
    }

    #[test]
    fn sine_8k_upsamples() {
        let input = sine(300.0, 8_000, 1.0, 1);
        let out = to_mono_16k(&input, 8_000, 1).unwrap();
        assert_eq!(out.len(), 16_000);
        let f = estimate_freq(&out, TARGET_RATE);
        assert!((f - 300.0).abs() < 5.0, "estimated {f} Hz");
    }

    #[test]
    fn sixteen_k_mono_passes_through() {
        let input = sine(200.0, 16_000, 0.5, 1);
        assert_eq!(to_mono_16k(&input, 16_000, 1).unwrap(), input);
    }

    #[test]
    fn downmix_averages_channels() {
        let out = to_mono_16k(&[1.0, 0.0, 0.5, 0.5], 16_000, 2).unwrap();
        assert_eq!(out, vec![0.5, 0.5]);
    }

    #[test]
    fn opposite_channels_cancel() {
        let mut input = Vec::new();
        for s in sine(440.0, 48_000, 0.1, 1) {
            input.push(s);
            input.push(-s);
        }
        let out = to_mono_16k(&input, 48_000, 2).unwrap();
        assert!(peak(&out) < 1e-6);
    }

    #[test]
    fn zero_rate_or_channels_is_an_error() {
        assert!(matches!(
            to_mono_16k(&[0.0], 0, 1),
            Err(VoiceError::Format { .. })
        ));
        assert!(matches!(
            to_mono_16k(&[0.0], 48_000, 0),
            Err(VoiceError::Format { .. })
        ));
    }

    #[test]
    fn empty_input_gives_empty_output() {
        assert!(to_mono_16k(&[], 48_000, 2).unwrap().is_empty());
    }
}
