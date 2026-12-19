//! Linux credential operations. The default backend uses the user's Secret Service.
//! Headless operation requires an explicit backend and an independent 32-byte key.
#![cfg(target_os = "linux")]

mod desktop;
mod directory;
mod profile;
mod vault;

use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use ring::rand::{SecureRandom as _, SystemRandom};
use zeroize::Zeroizing;

/// Largest binary value shared with the Windows generic-credential interface.
pub const MAX_SECRET_LEN: usize = 2_560;
pub(crate) const MAX_TARGET: usize = 1_024;
const RECORD: &[u8; 4] = b"SCV1";

/// A value that wipes its owned bytes on drop. Its formatting never exposes them.
pub struct Secret(Zeroizing<Vec<u8>>);

impl Secret {
    /// Takes ownership of binary credential data.
    pub fn new(value: Vec<u8>) -> Self {
        Self(Zeroizing::new(value))
    }
    /// Borrows the original bytes for their intended consumer.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
    /// Borrows a UTF-8 credential if it is text.
    pub fn expose_str(&self) -> Option<&str> {
        std::str::from_utf8(self.expose()).ok()
    }
    /// Size in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }
    /// Whether the value is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl From<Vec<u8>> for Secret {
    fn from(value: Vec<u8>) -> Self {
        Self::new(value)
    }
}
impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self::new(value.into_bytes())
    }
}
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}
impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Sanitized storage errors. Backend messages, paths and values never enter them.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Invalid backend, target, or master key configuration.
    #[error("invalid credential configuration or target")]
    Invalid,
    /// A size or item-count limit was exceeded.
    #[error("credential store limit exceeded")]
    Limit,
    /// The service or private filesystem could not be used.
    #[error("credential store unavailable")]
    Unavailable,
    /// A protected operation requires the owner to unlock the service first.
    #[error("credential collection is locked")]
    Locked,
    /// The service offered an interactive confirmation to a noninteractive caller.
    #[error("credential operation requires explicit owner interaction")]
    InteractionRequired,
    /// Another user-owned process is already mutating or snapshotting this profile.
    #[error("credential profile busy, retry the operation")]
    Busy,
    /// Authentication or record validation failed.
    #[error("credential data could not be authenticated or decoded")]
    Damaged,
}
/// Result of a credential operation.
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy)]
enum Interaction {
    Silent,
    OwnerInitiated,
}
#[derive(Clone)]
enum Backend {
    Desktop(Arc<profile::Profile>, Interaction),
    File(Arc<vault::Vault>),
}

/// Cloneable synchronous store. Call blocking operations outside an async executor.
/// A default handle resolves the configured backend on use and performs no I/O at construction.
#[derive(Clone, Default)]
pub struct Store(Option<Backend>);

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CredentialStore")
    }
}

impl Store {
    /// Selects a profile-isolated system keyring without opening the session bus.
    pub fn desktop(data_directory: &Path) -> Result<Self> {
        Ok(Self(Some(Self::keyring(
            data_directory,
            Interaction::Silent,
        )?)))
    }
    /// Selects the keyring for an explicit owner-initiated write or removal.
    /// Only those mutations may display a service confirmation. Reads stay silent.
    pub fn interactive_desktop(data_directory: &Path) -> Result<Self> {
        Ok(Self(Some(Self::keyring(
            data_directory,
            Interaction::OwnerInitiated,
        )?)))
    }
    fn keyring(path: &Path, mode: Interaction) -> Result<Backend> {
        Ok(Backend::Desktop(
            Arc::new(profile::Profile::open(&path.join("credentials"))?),
            mode,
        ))
    }

    /// Selects a private encrypted directory. The caller supplies exactly 32 key bytes
    /// from a separate owner-controlled source, for example a supervisor pipe.
    pub fn encrypted(directory: &Path, key: impl Read) -> Result<Self> {
        Ok(Self(Some(Backend::File(Arc::new(vault::Vault::new(
            directory, key,
        )?)))))
    }

    fn backend(&self) -> Result<Backend> {
        if let Some(backend) = &self.0 {
            return Ok(backend.clone());
        }
        let paths = navak_core::paths::Paths::from_env().map_err(|_| Error::Invalid)?;
        match std::env::var("NAVAK_CREDENTIAL_BACKEND") {
            Err(std::env::VarError::NotPresent) => {
                Self::keyring(paths.data_dir(), Interaction::Silent)
            }
            Ok(name) if name == "secret-service" => {
                Self::keyring(paths.data_dir(), Interaction::Silent)
            }
            Ok(name) if name == "encrypted-file" => {
                let location = std::env::var_os("CREDENTIALS_DIRECTORY").ok_or(Error::Invalid)?;
                let directory = Path::new(&location);
                if directory.starts_with(paths.data_dir())
                    || paths.data_dir().starts_with(directory)
                {
                    return Err(Error::Invalid);
                }
                let key = directory::systemd_key(directory)?;
                Ok(Backend::File(Arc::new(vault::Vault::new(
                    &paths.data_dir().join("credentials"),
                    key,
                )?)))
            }
            _ => Err(Error::Invalid),
        }
    }

    /// Writes or replaces a value together with fresh, non-secret revision metadata.
    pub fn write(&self, target: &str, value: &Secret) -> Result<()> {
        validate(target)?;
        if value.len() > MAX_SECRET_LEN {
            return Err(Error::Limit);
        }
        let mut revision = [0; 8];
        SystemRandom::new()
            .fill(&mut revision)
            .map_err(|_| Error::Unavailable)?;
        let mut record = Zeroizing::new(Vec::with_capacity(12 + value.len()));
        record.extend_from_slice(RECORD);
        record.extend_from_slice(&revision);
        record.extend_from_slice(value.expose());
        match self.backend()? {
            Backend::Desktop(profile, mode) => profile.desktop_operation(|scope| {
                futures_lite::future::block_on(desktop::write(scope, mode, target, &record))
            }),
            Backend::File(store) => store.write(target, &record),
        }
    }

    /// Reads a value and its revision from the same record. Missing targets return None.
    pub fn read_versioned(&self, target: &str) -> Result<Option<(Secret, u64)>> {
        validate(target)?;
        let record = match self.backend()? {
            Backend::Desktop(profile, _) => {
                futures_lite::future::block_on(desktop::read(&profile.namespace()?, target))?
            }
            Backend::File(store) => store.read(target)?,
        };
        record.map(decode_record).transpose()
    }

    /// Deletes a target and reports whether it existed.
    pub fn delete(&self, target: &str) -> Result<bool> {
        validate(target)?;
        match self.backend()? {
            Backend::Desktop(profile, mode) => profile.desktop_operation(|scope| {
                futures_lite::future::block_on(desktop::delete(scope, mode, target))
            }),
            Backend::File(store) => store.delete(target),
        }
    }

    /// Lists target names under a nonempty prefix. Keyring listing never unlocks an item.
    pub fn list(&self, prefix: &str) -> Result<Vec<String>> {
        validate(prefix)?;
        match self.backend()? {
            Backend::Desktop(profile, _) => {
                futures_lite::future::block_on(desktop::list(&profile.namespace()?, prefix))
            }
            Backend::File(store) => store.list(prefix),
        }
    }
    /// Reads the complete selected set for masking. An inaccessible item fails
    /// the operation. The file backend decrypts exactly one locked snapshot.
    pub fn records(&self, prefix: &str) -> Result<Vec<(String, Secret)>> {
        validate(prefix)?;
        let records = match self.backend()? {
            Backend::Desktop(profile, _) => profile.desktop_operation(|scope| {
                futures_lite::future::block_on(desktop::records(scope, prefix))
            })?,
            Backend::File(store) => store.records(prefix)?,
        };
        records
            .into_iter()
            .map(|(target, bytes)| Ok((target, decode_record(bytes)?.0)))
            .collect()
    }
}
/// Imports the selected targets from an offline credential snapshot into a separate
/// profile. A desktop snapshot and its destination may share a Secret Service profile
/// ID. Their disjoint target names keep later changes independent.
pub fn import_profile(source: &Path, destination: &Path, old: &str, new: &str) -> Result<()> {
    for prefix in [old, new] {
        validate(prefix)?;
        if !prefix.ends_with('/') || prefix == "/" {
            return Err(Error::Invalid);
        }
    }
    if old.starts_with(new) || new.starts_with(old) || source == destination {
        return Err(Error::Invalid);
    }
    let vault = source.join("credentials/vault.bin");
    let backend = std::env::var("NAVAK_CREDENTIAL_BACKEND");
    let (from, to) = if vault.try_exists().map_err(|_| Error::Unavailable)? {
        if backend.as_deref() != Ok("encrypted-file") {
            return Err(Error::Invalid);
        }
        let key_dir = std::env::var_os("CREDENTIALS_DIRECTORY").ok_or(Error::Invalid)?;
        let key_dir = Path::new(&key_dir);
        let open = |folder: &Path| {
            if key_dir.starts_with(folder) || folder.starts_with(key_dir) {
                return Err(Error::Invalid);
            }
            Store::encrypted(
                &folder.join("credentials"),
                directory::systemd_key(key_dir)?,
            )
        };
        (open(source)?, open(destination)?)
    } else {
        match backend.as_deref() {
            Ok("secret-service") | Err(std::env::VarError::NotPresent) => {}
            _ => return Err(Error::Invalid),
        }
        (Store::desktop(source)?, Store::desktop(destination)?)
    };
    let mut records = std::collections::BTreeMap::new();
    for (name, secret) in from.records(old)? {
        let target = format!("{new}{}", name.strip_prefix(old).ok_or(Error::Damaged)?);
        records.insert(target, secret);
    }
    if to
        .list(new)?
        .iter()
        .any(|target| !records.contains_key(target))
    {
        return Err(Error::Invalid);
    }
    for (target, secret) in &records {
        if let Some((existing, _)) = to.read_versioned(target)?
            && existing.expose() != secret.expose()
        {
            return Err(Error::Invalid);
        }
    }
    for (target, secret) in records {
        if to.read_versioned(&target)?.is_none() {
            to.write(&target, &secret)?;
        }
        if to
            .read_versioned(&target)?
            .is_none_or(|(read, _)| read.expose() != secret.expose())
        {
            return Err(Error::Damaged);
        }
    }
    Ok(())
}

fn decode_record(bytes: Zeroizing<Vec<u8>>) -> Result<(Secret, u64)> {
    let contents = bytes.strip_prefix(RECORD).ok_or(Error::Damaged)?;
    let (revision, value) = contents.split_at_checked(8).ok_or(Error::Damaged)?;
    if value.len() > MAX_SECRET_LEN {
        return Err(Error::Limit);
    }
    Ok((
        Secret::new(value.to_vec()),
        u64::from_le_bytes(revision.try_into().map_err(|_| Error::Damaged)?),
    ))
}
fn validate(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > MAX_TARGET || name.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(())
}
