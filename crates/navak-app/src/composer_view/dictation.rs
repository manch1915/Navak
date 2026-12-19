//! A take belongs to one open field. Its id survives neither a send nor a
//! change of draft. All fields in a window allocate from the same counter.

use std::{cell::Cell, num::NonZeroU64, rc::Rc};

use gpui_kit::{App, Context, EventEmitter, Window};
use navak_ipc::{DictationModel, DictationProblem, DictationReply, DictationRequest};

use super::ComposerView;
use crate::engine::RequestId;
use crate::voice_models::SelectedModel;

#[cfg(test)]
mod tests;

const ID_RANGE: u64 = 1 << 63;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Labels {
    pub(super) start: &'static str,
    pub(super) finish: &'static str,
    pub(super) transcribing: &'static str,
    starting: &'static str,
    recording: &'static str,
    restoring: &'static str,
    busy: &'static str,
    backend: &'static str,
    model: &'static str,
    detector: &'static str,
    microphone: &'static str,
    dictionary: &'static str,
    failed: &'static str,
}

pub(crate) const EN: Labels = Labels {
    start: "Start local dictation · Win+H for Windows voice typing",
    finish: "Finish dictation · Esc to discard",
    transcribing: "Transcribing · Esc to discard",
    starting: "Starting microphone…",
    recording: "Recording",
    restoring: "Reading the saved model. Try again in a moment.",
    busy: "Microphone in use. Finish the other recording and try again.",
    backend: "Local dictation is unavailable. Use Win+H for Windows voice typing.",
    model: "Download the selected voice model in Settings → Updates.",
    detector: "Download the speech detector again in Settings → Updates.",
    microphone: "Check your microphone and its permissions in Windows settings.",
    dictionary: "Check replacements.toml in the voice folder and try again.",
    failed: "Dictation failed. Try again or use Win+H.",
};

pub(crate) const RU: Labels = Labels {
    start: "Начать диктовку · Win+H для голосового ввода Windows",
    finish: "Завершить диктовку · Esc для отмены",
    transcribing: "Распознавание · Esc для отмены",
    starting: "Включаем микрофон…",
    recording: "Идёт запись",
    restoring: "Читаем настройки модели. Попробуйте ещё раз через секунду.",
    busy: "Микрофон занят. Завершите другую запись и попробуйте ещё раз.",
    backend: "Локальная диктовка недоступна. Нажмите Win+H для голосового ввода Windows.",
    model: "Скачайте выбранную голосовую модель в настройках, в разделе «Обновления».",
    detector: "Заново скачайте детектор речи в разделе «Настройки → Обновления».",
    microphone: "Проверьте микрофон и доступ к нему в параметрах Windows.",
    dictionary: "Проверьте replacements.toml в папке голосового ввода и повторите попытку.",
    failed: "Не удалось распознать речь. Попробуйте ещё раз или нажмите Win+H.",
};

impl Labels {
    pub(super) fn status(&self, state: State) -> Option<&'static str> {
        Some(match state {
            State::Idle => return None,
            State::Starting(_) => self.starting,
            State::Finishing(_) => self.transcribing,
            State::Recording(_) => self.recording,
            State::Restoring => self.restoring,
            State::Error(problem) => match problem {
                DictationProblem::Busy => self.busy,
                DictationProblem::BackendUnavailable => self.backend,
                DictationProblem::ModelUnavailable => self.model,
                DictationProblem::DetectorUnavailable => self.detector,
                DictationProblem::MicrophoneUnavailable => self.microphone,
                DictationProblem::DictionaryUnavailable => self.dictionary,
                DictationProblem::Failed => self.failed,
            },
        })
    }
}

pub(crate) fn request_id(request: DictationRequest) -> RequestId {
    let (take, op) = match request {
        DictationRequest::Start { take, .. } => (take, 0),
        DictationRequest::Finish { take } => (take, 1),
        DictationRequest::Cancel { take } => (take, 2),
    };
    RequestId(ID_RANGE | take.get() << 2 | op)
}

pub(crate) fn owns(request: RequestId) -> bool {
    request.0 & ID_RANGE != 0
}

#[derive(Clone)]
pub(crate) struct Controls {
    last: Rc<Cell<u64>>,
    model: SelectedModel,
}

impl Controls {
    pub(crate) fn new(model: SelectedModel) -> Self {
        Self {
            last: Rc::default(),
            model,
        }
    }

    fn next(&self) -> Option<NonZeroU64> {
        let next = self.last.get() + 1;
        if next >= ID_RANGE >> 2 {
            return None;
        }
        self.last.set(next);
        NonZeroU64::new(next)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Idle,
    Starting(NonZeroU64),
    Recording(NonZeroU64),
    Finishing(NonZeroU64),
    Restoring,
    Error(DictationProblem),
}

impl State {
    pub(super) fn take(self) -> Option<NonZeroU64> {
        match self {
            Self::Starting(take) | Self::Recording(take) | Self::Finishing(take) => Some(take),
            _ => None,
        }
    }

    fn toggle(
        &mut self,
        start: impl FnOnce() -> Result<(NonZeroU64, DictationModel), State>,
    ) -> Option<DictationRequest> {
        match *self {
            Self::Starting(take) | Self::Recording(take) => {
                *self = Self::Finishing(take);
                Some(DictationRequest::Finish { take })
            }
            Self::Finishing(_) => None,
            _ => match start() {
                Ok((take, model)) => {
                    *self = Self::Starting(take);
                    Some(DictationRequest::Start { take, model })
                }
                Err(state) => {
                    *self = state;
                    None
                }
            },
        }
    }

    fn cancel(&mut self) -> Option<DictationRequest> {
        std::mem::take(self)
            .take()
            .map(|take| DictationRequest::Cancel { take })
    }

    /// An acknowledgement may arrive after a second click, a cancellation,
    /// or the start of a new take. Only the expected operation may advance it.
    fn answer(&mut self, request: RequestId, reply: DictationReply) -> Outcome {
        let Some(take) = self.take() else {
            return Outcome::None;
        };
        let expected = match *self {
            Self::Starting(_) => RequestId(ID_RANGE | take.get() << 2),
            Self::Finishing(_) => request_id(DictationRequest::Finish { take }),
            _ => return Outcome::None,
        };
        if request != expected {
            return Outcome::None;
        }
        match (*self, reply) {
            (Self::Starting(_), DictationReply::Recording) => {
                *self = Self::Recording(take);
            }
            (Self::Finishing(_), DictationReply::Finished { text }) => {
                *self = Self::Idle;
                if !text.trim().is_empty() {
                    return Outcome::Insert(text);
                }
            }
            (_, DictationReply::Unavailable { reason }) => *self = Self::Error(reason),
            (_, DictationReply::Cancelled) => *self = Self::Idle,
            _ => {
                *self = Self::Error(DictationProblem::Failed);
                return Outcome::Request(DictationRequest::Cancel { take });
            }
        }
        Outcome::None
    }
}

#[derive(PartialEq, Eq)]
enum Outcome {
    None,
    Insert(String),
    Request(DictationRequest),
}

impl EventEmitter<DictationRequest> for ComposerView {}

impl ComposerView {
    pub(crate) fn dictation_state(&self) -> &'static str {
        match self.voice {
            State::Idle => "idle",
            State::Starting(_) => "starting",
            State::Recording(_) => "recording",
            State::Finishing(_) => "finishing",
            State::Restoring => "restoring",
            State::Error(_) => "error",
        }
    }

    pub(crate) fn connect_dictation(&mut self, controls: Controls) {
        self.voice_controls = Some(controls);
    }

    pub(super) fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_focus(window, cx);
        if self.voice.take().is_none() && (self.session().is_none() || !self.editable(cx)) {
            return;
        }
        let request = self.voice.toggle(|| {
            let controls = self
                .voice_controls
                .as_ref()
                .ok_or(State::Error(DictationProblem::BackendUnavailable))?;
            let model = controls.model.get().ok_or(State::Restoring)?;
            let take = controls
                .next()
                .ok_or(State::Error(DictationProblem::Failed))?;
            Ok((take, model))
        });
        if let Some(request) = request {
            cx.emit(request);
        }
        cx.notify();
    }

    /// Used directly on pane removal, when its subscriptions go away too.
    pub(crate) fn abandon_dictation(&mut self, cx: &mut Context<Self>) -> Option<DictationRequest> {
        if self.voice != State::Idle {
            cx.notify();
        }
        self.voice.cancel()
    }

    pub(crate) fn cancel_dictation(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(cancel) = self.abandon_dictation(cx) else {
            return false;
        };
        cx.emit(cancel);
        true
    }

    pub(crate) fn awaits_dictation(&self, request: RequestId) -> bool {
        self.voice
            .take()
            .is_some_and(|take| take.get() == (request.0 & !ID_RANGE) >> 2)
    }

    pub(crate) fn dictation_failed(&mut self, cx: &mut Context<Self>) {
        // Delivery failed or its outcome was unknown. Release the microphone
        // even when Finish itself could not enter the bridge's queue.
        self.cancel_dictation(cx);
        self.voice = State::Error(DictationProblem::BackendUnavailable);
        cx.notify();
    }

    pub(crate) fn dictation_answer(
        &mut self,
        request: RequestId,
        reply: DictationReply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.voice.answer(request, reply) {
            Outcome::None => {}
            Outcome::Insert(text) if self.can_insert_dictation(cx) => {
                self.type_text(&text, window, cx)
            }
            Outcome::Insert(_) => {}
            Outcome::Request(op) => cx.emit(op),
        }
        cx.notify();
    }

    fn can_insert_dictation(&self, cx: &App) -> bool {
        self.session()
            .is_some_and(|id| !self.desk.is_sending_from(id))
            && !self.link_down
            && !self.input.read(cx).is_composing()
    }
}
