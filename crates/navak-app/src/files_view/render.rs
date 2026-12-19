//! What the files panel draws: the header, the tree (a virtual list of
//! rows of one height) or the file (a virtual list of lines), the notice
//! and the keys.

use std::ops::Range;

use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, Window, div,
    uniform_list,
};
use navak_ipc::{FileKind, FileMark};

use super::{External, FilesView, PANEL_CONTEXT, TREE_CONTEXT, VIEWER_CONTEXT};
use crate::engine::FileRefusal;
use crate::feed_view::ink::Ink;
use crate::files::external::ExternalError;
use crate::files::strings::FilesStrings;
use crate::files::viewer::{Shown, VIEW_BYTES, visible_line};
use crate::files::{Failure, Load, Notice, Row, mark_letter, size_text};
use crate::panel_frame as look;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};

/// Indent of one level of the tree.
const INDENT_PX: u16 = 14;
/// Width of the line-number column.
const NUMBER_PX: u16 = 52;
/// Height of a row of the tree.
const TREE_ROW_PX: u16 = 26;
/// Height of a line of the file: the code block's line.
const CODE_LINE_PX: u16 = 20;

/// The words for a failed read.
pub fn failure_text(strings: &crate::i18n::Strings, failure: Failure) -> &'static str {
    let s = &strings.files;
    match failure {
        Failure::Action(error) => crate::side_panel::view::reason(&strings.panels, error),
        Failure::File(FileRefusal::TooLarge) => s.too_large,
        Failure::File(FileRefusal::Denied) => s.denied,
        Failure::File(FileRefusal::Gone) => s.gone,
        Failure::File(FileRefusal::Refused) => s.refused,
    }
}

/// The words for what came of opening outside.
pub fn external_text(s: &FilesStrings, external: External) -> (&'static str, bool) {
    match external {
        External::Done => (s.opened, false),
        External::Refused(ExternalError::Risky) => (s.risky, true),
        External::Refused(ExternalError::Comma) => (s.comma, true),
        External::Refused(ExternalError::NotAFile) => (s.not_a_file, true),
        External::Refused(ExternalError::Spawn) => (s.spawn_failed, true),
        External::Refused(ExternalError::BadPath) => (s.bad_path, true),
    }
}

/// The tooltip of a git mark.
pub fn mark_word(s: &FilesStrings, mark: FileMark) -> &'static str {
    let at = match mark {
        FileMark::Modified => 0,
        FileMark::Added => 1,
        FileMark::Deleted => 2,
        FileMark::Renamed => 3,
        FileMark::Copied => 4,
        FileMark::TypeChanged => 5,
        FileMark::Untracked => 6,
        FileMark::Conflicted => 7,
        FileMark::Other => 8,
    };
    s.marks[at]
}

/// How loud a git mark is: added and new files green, deleted and
/// conflicted red, the rest the colour of work under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkTone {
    /// Added or not tracked yet.
    Added,
    /// Deleted.
    Removed,
    /// Two sides disagree.
    Conflict,
    /// Changed in place, renamed, copied.
    Changed,
}

/// The tone of `mark`.
pub fn mark_tone(mark: FileMark) -> MarkTone {
    match mark {
        FileMark::Added | FileMark::Untracked => MarkTone::Added,
        FileMark::Deleted => MarkTone::Removed,
        FileMark::Conflicted => MarkTone::Conflict,
        _ => MarkTone::Changed,
    }
}

fn mark_color(ink: &Ink, mark: FileMark) -> Hsla {
    match mark_tone(mark) {
        MarkTone::Added => ink.green,
        MarkTone::Removed | MarkTone::Conflict => ink.red,
        MarkTone::Changed => ink.blue_text,
    }
}

fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    look::quiet(t, text)
}

/// The whole panel; an empty element while it is closed.
pub fn render(
    this: &mut FilesView,
    window: &mut Window,
    cx: &mut Context<FilesView>,
) -> AnyElement {
    if !this.tree.is_open() {
        return div().id("files-panel").into_any_element();
    }
    let t = *cx.tokens();
    let body = if this.viewer.is_open() {
        viewer(this, &t, window, cx)
    } else {
        tree(this, &t, window, cx)
    };
    let keys = if this.viewer.is_open() {
        this.strings.panel_frame.files_viewer_keys
    } else {
        this.strings.panel_frame.files_tree_keys
    };
    let root = v_flex()
        .id("files-body")
        .key_context(PANEL_CONTEXT)
        .track_focus(&this.focus_handle);
    let focused = this.focus_handle.contains_focused(window, cx);
    let (outer, card) = look::frame_wide(&t, "files-panel", this.strings.files.label, 300, focused);
    let panel = this
        .panel_actions(root, cx)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(header(this, &t, cx))
        .child(crate::ui::divider(&t))
        .child(body)
        .children(notice(this, &t))
        .child(look::hint_bar(&t, keys));
    outer.child(card.child(panel)).into_any_element()
}

fn header(this: &FilesView, t: &NavakTokens, cx: &mut Context<FilesView>) -> impl IntoElement {
    let s = &this.strings.files;
    let ink = look::ink(t);
    let reload = cx.entity();
    let close = cx.entity();
    let title: SharedString = if this.viewer.is_open() {
        this.viewer.path().to_owned().into()
    } else {
        this.tree.root_path().unwrap_or(s.label).to_owned().into()
    };
    look::header_bar()
        .when(this.viewer.is_open(), |row| {
            let back = cx.entity();
            row.pl(px_rems(8)).child(look::header_button(
                t,
                "files-back",
                IconName::ArrowLeft,
                move |window, cx| back.update(cx, |this, cx| this.back(window, cx)),
            ))
        })
        .when(!this.viewer.is_open(), |row| {
            row.child(look::header_icon(t, IconName::Folder))
        })
        .child(look::title(t, s.label).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_role(t.font.caption)
                .text_color(ink.muted)
                .child(title),
        )
        .child(look::header_button(
            t,
            "files-reload",
            IconName::RefreshCw,
            move |_, cx| reload.update(cx, |this, cx| this.reload(cx)),
        ))
        .child(look::panel_key(t, "Ctrl+Alt+E"))
        .child(look::close_button(t, "files-close", move |window, cx| {
            close.update(cx, |this, cx| this.close(window, cx));
        }))
}

fn notice(this: &FilesView, t: &NavakTokens) -> Option<impl IntoElement> {
    let s = &this.strings.files;
    let (text, attention) = if let Some(external) = this.external {
        let (text, attention) = external_text(s, external);
        (text.to_owned(), attention)
    } else if let Some(notice) = this.tree.notice() {
        match notice {
            Notice::NotFound(query) => (s.search_none.replace("{query}", query), true),
            Notice::WatchRefused => (s.watch_refused.to_owned(), true),
            Notice::Link => (s.link.to_owned(), false),
        }
    } else if !this.tree.search().is_empty() && !this.viewer.is_open() {
        (s.search.replace("{query}", this.tree.search()), false)
    } else {
        return None;
    };
    Some(
        div()
            .id("files-notice")
            .flex_shrink_0()
            .px(px_rems(10))
            .pb(px_rems(8))
            .child(look::notice(
                t,
                if attention {
                    look::Tone::Attention
                } else {
                    look::Tone::Note
                },
                text,
            )),
    )
}

// --- The tree ------------------------------------------------------------------------

fn tree(
    this: &FilesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<FilesView>,
) -> AnyElement {
    let s = &this.strings.files;
    let frame = div()
        .id("files-tree")
        .key_context(TREE_CONTEXT)
        .track_focus(&this.tree_focus);
    let frame = this.tree_actions(frame, cx).flex_1().min_h_0();
    if this.tree.session().is_none() {
        return frame
            .p(px_rems(14))
            .child(caption(t, s.no_session))
            .into_any_element();
    }
    let count = this.tree.rows().len();
    if count == 0 {
        let failed = match this.tree.load_of(crate::files::ROOT) {
            Load::Failed(failure) => Some(
                s.list_failed
                    .replace("{reason}", failure_text(this.strings, failure)),
            ),
            _ => None,
        };
        return frame
            .p(px_rems(10))
            .child(match failed {
                Some(text) => look::notice(t, look::Tone::Failure, text).into_any_element(),
                None => caption(t, s.loading).px(px_rems(4)).into_any_element(),
            })
            .into_any_element();
    }
    let row_h = px_rems(TREE_ROW_PX);
    let tokens = *t;
    let view = cx.entity();
    let focused = this.tree_focus.is_focused(window);
    let list = uniform_list("files-rows", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let s = &this.strings.files;
        let ink = look::ink(&tokens);
        let cursor = this.tree.cursor();
        range
            .filter_map(|at| this.tree.rows().get(at).map(|row| (at, *row)))
            .map(|(at, row)| {
                let on_cursor = at == cursor;
                let pick = view.clone();
                let depth = match row {
                    Row::Node(id) => this.tree.node(id).map_or(1, |n| n.depth),
                    other => this.tree.node(other.node()).map_or(1, |n| n.depth + 1),
                };
                let mut line =
                    look::highlight(&tokens, h_flex().id(("files-row", at)), on_cursor, focused)
                        .w_full()
                        .h(row_h)
                        .items_center()
                        .gap(px_rems(6))
                        .overflow_hidden()
                        .pl(px_rems(6 + INDENT_PX * depth.saturating_sub(1)))
                        .pr(px_rems(8))
                        .text_size(px_rems(13))
                        .line_height(px_rems(19))
                        .on_click(move |_, window, cx| {
                            pick.update(cx, |this, cx| this.click_row(at, window, cx));
                        });
                match row {
                    Row::Node(id) => {
                        let Some(node) = this.tree.node(id) else {
                            return line;
                        };
                        let (chevron, kind_icon) = match node.kind {
                            FileKind::Dir if node.expanded() => {
                                (Some(IconName::ChevronDown), IconName::FolderOpen)
                            }
                            FileKind::Dir => (Some(IconName::ChevronRight), IconName::Folder),
                            FileKind::Link | FileKind::DirLink => (None, IconName::ExternalLink),
                            _ => (None, IconName::File),
                        };
                        let name_color = if node.ignored { ink.faint } else { ink.text };
                        line = line
                            .child(
                                div()
                                    .flex_none()
                                    .size(px_rems(12))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .children(
                                        chevron.map(|name| crate::ui::icon(name, 12, ink.faint)),
                                    ),
                            )
                            .child(crate::ui::icon(
                                kind_icon,
                                14,
                                if node.ignored { ink.faint } else { ink.muted },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(name_color)
                                    .child(crate::code::view::shown_line(&node.name)),
                            )
                            .when(node.marks_inside && node.git.is_none(), |l| {
                                l.child(look::dot(ink.blue_text).size(px_rems(5)))
                            })
                            .children(node.git.map(|mark| {
                                div()
                                    .flex_shrink_0()
                                    .w(px_rems(14))
                                    .flex()
                                    .justify_end()
                                    .font_family(mono_font())
                                    .text_size(px_rems(12))
                                    .text_color(mark_color(&ink, mark))
                                    .child(mark_letter(mark))
                            }));
                    }
                    Row::More(dir) => {
                        let text = s.more.replace("{n}", &this.tree.remaining(dir).to_string());
                        line = line.child(caption(&tokens, text).text_color(ink.blue_text));
                    }
                    Row::Loading(_) => line = line.child(caption(&tokens, s.loading)),
                    Row::Empty(_) => line = line.child(caption(&tokens, s.empty)),
                    Row::Failed(dir) => {
                        let reason = match this.tree.load_of(dir) {
                            Load::Failed(failure) => failure_text(this.strings, failure),
                            _ => "",
                        };
                        line = line.child(
                            caption(&tokens, s.list_failed.replace("{reason}", reason))
                                .text_color(ink.amber),
                        );
                    }
                }
                line
            })
            .collect()
    })
    .track_scroll(&this.rows_scroll)
    .size_full();
    let counts = this.tree.dir_counts(crate::files::ROOT);
    frame
        .flex()
        .flex_col()
        .px(px_rems(8))
        .pt(px_rems(6))
        .child(div().flex_1().min_h_0().child(list))
        .children(counts.and_then(|(_, truncated, skipped)| {
            let mut words = Vec::new();
            if truncated {
                words.push(s.truncated.to_owned());
            }
            if skipped > 0 {
                words.push(s.skipped.replace("{n}", &skipped.to_string()));
            }
            (!words.is_empty()).then(|| caption(t, words.join(" · ")).px(px_rems(6)).py(px_rems(6)))
        }))
        .into_any_element()
}

// --- The file ------------------------------------------------------------------------

fn viewer(
    this: &FilesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<FilesView>,
) -> AnyElement {
    let s = &this.strings.files;
    let ink = look::ink(t);
    let model = &this.viewer;
    let frame = div()
        .id("files-viewer")
        .key_context(VIEWER_CONTEXT)
        .track_focus(&this.viewer_focus);
    let frame = this
        .viewer_actions(frame, cx)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col();
    let outside = |frame: gpui_kit::Stateful<Div>, cx: &mut Context<FilesView>| {
        let open = cx.entity();
        let reveal = cx.entity();
        frame.child(
            h_flex()
                .flex_shrink_0()
                .gap(px_rems(8))
                .px(px_rems(12))
                .py(px_rems(10))
                .child(
                    look::action(
                        t,
                        "files-open-external",
                        s.open_external_button,
                        Some("Ctrl+Enter"),
                        look::ActionKind::Quiet,
                        look::Stance::default(),
                    )
                    .on_click(move |_, _, cx| open.update(cx, |this, cx| this.outside(false, cx))),
                )
                .child(
                    look::action(
                        t,
                        "files-reveal",
                        s.reveal_button,
                        Some("Shift+Alt+R"),
                        look::ActionKind::Quiet,
                        look::Stance::default(),
                    )
                    .on_click(move |_, _, cx| reveal.update(cx, |this, cx| this.outside(true, cx))),
                ),
        )
    };
    let stub = match model.shown() {
        Shown::Loading => Some((s.reading.to_owned(), None)),
        Shown::Binary(len) => Some((
            s.binary.replace("{size}", &size_text(len)),
            Some(look::Tone::Note),
        )),
        Shown::TooLarge => Some((s.too_large.to_owned(), Some(look::Tone::Note))),
        Shown::Failed(failure) => Some((
            s.read_failed
                .replace("{reason}", failure_text(this.strings, failure)),
            Some(look::Tone::Failure),
        )),
        Shown::Text if model.line_count() == 0 && !model.reading() => {
            Some((s.empty_file.to_owned(), None))
        }
        Shown::Text => None,
    };
    if let Some((text, level)) = stub {
        let frame = outside(frame, cx);
        return frame
            .child(div().px(px_rems(12)).child(match level {
                Some(level) => look::notice(t, level, text).into_any_element(),
                None => caption(t, text).into_any_element(),
            }))
            .into_any_element();
    }
    let mut notes = Vec::new();
    if model.cut() {
        notes.push(
            s.cut
                .replace(
                    "{shown}",
                    &size_text((model.text().len() as u64).min(VIEW_BYTES)),
                )
                .replace("{size}", &size_text(model.len())),
        );
    }
    if model.lossy() {
        notes.push(s.lossy.to_owned());
    }
    let count = model.line_count();
    let row_h = px_rems(CODE_LINE_PX);
    let tokens = *t;
    let view = cx.entity();
    let focused = this.viewer_focus.is_focused(window);
    let list = uniform_list("files-lines", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let model = &this.viewer;
        let ink = look::ink(&tokens);
        let cursor = model.cursor();
        range
            .map(|at| {
                let raw = model.line(at);
                let text: SharedString;
                let mut runs = Vec::new();
                match visible_line(raw) {
                    Some(shown) => text = crate::code::view::shown_line(&shown),
                    None => {
                        text = crate::code::view::shown_line(raw);
                        if let Some(spans) = this.colours.lines.get(at) {
                            runs = crate::code::view::runs(&tokens, spans, text.len());
                        }
                    }
                }
                let on_cursor = at == cursor;
                let pick = view.clone();
                h_flex()
                    .id(("files-line", at))
                    .w_full()
                    .h(row_h)
                    .items_center()
                    .overflow_hidden()
                    .when(on_cursor, |l| {
                        l.bg(if focused {
                            ink.raised
                        } else {
                            ink.raised.alpha(0.5)
                        })
                    })
                    .on_click(move |_, window, cx| {
                        pick.update(cx, |this, cx| {
                            this.viewer.move_to(at);
                            window.focus(&this.viewer_focus, cx);
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .w(px_rems(NUMBER_PX))
                            .flex_shrink_0()
                            .pr(px_rems(14))
                            .flex()
                            .justify_end()
                            .text_color(if on_cursor { ink.muted } else { ink.faint })
                            .tabular_figures()
                            .child(SharedString::from((at + 1).to_string())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(ink.text)
                            .child(StyledText::new(text).with_highlights(runs)),
                    )
            })
            .collect()
    })
    .track_scroll(&this.lines_scroll)
    .size_full();
    let frame = outside(frame, cx);
    frame
        .children(
            (!notes.is_empty())
                .then(|| caption(t, notes.join(" · ")).px(px_rems(14)).pb(px_rems(8))),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .mx(px_rems(8))
                .mb(px_rems(8))
                .py(px_rems(6))
                .rounded(t.radius.lg)
                .border_1()
                .border_color(ink.line)
                .bg(ink.well)
                .overflow_hidden()
                .font_family(mono_font())
                .text_size(px_rems(12))
                .line_height(px_rems(18))
                .child(list),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_files_are_green_deleted_and_conflicted_red_the_rest_changed() {
        assert_eq!(mark_tone(FileMark::Added), MarkTone::Added);
        assert_eq!(mark_tone(FileMark::Untracked), MarkTone::Added);
        assert_eq!(mark_tone(FileMark::Deleted), MarkTone::Removed);
        assert_eq!(mark_tone(FileMark::Conflicted), MarkTone::Conflict);
        for mark in [
            FileMark::Modified,
            FileMark::Renamed,
            FileMark::Copied,
            FileMark::TypeChanged,
            FileMark::Other,
        ] {
            assert_eq!(mark_tone(mark), MarkTone::Changed, "{mark:?}");
        }
    }
}
