//! Small shared pieces of the window in the look of direction 0.3
//! (`docs/design/tokens-0.3.md`): buttons, the field frame, key caps, the
//! project and agent marks, cards, dividers, counters, bars, pills and the
//! empty state.
//!
//! Every piece is a plain styled element built from the active roles; the
//! caller adds an id, handlers and children. Nothing here holds state.

pub mod strings;
pub mod title_bar;

use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Div, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Rems,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, rems, rgb,
};

use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};

/// Height of a button and of the search field.
pub const BUTTON_PX: u16 = 32;
/// Side of a square icon button and of a title bar toggle.
pub const ICON_BUTTON_PX: u16 = 28;
/// Height of a key cap.
pub const KEY_PX: u16 = 17;
/// Width and height of a project mark.
pub const PROJECT_MARK_PX: (u16, u16) = (19, 15);
/// Height of a pill.
pub const PILL_PX: u16 = 26;
/// Height of an unread counter.
pub const COUNTER_PX: u16 = 15;

/// A fractional pixel size at 100 % as rems, for the few text sizes of the
/// design that fall between whole pixels (10.5, 12.5, 13.5).
pub fn half_px(px: f32) -> Rems {
    rems(px / crate::theme::REFERENCE_REM_PX)
}

/// An icon `size_px` across in `color`.
pub fn icon(name: impl Into<Icon>, size_px: u16, color: Hsla) -> Icon {
    name.into().size(px_rems(size_px)).text_color(color)
}

/// An inline figure with its full description on hover and for assistive
/// technology. Without a compact value, the description stays visible.
pub(crate) fn figure(
    mark: gpui_kit::assets::IconName,
    label: impl Into<SharedString>,
    compact: Option<String>,
    color: Hsla,
) -> impl IntoElement {
    let label = label.into();
    let visible = compact.map_or_else(|| label.clone(), SharedString::from);
    h_flex()
        .id(mark.path())
        .role(gpui_kit::Role::Label)
        .aria_value(label.clone())
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
        })
        .flex_none()
        .gap(px_rems(5))
        .items_center()
        .text_color(color)
        .child(icon(mark, 14, color))
        .child(visible)
}

/// How much a button says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// The one action of a place: blue fill.
    Primary,
    /// Another action beside it: the canvas with a line.
    Secondary,
    /// A quiet action: no fill until the pointer is over it.
    Ghost,
}

/// A button frame with `label`; the caller adds the id and the handler.
pub fn button(t: &NavakTokens, kind: ButtonKind, label: impl Into<SharedString>) -> Div {
    let base = h_flex()
        .flex_none()
        .h(px_rems(BUTTON_PX))
        .px(px_rems(12))
        .gap(px_rems(8))
        .items_center()
        .justify_center()
        .rounded(px_rems(9))
        .text_role(t.font.strong)
        .child(label.into());
    match kind {
        ButtonKind::Primary => base
            .bg(t.accent.solid)
            .text_color(t.accent.on_solid)
            .hover(|b| b.bg(t.accent.solid_hover)),
        ButtonKind::Secondary => base
            .bg(t.surface.canvas)
            .border_1()
            .border_color(t.border.strong)
            .text_color(t.text.primary)
            .hover(|b| b.bg(t.surface.hover)),
        ButtonKind::Ghost => base
            .text_color(t.text.primary)
            .hover(|b| b.bg(t.surface.hover)),
    }
}

/// A square button holding one icon, `on` for a toggle that is on.
pub fn icon_button(t: &NavakTokens, name: impl Into<Icon>, on: bool) -> Div {
    div()
        .flex_none()
        .size(px_rems(ICON_BUTTON_PX))
        .rounded(t.radius.icon)
        .flex()
        .items_center()
        .justify_center()
        .when(on, |b| b.bg(t.surface.fill))
        .when(!on, |b| b.hover(|b| b.bg(t.surface.hover)))
        .child(icon(
            name,
            15,
            if on { t.text.primary } else { t.text.tertiary },
        ))
}

/// The frame of a text field: the well with a strong line.
pub fn field(t: &NavakTokens) -> Div {
    h_flex()
        .h(px_rems(BUTTON_PX))
        .px(px_rems(10))
        .gap(px_rems(9))
        .items_center()
        .rounded(t.radius.md)
        .bg(t.surface.well)
        .border_1()
        .border_color(t.border.strong)
        .text_role(t.font.body)
        .text_color(t.text.primary)
}

/// A key cap such as `Ctrl K`, quiet on any surface.
pub fn key(t: &NavakTokens, label: impl Into<SharedString>) -> Div {
    key_in(t.text.faint, t.border.strong, label)
}

/// A key cap on the blue fill of a selected answer.
pub fn key_on_solid(t: &NavakTokens, label: impl Into<SharedString>) -> Div {
    key_in(
        t.accent.on_solid.alpha(0.85),
        t.accent.on_solid.alpha(0.4),
        label,
    )
}

fn key_in(color: Hsla, border: Hsla, label: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .h(px_rems(KEY_PX))
        .px(px_rems(5))
        .rounded(px_rems(4))
        .border_1()
        .border_color(border)
        .text_size(half_px(10.5))
        .line_height(px_rems(15))
        .text_color(color)
        .child(label.into())
}

/// The hues of project marks, taken in turn.
pub const PROJECT_HUES: [u32; 6] = [0xf0609e, 0x3fa7f5, 0xf28a3c, 0x2fbf8f, 0xa78bfa, 0x9ca3af];

/// The hue of the project named `name`: the same project keeps its colour
/// on every screen and across starts (FNV-1a of the name). The last hue,
/// grey, is left out: next to the grey of a quiet mark it would read as
/// "not in front".
pub fn project_hue(name: &str) -> usize {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash as usize % (PROJECT_HUES.len() - 1)
}

/// The letter colour of the mark of hue `index`: the hue, darker on white.
pub fn project_color(t: &NavakTokens, index: usize) -> Hsla {
    let mut color: Hsla = rgb(PROJECT_HUES[index % PROJECT_HUES.len()]).into();
    if !t.is_dark() {
        color.l *= 0.78;
    }
    color
}

/// Up to two capitals of `name`: the first letters of its parts split at
/// `-`, `_`, `.` and spaces, or its first two letters when it has one part.
pub fn project_letters(name: &str) -> String {
    let parts: Vec<&str> = name
        .split(['-', '_', '.', ' '])
        .filter(|part| !part.is_empty())
        .collect();
    let letters: String = if parts.len() >= 2 {
        parts
            .iter()
            .filter_map(|part| part.chars().next())
            .collect()
    } else {
        parts
            .first()
            .map(|part| part.chars().filter(|c| c.is_alphanumeric()).collect())
            .unwrap_or_default()
    };
    letters
        .chars()
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// Two letters of a project on a plate of its colour; `quiet` greys it for
/// a project that is not in front.
pub fn project_mark(t: &NavakTokens, name: &str, quiet: bool) -> Div {
    let color = if quiet {
        t.text.tertiary
    } else {
        project_color(t, project_hue(name))
    };
    mark_in(t, name, color)
}

/// Two letters of a project on a plate of hue `hue` of [`PROJECT_HUES`],
/// for a mark that must match one drawn elsewhere in that hue.
pub fn project_mark_in(t: &NavakTokens, name: &str, hue: usize) -> Div {
    mark_in(t, name, project_color(t, hue))
}

fn mark_in(t: &NavakTokens, name: &str, color: Hsla) -> Div {
    let (w, h) = PROJECT_MARK_PX;
    div()
        .flex_none()
        .w(px_rems(w))
        .h(px_rems(h))
        .rounded(t.radius.sm)
        .bg(color.alpha(if t.is_dark() { 0.16 } else { 0.13 }))
        .flex()
        .items_center()
        .justify_center()
        .text_size(half_px(8.5))
        .line_height(px_rems(h))
        .font_weight(FontWeight::BOLD)
        .text_color(color)
        .child(project_letters(name))
}

/// A floating card: the side tone, a strong line, the card radius and, in
/// the light theme, a soft shadow.
pub fn card(t: &NavakTokens) -> Div {
    v_flex()
        .bg(t.surface.raised)
        .border_1()
        .border_color(t.card.border)
        .rounded(t.radius.card)
        .py(px_rems(6))
        .shadow(t.shadow.card())
}

/// A hairline across its parent.
pub fn divider(t: &NavakTokens) -> Div {
    div()
        .flex_none()
        .h(t.stroke.hairline)
        .w_full()
        .bg(t.border.hairline)
}

/// A vertical hairline `height_px` tall, between groups of a toolbar.
pub fn vertical_divider(t: &NavakTokens, height_px: u16) -> Div {
    div()
        .flex_none()
        .w(t.stroke.hairline)
        .h(px_rems(height_px))
        .bg(t.border.strong)
}

/// An unread count on a small plate; nothing to draw for zero is the
/// caller's choice.
pub fn counter(t: &NavakTokens, count: usize) -> Div {
    div()
        .flex_none()
        .h(px_rems(COUNTER_PX))
        .min_w(px_rems(COUNTER_PX))
        .px(px_rems(5))
        .rounded(t.radius.md)
        .bg(t.border.strong)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px_rems(10))
        .line_height(px_rems(15))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text.primary)
        .tabular_figures()
        .child(count.to_string())
}

/// The part of a bar to fill: `share` clamped to 0..=1; anything not a
/// number is empty.
pub fn bar_share(share: f32) -> f32 {
    if share.is_nan() {
        0.
    } else {
        share.clamp(0., 1.)
    }
}

/// A progress bar `height_px` tall filled to `share` in `color`, on a
/// hairline track.
pub fn progress(t: &NavakTokens, share: f32, height_px: u16, color: Hsla) -> Div {
    let radius = px_rems(if height_px >= 6 { 3 } else { 2 });
    div()
        .w_full()
        .h(px_rems(height_px))
        .rounded(radius)
        .bg(t.border.hairline)
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(gpui_kit::relative(bar_share(share)))
                .rounded(radius)
                .bg(color),
        )
}

/// A pill such as "To the start of the session 14:02": text and a quieter
/// note on the side tone.
pub fn pill(t: &NavakTokens, label: impl Into<SharedString>, note: Option<SharedString>) -> Div {
    h_flex()
        .flex_none()
        .h(px_rems(PILL_PX))
        .px(px_rems(12))
        .gap(px_rems(6))
        .items_center()
        .rounded(px_rems(13))
        .bg(t.surface.panel)
        .border_1()
        .border_color(t.border.strong)
        .text_role(t.font.caption)
        .text_color(t.text.secondary)
        .shadow(t.shadow.card())
        .child(label.into())
        .children(note.map(|note| div().text_color(t.text.faint).child(note)))
}

/// An empty place: an icon, a title and a hint under it, centred.
pub fn empty_state(
    t: &NavakTokens,
    name: IconName,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
) -> impl IntoElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px_rems(8))
        .child(
            div()
                .size(px_rems(40))
                .rounded(t.radius.row)
                .border_1()
                .border_color(t.border.strong)
                .bg(t.surface.panel)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(name, 18, t.text.tertiary)),
        )
        .child(
            div()
                .mt(px_rems(4))
                .text_role(t.font.strong)
                .text_color(t.text.primary)
                .child(title.into()),
        )
        .child(
            div()
                .max_w(px_rems(320))
                .text_center()
                .text_role(t.font.caption)
                .text_color(t.text.tertiary)
                .child(hint.into()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_letters_take_the_parts_or_the_first_two() {
        assert_eq!(project_letters("navak-app"), "NA");
        assert_eq!(project_letters("harbor_api_core"), "HA");
        assert_eq!(project_letters("kelp"), "KE");
        assert_eq!(project_letters("x"), "X");
        assert_eq!(project_letters(""), "");
        assert_eq!(project_letters("--"), "");
        assert_eq!(project_letters("прилив"), "ПР");
    }

    #[test]
    fn project_hues_go_round() {
        let themes = match crate::theme::embedded_themes() {
            Ok(themes) => themes,
            Err(error) => panic!("{error}"),
        };
        let dark = themes.dark.tokens;
        assert_eq!(project_color(&dark, 0), project_color(&dark, 6));
        assert_ne!(project_color(&dark, 0), project_color(&dark, 1));
        // Darker letters on white.
        let light = themes.light.tokens;
        assert!(project_color(&light, 2).l < project_color(&dark, 2).l);
        // A name keeps its hue.
        assert_eq!(project_hue("navak"), project_hue("navak"));
        // Never the grey of a quiet mark.
        for name in [
            "navak",
            "kelp-docs",
            "harbor-api",
            "reef-bot",
            "tide-web",
            "a",
            "",
        ] {
            assert!(project_hue(name) < PROJECT_HUES.len() - 1, "{name}");
        }
    }

    #[test]
    fn a_bar_never_fills_past_its_ends() {
        assert_eq!(bar_share(-0.5), 0.);
        assert_eq!(bar_share(0.62), 0.62);
        assert_eq!(bar_share(3.), 1.);
        assert_eq!(bar_share(f32::NAN), 0.);
    }
}
