//! Drawing a code block: header with the language and a copy button, the
//! lines in a monospaced face with their colours, a fold for long blocks.
//!
//! The lines are a `uniform_list`: a 2,000-line block costs the lines in
//! view, and it scrolls sideways instead of wrapping. Colours come from the
//! store as roles; until they are there the line is drawn plain, with the
//! same height, so nothing moves when they arrive.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, EntityId, HighlightStyle, Hsla, InteractiveElement as _,
    IntoElement, ListHorizontalSizingBehavior, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, div, px, rems, uniform_list,
};

use super::store::{COPIED_FOR, CodeKey, CodeStore, Job, Lines};
use super::syntax::{self, Span, SyntaxRole};
use crate::i18n::FeedStrings;
use crate::theme::{NavakTokens, mono_font, px_rems};

/// A block longer than this is folded at first.
pub const LONG_LINES: usize = 40;
/// Lines a folded block shows.
pub const FOLDED_LINES: usize = 20;
/// Lines of an unfolded long block in view at once; the rest scrolls
/// inside the block.
pub const OPEN_VIEW_LINES: usize = 60;
/// Height of the block's header.
pub const HEADER_PX: u16 = 28;
/// The grammars are let go after this long without highlighting.
pub const RELEASE_AFTER: Duration = Duration::from_secs(10);

/// Highlight tasks of every window, for letting the grammars go.
static IDLE: IdleRelease = IdleRelease::new();

/// One slice of highlighting runs at a time in the whole window: each
/// thread that runs a grammar's regexes grows caches of its own (eight
/// threads at once took 106 MB against 59 MB on one), and the blocks in view
/// are few, so running them in turn costs little.
static GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// The feed in front of a split window (its view's id), whose blocks are
/// highlighted before those of the feeds beside it; 0 for none.
static FRONT: AtomicU64 = AtomicU64::new(0);
/// Jobs of the feed in front waiting for [`GATE`]: while there are any,
/// the other feeds' jobs wait their turn.
static FRONT_WAITING: AtomicUsize = AtomicUsize::new(0);
/// How long a job of a feed in the background waits before it looks
/// again whether the one in front is done.
const BACKGROUND_PAUSE: Duration = Duration::from_millis(8);

/// Names the feed in front of a split window: its blocks go first.
pub fn set_front(view: Option<EntityId>) {
    FRONT.store(view.map_or(0, EntityId::as_u64), Ordering::Release);
}

/// Whether a job may ask for the gate now: one of the feed in front always
/// may; another only while no job of the feed in front waits.
pub fn may_take_turn(in_front: bool, front_waiting: usize) -> bool {
    in_front || front_waiting == 0
}

/// Counts highlight tasks to tell when none has run for a while.
#[derive(Debug, Default)]
pub struct IdleRelease {
    running: AtomicUsize,
    started: AtomicU64,
}

impl IdleRelease {
    /// No task yet.
    pub const fn new() -> Self {
        Self {
            running: AtomicUsize::new(0),
            started: AtomicU64::new(0),
        }
    }

    /// A task starts.
    pub fn start(&self) {
        self.started.fetch_add(1, Ordering::AcqRel);
        self.running.fetch_add(1, Ordering::AcqRel);
    }

    /// A task ended; when it was the last one running, returns the
    /// generation to check after [`RELEASE_AFTER`] with
    /// [`IdleRelease::may_release`]. Only the last one waits: one that ends
    /// while another runs would find it running, and that one, ending
    /// later, would find a newer start than its own.
    pub fn finish(&self) -> Option<u64> {
        // `AcqRel` with the load below: a start counted before the last
        // end is seen by it.
        (self.running.fetch_sub(1, Ordering::AcqRel) == 1)
            .then(|| self.started.load(Ordering::Acquire))
    }

    /// Whether nothing ran since generation `generation` was handed out.
    pub fn may_release(&self, generation: u64) -> bool {
        self.running.load(Ordering::Acquire) == 0
            && self.started.load(Ordering::Acquire) == generation
    }
}

/// The store, shared by the rows that draw blocks and the tasks that
/// highlight them, and the view to redraw when colours arrive.
#[derive(Clone)]
pub struct CodeShared {
    store: Arc<Mutex<CodeStore>>,
    view: EntityId,
}

impl CodeShared {
    /// A store for the blocks of view `view`.
    pub fn new(view: EntityId) -> Self {
        Self {
            store: Arc::default(),
            view,
        }
    }

    /// The store, locked. Nothing panics while holding it, but a poisoned
    /// lock still holds usable data.
    pub fn lock(&self) -> MutexGuard<'_, CodeStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The highlight of `key` so far; starts the work for the rest in the
    /// background, and redraws the view as parts of it come.
    pub fn observe(
        &self,
        key: CodeKey,
        lang: &SharedString,
        code: &SharedString,
        closed: bool,
        cx: &mut App,
    ) -> Lines {
        let (lines, job) = self.lock().observe(key, lang, code, closed);
        if let Some(job) = job {
            self.spawn(job, cx);
        }
        lines
    }

    fn spawn(&self, job: Job, cx: &mut App) {
        let store = self.store.clone();
        let view = self.view;
        let executor = cx.background_executor().clone();
        IDLE.start();
        cx.spawn(async move |cx| {
            let mut job = job;
            loop {
                let in_front = FRONT.load(Ordering::Acquire) == view.as_u64();
                while !may_take_turn(in_front, FRONT_WAITING.load(Ordering::Acquire)) {
                    executor.timer(BACKGROUND_PAUSE).await;
                }
                if in_front {
                    FRONT_WAITING.fetch_add(1, Ordering::AcqRel);
                }
                let permit = GATE.acquire().await;
                if in_front {
                    FRONT_WAITING.fetch_sub(1, Ordering::AcqRel);
                }
                // The block may have left the screen while waiting its turn.
                let wanted = store
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .wants(&job);
                if !wanted {
                    break;
                }
                let result = executor.spawn(async move { job.run() }).await;
                drop(permit);
                let next = store
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .apply(result);
                cx.update(|cx| cx.notify(view));
                match next {
                    Some(next) => job = next,
                    None => break,
                }
            }
            // Idle for a while: let the grammars and their compiled
            // regexes go. Any job started since keeps them. Freeing tens of
            // megabytes of regexes takes milliseconds, so it happens on a
            // background thread, not in a frame.
            if let Some(generation) = IDLE.finish() {
                let timer = executor.timer(RELEASE_AFTER);
                executor
                    .spawn(async move {
                        timer.await;
                        syntax::release_if(|| IDLE.may_release(generation));
                    })
                    .detach();
            }
        })
        .detach();
    }

    /// Puts `code` on the clipboard and shows "copied" on `key` for a
    /// moment.
    pub fn copy(&self, key: CodeKey, code: &str, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(copy_text(code)));
        self.lock().copied(key, Instant::now());
        cx.notify(self.view);
        let view = self.view;
        let timer = cx.background_executor().timer(COPIED_FOR);
        cx.spawn(async move |cx| {
            timer.await;
            cx.update(|cx| cx.notify(view));
        })
        .detach();
    }

    /// Shows all lines of `key`, or folds it again.
    pub fn toggle(&self, key: CodeKey, cx: &mut App) {
        self.lock().toggle(key);
        cx.notify(self.view);
    }
}

/// What the clipboard gets for a block: its text as the markdown parser
/// gave it, which already leaves out the fences and the line ending before
/// the closing one; a blank last line and CRLF stay as written.
pub fn copy_text(code: &str) -> String {
    code.to_owned()
}

/// The colour of a role.
pub fn role_color(t: &NavakTokens, role: SyntaxRole) -> Hsla {
    match role {
        SyntaxRole::Keyword => t.syntax.keyword,
        SyntaxRole::Type => t.syntax.type_name,
        SyntaxRole::Function => t.syntax.function,
        SyntaxRole::String => t.syntax.string,
        SyntaxRole::Number => t.syntax.number,
        SyntaxRole::Comment => t.syntax.comment,
        SyntaxRole::Inserted => t.diff.added_text,
        SyntaxRole::Deleted => t.diff.removed_text,
    }
}

/// A block to draw.
pub struct Block {
    /// Its identity in the store.
    pub key: CodeKey,
    /// The language as written (fence or file extension); may be empty.
    pub lang: SharedString,
    /// What the header names: the language, or nothing.
    pub label: Option<SharedString>,
    /// The code.
    pub code: SharedString,
    /// The block is complete (its fence closed).
    pub closed: bool,
    /// Number of the first line, to draw a gutter; `None`: no gutter.
    pub first_line: Option<usize>,
    /// Draw the header with the copy button (blocks in answers); a tool
    /// card has its own header.
    pub header: bool,
}

/// Byte offsets where the lines of `code` start; a final newline does not
/// open another line.
pub fn line_starts(code: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(
        code.match_indices('\n')
            .map(|(at, _)| at + 1)
            .filter(|&at| at < code.len()),
    );
    starts
}

/// Line `index` of `code`, without its line ending.
pub fn line_at<'a>(code: &'a str, starts: &[usize], index: usize) -> &'a str {
    let start = starts.get(index).copied().unwrap_or(code.len());
    let end = starts.get(index + 1).copied().unwrap_or(code.len());
    code.get(start..end)
        .unwrap_or_default()
        .trim_end_matches(['\n', '\r'])
}

/// What a line shows: itself, or its first [`syntax::LINE_BYTES`] and an
/// ellipsis. Shaping a line of megabytes would stall the frame; the copy
/// button still gives the whole text.
pub fn shown_line(line: &str) -> SharedString {
    if line.len() <= syntax::LINE_BYTES {
        return SharedString::from(line.to_owned());
    }
    let mut cut = syntax::LINE_BYTES;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    SharedString::from(format!("{}\u{2026}", &line[..cut]))
}

/// The highlights of one line, clipped to its text.
pub fn runs(t: &NavakTokens, spans: &[Span], len: usize) -> Vec<(Range<usize>, HighlightStyle)> {
    spans
        .iter()
        .filter_map(|span| {
            let range = span.start as usize..(span.end as usize).min(len);
            (range.start < range.end).then(|| {
                (
                    range,
                    HighlightStyle {
                        color: Some(role_color(t, span.role)),
                        ..Default::default()
                    },
                )
            })
        })
        .collect()
}

/// Lines a block of `total` lines draws, and how many are in view at once.
pub fn plan(total: usize, open: bool) -> (usize, usize) {
    if total <= LONG_LINES {
        (total, total)
    } else if open {
        (total, total.min(OPEN_VIEW_LINES))
    } else {
        (FOLDED_LINES, FOLDED_LINES)
    }
}

/// Lines a block in an answer shows folded: enough to tell what it is.
pub const ANSWER_LINES: usize = 3;

/// [`plan`] for a block in an answer, which folds to [`ANSWER_LINES`]
/// unless only a line or so more would be hidden.
pub fn answer_plan(total: usize, open: bool) -> (usize, usize) {
    if total <= ANSWER_LINES + 1 {
        (total, total)
    } else if open {
        (total, total.min(OPEN_VIEW_LINES))
    } else {
        (ANSWER_LINES, ANSWER_LINES)
    }
}

/// Whether a block in an answer can fold at all.
pub fn answer_folds(total: usize) -> bool {
    total > ANSWER_LINES + 1
}

/// The element of `block`.
pub fn render(
    t: &NavakTokens,
    s: &'static FeedStrings,
    shared: &CodeShared,
    block: Block,
    cx: &mut App,
) -> AnyElement {
    let lines = shared.observe(block.key, &block.lang, &block.code, block.closed, cx);
    let (open, copied) = {
        let store = shared.lock();
        (
            store.is_expanded(block.key),
            store.was_copied(block.key, Instant::now()),
        )
    };
    let index = shared.lock().index(block.key, &block.code);
    let total = index.len();
    // A block in an answer folds to a few lines, its fold and copy in its
    // header; a tool card's block keeps the long-block fold under it.
    let answer = block.header;
    let (count, in_view) = if answer {
        answer_plan(total, open)
    } else {
        plan(total, open)
    };
    let longest = if index.longest() < count {
        index.longest()
    } else {
        (0..count)
            .max_by_key(|&line| line_at(&block.code, index.starts(), line).len())
            .unwrap_or(0)
    };
    let line_h = if answer {
        px_rems(18)
    } else {
        t.font.code.line_height
    };
    let gutter = block.first_line.map(|first| {
        let digits = (first + total).max(1).ilog10() as u16 + 1;
        (first, px_rems(digits * 8 + 12))
    });
    let tokens = *t;
    let code = block.code.clone();
    let key = block.key;
    let list = uniform_list(
        (
            "code-lines",
            key.entry.get() as u64 * 1_000_003 + key.at as u64,
        ),
        count,
        move |range: Range<usize>, _, _| {
            range
                .map(|line| {
                    let text = shown_line(line_at(&code, index.starts(), line));
                    let spans = lines
                        .get(line)
                        .map(|spans| runs(&tokens, spans, text.len()));
                    let styled = StyledText::new(text).with_highlights(spans.unwrap_or_default());
                    h_flex()
                        .h(line_h)
                        .whitespace_nowrap()
                        .when_some(gutter, |row, (first, width)| {
                            row.child(
                                div()
                                    .w(width)
                                    .flex_shrink_0()
                                    .pr(px(12.))
                                    .text_color(tokens.text.tertiary)
                                    .child(SharedString::from((first + line).to_string())),
                            )
                        })
                        .child(styled)
                })
                .collect::<Vec<_>>()
        },
    )
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .with_width_from_item(Some(longest))
    .h(rems(line_h.0 * in_view.max(1) as f32))
    .w_full();
    let shared_copy = shared.clone();
    let shared_fold = shared.clone();
    let copy_code = block.code.clone();
    let ink = crate::feed_view::ink::Ink::of(t);
    let hidden = total.saturating_sub(count);
    let header = block.header.then(|| {
        let folds = answer_folds(total);
        let shared_toggle = shared_fold.clone();
        h_flex()
            .h(px_rems(32))
            .pl(px_rems(14))
            .pr(px_rems(6))
            .gap(px_rems(6))
            .items_center()
            .text_size(px_rems(12))
            .text_color(ink.muted)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .children(block.label.clone()),
            )
            // «N more lines», or the way to fold it again: one place for
            // both, next to the copy button.
            .when(folds, |row| {
                row.child(
                    h_flex()
                        .id(("code-fold", key.at as u64))
                        .h(px_rems(24))
                        .px(px_rems(6))
                        .gap(px_rems(4))
                        .items_center()
                        .rounded(px_rems(6))
                        .cursor_pointer()
                        .hover(|fold| fold.bg(ink.raised).text_color(ink.text2))
                        .child(if open {
                            SharedString::from(s.code_fold)
                        } else {
                            SharedString::from(s.phrase(hidden as u64, s.code_more))
                        })
                        .child(
                            gpui_kit::component::Icon::new(if open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px_rems(13))
                            .text_color(ink.muted),
                        )
                        .on_click(move |_, _, cx| shared_toggle.toggle(key, cx)),
                )
            })
            .child(
                Button::new(("code-copy", key.at as u64))
                    .ghost()
                    .xsmall()
                    .icon(if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .when(copied, |button| button.label(s.code_copied))
                    .tooltip(s.code_copy)
                    .on_click(move |_, _, cx| shared_copy.copy(key, &copy_code, cx)),
            )
    });
    let fold = (!block.header && total > LONG_LINES).then(|| {
        h_flex()
            .px(t.space.xs)
            .py(t.space.xxs)
            .border_t_1()
            .border_color(ink.line)
            .child(
                Button::new(("code-fold", key.at as u64))
                    .ghost()
                    .xsmall()
                    .icon(if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .label(if open {
                        SharedString::from(s.code_fold)
                    } else {
                        SharedString::from(
                            s.code_show_all
                                .replace("{n}", &crate::i18n::group_digits(total as u64)),
                        )
                    })
                    .on_click(move |_, _, cx| shared_fold.toggle(key, cx)),
            )
    });
    v_flex()
        .w_full()
        .rounded(px_rems(12))
        .bg(ink.well)
        .border_1()
        .border_color(ink.line)
        .overflow_hidden()
        .children(header)
        .child(
            div()
                .px(px_rems(14))
                .when(answer, |body| body.pb(px_rems(10)))
                .when(!answer, |body| body.py(t.space.sm))
                .font_family(mono_font())
                .text_size(px_rems(12))
                .line_height(line_h)
                .text_color(ink.text)
                .child(list),
        )
        .children(fold)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feed_in_front_is_highlighted_first() {
        assert!(may_take_turn(true, 3), "the front never waits");
        assert!(!may_take_turn(false, 1), "the background waits for it");
        assert!(may_take_turn(false, 0), "and goes once it is done");
    }

    #[test]
    fn copying_gives_the_exact_text_of_the_block() {
        // Values as the markdown parser gives them: it already leaves out
        // the line ending before the closing fence.
        let code = "fn main() {\n    println!(\"привет\");\n}";
        assert_eq!(copy_text(code), code);
        assert_eq!(copy_text("a\n\nb"), "a\n\nb");
    }

    #[test]
    fn copying_keeps_a_blank_last_line_and_its_line_ending() {
        // The values of `~~~\nx\n\n~~~` and of its CRLF twin.
        assert_eq!(copy_text("x\n"), "x\n");
        assert_eq!(copy_text("x\r\n"), "x\r\n");
    }

    #[test]
    fn grammars_go_after_the_last_job_even_when_jobs_end_out_of_order() {
        let idle = IdleRelease::new();
        idle.start(); // a long job
        idle.start(); // a short one
        // The short job ends first; its grace period passes while the
        // long one still runs.
        if let Some(generation) = idle.finish() {
            assert!(!idle.may_release(generation), "a job is still running");
        }
        let last = idle.finish();
        assert!(
            last.is_some_and(|generation| idle.may_release(generation)),
            "the end of the last job lets the grammars go"
        );
        // A job started during the grace period keeps them.
        idle.start();
        assert!(last.is_some_and(|generation| !idle.may_release(generation)));
        assert!(idle.finish().is_some());
    }

    #[test]
    fn a_huge_line_shows_its_start_only() {
        assert_eq!(shown_line("short").as_ref(), "short");
        let long = "ж".repeat(syntax::LINE_BYTES);
        let shown = shown_line(&long);
        assert!(shown.len() <= syntax::LINE_BYTES + 3);
        assert!(shown.ends_with('\u{2026}'));
    }

    #[test]
    fn a_final_newline_opens_no_line() {
        assert_eq!(line_starts("a\nb\n"), vec![0, 2]);
        assert_eq!(line_starts("a\nb"), vec![0, 2]);
        assert_eq!(line_starts(""), vec![0]);
        let code = "a\r\nb";
        let starts = line_starts(code);
        assert_eq!(line_at(code, &starts, 0), "a");
        assert_eq!(line_at(code, &starts, 1), "b");
    }

    #[test]
    fn a_block_in_an_answer_folds_to_three_lines() {
        assert_eq!(answer_plan(3, false), (3, 3));
        // One line more would be hidden behind its own button: shown.
        assert_eq!(answer_plan(4, false), (4, 4));
        assert!(!answer_folds(4));
        assert_eq!(answer_plan(12, false), (ANSWER_LINES, ANSWER_LINES));
        assert!(answer_folds(12));
        assert_eq!(answer_plan(12, true), (12, 12));
        assert_eq!(answer_plan(2000, true), (2000, OPEN_VIEW_LINES));
    }

    #[test]
    fn long_blocks_fold_and_open_into_a_scrolling_view() {
        assert_eq!(plan(12, false), (12, 12));
        assert_eq!(plan(LONG_LINES, false), (LONG_LINES, LONG_LINES));
        assert_eq!(plan(2000, false), (FOLDED_LINES, FOLDED_LINES));
        assert_eq!(plan(2000, true), (2000, OPEN_VIEW_LINES));
    }
}
