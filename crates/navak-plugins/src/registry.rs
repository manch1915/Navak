//! Installed plugins and whether they are on.
//!
//! A plugin is recorded switched off. Turning it on is the owner's confirmation of the
//! permissions it asks for: [`PluginRegistry::enable`] takes the permissions the owner saw
//! and refuses if the plugin asks for more. An update that asks for more than was granted
//! switches the plugin off until the owner confirms again. Every change is saved through a
//! [`PluginStore`] before it shows in the registry, so a failed save changes nothing.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::manifest::Permissions;
use crate::package::VerifiedPackage;
use crate::publishers::PublisherId;

/// Largest registry file read.
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;

/// One installed plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecord {
    /// Plugin id, also its folder name.
    pub id: String,
    /// The name people see.
    pub name: String,
    /// Installed version.
    pub version: Version,
    /// The publisher that signed it.
    pub publisher: PublisherId,
    /// Normalized public key that signed this version. Older records are reconfirmed
    /// on the next installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
    /// SHA-256 of `plugin.wasm`.
    pub wasm_sha256: String,
    /// What the installed version asks for.
    pub requested: Permissions,
    /// What the owner confirmed.
    pub granted: Permissions,
    /// Whether it is on.
    pub enabled: bool,
}

impl PluginRecord {
    /// Whether the presently configured publisher still has this record's signing key.
    pub fn trusted_by(&self, trust: &crate::TrustedPublishers) -> bool {
        self.signing_key
            .as_deref()
            .is_some_and(|key| trust.key_line(&self.publisher) == Some(key))
    }

    /// Enables precisely the requested permissions after the owner confirms them.
    ///
    /// # Errors
    /// Returns an error if the confirmation omits a requested permission.
    pub fn confirm(&mut self, confirmed: &Permissions) -> Result<(), RegistryError> {
        if !self.requested.is_within(confirmed) {
            return Err(RegistryError::NotConfirmed(self.id.clone()));
        }
        self.granted = self.requested.clone();
        self.enabled = true;
        Ok(())
    }

    /// Computes the installed state for a verified package without writing to a store.
    /// A new plugin starts disabled. A previously confirmed grant applies only to the
    /// same publisher and to permissions it already covers.
    ///
    /// # Errors
    /// Refuses a different plugin id, publisher or an older version.
    pub fn after_install(
        previous: Option<&Self>,
        package: &VerifiedPackage,
    ) -> Result<Self, RegistryError> {
        let m = package.manifest();
        if let Some(record) = previous {
            if record.id != m.id {
                return Err(RegistryError::NotFound(m.id.clone()));
            }
            if &record.publisher != package.publisher() {
                return Err(RegistryError::PublisherChanged {
                    id: m.id.clone(),
                    installed: record.publisher.clone(),
                    offered: package.publisher().clone(),
                });
            }
            if m.version.cmp_precedence(&record.version).is_lt() {
                return Err(RegistryError::Downgrade {
                    id: m.id.clone(),
                    installed: record.version.clone(),
                    offered: m.version.clone(),
                });
            }
        }
        let same_key = previous.filter(|r| r.signing_key.as_deref() == Some(package.signing_key()));
        let granted = same_key.map_or_else(Permissions::default, |record| record.granted.clone());
        Ok(Self {
            id: m.id.clone(),
            name: m.name.clone(),
            version: m.version.clone(),
            publisher: package.publisher().clone(),
            signing_key: Some(package.signing_key().to_owned()),
            wasm_sha256: package.wasm_sha256().to_owned(),
            enabled: same_key.is_some_and(|record| record.enabled)
                && m.permissions.is_within(&granted),
            requested: m.permissions.clone(),
            granted,
        })
    }
}

/// Why the store failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Reading or writing failed.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },
    /// The saved data cannot be read.
    #[error("plugin registry is damaged: {0}")]
    Format(String),
}

/// Where the registry is kept.
pub trait PluginStore {
    /// All records.
    ///
    /// # Errors
    /// [`StoreError`] when they cannot be read.
    fn load(&self) -> Result<Vec<PluginRecord>, StoreError>;

    /// Replaces all records.
    ///
    /// # Errors
    /// [`StoreError`] when they cannot be written; the previous records stay.
    fn save(&self, records: &[PluginRecord]) -> Result<(), StoreError>;
}

/// A store in memory, for tests and for a session without a profile.
#[derive(Debug, Default)]
pub struct MemoryStore {
    records: Mutex<Vec<PluginRecord>>,
}

impl PluginStore for MemoryStore {
    fn load(&self) -> Result<Vec<PluginRecord>, StoreError> {
        Ok(self
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone())
    }

    fn save(&self, records: &[PluginRecord]) -> Result<(), StoreError> {
        *self.records.lock().unwrap_or_else(PoisonError::into_inner) = records.to_vec();
        Ok(())
    }
}

/// A JSON file, replaced whole on every save (written beside it, then renamed over it).
#[derive(Debug, Clone)]
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    /// A store at `path`; the file need not exist yet.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl PluginStore for FileStore {
    fn load(&self) -> Result<Vec<PluginRecord>, StoreError> {
        let io = |source| StoreError::Io {
            path: self.path.clone(),
            source,
        };
        let file = match std::fs::File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io(e)),
        };
        let mut bytes = Vec::new();
        file.take(MAX_STORE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() as u64 > MAX_STORE_BYTES {
            return Err(StoreError::Format("file is too large".into()));
        }
        serde_json::from_slice(&bytes).map_err(|e| StoreError::Format(e.to_string()))
    }

    fn save(&self, records: &[PluginRecord]) -> Result<(), StoreError> {
        let dir = self
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let io = |source| StoreError::Io {
            path: self.path.clone(),
            source,
        };
        std::fs::create_dir_all(dir).map_err(io)?;
        let json =
            serde_json::to_vec_pretty(records).map_err(|e| StoreError::Format(e.to_string()))?;
        if json.len() as u64 > MAX_STORE_BYTES {
            return Err(StoreError::Format("file is too large".into()));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        std::io::Write::write_all(&mut tmp, &json).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        tmp.persist(&self.path).map_err(|e| io(e.error))?;
        Ok(())
    }
}

/// Why a registry change was refused.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// No plugin with that id.
    #[error("no plugin {0}")]
    NotFound(String),
    /// An update signed by a different publisher than the installed version.
    #[error("plugin {id} is from {installed}; a package from {offered} cannot replace it")]
    PublisherChanged {
        /// Plugin id.
        id: String,
        /// Publisher of the installed version.
        installed: PublisherId,
        /// Publisher of the package.
        offered: PublisherId,
    },
    /// An older version than the installed one.
    #[error("plugin {id} {installed} is installed; {offered} is older")]
    Downgrade {
        /// Plugin id.
        id: String,
        /// Installed version.
        installed: Version,
        /// Offered version.
        offered: Version,
    },
    /// The owner confirmed less than the plugin asks for.
    #[error("plugin {0} asks for permissions that were not confirmed")]
    NotConfirmed(String),
    /// Saving failed; nothing changed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// The installed plugins, kept in a [`PluginStore`].
#[derive(Debug)]
pub struct PluginRegistry<S: PluginStore> {
    store: S,
    records: Vec<PluginRecord>,
}

impl<S: PluginStore> PluginRegistry<S> {
    /// Reads the registry from `store`.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    pub fn open(store: S) -> Result<Self, StoreError> {
        let records = store.load()?;
        Ok(Self { store, records })
    }

    /// Every installed plugin.
    pub fn list(&self) -> &[PluginRecord] {
        &self.records
    }

    /// One plugin.
    pub fn get(&self, id: &str) -> Option<&PluginRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    /// The plugins that are on.
    pub fn enabled(&self) -> impl Iterator<Item = &PluginRecord> {
        self.records.iter().filter(|r| r.enabled)
    }

    /// Records an installed or updated package. A new plugin starts off. An update keeps
    /// the plugin on only if it asks for nothing beyond what was granted.
    ///
    /// # Errors
    /// [`RegistryError::PublisherChanged`], [`RegistryError::Downgrade`], or a store error.
    pub fn record_install(
        &mut self,
        package: &VerifiedPackage,
    ) -> Result<&PluginRecord, RegistryError> {
        let m = package.manifest();
        let mut next = self.records.clone();
        let record = PluginRecord::after_install(self.get(&m.id), package)?;
        if let Some(installed) = next.iter_mut().find(|r| r.id == m.id) {
            *installed = record;
        } else {
            next.push(record);
        }
        self.commit(next)?;
        self.get(&m.id)
            .ok_or_else(|| RegistryError::NotFound(m.id.clone()))
    }

    /// Turns a plugin on with the permissions the owner confirmed. `confirmed` must cover
    /// what the plugin asks for; it is stored as the grant.
    ///
    /// # Errors
    /// [`RegistryError::NotFound`], [`RegistryError::NotConfirmed`], or a store error.
    pub fn enable(&mut self, id: &str, confirmed: &Permissions) -> Result<(), RegistryError> {
        let mut next = self.records.clone();
        let r = next
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| RegistryError::NotFound(id.to_owned()))?;
        r.confirm(confirmed)?;
        self.commit(next)
    }

    /// Turns a plugin off. The grant stays, so turning it back on asks the same question.
    ///
    /// # Errors
    /// [`RegistryError::NotFound`] or a store error.
    pub fn disable(&mut self, id: &str) -> Result<(), RegistryError> {
        let mut next = self.records.clone();
        let r = next
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| RegistryError::NotFound(id.to_owned()))?;
        r.enabled = false;
        self.commit(next)
    }

    /// Forgets a plugin and returns its record; removing its folder is the caller's part.
    ///
    /// # Errors
    /// [`RegistryError::NotFound`] or a store error.
    pub fn remove(&mut self, id: &str) -> Result<PluginRecord, RegistryError> {
        let mut next = self.records.clone();
        let at = next
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| RegistryError::NotFound(id.to_owned()))?;
        let record = next.remove(at);
        self.commit(next)?;
        Ok(record)
    }

    fn commit(&mut self, next: Vec<PluginRecord>) -> Result<(), RegistryError> {
        self.store.save(&next)?;
        self.records = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::tests::{good_package, trusted};
    use crate::package::{PackageLimits, verify_package};
    use navak_update::testing::TestKey;

    fn package_with(key: &TestKey, publisher: &str, version: &str, perms: &str) -> VerifiedPackage {
        let manifest = format!(
            "format = 1\nid = \"hello\"\nname = \"Hello\"\nversion = \"{version}\"\n\
             publisher = \"{publisher}\"\napi = \"0.1.0\"\n\n[permissions]\n{perms}\n"
        );
        let payload = crate::encode_payload(&[
            (crate::MANIFEST_FILE, manifest.as_bytes()),
            (crate::WASM_FILE, crate::package::tests::WASM),
        ])
        .unwrap();
        let bytes = crate::seal(&payload, &key.sign(&payload)).unwrap();
        verify_package(&bytes, &trusted(publisher, key), &PackageLimits::default()).unwrap()
    }

    fn storage() -> Permissions {
        Permissions {
            storage: true,
            ..Permissions::default()
        }
    }

    #[test]
    fn a_new_plugin_is_off_until_its_permissions_are_confirmed() {
        let key = TestKey::generate().unwrap();
        let mut reg = PluginRegistry::open(MemoryStore::default()).unwrap();
        let pkg = package_with(&key, "acme", "0.1.0", "storage = true");
        let r = reg.record_install(&pkg).unwrap();
        assert!(!r.enabled);
        assert!(r.granted.is_empty());
        assert_eq!(reg.enabled().count(), 0);
        assert!(matches!(
            reg.enable("hello", &Permissions::default()),
            Err(RegistryError::NotConfirmed(_))
        ));
        assert!(!reg.get("hello").unwrap().enabled);
        let mut more = storage();
        more.send_to_session = true;
        reg.enable("hello", &more).unwrap();
        let r = reg.get("hello").unwrap();
        assert!(r.enabled);
        // Only what was asked for is granted.
        assert_eq!(r.granted, storage());
        reg.disable("hello").unwrap();
        assert!(!reg.get("hello").unwrap().enabled);
        assert!(matches!(
            reg.enable("nope", &storage()),
            Err(RegistryError::NotFound(_))
        ));
    }

    #[test]
    fn an_update_asking_for_more_switches_the_plugin_off() {
        let key = TestKey::generate().unwrap();
        let mut reg = PluginRegistry::open(MemoryStore::default()).unwrap();
        reg.record_install(&package_with(&key, "acme", "0.1.0", "storage = true"))
            .unwrap();
        reg.enable("hello", &storage()).unwrap();
        // Same permissions: stays on.
        reg.record_install(&package_with(&key, "acme", "0.1.1", "storage = true"))
            .unwrap();
        assert!(reg.get("hello").unwrap().enabled);
        // More permissions: off until confirmed.
        let r = reg
            .record_install(&package_with(
                &key,
                "acme",
                "0.2.0",
                "storage = true\nread_session = true",
            ))
            .unwrap();
        assert!(!r.enabled);
        assert_eq!(r.version, Version::new(0, 2, 0));
        assert_eq!(r.granted, storage());
    }

    #[test]
    fn a_rotated_publisher_key_does_not_inherit_an_enabled_grant() {
        let first = TestKey::generate().unwrap();
        let rotated = TestKey::generate().unwrap();
        let mut reg = PluginRegistry::open(MemoryStore::default()).unwrap();
        reg.record_install(&package_with(&first, "acme", "0.1.0", "storage = true"))
            .unwrap();
        reg.enable("hello", &storage()).unwrap();
        let next = reg
            .record_install(&package_with(&rotated, "acme", "0.2.0", "storage = true"))
            .unwrap();
        assert!(!next.enabled);
        assert!(next.granted.is_empty());
        assert!(next.requested.storage);
    }

    #[test]
    fn different_build_metadata_at_the_same_precedence_is_not_a_downgrade() {
        let key = TestKey::generate().unwrap();
        let mut reg = PluginRegistry::open(MemoryStore::default()).unwrap();
        for version in ["1.0.0+z", "1.0.0+a", "1.0.0+z"] {
            assert_eq!(
                reg.record_install(&package_with(&key, "acme", version, ""))
                    .unwrap()
                    .version
                    .to_string(),
                version
            );
        }
        assert!(matches!(
            reg.record_install(&package_with(&key, "acme", "1.0.0-rc.1", "")),
            Err(RegistryError::Downgrade { .. })
        ));
    }

    #[test]
    fn updates_from_another_publisher_or_older_versions_are_refused() {
        let key = TestKey::generate().unwrap();
        let other = TestKey::generate().unwrap();
        let mut reg = PluginRegistry::open(MemoryStore::default()).unwrap();
        reg.record_install(&package_with(&key, "acme", "0.2.0", ""))
            .unwrap();
        assert!(matches!(
            reg.record_install(&package_with(&other, "evil", "0.3.0", "")),
            Err(RegistryError::PublisherChanged { .. })
        ));
        assert!(matches!(
            reg.record_install(&package_with(&key, "acme", "0.1.0", "")),
            Err(RegistryError::Downgrade { .. })
        ));
        assert_eq!(reg.get("hello").unwrap().version, Version::new(0, 2, 0));
        let removed = reg.remove("hello").unwrap();
        assert_eq!(removed.id, "hello");
        assert!(reg.list().is_empty());
        assert!(matches!(
            reg.remove("hello"),
            Err(RegistryError::NotFound(_))
        ));
    }

    struct FailingStore;

    impl PluginStore for FailingStore {
        fn load(&self) -> Result<Vec<PluginRecord>, StoreError> {
            Ok(Vec::new())
        }
        fn save(&self, _: &[PluginRecord]) -> Result<(), StoreError> {
            Err(StoreError::Format("disk full".into()))
        }
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let key = TestKey::generate().unwrap();
        let mut reg = PluginRegistry::open(FailingStore).unwrap();
        let pkg = verify_package(
            &good_package(&key),
            &trusted("acme", &key),
            &PackageLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            reg.record_install(&pkg),
            Err(RegistryError::Store(_))
        ));
        assert!(reg.list().is_empty());
    }

    #[test]
    fn the_file_store_keeps_records_across_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("plugins.json");
        let key = TestKey::generate().unwrap();
        {
            let mut reg = PluginRegistry::open(FileStore::new(path.clone())).unwrap();
            assert!(reg.list().is_empty());
            reg.record_install(&package_with(&key, "acme", "0.1.0", "storage = true"))
                .unwrap();
            reg.enable("hello", &storage()).unwrap();
        }
        let reg = PluginRegistry::open(FileStore::new(path.clone())).unwrap();
        let r = reg.get("hello").unwrap();
        assert!(r.enabled);
        assert_eq!(r.publisher.as_str(), "acme");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(matches!(
            PluginRegistry::open(FileStore::new(path)),
            Err(StoreError::Format(_))
        ));
    }

    #[test]
    fn a_registry_over_the_read_limit_preserves_the_installed_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path().join("plugins.json"));
        let mut registry = PluginRegistry::open(store.clone()).unwrap();
        let key = TestKey::generate().unwrap();
        let package = package_with(&key, "acme", "0.1.0", "");
        let first = registry.record_install(&package).unwrap().clone();
        let many: Vec<_> = (0..10_000)
            .map(|i| PluginRecord {
                id: format!("hello-{i}"),
                ..first.clone()
            })
            .collect();
        assert!(matches!(store.save(&many), Err(StoreError::Format(_))));
        assert_eq!(store.load().unwrap(), vec![first]);
    }
}
