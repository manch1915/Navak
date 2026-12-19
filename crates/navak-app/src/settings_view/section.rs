//! What a section of the settings screen is, and the pieces sections draw
//! with: a group of rows, a row with its label, hint and control, a
//! segmented choice and a switch.
//!
//! A section is one type implementing [`Section`], registered once in
//! [`super::registry::sections`]. The screen draws the section list from
//! the registry, gives the chosen section the right-hand side, and routes
//! the keyboard: the section only says how many options it has, draws
//! them (marking the one under the cursor) and runs one when asked.

use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, Styled as _, Window, div,
};

use super::SettingsView;
use super::strings::SettingsStrings;
use crate::i18n::Strings;
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};

/// What a section draws with.
pub struct SectionCx<'a> {
    /// The window's texts.
    pub strings: &'static Strings,
    /// The roles of the theme on screen.
    pub tokens: &'a NavakTokens,
    /// The option under the keyboard cursor, while the options have the keys.
    pub cursor: Option<usize>,
    /// Viewport to reveal the focused control in after navigating or changing its layout.
    pub reveal: Option<gpui_kit::ScrollHandle>,
}

impl SectionCx<'_> {
    /// Whether option `option` is under the keyboard cursor.
    pub fn focused(&self, option: usize) -> bool {
        self.cursor == Some(option)
    }
}

/// One section of the settings screen. See the module documentation.
pub trait Section {
    /// A stable name: `--settings=<id>` opens the screen here.
    fn id(&self) -> &'static str;
    /// The icon beside its name in the list.
    fn icon(&self) -> Icon;
    /// Its name in the list and its heading.
    fn title(&self, s: &SettingsStrings) -> &'static str;
    /// Optional guidance under the heading.
    fn hint(&self, _: &SettingsStrings) -> &'static str {
        ""
    }
    /// How many options the keyboard can reach, in drawing order.
    fn options(&self, cx: &App) -> usize;
    /// `Enter` or a click on option `option`.
    fn activate(&mut self, option: usize, window: &mut Window, cx: &mut Context<SettingsView>);
    /// The section came on screen: read what it shows, off the interface
    /// thread when that touches the disk or the system.
    fn shown(&mut self, _window: &mut Window, _cx: &mut Context<SettingsView>) {}
    /// The section left the screen: another section was chosen or the
    /// settings closed.
    fn hidden(&mut self, _window: &mut Window, _cx: &mut Context<SettingsView>) {}
    /// Handle Escape inside a section's detail screen and return its triggering option.
    fn escape(&mut self, _cx: &mut Context<SettingsView>) -> Option<usize> {
        None
    }
    /// The keyboard cursor moved to option `option` (to keep it in view).
    fn cursor_moved(&mut self, _option: usize) {}
    /// Whether the section scrolls itself (a virtual list): the screen
    /// gives it the full height instead of a scrolling column.
    fn scrolls_itself(&self) -> bool {
        false
    }
    /// The section's body, under its heading.
    fn render(
        &mut self,
        scx: &SectionCx,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement;
}

/// A group of rows on one card, hairlines between them.
pub fn group(t: &NavakTokens, rows: Vec<AnyElement>) -> Div {
    let last = rows.len().saturating_sub(1);
    v_flex()
        .w_full()
        .rounded(t.radius.card)
        .border_1()
        .border_color(t.card.border)
        .bg(t.surface.raised)
        .shadow(t.shadow.card())
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .w_full()
                .when(index < last, |row| {
                    row.border_b_1().border_color(t.border.hairline)
                })
                .child(row)
        }))
}

/// A row: the label and its hint on the left, `control` on the right.
/// Below `narrow` window widths the control goes under the label.
pub fn row(
    t: &NavakTokens,
    label: impl Into<SharedString>,
    hint: Option<SharedString>,
    control: impl IntoElement,
) -> Div {
    h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px_rems(24))
        .gap_y(px_rems(10))
        .px(px_rems(16))
        .py(px_rems(12))
        .child(
            v_flex()
                .flex_1()
                .min_w(px_rems(200))
                .gap(px_rems(2))
                .child(
                    div()
                        .text_role(t.font.strong)
                        .text_color(t.text.primary)
                        .child(label.into()),
                )
                .children(hint.map(|hint| {
                    div()
                        .text_role(t.font.caption)
                        .text_color(t.text.tertiary)
                        .child(hint)
                })),
        )
        .child(div().flex_none().child(control))
}

/// The track of a segmented choice.
pub fn segments(t: &NavakTokens) -> Div {
    h_flex()
        .flex_none()
        .flex_wrap()
        .gap(px_rems(2))
        .p(px_rems(2))
        .rounded(t.radius.md)
        .bg(t.surface.well)
        .border_1()
        .border_color(t.border.hairline)
}

/// One segment of a segmented choice: `on` for the chosen one, `focused`
/// under the keyboard cursor. A leading `dot` shows a colour (an accent).
pub fn segment(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    dot: Option<Hsla>,
    on: bool,
    focused: bool,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px_rems(26))
        .px(px_rems(10))
        .gap(px_rems(6))
        .items_center()
        .rounded(t.radius.icon)
        .border_1()
        .cursor_pointer()
        .text_role(t.font.body)
        .when(on, |s| {
            s.bg(t.surface.raised)
                .border_color(t.border.strong)
                .text_color(t.text.primary)
                .shadow(t.shadow.card())
        })
        .when(!on, |s| {
            s.border_color(gpui_kit::transparent_black())
                .text_color(t.text.secondary)
                .hover(|s| s.bg(t.surface.hover).text_color(t.text.primary))
        })
        .when(focused, |s| s.border_color(t.border.focus))
        .children(dot.map(|color| div().flex_none().size(px_rems(10)).rounded_full().bg(color)))
        .child(label.into())
}

/// A switch with its state in words beside it.
pub fn switch(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    on: bool,
    words: impl Into<SharedString>,
    enabled: bool,
    focused: bool,
) -> Stateful<Div> {
    let track = if on { t.accent.solid } else { t.border.strong };
    h_flex()
        .id(id)
        .gap(px_rems(10))
        .items_center()
        .px(px_rems(4))
        .py(px_rems(2))
        .rounded(t.radius.icon)
        .border_1()
        .border_color(if focused {
            t.border.focus
        } else {
            gpui_kit::transparent_black()
        })
        .when(enabled, |s| s.cursor_pointer())
        .when(!enabled, |s| s.opacity(0.55))
        .child(
            div()
                .text_role(t.font.body)
                .text_color(t.text.secondary)
                .child(words.into()),
        )
        .child(
            h_flex()
                .flex_none()
                .w(px_rems(32))
                .h(px_rems(18))
                .p(px_rems(2))
                .rounded_full()
                .bg(track)
                .when(on, |s| s.justify_end())
                .child(div().size(px_rems(14)).rounded_full().bg(if on {
                    t.accent.on_solid
                } else {
                    t.surface.raised
                })),
        )
}

/// A button of a row, with the focus ring of the keyboard cursor.
pub fn row_button(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    kind: crate::ui::ButtonKind,
    label: impl Into<SharedString>,
    focused: bool,
) -> Stateful<Div> {
    crate::ui::button(t, kind, label)
        .id(id)
        .cursor_pointer()
        .when(focused, |b| b.border_2().border_color(t.border.focus))
}
