//! The speech-to-text seam.

use crate::error::{Result, VoiceError};

/// Turns one phrase of 16 kHz mono audio into text.
pub trait Recognizer {
    /// Recognizes `samples` (16 kHz, mono, `[-1.0, 1.0]`). `prompt` lists terms the text is
    /// likely to contain, so the recognizer spells them right; it may be empty.
    ///
    /// # Errors
    /// [`VoiceError::Recognizer`] when recognition fails.
    fn transcribe(&mut self, samples: &[f32], prompt: &str) -> Result<String>;
}

/// A recognizer for tests: answers with prepared text and remembers what it was given.
#[derive(Debug, Default)]
pub struct FakeRecognizer {
    replies: std::collections::VecDeque<Result<String>>,
    /// Sample count of every call, in order.
    pub calls: Vec<usize>,
    /// Prompt of the last call.
    pub last_prompt: Option<String>,
}

impl FakeRecognizer {
    /// A fake that answers `text` to every call.
    pub fn always(text: &str) -> Self {
        let mut f = Self::default();
        f.replies.push_back(Ok(text.to_owned()));
        f
    }

    /// Queues one reply. Once the queue is down to its last reply, that one repeats.
    pub fn push_reply(&mut self, reply: Result<String>) {
        self.replies.push_back(reply);
    }
}

impl Recognizer for FakeRecognizer {
    fn transcribe(&mut self, samples: &[f32], prompt: &str) -> Result<String> {
        self.calls.push(samples.len());
        self.last_prompt = Some(prompt.to_owned());
        let reply = if self.replies.len() > 1 {
            self.replies.pop_front()
        } else {
            self.replies.front().map(|r| match r {
                Ok(t) => Ok(t.clone()),
                Err(e) => Err(VoiceError::Recognizer(e.to_string())),
            })
        };
        reply.unwrap_or_else(|| Ok(String::new()))
    }
}
