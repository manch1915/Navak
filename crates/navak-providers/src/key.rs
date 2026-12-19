//! The provider key in the platform's credential store, bound to an origin.
//!
//! One generic credential per provider, named `<prefix><id>/key` (prefix `Navak/provider/` by
//! default; see [`SECRET_PREFIX_ENV`] for tests). The stored value is
//! `{"v":1,"origin":"…","key":"…"}`: the key together with the origin it was entered for.
//!
//! A key never travels alone: it is a [`BoundKey`], which carries the origin it belongs to.
//! [`ProviderKeys::get`] hands one out only for the origin it was stored for, and the requests
//! in [`crate::net`] refuse a key whose origin is not the endpoint's. So an address changed
//! behind the user's back (in the database or a settings file) never receives the key.

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Serialize};
mod backend;
use crate::Secret;
use backend::{MAX_SECRET_LEN, Store};

use crate::address::Origin;
use crate::net::Endpoint;

/// Default prefix of the credential names.
pub const DEFAULT_PREFIX: &str = "Navak/provider/";

/// Environment variable that moves Navak's secrets to another credential name prefix; the
/// engine reads the same variable for MCP secrets. When set and not empty, provider keys live
/// under `<value>provider/`, so tests never touch the owner's real entries.
pub const SECRET_PREFIX_ENV: &str = "NAVAK_SECRET_PREFIX";

/// Version of the stored record.
const RECORD_VERSION: u32 = 1;

/// Longest accepted key, in bytes. Leaves room for the origin and the JSON around it.
pub const MAX_KEY_LEN: usize = 1024;

/// Why a key could not be stored or read. Never carries the key or the stored record.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum KeyError {
    /// The provider id does not match `^[a-z][a-z0-9-]{0,31}$`.
    #[error("invalid provider id")]
    InvalidId,
    /// The key is empty.
    #[error("the key is empty")]
    EmptyKey,
    /// The key is longer than [`MAX_KEY_LEN`] bytes.
    #[error("the key is longer than {MAX_KEY_LEN} bytes")]
    KeyTooLong,
    /// The key contains a character other than printable ASCII (spaces, line breaks, control
    /// or non-ASCII characters), which would not fit in an HTTP header.
    #[error("the key contains characters that cannot be sent in a header")]
    KeyCharacters,
    /// A key is stored, but for another address. Enter the key again for the new address.
    #[error("the stored key belongs to another address")]
    AddressMismatch,
    /// The stored record is not a record this version understands.
    #[error("the stored key record is damaged or has an unknown format")]
    Corrupt,
    /// The credential store failed.
    #[error("credential store: {0}")]
    Store(#[from] backend::Error),
}

/// A provider key together with the origin it belongs to.
///
/// Comes from [`ProviderKeys::get`] (a stored key, checked against the expected origin) or
/// from [`BoundKey::entered_for`] (a key the user has just typed for an endpoint). Requests
/// refuse it for any other origin. `Debug` shows the origin only.
pub struct BoundKey {
    origin: Origin,
    secret: Secret,
}

impl BoundKey {
    /// Binds a key the user has just entered, before it is stored, to `endpoint`'s origin.
    /// Use [`ProviderKeys::get`] for a stored key instead.
    ///
    /// # Errors
    ///
    /// [`KeyError::EmptyKey`], [`KeyError::KeyTooLong`] or [`KeyError::KeyCharacters`] when
    /// the key cannot be sent in a header.
    pub fn entered_for(endpoint: &Endpoint, secret: Secret) -> Result<Self, KeyError> {
        check_key(&secret)?;
        Ok(Self {
            origin: endpoint.origin().clone(),
            secret,
        })
    }

    /// The origin this key may be sent to.
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The key itself, for handing it to a process the user starts with this provider.
    pub fn secret(&self) -> &Secret {
        &self.secret
    }
}

impl fmt::Debug for BoundKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundKey")
            .field("origin", &self.origin)
            .field("secret", &self.secret)
            .finish()
    }
}

/// Checks a provider id: `^[a-z][a-z0-9-]{0,31}$`.
///
/// # Errors
///
/// [`KeyError::InvalidId`] when the id does not match.
pub fn validate_provider_id(id: &str) -> Result<(), KeyError> {
    let mut chars = id.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if first_ok && rest_ok && id.len() <= 32 {
        Ok(())
    } else {
        Err(KeyError::InvalidId)
    }
}

/// Provider keys in the platform's credential store.
#[derive(Debug, Clone)]
pub struct ProviderKeys {
    prefix: String,
    store: Store,
}

impl Default for ProviderKeys {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Serialize)]
struct RecordOut<'a> {
    v: u32,
    origin: &'a str,
    key: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordIn<'a> {
    v: u32,
    origin: String,
    #[serde(borrow)]
    key: Cow<'a, str>,
}

/// The prefix for a value of [`SECRET_PREFIX_ENV`].
fn prefix_from(env: Option<&str>) -> String {
    match env.filter(|value| !value.is_empty()) {
        Some(value) if value.ends_with('/') => format!("{value}provider/"),
        Some(value) => format!("{value}/provider/"),
        None => DEFAULT_PREFIX.to_owned(),
    }
}

impl ProviderKeys {
    /// Keys under [`DEFAULT_PREFIX`], or under `<value>provider/` when [`SECRET_PREFIX_ENV`]
    /// is set and not empty.
    pub fn new() -> Self {
        Self::with_prefix(prefix_from(
            std::env::var(SECRET_PREFIX_ENV).ok().as_deref(),
        ))
    }

    /// Keys under another prefix, which should end with `/`.
    pub fn with_prefix(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            store: Store::default(),
        }
    }

    /// Uses a caller-selected Linux backend, for example an encrypted vault
    /// whose key was supplied by the service supervisor.
    #[cfg(target_os = "linux")]
    pub fn with_linux_store(prefix: impl Into<String>, store: navak_credentials::Store) -> Self {
        Self {
            prefix: prefix.into(),
            store,
        }
    }

    /// The credential name prefix in use.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The credential name of the key of provider `id`.
    ///
    /// # Errors
    ///
    /// [`KeyError::InvalidId`] for an id that does not fit the scheme.
    pub fn target(&self, id: &str) -> Result<String, KeyError> {
        validate_provider_id(id)?;
        Ok(format!("{}{id}/key", self.prefix))
    }

    /// Stores `key` for provider `id`, bound to its origin, replacing any earlier key.
    ///
    /// # Errors
    ///
    /// [`KeyError::InvalidId`] before anything is written; [`KeyError::KeyTooLong`] when the
    /// record does not fit the store; [`KeyError::Store`] when the store refuses the write.
    pub fn set(&self, id: &str, key: &BoundKey) -> Result<(), KeyError> {
        let target = self.target(id)?;
        let secret = check_key(&key.secret)?;
        let origin = key.origin.as_str();
        let record = RecordOut {
            v: RECORD_VERSION,
            origin,
            key: secret,
        };
        // Sized up front for the worst JSON escaping so the buffer never reallocates and
        // leaves an unwiped copy of the key behind; the `Secret` wipes it on drop.
        let mut bytes = Vec::with_capacity(6 * (secret.len() + origin.len()) + 64);
        let written = serde_json::to_writer(&mut bytes, &record);
        let buffer = Secret::new(bytes);
        written.map_err(|_| KeyError::Corrupt)?;
        if buffer.len() > MAX_SECRET_LEN {
            return Err(KeyError::KeyTooLong);
        }
        self.store.write(&target, &buffer)?;
        Ok(())
    }

    /// The key of provider `id`, bound to `expected`, if one is stored for that origin.
    ///
    /// Returns `Ok(None)` when no key is stored.
    ///
    /// # Errors
    ///
    /// [`KeyError::AddressMismatch`] when a key is stored for another origin;
    /// [`KeyError::Corrupt`] when the stored record cannot be read; [`KeyError::InvalidId`]
    /// and [`KeyError::Store`] as for [`set`](Self::set).
    pub fn get(&self, id: &str, expected: &Origin) -> Result<Option<BoundKey>, KeyError> {
        Ok(self.get_versioned(id, expected)?.map(|(key, _)| key))
    }

    /// Reads the origin-bound key and the version of that same credential record.
    ///
    /// # Errors
    /// As for [`Self::get`].
    pub fn get_versioned(
        &self,
        id: &str,
        expected: &Origin,
    ) -> Result<Option<(BoundKey, u64)>, KeyError> {
        let Some((origin, secret, revision)) = self.read_record(id)? else {
            return Ok(None);
        };
        if origin != expected.as_str() {
            return Err(KeyError::AddressMismatch);
        }
        Ok(Some((
            BoundKey {
                origin: expected.clone(),
                secret,
            },
            revision,
        )))
    }

    /// The origin the stored key of provider `id` is bound to, without handing the key out.
    ///
    /// # Errors
    ///
    /// As for [`get`](Self::get), without [`KeyError::AddressMismatch`].
    pub fn stored_origin(&self, id: &str) -> Result<Option<String>, KeyError> {
        Ok(self.stored_origin_version(id)?.map(|(origin, _)| origin))
    }

    /// Reads the origin and write version from the same record without exposing its key.
    ///
    /// # Errors
    /// As for [`Self::stored_origin`].
    pub fn stored_origin_version(&self, id: &str) -> Result<Option<(String, u64)>, KeyError> {
        Ok(self
            .read_record(id)?
            .map(|(origin, _, version)| (origin, version)))
    }

    /// Deletes the key of provider `id`. Returns whether one existed.
    ///
    /// # Errors
    ///
    /// [`KeyError::InvalidId`] and [`KeyError::Store`].
    pub fn remove(&self, id: &str) -> Result<bool, KeyError> {
        Ok(self.store.delete(&self.target(id)?)?)
    }

    /// The keys of every provider stored under this prefix, whatever address each is bound
    /// to, for masking them wherever they show up in text. Names outside the provider
    /// scheme are skipped. An unreadable or malformed provider record fails the whole read.
    ///
    /// # Errors
    ///
    /// [`KeyError::Store`] if the complete snapshot cannot be read, or [`KeyError::Corrupt`] if a matching record is malformed.
    pub fn stored_keys(&self) -> Result<Vec<Secret>, KeyError> {
        self.masking_records(self.store.records(&self.prefix)?)
    }

    fn masking_records(&self, records: Vec<(String, Secret)>) -> Result<Vec<Secret>, KeyError> {
        let mut keys = Vec::new();
        for (target, raw) in records {
            if listed_provider_key(&self.prefix, &target) {
                keys.push(Self::decode_provider_record(&raw)?.1);
            }
        }
        Ok(keys)
    }

    fn read_record(&self, id: &str) -> Result<Option<(String, Secret, u64)>, KeyError> {
        let target = self.target(id)?;
        let Some((raw, revision)) = self.store.read_versioned(&target)? else {
            return Ok(None);
        };
        let (origin, key) = Self::decode_provider_record(&raw)?;
        Ok(Some((origin, key, revision)))
    }

    fn decode_provider_record(raw: &Secret) -> Result<(String, Secret), KeyError> {
        // The parser's own error text may quote the record, so it is dropped here.
        let record: RecordIn<'_> =
            serde_json::from_slice(raw.expose()).map_err(|_| KeyError::Corrupt)?;
        if record.v != RECORD_VERSION {
            return Err(KeyError::Corrupt);
        }
        let key = match record.key {
            Cow::Borrowed(text) => Secret::from(text.to_owned()),
            Cow::Owned(text) => Secret::from(text),
        };
        if check_key(&key).is_err() || record.origin.is_empty() {
            return Err(KeyError::Corrupt);
        }
        Ok((record.origin, key))
    }
}

fn listed_provider_key(prefix: &str, target: &str) -> bool {
    // The backend has already selected this prefix with the store's own naming
    // semantics. Skip complete Windows components by separator, not UTF-8 byte
    // length, because the spelling preserved by CredEnumerate can differ in case.
    #[cfg(windows)]
    let rest = {
        let complete = prefix.bytes().filter(|&byte| byte == b'/').count();
        let fragment = prefix.rsplit('/').next().unwrap_or_default();
        let Some(tail) = target.splitn(complete + 1, '/').nth(complete) else {
            return false;
        };
        let mut chars = tail.chars();
        let units = fragment.encode_utf16().count();
        let mut skipped = 0;
        while skipped < units {
            let Some(ch) = chars.next() else {
                return false;
            };
            skipped += ch.len_utf16();
        }
        if skipped != units {
            return false;
        }
        chars.as_str()
    };
    #[cfg(target_os = "linux")]
    let Some(rest) = target.strip_prefix(prefix) else {
        return false;
    };
    let Some((id, slot)) = rest.split_once('/') else {
        return false;
    };
    #[cfg(windows)]
    {
        slot.eq_ignore_ascii_case("key") && validate_provider_id(&id.to_ascii_lowercase()).is_ok()
    }
    #[cfg(target_os = "linux")]
    {
        slot == "key" && validate_provider_id(id).is_ok()
    }
}

/// The key as text if it fits in a header.
pub(crate) fn check_key(key: &Secret) -> Result<&str, KeyError> {
    if key.is_empty() {
        return Err(KeyError::EmptyKey);
    }
    if key.len() > MAX_KEY_LEN {
        return Err(KeyError::KeyTooLong);
    }
    if !key.expose().iter().all(|b| (0x21..=0x7e).contains(b)) {
        return Err(KeyError::KeyCharacters);
    }
    key.expose_str().ok_or(KeyError::KeyCharacters)
}

#[cfg(test)]
mod tests {
    use std::hash::{BuildHasher, RandomState};

    use super::*;
    use crate::Compat;
    use crate::address::{AddressPolicy, ApiUrl};

    const KEY: &str = "sk-test-0123456789-origin-bound";

    #[test]
    fn masking_a_scoped_enumeration_obeys_the_platform_target_name_rules() {
        let nonce = RandomState::new().hash_one(std::process::id());
        let prefix = format!("NavakTest/{nonce:x}/provider/");
        let keys = ProviderKeys::with_prefix(&prefix);
        let target = format!("{prefix}P-One/KEY");
        let raw = Secret::from(format!(
            r#"{{"v":1,"origin":"https://fixture.example:443","key":"{KEY}"}}"#
        ));
        let found = keys.masking_records(vec![(target.clone(), raw)]).unwrap();
        let damaged = keys.masking_records(vec![(target, Secret::from("damaged".to_owned()))]);
        #[cfg(windows)]
        {
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].expose_str(), Some(KEY));
            assert!(matches!(damaged, Err(KeyError::Corrupt)));
        }
        #[cfg(target_os = "linux")]
        assert!(found.is_empty() && damaged.unwrap().is_empty());
        assert!(!listed_provider_key(
            &prefix,
            &format!("{prefix}nested/p-one/key")
        ));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a disposable Windows credential profile"]
    fn credential_manager_case_alias_is_read_and_masked() {
        let scratch = Scratch::new(&["p-one"]);
        let keys = &scratch.0;
        let origin = endpoint("https://fixture.example");
        let alias = format!("{}P-One/KEY", keys.prefix().to_ascii_uppercase());
        let value = format!(
            r#"{{"v":1,"origin":"{}","key":"{KEY}"}}"#,
            origin.origin().as_str()
        );
        keys.store.write(&alias, &Secret::from(value)).unwrap();
        assert_eq!(
            keys.get("p-one", origin.origin())
                .unwrap()
                .unwrap()
                .secret()
                .expose_str(),
            Some(KEY)
        );
        assert!(
            keys.stored_keys()
                .unwrap()
                .iter()
                .any(|key| key.expose_str() == Some(KEY))
        );
        assert!(keys.remove("p-one").unwrap());
        assert!(keys.store.list(keys.prefix()).unwrap().is_empty());
    }

    /// A throwaway namespace in the real store, emptied on drop even when the test fails.
    struct Scratch(
        ProviderKeys,
        Vec<&'static str>,
        #[cfg(target_os = "linux")]
        #[allow(dead_code, reason = "keeps the disposable credential directory alive")]
        tempfile::TempDir,
    );

    impl Scratch {
        fn new(ids: &[&'static str]) -> Self {
            // `RandomState` is seeded from the OS random source; two draws give 128 bits.
            let a = RandomState::new().hash_one(std::process::id());
            let b = RandomState::new().hash_one(std::time::SystemTime::now());
            let prefix = format!("NavakTest/{a:016x}{b:016x}/provider/");
            #[cfg(windows)]
            {
                Self(ProviderKeys::with_prefix(prefix), ids.to_vec())
            }
            #[cfg(target_os = "linux")]
            {
                let tmp = tempfile::tempdir().unwrap();
                let store =
                    navak_credentials::Store::encrypted(&tmp.path().join("vault"), &[42; 32][..])
                        .unwrap();
                Self(
                    ProviderKeys::with_linux_store(prefix, store),
                    ids.to_vec(),
                    tmp,
                )
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            for id in &self.1 {
                let _ = self.0.remove(id);
            }
            if let Ok(left) = self.0.store.list(&self.0.prefix) {
                for target in left {
                    let _ = self.0.store.delete(&target);
                }
            }
        }
    }

    fn endpoint(url: &str) -> Endpoint {
        Endpoint::new(
            Compat::Anthropic,
            ApiUrl::parse(url, AddressPolicy::default()).unwrap(),
        )
    }

    fn bound(url: &str, key: &str) -> BoundKey {
        BoundKey::entered_for(&endpoint(url), Secret::from(key.to_owned())).unwrap()
    }

    #[test]
    fn get_should_return_the_key_only_for_the_origin_it_was_stored_for() {
        let scratch = Scratch::new(&["p-deepseek"]);
        let keys = &scratch.0;
        let home = endpoint("https://api.deepseek.com/anthropic");
        let same = endpoint("https://api.deepseek.com:443/other/path");
        let other_host = endpoint("https://evil.example.com/anthropic");
        let other_port = endpoint("https://api.deepseek.com:8443/anthropic");

        assert!(keys.get("p-deepseek", home.origin()).unwrap().is_none());
        keys.set(
            "p-deepseek",
            &bound("https://api.deepseek.com/anthropic", KEY),
        )
        .unwrap();

        let got = keys.get("p-deepseek", home.origin()).unwrap().unwrap();
        assert_eq!(got.secret().expose_str(), Some(KEY));
        assert_eq!(got.origin(), home.origin());
        let got = keys.get("p-deepseek", same.origin()).unwrap().unwrap();
        assert_eq!(got.secret().expose_str(), Some(KEY));
        assert!(matches!(
            keys.get("p-deepseek", other_host.origin()),
            Err(KeyError::AddressMismatch)
        ));
        assert!(matches!(
            keys.get("p-deepseek", other_port.origin()),
            Err(KeyError::AddressMismatch)
        ));
        assert_eq!(
            keys.stored_origin("p-deepseek").unwrap().as_deref(),
            Some("https://api.deepseek.com:443")
        );

        // The raw record has the documented shape.
        let (raw, _) = keys
            .store
            .read_versioned(&keys.target("p-deepseek").unwrap())
            .unwrap()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(raw.expose()).unwrap();
        assert_eq!(value["v"], 1);
        assert_eq!(value["origin"], "https://api.deepseek.com:443");
        assert_eq!(value["key"], KEY);

        // A new key for a new address replaces the binding.
        keys.set("p-deepseek", &bound("https://evil.example.com", KEY))
            .unwrap();
        assert!(matches!(
            keys.get("p-deepseek", home.origin()),
            Err(KeyError::AddressMismatch)
        ));

        assert!(keys.remove("p-deepseek").unwrap());
        assert!(!keys.remove("p-deepseek").unwrap());
        assert!(keys.get("p-deepseek", home.origin()).unwrap().is_none());
    }

    #[test]
    fn stored_keys_should_return_every_readable_key_whatever_its_address() {
        let scratch = Scratch::new(&["p-one", "p-two", "p-bad"]);
        let keys = &scratch.0;
        assert!(keys.stored_keys().unwrap().is_empty());
        keys.set("p-one", &bound("https://api.example.com", KEY))
            .unwrap();
        keys.set(
            "p-two",
            &bound("https://other.example.com", "fake-second-key-0002"),
        )
        .unwrap();
        let mut got: Vec<String> = keys
            .stored_keys()
            .unwrap()
            .iter()
            .filter_map(|key| key.expose_str().map(str::to_owned))
            .collect();
        got.sort();

        assert_eq!(got, ["fake-second-key-0002", KEY]);
        keys.store
            .write(
                &keys.target("p-bad").unwrap(),
                &Secret::from("not json".to_owned()),
            )
            .unwrap();
        assert!(matches!(keys.stored_keys(), Err(KeyError::Corrupt)));
    }

    #[test]
    fn get_should_report_a_damaged_record_without_quoting_it() {
        let scratch = Scratch::new(&["p-bad"]);
        let keys = &scratch.0;
        let target = keys.target("p-bad").unwrap();
        let home = endpoint("https://api.example.com");
        let bad_records = [
            format!(r#"{{"v":"{KEY}","origin":"https://api.example.com:443","key":"{KEY}"}}"#),
            format!(r#"{{"v":2,"origin":"https://api.example.com:443","key":"{KEY}"}}"#),
            format!(r#"{{"v":1,"origin":"https://api.example.com:443","key":"{KEY}","x":1}}"#),
            format!(r#"{{"v":1,"origin":"","key":"{KEY}"}}"#),
            r#"{"v":1,"origin":"https://api.example.com:443","key":""}"#.to_owned(),
            format!("not json {KEY}"),
        ];
        for record in bad_records {
            keys.store.write(&target, &Secret::from(record)).unwrap();
            let err = keys.get("p-bad", home.origin()).unwrap_err();
            assert!(matches!(err, KeyError::Corrupt), "{err:?}");
            assert!(!format!("{err} {err:?}").contains(KEY));
        }
    }

    #[test]
    fn set_and_entered_for_should_refuse_bad_ids_and_keys_before_writing() {
        let scratch = Scratch::new(&["p-x"]);
        let keys = &scratch.0;
        let good = bound("https://api.example.com", KEY);
        for id in ["", "P-x", "1abc", "p_x", "p/x", "p-x/../y", &"a".repeat(33)] {
            assert!(matches!(keys.set(id, &good), Err(KeyError::InvalidId)));
        }
        let home = endpoint("https://api.example.com");
        type IsExpected = fn(&KeyError) -> bool;
        let cases: [(&str, IsExpected); 5] = [
            ("", |e| matches!(e, KeyError::EmptyKey)),
            ("sk test", |e| matches!(e, KeyError::KeyCharacters)),
            ("sk-test\r\nX-Evil: 1", |e| {
                matches!(e, KeyError::KeyCharacters)
            }),
            ("sk-тест", |e| matches!(e, KeyError::KeyCharacters)),
            ("sk-\u{7f}", |e| matches!(e, KeyError::KeyCharacters)),
        ];
        for (key, is_expected) in cases {
            let err = BoundKey::entered_for(&home, Secret::from(key.to_owned())).unwrap_err();
            assert!(is_expected(&err), "{key:?}: {err:?}");
        }
        let long = "k".repeat(MAX_KEY_LEN + 1);
        assert!(matches!(
            BoundKey::entered_for(&home, Secret::from(long)),
            Err(KeyError::KeyTooLong)
        ));
        assert!(keys.stored_origin("p-x").unwrap().is_none());
    }

    #[test]
    fn target_should_follow_the_naming_scheme() {
        let keys = ProviderKeys::with_prefix(prefix_from(None));
        assert_eq!(
            keys.target("p-deepseek").unwrap(),
            "Navak/provider/p-deepseek/key"
        );
        assert!(validate_provider_id("claude").is_ok());
        assert!(validate_provider_id(&"a".repeat(32)).is_ok());
    }

    #[test]
    fn prefix_should_follow_the_secret_prefix_variable() {
        assert_eq!(prefix_from(None), "Navak/provider/");
        assert_eq!(prefix_from(Some("")), "Navak/provider/");
        assert_eq!(
            prefix_from(Some("NavakTest/app-1/")),
            "NavakTest/app-1/provider/"
        );
        assert_eq!(
            prefix_from(Some("NavakTest/app-1")),
            "NavakTest/app-1/provider/"
        );
    }

    #[test]
    fn errors_and_bound_keys_should_not_print_the_key() {
        let errors = [
            KeyError::InvalidId,
            KeyError::EmptyKey,
            KeyError::KeyTooLong,
            KeyError::KeyCharacters,
            KeyError::AddressMismatch,
            KeyError::Corrupt,
            #[cfg(windows)]
            KeyError::Store(navak_win::Error::InvalidArgument { reason: "x" }),
            #[cfg(target_os = "linux")]
            KeyError::Store(navak_credentials::Error::Invalid),
        ];
        for err in errors {
            let text = format!("{err} {err:?}");
            assert!(!text.contains(KEY), "{text}");
        }
        let secret = Secret::from(KEY.to_owned());
        assert!(!format!("{secret} {secret:?}").contains(KEY));
        let key = bound("https://api.example.com", KEY);
        let text = format!("{key:?}");
        assert!(!text.contains(KEY), "{text}");
        assert!(text.contains("https://api.example.com:443"), "{text}");
    }
}
