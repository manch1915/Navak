//! Library controls in Navak's theme: every button variant and size, a text
//! field, a switch, a checkbox, a menu, a tooltip and a dialog, and their
//! heights next to Navak's own rows.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    Disableable as _, Sizable as _, Size, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, Focusable as _, IntoElement, ParentElement as _, Rems, SharedString,
    Styled as _, Window,
    div,
};
use navak_app::theme::{TextRoleStyle as _, px_rems};

use super::common::{note, px_at_reference, section};
use crate::gallery::MenuPick;
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "library",
    title: |strings| strings.page_library,
    render,
};

const VARIANTS: [&str; 7] = [
    "default",
    "primary",
    "secondary",
    "outline",
    "ghost",
    "danger",
    "link",
];

const SIZES: [(&str, Size); 4] = [
    ("xsmall", Size::XSmall),
    ("small", Size::Small),
    ("medium", Size::Medium),
    ("large", Size::Large),
];

fn variant(button: Button, name: &str) -> Button {
    match name {
        "primary" => button.primary(),
        "secondary" => button.secondary(),
        "outline" => button.outline(),
        "ghost" => button.ghost(),
        "danger" => button.danger(),
        "link" => button.link(),
        _ => button,
    }
}

fn buttons(ctx: &PageContext<'_>) -> impl IntoElement {
    let tokens = ctx.tokens;
    let label = ctx.strings.lib_button_label;
    let lane = px_rems(88);
    let header = h_flex()
        .gap(tokens.space.lg)
        .child(div().w(lane))
        .children(SIZES.map(|(name, _)| div().w(px_rems(104)).child(note(tokens, name))))
        .child(div().w(px_rems(104)).child(note(tokens, "disabled")))
        .child(note(tokens, "loading"));
    let rows = VARIANTS.map(|name| {
        let id = |suffix: &str| SharedString::from(format!("button-{name}-{suffix}"));
        h_flex()
            .gap(tokens.space.lg)
            .items_center()
            .child(div().w(lane).child(note(tokens, name)))
            .children(SIZES.map(|(size_name, size)| {
                div()
                    .w(px_rems(104))
                    .child(variant(Button::new(id(size_name)), name).label(label).with_size(size))
            }))
            .child(
                div().w(px_rems(104)).child(
                    variant(Button::new(id("disabled")), name)
                        .label(ctx.strings.lib_disabled)
                        .with_size(tokens.control)
                        .disabled(true),
                ),
            )
            .child(
                variant(Button::new(id("loading")), name)
                    .label(ctx.strings.lib_loading)
                    .with_size(tokens.control)
                    .loading(true),
            )
    });
    v_flex().gap(tokens.space.sm).child(header).children(rows)
}

fn fields(ctx: &PageContext<'_>) -> impl IntoElement {
    let tokens = ctx.tokens;
    let switch_view = ctx.demo.view.clone();
    let checkbox_view = ctx.demo.view.clone();
    v_flex()
        .gap(tokens.space.lg)
        .child(
            div()
                .w(px_rems(360))
                .child(Input::new(&ctx.demo.input).with_size(tokens.control)),
        )
        .child(
            Switch::new("demo-switch")
                .label(ctx.strings.lib_switch_label)
                .checked(ctx.demo.switch_on)
                .with_size(tokens.control)
                .on_click(move |checked: &bool, _, cx| {
                    let checked = *checked;
                    let _ = switch_view.update(cx, |gallery, cx| {
                        gallery.demo.switch_on = checked;
                        cx.notify();
                    });
                }),
        )
        .child(
            Checkbox::new("demo-checkbox")
                .label(ctx.strings.lib_checkbox_label)
                .checked(ctx.demo.checked)
                .with_size(tokens.control)
                .on_click(move |checked: &bool, _, cx| {
                    let checked = *checked;
                    let _ = checkbox_view.update(cx, |gallery, cx| {
                        gallery.demo.checked = checked;
                        cx.notify();
                    });
                }),
        )
}

fn overlays(ctx: &PageContext<'_>) -> impl IntoElement {
    let tokens = ctx.tokens;
    let strings = ctx.strings;
    h_flex()
        .gap(tokens.space.lg)
        .items_center()
        .child(
            Button::new("demo-menu")
                .label(strings.lib_menu_button)
                .with_size(tokens.control)
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    let [rename, sleep, archive] = strings.lib_menu_items;
                    menu.menu(rename, Box::new(MenuPick))
                        .menu(sleep, Box::new(MenuPick))
                        .separator()
                        .menu(archive, Box::new(MenuPick))
                }),
        )
        .child(
            Button::new("demo-tooltip")
                .label(strings.lib_tooltip_button)
                .with_size(tokens.control)
                .tooltip(strings.lib_tooltip_text),
        )
        .child(
            Button::new("demo-dialog")
                .label(strings.lib_dialog_button)
                .with_size(tokens.control)
                .on_click(move |_, window, cx| {
                    window.open_dialog(cx, move |dialog, _, _| {
                        dialog
                            .title(strings.lib_dialog_title)
                            .child(strings.lib_dialog_body)
                            .footer(
                                h_flex()
                                    .gap_2()
                                    .justify_end()
                                    .child(
                                        Button::new("dialog-cancel")
                                            .label(strings.lib_dialog_cancel)
                                            .on_click(|_, window, cx| window.close_dialog(cx)),
                                    )
                                    .child(
                                        Button::new("dialog-archive")
                                            .danger()
                                            .label(strings.lib_menu_items[2])
                                            .on_click(|_, window, cx| window.close_dialog(cx)),
                                    ),
                            )
                    });
                }),
        )
}

/// The height comparison: a Navak row, the library's 24 px tier, the same
/// control given the row height through its style, and the 32 px tier.
fn heights(ctx: &PageContext<'_>, row_input_focused: bool) -> impl IntoElement {
    let tokens = ctx.tokens;
    let strings = ctx.strings;
    let row = tokens.size.row;
    let column = |caption: &'static str, height: Rems, sample: AnyElement| {
        v_flex()
            .gap(tokens.space.xs)
            .child(sample)
            .child(note(
                tokens,
                format!("{caption} · {}", px_at_reference(height)),
            ))
    };
    let our_row = h_flex()
        .h(row)
        .items_center()
        .px(tokens.space.md)
        .rounded(tokens.radius.md)
        .bg(tokens.surface.hover)
        .text_role(tokens.font.body)
        .child(strings.text_row)
        .into_any_element();
    let label = strings.lib_button_label;
    // Guide lines at the top and bottom of a Navak row: anything that sticks
    // out or falls short of them is visible at a glance.
    v_flex()
        .gap(tokens.space.lg)
        .child(
            h_flex()
                .gap(tokens.space.xl)
                .items_start()
                .p(tokens.space.md)
                .border_t_1()
                .border_color(tokens.border.hairline)
                .child(column(strings.lib_heights_ours, row, our_row))
                .child(column(
                    strings.lib_heights_small,
                    px_rems(24),
                    Button::new("height-small")
                        .label(label)
                        .small()
                        .into_any_element(),
                ))
                .child(column(
                    strings.lib_heights_small_row,
                    row,
                    Button::new("height-small-row")
                        .label(label)
                        .small()
                        .h(row)
                        .into_any_element(),
                ))
                .child(column(
                    strings.lib_heights_medium,
                    px_rems(32),
                    Button::new("height-medium")
                        .label(label)
                        .into_any_element(),
                )),
        )
        .child(
            h_flex()
                .gap(tokens.space.xl)
                .items_start()
                .child(column(
                    strings.lib_heights_small,
                    px_rems(24),
                    div()
                        .w(px_rems(220))
                        .child(Input::new(&ctx.demo.input_small).small())
                        .into_any_element(),
                ))
                .child(column(
                    strings.lib_heights_small_row,
                    row,
                    // A single-line `Input` ignores `.h()` (multi-line only),
                    // so the row height comes from a Navak frame around an
                    // input without its own border and fill.
                    h_flex()
                        .w(px_rems(220))
                        .h(row)
                        .items_center()
                        .px(tokens.space.xs)
                        .rounded(tokens.radius.md)
                        .border_1()
                        .border_color(if row_input_focused {
                            tokens.border.focus
                        } else {
                            tokens.border.control
                        })
                        .child(
                            Input::new(&ctx.demo.input_row)
                                .small()
                                .appearance(false),
                        )
                        .into_any_element(),
                )),
        )
}

fn render(ctx: &PageContext<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let row_input_focused = ctx
        .demo
        .input_row
        .read(cx)
        .focus_handle(cx)
        .is_focused(window);
    let tokens = ctx.tokens;
    v_flex()
        .gap(tokens.space.xxl)
        .child(section(tokens, ctx.strings.lib_buttons, buttons(ctx)))
        .child(section(tokens, ctx.strings.lib_fields, fields(ctx)))
        .child(section(tokens, ctx.strings.lib_overlays, overlays(ctx)))
        .child(section(tokens, ctx.strings.lib_heights, heights(ctx, row_input_focused)))
        .into_any_element()
}
