//! Desktop image limits and applications the owner excludes from access.
use serde::{Deserialize, Serialize};

/// Default longest side of a screenshot sent to the agent.
pub const DEFAULT_LONG_EDGE: u32 = 1280;
/// Largest longest side the setting accepts (newer models read up to this).
pub const MAX_LONG_EDGE: u32 = 2576;
/// Smallest longest side the setting accepts.
pub const MIN_LONG_EDGE: u32 = 256;
/// Default pixel budget of one screenshot, about 1.15 megapixels.
pub const DEFAULT_MAX_PIXELS: u64 = 1_150_000;
/// Largest pixel budget the setting accepts, about 3.75 megapixels.
pub const MAX_PIXELS_CEILING: u64 = 3_750_000;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Fields {
    long_edge: u32,
    max_pixels: u64,
    forbidden_apps: Vec<String>,
}

impl Default for Fields {
    fn default() -> Self {
        let limits = DesktopConfig::default();
        Self {
            long_edge: limits.long_edge,
            max_pixels: limits.max_pixels,
            forbidden_apps: Vec::new(),
        }
    }
}

/// Owner settings for desktop access and exported images.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields")]
pub struct DesktopConfig {
    long_edge: u32,
    max_pixels: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    forbidden_apps: Vec<String>,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            long_edge: DEFAULT_LONG_EDGE,
            max_pixels: DEFAULT_MAX_PIXELS,
            forbidden_apps: Vec::new(),
        }
    }
}

impl TryFrom<Fields> for DesktopConfig {
    type Error = String;

    fn try_from(fields: Fields) -> Result<Self, Self::Error> {
        let mut settings = Self::new(fields.long_edge, fields.max_pixels)?;
        if fields
            .forbidden_apps
            .iter()
            .any(|name| forbidden_app_key(name).is_none())
        {
            return Err(
                "[desktop] forbidden_apps expects executable names or absolute Windows paths"
                    .into(),
            );
        }
        settings.forbidden_apps = fields.forbidden_apps;
        Ok(settings)
    }
}

impl DesktopConfig {
    /// Create checked limits for the longest edge and overall pixel count.
    pub fn new(long_edge: u32, max_pixels: u64) -> Result<Self, String> {
        if !(MIN_LONG_EDGE..=MAX_LONG_EDGE).contains(&long_edge) {
            return Err(format!(
                "long edge {long_edge} is outside {MIN_LONG_EDGE}..={MAX_LONG_EDGE}"
            ));
        }
        let min_pixels = u64::from(MIN_LONG_EDGE) * u64::from(MIN_LONG_EDGE);
        if !(min_pixels..=MAX_PIXELS_CEILING).contains(&max_pixels) {
            return Err(format!(
                "pixel budget {max_pixels} is outside {min_pixels}..={MAX_PIXELS_CEILING}"
            ));
        }
        Ok(Self {
            long_edge,
            max_pixels,
            forbidden_apps: Vec::new(),
        })
    }

    /// Maximum length of either edge in pixels.
    pub fn long_edge(&self) -> u32 {
        self.long_edge
    }

    /// Maximum area of the exported image in pixels.
    pub fn max_pixels(&self) -> u64 {
        self.max_pixels
    }

    /// Executable names or paths exactly as configured by the owner.
    pub fn forbidden_apps(&self) -> &[String] {
        &self.forbidden_apps
    }

    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Comparison key for an executable name or a full Windows path on the owner's deny list.
/// Extended drive and UNC spellings match the corresponding ordinary path.
pub fn forbidden_app_key(input: &str) -> Option<String> {
    // TOML quotes delimit the name. Leading spaces can belong to the executable.
    let path = input.replace('/', "\\").to_lowercase();
    let path = if let Some(unc) = path.strip_prefix(r"\\?\unc\") {
        format!(r"\\{unc}")
    } else if let Some(drive) = path.strip_prefix(r"\\?\") {
        if drive.as_bytes().get(1..3) != Some(b":\\") {
            return None;
        }
        drive.to_owned()
    } else {
        path
    };
    let (rest, min_parts) = if let Some(unc) = path.strip_prefix(r"\\") {
        (unc, 3)
    } else if path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && path.as_bytes().get(1..3) == Some(b":\\")
    {
        (&path[3..], 1)
    } else if !path.contains('\\') {
        (path.as_str(), 1)
    } else {
        return None;
    };
    let mut count = 0;
    for part in rest.split('\\') {
        if part.is_empty()
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return None;
        }
        count += 1;
    }
    if count < min_parts || rest.rsplit('\\').next() == Some(".exe") {
        return None;
    }
    Some(path.strip_suffix(".exe").unwrap_or(&path).to_owned())
}
