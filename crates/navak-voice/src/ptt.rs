//! "Press, speak, release": the push-to-talk state machine and its driver.
//!
//! [`step`] is the pure transition table. [`Dictation`] runs it against a microphone and a
//! recognizer and keeps the idle timer in sync.

use std::time::Instant;

use crate::capture::{Captured, MicCapture};
use crate::error::Result;
use crate::idle::IdleTimer;
use crate::pipeline::{Pipeline, Transcript};
use crate::recognizer::Recognizer;

/// Where the dictation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing recorded, microphone closed.
    Idle,
    /// The key is held and audio is going into memory.
    Recording,
    /// The key was released; the phrase is being recognized.
    Transcribing,
}

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The key (or the microphone button) went down. Auto-repeat sends more of these.
    Press,
    /// The key went up.
    Release,
    /// `Esc`: throw the phrase away.
    Cancel,
    /// The recording hit its length cap.
    LimitReached,
    /// Recognition finished.
    Done,
}

/// What the driver must do for a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing: the input does not apply in this state.
    None,
    /// Open the microphone.
    StartCapture,
    /// Stop the microphone and recognize the phrase.
    StopAndTranscribe,
    /// Stop the microphone and drop the audio.
    Discard,
    /// Hand the recognized text to the input field.
    Deliver,
    /// Recognition was cancelled: drop its result when it arrives.
    DropResult,
}

/// The transition table. Unexpected inputs leave the state alone, which absorbs key auto-repeat
/// and a release that arrives after `Esc`.
pub fn step(state: State, input: Input) -> (State, Action) {
    use Action as A;
    use Input as I;
    use State as S;
    match (state, input) {
        (S::Idle, I::Press) => (S::Recording, A::StartCapture),
        (S::Recording, I::Release | I::LimitReached) => (S::Transcribing, A::StopAndTranscribe),
        (S::Recording, I::Cancel) => (S::Idle, A::Discard),
        (S::Transcribing, I::Done) => (S::Idle, A::Deliver),
        (S::Transcribing, I::Cancel) => (S::Idle, A::DropResult),
        (s, _) => (s, A::None),
    }
}

/// Result of feeding one input to [`Dictation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The input did not change anything.
    Ignored,
    /// Recording started.
    Recording,
    /// Recording was thrown away.
    Cancelled,
    /// The phrase held no speech; leave the input field as it is.
    NoSpeech,
    /// Text to insert into the input field. It is not sent anywhere.
    Text(Transcript),
}

/// Push-to-talk over a microphone and a recognizer.
///
/// Recognition runs inside the call that handles the release; the `Transcribing` state is still
/// tracked so a front end that runs it elsewhere sees the same table.
pub struct Dictation<C: MicCapture, R: Recognizer> {
    state: State,
    capture: C,
    sealed: Option<Captured>,
    recognizer: R,
    pipeline: Pipeline,
    idle: IdleTimer,
}

impl<C: MicCapture, R: Recognizer> Dictation<C, R> {
    /// A dictation in the idle state; the idle countdown starts from `idle`.
    pub fn new(capture: C, recognizer: R, pipeline: Pipeline, idle: IdleTimer) -> Self {
        Self {
            state: State::Idle,
            capture,
            sealed: None,
            recognizer,
            pipeline,
            idle,
        }
    }

    /// Current state.
    pub fn state(&self) -> State {
        self.state
    }

    /// The microphone, for inspection in tests.
    pub fn capture(&self) -> &C {
        &self.capture
    }

    /// The recognizer, for inspection in tests.
    pub fn recognizer(&self) -> &R {
        &self.recognizer
    }

    /// The processing chain, for example to swap the dictionary.
    pub fn pipeline_mut(&mut self) -> &mut Pipeline {
        &mut self.pipeline
    }

    /// Whether the process should exit at `now` because nobody dictated for a while.
    pub fn should_exit(&self, now: Instant) -> bool {
        self.idle.should_exit(now)
    }

    /// Closes the microphone at the time limit while awaiting an explicit release or cancel.
    /// The phrase stays in its original, zero-on-drop buffer. No recognition runs here.
    ///
    /// # Errors
    /// A capture error when the device cannot return the phrase.
    pub fn seal_recording(&mut self, now: Instant) -> Result<()> {
        if self.state == State::Recording && self.sealed.is_none() {
            match self.capture.stop() {
                Ok(audio) => self.sealed = Some(audio),
                Err(error) => {
                    self.state = State::Idle;
                    self.idle.set_busy(false, now);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Checks the recording length cap; call it periodically while recording.
    ///
    /// # Errors
    /// As [`Dictation::handle`].
    pub fn tick(&mut self, now: Instant) -> Result<Outcome> {
        if self.state == State::Recording && self.capture.limit_reached() {
            return self.handle(Input::LimitReached, now);
        }
        Ok(Outcome::Ignored)
    }

    /// Feeds one input.
    ///
    /// # Errors
    /// Microphone and recognizer errors. The machine is back in `Idle` after any error.
    pub fn handle(&mut self, input: Input, now: Instant) -> Result<Outcome> {
        let (next, action) = step(self.state, input);
        self.state = next;
        let result = self.run(action);
        if result.is_err() {
            self.state = State::Idle;
        }
        self.idle.set_busy(self.state != State::Idle, now);
        result
    }

    fn run(&mut self, action: Action) -> Result<Outcome> {
        match action {
            Action::None => Ok(Outcome::Ignored),
            Action::StartCapture => {
                self.capture.start()?;
                Ok(Outcome::Recording)
            }
            Action::Discard => {
                self.sealed = None;
                self.capture.cancel();
                Ok(Outcome::Cancelled)
            }
            Action::StopAndTranscribe => {
                let captured = match self.sealed.take() {
                    Some(audio) => audio,
                    None => self.capture.stop()?,
                };
                let transcript = self.pipeline.process(captured, &mut self.recognizer)?;
                // Recognition is synchronous here, so finish the transition right away.
                let (next, _) = step(self.state, Input::Done);
                self.state = next;
                Ok(match transcript {
                    Some(t) => Outcome::Text(t),
                    None => Outcome::NoSpeech,
                })
            }
            // Only reachable when recognition runs elsewhere; here it finishes inside the release.
            Action::Deliver | Action::DropResult => Ok(Outcome::Ignored),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::FakeCapture;
    use crate::dictionary::{Replacement, Replacements};
    use crate::error::VoiceError;
    use crate::idle::DEFAULT_IDLE_EXIT;
    use crate::recognizer::FakeRecognizer;
    use crate::vad::EnergyVad;
    use std::f32::consts::PI;
    use std::time::Duration;

    #[test]
    fn transition_table() {
        use Action as A;
        use Input as I;
        use State as S;
        let cases = [
            (S::Idle, I::Press, S::Recording, A::StartCapture),
            (S::Idle, I::Release, S::Idle, A::None),
            (S::Idle, I::Cancel, S::Idle, A::None),
            (S::Idle, I::LimitReached, S::Idle, A::None),
            (S::Idle, I::Done, S::Idle, A::None),
            (S::Recording, I::Press, S::Recording, A::None),
            (
                S::Recording,
                I::Release,
                S::Transcribing,
                A::StopAndTranscribe,
            ),
            (
                S::Recording,
                I::LimitReached,
                S::Transcribing,
                A::StopAndTranscribe,
            ),
            (S::Recording, I::Cancel, S::Idle, A::Discard),
            (S::Recording, I::Done, S::Recording, A::None),
            (S::Transcribing, I::Press, S::Transcribing, A::None),
            (S::Transcribing, I::Release, S::Transcribing, A::None),
            (S::Transcribing, I::Done, S::Idle, A::Deliver),
            (S::Transcribing, I::Cancel, S::Idle, A::DropResult),
        ];
        for (from, input, to, action) in cases {
            assert_eq!(step(from, input), (to, action), "{from:?} + {input:?}");
        }
    }

    fn speech_16k() -> Vec<f32> {
        (0..16_000)
            .map(|i| (2.0 * PI * 180.0 * i as f32 / 16_000.0).sin() * 0.3)
            .collect()
    }

    fn dictation(
        samples: Vec<f32>,
        reply: &str,
        t0: Instant,
    ) -> Dictation<FakeCapture, FakeRecognizer> {
        let dict = Replacements::new(vec![Replacement {
            from: "навак".into(),
            to: "Navak".into(),
            case_sensitive: false,
        }]);
        Dictation::new(
            FakeCapture::new(samples, 16_000, 1),
            FakeRecognizer::always(reply),
            Pipeline::new(EnergyVad::default(), dict),
            IdleTimer::new(DEFAULT_IDLE_EXIT, t0),
        )
    }

    #[test]
    fn press_speak_release_gives_text_for_the_field() {
        let t0 = Instant::now();
        let mut d = dictation(speech_16k(), "запусти навак", t0);
        assert_eq!(d.handle(Input::Press, t0).unwrap(), Outcome::Recording);
        // Auto-repeat of the held key changes nothing and does not reopen the device.
        assert_eq!(d.handle(Input::Press, t0).unwrap(), Outcome::Ignored);
        assert_eq!(d.capture().starts, 1);
        let out = d.handle(Input::Release, t0).unwrap();
        assert_eq!(
            out,
            Outcome::Text(Transcript {
                text: "запусти Navak".into()
            })
        );
        assert_eq!(d.state(), State::Idle);
        assert!(!d.capture().is_recording());
    }

    #[test]
    fn escape_drops_the_phrase_without_recognition() {
        let t0 = Instant::now();
        let mut d = dictation(speech_16k(), "текст", t0);
        d.handle(Input::Press, t0).unwrap();
        assert_eq!(d.handle(Input::Cancel, t0).unwrap(), Outcome::Cancelled);
        // The release after Esc is ignored.
        assert_eq!(d.handle(Input::Release, t0).unwrap(), Outcome::Ignored);
        assert!(d.recognizer().calls.is_empty());
        assert_eq!(d.capture().cancels, 1);
        assert_eq!(d.state(), State::Idle);
    }

    #[test]
    fn silence_gives_no_speech() {
        let t0 = Instant::now();
        let mut d = dictation(vec![0.0; 16_000], "галлюцинация", t0);
        d.handle(Input::Press, t0).unwrap();
        assert_eq!(d.handle(Input::Release, t0).unwrap(), Outcome::NoSpeech);
        assert!(d.recognizer().calls.is_empty());
    }

    #[test]
    fn length_cap_stops_and_recognizes() {
        let t0 = Instant::now();
        let mut d = dictation(speech_16k(), "навак", t0);
        assert_eq!(d.tick(t0).unwrap(), Outcome::Ignored);
        d.handle(Input::Press, t0).unwrap();
        assert_eq!(d.tick(t0).unwrap(), Outcome::Ignored);
        d.capture.at_limit = true;
        assert_eq!(
            d.tick(t0).unwrap(),
            Outcome::Text(Transcript {
                text: "Navak".into()
            })
        );
        assert_eq!(d.state(), State::Idle);
    }

    #[test]
    fn sealed_audio_waits_for_an_explicit_release() {
        let t0 = Instant::now();
        let mut d = dictation(speech_16k(), "phrase", t0);
        d.handle(Input::Press, t0).unwrap();
        d.seal_recording(t0).unwrap();
        d.seal_recording(t0).unwrap();
        assert!(d.sealed.is_some());
        assert!(
            matches!(d.handle(Input::Release, t0).unwrap(), Outcome::Text(t) if t.text == "phrase")
        );
        assert!(d.sealed.is_none());
        d.handle(Input::Press, t0).unwrap();
        d.seal_recording(t0).unwrap();
        d.handle(Input::Cancel, t0).unwrap();
        assert!(d.sealed.is_none());
    }

    #[test]
    fn microphone_error_returns_to_idle() {
        let t0 = Instant::now();
        let mut d = dictation(speech_16k(), "x", t0);
        d.capture.fail_start = Some("no device".into());
        let err = d.handle(Input::Press, t0).unwrap_err();
        assert!(matches!(err, VoiceError::Capture(_)));
        assert_eq!(d.state(), State::Idle);
        // The next press works.
        assert_eq!(d.handle(Input::Press, t0).unwrap(), Outcome::Recording);
    }

    #[test]
    fn recognizer_error_returns_to_idle() {
        let t0 = Instant::now();
        let mut d = dictation(speech_16k(), "x", t0);
        d.recognizer = FakeRecognizer::default();
        d.recognizer
            .push_reply(Err(VoiceError::Recognizer("fail".into())));
        d.handle(Input::Press, t0).unwrap();
        assert!(d.handle(Input::Release, t0).is_err());
        assert_eq!(d.state(), State::Idle);
    }

    #[test]
    fn idle_exit_waits_for_a_quiet_minute_and_not_during_recording() {
        let t0 = Instant::now();
        let s = Duration::from_secs(1);
        let mut d = dictation(speech_16k(), "x", t0);
        assert!(!d.should_exit(t0 + 30 * s));
        d.handle(Input::Press, t0 + 30 * s).unwrap();
        // A key held for a long time is not idleness.
        assert!(!d.should_exit(t0 + 200 * s));
        d.handle(Input::Release, t0 + 200 * s).unwrap();
        assert!(!d.should_exit(t0 + 259 * s));
        assert!(d.should_exit(t0 + 260 * s));
    }
}
