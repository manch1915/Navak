//! What the terminal panel draws, on the shared panel frame: the header with
//! the tabs, the notices and confirmations, the grid of the rows shown with
//! the selection and the cursor, the exit banner and the keys.

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, Font, FontStyle, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _,
    Rgba, ScrollEvent, SharedString, StatefulInteractiveElement as _, StrikethroughStyle,
    Styled as _, StyledText, TextRun, UnderlineStyle, Window, canvas, div, point, px,
};
use navak_ipc::{TermColor, TermLine, TermRun, TerminalShell};

use super::{CellSize, GRID_CONTEXT, PANEL_CONTEXT, SELECT_CONTEXT, TerminalView};
use crate::panel_frame as look;
use crate::terminal::strings::TerminalStrings;
use crate::terminal::text::line_text;
use crate::terminal::{Notice, keys, links};
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};

/// Space around the grid, in pixels.
const GRID_PAD_PX: f32 = 10.0;
/// A row's height against the font size.
const LINE_FACTOR: f32 = 1.25;
/// Characters of a paste shown in its confirmation.
const PASTE_HEAD_CHARS: usize = 120;
/// Narrowest the panel's card gets.
const MIN_PX: u16 = 360;

/// A screen row turned into text and runs.
#[derive(Clone, Debug)]
pub struct CachedRow {
    revision: u64,
    dark: bool,
    text: SharedString,
    runs: Vec<TextRun>,
}

/// The rows already turned into text: a row is built again only when its
/// revision moved (or the theme did).
#[derive(Debug, Default)]
pub struct RowCache {
    screen: Vec<Option<CachedRow>>,
}

impl RowCache {
    /// Forgets every row: another terminal, or another screen.
    pub fn clear(&mut self) {
        self.screen.clear();
    }

    /// Rows built so far, for the check.
    pub fn built(&self) -> usize {
        self.screen.iter().flatten().count()
    }
}

/// The shell's name for a tab.
pub fn shell_name(s: &TerminalStrings, shell: TerminalShell) -> &'static str {
    match shell {
        TerminalShell::Cmd => s.shells[0],
        TerminalShell::Powershell => s.shells[1],
        TerminalShell::Pwsh => s.shells[2],
        TerminalShell::Other => s.shells[3],
    }
}

/// The words of a notice.
pub fn notice_text(strings: &crate::i18n::Strings, notice: Notice) -> String {
    let s = &strings.terminal;
    match notice {
        Notice::Limit => s.limit.to_owned(),
        Notice::Failed(error) => s.failed.replace(
            "{reason}",
            crate::side_panel::view::reason(&strings.panels, error),
        ),
        Notice::Gone => s.gone.to_owned(),
        Notice::PasteTooLarge => s.paste_too_large.to_owned(),
        Notice::InputDropped => s.input_dropped.to_owned(),
    }
}

// --- Colours ---------------------------------------------------------------------------

fn hex(value: u32) -> Hsla {
    Rgba {
        r: ((value >> 16) & 0xFF) as f32 / 255.0,
        g: ((value >> 8) & 0xFF) as f32 / 255.0,
        b: (value & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
    .into()
}

/// The 16 ANSI colours: Windows Terminal's «Campbell» on dark, «One Half
/// Light» on light.
const ANSI_DARK: [u32; 16] = [
    0x0C0C0C, 0xC50F1F, 0x13A10E, 0xC19C00, 0x0037DA, 0x881798, 0x3A96DD, 0xCCCCCC, 0x767676,
    0xE74856, 0x16C60C, 0xF9F1A5, 0x3B78FF, 0xB4009E, 0x61D6D6, 0xF2F2F2,
];
const ANSI_LIGHT: [u32; 16] = [
    0x383A42, 0xE45649, 0x50A14F, 0xC18401, 0x0184BC, 0xA626A4, 0x0997B3, 0xFAFAFA, 0x4F525E,
    0xE06C75, 0x98C379, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xFFFFFF,
];

/// A cell colour as the theme draws it.
pub fn color(value: TermColor, dark: bool) -> Hsla {
    match value {
        TermColor::Rgb([r, g, b]) => hex(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)),
        TermColor::Indexed(index) if index < 16 => {
            let table = if dark { &ANSI_DARK } else { &ANSI_LIGHT };
            hex(table[usize::from(index)])
        }
        TermColor::Indexed(index) if index < 232 => {
            let at = u32::from(index - 16);
            let level = |step: u32| if step == 0 { 0 } else { 55 + step * 40 };
            hex(level(at / 36) << 16 | level((at % 36) / 6) << 8 | level(at % 6))
        }
        TermColor::Indexed(index) => {
            let gray = 8 + 10 * u32::from(index - 232);
            hex(gray << 16 | gray << 8 | gray)
        }
    }
}

fn is_dark(t: &NavakTokens) -> bool {
    t.surface.canvas.l < 0.5
}

fn text_run(
    len: usize,
    style: Option<&TermRun>,
    link: bool,
    t: &NavakTokens,
    dark: bool,
) -> TextRun {
    let mut font: Font = gpui_kit::font(mono_font());
    let plain = TermRun::default();
    let style = style.unwrap_or(&plain);
    let mut fg = style.fg.map_or_else(
        || if link { t.text.accent } else { t.text.primary },
        |c| color(c, dark),
    );
    let mut bg = style.bg.map(|c| color(c, dark));
    if style.inverse {
        let swapped = fg;
        fg = bg.unwrap_or(t.surface.canvas);
        bg = Some(swapped);
    }
    if style.dim {
        fg = fg.opacity(0.6);
    }
    if style.hidden {
        fg = bg.unwrap_or(t.surface.canvas);
    }
    if style.bold {
        font.weight = FontWeight::BOLD;
    }
    if style.italic {
        font.style = FontStyle::Italic;
    }
    TextRun {
        len,
        font,
        color: fg,
        background_color: bg,
        underline: (style.underline || link).then_some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(fg),
            wavy: false,
        }),
        strikethrough: style.strikeout.then_some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(fg),
        }),
    }
}

/// `line` as text and runs: each run of the line in its look, addresses
/// underlined.
pub fn build_row(line: &TermLine, t: &NavakTokens, dark: bool) -> (SharedString, Vec<TextRun>) {
    let text = line_text(line);
    if text.text.is_empty() {
        return (" ".into(), vec![text_run(1, None, false, t, dark)]);
    }
    let found = links::find(&text.text);
    let mut runs = Vec::new();
    for (range, index) in &text.runs {
        let style = index.and_then(|index| line.runs.get(index));
        let mut cuts = vec![range.start, range.end];
        for link in &found {
            for edge in [link.start, link.end] {
                if edge > range.start && edge < range.end {
                    cuts.push(edge);
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for pair in cuts.windows(2) {
            let in_link = found
                .iter()
                .any(|link| link.start <= pair[0] && pair[1] <= link.end);
            runs.push(text_run(pair[1] - pair[0], style, in_link, t, dark));
        }
    }
    (text.text.into(), runs)
}

// --- The panel -------------------------------------------------------------------------

fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    look::quiet(t, text)
}

/// The cell of the code font at the window's zoom.
fn measure_cell(window: &Window, t: &NavakTokens) -> CellSize {
    let size = t.font.code.size.to_pixels(window.rem_size());
    let system = window.text_system();
    let font = system.resolve_font(&gpui_kit::font(mono_font()));
    let width = system
        .advance(font, size, 'M')
        .map_or(f32::from(size) * 0.55, |advance| f32::from(advance.width));
    CellSize {
        width: width.max(1.0),
        height: (f32::from(size) * LINE_FACTOR).ceil().max(1.0),
    }
}

/// The whole panel; an empty element while it is hidden.
pub fn render(
    this: &mut TerminalView,
    window: &mut Window,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    if !this.model.is_open() {
        return div().id("terminal-panel").into_any_element();
    }
    let t = *cx.tokens();
    let cell = measure_cell(window, &t);
    if this.cell != Some(cell) {
        this.cell = Some(cell);
        this.rows.clear();
    }
    let strings: &'static crate::i18n::Strings = this.strings;
    let s = &strings.terminal;
    let body = body(this, &t, cell, window, cx);
    let focused = this.focus_handle.contains_focused(window, cx);
    let (outer, card) = look::frame_wide(&t, "terminal-panel", s.label, MIN_PX, focused);
    let root = v_flex()
        .id("terminal-body")
        .key_context(PANEL_CONTEXT)
        .track_focus(&this.focus_handle);
    let footer = footer(this, &t);
    let panel = this
        .panel_actions(root, cx)
        .flex_1()
        .min_h_0()
        .child(header(this, &t, cx))
        .child(crate::ui::divider(&t))
        .children(notice(this, &t))
        .children(confirmation(this, &t, cx))
        .child(body)
        .children(exited(this, &t, cx))
        .child(footer);
    outer.child(card.child(panel)).into_any_element()
}

fn header(
    this: &TerminalView,
    t: &NavakTokens,
    cx: &mut Context<TerminalView>,
) -> impl IntoElement {
    let strings: &'static crate::i18n::Strings = this.strings;
    let s = &strings.terminal;
    let active = this.model.active_index();
    let has_tab = this.model.active().is_some();
    let ink = look::ink(t);
    let tabs: Vec<_> = this
        .model
        .tabs()
        .iter()
        .enumerate()
        .map(|(index, tab)| {
            let on = index == active;
            let pick = cx.entity();
            let close = cx.entity();
            let exited = tab.exit_code.map(|code| {
                h_flex()
                    .flex_none()
                    .ml(px_rems(6))
                    .gap(px_rems(4))
                    .items_center()
                    .text_size(px_rems(12))
                    .tabular_figures()
                    .text_color(if code == 0 { ink.muted } else { ink.red })
                    .child(look::dot(if code == 0 { ink.faint } else { ink.red }).size(px_rems(5)))
                    .child(code.to_string())
            });
            let tip = s.close_terminal;
            // Tabs give way to each other in a narrow card: the shown one
            // keeps its room, the others shorten their names.
            look::tab(t, ("terminal-tab", index), "", on)
                .flex_shrink(1.)
                .when(on, |tab| tab.flex_shrink_0())
                .min_w(px_rems(52))
                .child(div().min_w_0().truncate().child(format!(
                    "{} {}",
                    index + 1,
                    shell_name(s, tab.shell)
                )))
                .children(exited)
                .when(on && has_tab, |tab| {
                    tab.pr(px_rems(4)).child(
                        div()
                            .id("terminal-close")
                            .flex_none()
                            .ml(px_rems(4))
                            .size(px_rems(18))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(t.radius.md)
                            .cursor_pointer()
                            .hover(|button| button.bg(t.surface.hover))
                            .child(crate::ui::icon(IconName::Close, 12, ink.muted))
                            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                close.update(cx, |this, cx| this.close_terminal(cx));
                            }),
                    )
                })
                .on_click(move |_, window, cx| {
                    pick.update(cx, |this, cx| this.select_tab(index, window, cx));
                })
        })
        .collect();
    let new = cx.entity();
    let hide = cx.entity();
    let new_tip = s.new_terminal;
    look::header_bar()
        .gap(px_rems(8))
        .child(look::header_icon(t, IconName::SquareTerminal))
        .child(look::title(t, s.label).flex_none())
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px_rems(2))
                .items_center()
                .overflow_hidden()
                .children(tabs),
        )
        .child(
            look::header_button(t, "terminal-new", IconName::Plus, move |window, cx| {
                new.update(cx, |this, cx| this.new_terminal(None, window, cx));
            })
            .tooltip(move |window, cx| Tooltip::new(new_tip).build(window, cx)),
        )
        .child(look::panel_key(t, "Ctrl+`"))
        .child(look::close_button(t, "terminal-hide", move |window, cx| {
            hide.update(cx, |this, cx| this.hide(window, cx));
        }))
}

fn notice(this: &TerminalView, t: &NavakTokens) -> Option<impl IntoElement> {
    let notice = this.model.notice()?;
    let tone = match notice {
        Notice::Failed(_) | Notice::Gone => look::Tone::Failure,
        _ => look::Tone::Attention,
    };
    Some(
        div()
            .id("terminal-notice")
            .flex_shrink_0()
            .px(px_rems(10))
            .pt(px_rems(8))
            .child(look::notice(t, tone, notice_text(this.strings, notice))),
    )
}

fn confirmation(
    this: &TerminalView,
    t: &NavakTokens,
    cx: &mut Context<TerminalView>,
) -> Option<impl IntoElement> {
    let strings: &'static crate::i18n::Strings = this.strings;
    let s = &strings.terminal;
    let (text, detail, yes, no, id): (String, Option<String>, &str, &str, &str) =
        if let Some(paste) = this.model.pending_paste() {
            (
                s.paste_confirm.replace("{n}", &paste.lines.to_string()),
                Some(keys::paste_head(&paste.data, PASTE_HEAD_CHARS)),
                s.paste_yes,
                s.paste_no,
                "terminal-paste",
            )
        } else {
            let address = this.model.pending_link()?;
            (
                s.link_confirm.replace("{url}", address),
                None,
                s.link_yes,
                s.link_no,
                "terminal-link",
            )
        };
    let paste = this.model.pending_paste().is_some();
    let accept = cx.entity();
    let reject = cx.entity();
    Some(
        v_flex()
            .id(id)
            .flex_shrink_0()
            .mx(px_rems(10))
            .mt(px_rems(8))
            .px(px_rems(12))
            .py(px_rems(10))
            .gap(px_rems(8))
            .rounded(t.radius.row)
            .border_1()
            .border_color(t.attention.border)
            .bg(t
                .attention
                .text
                .alpha(if t.is_dark() { 0.06 } else { 0.05 }))
            .child(
                h_flex()
                    .gap(px_rems(8))
                    .items_start()
                    .child(
                        div()
                            .pt(px_rems(2))
                            .child(look::mark(IconName::TriangleAlert, t.attention.text)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_role(t.font.body)
                            .text_color(t.text.primary)
                            .child(text),
                    ),
            )
            .children(detail.map(|head| {
                div()
                    .px(px_rems(8))
                    .py(px_rems(5))
                    .rounded(t.radius.md)
                    .bg(t.surface.fill)
                    .font_family(mono_font())
                    .text_size(px_rems(12))
                    .text_color(t.text.secondary)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(head)
            }))
            .child(
                h_flex()
                    .gap(px_rems(8))
                    .child(
                        look::action(
                            t,
                            "terminal-confirm-yes",
                            yes,
                            Some("Enter"),
                            look::ActionKind::Primary,
                            look::Stance {
                                chosen: true,
                                ..look::Stance::default()
                            },
                        )
                        .on_click(move |_, _, cx| {
                            accept.update(cx, |this, cx| {
                                if paste {
                                    this.confirm_paste(cx);
                                } else {
                                    this.open_link(cx);
                                }
                            });
                        }),
                    )
                    .child(
                        look::action(
                            t,
                            "terminal-confirm-no",
                            no,
                            Some("Esc"),
                            look::ActionKind::Quiet,
                            look::Stance::default(),
                        )
                        .on_click(move |_, _, cx| {
                            reject.update(cx, |this, cx| {
                                if paste {
                                    this.cancel_paste(cx);
                                } else {
                                    this.cancel_link(cx);
                                }
                            });
                        }),
                    ),
            ),
    )
}

fn exited(
    this: &TerminalView,
    t: &NavakTokens,
    cx: &mut Context<TerminalView>,
) -> Option<impl IntoElement> {
    let code = this.model.active()?.exit_code?;
    let strings: &'static crate::i18n::Strings = this.strings;
    let s = &strings.terminal;
    let reopen = cx.entity();
    let ink = look::ink(t);
    Some(
        h_flex()
            .id("terminal-exited")
            .flex_shrink_0()
            .gap(px_rems(10))
            .items_center()
            .px(px_rems(look::PAD_PX))
            .py(px_rems(8))
            .border_t_1()
            .border_color(t.border.hairline)
            .child(look::mark(
                if code == 0 {
                    IconName::CircleCheck
                } else {
                    IconName::CircleAlert
                },
                if code == 0 { ink.muted } else { ink.red },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_role(t.font.caption)
                    .text_color(t.text.secondary)
                    .child(s.exited.replace("{code}", &code.to_string())),
            )
            .child(
                look::action(
                    t,
                    "terminal-reopen",
                    s.reopen,
                    None,
                    look::ActionKind::Primary,
                    look::Stance::default(),
                )
                .on_click(move |_, window, cx| {
                    reopen.update(cx, |this, cx| this.reopen(window, cx));
                }),
            ),
    )
}

fn footer(this: &TerminalView, t: &NavakTokens) -> AnyElement {
    let strings: &'static crate::i18n::Strings = this.strings;
    let s = &strings.terminal;
    let text = if this.model.marking() {
        s.marking.to_owned()
    } else if this.copied {
        s.copied.to_owned()
    } else if let Some(tab) = this.model.active()
        && tab.scroll_back > 0
    {
        s.scrolled.replace("{n}", &tab.scroll_back.to_string())
    } else {
        return look::key_bar(t, s.keys, &[]).into_any_element();
    };
    caption(t, text)
        .flex_shrink_0()
        .px(px_rems(look::PAD_PX))
        .py(px_rems(9))
        .border_t_1()
        .border_color(t.border.hairline)
        .text_color(t.text.secondary)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .into_any_element()
}

fn body(
    this: &mut TerminalView,
    t: &NavakTokens,
    cell: CellSize,
    window: &mut Window,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let strings: &'static crate::i18n::Strings = this.strings;
    let s = &strings.terminal;
    let marking = this.model.marking();
    let frame = div()
        .id("terminal-grid")
        .key_context(if marking {
            SELECT_CONTEXT
        } else {
            GRID_CONTEXT
        })
        .track_focus(&this.grid_focus);
    let frame = if marking {
        this.mark_actions(frame, cx)
    } else {
        frame
    };
    let frame = frame
        .flex_1()
        .min_h_0()
        .relative()
        .overflow_hidden()
        .bg(t.card.background);
    if this.model.session().is_none() {
        return frame
            .px(px_rems(look::PAD_PX))
            .py(px_rems(12))
            .child(caption(t, s.no_session))
            .into_any_element();
    }
    let Some(tab) = this.model.active() else {
        return empty(this, t, frame, cx);
    };
    if !tab.screen.is_based() {
        return frame
            .px(px_rems(look::PAD_PX))
            .py(px_rems(12))
            .child(caption(t, s.reading))
            .into_any_element();
    }
    let dark = is_dark(t);
    let focused = this.grid_focus.is_focused(window);
    let visible = tab.visible();
    let history_len = tab.screen.history_len();
    let cols = tab.screen.cols();
    let cursor = tab.screen.cursor();
    let cursor_line = history_len + u64::from(cursor.row);
    let show_cursor = cursor.visible && tab.exit_code.is_none();
    let selection = tab.selection;
    let rows_wanted = usize::from(tab.screen.rows());
    if this.rows.screen.len() != rows_wanted {
        this.rows.screen = vec![None; rows_wanted];
    }
    let mut rows = Vec::with_capacity(rows_wanted);
    for line in visible {
        let (text, runs) = if line < history_len {
            match tab.screen.history_line(line) {
                Some(term_line) => build_row(term_line, t, dark),
                None => ("…".into(), vec![text_run("…".len(), None, false, t, dark)]),
            }
        } else {
            let row = usize::try_from(line - history_len).unwrap_or(usize::MAX);
            let revision = tab.screen.revision(row);
            let cached = this
                .rows
                .screen
                .get(row)
                .and_then(Option::as_ref)
                .filter(|cached| cached.revision == revision && cached.dark == dark);
            match cached {
                Some(cached) => (cached.text.clone(), cached.runs.clone()),
                None => {
                    let built = tab
                        .screen
                        .lines()
                        .get(row)
                        .map(|term_line| build_row(term_line, t, dark))
                        .unwrap_or_else(|| (" ".into(), vec![text_run(1, None, false, t, dark)]));
                    if let Some(slot) = this.rows.screen.get_mut(row) {
                        *slot = Some(CachedRow {
                            revision,
                            dark,
                            text: built.0.clone(),
                            runs: built.1.clone(),
                        });
                    }
                    built
                }
            }
        };
        let picked = selection.and_then(|selection| selection.cols_on(line, cols));
        let mut row = div()
            .relative()
            .h(px(cell.height))
            .w_full()
            .whitespace_nowrap()
            .overflow_hidden();
        if let Some(range) = picked {
            row = row.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(f32::from(range.start) * cell.width))
                    .w(px(f32::from(range.end - range.start) * cell.width))
                    .h(px(cell.height))
                    .bg(t.accent.solid.opacity(0.35)),
            );
        }
        if show_cursor && line == cursor_line {
            let block = div()
                .absolute()
                .top_0()
                .left(px(f32::from(cursor.col) * cell.width))
                .w(px(cell.width))
                .h(px(cell.height));
            row = row.child(if focused {
                block.bg(t.accent.solid.opacity(0.7))
            } else {
                block.border_1().border_color(t.text.secondary)
            });
        }
        rows.push(row.child(StyledText::new(text).with_runs(runs)));
    }
    let view = cx.entity().downgrade();
    let measure = canvas(
        move |bounds, _, cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            view.update(cx, |this, cx| {
                let origin = bounds.origin + point(px(GRID_PAD_PX), px(GRID_PAD_PX));
                this.grid_origin = Some(origin);
                let Some(cell) = this.cell else {
                    return;
                };
                if this.pinned_size {
                    return;
                }
                let width = f32::from(bounds.size.width) - 2.0 * GRID_PAD_PX;
                let height = f32::from(bounds.size.height) - 2.0 * GRID_PAD_PX;
                let cols = (width / cell.width).floor().clamp(1.0, f32::from(u16::MAX)) as u16;
                let rows = (height / cell.height)
                    .floor()
                    .clamp(1.0, f32::from(u16::MAX)) as u16;
                this.set_size(cols, rows, cx);
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    let wheel_height = cell.height;
    frame
        .font_family(mono_font())
        .text_size(t.font.code.size)
        .line_height(px(cell.height))
        .text_color(t.text.primary)
        .child(measure)
        .child(
            v_flex()
                .absolute()
                .top(px(GRID_PAD_PX))
                .left(px(GRID_PAD_PX))
                .right(px(GRID_PAD_PX))
                .children(rows),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                this.mouse_down(event.position, event.modifiers.control, window, cx);
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
            if event.pressed_button == Some(MouseButton::Left) {
                this.mouse_move(event.position, cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _: &MouseUpEvent, _, cx| this.mouse_up(cx)),
        )
        .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
            let delta = event.delta.pixel_delta(px(wheel_height));
            let lines = (f32::from(delta.y) / wheel_height).round() as i64;
            this.wheel(lines, cx);
        }))
        .into_any_element()
}

fn empty(
    this: &TerminalView,
    t: &NavakTokens,
    frame: gpui_kit::Stateful<Div>,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let strings: &'static crate::i18n::Strings = this.strings;
    let s = &strings.terminal;
    if this.model.loading() || !this.model.listed() {
        return frame
            .px(px_rems(look::PAD_PX))
            .py(px_rems(12))
            .child(caption(t, s.loading))
            .into_any_element();
    }
    let open = cx.entity();
    let shells: Vec<_> = this
        .model
        .shells()
        .iter()
        .filter(|shell| **shell != TerminalShell::Other)
        .enumerate()
        .map(|(index, shell)| {
            let shell = *shell;
            let start = cx.entity();
            look::action(
                t,
                ("terminal-shell", index),
                shell_name(s, shell),
                None,
                look::ActionKind::Quiet,
                look::Stance::default(),
            )
            .on_click(move |_, window, cx| {
                start.update(cx, |this, cx| this.new_terminal(Some(shell), window, cx));
            })
        })
        .collect();
    frame
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px(px_rems(look::PAD_PX))
        .child(
            v_flex()
                .max_w(px_rems(360))
                .gap(px_rems(12))
                .items_center()
                .child(crate::ui::icon(IconName::SquareTerminal, 22, t.text.faint))
                .child(
                    div()
                        .text_role(t.font.body)
                        .text_color(t.text.secondary)
                        .text_center()
                        .child(s.empty),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(px_rems(8))
                        .child(
                            look::action(
                                t,
                                "terminal-open",
                                s.open,
                                Some("Ctrl+Shift+T"),
                                look::ActionKind::Primary,
                                look::Stance::default(),
                            )
                            .on_click(move |_, window, cx| {
                                open.update(cx, |this, cx| this.new_terminal(None, window, cx));
                            }),
                        )
                        .children(shells),
                ),
        )
        .into_any_element()
}
