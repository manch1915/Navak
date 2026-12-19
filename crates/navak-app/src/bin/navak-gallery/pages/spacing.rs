//! Spacing steps, corner radii and the heights of repeated elements in the
//! active density, each with its number at 100 %.

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, IntoElement, ParentElement as _, Pixels, Rems, Styled as _, Window, div,
};
use navak_app::theme::px_rems;

use super::common::{note, px_at_reference, section};
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "spacing",
    title: |strings| strings.page_spacing,
    render,
};

const STEP_NAMES: [&str; 7] = ["xxs", "xs", "sm", "md", "lg", "xl", "xxl"];

fn render(ctx: &PageContext<'_>, _window: &mut Window, _cx: &mut App) -> AnyElement {
    let tokens = ctx.tokens;
    let strings = ctx.strings;
    let space = tokens.space;
    let ink = tokens.text.secondary;

    let steps = h_flex().gap(space.xl).items_end().children(
        space
            .steps()
            .into_iter()
            .zip(STEP_NAMES)
            .map(|(step, name)| {
                v_flex()
                    .gap(space.xs)
                    .items_center()
                    .child(div().size(step).bg(ink))
                    .child(note(tokens, name))
                    .child(note(tokens, format!("{}", px_at_reference(step))))
            }),
    );

    let radius = |name: &'static str, value: Pixels, shown: String| {
        v_flex()
            .gap(space.xs)
            .items_center()
            .child(
                div()
                    .size(px_rems(48))
                    .rounded(value)
                    .border_1()
                    .border_color(tokens.border.control)
                    .bg(tokens.surface.raised),
            )
            .child(note(tokens, name))
            .child(note(tokens, shown))
    };
    let r = tokens.radius;
    let radii = h_flex()
        .gap(space.xl)
        .child(radius("sm", r.sm, format!("{}", r.sm.as_f32())))
        .child(radius("md", r.md, format!("{}", r.md.as_f32())))
        .child(radius("lg", r.lg, format!("{}", r.lg.as_f32())))
        .child(radius("xl", r.xl, format!("{}", r.xl.as_f32())))
        .child(radius("full", r.full, "∞".to_owned()));

    let size = tokens.size;
    let height = |name: &'static str, value: Rems| {
        h_flex()
            .gap(space.lg)
            .items_center()
            .child(div().w(px_rems(160)).flex_shrink_0().child(note(tokens, name)))
            .child(
                div()
                    .w(px_rems(240))
                    .h(value)
                    .rounded(tokens.radius.sm)
                    .bg(tokens.surface.hover)
                    .border_1()
                    .border_color(tokens.border.hairline),
            )
            .child(note(tokens, format!("{}", px_at_reference(value))))
    };
    let [row, session_row, status_bar, status_dot] = strings.height_names;
    let heights = v_flex()
        .gap(space.md)
        .child(height(row, size.row))
        .child(height(session_row, size.session_row))
        .child(height(status_bar, size.status_bar))
        .child(height(status_dot, size.status_dot));

    v_flex()
        .gap(space.xxl)
        .child(section(tokens, strings.spacing_steps, steps))
        .child(section(tokens, strings.spacing_radii, radii))
        .child(section(tokens, strings.spacing_heights, heights))
        .into_any_element()
}
