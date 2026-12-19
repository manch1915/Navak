//! Where paired devices are kept. The engine plugs in its database (`navak-store`); tests
//! and a first wiring use [`MemoryDeviceStore`].

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use crate::clock::Millis;
use crate::device::{Device, DeviceId};
use crate::error::StoreError;
use crate::token::TokenHash;

/// Storage of paired devices. Implementations keep the [`Device`] as given: only the token
/// hash, never a token.
pub trait DeviceStore: Send + Sync {
    /// Every device, revoked ones included.
    fn list(&self) -> Result<Vec<Device>, StoreError>;
    /// Resolve a credential without retaining its plaintext. Durable stores use
    /// their unique digest index. The fallback checks every row.
    fn by_token_hash(&self, hash: TokenHash) -> Result<Option<Device>, StoreError> {
        let mut matched = None;
        for device in self.list()? {
            if device.token_hash == hash {
                matched = Some(device);
            }
        }
        Ok(matched)
    }
    /// One device.
    fn get(&self, id: &DeviceId) -> Result<Option<Device>, StoreError>;
    /// Insert a newly paired device. Existing ids and token hashes must be rejected.
    fn insert(&self, device: Device) -> Result<(), StoreError>;
    /// Advance last use only if this credential still belongs to an active device.
    /// A late write must never undo a revocation or move last use backwards.
    fn touch(&self, id: &DeviceId, hash: TokenHash, now: Millis) -> Result<bool, StoreError>;
    /// Revoke an active device; true if the row changed.
    fn revoke(&self, id: &DeviceId, now: Millis) -> Result<bool, StoreError>;
    /// Atomically revoke all active devices and return only the changed ids.
    fn revoke_all(&self, now: Millis) -> Result<Vec<DeviceId>, StoreError>;
    /// Delete a device; `false` if there was none.
    fn delete(&self, id: &DeviceId) -> Result<bool, StoreError>;
}

/// Devices in memory.
#[derive(Debug, Default)]
pub struct MemoryDeviceStore(Mutex<BTreeMap<DeviceId, Device>>);

impl MemoryDeviceStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<DeviceId, Device>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl DeviceStore for MemoryDeviceStore {
    fn list(&self) -> Result<Vec<Device>, StoreError> {
        Ok(self.lock().values().cloned().collect())
    }

    fn get(&self, id: &DeviceId) -> Result<Option<Device>, StoreError> {
        Ok(self.lock().get(id).cloned())
    }

    fn insert(&self, device: Device) -> Result<(), StoreError> {
        let mut rows = self.lock();
        if rows.contains_key(&device.id) || rows.values().any(|d| d.token_hash == device.token_hash)
        {
            return Err(StoreError::Backend("duplicate device credential".into()));
        }
        rows.insert(device.id.clone(), device);
        Ok(())
    }

    fn touch(&self, id: &DeviceId, hash: TokenHash, now: Millis) -> Result<bool, StoreError> {
        let mut rows = self.lock();
        let Some(device) = rows
            .get_mut(id)
            .filter(|d| !d.is_revoked() && d.token_hash == hash)
        else {
            return Ok(false);
        };
        device.last_seen_at = device.last_seen_at.max(now);
        Ok(true)
    }

    fn revoke(&self, id: &DeviceId, now: Millis) -> Result<bool, StoreError> {
        let mut rows = self.lock();
        let Some(device) = rows.get_mut(id).filter(|d| !d.is_revoked()) else {
            return Ok(false);
        };
        device.revoked_at = Some(now);
        Ok(true)
    }

    fn revoke_all(&self, now: Millis) -> Result<Vec<DeviceId>, StoreError> {
        let mut rows = self.lock();
        Ok(rows
            .values_mut()
            .filter(|d| !d.is_revoked())
            .map(|d| {
                d.revoked_at = Some(now);
                d.id.clone()
            })
            .collect())
    }

    fn delete(&self, id: &DeviceId) -> Result<bool, StoreError> {
        Ok(self.lock().remove(id).is_some())
    }
}
