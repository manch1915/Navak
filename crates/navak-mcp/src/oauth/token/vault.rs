//! A refresh grant is one atomic Credential Manager record. It is never in the namespace
//! available to configurable MCP headers. Short-lived access tokens remain in memory.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

use navak_core::mcp::ServerName;
use navak_win::Secret;
use uuid::Uuid;

use super::{
    AccessToken, Binding, PendingRestore, PendingSave, RefreshStatus, RegisteredClient, TokenError,
    wire::Issued,
};
use crate::{CredentialSecrets, SecretSink, SecretSource};

pub(super) trait Store: SecretSource + SecretSink {}
impl<T: SecretSource + SecretSink> Store for T {}

#[derive(PartialEq, Eq)]
pub(super) struct Key {
    pub(super) server: ServerName,
    name: String,
}

impl Key {
    pub(super) fn new(client: &RegisteredClient) -> Self {
        let b = &client.binding;
        let digest = super::fingerprint(&[
            b.server.as_str(),
            &b.issuer,
            &b.audience,
            b.endpoint.as_str(),
            &client.id,
        ]);
        // Existing public registrations retain their refresh keys.
        let digest = if client.slack() {
            super::fingerprint(&[&digest, "client_secret_post", &b.transport])
        } else {
            digest
        };
        Self {
            server: b.server.clone(),
            name: format!("v1-{digest}"),
        }
    }
}

pub(super) struct Record {
    pub(super) generation: String,
    pub(super) refresh: Option<Secret>,
}

pub(super) struct Vault {
    pub(super) store: Arc<dyn Store>,
    lock: Option<PathBuf>,
}

static WRITER: Mutex<()> = Mutex::const_new(());

pub(super) struct Writer {
    _engine: MutexGuard<'static, ()>,
    _os: Option<File>,
}

fn try_writer(path: &Path) -> Result<File, TokenError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    // A live handle denies subsequent opens, including deletion. The file contains no data.
    // Closing the handle, also on process exit, releases the OS lock.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.share_mode(0);
    }
    let file = options.open(path).map_err(|error| {
        // ERROR_SHARING_VIOLATION from an existing exclusive handle.
        if cfg!(windows) && error.raw_os_error() == Some(32) {
            TokenError::Busy
        } else {
            TokenError::Storage
        }
    })?;
    #[cfg(not(windows))]
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => TokenError::Busy,
        std::fs::TryLockError::Error(_) => TokenError::Storage,
    })?;
    Ok(file)
}

impl Vault {
    pub(super) fn windows_store() -> CredentialSecrets {
        let prefix = oauth_prefix(std::env::var("NAVAK_SECRET_PREFIX").ok().as_deref());
        CredentialSecrets::with_prefix(prefix)
    }
    pub(super) fn windows() -> Result<Self, TokenError> {
        // FOLDERID_LocalAppData comes from the OS independently of NAVAK_HOME.
        let lock = dirs::data_local_dir()
            .ok_or(TokenError::Storage)?
            .join("Navak")
            .join("oauth-credentials.lock");
        Ok(Self {
            store: Arc::new(Self::windows_store()),
            lock: Some(lock),
        })
    }

    #[cfg(test)]
    pub(super) fn memory(store: Arc<dyn Store>) -> Self {
        Self { store, lock: None }
    }

    pub(super) async fn writer(&self) -> Result<Writer, TokenError> {
        let engine = WRITER.lock().await;
        let os = if let Some(path) = &self.lock {
            std::fs::create_dir_all(path.parent().ok_or(TokenError::Storage)?)
                .map_err(|_| TokenError::Storage)?;
            let file = tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    match try_writer(path) {
                        Err(TokenError::Busy) => {
                            tokio::time::sleep(Duration::from_millis(100)).await
                        }
                        result => return result,
                    }
                }
            })
            .await
            .map_err(|_| TokenError::Busy)??;
            Some(file)
        } else {
            None
        };
        Ok(Writer {
            _engine: engine,
            _os: os,
        })
    }

    pub(super) fn read(&self, key: &Key) -> Result<Option<Record>, TokenError> {
        let Some(raw) = self
            .store
            .get(&key.server, &key.name)
            .map_err(|_| TokenError::Storage)?
        else {
            return Ok(None);
        };
        let (generation, token) = raw
            .expose_str()
            .and_then(|s| s.split_once('\n'))
            .ok_or(TokenError::Storage)?;
        if Uuid::parse_str(generation).is_err()
            || !token.bytes().all(|b| (0x20..=0x7e).contains(&b))
        {
            return Err(TokenError::Storage);
        }
        Ok(Some(Record {
            generation: generation.to_owned(),
            refresh: (!token.is_empty()).then(|| Secret::from(token.to_owned())),
        }))
    }

    fn record(generation: &str, token: Option<&Secret>) -> Secret {
        let mut bytes = generation.as_bytes().to_vec();
        bytes.push(b'\n');
        if let Some(token) = token {
            bytes.extend_from_slice(token.expose());
        }
        Secret::from(bytes)
    }

    pub(super) fn claim(&self, key: &Key) -> Result<String, TokenError> {
        let generation = Uuid::new_v4().to_string();
        self.store
            .put(&key.server, &key.name, &Self::record(&generation, None))
            .map_err(|_| TokenError::Storage)?;
        Ok(generation)
    }

    // The caller holds the same interprocess writer used by all grant operations.
    pub(super) fn restore_unsent(&self, pending: PendingRestore) -> Result<(), TokenError> {
        match self.read(&pending.key) {
            Ok(Some(record))
                if record.generation == pending.generation && record.refresh.is_none() => {}
            Ok(_) => return Err(TokenError::Binding),
            Err(_) => return Err(TokenError::RestorePending(Box::new(pending))),
        }
        let key = &pending.key;
        let record = Self::record(&pending.generation, Some(&pending.refresh));
        if self.store.put(&key.server, &key.name, &record).is_err() {
            return Err(TokenError::RestorePending(Box::new(pending)));
        }
        Ok(())
    }

    pub(super) fn save(
        &self,
        key: Key,
        expected: Option<String>,
        binding: &Binding,
        issued: Issued,
        fallback: Option<Secret>,
    ) -> Result<AccessToken, TokenError> {
        let refresh = issued.refresh.or(fallback);
        let generation = Uuid::new_v4().to_string();
        let (refresh_status, refresh) = match refresh.as_ref() {
            Some(value)
                if generation.len() + 1 + value.len() > navak_win::credential::MAX_SECRET_LEN =>
            {
                (RefreshStatus::TooLarge, None)
            }
            Some(value) => (RefreshStatus::Stored, Some(value)),
            None => (RefreshStatus::Absent, None),
        };
        // Even an access-only login supersedes previous credentials. Its empty marker fits in WinCred.
        let pending = PendingSave {
            access: AccessToken {
                key,
                transport: binding.transport.clone(),
                token: issued.access,
                expires_at: issued.expires_at,
                refresh_status,
            },
            expected,
            record: Self::record(&generation, refresh),
        };
        self.write(pending)
    }

    pub(super) fn retry(&self, pending: PendingSave) -> Result<AccessToken, TokenError> {
        let current = match self.read(&pending.access.key) {
            Ok(record) => record.map(|r| r.generation),
            Err(_) => return Err(TokenError::SavePending(Box::new(pending))),
        };
        if current != pending.expected {
            return Err(TokenError::Binding);
        }
        self.write(pending)
    }

    fn write(&self, pending: PendingSave) -> Result<AccessToken, TokenError> {
        let key = &pending.access.key;
        if self
            .store
            .put(&key.server, &key.name, &pending.record)
            .is_err()
        {
            return Err(TokenError::SavePending(Box::new(pending)));
        }
        Ok(pending.access)
    }
}

fn oauth_prefix(configured: Option<&str>) -> String {
    // Generic MCP secrets use "<prefix><server>/...". A server name cannot start with '~'.
    configured.map_or_else(
        || "Navak/oauth/".to_owned(),
        |prefix| format!("{prefix}~oauth/"),
    )
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn transport_header_names_cannot_address_the_oauth_namespace() {
        assert_eq!(oauth_prefix(None), "Navak/oauth/");
        assert!(!oauth_prefix(None).starts_with(crate::DEFAULT_PREFIX));
        for prefix in ["", "Test/", "Test", "Navak/mcp/"] {
            let target = CredentialSecrets::with_prefix(oauth_prefix(Some(prefix)))
                .target(&ServerName::new("server").unwrap(), "key");
            let (segment, _) = target
                .strip_prefix(prefix)
                .unwrap()
                .split_once('/')
                .unwrap();
            assert!(ServerName::new(segment).is_err());
        }
    }

    #[test]
    fn two_profile_processes_cannot_write_the_same_vault_concurrently() {
        const CHILD: &str = "NAVAK_TEST_OAUTH_WRITER_CHILD";
        const LOCK: &str = "oauth-credentials.lock";
        if let Ok(expect) = std::env::var(CHILD) {
            let directory = std::env::current_dir().unwrap();
            assert!(
                directory
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("navak-oauth-writer-")
            );
            let guard = try_writer(&directory.join(LOCK));
            match expect.as_str() {
                "busy" => assert!(matches!(guard, Err(TokenError::Busy))),
                "free" => assert!(guard.is_ok()),
                _ => panic!("invalid fixture mode"),
            }
            return;
        }
        let directory = tempfile::Builder::new()
            .prefix("navak-oauth-writer-")
            .tempdir()
            .unwrap();
        let path = directory.path().join(LOCK);
        let guard = try_writer(&path).unwrap();
        let run_child = |expect: &str| {
            let result = navak_win::spawn::command(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("oauth::token::vault::tests::two_profile_processes_cannot_write_the_same_vault_concurrently")
                .current_dir(directory.path()).env(CHILD, expect)
                .env("NAVAK_HOME", directory.path().join("other-profile")).output().unwrap();
            assert!(result.status.success(), "{:?}", result.status);
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        };
        run_child("busy");
        drop(guard);
        run_child("free");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    }
}
