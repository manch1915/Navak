//! Local owner's signed plugin library. Each confirmation names the exact reviewed archive.
use serde::{Deserialize, Serialize};

/// First minor with local plugin management.
pub const SINCE_MINOR: u32 = 65;

/// Operation on the local plugin library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PluginRequest {
    /// Read one page in stable plugin-id order.
    List {
        /// Last id from the previous page, if any.
        after: Option<String>,
    },
    /// Verify a selected local archive and read its requested permissions.
    Inspect {
        /// Absolute path chosen by the owner.
        path: String,
    },
    /// Install the exact archive displayed by inspection.
    Install {
        /// Absolute path chosen by the owner.
        path: String,
        /// Receipt for the exact archive and installation state displayed by inspection.
        review: String,
    },
    /// List signed panel declarations for the exact enabled installation.
    ListPanels {
        /// Installed plugin id.
        id: String,
        /// Enabled installation receipt.
        review: String,
    },
    /// Activate the exact installation and return its registered palette commands.
    ListCommands {
        /// Installed package id.
        id: String,
        /// Enabled installation receipt.
        review: String,
    },
    /// Run one activated command on the exact installation.
    RunCommand {
        /// Installed package id.
        id: String,
        /// Enabled installation receipt.
        review: String,
        /// Local command id.
        command: String,
    },
    /// Render a declared panel from the reviewed installation.
    RenderPanel {
        /// Installed plugin id.
        id: String,
        /// Enabled installation receipt.
        review: String,
        /// Declared panel id.
        panel: String,
    },
    /// Invoke an installed component with access to one owner-selected session.
    InSession {
        /// Installed plugin id.
        id: String,
        /// Receipt for the enabled installation shown to the owner.
        review: String,
        /// Session selected by the owner, never by the guest.
        session: navak_core::model::SessionId,
        /// Exact signed declaration to invoke.
        operation: SessionPluginAction,
    },
    /// Confirm the displayed package and its requested permissions, or disable it.
    SetEnabled {
        /// Installed plugin id.
        id: String,
        /// Receipt for the installation state displayed to the owner.
        review: String,
        /// Whether the plugin may run.
        enabled: bool,
    },
}

/// A signed entry point invoked with an explicit session context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPluginAction {
    /// Run this registered command.
    Command(String),
    /// Render this declared panel.
    Panel(String),
}

impl PluginRequest {
    /// First protocol minor that supports this operation.
    pub const fn since_minor(&self) -> u32 {
        match self {
            Self::InSession { .. } => 80,
            Self::ListCommands { .. } | Self::RunCommand { .. } => 72,
            Self::ListPanels { .. } | Self::RenderPanel { .. } => 69,
            _ => SINCE_MINOR,
        }
    }
}

/// A verified manifest summary. Source paths and package bytes stay in the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInfo {
    /// Publisher-scoped manifest id (unique among installed plugins).
    pub id: String,
    /// Display name from the signed manifest.
    pub name: String,
    /// Semantic version.
    pub version: String,
    /// Trusted publisher id.
    pub publisher: String,
    /// SHA-256 of the complete signed archive.
    pub digest: String,
    /// Receipt binding the digest to the observed installed revision or its absence.
    pub review: String,
    /// Requested host operations, using WIT names.
    pub operations: Vec<String>,
    /// Exact HTTPS hosts requested in the manifest.
    pub http_hosts: Vec<String>,
    /// Whether this exact version is installed.
    pub installed: bool,
    /// Whether the current trust file still contains this version's signing key.
    pub trusted: bool,
    /// Whether the stored grant is effective under current publisher trust.
    pub enabled: bool,
    /// Signed (id, title) pairs, returned when the owner opens the component.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<(String, String)>,
    /// Projected state for an inspected replacement. Absent on ordinary status replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_after_install: Option<bool>,
}

/// Result of one plugin library operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginResult {
    /// Registered commands from the reviewed package.
    Commands {
        /// Signed local ids and display names. Suggested keys are never installed.
        commands: Vec<(String, String)>,
    },
    /// The host acknowledged a single invocation.
    CommandFinished,
    /// The checked, masked panel.
    Panel {
        /// Declarative PanelTree.
        panel: serde_json::Value,
    },
    /// A page of installed plugins.
    Page {
        /// Installed records in id order.
        plugins: Vec<PluginInfo>,
        /// Pass this id as `after` to fetch another page.
        next_after: Option<String>,
    },
    /// The inspected or updated plugin.
    Package {
        /// The exact permissions and archive identity.
        plugin: PluginInfo,
    },
}
