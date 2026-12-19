//! Navak's own dark and light themes and the role layer on top of them.
//!
//! Three layers: primitive colour scales (private to the theme data), roles
//! ([`NavakTokens`] for Navak code, the library `ThemeConfig` for library
//! components), and screens, which read roles only. A render reads them with
//! `cx.tokens()` next to `cx.theme()`.
//!
//! The mode is a [`ThemeChoice`]; with [`ThemeChoice::System`] the window
//! follows Windows' light or dark app mode, including changes made while it
//! runs (see [`follow_system`]), and switches to a third theme built from
//! the system colours when Windows is in a contrast theme (see
//! [`contrast`], [`refresh_system`]). The accent is Navak's or, adapted to
//! the contrast thresholds, the Windows accent ([`AccentChoice`]). The [`Density`] picks the type scale,
//! spacing and heights; the [`UiScale`] zooms the whole interface through the
//! window rem; grayscale replaces every colour by its grey for checks. All of
//! them switch without a restart.

pub mod accent;
pub mod color;
pub mod contrast;
mod data;
pub mod fonts;
pub mod metrics;
#[cfg(test)]
mod tests;
pub mod tint;
pub mod tokens;

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode};
use gpui_kit::{App, Global, Hsla, WindowAppearance};

pub use accent::{AccentChoice, AccentError, AccentRoles};
pub use contrast::{ContrastPalette, SystemColor};
pub use data::{ThemeData, ThemeDataError, ThemePair};
pub use fonts::{mono_font, ui_font};
pub use metrics::{
    Density, MONO_FONT, REFERENCE_REM_PX, TextRole, TextRoleStyle, Typography, UI_FONT, px_rems,
};
pub use tint::Tint;
pub use tokens::NavakTokens;

/// Which theme the user wants. Not stored on disk yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Follow Windows: its contrast theme when one is on, otherwise its
    /// light or dark app mode.
    #[default]
    System,
    /// Always dark.
    Dark,
    /// Always light.
    Light,
    /// The contrast theme even when Windows is not in one, for checks: the
    /// system's colours when it is, otherwise Windows' black contrast theme.
    HighContrast,
}

impl ThemeChoice {
    /// The light or dark mode for this choice while the system is in
    /// `system`. A contrast theme has its own mode, decided by its colours
    /// ([`ContrastPalette::mode`]); [`Appearance::mode`] accounts for it.
    pub fn resolve(self, system: ThemeMode) -> ThemeMode {
        match self {
            Self::System | Self::HighContrast => system,
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }
}

/// Where a colour role on screen comes from, for the gallery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleSource {
    /// Navak's theme file.
    Theme,
    /// A Windows system colour of the contrast theme.
    System(SystemColor),
    /// The Windows accent colour, adapted to the theme.
    SystemAccent,
}

/// Interface zoom: the window rem as a percentage of [`REFERENCE_REM_PX`].
/// Every Navak length is in rems, so it scales Navak's layout and the
/// library's rem-based components together; the density is independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiScale(u16);

impl UiScale {
    /// The steps offered, from the smallest.
    pub const STEPS: [Self; 6] = [
        Self(80),
        Self(90),
        Self(100),
        Self(110),
        Self(125),
        Self(150),
    ];

    /// 100 %: the rem every length is designed at.
    pub const DEFAULT: Self = Self(100);

    /// The zoom in percent.
    pub fn percent(self) -> u16 {
        self.0
    }

    /// The window rem at this zoom, in pixels.
    pub fn rem_px(self) -> f32 {
        REFERENCE_REM_PX * f32::from(self.0) / 100.
    }

    fn position(self) -> usize {
        Self::STEPS
            .iter()
            .position(|step| *step == self)
            .unwrap_or(2)
    }

    /// The next larger step; the largest stays.
    pub fn larger(self) -> Self {
        Self::STEPS[(self.position() + 1).min(Self::STEPS.len() - 1)]
    }

    /// The next smaller step; the smallest stays.
    pub fn smaller(self) -> Self {
        Self::STEPS[self.position().saturating_sub(1)]
    }
}

impl Default for UiScale {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The contrast theme in use: its colours and both halves built from them.
#[derive(Debug)]
struct ContrastTheme {
    palette: ContrastPalette,
    tokens: NavakTokens,
    config: Rc<ThemeConfig>,
}

/// The system accent adapted to the light and the dark theme, or why not.
type AccentPair = (
    Result<AccentRoles, AccentError>,
    Result<AccentRoles, AccentError>,
);

/// Both themes, the choice, the system mode and contrast theme, the accent,
/// the density, the zoom and the grayscale check: everything that decides
/// which roles are active. Plain data, so the selection logic is testable
/// without a window; the system readings are handed in by the caller.
#[derive(Debug)]
pub struct Appearance {
    themes: ThemePair,
    choice: ThemeChoice,
    system: ThemeMode,
    /// Windows' contrast colours while a contrast theme is on.
    system_contrast: Option<ContrastPalette>,
    accent: AccentChoice,
    /// The Windows accent, once read.
    system_accent: Option<Hsla>,
    /// The system accent adapted to (light, dark), or why it was refused.
    accent_roles: AccentPair,
    density: Density,
    scale: UiScale,
    grayscale: bool,
    /// The cast of the neutral colours.
    tint: Tint,
    /// The contrast theme on screen, if any.
    contrast: Option<ContrastTheme>,
    /// The roles on screen: the active theme's colours with the density's
    /// metrics. Kept resolved because every render reads it.
    active: NavakTokens,
    /// The library configs on screen (light, dark): the embedded ones, or
    /// copies with another rem, the accent or grey colours.
    configs: (Rc<ThemeConfig>, Rc<ThemeConfig>),
}

impl Appearance {
    /// Starts with `choice` while the system is in `system` without a
    /// contrast theme, with Navak's accent, at 100 % and in colour.
    pub fn new(
        themes: ThemePair,
        choice: ThemeChoice,
        system: ThemeMode,
        density: Density,
    ) -> Self {
        let active = themes.dark.tokens;
        let configs = (themes.light.config.clone(), themes.dark.config.clone());
        let mut appearance = Self {
            themes,
            choice,
            system,
            system_contrast: None,
            accent: AccentChoice::Navak,
            system_accent: None,
            accent_roles: (Err(AccentError::Achromatic), Err(AccentError::Achromatic)),
            density,
            scale: UiScale::DEFAULT,
            grayscale: false,
            tint: Tint::default(),
            contrast: None,
            active,
            configs,
        };
        appearance.refresh();
        appearance
    }

    /// The contrast colours to show, if the contrast theme is on screen.
    pub fn contrast_palette(&self) -> Option<ContrastPalette> {
        match self.choice {
            ThemeChoice::HighContrast => Some(
                self.system_contrast
                    .unwrap_or_else(ContrastPalette::windows_black),
            ),
            ThemeChoice::System => self.system_contrast,
            ThemeChoice::Dark | ThemeChoice::Light => None,
        }
    }

    /// Whether the contrast theme is on screen.
    pub fn is_high_contrast(&self) -> bool {
        self.contrast.is_some()
    }

    /// Whether the contrast theme on screen is the built-in copy of Windows'
    /// black theme rather than the system's colours.
    pub fn contrast_is_builtin(&self) -> bool {
        self.is_high_contrast() && self.system_contrast.is_none()
    }

    /// Rebuilds everything derived after any input changed.
    fn refresh(&mut self) {
        self.rebuild_contrast();
        self.rebuild_accent();
        self.resolve();
        self.rebuild_configs();
    }

    fn rebuild_contrast(&mut self) {
        let Some(palette) = self.contrast_palette() else {
            self.contrast = None;
            return;
        };
        if self
            .contrast
            .as_ref()
            .is_some_and(|theme| theme.palette == palette)
        {
            return;
        }
        let base = if palette.mode().is_dark() {
            &self.themes.dark.config
        } else {
            &self.themes.light.config
        };
        let built = contrast::tokens(&palette)
            .and_then(|tokens| Ok((tokens, contrast::config(&palette, base)?)));
        self.contrast = match built {
            Ok((tokens, config)) => Some(ContrastTheme {
                palette,
                tokens,
                config: Rc::new(config),
            }),
            Err(error) => {
                // Pure code over fixed keys, covered by tests; keep the
                // ordinary theme rather than fail.
                tracing::error!(%error, "cannot build the high contrast theme");
                None
            }
        };
    }

    fn rebuild_accent(&mut self) {
        let source = match self.accent {
            AccentChoice::System => self.system_accent,
            other => other.preset(),
        };
        let cast = self.tint.cast();
        let derive = |tokens: &NavakTokens| match source {
            // Derived against the tinted surfaces it will sit on.
            Some(color) => accent::derive(color, &cast.map_or(*tokens, |cast| tokens.tinted(cast))),
            // Not asked for: the reason is never shown.
            None => Err(AccentError::Achromatic),
        };
        let roles = (
            derive(&self.themes.light.tokens),
            derive(&self.themes.dark.tokens),
        );
        if self.accent == AccentChoice::System && roles != self.accent_roles {
            for (mode, result) in [("light", &roles.0), ("dark", &roles.1)] {
                if let Err(error) = result {
                    tracing::warn!(mode, %error, "system accent refused, keeping Navak's accent");
                }
            }
        }
        self.accent_roles = roles;
    }

    /// The accent roles for `mode`, when the system accent is in use there.
    fn accent_for(&self, mode: ThemeMode) -> Option<&AccentRoles> {
        if self.contrast.is_some() || self.accent == AccentChoice::Navak {
            return None;
        }
        let roles = if mode.is_dark() {
            &self.accent_roles.1
        } else {
            &self.accent_roles.0
        };
        roles.as_ref().ok()
    }

    fn resolve(&mut self) {
        let colours = match &self.contrast {
            Some(theme) => theme.tokens,
            None => {
                let mode = self.mode();
                let base = if mode.is_dark() {
                    self.themes.dark.tokens
                } else {
                    self.themes.light.tokens
                };
                let base = match self.tint.cast() {
                    Some(cast) => base.tinted(cast),
                    None => base,
                };
                match self.accent_for(mode) {
                    Some(roles) => roles.apply(base),
                    None => base,
                }
            }
        };
        let colours = if self.grayscale {
            colours.grayscale()
        } else {
            colours
        };
        self.active = colours.with_density(self.density);
    }

    /// Rebuilds the library configs. Without a zoom, accent, contrast theme
    /// or grayscale it keeps the embedded configs, so a normal start copies
    /// nothing.
    fn rebuild_configs(&mut self) {
        let (rem_px, grayscale) = (self.scale.rem_px(), self.grayscale);
        let slot = |mode: ThemeMode, own: &Rc<ThemeConfig>| {
            let base = match &self.contrast {
                Some(theme) if theme.palette.mode() == mode => &theme.config,
                _ => own,
            };
            let overrides = self
                .accent_for(mode)
                .map(AccentRoles::library_overrides)
                .unwrap_or_default();
            // The contrast theme keeps the system's own colours.
            let cast = self.contrast.is_none().then(|| self.tint.cast()).flatten();
            if self.scale == UiScale::DEFAULT
                && !grayscale
                && overrides.is_empty()
                && cast.is_none()
            {
                return base.clone();
            }
            match data::derive_config_cast(base, rem_px, grayscale, &overrides, cast) {
                Ok(config) => Rc::new(config),
                Err(error) => {
                    // The embedded data is covered by tests; keep the
                    // colour theme rather than fail the switch.
                    tracing::error!(%error, "cannot derive a theme config");
                    base.clone()
                }
            }
        };
        self.configs = (
            slot(ThemeMode::Light, &self.themes.light.config),
            slot(ThemeMode::Dark, &self.themes.dark.config),
        );
    }

    /// The density on screen.
    pub fn density(&self) -> Density {
        self.density
    }

    /// Records a new density; returns whether it changed.
    pub fn set_density(&mut self, density: Density) -> bool {
        let changed = self.density != density;
        self.density = density;
        self.resolve();
        changed
    }

    /// The zoom on screen.
    pub fn scale(&self) -> UiScale {
        self.scale
    }

    /// Records a new zoom; returns whether it changed.
    pub fn set_scale(&mut self, scale: UiScale) -> bool {
        let changed = self.scale != scale;
        if changed {
            self.scale = scale;
            self.rebuild_configs();
        }
        changed
    }

    /// Whether every colour is shown as grey.
    pub fn grayscale(&self) -> bool {
        self.grayscale
    }

    /// Records the grayscale check; returns whether it changed.
    pub fn set_grayscale(&mut self, grayscale: bool) -> bool {
        let changed = self.grayscale != grayscale;
        if changed {
            self.grayscale = grayscale;
            self.refresh();
        }
        changed
    }

    /// The cast of the neutral colours.
    pub fn tint(&self) -> Tint {
        self.tint
    }

    /// Records a new cast; returns whether it changed.
    pub fn set_tint(&mut self, tint: Tint) -> bool {
        let changed = self.tint != tint;
        if changed {
            self.tint = tint;
            self.refresh();
        }
        changed
    }

    /// The accent choice.
    pub fn accent(&self) -> AccentChoice {
        self.accent
    }

    /// Why the system accent is not on screen although it was chosen: it
    /// was not read, or it was refused for the mode on screen.
    pub fn accent_refused(&self) -> Option<AccentError> {
        if self.accent != AccentChoice::System || self.contrast.is_some() {
            return None;
        }
        if self.system_accent.is_none() {
            return Some(AccentError::NoLightness);
        }
        let roles = if self.mode().is_dark() {
            &self.accent_roles.1
        } else {
            &self.accent_roles.0
        };
        roles.as_ref().err().copied()
    }

    /// Records the accent choice; returns whether it changed.
    pub fn set_accent(&mut self, accent: AccentChoice) -> bool {
        let changed = self.accent != accent;
        if changed {
            self.accent = accent;
            self.refresh();
        }
        changed
    }

    /// Records the Windows accent colour; returns whether it changed.
    pub fn observe_system_accent(&mut self, color: Option<Hsla>) -> bool {
        let changed = self.system_accent != color;
        if changed {
            self.system_accent = color;
            self.refresh();
        }
        changed
    }

    /// Records whether Windows is in a contrast theme and its colours;
    /// returns whether they changed.
    pub fn observe_system_contrast(&mut self, palette: Option<ContrastPalette>) -> bool {
        let changed = self.system_contrast != palette;
        if changed {
            self.system_contrast = palette;
            self.refresh();
        }
        changed
    }

    /// Where the role `name` on screen comes from.
    pub fn role_source(&self, name: &str) -> RoleSource {
        if self.contrast.is_some() {
            return contrast::role_source(name).map_or(RoleSource::Theme, RoleSource::System);
        }
        if self.accent == AccentChoice::System
            && self.accent_for(self.mode()).is_some()
            && AccentRoles::ROLES.contains(&name)
        {
            return RoleSource::SystemAccent;
        }
        RoleSource::Theme
    }

    /// The choice on screen.
    pub fn choice(&self) -> ThemeChoice {
        self.choice
    }

    /// The mode on screen: the contrast theme's own, or the choice's.
    pub fn mode(&self) -> ThemeMode {
        match &self.contrast {
            Some(theme) => theme.palette.mode(),
            None => self.choice.resolve(self.system),
        }
    }

    /// The roles on screen.
    pub fn tokens(&self) -> &NavakTokens {
        &self.active
    }

    /// Records a new choice; returns whether the theme on screen may have
    /// changed.
    pub fn choose(&mut self, choice: ThemeChoice) -> bool {
        let before = (self.mode(), self.is_high_contrast());
        self.choice = choice;
        self.refresh();
        (self.mode(), self.is_high_contrast()) != before
    }

    /// Records a new system mode; returns whether the mode on screen changed.
    pub fn observe_system(&mut self, system: ThemeMode) -> bool {
        let before = self.mode();
        self.system = system;
        self.refresh();
        self.mode() != before
    }

    /// The library configs on screen: (light, dark).
    pub fn configs(&self) -> (Rc<ThemeConfig>, Rc<ThemeConfig>) {
        self.configs.clone()
    }
}

impl Global for Appearance {}

/// Read access to the active roles, next to the library's `cx.theme()`.
pub trait ActiveTokens {
    /// The roles of the theme on screen.
    fn tokens(&self) -> &NavakTokens;
    /// Everything that decides them.
    fn appearance(&self) -> &Appearance;
}

impl ActiveTokens for App {
    #[inline]
    fn tokens(&self) -> &NavakTokens {
        self.global::<Appearance>().tokens()
    }

    #[inline]
    fn appearance(&self) -> &Appearance {
        self.global::<Appearance>()
    }
}

/// Parses the compiled-in themes. Pure: no disk, no system calls.
pub fn embedded_themes() -> Result<ThemePair, ThemeDataError> {
    data::embedded()
}

/// Installs both themes and shows the one `choice` asks for.
///
/// `system` is the window's appearance: GPUI reads it once when it creates
/// the window, so passing `window.appearance()` costs no extra system call.
/// Whether Windows is in a contrast theme costs one `SystemParametersInfo`
/// call; its colours are read only when it is. Call after `gpui_kit::init`
/// and before the first frame.
pub fn install(
    themes: ThemePair,
    choice: ThemeChoice,
    density: Density,
    system: WindowAppearance,
    cx: &mut App,
) {
    let mut appearance = Appearance::new(themes, choice, system.into(), density);
    appearance.observe_system_contrast(read_system_contrast());
    cx.set_global(appearance);
    reload_library_theme(cx);
}

fn read_system_contrast() -> Option<ContrastPalette> {
    match navak_win::appearance::high_contrast() {
        Ok(true) => Some(ContrastPalette::from_system(
            navak_win::appearance::system_colors(),
        )),
        Ok(false) => None,
        Err(error) => {
            tracing::warn!(%error, "cannot tell whether high contrast is on");
            None
        }
    }
}

fn read_system_accent() -> Option<Hsla> {
    match navak_win::appearance::accent_color() {
        Ok(color) => Some(
            gpui_kit::rgb(
                (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b),
            )
            .into(),
        ),
        Err(error) => {
            tracing::warn!(%error, "cannot read the system accent, keeping Navak's accent");
            None
        }
    }
}

/// Applies a new system appearance; does nothing unless the choice follows
/// the system and what is on screen actually changes.
pub fn follow_system(system: WindowAppearance, cx: &mut App) {
    if cx.has_global::<Appearance>() && cx.global_mut::<Appearance>().observe_system(system.into())
    {
        reload_library_theme(cx);
    }
}

/// Re-reads the contrast theme and, when it is in use, the accent colour.
///
/// GPUI forwards only the light/dark switch of `WM_SETTINGCHANGE`; turning
/// a contrast theme on or off (`SPI_SETHIGHCONTRAST`) and changing the
/// accent arrive as messages it keeps to itself. Windows changes both from
/// Settings or a confirmation dialog, which take the focus, so the window
/// calls this when it is activated again: one cheap system call, no polling.
pub fn refresh_system(cx: &mut App) {
    if !cx.has_global::<Appearance>() {
        return;
    }
    let palette = read_system_contrast();
    let mut changed = cx
        .global_mut::<Appearance>()
        .observe_system_contrast(palette);
    if cx.global::<Appearance>().accent() == AccentChoice::System {
        let color = read_system_accent();
        changed |= cx.global_mut::<Appearance>().observe_system_accent(color);
    }
    if changed {
        reload_library_theme(cx);
    }
}

/// Applies a new choice.
pub fn choose(choice: ThemeChoice, cx: &mut App) {
    if !cx.has_global::<Appearance>() || cx.global::<Appearance>().choice() == choice {
        return;
    }
    if cx.global_mut::<Appearance>().choose(choice) {
        reload_library_theme(cx);
    } else {
        // The selected settings segment changes even if "system" resolves to the same mode.
        cx.refresh_windows();
    }
}

/// Uses Navak's accent or the system's. The system accent is read each
/// time it is chosen; if it cannot be read or adapted, Navak's stays and
/// the reason goes to the log.
pub fn set_accent(accent: AccentChoice, cx: &mut App) {
    if !cx.has_global::<Appearance>() {
        return;
    }
    let mut changed = false;
    if accent == AccentChoice::System {
        let color = read_system_accent();
        changed |= cx.global_mut::<Appearance>().observe_system_accent(color);
    }
    changed |= cx.global_mut::<Appearance>().set_accent(accent);
    if changed {
        reload_library_theme(cx);
    }
}

/// Applies a new cast of the neutral colours to Navak's and the library's.
pub fn set_tint(tint: Tint, cx: &mut App) {
    if cx.has_global::<Appearance>() && cx.global_mut::<Appearance>().set_tint(tint) {
        reload_library_theme(cx);
    }
}

/// Applies a new density. Only Navak's own roles change: the library rem
/// stays at the zoom, library controls follow through
/// [`NavakTokens::control`] (see DECISIONS).
pub fn set_density(density: Density, cx: &mut App) {
    if cx.has_global::<Appearance>() && cx.global_mut::<Appearance>().set_density(density) {
        cx.refresh_windows();
    }
}

/// Applies a new interface zoom to Navak's roles and library components.
pub fn set_scale(scale: UiScale, cx: &mut App) {
    if cx.has_global::<Appearance>() && cx.global_mut::<Appearance>().set_scale(scale) {
        reload_library_theme(cx);
    }
}

/// Shows every colour, Navak's and the library's, as its grey, or back.
pub fn set_grayscale(grayscale: bool, cx: &mut App) {
    if cx.has_global::<Appearance>() && cx.global_mut::<Appearance>().set_grayscale(grayscale) {
        reload_library_theme(cx);
    }
}

/// Hands the configs on screen to the library and loads the one of the mode.
fn reload_library_theme(cx: &mut App) {
    let appearance = cx.global::<Appearance>();
    let (light, dark) = appearance.configs();
    let mode = appearance.mode();
    // Direct writes are enough here: `change` right after loads the config
    // of `mode` from these fields (even when the mode is already current),
    // keeps the rest of the theme in step, the rem included, and refreshes
    // every window, so views that read `cx.tokens()` repaint too.
    let theme = Theme::global_mut(cx);
    theme.light_theme = light;
    theme.dark_theme = dark;
    Theme::change(mode, None, cx);
}
