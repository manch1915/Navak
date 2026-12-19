//! Owner desktop control of phone pairing (protocol 1.59).

use std::fmt;

use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub(crate) const SINCE_MINOR: u32 = 59;

/// Create a pairing at the exact HTTPS origin shown in the device panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingOfferRequest {
    /// Origin of the active listener as returned by the engine.
    pub origin: String,
}

/// One-time material, returned only on the connection that requested the offer.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingOffered {
    /// Public identifier used by the desktop.
    pub id: String,
    /// One-time code for manual entry on the pairing page.
    pub code: String,
    /// Offer deadline in Unix milliseconds.
    pub expires_at: u64,
    /// Square QR symbol width, excluding the four-module quiet zone.
    pub qr_width: u16,
    /// Row-major QR modules. A dark module is true.
    pub qr_modules: Vec<bool>,
}

impl fmt::Debug for PairingOffered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingOffered")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Open pairings the owner may inspect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingList {
    /// Canonical HTTPS origin while the listener is bound.
    pub origin: Option<String>,
    /// Offers, claims awaiting a decision and grants awaiting collection.
    pub pairings: Vec<PairingSummary>,
}

/// Public information about an open pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingSummary {
    /// Public pairing identifier.
    pub id: String,
    /// Deadline of the current phase in Unix milliseconds.
    pub expires_at: u64,
    /// Current phase and any information needed to check the phone.
    pub state: PairingPhase,
}

/// An open pairing's phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingPhase {
    /// The code has never been claimed.
    Offered,
    /// The owner must compare the two screens before granting scopes.
    AwaitingConfirmation {
        /// Name the phone supplied.
        device_name: String,
        /// Fingerprint of the claimant's key.
        key_fingerprint: String,
        /// Two digits shown on both screens.
        check_code: String,
    },
    /// The phone can collect its token.
    Confirmed,
}

/// A pairing the owner intends to cancel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingRef {
    /// Public pairing id.
    pub id: String,
}

/// A scope explicitly granted by the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingScope {
    /// Read sessions, queue, requests and outbox.
    Read,
    /// Send and edit queued messages.
    Send,
    /// Decide requests and permitted outbox entries.
    Approve,
}

/// Confirm the exact claim the owner checked on both screens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingConfirm {
    /// Public pairing id.
    pub id: String,
    /// Fingerprint from the displayed pending claim.
    pub key_fingerprint: String,
    /// Two digits from the displayed pending claim.
    pub check_code: String,
    /// Only these scopes will be granted.
    pub scopes: Vec<PairingScope>,
}
