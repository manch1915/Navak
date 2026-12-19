//! Pieces every page uses: section headings and numbers in pixels.

use gpui_kit::component::v_flex;
use gpui_kit::{Div, IntoElement, ParentElement as _, Rems, Styled as _, div};
use navak_app::theme::{NavakTokens, REFERENCE_REM_PX, TextRoleStyle as _};

/// Pixels of a rem length at 100 %: the numbers the design is written in,
/// whatever the zoom on screen.
pub(crate) fn px_at_reference(length: Rems) -> f32 {
    length.0 * REFERENCE_REM_PX
}

/// A section: its heading above its content.
pub(crate) fn section(tokens: &NavakTokens, title: &'static str, content: impl IntoElement) -> Div {
    v_flex()
        .gap(tokens.space.md)
        .child(
            div()
                .text_role(tokens.font.subtitle)
                .text_color(tokens.text.primary)
                .child(title),
        )
        .child(content)
}

/// Small secondary text: values, names and notes next to samples.
pub(crate) fn note(tokens: &NavakTokens, text: impl Into<gpui_kit::SharedString>) -> Div {
    div()
        .text_role(tokens.font.caption)
        .tabular_figures()
        .text_color(tokens.text.secondary)
        .child(text.into())
}
