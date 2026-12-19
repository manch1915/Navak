//! Direction 0.3: the palette by its design names, the radii and every
//! shared piece of `navak_app::ui`, drawn by the same functions the window
//! uses.

use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div,
};
use navak_app::session_status::{self, SessionStatus};
use navak_app::theme::{NavakTokens, TextRoleStyle as _, px_rems};
use navak_app::ui::{self, ButtonKind};
use navak_core::model::AgentKind;

use super::common::{note, section};
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "kit",
    title: |strings| strings.page_kit,
    render,
};

/// The palette under the names of `docs/design/tokens-0.3.md`.
fn palette(t: &NavakTokens) -> [(&'static str, Hsla); 17] {
    [
        ("canvas", t.surface.canvas),
        ("side", t.surface.panel),
        ("raised", t.surface.fill),
        ("well", t.surface.well),
        ("line", t.border.hairline),
        ("line_strong", t.border.strong),
        ("text", t.text.primary),
        ("text2", t.text.secondary),
        ("muted", t.text.tertiary),
        ("faint", t.text.faint),
        ("blue", t.accent.solid),
        ("blue_text", t.text.accent),
        ("amber", t.attention.text),
        ("green", t.signal.success),
        ("red", t.signal.danger),
        ("claude", t.agent.claude),
        ("on_blue", t.accent.on_solid),
    ]
}

fn swatch(t: &NavakTokens, name: &'static str, color: Hsla) -> AnyElement {
    v_flex()
        .w(px_rems(104))
        .gap(px_rems(4))
        .child(
            div()
                .h(px_rems(40))
                .rounded(t.radius.md)
                .bg(color)
                .border_1()
                .border_color(t.border.strong),
        )
        .child(
            div()
                .text_role(t.font.caption)
                .text_color(t.text.primary)
                .child(name),
        )
        .child(note(t, navak_app::theme::color::hex(color)))
        .into_any_element()
}

fn row(t: &NavakTokens) -> gpui_kit::Div {
    h_flex().gap(t.space.lg).items_center().flex_wrap()
}

fn render(ctx: &PageContext<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = ctx.tokens;
    let w = ctx.strings.kit_words;
    let s = ctx.app_strings;

    let swatches = h_flex()
        .flex_wrap()
        .gap(t.space.lg)
        .children(palette(t).map(|(name, color)| swatch(t, name, color)));

    let radii = row(t).children(
        [
            ("sm 4", t.radius.sm),
            ("icon 7", t.radius.icon),
            ("md 8", t.radius.md),
            ("row 10", t.radius.row),
            ("lg 12", t.radius.lg),
            ("card 16", t.radius.card),
            ("xl 18", t.radius.xl),
        ]
        .map(|(name, radius)| {
            v_flex()
                .gap(px_rems(4))
                .child(
                    div()
                        .size(px_rems(48))
                        .rounded(radius)
                        .bg(t.surface.panel)
                        .border_1()
                        .border_color(t.border.strong),
                )
                .child(note(t, name))
        }),
    );

    let buttons = row(t)
        .child(
            ui::button(t, ButtonKind::Primary, w[0])
                .child(ui::key_on_solid(t, "2"))
                .child(ui::key_on_solid(t, "Enter")),
        )
        .child(ui::button(t, ButtonKind::Secondary, w[1]).child(ui::key(t, "3")))
        .child(ui::button(t, ButtonKind::Ghost, w[2]))
        .child(ui::icon_button(t, IconName::FileText, false))
        .child(ui::icon_button(t, IconName::PanelRight, true))
        .child(
            ui::field(t)
                .w(px_rems(256))
                .child(ui::icon(IconName::Search, 15, t.text.tertiary))
                .child(
                    div()
                        .flex_1()
                        .text_color(t.text.tertiary)
                        .child(w[3]),
                )
                .child(ui::key(t, "Ctrl K")),
        );

    let marks = row(t)
        .children(SessionStatus::ALL.map(|status| session_status::badge(status, s, t)))
        .child(ui::vertical_divider(t, 18))
        .children(
            ["navak", "kelp-docs", "harbor-api", "reef-bot", "tide-web", "anchor-cli"]
                .map(|name| {
                    h_flex()
                        .gap(px_rems(7))
                        .items_center()
                        .child(ui::project_mark(t, name, false))
                        .child(
                            div()
                                .text_role(t.font.caption)
                                .text_color(t.text.tertiary)
                                .child(name),
                        )
                }),
        )
        .child(ui::project_mark(t, "archive", true))
        .child(ui::vertical_divider(t, 18))
        .child(navak_app::agent_mark::mark(t, AgentKind::Claude))
        .child(navak_app::agent_mark::mark(t, AgentKind::Codex))
        .child(navak_app::agent_mark::mark_sized(
            t,
            AgentKind::Claude,
            navak_app::agent_mark::FIELD_MARK_PX,
        ))
        .child(ui::counter(t, 3))
        .child(ui::counter(t, 128));

    let card = ui::card(t)
        .w(px_rems(296))
        .child(
            h_flex()
                .h(px_rems(34))
                .px(px_rems(14))
                .gap(px_rems(10))
                .items_center()
                .child(ui::icon(IconName::Folder, 15, t.text.tertiary))
                .child(
                    div()
                        .flex_1()
                        .text_size(ui::half_px(13.5))
                        .child(w[4]),
                )
                .child(ui::icon(IconName::ExternalLink, 14, t.text.faint)),
        )
        .child(ui::divider(t))
        .child(
            v_flex()
                .px(px_rems(14))
                .pt(px_rems(10))
                .pb(px_rems(6))
                .gap(px_rems(5))
                .child(note(t, "62 %"))
                .child(ui::progress(t, 0.62, 6, t.text.primary.alpha(0.92)))
                .child(ui::progress(t, 0.3, 4, t.text.accent))
                .child(ui::progress(t, 0.85, 4, t.attention.text)),
        );

    let pill = ui::pill(t, w[5], Some(SharedString::from("14:02")));

    let empty = div()
        .w(px_rems(420))
        .h(px_rems(200))
        .rounded(t.radius.lg)
        .border_1()
        .border_color(t.border.hairline)
        .bg(t.surface.canvas)
        .child(ui::empty_state(t, IconName::Inbox, w[6], w[7]));

    let bar = div()
        .w_full()
        .border_1()
        .border_color(t.border.hairline)
        .child(ui::title_bar::title_bar(
            t,
            ui::title_bar::TitleBarModel {
                app_name: s.app_name,
                list_width: px_rems(272),
                heading: Some(ui::title_bar::Heading {
                    project: "navak".into(),
                    title: s.title_bar.no_session.into(),
                    hue: ui::project_hue("navak"),
                }),
                details: None,
                toggles: vec![
                    ui::title_bar::Toggle {
                        id: "kit-toggle-files",
                        icon: IconName::FileText,
                        label: s.title_bar.files,
                        on: false,
                        action: Box::new(navak_app::files_view::ShowFiles),
                    },
                    ui::title_bar::Toggle {
                        id: "kit-toggle-terminal",
                        icon: IconName::PanelBottom,
                        label: s.title_bar.terminal,
                        on: false,
                        action: Box::new(navak_app::terminal_view::ShowTerminal),
                    },
                    ui::title_bar::Toggle {
                        id: "kit-toggle-side",
                        icon: IconName::PanelRight,
                        label: s.title_bar.side_panel,
                        on: true,
                        action: Box::new(navak_app::side_panel::view::TogglePanel),
                    },
                ],
                strings: &s.title_bar,
                live: false,
            },
            window,
            cx,
        ));

    v_flex()
        .gap(t.space.xxl)
        .child(section(t, "title bar", bar))
        .child(section(t, "palette", swatches))
        .child(section(t, "radius", radii))
        .child(section(t, "buttons · field · keys", buttons))
        .child(section(t, "states · projects · agents · counters", marks))
        .child(section(
            t,
            "card · divider · progress · pill",
            row(t).items_start().child(card).child(pill),
        ))
        .child(section(t, "empty state", empty))
        .into_any_element()
}
