//! Drawing a diff inside an edit card: one column, old and new line numbers
//! when the file's are known, a sign, the line with its syntax colours and
//! the changed words marked, unchanged runs folded.
//!
//! The rows are a `uniform_list`, so a 5,000-line diff costs the rows in
//! view. Up to [`LONG_LINES`] rows show whole; a longer diff shows its first
//! [`FOLDED_LINES`] and «Show all N lines», which opens a view of
//! [`OPEN_VIEW_LINES`] rows that scrolls inside the card. Syntax colours
//! come from the code store, one block per side of each hunk, with the
//! same background work and limits as code blocks; a row is drawn plain
//! until they arrive, at the same height.

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, HighlightStyle, IntoElement, ListHorizontalSizingBehavior, ParentElement as _,
    SharedString, Styled as _, StyledText, combine_highlights, div, px, rems, uniform_list,
};

use super::store::{DiffShared, DiffState};
use super::{DiffDoc, DiffLine, LineKind, Shown};
use crate::code::CodeKey;
use crate::code::store::Lines;
use crate::code::view::{self as code_view, Block, CodeShared};
use crate::feed::EntryId;
use crate::feed_view::row::{caption, kib};
use crate::i18n::FeedStrings;
use crate::theme::{NavakTokens, TextRoleStyle as _, mono_font, px_rems};

pub use code_view::{FOLDED_LINES, LONG_LINES, OPEN_VIEW_LINES};

/// Width of the sign column.
const SIGN_PX: u16 = 16;

/// The code-store key of side `new` of hunk `hunk` of `entry`: keys from 1
/// up, since 0 is the card's own code (a read or a write).
pub fn side_key(entry: EntryId, hunk: usize, new: bool) -> CodeKey {
    CodeKey {
        entry,
        at: 1 + 2 * hunk + usize::from(new),
    }
}

/// The body of an edit card: the diff, its placeholder, or the plain text
/// when it is too large or the reader asked for it. `input` gives what to
/// compare; `None` when the row has nothing to show.
#[allow(clippy::too_many_arguments)]
pub fn body(
    t: &NavakTokens,
    s: &'static FeedStrings,
    diffs: &DiffShared,
    code: &CodeShared,
    entry: EntryId,
    revision: u32,
    lang: &str,
    input: impl FnOnce() -> Option<super::DiffInput>,
    cx: &mut App,
) -> Option<AnyElement> {
    let state = diffs.observe(entry, revision, input, cx)?;
    let ui = diffs.lock().ui(entry);
    let lang = SharedString::from(lang.to_owned());
    let element = match state {
        DiffState::Pending => note(t, s.diff_pending, None),
        // The text, asked for or the only way to see an edit too large to
        // compare.
        DiffState::TooLarge { sides, .. } if ui.text => plain(t, s, code, entry, &sides, &lang, cx),
        DiffState::TooLarge { bytes, lines, .. } => {
            let why = s
                .diff_too_large
                .replace("{lines}", &s.count(lines as u64, s.lines))
                .replace("{size}", &kib(s, bytes as u64));
            note(t, why, None)
        }
        DiffState::Ready { doc, .. } if ui.text => {
            plain(t, s, code, entry, &super::store::sides_of(&doc), &lang, cx)
        }
        DiffState::Ready { doc, shown } => {
            diff_rows(t, s, diffs, code, entry, &doc, &shown, ui.all, &lang, cx)
        }
    };
    let toggle_text = {
        let diffs = diffs.clone();
        Button::new(("diff-as-text", entry.get() as u64))
            .ghost()
            .xsmall()
            .label(if ui.text {
                s.diff_as_diff
            } else {
                s.diff_as_text
            })
            .on_click(move |_, _, cx| diffs.change(|store| store.toggle_text(entry), cx))
    };
    Some(
        v_flex()
            .p(t.space.xs)
            .gap(t.space.xs)
            .bg(t.card.inset)
            .border_t_1()
            .border_color(t.card.border)
            .child(element)
            .child(
                h_flex()
                    .px(t.space.xs)
                    .child(div().flex_1())
                    .child(toggle_text),
            )
            .into_any_element(),
    )
}

fn note(t: &NavakTokens, text: impl Into<SharedString>, extra: Option<AnyElement>) -> AnyElement {
    h_flex()
        .px(t.space.sm)
        .py(t.space.xs)
        .gap(t.space.sm)
        .items_center()
        .child(caption(t, text, t.text.tertiary))
        .children(extra)
        .into_any_element()
}

/// The two sides as plain code blocks, «Before» and «After», hunk by hunk.
fn plain(
    t: &NavakTokens,
    s: &'static FeedStrings,
    code: &CodeShared,
    entry: EntryId,
    sides: &[super::store::HunkText],
    lang: &SharedString,
    cx: &mut App,
) -> AnyElement {
    let mut column = v_flex().gap(t.space.sm);
    for (h, hunk) in sides.iter().enumerate() {
        for (new, label, side, first) in [
            (false, s.edit_before, &hunk.old, hunk.old_start),
            (true, s.edit_after, &hunk.new, hunk.new_start),
        ] {
            if side.is_empty() {
                continue;
            }
            column = column.child(
                v_flex()
                    .gap(t.space.xxs)
                    .child(caption(t, label, t.text.tertiary).px(t.space.sm))
                    .child(code_view::render(
                        t,
                        s,
                        code,
                        Block {
                            key: side_key(entry, h, new),
                            lang: lang.clone(),
                            label: None,
                            code: side.clone(),
                            closed: true,
                            first_line: first,
                            header: false,
                        },
                        cx,
                    )),
            );
        }
    }
    column.into_any_element()
}

/// Spans of syntax colour per hunk: old side, new side.
type SideLines = Vec<(Lines, Lines)>;

#[allow(clippy::too_many_arguments)]
fn diff_rows(
    t: &NavakTokens,
    s: &'static FeedStrings,
    diffs: &DiffShared,
    code: &CodeShared,
    entry: EntryId,
    doc: &Arc<DiffDoc>,
    shown: &Arc<Vec<Shown>>,
    all: bool,
    lang: &SharedString,
    cx: &mut App,
) -> AnyElement {
    let syntax: SideLines = doc
        .hunks
        .iter()
        .enumerate()
        .map(|(h, hunk)| {
            (
                code.observe(side_key(entry, h, false), lang, &hunk.old.text, true, cx),
                code.observe(side_key(entry, h, true), lang, &hunk.new.text, true, cx),
            )
        })
        .collect();
    let total = shown.len();
    let (count, in_view) = code_view::plan(total, all);
    let line_h = t.font.code.line_height;
    let numbers = doc.numbered().then(|| {
        let biggest = doc
            .hunks
            .iter()
            .flat_map(|h| {
                [
                    h.old_start.map(|s| s + h.old.len()),
                    h.new_start.map(|s| s + h.new.len()),
                ]
            })
            .flatten()
            .max()
            .unwrap_or(1);
        px_rems((biggest.max(1).ilog10() as u16 + 1) * 8 + 8)
    });
    let longest = doc.widest_row(shown, count);
    let tokens = *t;
    let rows_doc = doc.clone();
    let rows = shown.clone();
    let fold_diffs = diffs.clone();
    let list = uniform_list(
        ("diff-lines", entry.get() as u64),
        count,
        move |range: Range<usize>, _, _| {
            range
                .filter_map(|index| rows.get(index).copied())
                .map(|row| match row {
                    Shown::Line(at) => match rows_doc.lines.get(at as usize) {
                        Some(line) => {
                            line_row(&tokens, s, &rows_doc, line, &syntax, numbers, line_h)
                                .into_any_element()
                        }
                        None => div().h(line_h).into_any_element(),
                    },
                    Shown::Fold(fold) => {
                        let hidden = rows_doc.folds.get(fold as usize).map_or(0, |f| f.len);
                        let diffs = fold_diffs.clone();
                        // A button, so Tab reaches it and Enter opens it.
                        Button::new(("diff-fold", u64::from(entry.get()) << 20 | u64::from(fold)))
                            .text()
                            .h(line_h)
                            .w_full()
                            .justify_start()
                            .px(px(8.))
                            .gap(px(6.))
                            .rounded(px(0.))
                            .text_color(tokens.text.tertiary)
                            .bg(tokens.surface.raised)
                            .child(crate::feed_view::row::icon(
                                IconName::ChevronDown,
                                tokens.text.tertiary,
                            ))
                            .child(SharedString::from(
                                s.diff_unchanged
                                    .replace("{lines}", &s.count(u64::from(hidden), s.lines)),
                            ))
                            .on_click(move |_, _, cx| {
                                diffs.change(|store| store.toggle_fold(entry, fold), cx);
                            })
                            .into_any_element()
                    }
                    Shown::Hunk(_) => h_flex()
                        .h(line_h)
                        .px(px(8.))
                        .items_center()
                        .text_color(tokens.text.tertiary)
                        .child("\u{22ef}")
                        .into_any_element(),
                })
                .collect::<Vec<_>>()
        },
    )
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .with_width_from_item(Some(longest))
    .h(rems(line_h.0 * in_view.max(1) as f32))
    .w_full();
    let cut = doc.cut.then(|| note(t, s.diff_cut, None));
    let all_button = (total > LONG_LINES).then(|| {
        let diffs = diffs.clone();
        h_flex().px(t.space.xs).child(
            Button::new(("diff-all", entry.get() as u64))
                .ghost()
                .xsmall()
                .icon(if all {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .label(if all {
                    SharedString::from(s.code_fold)
                } else {
                    SharedString::from(
                        s.code_show_all
                            .replace("{n}", &crate::i18n::group_digits(total as u64)),
                    )
                })
                .on_click(move |_, _, cx| diffs.change(|store| store.toggle_all(entry), cx)),
        )
    });
    v_flex()
        .w_full()
        .children(cut)
        .child(
            div()
                .w_full()
                .rounded(t.radius.md)
                .overflow_hidden()
                .text_role(t.font.code)
                .font_family(mono_font())
                .text_color(t.text.primary)
                .child(list),
        )
        .children(all_button)
        .into_any_element()
}

/// One line of the diff.
fn line_row(
    t: &NavakTokens,
    s: &FeedStrings,
    doc: &DiffDoc,
    line: &DiffLine,
    syntax: &SideLines,
    numbers: Option<gpui_kit::Rems>,
    line_h: gpui_kit::Rems,
) -> impl IntoElement {
    let text = code_view::shown_line(doc.text(line));
    let len = text.len();
    let spans = syntax
        .get(line.hunk as usize)
        .and_then(|(old, new)| match line.kind {
            LineKind::Removed => old.get(line.old? as usize),
            _ => new.get(line.new? as usize),
        });
    let colours = spans
        .map(|spans| code_view::runs(t, spans, len))
        .unwrap_or_default();
    let (background, mark, sign, sign_color) = match line.kind {
        LineKind::Context => (None, None, " ", t.text.tertiary),
        LineKind::Removed => (
            Some(t.diff.removed),
            Some(t.diff.removed_text.opacity(0.28)),
            "\u{2212}",
            t.diff.removed_text,
        ),
        LineKind::Added => (
            Some(t.diff.added),
            Some(t.diff.added_text.opacity(0.28)),
            "+",
            t.diff.added_text,
        ),
    };
    let marks: Vec<(Range<usize>, HighlightStyle)> = match mark {
        Some(mark) => line
            .inline
            .iter()
            .map(|r| (r.start as usize).min(len)..(r.end as usize).min(len))
            .filter(|r| r.start < r.end)
            .map(|r| {
                (
                    r,
                    HighlightStyle {
                        background_color: Some(mark),
                        ..Default::default()
                    },
                )
            })
            .collect(),
        None => Vec::new(),
    };
    let highlights: Vec<_> = combine_highlights(colours, marks).collect();
    let (old, new) = doc.numbers(line);
    let number = |n: Option<usize>, width| {
        div()
            .w(width)
            .flex_shrink_0()
            .pr(px(8.))
            .text_color(t.text.tertiary)
            .flex()
            .justify_end()
            .children(n.map(|n| SharedString::from(n.to_string())))
    };
    h_flex()
        .h(line_h)
        .w_full()
        .whitespace_nowrap()
        .when_some(background, |row, bg| row.bg(bg))
        .when_some(numbers, |row, width| {
            row.child(number(old, width)).child(number(new, width))
        })
        .child(
            div()
                .w(px_rems(SIGN_PX))
                .flex_shrink_0()
                .pl(px(4.))
                .text_color(sign_color)
                .child(sign),
        )
        .child(StyledText::new(text).with_highlights(highlights))
        .when(line.no_newline, |row| {
            row.child(
                div()
                    .pl(px(8.))
                    .text_color(t.text.tertiary)
                    .child(s.diff_no_newline),
            )
        })
}
