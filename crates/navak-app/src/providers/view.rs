//! The providers' state as the window holds it: the model
//! ([`super::ProvidersBoard`]) and the form's four fields. The settings
//! section draws from it (`settings_view::providers`); calls for the engine
//! leave as [`ProvidersCommand`]s and the window routes the answers back.
//!
//! The key field is masked. Its text is read only to build the save or check
//! request and is emptied as soon as the form closes.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, Focusable as _, Subscription, Window,
};

use super::{Draft, Effect, Field, Opt, ProvidersBoard};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;

/// Opens the form with made-up text when the providers section is shown, for
/// pictures; only in a window run off screen (`NAVAK_TEST_OFFSCREEN=1`).
pub const TEST_FORM_ENV: &str = "NAVAK_TEST_PROVIDER_FORM";

/// What the providers ask of the window.
#[derive(Clone, Debug)]
pub enum ProvidersCommand {
    /// A call for the engine.
    Call(PanelRequest),
}

impl EventEmitter<ProvidersCommand> for ProvidersPage {}

/// The providers' model and the form's fields. See the module documentation.
pub struct ProvidersPage {
    pub(crate) strings: &'static Strings,
    pub(crate) board: ProvidersBoard,
    inputs: Vec<(Field, Entity<InputState>)>,
    /// The made-up form is still to be opened (pictures only).
    sample_form: bool,
    _inputs: Vec<Subscription>,
}

impl ProvidersPage {
    /// Nothing read, the form closed.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = &strings.providers;
        let mut inputs = Vec::new();
        let mut subscriptions = Vec::new();
        for field in Field::ALL {
            let placeholder = match field {
                Field::Name => s.field_name_placeholder,
                Field::Url => "https://",
                Field::Key => s.field_key_placeholder,
                Field::Models => s.field_models_placeholder,
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(field == Field::Key)
            });
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.save(window, cx);
                    }
                },
            ));
            inputs.push((field, input));
        }
        let sample_form = std::env::var("NAVAK_TEST_OFFSCREEN").ok().as_deref() == Some("1")
            && std::env::var(TEST_FORM_ENV).ok().as_deref() == Some("1");
        Self {
            strings,
            board: ProvidersBoard::new(),
            inputs,
            sample_form,
            _inputs: subscriptions,
        }
    }

    /// Whether `request` is one of the providers'.
    pub fn owns(request: RequestId) -> bool {
        ProvidersBoard::owns(request)
    }

    /// The model.
    pub fn board(&self) -> &ProvidersBoard {
        &self.board
    }

    /// The field's input.
    pub fn input(&self, field: Field) -> Option<&Entity<InputState>> {
        self.inputs
            .iter()
            .find(|(at, _)| *at == field)
            .map(|(_, input)| input)
    }

    fn draft(&self, cx: &Context<Self>) -> Draft {
        let text = |field| {
            self.input(field)
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default()
        };
        Draft {
            name: text(Field::Name),
            url: text(Field::Url),
            key: text(Field::Key),
            models: text(Field::Models),
        }
    }

    fn fill(&self, draft: &Draft, window: &mut Window, cx: &mut Context<Self>) {
        for (field, input) in &self.inputs {
            let value = match field {
                Field::Name => draft.name.clone(),
                Field::Url => draft.url.clone(),
                Field::Key => draft.key.clone(),
                Field::Models => draft.models.clone(),
            };
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        if let Some(input) = self.input(Field::Key) {
            let placeholder = if self
                .board
                .form()
                .and_then(|form| form.editing.as_ref())
                .is_some_and(|editing| editing.has_key)
            {
                self.strings.providers.field_key_stored
            } else {
                self.strings.providers.field_key_placeholder
            };
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
    }

    /// Puts the keyboard in `field`.
    pub fn focus(&self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.input(field) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Whether one of the form's fields has the keyboard.
    pub fn focused_field(&self, window: &Window, cx: &gpui_kit::App) -> Option<Field> {
        self.inputs
            .iter()
            .find(|(_, input)| input.read(cx).focus_handle(cx).is_focused(window))
            .map(|(field, _)| *field)
    }

    fn run(&mut self, effect: Effect, window: &mut Window, cx: &mut Context<Self>) {
        match effect {
            Effect::None => {}
            Effect::Call(request) => cx.emit(ProvidersCommand::Call(request)),
            Effect::FormOpened(draft) => {
                self.fill(&draft, window, cx);
                self.focus(Field::Name, window, cx);
            }
            Effect::Focus(field) => self.focus(field, window, cx),
            Effect::FormClosed => self.fill(&Draft::default(), window, cx),
            Effect::SignIn(agent) => {
                // Opening a console touches the disk and starts a process: off the
                // interface thread.
                let start = cx
                    .background_executor()
                    .spawn(async move { super::sign_in::start(agent) });
                cx.spawn(async move |this, cx| {
                    let outcome = start.await;
                    let _ = this.update(cx, |page, cx| {
                        page.board.sign_in_opened(agent, outcome);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// The section came on screen: read the list.
    pub fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for ask in self.board.read_all() {
            cx.emit(ProvidersCommand::Call(ask));
        }
        if std::mem::take(&mut self.sample_form) {
            // The form at rest: filled, no field holding the keyboard.
            let _ = self.board.open_sample_form();
            let sample = Draft {
                name: "ledger-app relay".to_owned(),
                url: "https://llm.ledger-app.test/anthropic".to_owned(),
                key: "sample-not-a-real-key".to_owned(),
                models: "ledger-large, ledger-small".to_owned(),
            };
            self.fill(&sample, window, cx);
        }
        cx.notify();
    }

    /// The section left the screen (another section, or the settings
    /// closed): the form closes and its fields, the key among them, empty.
    pub fn hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let effect = self.board.close_form();
        self.run(effect, window, cx);
    }

    /// Whether `event` concerns the providers.
    pub fn wants(event: &navak_ipc::Event) -> bool {
        ProvidersBoard::wants(event)
    }

    /// An event [`Self::wants`].
    pub fn on_event(&mut self, event: &navak_ipc::Event, cx: &mut Context<Self>) {
        if let Some(ask) = self.board.on_event(event) {
            cx.emit(ProvidersCommand::Call(ask));
        }
        cx.notify();
    }

    /// `Enter` or a click on `opt`.
    pub fn activate(&mut self, opt: &Opt, window: &mut Window, cx: &mut Context<Self>) {
        let effect = match opt {
            Opt::Save => {
                let draft = self.draft(cx);
                self.board.save(&draft)
            }
            Opt::CheckDraft => {
                let draft = self.draft(cx);
                self.board.check_draft(&draft)
            }
            Opt::Cancel => self.board.close_form(),
            other => self.board.activate(other),
        };
        self.run(effect, window, cx);
    }

    /// Saves the form (`Enter` in a field).
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(&Opt::Save, window, cx);
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answered = self.board.on_answer(request, outcome);
        if std::env::var("NAVAK_TEST_OFFSCREEN").ok().as_deref() == Some("1") {
            // For scenario scripts: what the screen shows after each answer.
            println!("PROVIDERS {}", self.board.summary());
        }
        for call in answered.calls {
            cx.emit(ProvidersCommand::Call(call));
        }
        if answered.form_closed {
            self.fill(&Draft::default(), window, cx);
        }
        cx.notify();
    }
}

/// Makes the providers' state and routes its calls to the bridge.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<ProvidersPage>, Subscription) {
    let page = cx.new(|cx| ProvidersPage::new(strings, window, cx));
    let subscription = cx.subscribe_in(
        &page,
        window,
        |this, _, command: &ProvidersCommand, window, cx| match command {
            ProvidersCommand::Call(request) => this.send_providers(request.clone(), window, cx),
        },
    );
    (page, subscription)
}

impl crate::window::MainWindow {
    /// Passes a call of the providers to the bridge; one that cannot go is
    /// answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_providers(
        &mut self,
        request: PanelRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let page = self.providers.clone();
            cx.defer_in(window, move |_, window, cx| {
                page.update(cx, |page, cx| {
                    page.on_answer(id, Err(ActionError::Unavailable), window, cx);
                });
            });
        }
    }
}
