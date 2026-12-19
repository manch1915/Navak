//! The durable handoff from the poller to the worker.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::access::Owner;
use crate::inbound::Inbound;

/// The server forgets queued updates after one day.
pub(crate) const UPDATE_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// Work to dispatch after an update is committed. Other updates need only an id:
/// old messages have no effect and pairing confirmations are local to the current run.
#[derive(Clone, Serialize, Deserialize)]
pub enum PendingAction {
    /// A message or press, bound to the owner who was authorized at receipt.
    Owner {
        /// The sender and private chat checked at receipt.
        owner: Owner,
        /// The classified content the worker needs.
        inbound: Inbound,
    },
    /// Leave a group the bot was added to.
    Leave {
        /// The chat to leave.
        chat_id: i64,
    },
}

/// A failure of the caller's storage. The message must carry no secrets or user text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("storage: {0}")]
pub struct StoreError(String);

impl StoreError {
    /// An error with a short description.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Outcome of recording an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    /// First time: recorded now.
    New,
    /// Recorded before; do nothing.
    Duplicate,
}

/// Durable record of processed updates, implemented by the caller.
///
/// The engine keeps a table `telegram_updates(update_id PRIMARY KEY, ...)`. In
/// [`UpdateStore::commit`] it inserts the id and any pending payload atomically. One
/// poller per bot replays pending rows in order before fetching updates. A crash after
/// dispatch and before [`Self::finish`] can redeliver the action to the worker.
pub trait UpdateStore: Send {
    /// The next offset for this bot, or `None` if no new update was committed within the
    /// server's 24-hour retention window. After a long idle period ids can restart lower.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    fn resume_offset(&mut self) -> Result<Option<i64>, StoreError>;

    /// Whether `update_id` was committed before (checked before an update is classified,
    /// so a repeated pairing attempt is not counted twice).
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    fn is_committed(&mut self, update_id: i64) -> Result<bool, StoreError>;

    /// Records the id and optional payload atomically. A duplicate leaves the existing
    /// record untouched, including whether the payload has already been cleared.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be written; the poller then stops without
    /// confirming the update, so it is delivered again after a restart.
    fn commit(
        &mut self,
        update_id: i64,
        pending: Option<&PendingAction>,
    ) -> Result<Commit, StoreError>;

    /// Reads the oldest pending action without consuming it.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    fn next_pending(&mut self) -> Result<Option<(i64, PendingAction)>, StoreError>;

    /// Erases the payload after the worker handled it, retaining the id for deduplication.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be written.
    fn finish(&mut self, update_id: i64) -> Result<(), StoreError>;
}

/// Processed update ids in memory, for tests. Clones share the same record.
#[derive(Clone, Default)]
pub struct MemoryUpdateStore {
    inner: Arc<Mutex<MemoryInner>>,
}

#[derive(Default)]
struct MemoryInner {
    seen: BTreeSet<i64>,
    pending: BTreeMap<i64, PendingAction>,
    last_commit: Option<(i64, Instant)>,
    fail_commits: bool,
}

impl MemoryInner {
    fn recent_offset(&self) -> Option<i64> {
        self.last_commit
            .filter(|(_, at)| at.elapsed() < UPDATE_RETENTION)
            .map(|(id, _)| id.saturating_add(1))
    }
}

impl MemoryUpdateStore {
    /// Ids remembered; older ones are forgotten, the server never resends them once
    /// confirmed.
    const KEEP: usize = 1024;

    /// Number of committed ids still remembered.
    pub fn committed_count(&self) -> usize {
        self.lock().seen.len()
    }

    /// Makes every later commit fail, to test what a storage failure does.
    pub fn fail_commits(&self, fail: bool) {
        self.lock().fail_commits = fail;
    }

    fn lock(&self) -> MutexGuard<'_, MemoryInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl UpdateStore for MemoryUpdateStore {
    fn resume_offset(&mut self) -> Result<Option<i64>, StoreError> {
        Ok(self.lock().recent_offset())
    }

    fn is_committed(&mut self, update_id: i64) -> Result<bool, StoreError> {
        let inner = self.lock();
        Ok(inner.pending.contains_key(&update_id)
            || (inner.recent_offset().is_some() && inner.seen.contains(&update_id)))
    }

    fn commit(
        &mut self,
        update_id: i64,
        pending: Option<&PendingAction>,
    ) -> Result<Commit, StoreError> {
        let mut inner = self.lock();
        if inner.fail_commits {
            return Err(StoreError::new("commit refused"));
        }
        if inner.recent_offset().is_none() {
            inner.seen.clear();
        }
        if inner.pending.contains_key(&update_id) || !inner.seen.insert(update_id) {
            return Ok(Commit::Duplicate);
        }
        inner.last_commit = Some((update_id, Instant::now()));
        if let Some(action) = pending {
            inner.pending.insert(update_id, action.clone());
        }
        while inner.seen.len() > Self::KEEP {
            inner.seen.pop_first();
        }
        Ok(Commit::New)
    }

    fn next_pending(&mut self) -> Result<Option<(i64, PendingAction)>, StoreError> {
        Ok(self
            .lock()
            .pending
            .first_key_value()
            .map(|(id, action)| (*id, action.clone())))
    }

    fn finish(&mut self, update_id: i64) -> Result<(), StoreError> {
        self.lock().pending.remove(&update_id);
        Ok(())
    }
}
