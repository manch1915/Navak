//! Local desktop permissions. Target references are scoped to an engine and session lifetime.
use navak_core::{desktop::DesktopAction, model::SessionId};
use serde::{Deserialize, Serialize};

/// First protocol minor with local desktop policy calls.
pub const SINCE_MINOR: u32 = 67;

/// First minor with the read-only desktop application listing.
pub const APPS_MINOR: u32 = 78;

/// A live page of process IDs on the engine's own desktop.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopAppsRequest {
    /// Session independently authenticated on this connection.
    pub session_id: SessionId,
    /// Return IDs strictly greater than this previously displayed ID.
    #[serde(default)]
    pub after_pid: u32,
    /// Explicitly read titles only for applications already granted to this session.
    #[serde(default)]
    pub include_titles: bool,
}

impl std::fmt::Debug for DesktopAppsRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopAppsRequest")
            .field("include_titles", &self.include_titles)
            .finish_non_exhaustive()
    }
}

/// Public, bounded identity of one eligible application on the local desktop.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopApp {
    /// Candidate for a separate owner consent request.
    pub process_id: u32,
    /// Masked executable basename without any directory.
    pub application: String,
    /// Current category under the owner's policy.
    pub category: navak_core::desktop::permissions::Category,
    /// Existing access belonging to this session and this running process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted: Option<navak_core::desktop::permissions::AccessLevel>,
    /// Masked title of the uniquely approved window, only when explicitly requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl std::fmt::Debug for DesktopApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopApp")
            .field("has_title", &self.title.is_some())
            .finish_non_exhaustive()
    }
}

/// One bounded page of currently eligible applications.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopApps {
    /// Rows in ascending PID order.
    pub apps: Vec<DesktopApp>,
    /// Last displayed PID when another eligible row was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_after_pid: Option<u32>,
}

impl std::fmt::Debug for DesktopApps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopApps")
            .field("count", &self.apps.len())
            .finish_non_exhaustive()
    }
}

/// Read a textual snapshot of the process to which the owner granted this session access.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopSnapshotRequest {
    /// Session authenticated by the engine.
    pub session_id: SessionId,
    /// Opaque target from the owner's decision.
    pub target: String,
}

impl std::fmt::Debug for DesktopSnapshotRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopSnapshotRequest")
            .finish_non_exhaustive()
    }
}

/// Bounded, masked application content in its untrusted-data envelope.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopSnapshotText {
    /// Text safe to relay as a single MCP content item.
    pub text: String,
}

impl std::fmt::Debug for DesktopSnapshotText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopSnapshotText")
            .field("bytes", &self.text.len())
            .finish()
    }
}

/// Check one action against a reference to a target verified by the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCheck {
    /// Interactive Navak session.
    pub session_id: SessionId,
    /// Opaque reference. An executable path or window title cannot identify an approved target.
    pub target: String,
    /// The engine derives the required level from this action.
    pub action: DesktopAction,
}

/// Decision about a specific pending request in the registered owner window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopGrant {
    /// Interactive Navak session.
    pub session_id: SessionId,
    /// Opaque reference to the pending owner card.
    pub pending: String,
}

/// Revoke this verified application in one interactive session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRevoke {
    /// Session owning the grant.
    pub session_id: SessionId,
    /// Previously issued opaque target reference.
    pub target: String,
}

/// Owner card operations were added in IPC 1.70.
pub const CARD_MINOR: u32 = 70;

/// Select a local process by PID. Its image and lifetime come from a kernel handle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopAccessRequest {
    /// Exact interactive session.
    pub session_id: SessionId,
    /// PID of the local process selected for this request.
    pub process_id: u32,
    /// Requested access level.
    pub level: navak_core::desktop::permissions::AccessLevel,
}

/// Grant returned to the requesting process after an owner decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopAccess {
    /// Opaque reference for subsequent action checks.
    pub target: String,
    /// Actual level selected by the owner.
    pub level: navak_core::desktop::permissions::AccessLevel,
}

/// Immutable presentation supplied by the engine to an authenticated owner window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopCard {
    /// One-time identifier of the owner card.
    pub id: String,
    /// Engine-assigned revision of this request.
    pub revision: u64,
    /// Exact interactive session.
    pub session_id: SessionId,
    /// Executable image path queried from the held process.
    pub path: String,
    /// PID of the local process selected for this request.
    pub process_id: u32,
    /// Category computed from the engine policy.
    pub category: navak_core::desktop::permissions::Category,
    /// Level requested by the session.
    pub requested: navak_core::desktop::permissions::AccessLevel,
    /// Highest level the owner can approve on this card.
    pub maximum: navak_core::desktop::permissions::AccessLevel,
}

/// A decision carries only the immutable card coordinates and the chosen level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopDecision {
    /// One-time identifier of the owner card.
    pub id: String,
    /// Engine-assigned revision of this request.
    pub revision: u64,
    /// Exact interactive session.
    pub session_id: SessionId,
    /// Selected level, or denial when absent.
    pub level: Option<navak_core::desktop::permissions::AccessLevel>,
}

#[cfg(test)]
mod snapshot_contract_tests {
    #[test]
    fn application_discovery_has_closed_arguments_and_content_free_debug() {
        let request: super::DesktopAppsRequest =
            serde_json::from_value(serde_json::json!({"session_id":"private-session"})).unwrap();
        assert_eq!(request.after_pid, 0);
        assert!(!request.include_titles);
        for invalid in [
            serde_json::json!({"session_id":"s","after_pid":-1}),
            serde_json::json!({"session_id":"s","window":42}),
            serde_json::json!({"session_id":"s","include_titles":"yes"}),
        ] {
            assert!(serde_json::from_value::<super::DesktopAppsRequest>(invalid).is_err());
        }
        let app = super::DesktopApp {
            process_id: 4242,
            application: "private-exe".into(),
            category: navak_core::desktop::permissions::Category::Other,
            granted: None,
            title: Some("private-title".into()),
        };
        assert!(!format!("{app:?}").contains("private"));
        let page = super::DesktopApps {
            apps: vec![app],
            next_after_pid: None,
        };
        assert!(!format!("{page:?}{request:?}").contains("private"));
    }
    use super::*;
    #[test]
    fn snapshots_accept_an_opaque_target_without_window_or_process_selectors() {
        let mut args = serde_json::json!({"session_id":"s","target":"private-fixture-ref"});
        let req: DesktopSnapshotRequest = serde_json::from_value(args.clone()).unwrap();
        assert!(!format!("{req:?}").contains("private-fixture-ref"));
        for name in ["window", "process_id", "action"] {
            args[name] = serde_json::json!(1);
            assert!(serde_json::from_value::<DesktopSnapshotRequest>(args.clone()).is_err());
            args.as_object_mut().unwrap().remove(name);
        }
        let text = DesktopSnapshotText {
            text: "private window title".into(),
        };
        assert!(!format!("{text:?}").contains("private window title"));
    }
}
