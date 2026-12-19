//! What the changes panel draws, on the shared panel frame: the header with
//! its tabs, the diff (files, rows, comments) or the git tab, the removal's
//! report, the notice and the keys.
//!
//! Every long list is a virtual list of rows of one height: the files,
//! the diff's rows, the status and the branches. A row is built from the
//! model only when it is on screen.

use std::ops::Range;

use gpui_kit::assets::IconName as I;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, uniform_list,
};
use navak_core::model::HunkMark;
use navak_ipc::{DiffTarget, GitChange, GitContent, GitFileStatus, RemovalOutcome};

use super::{ChangesView, DIFF_CONTEXT, GIT_CONTEXT, PANEL_CONTEXT, REMOVAL_CONTEXT};
use crate::changes::strings::ChangesStrings;
use crate::changes::worktrees::{Removal, RemovalError, lost_files};
use crate::changes::{Notice, RowKind, Scope, Tab, hunk_header, line_text};
use crate::engine::{ActionError, GitRefusal};
use crate::feed_view::ink::Ink;
use crate::panel_frame as look;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};

/// Files shown before their list scrolls.
const VISIBLE_FILES: usize = 6;
/// Status rows shown before their list scrolls.
const VISIBLE_STATUS: usize = 6;
/// Width of one line-number column.
const NUMBER_PX: u16 = 44;
/// Narrowest the panel's card gets.
const MIN_PX: u16 = 360;
/// Height of a file's or a branch's row.
const FILE_ROW_PX: u16 = 30;
/// Height of a status row.
const STATUS_ROW_PX: u16 = 26;
/// Height of a line of the diff.
const LINE_PX: u16 = 24;

/// The letter of a file's change.
pub fn letter(s: &ChangesStrings, status: GitFileStatus) -> &'static str {
    let at = match status {
        GitFileStatus::Added => 0,
        GitFileStatus::Modified => 1,
        GitFileStatus::Deleted => 2,
        GitFileStatus::Renamed => 3,
        GitFileStatus::Copied => 4,
        GitFileStatus::TypeChanged => 5,
        GitFileStatus::Unmerged => 6,
        GitFileStatus::Untracked => 7,
        GitFileStatus::Other => 8,
    };
    s.letters[at]
}

/// The letter of a status entry's side.
pub fn change_letter(s: &ChangesStrings, change: GitChange) -> &'static str {
    match change {
        GitChange::Unmodified => "·",
        GitChange::Modified => s.letters[1],
        GitChange::TypeChanged => s.letters[5],
        GitChange::Added => s.letters[0],
        GitChange::Deleted => s.letters[2],
        GitChange::Renamed => s.letters[3],
        GitChange::Copied => s.letters[4],
        GitChange::Unmerged => s.letters[6],
        GitChange::Untracked => s.letters[7],
        GitChange::Ignored | GitChange::Other => s.letters[8],
    }
}

/// The words for a call that did not go.
fn reason(strings: &crate::i18n::Strings, error: ActionError) -> &'static str {
    crate::side_panel::view::reason(&strings.panels, error)
}

fn git_words(s: &ChangesStrings, refusal: GitRefusal, detail: &str) -> String {
    match refusal {
        GitRefusal::Changed => s.changed.to_owned(),
        GitRefusal::ConfirmationRequired => s.confirmation_required.to_owned(),
        GitRefusal::NotARepository => s.not_a_repository.to_owned(),
        GitRefusal::GitFailed => s.git_failed.replace("{detail}", detail),
    }
}

/// The notice in words, and whether it asks for attention.
pub fn notice_text(strings: &crate::i18n::Strings, notice: &Notice) -> (String, bool) {
    let s = &strings.changes;
    match notice {
        Notice::Refused(error) => (s.refused.replace("{reason}", reason(strings, *error)), true),
        Notice::Git(refusal, detail) => (git_words(s, *refusal, detail), true),
        Notice::Changed => (s.changed.to_owned(), true),
        Notice::ConfirmReject(Scope::Hunk) => (s.confirm_reject_hunk.to_owned(), true),
        Notice::ConfirmReject(Scope::File) => (s.confirm_reject_file.to_owned(), true),
        Notice::RejectUnstagedOnly => (s.reject_unstaged_only.to_owned(), false),
        Notice::WholeFileOnly => (s.whole_file_only.to_owned(), false),
        Notice::Busy => (s.busy.to_owned(), false),
        Notice::Sent(n) => (s.sent.replace("{n}", &n.to_string()), false),
        Notice::SendUnknown => (s.send_unknown.to_owned(), true),
        Notice::TooManyComments => (s.too_many_comments.to_owned(), true),
        Notice::CommentTooLong => (s.comment_too_long.to_owned(), true),
        Notice::Committed(oid) => (s.committed.replace("{oid}", oid), false),
        Notice::EmptyMessage => (s.empty_message.to_owned(), false),
        Notice::NothingStaged => (s.nothing_staged.to_owned(), false),
        Notice::Switched(name) => (s.switched.replace("{name}", name), false),
        Notice::BranchCreated(name) => (s.branch_created.replace("{name}", name), false),
        Notice::SwitchDirty(detail) => (s.switch_dirty.replace("{detail}", detail), true),
        Notice::AgentWorking => (s.agent_working.to_owned(), true),
        Notice::NoWorktree => (s.no_worktree.to_owned(), false),
    }
}

/// The whole panel; an empty element while it is closed.
pub fn render(
    this: &mut ChangesView,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> AnyElement {
    if !this.model.is_open() {
        return div().id("changes-panel").into_any_element();
    }
    let t = *cx.tokens();
    let reviewing = this.review.is_open();
    let body = if reviewing {
        crate::review::view::render(this, window, cx)
    } else {
        match this.model.tab() {
            Tab::Diff => diff_tab(this, &t, window, cx),
            Tab::Git => git_tab(this, &t, window, cx),
        }
    };
    let focused = this.focus_handle.contains_focused(window, cx);
    let (outer, card) = look::frame_wide(
        &t,
        "changes-panel",
        this.strings.changes.label,
        MIN_PX,
        focused,
    );
    let root = v_flex()
        .id("changes-body")
        .key_context(PANEL_CONTEXT)
        .track_focus(&this.focus_handle);
    let panel = this
        .panel_actions(root, cx)
        .flex_1()
        .min_h_0()
        .child(header(this, &t, cx))
        .child(crate::ui::divider(&t))
        .children(removal(this, &t, window, cx))
        .child(body)
        .children(notice(this, &t));
    let panel = if reviewing {
        panel
    } else {
        let keys = match this.model.tab() {
            Tab::Diff => this.strings.changes.keys_diff,
            Tab::Git => this.strings.changes.keys_git,
        };
        panel.child(look::key_bar(&t, keys, &[]))
    };
    outer.child(card.child(panel)).into_any_element()
}

fn header(this: &ChangesView, t: &NavakTokens, cx: &mut Context<ChangesView>) -> impl IntoElement {
    let s = &this.strings.changes;
    let reviewing = this.review.is_open();
    let tab = |id: &'static str, label: &'static str, which: Tab, keys: &'static str| {
        let view = cx.entity();
        look::tab(t, id, label, !reviewing && this.model.tab() == which)
            .tooltip(move |window, cx| Tooltip::new(keys).build(window, cx))
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.show(which, window, cx));
            })
    };
    let review_tab = {
        let checks = cx.entity();
        let r = &this.strings.review;
        let tip: &'static str = if this.review.unsupported() {
            r.unsupported
        } else {
            "Ctrl+Alt+V"
        };
        look::tab(t, "changes-tab-review", r.title, reviewing)
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .on_click(move |_, window, cx| {
                checks.update(cx, |this, cx| this.open_checks(window, cx));
            })
    };
    let toggle = cx.entity();
    let reload = cx.entity();
    let close = cx.entity();
    let staged = this.model.target() == DiffTarget::Staged;
    let target = if staged {
        s.target_staged
    } else {
        s.target_unstaged
    };
    let key = if this.model.tab() == Tab::Git {
        "Ctrl+Alt+C"
    } else {
        "Ctrl+Alt+D"
    };
    let bar = look::header_bar()
        .child(look::header_icon(t, I::GitBranch))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px_rems(2))
                .items_center()
                .overflow_hidden()
                .child(tab("changes-tab-diff", s.tab_diff, Tab::Diff, "Ctrl+Alt+D"))
                .child(tab("changes-tab-git", s.tab_git, Tab::Git, "Ctrl+Alt+C"))
                .child(review_tab),
        )
        .child(
            look::header_button(t, "changes-reload", IconName::RefreshCw, move |_, cx| {
                reload.update(cx, |this, cx| this.reload(cx));
            })
            .tooltip({
                let tip = s.reload;
                move |window, cx| Tooltip::new(tip).build(window, cx)
            }),
        )
        .child(look::panel_key(t, key))
        .child(look::close_button(t, "changes-close", move |window, cx| {
            close.update(cx, |this, cx| this.close(window, cx));
        }));
    // What the diff shows (the index or the working copy) and the commit
    // it compares with, under the tabs where a narrow card still has room.
    let target_row = (!reviewing && this.model.tab() == Tab::Diff).then(|| {
        h_flex()
            .flex_none()
            .px(px_rems(look::PAD_PX))
            .pb(px_rems(8))
            .gap(px_rems(10))
            .items_center()
            .child(
                look::chip(t, "changes-target", target, staged)
                    .tooltip(|window, cx| Tooltip::new("S").build(window, cx))
                    .on_click(move |_, _, cx| {
                        toggle.update(cx, |this, cx| this.toggle_index(cx));
                    }),
            )
            .children(this.model.head().map(|head| {
                look::quiet(t, SharedString::from(head.to_owned()))
                    .min_w_0()
                    .truncate()
            }))
    });
    v_flex().flex_none().child(bar).children(target_row)
}

/// A button's words without the keys written after them in brackets
/// (`Accept hunk (A)`), for a button that shows its key on a cap.
pub fn bare_label(label: &str) -> &str {
    match label.rfind(" (") {
        Some(at) if label.ends_with(')') => &label[..at],
        _ => label,
    }
}

fn notice(this: &ChangesView, t: &NavakTokens) -> Option<impl IntoElement> {
    let (text, attention) = notice_text(this.strings, this.model.notice()?);
    Some(
        div()
            .id("changes-notice")
            .flex_shrink_0()
            .px(px_rems(10))
            .py(px_rems(8))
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

/// The colour of a file's change: added green, deleted and unmerged red,
/// the rest the colour of work under way.
fn status_color(ink: &Ink, status: GitFileStatus) -> Hsla {
    match status {
        GitFileStatus::Added | GitFileStatus::Untracked => ink.green,
        GitFileStatus::Deleted | GitFileStatus::Unmerged => ink.red,
        _ => ink.blue_text,
    }
}

/// As [`status_color`] for a side of a status entry.
fn change_color(ink: &Ink, change: GitChange) -> Hsla {
    match change {
        GitChange::Added | GitChange::Untracked => ink.green,
        GitChange::Deleted | GitChange::Unmerged => ink.red,
        GitChange::Unmodified | GitChange::Ignored | GitChange::Other => ink.faint,
        _ => ink.blue_text,
    }
}

/// A status letter in its colour, in a column of one width.
fn letter_cell(text: impl Into<SharedString>, color: Hsla, width: u16) -> Div {
    div()
        .w(px_rems(width))
        .flex_shrink_0()
        .font_family(mono_font())
        .text_size(px_rems(12))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(color)
        .child(text.into())
}

/// A path that takes the room left and shortens.
fn path_cell(color: Hsla, text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_color(color)
        .child(text.into())
}

/// The quiet middle of a tab that has nothing to list yet.
fn empty_middle(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .px(px_rems(look::PAD_PX))
        .py(px_rems(12))
        .child(look::quiet(t, text))
}

// --- The diff ------------------------------------------------------------------------

fn diff_tab(
    this: &ChangesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> AnyElement {
    let s = &this.strings.changes;
    let model = &this.model;
    let mut body = v_flex().flex_1().min_h_0();
    // The list's focus stays in the tree whatever shows, so its keys
    // (`S`, `R`, `Esc`) work on an empty or loading diff too.
    let empty = |text: String, failed: bool, cx: &mut Context<ChangesView>| {
        let frame = div()
            .id("changes-diff")
            .key_context(DIFF_CONTEXT)
            .track_focus(&this.list_focus);
        this.diff_actions(frame, cx)
            .flex_1()
            .min_h_0()
            .when(failed, |frame| {
                frame.px(px_rems(10)).py(px_rems(8)).child(look::notice(
                    t,
                    look::Tone::Failure,
                    text.clone(),
                ))
            })
            .when(!failed, |frame| frame.child(empty_middle(t, text.clone())))
            .into_any_element()
    };
    let Some(_) = model.session() else {
        return body
            .child(empty(s.no_session.to_owned(), false, cx))
            .into_any_element();
    };
    let Some(diff) = model.diff() else {
        let (text, failed) = match model.diff_error() {
            Some(error) => (notice_text(this.strings, error).0, true),
            None => (s.loading.to_owned(), false),
        };
        return body.child(empty(text, failed, cx)).into_any_element();
    };
    if diff.files.is_empty() {
        return body
            .child(empty(s.no_changes.to_owned(), false, cx))
            .into_any_element();
    }
    body = body.child(files(this, t, window, cx));
    if diff.truncated {
        body = body.child(
            look::quiet(t, s.files_truncated)
                .px(px_rems(look::PAD_PX))
                .pb(px_rems(6)),
        );
    }
    body = body
        .child(crate::ui::divider(t))
        .child(toolbar(this, t, cx));
    body.child(rows(this, t, window, cx))
        .children(comments_bar(this, t, cx))
        .into_any_element()
}

fn files(
    this: &ChangesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> impl IntoElement {
    let count = this.model.diff().map_or(0, |diff| diff.files.len());
    let row_h = px_rems(FILE_ROW_PX);
    let tokens = *t;
    let view = cx.entity();
    let focused = this.list_focus.is_focused(window);
    let list = uniform_list("changes-files", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let s = &this.strings.changes;
        let ink = look::ink(&tokens);
        let Some(diff) = this.model.diff() else {
            return Vec::new();
        };
        let selected = this.model.file_index();
        range
            .filter_map(|index| diff.files.get(index).map(|file| (index, file)))
            .map(|(index, file)| {
                let pick = view.clone();
                let accepted = file
                    .hunks
                    .iter()
                    .filter(|hunk| hunk.mark == Some(HunkMark::Accepted))
                    .count();
                let path = match &file.old_path {
                    Some(old) => format!("{old} → {}", file.path),
                    None => file.path.clone(),
                };
                let row = h_flex().id(SharedString::from(format!("changes-file-{}", file.path)));
                look::highlight(&tokens, row, index == selected, focused)
                    .w_full()
                    .h(row_h)
                    .px(px_rems(8))
                    .gap(px_rems(8))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px_rems(13))
                    .line_height(px_rems(19))
                    .child(letter_cell(
                        letter(s, file.status),
                        status_color(&ink, file.status),
                        12,
                    ))
                    .child(path_cell(ink.text, path))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap(px_rems(4))
                            .items_center()
                            .text_role(tokens.font.caption)
                            .tabular_figures()
                            .text_color(if accepted > 0 { ink.green } else { ink.muted })
                            .when(accepted > 0, |count| {
                                count.child(look::mark(IconName::Check, ink.green))
                            })
                            .child(if accepted > 0 {
                                format!("{accepted}/{}", file.hunks.len())
                            } else {
                                file.hunks.len().to_string()
                            }),
                    )
                    .on_click(move |_, _, cx| {
                        pick.update(cx, |this, cx| this.select_file(index, cx));
                    })
            })
            .collect()
    })
    .track_scroll(&this.files_scroll)
    .size_full();
    div()
        .flex_shrink_0()
        .w_full()
        .px(px_rems(look::INSET_PX))
        .py(px_rems(6))
        .child(
            div()
                .w_full()
                .h(row_h * (count.clamp(1, VISIBLE_FILES) as f32))
                .child(list),
        )
}

fn toolbar(this: &ChangesView, t: &NavakTokens, cx: &mut Context<ChangesView>) -> impl IntoElement {
    let s = &this.strings.changes;
    let staged = this.model.target() == DiffTarget::Staged;
    let busy = this.model.busy();
    let has_hunk = this.model.cursor_hunk().is_some();
    let armed = this.model.armed();
    let button = |id: &'static str,
                  label: &'static str,
                  key: &'static str,
                  kind: look::ActionKind,
                  enabled: bool,
                  press: Press| {
        let view = cx.entity();
        let button = look::action(
            t,
            id,
            label,
            Some(key),
            kind,
            look::Stance::enabled(enabled),
        );
        if enabled {
            button.on_click(move |_, _, cx| view.update(cx, |this, cx| press(this, cx)))
        } else {
            button
        }
    };
    let reject_kind = |scope: Scope| {
        if armed == Some(scope) {
            look::ActionKind::Danger
        } else {
            look::ActionKind::Ghost
        }
    };
    let mut bar = h_flex()
        .flex_shrink_0()
        .flex_wrap()
        .px(px_rems(10))
        .py(px_rems(8))
        .gap(px_rems(6))
        .items_center()
        .child(button(
            "changes-accept-hunk",
            if staged {
                bare_label(s.unstage_hunk)
            } else {
                bare_label(s.accept_hunk)
            },
            "A",
            look::ActionKind::Quiet,
            !busy && has_hunk,
            Box::new(|this, cx| this.accept(Scope::Hunk, cx)),
        ))
        .child(button(
            "changes-accept-file",
            if staged {
                bare_label(s.unstage_file)
            } else {
                bare_label(s.accept_file)
            },
            "Shift+A",
            look::ActionKind::Quiet,
            !busy,
            Box::new(|this, cx| this.accept(Scope::File, cx)),
        ));
    if !staged {
        bar = bar
            .child(button(
                "changes-reject-hunk",
                bare_label(s.reject_hunk),
                "X ×2",
                reject_kind(Scope::Hunk),
                !busy && has_hunk,
                Box::new(|this, cx| this.reject(Scope::Hunk, false, cx)),
            ))
            .child(button(
                "changes-reject-file",
                bare_label(s.reject_file),
                "Shift+X ×2",
                reject_kind(Scope::File),
                !busy,
                Box::new(|this, cx| this.reject(Scope::File, false, cx)),
            ));
    }
    let file = this.model.file();
    let note = file.and_then(|file| match file.content {
        GitContent::Binary => Some(s.binary),
        GitContent::Link => Some(s.link),
        _ if file.truncated => Some(s.file_truncated),
        _ => None,
    });
    bar.children(note.map(|note| look::quiet(t, note)))
}

/// What a toolbar button does when pressed.
type Press = Box<dyn Fn(&mut ChangesView, &mut Context<ChangesView>)>;

/// The colours of a row: background, sign and its colour.
fn row_look(t: &NavakTokens, kind: RowKind) -> (Option<Hsla>, &'static str, Hsla) {
    match kind {
        RowKind::Added => (Some(t.diff.added), "+", t.diff.added_text),
        RowKind::Removed => (Some(t.diff.removed), "\u{2212}", t.diff.removed_text),
        _ => (None, " ", t.text.tertiary),
    }
}

fn number(t: &NavakTokens, value: Option<u32>) -> Div {
    div()
        .w(px_rems(NUMBER_PX))
        .flex_shrink_0()
        .pr(px_rems(8))
        .flex()
        .justify_end()
        .text_color(t.text.faint)
        .tabular_figures()
        .children(value.map(|n| SharedString::from(n.to_string())))
}

fn rows(
    this: &ChangesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> impl IntoElement {
    let count = this.model.rows().len();
    let row_h = px_rems(LINE_PX);
    let tokens = *t;
    let view = cx.entity();
    let focused = this.list_focus.is_focused(window);
    let comment = this.comment.clone();
    let list = uniform_list("changes-rows", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let s = &this.strings.changes;
        let ink = look::ink(&tokens);
        let Some(file) = this.model.file() else {
            return Vec::new();
        };
        let cursor = this.model.cursor();
        let comments = this.model.comments();
        let cursor_fill = tokens.surface.fill;
        range
            .filter_map(|at| this.model.rows().get(at).map(|row| (at, *row)))
            .map(|(at, row)| {
                let on_cursor = at == cursor;
                let pick = view.clone();
                let mut line = div()
                    .id(("changes-row", at))
                    .w_full()
                    .h(row_h)
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .border_l_2()
                    .border_color(if on_cursor && focused {
                        tokens.border.focus
                    } else if on_cursor {
                        tokens.border.strong
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .on_click(move |_, window, cx| {
                        pick.update(cx, |this, cx| this.select_row(at, window, cx));
                    });
                match row.kind {
                    RowKind::Hunk => {
                        let hunk = row.hunk.and_then(|h| file.hunks.get(h));
                        let mark = hunk.and_then(|h| h.mark).map(|mark| match mark {
                            HunkMark::Accepted => (s.mark_accepted, ink.green, IconName::Check),
                            HunkMark::Rejected => (s.mark_rejected, ink.muted, IconName::Undo2),
                        });
                        line = line
                            .bg(if on_cursor { cursor_fill } else { ink.well })
                            .px(px_rems(10))
                            .gap(px_rems(8))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(ink.muted)
                                    .child(hunk.map(hunk_header).unwrap_or_default()),
                            )
                            .children(mark.map(|(word, color, icon)| {
                                h_flex()
                                    .flex_shrink_0()
                                    .gap(px_rems(4))
                                    .items_center()
                                    .font_family(crate::theme::ui_font())
                                    .text_role(tokens.font.caption)
                                    .text_color(color)
                                    .child(look::mark(icon, color))
                                    .child(word)
                            }));
                    }
                    RowKind::Context | RowKind::Added | RowKind::Removed => {
                        let text = row
                            .hunk
                            .and_then(|h| file.hunks.get(h))
                            .zip(row.line)
                            .and_then(|(hunk, l)| hunk.lines.get(l))
                            .map(|l| crate::code::view::shown_line(line_text(l)))
                            .unwrap_or_default();
                        let (background, sign, sign_color) = row_look(&tokens, row.kind);
                        let add = view.clone();
                        line = line
                            .when_some(background, |l, bg| l.bg(bg))
                            .when(on_cursor, |l| l.bg(cursor_fill))
                            .child(number(&tokens, row.old))
                            .child(number(&tokens, row.new))
                            .child(
                                div()
                                    .w(px_rems(14))
                                    .flex_shrink_0()
                                    .text_color(sign_color)
                                    .child(sign),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(tokens.text.primary)
                                    .child(text),
                            )
                            .when(on_cursor, |l| {
                                let tip = s.comment_add;
                                l.child(
                                    crate::ui::icon_button(&tokens, IconName::Plus, false)
                                        .id(("changes-comment-add", at))
                                        .mr(px_rems(4))
                                        .cursor_pointer()
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip).build(window, cx)
                                        })
                                        .on_click(move |_, window, cx| {
                                            add.update(cx, |this, cx| {
                                                this.comment_line(Some(at), window, cx);
                                            });
                                        }),
                                )
                            });
                    }
                    RowKind::Comment(index) => {
                        let text = comments
                            .get(index)
                            .map(|c| c.text.clone())
                            .unwrap_or_default();
                        line = line
                            .pl(px_rems(NUMBER_PX * 2 - 4))
                            .pr(px_rems(10))
                            .gap(px_rems(8))
                            .bg(if on_cursor {
                                cursor_fill
                            } else {
                                tokens.attention.text.alpha(if tokens.is_dark() {
                                    0.08
                                } else {
                                    0.07
                                })
                            })
                            .child(look::mark(I::SquarePen, tokens.attention.text))
                            .child(
                                path_cell(tokens.text.primary, text)
                                    .font_family(crate::theme::ui_font())
                                    .text_size(px_rems(13)),
                            );
                    }
                    RowKind::Composing => {
                        line = line
                            .pl(px_rems(NUMBER_PX * 2 - 4))
                            .pr(px_rems(10))
                            .gap(px_rems(8))
                            .child(look::mark(I::SquarePen, ink.muted))
                            .child(
                                div()
                                    .flex_1()
                                    .font_family(crate::theme::ui_font())
                                    .child(Input::new(&comment).xsmall()),
                            );
                    }
                    RowKind::Note => {
                        let note = match file.content {
                            GitContent::Binary => s.binary,
                            GitContent::Link => s.link,
                            _ => s.empty_file,
                        };
                        line = line
                            .px(px_rems(10))
                            .font_family(crate::theme::ui_font())
                            .text_color(tokens.text.tertiary)
                            .child(note);
                    }
                }
                line
            })
            .collect()
    })
    .track_scroll(&this.rows_scroll)
    .size_full();
    let element = div()
        .id("changes-diff")
        .key_context(DIFF_CONTEXT)
        .track_focus(&this.list_focus);
    this.diff_actions(element, cx)
        .flex_1()
        .min_h_0()
        .border_t_1()
        .border_color(t.border.hairline)
        .text_size(px_rems(12))
        .line_height(px_rems(LINE_PX))
        .font_family(mono_font())
        .child(list)
}

fn comments_bar(
    this: &ChangesView,
    t: &NavakTokens,
    cx: &mut Context<ChangesView>,
) -> Option<impl IntoElement> {
    let s = &this.strings.changes;
    let count = this.model.comments().len();
    if count == 0 && !this.model.sending() {
        return None;
    }
    let send = cx.entity();
    let sending = this.model.sending();
    let stance = look::Stance {
        disabled: sending || count == 0,
        loading: sending,
        chosen: false,
    };
    let button = look::action(
        t,
        "changes-send-comments",
        if sending {
            s.sending
        } else {
            bare_label(s.send_comments)
        },
        Some("Ctrl+Enter"),
        look::ActionKind::Primary,
        stance,
    );
    let button = if stance.disabled {
        button
    } else {
        button.on_click(move |_, _, cx| send.update(cx, |this, cx| this.send_comments(cx)))
    };
    Some(
        h_flex()
            .flex_shrink_0()
            .px(px_rems(look::PAD_PX))
            .py(px_rems(8))
            .gap(px_rems(10))
            .items_center()
            .border_t_1()
            .border_color(t.border.hairline)
            .child(look::mark(I::SquarePen, t.attention.text))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_role(t.font.caption)
                    .text_color(t.text.secondary)
                    .child(s.comments_count.replace("{n}", &count.to_string())),
            )
            .child(button),
    )
}

// --- Git -----------------------------------------------------------------------------

fn git_tab(
    this: &ChangesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> AnyElement {
    let s = &this.strings.changes;
    let model = &this.model;
    let ink = look::ink(t);
    let body = v_flex().flex_1().min_h_0();
    if model.session().is_none() {
        return body.child(empty_middle(t, s.no_session)).into_any_element();
    }
    let branch_line = match model.status() {
        None => look::quiet(t, s.loading).into_any_element(),
        Some(status) => {
            let head = status
                .branch
                .head
                .clone()
                .unwrap_or_else(|| s.detached.to_owned());
            let counts = match (status.branch.ahead, status.branch.behind) {
                (Some(ahead), Some(behind)) => Some(
                    s.ahead_behind
                        .replace("{ahead}", &ahead.to_string())
                        .replace("{behind}", &behind.to_string()),
                ),
                _ => None,
            };
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .min_w_0()
                .child(look::mark(I::GitBranch, ink.muted))
                .child(look::quiet(t, s.branch).flex_none())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px_rems(13))
                        .line_height(px_rems(19))
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(t.text.primary)
                        .child(head),
                )
                .children(counts.map(|counts| look::quiet(t, counts).flex_none().tabular_figures()))
                .into_any_element()
        }
    };
    let commit = cx.entity();
    let create = cx.entity();
    let busy = model.busy();
    let commit_button = look::action(
        t,
        "git-commit",
        s.commit,
        Some("Ctrl+Enter"),
        look::ActionKind::Primary,
        look::Stance {
            disabled: busy,
            loading: busy,
            chosen: false,
        },
    );
    let commit_button = if busy {
        commit_button
    } else {
        commit_button.on_click(move |_, _, cx| commit.update(cx, |this, cx| this.commit(cx)))
    };
    let create_button = look::action(
        t,
        "git-create-branch",
        s.create_branch,
        None,
        look::ActionKind::Quiet,
        look::Stance::enabled(!busy),
    );
    let create_button = if busy {
        create_button
    } else {
        create_button.on_click(move |_, window, cx| {
            create.update(cx, |this, cx| this.create_branch(window, cx));
        })
    };
    body.child(
        v_flex()
            .flex_shrink_0()
            .px(px_rems(look::PAD_PX))
            .pt(px_rems(10))
            .pb(px_rems(4))
            .gap(px_rems(4))
            .child(branch_line)
            .child(look::quiet(t, s.no_push).pl(px_rems(21))),
    )
    .child(gh_row(this, t, cx))
    .child(look::caption_row(t, s.status_heading))
    .child(status_list(this, t, cx))
    .child(
        v_flex()
            .flex_shrink_0()
            .px(px_rems(look::PAD_PX))
            .pt(px_rems(10))
            .pb(px_rems(4))
            .gap(px_rems(8))
            .child(
                div()
                    .rounded(t.radius.md)
                    .border_1()
                    .border_color(t.border.control)
                    .bg(t.surface.canvas)
                    .child(
                        Textarea::new(&this.message)
                            .appearance(false)
                            .w_full()
                            .px(px_rems(10))
                            .py(px_rems(7))
                            .text_role(t.font.body),
                    ),
            )
            .child(h_flex().justify_end().child(commit_button)),
    )
    .child(
        look::caption_row(t, s.branches_heading)
            .pt(px_rems(6))
            .when(model.dirty(), |row| {
                row.child(
                    h_flex()
                        .flex_shrink(1.)
                        .min_w_0()
                        .max_w(gpui_kit::relative(0.7))
                        .gap(px_rems(5))
                        .items_center()
                        .text_color(t.attention.text)
                        .child(look::mark(IconName::TriangleAlert, t.attention.text))
                        .child(div().min_w_0().truncate().child(s.dirty_warning)),
                )
            }),
    )
    .child(branches(this, t, window, cx))
    .child(
        h_flex()
            .flex_shrink_0()
            .px(px_rems(look::PAD_PX))
            .py(px_rems(10))
            .gap(px_rems(8))
            .items_center()
            .border_t_1()
            .border_color(t.border.hairline)
            .child(div().flex_1().child(Input::new(&this.branch_name).small()))
            .child(create_button),
    )
    .into_any_element()
}

/// The GitHub row: the pull request of the branch, and "Create PR" and
/// "Push", which only put an entry in the outbox.
fn gh_row(this: &ChangesView, t: &NavakTokens, cx: &mut Context<ChangesView>) -> AnyElement {
    use crate::changes::gh::GhAsk;
    let s = &this.strings.changes.gh;
    let ink = look::ink(t);
    let busy = this.gh.busy();
    let button = |id: &'static str,
                  label: &'static str,
                  key: &'static str,
                  kind: look::ActionKind,
                  ask: GhAsk,
                  cx: &mut Context<ChangesView>| {
        let view = cx.entity();
        let stance = look::Stance {
            disabled: busy.is_some(),
            loading: busy == Some(ask),
            chosen: false,
        };
        let button = look::action(t, id, label, Some(key), kind, stance);
        if busy.is_some() {
            button
        } else {
            button.on_click(move |_, window, cx| {
                view.update(cx, |this, cx| match ask {
                    GhAsk::View => this.gh_view(window, cx),
                    GhAsk::CreatePr => this.gh_create(window, cx),
                    GhAsk::Push => this.gh_push(window, cx),
                });
            })
        }
    };
    let buttons = h_flex()
        .gap(px_rems(8))
        .flex_wrap()
        .child(button(
            "gh-view",
            s.view,
            "V",
            look::ActionKind::Quiet,
            GhAsk::View,
            cx,
        ))
        .child(button(
            "gh-create",
            s.create,
            "P",
            look::ActionKind::Quiet,
            GhAsk::CreatePr,
            cx,
        ))
        .child(button(
            "gh-push",
            s.push,
            "U",
            look::ActionKind::Quiet,
            GhAsk::Push,
            cx,
        ));
    let mut column = v_flex()
        .flex_shrink_0()
        .px(px_rems(look::PAD_PX))
        .pt(px_rems(6))
        .pb(px_rems(4))
        .gap(px_rems(8))
        .child(buttons);
    if let Some(pr) = this.gh.pr() {
        let mut detail = s
            .pr_detail
            .replace("{state}", &pr.state)
            .replace("{head}", &pr.head)
            .replace("{base}", &pr.base);
        if pr.draft {
            detail = format!("{detail} · {}", s.draft);
        }
        column = column.child(
            v_flex()
                .gap(px_rems(2))
                .min_w_0()
                .child(
                    h_flex()
                        .gap(px_rems(8))
                        .items_center()
                        .min_w_0()
                        .child(look::mark(I::GitBranch, ink.green))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px_rems(13))
                                .line_height(px_rems(19))
                                .font_weight(crate::theme::fonts::EMPHASIS)
                                .text_color(t.text.primary)
                                .child(s.pr.replace("{n}", &pr.number.to_string()).replace(
                                    "{title}",
                                    &crate::requests::display::label(&pr.title, 400),
                                )),
                        ),
                )
                .child(look::quiet(t, detail).pl(px_rems(21)))
                .child(
                    look::quiet(t, crate::requests::display::label(&pr.url, 400))
                        .pl(px_rems(21))
                        .truncate(),
                ),
        );
    }
    if let Some(note) = this.gh.note() {
        let (text, tone) = crate::changes::gh::note_text(this.strings, note);
        column = column.child(look::notice(t, tone, text));
    }
    column.into_any_element()
}

fn status_list(this: &ChangesView, t: &NavakTokens, cx: &mut Context<ChangesView>) -> AnyElement {
    let s = &this.strings.changes;
    let Some(status) = this.model.status() else {
        return div().into_any_element();
    };
    if status.entries.is_empty() {
        return look::quiet(t, s.status_clean)
            .px(px_rems(look::PAD_PX))
            .py(px_rems(6))
            .into_any_element();
    }
    let count = status.entries.len();
    let truncated = status.truncated;
    let row_h = px_rems(STATUS_ROW_PX);
    let tokens = *t;
    let view = cx.entity();
    v_flex()
        .flex_shrink_0()
        .child(
            uniform_list("git-status", count, move |range: Range<usize>, _, cx| {
                let this = view.read(cx);
                let s = &this.strings.changes;
                let ink = look::ink(&tokens);
                let Some(status) = this.model.status() else {
                    return Vec::new();
                };
                range
                    .filter_map(|at| status.entries.get(at).map(|entry| (at, entry)))
                    .map(|(at, entry)| {
                        let path = match &entry.orig_path {
                            Some(old) => format!("{old} → {}", entry.path),
                            None => entry.path.clone(),
                        };
                        h_flex()
                            .id(("git-status-row", at))
                            .w_full()
                            .h(row_h)
                            .px(px_rems(look::PAD_PX))
                            .gap(px_rems(4))
                            .items_center()
                            .text_size(px_rems(13))
                            .line_height(px_rems(19))
                            .child(letter_cell(
                                change_letter(s, entry.index),
                                change_color(&ink, entry.index),
                                12,
                            ))
                            .child(letter_cell(
                                change_letter(s, entry.worktree),
                                change_color(&ink, entry.worktree),
                                16,
                            ))
                            .child(path_cell(ink.text, path))
                    })
                    .collect()
            })
            .track_scroll(&this.status_scroll)
            .w_full()
            .h(row_h * (count.clamp(1, VISIBLE_STATUS) as f32)),
        )
        .when(truncated, |list| {
            list.child(look::quiet(t, s.status_truncated).px(px_rems(look::PAD_PX)))
        })
        .into_any_element()
}

fn branches(
    this: &ChangesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> impl IntoElement {
    let count = this.model.branches().map_or(0, |b| b.branches.len());
    let row_h = px_rems(FILE_ROW_PX);
    let tokens = *t;
    let view = cx.entity();
    let focused = this.git_focus.is_focused(window);
    let list = uniform_list("git-branches", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let s = &this.strings.changes;
        let ink = look::ink(&tokens);
        let Some(branches) = this.model.branches() else {
            return Vec::new();
        };
        let cursor = this.model.branch_cursor();
        range
            .filter_map(|at| branches.branches.get(at).map(|b| (at, b)))
            .map(|(at, branch)| {
                let pick = view.clone();
                let row = h_flex().id(("git-branch-row", at));
                look::highlight(&tokens, row, at == cursor, focused)
                    .w_full()
                    .h(row_h)
                    .px(px_rems(8))
                    .gap(px_rems(8))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px_rems(13))
                    .line_height(px_rems(19))
                    .child(look::mark(
                        I::GitBranch,
                        if branch.current { ink.green } else { ink.faint },
                    ))
                    .child(
                        path_cell(ink.text, branch.name.clone()).when(branch.current, |name| {
                            name.font_weight(crate::theme::fonts::EMPHASIS)
                        }),
                    )
                    .when(branch.current, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_role(tokens.font.caption)
                                .text_color(ink.green)
                                .child(s.current),
                        )
                    })
                    .on_click(move |_, window, cx| {
                        pick.update(cx, |this, cx| this.select_branch(at, window, cx));
                    })
            })
            .collect()
    })
    .track_scroll(&this.branches_scroll)
    .size_full();
    let element = div()
        .id("git-branches")
        .key_context(GIT_CONTEXT)
        .track_focus(&this.git_focus);
    this.git_actions(element, cx)
        .flex_1()
        .min_h_0()
        .px(px_rems(look::INSET_PX))
        .child(list)
}

// --- Worktree removal ----------------------------------------------------------------

fn removal(
    this: &ChangesView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> Option<AnyElement> {
    let s = &this.strings.changes;
    let removal = this.worktrees.removal()?;
    let focused = this.removal_focus.is_focused(window);
    let mut card = v_flex().gap(px_rems(8)).child(
        h_flex()
            .gap(px_rems(8))
            .items_center()
            .child(look::mark(IconName::TriangleAlert, t.attention.text))
            .child(look::body(t, s.removal_title).font_weight(crate::theme::fonts::EMPHASIS)),
    );
    let list = |title: String, items: Vec<String>| {
        v_flex()
            .gap(px_rems(2))
            .child(look::quiet(t, title))
            .children(items.into_iter().map(|item| {
                div()
                    .pl(px_rems(10))
                    .font_family(mono_font())
                    .text_size(px_rems(12))
                    .text_color(t.text.secondary)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(item)
            }))
    };
    let cancel = cx.entity();
    let cancel_button = look::action(
        t,
        "removal-cancel",
        s.cancel,
        Some("Esc"),
        look::ActionKind::Quiet,
        look::Stance::default(),
    )
    .on_click(move |_, window, cx| {
        cancel.update(cx, |this, cx| this.cancel_removal(window, cx));
    });
    match removal {
        Removal::Checking { path, .. } => {
            card = card
                .child(look::quiet(t, path.clone()))
                .child(look::quiet(t, s.removal_checking))
                .child(h_flex().child(cancel_button));
        }
        Removal::Report {
            path,
            branch,
            pending,
            armed,
        } => {
            card = card.child(look::quiet(t, format!("{path} · {branch}")));
            if lost_files(pending) {
                card = card
                    .when(pending.changed_total > 0, |card| {
                        card.child(list(
                            s.changed_files
                                .replace("{n}", &pending.changed_total.to_string()),
                            pending.changed.clone(),
                        ))
                    })
                    .when(pending.untracked_total > 0, |card| {
                        card.child(list(
                            s.untracked_files
                                .replace("{n}", &pending.untracked_total.to_string()),
                            pending.untracked.clone(),
                        ))
                    });
            } else {
                card = card.child(look::quiet(t, s.removal_clean));
            }
            if !pending.unpushed.is_empty() {
                card = card.child(list(
                    s.unpushed
                        .replace("{n}", &pending.unpushed.len().to_string()),
                    pending
                        .unpushed
                        .iter()
                        .map(|c| format!("{} {}", crate::changes::short(&c.oid), c.subject))
                        .collect(),
                ));
            }
            if pending.has_unique_commits {
                card = card.child(look::quiet(t, s.branch_kept.replace("{branch}", branch)));
            }
            let force = lost_files(pending);
            let press = cx.entity();
            let button = look::action(
                t,
                "removal-confirm",
                if force { s.remove_force } else { s.remove },
                Some("Enter"),
                if force {
                    look::ActionKind::Danger
                } else {
                    look::ActionKind::Primary
                },
                look::Stance {
                    chosen: armed.is_some(),
                    ..look::Stance::default()
                },
            )
            .on_click(move |_, _, cx| press.update(cx, |this, cx| this.press_remove(false, cx)));
            if armed.is_some() {
                card = card.child(look::notice(t, look::Tone::Attention, s.confirm_force));
            }
            card = card.child(
                h_flex()
                    .pt(px_rems(2))
                    .gap(px_rems(8))
                    .child(button)
                    .child(cancel_button),
            );
        }
        Removal::Removing { path, .. } => {
            card = card
                .child(look::quiet(t, path.clone()))
                .child(look::quiet(t, s.loading));
        }
        Removal::Done {
            outcome,
            branch_kept,
            branch,
        } => {
            let text = match outcome {
                RemovalOutcome::Deferred => s.deferred,
                _ => s.removed,
            };
            card = card.child(look::quiet(t, text));
            if *branch_kept {
                card = card.child(look::quiet(t, s.branch_kept.replace("{branch}", branch)));
            }
            card = card.child(h_flex().child(cancel_button));
        }
        Removal::Failed(error) => {
            let why = match error {
                RemovalError::Refused(error) => reason(this.strings, *error).to_owned(),
                RemovalError::Git(refusal, detail) => git_words(s, *refusal, detail),
            };
            card = card
                .child(look::notice(
                    t,
                    look::Tone::Failure,
                    s.removal_failed.replace("{reason}", &why),
                ))
                .child(h_flex().child(cancel_button));
        }
    }
    let element = div()
        .id("worktree-removal")
        .key_context(REMOVAL_CONTEXT)
        .track_focus(&this.removal_focus);
    Some(
        this.removal_actions(element, cx)
            .flex_shrink_0()
            .mx(px_rems(10))
            .mt(px_rems(10))
            .px(px_rems(12))
            .py(px_rems(10))
            .rounded(t.radius.row)
            .border_1()
            .border_color(if focused {
                t.border.focus.alpha(0.6)
            } else {
                t.attention.border
            })
            .bg(t
                .attention
                .text
                .alpha(if t.is_dark() { 0.06 } else { 0.05 }))
            .child(card)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn every_notice_has_words_in_both_languages() {
        let notices = [
            Notice::Refused(ActionError::Busy),
            Notice::Git(GitRefusal::GitFailed, "hook".to_owned()),
            Notice::Git(GitRefusal::NotARepository, String::new()),
            Notice::Changed,
            Notice::ConfirmReject(Scope::Hunk),
            Notice::ConfirmReject(Scope::File),
            Notice::RejectUnstagedOnly,
            Notice::WholeFileOnly,
            Notice::Busy,
            Notice::Sent(3),
            Notice::SendUnknown,
            Notice::TooManyComments,
            Notice::CommentTooLong,
            Notice::Committed("abc".to_owned()),
            Notice::EmptyMessage,
            Notice::NothingStaged,
            Notice::Switched("main".to_owned()),
            Notice::BranchCreated("x".to_owned()),
            Notice::SwitchDirty("would be overwritten".to_owned()),
            Notice::AgentWorking,
            Notice::NoWorktree,
        ];
        for language in [Language::English, Language::Russian] {
            let strings = language.strings();
            for notice in &notices {
                let (text, _) = notice_text(strings, notice);
                assert!(
                    !text.is_empty() && !text.contains('{'),
                    "{notice:?}: {text}"
                );
            }
        }
        let (dirty, attention) = notice_text(
            Language::Russian.strings(),
            &Notice::SwitchDirty("would be overwritten".to_owned()),
        );
        assert!(attention);
        assert!(dirty.contains("несохранённые") && dirty.contains("would be overwritten"));
    }

    #[test]
    fn a_button_loses_the_keys_its_cap_shows() {
        assert_eq!(bare_label("Accept hunk (A)"), "Accept hunk");
        assert_eq!(bare_label("Reject file (Shift+X twice)"), "Reject file");
        assert_eq!(
            bare_label("Отправить агенту (Ctrl+Enter)"),
            "Отправить агенту"
        );
        assert_eq!(bare_label("Commit"), "Commit");
        assert_eq!(bare_label("Unstage (all)x"), "Unstage (all)x");
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().changes;
            for label in [
                s.accept_hunk,
                s.accept_file,
                s.unstage_hunk,
                s.unstage_file,
                s.reject_hunk,
                s.reject_file,
                s.send_comments,
            ] {
                let bare = bare_label(label);
                assert!(!bare.is_empty() && !bare.contains('('), "{label}");
            }
        }
    }

    #[test]
    fn every_change_has_a_letter() {
        let s = &Language::English.strings().changes;
        assert_eq!(letter(s, GitFileStatus::Untracked), "?");
        assert_eq!(change_letter(s, GitChange::Modified), "M");
    }
}
