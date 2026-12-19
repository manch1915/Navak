//! Server secrets in the Windows Credential Manager.
//!
//! Each secret is one generic credential named `<prefix><server>/<NAME>`, with the prefix
//! `Navak/mcp/` by default. The prefix can be changed so tests work in a throwaway namespace.

use navak_core::mcp::ServerName;
use navak_win::credential;

use crate::secret::{Secret, SecretError, SecretSink, SecretSource};

/// Default prefix of the credential names.
pub const DEFAULT_PREFIX: &str = "Navak/mcp/";

/// Secrets of MCP servers kept in the Windows Credential Manager.
#[derive(Debug, Clone)]
pub struct CredentialSecrets {
    prefix: String,
}

impl Default for CredentialSecrets {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialSecrets {
    /// Secrets under [`DEFAULT_PREFIX`].
    pub fn new() -> Self {
        Self::with_prefix(DEFAULT_PREFIX)
    }

    /// Secrets under another prefix, which should end with `/`.
    pub fn with_prefix(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
        }
    }

    /// The credential name of secret `name` of `server`.
    pub fn target(&self, server: &ServerName, name: &str) -> String {
        format!("{}{server}/{name}", self.prefix)
    }

    /// Stores a secret, replacing any previous value.
    ///
    /// # Errors
    ///
    /// The credential store's error, see [`credential::write`].
    pub fn set(
        &self,
        server: &ServerName,
        name: &str,
        value: &Secret,
    ) -> Result<(), navak_win::Error> {
        credential::write(&self.target(server, name), value)
    }

    /// Deletes a secret. Returns whether it existed.
    ///
    /// # Errors
    ///
    /// The credential store's error, see [`credential::delete`].
    pub fn remove(&self, server: &ServerName, name: &str) -> Result<bool, navak_win::Error> {
        credential::delete(&self.target(server, name))
    }

    /// Names of the stored secrets as `(server, name)`, of one server or of all, sorted.
    /// Entries whose name does not fit the scheme are skipped.
    ///
    /// # Errors
    ///
    /// The credential store's error, see [`credential::list`].
    pub fn list_names(
        &self,
        server: Option<&ServerName>,
    ) -> Result<Vec<(ServerName, String)>, navak_win::Error> {
        let prefix = match server {
            Some(server) => format!("{}{server}/", self.prefix),
            None => self.prefix.clone(),
        };
        let mut names: Vec<(ServerName, String)> = credential::list(&prefix)?
            .into_iter()
            .filter_map(|target| self.parse(&target))
            .collect();
        names.sort();
        Ok(names)
    }

    fn parse(&self, target: &str) -> Option<(ServerName, String)> {
        // The store compares names without regard to case, so strip the prefix the same way.
        let head = target.get(..self.prefix.len())?;
        if !head.eq_ignore_ascii_case(&self.prefix) {
            return None;
        }
        let (server, name) = target.get(self.prefix.len()..)?.split_once('/')?;
        if name.is_empty() {
            return None;
        }
        Some((ServerName::new(server).ok()?, name.to_owned()))
    }
}

impl SecretSource for CredentialSecrets {
    fn get(&self, server: &ServerName, name: &str) -> Result<Option<Secret>, SecretError> {
        Ok(credential::read(&self.target(server, name))?)
    }

    fn get_versioned(
        &self,
        server: &ServerName,
        name: &str,
    ) -> Result<Option<(Secret, Option<String>)>, SecretError> {
        let target = self.target(server, name);
        Ok(
            credential::read_versioned(&target)?.map(|(secret, written)| {
                (
                    secret,
                    (written != 0).then(|| format!("windows:{target}:{written}")),
                )
            }),
        )
    }
}

impl SecretSink for CredentialSecrets {
    fn put(&self, server: &ServerName, name: &str, value: &Secret) -> Result<(), SecretError> {
        Ok(self.set(server, name, value)?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    /// A unique namespace in the real store, removed on drop even when the test fails.
    pub(crate) struct Scratch(pub(crate) CredentialSecrets);

    impl Scratch {
        pub(crate) fn new() -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            Self(CredentialSecrets::with_prefix(format!(
                "NavakTest/mcp-{}-{nanos}/",
                std::process::id()
            )))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if let Ok(names) = self.0.list_names(None) {
                for (server, name) in names {
                    let _ = self.0.remove(&server, &name);
                }
            }
        }
    }

    #[test]
    fn credential_secrets_should_round_trip_and_list_names_when_written() {
        let scratch = Scratch::new();
        let store = &scratch.0;
        let server = ServerName::new("github").unwrap();
        let other = ServerName::new("tg").unwrap();
        store
            .set(
                &server,
                "GITHUB_TOKEN",
                &Secret::from("ghp-test-value".to_owned()),
            )
            .unwrap();
        store
            .put(
                &other,
                "Authorization",
                &Secret::from("Bearer x".to_owned()),
            )
            .unwrap();

        let value = store.get(&server, "GITHUB_TOKEN").unwrap().unwrap();
        assert_eq!(value.expose_str(), Some("ghp-test-value"));
        assert!(store.get(&server, "MISSING").unwrap().is_none());
        assert_eq!(
            store.list_names(None).unwrap(),
            [
                (server.clone(), "GITHUB_TOKEN".to_owned()),
                (other.clone(), "Authorization".to_owned())
            ]
        );
        assert_eq!(store.list_names(Some(&other)).unwrap().len(), 1);

        assert!(store.remove(&server, "GITHUB_TOKEN").unwrap());
        assert!(!store.remove(&server, "GITHUB_TOKEN").unwrap());
        assert!(store.get(&server, "GITHUB_TOKEN").unwrap().is_none());
    }

    #[test]
    fn target_should_follow_the_naming_scheme() {
        let store = CredentialSecrets::new();
        let server = ServerName::new("fs").unwrap();
        assert_eq!(store.target(&server, "KEY"), "Navak/mcp/fs/KEY");
        assert_eq!(
            store.parse("navak/MCP/fs/KEY"),
            Some((server, "KEY".to_owned()))
        );
        assert_eq!(store.parse("Navak/mcp/fs"), None);
        assert_eq!(store.parse("Other/fs/KEY"), None);
    }
}
