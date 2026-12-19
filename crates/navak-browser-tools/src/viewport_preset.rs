//! Device sizes shared with the WebView2 helper.
use serde::Deserialize;

/// CSS layout and touch mode for a tab.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ViewportPreset {
    /// Use the original viewport of the tab.
    #[default]
    Responsive,
    /// Emulate a 375 by 812 CSS pixel touch screen.
    Phone,
    /// Emulate a 768 by 1024 CSS pixel touch screen.
    Tablet,
}

impl ViewportPreset {
    /// The CSS size of an emulated device. Responsive mode uses the actual viewport.
    pub fn dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Responsive => None,
            Self::Phone => Some((375, 812)),
            Self::Tablet => Some((768, 1024)),
        }
    }
}
