//! Owner's artifact library, with bounded pages for the desktop panel (protocol 1.46).

use navak_core::model::SessionId;
use serde::{Deserialize, Serialize};

/// Maximum number of library rows returned in one page.
pub const ARTIFACTS_PER_PAGE: u32 = 32;

/// A pending publication of one immutable version.
pub type PublicationHeld = super::outbox::HeldCard;

/// Commands offered by the publication settings and the selected artifact's toolbar.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PublicationRequest {
    /// Read the configured location and whether its token exists.
    Status,
    /// Save a WebDAV folder and an optional public base URL. An omitted token keeps
    /// the current credential only for the same destination.
    Configure {
        /// Folder accepting PUT requests.
        url: String,
        /// Optional public folder corresponding to the WebDAV folder.
        public_url: Option<String>,
        /// Optional replacement credential.
        token: Option<crate::SecretValue>,
    },
    /// Disconnect the configured destination.
    Disable,
    /// Hold the displayed version in the outbox for an independent decision.
    Hold {
        /// Selected session.
        session_id: SessionId,
        /// Store-issued artifact ID.
        id: String,
        /// Exact version selected in the panel.
        version: u32,
        /// One idempotency key for this press.
        operation_id: String,
    },
}

impl std::fmt::Debug for PublicationRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Status => "PublicationStatus",
            Self::Configure { .. } => "PublicationConfigure",
            Self::Disable => "PublicationDisable",
            Self::Hold { .. } => "PublicationHold",
        })
    }
}

/// A publication request returns settings or the receipt for the held version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PublicationReply {
    /// Settings after reading, configuring or disconnecting a destination.
    Settings(PublicationStatus),
    /// The pending card, including its revision.
    Held(PublicationHeld),
}

/// Owner's configured destination. A credential is represented only by its presence.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicationStatus {
    /// WebDAV folder selected in the desktop settings.
    pub url: Option<String>,
    /// Public folder from which the owner can open the uploaded version.
    pub public_url: Option<String>,
    /// Whether Credential Manager has the credential for the selected destination.
    pub has_token: bool,
}

impl std::fmt::Debug for PublicationStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublicationStatus")
            .field("configured", &self.url.is_some())
            .field("has_token", &self.has_token)
            .finish_non_exhaustive()
    }
}

/// Image formats offered for a rendered Mermaid diagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactDiagramFormat {
    /// Standalone vector drawing.
    Svg,
    /// Transparent raster drawing.
    Png,
}

impl ArtifactDiagramFormat {
    /// File extension for the native save dialog.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Png => "png",
        }
    }

    /// Largest permitted output, before base64 encoding.
    pub const fn max_bytes(self) -> usize {
        match self {
            Self::Svg => 512 * 1024,
            Self::Png => 4 * 1024 * 1024 + 64 * 1024,
        }
    }
}

/// Color scheme for the desktop's HTML and Markdown page preview (protocol 1.53).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactPageTheme {
    /// Use the desktop's light color scheme.
    Light,
    /// Use the desktop's dark color scheme.
    Dark,
}

/// Operations offered by the artifact panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactLibraryRequest {
    /// A page of live artifacts or of the recycle bin, newest first.
    List {
        /// Restrict to the selected session when present.
        session_id: Option<SessionId>,
        /// Show deleted artifacts.
        #[serde(default)]
        trash: bool,
        /// Number of entries preceding this page.
        #[serde(default)]
        offset: u32,
    },
    /// Inspect the source of an immutable version.
    Read {
        /// Store-assigned artifact identifier.
        id: String,
        /// Selected version. An omitted number opens the latest.
        version: Option<u32>,
    },
    /// Show one scrollable document segment as a locally rendered PNG (protocol 1.52).
    RenderPage {
        /// Store-assigned HTML or Markdown artifact.
        id: String,
        /// Exact version selected by the owner.
        version: u32,
        /// Zero-based viewport in reading order.
        index: u16,
        /// Desktop color scheme. Omission selects the renderer's default appearance.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<ArtifactPageTheme>,
    },
    /// Fetch a complete source version for the desktop's native Save As dialog.
    /// The engine never receives a destination path.
    ExportSource {
        /// Store-assigned artifact identifier.
        id: String,
        /// Exact version chosen in the panel.
        version: u32,
    },
    /// Render a Mermaid version for the native save dialog (protocol 1.48).
    ExportDiagram {
        /// Store-assigned artifact identifier.
        id: String,
        /// Exact immutable version.
        version: u32,
        /// Image to produce.
        format: ArtifactDiagramFormat,
    },
    /// Compare two immutable versions as a unified diff.
    Compare {
        /// Store-assigned artifact identifier.
        id: String,
        /// Older version.
        from: u32,
        /// Newer version.
        to: u32,
    },
    /// Move an artifact to the recycle bin.
    Trash {
        /// Store-assigned artifact identifier.
        id: String,
    },
    /// Return an artifact from the recycle bin.
    Restore {
        /// Store-assigned artifact identifier.
        id: String,
    },
}

/// One row of the library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRow {
    /// Store-assigned artifact identifier.
    pub id: String,
    /// Display title after secret masking.
    pub title: String,
    /// Source format, e.g. `markdown`.
    pub kind: String,
    /// Latest version number, starting at one. Versions are consecutive.
    pub latest: u32,
}

/// Response for the artifact panel, including enough identity to discard stale results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum ArtifactLibraryReply {
    /// Entries in display order.
    Page {
        /// Entries on this page.
        items: Vec<ArtifactRow>,
        /// Offset to request next when more results exist.
        next: Option<u32>,
    },
    /// A bounded text preview suitable for display as plain text.
    Text {
        /// The selected artifact.
        id: String,
        /// Source version, or the newer version in a comparison.
        version: u32,
        /// Masked source or unified diff.
        text: String,
        /// The preview ends before the underlying text.
        truncated: bool,
    },
    /// A trash or restore operation finished.
    Changed,
    /// One viewport of a masked HTML or Markdown document.
    RenderedPage {
        /// Selected artifact.
        id: String,
        /// Selected immutable version.
        version: u32,
        /// Zero-based viewport rendered.
        index: u16,
        /// Content exists below this viewport.
        more: bool,
        /// Standard padded base64 of a bounded PNG.
        base64: String,
    },
    /// A rendered image for the selected immutable version.
    ExportDiagram {
        /// The selected artifact.
        id: String,
        /// The selected version.
        version: u32,
        /// Image format requested by the window.
        format: ArtifactDiagramFormat,
        /// Padded standard base64 bounded by the requested format.
        base64: String,
    },
    /// Complete, masked UTF-8 source. Base64 bounds the JSON frame even for control characters.
    ExportSource {
        /// The selected artifact.
        id: String,
        /// The selected immutable version.
        version: u32,
        /// Standard padded base64, up to 2 MiB before encoding.
        base64: String,
    },
}
