//! Colours and measures of the message field's card, shared by the field,
//! the queue drawn inside the card and the switches on its bottom row.
//!
//! Every colour is a role of the theme, so the card follows the theme, its
//! tint and its contrast palette.

use gpui_kit::{FontWeight, Hsla, Rems, rems};
use navak_core::model::AgentKind;

use crate::theme::{NavakTokens, REFERENCE_REM_PX};

/// Logical pixels as rems, so the field follows the window's zoom.
pub fn r(px: f32) -> Rems {
    rems(px / REFERENCE_REM_PX)
}

/// Corner radius of the field's card.
pub const CARD_RADIUS: f32 = 18.;
/// Radius of a chip on the field's bottom row and of a queue row.
pub const CHIP_RADIUS: f32 = 8.;
/// Height of a chip on the bottom row.
pub const CHIP_H: f32 = 28.;
/// Side of the square icon buttons of the bottom row.
pub const ICON_BUTTON: f32 = 28.;
/// Diameter of the round send button.
pub const SEND: f32 = 32.;
/// Height of a queued message's row.
pub const QUEUE_ROW_H: f32 = 26.;
/// Side of the agent mark beside the agent's name.
pub const AGENT_MARK: f32 = 16.;

/// Text sizes of the card, in logical pixels.
pub mod size {
    /// The text typed and the placeholder: the feed's reading size.
    pub const FIELD: f32 = 15.;
    /// Queued messages, the agent and the model.
    pub const ROW: f32 = 14.;
    /// The permission mode and the MCP profile.
    pub const CHIP: f32 = 13.;
    /// Captions: the queue's note, the line under the card.
    pub const CAPTION: f32 = 13.;
    /// Line height of every row.
    pub const LINE: f32 = 20.;
    /// Line height of the text typed.
    pub const FIELD_LINE: f32 = 22.;
}

/// The weight of the agent's name: the interface face's emphasis.
pub const MEDIUM: FontWeight = crate::theme::fonts::EMPHASIS;

/// The card's colours in the theme on screen.
#[derive(Clone, Copy, Debug)]
pub struct FieldLook {
    /// Whether the theme on screen is dark.
    pub dark: bool,
    /// Behind the card.
    pub canvas: Hsla,
    /// The card's own fill.
    pub well: Hsla,
    /// Hairlines inside the card.
    pub line: Hsla,
    /// The card's border.
    pub line_strong: Hsla,
    /// The send button's plate, a hovered or open chip, a selected row.
    pub raised: Hsla,
    /// Main text.
    pub text: Hsla,
    /// Second level: queued messages, chip labels, the model.
    pub text2: Hsla,
    /// Captions, icons and the placeholder.
    pub muted: Hsla,
    /// Icons of the line under the card.
    pub faint: Hsla,
    /// The one action colour: a send that would go.
    pub accent: Hsla,
    /// Text on [`Self::accent`].
    pub on_accent: Hsla,
    /// The border of the card while it has focus.
    pub focus: Hsla,
    /// Accent text: a message steered into the turn.
    pub accent_text: Hsla,
    /// Things that want a look.
    pub amber: Hsla,
    /// Errors.
    pub red: Hsla,
    /// Claude Code's mark.
    pub claude: Hsla,
}

impl FieldLook {
    /// The colours for the theme whose roles are `t`.
    pub fn of(t: &NavakTokens) -> Self {
        Self {
            dark: t.surface.canvas.l < 0.5,
            canvas: t.surface.canvas,
            // The card stands a step above the feed, as a raised surface.
            well: t.surface.raised,
            line: t.border.hairline,
            line_strong: t.border.strong,
            raised: t.surface.fill,
            text: t.text.primary,
            text2: t.text.secondary,
            muted: t.text.tertiary,
            faint: t.text.faint,
            accent: t.accent.solid,
            on_accent: t.accent.on_solid,
            focus: t.border.focus,
            accent_text: t.text.accent,
            amber: t.attention.text,
            red: t.session.error.icon,
            claude: t.agent.claude,
        }
    }

    /// The letter, its colour and the plate of `agent`'s mark.
    pub fn agent_mark(&self, agent: AgentKind) -> (&'static str, Hsla, Hsla, bool) {
        match agent {
            AgentKind::Claude => (
                "C",
                self.claude,
                self.claude.opacity(if self.dark { 0.22 } else { 0.2 }),
                false,
            ),
            AgentKind::Codex => (
                ">_",
                self.text,
                self.text.opacity(if self.dark { 0.16 } else { 0.12 }),
                true,
            ),
            AgentKind::Other(_) => (
                crate::agent_mark::glyph(agent).0,
                self.text,
                self.text.opacity(if self.dark { 0.16 } else { 0.12 }),
                true,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_theme_is_told_apart_and_the_two_agents_never_share_a_mark() {
        let themes = crate::theme::embedded_themes().expect("embedded themes");
        let dark = FieldLook::of(&themes.dark.tokens);
        let light = FieldLook::of(&themes.light.tokens);
        assert!(dark.dark);
        assert!(!light.dark);
        assert_ne!(dark.well, light.well);
        let (claude, ..) = dark.agent_mark(AgentKind::Claude);
        let (codex, ..) = dark.agent_mark(AgentKind::Codex);
        assert_ne!(claude, codex);
    }
}
