//! Summaries by session, under small dense keys.
//!
//! The list compares, sorts and diffs thousands of rows on every event; a
//! `Copy` integer key keeps that free of string hashing and cloning. A key is
//! never reused while the store lives, so a row that left and a row that came
//! back are two different rows to the diff.

use std::collections::HashMap;

use navak_core::model::{SessionId, SessionSummary};

/// A session's place in the store: cheap to copy, compare and hash.
///
/// Valid only for the [`SessionList`](super::SessionList) that handed it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionKey(pub(crate) u32);

impl SessionKey {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Default)]
pub(crate) struct Store {
    slots: Vec<Option<SessionSummary>>,
    by_id: HashMap<SessionId, SessionKey>,
    /// Indexed by key: the row's data changed since the last diff.
    dirty: Vec<bool>,
    dirty_keys: Vec<SessionKey>,
}

/// What an upsert did to the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Upsert {
    Inserted(SessionKey),
    Changed(SessionKey),
    Unchanged(SessionKey),
}

impl Upsert {
    pub(crate) fn key(self) -> SessionKey {
        match self {
            Self::Inserted(key) | Self::Changed(key) | Self::Unchanged(key) => key,
        }
    }
}

impl Store {
    /// One past the largest key handed out: the size of per-key tables.
    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn len(&self) -> usize {
        self.by_id.len()
    }

    pub(crate) fn get(&self, key: SessionKey) -> Option<&SessionSummary> {
        self.slots.get(key.index()).and_then(Option::as_ref)
    }

    pub(crate) fn key_of(&self, id: &SessionId) -> Option<SessionKey> {
        self.by_id.get(id).copied()
    }

    /// Every live session, in key order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (SessionKey, &SessionSummary)> {
        self.slots.iter().enumerate().filter_map(|(index, slot)| {
            slot.as_ref()
                .map(|summary| (SessionKey(index as u32), summary))
        })
    }

    pub(crate) fn upsert(&mut self, summary: SessionSummary) -> Upsert {
        if let Some(key) = self.by_id.get(&summary.id).copied() {
            let slot = &mut self.slots[key.index()];
            if slot.as_ref() == Some(&summary) {
                return Upsert::Unchanged(key);
            }
            *slot = Some(summary);
            self.mark_dirty(key);
            return Upsert::Changed(key);
        }
        let key = SessionKey(self.slots.len() as u32);
        self.by_id.insert(summary.id.clone(), key);
        self.slots.push(Some(summary));
        self.dirty.push(false);
        Upsert::Inserted(key)
    }

    pub(crate) fn remove(&mut self, id: &SessionId) -> Option<SessionKey> {
        let key = self.by_id.remove(id)?;
        self.slots[key.index()] = None;
        Some(key)
    }

    pub(crate) fn is_dirty(&self, key: SessionKey) -> bool {
        self.dirty.get(key.index()).copied().unwrap_or(false)
    }

    pub(crate) fn clear_dirty(&mut self) {
        for key in self.dirty_keys.drain(..) {
            if let Some(flag) = self.dirty.get_mut(key.index()) {
                *flag = false;
            }
        }
    }

    fn mark_dirty(&mut self, key: SessionKey) {
        if let Some(flag) = self.dirty.get_mut(key.index())
            && !*flag
        {
            *flag = true;
            self.dirty_keys.push(key);
        }
    }
}
