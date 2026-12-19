//! The private storage capability of one verified plugin instance.
use serde::{Deserialize, Serialize};

const MAX_VALUE_BYTES: usize = 64 * 1024;

/// Fixed storage outcomes that do not contain guest data or operating-system messages.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageError {
    /// Missing, stale or unverifiable grant.
    #[error("plugin storage denied")]
    Denied,
    /// Entry or namespace limit.
    #[error("plugin storage limit exceeded")]
    Limit,
    /// Database or engine connection unavailable.
    #[error("plugin storage unavailable")]
    Unavailable,
}

/// The runtime supplies this capability only for the matching signed component.
pub trait PrivateStorage: std::fmt::Debug + Send + Sync {
    /// Reads one key in the plugin's private namespace.
    ///
    /// # Errors
    /// Refuses a stale grant, an invalid key or an unavailable store.
    fn get(&self, key: String) -> Result<Option<String>, StorageError>;

    /// Replaces one value in the plugin's private namespace.
    ///
    /// # Errors
    /// Refuses a stale grant, an invalid key, a quota violation or an unavailable store.
    fn set(&self, key: String, value: String) -> Result<(), StorageError>;
}

/// A callback on the installed host's private channel. The engine owns the namespace.
#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum StorageCall {
    /// Read one previously stored value.
    Get {
        /// Plugin-local key.
        key: String,
    },
    /// Create or replace one value.
    Set {
        /// Plugin-local key.
        key: String,
        /// Plugin-local value.
        value: String,
    },
}

impl StorageCall {
    /// Whether the key and value fit the store's individual entry limits, before encoding.
    pub fn fits_entry(&self) -> bool {
        let (key, value) = match self {
            Self::Get { key } => (key, None),
            Self::Set { key, value } => (key, Some(value)),
        };
        !key.is_empty()
            && key.len() <= 256
            && value.is_none_or(|value| value.len() <= MAX_VALUE_BYTES)
    }
}

/// The private engine reply to one synchronous WIT import.
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum StorageAnswer {
    /// The key's value, or its absence.
    Value {
        /// Contents returned by the engine.
        #[serde(deserialize_with = "explicit_value")]
        value: Option<String>,
    },
    /// The SQLite transaction committed.
    #[serde(deserialize_with = "empty_acknowledgment")]
    Stored,
    /// A fixed, value-free refusal.
    Error {
        /// Reason passed to the WIT caller.
        error: StorageError,
    },
}

/// Enough for a fully JSON-escaped 64 KiB value and its frame fields.
pub const STORAGE_FRAME_BYTES: usize = 512 * 1024;

fn explicit_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(d)?;
    if value.as_ref().is_some_and(|v| v.len() > MAX_VALUE_BYTES) {
        return Err(serde::de::Error::custom(
            "plugin storage reply exceeds the entry limit",
        ));
    }
    Ok(value)
}

fn empty_acknowledgment<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(), D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Empty {}
    Empty::deserialize(d).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn storage_replies_require_explicit_bounded_values_and_an_empty_acknowledgment() {
        let accepts = |v| serde_json::from_value::<StorageAnswer>(v).is_ok();
        assert!(accepts(json!({"status":"value","value":null})));
        assert!(accepts(json!({"status":"stored"})));
        assert!(!accepts(json!({"status":"stored","fixture":0})));
        assert!(!accepts(json!({"status":"value"})));
        let value = "\0".repeat(MAX_VALUE_BYTES);
        let correct = json!({"status":"value","value":value});
        assert!(serde_json::to_vec(&correct).unwrap().len() < STORAGE_FRAME_BYTES);
        assert!(accepts(correct));
        assert!(!accepts(json!({"status":"value","value":value+"x"})));
    }
}
