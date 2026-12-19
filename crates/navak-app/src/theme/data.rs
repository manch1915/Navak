//! The embedded theme file and how it becomes library themes and Navak roles.
//!
//! The file is a library `ThemeSet` with two extra sections per theme:
//! `palette`, the primitive colour scales, and `navak`, the Navak roles.
//! Values in `colors` and `navak` may name a primitive as `@gray.3`; the
//! primitives never leave this module, so code can only see roles.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::Hsla;
use gpui_kit::component::{ThemeConfig, ThemeMode, try_parse_color};
use serde_json::{Map, Value};

use super::color;
use super::tokens::NavakTokens;

/// Compiled in: nothing is read from disk before the first frame.
const EMBEDDED: &str = include_str!("../../themes/navak.json");

/// Why the theme data could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ThemeDataError {
    /// The text is not valid JSON or does not match the library schema.
    #[error("theme data is not valid: {0}")]
    Json(#[from] serde_json::Error),
    /// The file has no `themes` list, or an entry is not an object.
    #[error("theme data has no list of theme objects")]
    NoThemes,
    /// A theme lacks a section this module needs.
    #[error("theme {theme:?} has no {section:?} section")]
    MissingSection {
        /// Theme name.
        theme: String,
        /// The missing section.
        section: &'static str,
    },
    /// A value names a primitive the palette does not have.
    #[error("theme {theme:?}: {key:?} refers to unknown primitive {value:?}")]
    UnknownPrimitive {
        /// Theme name.
        theme: String,
        /// Key holding the reference.
        key: String,
        /// The reference.
        value: String,
    },
    /// A value is not a colour the library can parse.
    #[error("theme {theme:?}: {key:?} is not a colour: {value:?}")]
    BadColor {
        /// Theme name.
        theme: String,
        /// Key holding the value.
        key: String,
        /// The value.
        value: String,
    },
    /// The `navak` section lacks a role.
    #[error("theme {theme:?} has no role {role:?}")]
    MissingRole {
        /// Theme name.
        theme: String,
        /// The missing role.
        role: String,
    },
    /// The `navak` section has a role no code knows: most likely a typo.
    #[error("theme {theme:?} has unknown roles: {roles:?}")]
    UnknownRoles {
        /// Theme name.
        theme: String,
        /// The unknown roles.
        roles: Vec<String>,
    },
    /// There is not exactly one theme for this mode.
    #[error("theme data needs exactly one {0:?} theme")]
    ModeCount(ThemeMode),
}

/// One theme: the library half and the Navak half.
#[derive(Debug)]
pub struct ThemeData {
    /// What the library components read.
    pub config: Rc<ThemeConfig>,
    /// What Navak code reads.
    pub tokens: NavakTokens,
}

/// The dark and the light theme.
#[derive(Debug)]
pub struct ThemePair {
    /// Dark theme.
    pub dark: ThemeData,
    /// Light theme.
    pub light: ThemeData,
}

/// The resolved `navak` section of one theme, consumed role by role.
pub(crate) struct RoleMap {
    theme: String,
    roles: HashMap<String, Hsla>,
}

impl RoleMap {
    /// Roles of `theme` built in code rather than read from the file.
    pub(crate) fn new(theme: &str, roles: HashMap<String, Hsla>) -> Self {
        Self {
            theme: theme.to_owned(),
            roles,
        }
    }

    /// Removes and returns a role.
    pub(crate) fn take(&mut self, role: &str) -> Result<Hsla, ThemeDataError> {
        self.roles
            .remove(role)
            .ok_or_else(|| ThemeDataError::MissingRole {
                theme: self.theme.clone(),
                role: role.to_owned(),
            })
    }
}

/// Parses the compiled-in themes.
pub(crate) fn embedded() -> Result<ThemePair, ThemeDataError> {
    parse(EMBEDDED)
}

/// Parses a theme file in the embedded format.
pub(crate) fn parse(json: &str) -> Result<ThemePair, ThemeDataError> {
    let root: Value = serde_json::from_str(json)?;
    let themes = root
        .get("themes")
        .and_then(Value::as_array)
        .ok_or(ThemeDataError::NoThemes)?;
    let mut dark = None;
    let mut light = None;
    for theme in themes {
        let data = parse_theme(theme)?;
        let mode = data.config.mode;
        let slot = if mode.is_dark() {
            &mut dark
        } else {
            &mut light
        };
        if slot.replace(data).is_some() {
            return Err(ThemeDataError::ModeCount(mode));
        }
    }
    Ok(ThemePair {
        dark: dark.ok_or(ThemeDataError::ModeCount(ThemeMode::Dark))?,
        light: light.ok_or(ThemeDataError::ModeCount(ThemeMode::Light))?,
    })
}

fn parse_theme(theme: &Value) -> Result<ThemeData, ThemeDataError> {
    let mut theme = theme.as_object().cloned().ok_or(ThemeDataError::NoThemes)?;
    let name = theme
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let missing = |section| ThemeDataError::MissingSection {
        theme: name.clone(),
        section,
    };

    let palette = theme.remove("palette").ok_or_else(|| missing("palette"))?;
    let palette = palette.as_object().ok_or_else(|| missing("palette"))?;
    let roles = theme.remove("navak").ok_or_else(|| missing("navak"))?;
    let roles = resolve(&name, "navak", &roles, palette)?;
    let colors = theme.get_mut("colors").ok_or_else(|| missing("colors"))?;
    let resolved = resolve(&name, "colors", colors, palette)?;
    // The library falls back to its own colour without a word when a value
    // does not parse, so every value was checked above and goes in as hex.
    *colors = Value::Object(
        resolved
            .iter()
            .map(|(key, (hex, _))| (key.clone(), Value::String(hex.clone())))
            .collect(),
    );

    let config: ThemeConfig = serde_json::from_value(Value::Object(theme))?;
    let mut roles = RoleMap {
        theme: name.clone(),
        roles: roles
            .into_iter()
            .map(|(key, (_, color))| (key, color))
            .collect(),
    };
    let tokens = NavakTokens::from_roles(&mut roles)?;
    if !roles.roles.is_empty() {
        let mut unknown: Vec<String> = roles.roles.into_keys().collect();
        unknown.sort();
        return Err(ThemeDataError::UnknownRoles {
            theme: name,
            roles: unknown,
        });
    }
    Ok(ThemeData {
        config: Rc::new(config),
        tokens,
    })
}

/// A copy of `base` with the base font at `rem_px`, the colour keys in
/// `overrides` replaced and, with `grayscale`, every library colour replaced
/// by its grey, going through the config's own serialisation so keys the
/// library adds later are converted too. The neutral colours of the library
/// ([`super::tint::NEUTRAL_LIBRARY_KEYS`]) given `cast` first.
pub(crate) fn derive_config_cast(
    base: &ThemeConfig,
    rem_px: f32,
    grayscale: bool,
    overrides: &[(&str, Hsla)],
    cast: Option<super::tint::Cast>,
) -> Result<ThemeConfig, ThemeDataError> {
    let mut config = if grayscale || !overrides.is_empty() || cast.is_some() {
        let mut value = serde_json::to_value(base)?;
        if let Some(colors) = value
            .get_mut("colors")
            .and_then(Value::as_object_mut)
            .zip(cast)
        {
            let (colors, cast) = colors;
            for key in super::tint::NEUTRAL_LIBRARY_KEYS {
                let Some(text) = colors.get(*key).and_then(Value::as_str) else {
                    continue;
                };
                if let Ok(parsed) = try_parse_color(text) {
                    colors.insert(
                        (*key).to_owned(),
                        Value::String(color::hex(cast.apply(parsed))),
                    );
                }
            }
        }
        if let Some(colors) = value.get_mut("colors").and_then(Value::as_object_mut) {
            for (key, color) in overrides {
                colors.insert((*key).to_owned(), Value::String(color::hex(*color)));
            }
        }
        if let Some(colors) = value
            .get_mut("colors")
            .and_then(Value::as_object_mut)
            .filter(|_| grayscale)
        {
            for (key, value) in colors.iter_mut() {
                let Some(text) = value.as_str() else { continue };
                let parsed = try_parse_color(text).map_err(|_| ThemeDataError::BadColor {
                    theme: base.name.to_string(),
                    key: key.clone(),
                    value: text.to_owned(),
                })?;
                *value = Value::String(color::hex(color::grayscale(parsed)));
            }
        }
        serde_json::from_value(value)?
    } else {
        base.clone()
    };
    config.font_size = Some(rem_px);
    Ok(config)
}

/// A key with its value as hex and as a colour.
type Resolved = (String, (String, Hsla));

/// Replaces primitive references in a section and parses every value.
fn resolve(
    theme: &str,
    section_name: &'static str,
    section: &Value,
    palette: &Map<String, Value>,
) -> Result<Vec<Resolved>, ThemeDataError> {
    let section = section
        .as_object()
        .ok_or_else(|| ThemeDataError::MissingSection {
            theme: theme.to_owned(),
            section: section_name,
        })?;
    section
        .iter()
        .map(|(key, value)| {
            let bad = || ThemeDataError::BadColor {
                theme: theme.to_owned(),
                key: key.clone(),
                value: value.to_string(),
            };
            let raw = value.as_str().ok_or_else(bad)?;
            let hex = match raw.strip_prefix('@') {
                Some(primitive) => {
                    palette
                        .get(primitive)
                        .and_then(Value::as_str)
                        .ok_or_else(|| ThemeDataError::UnknownPrimitive {
                            theme: theme.to_owned(),
                            key: key.clone(),
                            value: raw.to_owned(),
                        })?
                }
                None => raw,
            };
            // Hex only: the library also accepts names such as `red-500`,
            // which would bypass the palette.
            if !hex.starts_with('#') {
                return Err(bad());
            }
            let color = try_parse_color(hex).map_err(|_| bad())?;
            Ok((key.clone(), (hex.to_owned(), color)))
        })
        .collect()
}
