//! How a session's state is shown: a glyph, its colour and a label.
//!
//! Each state has its own shape (`docs/DESIGN.md`, «Состояния сессии»), so
//! the four stay apart without colour: a circle with an exclamation mark, an
//! open arc, a crescent and a circle with a cross differ in grey, for
//! colour-blind users and on a screenshot in black and white. Colour and
//! label only repeat what the shape says.

use gpui_kit::component::{Icon, IconName};
use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Hsla, IntoElement, ParentElement as _, Rems,
    Styled as _, Transformation, div, percentage,
};

use crate::i18n::Strings;
use crate::theme::tokens::StateColors;
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};

/// What a session is doing, as the list shows it.
///
/// A display state, not the engine's lifecycle: the session list will map
/// the engine's states (and pending questions) onto these four.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionStatus {
    /// The session waits for the user: a question, a confirmation or an
    /// outgoing message.
    Waiting,
    /// A turn is running.
    Working,
    /// No process; the session costs no memory.
    Sleeping,
    /// The session failed and needs a look.
    Error,
}

/// The shape of a state glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    /// A circle with an exclamation mark (`CircleAlert`).
    Alert,
    /// An open circle with a gap (the library's `LoaderCircle`).
    Arc,
    /// A crescent (`Moon`).
    Crescent,
    /// A circle with a cross (`CircleX`).
    Cross,
}

impl Glyph {
    /// The library icon that draws the shape.
    pub fn icon(self) -> Option<IconName> {
        match self {
            Self::Alert => Some(IconName::CircleAlert),
            Self::Arc => Some(IconName::LoaderCircle),
            Self::Crescent => Some(IconName::Moon),
            Self::Cross => Some(IconName::CircleX),
        }
    }
}

impl SessionStatus {
    /// Every state, in the order the list sorts them: what needs the user
    /// first.
    pub const ALL: [Self; 4] = [Self::Waiting, Self::Working, Self::Sleeping, Self::Error];

    /// A stable name for ids and tests.
    pub fn key(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Sleeping => "sleeping",
            Self::Error => "error",
        }
    }

    /// The shape of the state.
    pub fn glyph(self) -> Glyph {
        match self {
            Self::Waiting => Glyph::Alert,
            Self::Working => Glyph::Arc,
            Self::Sleeping => Glyph::Crescent,
            Self::Error => Glyph::Cross,
        }
    }

    /// The colours of the state in `tokens`.
    pub fn colors(self, tokens: &NavakTokens) -> StateColors {
        match self {
            Self::Waiting => tokens.session.waiting,
            Self::Working => tokens.session.working,
            Self::Sleeping => tokens.session.sleeping,
            Self::Error => tokens.session.error,
        }
    }

    /// The label of the state.
    pub fn label(self, strings: &Strings) -> &'static str {
        match self {
            Self::Waiting => strings.session_waiting,
            Self::Working => strings.session_working,
            Self::Sleeping => strings.session_sleeping,
            Self::Error => strings.session_error,
        }
    }
}

/// Side of the box every glyph is drawn in, at 100 %.
const GLYPH_PX: u16 = 13;

/// The glyph box side, for aligning text next to it.
pub fn glyph_size() -> Rems {
    px_rems(GLYPH_PX)
}

/// One turn of the working arc. Slow on purpose: it says "busy", it must
/// not pull the eye from the session that waits.
const SPIN: Duration = Duration::from_millis(1600);
/// The arc turns in this many jumps of 45° rather than smoothly: every
/// redraw of the arc redraws its whole view, and five redraws a second cost
/// a sixth of thirty while a 14 px arc still reads as turning.
pub const SPIN_STEPS: u8 = 8;
/// Time between two positions of the working arc.
pub const SPIN_STEP: Duration = Duration::from_millis(1600 / SPIN_STEPS as u64);

/// The position of the working arc `elapsed` after a shared start, so every
/// arc driven by the same clock stands at the same angle.
pub fn spin_step(elapsed: Duration) -> u8 {
    let step = elapsed.as_millis() / SPIN_STEP.as_millis();
    (step % u128::from(SPIN_STEPS)) as u8
}

fn glyph_frame() -> gpui_kit::Div {
    div()
        .flex_shrink_0()
        .size(glyph_size())
        .flex()
        .items_center()
        .justify_center()
}

/// The state glyph in its colour, on any surface. The working arc turns by
/// itself, unless the user asked Windows for less motion: GPUI then draws
/// the first frame and schedules no more (`App::reduce_motion`, which
/// `gpui_kit::init` reads from the system). Each arc schedules its own
/// redraws; a long list drives its arcs from one clock instead
/// ([`glyph_at_step`]).
pub fn glyph(status: SessionStatus, color: Hsla) -> AnyElement {
    match status.glyph().icon() {
        Some(name) if status == SessionStatus::Working => glyph_frame()
            .child(
                Icon::new(name)
                    .size(glyph_size())
                    .text_color(color)
                    .with_animation(
                        "working-spin",
                        // Phase-locked to one clock, so every working row
                        // turns together instead of in a ripple.
                        Animation::new(SPIN)
                            .repeat_synced()
                            .with_steps(usize::from(SPIN_STEPS)),
                        |icon, delta| icon.transform(Transformation::rotate(percentage(delta))),
                    ),
            )
            .into_any_element(),
        _ => glyph_at_step(status, color, 0),
    }
}

/// The state glyph with the working arc at position `step` of
/// [`SPIN_STEPS`]; it does not move by itself.
pub fn glyph_at_step(status: SessionStatus, color: Hsla, step: u8) -> AnyElement {
    let frame = glyph_frame();
    match status.glyph().icon() {
        None => frame.into_any_element(),
        Some(name) if status == SessionStatus::Working && step > 0 => {
            let turn = f32::from(step % SPIN_STEPS) / f32::from(SPIN_STEPS);
            frame
                .child(
                    Icon::new(name)
                        .size(glyph_size())
                        .text_color(color)
                        .transform(Transformation::rotate(percentage(turn))),
                )
                .into_any_element()
        }
        Some(name) => frame
            .child(Icon::new(name).size(glyph_size()).text_color(color))
            .into_any_element(),
    }
}

/// The state as a tag: glyph and word in the state's colour, no plate. The
/// word is medium, except a sleeping session's, which steps back.
pub fn badge(status: SessionStatus, strings: &Strings, tokens: &NavakTokens) -> AnyElement {
    let colors = status.colors(tokens);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px_rems(5))
        .text_color(colors.label_text)
        .text_role(tokens.font.caption)
        .when(status != SessionStatus::Sleeping, |tag| {
            tag.font_weight(tokens.font.strong.weight)
        })
        .child(glyph(status, colors.icon))
        .child(status.label(strings))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn every_state_has_its_own_shape() {
        let shapes: Vec<Glyph> = SessionStatus::ALL.iter().map(|s| s.glyph()).collect();
        for (i, a) in shapes.iter().enumerate() {
            for b in &shapes[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn the_arc_steps_round_once_per_turn() {
        assert_eq!(spin_step(Duration::ZERO), 0);
        assert_eq!(spin_step(SPIN_STEP - Duration::from_millis(1)), 0);
        assert_eq!(spin_step(SPIN_STEP), 1);
        assert_eq!(spin_step(SPIN), 0);
        assert_eq!(spin_step(SPIN + SPIN_STEP * 3), 3);
    }

    #[test]
    fn every_state_has_a_label_in_both_languages() {
        for language in [Language::English, Language::Russian] {
            for status in SessionStatus::ALL {
                assert!(!status.label(language.strings()).is_empty(), "{status:?}");
            }
        }
    }
}
