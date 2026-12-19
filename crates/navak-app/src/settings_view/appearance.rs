//! The appearance section: the theme, the accent and the cast of the
//! neutrals. Each choice runs the same command as the palette's
//! (`look::ThemeDark` and the rest), so it applies at once and is
//! remembered in the same file.

use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::{
    Action, AnyElement, App, Context, Div, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
};

use super::SettingsView;
use super::section::{Section, SectionCx, group, row, segment, segments};
use super::strings::SettingsStrings;
use crate::theme::{
    AccentChoice, ActiveTokens as _, NavakTokens, TextRoleStyle as _, ThemeChoice, Tint, px_rems,
};

/// The themes, in the order shown.
pub const THEMES: [ThemeChoice; 3] = [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System];
/// The accents, in the order shown.
pub const ACCENTS: [AccentChoice; 6] = [
    AccentChoice::Navak,
    AccentChoice::Teal,
    AccentChoice::Violet,
    AccentChoice::Green,
    AccentChoice::Rose,
    AccentChoice::System,
];
/// The casts, in the order shown.
pub const TINTS: [Tint; 3] = Tint::ALL;

/// Every option of the section, in keyboard order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// A theme.
    Theme(ThemeChoice),
    /// An accent.
    Accent(AccentChoice),
    /// A cast of the neutrals.
    Tint(Tint),
}

/// The options in keyboard order: the themes, the accents, the casts.
pub fn choices() -> Vec<Choice> {
    THEMES
        .iter()
        .map(|&t| Choice::Theme(t))
        .chain(ACCENTS.iter().map(|&a| Choice::Accent(a)))
        .chain(TINTS.iter().map(|&t| Choice::Tint(t)))
        .collect()
}

/// The palette command that makes `choice`.
pub fn action_of(choice: Choice) -> Box<dyn Action> {
    use crate::look::*;
    match choice {
        Choice::Theme(ThemeChoice::Dark) => Box::new(ThemeDark),
        Choice::Theme(ThemeChoice::Light) => Box::new(ThemeLight),
        // The contrast mode is a check mode, not offered here.
        Choice::Theme(ThemeChoice::System | ThemeChoice::HighContrast) => Box::new(ThemeSystem),
        Choice::Accent(AccentChoice::Navak) => Box::new(AccentIris),
        Choice::Accent(AccentChoice::Teal) => Box::new(AccentTeal),
        Choice::Accent(AccentChoice::Violet) => Box::new(AccentViolet),
        Choice::Accent(AccentChoice::Green) => Box::new(AccentGreen),
        Choice::Accent(AccentChoice::Rose) => Box::new(AccentRose),
        Choice::Accent(AccentChoice::System) => Box::new(AccentSystem),
        Choice::Tint(Tint::Graphite) => Box::new(TintGraphite),
        Choice::Tint(Tint::Neutral) => Box::new(TintNeutral),
        Choice::Tint(Tint::Warm) => Box::new(TintWarm),
    }
}

/// The appearance section.
#[derive(Debug, Default)]
pub struct Appearance;

impl Section for Appearance {
    fn id(&self) -> &'static str {
        "appearance"
    }

    fn icon(&self) -> Icon {
        Icon::new(IconName::Palette)
    }

    fn title(&self, s: &SettingsStrings) -> &'static str {
        s.appearance
    }

    fn hint(&self, s: &SettingsStrings) -> &'static str {
        s.appearance_hint
    }

    fn options(&self, _: &App) -> usize {
        THEMES.len() + ACCENTS.len() + TINTS.len()
    }

    fn activate(&mut self, option: usize, window: &mut Window, cx: &mut Context<SettingsView>) {
        if let Some(choice) = choices().get(option) {
            window.dispatch_action(action_of(*choice), cx);
        }
    }

    fn render(
        &mut self,
        scx: &SectionCx,
        _window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let t = scx.tokens;
        let s = &scx.strings.settings;
        let (theme, accent, tint) = {
            let appearance = cx.appearance();
            (appearance.choice(), appearance.accent(), appearance.tint())
        };
        let themes = track(
            scx,
            0,
            THEMES
                .iter()
                .zip(s.themes)
                .map(|(&c, label)| (label, c == theme))
                .collect(),
            cx,
        );
        // Swatches with the chosen one's name: six labels do not fit a row.
        let chosen_name = ACCENTS
            .iter()
            .zip(s.accents)
            .find(|(a, _)| **a == accent)
            .map_or("", |(_, name)| name);
        let mut swatches = h_flex().gap(px_rems(6)).items_center();
        for (offset, (&a, name)) in ACCENTS.iter().zip(s.accents).enumerate() {
            let index = THEMES.len() + offset;
            // The system's accent has no colour of its own to show until
            // chosen; then it is the one on screen.
            let color = a.preset().unwrap_or(if a == accent {
                t.accent.solid
            } else {
                t.text.tertiary
            });
            swatches = swatches.child(
                swatch(
                    t,
                    ("settings-accent", index),
                    color,
                    a == accent,
                    scx.focused(index),
                )
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(name).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate_option(index, window, cx);
                })),
            );
        }
        let accents = h_flex()
            .gap(px_rems(12))
            .items_center()
            .child(
                div()
                    .text_role(t.font.body)
                    .text_color(t.text.secondary)
                    .child(chosen_name),
            )
            .child(swatches);
        let tints = track(
            scx,
            THEMES.len() + ACCENTS.len(),
            TINTS
                .iter()
                .zip(s.tints)
                .map(|(&c, label)| (label, c == tint))
                .collect(),
            cx,
        );
        v_flex()
            .gap(px_rems(16))
            .child(group(
                t,
                vec![
                    row(t, s.theme, Some(s.theme_hint.into()), themes).into_any_element(),
                    row(t, s.accent, Some(s.accent_hint.into()), accents).into_any_element(),
                    row(t, s.tint, Some(s.tint_hint.into()), tints).into_any_element(),
                ],
            ))
            .into_any_element()
    }
}

/// A segmented choice of `labels` (with whether each is chosen), its
/// options numbered from `first`.
fn track(
    scx: &SectionCx,
    first: usize,
    labels: Vec<(&'static str, bool)>,
    cx: &mut Context<SettingsView>,
) -> Div {
    let t = scx.tokens;
    let mut track = segments(t);
    for (offset, (label, on)) in labels.into_iter().enumerate() {
        let index = first + offset;
        track = track.child(
            segment(
                t,
                ("settings-look", index),
                label,
                None,
                on,
                scx.focused(index),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.activate_option(index, window, cx)),
            ),
        );
    }
    track
}

/// A round swatch of `color`: a ring round the chosen one, the focus ring
/// under the keyboard cursor.
fn swatch(
    t: &NavakTokens,
    id: impl Into<gpui_kit::ElementId>,
    color: Hsla,
    on: bool,
    focused: bool,
) -> Stateful<Div> {
    let ring = if focused {
        t.border.focus
    } else if on {
        t.text.primary
    } else {
        gpui_kit::transparent_black()
    };
    div()
        .id(id)
        .flex_none()
        .size(px_rems(24))
        .p(px_rems(2))
        .rounded_full()
        .border_2()
        .border_color(ring)
        .cursor_pointer()
        .child(div().size_full().rounded_full().bg(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_choice_has_its_own_command() {
        let all = choices();
        assert_eq!(all.len(), 12);
        let mut names: Vec<&str> = all.iter().map(|c| action_of(*c).name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all.len(), "two choices run one command");
    }

    #[test]
    fn the_options_are_in_drawing_order() {
        let all = choices();
        assert_eq!(all[0], Choice::Theme(ThemeChoice::Dark));
        assert_eq!(all[3], Choice::Accent(AccentChoice::Navak));
        assert_eq!(all[11], Choice::Tint(Tint::Warm));
    }
}
