//! The four session states as a label and as a row of the session list, in
//! every density and in a narrow side panel. With grayscale on, this page
//! is the check that shape alone tells them apart.

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, Rems, SharedString,
    Styled as _, Window, div,
};
use navak_app::session_status::{self, SessionStatus};
use navak_app::theme::{Density, NavakTokens, TextRoleStyle as _, px_rems};

use super::common::{note, section};
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "states",
    title: |strings| strings.page_states,
    render,
};

/// Width of the session list when the window is narrow.
const NARROW_PANEL_PX: u16 = 240;

fn list_row(
    ctx: &PageContext<'_>,
    tokens: &NavakTokens,
    id: SharedString,
    title: &'static str,
    index: usize,
    status: SessionStatus,
    narrow: bool,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .h(tokens.size.session_row)
        .px(tokens.space.md)
        .gap(tokens.space.sm)
        .items_center()
        .rounded(tokens.radius.md)
        .hover(|this| this.bg(tokens.surface.hover))
        .child(session_status::glyph(status, status.colors(tokens).icon))
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .gap(tokens.space.xxs)
                .child(div().text_role(tokens.font.strong).truncate().child(title))
                .child(note(tokens, ctx.strings.states_previews[index]).truncate()),
        )
        // In a narrow panel the title needs the room more: the glyph already
        // names the state, the label only repeats it.
        .when(!narrow, |row| {
            row.child(note(tokens, status.label(ctx.app_strings)).flex_shrink_0())
        })
}

/// A session list panel of `width` with the four states, in `tokens`.
fn panel(
    ctx: &PageContext<'_>,
    tokens: &NavakTokens,
    key: &str,
    width: Rems,
    long_titles: bool,
) -> impl IntoElement {
    v_flex()
        .w(width)
        .flex_shrink_0()
        .p(tokens.space.sm)
        .gap(tokens.space.xxs)
        .rounded(tokens.radius.lg)
        .bg(tokens.surface.panel)
        .border_1()
        .border_color(tokens.border.hairline)
        .children(
            SessionStatus::ALL
                .into_iter()
                .enumerate()
                .map(|(index, status)| {
                    // The narrow panel shows what happens to a title that
                    // does not fit: it ends in an ellipsis, the state stays.
                    let title = if long_titles && status == SessionStatus::Working {
                        ctx.strings.states_long_title
                    } else {
                        ctx.strings.states_titles[index]
                    };
                    let id = SharedString::from(format!("{key}-{}", status.key()));
                    list_row(ctx, tokens, id, title, index, status, long_titles)
                }),
        )
}

fn render(ctx: &PageContext<'_>, _window: &mut Window, _cx: &mut App) -> AnyElement {
    let tokens = ctx.tokens;
    let badges = h_flex()
        .gap(tokens.space.lg)
        .flex_wrap()
        .children(
            SessionStatus::ALL
                .map(|status| session_status::badge(status, ctx.app_strings, tokens)),
        );
    let densities = h_flex()
        .gap(tokens.space.xl)
        .items_start()
        .flex_wrap()
        .children(Density::ALL.into_iter().zip(ctx.strings.density_names).map(
            |(density, name)| {
                let tokens = tokens.with_density(density);
                v_flex()
                    .gap(tokens.space.sm)
                    .child(note(&tokens, name))
                    .child(
                        h_flex()
                            .gap(tokens.space.md)
                            .flex_wrap()
                            .children(SessionStatus::ALL.map(|status| {
                                session_status::badge(status, ctx.app_strings, &tokens)
                            })),
                    )
                    .child(panel(
                        ctx,
                        &tokens,
                        &format!("density-{}", name.to_lowercase()),
                        px_rems(320),
                        false,
                    ))
            },
        ));
    v_flex()
        .gap(tokens.space.xxl)
        .child(note(tokens, ctx.strings.states_hint))
        .child(section(tokens, ctx.strings.states_as_label, badges))
        .child(section(
            tokens,
            ctx.strings.states_as_row,
            panel(ctx, tokens, "list", px_rems(400), false),
        ))
        .child(section(
            tokens,
            ctx.strings.states_narrow,
            panel(ctx, tokens, "narrow", px_rems(NARROW_PANEL_PX), true),
        ))
        .child(section(tokens, ctx.strings.states_densities, densities))
        .into_any_element()
}
