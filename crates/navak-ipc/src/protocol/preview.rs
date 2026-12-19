//! Owner's read-only project preview configuration (protocol 1.47).
pub mod picker;
pub mod recording;

use navak_core::model::SessionId;
use serde::{Deserialize, Serialize};

/// The engine resolves the selected session's working directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewConfigRequest {
    /// Selected session.
    pub session_id: SessionId,
}

/// Maximum number of entries in one preview configuration reply.
pub const PREVIEW_CONFIG_ROWS: usize = 24;
/// Maximum scalar values in a masked display name.
pub const PREVIEW_NAME_CHARS: usize = 80;

/// Fixed viewport presets for the manual project preview.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewViewport {
    /// Use the space available in the panel and normal desktop input.
    #[default]
    Responsive,
    /// Emulate a 375 × 812 CSS pixel touch screen.
    Phone,
    /// Emulate a 768 × 1024 CSS pixel touch screen.
    Tablet,
}

/// Manual embedded view of the selected project's running server (protocol 1.51).
/// The engine resolves the origin and desktop PID independently of the window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewViewRequest {
    /// Start a hidden controller. The window may show it after the ready reply.
    Open {
        /// Monotonically increasing within this connection.
        view_id: u64,
        /// Session owning the preview server.
        session_id: SessionId,
        /// Native top-level window handle of the installed desktop peer.
        parent_hwnd: u64,
        /// Client rectangle [x, y, width, height] in physical pixels.
        rect: [i32; 4],
    },
    /// Move or hide the controller after a layout change.
    Layout {
        /// Identifier chosen for this opening.
        view_id: u64,
        /// Client rectangle in physical pixels.
        rect: [i32; 4],
        /// Hide during overlays and when the page is outside the visible panel.
        visible: bool,
    },
    /// Reload the current same-origin address with a fresh GET, without resubmitting a form.
    Reload {
        /// Identifier of the ready view on this desktop connection.
        view_id: u64,
    },
    /// Change device emulation on an existing manual view.
    Viewport {
        /// Identifier of the ready view on this desktop connection.
        view_id: u64,
        /// A built-in preset.
        preset: PreviewViewport,
    },
    /// Close the controller and release its helper.
    Close {
        /// Identifier chosen for this opening.
        view_id: u64,
    },
}

/// Maximum UTF-8 byte length of the desktop's preview address.
pub const PREVIEW_ADDRESS_BYTES: usize = 2048;
#[cfg(windows)]
pub(crate) const NAVIGATE_SINCE_MINOR: u32 = 53;

/// A manual navigation action on the installed desktop's current view.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewNavigateAction {
    /// Read the current address and history availability.
    Read,
    /// Go to the previous history entry.
    Back,
    /// Go to the next history entry.
    Forward,
    /// Navigate within the already approved project's origin.
    Visit {
        /// Owner-entered path or same-origin URL.
        address: String,
    },
}

impl std::fmt::Debug for PreviewNavigateAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read => f.write_str("Read"),
            Self::Back => f.write_str("Back"),
            Self::Forward => f.write_str("Forward"),
            Self::Visit { .. } => f.debug_struct("Visit").finish_non_exhaustive(),
        }
    }
}

/// Navigate a ready view on the same authenticated desktop connection (protocol 1.53).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewNavigateRequest {
    /// Identifier supplied when opening this view.
    pub view_id: u64,
    /// Operation explicitly selected by the owner.
    pub action: PreviewNavigateAction,
}

/// Navigation state reported only to the desktop connection that owns the view.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewNavigation {
    /// A bounded same-origin path, including the URL query and fragment when present.
    #[serde(deserialize_with = "read_preview_path")]
    pub address: Option<String>,
    /// Whether the view has an earlier history entry.
    pub can_back: bool,
    /// Whether the view has a later history entry.
    pub can_forward: bool,
    /// Whether this request was refused while keeping the page open.
    pub rejected: bool,
}

impl PreviewNavigation {
    /// Whether the path can be resolved against a separately pinned origin.
    pub fn is_local_path(path: &str) -> bool {
        path.starts_with('/')
            && !path.starts_with("//")
            && !path.contains('\\')
            && !path.chars().any(char::is_control)
    }
}

fn read_preview_path<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    let path = Option::<String>::deserialize(de)?;
    if path
        .as_deref()
        .is_some_and(|s| !PreviewNavigation::is_local_path(s))
    {
        return Err(serde::de::Error::custom("invalid preview navigation state"));
    }
    Ok(path.filter(|s| s.len() <= PREVIEW_ADDRESS_BYTES))
}

impl std::fmt::Debug for PreviewNavigation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewNavigation")
            .field("can_back", &self.can_back)
            .field("can_forward", &self.can_forward)
            .field("rejected", &self.rejected)
            .finish_non_exhaustive()
    }
}

/// Maximum number of open tabs in a single desktop preview.
pub const PREVIEW_MAX_TABS: usize = 6;
#[cfg(windows)]
pub(crate) const TABS_SINCE_MINOR: u32 = 54;

/// A manual tab operation on the installed desktop's current view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewTabAction {
    /// Read the open tabs and the current selection.
    Read,
    /// Open the approved server's root in a new tab.
    New,
    /// Show an existing tab.
    Select {
        /// Identifier issued by this view.
        #[serde(deserialize_with = "read_tab_id")]
        tab: u32,
    },
    /// Close an existing tab.
    Close {
        /// Identifier issued by this view.
        #[serde(deserialize_with = "read_tab_id")]
        tab: u32,
    },
}

fn read_tab_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<u32, D::Error> {
    std::num::NonZeroU32::deserialize(de).map(std::num::NonZeroU32::get)
}

/// Manage tabs of a ready view on its owning desktop connection (protocol 1.54).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewTabsRequest {
    /// Identifier supplied when opening this view.
    pub view_id: u64,
    /// Operation explicitly selected by the owner.
    pub action: PreviewTabAction,
}

/// Ordered tab identifiers for the current view. Identifiers are local to its lifetime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PreviewTabs {
    /// Identifier of the visible tab.
    pub active: u32,
    /// One to [`PREVIEW_MAX_TABS`] distinct, nonzero identifiers in display order.
    pub items: Vec<u32>,
    /// Whether the operation was refused while retaining the current tabs.
    pub rejected: bool,
}

impl<'de> Deserialize<'de> for PreviewTabs {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            active: u32,
            items: Vec<u32>,
            rejected: bool,
        }

        let Wire {
            active,
            items,
            rejected,
        } = Wire::deserialize(de)?;
        if !(1..=PREVIEW_MAX_TABS).contains(&items.len())
            || !items.contains(&active)
            || items
                .iter()
                .enumerate()
                .any(|(i, tab)| *tab == 0 || items[..i].contains(tab))
        {
            return Err(serde::de::Error::custom("invalid preview tabs"));
        }
        Ok(Self {
            active,
            items,
            rejected,
        })
    }
}

/// Project configuration format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSource {
    /// Native TOML format.
    NavakToml,
    /// Claude Desktop JSON format.
    ClaudeJson,
}

/// Safe reason an entry cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewIssue {
    /// Missing or duplicate name.
    Name,
    /// Invalid or missing command.
    Command,
    /// Invalid local port.
    Port,
    /// Invalid working directory.
    Directory,
    /// Invalid environment entry.
    Environment,
    /// Invalid local address.
    Address,
    /// Invalid readiness expression.
    Readiness,
    /// Other validation error.
    Invalid,
}

/// A configuration entry that can be shown in the window.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewEntry {
    /// A validated configuration.
    Server {
        /// Masked display name.
        name: String,
        /// Preferred loopback port.
        port: u16,
        /// Opaque reference for a review request. Absent for attach-only and older engines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection: Option<String>,
    },
    /// An entry with a validation issue.
    Invalid {
        /// Masked display name.
        name: String,
        /// Short reason.
        issue: PreviewIssue,
    },
}

impl std::fmt::Debug for PreviewEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Server { name, port, .. } => f
                .debug_struct("Server")
                .field("name", name)
                .field("port", port)
                .finish_non_exhaustive(),
            Self::Invalid { name, issue } => f
                .debug_struct("Invalid")
                .field("name", name)
                .field("issue", issue)
                .finish(),
        }
    }
}

/// File-level reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewProblem {
    /// Could not read a local project file.
    Unreadable,
    /// Limit exceeded.
    TooLarge,
    /// Invalid document.
    Syntax,
}

/// Read-only projection of a launch configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "preview_config", rename_all = "snake_case")]
pub enum PreviewConfigReply {
    /// Neither file exists in this project.
    Missing,
    /// Could not load the document.
    Problem {
        /// Short reason.
        code: PreviewProblem,
    },
    /// Checked entries.
    Found {
        /// Configuration format.
        source: PreviewSource,
        /// At most [`PREVIEW_CONFIG_ROWS`] entries, validated ones first.
        entries: Vec<PreviewEntry>,
        /// More entries exist.
        truncated: bool,
    },
}

/// Ask the owner outbox to hold one checked launch action (protocol 1.49).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewReviewRequest {
    /// Session whose configuration was read.
    pub session_id: SessionId,
    /// Opaque selection returned by the engine.
    pub selection: String,
    /// Unique id for this user action, reused when retrying it.
    pub operation_id: String,
}

impl std::fmt::Debug for PreviewReviewRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewReviewRequest")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

/// Durable outbox card for this user action.
pub type PreviewReviewReply = super::outbox::HeldCard;

/// Local desktop controls for one session's project, added in protocol 1.50.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewServerRequest {
    /// Start exactly the selected and previously reviewed command.
    Start {
        /// Session that supplied the configuration.
        session_id: SessionId,
        /// Identifier issued by the engine for this selection.
        selection: String,
    },
    /// Restart only this running instance of the same reviewed entry.
    Restart {
        /// Session whose project owns the process.
        session_id: SessionId,
        /// The target previously returned to the desktop.
        target: PreviewRestartTarget,
    },
    /// Stop this project's child process tree.
    Stop {
        /// Selected session.
        session_id: SessionId,
    },
    /// Read the state of this project's preview.
    Status {
        /// Selected session.
        session_id: SessionId,
    },
}

impl PreviewServerRequest {
    /// Session whose stored directory scopes every operation.
    pub fn session_id(&self) -> &SessionId {
        match self {
            Self::Start { session_id, .. }
            | Self::Restart { session_id, .. }
            | Self::Stop { session_id }
            | Self::Status { session_id } => session_id,
        }
    }
}

impl std::fmt::Debug for PreviewServerRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Start { .. } => "Start",
            Self::Restart { .. } => "Restart",
            Self::Stop { .. } => "Stop",
            Self::Status { .. } => "Status",
        };
        f.debug_struct(name)
            .field("session_id", self.session_id())
            .finish_non_exhaustive()
    }
}

/// An opaque running process and its session-scoped launch selection.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRestartTarget {
    /// Fresh identifier for each new process, retained when a start reuses it.
    pub run_id: String,
    /// Identifier of the reviewed entry that actually launched the process.
    pub selection: String,
}

impl std::fmt::Debug for PreviewRestartTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewRestartTarget")
            .finish_non_exhaustive()
    }
}

/// Public status with optional restart information for the desktop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PreviewServerReply {
    /// No active server.
    Stopped,
    /// Start has not completed.
    Starting,
    /// Ready on this loopback port.
    Running {
        /// Port that passed the readiness check.
        port: u16,
        /// Present on a desktop connection for a process started through a reviewed launch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restart: Option<PreviewRestartTarget>,
    },
    /// First launch or a changed action needs an explicit review in the outbox.
    NeedsReview,
    /// The dev server failed.
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_running_status_has_no_restart_target() {
        let legacy = serde_json::json!({"state": "running", "port": 3000});
        let reply: PreviewServerReply = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(
            reply,
            PreviewServerReply::Running {
                port: 3000,
                restart: None
            }
        );
        assert_eq!(serde_json::to_value(reply).unwrap(), legacy);
    }

    #[test]
    fn restart_accepts_only_the_issued_references_and_omits_them_from_debug() {
        let mut request = serde_json::json!({
            "action": "restart", "session_id": "test-session",
            "target": {"run_id": "fixture-run-id", "selection": "fixture-selection"},
        });
        let parsed: PreviewServerRequest = serde_json::from_value(request.clone()).unwrap();
        assert!(!format!("{parsed:?}").contains("fixture"));
        request["target"]["command"] = serde_json::json!("fixture");
        assert!(serde_json::from_value::<PreviewServerRequest>(request).is_err());
        let reply = PreviewServerReply::Running {
            port: 3000,
            restart: Some(PreviewRestartTarget {
                run_id: "fixture-run-id".into(),
                selection: "fixture-selection".into(),
            }),
        };
        assert!(!format!("{reply:?}").contains("fixture"));
    }
}
