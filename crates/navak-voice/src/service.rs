//! One owner, one bounded recording, one response per command.

use std::io::{self, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use navak_voice::wire::{ErrorCode, Operation, Reply};
use navak_voice::{
    DEFAULT_IDLE_EXIT, Dictation, Input, MAX_RECORDING_SECS, MicCapture, Outcome, Recognizer,
    VoiceError,
};

use crate::{Message, send_reply};

pub(crate) trait Session {
    fn apply(&mut self, input: Input) -> Result<Outcome, ErrorCode>;
    fn seal(&mut self) -> Result<(), ErrorCode>;
}

impl<C: MicCapture, R: Recognizer> Session for Dictation<C, R> {
    fn apply(&mut self, input: Input) -> Result<Outcome, ErrorCode> {
        self.handle(input, Instant::now())
            .map_err(|error| match error {
                VoiceError::Capture(_) | VoiceError::Format { .. } if input == Input::Press => {
                    ErrorCode::MicrophoneUnavailable
                }
                VoiceError::Capture(_) | VoiceError::Format { .. } => ErrorCode::CaptureFailed,
                VoiceError::Recognizer(_) => ErrorCode::RecognitionFailed,
                VoiceError::DictionaryRead { .. } | VoiceError::DictionaryParse { .. } => {
                    ErrorCode::DictionaryUnavailable
                }
            })
    }

    fn seal(&mut self) -> Result<(), ErrorCode> {
        self.seal_recording(Instant::now())
            .map_err(|_| ErrorCode::CaptureFailed)
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Phase {
    Idle,
    Recording,
    // The stream is closed. Only a subsequent Finish can invoke recognition.
    Held(Result<(), ErrorCode>),
}

pub(crate) struct Service<F> {
    factory: F,
    session: Option<Box<dyn Session>>,
    phase: Phase,
    deadline: Instant,
}

impl<F: FnMut() -> Result<Box<dyn Session>, ErrorCode>> Service<F> {
    pub(crate) fn new(mut factory: F, now: impl FnOnce() -> Instant) -> Self {
        // Preparing the recognizer does not open the capture device. If setup fails here,
        // Start retries and returns the current error (the model may have since been installed).
        let session = factory().ok();
        Self {
            factory,
            session,
            phase: Phase::Idle,
            deadline: now() + DEFAULT_IDLE_EXIT,
        }
    }

    fn execute(&mut self, op: Operation, now: impl Fn() -> Instant) -> Result<Reply, ErrorCode> {
        match (op, self.phase) {
            (Operation::Start, Phase::Idle) => {
                let result = self.start();
                if result.is_ok() {
                    self.phase = Phase::Recording;
                    self.deadline = now() + Duration::from_secs(u64::from(MAX_RECORDING_SECS));
                } else {
                    self.deadline = now() + DEFAULT_IDLE_EXIT;
                }
                result
            }
            (Operation::Seal, _) => self.seal(now).map(|()| Reply::Sealed {}),
            (Operation::Finish, Phase::Recording | Phase::Held(_)) => {
                let result = match self.phase {
                    Phase::Held(Err(code)) => Err(code),
                    _ => self.finish(),
                };
                self.phase = Phase::Idle;
                // Loading a model or recognizing a phrase may itself take longer than a minute.
                self.deadline = now() + DEFAULT_IDLE_EXIT;
                result
            }
            (Operation::Cancel, Phase::Recording | Phase::Held(_)) => {
                if let Some(session) = &mut self.session {
                    session.apply(Input::Cancel)?;
                }
                self.phase = Phase::Idle;
                self.deadline = now() + DEFAULT_IDLE_EXIT;
                Ok(Reply::Cancelled {})
            }
            _ => Err(ErrorCode::InvalidState),
        }
    }

    fn start(&mut self) -> Result<Reply, ErrorCode> {
        if self.session.is_none() {
            self.session = Some((self.factory)()?);
        }
        let session = self.session.as_mut().ok_or(ErrorCode::InternalError)?;
        match session.apply(Input::Press)? {
            Outcome::Recording => Ok(Reply::Started {}),
            _ => Err(ErrorCode::InternalError),
        }
    }

    fn finish(&mut self) -> Result<Reply, ErrorCode> {
        let session = self.session.as_mut().ok_or(ErrorCode::InternalError)?;
        match session.apply(Input::Release)? {
            Outcome::Text(t) => Ok(Reply::Finished { text: t.text }),
            Outcome::NoSpeech => Ok(Reply::Finished {
                text: String::new(),
            }),
            _ => Err(ErrorCode::InternalError),
        }
    }

    fn seal(&mut self, now: impl Fn() -> Instant) -> Result<(), ErrorCode> {
        match self.phase {
            // The local device timer may have fired before the engine's deadline.
            Phase::Held(result) => return result,
            Phase::Idle => return Err(ErrorCode::InvalidState),
            Phase::Recording => {}
        }
        let result = self
            .session
            .as_mut()
            .ok_or(ErrorCode::InternalError)
            .and_then(|s| s.seal());
        self.phase = Phase::Held(result);
        self.deadline = now() + DEFAULT_IDLE_EXIT;
        result
    }

    fn expire(&mut self, now: impl Fn() -> Instant) -> bool {
        if self.phase != Phase::Recording {
            return true;
        }
        let _ = self.seal(now);
        false
    }
}

impl<F> Drop for Service<F> {
    fn drop(&mut self) {
        if self.phase != Phase::Idle
            && let Some(session) = &mut self.session
        {
            let _ = session.apply(Input::Cancel);
        }
    }
}

pub(crate) fn serve<F: FnMut() -> Result<Box<dyn Session>, ErrorCode>>(
    mut service: Service<F>,
    rx: &Receiver<Message>,
    out: &mut impl Write,
) -> io::Result<()> {
    loop {
        let wait = service.deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            if service.expire(Instant::now) {
                return Ok(());
            }
            continue;
        }
        match rx.recv_timeout(wait) {
            Ok(Message::Command(request)) => {
                let reply = service
                    .execute(request.op, Instant::now)
                    .unwrap_or_else(|code| Reply::Error { code });
                send_reply(out, &reply)?;
            }
            Ok(Message::Invalid) => {
                send_reply(
                    out,
                    &Reply::Error {
                        code: ErrorCode::InvalidRequest,
                    },
                )?;
                return Ok(());
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_voice::Transcript;
    use navak_voice::wire::Request;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::mpsc::channel;

    #[derive(Default)]
    struct Events {
        opened: usize,
        sealed: usize,
        inputs: Vec<Input>,
    }

    struct Fixture {
        clock: Rc<Cell<Instant>>,
        events: Rc<RefCell<Events>>,
    }

    impl Session for Fixture {
        fn apply(&mut self, input: Input) -> Result<Outcome, ErrorCode> {
            self.events.borrow_mut().inputs.push(input);
            Ok(match input {
                Input::Press => Outcome::Recording,
                Input::Release => {
                    self.clock.set(self.clock.get() + Duration::from_secs(75));
                    Outcome::Text(Transcript {
                        text: "synthetic phrase".into(),
                    })
                }
                Input::Cancel => Outcome::Cancelled,
                _ => Outcome::Ignored,
            })
        }

        fn seal(&mut self) -> Result<(), ErrorCode> {
            self.events.borrow_mut().sealed += 1;
            Ok(())
        }
    }

    fn factory(
        clock: &Rc<Cell<Instant>>,
        events: &Rc<RefCell<Events>>,
    ) -> impl FnMut() -> Result<Box<dyn Session>, ErrorCode> + use<> {
        let clock = Rc::clone(clock);
        let events = Rc::clone(events);
        move || {
            events.borrow_mut().opened += 1;
            Ok(Box::new(Fixture {
                clock: Rc::clone(&clock),
                events: Rc::clone(&events),
            }))
        }
    }

    #[test]
    fn preparing_the_helper_loads_the_model_before_a_recording_command() {
        let clock = Rc::new(Cell::new(Instant::now()));
        let events = Rc::default();
        let mut open = factory(&clock, &events);
        let service = Service::new(
            || {
                clock.set(clock.get() + Duration::from_secs(75));
                open()
            },
            || clock.get(),
        );
        assert_eq!(events.borrow().opened, 1);
        assert_eq!(service.deadline, clock.get() + DEFAULT_IDLE_EXIT);
        assert!(events.borrow().inputs.is_empty());
        drop(service);
        assert!(events.borrow().inputs.is_empty());
    }

    #[test]
    fn a_missing_model_can_be_installed_while_the_helper_is_running() {
        let clock = Rc::new(Cell::new(Instant::now()));
        let events = Rc::default();
        let installed = Cell::new(false);
        let mut open = factory(&clock, &events);
        let mut service = Service::new(
            || {
                if installed.get() {
                    open()
                } else {
                    Err(ErrorCode::ModelMissing)
                }
            },
            || clock.get(),
        );
        assert_eq!(
            service.execute(Operation::Start, || clock.get()),
            Err(ErrorCode::ModelMissing)
        );
        assert!(events.borrow().inputs.is_empty());
        installed.set(true);
        assert_eq!(
            service.execute(Operation::Start, || clock.get()),
            Ok(Reply::Started {})
        );
        assert_eq!(events.borrow().inputs, [Input::Press]);
        assert_eq!(events.borrow().opened, 1);
    }

    #[test]
    fn idle_lasts_a_full_minute_after_recognition_returns_and_model_is_reused() {
        let clock = Rc::new(Cell::new(Instant::now()));
        let events = Rc::default();
        let mut service = Service::new(factory(&clock, &events), || clock.get());
        assert_eq!(
            service.execute(Operation::Finish, || clock.get()),
            Err(ErrorCode::InvalidState)
        );
        assert_eq!(events.borrow().opened, 1);
        assert_eq!(
            service.execute(Operation::Start, || clock.get()),
            Ok(Reply::Started {})
        );
        assert_eq!(
            service.execute(Operation::Start, || clock.get()),
            Err(ErrorCode::InvalidState)
        );
        let release = clock.get();
        assert!(matches!(
            service.execute(Operation::Finish, || clock.get()),
            Ok(Reply::Finished { .. })
        ));
        assert_eq!(service.deadline, release + Duration::from_secs(135));
        service.execute(Operation::Start, || clock.get()).unwrap();
        service.execute(Operation::Cancel, || clock.get()).unwrap();
        assert_eq!(events.borrow().opened, 1);
    }

    #[test]
    fn length_cap_closes_the_device_and_cancel_discards_without_recognition() {
        let clock = Rc::new(Cell::new(Instant::now()));
        let events = Rc::default();
        let mut service = Service::new(factory(&clock, &events), || clock.get());
        service.execute(Operation::Start, || clock.get()).unwrap();
        clock.set(service.deadline);
        assert!(!service.expire(|| clock.get()));
        assert_eq!(events.borrow().sealed, 1);
        assert_eq!(service.deadline, clock.get() + DEFAULT_IDLE_EXIT);
        service.execute(Operation::Cancel, || clock.get()).unwrap();
        assert_eq!(events.borrow().inputs, [Input::Press, Input::Cancel]);
    }

    #[test]
    fn seal_acknowledges_both_clock_orders_without_extending_the_release_window() {
        for device_clock_first in [false, true] {
            let clock = Rc::new(Cell::new(Instant::now()));
            let events = Rc::default();
            let mut service = Service::new(factory(&clock, &events), || clock.get());
            assert_eq!(
                service.execute(Operation::Seal, || clock.get()),
                Err(ErrorCode::InvalidState)
            );
            service.execute(Operation::Start, || clock.get()).unwrap();
            let cap = clock.get() + Duration::from_secs(120);
            assert_eq!(cap, service.deadline);
            clock.set(cap);
            if device_clock_first {
                assert!(!service.expire(|| clock.get()));
            }
            assert_eq!(
                service.execute(Operation::Seal, || clock.get()),
                Ok(Reply::Sealed {})
            );
            clock.set(cap + Duration::from_secs(59));
            assert_eq!(
                service.execute(Operation::Seal, || clock.get()),
                Ok(Reply::Sealed {})
            );
            assert_eq!(events.borrow().sealed, 1);
            assert_eq!(events.borrow().inputs, [Input::Press]);
            assert_eq!(service.deadline, cap + DEFAULT_IDLE_EXIT);
            assert_eq!(
                service.execute(Operation::Finish, || clock.get()),
                Ok(Reply::Finished {
                    text: "synthetic phrase".into()
                })
            );
            assert_eq!(events.borrow().inputs, [Input::Press, Input::Release]);
        }
    }

    #[test]
    fn parent_eof_cancels_active_capture_and_emits_no_text() {
        let clock = Rc::new(Cell::new(Instant::now()));
        let events = Rc::default();
        let service = Service::new(factory(&clock, &events), || clock.get());
        let (tx, rx) = channel();
        tx.send(Message::Command(Request {
            op: Operation::Start,
        }))
        .unwrap();
        drop(tx);
        let mut out = Vec::new();
        serve(service, &rx, &mut out).unwrap();
        assert_eq!(out, b"{\"type\":\"started\"}\n");
        assert_eq!(events.borrow().inputs, [Input::Press, Input::Cancel]);
    }
}
