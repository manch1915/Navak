//! Owner desktop control of mutual, read-only theme exchange between computers.

use serde::{Deserialize, Serialize};

/// First local protocol version with theme peer controls.
pub const SINCE_MINOR: u32 = 64;
/// First desktop version able to review explicit colour-sharing invitations.
pub const COLORS_SINCE_MINOR: u32 = 66;

/// An action taken in the registered desktop window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThemePeerRequest {
    /// Read this installation's listener, invitation and links.
    Status,
    /// Generate a short-lived public invitation at the displayed listener origin.
    Offer {
        /// Exact listener origin shown to the owner.
        origin: String,
    },
    /// Generate an invitation for theme, accent and neutral tint. Both owners must choose this scope.
    OfferColors {
        /// Exact listener origin shown to the owner.
        origin: String,
    },
    /// Inspect a pasted public card and compute the comparison fingerprint without connecting.
    Preview {
        /// Local offer identifier.
        offer: String,
        /// Pasted card text.
        card: String,
    },
    /// Approve the exact comparison previously shown to this window.
    Confirm {
        /// Local offer identifier.
        offer: String,
        /// Pasted card text.
        card: String,
        /// Full fingerprint returned by preview.
        link: String,
    },
    /// Discard the exact pending invitation.
    Cancel {
        /// Local offer identifier.
        offer: String,
    },
    /// Permanently end the named link.
    Revoke {
        /// Full link fingerprint.
        link: String,
    },
}

impl ThemePeerRequest {
    /// The protocol minor required to interpret the scope of this action.
    pub const fn since_minor(&self) -> u32 {
        match self {
            Self::OfferColors { .. } => COLORS_SINCE_MINOR,
            _ => SINCE_MINOR,
        }
    }
}

/// Public invitation, safe to copy to the other computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePeerOffer {
    /// Hex public key identifying this offer.
    pub id: String,
    /// Complete portable public card (JSON).
    pub card: String,
    /// Deadline in milliseconds since the epoch.
    pub expires_at: u64,
}

/// Details shown before approving a peer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePeerPreview {
    /// Both invitations include the accent and neutral tint. Old links share only the theme.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub colors: bool,
    /// Full lowercase hex comparison fingerprint. Show it grouped for comparison.
    pub link: String,
    /// Peer installation UUID.
    pub installation: String,
    /// Canonical peer HTTPS origin.
    pub origin: String,
}

/// Connection status of an approved link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePeerPhase {
    /// Waiting for the first signed answer from the other computer.
    Waiting,
    /// A signed exchange succeeded.
    Connected,
    /// A connection attempt failed.
    Unavailable,
    /// The peer speaks another version.
    Incompatible,
    /// Local credentials, origin or counter require a fresh pairing.
    NeedsPairing,
}

/// A locally approved peer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePeerInfo {
    /// Identity displayed at approval.
    #[serde(flatten)]
    pub peer: ThemePeerPreview,
    /// Latest status.
    pub phase: ThemePeerPhase,
}

/// Authoritative desktop state following any operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePeerState {
    /// This endpoint and window can create and review colour-sharing invitations.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_colors: bool,
    /// Local installation UUID.
    pub installation: String,
    /// Current listener's exact public HTTPS origin, when enabled.
    pub origin: Option<String>,
    /// Current pending local invitation.
    pub offer: Option<ThemePeerOffer>,
    /// Displayed only as a result of a successful preview.
    pub preview: Option<ThemePeerPreview>,
    /// Locally approved links; revoked links are hidden.
    pub peers: Vec<ThemePeerInfo>,
}
