//! The terminal panel as GPUI draws it, beside the feed: the session's
//! terminals as tabs and the grid of the one in front. The model is
//! [`crate::terminal::Terminals`]; the view turns keys, clicks and the
//! panel's size into its calls and passes what it asks of the engine out as
//! [`TerminalCommand`]s, which the window hands to the bridge.
//!
//! Keys (`docs/KEYS.md`). `` Ctrl+` `` shows the panel with focus in the
//! terminal, hides it from there (the shell keeps running) and brings focus
//! back from elsewhere. While focus is in the grid every key goes to the
//! shell, the window's bindings included, except the terminal's own and
//! [`crate::terminal::keys::WINDOW_ACTIONS_IN_TERMINAL`]: GPUI's bindings
//! run before an element's key listeners, so a keystroke interceptor takes
//! the keys first ([`TerminalView::new`]).
//!
//! The grid draws only the rows shown: the screen's, or the scrollback's
//! when scrolled back (read page by page with `terminals.snapshot`). A row
//! is turned into text and runs again only when its revision moved.

pub mod probe;
pub mod render;

use std::time::Instant;

use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, KeyBinding, Keystroke, Pixels, Point as PxPoint, Render, Subscription,
    Task, Window,
};
use navak_core::model::SessionId;
use navak_ipc::{TerminalId, TerminalShell};

use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::sidebar::WINDOW_CONTEXT;
use crate::terminal::keys::{self, Press};
use crate::terminal::select::Point;
use crate::terminal::text::line_text;
use crate::terminal::{Pasted, Terminals, links};

gpui_kit::actions!(
    terminal,
    [
        /// Shows the terminal of the session in front, or hides the panel.
        ShowTerminal,
        /// Opens a new terminal in the session's folder.
        NewTerminal,
        /// Closes the terminal in front: its programs end.
        CloseTerminal,
        /// Copies the selection.
        TerminalCopy,
        /// Pastes the clipboard.
        TerminalPaste,
        /// Starts selecting from the keyboard.
        TerminalSelectMode,
        /// Scrolls a page back into the scrollback.
        TerminalScrollPageUp,
        /// Scrolls a page towards the bottom.
        TerminalScrollPageDown,
        /// Scrolls to the oldest line kept.
        TerminalScrollTop,
        /// Scrolls back to the bottom.
        TerminalScrollBottom,
        /// The next terminal.
        TerminalNextTab,
        /// The previous terminal.
        TerminalPreviousTab,
        /// Keyboard selection: a column left.
        MarkLeft,
        /// Keyboard selection: a column right.
        MarkRight,
        /// Keyboard selection: a line up.
        MarkUp,
        /// Keyboard selection: a line down.
        MarkDown,
        /// Keyboard selection: to the start of the line.
        MarkLineStart,
        /// Keyboard selection: to the end of the line.
        MarkLineEnd,
        /// Keyboard selection: a page up.
        MarkPageUp,
        /// Keyboard selection: a page down.
        MarkPageDown,
        /// Keyboard selection: copy it and stop selecting.
        MarkCopy,
        /// Keyboard selection: stop selecting.
        MarkEnd,
    ]
);

/// Key context of the panel: the terminal's own keys.
pub const PANEL_CONTEXT: &str = "Terminal";
/// Key context of the grid while it takes typing.
pub const GRID_CONTEXT: &str = "TerminalGrid";
/// Key context of the grid while the keyboard selects.
pub const SELECT_CONTEXT: &str = "TerminalSelect";

/// The panel's key, as in VS Code.
pub const SHOW_KEYS: &str = "ctrl-`";

/// Every binding of the panel.
pub fn bindings() -> Vec<KeyBinding> {
    let panel = Some(PANEL_CONTEXT);
    let select = Some(SELECT_CONTEXT);
    vec![
        KeyBinding::new(SHOW_KEYS, ShowTerminal, Some(WINDOW_CONTEXT)),
        KeyBinding::new("ctrl-shift-t", NewTerminal, panel),
        KeyBinding::new("ctrl-shift-w", CloseTerminal, panel),
        KeyBinding::new("ctrl-shift-c", TerminalCopy, panel),
        KeyBinding::new("ctrl-v", TerminalPaste, panel),
        KeyBinding::new("ctrl-shift-v", TerminalPaste, panel),
        KeyBinding::new("shift-insert", TerminalPaste, panel),
        KeyBinding::new("ctrl-shift-m", TerminalSelectMode, panel),
        KeyBinding::new("shift-pageup", TerminalScrollPageUp, panel),
        KeyBinding::new("shift-pagedown", TerminalScrollPageDown, panel),
        KeyBinding::new("ctrl-shift-home", TerminalScrollTop, panel),
        KeyBinding::new("ctrl-shift-end", TerminalScrollBottom, panel),
        KeyBinding::new("ctrl-shift-pagedown", TerminalNextTab, panel),
        KeyBinding::new("ctrl-shift-pageup", TerminalPreviousTab, panel),
        KeyBinding::new("left", MarkLeft, select),
        KeyBinding::new("right", MarkRight, select),
        KeyBinding::new("up", MarkUp, select),
        KeyBinding::new("down", MarkDown, select),
        KeyBinding::new("home", MarkLineStart, select),
        KeyBinding::new("end", MarkLineEnd, select),
        KeyBinding::new("pageup", MarkPageUp, select),
        KeyBinding::new("pagedown", MarkPageDown, select),
        KeyBinding::new("enter", MarkCopy, select),
        KeyBinding::new("ctrl-c", MarkCopy, select),
        KeyBinding::new("escape", MarkEnd, select),
    ]
}

/// Registers the panel's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The panel's window-wide commands on `element`, the window's root: the
/// palette sends them from anywhere.
pub fn window_keys(view: &Entity<TerminalView>, element: Div) -> Div {
    let show = view.clone();
    let new = view.clone();
    let close = view.clone();
    element
        .on_action(move |_: &ShowTerminal, window, cx| {
            show.update(cx, |this, cx| this.toggle(window, cx));
        })
        .on_action(move |_: &NewTerminal, window, cx| {
            new.update(cx, |this, cx| this.new_terminal(None, window, cx));
        })
        .on_action(move |_: &CloseTerminal, _, cx| {
            close.update(cx, |this, cx| this.close_terminal(cx));
        })
}

/// A call for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct TerminalCommand(pub PanelRequest);

impl EventEmitter<TerminalCommand> for TerminalView {}

/// Pixel sizes of one cell of the grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellSize {
    /// Width of a column.
    pub width: f32,
    /// Height of a row.
    pub height: f32,
}

/// The panel. See the module documentation.
pub struct TerminalView {
    pub(crate) strings: &'static Strings,
    pub(crate) model: Terminals,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) grid_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    /// The cell, from the code font as last laid out.
    pub(crate) cell: Option<CellSize>,
    /// Where the grid stands in the window, from the last frame.
    pub(crate) grid_origin: Option<PxPoint<Pixels>>,
    pub(crate) rows: render::RowCache,
    resize_timer: Option<Task<()>>,
    dragging: bool,
    /// «Copied», shown until the next key.
    pub(crate) copied: bool,
    /// A check set the size: layout does not change it.
    pub(crate) pinned_size: bool,
    _intercept: Subscription,
    pub(crate) probe: Option<probe::TermProbe>,
}

impl TerminalView {
    /// A closed panel. Registers the keystroke interceptor that sends keys
    /// to the shell while focus is in the grid.
    pub fn new(strings: &'static Strings, cx: &mut Context<Self>) -> Self {
        let view = cx.entity().downgrade();
        let intercept = cx.intercept_keystrokes(move |event, window, cx| {
            if !event
                .context_stack
                .iter()
                .any(|context| context.contains(GRID_CONTEXT))
            {
                return;
            }
            if keys::is_modifier(&event.keystroke.key) {
                return;
            }
            let (bindings, _) = cx
                .key_bindings()
                .borrow()
                .bindings_for_input(std::slice::from_ref(&event.keystroke), &event.context_stack);
            if bindings
                .iter()
                .any(|binding| keys::left_to_window(binding.action().name()))
            {
                return;
            }
            let Some(view) = view.upgrade() else {
                return;
            };
            let keystroke = event.keystroke.clone();
            view.update(cx, |this, cx| this.on_key(&keystroke, window, cx));
            cx.stop_propagation();
        });
        Self {
            strings,
            model: Terminals::new(),
            focus_handle: cx.focus_handle(),
            grid_focus: cx.focus_handle(),
            return_focus: None,
            cell: None,
            grid_origin: None,
            rows: render::RowCache::default(),
            resize_timer: None,
            dragging: false,
            copied: false,
            pinned_size: false,
            _intercept: intercept,
            probe: None,
        }
    }

    /// The model.
    pub fn model(&self) -> &Terminals {
        &self.model
    }

    /// Whether an answer is this panel's.
    pub fn owns(request: RequestId) -> bool {
        Terminals::owns(request)
    }

    pub(crate) fn emit_all(
        &mut self,
        asks: impl IntoIterator<Item = PanelRequest>,
        cx: &mut Context<Self>,
    ) {
        for ask in asks {
            cx.emit(TerminalCommand(ask));
        }
    }

    // --- From the window -------------------------------------------------------

    /// The link is up again: the terminals are listed and subscribed anew.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.on_connected();
        self.rows.clear();
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// The pane in front shows `session` now.
    pub fn follow(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        let asks = self.model.follow(session);
        self.rows.clear();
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
        let asks = self.model.on_answer(request, outcome, Instant::now());
        self.emit_all(asks, cx);
        self.schedule_resize(cx);
        cx.notify();
    }

    /// `terminal.output`.
    pub fn on_output(&mut self, output: navak_ipc::TerminalOutput, cx: &mut Context<Self>) {
        let asks = self.model.on_output(output);
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// `terminal.exited`.
    pub fn on_exited(&mut self, id: &TerminalId, code: u32, cx: &mut Context<Self>) {
        self.model.on_exited(id, code);
        cx.notify();
    }

    // --- Showing ---------------------------------------------------------------

    /// `` Ctrl+` ``: shows the panel with focus in the grid; from the grid
    /// hides it; from elsewhere brings focus back to it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() {
            self.show(window, cx);
        } else if self.focus_handle.contains_focused(window, cx) {
            self.hide(window, cx);
        } else {
            self.remember_focus(window, cx);
            window.focus(&self.grid_focus, cx);
            cx.notify();
        }
    }

    fn remember_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
    }

    /// Shows the panel with focus in the grid.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        let asks = self.model.show();
        self.emit_all(asks, cx);
        window.focus(&self.grid_focus, cx);
        cx.notify();
    }

    /// Hides the panel: the terminal is unsubscribed and keeps running;
    /// focus goes back where it was.
    pub fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.model.hide();
        self.emit_all(asks, cx);
        self.rows.clear();
        self.resize_timer = None;
        let back = self.return_focus.take();
        if self.focus_handle.contains_focused(window, cx)
            && let Some(back) = back
        {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    /// A new terminal (`shell`, or the engine's default); shows the panel
    /// first when it is hidden.
    pub fn new_terminal(
        &mut self,
        shell: Option<TerminalShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.model.is_open() {
            self.remember_focus(window, cx);
            let asks = self.model.show();
            self.emit_all(asks, cx);
        }
        let asks = self.model.open_new(shell);
        self.rows.clear();
        self.emit_all(asks, cx);
        window.focus(&self.grid_focus, cx);
        cx.notify();
    }

    /// Kills the terminal in front.
    pub fn close_terminal(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.close_active();
        self.rows.clear();
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// «Open again» after the shell exited.
    pub fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.model.reopen();
        self.rows.clear();
        self.emit_all(asks, cx);
        window.focus(&self.grid_focus, cx);
        cx.notify();
    }

    /// Brings tab `index` to the front.
    pub fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.model.select(index);
        self.rows.clear();
        self.emit_all(asks, cx);
        window.focus(&self.grid_focus, cx);
        cx.notify();
    }

    fn cycle(&mut self, forward: bool, cx: &mut Context<Self>) {
        let asks = self.model.cycle(forward);
        self.rows.clear();
        self.emit_all(asks, cx);
        cx.notify();
    }

    // --- Size ------------------------------------------------------------------

    /// The grid holds `cols` × `rows` now (from layout, or a check).
    pub fn set_size(&mut self, cols: u16, rows: u16, cx: &mut Context<Self>) {
        if self.model.size() == Some((cols, rows)) {
            return;
        }
        let asks = self.model.set_size(cols, rows, Instant::now());
        self.emit_all(asks, cx);
        self.schedule_resize(cx);
    }

    /// A size waiting for its turn goes when its turn comes.
    fn schedule_resize(&mut self, cx: &mut Context<Self>) {
        let Some(wait) = self.model.resize_due(Instant::now()) else {
            return;
        };
        if wait.is_zero() {
            let asks = self.model.resize_active(Instant::now());
            self.emit_all(asks, cx);
            return;
        }
        if self.resize_timer.is_some() {
            return;
        }
        self.resize_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.resize_timer = None;
                let asks = this.model.resize_active(Instant::now());
                this.emit_all(asks, cx);
                this.schedule_resize(cx);
            });
        }));
    }

    // --- Keys ------------------------------------------------------------------

    /// A key while focus is in the grid (the interceptor's).
    fn on_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        self.copied = false;
        let key = keystroke.key.as_str();
        if self.model.pending_paste().is_some() {
            match key {
                "enter" => {
                    let asks = self.model.confirm_paste();
                    self.emit_all(asks, cx);
                }
                "escape" => self.model.cancel_paste(),
                _ => {}
            }
            cx.notify();
            return;
        }
        if self.model.pending_link().is_some() {
            match key {
                "enter" => self.open_link(cx),
                "escape" => self.model.cancel_link(),
                _ => {}
            }
            cx.notify();
            return;
        }
        let modifiers = &keystroke.modifiers;
        let press = Press {
            key,
            key_char: keystroke.key_char.as_deref(),
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        };
        if press.ctrl && !press.alt && !press.shift && key == "c" && self.copy(cx) {
            return;
        }
        let Some(tab) = self.model.active() else {
            return;
        };
        let modes = tab.screen.modes();
        let Some(bytes) = keys::bytes(&press, modes) else {
            return;
        };
        self.model.clear_selection();
        let asks = self.model.type_text(&bytes);
        self.emit_all(asks, cx);
        let _ = window;
        cx.notify();
    }

    /// Copies the selection; `false` when nothing is selected.
    pub(crate) fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.model.selected_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.model.clear_selection();
        self.copied = true;
        cx.notify();
        true
    }

    /// Pastes `text` (the clipboard's, or a check's).
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.copied = false;
        if let Pasted::Sent(asks) = self.model.paste(text) {
            self.emit_all(asks, cx);
        }
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        self.paste_text(&text, cx);
    }

    pub(crate) fn confirm_paste(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.confirm_paste();
        self.emit_all(asks, cx);
        cx.notify();
    }

    pub(crate) fn cancel_paste(&mut self, cx: &mut Context<Self>) {
        self.model.cancel_paste();
        cx.notify();
    }

    pub(crate) fn open_link(&mut self, cx: &mut Context<Self>) {
        if let Some(address) = self.model.confirm_link() {
            cx.open_url(&address);
        }
        cx.notify();
    }

    pub(crate) fn cancel_link(&mut self, cx: &mut Context<Self>) {
        self.model.cancel_link();
        cx.notify();
    }

    fn scrolled(&mut self, asks: Vec<PanelRequest>, cx: &mut Context<Self>) {
        self.emit_all(asks, cx);
        cx.notify();
    }

    // --- Mouse -----------------------------------------------------------------

    /// The buffer place under `position`, rounded to the nearest column
    /// boundary (`round`) or the column it falls in.
    fn point_at(&self, position: PxPoint<Pixels>, round: bool) -> Option<Point> {
        let cell = self.cell?;
        let origin = self.grid_origin?;
        let tab = self.model.active()?;
        let x = (f32::from(position.x) - f32::from(origin.x)).max(0.0) / cell.width;
        let y = (f32::from(position.y) - f32::from(origin.y)).max(0.0) / cell.height;
        let visible = tab.visible();
        let row = (y.floor() as u64).min(u64::from(tab.screen.rows().saturating_sub(1)));
        let col = if round { x.round() } else { x.floor() };
        let col = (col.max(0.0) as u16).min(tab.screen.cols());
        Some(Point {
            line: visible.start + row,
            col,
        })
    }

    /// The address under `position`, if any.
    fn link_at(&self, position: PxPoint<Pixels>) -> Option<String> {
        let at = self.point_at(position, false)?;
        let tab = self.model.active()?;
        let line = tab.screen.line_at(at.line)?;
        let text = line_text(line);
        let byte = text.byte_at_col(at.col);
        links::find(&text.text)
            .into_iter()
            .find(|range| range.contains(&byte))
            .map(|range| text.text[range].to_owned())
    }

    pub(crate) fn mouse_down(
        &mut self,
        position: PxPoint<Pixels>,
        ctrl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_focus(window, cx);
        window.focus(&self.grid_focus, cx);
        self.copied = false;
        if ctrl {
            if let Some(address) = self.link_at(position) {
                self.model.ask_link(&address);
            }
            cx.notify();
            return;
        }
        if let Some(at) = self.point_at(position, true) {
            self.model.select_from(at);
            self.dragging = true;
        }
        cx.notify();
    }

    pub(crate) fn mouse_move(&mut self, position: PxPoint<Pixels>, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        if let Some(at) = self.point_at(position, true) {
            self.model.select_to(at);
            cx.notify();
        }
    }

    pub(crate) fn mouse_up(&mut self, cx: &mut Context<Self>) {
        self.dragging = false;
        let empty = self
            .model
            .active()
            .and_then(|tab| tab.selection)
            .is_none_or(|selection| selection.is_empty());
        if empty && !self.model.marking() {
            self.model.clear_selection();
        }
        cx.notify();
    }

    pub(crate) fn wheel(&mut self, lines: i64, cx: &mut Context<Self>) {
        if lines == 0 {
            return;
        }
        let asks = self.model.scroll(lines);
        self.scrolled(asks, cx);
    }
}

impl Render for TerminalView {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        if let Some(probe) = &self.probe {
            probe.start(cx.entity(), window);
        }
        render::render(self, window, cx)
    }
}

impl TerminalView {
    /// The panel's actions: on its root, so they run while focus is inside.
    pub(crate) fn panel_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &TerminalCopy, _, cx| {
                this.copy(cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalPaste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &TerminalSelectMode, _, cx| {
                this.model.start_marking();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &TerminalScrollPageUp, _, cx| {
                let asks = this.model.page(true);
                this.scrolled(asks, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalScrollPageDown, _, cx| {
                let asks = this.model.page(false);
                this.scrolled(asks, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalScrollTop, _, cx| {
                let asks = this.model.edge(true);
                this.scrolled(asks, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalScrollBottom, _, cx| {
                let asks = this.model.edge(false);
                this.scrolled(asks, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalNextTab, _, cx| this.cycle(true, cx)))
            .on_action(cx.listener(|this, _: &TerminalPreviousTab, _, cx| this.cycle(false, cx)))
    }

    /// The keyboard selection's actions.
    pub(crate) fn mark_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        let step = |dx: i32, dy: i64| {
            move |this: &mut Self, cx: &mut Context<Self>| {
                let asks = this.model.mark_step(dx, dy);
                this.scrolled(asks, cx);
            }
        };
        let page = |up: bool| {
            move |this: &mut Self, cx: &mut Context<Self>| {
                let rows = this
                    .model
                    .active()
                    .map_or(1, |tab| i64::from(tab.screen.rows()).max(2) - 1);
                let asks = this.model.mark_step(0, if up { -rows } else { rows });
                this.scrolled(asks, cx);
            }
        };
        let left = step(-1, 0);
        let right = step(1, 0);
        let up = step(0, -1);
        let down = step(0, 1);
        let page_up = page(true);
        let page_down = page(false);
        element
            .on_action(cx.listener(move |this, _: &MarkLeft, _, cx| left(this, cx)))
            .on_action(cx.listener(move |this, _: &MarkRight, _, cx| right(this, cx)))
            .on_action(cx.listener(move |this, _: &MarkUp, _, cx| up(this, cx)))
            .on_action(cx.listener(move |this, _: &MarkDown, _, cx| down(this, cx)))
            .on_action(cx.listener(move |this, _: &MarkPageUp, _, cx| page_up(this, cx)))
            .on_action(cx.listener(move |this, _: &MarkPageDown, _, cx| page_down(this, cx)))
            .on_action(cx.listener(|this, _: &MarkLineStart, _, cx| {
                this.model.mark_line_edge(false);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &MarkLineEnd, _, cx| {
                this.model.mark_line_edge(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &MarkCopy, _, cx| {
                if !this.copy(cx) {
                    this.model.clear_selection();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &MarkEnd, _, cx| {
                this.model.clear_selection();
                cx.notify();
            }))
    }
}

/// The terminal panel of a new window, with the subscription that takes its
/// calls to the bridge.
pub fn attach(
    strings: &'static Strings,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<TerminalView>, Subscription) {
    let view = cx.new(|cx| TerminalView::new(strings, cx));
    let subscription = cx.subscribe(&view, |this, _, command: &TerminalCommand, cx| {
        this.send_terminal(command.0.clone(), cx);
    });
    (view, subscription)
}

impl crate::window::MainWindow {
    /// The terminal panel, for probes.
    pub fn terminal(&self) -> &Entity<TerminalView> {
        &self.terminal
    }

    /// Arms the terminal check (`--term-act=…`): it starts once a session
    /// shows in front.
    pub fn with_terminal_checks(
        self,
        steps: Option<Vec<probe::TermStep>>,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(steps) = steps {
            let probe = probe::TermProbe::new(steps);
            self.terminal
                .update(cx, |terminal, _| terminal.probe = Some(probe));
        }
        self
    }

    /// Passes a call of the terminal panel to the bridge; one that cannot
    /// go is answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_terminal(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            // Deferred: the panel may be the one emitting right now.
            let terminal = self.terminal.clone();
            cx.defer(move |cx| {
                terminal.update(cx, |terminal, cx| {
                    terminal.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }
}
