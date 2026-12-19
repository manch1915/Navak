//! The agent's task list over the message field, the line that closes a
//! turn, and the next-step button under the answer.
//!
//! The data is the feed's: [`crate::feed::tasks::TaskList`] and
//! [`crate::feed::turn_summary`] read its items, and nothing here asks the
//! engine for anything. [`TasksPanel`] lives inside the feed view and holds
//! what the view needs between frames: the list as last built, whether it is
//! open, the keyboard cursor in it and the suggestions of sessions.
//!
//! - **Strip.** One line at the bottom of the feed: «3/7 · сейчас: …», shown
//!   while a task is unfinished. `Ctrl+T` (or a click) opens up to
//!   [`VISIBLE_ROWS`] rows, the rest scrolls; arrows move, `Enter` goes to
//!   the card of the call that last changed the task, `Esc` closes and puts
//!   focus back.
//! - **Turn line.** The row that ends a turn says how it ended, its time,
//!   calls, failures, files changed and tokens.
//! - **Next step.** Only when the CLI sent a suggestion for the latest
//!   turn of the shown session: a button under that line. The button, or
//!   `Tab`/`→` in an empty field, puts the text in the field; nothing is
//!   ever sent by itself.

pub mod probe;
pub mod strings;
mod turn_line;

pub use turn_line::{turn_line, turn_parts};

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{IndentInline, MoveRight};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window, div,
    uniform_list,
};
use navak_core::event::TurnSummary;
use navak_core::model::SessionId;

use crate::composer_view::ComposerView;
use crate::feed::tasks::{Task, TaskList, TaskState};
use crate::feed::turn_summary::{LatestTurn, Suggestions, TurnDigest, digest};
use crate::feed::{EntryId, Feed};
use crate::feed_view::FeedView;
use crate::i18n::Strings;
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};

use strings::TasksStrings;

gpui_kit::actions!(
    tasks,
    [
        /// Opens or closes the task list and moves focus into it.
        ToggleTasks,
        /// Moves the cursor of the task list up.
        TasksPrevious,
        /// Moves the cursor of the task list down.
        TasksNext,
        /// Goes to the card of the task under the cursor.
        TasksOpenRow,
        /// Closes the task list and puts focus back.
        TasksClose,
    ]
);

/// Key context of the open task list.
pub const CONTEXT: &str = "TaskList";
/// The key that opens and closes the list, as in Claude Code's terminal.
pub const TOGGLE_KEYS: &str = "ctrl-t";
/// Rows of the open list in view at once; the rest scrolls.
pub const VISIBLE_ROWS: usize = 5;

/// Registers the list's keys. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The list's shortcuts.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(
            TOGGLE_KEYS,
            ToggleTasks,
            Some(crate::sidebar::WINDOW_CONTEXT),
        ),
        KeyBinding::new("up", TasksPrevious, Some(CONTEXT)),
        KeyBinding::new("down", TasksNext, Some(CONTEXT)),
        KeyBinding::new("enter", TasksOpenRow, Some(CONTEXT)),
        KeyBinding::new("space", TasksOpenRow, Some(CONTEXT)),
        KeyBinding::new("escape", TasksClose, Some(CONTEXT)),
    ]
}

/// The feed asks the window to put the shown session's suggestion into the
/// message field (the next-step button was pressed).
#[derive(Clone, Copy, Debug)]
pub struct UseSuggestion;

impl EventEmitter<UseSuggestion> for FeedView {}

/// What identifies the items a list was built from: a different value
/// means build again.
type Fingerprint = (usize, Option<String>, Option<String>, bool);

/// State of the task strip and the suggestions, kept by the feed view.
pub struct TasksPanel {
    list: Arc<TaskList>,
    seen: Option<Fingerprint>,
    open: bool,
    cursor: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    opener: Option<FocusHandle>,
    suggestions: Suggestions,
    /// The row drawn with the next-step button last frame.
    button_row: Option<EntryId>,
    /// How long the last build of the list took, for the check.
    last_build: Duration,
    builds: u64,
    /// Armed only under `--tasks-act=…`.
    probe: Option<probe::TasksProbe>,
}

impl TasksPanel {
    /// An empty panel.
    pub fn new(focus: FocusHandle) -> Self {
        Self {
            list: Arc::default(),
            seen: None,
            open: false,
            cursor: 0,
            focus,
            scroll: UniformListScrollHandle::new(),
            opener: None,
            suggestions: Suggestions::default(),
            button_row: None,
            last_build: Duration::ZERO,
            builds: 0,
            probe: None,
        }
    }

    /// Another session is shown: the list starts over, closed.
    pub fn reset(&mut self) {
        self.list = Arc::default();
        self.seen = None;
        self.open = false;
        self.cursor = 0;
        self.button_row = None;
    }

    /// Builds the list again when the feed's items changed.
    pub fn refresh(&mut self, feed: &Feed) {
        let items = feed.items();
        let key = |index: Option<usize>| {
            index
                .and_then(|index| items.get(index))
                .and_then(|item| item.event.item_key())
        };
        let print: Fingerprint = (
            items.len(),
            key(Some(0)),
            key(items.len().checked_sub(1)),
            feed.older_cursor().is_some(),
        );
        if self.seen.as_ref() == Some(&print) {
            return;
        }
        let started = Instant::now();
        self.list = Arc::new(TaskList::build(items, print.3));
        self.last_build = started.elapsed();
        self.builds += 1;
        self.seen = Some(print);
        self.cursor = self.cursor.min(self.list.len().saturating_sub(1));
        if self.list.is_empty() {
            self.open = false;
        }
    }

    /// The list as last built.
    pub fn list(&self) -> &TaskList {
        &self.list
    }

    /// Whether the list is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The keyboard cursor in the open list.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Whether the strip shows: a task is unfinished, or the list is open.
    pub fn shows(&self) -> bool {
        !self.list.is_empty() && (self.open || !self.list.all_done())
    }

    /// How long the last build took and how many builds there were.
    pub fn build_stats(&self) -> (Duration, u64) {
        (self.last_build, self.builds)
    }

    /// Whether focus is in the open list.
    pub fn has_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Whether the next-step button was drawn last frame.
    pub fn button_shown(&self) -> bool {
        self.button_row.is_some()
    }

    /// Arms the check (`--tasks-act=…`); it starts once the feed shows rows.
    pub fn arm(&mut self, probe: Option<probe::TasksProbe>) {
        self.probe = probe;
    }

    /// The suggestions kept.
    pub fn suggestions(&self) -> &Suggestions {
        &self.suggestions
    }
}

/// The strip's line: «3/7 · сейчас: …».
pub fn strip_text(s: &TasksStrings, list: &TaskList) -> String {
    format!("{}/{} · {}", list.done(), list.len(), doing_text(s, list))
}

/// The mark of a task's state, told apart by shape, not colour alone.
pub fn glyph(state: &TaskState) -> &'static str {
    match state {
        TaskState::Completed => "\u{2713}",
        TaskState::InProgress => "\u{25b6}",
        TaskState::Pending => "\u{25cb}",
        TaskState::Other(_) => "\u{00b7}",
    }
}

/// The latest turn of the feed shown.
fn latest(feed: &Feed) -> LatestTurn<'_> {
    LatestTurn::of(feed.items())
}

// --- From the window ---------------------------------------------------------------

/// A `session.prompt_suggestion` came for `session`.
pub fn offer(
    view: &mut FeedView,
    session: &SessionId,
    text: &str,
    turn_id: Option<&str>,
    cx: &mut Context<FeedView>,
) {
    let shown = view.model().session() == Some(session);
    let latest = shown.then(|| latest(view.model().feed()));
    // `latest` borrows the view; the suggestions are its own field.
    let latest = latest.map(|turn| (turn.id.map(str::to_owned), turn.closed));
    let latest = latest.as_ref().map(|(id, closed)| LatestTurn {
        id: id.as_deref(),
        closed: *closed,
    });
    let kept = view
        .tasks_mut()
        .suggestions
        .offer(session, text, turn_id, latest);
    tracing::debug!(kept, shown, "prompt suggestion");
    if shown {
        cx.notify();
    }
}

/// The suggestion the feed offers now, if any.
pub fn current_suggestion(view: &FeedView) -> Option<Arc<str>> {
    let session = view.model().session()?;
    view.tasks()
        .suggestions
        .current(session, latest(view.model().feed()))
        .cloned()
}

/// Takes the shown session's current suggestion: it is offered no more.
pub fn take_suggestion(view: &mut FeedView, cx: &mut Context<FeedView>) -> Option<Arc<str>> {
    let session = view.model().session()?.clone();
    let (id, closed) = {
        let turn = latest(view.model().feed());
        (turn.id.map(str::to_owned), turn.closed)
    };
    let taken = view.tasks_mut().suggestions.take(
        &session,
        LatestTurn {
            id: id.as_deref(),
            closed,
        },
    );
    if taken.is_some() {
        cx.notify();
    }
    taken
}

/// Puts the shown session's suggestion into the message field, when the
/// field belongs to the same session. With `empty_only` the field must be
/// empty (the keys); the button adds to what is there. Never sends.
/// Returns whether the suggestion went into the field.
pub fn accept(
    feed: &Entity<FeedView>,
    composer: &Entity<ComposerView>,
    empty_only: bool,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let same = composer.read(cx).session().is_some()
        && composer.read(cx).session() == feed.read(cx).model().session();
    if !same || current_suggestion(feed.read(cx)).is_none() {
        return false;
    }
    if empty_only {
        let composer = composer.read(cx);
        if composer.popup().menu().is_some() || !composer.input().read(cx).value().is_empty() {
            return false;
        }
    }
    let Some(text) = feed.update(cx, take_suggestion) else {
        return false;
    };
    composer.update(cx, |composer, cx| {
        composer.put_back(&text, &[], window, cx);
        composer.take_focus(window, cx);
    });
    true
}

/// The window's keys of the list and the suggestion, on `element`, the
/// window's root: `Ctrl+T` from anywhere, and `Tab`/`→` in an empty
/// message field take the suggestion before the field's own meaning of
/// those keys (indent, caret right).
pub fn window_keys(feed: &Entity<FeedView>, composer: &Entity<ComposerView>, element: Div) -> Div {
    let toggle = feed.clone();
    let tab = (feed.clone(), composer.clone());
    let right = (feed.clone(), composer.clone());
    element
        .on_action(move |_: &ToggleTasks, window: &mut Window, cx: &mut App| {
            toggle.update(cx, |view, cx| toggle_list(view, window, cx));
        })
        .capture_action(move |_: &IndentInline, window: &mut Window, cx: &mut App| {
            if key_accepts(&tab.0, &tab.1, window, cx) {
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &MoveRight, window: &mut Window, cx: &mut App| {
            if key_accepts(&right.0, &right.1, window, cx) {
                cx.stop_propagation();
            }
        })
}

fn key_accepts(
    feed: &Entity<FeedView>,
    composer: &Entity<ComposerView>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    composer.read(cx).has_focus(window, cx) && accept(feed, composer, true, window, cx)
}

// --- The list ------------------------------------------------------------------------

/// The toggle key as Windows writes it («Ctrl+T»), from [`TOGGLE_KEYS`],
/// so the hint and the binding cannot differ.
pub fn toggle_hint() -> String {
    gpui_kit::Keystroke::parse(TOGGLE_KEYS)
        .map(|keys| gpui_kit::component::kbd::Kbd::format(&keys))
        .unwrap_or_default()
}

/// `Ctrl+T`: opens the list with focus in it, or closes it and puts focus
/// back.
pub fn toggle_list(view: &mut FeedView, window: &mut Window, cx: &mut Context<FeedView>) {
    if view.tasks().open {
        close(view, window, cx);
        return;
    }
    let panel = view.tasks_mut();
    if panel.list.is_empty() {
        return;
    }
    panel.open = true;
    panel.opener = window.focused(cx);
    panel.cursor = panel
        .list
        .tasks()
        .iter()
        .position(|task| task.state == TaskState::InProgress)
        .unwrap_or(0);
    panel
        .scroll
        .scroll_to_item(panel.cursor, ScrollStrategy::Center);
    let focus = panel.focus.clone();
    window.focus(&focus, cx);
    cx.notify();
}

fn close(view: &mut FeedView, window: &mut Window, cx: &mut Context<FeedView>) {
    let panel = view.tasks_mut();
    panel.open = false;
    let back = panel.opener.take();
    let had_focus = panel.focus.is_focused(window);
    if had_focus {
        match back {
            Some(handle) => window.focus(&handle, cx),
            None => view.take_focus(window, cx),
        }
    }
    cx.notify();
}

/// Moves the list's cursor by `step` rows.
pub fn step(view: &mut FeedView, step: isize, cx: &mut Context<FeedView>) {
    let panel = view.tasks_mut();
    let last = panel.list.len().saturating_sub(1);
    panel.cursor = panel.cursor.saturating_add_signed(step).min(last);
    panel
        .scroll
        .scroll_to_item(panel.cursor, ScrollStrategy::Top);
    cx.notify();
}

/// Goes to the card of the call that last changed task `index`: the feed's
/// cursor on it, focus in the feed. Returns the feed row.
pub fn open_row(
    view: &mut FeedView,
    index: usize,
    window: &mut Window,
    cx: &mut Context<FeedView>,
) -> Option<usize> {
    let call = view.tasks().list.tasks().get(index)?.tool_use_id.clone();
    let row = view.model().feed().row_of_call(&call)?;
    let panel = view.tasks_mut();
    panel.open = false;
    panel.opener = None;
    view.put_cursor(row, cx);
    view.take_focus(window, cx);
    Some(row)
}

/// Once a frame, after the feed took its changes: the list follows the
/// items, and the row whose height the next-step button changes is
/// measured again.
pub fn frame(view: &mut FeedView) {
    let (feed, panel) = view.feed_and_tasks();
    panel.refresh(feed);
    let want = button_row(view);
    let had = view.tasks().button_row;
    if want != had {
        let feed = view.model().feed();
        let rows: Vec<usize> = [want, had]
            .into_iter()
            .flatten()
            .filter_map(|id| feed.index_of(id))
            .collect();
        for row in rows {
            view.list_state().remeasure_items(row..row + 1);
        }
        view.tasks_mut().button_row = want;
    }
}

/// The row that carries the next-step button: the last row, when it ends
/// the latest turn and a suggestion is offered for that turn.
fn button_row(view: &FeedView) -> Option<EntryId> {
    current_suggestion(view)?;
    let feed = view.model().feed();
    let row = feed.len().checked_sub(1)?;
    let item = feed.turn_end_item(row)?;
    (item + 1 == feed.items().len())
        .then(|| feed.id_at(row))
        .flatten()
}

// --- Drawing ---------------------------------------------------------------------------

/// What the row that ends a turn shows: the turn line and, under the
/// latest turn, the next-step button.
pub fn turn_end(
    view: &FeedView,
    strings: &'static Strings,
    index: usize,
    summary: &TurnSummary,
    t: &NavakTokens,
    cx: &mut Context<FeedView>,
) -> Div {
    let feed = view.model().feed();
    let d = feed
        .turn_end_item(index)
        .and_then(|item| digest(feed.items(), item, feed.older_cursor().is_some()))
        .unwrap_or_else(|| TurnDigest {
            completed: matches!(summary.outcome, navak_core::event::TurnOutcome::Completed),
            duration_ms: summary.duration_ms,
            tokens: summary
                .usage
                .map(|usage| usage.context_tokens().saturating_add(usage.output_tokens)),
            ..TurnDigest::default()
        });
    let focused = feed.id_at(index).is_some_and(|id| view.row_has_cursor(id));
    let caption = turn_line::render(&strings.feed, &strings.tasks, summary, &d, t, focused);
    let suggestion = (feed.id_at(index).is_some() && feed.id_at(index) == button_row(view))
        .then(|| current_suggestion(view))
        .flatten();
    let Some(text) = suggestion else {
        return v_flex().child(caption);
    };
    let entity = cx.entity();
    v_flex()
        .gap(t.space.xs)
        .pb(t.space.sm)
        .child(caption)
        .child(
            h_flex().child(
                Button::new("next-step")
                    .outline()
                    .small()
                    .icon(IconName::ChevronRight)
                    .label(SharedString::from(one_line(&text)))
                    .tooltip(strings.tasks.suggestion_hint)
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |_, cx| cx.emit(UseSuggestion));
                    }),
            ),
        )
}

/// A suggestion on one line of a button, at most 120 characters. The CLI
/// wrote it: controls and direction marks show as written out.
fn one_line(text: &str) -> String {
    let words: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = crate::requests::display::visible(&words, crate::requests::display::Lines::Escape);
    if line.chars().count() > 120 {
        let mut cut: String = line.chars().take(119).collect();
        cut.push('…');
        cut
    } else {
        line
    }
}

/// The strip at the bottom of the feed, or nothing when no task is
/// unfinished: a card as wide as the message field, with the count, a bar
/// of the share done and the task under way; open, the list under it.
pub fn strip(
    view: &FeedView,
    strings: &'static Strings,
    t: &NavakTokens,
    window: &Window,
    cx: &mut Context<FeedView>,
) -> Option<AnyElement> {
    let panel = view.tasks();
    if let Some(probe) = &panel.probe {
        probe.start(cx.entity(), window);
    }
    if !panel.shows() {
        return None;
    }
    let s = &strings.tasks;
    let list = panel.list.clone();
    let focused = panel.focus.is_focused(window);
    let explained = s.incomplete_explained;
    let share = if list.is_empty() {
        0.
    } else {
        list.done() as f32 / list.len() as f32
    };
    let head = h_flex()
        .id("tasks-strip")
        .w_full()
        .min_w_0()
        .gap(px_rems(10))
        .px(px_rems(12))
        .h(px_rems(STRIP_ROW_PX))
        .items_center()
        .cursor_pointer()
        .rounded(px_rems(STRIP_RADIUS_PX))
        .hover(|style| style.bg(t.surface.hover))
        .on_click(cx.listener(|view, _, window, cx| toggle_list(view, window, cx)))
        .child(crate::ui::icon(
            if panel.open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            14,
            t.text.faint,
        ))
        .child(
            div()
                .flex_shrink_0()
                .text_role(t.font.caption)
                .font_weight(crate::theme::fonts::EMPHASIS)
                .tabular_figures()
                .text_color(t.text.primary)
                .child(format!("{}/{}", list.done(), list.len())),
        )
        .child(
            div()
                .flex_shrink_0()
                .w(px_rems(48))
                .child(crate::ui::progress(t, share, 4, t.text.primary.alpha(0.7))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(crate::ui::half_px(13.))
                .text_color(t.text.secondary)
                .child(doing_text(s, &list)),
        )
        .when(list.is_incomplete(), |row| {
            row.child(
                div()
                    .id("tasks-incomplete")
                    .flex_shrink_0()
                    .text_role(t.font.caption)
                    .text_color(t.text.tertiary)
                    .child(s.incomplete)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(explained).build(window, cx)
                    }),
            )
        })
        .child(crate::ui::key(
            t,
            crate::panel_frame::key_caption(&toggle_hint()),
        ));
    let rows = panel.open.then(|| {
        let count = list.len();
        let row_h = px_rems(TASK_ROW_PX);
        let cursor = panel.cursor;
        let tokens = *t;
        let entity = cx.entity();
        let rows = uniform_list("tasks-rows", count, move |range: Range<usize>, _, _| {
            range
                .filter_map(|index| Some((index, list.tasks().get(index)?.clone())))
                .map(|(index, task)| {
                    let entity = entity.clone();
                    task_row(&tokens, &task, index == cursor && focused, row_h)
                        .id(("task", index))
                        .on_click(move |_, window, cx| {
                            entity.update(cx, |view, cx| {
                                open_row(view, index, window, cx);
                            });
                        })
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&panel.scroll)
        .w_full()
        .h(row_h * count.clamp(1, VISIBLE_ROWS) as f32);
        div()
            .key_context(CONTEXT)
            .track_focus(&panel.focus)
            .on_action(cx.listener(|view, _: &TasksPrevious, _, cx| step(view, -1, cx)))
            .on_action(cx.listener(|view, _: &TasksNext, _, cx| step(view, 1, cx)))
            .on_action(cx.listener(|view, _: &TasksOpenRow, window, cx| {
                let at = view.tasks().cursor;
                open_row(view, at, window, cx);
            }))
            .on_action(cx.listener(|view, _: &TasksClose, window, cx| close(view, window, cx)))
            .border_t_1()
            .border_color(t.border.hairline)
            .px(px_rems(6))
            .py(px_rems(4))
            .child(rows)
    });
    Some(
        h_flex()
            .id("tasks")
            .w_full()
            .flex_shrink_0()
            .justify_center()
            .px(px_rems(STRIP_SIDE_PX))
            .pb(px_rems(8))
            .bg(t.surface.canvas)
            .child(
                v_flex()
                    .w_full()
                    .max_w(px_rems(STRIP_MAX_PX))
                    .bg(t.card.background)
                    .border_1()
                    .border_color(if focused {
                        t.border.focus.alpha(0.6)
                    } else {
                        t.card.border
                    })
                    .rounded(px_rems(STRIP_RADIUS_PX))
                    .overflow_hidden()
                    .child(head)
                    .children(rows),
            )
            .into_any_element(),
    )
}

/// Height of the strip's line.
const STRIP_ROW_PX: u16 = 34;
/// Height of a task in the open list.
const TASK_ROW_PX: u16 = 28;
/// Corner of the strip's card.
const STRIP_RADIUS_PX: u16 = 12;
/// The widest the strip grows: the feed's column.
const STRIP_MAX_PX: u16 = 760;
/// Room on each side of the strip, as around the feed's column.
const STRIP_SIDE_PX: u16 = 36;

/// The strip's words after the count: the task under way, or that none is.
pub fn doing_text(s: &TasksStrings, list: &TaskList) -> String {
    list.current().map_or_else(
        || s.idle.to_owned(),
        |task| format!("{} {}", s.now, task.doing()),
    )
}

/// The icon and colour of a task's state, told apart by shape, not colour
/// alone.
fn state_mark(t: &NavakTokens, state: &TaskState) -> gpui_kit::component::Icon {
    let (name, color): (gpui_kit::component::Icon, gpui_kit::Hsla) = match state {
        TaskState::Completed => (IconName::CircleCheck.into(), t.text.tertiary),
        TaskState::InProgress => (IconName::LoaderCircle.into(), t.text.accent),
        TaskState::Pending => (
            gpui_kit::assets::IconName::CircleDashed.into(),
            t.text.tertiary,
        ),
        TaskState::Other(_) => (IconName::Dash.into(), t.text.faint),
    };
    name.size(px_rems(14)).text_color(color)
}

/// One row of the open list: the state's mark, then the subject.
fn task_row(
    t: &NavakTokens,
    task: &Task,
    at_cursor: bool,
    row_h: gpui_kit::Rems,
) -> gpui_kit::Stateful<Div> {
    let color = match task.state {
        TaskState::Completed => t.text.tertiary,
        TaskState::InProgress => t.text.primary,
        _ => t.text.secondary,
    };
    h_flex()
        .id("task-row")
        .w_full()
        .h(row_h)
        .gap(px_rems(10))
        .px(px_rems(8))
        .items_center()
        .rounded(px_rems(8))
        .when(at_cursor, |row| row.bg(t.surface.fill))
        .when(!at_cursor, |row| {
            row.hover(|style| style.bg(t.surface.hover))
        })
        .cursor_pointer()
        .child(state_mark(t, &task.state))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(crate::ui::half_px(13.))
                .text_color(color)
                .when(task.state == TaskState::Completed, |text| {
                    text.line_through()
                })
                .when(task.state == TaskState::InProgress, |text| {
                    text.font_weight(t.font.strong.weight)
                })
                .child(if task.state == TaskState::InProgress {
                    task.doing().to_owned()
                } else {
                    task.subject.clone()
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;
    use navak_core::event::{TokenUsage, TurnOutcome};

    #[test]
    fn a_suggestion_reaches_its_button_inert_and_bounded() {
        let text = format!("Run\u{202E} tests\u{0}\u{2066} now {}", "w ".repeat(500));
        let line = one_line(&text);
        assert!(
            !line.contains('\u{202E}') && !line.contains('\u{0}') && !line.contains('\u{2066}'),
            "{line:?}"
        );
        assert!(line.chars().count() <= 120, "{}", line.chars().count());
        assert_eq!(one_line("Запусти  тесты\nсейчас"), "Запусти тесты сейчас");
    }
    fn summary() -> TurnSummary {
        TurnSummary {
            outcome: TurnOutcome::Completed,
            result: None,
            terminal_reason: None,
            duration_ms: 12_400,
            total_cost_usd: None,
            session_id: Some("s".to_owned()),
            turn_id: None,
            usage: Some(TokenUsage {
                input_tokens: 400,
                output_tokens: 18_000,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            }),
            duration_api_ms: None,
            num_turns: Some(3),
            id: Some("t".to_owned()),
        }
    }

    #[test]
    fn the_drawn_turn_line_keeps_failures_apart() {
        let d = TurnDigest {
            completed: true,
            duration_ms: 12_400,
            tokens: Some(18_400),
            requests: Some(3),
            tool_calls: 5,
            tool_errors: 1,
            files: 2,
            partial: false,
        };
        let ru = Language::Russian.strings();
        let (lead, rest, errors) = turn_parts(&ru.feed, &ru.tasks, &summary(), &d);
        assert!(lead.starts_with(ru.feed.turn_done), "{lead}");
        assert!(lead.contains("12,4"), "{lead}");
        assert!(rest.contains("5\u{a0}вызовов"), "{rest}");
        assert!(!rest.contains("ошибк"), "{rest}");
        assert_eq!(errors.as_deref(), Some("1\u{a0}ошибка"));
        let clean = TurnDigest {
            tool_errors: 0,
            ..d
        };
        assert_eq!(turn_parts(&ru.feed, &ru.tasks, &summary(), &clean).2, None);
    }

    #[test]
    fn the_turn_line_counts_in_both_languages() {
        let d = TurnDigest {
            completed: true,
            duration_ms: 12_400,
            tokens: Some(18_400),
            requests: Some(3),
            tool_calls: 5,
            tool_errors: 1,
            files: 2,
            partial: false,
        };
        let ru = Language::Russian.strings();
        let line = turn_line(&ru.feed, &ru.tasks, &summary(), &d);
        assert!(line.contains("12,4"), "{line}");
        assert!(line.contains("5\u{a0}вызовов"), "{line}");
        assert!(line.contains("1\u{a0}ошибка"), "{line}");
        assert!(line.contains("2\u{a0}файла"), "{line}");
        let en = Language::English.strings();
        let line = turn_line(&en.feed, &en.tasks, &summary(), &d);
        assert!(
            line.contains("5\u{a0}calls · 1\u{a0}error · 2\u{a0}files"),
            "{line}"
        );
    }

    #[test]
    fn a_quiet_turn_says_only_time_and_tokens() {
        let d = TurnDigest {
            completed: true,
            duration_ms: 1_000,
            tokens: None,
            ..TurnDigest::default()
        };
        let en = Language::English.strings();
        let line = turn_line(&en.feed, &en.tasks, &summary(), &d);
        assert_eq!(line.matches(" · ").count(), 1, "{line}");
    }

    #[test]
    fn task_states_differ_by_shape() {
        let marks = [
            glyph(&TaskState::Completed),
            glyph(&TaskState::InProgress),
            glyph(&TaskState::Pending),
            glyph(&TaskState::Other("x".to_owned())),
        ];
        let distinct: std::collections::HashSet<_> = marks.iter().collect();
        assert_eq!(distinct.len(), marks.len());
    }

    #[test]
    fn a_long_suggestion_fits_one_line() {
        let long = "слово ".repeat(100);
        let line = one_line(&long);
        assert_eq!(line.chars().count(), 120);
        assert!(!line.contains('\n'));
        assert_eq!(one_line("a\nb"), "a b");
    }

    #[test]
    fn the_strip_names_the_toggle_key_from_its_binding() {
        assert_eq!(toggle_hint(), "Ctrl+T");
    }

    #[test]
    fn the_toggle_key_is_free_in_the_window() {
        let ours = KeyBinding::new(TOGGLE_KEYS, ToggleTasks, None);
        let ours = format!("{:?}", ours.keystrokes());
        let taken = crate::feed_view::bindings()
            .into_iter()
            .chain(crate::sidebar::bindings())
            .chain(crate::composer_view::bindings())
            .chain(crate::queue_view::bindings())
            .filter(|binding| format!("{:?}", binding.keystrokes()) == ours)
            .count();
        assert_eq!(taken, 0);
    }
}
