//! How the window looks, chosen from the palette and remembered: the
//! theme (dark, light, the system's), the accent colour and the cast of the
//! neutral colours.
//!
//! The choices live in `window/appearance.json` under the data folder. It is
//! read before the first frame. A background worker saves local changes and observes
//! appearance exchanges while the window is open. Each startup flag overrides its field
//! until the user explicitly makes another choice.

use std::path::{Path, PathBuf};
mod persist;

use navak_core::appearance::UiTheme;
use navak_remote::theme::LookEdit;

use gpui_kit::{App, Global};
use serde_json::Value;

use crate::theme::{self, AccentChoice, ThemeChoice, Tint};

gpui_kit::actions!(
    look,
    [
        /// Always the dark theme.
        ThemeDark,
        /// Always the light theme.
        ThemeLight,
        /// Follow Windows' light or dark mode.
        ThemeSystem,
        /// Navak's own blue accent.
        AccentIris,
        /// A teal accent.
        AccentTeal,
        /// A violet accent.
        AccentViolet,
        /// A green accent.
        AccentGreen,
        /// A rose accent.
        AccentRose,
        /// The Windows accent colour.
        AccentSystem,
        /// Cool graphite neutrals, as the themes are written.
        TintGraphite,
        /// Pure grey neutrals.
        TintNeutral,
        /// Warm grey neutrals.
        TintWarm,
    ]
);

/// What the user chose; `None` is the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// Dark, light or the system's.
    pub theme: Option<ThemeChoice>,
    /// The accent.
    pub accent: Option<AccentChoice>,
    /// The cast of the neutrals.
    pub tint: Option<Tint>,
}

/// Where the choices live under the data folder.
pub fn path_in(data_dir: &Path) -> PathBuf {
    navak_remote::theme::appearance_path(data_dir)
}

fn preference(choice: ThemeChoice) -> Option<UiTheme> {
    match choice {
        ThemeChoice::System => Some(UiTheme::System),
        ThemeChoice::Dark => Some(UiTheme::Dark),
        ThemeChoice::Light => Some(UiTheme::Light),
        // A check mode, never remembered.
        ThemeChoice::HighContrast => None,
    }
}

fn theme_of(name: &str) -> Option<ThemeChoice> {
    match name {
        "system" => Some(ThemeChoice::System),
        "dark" => Some(ThemeChoice::Dark),
        "light" => Some(ThemeChoice::Light),
        _ => None,
    }
}

/// The name of an accent in the file and on the command line.
pub fn accent_name(accent: AccentChoice) -> &'static str {
    match accent {
        AccentChoice::Navak => "iris",
        AccentChoice::Teal => "teal",
        AccentChoice::Violet => "violet",
        AccentChoice::Green => "green",
        AccentChoice::Rose => "rose",
        AccentChoice::System => "system",
    }
}

/// The accent called `name`; `navak` is the old name of the default.
pub fn accent_of(name: &str) -> Option<AccentChoice> {
    match name {
        "iris" | "navak" => Some(AccentChoice::Navak),
        "teal" => Some(AccentChoice::Teal),
        "violet" => Some(AccentChoice::Violet),
        "green" => Some(AccentChoice::Green),
        "rose" => Some(AccentChoice::Rose),
        "system" => Some(AccentChoice::System),
        _ => None,
    }
}

/// The name of a cast in the file and on the command line.
pub fn tint_name(tint: Tint) -> &'static str {
    match tint {
        Tint::Graphite => "graphite",
        Tint::Neutral => "neutral",
        Tint::Warm => "warm",
    }
}

/// The cast called `name`.
pub fn tint_of(name: &str) -> Option<Tint> {
    Tint::ALL.into_iter().find(|tint| tint_name(*tint) == name)
}

/// The choices in `text`; unknown or missing values are the defaults.
pub fn parse(text: &str) -> Saved {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Saved::default();
    };
    let field = |name: &str| value.get(name).and_then(Value::as_str);
    Saved {
        theme: field("theme").and_then(theme_of),
        accent: field("accent").and_then(accent_of),
        tint: field("tint").and_then(tint_of),
    }
}

/// The choices stored at `path`; the defaults when it cannot be read.
pub fn read(path: &Path) -> Saved {
    std::fs::read_to_string(path)
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// File changes reach the interface only after the most recent local choice has been
/// processed. A startup override is released independently for each field.
struct Store {
    edits: Option<tokio::sync::mpsc::UnboundedSender<persist::Request>>,
    generation: u64,
    overrides: Saved,
}

impl Global for Store {}

/// Registers settings and palette actions and observes the saved appearance while the window is open.
pub fn bind(path: Option<PathBuf>, overrides: Saved, cx: &mut App) {
    let edits = path.map(|path| persist::start(path, cx, persist::watch_file));
    bind_actions(edits, overrides, cx);
}

fn bind_actions(
    edits: Option<tokio::sync::mpsc::UnboundedSender<persist::Request>>,
    overrides: Saved,
    cx: &mut App,
) {
    cx.set_global(Store {
        edits,
        generation: 0,
        overrides,
    });
    cx.on_action(|_: &ThemeDark, cx| choose_theme(ThemeChoice::Dark, cx));
    cx.on_action(|_: &ThemeLight, cx| choose_theme(ThemeChoice::Light, cx));
    cx.on_action(|_: &ThemeSystem, cx| choose_theme(ThemeChoice::System, cx));
    cx.on_action(|_: &AccentIris, cx| choose_accent(AccentChoice::Navak, cx));
    cx.on_action(|_: &AccentTeal, cx| choose_accent(AccentChoice::Teal, cx));
    cx.on_action(|_: &AccentViolet, cx| choose_accent(AccentChoice::Violet, cx));
    cx.on_action(|_: &AccentGreen, cx| choose_accent(AccentChoice::Green, cx));
    cx.on_action(|_: &AccentRose, cx| choose_accent(AccentChoice::Rose, cx));
    cx.on_action(|_: &AccentSystem, cx| choose_accent(AccentChoice::System, cx));
    cx.on_action(|_: &TintGraphite, cx| choose_tint(Tint::Graphite, cx));
    cx.on_action(|_: &TintNeutral, cx| choose_tint(Tint::Neutral, cx));
    cx.on_action(|_: &TintWarm, cx| choose_tint(Tint::Warm, cx));
}

fn choose_theme(choice: ThemeChoice, cx: &mut App) {
    theme::choose(choice, cx);
    remember(
        LookEdit {
            theme: preference(choice),
            ..LookEdit::default()
        },
        cx,
    );
}

fn choose_accent(accent: AccentChoice, cx: &mut App) {
    theme::set_accent(accent, cx);
    remember(
        LookEdit {
            accent: Some(accent_name(accent)),
            ..LookEdit::default()
        },
        cx,
    );
}

fn choose_tint(tint: Tint, cx: &mut App) {
    theme::set_tint(tint, cx);
    remember(
        LookEdit {
            tint: Some(tint_name(tint)),
            ..LookEdit::default()
        },
        cx,
    );
}

fn remember(edit: LookEdit, cx: &mut App) {
    if !cx.has_global::<Store>() {
        return;
    }
    let store = cx.global_mut::<Store>();
    if edit.theme.is_some() {
        store.overrides.theme = None;
    }
    if edit.accent.is_some() {
        store.overrides.accent = None;
    }
    if edit.tint.is_some() {
        store.overrides.tint = None;
    }
    store.generation = store.generation.wrapping_add(1);
    if let Some(sender) = &store.edits {
        let _ = sender.send(persist::Request::Edit {
            edit,
            generation: store.generation,
        });
    }
}

fn apply_observed(generation: u64, saved: Saved, cx: &mut App) {
    use theme::ActiveTokens as _;
    let store = cx.global::<Store>();
    if generation != store.generation || !cx.has_global::<theme::Appearance>() {
        return;
    }
    let active = cx.appearance();
    let current = Saved {
        theme: Some(active.choice()),
        accent: Some(active.accent()),
        tint: Some(active.tint()),
    };
    let changes = saved.changes_since(current, store.overrides);
    if let Some(choice) = changes.theme {
        theme::choose(choice, cx);
    }
    if let Some(accent) = changes.accent {
        theme::set_accent(accent, cx);
    }
    if let Some(tint) = changes.tint {
        theme::set_tint(tint, cx);
    }
}

impl Saved {
    fn changes_since(self, current: Self, overrides: Self) -> Self {
        Self {
            theme: self
                .theme
                .filter(|_| overrides.theme.is_none() && self.theme != current.theme),
            accent: self
                .accent
                .filter(|_| overrides.accent.is_none() && self.accent != current.accent),
            tint: self
                .tint
                .filter(|_| overrides.tint.is_none() && self.tint != current.tint),
        }
    }
}

#[cfg(test)]
mod window_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choices_survive_the_file() {
        let saved = Saved {
            theme: Some(ThemeChoice::Light),
            accent: Some(AccentChoice::Violet),
            tint: Some(Tint::Warm),
        };
        assert_eq!(
            parse(r#"{"theme":"light","accent":"violet","tint":"warm"}"#),
            saved
        );
    }

    #[test]
    fn duplicate_observations_and_legacy_accent_alias_do_not_repaint() {
        let current = parse(r#"{"theme":"dark","accent":"iris","tint":"neutral"}"#);
        let legacy = parse(r#"{"theme":"dark","accent":"navak","tint":"neutral"}"#);
        assert_eq!(
            legacy.changes_since(current, Saved::default()),
            Saved::default()
        );
        let warm = Saved {
            tint: Some(Tint::Warm),
            ..legacy
        };
        assert_eq!(
            warm.changes_since(current, Saved::default()),
            Saved {
                tint: Some(Tint::Warm),
                ..Saved::default()
            }
        );
    }

    #[test]
    fn a_broken_or_unknown_file_gives_the_defaults() {
        assert_eq!(parse("not json"), Saved::default());
        let odd = parse(r#"{"theme":"sepia","accent":"gold","tint":7}"#);
        assert_eq!(odd, Saved::default());
    }

    #[test]
    fn the_contrast_check_mode_is_never_remembered() {
        assert_eq!(preference(ThemeChoice::HighContrast), None);
    }
}
