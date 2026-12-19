//! Microphone capture through `cpal` (WASAPI on Windows).

use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SampleRate, SizedSample, SupportedStreamConfig};

use crate::buffer::MAX_RECORDING_SECS;
use crate::capture::{Captured, MicCapture};
use crate::error::{Result, VoiceError};
use crate::resample::TARGET_RATE;

// A device can advertise many channels or a very high sample rate. Bound the allocation
// before opening the stream, including on 32-bit hosts.
const MAX_CAPTURE_BYTES: u64 = 64 * 1024 * 1024;

fn sample_limit(rate: u32, channels: u16) -> Result<usize> {
    let count = u64::from(rate) * u64::from(channels) * u64::from(MAX_RECORDING_SECS);
    if count == 0 || count > MAX_CAPTURE_BYTES / size_of::<f32>() as u64 {
        return Err(VoiceError::Format { rate, channels });
    }
    Ok(count as usize)
}

fn supported_format(format: SampleFormat) -> bool {
    matches!(format, SampleFormat::F32 | SampleFormat::I16)
}

fn fallback_config(
    ranges: impl Iterator<Item = cpal::SupportedStreamConfigRange>,
) -> Option<SupportedStreamConfig> {
    ranges
        .filter(|r| supported_format(r.sample_format()))
        .filter_map(|r| {
            let rate = r.min_sample_rate().0.max(TARGET_RATE);
            (rate <= r.max_sample_rate().0.min(48_000) && sample_limit(rate, r.channels()).is_ok())
                .then(|| r.with_sample_rate(SampleRate(rate)))
        })
        .min_by_key(|c| (c.channels() > 2, c.sample_rate().0, c.channels()))
}

fn input_config(device: &cpal::Device) -> Result<SupportedStreamConfig> {
    if let Ok(config) = device.default_input_config()
        && supported_format(config.sample_format())
        && sample_limit(config.sample_rate().0, config.channels()).is_ok()
    {
        return Ok(config);
    }
    fallback_config(device.supported_input_configs().map_err(capture_err)?)
        .ok_or_else(|| capture_err("no supported microphone format within the recording limit"))
}

enum State {
    Recording { audio: Captured, limit: usize },
    Failed(cpal::StreamError),
    Closed,
}

impl State {
    fn push<T: Sample>(&mut self, data: &[T])
    where
        f32: FromSample<T>,
    {
        if let Self::Recording { audio, limit } = self {
            let room = *limit - audio.samples.len();
            for &sample in data.iter().take(room) {
                audio.samples.push(f32::from_sample(sample));
            }
        }
    }
}

type Shared = Arc<Mutex<State>>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn stream_failed(shared: &Shared, error: cpal::StreamError) {
    let discarded = {
        let mut state = lock(shared);
        if !matches!(*state, State::Recording { .. }) {
            return;
        }
        mem::replace(&mut *state, State::Failed(error))
    };
    // Captured wipes the entire allocation. Release the mutex first.
    drop(discarded);
}

// Only the control thread owns this handle. Callbacks keep the state of their own stream.
struct Recording(Shared);

impl Recording {
    fn new(rate: u32, channels: u16) -> Result<Self> {
        let limit = sample_limit(rate, channels)?;
        let mut samples = Vec::new();
        // Growing after the first sample could leave audio in a freed allocation.
        samples.try_reserve_exact(limit).map_err(capture_err)?;
        let audio = Captured {
            samples,
            rate,
            channels,
        };
        Ok(Self(Arc::new(Mutex::new(State::Recording {
            audio,
            limit,
        }))))
    }

    fn close(&self) -> State {
        mem::replace(&mut *lock(&self.0), State::Closed)
    }

    fn finish(&self) -> Result<Captured> {
        match self.close() {
            State::Recording { audio, .. } => Ok(audio),
            State::Failed(error) => Err(capture_err(error)),
            State::Closed => Err(capture_err("not recording")),
        }
    }

    fn should_stop(&self) -> bool {
        match &*lock(&self.0) {
            State::Recording { audio, limit } => audio.samples.len() == *limit,
            State::Failed(_) => true,
            State::Closed => false,
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        drop(self.close());
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: &Shared,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let input = Arc::clone(shared);
    let errors = Arc::clone(shared);
    device
        .build_input_stream(
            config,
            move |data: &[T], _| lock(&input).push(data),
            move |error| stream_failed(&errors, error),
            None,
        )
        .map_err(capture_err)
}

/// Records the default input device into memory.
#[derive(Default)]
pub struct CpalCapture {
    // Dropping Recording closes the callbacks and wipes unclaimed audio before stream teardown.
    active: Option<(Recording, cpal::Stream)>,
}

impl CpalCapture {
    /// A capture that opens the default input device on [`MicCapture::start`].
    pub fn new() -> Self {
        Self::default()
    }
}

fn capture_err(e: impl std::fmt::Display) -> VoiceError {
    VoiceError::Capture(e.to_string())
}

impl MicCapture for CpalCapture {
    fn start(&mut self) -> Result<()> {
        if let Some((recording, _)) = &self.active {
            if matches!(*lock(&recording.0), State::Failed(_)) {
                return self.stop().map(drop);
            }
            return Ok(());
        }
        let device = cpal::default_host()
            .default_input_device()
            .ok_or_else(|| capture_err("no input device"))?;
        let config = input_config(&device)?;
        let recording = Recording::new(config.sample_rate().0, config.channels())?;
        let stream_config = config.config();
        let stream = match config.sample_format() {
            SampleFormat::F32 => build_stream::<f32>(&device, &stream_config, &recording.0),
            SampleFormat::I16 => build_stream::<i16>(&device, &stream_config, &recording.0),
            other => return Err(capture_err(format!("unsupported sample format {other:?}"))),
        }?;
        stream.play().map_err(capture_err)?;
        self.active = Some((recording, stream));
        Ok(())
    }

    fn stop(&mut self) -> Result<Captured> {
        let (recording, _stream) = self
            .active
            .take()
            .ok_or_else(|| capture_err("not recording"))?;
        recording.finish()
    }

    fn cancel(&mut self) {
        self.active = None;
    }

    fn limit_reached(&self) -> bool {
        self.active.as_ref().is_some_and(|(r, _)| r.should_stop())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_buffer_keeps_one_allocation_through_the_last_sample_and_handoff() {
        let recording = Recording::new(2, 2).unwrap();
        let limit = 2 * 2 * 120;
        let ptr = match &*lock(&recording.0) {
            State::Recording { audio, .. } => {
                assert!(audio.samples.capacity() >= limit);
                audio.samples.as_ptr()
            }
            _ => panic!("expected an open recording"),
        };
        for _ in 0..119 {
            lock(&recording.0).push(&[-16_384_i16, 0, 16_384, 0]);
        }
        assert!(!recording.should_stop());
        lock(&recording.0).push(&[0.5_f32; 7]);
        assert!(recording.should_stop());
        lock(&recording.0).push(&[-1.0_f32; 8]);
        let audio = recording.finish().unwrap();
        assert_eq!(audio.samples.as_ptr(), ptr);
        assert_eq!(
            (audio.rate, audio.channels, audio.samples.len()),
            (2, 2, limit)
        );
        assert_eq!(&audio.samples[..4], &[-0.5, 0.0, 0.5, 0.0]);
        assert_eq!(&audio.samples[limit - 4..], &[0.5; 4]);
    }

    #[test]
    fn stale_callbacks_cannot_append_after_stop_or_drop() {
        let first = Recording::new(1, 1).unwrap();
        let callback = Arc::clone(&first.0);
        lock(&callback).push(&[0.25_f32]);
        let audio = first.finish().unwrap();
        let second = Recording::new(1, 1).unwrap();
        lock(&callback).push(&[1.0_f32]);
        stream_failed(&callback, cpal::StreamError::DeviceNotAvailable);
        lock(&second.0).push(&[-0.5_f32]);
        assert_eq!(audio.samples, [0.25]);
        assert!(matches!(*lock(&callback), State::Closed));
        let cancelled = Arc::clone(&second.0);
        assert!(
            matches!(&*lock(&cancelled), State::Recording { audio, .. } if audio.samples == [-0.5])
        );
        drop(second);
        lock(&cancelled).push(&[1.0_f32]);
        assert!(matches!(*lock(&cancelled), State::Closed));
    }

    #[test]
    fn stream_failure_discards_audio_and_surfaces_on_stop() {
        let recording = Recording::new(1, 1).unwrap();
        lock(&recording.0).push(&[0.25_f32]);
        stream_failed(&recording.0, cpal::StreamError::DeviceNotAvailable);
        lock(&recording.0).push(&[1.0_f32]);
        assert!(recording.should_stop());
        assert!(matches!(recording.finish(), Err(VoiceError::Capture(_))));
        assert!(matches!(*lock(&recording.0), State::Closed));
    }

    #[test]
    fn format_limit_is_checked_before_reserving_storage() {
        assert_eq!(sample_limit(48_000, 2).unwrap(), 11_520_000);
        for (rate, channels) in [(0, 2), (48_000, 0), (96_000, 2), (u32::MAX, u16::MAX)] {
            assert!(matches!(
                Recording::new(rate, channels),
                Err(VoiceError::Format { .. })
            ));
        }
    }

    fn range(
        channels: u16,
        min: u32,
        max: u32,
        format: SampleFormat,
    ) -> cpal::SupportedStreamConfigRange {
        cpal::SupportedStreamConfigRange::new(
            channels,
            SampleRate(min),
            SampleRate(max),
            cpal::SupportedBufferSize::Unknown,
            format,
        )
    }

    #[test]
    fn fallback_uses_an_advertised_voice_format() {
        let ranges = [
            range(1, 16_000, 16_000, SampleFormat::U16),
            range(1, 8_000, 8_000, SampleFormat::I16),
            range(6, 16_000, 16_000, SampleFormat::F32),
            range(2, 48_000, 48_000, SampleFormat::F32),
            range(1, 8_000, 44_100, SampleFormat::I16),
        ];
        let config = fallback_config(ranges.into_iter()).unwrap();
        assert_eq!(
            (
                config.sample_rate().0,
                config.channels(),
                config.sample_format()
            ),
            (16_000, 1, SampleFormat::I16)
        );
    }

    #[test]
    fn fallback_accepts_a_multichannel_only_device_within_the_budget() {
        let only = range(6, 16_000, 16_000, SampleFormat::F32);
        let config = fallback_config([only].into_iter()).unwrap();
        assert_eq!((config.sample_rate().0, config.channels()), (16_000, 6));

        let too_large = range(6, 48_000, 48_000, SampleFormat::F32);
        assert!(fallback_config([too_large].into_iter()).is_none());
    }

    #[test]
    fn fallback_prefers_stereo_to_a_lower_rate_multichannel_format() {
        let ranges = [
            range(6, 16_000, 16_000, SampleFormat::F32),
            range(2, 48_000, 48_000, SampleFormat::F32),
        ];
        let config = fallback_config(ranges.into_iter()).unwrap();
        assert_eq!((config.sample_rate().0, config.channels()), (48_000, 2));
    }
}
