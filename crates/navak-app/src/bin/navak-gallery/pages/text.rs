//! The type scale of the active density: every text role with its numbers,
//! digits and the rows text sits in, Latin and Cyrillic side by side.

use gpui_kit::component::button::Button;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AnyElement, App, IntoElement, ParentElement as _, Styled as _, Window, div};
use navak_app::theme::{TextRole, TextRoleStyle as _, px_rems};

use super::common::{note, px_at_reference, section};
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "text",
    title: |strings| strings.page_text,
    render,
};

/// "13/18 · 400 · Segoe UI": size, line, weight and family at 100 %.
pub(crate) fn role_spec(role: TextRole) -> String {
    format!(
        "{}/{} · {} · {}",
        px_at_reference(role.size),
        px_at_reference(role.line_height),
        role.weight.0,
        role.family
    )
}

fn render(ctx: &PageContext<'_>, _window: &mut Window, _cx: &mut App) -> AnyElement {
    let tokens = ctx.tokens;
    let strings = ctx.strings;
    let font = tokens.font;
    let space = tokens.space;

    // A fixed lane for the role names keeps every sample on one spine.
    let label_lane = px_rems(176);
    let roles = font
        .roles()
        .into_iter()
        .zip(strings.text_roles)
        .map(|((_, role), name)| {
            let sample = if role == font.code {
                strings.text_code_sample
            } else {
                strings.text_ui_sample
            };
            // Top, not baseline: a wrapped sample would pull the name down
            // to its last line.
            h_flex()
                .gap(space.lg)
                .items_start()
                .child(
                    v_flex()
                        .w(label_lane)
                        .flex_shrink_0()
                        .child(div().text_role(font.caption).child(name))
                        .child(note(tokens, role_spec(role))),
                )
                // The sample takes what is left of the row and wraps there:
                // at 150 % the title line is wider than the page.
                .child(div().flex_1().min_w_0().text_role(role).child(sample))
        });

    let digits = |label: &'static str, tabular: bool| {
        v_flex()
            .gap(space.xs)
            .items_end()
            .child(note(tokens, label))
            .children(["1 111", "8 888", "10:47"].map(|number| {
                div()
                    .text_role(font.strong)
                    .when(tabular, |this| this.tabular_figures())
                    .child(number)
            }))
    };

    let session_row = v_flex()
        .h(tokens.size.session_row)
        .justify_center()
        .gap(space.xs)
        .px(space.md)
        .rounded(tokens.radius.md)
        .bg(tokens.surface.hover)
        .child(div().text_role(font.strong).child(strings.text_session_title))
        .child(note(tokens, strings.text_session_preview));
    let row = h_flex()
        .h(tokens.size.row)
        .items_center()
        .px(space.md)
        .rounded(tokens.radius.md)
        .border_1()
        .border_color(tokens.border.hairline)
        .text_role(font.body)
        .child(strings.text_row);

    v_flex()
        .gap(space.xxl)
        .child(v_flex().gap(space.md).children(roles))
        .child(section(
            tokens,
            strings.text_digits,
            h_flex()
                .gap(space.xxl)
                .child(digits(strings.text_proportional, false))
                .child(digits(strings.text_tabular, true)),
        ))
        .child(section(
            tokens,
            strings.text_rows,
            h_flex()
                .gap(space.lg)
                .items_center()
                .flex_wrap()
                .child(div().w(px_rems(320)).child(row))
                .child(div().w(px_rems(320)).child(session_row))
                .child(
                    Button::new("text-button")
                        .label(strings.text_button)
                        .with_size(tokens.control),
                ),
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_app::theme::Typography;

    #[test]
    fn role_spec_shows_whole_pixels() {
        let spec = role_spec(Typography::for_base(13).body);
        assert!(spec.starts_with("13/19 · 400"), "{spec}");
    }
}
