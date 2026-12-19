//! The publishers the owner trusts: a name and a minisign Ed25519 public key each.
//!
//! Nobody is trusted by default. The owner adds a publisher by pasting its `minisign.pub`
//! line; a package is accepted only when one of these keys signed it.

use std::fmt;

use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

/// A publisher id: 2 to 64 characters, lowercase ASCII letters, digits and `-`, starting with
/// a letter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublisherId(String);

impl PublisherId {
    /// Checks and wraps an id.
    ///
    /// # Errors
    /// [`PublisherError::InvalidId`] when the text does not follow the rule above.
    pub fn new(id: &str) -> Result<Self, PublisherError> {
        if is_valid_id(id) {
            Ok(Self(id.to_owned()))
        } else {
            Err(PublisherError::InvalidId(id.chars().take(80).collect()))
        }
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PublisherId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for PublisherId {
    type Error = PublisherError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<PublisherId> for String {
    fn from(value: PublisherId) -> Self {
        value.0
    }
}

/// The rule shared by publisher ids and plugin ids.
pub(crate) fn is_valid_id(id: &str) -> bool {
    let len = id.len();
    (2..=64).contains(&len)
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.ends_with('-')
        && !id.contains("--")
}

/// One trusted publisher, as the owner added it. Serialisable for the settings file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPublisher {
    /// The id a plugin manifest names in `publisher`.
    pub id: PublisherId,
    /// The base64 line of the publisher's `minisign.pub`.
    pub public_key: String,
}

/// Errors about trusted publishers.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PublisherError {
    /// The id does not follow the rule.
    #[error("invalid publisher id {0:?}")]
    InvalidId(String),
    /// The key is not a minisign Ed25519 public key.
    #[error("not a minisign public key: {0}")]
    Key(String),
    /// The id is already in the list.
    #[error("publisher {0} is already trusted")]
    DuplicateId(PublisherId),
    /// The same key is already trusted under another id.
    #[error("this key is already trusted as {0}")]
    DuplicateKey(PublisherId),
}

#[derive(Clone)]
struct Entry {
    id: PublisherId,
    line: String,
    key: PublicKey,
}

/// The list of trusted publishers.
#[derive(Clone, Default)]
pub struct TrustedPublishers {
    entries: Vec<Entry>,
}

impl fmt::Debug for TrustedPublishers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|e| e.id.as_str()))
            .finish()
    }
}

/// What checking a signature against the list found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SignatureCheck {
    /// The signature is valid and made with this publisher's key.
    Valid(PublisherId),
    /// None of the keys made the signature.
    UnknownKey,
    /// A trusted key made the signature, but not over these bytes.
    Invalid,
    /// The signature text is not a minisign signature, or uses a refused form.
    Malformed(String),
}

impl TrustedPublishers {
    /// An empty list: nothing is trusted.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds the list from saved entries.
    ///
    /// # Errors
    /// The first entry [`Self::add`] refuses.
    pub fn from_entries(entries: &[TrustedPublisher]) -> Result<Self, PublisherError> {
        let mut list = Self::new();
        for entry in entries {
            list.add(entry.clone())?;
        }
        Ok(list)
    }

    /// Adds a publisher.
    ///
    /// # Errors
    /// [`PublisherError::Key`] for a malformed key; [`PublisherError::DuplicateId`] or
    /// [`PublisherError::DuplicateKey`] when the id or the key is already in the list.
    pub fn add(&mut self, publisher: TrustedPublisher) -> Result<(), PublisherError> {
        let line = publisher.public_key.trim().to_owned();
        let key = PublicKey::from_base64(&line).map_err(|e| PublisherError::Key(e.to_string()))?;
        if self.entries.iter().any(|e| e.id == publisher.id) {
            return Err(PublisherError::DuplicateId(publisher.id));
        }
        if let Some(existing) = self.entries.iter().find(|e| e.key == key) {
            return Err(PublisherError::DuplicateKey(existing.id.clone()));
        }
        self.entries.push(Entry {
            id: publisher.id,
            line,
            key,
        });
        Ok(())
    }

    /// Removes a publisher; returns whether it was there. Installed plugins stay, but no new
    /// package from it is accepted.
    pub fn remove(&mut self, id: &PublisherId) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| &e.id != id);
        before != self.entries.len()
    }

    /// The entries, for saving.
    pub fn entries(&self) -> Vec<TrustedPublisher> {
        self.entries
            .iter()
            .map(|e| TrustedPublisher {
                id: e.id.clone(),
                public_key: e.line.clone(),
            })
            .collect()
    }

    /// Whether the list is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn key_line(&self, id: &PublisherId) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| &entry.id == id)
            .map(|entry| entry.line.as_str())
    }

    /// Checks a prehashed minisign signature over `data`. Legacy signatures are refused.
    pub(crate) fn check(&self, data: &[u8], signature: &str) -> SignatureCheck {
        let signature = match Signature::decode(signature) {
            Ok(s) => s,
            Err(e) => return SignatureCheck::Malformed(e.to_string()),
        };
        let mut outcome = SignatureCheck::UnknownKey;
        for entry in &self.entries {
            match entry.key.verify(data, &signature, false) {
                Ok(()) => return SignatureCheck::Valid(entry.id.clone()),
                // Another key id: try the next publisher.
                Err(minisign_verify::Error::UnexpectedKeyId) => {}
                Err(minisign_verify::Error::InvalidSignature) => {
                    outcome = SignatureCheck::Invalid;
                }
                Err(e) => return SignatureCheck::Malformed(e.to_string()),
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_update::testing::TestKey;

    fn publisher(id: &str, key: &TestKey) -> TrustedPublisher {
        TrustedPublisher {
            id: PublisherId::new(id).unwrap(),
            public_key: key.public_base64(),
        }
    }

    #[test]
    fn ids_follow_the_rule() {
        for good in ["ab", "acme", "acme-tools", "a1"] {
            assert!(PublisherId::new(good).is_ok(), "{good}");
        }
        for bad in ["", "a", "Acme", "1acme", "acme-", "a--b", "a_b", "a.b", "ä"] {
            assert!(PublisherId::new(bad).is_err(), "{bad}");
        }
        assert!(PublisherId::new(&"a".repeat(65)).is_err());
    }

    #[test]
    fn a_signature_is_attributed_to_its_publisher() {
        let a = TestKey::generate().unwrap();
        let b = TestKey::generate().unwrap();
        let list =
            TrustedPublishers::from_entries(&[publisher("alpha", &a), publisher("beta", &b)])
                .unwrap();
        let data = b"payload";
        assert_eq!(
            list.check(data, &b.sign(data)),
            SignatureCheck::Valid(PublisherId::new("beta").unwrap())
        );
        assert_eq!(list.check(b"other", &b.sign(data)), SignatureCheck::Invalid);
        let stranger = TestKey::generate().unwrap();
        assert_eq!(
            list.check(data, &stranger.sign(data)),
            SignatureCheck::UnknownKey
        );
        assert!(matches!(
            list.check(data, "not a signature"),
            SignatureCheck::Malformed(_)
        ));
    }

    #[test]
    fn an_empty_list_trusts_nobody() {
        let key = TestKey::generate().unwrap();
        assert_eq!(
            TrustedPublishers::new().check(b"x", &key.sign(b"x")),
            SignatureCheck::UnknownKey
        );
    }

    #[test]
    fn duplicates_and_bad_keys_are_refused_and_entries_round_trip() {
        let a = TestKey::generate().unwrap();
        let mut list = TrustedPublishers::new();
        list.add(publisher("alpha", &a)).unwrap();
        assert!(matches!(
            list.add(publisher("alpha", &TestKey::generate().unwrap())),
            Err(PublisherError::DuplicateId(_))
        ));
        assert!(matches!(
            list.add(publisher("other", &a)),
            Err(PublisherError::DuplicateKey(_))
        ));
        let bad = TrustedPublisher {
            id: PublisherId::new("bad").unwrap(),
            public_key: "not base64 at all".into(),
        };
        assert!(matches!(list.add(bad), Err(PublisherError::Key(_))));
        let json = serde_json::to_string(&list.entries()).unwrap();
        let back: Vec<TrustedPublisher> = serde_json::from_str(&json).unwrap();
        let again = TrustedPublishers::from_entries(&back).unwrap();
        assert_eq!(again.entries(), list.entries());
        assert!(list.remove(&PublisherId::new("alpha").unwrap()));
        assert!(list.is_empty());
        // A saved id that breaks the rule does not load.
        assert!(
            serde_json::from_str::<TrustedPublisher>(r#"{"id":"A","public_key":"x"}"#).is_err()
        );
    }
}
