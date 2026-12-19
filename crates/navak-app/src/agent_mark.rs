//! The mark of a session's agent in the session list, the feed's header and
//! the message field.
//!
//! Our own plain marks, never a maker's logo (`docs/DESIGN.md`): a round
//! plate with a glyph. Claude Code is a bold `C` on a warm plate, Codex a
//! monospace prompt `>_` on a grey one, so the two stay apart by glyph
//! without colour, and the round plate never reads as a project's square
//! two-letter mark.

use gpui_kit::{AnyElement, FontWeight, IntoElement as _, ParentElement as _, Styled as _, div};
use navak_core::model::AgentKind;

use crate::theme::{NavakTokens, mono_font, px_rems};

/// The mark's diameter in lists.
pub const MARK_PX: u16 = 15;
/// The mark's diameter in the message field.
pub const FIELD_MARK_PX: u16 = 16;

/// The glyph of `agent`'s mark and whether it is set in the code face.
pub fn glyph(agent: AgentKind) -> (&'static str, bool) {
    match agent {
        AgentKind::Claude => ("C", false),
        AgentKind::Codex => (">_", true),
        // Any other agent: the first letter of its id, in the code face.
        AgentKind::Other(id) => (id.as_str().get(..1).unwrap_or("?"), true),
    }
}

/// The mark of `agent` at the list size.
pub fn mark(t: &NavakTokens, agent: AgentKind) -> AnyElement {
    mark_sized(t, agent, MARK_PX)
}

/// The mark of `agent`, `side_px` across at 100 %.
pub fn mark_sized(t: &NavakTokens, agent: AgentKind, side_px: u16) -> AnyElement {
    let dark = t.is_dark();
    let (fg, plate) = match agent {
        AgentKind::Claude => (t.agent.claude, if dark { 0.22 } else { 0.2 }),
        AgentKind::Codex => (t.text.primary, if dark { 0.16 } else { 0.12 }),
        AgentKind::Other(_) => (t.text.secondary, if dark { 0.16 } else { 0.12 }),
    };
    let (letter, mono) = glyph(agent);
    let side = f32::from(side_px);
    // The prompt is two characters wide, so it is set smaller.
    let letter_px = if mono { side * 0.56 } else { side * 0.62 };
    let base = div()
        .flex_none()
        .size(px_rems(side_px))
        .rounded(t.radius.full)
        .bg(fg.alpha(plate))
        .flex()
        .items_center()
        .justify_center()
        .text_color(fg)
        .font_weight(FontWeight::BOLD)
        .text_size(gpui_kit::rems(letter_px / crate::theme::REFERENCE_REM_PX))
        .line_height(px_rems(side_px));
    if mono {
        base.font_family(mono_font())
    } else {
        base
    }
    .child(letter)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_agent_has_its_own_glyph() {
        // Apart by the glyph and its face, not by colour.
        let claude = glyph(AgentKind::Claude);
        let codex = glyph(AgentKind::Codex);
        assert_ne!(claude.0, codex.0);
        assert_ne!(claude.1, codex.1);
    }
}
