//! Every colour role: a swatch, its name, its value, its contrast with what
//! it is painted on or under, and where it comes from: the theme file, a
//! Windows system colour (high contrast) or the system accent.

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AnyElement, App, Hsla, IntoElement, ParentElement as _, Styled as _, Window, div};
use navak_app::theme::color::{NON_TEXT_CONTRAST, TEXT_CONTRAST, contrast, hex};
use navak_app::theme::{ActiveTokens as _, RoleSource, NavakTokens, TextRoleStyle as _, px_rems};

use super::common::{note, section};
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "color",
    title: |strings| strings.page_color,
    render,
};

/// What a role's contrast is measured against.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Against {
    /// The other role's name.
    pub(crate) name: &'static str,
    /// The other role's colour.
    pub(crate) color: Hsla,
    /// The ratio WCAG asks for, if any.
    pub(crate) required: Option<f32>,
}

/// One role on the page.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Swatch {
    /// Role name as the theme file spells it.
    pub(crate) name: &'static str,
    /// The colour on screen.
    pub(crate) color: Hsla,
    /// Its typical partner.
    pub(crate) against: Against,
}

/// The roles in ten groups: surfaces, text, lines, accent, signals,
/// attention, session states, cards and the journal, diff lines and
/// shortcut caps. Each role is paired with the colour it usually meets:
/// text, icons and lines with the canvas, surfaces with the primary text,
/// fills with the text on them, tints with what is written on them.
pub(crate) fn groups(t: &NavakTokens) -> [Vec<Swatch>; 11] {
    let on = |name, color, required| Against {
        name,
        color,
        required,
    };
    let canvas = |required| on("surface.canvas", t.surface.canvas, required);
    let text = Some(TEXT_CONTRAST);
    let non_text = Some(NON_TEXT_CONTRAST);
    let swatch = |name, color, against| Swatch {
        name,
        color,
        against,
    };
    let primary_on = on("text.primary", t.text.primary, text);

    let mut states = Vec::new();
    for (colors, [icon, label, label_text]) in [
        (t.session.waiting, ["session.waiting.icon", "session.waiting.label", "session.waiting.label_text"]),
        (t.session.working, ["session.working.icon", "session.working.label", "session.working.label_text"]),
        (t.session.sleeping, ["session.sleeping.icon", "session.sleeping.label", "session.sleeping.label_text"]),
        (t.session.error, ["session.error.icon", "session.error.label", "session.error.label_text"]),
    ] {
        states.push(swatch(icon, colors.icon, canvas(non_text)));
        states.push(swatch(label, colors.label, on(label_text, colors.label_text, text)));
        states.push(swatch(label_text, colors.label_text, on(label, colors.label, text)));
    }

    [
        vec![
            swatch("surface.app", t.surface.app, primary_on),
            swatch("surface.panel", t.surface.panel, primary_on),
            swatch("surface.canvas", t.surface.canvas, primary_on),
            swatch("surface.raised", t.surface.raised, primary_on),
            swatch("surface.hover", t.surface.hover, primary_on),
            swatch("surface.selected", t.surface.selected, primary_on),
            swatch("surface.well", t.surface.well, primary_on),
            swatch("surface.fill", t.surface.fill, primary_on),
        ],
        vec![
            swatch("text.primary", t.text.primary, canvas(text)),
            swatch("text.secondary", t.text.secondary, canvas(text)),
            swatch("text.tertiary", t.text.tertiary, canvas(text)),
            swatch("text.accent", t.text.accent, canvas(text)),
            // WCAG exempts disabled controls; the role carries no meaning.
            swatch("text.disabled", t.text.disabled, canvas(None)),
            // Counts and separators beside a label that already says it.
            swatch("text.faint", t.text.faint, canvas(None)),
        ],
        vec![
            // Decorative separators have no contrast requirement.
            swatch("border.hairline", t.border.hairline, canvas(None)),
            swatch("border.control", t.border.control, canvas(non_text)),
            swatch("border.focus", t.border.focus, canvas(non_text)),
            // Finishes shapes told apart by fill and place.
            swatch("border.strong", t.border.strong, canvas(None)),
        ],
        vec![
            swatch(
                "accent.solid",
                t.accent.solid,
                on("accent.on_solid", t.accent.on_solid, text),
            ),
            swatch(
                "accent.solid_hover",
                t.accent.solid_hover,
                on("accent.on_solid", t.accent.on_solid, text),
            ),
            swatch(
                "accent.on_solid",
                t.accent.on_solid,
                on("accent.solid", t.accent.solid, text),
            ),
            // Translucent, around a selected answer.
            swatch("accent.ring", t.accent.ring, canvas(None)),
        ],
        vec![
            swatch("signal.success", t.signal.success, canvas(text)),
            swatch("signal.danger", t.signal.danger, canvas(text)),
            swatch("agent.claude", t.agent.claude, canvas(non_text)),
        ],
        vec![
            swatch(
                "attention.solid",
                t.attention.solid,
                on("attention.on_solid", t.attention.on_solid, text),
            ),
            swatch(
                "attention.solid_hover",
                t.attention.solid_hover,
                on("attention.on_solid", t.attention.on_solid, text),
            ),
            swatch(
                "attention.on_solid",
                t.attention.on_solid,
                on("attention.solid", t.attention.solid, text),
            ),
            swatch("attention.text", t.attention.text, canvas(text)),
            swatch(
                "attention.row",
                t.attention.row,
                on("attention.text", t.attention.text, text),
            ),
            swatch(
                "attention.card",
                t.attention.card,
                on("text.primary", t.text.primary, text),
            ),
            swatch(
                "attention.border",
                t.attention.border,
                on("attention.card", t.attention.card, non_text),
            ),
            // Translucent; the card is marked by its fill and title.
            swatch("attention.outline", t.attention.outline, canvas(None)),
        ],
        states,
        vec![
            swatch("card.background", t.card.background, primary_on),
            // A decorative outline: the card is told apart by its fill.
            swatch("card.border", t.card.border, canvas(None)),
            swatch(
                "card.inset",
                t.card.inset,
                on("text.tertiary", t.text.tertiary, text),
            ),
            swatch("journal.line", t.journal.line, canvas(None)),
            swatch("journal.node", t.journal.node, canvas(non_text)),
        ],
        vec![
            swatch("diff.added", t.diff.added, primary_on),
            swatch("diff.removed", t.diff.removed, primary_on),
            swatch(
                "diff.added_text",
                t.diff.added_text,
                on("card.background", t.card.background, text),
            ),
            swatch(
                "diff.removed_text",
                t.diff.removed_text,
                on("card.background", t.card.background, text),
            ),
        ],
        // Code by role, judged on the inset it is drawn on.
        [
            ("syntax.keyword", t.syntax.keyword),
            ("syntax.type", t.syntax.type_name),
            ("syntax.function", t.syntax.function),
            ("syntax.string", t.syntax.string),
            ("syntax.number", t.syntax.number),
            ("syntax.comment", t.syntax.comment),
        ]
        .into_iter()
        .map(|(name, color)| swatch(name, color, on("card.inset", t.card.inset, text)))
        .collect(),
        vec![
            swatch(
                "kbd.background",
                t.kbd.background,
                on("text.tertiary", t.text.tertiary, text),
            ),
            swatch("kbd.border", t.kbd.border, canvas(None)),
        ],
    ]
}

fn source_name(ctx: &PageContext<'_>, source: RoleSource) -> &'static str {
    match source {
        RoleSource::Theme => ctx.strings.color_source_theme,
        RoleSource::System(color) => color.api_name(),
        RoleSource::SystemAccent => ctx.strings.color_source_accent,
    }
}

fn row(ctx: &PageContext<'_>, swatch: Swatch, source: RoleSource) -> impl IntoElement {
    let tokens = ctx.tokens;
    let ratio = contrast(swatch.color, swatch.against.color);
    let requirement = match swatch.against.required {
        Some(required) => format!("≥ {required}"),
        None => ctx.strings.color_no_requirement.to_owned(),
    };
    h_flex()
        .gap(tokens.space.lg)
        .items_center()
        .child(
            // The partner colour as the frame, the role as the fill: the
            // pair the number is about is visible at once.
            div()
                .flex_shrink_0()
                .w(px_rems(56))
                .h(px_rems(24))
                .p(px_rems(4))
                .rounded(tokens.radius.sm)
                .border_1()
                .border_color(tokens.border.hairline)
                .bg(swatch.against.color)
                .child(div().size_full().rounded(tokens.radius.sm).bg(swatch.color)),
        )
        .child(
            div()
                .w(px_rems(208))
                .flex_shrink_0()
                .text_role(tokens.font.body)
                .child(swatch.name),
        )
        .child(
            div()
                .w(px_rems(88))
                .flex_shrink_0()
                .text_role(tokens.font.body)
                .tabular_figures()
                .text_color(tokens.text.secondary)
                .child(hex(swatch.color)),
        )
        .child(
            div()
                .w(px_rems(64))
                .flex_shrink_0()
                .text_role(tokens.font.strong)
                .tabular_figures()
                .child(format!("{ratio:.2}")),
        )
        .child(
            div()
                .w(px_rems(152))
                .flex_shrink_0()
                .text_role(tokens.font.caption)
                .text_color(if source == RoleSource::Theme {
                    tokens.text.secondary
                } else {
                    tokens.text.primary
                })
                .child(source_name(ctx, source)),
        )
        .child(
            note(
                tokens,
                format!(
                    "{} {} · {requirement}",
                    ctx.strings.color_contrast_on, swatch.against.name
                ),
            )
            .flex_1()
            .min_w_0(),
        )
}

fn render(ctx: &PageContext<'_>, _window: &mut Window, cx: &mut App) -> AnyElement {
    let tokens = ctx.tokens;
    let appearance = cx.appearance();
    let caption = if appearance.contrast_is_builtin() {
        Some(ctx.strings.color_contrast_builtin)
    } else if appearance.is_high_contrast() {
        Some(ctx.strings.color_contrast_system)
    } else if appearance.accent_refused().is_some() {
        Some(ctx.strings.color_accent_refused)
    } else {
        None
    };
    let sources: Vec<Vec<RoleSource>> = groups(tokens)
        .iter()
        .map(|group| {
            group
                .iter()
                .map(|swatch| appearance.role_source(swatch.name))
                .collect()
        })
        .collect();
    v_flex()
        .gap(tokens.space.xxl)
        .children(caption.map(|text| {
            div()
                .p(tokens.space.md)
                .rounded(tokens.radius.md)
                .border_1()
                .border_color(tokens.border.control)
                .text_role(tokens.font.body)
                .child(text)
        }))
        .children(
            groups(tokens)
                .into_iter()
                .zip(ctx.strings.color_groups)
                .zip(sources)
                .map(|((swatches, title), sources)| {
                    section(
                        tokens,
                        title,
                        v_flex().gap(tokens.space.sm).children(
                            swatches
                                .into_iter()
                                .zip(sources)
                                .map(|(swatch, source)| row(ctx, swatch, source)),
                        ),
                    )
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_role_is_on_the_page_once_and_meets_its_requirement() {
        let themes = match navak_app::theme::embedded_themes() {
            Ok(themes) => themes,
            Err(error) => panic!("{error}"),
        };
        for tokens in [themes.dark.tokens, themes.light.tokens] {
            let swatches: Vec<Swatch> = groups(&tokens).into_iter().flatten().collect();
            // 8 surfaces, 6 text, 4 lines, 4 accent, 2 signals and the
            // agent mark, 8 attention, 4 × 3 states, 5 card and journal,
            // 4 diff, 6 syntax, 2 shortcut caps.
            assert_eq!(swatches.len(), 62);
            assert_eq!(
                swatches.len(),
                navak_app::theme::contrast::ROLE_SOURCES.len()
            );
            let mut names: Vec<&str> = swatches.iter().map(|s| s.name).collect();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), swatches.len());
            for swatch in swatches {
                if let Some(required) = swatch.against.required {
                    let ratio = contrast(swatch.color, swatch.against.color);
                    assert!(ratio >= required, "{}: {ratio:.2}", swatch.name);
                }
            }
        }
    }
}
