//! The look of the menu at the caret: one component for `/` and `@`.
//!
//! The menu opens above the trigger character (the field sits at the
//! bottom of the window), drawn over everything as a deferred layer. Rows
//! are a `uniform_list`, so a list of thousands draws only the rows in
//! view; a heading is a row of the same height. The field keeps focus the
//! whole time: the keys reach the menu through the field's captures
//! ([`super::ComposerView`]), never by focus.

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, Bounds, FontWeight, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, SharedString, Styled as _, StyledText,
    UniformListScrollHandle, anchored, deferred, div, point, px, uniform_list,
};

use crate::composer::menu::{Group, Menu, MenuItem, MenuNote, MenuStatus, Origin, Row};
use crate::composer::trigger::TriggerKind;
use crate::i18n::ComposerStrings;
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};

/// Rows the menu shows before it scrolls.
pub const VISIBLE_ROWS: usize = 8;
/// The menu's width.
const WIDTH_PX: u16 = 420;
/// Room kept between the menu and the window's edges.
const EDGE_PX: f32 = 8.;

/// What a click on a row asks of the field.
pub type OnPick = Arc<dyn Fn(usize, &mut gpui_kit::Window, &mut App) + 'static>;

/// The heading of `group`.
pub fn heading(s: &ComposerStrings, group: Group) -> &'static str {
    match group {
        Group::Skills(Origin::Project) => s.menu_skills_project,
        Group::Skills(Origin::User) => s.menu_skills_user,
        Group::Skills(Origin::Agent) => s.menu_skills_agent,
        Group::Skills(Origin::Other) => s.menu_skills_other,
        Group::Commands(Origin::Project) => s.menu_commands_project,
        Group::Commands(Origin::User) => s.menu_commands_user,
        Group::Commands(Origin::Agent) => s.menu_commands_agent,
        Group::Commands(Origin::Other) => s.menu_commands_other,
        Group::Files => "",
    }
}

/// The line the menu shows instead of rows, if any.
pub fn status_line(s: &ComposerStrings, menu: &Menu) -> Option<&'static str> {
    match (menu.status(), menu.kind(), menu.rows().is_empty()) {
        (MenuStatus::Loading, TriggerKind::Command, true) => Some(s.menu_loading_commands),
        (MenuStatus::Loading, TriggerKind::Mention, true) => Some(s.menu_loading_files),
        (MenuStatus::Failed, ..) => Some(s.menu_failed),
        (MenuStatus::Ready, _, true) => Some(s.menu_empty),
        _ => None,
    }
}

/// The remark under the rows.
pub fn note_line(s: &ComposerStrings, note: MenuNote) -> String {
    match note {
        MenuNote::Scanned => s.menu_scanned.to_owned(),
        MenuNote::Truncated(count) => s.menu_truncated.replace("{n}", &count.to_string()),
        MenuNote::Refreshing => s.menu_refreshing.to_owned(),
    }
}

/// The label of an item with its matched characters in the accent colour
/// and a heavier weight: the match is never shown by colour alone.
fn label(t: &NavakTokens, item: &MenuItem, prefix: &str) -> StyledText {
    let text = format!("{prefix}{}", item.label);
    let shift = prefix.len();
    let runs: Vec<(Range<usize>, HighlightStyle)> = item
        .highlights
        .iter()
        .map(|range| {
            (
                range.start + shift..range.end + shift,
                HighlightStyle {
                    color: Some(t.text.accent),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..HighlightStyle::default()
                },
            )
        })
        .collect();
    StyledText::new(text).with_highlights(runs)
}

/// The whole menu as a layer over the window, anchored above `at` (the
/// trigger character's place in the window).
pub fn layer(
    t: &NavakTokens,
    s: &'static ComposerStrings,
    menu: &Menu,
    at: Bounds<Pixels>,
    scroll: &UniformListScrollHandle,
    on_pick: OnPick,
) -> AnyElement {
    let row_h = t.size.row;
    let rows = menu.rows().clone();
    let items = menu.items().clone();
    let selected = menu.selected_row();
    let prefix = if menu.kind() == TriggerKind::Command {
        "/"
    } else {
        ""
    };
    let tokens = *t;
    let count = rows.len();
    let list = (count > 0).then(|| {
        uniform_list(
            "composer-menu-rows",
            count,
            move |range: Range<usize>, _, _| {
                range
                    .filter_map(|index| Some((index, *rows.get(index)?)))
                    .map(|(index, row)| match row {
                        Row::Heading(group) => div()
                            .w_full()
                            .h(row_h)
                            .flex()
                            .items_end()
                            .px(tokens.space.sm)
                            .pb(tokens.space.xxs)
                            .text_role(tokens.font.caption)
                            .text_color(tokens.text.tertiary)
                            .child(heading(s, group))
                            .into_any_element(),
                        Row::Item(at) => {
                            let Some(item) = items.get(at) else {
                                return div().h(row_h).into_any_element();
                            };
                            let chosen = selected == Some(index);
                            let pick = on_pick.clone();
                            let wide = item.detail.is_none();
                            // The selected row spans the whole menu and is
                            // marked twice: a filled row and an accent bar,
                            // so it shows in both themes and not by colour
                            // alone.
                            div()
                                .id(("composer-menu-row", index))
                                .w_full()
                                .h(row_h)
                                .flex()
                                .items_center()
                                .gap(tokens.space.sm)
                                .px(tokens.space.sm)
                                .rounded(tokens.radius.sm)
                                .border_l_2()
                                .when(chosen, |row| {
                                    row.bg(tokens.surface.hover)
                                        .border_color(tokens.accent.solid)
                                })
                                .when(!chosen, |row| {
                                    row.border_color(gpui_kit::transparent_black())
                                        .hover(|row| row.bg(tokens.surface.hover))
                                })
                                .cursor_pointer()
                                // On press, before anything could move focus
                                // out of the field and close the menu.
                                .on_mouse_down(gpui_kit::MouseButton::Left, move |_, window, cx| {
                                    cx.stop_propagation();
                                    pick(index, window, cx);
                                })
                                .child(
                                    div()
                                        .when(wide, |label| label.flex_1().min_w_0())
                                        .when(!wide, |label| {
                                            label.flex_shrink_0().max_w(px_rems(260))
                                        })
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_role(tokens.font.body)
                                        .text_color(tokens.text.primary)
                                        .child(label(&tokens, item, prefix)),
                                )
                                .when_some(item.hint.clone(), |row, hint| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_role(tokens.font.code)
                                            .text_color(tokens.text.secondary)
                                            .child(hint),
                                    )
                                })
                                .when_some(item.detail.clone(), |row, detail| {
                                    row.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_role(tokens.font.caption)
                                            .text_color(tokens.text.tertiary)
                                            .child(detail),
                                    )
                                })
                                .into_any_element()
                        }
                    })
                    .collect()
            },
        )
        .track_scroll(scroll)
        .w_full()
        .h(row_h * (count.min(VISIBLE_ROWS) as f32))
    });
    let status = status_line(s, menu).map(|line| {
        div()
            .h(row_h)
            .flex()
            .items_center()
            .px(tokens.space.sm)
            .text_role(tokens.font.caption)
            .text_color(if menu.status() == MenuStatus::Failed {
                tokens.session.error.icon
            } else {
                tokens.text.secondary
            })
            .child(line)
    });
    let note = menu.note().map(|note| {
        div()
            .px(tokens.space.sm)
            .pt(tokens.space.xxs)
            .text_role(tokens.font.caption)
            .text_color(tokens.text.tertiary)
            .child(SharedString::from(note_line(s, note)))
    });
    let keys = (count > 0).then(|| {
        div()
            .px(tokens.space.sm)
            .pt(tokens.space.xxs)
            .border_t_1()
            .border_color(tokens.border.hairline)
            .text_role(tokens.font.caption)
            .text_color(tokens.text.tertiary)
            .child(s.menu_keys)
    });
    let panel = div()
        .id("composer-menu")
        .w(px_rems(WIDTH_PX))
        .p(tokens.space.xxs)
        .flex()
        .flex_col()
        .gap(tokens.space.xxs)
        .rounded(tokens.radius.lg)
        .bg(tokens.surface.raised)
        .border_1()
        .border_color(tokens.card.border)
        .shadow(tokens.shadow.composer())
        // A press inside the menu must not reach the window below it.
        .occlude()
        .children(list)
        .children(status)
        .children(note)
        .children(keys);
    deferred(
        anchored()
            .anchor(Anchor::BottomLeft)
            .position(point(at.origin.x, at.origin.y - px(4.)))
            .snap_to_window_with_margin(px(EDGE_PX))
            .child(panel),
    )
    .with_priority(gpui_kit::base::POPUP_PRIORITY)
    .into_any_element()
}
