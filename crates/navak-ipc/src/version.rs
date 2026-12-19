//! The protocol version and the rule that decides whether two peers can talk.
//!
//! This is the only place where compatibility is decided, so changing the rule
//! (for example to "engine minor must be at least the client's minor") means
//! changing [`ProtocolVersion::is_compatible_with`] and nothing else.

use serde::{Deserialize, Serialize};

/// A protocol version, `major.minor`.
///
/// `major` changes when an existing message changes shape or meaning;
/// `minor` changes when something is only added (a method, an event, an optional field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProtocolVersion {
    /// Incremented on breaking changes.
    pub major: u32,
    /// Incremented on additive changes.
    pub minor: u32,
}

/// The version this build speaks.
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion {
    major: 1,
    minor: 83,
};

impl ProtocolVersion {
    /// Whether a peer speaking `other` can talk to a peer speaking `self`.
    ///
    /// The rule is an exact major match. Minor differences are tolerated because
    /// additions are safe both ways: an older peer answers an unknown method with
    /// `unknown_method` and skips events it does not know.
    pub fn is_compatible_with(self, other: ProtocolVersion) -> bool {
        self.major == other.major
    }
}

impl std::fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_compatible_with_should_accept_a_different_minor() {
        let newer = ProtocolVersion {
            major: PROTOCOL_VERSION.major,
            minor: PROTOCOL_VERSION.minor + 3,
        };

        assert!(PROTOCOL_VERSION.is_compatible_with(newer));
    }

    #[test]
    fn is_compatible_with_should_reject_a_different_major() {
        let next = ProtocolVersion {
            major: PROTOCOL_VERSION.major + 1,
            minor: 0,
        };

        assert!(!PROTOCOL_VERSION.is_compatible_with(next));
    }
}
