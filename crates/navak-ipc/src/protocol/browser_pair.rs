//! Confirmation of a particular native browser connection, available since IPC 1.81.
use std::fmt;

use serde::{Deserialize, Serialize};

use super::browser_stop::{HostStopPoll, HostStopState, NativeBrowserFamily};

/// First protocol with two-sided browser pairing.
pub const BROWSER_PAIR_MINOR: u32 = 81;

/// First protocol with an explicit recovery of one stopped native port.
pub const BROWSER_RESUME_MINOR: u32 = 83;

/// Compare the code shown in the popup with this offer in the desktop window.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserPairTicket {
    /// Random identifier of this offer. A retry gets a new identifier.
    pub id: String,
    /// Eight decimal digits for comparison by the owner.
    pub code: String,
}

impl fmt::Debug for BrowserPairTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserPairTicket")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Both visible owner actions are specific to the same live port and comparison code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserResumePhase {
    /// A fresh code can be compared in both interfaces.
    Offered,
    /// The owner pressed Resume in the extension popup.
    PopupConfirmed,
    /// The owner confirmed the comparison in the registered desktop window.
    DesktopConfirmed,
}

/// A single recovery decision forwarded by a negotiated native port.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserResumeDecision {
    /// The user accepted the displayed recovery offer.
    Confirm {
        /// Exact offer from this connection.
        ticket: BrowserPairTicket,
    },
    /// The popup's still-current decision was persisted after desktop confirmation.
    Applied {
        /// Exact offer authorised by both surfaces.
        ticket: BrowserPairTicket,
    },
}

/// The native host reports the last explicit Stop separately from its saved state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserHostRecovery {
    /// Monotonic on this connection. Zero until its first explicit Stop.
    pub stop_sequence: u64,
    /// Present only for the specific owner action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<BrowserResumeDecision>,
}

/// Pairing state of a single current connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserPairState {
    /// No current offer. The desktop may request another.
    Available,
    /// Both the offer identity and code must match on confirmation.
    Offered {
        /// Coordinates displayed for this decision.
        ticket: BrowserPairTicket,
        /// The popup confirmed this exact offer.
        browser_confirmed: bool,
    },
    /// This live port is held by Stop.
    Suspended {
        /// An older stopped port cannot distinguish a new emergency Stop from a repeated report.
        legacy_port: bool,
    },
    /// A stopped port may create a new grant only after both surfaces confirm.
    Recovering {
        /// Compared by the owner, valid only for this recovery.
        ticket: BrowserPairTicket,
        /// Current step of the two-sided decision.
        phase: BrowserResumePhase,
    },
    /// Both parties confirmed. The identifier also binds a later revocation.
    Paired {
        /// The offer the owner approved.
        grant: String,
    },
}

/// Metadata returned only to a registered owner window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPairPort {
    /// Engine-issued identifier for the live native connection.
    pub port: String,
    /// Family established by the installed native host.
    pub family: NativeBrowserFamily,
    /// Current offer or confirmed registration.
    pub pairing: BrowserPairState,
}

/// Snapshot for the browser settings page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPairPorts {
    /// A protective Stop suppresses offers and retires current grants.
    pub stopped: bool,
    /// Pairing-capable native ports in stable order.
    pub browser_ports: Vec<BrowserPairPort>,
}

impl BrowserPairPorts {
    /// Older windows can still see a global Stop but cannot display a recovery decision.
    pub fn for_minor(mut self, minor: u32) -> Self {
        if minor < BROWSER_RESUME_MINOR {
            self.browser_ports.retain_mut(|row| {
                if matches!(
                    row.pairing,
                    BrowserPairState::Suspended { .. } | BrowserPairState::Recovering { .. }
                ) {
                    row.pairing = BrowserPairState::Available;
                    return self.stopped;
                }
                true
            });
        }
        self
    }
}

/// A decision from the local desktop window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserPairRequest {
    /// Read the current registrations and offers.
    List,
    /// Request a fresh offer after an expiry or refusal.
    Offer {
        /// The selected live port.
        port: String,
    },
    /// Confirm the code already approved in the popup.
    Confirm {
        /// The selected live port.
        port: String,
        /// Exact offer displayed when the owner acted.
        ticket: BrowserPairTicket,
    },
    /// Resume this port after the popup confirmed the exact new offer.
    Resume {
        /// Selected live native connection.
        port: String,
        /// The code actually displayed in the desktop window.
        ticket: BrowserPairTicket,
    },
    /// Dismiss only the displayed offer.
    Decline {
        /// The selected live port.
        port: String,
        /// Exact offer displayed when the owner acted.
        ticket: BrowserPairTicket,
    },
    /// Retire only the selected grant.
    Revoke {
        /// The selected live port.
        port: String,
        /// Previously confirmed offer identifier.
        grant: String,
    },
}

/// Additional input from the checked native browser host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserHostSync {
    /// Existing protective Stop report. It remains effective before pairing.
    pub stop: HostStopState,
    /// One popup confirmation, when present.
    pub confirm: Option<BrowserPairTicket>,
    /// The checked extension and installed host negotiated typed tab-ownership messages.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tabs_capable: bool,
    /// Present only when the extension and installed host negotiate recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<BrowserHostRecovery>,
    /// An update bound to the current port grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_event: Option<super::browser_tabs::BrowserTabReport>,
}

/// Response to the new host poll. Older hosts keep using browser.host_state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHostSyncReply {
    /// Existing Stop receipt protocol.
    pub control: HostStopPoll,
    /// The state of precisely the calling port.
    pub pairing: BrowserPairState,
    /// At most one outstanding command on this paired port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_command: Option<super::browser_tabs::BrowserTabCommand>,
}
