//! The keys section: the window's whole key map, grouped by where each key
//! works, from the same table as the keys screen (`Ctrl+/`). A virtual
//! list: only the rows in view are drawn. `↑↓` in the options walk the
//! rows and keep the one under the cursor in view.

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, IntoElement, ParentElement as _, ScrollStrategy, SharedString,
    Styled as _, UniformListScrollHandle, Window, div, uniform_list,
};

use super::SettingsView;
use super::section::{Section, SectionCx};
use super::strings::SettingsStrings;
use crate::palette_view::keys::{Line, lines};
use crate::theme::{TextRoleStyle as _, px_rems};

/// The keys section.
pub struct Keys {
    lines: Arc<Vec<Line>>,
    scroll: UniformListScrollHandle,
}

impl Keys {
    /// The key map in the language of `strings`.
    pub fn new(strings: &crate::i18n::Strings) -> Self {
        Self {
            lines: Arc::new(lines(strings)),
            scroll: UniformListScrollHandle::new(),
        }
    }
}

impl Section for Keys {
    fn id(&self) -> &'static str {
        "keys"
    }

    fn icon(&self) -> Icon {
        Icon::new(gpui_kit::assets::IconName::Keyboard)
    }

    fn title(&self, s: &SettingsStrings) -> &'static str {
        s.keys
    }

    fn hint(&self, s: &SettingsStrings) -> &'static str {
        s.keys_hint
    }

    fn options(&self, _: &App) -> usize {
        self.lines.len()
    }

    fn activate(&mut self, _: usize, _: &mut Window, _: &mut Context<SettingsView>) {}

    fn cursor_moved(&mut self, option: usize) {
        self.scroll.scroll_to_item(option, ScrollStrategy::Nearest);
    }

    fn scrolls_itself(&self) -> bool {
        true
    }

    fn render(
        &mut self,
        scx: &SectionCx,
        _window: &mut Window,
        _cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let t = *scx.tokens;
        let lines = self.lines.clone();
        let cursor = scx.cursor;
        let altgr = scx.strings.palette.altgr_mark;
        let row_h = px_rems(30);
        uniform_list(
            "settings-keys",
            lines.len(),
            move |range: Range<usize>, _, _| {
                range
                    .filter_map(|index| lines.get(index).map(|line| (index, line.clone())))
                    .map(|(index, line)| {
                        let here = cursor == Some(index);
                        match line {
                            Line::Heading(name) => div()
                                .w_full()
                                .h(row_h)
                                .flex()
                                .items_end()
                                .px(px_rems(12))
                                .pb(px_rems(4))
                                .rounded(t.radius.row)
                                .when(here, |r| r.bg(t.surface.selected))
                                .text_role(t.font.caption)
                                .text_color(t.text.tertiary)
                                .child(SharedString::from(name))
                                .into_any_element(),
                            Line::Key {
                                keys,
                                title,
                                altgr: second,
                            } => h_flex()
                                .w_full()
                                .h(row_h)
                                .items_center()
                                .gap(px_rems(12))
                                .px(px_rems(12))
                                .rounded(t.radius.row)
                                .when(here, |r| r.bg(t.surface.selected))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_role(t.font.body)
                                        .text_color(t.text.primary)
                                        .child(SharedString::from(title)),
                                )
                                .children(second.then(|| {
                                    div()
                                        .flex_none()
                                        .text_role(t.font.caption)
                                        .text_color(t.text.faint)
                                        .child(altgr)
                                }))
                                .child(
                                    h_flex().flex_none().gap(px_rems(3)).children(
                                        caps_of(&keys)
                                            .into_iter()
                                            .map(|cap| crate::ui::key(&t, cap)),
                                    ),
                                )
                                .into_any_element(),
                        }
                    })
                    .collect()
            },
        )
        .track_scroll(&self.scroll)
        .size_full()
        .into_any_element()
    }
}

/// The caps of keys as the key table writes them: `Ctrl+Alt+P` → `Ctrl`,
/// `Alt`, `P`; a chord of two (`Ctrl+K Ctrl+S`) gives the caps of both.
pub fn caps_of(keys: &str) -> Vec<String> {
    let mut caps = Vec::new();
    for chord in keys.split_whitespace() {
        let mut rest = chord;
        while !rest.is_empty() {
            // A `+` right at the start is the key itself (`Ctrl++`).
            let first = rest.chars().next().map_or(0, char::len_utf8);
            let cut = rest[first..].find('+').map(|at| at + first);
            match cut {
                Some(at) => {
                    caps.push(rest[..at].to_owned());
                    rest = &rest[at + 1..];
                }
                None => {
                    caps.push(rest.to_owned());
                    rest = "";
                }
            }
        }
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_split_at_the_plus() {
        assert_eq!(caps_of("Ctrl+Alt+P"), ["Ctrl", "Alt", "P"]);
        assert_eq!(caps_of("Esc"), ["Esc"]);
        assert_eq!(caps_of("Ctrl++"), ["Ctrl", "+"]);
        assert_eq!(caps_of("Ctrl+K Ctrl+S"), ["Ctrl", "K", "Ctrl", "S"]);
    }

    #[test]
    fn every_binding_is_a_row() {
        let strings = crate::i18n::Language::Russian.strings();
        let keys = Keys::new(strings);
        assert!(keys.lines.len() > 20);
        assert!(
            keys.lines
                .iter()
                .any(|line| matches!(line, Line::Heading(_)))
        );
    }
}
