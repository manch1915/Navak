//! Search in the session panel: the field on top, the background search and
//! the keys of the field.
//!
//! Typing parses the query on the window's thread (microseconds) and starts
//! a search on a background thread ([`sessions::search::run`]); a newer
//! keystroke takes a new [`Ticket`], which stops the older search at its
//! next check and keeps its result from ever being shown. The result
//! replaces the rows through [`SessionList::set_filter`](crate::sessions::SessionList::set_filter),
//! so the virtual list moves by splices as for any other change. Matched
//! characters are found only for the rows being drawn
//! ([`sessions::search::highlights`]).
//!
//! In the field, `Up` and `Down` move a cursor over the results and `Enter`
//! selects the session under it; focus stays in the field. `Esc` clears the
//! query and brings back the groups with the old selection and scroll
//! position; a second `Esc` moves focus to the list.

use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, KeyBinding, ListOffset, ParentElement as _, Styled as _, Subscription, Task,
    Window, div, px,
};
use navak_core::model::SessionId;

use super::row::key_cap;
use super::tone::{Tone, lp};
use super::{Sidebar, WINDOW_CONTEXT};
use crate::sessions::search::{self, Corpus, Input as SearchInput, Query, Searches, Source};
use crate::sessions::search::{SourceEntry, Ticket, step_cursor};
use crate::sessions::{Row, RowId, SessionKey};
use crate::theme::{ActiveTokens as _, TextRoleStyle as _};

gpui_kit::actions!(
    sidebar,
    [
        /// Moves focus to the session search field.
        FocusSearch,
        /// Moves the search cursor to the next result.
        SearchNext,
        /// Moves the search cursor to the previous result.
        SearchPrevious,
        /// Selects the session under the search cursor.
        SearchConfirm,
        /// Clears the query; with an empty query, returns focus to the list.
        SearchEscape,
    ]
);

/// Key context of the search field's wrapper.
pub const SEARCH_CONTEXT: &str = "SidebarSearch";
/// The field's own keys win over the text input's (which swallows `Up` and
/// `Down` in a one-line field): same depth, registered later.
const FIELD: &str = "SidebarSearch > Input";

/// Registers the search keys. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut gpui_kit::App) {
    cx.bind_keys(bindings());
}

/// The shortcuts [`bind_keys`] registers.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        // Zed's and Linear's key for "search this list"; `Ctrl+K` is kept
        // for the command palette (research of 02.12.2026, keys table).
        KeyBinding::new("ctrl-f", FocusSearch, Some(WINDOW_CONTEXT)),
        KeyBinding::new("down", SearchNext, Some(FIELD)),
        KeyBinding::new("up", SearchPrevious, Some(FIELD)),
        KeyBinding::new("enter", SearchConfirm, Some(FIELD)),
        KeyBinding::new("escape", SearchEscape, Some(FIELD)),
    ]
}

/// Where the list stood when a search began.
struct Saved {
    top: ListOffset,
    top_row: Option<RowId>,
    selected: Option<SessionId>,
}

/// One finished background search, for the `--search` check.
#[derive(Clone, Copy, Debug)]
pub struct SearchRun {
    /// Scoring (and folding, when the list had changed) on its thread.
    pub took: Duration,
    /// Whether it ran on another thread than the window's.
    pub off_thread: bool,
    /// Whether its result was shown (only the newest one is).
    pub applied: bool,
}

/// The panel's search state.
pub(super) struct SearchState {
    pub(super) input: Entity<InputState>,
    searches: Searches,
    task: Option<Task<()>>,
    /// The parsed query; `None` while not searching.
    pub(super) query: Option<Query>,
    /// The newest search has not answered yet.
    pending: bool,
    /// Results of the newest answered search; `None` before the first.
    found: Option<usize>,
    /// The result under the cursor.
    cursor: Option<SessionKey>,
    /// The folded list, until the list changes.
    corpus: Option<std::sync::Arc<Corpus>>,
    /// The next result is for a new query: show it from the top.
    from_top: bool,
    saved: Option<Saved>,
    runs: Vec<SearchRun>,
    _subscription: Subscription,
}

impl SearchState {
    pub(super) fn new(
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Sidebar>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this: &mut Sidebar, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value();
                    this.set_query_text(&text, cx);
                }
                // The field's border follows its focus.
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                InputEvent::PressEnter { .. } => {}
            },
        );
        Self {
            input,
            searches: Searches::default(),
            task: None,
            query: None,
            pending: false,
            found: None,
            cursor: None,
            corpus: None,
            from_top: false,
            saved: None,
            runs: Vec::new(),
            _subscription: subscription,
        }
    }
}

impl Sidebar {
    /// Whether search results are shown (or are being found).
    pub fn is_searching(&self) -> bool {
        self.search.query.is_some()
    }

    /// Whether the newest search has answered.
    pub fn search_settled(&self) -> bool {
        !self.search.pending
    }

    /// How many sessions the newest answered search found.
    pub fn search_found(&self) -> Option<usize> {
        self.search.found
    }

    /// Every background search so far, oldest first.
    pub fn search_runs(&self) -> &[SearchRun] {
        &self.search.runs
    }

    /// Titles of the first `count` results.
    pub fn search_titles(&self, count: usize) -> Vec<String> {
        self.list
            .rows()
            .iter()
            .take(count)
            .filter_map(|row| self.list.summary(row.session()?).map(|s| s.title.clone()))
            .collect()
    }

    /// The row under the search cursor.
    pub fn search_cursor_row(&self) -> Option<usize> {
        let key = self.search.cursor?;
        self.list
            .rows()
            .iter()
            .position(|row| *row == Row::Session(key))
    }

    /// Puts `text` into the field and searches for it, as typing would.
    pub fn set_query(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .input
            .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
        self.set_query_text(text, cx);
    }

    /// Whether the search field has focus.
    pub(super) fn search_focused(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        self.search.input.focus_handle(cx).is_focused(window)
    }

    fn set_query_text(&mut self, text: &str, cx: &mut Context<Self>) {
        match Query::parse(text) {
            None => self.end_search(cx),
            Some(query) => {
                if self.search.query.is_none() {
                    let top = self.list_state.logical_scroll_top();
                    self.search.saved = Some(Saved {
                        top,
                        top_row: self.list.rows().get(top.item_ix).map(Row::id),
                        selected: self.list.selected().cloned(),
                    });
                    self.heading_cursor = None;
                }
                self.search.query = Some(query);
                self.search.from_top = true;
                self.start_search(cx);
            }
        }
    }

    /// The list changed while searching: search again over the new data.
    pub(super) fn search_data_changed(&mut self, cx: &mut Context<Self>) {
        self.search.corpus = None;
        if self.is_searching() {
            self.start_search(cx);
        }
    }

    fn source(&self) -> Source {
        let mut projects = Vec::with_capacity(self.projects.len());
        let mut index_of = std::collections::HashMap::with_capacity(self.projects.len());
        for (id, name) in &self.projects {
            index_of.insert(*id, projects.len());
            projects.push(name.to_string());
        }
        Source {
            entries: self
                .list
                .summaries()
                .map(|(key, summary)| SourceEntry {
                    key,
                    title: summary.title.clone(),
                    project: index_of.get(&summary.project_id).copied(),
                    activity: summary.last_activity_at,
                })
                .collect(),
            projects,
        }
    }

    fn start_search(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.search.query.clone() else {
            return;
        };
        let ticket = self.search.searches.begin();
        let input = match &self.search.corpus {
            Some(corpus) => SearchInput::Folded(corpus.clone()),
            None => SearchInput::Source(self.source()),
        };
        let window_thread = std::thread::current().id();
        self.search.pending = true;
        // Replacing the task drops the older one: if its search has not
        // started yet it never will; if it runs, its ticket stops it.
        self.search.task = Some(cx.spawn(async move |this, cx| {
            let (ticket, outcome, took, thread) = cx
                .background_executor()
                .spawn(async move {
                    let start = Instant::now();
                    let outcome = search::run(input, &query, &ticket);
                    (
                        ticket,
                        outcome,
                        start.elapsed(),
                        std::thread::current().id(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_search(&ticket, outcome, took, thread != window_thread, cx);
            });
        }));
    }

    fn finish_search(
        &mut self,
        ticket: &Ticket,
        outcome: Option<search::Outcome>,
        took: Duration,
        off_thread: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self.search.searches.is_current(ticket);
        self.search.runs.push(SearchRun {
            took,
            off_thread,
            applied: current && outcome.is_some(),
        });
        let Some(outcome) = outcome.filter(|_| current) else {
            return;
        };
        self.search.pending = false;
        self.search.corpus = Some(outcome.corpus);
        let keys: Vec<SessionKey> = outcome.hits.iter().map(|hit| hit.key).collect();
        self.search.found = Some(keys.len());
        // The cursor stays on its session when a change of the list searched
        // again; a new query starts it at the best result.
        let keep = !self.search.from_top
            && self
                .search
                .cursor
                .is_some_and(|cursor| keys.contains(&cursor));
        if !keep {
            self.search.cursor = keys.first().copied();
        }
        self.list.set_filter(Some(keys));
        self.refresh_rows(cx);
        if std::mem::take(&mut self.search.from_top) {
            self.list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        }
        cx.notify();
    }

    /// Leaves search: the groups come back with the selection, and with the
    /// scroll position too unless the selection changed meanwhile, in which
    /// case the selected row is brought into view.
    fn end_search(&mut self, cx: &mut Context<Self>) {
        if !self.is_searching() {
            return;
        }
        self.search.searches.cancel();
        self.search.task = None;
        self.search.query = None;
        self.search.pending = false;
        self.search.found = None;
        self.search.cursor = None;
        self.list.set_filter(None);
        self.refresh_rows(cx);
        if let Some(saved) = self.search.saved.take() {
            if saved.selected.as_ref() == self.list.selected() {
                let item_ix = saved
                    .top_row
                    .and_then(|id| self.list.rows().iter().position(|row| row.id() == id))
                    .unwrap_or(saved.top.item_ix)
                    .min(self.list.rows().len().saturating_sub(1));
                self.list_state.scroll_to(ListOffset {
                    item_ix,
                    offset_in_item: saved.top.offset_in_item,
                });
            } else if let Some(index) = self.list.selected_index() {
                self.reveal(index);
            }
        }
        cx.notify();
    }

    // --- Keys -------------------------------------------------------------------

    /// Moves focus to the search field (`Ctrl+F`).
    pub fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn move_cursor(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_searching() {
            // An empty field hands the arrows to the list.
            if delta > 0 {
                self.select_next(&super::SelectNextSession, window, cx);
            } else {
                self.select_previous(&super::SelectPreviousSession, window, cx);
            }
            return;
        }
        let rows = self.list.rows();
        let at = self.search_cursor_row();
        let Some(index) = step_cursor(at, rows.len(), delta) else {
            return;
        };
        if let Some(Row::Session(key)) = rows.get(index) {
            self.search.cursor = Some(*key);
            self.reveal(index);
            cx.notify();
        }
    }

    /// `Down` in the field.
    pub fn search_next(&mut self, _: &SearchNext, window: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(1, window, cx);
    }

    /// `Up` in the field.
    pub fn search_previous(
        &mut self,
        _: &SearchPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_cursor(-1, window, cx);
    }

    /// `Enter` in the field: selects the session under the cursor.
    pub fn search_confirm(&mut self, _: &SearchConfirm, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.search.cursor else {
            return;
        };
        let id = self.list.summary(key).map(|summary| summary.id.clone());
        self.list.select(id);
        self.clicked_open(cx);
        cx.notify();
    }

    /// `Esc` in the field: clears the query, or with none returns focus to
    /// the list.
    pub fn search_escape(&mut self, _: &SearchEscape, window: &mut Window, cx: &mut Context<Self>) {
        let empty = self.search.input.read(cx).value().is_empty();
        if empty {
            self.focus_handle.focus(window, cx);
            cx.notify();
        } else {
            self.set_query("", window, cx);
        }
    }

    /// The session under the search cursor.
    pub(super) fn search_cursor_key(&self) -> Option<SessionKey> {
        self.search.cursor.filter(|_| self.is_searching())
    }

    /// A click on a result also moves the cursor there.
    pub(super) fn search_clicked(&mut self, key: SessionKey) {
        if self.is_searching() {
            self.search.cursor = Some(key);
        }
    }

    /// Whether `key` is under the search cursor.
    pub(super) fn is_search_cursor(&self, key: SessionKey) -> bool {
        self.is_searching() && self.search.cursor == Some(key)
    }

    // --- Drawing ------------------------------------------------------------

    /// The field: magnifier, text, and the key that reaches it.
    pub(super) fn search_field(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = *cx.tokens();
        let tone = Tone::of(cx);
        let focused = self.search_focused(window, cx);
        h_flex()
            .flex_shrink_0()
            .mx(lp(8.))
            .mt(lp(6.))
            .mb(lp(2.))
            .gap(lp(2.))
            .items_center()
            .child(
                h_flex()
                    .key_context(SEARCH_CONTEXT)
                    .on_action(cx.listener(Self::search_next))
                    .on_action(cx.listener(Self::search_previous))
                    .on_action(cx.listener(Self::search_confirm))
                    .on_action(cx.listener(Self::search_escape))
                    .flex_1()
                    .min_w_0()
                    .h(lp(32.))
                    .pl(lp(10.))
                    .pr(lp(4.))
                    .gap(lp(9.))
                    .items_center()
                    .rounded(lp(8.))
                    .border_1()
                    .border_color(if focused {
                        t.border.focus
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .when(focused, |field| field.bg(tone.selected()))
                    .text_size(lp(14.))
                    .text_color(tone.text)
                    .child(
                        Icon::new(IconName::Search)
                            .size(lp(15.))
                            .text_color(tone.muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search.input).appearance(false)),
                    )
                    .when(!focused, |field| {
                        field.child(key_cap(&tone, self.strings.sidebar.search_key))
                    }),
            )
            .child(self.filter_button(cx))
            .into_any_element()
    }

    /// The line under the field while searching: how many were found.
    pub(super) fn search_count(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Nothing found says so in the list itself.
        let found = self
            .search
            .found
            .filter(|&found| found > 0 && self.is_searching())?;
        let tone = Tone::of(cx);
        Some(
            div()
                .flex_shrink_0()
                .px(lp(18.))
                .pt(lp(6.))
                .pb(lp(4.))
                .text_size(lp(12.))
                .tabular_figures()
                .text_color(tone.muted)
                .child(format!("{}: {found}", self.strings.search_found))
                .into_any_element(),
        )
    }

    /// Whether the newest answered search found nothing.
    pub(super) fn search_found_nothing(&self) -> bool {
        self.is_searching() && self.search.found == Some(0)
    }
}
