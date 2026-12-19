//! The handoff in the window: the command, the palette's agent list, the
//! dialog with the summary, and the «handed over from …» link of a
//! session's header. The model is [`super::Handoff`]; the lineage
//! [`super::Lineage`].
//!
//! `Ctrl+Alt+T` (or the palette's command) lists the agents in the palette;
//! choosing one opens the dialog, which waits for the summary, then shows
//! it in a field. `Ctrl+Enter` or the button hands over exactly the text in
//! the field; `Esc` cancels. The new session opens as soon as the list
//! shows it, and its header names the session it took over from.

use std::time::Instant;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use navak_core::model::{AgentKind, SessionId};

use super::{Answered, Handoff, Lineage, Press, Problem, Step};
use crate::commands::model::{Choice, Corpus, Entry};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::new_session::Availability;
use crate::sidebar::WINDOW_CONTEXT;
use crate::switches_view::agent_name;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};
use crate::window::MainWindow;

gpui_kit::actions!(
    handoff,
    [
        /// Hands the session in front over to another agent.
        HandOff,
        /// Opens the session the one in front was handed over from.
        OpenHandoffSource,
        /// Closes the handoff dialog.
        HandoffCancel,
    ]
);

/// The palette's tag while it lists the agents of a handoff.
pub const HANDOFF_PICKER: &str = "handoff-agents";
/// Key context of the dialog.
pub const DIALOG_CONTEXT: &str = "HandoffDialog";
/// Width of the dialog.
const DIALOG_PX: u16 = 640;
/// Height of the summary's field.
const FIELD_PX: u16 = 320;

/// The handoff's keys.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("ctrl-alt-t", HandOff, Some(WINDOW_CONTEXT)),
        KeyBinding::new("escape", HandoffCancel, Some(DIALOG_CONTEXT)),
    ]
}

/// A call for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct HandoffCommand(pub PanelRequest);

/// What the window acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffEvent {
    /// The agents' availability changed: the palette's list is drawn again.
    Agents,
    /// The new session exists.
    Done {
        /// The new session.
        session: SessionId,
        /// The one it took over from.
        from: SessionId,
    },
    /// A session's lineage became known: headers draw again.
    Lineage,
}

impl EventEmitter<HandoffCommand> for HandoffView {}
impl EventEmitter<HandoffEvent> for HandoffView {}

/// The dialog and the lineage. See the module documentation.
pub struct HandoffView {
    strings: &'static Strings,
    pub(crate) model: Handoff,
    pub(crate) lineage: Lineage,
    pub(crate) text: Entity<TextareaState>,
    focus_handle: FocusHandle,
    return_focus: Option<FocusHandle>,
    /// The operation whose summary is in the field.
    filled: Option<String>,
    _inputs: Vec<Subscription>,
    /// Checks the edited text for secrets once typing pauses.
    check_timer: Option<gpui_kit::Task<()>>,
    pub(crate) probe: Option<super::probe::HandoffProbe>,
}

/// The pause in typing after which the edited summary is checked.
const CHECK_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

impl HandoffView {
    /// Nothing under way.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(12, 12)
                .placeholder(strings.handoff.field)
        });
        let inputs = vec![cx.subscribe_in(&text, window, Self::on_text)];
        Self {
            strings,
            model: Handoff::new(),
            lineage: Lineage::default(),
            text,
            focus_handle: cx.focus_handle(),
            return_focus: None,
            filled: None,
            _inputs: inputs,
            check_timer: None,
            probe: None,
        }
    }

    /// Whether an answer is the dialog's or the lineage's.
    pub fn owns(request: RequestId) -> bool {
        Handoff::owns(request) || Lineage::owns(request)
    }

    /// The model.
    pub fn model(&self) -> &Handoff {
        &self.model
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(HandoffCommand(ask));
        }
    }

    /// Starts a handoff of `session`.
    pub fn start(&mut self, session: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
        let asks = self.model.start(session);
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// Asks for `session`'s lineage once.
    pub fn want_lineage(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        let ask = self.lineage.want(session);
        self.emit_all(ask, cx);
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Lineage::owns(request) {
            if self.lineage.on_answer(request, outcome).is_some() {
                cx.emit(HandoffEvent::Lineage);
            }
            return;
        }
        match self.model.on_answer(request, outcome) {
            Answered::Nothing => {}
            Answered::Agents => cx.emit(HandoffEvent::Agents),
            Answered::Dialog => {
                self.fill(window, cx);
                // The field may have changed while the check ran.
                self.check_text(cx);
            }
            Answered::Send(ask) => self.emit_all([ask], cx),
            Answered::Done { session, from } => {
                self.lineage.record(session.clone(), from.clone());
                self.closed(window, cx);
                cx.emit(HandoffEvent::Done { session, from });
            }
        }
        cx.notify();
    }

    /// Puts a fresh summary into the field, once per operation.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.model.shown() else {
            window.focus(&self.focus_handle, cx);
            return;
        };
        if self.filled.as_deref() == Some(shown.operation.as_str()) || shown.sent.is_some() {
            return;
        }
        self.filled = Some(shown.operation.clone());
        let text = shown.preview.text.clone();
        self.text.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
    }

    /// The dialog opens on the chosen agent (waiting for the summary).
    pub fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filled = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filled = None;
        let back = self.return_focus.take();
        if (self.focus_handle.contains_focused(window, cx)
            || self.text.read(cx).focus_handle(cx).is_focused(window))
            && let Some(back) = back
        {
            window.focus(&back, cx);
        }
    }

    /// `Esc` or «Cancel».
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.cancel();
        self.closed(window, cx);
        cx.notify();
    }

    /// «Hand over»; `held` says the key repeats.
    pub fn confirm(&mut self, held: bool, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().to_string();
        match self.model.confirm(&text, Instant::now(), held) {
            Press::Send(ask) | Press::Check(ask) => self.emit_all([ask], cx),
            Press::Ignored | Press::Refused | Press::Checking | Press::Warned => {}
        }
        cx.notify();
    }

    /// Asks the engine to check the field's text for secrets, unless it
    /// was checked or a check is under way.
    fn check_text(&mut self, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().to_string();
        let ask = self.model.text_changed(&text);
        self.emit_all(ask, cx);
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.retry_summary();
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn on_text(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `Enter` breaks the line; only `Ctrl+Enter` hands over.
        if let InputEvent::PressEnter {
            secondary: true, ..
        } = event
        {
            self.confirm(false, cx);
            return;
        }
        if let InputEvent::Change = event {
            // Checked once the typing pauses, not on every key.
            self.check_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CHECK_AFTER).await;
                let _ = this.update(cx, |this, cx| {
                    this.check_timer = None;
                    this.check_text(cx);
                    cx.notify();
                });
            }));
            cx.notify();
        }
    }

    /// A held `Ctrl+Enter` never reaches the field: its repeats are not
    /// presses.
    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if event.is_held && keystroke.key == "enter" && keystroke.modifiers.control {
            cx.stop_propagation();
        }
    }
}

/// The agent list of a handoff: every agent, those that cannot take a
/// session inert with the reason.
pub fn agent_corpus(strings: &Strings, model: &Handoff, current: Option<AgentKind>) -> Corpus {
    let s = &strings.agents;
    let waiting = model
        .asked
        .iter()
        .any(|(_, ask)| *ask == super::Asked::Providers);
    let mut entries: Vec<_> = model
        .agents()
        .iter()
        .filter(|(agent, _)| model.providers.is_none() || !agent.is_builtin())
        .map(|(agent, availability)| {
            let (detail, inert) = match availability {
                Availability::Checking => (s.checking, false),
                Availability::Ready if Some(*agent) == current => {
                    (strings.handoff.same_agent, false)
                }
                Availability::Ready => ("", false),
                Availability::Missing(missing) => (
                    crate::new_session::view::missing_text(strings, *missing),
                    true,
                ),
            };
            Entry {
                choice: Choice::Agent(*agent),
                title: agent_name(&strings.switches, *agent).to_owned(),
                detail: detail.to_owned(),
                words: match agent {
                    AgentKind::Claude => s.words_claude,
                    AgentKind::Codex => s.words_codex,
                    AgentKind::Other(id) => id.as_str(),
                }
                .to_owned(),
                group: None,
                inert: inert || waiting,
            }
        })
        .collect();
    if let Some(providers) = &model.providers {
        use navak_core::provider::ProviderStatus;
        let ready = providers
            .iter()
            .filter(|info| info.state.status == ProviderStatus::Connected)
            .count()
            + entries.iter().filter(|entry| !entry.inert).count();
        let mut choices: Vec<_> = providers
            .iter()
            .enumerate()
            .map(|(index, info)| {
                let connected = info.state.status == ProviderStatus::Connected;
                let detail = if connected && ready == 1 {
                    strings.handoff.only_provider
                } else if connected && info.id.is_custom() {
                    agent_name(&strings.switches, info.runtime)
                } else {
                    crate::settings_view::providers::status_words(
                        &strings.providers,
                        info.state.status,
                    )
                };
                Entry {
                    choice: info
                        .id
                        .builtin_agent()
                        .map(Choice::Agent)
                        .unwrap_or(Choice::Provider(index)),
                    title: info.name.clone(),
                    detail: detail.to_owned(),
                    words: info.id.as_str().to_owned(),
                    group: None,
                    inert: !connected,
                }
            })
            .collect();
        choices.append(&mut entries);
        return Corpus { entries: choices };
    }
    Corpus { entries }
}

/// The words for a problem.
pub fn problem_text(strings: &Strings, problem: Problem) -> String {
    let s = &strings.handoff;
    let reason = |error| crate::side_panel::view::reason(&strings.panels, error);
    match problem {
        Problem::Preview(error) => s.preview_failed.replace("{reason}", reason(error)),
        Problem::Create(ActionError::Unknown) => s.unsure.to_owned(),
        Problem::Create(error) => s.create_failed.replace("{reason}", reason(error)),
        Problem::Conflict => s.conflict.to_owned(),
        Problem::Empty => s.empty.to_owned(),
        Problem::TooLong => s.too_long.to_owned(),
    }
}

fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> gpui_kit::Div {
    div()
        .text_role(t.font.caption)
        .text_color(t.text.secondary)
        .child(text.into())
}

impl Render for HandoffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(probe) = &self.probe {
            probe.start(cx.entity(), window);
        }
        if !self.model.dialog_open() {
            return div().id("handoff-dialog").into_any_element();
        }
        // The summary is on screen from this frame: presses count after
        // a short while.
        self.model.mark_shown(Instant::now());
        let t = *cx.tokens();
        let s = &self.strings.handoff;
        let mut card = v_flex()
            .w(px_rems(DIALOG_PX))
            .max_w_full()
            .gap(t.space.sm)
            .p(t.space.md)
            .rounded(t.radius.md)
            .bg(t.surface.panel)
            .border_1()
            .border_color(t.border.hairline)
            .child(
                div()
                    .text_role(t.font.subtitle)
                    .text_color(t.text.primary)
                    .child(s.title),
            );
        let cancel = cx.entity();
        let cancel_button = Button::new("handoff-cancel")
            .ghost()
            .small()
            .label(s.cancel)
            .tooltip("Esc")
            .on_click(move |_, window, cx| cancel.update(cx, |this, cx| this.cancel(window, cx)));
        match self.model.step() {
            Step::Summary { to, .. } => {
                let failed = self.model.problem();
                let text = match failed {
                    Some(problem) => problem_text(self.strings, problem),
                    None => s
                        .preparing
                        .replace("{agent}", agent_name(&self.strings.switches, *to)),
                };
                let retry = cx.entity();
                card = card.child(caption(&t, text)).child(
                    h_flex()
                        .justify_end()
                        .gap(t.space.sm)
                        .child(cancel_button)
                        .when(failed.is_some(), |row| {
                            row.child(
                                Button::new("handoff-retry")
                                    .primary()
                                    .small()
                                    .label(s.retry)
                                    .on_click(move |_, _, cx| {
                                        retry.update(cx, |this, cx| this.retry(cx));
                                    }),
                            )
                        }),
                );
            }
            Step::Preview(shown) => {
                let mut notes = vec![s.heading.to_owned()];
                if shown.preview.truncated {
                    notes.push(s.truncated.to_owned());
                }
                if shown.preview.redacted > 0 {
                    notes.push(
                        s.redacted
                            .replace("{n}", &shown.preview.redacted.to_string()),
                    );
                }
                if let Some(path) = &shown.preview.history_path {
                    notes.push(s.history.replace("{path}", path));
                }
                notes.push(s.same_folder.to_owned());
                let sending = self.model.sending();
                let current = self.text.read(cx).value().to_string();
                let warns = !shown.unsure && shown.warns(&current);
                let checking = shown.checking.is_some() && shown.send_after_check.is_some();
                let label = if sending {
                    s.sending.to_owned()
                } else if shown.unsure {
                    s.repeat.to_owned()
                } else if warns && shown.warned.as_deref() == Some(current.as_str()) {
                    s.secret_confirm.to_owned()
                } else {
                    let name = shown.preview.provider.as_ref().map_or_else(
                        || agent_name(&self.strings.switches, shown.to),
                        |id| {
                            self.model
                                .providers
                                .as_ref()
                                .and_then(|list| list.iter().find(|info| &info.id == id))
                                .map_or(id.as_str(), |info| info.name.as_str())
                        },
                    );
                    s.confirm.replace("{agent}", name)
                };
                let confirm = cx.entity();
                card = card
                    .children(notes.into_iter().map(|note| caption(&t, note)))
                    .child(
                        div()
                            .h(px_rems(FIELD_PX))
                            .rounded(t.radius.md)
                            .border_1()
                            .border_color(t.border.control)
                            .child(
                                Textarea::new(&self.text)
                                    .appearance(false)
                                    .size_full()
                                    .px(t.space.sm)
                                    .py(t.space.xs)
                                    .text_role(t.font.body),
                            ),
                    )
                    .when(warns, |card| {
                        card.child(
                            div()
                                .id("handoff-secret")
                                .px(t.space.xs)
                                .py(t.space.xs)
                                .rounded(t.radius.sm)
                                .bg(t.attention.row)
                                .text_role(t.font.caption)
                                .text_color(t.attention.text)
                                .child(s.secret_warning),
                        )
                    })
                    .when(checking, |card| card.child(caption(&t, s.checking)))
                    .children(self.model.problem().map(|problem| {
                        div()
                            .px(t.space.xs)
                            .py(t.space.xs)
                            .rounded(t.radius.sm)
                            .bg(t.attention.row)
                            .text_role(t.font.caption)
                            .text_color(t.attention.text)
                            .child(problem_text(self.strings, problem))
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(t.space.sm)
                            .child(caption(&t, s.keys).flex_1())
                            .child(cancel_button)
                            .child(
                                Button::new("handoff-confirm")
                                    .primary()
                                    .small()
                                    .label(label)
                                    .tooltip("Ctrl+Enter")
                                    .disabled(sending)
                                    .on_click(move |_, _, cx| {
                                        confirm.update(cx, |this, cx| this.confirm(false, cx));
                                    }),
                            ),
                    );
            }
            Step::Closed | Step::Agent { .. } => {}
        }
        let _ = window;
        div()
            .id("handoff-dialog")
            .key_context(DIALOG_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &HandoffCancel, window, cx| this.cancel(window, cx)))
            .capture_key_down(
                cx.listener(|this, event: &KeyDownEvent, _, cx| this.on_key(event, cx)),
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.surface.canvas.opacity(0.7))
            .aria_label(s.title)
            .child(card)
            .into_any_element()
    }
}

/// The files panel and the handoff dialog of a new window, with the
/// subscriptions that take their calls to the bridge and their events to
/// the window.
pub fn attach_files_and_handoff(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> (
    Entity<crate::files_view::FilesView>,
    Entity<HandoffView>,
    Vec<Subscription>,
) {
    let files = cx.new(|cx| crate::files_view::FilesView::new(strings, cx));
    let handoff = cx.new(|cx| HandoffView::new(strings, window, cx));
    let subscriptions = vec![
        cx.subscribe(
            &files,
            |this, _, command: &crate::files_view::FilesCommand, cx| {
                this.send_files(command.0.clone(), cx);
            },
        ),
        cx.subscribe_in(
            &handoff,
            window,
            |this, _, command: &HandoffCommand, window, cx| {
                this.send_handoff(command.0.clone(), window, cx);
            },
        ),
        cx.subscribe_in(
            &handoff,
            window,
            |this, _, event: &HandoffEvent, window, cx| {
                this.handoff_event(event, window, cx);
            },
        ),
    ];
    (files, handoff, subscriptions)
}

impl MainWindow {
    /// Arms the handoff check (`--handoff-act=…`): it starts once a session
    /// shows in front.
    pub fn with_handoff_checks(
        self,
        steps: Option<Vec<super::probe::HandoffStep>>,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(steps) = steps {
            let probe = super::probe::HandoffProbe::new(steps, cx.entity().downgrade());
            self.handoff
                .update(cx, |handoff, _| handoff.probe = Some(probe));
        }
        self
    }

    /// The handoff, for probes.
    pub fn handoff(&self) -> &Entity<HandoffView> {
        &self.handoff
    }

    /// `Ctrl+Alt+T`: the agents of a handoff of the session in front, in
    /// the palette.
    pub(crate) fn hand_off(&mut self, _: &HandOff, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.layout().focused().session.clone() else {
            return;
        };
        let handoff = self.handoff.clone();
        handoff.update(cx, |handoff, cx| handoff.start(session, window, cx));
        if self.handoff.read(cx).model.picking() {
            self.show_handoff_agents(window, cx);
        }
    }

    fn show_handoff_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handoff = self.handoff.read(cx);
        let Step::Agent { session } = handoff.model.step() else {
            return;
        };
        let summary = self.sidebar().read(cx).summary_of(session);
        let title = summary.map_or_else(|| session.as_str().to_owned(), |s| s.title.clone());
        let current = summary.map(|s| s.agent);
        let corpus = agent_corpus(self.strings(), &handoff.model, current);
        let prompt = SharedString::from(
            self.strings()
                .handoff
                .choose_agent
                .replace("{title}", &title),
        );
        let palette = self.palette().clone();
        palette.update(cx, |palette, cx| {
            palette.open_picker(corpus, HANDOFF_PICKER, prompt, window, cx);
        });
    }

    /// Whether the palette's agent list is a handoff's.
    pub(crate) fn handoff_picking(&self, cx: &gpui_kit::App) -> bool {
        self.handoff.read(cx).model.picking()
    }

    /// A new session's list takes the palette: a handoff's list is gone.
    pub(crate) fn handoff_cancel_picking(&mut self, cx: &mut Context<Self>) {
        self.handoff
            .update(cx, |handoff, _| handoff.model.cancel_picking());
    }

    /// The palette's handoff list chose `agent`.
    pub(crate) fn handoff_agent(
        &mut self,
        agent: AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = self
            .handoff
            .update(cx, |handoff, _| handoff.model.choose(agent));
        self.handoff_chosen(chosen, window, cx);
    }

    pub(crate) fn handoff_provider(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = self
            .handoff
            .update(cx, |handoff, _| handoff.model.choose_provider(index));
        self.handoff_chosen(chosen, window, cx);
    }

    fn handoff_chosen(
        &mut self,
        chosen: Result<Option<PanelRequest>, crate::new_session::Missing>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match chosen {
            Ok(ask) => {
                let handoff = self.handoff.clone();
                handoff.update(cx, |handoff, cx| {
                    handoff.emit_all(ask, cx);
                    handoff.opened(window, cx);
                });
            }
            // The palette keeps an inert row open; a refusal that came
            // after the row was drawn shows the list again.
            Err(_) => self.show_handoff_agents(window, cx),
        }
    }

    /// Passes a call of the handoff to the bridge; one that cannot go is
    /// answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_handoff(
        &mut self,
        request: PanelRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let this = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.handoff_answered(id, Err(ActionError::Unavailable), window, cx);
                });
            });
        }
    }

    /// The engine answered a call of the handoff or the lineage.
    pub(crate) fn handoff_answered(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handoff = self.handoff.clone();
        handoff.update(cx, |handoff, cx| {
            handoff.on_answer(request, outcome, window, cx);
        });
    }

    /// What the dialog asks of the window.
    pub(crate) fn handoff_event(
        &mut self,
        event: &HandoffEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            HandoffEvent::Agents => {
                if self.palette().read(cx).picker() == Some(HANDOFF_PICKER) {
                    let handoff = self.handoff.read(cx);
                    let current = match handoff.model.step() {
                        Step::Agent { session } => {
                            self.sidebar().read(cx).summary_of(session).map(|s| s.agent)
                        }
                        _ => None,
                    };
                    let corpus = agent_corpus(self.strings(), &handoff.model, current);
                    let palette = self.palette().clone();
                    palette.update(cx, |palette, cx| palette.refresh(corpus, window, cx));
                }
            }
            HandoffEvent::Done { .. } => {
                self.refresh_worktrees(cx);
                self.open_handed_off(window, cx);
                self.lineage_changed(cx);
            }
            HandoffEvent::Lineage => self.lineage_changed(cx),
        }
    }

    /// Opens the session a handoff created once the list shows it.
    pub(crate) fn open_handed_off(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.handoff.read(cx).model.to_open().cloned() else {
            return;
        };
        let sidebar = self.sidebar().clone();
        let opened = sidebar.update(cx, |sidebar, cx| sidebar.pick_id(id.as_str(), window, cx));
        if opened {
            self.handoff.update(cx, |handoff, _| handoff.model.opened());
        }
    }

    /// The session `id` was handed over from, with its title, once known.
    pub(crate) fn handed_from_of(
        &self,
        id: &SessionId,
        cx: &gpui_kit::App,
    ) -> Option<(SessionId, SharedString)> {
        let from = self.handoff.read(cx).lineage.from_of(id)?.clone();
        let title = self
            .sidebar()
            .read(cx)
            .summary_of(&from)
            .map_or_else(|| from.as_str().to_owned(), |s| s.title.clone());
        Some((from, title.into()))
    }

    /// Asks once which session `id` was handed over from.
    pub(crate) fn want_lineage(&mut self, id: &SessionId, cx: &mut Context<Self>) {
        let id = id.clone();
        self.handoff
            .update(cx, |handoff, cx| handoff.want_lineage(&id, cx));
    }

    /// The lineage changed: each pane's header names its source again.
    pub(crate) fn lineage_changed(&mut self, cx: &mut Context<Self>) {
        let shown: Vec<(
            gpui_kit::Entity<crate::feed_view::FeedView>,
            Option<SessionId>,
        )> = self
            .layout()
            .panes()
            .iter()
            .filter_map(|entry| {
                let pane = self.pane(entry.slot)?;
                Some((pane.feed.clone(), entry.session.clone()))
            })
            .collect();
        for (feed, session) in shown {
            let from = session.and_then(|id| self.handed_from_of(&id, cx));
            feed.update(cx, |feed, cx| feed.set_handed_from(from, cx));
        }
    }

    /// Opens the session the one in front was handed over from.
    pub(crate) fn open_handoff_source(
        &mut self,
        _: &OpenHandoffSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(front) = self.layout().focused().session.clone() else {
            return;
        };
        let Some(from) = self.handoff.read(cx).lineage.from_of(&front).cloned() else {
            return;
        };
        let sidebar = self.sidebar().clone();
        sidebar.update(cx, |sidebar, cx| sidebar.pick_id(from.as_str(), window, cx));
    }
}
