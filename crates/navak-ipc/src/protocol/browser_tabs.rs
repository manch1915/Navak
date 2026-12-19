//! Tab ownership messages carried only by a paired Chromium port.
use serde::{Deserialize, Serialize};

/// One fixed operation bound to the current pairing and one session group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserTabCommand {
    /// The accepted offer of this port.
    pub grant: String,
    /// A fresh command identifier. A repeated poll cannot repeat the operation.
    pub delivery: String,
    /// Opaque group identifier assigned to one live session grant by the engine.
    pub group: String,
    /// Typed action. This channel carries only tab ownership operations.
    pub action: BrowserTabAction,
}

/// Operations on tabs owned by one Navak session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserTabAction {
    /// Create a background blank tab in this group.
    OpenBlank {
        /// Short session identifier used for the browser's group caption.
        label: String,
    },
    /// Release the group's tabs after the session sleeps or its grant is revoked.
    ReleaseGroup,
    /// Relinquish a tab created for a request whose receiver has gone away.
    ReleaseTab {
        /// Browser-local tab identifier.
        tab: u32,
    },
}

/// Browser-originated ownership update. Addresses and page content are outside this format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserTabReport {
    /// Must match the current accepted pairing of the same native port.
    pub grant: String,
    /// Reply to a dispatched command or change of group membership.
    pub event: BrowserTabEvent,
}

/// A bounded native command result or a user's change in tab membership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserTabEvent {
    /// The requested tab is still present in its assigned group.
    Opened {
        /// Engine-issued command identifier.
        delivery: String,
        /// Browser-local tab identifier.
        tab: u32,
    },
    /// A release action was applied.
    Applied {
        /// Engine-issued command identifier.
        delivery: String,
    },
    /// The operation could not be completed.
    Failed {
        /// Engine-issued command identifier.
        delivery: String,
    },
    /// The browser observed a move into or out of an engine-assigned group.
    Moved {
        /// Browser-local tab identifier.
        tab: u32,
        /// Prior group, if it was assigned by this pairing.
        from: Option<String>,
        /// New group, if it was assigned by this pairing.
        to: Option<String>,
    },
    /// A previously owned tab was closed.
    Closed {
        /// Browser-local tab identifier.
        tab: u32,
    },
}

/// First IPC minor that accepts ownership updates on a paired port.
pub const BROWSER_TABS_MINOR: u32 = 82;

fn id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
            }
        })
}
fn valid_tab(tab: u32) -> bool {
    tab > 0 && i32::try_from(tab).is_ok()
}

impl BrowserTabCommand {
    /// Validate a delivery before forwarding it to the browser.
    pub fn valid(&self) -> bool {
        id(&self.grant)
            && id(&self.delivery)
            && id(&self.group)
            && match &self.action {
                BrowserTabAction::OpenBlank { label } => {
                    (1..=36).contains(&label.len())
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                }
                BrowserTabAction::ReleaseGroup => true,
                BrowserTabAction::ReleaseTab { tab } => valid_tab(*tab),
            }
    }
}

impl BrowserTabReport {
    /// Only opaque identifiers and nonnegative browser tab numbers cross the port.
    pub fn valid(&self) -> bool {
        id(&self.grant)
            && match &self.event {
                BrowserTabEvent::Opened { delivery, tab } => id(delivery) && valid_tab(*tab),
                BrowserTabEvent::Applied { delivery } | BrowserTabEvent::Failed { delivery } => {
                    id(delivery)
                }
                BrowserTabEvent::Moved { tab, from, to } => {
                    valid_tab(*tab)
                        && from != to
                        && from.as_deref().is_none_or(id)
                        && to.as_deref().is_none_or(id)
                }
                BrowserTabEvent::Closed { tab } => valid_tab(*tab),
            }
    }
}
