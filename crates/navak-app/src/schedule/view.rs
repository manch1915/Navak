//! The scheduled tasks panel as GPUI draws it, beside the feed: the tasks
//! with the card and history of the one under the cursor, the card that
//! creates or changes a task, and the preview of Claude Desktop's tasks.
//! The model is [`super::SchedulePanel`]; keys and clicks here only call it
//! and pass what it asks of the engine out as [`ScheduleCommand`]s.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Shift+J` shows the panel or hides it; in it
//! `↑↓` move, `N` new, `E` edit, `T` on or off, `R` run now, `Shift+↑↓` move
//! in the runs, `G` opens the run's session, `PgDn` reads earlier runs, `I`
//! opens the move from Claude Desktop, `Esc` closes. `Delete` is read by the
//! key handler, not bound, so a held key's repeats are no second press.

use std::ops::Range;
use std::time::Instant;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, FontWeight, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, UniformListScrollHandle, Window, div, uniform_list,
};
use jiff::tz::TimeZone;
use navak_core::model::{AgentKind, SessionId};

use super::form::{Field, TaskForm};
use super::words;
use super::{SchedulePanel, Screen};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::outbox::visible;
use crate::panel_frame as frame;
use crate::panel_frame::ActionKind;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};

gpui_kit::actions!(
    schedule,
    [
        /// Shows the scheduled tasks, or hides them.
        ShowSchedule,
        /// The next task.
        ScheduleNext,
        /// The previous task.
        SchedulePrevious,
        /// A new task.
        ScheduleNew,
        /// Changes the task under the cursor.
        ScheduleEdit,
        /// Switches the task under the cursor on or off.
        ScheduleToggle,
        /// Starts the task under the cursor now.
        ScheduleRunNow,
        /// Deletes the task under the cursor; asks for a second press.
        ScheduleDelete,
        /// The next run in the history.
        ScheduleRunNext,
        /// The previous run in the history.
        ScheduleRunPrevious,
        /// Opens the session of the run under the history's cursor.
        ScheduleOpenRun,
        /// Reads earlier runs.
        ScheduleMoreRuns,
        /// Shows Claude Desktop's tasks to move in.
        ScheduleImport,
        /// Closes the panel.
        ScheduleClose,
        /// Saves the card.
        ScheduleSave,
        /// Leaves the card without saving.
        ScheduleCancel,
        /// The next task of Claude Desktop.
        ScheduleImportNext,
        /// The previous task of Claude Desktop.
        ScheduleImportPrevious,
        /// Picks the task of Claude Desktop under the cursor, or unpicks it.
        ScheduleImportPick,
        /// Picks every task of Claude Desktop not moved before, or none.
        ScheduleImportAll,
        /// Moves the picked tasks in.
        ScheduleImportConfirm,
        /// Back to the list from Claude Desktop's tasks.
        ScheduleImportBack,
    ]
);

/// Key context of the list and the task's card.
pub const PANEL_CONTEXT: &str = "Schedule";
/// Key context of the card that creates or changes a task.
pub const FORM_CONTEXT: &str = "ScheduleForm";
/// Key context of the preview of Claude Desktop's tasks.
pub const IMPORT_CONTEXT: &str = "ScheduleImport";

/// The panel's key: J for jobs (S and T are taken).
pub const SHOW_KEYS: &str = "ctrl-shift-j";

/// Projects offered as the folder of a new task.
const FOLDER_CHOICES: usize = 6;

/// Every binding of the panel.
pub fn bindings() -> Vec<KeyBinding> {
    let panel = Some(PANEL_CONTEXT);
    let form = Some(FORM_CONTEXT);
    let import = Some(IMPORT_CONTEXT);
    vec![
        KeyBinding::new(SHOW_KEYS, ShowSchedule, Some(WINDOW_CONTEXT)),
        KeyBinding::new("down", ScheduleNext, panel),
        KeyBinding::new("up", SchedulePrevious, panel),
        KeyBinding::new("n", ScheduleNew, panel),
        KeyBinding::new("e", ScheduleEdit, panel),
        KeyBinding::new("t", ScheduleToggle, panel),
        KeyBinding::new("r", ScheduleRunNow, panel),
        KeyBinding::new("shift-down", ScheduleRunNext, panel),
        KeyBinding::new("shift-up", ScheduleRunPrevious, panel),
        KeyBinding::new("g", ScheduleOpenRun, panel),
        KeyBinding::new("pagedown", ScheduleMoreRuns, panel),
        KeyBinding::new("i", ScheduleImport, panel),
        KeyBinding::new("escape", ScheduleClose, panel),
        KeyBinding::new("ctrl-enter", ScheduleSave, form),
        KeyBinding::new("escape", ScheduleCancel, form),
        KeyBinding::new("down", ScheduleImportNext, import),
        KeyBinding::new("up", ScheduleImportPrevious, import),
        KeyBinding::new("space", ScheduleImportPick, import),
        KeyBinding::new("a", ScheduleImportAll, import),
        KeyBinding::new("ctrl-enter", ScheduleImportConfirm, import),
        KeyBinding::new("escape", ScheduleImportBack, import),
    ]
}

/// Registers the panel's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The panel's window-wide command on `element`, the window's root.
pub fn window_keys(view: &Entity<ScheduleView>, element: Div) -> Div {
    let show = view.clone();
    element.on_action(move |_: &ShowSchedule, window, cx| {
        show.update(cx, |this, cx| this.toggle(window, cx));
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

// --- The view ---------------------------------------------------------------------

/// What the panel asks of the window.
#[derive(Clone, Debug)]
pub enum ScheduleCommand {
    /// A call for the engine.
    Call(PanelRequest),
    /// Open the session of a run.
    OpenSession(SessionId),
    /// The card wants the known project folders.
    NeedFolders,
}

impl EventEmitter<ScheduleCommand> for ScheduleView {}

/// The text fields of the card, in their order.
const TEXT_FIELDS: [Field; 6] = [
    Field::Name,
    Field::Cron,
    Field::Cwd,
    Field::Model,
    Field::Minutes,
    Field::Turns,
];

/// The panel. See the module documentation.
pub struct ScheduleView {
    pub(crate) strings: &'static Strings,
    pub(crate) model: SchedulePanel,
    pub(crate) focus_handle: FocusHandle,
    tz: TimeZone,
    zone_name: String,
    inputs: Vec<(Field, Entity<InputState>)>,
    prompt: Entity<TextareaState>,
    folders: Vec<(String, String)>,
    list_scroll: UniformListScrollHandle,
    return_focus: Option<FocusHandle>,
    _watch: Vec<Subscription>,
}

impl ScheduleView {
    /// A closed panel.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = &strings.schedule;
        let mut watch = Vec::new();
        let mut inputs = Vec::new();
        for field in TEXT_FIELDS {
            let placeholder = match field {
                Field::Cron => s.f_cron_hint,
                Field::Model | Field::Minutes | Field::Turns => s.f_optional,
                _ => "",
            };
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            watch.push(cx.subscribe_in(
                &input,
                window,
                move |this, state: &Entity<InputState>, event: &InputEvent, _, cx| {
                    this.on_input(field, state, event, cx);
                },
            ));
            inputs.push((field, input));
        }
        let prompt = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 12));
        watch.push(cx.subscribe_in(
            &prompt,
            window,
            |this, state: &Entity<TextareaState>, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let text = state.read(cx).value().to_string();
                    this.model.set_field(Field::Prompt, &text);
                    cx.notify();
                }
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.save(cx),
                _ => {}
            },
        ));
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
        Self {
            strings,
            model: SchedulePanel::new(),
            focus_handle,
            tz: TimeZone::system(),
            zone_name: super::form::local_time_zone(),
            inputs,
            prompt,
            folders: Vec::new(),
            list_scroll: UniformListScrollHandle::new(),
            return_focus: None,
            _watch: watch,
        }
    }

    /// The model.
    pub fn model(&self) -> &SchedulePanel {
        &self.model
    }

    /// Whether an answer is the panel's.
    pub fn owns(request: RequestId) -> bool {
        SchedulePanel::owns(request)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &navak_ipc::Event) -> bool {
        SchedulePanel::wants(event)
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(ScheduleCommand::Call(ask));
        }
    }

    fn input(&self, field: Field) -> Option<&Entity<InputState>> {
        self.inputs
            .iter()
            .find(|(at, _)| *at == field)
            .map(|(_, input)| input)
    }

    fn on_input(
        &mut self,
        field: Field,
        state: &Entity<InputState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let text = state.read(cx).value().to_string();
                self.model.set_field(field, &text);
                cx.notify();
            }
            InputEvent::PressEnter {
                secondary: true, ..
            } => self.save(cx),
            _ => {}
        }
    }

    // --- From the window -------------------------------------------------------

    /// Whether the engine speaks 1.28 and sends its events to the window.
    pub fn set_engine_events(&mut self, on: bool) {
        self.model.set_engine_events(on);
    }

    /// The link is up again.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.on_connected();
        self.emit_all(asks, cx);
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

    /// `schedule.changed` or `schedule.run`.
    pub fn on_event(&mut self, event: &navak_ipc::Event, cx: &mut Context<Self>) {
        let asks = self.model.on_event(event);
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// The known project folders, most recently used first. A new task with
    /// no folder yet gets the first.
    pub fn set_folders(
        &mut self,
        folders: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = folders.first().map(|(path, _)| path.clone());
        self.folders = folders;
        if let Some(path) = first
            && self
                .model
                .form()
                .is_some_and(|form| form.id.is_none() && form.cwd.is_empty())
        {
            self.set_folder(&path, window, cx);
        }
        cx.notify();
    }

    // --- Showing ---------------------------------------------------------------

    /// `Ctrl+Shift+J`: shows the panel with focus in it; from inside hides
    /// it; from elsewhere brings focus back to it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() {
            self.show(window, cx);
        } else if self.focus_handle.contains_focused(window, cx) {
            self.hide(window, cx);
        } else {
            self.remember_focus(window, cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn remember_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
    }

    /// Shows the panel with focus in its list.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        let asks = self.model.open();
        self.emit_all(asks, cx);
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
        let asks = self.model.step_cursor(down);
        self.emit_all(asks, cx);
        self.list_scroll
            .scroll_to_item(self.model.cursor(), gpui_kit::ScrollStrategy::Center);
        cx.notify();
    }

    fn select(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.model.select(row);
        self.emit_all(asks, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn toggle_enabled(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.toggle_enabled();
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn run_now(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.run_now();
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn press_delete(&mut self, held: bool, cx: &mut Context<Self>) {
        let ask = self.model.press_delete(held, Instant::now());
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn step_run(&mut self, down: bool, cx: &mut Context<Self>) {
        self.model.step_run(down);
        cx.notify();
    }

    fn more_runs(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.more_runs();
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn open_run(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.model.run_session() {
            cx.emit(ScheduleCommand::OpenSession(session));
        }
    }

    /// Fills the text fields from the card and puts focus in the name.
    fn load_form(&mut self, form: &TaskForm, window: &mut Window, cx: &mut Context<Self>) {
        for (field, input) in &self.inputs {
            let value = form.get(*field).to_owned();
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        let prompt = form.prompt.clone();
        self.prompt
            .update(cx, |input, cx| input.set_value(prompt, window, cx));
        if let Some(name) = self.input(Field::Name) {
            let handle = name.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
    }

    fn begin_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let zone = self.zone_name.clone();
        let cwd = self.folders.first().map(|(path, _)| path.clone());
        self.model.begin_new(&zone, cwd);
        let asks = self.model.form_sources();
        self.emit_all(asks, cx);
        if let Some(form) = self.model.form().cloned() {
            self.load_form(&form, window, cx);
        }
        cx.emit(ScheduleCommand::NeedFolders);
        cx.notify();
    }

    fn begin_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = self.model.begin_edit().cloned() {
            let asks = self.model.form_sources();
            self.emit_all(asks, cx);
            self.load_form(&form, window, cx);
            cx.emit(ScheduleCommand::NeedFolders);
        }
        cx.notify();
    }

    fn set_folder(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.model.set_field(Field::Cwd, path);
        if let Some(input) = self.input(Field::Cwd).cloned() {
            let value = path.to_owned();
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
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

    fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.model.open_import();
        self.emit_all(asks, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn confirm_import(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.confirm_import();
        self.emit_all(ask, cx);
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
            .on_action(cx.listener(|this, _: &ScheduleNext, _, cx| this.moved(true, cx)))
            .on_action(cx.listener(|this, _: &SchedulePrevious, _, cx| this.moved(false, cx)))
            .on_action(cx.listener(|this, _: &ScheduleNew, w, cx| this.begin_new(w, cx)))
            .on_action(cx.listener(|this, _: &ScheduleEdit, w, cx| this.begin_edit(w, cx)))
            .on_action(cx.listener(|this, _: &ScheduleToggle, _, cx| this.toggle_enabled(cx)))
            .on_action(cx.listener(|this, _: &ScheduleRunNow, _, cx| this.run_now(cx)))
            .on_action(cx.listener(|this, _: &ScheduleDelete, _, cx| this.press_delete(false, cx)))
            .on_action(cx.listener(|this, _: &ScheduleRunNext, _, cx| this.step_run(true, cx)))
            .on_action(cx.listener(|this, _: &ScheduleRunPrevious, _, cx| this.step_run(false, cx)))
            .on_action(cx.listener(|this, _: &ScheduleOpenRun, _, cx| this.open_run(cx)))
            .on_action(cx.listener(|this, _: &ScheduleMoreRuns, _, cx| this.more_runs(cx)))
            .on_action(cx.listener(|this, _: &ScheduleImport, w, cx| this.open_import(w, cx)))
            .on_action(cx.listener(|this, _: &ScheduleClose, w, cx| this.hide(w, cx)))
            .on_action(cx.listener(|this, _: &ScheduleSave, _, cx| this.save(cx)))
            .on_action(cx.listener(|this, _: &ScheduleCancel, w, cx| this.cancel_form(w, cx)))
            .on_action(cx.listener(|this, _: &ScheduleImportNext, _, cx| {
                this.model.step_import(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ScheduleImportPrevious, _, cx| {
                this.model.step_import(false);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ScheduleImportPick, _, cx| {
                this.model.toggle_import_at_cursor();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ScheduleImportAll, _, cx| {
                this.model.toggle_import_all();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ScheduleImportConfirm, _, cx| {
                this.confirm_import(cx);
            }))
            .on_action(cx.listener(|this, _: &ScheduleImportBack, w, cx| {
                this.model.close_import();
                w.focus(&this.focus_handle, cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
    }
}

impl Render for ScheduleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

/// The panel of a new window, with the subscription that takes its calls to
/// the bridge and its session links to the session panel.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<ScheduleView>, Subscription) {
    let view = cx.new(|cx| ScheduleView::new(strings, window, cx));
    let subscription = cx.subscribe_in(
        &view,
        window,
        |this, view, command: &ScheduleCommand, window, cx| match command {
            ScheduleCommand::Call(request) => this.send_schedule(request.clone(), cx),
            ScheduleCommand::OpenSession(session) => {
                let sidebar = this.sidebar().clone();
                sidebar.update(cx, |sidebar, cx| {
                    sidebar.pick_id(session.as_str(), window, cx);
                });
            }
            ScheduleCommand::NeedFolders => {
                let folders = this.sidebar().read(cx).project_folders();
                view.update(cx, |view, cx| view.set_folders(folders, window, cx));
            }
        },
    );
    (view, subscription)
}

impl crate::window::MainWindow {
    /// Passes a call of the scheduled tasks to the bridge; one that cannot
    /// go is answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_schedule(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let schedule = self.schedule.clone();
            cx.defer(move |cx| {
                schedule.update(cx, |schedule, cx| {
                    schedule.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }
}

// --- Drawing ----------------------------------------------------------------------

/// Width of the panel's card in a wide window and in a narrow one.
const PANEL_PX: (u16, u16) = (460, 360);
/// Below this window width the card takes its narrow width.
const NARROW_WINDOW_PX: f32 = 1280.;
/// Height of a task's row: two lines and their padding.
const TASK_PX: u16 = 52;
/// Task rows in view before the list scrolls.
const TASKS_SHOWN: usize = 5;
/// Height of a run's row.
const RUN_PX: u16 = 28;
/// Width of a field's label in the task's card.
const LABEL_PX: u16 = 92;

/// What a task's row says about it at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    /// A run is going now.
    Running,
    /// The task cannot run as written, or its last run failed.
    Failed,
    /// Switched off.
    Off,
    /// On and waiting for its time.
    On,
}

/// The state a task's row shows: a run going wins, then a problem or a
/// failed last run, then off, then on.
pub fn row_state(
    view: &navak_ipc::ScheduleTaskView,
    last: Option<&navak_core::schedule::ScheduleRun>,
) -> RowState {
    use navak_core::schedule::RunStatus;
    if view.running {
        RowState::Running
    } else if view.problem.is_some()
        || last.is_some_and(|run| matches!(run.status, RunStatus::Failed))
    {
        RowState::Failed
    } else if !view.task.enabled {
        RowState::Off
    } else {
        RowState::On
    }
}

fn state_look(t: &NavakTokens, state: RowState) -> (gpui_kit::Hsla, gpui_kit::component::Icon) {
    match state {
        RowState::Running => (t.text.accent, IconName::LoaderCircle.into()),
        RowState::Failed => (t.signal.danger, IconName::CircleAlert.into()),
        RowState::Off => (t.text.faint, IconName::Pause.into()),
        RowState::On => (t.text.tertiary, gpui_kit::assets::IconName::Clock.into()),
    }
}

/// The look of a run's status: its icon and colour.
fn run_look(
    t: &NavakTokens,
    status: navak_core::schedule::RunStatus,
) -> (gpui_kit::Hsla, gpui_kit::component::Icon) {
    use navak_core::schedule::RunStatus;
    match status {
        RunStatus::Running => (t.text.accent, IconName::LoaderCircle.into()),
        RunStatus::Done => (t.text.tertiary, IconName::CircleCheck.into()),
        RunStatus::Failed | RunStatus::Interrupted => (t.signal.danger, IconName::CircleX.into()),
        RunStatus::Skipped | RunStatus::Overlapped | RunStatus::Other => (
            t.text.faint,
            gpui_kit::assets::IconName::CircleDashed.into(),
        ),
    }
}

fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    frame::quiet(t, text)
}

fn body(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    frame::body(t, text)
}

/// Text in the amber of something to fix.
fn warn(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .text_role(t.font.caption)
        .text_color(t.attention.text)
        .child(text.into())
}

/// A label and its value on one line, the label in a column of its own.
fn field(t: &NavakTokens, label: &'static str, value: impl Into<SharedString>, mono: bool) -> Div {
    h_flex()
        .px(px_rems(frame::PAD_PX))
        .gap(px_rems(10))
        .items_start()
        .child(
            div()
                .w(px_rems(LABEL_PX))
                .flex_none()
                .text_role(t.font.caption)
                .text_color(t.text.tertiary)
                .pt(px_rems(1))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_role(t.font.body)
                .text_color(t.text.secondary)
                .when(mono, |value| {
                    value
                        .font_family(mono_font())
                        .text_size(crate::ui::half_px(12.5))
                })
                .child(value.into()),
        )
}

/// The whole panel; an empty element while it is closed.
pub fn render(
    this: &mut ScheduleView,
    window: &mut Window,
    cx: &mut Context<ScheduleView>,
) -> AnyElement {
    if !this.model.is_open() {
        return div().id("schedule-panel").into_any_element();
    }
    let t = *cx.tokens();
    let strings = this.strings;
    let s = &strings.schedule;
    let focused = this.focus_handle.contains_focused(window, cx);
    let width = if f32::from(window.viewport_size().width) >= NARROW_WINDOW_PX {
        PANEL_PX.0
    } else {
        PANEL_PX.1
    };
    let screen = this.model.screen();
    let close = cx.entity();
    let header = frame::header(
        &t,
        IconName::Calendar,
        s.title,
        "Ctrl+Shift+J",
        "schedule-close",
        move |window, cx| close.update(cx, |this, cx| this.hide(window, cx)),
    );
    let mut main = frame::scroll_body("schedule-body").gap(px_rems(8));
    if screen == Screen::List && !this.model.unsupported() {
        let (new, import) = (cx.entity(), cx.entity());
        main = main.child(
            h_flex()
                .flex_none()
                .px(px_rems(frame::PAD_PX))
                .pt(px_rems(10))
                .gap(px_rems(8))
                .child(frame::key_button(
                    &t,
                    "schedule-new",
                    ActionKind::Quiet,
                    s.new_task,
                    Some("N"),
                    true,
                    move |window, cx| new.update(cx, |this, cx| this.begin_new(window, cx)),
                ))
                .child(frame::key_button(
                    &t,
                    "schedule-import",
                    ActionKind::Ghost,
                    s.import,
                    Some("I"),
                    true,
                    move |window, cx| import.update(cx, |this, cx| this.open_import(window, cx)),
                )),
        );
    }
    let mut notes = v_flex().flex_none().gap(px_rems(6));
    if this.model.read() && !this.model.unsupported() && !this.model.scheduler_enabled() {
        notes = notes.child(frame::notice_row(
            &t,
            "schedule-off",
            frame::Tone::Attention,
            s.scheduler_off,
        ));
    }
    if let Some(problem) = this.model.problem() {
        notes = notes.child(frame::notice_row(
            &t,
            "schedule-problem",
            frame::Tone::Failure,
            words::problem_text(strings, problem),
        ));
    } else if let Some(notice) = this.model.notice() {
        notes = notes.child(frame::notice_row(
            &t,
            "schedule-notice",
            frame::Tone::Note,
            words::notice_text(s, notice),
        ));
    }
    main = main.child(notes);
    // Keys on the screen's buttons are not repeated at its foot.
    let (context, keys, shown): (_, _, &[&str]) = match screen {
        Screen::List if this.model.selected().is_some() => (
            PANEL_CONTEXT,
            s.keys,
            &["N", "I", "E", "T", "R", "Delete", "G", "PgDn"],
        ),
        Screen::List => (PANEL_CONTEXT, s.keys, &["N", "I"]),
        // The form and the import list scroll past their buttons: every
        // key stays at the foot.
        Screen::Form => (FORM_CONTEXT, s.keys_form, &[]),
        Screen::Import => (IMPORT_CONTEXT, s.keys_import, &[]),
    };
    main = match screen {
        Screen::List => list_screen(this, main, &t, cx),
        Screen::Form => form_screen(this, main, &t, cx),
        Screen::Import => import_screen(this, main, &t, cx),
    };
    let escape = cx.entity();
    let keyed = div()
        .id("schedule-main")
        .key_context(context)
        .track_focus(&this.focus_handle)
        .on_action(move |_: &Escape, window, cx| {
            escape.update(cx, |this, cx| {
                if this.model.screen() == Screen::Form {
                    this.cancel_form(window, cx);
                }
            });
        });
    let keyed = this
        .panel_actions(keyed, cx)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(main)
        .child(frame::key_bar(&t, keys, shown));
    let (outer, card) = frame::frame(&t, "schedule-panel", s.title, width, focused, true);
    outer
        .child(
            card.child(header)
                .child(crate::ui::divider(&t))
                .child(keyed),
        )
        .into_any_element()
}

fn list_screen(
    this: &ScheduleView,
    main: gpui_kit::Stateful<Div>,
    t: &NavakTokens,
    cx: &mut Context<ScheduleView>,
) -> gpui_kit::Stateful<Div> {
    let s = &this.strings.schedule;
    if this.model.unsupported() {
        return main.child(frame::middle(t, IconName::CircleAlert, s.unsupported, ""));
    }
    if !this.model.read() {
        return main.child(frame::middle(t, IconName::LoaderCircle, s.loading, ""));
    }
    if this.model.tasks().is_empty() {
        return main.child(frame::middle(
            t,
            IconName::Calendar,
            s.empty_title,
            s.empty_body,
        ));
    }
    let mut main = main.child(frame::caption_row(t, s.list_label)).child(
        div()
            .id("schedule-list")
            .aria_label(s.list_label)
            .flex_none()
            .child(list(this, t, cx)),
    );
    if let Some(view) = this.model.selected().cloned() {
        main = main
            .child(
                div()
                    .px(px_rems(frame::PAD_PX))
                    .pt(px_rems(4))
                    .child(crate::ui::divider(t)),
            )
            .child(card_view(this, t, &view, cx));
    }
    main
}

fn list(this: &ScheduleView, t: &NavakTokens, cx: &mut Context<ScheduleView>) -> impl IntoElement {
    let view = cx.entity();
    let tokens = *t;
    let count = this.model.tasks().len();
    let now = now_ms();
    uniform_list("schedule-rows", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let s = &this.strings.schedule;
        let cursor = this.model.cursor();
        range
            .filter_map(|at| this.model.tasks().get(at).map(|task| (at, task)))
            .map(|(at, task)| {
                let pick = view.clone();
                let last = this.model.last_run(task.task.id);
                let state = row_state(task, last);
                let (color, icon) = state_look(&tokens, state);
                let off = state == RowState::Off;
                div().h(px_rems(TASK_PX)).pb(px_rems(2)).child(
                    frame::row_frame(&tokens, ("schedule-row", at), at == cursor)
                        .h_full()
                        .items_start()
                        .pt(px_rems(7))
                        .child(
                            div()
                                .pt(px_rems(3))
                                .child(icon.size(px_rems(14)).text_color(color)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .gap(px_rems(8))
                                        .items_center()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(crate::ui::half_px(13.5))
                                                .line_height(px_rems(19))
                                                .text_color(if off {
                                                    tokens.text.tertiary
                                                } else {
                                                    tokens.text.primary
                                                })
                                                .child(visible(&task.task.name).replace('\n', " ")),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_role(tokens.font.caption)
                                                .font_weight(crate::theme::fonts::EMPHASIS)
                                                .text_color(color)
                                                .child(
                                                    frame::plain(words::state_text(s, task))
                                                        .to_owned(),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_role(tokens.font.caption)
                                        .text_color(tokens.text.tertiary)
                                        .tabular_figures()
                                        .child(format!(
                                            "{} · {} · {}",
                                            words::schedule_text(s, task),
                                            words::next_text(s, task, now, &this.tz),
                                            words::last_run_text(s, last, now, &this.tz)
                                        )),
                                ),
                        )
                        .on_click(move |_, window, cx| {
                            pick.update(cx, |this, cx| this.select(at, window, cx));
                        }),
                )
            })
            .collect()
    })
    .track_scroll(&this.list_scroll)
    .w_full()
    .h(px_rems(TASK_PX) * (count.clamp(1, TASKS_SHOWN) as f32))
    .flex_shrink_0()
}

fn card_view(
    this: &ScheduleView,
    t: &NavakTokens,
    view: &navak_ipc::ScheduleTaskView,
    cx: &mut Context<ScheduleView>,
) -> impl IntoElement {
    let s = &this.strings.schedule;
    let task = &view.task;
    let now = now_ms();
    let state = row_state(view, this.model.last_run(task.id));
    let (color, _) = state_look(t, state);
    let mut card = v_flex()
        .id("schedule-card")
        .gap(px_rems(8))
        .pt(px_rems(6))
        .child(
            h_flex()
                .px(px_rems(frame::PAD_PX))
                .gap(px_rems(10))
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(crate::ui::half_px(15.5))
                        .line_height(px_rems(22))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text.primary)
                        .child(visible(&task.name)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_role(t.font.caption)
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(color)
                        .child(frame::plain(words::state_text(s, view)).to_owned()),
                ),
        );
    if task.import_key.is_some() && !task.enabled {
        card = card.child(frame::notice_row(
            t,
            "schedule-imported-off",
            frame::Tone::Attention,
            s.imported_off,
        ));
    }
    if let Some(problem) = &view.problem {
        card = card.child(frame::notice_row(
            t,
            "schedule-task-problem",
            frame::Tone::Failure,
            frame::plain(&s.task_problem.replace("{why}", &visible(problem))).to_owned(),
        ));
    }
    let mut when = format!(
        "{} · {}",
        words::schedule_text(s, view),
        words::next_text(s, view, now, &this.tz)
    );
    if let Some(cron) = &task.cron {
        when.push_str(&format!(" · {}", visible(cron)));
    }
    card = card
        .child(field(t, s.schedule, when, false))
        .child(field(
            t,
            s.folder,
            task.cwd
                .as_deref()
                .map_or_else(|| s.no_folder.to_owned(), visible),
            task.cwd.is_some(),
        ))
        .child(field(
            t,
            s.agent,
            format!(
                "{} · {}",
                task.provider
                    .as_ref()
                    .map_or_else(|| agent_name(task.agent), |id| id.as_str()),
                task.model
                    .as_deref()
                    .map_or_else(|| s.model_default.to_owned(), visible)
            ),
            false,
        ))
        .when(task.provider.is_some(), |card| {
            card.child(
                div()
                    .px(px_rems(frame::PAD_PX))
                    .child(caption(t, this.strings.limits.no_spend)),
            )
        })
        .child(field(
            t,
            s.budget,
            words::budget_text(s, task.max_run_secs, task.max_turns),
            false,
        ))
        .child(field(t, s.prompt, visible(&task.prompt), false))
        .child(
            div()
                .px(px_rems(frame::PAD_PX))
                .child(caption(t, s.mode_note)),
        );
    if let Some(mode) = &task.permission_mode {
        card = card.child(
            div()
                .px(px_rems(frame::PAD_PX))
                .child(caption(t, s.dropped_mode.replace("{mode}", &visible(mode)))),
        );
    }
    card.child(task_actions(this, t, view, cx))
        .child(history_view(this, t, cx))
}

fn agent_name(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "Claude Code",
        AgentKind::Codex => "Codex",
        AgentKind::Other(id) => id.as_str(),
    }
}

fn task_actions(
    this: &ScheduleView,
    t: &NavakTokens,
    view: &navak_ipc::ScheduleTaskView,
    cx: &mut Context<ScheduleView>,
) -> impl IntoElement {
    let s = &this.strings.schedule;
    let busy = this.model.busy(view.task.id);
    let armed = this.model.delete_armed(Instant::now());
    let (edit, toggle, run, delete) = (cx.entity(), cx.entity(), cx.entity(), cx.entity());
    let mut column = v_flex()
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(4))
        .gap(px_rems(6));
    if armed {
        column = column.child(warn(t, s.delete_armed));
    }
    let delete_button = frame::key_button(
        t,
        "schedule-delete",
        ActionKind::Danger,
        if armed { s.delete_confirm } else { s.delete },
        // It takes two presses, as the rules' delete does.
        Some("Delete ×2"),
        !busy,
        move |_, cx| delete.update(cx, |this, cx| this.press_delete(false, cx)),
    )
    .when(armed && !busy, |button| {
        button.bg(t.signal.danger.alpha(if t.is_dark() { 0.14 } else { 0.1 }))
    });
    column.child(
        h_flex()
            .gap(px_rems(6))
            .flex_wrap()
            .child(frame::key_button(
                t,
                "schedule-edit",
                ActionKind::Quiet,
                s.edit,
                Some("E"),
                true,
                move |window, cx| edit.update(cx, |this, cx| this.begin_edit(window, cx)),
            ))
            .child(frame::key_button(
                t,
                "schedule-toggle",
                ActionKind::Quiet,
                if view.task.enabled {
                    s.disable
                } else {
                    s.enable
                },
                Some("T"),
                !busy,
                move |_, cx| toggle.update(cx, |this, cx| this.toggle_enabled(cx)),
            ))
            .child(frame::key_button(
                t,
                "schedule-run",
                ActionKind::Quiet,
                s.run_now,
                Some("R"),
                !(busy || view.running),
                move |_, cx| run.update(cx, |this, cx| this.run_now(cx)),
            ))
            .child(delete_button),
    )
}

fn history_view(
    this: &ScheduleView,
    t: &NavakTokens,
    cx: &mut Context<ScheduleView>,
) -> impl IntoElement {
    let s = &this.strings.schedule;
    let column = v_flex().child(frame::caption_row(t, s.history));
    let quiet_line = |text: &'static str| div().px(px_rems(frame::PAD_PX)).child(caption(t, text));
    let Some(history) = this.model.history() else {
        return column.child(quiet_line(s.history_loading));
    };
    if !history.read && history.runs.is_empty() {
        return column.child(quiet_line(s.history_loading));
    }
    if history.runs.is_empty() {
        return column.child(quiet_line(s.history_empty));
    }
    let now = now_ms();
    let mut column = column.children(history.runs.iter().enumerate().map(|(at, run)| {
        let pick = cx.entity();
        let (color, icon) = run_look(t, run.status);
        let selected = at == history.cursor;
        frame::row_frame(t, ("schedule-run", at), selected)
            .h(px_rems(RUN_PX))
            .child(icon.size(px_rems(13)).text_color(color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_role(t.font.caption)
                    .text_color(if selected {
                        t.text.primary
                    } else {
                        t.text.secondary
                    })
                    .tabular_figures()
                    .child(words::run_line(s, run, now, &this.tz)),
            )
            .on_click(move |_, _, cx| {
                pick.update(cx, |this, cx| {
                    this.model.select_run(at);
                    cx.notify();
                });
            })
    }));
    let (open, more) = (cx.entity(), cx.entity());
    let has_session = this.model.run_session().is_some();
    let has_more = history.next_before.is_some();
    if has_session || has_more {
        column = column.child(
            h_flex()
                .px(px_rems(frame::PAD_PX))
                .pt(px_rems(6))
                .gap(px_rems(6))
                .when(has_session, |row| {
                    row.child(frame::key_button(
                        t,
                        "schedule-open-run",
                        ActionKind::Quiet,
                        s.go_to_session,
                        Some("G"),
                        true,
                        move |_, cx| open.update(cx, |this, cx| this.open_run(cx)),
                    ))
                })
                .when(has_more, |row| {
                    row.child(frame::key_button(
                        t,
                        "schedule-more-runs",
                        ActionKind::Ghost,
                        s.more_runs,
                        Some("PgDn"),
                        true,
                        move |_, cx| more.update(cx, |this, cx| this.more_runs(cx)),
                    ))
                }),
        );
    }
    column
}

fn form_screen(
    this: &ScheduleView,
    main: gpui_kit::Stateful<Div>,
    t: &NavakTokens,
    cx: &mut Context<ScheduleView>,
) -> gpui_kit::Stateful<Div> {
    let s = &this.strings.schedule;
    let Some(form) = this.model.form() else {
        return main;
    };
    let now = now_ms();
    let labelled = |label: &'static str, input: AnyElement, problem: Option<String>| {
        v_flex()
            .gap(px_rems(5))
            .child(caption(t, label))
            .child(input)
            .children(problem.map(|text| warn(t, text)))
    };
    let problem = |field: Field| {
        form.shown_problem(field)
            .map(|p| words::field_problem_text(s, &p))
    };
    let text_input = |field: Field, mono: bool| -> AnyElement {
        match this.input(field) {
            Some(input) => crate::ui::field(t)
                .px(px_rems(2))
                .when(mono, |d| d.font_family(mono_font()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(input).appearance(false).small()),
                )
                .into_any_element(),
            None => div().into_any_element(),
        }
    };
    let (preview, bad) = words::preview_text(s, &form.preview(now, s.lang), now, &this.tz);
    let mut column = v_flex()
        .id("schedule-form")
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(12))
        .gap(px_rems(12))
        .child(
            div()
                .text_size(crate::ui::half_px(15.5))
                .line_height(px_rems(22))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text.primary)
                .child(if form.id.is_some() {
                    s.form_edit
                } else {
                    s.form_new
                }),
        )
        .child(labelled(
            s.f_name,
            text_input(Field::Name, false),
            problem(Field::Name),
        ))
        .child(labelled(
            s.f_prompt,
            div()
                .rounded(t.radius.md)
                .bg(t.surface.well)
                .border_1()
                .border_color(t.border.strong)
                .child(
                    Textarea::new(&this.prompt)
                        .appearance(false)
                        .w_full()
                        .px(px_rems(10))
                        .py(px_rems(6))
                        .text_role(t.font.body),
                )
                .into_any_element(),
            problem(Field::Prompt),
        ))
        .child(
            v_flex()
                .gap(px_rems(5))
                .child(caption(t, s.f_cron))
                .child(text_input(Field::Cron, true))
                .child(
                    div()
                        .id("schedule-cron-preview")
                        .text_role(t.font.caption)
                        .text_color(if bad {
                            t.attention.text
                        } else {
                            t.text.secondary
                        })
                        .child(preview),
                )
                .children(
                    form.tried
                        .then(|| form.shown_problem(Field::Cron))
                        .flatten()
                        .filter(|p| *p == super::form::FieldProblem::NeededToEnable)
                        .map(|p| warn(t, words::field_problem_text(s, &p))),
                )
                .child(caption(
                    t,
                    s.zone.replace("{zone}", &visible(&form.time_zone)),
                )),
        )
        .child(labelled(
            s.f_cwd,
            text_input(Field::Cwd, true),
            problem(Field::Cwd),
        ));
    if !this.folders.is_empty() {
        let mut chips = h_flex()
            .gap(px_rems(6))
            .flex_wrap()
            .items_center()
            .child(caption(t, s.f_projects));
        for (at, (path, name)) in this.folders.iter().take(FOLDER_CHOICES).enumerate() {
            let pick = cx.entity();
            let chosen = form.cwd.trim() == path;
            let path = path.clone();
            // The chip names the folder; its whole path is the tooltip.
            let whole: SharedString = visible(&path).into();
            chips = chips.child(
                frame::chip(t, ("schedule-folder", at), String::new(), chosen)
                    .max_w_full()
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(whole.clone()).build(window, cx)
                    })
                    .child(crate::ui::project_mark(t, name, !chosen))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(visible(name)),
                    )
                    .on_click(move |_, window, cx| {
                        pick.update(cx, |this, cx| this.set_folder(&path, window, cx));
                    }),
            );
        }
        column = column.child(chips);
    }
    let choices = this.model.executors();
    let ready = choices
        .iter()
        .filter(|(_, _, _, status)| *status == navak_core::provider::ProviderStatus::Connected)
        .count();
    let current = choices
        .iter()
        .find(|(a, id, _, _)| *a == form.agent && *id == form.provider);
    let current_name = current.map_or_else(
        || agent_name(form.agent).to_owned(),
        |(_, _, name, status)| {
            if *status != navak_core::provider::ProviderStatus::Connected {
                format!(
                    "{name} · {}",
                    crate::settings_view::providers::status_words(&this.strings.providers, *status)
                )
            } else {
                name.clone()
            }
        },
    );
    let owner = cx.entity();
    let selected = (form.agent, form.provider.clone());
    let mut agents = h_flex()
        .gap(px_rems(6))
        .items_center()
        .child(div().w(px_rems(LABEL_PX)).child(caption(t, s.f_agent)))
        .child(
            Button::new("schedule-provider")
                .small()
                .label(current_name)
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    choices
                        .iter()
                        .filter(|(_, _, _, status)| {
                            *status == navak_core::provider::ProviderStatus::Connected
                        })
                        .fold(menu, |menu, (agent, provider, name, _)| {
                            let agent = *agent;
                            let provider = provider.clone();
                            let owner = owner.clone();
                            menu.item(
                                PopupMenuItem::new(name.clone())
                                    .checked(selected.0 == agent && selected.1 == provider)
                                    .on_click(move |_, window, cx| {
                                        owner.update(cx, |this, cx| {
                                            let ask =
                                                this.model.pick_executor(agent, provider.clone());
                                            this.emit_all(ask, cx);
                                            if let Some(form) = this.model.form()
                                                && let Some(input) = this.input(Field::Model)
                                            {
                                                let value = form.model.clone();
                                                input.update(cx, |input, cx| {
                                                    input.set_value(value, window, cx)
                                                });
                                            }
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                }),
        );
    if ready == 1 {
        agents = agents.child(caption(t, this.strings.handoff.only_provider));
    }
    let models = if let Some(id) = &form.provider {
        this.model
            .providers
            .as_ref()
            .and_then(|l| l.providers.iter().find(|p| &p.id == id))
            .map(|p| &p.models)
    } else {
        this.model
            .models
            .as_ref()
            .filter(|m| m.agent == form.agent)
            .map(|m| &m.models)
    };
    let mut model_field = h_flex()
        .items_center()
        .gap(px_rems(6))
        .child(div().flex_1().child(text_input(Field::Model, false)));
    if let Some(models) = models.filter(|list| !list.is_empty()) {
        let offered: Vec<_> = models
            .iter()
            .map(|m| {
                (
                    m.value.clone(),
                    m.display_name.clone().unwrap_or_else(|| m.value.clone()),
                )
            })
            .collect();
        let owner = cx.entity();
        let chosen = form.model.clone();
        model_field = model_field.child(
            Button::new("schedule-model-list")
                .small()
                .label(s.f_models)
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    offered.iter().fold(menu, |menu, (value, label)| {
                        let owner = owner.clone();
                        let value = value.clone();
                        menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(chosen == value)
                                .on_click(move |_, window, cx| {
                                    owner.update(cx, |this, cx| {
                                        this.model.set_field(Field::Model, &value);
                                        if let Some(input) = this.input(Field::Model) {
                                            input.update(cx, |input, cx| {
                                                input.set_value(value.clone(), window, cx)
                                            });
                                        }
                                        cx.notify();
                                    });
                                }),
                        )
                    })
                }),
        );
    }
    let enabled = form.enabled;
    let flip = cx.entity();
    column = column
        .child(agents)
        .child(labelled(
            s.f_model,
            model_field.into_any_element(),
            problem(Field::Model),
        ))
        .child(
            h_flex()
                .gap(px_rems(10))
                .child(div().flex_1().child(labelled(
                    s.f_minutes,
                    text_input(Field::Minutes, false),
                    problem(Field::Minutes),
                )))
                .child(div().flex_1().child(labelled(
                    s.f_turns,
                    text_input(Field::Turns, false),
                    problem(Field::Turns),
                ))),
        )
        .child(
            h_flex().child(
                frame::chip(t, "schedule-enabled", String::new(), enabled)
                    .child(crate::ui::icon(
                        if enabled {
                            IconName::Check
                        } else {
                            IconName::Square
                        },
                        13,
                        if enabled {
                            t.text.primary
                        } else {
                            t.text.tertiary
                        },
                    ))
                    .child(s.f_enabled)
                    .on_click(move |_, _, cx| {
                        flip.update(cx, |this, cx| {
                            this.model.set_enabled(!enabled);
                            cx.notify();
                        });
                    }),
            ),
        )
        .child(caption(t, s.mode_note));
    if let Some(mode) = &form.dropped_mode {
        column = column.child(caption(t, s.dropped_mode.replace("{mode}", &visible(mode))));
    }
    if form.tried && !form.problems().is_empty() {
        column = column.child(warn(t, s.form_problems));
    }
    let (save, cancel) = (cx.entity(), cx.entity());
    column = column.child(
        h_flex()
            .pt(px_rems(4))
            .gap(px_rems(8))
            .child(frame::key_button(
                t,
                "schedule-save",
                ActionKind::Primary,
                if form.saving { s.saving } else { s.save },
                Some("Ctrl+Enter"),
                !form.saving && this.model.can_save_executor(),
                move |_, cx| save.update(cx, |this, cx| this.save(cx)),
            ))
            .child(frame::key_button(
                t,
                "schedule-cancel",
                ActionKind::Quiet,
                s.cancel,
                Some("Esc"),
                true,
                move |window, cx| cancel.update(cx, |this, cx| this.cancel_form(window, cx)),
            )),
    );
    main.child(column)
}

fn import_screen(
    this: &ScheduleView,
    main: gpui_kit::Stateful<Div>,
    t: &NavakTokens,
    cx: &mut Context<ScheduleView>,
) -> gpui_kit::Stateful<Div> {
    let s = &this.strings.schedule;
    let back = cx.entity();
    let mut column = v_flex().gap(px_rems(8)).pt(px_rems(10)).child(
        h_flex()
            .px(px_rems(frame::PAD_PX))
            .gap(px_rems(10))
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_size(crate::ui::half_px(15.5))
                    .line_height(px_rems(22))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text.primary)
                    .child(s.import_title),
            )
            .child(frame::key_button(
                t,
                "schedule-import-back",
                ActionKind::Ghost,
                s.back,
                Some("Esc"),
                true,
                move |window, cx| {
                    back.update(cx, |this, cx| {
                        this.model.close_import();
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    });
                },
            )),
    );
    let pad = |inner: Div| div().px(px_rems(frame::PAD_PX)).child(inner);
    let Some(import) = this.model.import() else {
        return main.child(column);
    };
    let Some(preview) = &import.preview else {
        return main.child(column.child(frame::middle(
            t,
            IconName::LoaderCircle,
            s.import_loading,
            "",
        )));
    };
    column = column
        .child(pad(caption(
            t,
            words::source_text(s, preview.schedule_source),
        )))
        .child(pad(caption(
            t,
            s.import_zone
                .replace("{zone}", &visible(&preview.time_zone)),
        )))
        .child(frame::notice_row(
            t,
            "schedule-import-off",
            frame::Tone::Attention,
            s.import_off,
        ));
    if preview.candidates.is_empty() {
        column = column.child(frame::middle(t, IconName::Inbox, s.import_empty, ""));
    }
    for (at, candidate) in preview.candidates.iter().enumerate() {
        let pick = cx.entity();
        let picked = import.is_picked(&candidate.folder);
        let marks = words::candidate_marks(s, candidate);
        let mark = if candidate.already_imported {
            crate::ui::icon(IconName::Check, 13, t.text.faint)
        } else if picked {
            crate::ui::icon(IconName::CircleCheck, 14, t.text.primary)
        } else {
            crate::ui::icon(IconName::Square, 14, t.text.tertiary)
        };
        let mut text = v_flex()
            .flex_1()
            .min_w_0()
            .child(body(t, visible(&candidate.name)))
            .child(caption(
                t,
                words::candidate_schedule(s, candidate, &preview.time_zone),
            ));
        if let Some(cwd) = &candidate.cwd {
            text = text.child(
                caption(t, visible(cwd))
                    .font_family(mono_font())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            );
        }
        if !marks.is_empty() {
            text = text.child(if candidate.needs_manual_setup {
                warn(t, marks.join(" · "))
            } else {
                caption(t, marks.join(" · "))
            });
        }
        column = column.child(
            frame::row_frame(t, ("schedule-candidate", at), at == import.cursor)
                .items_start()
                .py(px_rems(7))
                .child(div().pt(px_rems(3)).child(mark))
                .child(text)
                .on_click(move |_, _, cx| {
                    pick.update(cx, |this, cx| {
                        this.model.toggle_import(at);
                        cx.notify();
                    });
                }),
        );
    }
    if !preview.skipped.is_empty() {
        let reasons: Vec<String> = preview
            .skipped
            .iter()
            .map(|skip| {
                format!(
                    "{} — {}",
                    visible(&skip.folder),
                    words::skip_text(s, &skip.reason)
                )
            })
            .collect();
        column = column
            .child(pad(caption(
                t,
                s.skipped.replace("{n}", &preview.skipped.len().to_string()),
            )))
            .child(pad(caption(t, reasons.join(" · "))));
    }
    if preview.over_limit > 0 {
        column = column.child(pad(caption(
            t,
            s.over_limit.replace("{n}", &preview.over_limit.to_string()),
        )));
    }
    let count = import.picked.len();
    let confirm = cx.entity();
    column = column.child(
        h_flex()
            .px(px_rems(frame::PAD_PX))
            .pt(px_rems(4))
            .gap(px_rems(10))
            .items_center()
            .child(frame::key_button(
                t,
                "schedule-import-confirm",
                ActionKind::Primary,
                if import.importing {
                    s.importing.to_owned()
                } else {
                    s.import_confirm.replace("{n}", &count.to_string())
                },
                Some("Ctrl+Enter"),
                !(import.importing || count == 0),
                move |_, cx| confirm.update(cx, |this, cx| this.confirm_import(cx)),
            ))
            .when(count == 0 && !preview.candidates.is_empty(), |row| {
                row.child(caption(t, s.import_nothing))
            }),
    );
    main.child(column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_parses_and_delete_is_left_to_the_key_handler() {
        for binding in bindings() {
            let _ = binding.keystrokes();
        }
        let bound_delete = bindings().iter().any(|binding| {
            binding
                .keystrokes()
                .iter()
                .any(|stroke| stroke.key() == "delete")
        });
        assert!(!bound_delete, "Delete is bound as an action");
    }

    fn task_view(
        enabled: bool,
        running: bool,
        problem: Option<&str>,
    ) -> navak_ipc::ScheduleTaskView {
        let draft = r#"{"id":1,"name":"n","prompt":"p","time_zone":"UTC","agent":"claude",
            "enabled":true,"catch_up_days":1,"created_at":0,"updated_at":0}"#;
        let mut task: navak_core::schedule::ScheduledTask =
            serde_json::from_str(draft).expect("a task");
        task.enabled = enabled;
        navak_ipc::ScheduleTaskView {
            task,
            when: None,
            next_run_at: None,
            running,
            problem: problem.map(str::to_owned),
            last_run: None,
        }
    }

    fn run(status: navak_core::schedule::RunStatus) -> navak_core::schedule::ScheduleRun {
        navak_core::schedule::ScheduleRun {
            id: 1,
            task_id: 1,
            slot: 0,
            last_slot: None,
            slot_count: 1,
            status,
            reason: navak_core::schedule::RunReason::OnTime,
            started_at: None,
            finished_at: None,
            session_id: None,
        }
    }

    /// A row says the most pressing thing: a run going, then a failure,
    /// then off, then on.
    #[test]
    fn a_row_shows_the_most_pressing_state() {
        use navak_core::schedule::RunStatus;
        let failed = run(RunStatus::Failed);
        let done = run(RunStatus::Done);
        assert_eq!(
            row_state(&task_view(true, true, Some("x")), Some(&failed)),
            RowState::Running
        );
        assert_eq!(
            row_state(&task_view(false, false, Some("no folder")), None),
            RowState::Failed
        );
        assert_eq!(
            row_state(&task_view(true, false, None), Some(&failed)),
            RowState::Failed
        );
        assert_eq!(
            row_state(&task_view(false, false, None), Some(&done)),
            RowState::Off
        );
        assert_eq!(
            row_state(&task_view(true, false, None), Some(&done)),
            RowState::On
        );
        assert_eq!(row_state(&task_view(true, false, None), None), RowState::On);
    }
}
