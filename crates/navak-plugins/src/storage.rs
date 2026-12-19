//! Private storage for an installed, explicitly enabled and signed plugin.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use navak_store::{Store, plugins::PluginStorageScope};

use crate::{Manifest, PackageLimits, PluginRecord, TrustedPublishers, verify_package};

pub use crate::StorageError;

impl From<navak_store::Error> for StorageError {
    fn from(error: navak_store::Error) -> Self {
        match error {
            navak_store::Error::PluginStorageDenied => Self::Denied,
            navak_store::Error::PluginStorageLimit => Self::Limit,
            _ => Self::Unavailable,
        }
    }
}

/// An immutable binding between verified component bytes, the owner's installed revision,
/// and the publisher's private namespace.
pub struct InstalledStorage {
    store: Store,
    scope: Arc<PluginStorageScope>,
    installed: Arc<navak_store::plugins::StoredPlugin>,
    manifest: Manifest,
    wasm_sha256: String,
    trust: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl std::fmt::Debug for InstalledStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstalledStorage").finish_non_exhaustive()
    }
}

impl InstalledStorage {
    /// Open on a host worker thread. Supply the revision from the installation library
    /// and a reader of the current trust configuration that returns an empty set on error.
    ///
    /// # Errors
    /// Rejects changed revisions, invalid archives, and missing or mismatched grants.
    pub fn open(
        store: Store,
        id: &str,
        revision: &str,
        current_trust: impl Fn() -> TrustedPublishers + Send + Sync + 'static,
    ) -> Result<Self, StorageError> {
        Self::open_while_active(store, id, revision, current_trust, || true)
    }

    /// Opens storage for a private channel whose owner can permanently close it.
    /// The final liveness check follows publisher verification, immediately before commit admission.
    ///
    /// # Errors
    /// Refuses a closed channel or an installation rejected by [`Self::open`].
    pub fn open_while_active(
        store: Store,
        id: &str,
        revision: &str,
        current_trust: impl Fn() -> TrustedPublishers + Send + Sync + 'static,
        active: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self, StorageError> {
        if !active() {
            return Err(StorageError::Denied);
        }
        let selected_id = id.to_owned();
        let selected_revision = revision.to_owned();
        let (installed, record, archive) = store.call_blocking(move |db| {
            let row = db
                .plugin_record(&selected_id)?
                .filter(|row| row.revision == selected_revision)
                .ok_or(navak_store::Error::PluginStorageDenied)?;
            let record: PluginRecord = serde_json::from_str(&row.record)
                .map_err(|_| navak_store::Error::PluginStorageDenied)?;
            if record.id != selected_id
                || !record.enabled
                || !record.granted.storage
                || !record.requested.storage
            {
                return Err(navak_store::Error::PluginStorageDenied);
            }
            let archive = db
                .plugin_archive_bounded(
                    &selected_id,
                    &row.revision,
                    PackageLimits::default().max_package_bytes,
                )?
                .ok_or(navak_store::Error::PluginStorageDenied)?;
            Ok((row, record, archive))
        })?;
        if crate::package::wasm_sha256(&archive) != installed.digest {
            return Err(StorageError::Denied);
        }
        let package = verify_package(&archive, &current_trust(), &PackageLimits::default())
            .map_err(|_| StorageError::Denied)?;
        if PluginRecord::after_install(Some(&record), &package).map_err(|_| StorageError::Denied)?
            != record
        {
            return Err(StorageError::Denied);
        }
        if !active() {
            return Err(StorageError::Denied);
        }
        let publisher = package.manifest().publisher.clone();
        let signing_key = package.signing_key().to_owned();
        let trust_lost = AtomicBool::new(false);
        Ok(Self {
            scope: Arc::new(PluginStorageScope {
                id: id.to_owned(),
                revision: revision.to_owned(),
                publisher: package.publisher().to_string(),
                signing_key: package.signing_key().to_owned(),
            }),
            store,
            installed: Arc::new(installed),
            manifest: package.manifest().clone(),
            wasm_sha256: package.wasm_sha256().to_owned(),
            trust: Arc::new(move || {
                if trust_lost.load(Ordering::Acquire) || !active() {
                    return false;
                }
                if current_trust().key_line(&publisher) != Some(signing_key.as_str()) {
                    trust_lost.store(true, Ordering::Release);
                }
                // A publisher file read can overlap shutdown of this host.
                !trust_lost.load(Ordering::Acquire) && active()
            }),
        })
    }

    /// Signed manifest for the matching load request.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Digest of the verified component for the matching load request.
    pub fn wasm_sha256(&self) -> &str {
        &self.wasm_sha256
    }

    fn trusted_scope(&self) -> Result<Arc<PluginStorageScope>, StorageError> {
        if !(self.trust)() {
            return Err(StorageError::Denied);
        }
        Ok(self.scope.clone())
    }

    /// Read a guest key on the plugin worker.
    ///
    /// # Errors
    /// Returns a fixed denial, limit or availability error.
    pub fn get(&self, key: String) -> Result<Option<String>, StorageError> {
        let scope = self.trusted_scope()?;
        let trust = self.trust.clone();
        let installed = self.installed.clone();
        Ok(self.store.call_blocking(move |db| {
            db.plugin_storage_get_bound(&scope, &key, Some(&installed), || trust())
        })?)
    }

    /// Replace one guest value on the plugin worker.
    ///
    /// # Errors
    /// Failed authorization or limits preserve the existing value.
    pub fn set(&self, key: String, value: String) -> Result<(), StorageError> {
        let scope = self.trusted_scope()?;
        let trust = self.trust.clone();
        let installed = self.installed.clone();
        Ok(self.store.call_blocking(move |db| {
            db.plugin_storage_set_bound(&scope, &key, &value, Some(&installed), || trust())
        })?)
    }
}

impl crate::PrivateStorage for InstalledStorage {
    fn get(&self, key: String) -> Result<Option<String>, StorageError> {
        InstalledStorage::get(self, key)
    }

    fn set(&self, key: String, value: String) -> Result<(), StorageError> {
        InstalledStorage::set(self, key, value)
    }
}

#[cfg(test)]
pub(crate) mod tests;
