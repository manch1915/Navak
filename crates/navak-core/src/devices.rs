//! Trusted device metadata, scopes and server-assigned client origins.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// A scope granted to a paired device. The remote gate defines its allowed methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Sessions, the feed, the queue, open requests and the outbox: read only.
    Read,
    /// Send a message to a session; edit, move and cancel queued messages.
    Send,
    /// Answer permission requests ("allow once" or "deny") and decide outbox entries.
    Approve,
}

impl Scope {
    /// Every scope.
    pub const ALL: [Self; 3] = [Self::Read, Self::Send, Self::Approve];

    /// The name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Send => "send",
            Self::Approve => "approve",
        }
    }
}

/// A set of scopes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Scopes(BTreeSet<Scope>);

impl Scopes {
    /// No scope.
    pub fn none() -> Self {
        Self::default()
    }

    /// Every scope.
    pub fn all() -> Self {
        Self(Scope::ALL.into_iter().collect())
    }

    /// Whether `scope` is in the set.
    pub fn contains(&self, scope: Scope) -> bool {
        self.0.contains(&scope)
    }

    /// The scopes, in a fixed order.
    pub fn iter(&self) -> impl Iterator<Item = Scope> + '_ {
        self.0.iter().copied()
    }
}

impl FromIterator<Scope> for Scopes {
    fn from_iter<I: IntoIterator<Item = Scope>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// The transport's authenticated view of a caller. This type has no wire representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientKind<'a> {
    /// A Windows named-pipe peer. Its process role is checked separately.
    Local,
    /// A paired device whose credential the remote gate has verified.
    Remote {
        /// The stable device identifier, read from storage.
        device: &'a str,
        /// The scopes in the authenticated grant.
        scopes: &'a Scopes,
    },
}

impl ClientKind<'_> {
    /// Whether this freshly authenticated grant may receive a response for the original device.
    pub fn permits_device_response(self, expected: &str, required: Option<Scope>) -> bool {
        matches!(self, Self::Remote { device, scopes } if device == expected
            && required.is_none_or(|scope| scopes.contains(scope)))
    }
}

/// A device as shown to its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    /// Stable device identifier.
    pub id: String,
    /// Name supplied during pairing.
    pub name: String,
    /// Granted scope names in their canonical order.
    pub scopes: Vec<String>,
    /// Milliseconds since the Unix epoch when pairing completed.
    pub created_at: u64,
    /// Milliseconds since the Unix epoch of the most recent use.
    pub last_seen_at: u64,
    /// When the owner revoked this device, if applicable.
    pub revoked_at: Option<u64>,
}

/// Bounded page ordered by immutable device id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePage {
    /// Metadata for the devices in this page.
    pub devices: Vec<TrustedDevice>,
    /// Pass back unchanged to read the following page.
    pub next_cursor: Option<String>,
}
