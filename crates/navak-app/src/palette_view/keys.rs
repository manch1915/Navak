//! The keys screen (`Ctrl+/`): the window's key map grouped by where it
//! works, from the same table as `docs/KEYS.md`
//! ([`crate::commands::keymap::rows`]). A virtual list: only the rows in
//! view are drawn.

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, FocusHandle, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    UniformListScrollHandle, WeakEntity, Window, div, uniform_list,
};

use super::PaletteView;
use crate::commands::keymap::{all_bindings, context_name, rows};
use crate::commands::{CloseKeys, KEYS_CONTEXT, KeysNext, KeysPrevious, text_of};
use crate::i18n::Strings;
use crate::theme::{ActiveTokens as _, TextRoleStyle as _, px_rems};

const WIDTH_PX: u16 = 640;
/// Padding at the screen's sides.
const PAD_PX: u16 = 16;
/// Width of the key caps' column.
const KEYS_PX: u16 = 132;
/// Rows in view at once.
const VISIBLE_ROWS: usize = 18;

/// A line of the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// Where the keys below work.
    Heading(String),
    /// Keys, what they do, and whether they have a second path (AltGr).
    Key {
        /// The keys.
        keys: String,
        /// What they do.
        title: String,
        /// `Ctrl+Alt+…`.
        altgr: bool,
    },
}

/// The screen's lines in the language of `strings`.
pub fn lines(strings: &Strings) -> Vec<Line> {
    let mut out = Vec::new();
    let mut context: Option<String> = None;
    for row in rows(&all_bindings()) {
        if context.as_deref() != Some(row.context.as_str()) {
            out.push(Line::Heading(context_name(strings, &row.context)));
            context = Some(row.context.clone());
        }
        let (title, _) = text_of(strings, row.action);
        out.push(Line::Key {
            keys: row.keys,
            title: title.to_owned(),
            altgr: row.altgr,
        });
    }
    out
}

/// The top line after a step up or `down` in a list of `len` lines.
pub fn next_top(top: usize, len: usize, down: bool) -> usize {
    let last = len.saturating_sub(VISIBLE_ROWS);
    if down {
        (top + 1).min(last)
    } else {
        top.saturating_sub(1)
    }
}

/// State of the screen, kept by the palette's view.
pub struct KeysScreen {
    open: bool,
    focus: FocusHandle,
    back: Option<FocusHandle>,
    lines: Arc<Vec<Line>>,
    scroll: UniformListScrollHandle,
    top: usize,
}

impl KeysScreen {
    /// A closed screen.
    pub fn new(focus: FocusHandle) -> Self {
        Self {
            open: false,
            focus,
            back: None,
            lines: Arc::default(),
            scroll: UniformListScrollHandle::new(),
            top: 0,
        }
    }

    /// Whether it shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether it holds focus.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.open && self.focus.is_focused(window)
    }

    /// How many lines it shows.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Shows it and takes focus; `back` gets focus when it closes.
    pub fn open(
        &mut self,
        strings: &Strings,
        back: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.open = true;
        self.back = back;
        self.lines = Arc::new(lines(strings));
        self.top = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        window.focus(&self.focus, cx);
    }

    /// Hides it; returns where focus goes back.
    pub fn close(&mut self) -> Option<FocusHandle> {
        if !self.open {
            return None;
        }
        self.open = false;
        self.back.take()
    }

    fn step(&mut self, down: bool) {
        self.top = next_top(self.top, self.lines.len(), down);
        self.scroll.scroll_to_item(self.top, ScrollStrategy::Top);
    }

    /// The screen as a layer over the window.
    pub fn render(
        &mut self,
        strings: &'static Strings,
        palette: WeakEntity<PaletteView>,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let tokens = *cx.tokens();
        let s = &strings.palette;
        let row_h = tokens.size.row;
        let lines = self.lines.clone();
        let count = lines.len();
        let altgr_mark = s.altgr_mark;
        let list = uniform_list(
            "keys-screen-rows",
            count,
            move |range: Range<usize>, _, _| {
                range
                    .filter_map(|index| lines.get(index).cloned())
                    .map(|line| match line {
                        Line::Heading(name) => div()
                            .w_full()
                            .h(row_h)
                            .flex()
                            .items_end()
                            .px(px_rems(PAD_PX))
                            .pb(px_rems(4))
                            .text_role(tokens.font.caption)
                            .font_weight(crate::theme::fonts::EMPHASIS)
                            .text_color(tokens.text.tertiary)
                            .child(SharedString::from(name))
                            .into_any_element(),
                        Line::Key { keys, title, altgr } => h_flex()
                            .w_full()
                            .h(row_h)
                            .items_center()
                            .gap(px_rems(12))
                            .px(px_rems(PAD_PX))
                            .child(
                                h_flex()
                                    .w(px_rems(KEYS_PX))
                                    .flex_shrink_0()
                                    .gap(px_rems(4))
                                    .items_center()
                                    .children(keys.split(' ').filter(|k| !k.is_empty()).map(
                                        |stroke| {
                                            crate::ui::key(
                                                &tokens,
                                                crate::panel_frame::key_caption(stroke),
                                            )
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_role(tokens.font.body)
                                    .text_color(tokens.text.secondary)
                                    .child(SharedString::from(title)),
                            )
                            .children(altgr.then(|| {
                                div()
                                    .flex_shrink_0()
                                    .text_role(tokens.font.caption)
                                    .text_color(tokens.text.faint)
                                    .child(altgr_mark)
                            }))
                            .into_any_element(),
                    })
                    .collect()
            },
        )
        .track_scroll(&self.scroll)
        .w_full()
        .h(row_h * (count.min(VISIBLE_ROWS) as f32));
        let close = palette.clone();
        let close_click = palette.clone();
        let close_button = palette.clone();
        let previous = palette.clone();
        let next = palette;
        div()
            .id("keys-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px_rems(56))
            .bg(gpui_kit::hsla(
                0.,
                0.,
                0.,
                if tokens.is_dark() { 0.35 } else { 0.12 },
            ))
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                let _ = close_click.update(cx, |this, cx| this.close_keys(window, cx));
            })
            .child(
                v_flex()
                    .id("keys-screen")
                    .key_context(KEYS_CONTEXT)
                    .track_focus(&self.focus)
                    .on_action(move |_: &CloseKeys, window, cx| {
                        let _ = close.update(cx, |this, cx| this.close_keys(window, cx));
                    })
                    .on_action(move |_: &KeysPrevious, _, cx| {
                        let _ = previous.update(cx, |this, cx| {
                            this.keys.step(false);
                            cx.notify();
                        });
                    })
                    .on_action(move |_: &KeysNext, _, cx| {
                        let _ = next.update(cx, |this, cx| {
                            this.keys.step(true);
                            cx.notify();
                        });
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px_rems(WIDTH_PX))
                    .max_w(gpui_kit::relative(0.9))
                    .overflow_hidden()
                    .rounded(tokens.radius.card)
                    .bg(tokens.card.background)
                    .border_1()
                    .border_color(tokens.border.strong)
                    .shadow(super::palette_shadow(&tokens))
                    .child(
                        h_flex()
                            .h(px_rems(crate::panel_frame::HEADER_PX))
                            .pl(px_rems(PAD_PX))
                            .pr(px_rems(8))
                            .gap(px_rems(10))
                            .items_center()
                            .border_b_1()
                            .border_color(tokens.border.hairline)
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(crate::ui::half_px(13.5))
                                    .font_weight(crate::theme::fonts::EMPHASIS)
                                    .text_color(tokens.text.primary)
                                    .child(s.keys_title),
                            )
                            .child(crate::ui::key(&tokens, "Ctrl /"))
                            .child(
                                crate::ui::icon_button(&tokens, IconName::Close, false)
                                    .id("keys-close")
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        let _ = close_button
                                            .update(cx, |this, cx| this.close_keys(window, cx));
                                    }),
                            ),
                    )
                    .child(div().py(px_rems(4)).child(list))
                    .child(crate::panel_frame::key_bar(&tokens, s.keys_footer, &[])),
            )
            .into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn the_screen_shows_every_binding_under_its_place() {
        for language in [Language::English, Language::Russian] {
            let strings = language.strings();
            let lines = lines(strings);
            let keys = lines
                .iter()
                .filter(|line| matches!(line, Line::Key { .. }))
                .count();
            assert_eq!(keys, all_bindings().len());
            assert!(matches!(lines[0], Line::Heading(_)));
            assert!(lines.iter().all(|line| match line {
                Line::Heading(name) => !name.is_empty(),
                Line::Key { title, keys, .. } => !title.is_empty() && !keys.is_empty(),
            }));
            assert!(
                lines
                    .iter()
                    .any(|line| matches!(line, Line::Key { altgr: true, .. })),
                "Ctrl+Alt keys are marked"
            );
        }
    }

    #[test]
    fn scrolling_stays_inside_the_list() {
        let len = VISIBLE_ROWS + 3;
        assert_eq!(next_top(0, len, false), 0);
        let mut top = 0;
        for _ in 0..10 {
            top = next_top(top, len, true);
        }
        assert_eq!(top, 3);
        assert_eq!(next_top(0, 4, true), 0, "a short list does not scroll");
    }
}
