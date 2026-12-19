//! In-memory sample buffer with a hard length cap that wipes itself.

use crate::resample::TARGET_RATE;

/// Longest phrase kept, in seconds. Past it the recording stops on its own.
pub const MAX_RECORDING_SECS: u32 = 120;

/// Mono 16 kHz samples of one phrase, capped at [`MAX_RECORDING_SECS`].
///
/// The contents are overwritten with zeros on [`PcmBuffer::wipe`] and on drop, so a phrase does
/// not linger in freed memory that a later crash dump could pick up.
pub struct PcmBuffer {
    samples: Vec<f32>,
    cap: usize,
}

impl std::fmt::Debug for PcmBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PcmBuffer")
            .field("sample_count", &self.len())
            .field("cap", &self.cap)
            .finish()
    }
}

impl PcmBuffer {
    /// An empty buffer with the standard cap.
    pub fn new() -> Self {
        Self::with_cap_secs(MAX_RECORDING_SECS)
    }

    /// An empty buffer limited to `secs` seconds, up to the two-minute recording limit.
    pub fn with_cap_secs(secs: u32) -> Self {
        Self {
            samples: Vec::new(),
            cap: secs.min(MAX_RECORDING_SECS) as usize * TARGET_RATE as usize,
        }
    }

    /// Appends samples up to the cap. Returns `true` once the cap is reached,
    /// which is the signal to stop recording.
    pub fn push(&mut self, chunk: &[f32]) -> bool {
        let room = self.cap.saturating_sub(self.samples.len());
        let take = room.min(chunk.len());
        // Allocate once, when speech first arrives. A growing Vec could release earlier samples
        // to the allocator without giving us a chance to wipe them.
        if take != 0 && self.samples.capacity() == 0 {
            self.samples.reserve_exact(self.cap);
        }
        self.samples.extend_from_slice(&chunk[..take]);
        self.is_full()
    }

    /// Whether the cap has been reached.
    pub fn is_full(&self) -> bool {
        self.samples.len() >= self.cap
    }

    /// The samples collected so far.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// Number of samples collected.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Whether nothing has been collected.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Zeroes every sample, including spare capacity that held earlier audio, and empties the buffer.
    pub fn wipe(&mut self) {
        wipe_vec(&mut self.samples);
    }
}

impl Default for PcmBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PcmBuffer {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// Overwrites the whole allocation of `v` with zeros and clears it.
///
/// `black_box` keeps the compiler from dropping the writes as dead stores right before a free.
pub(crate) fn wipe_vec(v: &mut Vec<f32>) {
    zero_full_capacity(v);
    v.clear();
}

/// Extends `v` over its whole capacity and sets every slot to zero, so samples left in the spare
/// capacity by an earlier `clear` are overwritten too.
fn zero_full_capacity(v: &mut Vec<f32>) {
    v.fill(0.0);
    v.resize(v.capacity(), 0.0);
    std::hint::black_box(&*v);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_stops_at_the_cap() {
        let mut b = PcmBuffer::with_cap_secs(1);
        let chunk = vec![0.5_f32; 10_000];
        assert!(!b.push(&chunk));
        assert!(b.push(&chunk));
        assert_eq!(b.len(), TARGET_RATE as usize);
        assert!(b.push(&chunk), "a full buffer stays full");
        assert_eq!(b.len(), TARGET_RATE as usize);
    }

    #[test]
    fn standard_cap_is_two_minutes() {
        let mut b = PcmBuffer::with_cap_secs(u32::MAX);
        assert_eq!(b.cap, PcmBuffer::new().cap);
        let second = vec![0.1_f32; TARGET_RATE as usize];
        assert_eq!(b.samples.capacity(), 0);
        assert!(!b.push(&second));
        let allocation = b.samples.as_ptr();
        for _ in 1..MAX_RECORDING_SECS - 1 {
            assert!(!b.push(&second));
        }
        assert!(b.push(&second));
        assert_eq!(b.len(), 120 * 16_000);
        assert_eq!(b.samples.as_ptr(), allocation);
        assert!(!format!("{b:?}").contains("0.1"));
    }

    #[test]
    fn wipe_zeroes_the_whole_allocation() {
        let mut v = vec![0.7_f32; 64];
        v.truncate(10);
        zero_full_capacity(&mut v);
        assert_eq!(v.len(), v.capacity());
        assert!(v.len() >= 64);
        assert!(v.iter().all(|s| *s == 0.0));
        wipe_vec(&mut v);
        assert!(v.is_empty());
    }

    #[test]
    fn buffer_wipe_empties_it() {
        let mut b = PcmBuffer::with_cap_secs(1);
        b.push(&[0.3; 100]);
        b.wipe();
        assert!(b.is_empty());
        assert!(!b.is_full());
    }
}
