//! The history search as GPUI draws it, beside the feed: the field, the
//! filters, the state of the index and the hits. The model is
//! [`super::HistorySearch`]; keys and clicks here only call it and pass what
//! it asks of the engine out as [`SearchCommand`]s.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Shift+F` shows the search or hides it; in it
//! `↑↓` move, `PgUp`/`PgDn` move a page (and read more), `Enter` opens the
//! hit, `Alt+A` agent, `Alt+P` project, `Alt+T` tool, `Alt+D` period, `Esc`
//! closes. The palette's "rebuild the index" asks here first: `Enter`
//! rebuilds, `Esc` leaves it.

use std::ops::Range;
use std::time::Instant;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, StyledText,
    Subscription, Task, UniformListScrollHandle, Window, div, uniform_list,
};
use jiff::tz::TimeZone;

use super::highlight;
use super::words;
use super::{Filters, HistorySearch, Open, Shown};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::panel_frame as frame;
use crate::panel_frame::ActionKind;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};

gpui_kit::actions!(
    history_search,
    [
        /// Shows the search of the history, or hides it.
        ShowHistorySearch,
        /// Throws the search index away and builds it again, after a question.
        RebuildSearchIndex,
        /// The next hit.
        HistoryNext,
        /// The previous hit.
        HistoryPrevious,
        /// A page of hits down; reads more near the end.
        HistoryPageDown,
        /// A page of hits up.
        HistoryPageUp,
        /// Opens the session of the hit; confirms a rebuild that asks.
        HistoryOpen,
        /// Closes the search; leaves a rebuild that asks.
        HistoryClose,
        /// The next agent of the filter.
        HistoryFilterAgent,
        /// The next project of the filter.
        HistoryFilterProject,
        /// The next tool of the filter.
        HistoryFilterTool,
        /// The next period of the filter.
        HistoryFilterPeriod,
    ]
);

/// Key context of the panel.
pub const PANEL_CONTEXT: &str = "HistorySearch";
/// The field's own keys win over the text input's (which swallows `Up`,
/// `Down` and `Enter` in a one-line field).
const FIELD: &str = "HistorySearch > Input";

/// The panel's key: F for find, as "search in files" elsewhere; `Ctrl+F`
/// is the session list's own search.
pub const SHOW_KEYS: &str = "ctrl-shift-f";

/// Every binding of the panel.
pub fn bindings() -> Vec<KeyBinding> {
    let mut all = vec![KeyBinding::new(
        SHOW_KEYS,
        ShowHistorySearch,
        Some(WINDOW_CONTEXT),
    )];
    for context in [PANEL_CONTEXT, FIELD] {
        let at = Some(context);
        all.extend([
            KeyBinding::new("down", HistoryNext, at),
            KeyBinding::new("up", HistoryPrevious, at),
            KeyBinding::new("pagedown", HistoryPageDown, at),
            KeyBinding::new("pageup", HistoryPageUp, at),
            KeyBinding::new("enter", HistoryOpen, at),
            KeyBinding::new("escape", HistoryClose, at),
            KeyBinding::new("alt-a", HistoryFilterAgent, at),
            KeyBinding::new("alt-p", HistoryFilterProject, at),
            KeyBinding::new("alt-t", HistoryFilterTool, at),
            KeyBinding::new("alt-d", HistoryFilterPeriod, at),
        ]);
    }
    all
}

/// Registers the panel's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The panel's window-wide commands on `element`, the window's root.
pub fn window_keys(view: &Entity<HistorySearchView>, element: Div) -> Div {
    let (show, rebuild) = (view.clone(), view.clone());
    element
        .on_action(move |_: &ShowHistorySearch, window, cx| {
            show.update(cx, |this, cx| this.toggle(window, cx));
        })
        .on_action(move |_: &RebuildSearchIndex, window, cx| {
            rebuild.update(cx, |this, cx| this.ask_rebuild(window, cx));
        })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// What the panel asks of the window.
#[derive(Clone, Debug)]
pub enum SearchCommand {
    /// A call for the engine.
    Call(PanelRequest),
    /// Open a session, or the latest of a project.
    Open(Open),
    /// The project filter wants the known project folders.
    NeedFolders,
}

impl EventEmitter<SearchCommand> for HistorySearchView {}

/// The panel. See the module documentation.
pub struct HistorySearchView {
    pub(crate) strings: &'static Strings,
    pub(crate) model: HistorySearch,
    pub(crate) focus_handle: FocusHandle,
    input: Entity<InputState>,
    tz: TimeZone,
    folders: Vec<String>,
    list_scroll: UniformListScrollHandle,
    return_focus: Option<FocusHandle>,
    debounce: Option<Task<()>>,
    _watch: Vec<Subscription>,
}

impl HistorySearchView {
    /// A closed panel.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = &strings.history_search;
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(s.placeholder));
        let watch = vec![cx.subscribe_in(
            &input,
            window,
            |this, state: &Entity<InputState>, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    let text = state.read(cx).value().to_string();
                    this.typed(&text, cx);
                }
            },
        )];
        Self {
            strings,
            model: HistorySearch::new(),
            focus_handle: cx.focus_handle(),
            input,
            tz: TimeZone::system(),
            folders: Vec::new(),
            list_scroll: UniformListScrollHandle::new(),
            return_focus: None,
            debounce: None,
            _watch: watch,
        }
    }

    /// The model.
    pub fn model(&self) -> &HistorySearch {
        &self.model
    }

    /// Whether an answer is the panel's.
    pub fn owns(request: RequestId) -> bool {
        HistorySearch::owns(request)
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(SearchCommand::Call(ask));
        }
    }

    fn typed(&mut self, text: &str, cx: &mut Context<Self>) {
        self.model.set_text(text, Instant::now());
        self.debounce = self.model.due().map(|_| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(super::DEBOUNCE).await;
                let _ = this.update(cx, |this, cx| {
                    let ask = this.model.tick(Instant::now(), now_ms(), &this.tz);
                    this.emit_all(ask, cx);
                    cx.notify();
                });
            })
        });
        cx.notify();
    }

    /// Puts `text` in the field as if typed (the window's check).
    pub fn type_for_check(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = text.to_owned();
        self.input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        self.typed(text, cx);
    }

    // --- From the window -------------------------------------------------------

    /// The link is up again.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.on_connected(now_ms(), &self.tz);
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
        let answered = self.model.on_answer(request, outcome);
        self.emit_all(answered.asks, cx);
        if let Some(open) = answered.open {
            cx.emit(SearchCommand::Open(open));
        }
        cx.notify();
    }

    /// The window could not show the hit's session or its project.
    pub fn not_in_list(&mut self, cx: &mut Context<Self>) {
        self.model.not_in_list();
        cx.notify();
    }

    /// The known project folders, most recently used first.
    pub fn set_folders(&mut self, folders: Vec<String>, cx: &mut Context<Self>) {
        self.folders = folders;
        cx.notify();
    }

    // --- Showing ---------------------------------------------------------------

    /// `Ctrl+Shift+F`: shows the search with focus in its field; from inside
    /// hides it; from elsewhere brings focus back to it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() {
            self.show(window, cx);
        } else if self.focus_handle.contains_focused(window, cx) {
            self.hide(window, cx);
        } else {
            self.focus_field(window, cx);
        }
    }

    fn focus_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
        let handle = self.input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Shows the panel with focus in the field.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.model.open();
        self.emit_all(asks, cx);
        cx.emit(SearchCommand::NeedFolders);
        self.focus_field(window, cx);
    }

    /// Hides the panel; focus goes back where it was.
    pub fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close();
        if let Some(back) = self.return_focus.take() {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    /// The palette's "rebuild the index": shows the panel with the question.
    pub fn ask_rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opening = !self.model.is_open();
        let asks = self.model.ask_rebuild();
        self.emit_all(asks, cx);
        if opening {
            cx.emit(SearchCommand::NeedFolders);
        }
        self.focus_field(window, cx);
    }

    // --- Acting ----------------------------------------------------------------

    fn scrolled(&mut self, ask: Option<PanelRequest>, cx: &mut Context<Self>) {
        self.emit_all(ask, cx);
        self.list_scroll
            .scroll_to_item(self.model.cursor(), gpui_kit::ScrollStrategy::Center);
        cx.notify();
    }

    fn open_or_confirm(&mut self, cx: &mut Context<Self>) {
        if self.model.confirming_rebuild() {
            let ask = self.model.confirm_rebuild();
            self.emit_all(ask, cx);
        } else {
            let answered = self.model.open_current();
            self.emit_all(answered.asks, cx);
            if let Some(open) = answered.open {
                cx.emit(SearchCommand::Open(open));
            }
        }
        cx.notify();
    }

    fn close_or_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.confirming_rebuild() {
            self.model.cancel_rebuild();
            cx.notify();
        } else {
            self.hide(window, cx);
        }
    }

    fn filter(&mut self, which: usize, cx: &mut Context<Self>) {
        let (now, tz) = (now_ms(), self.tz.clone());
        let ask = match which {
            0 => self.model.cycle_agent(now, &tz),
            1 => self.model.cycle_project(&self.folders, now, &tz),
            2 => self.model.cycle_tool(now, &tz),
            _ => self.model.cycle_period(now, &tz),
        };
        self.scrolled(ask, cx);
    }

    fn drawn_to(&mut self, end: usize, cx: &mut Context<Self>) {
        let ask = self.model.drawn_to(end);
        if ask.is_some() {
            self.emit_all(ask, cx);
            cx.notify();
        }
    }

    fn panel_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &HistoryNext, _, cx| {
                let ask = this.model.step(true);
                this.scrolled(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &HistoryPrevious, _, cx| {
                let ask = this.model.step(false);
                this.scrolled(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &HistoryPageDown, _, cx| {
                let ask = this.model.page(true);
                this.scrolled(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &HistoryPageUp, _, cx| {
                let ask = this.model.page(false);
                this.scrolled(ask, cx);
            }))
            .on_action(cx.listener(|this, _: &HistoryOpen, _, cx| this.open_or_confirm(cx)))
            .on_action(cx.listener(|this, _: &HistoryClose, w, cx| this.close_or_cancel(w, cx)))
            .on_action(cx.listener(|this, _: &HistoryFilterAgent, _, cx| this.filter(0, cx)))
            .on_action(cx.listener(|this, _: &HistoryFilterProject, _, cx| this.filter(1, cx)))
            .on_action(cx.listener(|this, _: &HistoryFilterTool, _, cx| this.filter(2, cx)))
            .on_action(cx.listener(|this, _: &HistoryFilterPeriod, _, cx| this.filter(3, cx)))
    }
}

impl Render for HistorySearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

/// The panel of a new window, with the subscription that takes its calls to
/// the bridge and its hits to the session panel.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<HistorySearchView>, Subscription) {
    let view = cx.new(|cx| HistorySearchView::new(strings, window, cx));
    let subscription = cx.subscribe_in(
        &view,
        window,
        |this, view, command: &SearchCommand, window, cx| match command {
            SearchCommand::Call(request) => this.send_history_search(request.clone(), cx),
            SearchCommand::Open(open) => {
                let sidebar = this.sidebar().clone();
                let shown = sidebar.update(cx, |sidebar, cx| match open {
                    Open::Session { id, project } => {
                        sidebar.pick_id(id.as_str(), window, cx)
                            || sidebar.pick_latest_in_folder(project, window, cx)
                    }
                    Open::Project(project) => sidebar.pick_latest_in_folder(project, window, cx),
                });
                if !shown {
                    view.update(cx, |view, cx| view.not_in_list(cx));
                }
            }
            SearchCommand::NeedFolders => {
                let folders = this
                    .sidebar()
                    .read(cx)
                    .project_folders()
                    .into_iter()
                    .map(|(path, _)| path)
                    .collect();
                view.update(cx, |view, cx| view.set_folders(folders, cx));
            }
        },
    );
    (view, subscription)
}

impl crate::window::MainWindow {
    /// Passes a call of the history search to the bridge; one that cannot go
    /// is answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_history_search(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let search = self.history_search.clone();
            cx.defer(move |cx| {
                search.update(cx, |search, cx| {
                    search.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }
}

// --- Drawing ----------------------------------------------------------------------

/// Width of the panel's card in a wide window and in a narrow one.
const PANEL_PX: (u16, u16) = (440, 360);
/// Below this window width the card takes its narrow width.
const NARROW_WINDOW_PX: f32 = 1280.;
/// Height of a hit: two lines and their padding.
const HIT_PX: u16 = 54;

/// The whole panel; an empty element while it is closed.
pub fn render(
    this: &mut HistorySearchView,
    window: &mut Window,
    cx: &mut Context<HistorySearchView>,
) -> AnyElement {
    if !this.model.is_open() {
        return div().id("history-search-panel").into_any_element();
    }
    let t = *cx.tokens();
    let strings = this.strings;
    let s = &strings.history_search;
    let focused = this.focus_handle.contains_focused(window, cx);
    let width = if f32::from(window.viewport_size().width) >= NARROW_WINDOW_PX {
        PANEL_PX.0
    } else {
        PANEL_PX.1
    };
    let close = cx.entity();
    let header = frame::header(
        &t,
        IconName::Search,
        s.title,
        "Ctrl+Shift+F",
        "history-search-close",
        move |window, cx| close.update(cx, |this, cx| this.hide(window, cx)),
    );
    let field = v_flex()
        .flex_none()
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(4))
        .gap(px_rems(8))
        .child(
            crate::ui::field(&t)
                .child(crate::ui::icon(IconName::Search, 14, t.text.tertiary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&this.input).appearance(false).small()),
                )
                // The mark keeps its place whether shown or not, so the
                // list below never moves while a query runs.
                .child(
                    div()
                        .id("history-search-busy")
                        .flex_none()
                        .min_w(px_rems(40))
                        .text_right()
                        .text_role(t.font.caption)
                        .text_color(t.text.tertiary)
                        .child(if this.model.busy() { s.working } else { "" }),
                ),
        )
        .child(filters_row(this, &t, cx));
    let mut notes = v_flex().flex_none().gap(px_rems(6)).pt(px_rems(8));
    if this.model.confirming_rebuild() {
        notes = notes.child(rebuild_question(this, &t, cx));
    }
    if let Some(status) = this.model.status()
        && let Some(line) = words::index_text(s, status, this.model.building())
    {
        notes = notes.child(frame::notice_row(
            &t,
            "history-search-index",
            frame::Tone::Note,
            line,
        ));
    }
    if let Some(notice) = this.model.notice() {
        notes = notes.child(frame::notice_row(
            &t,
            "history-search-notice",
            frame::Tone::Note,
            words::notice_text(s, notice),
        ));
    }
    let middle = match this.model.shown() {
        Shown::Unsupported => frame::middle(&t, IconName::CircleAlert, s.unsupported, ""),
        Shown::Off => div()
            .pt(px_rems(8))
            .child(frame::notice_row(
                &t,
                "history-search-off",
                frame::Tone::Attention,
                s.off,
            ))
            .into_any_element(),
        Shown::Hint => frame::middle(&t, IconName::Search, s.hint, s.syntax),
        Shown::Searching => frame::middle(&t, IconName::LoaderCircle, s.searching, ""),
        Shown::Failed(error) => div()
            .pt(px_rems(8))
            .child(frame::notice_row(
                &t,
                "history-search-failed",
                frame::Tone::Failure,
                words::failed_text(strings, error),
            ))
            .into_any_element(),
        Shown::Empty => frame::middle(
            &t,
            IconName::Search,
            if this.model.filters().is_default() {
                s.empty
            } else {
                s.empty_filtered
            },
            s.syntax,
        ),
        Shown::Hits => v_flex()
            .flex_1()
            .min_h_0()
            .child(frame::caption_row(
                &t,
                words::counted(s, this.model.hits().len(), this.model.total()),
            ))
            .child(list(this, &t, cx))
            .into_any_element(),
    };
    let keyed = div()
        .id("history-search-main")
        .key_context(PANEL_CONTEXT)
        .track_focus(&this.focus_handle);
    let keyed = this
        .panel_actions(keyed, cx)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(field)
        .child(notes)
        .child(v_flex().flex_1().min_h_0().child(middle))
        .child(frame::key_bar(
            &t,
            s.keys,
            &["Alt+A", "Alt+P", "Alt+T", "Alt+D"],
        ));
    let (outer, card) = frame::frame(&t, "history-search-panel", s.title, width, focused, true);
    outer
        .child(card.child(header).child(keyed))
        .into_any_element()
}

fn filters_row(
    this: &HistorySearchView,
    t: &NavakTokens,
    cx: &mut Context<HistorySearchView>,
) -> impl IntoElement {
    let s = &this.strings.history_search;
    let values = words::filter_values(s, this.model.filters());
    let names = [s.f_agent, s.f_project, s.f_tool, s.f_period];
    let keys = ["Alt+A", "Alt+P", "Alt+T", "Alt+D"];
    let filters = this.model.filters();
    let mut row = h_flex().gap(px_rems(6)).flex_wrap().items_center();
    for (at, value) in values.iter().enumerate() {
        let pick = cx.entity();
        let set = match at {
            0 => filters.agent.is_some(),
            1 => filters.project.is_some(),
            2 => filters.tool.is_some(),
            _ => filters.period != super::Period::All,
        };
        row = row.child(
            frame::chip(t, ("history-search-filter", at), String::new(), set)
                .child(
                    div()
                        .text_color(if set {
                            t.text.secondary
                        } else {
                            t.text.tertiary
                        })
                        .child(names[at]),
                )
                .child(
                    div()
                        .max_w(px_rems(140))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(value.clone()),
                )
                .child(crate::ui::key(t, frame::key_caption(keys[at])))
                .on_click(move |_, _, cx| pick.update(cx, |this, cx| this.filter(at, cx))),
        );
    }
    if !filters.is_default() {
        let clear = cx.entity();
        row = row.child(
            crate::ui::icon_button(t, IconName::Close, false)
                .id("history-search-filters-clear")
                .size(px_rems(26))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    clear.update(cx, |this, cx| {
                        let ask =
                            this.model
                                .set_filters(Filters::default(), now_ms(), &this.tz.clone());
                        this.scrolled(ask, cx);
                    });
                }),
        );
    }
    row
}

fn rebuild_question(
    this: &HistorySearchView,
    t: &NavakTokens,
    cx: &mut Context<HistorySearchView>,
) -> impl IntoElement {
    let s = &this.strings.history_search;
    let (yes, no) = (cx.entity(), cx.entity());
    v_flex()
        .gap(px_rems(8))
        .child(frame::notice_row(
            t,
            "history-search-rebuild",
            frame::Tone::Attention,
            s.rebuild_ask,
        ))
        .child(
            h_flex()
                .px(px_rems(frame::PAD_PX))
                .gap(px_rems(8))
                .child(frame::key_button(
                    t,
                    "history-search-rebuild-yes",
                    ActionKind::Primary,
                    s.rebuild_yes,
                    Some("Enter"),
                    true,
                    move |_, cx| yes.update(cx, |this, cx| this.open_or_confirm(cx)),
                ))
                .child(frame::key_button(
                    t,
                    "history-search-rebuild-no",
                    ActionKind::Quiet,
                    s.rebuild_no,
                    Some("Esc"),
                    true,
                    move |window, cx| no.update(cx, |this, cx| this.close_or_cancel(window, cx)),
                )),
        )
}

/// The matched words: the main text colour, heavier and on a faint amber
/// tint, so they stand out from the quieter excerpt without colour alone.
fn marks(t: &NavakTokens, marks: &[Range<usize>]) -> Vec<(Range<usize>, HighlightStyle)> {
    let tint = t.attention.text.alpha(if t.is_dark() { 0.2 } else { 0.16 });
    marks
        .iter()
        .map(|range| {
            (
                range.clone(),
                HighlightStyle {
                    color: Some(t.text.primary),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    background_color: Some(tint),
                    ..HighlightStyle::default()
                },
            )
        })
        .collect()
}

fn list(
    this: &HistorySearchView,
    t: &NavakTokens,
    cx: &mut Context<HistorySearchView>,
) -> impl IntoElement {
    let view = cx.entity();
    let tokens = *t;
    let count = this.model.hits().len();
    let now = now_ms();
    div()
        .id("history-search-list")
        .aria_label(this.strings.history_search.list_label)
        .flex_1()
        .min_h_0()
        .child(
            uniform_list(
                "history-search-rows",
                count,
                move |range: Range<usize>, _, cx| {
                    let end = range.end;
                    let more = view.clone();
                    cx.defer(move |cx| more.update(cx, |this, cx| this.drawn_to(end, cx)));
                    let this = view.read(cx);
                    let s = &this.strings.history_search;
                    let cursor = this.model.cursor();
                    range
                        .filter_map(|at| this.model.hits().get(at).map(|hit| (at, hit)))
                        .map(|(at, hit)| {
                            let pick = view.clone();
                            let excerpt = highlight::excerpt(&hit.excerpt, &hit.highlights);
                            let styled = StyledText::new(excerpt.text.clone())
                                .with_highlights(marks(&tokens, &excerpt.marks));
                            let project = words::folder_name(&hit.project);
                            div().h(px_rems(HIT_PX)).pb(px_rems(2)).child(
                                frame::row_frame(&tokens, ("history-search-row", at), at == cursor)
                                    .h_full()
                                    .items_start()
                                    .pt(px_rems(8))
                                    .child(
                                        div().pt(px_rems(2)).child(crate::ui::project_mark(
                                            &tokens, &project, false,
                                        )),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .w_full()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_role(tokens.font.body)
                                                    .text_color(tokens.text.secondary)
                                                    .child(styled),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_role(tokens.font.caption)
                                                    .text_color(tokens.text.tertiary)
                                                    .tabular_figures()
                                                    .child(words::hit_meta(s, hit, now, &this.tz)),
                                            ),
                                    )
                                    .on_click(move |event, _, cx| {
                                        pick.update(cx, |this, cx| {
                                            this.model.select(at);
                                            if event.click_count() > 1 {
                                                this.open_or_confirm(cx);
                                            }
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                        .collect()
                },
            )
            .track_scroll(&this.list_scroll)
            .size_full(),
        )
}
