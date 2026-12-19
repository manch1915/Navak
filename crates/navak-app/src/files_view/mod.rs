//! The files panel as GPUI draws it, beside the feed: the tree of the
//! session's folder ([`crate::files::FileTree`]) and the read-only view of
//! one file ([`crate::files::viewer::Viewer`]). The view turns keys and
//! clicks into the models' calls and passes what they ask of the engine
//! out as [`FilesCommand`]s, which the window hands to the bridge.
//!
//! Why not the component library's `Tree`: its state holds the whole
//! hierarchy and rebuilds its flat list on every change; the engine gives
//! a directory page by page, open directories are watched one by one and a
//! re-read must replace only its own subtree. The rows are drawn here as a
//! virtual list of one height ([`render`]), like the changes panel's diff.
//! The file's text is drawn the same way, a virtual list of lines coloured
//! off the interface thread by the feed's `syntect` highlighting
//! (`crate::code::syntax`; why `syntect`: `docs/DECISIONS.md`, 2026-12-03),
//! not with the library's `Editor`: an editing buffer would hold a second
//! copy of the text and offer edits a read-only view must not have. No new
//! dependency.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Alt+E` shows or closes the panel; in the
//! tree `↑↓`, `PageUp`/`PageDown`, `Home`/`End`, `→` open, `←` close or up,
//! `Enter` open a file, letters search among the rows shown, `F5` reads
//! the node again, `Ctrl+Enter` opens the file in the external editor,
//! `Shift+Alt+R` shows it in Explorer, `Esc` ends the search or closes;
//! in the viewer the same moves over lines and `Esc` back to the tree.

pub mod probe;
pub mod render;

use std::time::Instant;

use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    KeyBinding, KeyDownEvent, Render, Task, UniformListScrollHandle, Window,
};
use navak_core::model::SessionId;

use crate::code::syntax::{self, Budget, Resume, Span};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::files::external::{self, ExternalError};
use crate::files::viewer::Viewer;
use crate::files::{FileTree, Opened};
use crate::i18n::Strings;
use crate::sidebar::WINDOW_CONTEXT;

gpui_kit::actions!(
    files,
    [
        /// Shows the files of the session in front, or closes the panel.
        ShowFiles,
        /// The next row or line.
        FilesNext,
        /// The previous row or line.
        FilesPrevious,
        /// A page down.
        FilesPageDown,
        /// A page up.
        FilesPageUp,
        /// The first row or line.
        FilesFirst,
        /// The last row or line.
        FilesLast,
        /// Opens the directory under the cursor, or steps into it.
        FilesExpand,
        /// Closes the directory under the cursor, or goes up.
        FilesCollapse,
        /// Opens the file or directory under the cursor.
        FilesOpen,
        /// Reads the node under the cursor again.
        FilesReload,
        /// Opens the file in the program Windows opens it with.
        FilesOpenExternal,
        /// Shows the file in Explorer.
        FilesReveal,
        /// Ends the search, or closes the panel and gives focus back.
        FilesClose,
        /// From the file back to the tree.
        FilesBack,
    ]
);

/// Key context of the whole panel.
pub const PANEL_CONTEXT: &str = "FilesPanel";
/// Key context of the tree while it holds focus.
pub const TREE_CONTEXT: &str = "FileTree";
/// Key context of the viewer while it holds focus.
pub const VIEWER_CONTEXT: &str = "FileViewer";

/// Rows a page moves.
const PAGE_ROWS: usize = 20;

/// Text coloured at most per file; past it the lines stay plain.
pub const HIGHLIGHT_BYTES: usize = 1024 * 1024;

/// Every binding of the panel.
pub fn bindings() -> Vec<KeyBinding> {
    let window = Some(WINDOW_CONTEXT);
    let tree = Some(TREE_CONTEXT);
    let viewer = Some(VIEWER_CONTEXT);
    let mut all = vec![KeyBinding::new("ctrl-alt-e", ShowFiles, window)];
    for context in [tree, viewer] {
        all.extend([
            KeyBinding::new("down", FilesNext, context),
            KeyBinding::new("up", FilesPrevious, context),
            KeyBinding::new("pagedown", FilesPageDown, context),
            KeyBinding::new("pageup", FilesPageUp, context),
            KeyBinding::new("home", FilesFirst, context),
            KeyBinding::new("end", FilesLast, context),
            KeyBinding::new("ctrl-enter", FilesOpenExternal, context),
            KeyBinding::new("shift-alt-r", FilesReveal, context),
            KeyBinding::new("f5", FilesReload, context),
        ]);
    }
    all.extend([
        KeyBinding::new("right", FilesExpand, tree),
        KeyBinding::new("left", FilesCollapse, tree),
        KeyBinding::new("enter", FilesOpen, tree),
        KeyBinding::new("escape", FilesClose, tree),
        KeyBinding::new("escape", FilesBack, viewer),
    ]);
    all
}

/// Registers the panel's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The panel's window-wide key on `element`, the window's root.
pub fn window_keys(view: &Entity<FilesView>, element: Div) -> Div {
    let files = view.clone();
    element.on_action(move |_: &ShowFiles, window, cx| {
        files.update(cx, |this, cx| this.toggle(window, cx));
    })
}

/// A call for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct FilesCommand(pub PanelRequest);

impl EventEmitter<FilesCommand> for FilesView {}

/// What came of «open externally» or «show in Explorer».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum External {
    /// Handed to Explorer.
    Done,
    /// Not done, and why.
    Refused(ExternalError),
}

/// The colours of the file shown, worked out off the interface thread.
#[derive(Default)]
pub(crate) struct Colours {
    /// The viewer's text revision they are of.
    pub(crate) revision: u64,
    pub(crate) lines: Vec<Box<[Span]>>,
    task: Option<Task<()>>,
}

/// The panel. See the module documentation.
pub struct FilesView {
    pub(crate) strings: &'static Strings,
    pub(crate) tree: FileTree,
    pub(crate) viewer: Viewer,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) tree_focus: FocusHandle,
    pub(crate) viewer_focus: FocusHandle,
    pub(crate) rows_scroll: UniformListScrollHandle,
    pub(crate) lines_scroll: UniformListScrollHandle,
    pub(crate) colours: Colours,
    pub(crate) external: Option<External>,
    return_focus: Option<FocusHandle>,
    pub(crate) probe: Option<probe::FilesProbe>,
}

impl FilesView {
    /// A closed panel.
    pub fn new(strings: &'static Strings, cx: &mut Context<Self>) -> Self {
        Self {
            strings,
            tree: FileTree::new(),
            viewer: Viewer::new(),
            focus_handle: cx.focus_handle(),
            tree_focus: cx.focus_handle(),
            viewer_focus: cx.focus_handle(),
            rows_scroll: UniformListScrollHandle::new(),
            lines_scroll: UniformListScrollHandle::new(),
            colours: Colours::default(),
            external: None,
            return_focus: None,
            probe: None,
        }
    }

    /// Arms the check (`--files-act=…`): it starts once a session shows.
    pub fn arm(&mut self, probe: Option<probe::FilesProbe>) {
        self.probe = probe;
    }

    /// The tree.
    pub fn tree(&self) -> &FileTree {
        &self.tree
    }

    /// The viewer.
    pub fn viewer(&self) -> &Viewer {
        &self.viewer
    }

    /// Whether an answer is this panel's.
    pub fn owns(request: RequestId) -> bool {
        FileTree::owns_any(request)
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(FilesCommand(ask));
        }
    }

    // --- From the window -------------------------------------------------------

    /// The link is up again: watches are restored and open directories read.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let asks = self.tree.on_connected();
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// The pane in front shows `session` now.
    pub fn follow(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        if self.tree.session() == session.as_ref() {
            return;
        }
        let asks = self.tree.follow(session);
        self.emit_all(asks, cx);
        self.viewer.close();
        self.colours = Colours::default();
        self.external = None;
        self.rows_scroll
            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
        cx.notify();
    }

    /// `files.changed` for `path` of `session`.
    pub fn on_changed(&mut self, session: &SessionId, path: &str, cx: &mut Context<Self>) {
        let ask = self.tree.on_changed(session, path);
        if ask.is_some() {
            self.emit_all(ask, cx);
            cx.notify();
        }
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        if Viewer::owns(request) {
            let ask = self.viewer.on_answer(request, outcome);
            self.emit_all(ask, cx);
            self.colour(cx);
        } else {
            let asks = self.tree.on_answer(request, outcome);
            self.emit_all(asks, cx);
            self.keep_cursor_in_view();
        }
        cx.notify();
    }

    // --- Showing ---------------------------------------------------------------

    /// `Ctrl+Alt+E`: shows the panel, or closes it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.is_open() {
            self.close(window, cx);
        } else {
            self.show(window, cx);
        }
    }

    /// Shows the tree with focus in it.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
        let asks = self.tree.show();
        self.emit_all(asks, cx);
        window.focus(&self.tree_focus, cx);
        cx.notify();
    }

    /// Closes the panel; watches end, focus goes back where it was.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.tree.hide();
        self.emit_all(asks, cx);
        self.viewer.close();
        self.colours = Colours::default();
        self.external = None;
        let back = self.return_focus.take();
        if self.focus_handle.contains_focused(window, cx)
            && let Some(back) = back
        {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    pub(crate) fn keep_cursor_in_view(&mut self) {
        self.rows_scroll
            .scroll_to_item(self.tree.cursor(), gpui_kit::ScrollStrategy::Center);
    }

    fn moved(&mut self, ask: Option<PanelRequest>, cx: &mut Context<Self>) {
        self.emit_all(ask, cx);
        self.keep_cursor_in_view();
        cx.notify();
    }

    /// Puts the cursor on `row` (a click); a second click on it opens it.
    pub(crate) fn click_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.tree_focus, cx);
        if self.tree.cursor() == row {
            self.open_under_cursor(window, cx);
        } else {
            let ask = self.tree.move_to(row);
            self.moved(ask, cx);
        }
    }

    /// `Enter`: a directory opens or closes, a file shows in the viewer.
    pub(crate) fn open_under_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.external = None;
        let (opened, asks) = self.tree.enter();
        self.emit_all(asks, cx);
        if let Opened::File(path) = opened
            && let Some(session) = self.tree.session().cloned()
        {
            let ask = self.viewer.open(session, &path);
            self.colours = Colours::default();
            self.emit_all(ask, cx);
            self.lines_scroll
                .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
            window.focus(&self.viewer_focus, cx);
        }
        self.keep_cursor_in_view();
        cx.notify();
    }

    /// From the viewer back to the tree.
    pub(crate) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer.close();
        self.colours = Colours::default();
        self.external = None;
        window.focus(&self.tree_focus, cx);
        self.keep_cursor_in_view();
        cx.notify();
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.clear_search() {
            cx.notify();
        } else {
            self.close(window, cx);
        }
    }

    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.external = None;
        if self.viewer.is_open() {
            let ask = self.viewer.reload();
            self.colours = Colours::default();
            self.emit_all(ask, cx);
        } else {
            let ask = self.tree.reload_node();
            self.emit_all(ask, cx);
        }
        cx.notify();
    }

    fn on_tree_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        if keystroke.key == "backspace" {
            cx.stop_propagation();
            self.tree.search_back(Instant::now());
            self.keep_cursor_in_view();
            cx.notify();
            return;
        }
        let Some(text) = keystroke.key_char.as_deref() else {
            return;
        };
        if text.chars().count() != 1 || text.chars().any(char::is_control) || text == " " {
            return;
        }
        cx.stop_propagation();
        self.tree.type_ahead(text, Instant::now());
        self.keep_cursor_in_view();
        cx.notify();
    }

    // --- The viewer ------------------------------------------------------------

    fn viewer_moved(&mut self, cx: &mut Context<Self>) {
        self.lines_scroll
            .scroll_to_item(self.viewer.cursor(), gpui_kit::ScrollStrategy::Center);
        cx.notify();
    }

    /// Colours the file once its text is in, off the interface thread.
    fn colour(&mut self, cx: &mut Context<Self>) {
        if !self.viewer.complete() || self.colours.revision == self.viewer.revision() {
            return;
        }
        let revision = self.viewer.revision();
        self.colours.revision = revision;
        self.colours.lines.clear();
        let name = self.viewer.name().to_owned();
        let text = self.viewer.text().to_owned();
        let job = cx.background_spawn(async move {
            let grammar = syntax::grammar_for(&name)?;
            let mut resume = Resume::start(&grammar);
            let budget = Budget {
                lines: usize::MAX,
                bytes: HIGHLIGHT_BYTES,
            };
            let (lines, _) = syntax::highlight_lines(&grammar, &mut resume, &text, 0, true, budget);
            Some(lines)
        });
        self.colours.task = Some(cx.spawn(async move |this, cx| {
            let lines = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.colours.revision == revision
                    && let Some(lines) = lines
                {
                    this.colours.lines = lines;
                    cx.notify();
                }
            });
        }));
    }

    // --- Outside ---------------------------------------------------------------

    /// The file in the viewer, or the one under the tree's cursor.
    fn chosen_path(&self) -> Option<String> {
        if self.viewer.is_open() {
            return Some(self.viewer.path().to_owned());
        }
        let node = self.tree.cursor_node()?;
        (node.kind == navak_ipc::FileKind::File).then(|| node.path.clone())
    }

    /// Opens the file in the program Windows opens it with (`reveal`:
    /// shows it in Explorer), off the interface thread.
    pub(crate) fn outside(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let (Some(root), Some(relative)) = (self.tree.root_path(), self.chosen_path()) else {
            return;
        };
        let path = match external::full_path(root, &relative) {
            Ok(path) => path,
            Err(error) => {
                self.external = Some(External::Refused(error));
                cx.notify();
                return;
            }
        };
        if !reveal && let Err(error) = external::command(&path, false) {
            self.external = Some(External::Refused(error));
            cx.notify();
            return;
        }
        let job = cx.background_spawn(async move { external::run(&path, reveal) });
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            let _ = this.update(cx, |this, cx| {
                this.external = Some(match outcome {
                    Ok(()) => External::Done,
                    Err(error) => External::Refused(error),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for FilesView {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        if let Some(probe) = &self.probe
            && self.tree.session().is_some()
        {
            probe.start(cx.entity(), window);
        }
        render::render(self, window, cx)
    }
}

impl FilesView {
    /// The tree's actions and its search keys.
    pub(crate) fn tree_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &FilesNext, _, cx| {
                let ask = this.tree.step(true);
                this.moved(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesPrevious, _, cx| {
                let ask = this.tree.step(false);
                this.moved(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesPageDown, _, cx| {
                let ask = this.tree.page(true, PAGE_ROWS);
                this.moved(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesPageUp, _, cx| {
                let ask = this.tree.page(false, PAGE_ROWS);
                this.moved(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesFirst, _, cx| {
                let ask = this.tree.edge(false);
                this.moved(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesLast, _, cx| {
                let ask = this.tree.edge(true);
                this.moved(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesExpand, _, cx| {
                let asks = this.tree.expand();
                this.emit_all(asks, cx);
                this.moved(None, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesCollapse, _, cx| {
                let asks = this.tree.collapse();
                this.emit_all(asks, cx);
                this.moved(None, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesOpen, window, cx| {
                this.open_under_cursor(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FilesClose, window, cx| this.escape(window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.on_tree_key(event, cx);
            }))
    }

    /// The viewer's actions.
    pub(crate) fn viewer_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &FilesNext, _, cx| {
                this.viewer.step(true);
                this.viewer_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &FilesPrevious, _, cx| {
                this.viewer.step(false);
                this.viewer_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &FilesPageDown, _, cx| {
                this.viewer.page(true, PAGE_ROWS);
                this.viewer_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &FilesPageUp, _, cx| {
                this.viewer.page(false, PAGE_ROWS);
                this.viewer_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &FilesFirst, _, cx| {
                this.viewer.edge(false);
                this.viewer_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &FilesLast, _, cx| {
                this.viewer.edge(true);
                this.viewer_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &FilesBack, window, cx| this.back(window, cx)))
    }

    /// The panel's root actions: both parts.
    pub(crate) fn panel_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &FilesReload, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &FilesOpenExternal, _, cx| this.outside(false, cx)))
            .on_action(cx.listener(|this, _: &FilesReveal, _, cx| this.outside(true, cx)))
    }
}

impl crate::window::MainWindow {
    /// The files panel, for probes.
    pub fn files(&self) -> &Entity<FilesView> {
        &self.files
    }

    /// Arms the files check (`--files-act=…`): it starts once a session
    /// shows in front.
    pub fn with_files_checks(
        self,
        probe: Option<probe::FilesProbe>,
        cx: &mut Context<Self>,
    ) -> Self {
        self.files.update(cx, |files, _| files.arm(probe));
        self
    }

    /// Passes a call of the files panel to the bridge; one that cannot go
    /// is answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_files(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            // Deferred: the panel may be the one emitting right now.
            let files = self.files.clone();
            cx.defer(move |cx| {
                files.update(cx, |files, cx| {
                    files.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_parses_and_letters_are_left_to_the_search() {
        for binding in bindings() {
            let _ = binding.keystrokes();
        }
        // A letter bound in the tree would never reach the quick search.
        let bound_letter = bindings().iter().any(|binding| {
            binding
                .predicate()
                .is_some_and(|p| p.to_string() == TREE_CONTEXT)
                && binding.keystrokes().iter().any(|stroke| {
                    let m = stroke.modifiers();
                    !m.control && !m.alt && !m.platform && stroke.key().chars().count() == 1
                })
        });
        assert!(!bound_letter, "a bare letter is bound in the tree");
    }
}
