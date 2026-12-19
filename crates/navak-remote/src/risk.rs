//! The risk of an outbox entry, as the engine classified it, and the port the gate reads
//! it through.
//!
//! A remote device behaves like the Telegram bot: an entry of high risk (mail or messages
//! to people, protected branches, money, deletion) is approved only in the window; from a
//! phone it can only be rejected. The gate asks the engine for the risk before the call
//! runs, and an entry whose risk it cannot learn is treated as high.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

/// How much is at stake if an outbox entry goes out. Same two levels as the Telegram
/// bot's `Risk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Risk {
    /// A message to the owner's own chat, a push to the owner's own unprotected branch:
    /// may be approved from a remote device.
    Low,
    /// Mail or messages to people, protected branches, money, deletion: approved only in
    /// the window; a remote device may only reject it.
    High,
}

/// The engine's view of the outbox, as far as the gate needs it.
pub trait OutboxRisks: Send + Sync {
    /// The risk of the entry `entry_id`, or `None` when the entry is unknown or its risk
    /// could not be read. `None` refuses an approval, so a failed lookup errs on the
    /// side of the window.
    fn risk(&self, entry_id: &str) -> Option<Risk>;
}

/// No outbox is connected: every risk is unknown, so no approval passes.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnknownOutboxRisks;

impl OutboxRisks for UnknownOutboxRisks {
    fn risk(&self, _entry_id: &str) -> Option<Risk> {
        None
    }
}

/// Risks kept in memory, for tests and for a listener that caches what the engine sent.
#[derive(Debug, Default)]
pub struct MemoryOutboxRisks {
    entries: Mutex<HashMap<String, Risk>>,
}

impl MemoryOutboxRisks {
    /// An empty map: every risk is unknown.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the risk of `entry_id`.
    pub fn set(&self, entry_id: &str, risk: Risk) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(entry_id.to_owned(), risk);
    }

    /// Forget `entry_id` (it left the outbox).
    pub fn remove(&self, entry_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(entry_id);
    }
}

impl OutboxRisks for MemoryOutboxRisks {
    fn risk(&self, entry_id: &str) -> Option<Risk> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(entry_id)
            .copied()
    }
}
