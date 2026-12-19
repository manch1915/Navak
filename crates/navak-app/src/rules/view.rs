//! The tool rules panel as GPUI draws it, beside the feed: the rules with
//! the one under the cursor in detail, the check of a command, and the card
//! that creates or changes a rule. The model is [`super::RulesPanel`]; keys
//! and clicks here only call it and pass what it asks of the engine out as
//! [`RulesCommand`]s.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Shift+R` shows the panel or hides it; in the
//! list `↑↓` move, `N` new, `E` change, `C` goes to the check, `Esc` closes;
//! `Delete` is read by the key handler, not bound, so a held key's repeats
//! are no second press. In the check `Enter` or `Ctrl+Enter` checks,
//! `Alt+G` switches the agent, `Tab` moves between fields, `Esc` goes back to
//! the list. On the card `Alt+A`, `Alt+T`, `Alt+P`, `Alt+X`, `Alt+W` switch
//! the action, the target, the pattern, whole-command and the scope;
//! `Ctrl+Enter` saves and `Esc` leaves.

use std::ops::Range;
use std::time::Instant;

use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyBinding,
    KeyDownEvent, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, UniformListScrollHandle, Window, div, relative, uniform_list,
};
use navak_core::model::AgentKind;
use navak_ipc::RuleOrigin;

use super::form::{Choice, Field, PatternKind, RuleAction, ScopeKind, TargetKind};
use super::words;
use super::{RULES_FILE, RulesPanel, Screen, TestField, TestState};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::outbox::visible;
use crate::panel_frame as look;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};
use crate::ui::half_px;

gpui_kit::actions!(
    rules,
    [
        /// Shows the tool rules, or hides them.
        ShowRules,
        /// The next rule.
        RulesNext,
        /// The previous rule.
        RulesPrevious,
        /// A new rule.
        RulesNew,
        /// Changes the rule under the cursor.
        RulesEdit,
        /// Deletes the rule under the cursor; asks for a second press.
        RulesDelete,
        /// Goes to the check of a command.
        RulesToCheck,
        /// Closes the panel.
        RulesClose,
        /// Checks the command.
        RulesRunCheck,
        /// Switches the check's agent.
        RulesCheckAgent,
        /// Back to the list from the check.
        RulesCheckBack,
        /// The next field.
        RulesNextField,
        /// The previous field.
        RulesPreviousField,
        /// Saves the card.
        RulesSave,
        /// Leaves the card without saving.
        RulesCancel,
        /// Switches the card's action.
        RulesCycleAction,
        /// Switches what the card's rule is about.
        RulesCycleTarget,
        /// Switches the card's pattern.
        RulesCyclePattern,
        /// Switches between the whole command and its first words.
        RulesCycleExact,
        /// Switches where the card's rule applies.
        RulesCycleScope,
    ]
);

/// Key context of the list and the rule's detail.
pub const PANEL_CONTEXT: &str = "Rules";
/// Key context of the check of a command.
pub const CHECK_CONTEXT: &str = "RulesCheck";
/// Key context of the card that creates or changes a rule.
pub const FORM_CONTEXT: &str = "RulesForm";

/// The panel's key: R for rules.
pub const SHOW_KEYS: &str = "ctrl-shift-r";

/// Rows shown before the list scrolls.
const VISIBLE_ROWS: usize = 8;

/// Every binding of the panel.
pub fn bindings() -> Vec<KeyBinding> {
    let panel = Some(PANEL_CONTEXT);
    let check = Some(CHECK_CONTEXT);
    let form = Some(FORM_CONTEXT);
    vec![
        KeyBinding::new(SHOW_KEYS, ShowRules, Some(WINDOW_CONTEXT)),
        KeyBinding::new("down", RulesNext, panel),
        KeyBinding::new("up", RulesPrevious, panel),
        KeyBinding::new("n", RulesNew, panel),
        KeyBinding::new("e", RulesEdit, panel),
        KeyBinding::new("c", RulesToCheck, panel),
        KeyBinding::new("escape", RulesClose, panel),
        KeyBinding::new("ctrl-enter", RulesRunCheck, check),
        KeyBinding::new("alt-g", RulesCheckAgent, check),
        KeyBinding::new("escape", RulesCheckBack, check),
        KeyBinding::new("tab", RulesNextField, check),
        KeyBinding::new("shift-tab", RulesPreviousField, check),
        KeyBinding::new("ctrl-enter", RulesSave, form),
        KeyBinding::new("escape", RulesCancel, form),
        KeyBinding::new("tab", RulesNextField, form),
        KeyBinding::new("shift-tab", RulesPreviousField, form),
        KeyBinding::new("alt-a", RulesCycleAction, form),
        KeyBinding::new("alt-t", RulesCycleTarget, form),
        KeyBinding::new("alt-p", RulesCyclePattern, form),
        KeyBinding::new("alt-x", RulesCycleExact, form),
        KeyBinding::new("alt-w", RulesCycleScope, form),
    ]
}

/// Registers the panel's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The panel's window-wide command on `element`, the window's root.
pub fn window_keys(view: &Entity<RulesView>, element: Div) -> Div {
    let show = view.clone();
    element.on_action(move |_: &ShowRules, window, cx| {
        show.update(cx, |this, cx| this.toggle(window, cx));
    })
}

/// What the panel asks of the window.
#[derive(Clone, Debug)]
pub enum RulesCommand {
    /// A call for the engine.
    Call(PanelRequest),
    /// Whether the engine keeps rules changed: the request cards offer
    /// "remember" only when it does.
    Support(bool),
}

impl EventEmitter<RulesCommand> for RulesView {}

/// The card's one-line fields, in their order.
const FORM_INPUTS: [Field; 5] = [
    Field::Id,
    Field::Target,
    Field::Pattern,
    Field::ScopeValue,
    Field::Note,
];
/// The card's fields in the order `Tab` walks them.
const FORM_ORDER: [Field; 7] = [
    Field::Id,
    Field::Target,
    Field::Pattern,
    Field::ScopeValue,
    Field::Note,
    Field::Match,
    Field::NotMatch,
];
/// The check's fields in the order `Tab` walks them.
const CHECK_ORDER: [TestField; 3] = [TestField::Text, TestField::Tool, TestField::Project];

/// The panel. See the module documentation.
pub struct RulesView {
    pub(crate) strings: &'static Strings,
    pub(crate) model: RulesPanel,
    pub(crate) focus_handle: FocusHandle,
    inputs: Vec<(Field, Entity<InputState>)>,
    examples: Vec<(Field, Entity<TextareaState>)>,
    checks: Vec<(TestField, Entity<InputState>)>,
    path: String,
    supported: Option<bool>,
    list_scroll: UniformListScrollHandle,
    return_focus: Option<FocusHandle>,
    probe: Option<super::probe::Run>,
    _watch: Vec<Subscription>,
}

impl RulesView {
    /// A closed panel.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = &strings.rules;
        let mut watch = Vec::new();
        let mut inputs = Vec::new();
        for field in FORM_INPUTS {
            let placeholder = match field {
                Field::Note => s.f_optional,
                _ => "",
            };
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            watch.push(cx.subscribe_in(
                &input,
                window,
                move |this, state: &Entity<InputState>, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.model.set_field(field, &text);
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.save(cx),
                    _ => {}
                },
            ));
            inputs.push((field, input));
        }
        let mut examples = Vec::new();
        for field in [Field::Match, Field::NotMatch] {
            let area = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8));
            watch.push(cx.subscribe_in(
                &area,
                window,
                move |this, state: &Entity<TextareaState>, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.model.set_field(field, &text);
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.save(cx),
                    _ => {}
                },
            ));
            examples.push((field, area));
        }
        let mut checks = Vec::new();
        for field in CHECK_ORDER {
            let placeholder = match field {
                TestField::Text => s.t_text_hint,
                TestField::Tool => "Bash",
                TestField::Project => s.f_optional,
            };
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            if field == TestField::Tool {
                input.update(cx, |input, cx| input.set_value("Bash", window, cx));
            }
            watch.push(cx.subscribe_in(
                &input,
                window,
                move |this, state: &Entity<InputState>, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.model.set_test_field(field, &text);
                        cx.notify();
                    }
                    // Plain `Enter` in a one-line field of the check checks:
                    // nothing here acts on anything.
                    InputEvent::PressEnter { .. } => this.run_check(cx),
                    _ => {}
                },
            ));
            checks.push((field, input));
        }
        let focus_handle = cx.focus_handle();
        watch.push(cx.on_focus_out(&focus_handle, window, |this, _, _, cx| {
            this.model.focus_left();
            cx.notify();
        }));
        watch.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.model.focus_left();
                cx.notify();
            }
        }));
        let path = navak_core::paths::Paths::from_env().map_or_else(
            |_| s.file_somewhere.to_owned(),
            |paths| paths.config_dir().join(RULES_FILE).display().to_string(),
        );
        Self {
            strings,
            model: RulesPanel::new(),
            focus_handle,
            inputs,
            examples,
            checks,
            path,
            supported: None,
            list_scroll: UniformListScrollHandle::new(),
            return_focus: None,
            probe: super::probe::from_env().map(|steps| super::probe::Run {
                steps,
                ..super::probe::Run::default()
            }),
            _watch: watch,
        }
    }

    /// The model.
    pub fn model(&self) -> &RulesPanel {
        &self.model
    }

    /// Whether an answer is the panel's.
    pub fn owns(request: RequestId) -> bool {
        RulesPanel::owns(request)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &navak_ipc::Event) -> bool {
        RulesPanel::wants(event)
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(RulesCommand::Call(ask));
        }
        self.tell_support(cx);
    }

    /// Tells the window when what the engine keeps changed.
    fn tell_support(&mut self, cx: &mut Context<Self>) {
        let now = self.model.supported();
        if now != self.supported {
            self.supported = now;
            cx.emit(RulesCommand::Support(now == Some(true)));
        }
    }

    fn input(&self, field: Field) -> Option<&Entity<InputState>> {
        self.inputs
            .iter()
            .find(|(at, _)| *at == field)
            .map(|(_, input)| input)
    }

    fn example(&self, field: Field) -> Option<&Entity<TextareaState>> {
        self.examples
            .iter()
            .find(|(at, _)| *at == field)
            .map(|(_, area)| area)
    }

    fn check(&self, field: TestField) -> Option<&Entity<InputState>> {
        self.checks
            .iter()
            .find(|(at, _)| *at == field)
            .map(|(_, input)| input)
    }

    // --- From the window -------------------------------------------------------

    /// Whether every `rules.changed` reaches the window.
    pub fn set_engine_events(&mut self, on: bool) {
        self.model.set_engine_events(on);
    }

    /// The link is up again.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.on_connected();
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        let asks = self.model.on_answer(request, outcome);
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// `rules.changed`.
    pub fn on_event(&mut self, event: &navak_ipc::Event, cx: &mut Context<Self>) {
        let ask = self.model.on_event(event);
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// The session the window shows: the check takes its rules and folder.
    pub fn set_session(&mut self, session: Option<navak_core::model::SessionId>) {
        self.model.set_session(session);
    }

    // --- Showing ---------------------------------------------------------------

    /// `Ctrl+Shift+R`: shows the panel with focus in it; from inside hides
    /// it; from elsewhere brings focus back to it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() {
            self.show(window, cx);
        } else if self.focus_handle.contains_focused(window, cx) || self.in_fields(window, cx) {
            self.hide(window, cx);
        } else {
            self.remember_focus(window, cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn in_fields(&self, window: &Window, cx: &App) -> bool {
        self.inputs
            .iter()
            .any(|(_, input)| input.read(cx).focus_handle(cx).is_focused(window))
            || self
                .examples
                .iter()
                .any(|(_, area)| area.read(cx).focus_handle(cx).is_focused(window))
            || self
                .checks
                .iter()
                .any(|(_, input)| input.read(cx).focus_handle(cx).is_focused(window))
    }

    fn remember_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) && !self.in_fields(window, cx) {
            self.return_focus = window.focused(cx);
        }
    }

    /// Shows the panel with focus in its list.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        let ask = self.model.open();
        self.emit_all(ask, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Hides the panel; focus goes back where it was.
    pub fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close();
        if let Some(back) = self.return_focus.take() {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    // --- Acting ----------------------------------------------------------------

    fn moved(&mut self, down: bool, cx: &mut Context<Self>) {
        self.model.step_cursor(down);
        self.list_scroll
            .scroll_to_item(self.model.cursor(), gpui_kit::ScrollStrategy::Center);
        cx.notify();
    }

    fn select(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.model.select(row);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn press_delete(&mut self, held: bool, cx: &mut Context<Self>) {
        let ask = self.model.press_delete(held, Instant::now());
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Fills the card's fields from the model and puts focus in the first
    /// one that can be typed in.
    fn load_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.model.form().cloned() else {
            return;
        };
        for (field, input) in &self.inputs {
            let value = form.get(*field).to_owned();
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        for (field, area) in &self.examples {
            let value = form.get(*field).to_owned();
            area.update(cx, |area, cx| area.set_value(value, window, cx));
        }
        let first = if form.id_locked() {
            Field::Target
        } else {
            Field::Id
        };
        self.focus_field(first, window, cx);
    }

    fn focus_field(&self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match (self.input(field), self.example(field)) {
            (Some(input), _) => input.read(cx).focus_handle(cx),
            (None, Some(area)) => area.read(cx).focus_handle(cx),
            (None, None) => return,
        };
        window.focus(&handle, cx);
    }

    fn focus_check(&self, field: TestField, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.check(field) {
            let handle = input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
    }

    /// `Tab` and `Shift+Tab`: the next or previous field of the card or of
    /// the check, round.
    fn step_field(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.screen() == Screen::Form {
            let locked = self.model.form().is_some_and(|form| form.id_locked());
            let order: Vec<Field> = FORM_ORDER
                .iter()
                .copied()
                .filter(|field| !(locked && *field == Field::Id))
                .collect();
            let at = order.iter().position(|field| {
                let handle = match (self.input(*field), self.example(*field)) {
                    (Some(input), _) => input.read(cx).focus_handle(cx),
                    (None, Some(area)) => area.read(cx).focus_handle(cx),
                    (None, None) => return false,
                };
                handle.is_focused(window)
            });
            let next = step(at, order.len(), forward);
            if let Some(field) = order.get(next) {
                self.focus_field(*field, window, cx);
            }
        } else {
            let at = CHECK_ORDER.iter().position(|field| {
                self.check(*field)
                    .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
            });
            let next = step(at, CHECK_ORDER.len(), forward);
            if let Some(field) = CHECK_ORDER.get(next) {
                self.focus_check(*field, window, cx);
            }
        }
    }

    fn begin_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.begin_new() {
            self.load_form(window, cx);
        }
        cx.notify();
    }

    fn begin_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.begin_edit() {
            self.load_form(window, cx);
        }
        cx.notify();
    }

    fn cycle(&mut self, choice: Choice, cx: &mut Context<Self>) {
        self.model.cycle(choice);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if let Ok(ask) = self.model.save() {
            self.emit_all([ask], cx);
        }
        cx.notify();
    }

    fn cancel_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.cancel_form();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn run_check(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.run_test(self.strings.rules.lang);
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn switch_agent(&mut self, cx: &mut Context<Self>) {
        self.model.switch_test_agent();
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() || keystroke.key != "delete" {
            return;
        }
        if !self.focus_handle.is_focused(window) || self.model.screen() != Screen::List {
            return;
        }
        cx.stop_propagation();
        self.press_delete(event.is_held, cx);
    }

    fn panel_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &RulesNext, _, cx| this.moved(true, cx)))
            .on_action(cx.listener(|this, _: &RulesPrevious, _, cx| this.moved(false, cx)))
            .on_action(cx.listener(|this, _: &RulesNew, w, cx| this.begin_new(w, cx)))
            .on_action(cx.listener(|this, _: &RulesEdit, w, cx| this.begin_edit(w, cx)))
            .on_action(cx.listener(|this, _: &RulesDelete, _, cx| this.press_delete(false, cx)))
            .on_action(cx.listener(|this, _: &RulesToCheck, w, cx| {
                this.focus_check(TestField::Text, w, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &RulesClose, w, cx| this.hide(w, cx)))
            .on_action(cx.listener(|this, _: &RulesRunCheck, _, cx| this.run_check(cx)))
            .on_action(cx.listener(|this, _: &RulesCheckAgent, _, cx| this.switch_agent(cx)))
            .on_action(cx.listener(|this, _: &RulesCheckBack, w, cx| {
                w.focus(&this.focus_handle, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &RulesNextField, w, cx| this.step_field(true, w, cx)))
            .on_action(
                cx.listener(|this, _: &RulesPreviousField, w, cx| this.step_field(false, w, cx)),
            )
            .on_action(cx.listener(|this, _: &RulesSave, _, cx| this.save(cx)))
            .on_action(cx.listener(|this, _: &RulesCancel, w, cx| this.cancel_form(w, cx)))
            .on_action(cx.listener(|this, _: &RulesCycleAction, _, cx| {
                this.cycle(Choice::Action, cx);
            }))
            .on_action(cx.listener(|this, _: &RulesCycleTarget, _, cx| {
                this.cycle(Choice::Target, cx);
            }))
            .on_action(cx.listener(|this, _: &RulesCyclePattern, _, cx| {
                this.cycle(Choice::Pattern, cx);
            }))
            .on_action(cx.listener(|this, _: &RulesCycleExact, _, cx| {
                this.cycle(Choice::Exact, cx);
            }))
            .on_action(cx.listener(|this, _: &RulesCycleScope, _, cx| {
                this.cycle(Choice::Scope, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, w, cx| {
                // A field's own `Esc`: off the card, or from the check back
                // to the list.
                if this.model.screen() == Screen::Form {
                    this.cancel_form(w, cx);
                } else {
                    w.focus(&this.focus_handle, cx);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
    }
}

impl RulesView {
    /// Starts the steps of a check run once (see [`super::probe`]).
    fn start_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.probe.as_mut() else {
            return;
        };
        if run.started {
            return;
        }
        run.started = true;
        cx.on_next_frame(window, |this, window, cx| this.probe_tick(window, cx));
    }

    fn probe_line(&self) -> String {
        let test = match self.model.test_state() {
            TestState::Idle => "idle",
            TestState::Invalid(_) => "invalid",
            TestState::Asking => "asking",
            TestState::Answered(_) => "answered",
            TestState::Failed(_) => "failed",
        };
        format!(
            "open={} screen={:?} read={} rules={} cursor={} test={test}",
            self.model.is_open(),
            self.model.screen(),
            self.model.read(),
            self.model.rules().len(),
            self.model.cursor(),
        )
        .to_lowercase()
    }

    fn probe_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use super::probe::{RulesStep, UNTIL_FRAMES};
        let Some((step, frames)) = self
            .probe
            .as_ref()
            .map(|run| (run.steps.get(run.next).cloned(), run.frames))
        else {
            return;
        };
        let Some(step) = step else {
            let failed = self.probe.as_ref().map_or(0, |run| run.failed);
            println!("RULES failed={failed}");
            println!("RULES done");
            return;
        };
        let mut advance = true;
        let mut missed = false;
        match &step {
            RulesStep::Open => {
                if !self.model.is_open() {
                    self.show(window, cx);
                }
            }
            RulesStep::UntilRead | RulesStep::UntilAnswered => {
                let reached = if step == RulesStep::UntilRead {
                    self.model.read()
                } else {
                    matches!(
                        self.model.test_state(),
                        TestState::Answered(_) | TestState::Failed(_)
                    )
                };
                if !reached && frames < UNTIL_FRAMES {
                    advance = false;
                } else if !reached {
                    missed = true;
                }
            }
            RulesStep::Down => self.moved(true, cx),
            RulesStep::New => self.begin_new(window, cx),
            RulesStep::Edit => self.begin_edit(window, cx),
            RulesStep::Check(command) => {
                if let Some(input) = self.check(TestField::Text).cloned() {
                    input.update(cx, |input, cx| input.set_value(command.clone(), window, cx));
                }
                self.model.set_test_field(TestField::Text, command);
                self.run_check(cx);
            }
            RulesStep::Wait(n) => advance = frames >= *n,
            RulesStep::Focus => window.focus(&self.focus_handle, cx),
            RulesStep::Dump => {}
        }
        if let Some(run) = self.probe.as_mut() {
            if advance {
                run.next += 1;
                run.frames = 0;
                if missed {
                    run.failed += 1;
                }
            } else {
                run.frames += 1;
            }
        }
        if advance {
            let line = self.probe_line();
            if missed {
                println!("RULES expect_failed {} {line}", step.name());
            } else {
                println!("RULES step={} {line}", step.name());
            }
        }
        cx.notify();
        cx.on_next_frame(window, |this, window, cx| this.probe_tick(window, cx));
    }
}

/// The next place in a round of `len` from `at` (none: the first or last).
fn step(at: Option<usize>, len: usize, forward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    match (at, forward) {
        (None, true) => 0,
        (None, false) => len - 1,
        (Some(at), true) => (at + 1) % len,
        (Some(at), false) => (at + len - 1) % len,
    }
}

impl Render for RulesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

/// The panel of a new window, with the subscription that takes its calls to
/// the bridge and what the engine keeps to the request cards.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<RulesView>, Subscription) {
    let view = cx.new(|cx| RulesView::new(strings, window, cx));
    let subscription =
        cx.subscribe_in(
            &view,
            window,
            |this, _, command: &RulesCommand, _, cx| match command {
                RulesCommand::Call(request) => this.send_rules(request.clone(), cx),
                RulesCommand::Support(on) => this.sync_rules_support(*on, cx),
            },
        );
    (view, subscription)
}

impl crate::window::MainWindow {
    /// Passes a call of the rules to the bridge; one that cannot go is
    /// answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_rules(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let rules = self.rules.clone();
            cx.defer(move |cx| {
                rules.update(cx, |rules, cx| {
                    rules.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }

    /// Every pane's request card learns whether the engine keeps rules.
    pub(crate) fn sync_rules_support(&mut self, on: bool, cx: &mut Context<Self>) {
        for requests in self.all_requests() {
            requests.update(cx, |requests, cx| requests.set_rules_supported(on, cx));
        }
    }
}

// --- Drawing ----------------------------------------------------------------------

/// The narrowest the panel's card gets.
const MIN_WIDTH_PX: u16 = 352;
/// Height of a rule's row.
const ROW_PX: u16 = 34;

fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    look::quiet(t, text)
}

fn body(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px_rems(13))
        .line_height(px_rems(19))
        .text_color(look::ink(t).text)
        .child(text.into())
}

fn warning(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    caption(t, text).text_color(look::ink(t).amber)
}

/// How a rule's action is coloured: an allowed call runs (green), an asked
/// one waits for the owner (amber, as everything that waits), a refused
/// one fails (red); a broken rule says so in red too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionTone {
    /// Runs without asking.
    Runs,
    /// Waits for the owner.
    Waits,
    /// Refused, or the rule is broken.
    Refused,
}

/// The tone of a rule's `action` word.
pub fn action_tone(action: Option<&str>) -> ActionTone {
    match action.and_then(RuleAction::of) {
        Some(RuleAction::Allow) => ActionTone::Runs,
        Some(RuleAction::Ask) => ActionTone::Waits,
        Some(RuleAction::Deny) | None => ActionTone::Refused,
    }
}

fn tone_color(ink: &crate::feed_view::ink::Ink, tone: ActionTone) -> Hsla {
    match tone {
        ActionTone::Runs => ink.green,
        ActionTone::Waits => ink.amber,
        ActionTone::Refused => ink.red,
    }
}

/// The action as a small badge: its word on a faint plate of its colour.
fn action_badge(t: &NavakTokens, s: &super::strings::RulesStrings, action: Option<&str>) -> Div {
    let ink = look::ink(t);
    let color = tone_color(&ink, action_tone(action));
    div()
        .flex_none()
        .h(px_rems(19))
        .px(px_rems(6))
        .rounded(t.radius.sm)
        .bg(color.alpha(if ink.dark { 0.12 } else { 0.1 }))
        .text_size(px_rems(12))
        .line_height(px_rems(19))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(color)
        .overflow_hidden()
        .whitespace_nowrap()
        .child(words::action_text(s, action))
}

/// A framed block of the panel: a strong line, the code block's radius.
fn block(t: &NavakTokens) -> Div {
    let ink = look::ink(t);
    v_flex()
        .flex_shrink_0()
        .rounded(t.radius.lg)
        .border_1()
        .border_color(ink.line_strong)
        .px(px_rems(12))
        .py(px_rems(10))
        .gap(px_rems(8))
}

/// A field's label over its input.
fn labelled(t: &NavakTokens, label: &'static str, input: AnyElement) -> Div {
    v_flex()
        .gap(px_rems(4))
        .child(caption(t, label).font_weight(crate::theme::fonts::EMPHASIS))
        .child(input)
}

/// The whole panel; an empty element while it is closed.
pub fn render(
    this: &mut RulesView,
    window: &mut Window,
    cx: &mut Context<RulesView>,
) -> AnyElement {
    this.start_probe(window, cx);
    if !this.model.is_open() {
        return div().id("rules-panel").into_any_element();
    }
    let t = *cx.tokens();
    let strings = this.strings;
    let s = &strings.rules;
    let look_s = &strings.panel_frame;
    let screen = this.model.screen();
    let can_change = this.model.supported() == Some(true) && this.model.file_problem().is_none();
    let in_check = this
        .checks
        .iter()
        .any(|(_, input)| input.read(cx).focus_handle(cx).is_focused(window));
    let list_focused = this.focus_handle.contains_focused(window, cx) && !in_check;
    let new = cx.entity();
    let close = cx.entity();
    let header = look::header_bar()
        .child(look::header_icon(
            &t,
            gpui_kit::assets::IconName::ShieldCheck,
        ))
        .child(look::title(&t, s.title))
        .when(screen == Screen::List && can_change, |row| {
            // In a narrow window the button gives way to the title: its
            // icon and key stay, its words go to the tooltip.
            let button = if look::header_action_compact(f32::from(window.viewport_size().width)) {
                look::icon_action(
                    &t,
                    "rules-new",
                    IconName::Plus,
                    s.new_rule,
                    Some("N"),
                    look::ActionKind::Quiet,
                    look::Stance::default(),
                )
            } else {
                look::action(
                    &t,
                    "rules-new",
                    s.new_rule,
                    Some("N"),
                    look::ActionKind::Quiet,
                    look::Stance::default(),
                )
            };
            row.child(button.on_click(move |_, window, cx| {
                new.update(cx, |this, cx| this.begin_new(window, cx));
            }))
        })
        .child(look::panel_key(&t, "Ctrl+Shift+R"))
        .child(look::close_button(&t, "rules-close", move |window, cx| {
            close.update(cx, |this, cx| this.hide(window, cx));
        }));
    let mut main = v_flex().gap(px_rems(10));
    if let Some(why) = this.model.file_problem() {
        main = main.child(div().id("rules-file-broken").child(look::notice(
            &t,
            look::Tone::Attention,
            words::file_broken_text(s, why, &this.path),
        )));
    }
    if let Some(problem) = this.model.problem() {
        // An old engine is said by the list itself.
        if *problem != super::Problem::Unsupported {
            main = main.child(div().id("rules-problem").child(look::notice(
                &t,
                look::Tone::Attention,
                words::problem_text(strings, problem, &this.path),
            )));
        }
    } else if let Some(notice) = this.model.notice() {
        main = main.child(caption(&t, words::notice_text(s, notice)).px(px_rems(4)));
    }
    // The check is a sibling of the list's key context, not inside it: the
    // list's letter keys must never reach a field being typed in.
    let (context, main, check) = match screen {
        Screen::List => (
            PANEL_CONTEXT,
            list_screen(this, main, &t, list_focused, cx),
            (this.model.supported() != Some(false) && this.model.read())
                .then(|| check_view(this, &t, cx).into_any_element()),
        ),
        Screen::Form => (FORM_CONTEXT, form_screen(this, main, &t, cx), None),
    };
    let keys = match screen {
        Screen::Form => look_s.rules_form_keys,
        Screen::List if in_check => look_s.rules_check_keys,
        Screen::List => look_s.rules_keys,
    };
    let keyed = div()
        .id("rules-main")
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px_rems(10))
        .overflow_y_scroll()
        .px(px_rems(10))
        .py(px_rems(10))
        .child(
            div()
                .key_context(context)
                .track_focus(&this.focus_handle)
                .child(main),
        )
        .children(check);
    let keyed = this.panel_actions(keyed, cx);
    let focused = this.focus_handle.contains_focused(window, cx) || in_check;
    let (outer, card) = look::frame_wide(&t, "rules-panel", s.title, MIN_WIDTH_PX, focused);
    outer
        .child(
            card.child(header)
                .child(crate::ui::divider(&t))
                .child(keyed)
                .child(look::hint_bar(&t, keys)),
        )
        .into_any_element()
}

fn list_screen(
    this: &RulesView,
    mut main: Div,
    t: &NavakTokens,
    focused: bool,
    cx: &mut Context<RulesView>,
) -> Div {
    let s = &this.strings.rules;
    if this.model.supported() == Some(false) {
        return main.child(look::notice(t, look::Tone::Note, s.unsupported));
    }
    if !this.model.read() {
        return main.child(caption(t, s.loading).px(px_rems(4)));
    }
    if !this.model.rules().is_empty() {
        main = main.child(
            div()
                .id("rules-list")
                .aria_label(s.list_label)
                .child(list(this, t, focused, cx)),
        );
    }
    if this.model.owner_rules() == 0 && this.model.file_problem().is_none() {
        main = main.child(
            v_flex()
                .px(px_rems(4))
                .gap(px_rems(2))
                .child(body(t, s.empty_title).font_weight(crate::theme::fonts::EMPHASIS))
                .child(caption(t, s.empty_body)),
        );
    }
    if let Some(row) = this.model.selected() {
        main = main.child(detail(this, t, row, cx));
    }
    main
}

fn list(
    this: &RulesView,
    t: &NavakTokens,
    focused: bool,
    cx: &mut Context<RulesView>,
) -> impl IntoElement {
    let view = cx.entity();
    let tokens = *t;
    let row_h = px_rems(ROW_PX);
    let count = this.model.rules().len();
    uniform_list("rules-rows", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let s = &this.strings.rules;
        let ink = look::ink(&tokens);
        let cursor = this.model.cursor();
        range
            .filter_map(|at| this.model.rules().get(at).map(|row| (at, row)))
            .map(|(at, row)| {
                let pick = view.clone();
                let action = row.info.action.as_deref();
                look::highlight(
                    &tokens,
                    h_flex().id(("rules-row", at)),
                    at == cursor,
                    focused,
                )
                .w_full()
                .h(row_h)
                .px(px_rems(8))
                .gap(px_rems(10))
                .items_center()
                .cursor_pointer()
                .child(
                    div()
                        .w(px_rems(92))
                        .flex_shrink_0()
                        .flex()
                        .child(action_badge(&tokens, s, action)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px_rems(13))
                        .line_height(px_rems(19))
                        .text_color(ink.text)
                        .child(words::catches(s, row)),
                )
                .when(row.info.problem.is_some(), |line| {
                    line.child(look::mark(IconName::TriangleAlert, ink.amber))
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(relative(0.32))
                        .truncate()
                        .text_size(px_rems(12))
                        .line_height(px_rems(19))
                        .text_color(ink.muted)
                        .child(format!(
                            "{} · {}",
                            words::scope_text(s, row.info.scope.as_deref()),
                            words::origin_text(s, row.info.origin)
                        )),
                )
                .on_click(move |_, window, cx| {
                    pick.update(cx, |this, cx| this.select(at, window, cx));
                })
            })
            .collect()
    })
    .track_scroll(&this.list_scroll)
    .w_full()
    .h(row_h * (count.clamp(1, VISIBLE_ROWS) as f32))
    .flex_shrink_0()
}

fn detail(
    this: &RulesView,
    t: &NavakTokens,
    row: &super::RuleRow,
    cx: &mut Context<RulesView>,
) -> impl IntoElement {
    let s = &this.strings.rules;
    let ink = look::ink(t);
    let action = row.info.action.as_deref();
    let mut card = block(t)
        .id("rules-card")
        .when(row.info.problem.is_some(), |card| {
            card.border_color(ink.amber_frame())
        })
        .child(
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .flex_wrap()
                .child(action_badge(t, s, action))
                .child(
                    div()
                        .min_w_0()
                        .font_family(mono_font())
                        .text_size(px_rems(12))
                        .line_height(px_rems(19))
                        .text_color(ink.text2)
                        .child(visible(row.info.id.as_deref().unwrap_or("?"))),
                )
                .child(caption(t, words::origin_text(s, row.info.origin))),
        )
        .child(
            div()
                .text_size(half_px(13.5))
                .line_height(px_rems(20))
                .text_color(ink.text)
                .child(words::catches(s, row)),
        );
    let scope = words::scope_text(s, row.info.scope.as_deref());
    if !scope.is_empty() {
        card = card.child(caption(t, scope));
    }
    if let Some(problem) = words::problem(s, row) {
        card = card.child(look::notice(t, look::Tone::Attention, problem));
    }
    if let Some(note) = words::note(s, row) {
        card = card.child(caption(t, note).text_color(ink.text2));
    }
    if let Some(expires) = row.form.as_ref().and_then(super::form::RuleForm::expires) {
        card = card.child(caption(t, s.expires.replace("{time}", &visible(&expires))));
    }
    if row.info.origin == RuleOrigin::Builtin {
        return card.child(caption(t, s.builtin_note));
    }
    let can_change = this.model.supported() == Some(true) && this.model.file_problem().is_none();
    if !can_change || !row.editable() {
        return card;
    }
    let armed = this.model.delete_armed(Instant::now());
    let (edit, delete) = (cx.entity(), cx.entity());
    if armed {
        card = card.child(caption(t, s.delete_armed).text_color(ink.red));
    }
    card.child(
        h_flex()
            .gap(px_rems(8))
            .flex_wrap()
            .child(
                look::action(
                    t,
                    "rules-edit",
                    s.edit,
                    Some("E"),
                    look::ActionKind::Quiet,
                    look::Stance::default(),
                )
                .on_click(move |_, window, cx| {
                    edit.update(cx, |this, cx| this.begin_edit(window, cx));
                }),
            )
            .child(
                look::action(
                    t,
                    "rules-delete",
                    if armed { s.delete_confirm } else { s.delete },
                    Some("Del ×2"),
                    look::ActionKind::Danger,
                    look::Stance::default(),
                )
                .on_click(move |_, _, cx| {
                    delete.update(cx, |this, cx| this.press_delete(false, cx));
                }),
            ),
    )
}

fn check_view(this: &RulesView, t: &NavakTokens, cx: &mut Context<RulesView>) -> impl IntoElement {
    let s = &this.strings.rules;
    let ink = look::ink(t);
    let test = this.model.test();
    let field = |label: &'static str, which: TestField, mono: bool| -> AnyElement {
        v_flex()
            .gap(px_rems(4))
            .flex_1()
            .min_w_0()
            .child(caption(t, label).font_weight(crate::theme::fonts::EMPHASIS))
            .children(this.check(which).map(|input| {
                div()
                    .when(mono, |d| d.font_family(mono_font()))
                    .child(Input::new(input).small())
            }))
            .into_any_element()
    };
    let (agent, run) = (cx.entity(), cx.entity());
    let asking = *this.model.test_state() == TestState::Asking;
    let can_run = !asking && this.model.supported() == Some(true);
    let mut column = block(t)
        .id("rules-check")
        .key_context(CHECK_CONTEXT)
        .gap(px_rems(10))
        .child(
            v_flex()
                .child(
                    div()
                        .text_size(half_px(13.5))
                        .line_height(px_rems(19))
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(ink.text)
                        .child(s.test_title),
                )
                .child(caption(t, s.test_hint)),
        )
        .child(field(s.t_text, TestField::Text, true))
        .child(
            h_flex()
                .gap(px_rems(8))
                .items_end()
                .child(
                    v_flex()
                        .gap(px_rems(4))
                        .child(caption(t, s.t_agent).font_weight(crate::theme::fonts::EMPHASIS))
                        .child(
                            look::action(
                                t,
                                "rules-check-agent",
                                match test.agent {
                                    AgentKind::Claude => s.agent_claude,
                                    AgentKind::Codex => s.agent_codex,
                                    AgentKind::Other(id) => id.as_str(),
                                },
                                Some("Alt+G"),
                                look::ActionKind::Quiet,
                                look::Stance::default(),
                            )
                            .on_click(move |_, _, cx| {
                                agent.update(cx, |this, cx| this.switch_agent(cx));
                            }),
                        ),
                )
                .child(field(s.t_tool, TestField::Tool, true))
                .child(field(s.t_project, TestField::Project, true)),
        )
        .child(
            h_flex().child(
                look::action(
                    t,
                    "rules-check-run",
                    if asking { s.t_asking } else { s.t_run },
                    Some("Enter"),
                    look::ActionKind::Primary,
                    look::Stance {
                        disabled: !can_run,
                        loading: asking,
                        chosen: false,
                    },
                )
                .when(can_run, |b| {
                    b.on_click(move |_, _, cx| run.update(cx, |this, cx| this.run_check(cx)))
                }),
            ),
        );
    match this.model.test_state() {
        TestState::Idle | TestState::Asking => {}
        TestState::Invalid(problem) => {
            column = column.child(warning(t, words::test_problem_text(s, *problem)));
        }
        TestState::Failed(error) => {
            column = column.child(look::notice(
                t,
                look::Tone::Failure,
                s.t_failed
                    .replace("{reason}", words::reason(this.strings, *error)),
            ));
        }
        TestState::Answered(result) => {
            let tone = match result.outcome {
                navak_ipc::RuleOutcome::Deny => Some(ink.red),
                navak_ipc::RuleOutcome::Outbox | navak_ipc::RuleOutcome::Ask => Some(ink.amber),
                navak_ipc::RuleOutcome::Allow => Some(ink.green),
                _ => None,
            };
            column = column.child(
                v_flex()
                    .id("rules-check-result")
                    .gap(px_rems(4))
                    .px(px_rems(12))
                    .py(px_rems(10))
                    .rounded(t.radius.row)
                    .bg(ink.well)
                    .border_1()
                    .border_color(ink.line)
                    .child(
                        div()
                            .text_size(half_px(13.5))
                            .line_height(px_rems(19))
                            .font_weight(crate::theme::fonts::EMPHASIS)
                            .text_color(tone.unwrap_or(ink.text))
                            .child(words::outcome_text(s, result.outcome)),
                    )
                    .child(caption(t, words::decided_text(s, result)))
                    .child(body(t, visible(&result.explanation)).text_color(ink.text2)),
            );
        }
    }
    column
}

fn form_screen(this: &RulesView, main: Div, t: &NavakTokens, cx: &mut Context<RulesView>) -> Div {
    let s = &this.strings.rules;
    let ink = look::ink(t);
    let Some(form) = this.model.form() else {
        return main;
    };
    let with_problem = |label: &'static str, input: AnyElement, problem: Option<String>| {
        labelled(t, label, input).children(problem.map(|text| warning(t, text)))
    };
    let problem = |field: Field| {
        form.shown_problem(field)
            .map(|p| words::field_problem_text(s, &p))
    };
    let text_input = |field: Field, mono: bool| -> AnyElement {
        match this.input(field) {
            Some(input) => div()
                .when(mono, |d| d.font_family(mono_font()))
                .child(Input::new(input).small())
                .into_any_element(),
            None => div().into_any_element(),
        }
    };
    let area = |field: Field| -> AnyElement {
        match this.example(field) {
            Some(area) => div()
                .rounded(t.radius.md)
                .border_1()
                .border_color(ink.line_strong)
                .bg(ink.well)
                .font_family(mono_font())
                .child(
                    Textarea::new(area)
                        .appearance(false)
                        .w_full()
                        .px(px_rems(10))
                        .py(px_rems(6))
                        .text_role(t.font.code),
                )
                .into_any_element(),
            None => div().into_any_element(),
        }
    };
    let chooser = |id: &'static str, keys: &'static str, label: String, choice: Choice| {
        let view = cx.entity();
        look::action(
            t,
            id,
            label,
            Some(keys),
            look::ActionKind::Quiet,
            look::Stance::default(),
        )
        .on_click(move |_, _, cx| view.update(cx, |this, cx| this.cycle(choice, cx)))
    };
    let title = match &form.editing {
        Some(id) => s.form_edit.replace("{id}", &visible(id)),
        None => s.form_new.to_owned(),
    };
    let mut column = v_flex().id("rules-form").gap(px_rems(12)).child(
        div()
            .px(px_rems(4))
            .text_size(px_rems(14))
            .line_height(px_rems(20))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ink.text)
            .child(title),
    );
    if form.partial {
        column = column.child(look::notice(t, look::Tone::Attention, s.form_partial));
    }
    if let Some(why) = form.general_refusal() {
        column = column.child(div().id("rules-form-refused").child(look::notice(
            t,
            look::Tone::Attention,
            words::field_problem_text(s, &super::form::FieldProblem::Engine(why.to_owned())),
        )));
    }
    let mut what = block(t);
    what = if form.id_locked() {
        what.child(labelled(
            t,
            s.f_id,
            v_flex()
                .child(
                    div()
                        .font_family(mono_font())
                        .text_size(px_rems(13))
                        .line_height(px_rems(19))
                        .text_color(ink.text)
                        .child(visible(&form.id)),
                )
                .child(caption(t, s.f_id_locked))
                .into_any_element(),
        ))
    } else {
        what.child(with_problem(
            s.f_id,
            text_input(Field::Id, true),
            problem(Field::Id),
        ))
    };
    let action_label = match form.action {
        RuleAction::Allow => s.action_allow,
        RuleAction::Ask => s.action_ask,
        RuleAction::Deny => s.action_deny,
    };
    what = what.child(labelled(
        t,
        s.f_action,
        h_flex()
            .gap(px_rems(8))
            .items_center()
            .child(chooser(
                "rules-f-action",
                "Alt+A",
                action_label.to_owned(),
                Choice::Action,
            ))
            .into_any_element(),
    ));
    let (target_label, target_hint) = match form.target_kind {
        TargetKind::Tool => (s.target_tool, s.target_tool_hint),
        TargetKind::Mcp => (s.target_mcp, s.target_mcp_hint),
        TargetKind::Class => (s.target_class, s.target_class_hint),
    };
    what = what.child(
        labelled(
            t,
            s.f_target,
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .child(chooser(
                    "rules-f-target",
                    "Alt+T",
                    target_label.to_owned(),
                    Choice::Target,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(text_input(Field::Target, true)),
                )
                .into_any_element(),
        )
        .child(caption(t, target_hint))
        .children(problem(Field::Target).map(|text| warning(t, text))),
    );
    let pattern_label = match form.pattern_kind {
        PatternKind::None => s.pattern_none,
        PatternKind::Command => s.pattern_command,
        PatternKind::Path => s.pattern_path,
        PatternKind::Args => s.pattern_args,
    };
    let typed_pattern = matches!(form.pattern_kind, PatternKind::Command | PatternKind::Path);
    what = what.child(
        labelled(
            t,
            s.f_pattern,
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .flex_wrap()
                .child(chooser(
                    "rules-f-pattern",
                    "Alt+P",
                    pattern_label.to_owned(),
                    Choice::Pattern,
                ))
                .when(form.pattern_kind == PatternKind::Command, |row| {
                    row.child(chooser(
                        "rules-f-exact",
                        "Alt+X",
                        (if form.exact { s.exact_on } else { s.exact_off }).to_owned(),
                        Choice::Exact,
                    ))
                })
                .when(typed_pattern, |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w(px_rems(140))
                            .child(text_input(Field::Pattern, true)),
                    )
                })
                .into_any_element(),
        )
        .children(problem(Field::Pattern).map(|text| warning(t, text))),
    );
    let scope_label = match form.scope_kind {
        ScopeKind::All => s.scope_all.to_owned(),
        ScopeKind::Claude => s.scope_agent.replace("{agent}", s.agent_claude),
        ScopeKind::Codex => s.scope_agent.replace("{agent}", s.agent_codex),
        ScopeKind::Project => s.f_scope_project.to_owned(),
        ScopeKind::Session => s.f_scope_session.to_owned(),
    };
    what = what.child(
        labelled(
            t,
            s.f_scope,
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .child(chooser(
                    "rules-f-scope",
                    "Alt+W",
                    scope_label,
                    Choice::Scope,
                ))
                .when(form.scope_kind.takes_value(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(text_input(Field::ScopeValue, true)),
                    )
                })
                .into_any_element(),
        )
        .children(problem(Field::ScopeValue).map(|text| warning(t, text))),
    );
    what = what.child(with_problem(
        s.f_note,
        text_input(Field::Note, false),
        problem(Field::Note),
    ));
    let examples = block(t)
        .child(with_problem(
            s.f_match,
            area(Field::Match),
            problem(Field::Match),
        ))
        .child(with_problem(
            s.f_not_match,
            area(Field::NotMatch),
            problem(Field::NotMatch),
        ))
        .child(caption(t, s.examples_hint));
    column = column.child(what).child(examples);
    let kept = form.kept_fields();
    if !kept.is_empty() {
        column = column.child(
            caption(
                t,
                s.kept_note.replace("{fields}", &visible(&kept.join(", "))),
            )
            .px(px_rems(4)),
        );
    }
    let saving = this.model.saving();
    let (save, cancel) = (cx.entity(), cx.entity());
    column = column.child(
        h_flex()
            .gap(px_rems(8))
            .child(
                look::action(
                    t,
                    "rules-save",
                    if saving { s.saving } else { s.save },
                    Some("Ctrl+Enter"),
                    look::ActionKind::Primary,
                    look::Stance {
                        disabled: saving,
                        loading: saving,
                        chosen: false,
                    },
                )
                .when(!saving, |b| {
                    b.on_click(move |_, _, cx| save.update(cx, |this, cx| this.save(cx)))
                }),
            )
            .child(
                look::action(
                    t,
                    "rules-cancel",
                    s.cancel,
                    Some("Esc"),
                    look::ActionKind::Quiet,
                    look::Stance::default(),
                )
                .on_click(move |_, window, cx| {
                    cancel.update(cx, |this, cx| this.cancel_form(window, cx));
                }),
            ),
    );
    main.child(column)
}
