//! The journal of what remote devices did. An entry says who, when, which method and how
//! it ended; it never holds parameters, so message text, commands and tool output cannot
//! end up in it.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::clock::Millis;
use crate::device::DeviceId;

/// What happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuditAction {
    /// A device signed in (or failed to).
    SignIn,
    /// A call to an engine method. Only the name is kept, and only a name from the
    /// allow-list or the protocol: unknown names are recorded as `other`.
    Call {
        /// The method.
        method: String,
    },
    /// The phone claimed a pairing code.
    PairingClaimed,
    /// The owner confirmed a pairing on the machine.
    PairingConfirmed,
    /// The owner refused a pairing on the machine.
    PairingRefused,
    /// A device finished pairing and got its token.
    Paired,
    /// The owner revoked the device.
    Revoked,
}

/// How it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    /// Done or let through.
    Allowed,
    /// Refused; the reason is a fixed phrase from this crate, never caller input.
    Refused {
        /// Why, e.g. `forbidden`, `rate_limited`, `revoked`.
        reason: String,
    },
}

/// One journal entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// When.
    pub at: Millis,
    /// Which device; `None` when the token matched no device.
    pub device: Option<DeviceId>,
    /// What.
    pub action: AuditAction,
    /// How it ended.
    pub outcome: AuditOutcome,
}

/// Where journal entries go. The engine plugs in its database or log file.
pub trait AuditLog: Send + Sync {
    /// Keep `entry`. Failing to keep it must not fail the action it describes; an
    /// implementation logs its own errors.
    fn append(&self, entry: AuditEntry);
}

/// The last entries in memory, oldest dropped first.
#[derive(Debug)]
pub struct MemoryAuditLog {
    capacity: usize,
    entries: Mutex<VecDeque<AuditEntry>>,
}

impl MemoryAuditLog {
    /// A journal that keeps the last `capacity` entries.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Mutex::new(VecDeque::new()),
        }
    }

    /// The kept entries, oldest first.
    pub fn entries(&self) -> Vec<AuditEntry> {
        self.lock().iter().cloned().collect()
    }

    /// The kept entries of one device, oldest first.
    pub fn for_device(&self, device: &DeviceId) -> Vec<AuditEntry> {
        self.lock()
            .iter()
            .filter(|e| e.device.as_ref() == Some(device))
            .cloned()
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<AuditEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for MemoryAuditLog {
    fn default() -> Self {
        Self::new(1000)
    }
}

impl AuditLog for MemoryAuditLog {
    fn append(&self, entry: AuditEntry) {
        let mut entries = self.lock();
        if entries.len() == self.capacity {
            entries.pop_front();
        }
        entries.push_back(entry);
    }
}

/// The method name as it may be journaled: a name the caller sent goes in only if it is a
/// short dotted lowercase identifier, so that a hostile "method" cannot smuggle text in.
pub(crate) fn journal_method(method: &str) -> String {
    let ok = !method.is_empty()
        && method.len() <= 64
        && method
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'.' || b == b'_');
    if ok {
        method.to_owned()
    } else {
        "other".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_journal_should_drop_the_oldest() {
        let log = MemoryAuditLog::new(2);
        for at in 0..3 {
            log.append(AuditEntry {
                at,
                device: None,
                action: AuditAction::SignIn,
                outcome: AuditOutcome::Allowed,
            });
        }
        let kept: Vec<_> = log.entries().iter().map(|e| e.at).collect();
        assert_eq!(kept, [1, 2]);
    }

    #[test]
    fn only_identifier_like_methods_should_be_journaled() {
        assert_eq!(journal_method("sessions.send"), "sessions.send");
        assert_eq!(journal_method("rm -rf /"), "other");
        assert_eq!(journal_method("password=hunter2"), "other");
        assert_eq!(journal_method(&"a".repeat(65)), "other");
        assert_eq!(journal_method(""), "other");
    }
}
