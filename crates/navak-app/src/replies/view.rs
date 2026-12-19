//! The client replies as GPUI draws them: a card beside the feed with the
//! list of replies, the highlighted reply's steps, text, translation and
//! facts, and the owner's buttons; or the form of a new reply or a new text.
//! The model is [`super::Replies`]; keys and clicks here only call it and
//! pass what it asks of the engine out as [`RepliesCommand`]s.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Alt+Y` (and the palette's "Client replies")
//! shows the card or hides it; the palette's "Replies of this session"
//! shows the session in front only. In the list `F` facts checked, `R`
//! proofread, `E` edit, `A` approve, `N` new, `O` the outbox, `Esc` close.

use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use navak_core::model::SessionId;
use navak_ipc::{Event, ReplyView};

use super::strings::{problem_text, stage_index, step_index};
use super::{DraftFields, Form, OwnerStep, Problem, Replies};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::panel_frame as frame;
use crate::panel_frame::ActionKind;
use crate::requests::display::label;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};

gpui_kit::actions!(
    replies,
    [
        /// Shows the client replies, or hides them.
        ShowReplies,
        /// Shows the replies of the session in front.
        ShowSessionReplies,
        /// The next reply.
        RepliesNext,
        /// The previous reply.
        RepliesPrevious,
        /// The owner went through the facts.
        RepliesCheckFacts,
        /// The owner proofread the text.
        RepliesProofread,
        /// A new text of the reply.
        RepliesEdit,
        /// Approves the text shown: it goes to the outbox.
        RepliesApprove,
        /// A new reply of the session in front.
        RepliesNew,
        /// Opens the outbox, where the approved text waits.
        RepliesOpenOutbox,
        /// Closes the replies.
        RepliesClose,
        /// Saves the form.
        RepliesSave,
        /// Leaves the form without saving.
        RepliesCancel,
        /// The next field of the form.
        RepliesNextField,
        /// The previous field.
        RepliesPreviousField,
    ]
);

/// Key context of the list.
pub const LIST_CONTEXT: &str = "Replies";
/// Key context of the form.
pub const FORM_CONTEXT: &str = "RepliesForm";
/// The card's key: Y for "you reply".
pub const SHOW_KEYS: &str = "ctrl-alt-y";
/// Width of the card.
const PANEL_PX: u16 = 420;

/// Every binding of the replies.
pub fn bindings() -> Vec<KeyBinding> {
    let list = Some(LIST_CONTEXT);
    let form = Some(FORM_CONTEXT);
    vec![
        KeyBinding::new(SHOW_KEYS, ShowReplies, Some(WINDOW_CONTEXT)),
        KeyBinding::new("down", RepliesNext, list),
        KeyBinding::new("up", RepliesPrevious, list),
        KeyBinding::new("f", RepliesCheckFacts, list),
        KeyBinding::new("r", RepliesProofread, list),
        KeyBinding::new("e", RepliesEdit, list),
        KeyBinding::new("a", RepliesApprove, list),
        KeyBinding::new("n", RepliesNew, list),
        KeyBinding::new("o", RepliesOpenOutbox, list),
        KeyBinding::new("escape", RepliesClose, list),
        KeyBinding::new("ctrl-enter", RepliesSave, form),
        KeyBinding::new("escape", RepliesCancel, form),
        KeyBinding::new("tab", RepliesNextField, form),
        KeyBinding::new("shift-tab", RepliesPreviousField, form),
    ]
}

/// Registers the replies' keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The replies' window-wide commands on `element`, the window's root.
pub fn window_keys(view: &Entity<RepliesView>, element: Div) -> Div {
    let all = view.clone();
    let session = view.clone();
    element
        .on_action(move |_: &ShowReplies, window, cx| {
            all.update(cx, |this, cx| this.toggle(None, window, cx));
        })
        .on_action(move |_: &ShowSessionReplies, window, cx| {
            session.update(cx, |this, cx| {
                let front = this.model.front().cloned();
                if front.is_some() {
                    this.show(front, window, cx);
                }
            });
        })
}

/// A call for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct RepliesCommand(pub PanelRequest);

impl EventEmitter<RepliesCommand> for RepliesView {}

/// The fields of the form.
struct Fields {
    channel: Entity<InputState>,
    recipient: Entity<InputState>,
    language: Entity<InputState>,
    text: Entity<TextareaState>,
    translation: Entity<TextareaState>,
    facts: Entity<TextareaState>,
    notes: Entity<InputState>,
}

/// The card. See the module documentation.
pub struct RepliesView {
    pub(crate) strings: &'static Strings,
    pub(crate) model: Replies,
    pub(crate) focus_handle: FocusHandle,
    form_focus: FocusHandle,
    fields: Fields,
    return_focus: Option<FocusHandle>,
}

impl RepliesView {
    /// A closed card.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = &strings.replies;
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let area = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 6)
                    .placeholder(placeholder)
            })
        };
        let fields = Fields {
            channel: input("gmail", window, cx),
            recipient: input(s.fields[1], window, cx),
            language: input("en", window, cx),
            text: area(s.fields[3], window, cx),
            translation: area(s.fields[4], window, cx),
            facts: area(s.facts_placeholder, window, cx),
            notes: input(s.fields[6], window, cx),
        };
        Self {
            strings,
            model: Replies::new(),
            focus_handle: cx.focus_handle(),
            form_focus: cx.focus_handle(),
            fields,
            return_focus: None,
        }
    }

    /// The model.
    pub fn model(&self) -> &Replies {
        &self.model
    }

    /// Whether an answer is the replies'.
    pub fn owns(request: RequestId) -> bool {
        Replies::owns(request)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &Event) -> bool {
        matches!(event, Event::ReplyChanged(_))
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(RepliesCommand(ask));
        }
    }

    // --- From the window -------------------------------------------------------

    /// The session in front is `session` now.
    pub fn follow(&mut self, session: Option<SessionId>) {
        self.model.follow(session);
    }

    /// The link is up again: an open list is read again.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        if self.model.is_open() {
            let scope = self.model.scope().cloned();
            let ask = self.model.open(scope);
            self.emit_all([ask], cx);
        }
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_form = self.model.form().is_some();
        let ask = self.model.on_answer(request, outcome);
        self.emit_all(ask, cx);
        if had_form && self.model.form().is_none() && self.model.is_open() {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    /// `reply.changed`.
    pub fn on_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        if let Event::ReplyChanged(view) = event {
            self.model.on_changed((**view).clone());
            cx.notify();
        }
    }

    // --- Showing ---------------------------------------------------------------

    /// Shows or hides the card of `scope`.
    pub fn toggle(
        &mut self,
        scope: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.is_open() && self.model.scope() == scope.as_ref() {
            self.hide(window, cx);
        } else {
            self.show(scope, window, cx);
        }
    }

    /// Shows the replies of `scope` with focus in the list.
    pub fn show(&mut self, scope: Option<SessionId>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx)
            && !self.form_focus.contains_focused(window, cx)
        {
            self.return_focus = window.focused(cx);
        }
        let ask = self.model.open(scope);
        self.emit_all([ask], cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Hides the card; focus goes back where it was.
    pub fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close();
        if let Some(back) = self.return_focus.take() {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    fn act(&mut self, step: OwnerStep, window: &mut Window, cx: &mut Context<Self>) {
        let ask = match step {
            OwnerStep::CheckFacts => self.model.check_facts(),
            OwnerStep::Proofread => self.model.proofread(self.strings.replies.actions[1]),
            OwnerStep::Approve => self.model.approve(),
            OwnerStep::Edit => {
                if self.model.start_edit() {
                    self.load_form(window, cx);
                }
                None
            }
        };
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn begin_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.start_new() {
            self.load_form(window, cx);
        }
        cx.notify();
    }

    /// Fills the form's fields: empty for a new reply, the reply's text
    /// for a new text.
    fn load_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, translation) = match self.model.form() {
            Some(Form::Edit(_)) => self
                .model
                .selected()
                .map_or_else(Default::default, |reply| {
                    (
                        reply.text.clone(),
                        reply.translation_ru.clone().unwrap_or_default(),
                    )
                }),
            _ => (String::new(), String::new()),
        };
        let new = matches!(self.model.form(), Some(Form::New(_)));
        for input in [
            &self.fields.channel,
            &self.fields.recipient,
            &self.fields.language,
            &self.fields.notes,
        ] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.fields
            .facts
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.fields
            .text
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.fields
            .translation
            .update(cx, |input, cx| input.set_value(translation, window, cx));
        if new {
            self.fields
                .channel
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.fields
                .text
                .update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let value = |input: &Entity<InputState>, cx: &App| input.read(cx).value().to_string();
        let area = |input: &Entity<TextareaState>, cx: &App| input.read(cx).value().to_string();
        let fields = DraftFields {
            channel: value(&self.fields.channel, cx),
            recipient: value(&self.fields.recipient, cx),
            language: value(&self.fields.language, cx),
            text: area(&self.fields.text, cx),
            translation: area(&self.fields.translation, cx),
            facts: area(&self.fields.facts, cx),
            notes: value(&self.fields.notes, cx),
        };
        let ask = self.model.submit(&fields);
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.cancel_form();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// The focus handles of the form's fields, in order.
    fn order(&self, cx: &App) -> Vec<FocusHandle> {
        let new = matches!(self.model.form(), Some(Form::New(_)));
        let mut order = Vec::new();
        if new {
            order.push(self.fields.channel.read(cx).focus_handle(cx));
            order.push(self.fields.recipient.read(cx).focus_handle(cx));
            order.push(self.fields.language.read(cx).focus_handle(cx));
        }
        order.push(self.fields.text.read(cx).focus_handle(cx));
        order.push(self.fields.translation.read(cx).focus_handle(cx));
        if new {
            order.push(self.fields.facts.read(cx).focus_handle(cx));
            order.push(self.fields.notes.read(cx).focus_handle(cx));
        }
        order
    }

    fn move_field(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.order(cx);
        if order.is_empty() {
            return;
        }
        let at = order.iter().position(|handle| handle.is_focused(window));
        let next = match (at, forward) {
            (None, _) => 0,
            (Some(i), true) => (i + 1) % order.len(),
            (Some(i), false) => (i + order.len() - 1) % order.len(),
        };
        window.focus(&order[next], cx);
    }
}

impl Render for RepliesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

/// The replies of a new window, with the subscription that takes their
/// calls to the bridge.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<RepliesView>, Subscription) {
    let view = cx.new(|cx| RepliesView::new(strings, window, cx));
    let subscription = cx.subscribe(&view, |this, _, command: &RepliesCommand, cx| {
        this.send_replies(command.0.clone(), cx);
    });
    (view, subscription)
}

impl crate::window::MainWindow {
    /// Passes a call of the replies to the bridge; one that cannot go is
    /// answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_replies(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let replies = self.replies.clone();
            cx.defer(move |cx| {
                if let Some(window) = cx.active_window() {
                    let _ = window.update(cx, |_, window, cx| {
                        replies.update(cx, |replies, cx| {
                            replies.on_answer(id, Err(ActionError::Unavailable), window, cx);
                        });
                    });
                }
            });
        }
    }
}

// --- Drawing ---------------------------------------------------------------------------

/// The words of a reply's stage.
pub fn stage_text(s: &super::strings::RepliesStrings, stage: &str) -> String {
    stage_index(stage).map_or_else(|| stage.to_owned(), |at| s.stages[at].to_owned())
}

/// The line under the reply in words.
pub fn problem_words(strings: &Strings, problem: &Problem) -> String {
    let s = &strings.replies;
    match problem {
        Problem::Unsupported => s.unsupported.to_owned(),
        Problem::Changed => s.changed.to_owned(),
        Problem::Refused(message) if message.contains("already sent") => s.duplicate.to_owned(),
        Problem::Refused(message) => s.refused.replace("{reason}", message),
        Problem::FactWithoutSource(line) => s.fact_without_source.replace("{n}", &line.to_string()),
        Problem::Missing => s.missing.to_owned(),
        Problem::Failed(error) => s.failed.replace(
            "{reason}",
            crate::side_panel::view::reason(&strings.panels, *error),
        ),
    }
}

fn heading(t: &NavakTokens, text: &'static str) -> Div {
    frame::caption_row(t, text).px(px_rems(0))
}

fn steps(this: &RepliesView, t: &NavakTokens, reply: &ReplyView) -> Div {
    let s = &this.strings.replies;
    let ink = frame::ink(t);
    h_flex().flex_wrap().gap(px_rems(6)).children(
        reply.steps.iter().filter(|step| step.required).map(|step| {
            let name =
                step_index(&step.id).map_or_else(|| step.id.clone(), |at| s.steps[at].to_owned());
            let (icon, color): (gpui_kit::component::Icon, _) = if step.done {
                (IconName::CircleCheck.into(), ink.green)
            } else {
                (gpui_kit::assets::IconName::CircleDashed.into(), ink.faint)
            };
            h_flex()
                .gap(px_rems(5))
                .items_center()
                .px(px_rems(8))
                .h(px_rems(24))
                .rounded(t.radius.md)
                .border_1()
                .border_color(t.border.hairline)
                .child(frame::mark(icon, color))
                .child(
                    div()
                        .text_role(t.font.caption)
                        .text_color(if step.done {
                            t.text.primary
                        } else {
                            t.text.secondary
                        })
                        .child(name),
                )
        }),
    )
}

fn text_block(t: &NavakTokens, text: &str) -> Div {
    div()
        .px(px_rems(10))
        .py(px_rems(8))
        .rounded(t.radius.md)
        .border_1()
        .border_color(t.border.hairline)
        .bg(t.surface.canvas)
        .text_role(t.font.body)
        .text_color(t.text.primary)
        .child(label(text, 64 * 1024))
}

fn detail(
    this: &RepliesView,
    t: &NavakTokens,
    reply: &ReplyView,
    cx: &mut Context<RepliesView>,
) -> Div {
    let s = &this.strings.replies;
    let ink = frame::ink(t);
    let model = &this.model;
    let busy = model.busy();
    let button = |id: &'static str,
                  label: &'static str,
                  key: &'static str,
                  kind: ActionKind,
                  step: OwnerStep,
                  cx: &mut Context<RepliesView>| {
        let view = cx.entity();
        let enabled = model.can(step);
        let stance = frame::Stance {
            disabled: !enabled,
            loading: busy == Some(step),
            chosen: false,
        };
        let button = frame::action(t, id, label, Some(key), kind, stance);
        if enabled {
            button.on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.act(step, window, cx));
            })
        } else {
            button
        }
    };
    let mut column = v_flex()
        .px(px_rems(frame::PAD_PX))
        .gap(px_rems(10))
        .child(
            v_flex()
                .gap(px_rems(2))
                .child(
                    div()
                        .truncate()
                        .text_role(t.font.strong)
                        .text_color(t.text.primary)
                        .child(
                            s.row
                                .replace("{recipient}", &label(&reply.recipient, 256))
                                .replace("{channel}", &label(&reply.channel, 64)),
                        ),
                )
                .child(frame::quiet(
                    t,
                    format!("{} · {}", stage_text(s, &reply.stage), reply.language),
                )),
        )
        .child(steps(this, t, reply))
        .child(
            h_flex()
                .flex_wrap()
                .gap(px_rems(8))
                .pt(px_rems(2))
                .child(button(
                    "replies-facts",
                    s.actions[0],
                    "F",
                    ActionKind::Quiet,
                    OwnerStep::CheckFacts,
                    cx,
                ))
                .child(button(
                    "replies-proofread",
                    s.actions[1],
                    "R",
                    ActionKind::Quiet,
                    OwnerStep::Proofread,
                    cx,
                ))
                .child(button(
                    "replies-edit",
                    s.actions[2],
                    "E",
                    ActionKind::Quiet,
                    OwnerStep::Edit,
                    cx,
                ))
                .child(button(
                    "replies-approve",
                    s.actions[3],
                    "A",
                    ActionKind::Primary,
                    OwnerStep::Approve,
                    cx,
                )),
        );
    if reply.outbox_id.is_some() && reply.stage == "approved" {
        let open = cx.entity();
        column = column
            .child(frame::notice(t, frame::Tone::Attention, s.in_outbox))
            .child(h_flex().child(frame::key_button(
                t,
                "replies-outbox",
                ActionKind::Quiet,
                s.open_outbox,
                Some("O"),
                true,
                move |window, cx| {
                    open.update(cx, |_, cx| {
                        window.dispatch_action(Box::new(crate::outbox::view::ShowOutbox), cx);
                    });
                },
            )));
    }
    column = column
        .child(heading(t, s.text))
        .child(text_block(t, &reply.text));
    if let Some(translation) = &reply.translation_ru {
        column = column
            .child(heading(t, s.translation))
            .child(text_block(t, translation));
    }
    column = column
        .child(heading(t, s.facts))
        .child(
            v_flex()
                .gap(px_rems(4))
                .children(reply.facts.iter().map(|fact| {
                    v_flex()
                        .child(frame::body(t, label(&fact.claim, 1024)))
                        .child(frame::quiet(t, label(&fact.source, 1024)))
                })),
        );
    column = column
        .child(heading(t, s.notes))
        .child(reply.proofread_notes.as_ref().map_or_else(
            || frame::quiet(t, s.no_notes),
            |notes| frame::body(t, label(notes, 4096)),
        ));
    if let Some(problem) = reply.problem.as_deref().and_then(|p| problem_text(s, p)) {
        column = column.child(frame::notice(t, frame::Tone::Failure, problem));
    }
    let _ = ink;
    column
}

fn list(this: &RepliesView, t: &NavakTokens, focused: bool, cx: &mut Context<RepliesView>) -> Div {
    let s = &this.strings.replies;
    let selected = this.model.selected().map(|reply| reply.id.clone());
    v_flex()
        .gap(px_rems(2))
        .children(this.model.list().iter().enumerate().map(|(at, reply)| {
            let pick = cx.entity();
            let id = reply.id.clone();
            let row = h_flex().id(("replies-row", at));
            frame::highlight(
                t,
                row,
                selected.as_deref() == Some(reply.id.as_str()),
                focused,
            )
            .mx(px_rems(frame::INSET_PX))
            .h(px_rems(frame::ROW_PX))
            .px(px_rems(frame::PAD_PX - frame::INSET_PX - 1))
            .gap(px_rems(10))
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_role(t.font.body)
                    .text_color(t.text.primary)
                    .child(
                        s.row
                            .replace("{recipient}", &label(&reply.recipient, 256))
                            .replace("{channel}", &label(&reply.channel, 64)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_role(t.font.caption)
                    .text_color(t.text.tertiary)
                    .child(stage_text(s, &reply.stage)),
            )
            .on_click(move |_, _, cx| {
                pick.update(cx, |this, cx| {
                    this.model.select(&id);
                    cx.notify();
                });
            })
        }))
}

fn field(t: &NavakTokens, name: &'static str, control: AnyElement) -> Div {
    v_flex()
        .gap(px_rems(4))
        .child(
            div()
                .text_role(t.font.caption)
                .font_weight(crate::theme::fonts::EMPHASIS)
                .text_color(t.text.secondary)
                .child(name),
        )
        .child(control)
}

fn area(t: &NavakTokens, state: &Entity<TextareaState>) -> AnyElement {
    div()
        .rounded(t.radius.md)
        .border_1()
        .border_color(t.border.control)
        .bg(t.surface.canvas)
        .child(
            Textarea::new(state)
                .appearance(false)
                .w_full()
                .px(px_rems(10))
                .py(px_rems(7))
                .text_role(t.font.body),
        )
        .into_any_element()
}

fn form(this: &RepliesView, t: &NavakTokens, cx: &mut Context<RepliesView>) -> Div {
    let s = &this.strings.replies;
    let new = matches!(this.model.form(), Some(Form::New(_)));
    let f = &this.fields;
    let small = |state: &Entity<InputState>| Input::new(state).small().into_any_element();
    let mut column = v_flex().px(px_rems(frame::PAD_PX)).gap(px_rems(10)).child(
        div()
            .text_role(t.font.strong)
            .text_color(t.text.primary)
            .child(s.form_titles[usize::from(!new)]),
    );
    if new {
        column = column.child(
            h_flex()
                .gap(px_rems(8))
                .child(
                    div()
                        .flex_1()
                        .child(field(t, s.fields[0], small(&f.channel))),
                )
                .child(
                    div()
                        .w(px_rems(80))
                        .child(field(t, s.fields[2], small(&f.language))),
                ),
        );
        column = column.child(field(t, s.fields[1], small(&f.recipient)));
    }
    column = column
        .child(field(t, s.fields[3], area(t, &f.text)))
        .child(field(t, s.fields[4], area(t, &f.translation)));
    if new {
        column = column
            .child(field(t, s.fields[5], area(t, &f.facts)))
            .child(field(t, s.fields[6], small(&f.notes)));
    }
    let save = cx.entity();
    let cancel = cx.entity();
    let busy = this.model.starting() || this.model.busy() == Some(OwnerStep::Edit);
    column.child(
        h_flex()
            .gap(px_rems(8))
            .justify_end()
            .child(frame::key_button(
                t,
                "replies-cancel",
                ActionKind::Quiet,
                s.form_buttons[1],
                Some("Esc"),
                true,
                move |window, cx| cancel.update(cx, |this, cx| this.cancel(window, cx)),
            ))
            .child(
                frame::action(
                    t,
                    "replies-save",
                    s.form_buttons[0],
                    Some("Ctrl+Enter"),
                    ActionKind::Primary,
                    frame::Stance {
                        disabled: busy,
                        loading: busy,
                        chosen: false,
                    },
                )
                .when(!busy, |b| {
                    b.on_click(move |_, _, cx| save.update(cx, |this, cx| this.save(cx)))
                }),
            ),
    )
}

/// The whole card; an empty element while it is closed.
pub fn render(
    this: &mut RepliesView,
    window: &mut Window,
    cx: &mut Context<RepliesView>,
) -> AnyElement {
    if !this.model.is_open() {
        return div().id("replies-panel").into_any_element();
    }
    let t = *cx.tokens();
    let strings = this.strings;
    let s = &strings.replies;
    let focused = this.focus_handle.contains_focused(window, cx)
        || this.form_focus.contains_focused(window, cx);
    let close = cx.entity();
    let title = if this.model.scope().is_some() {
        s.title_session
    } else {
        s.title
    };
    let header = frame::header(
        &t,
        gpui_kit::assets::IconName::Send,
        title,
        "Ctrl+Alt+Y",
        "replies-close",
        move |window, cx| close.update(cx, |this, cx| this.hide(window, cx)),
    );
    let mut main = frame::scroll_body("replies-body")
        .pt(px_rems(8))
        .gap(px_rems(10));
    if let Some(problem) = this.model.problem() {
        main = main.child(frame::notice_row(
            &t,
            "replies-problem",
            if *problem == Problem::Changed {
                frame::Tone::Attention
            } else {
                frame::Tone::Failure
            },
            problem_words(strings, problem),
        ));
    }
    let in_form = this.model.form().is_some();
    if in_form {
        main = main.child(form(this, &t, cx));
    } else if !this.model.loaded() {
        main = main.child(frame::middle(&t, IconName::LoaderCircle, s.loading, ""));
    } else if this.model.list().is_empty() {
        if this.model.problem() != Some(&Problem::Unsupported) {
            main = main.child(frame::middle(&t, IconName::Inbox, s.empty, s.empty_hint));
        }
    } else {
        let list_focused = this.focus_handle.is_focused(window);
        main = main.child(list(this, &t, list_focused, cx));
        if let Some(reply) = this.model.selected().cloned() {
            main = main
                .child(
                    div()
                        .px(px_rems(frame::PAD_PX))
                        .child(crate::ui::divider(&t)),
                )
                .child(detail(this, &t, &reply, cx));
        }
    }
    let new_button = {
        let view = cx.entity();
        let can = !in_form && (this.model.scope().is_some() || this.model.front().is_some());
        frame::key_button(
            &t,
            "replies-new",
            ActionKind::Quiet,
            s.new,
            Some("N"),
            can,
            move |window, cx| view.update(cx, |this, cx| this.begin_new(window, cx)),
        )
    };
    let keyed = if in_form {
        div()
            .id("replies-form")
            .key_context(FORM_CONTEXT)
            .track_focus(&this.form_focus)
            .on_action(cx.listener(|this, _: &RepliesSave, _, cx| this.save(cx)))
            .on_action(cx.listener(|this, _: &RepliesCancel, window, cx| this.cancel(window, cx)))
            .on_action(cx.listener(|this, _: &RepliesNextField, window, cx| {
                this.move_field(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RepliesPreviousField, window, cx| {
                this.move_field(false, window, cx);
            }))
    } else {
        div()
            .id("replies-main")
            .key_context(LIST_CONTEXT)
            .track_focus(&this.focus_handle)
            .on_action(cx.listener(|this, _: &RepliesClose, window, cx| this.hide(window, cx)))
            .on_action(cx.listener(|this, _: &RepliesNext, _, cx| {
                this.model.step(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &RepliesPrevious, _, cx| {
                this.model.step(false);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &RepliesCheckFacts, window, cx| {
                this.act(OwnerStep::CheckFacts, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RepliesProofread, window, cx| {
                this.act(OwnerStep::Proofread, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RepliesEdit, window, cx| {
                this.act(OwnerStep::Edit, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RepliesApprove, window, cx| {
                this.act(OwnerStep::Approve, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RepliesNew, window, cx| this.begin_new(window, cx)))
            .on_action(cx.listener(|_, _: &RepliesOpenOutbox, window, cx| {
                window.dispatch_action(Box::new(crate::outbox::view::ShowOutbox), cx);
            }))
    };
    let keyed = keyed
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(main)
        .when(!in_form, |keyed| {
            keyed.child(
                h_flex()
                    .flex_none()
                    .px(px_rems(frame::PAD_PX))
                    .pb(px_rems(10))
                    .child(new_button),
            )
        })
        .child(frame::key_bar(
            &t,
            if in_form { s.form_keys } else { s.keys },
            &["N", "F", "R", "E", "A", "O", "Esc", "Ctrl+Enter"],
        ));
    let (outer, card) = frame::frame(&t, "replies-panel", title, PANEL_PX, focused, true);
    outer
        .child(
            card.child(header)
                .child(crate::ui::divider(&t))
                .child(keyed),
        )
        .into_any_element()
}
