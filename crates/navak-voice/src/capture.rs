//! The microphone seam: a real device behind the `capture` feature, a scripted one for tests.

use crate::error::{Result, VoiceError};

/// Raw audio of one phrase as the device delivered it.
///
/// The samples are zeroed on drop: the struct is the only owner of the phrase between the
/// device callback and resampling.
#[derive(Default)]
pub struct Captured {
    /// Interleaved samples in `[-1.0, 1.0]`.
    pub samples: Vec<f32>,
    /// Device sample rate.
    pub rate: u32,
    /// Interleaved channel count.
    pub channels: u16,
}

impl std::fmt::Debug for Captured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Captured")
            .field("sample_count", &self.samples.len())
            .field("rate", &self.rate)
            .field("channels", &self.channels)
            .finish()
    }
}

impl Drop for Captured {
    fn drop(&mut self) {
        crate::buffer::wipe_vec(&mut self.samples);
    }
}

/// A microphone that records between [`MicCapture::start`] and [`MicCapture::stop`].
///
/// Implementations keep audio in memory only.
pub trait MicCapture {
    /// Opens the device and starts recording into memory.
    ///
    /// # Errors
    /// [`VoiceError::Capture`] when no input device is available or it refuses to start.
    fn start(&mut self) -> Result<()>;

    /// Stops recording and hands over what was recorded.
    ///
    /// # Errors
    /// [`VoiceError::Capture`] when nothing is being recorded or the device failed.
    fn stop(&mut self) -> Result<Captured>;

    /// Stops recording and throws the audio away.
    fn cancel(&mut self);

    /// Whether the recording has hit its length cap and should be stopped now.
    fn limit_reached(&self) -> bool {
        false
    }
}

/// A microphone for tests: every recording returns the same prepared samples.
#[derive(Debug)]
pub struct FakeCapture {
    samples: Vec<f32>,
    rate: u32,
    channels: u16,
    recording: bool,
    /// Number of times the device was opened.
    pub starts: usize,
    /// Number of recordings thrown away.
    pub cancels: usize,
    /// When set, the next `start` fails with this message.
    pub fail_start: Option<String>,
    /// Reported by [`MicCapture::limit_reached`] while recording.
    pub at_limit: bool,
}

impl FakeCapture {
    /// A fake that "records" `samples` at `rate` with `channels` interleaved channels.
    pub fn new(samples: Vec<f32>, rate: u32, channels: u16) -> Self {
        Self {
            samples,
            rate,
            channels,
            recording: false,
            starts: 0,
            cancels: 0,
            fail_start: None,
            at_limit: false,
        }
    }

    /// Whether the fake is currently "recording".
    pub fn is_recording(&self) -> bool {
        self.recording
    }
}

impl MicCapture for FakeCapture {
    fn start(&mut self) -> Result<()> {
        if let Some(msg) = self.fail_start.take() {
            return Err(VoiceError::Capture(msg));
        }
        self.recording = true;
        self.starts += 1;
        Ok(())
    }

    fn stop(&mut self) -> Result<Captured> {
        if !self.recording {
            return Err(VoiceError::Capture("not recording".into()));
        }
        self.recording = false;
        Ok(Captured {
            samples: self.samples.clone(),
            rate: self.rate,
            channels: self.channels,
        })
    }

    fn cancel(&mut self) {
        if self.recording {
            self.recording = false;
            self.cancels += 1;
        }
    }

    fn limit_reached(&self) -> bool {
        self.recording && self.at_limit
    }
}
