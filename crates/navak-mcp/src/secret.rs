//! Where secret environment variables and headers of servers come from.
//!
//! A [`ServerSpec`](navak_core::mcp::ServerSpec) names its secrets; the values are looked up
//! through a [`SecretSource`] at the moment the server starts and go straight into the child's
//! environment or the request headers. They are never stored in the gateway, never put on a
//! command line and never logged. Values travel as [`Secret`], which prints as a redaction and
//! wipes its buffer when dropped.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use navak_core::mcp::ServerName;
pub use navak_win::Secret;

/// Failure reported by a secret store.
pub type SecretError = Box<dyn std::error::Error + Send + Sync>;

/// A store of secret values, keyed by server and secret name.
pub trait SecretSource: Send + Sync + 'static {
    /// The value of secret `name` of `server`, or `None` if it is not set.
    ///
    /// Called on the async runtime when a server starts, so it must not block for long.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be read.
    fn get(&self, server: &ServerName, name: &str) -> Result<Option<Secret>, SecretError>;

    /// Reads a value and an optional opaque revision of the same record together.
    /// A revision must change on replacement and consist solely of non-secret
    /// store metadata. Older sources can serve requests with an unknown revision.
    ///
    /// # Errors
    /// Returns the store's read error.
    fn get_versioned(
        &self,
        server: &ServerName,
        name: &str,
    ) -> Result<Option<(Secret, Option<String>)>, SecretError> {
        Ok(self.get(server, name)?.map(|value| (value, None)))
    }
}

/// A store secrets can be written to, used when importing servers.
pub trait SecretSink {
    /// Stores `value` as secret `name` of `server`, replacing any previous value.
    ///
    /// # Errors
    ///
    /// Returns an error if the store refuses the write.
    fn put(&self, server: &ServerName, name: &str, value: &Secret) -> Result<(), SecretError>;
}

/// A [`SecretSource`] that holds no secrets at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSecrets;

impl SecretSource for NoSecrets {
    fn get(&self, _server: &ServerName, _name: &str) -> Result<Option<Secret>, SecretError> {
        Ok(None)
    }
}

/// An in-memory secret store, for tests and for callers that read secrets themselves.
///
/// Its `Debug` output lists secret names only, never values.
pub struct MemorySecrets {
    namespace: uuid::Uuid,
    records: Mutex<MemoryRecords>,
}

#[derive(Default)]
struct MemoryRecords {
    values: HashMap<(ServerName, String), (Secret, u64)>,
    revision: u64,
}

impl Default for MemorySecrets {
    fn default() -> Self {
        Self {
            namespace: uuid::Uuid::new_v4(),
            records: Mutex::default(),
        }
    }
}

impl MemorySecrets {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets secret `name` of `server` to `value`, replacing any previous value.
    pub fn insert(&self, server: ServerName, name: impl Into<String>, value: impl Into<String>) {
        let key = (server, name.into());
        let value: String = value.into();
        let value = Secret::from(value);
        let mut records = self.lock();
        if records
            .values
            .get(&key)
            .is_some_and(|(old, _)| old.expose() == value.expose())
        {
            return;
        }
        records.revision += 1;
        let revision = records.revision;
        records.values.insert(key, (value, revision));
    }

    /// Names of every stored secret, as `(server, name)`, sorted.
    pub fn names(&self) -> Vec<(ServerName, String)> {
        let mut names: Vec<_> = self.lock().values.keys().cloned().collect();
        names.sort();
        names
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryRecords> {
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl SecretSource for MemorySecrets {
    fn get(&self, server: &ServerName, name: &str) -> Result<Option<Secret>, SecretError> {
        Ok(self.get_versioned(server, name)?.map(|(value, _)| value))
    }

    fn get_versioned(
        &self,
        server: &ServerName,
        name: &str,
    ) -> Result<Option<(Secret, Option<String>)>, SecretError> {
        Ok(self
            .lock()
            .values
            .get(&(server.clone(), name.to_owned()))
            .map(|(value, revision)| {
                (
                    Secret::new(value.expose().to_vec()),
                    Some(format!("memory:{}:{revision}", self.namespace)),
                )
            }))
    }
}

impl SecretSink for MemorySecrets {
    fn put(&self, server: &ServerName, name: &str, value: &Secret) -> Result<(), SecretError> {
        let text = value.expose_str().ok_or("secret is not valid UTF-8")?;
        self.insert(server.clone(), name, text);
        Ok(())
    }
}

impl fmt::Debug for MemorySecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<String> = self
            .names()
            .into_iter()
            .map(|(server, name)| format!("{server}/{name}"))
            .collect();
        f.debug_struct("MemorySecrets")
            .field("names", &names)
            .finish_non_exhaustive()
    }
}

/// Looks up a secret the server cannot start without.
pub(crate) fn require(
    source: &dyn SecretSource,
    server: &ServerName,
    name: &str,
) -> crate::Result<(Secret, Option<String>)> {
    match source.get_versioned(server, name) {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(crate::Error::MissingSecret {
            server: server.clone(),
            name: name.to_owned(),
        }),
        Err(err) => Err(crate::Error::Secret {
            server: server.clone(),
            name: name.to_owned(),
            message: err.to_string(),
        }),
    }
}

/// The value as text, or the error naming the secret.
pub(crate) fn text<'a>(
    secret: &'a Secret,
    server: &ServerName,
    name: &str,
) -> crate::Result<&'a str> {
    secret.expose_str().ok_or_else(|| crate::Error::Secret {
        server: server.clone(),
        name: name.to_owned(),
        message: "the value is not valid UTF-8".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_secrets_debug_should_list_names_without_values() {
        let secrets = MemorySecrets::new();
        let server = ServerName::new("fs").unwrap();
        secrets.insert(server.clone(), "TOKEN", "very-secret-value");
        let debug = format!("{secrets:?}");
        assert!(debug.contains("fs/TOKEN"), "{debug}");
        assert!(!debug.contains("very-secret-value"), "{debug}");
        let value = secrets.get(&server, "TOKEN").unwrap().unwrap();
        assert_eq!(value.expose_str(), Some("very-secret-value"));
        assert!(!format!("{value:?}").contains("very-secret-value"));
    }

    #[test]
    fn require_should_fail_when_secret_is_missing() {
        let server = ServerName::new("fs").unwrap();
        let err = require(&NoSecrets, &server, "TOKEN").unwrap_err();
        assert!(matches!(err, crate::Error::MissingSecret { .. }));
    }

    #[test]
    fn memory_sink_should_store_what_it_is_given() {
        let secrets = MemorySecrets::new();
        let server = ServerName::new("fs").unwrap();
        secrets
            .put(&server, "KEY", &Secret::from("v".to_owned()))
            .unwrap();
        assert_eq!(secrets.names(), [(server, "KEY".to_owned())]);
    }
}
