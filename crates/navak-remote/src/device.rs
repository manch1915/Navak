//! A paired device as the engine remembers it.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use navak_core::devices::{Scope, Scopes};

use crate::clock::Millis;
use crate::entropy::{Entropy, random_bytes};
use crate::error::EntropyError;
use crate::token::{TokenHash, hex, unhex};

/// A device's id: 128 random bits as 32 hex digits. Not a secret; it appears in the
/// journal and the device list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(String);

impl DeviceId {
    /// A fresh id.
    pub fn generate(entropy: &dyn Entropy) -> Result<Self, EntropyError> {
        let bytes: [u8; 16] = random_bytes(entropy)?;
        Ok(Self(hex(&bytes)))
    }

    /// An id read back from storage or the protocol; `None` unless 32 hex digits.
    pub fn parse(s: &str) -> Option<Self> {
        (s.len() == 32 && unhex(s).is_some()).then(|| Self(s.to_ascii_lowercase()))
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The device's public key, sent by the phone during pairing (raw bytes of an X25519 or
/// P-256 key, made with Web Crypto). Kept so that a later client can sign in by signing a
/// challenge instead of carrying a bearer token; today it also feeds the check code.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceKey(#[serde(with = "hex_vec")] Vec<u8>);

impl DeviceKey {
    /// Shortest accepted key (X25519, Ed25519).
    pub const MIN_BYTES: usize = 32;
    /// Longest accepted key (uncompressed P-521 is 133 bytes).
    pub const MAX_BYTES: usize = 133;

    /// Fresh public X25519 key for a pairing claim. Today's device protocol uses
    /// it to bind the owner's two-digit comparison to this particular claim.
    pub fn ephemeral() -> Option<Self> {
        let key = ring::agreement::EphemeralPrivateKey::generate(
            &ring::agreement::X25519,
            &ring::rand::SystemRandom::new(),
        )
        .ok()?;
        Self::from_bytes(key.compute_public_key().ok()?.as_ref())
    }

    /// A key from raw bytes; `None` outside [`Self::MIN_BYTES`]..=[`Self::MAX_BYTES`] or
    /// all zero.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let len_ok = (Self::MIN_BYTES..=Self::MAX_BYTES).contains(&bytes.len());
        (len_ok && bytes.iter().any(|b| *b != 0)).then(|| Self(bytes.to_vec()))
    }

    /// A key from hex digits, as the pairing page sends it.
    pub fn from_hex(s: &str) -> Option<Self> {
        unhex(s).and_then(|b| Self::from_bytes(&b))
    }

    /// The raw bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The first 16 hex digits of the key's SHA-256, for showing next to the device name.
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(&self.0);
        hex(&digest[..8])
    }
}

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceKey({})", self.fingerprint())
    }
}

/// A paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// Its id.
    pub id: DeviceId,
    /// The name the phone gave ("iPhone, Safari"), shown on the machine.
    pub name: String,
    /// Its public key.
    pub key: DeviceKey,
    /// The SHA-256 of its token; the token itself is never stored.
    pub token_hash: TokenHash,
    /// What it may do.
    pub scopes: Scopes,
    /// When pairing finished.
    pub created_at: Millis,
    /// When it last authenticated.
    pub last_seen_at: Millis,
    /// When the owner revoked it; a revoked device is refused for good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<Millis>,
}

impl Device {
    /// Longest accepted name, in bytes.
    pub const MAX_NAME_BYTES: usize = 64;

    /// Whether it was revoked.
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// Whether it went unused for longer than `idle_limit` at `now`.
    pub fn is_idle(&self, now: Millis, idle_limit: Millis) -> bool {
        now.saturating_sub(self.last_seen_at) > idle_limit
    }
}

/// A device name as typed on the phone: trimmed, control characters dropped, at most
/// [`Device::MAX_NAME_BYTES`] bytes on a character boundary. `None` if nothing is left.
pub fn clean_name(raw: &str) -> Option<String> {
    let mut name = String::new();
    for c in raw.trim().chars().filter(|c| !c.is_control()) {
        if name.len() + c.len_utf8() > Device::MAX_NAME_BYTES {
            break;
        }
        name.push(c);
    }
    let name = name.trim_end().to_owned();
    (!name.is_empty()).then_some(name)
}

mod hex_vec {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&crate::token::hex(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        crate::token::unhex(&s).ok_or_else(|| D::Error::custom("expected hex digits"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::OsEntropy;

    #[test]
    fn ids_should_be_random_hex_and_parse_back() {
        let a = DeviceId::generate(&OsEntropy).unwrap();
        let b = DeviceId::generate(&OsEntropy).unwrap();
        assert_ne!(a, b);
        assert_eq!(DeviceId::parse(a.as_str()), Some(a));
        assert!(DeviceId::parse("short").is_none());
        assert!(DeviceId::parse(&"g".repeat(32)).is_none());
    }

    #[test]
    fn keys_should_have_a_sane_length() {
        assert!(DeviceKey::from_bytes(&[1; 31]).is_none());
        assert!(DeviceKey::from_bytes(&[0; 32]).is_none());
        assert!(DeviceKey::from_bytes(&[1; 134]).is_none());
        let key = DeviceKey::from_bytes(&[7; 65]).unwrap();
        assert_eq!(key.fingerprint().len(), 16);
        assert_eq!(DeviceKey::from_hex(&hex(key.as_bytes())), Some(key));
    }

    #[test]
    fn names_should_be_cleaned() {
        assert_eq!(
            clean_name("  iPhone\u{7}, Safari \n").as_deref(),
            Some("iPhone, Safari")
        );
        assert!(clean_name(" \t ").is_none());
        let long = "я".repeat(100);
        let cut = clean_name(&long).unwrap();
        assert!(cut.len() <= Device::MAX_NAME_BYTES);
        assert!(cut.chars().all(|c| c == 'я'));
    }

    #[test]
    fn idle_and_revoked_should_be_reported() {
        let device = Device {
            id: DeviceId::generate(&OsEntropy).unwrap(),
            name: "phone".into(),
            key: DeviceKey::from_bytes(&[1; 32]).unwrap(),
            token_hash: TokenHash::of("t"),
            scopes: Scopes::all(),
            created_at: 0,
            last_seen_at: 100,
            revoked_at: None,
        };
        assert!(!device.is_idle(150, 50));
        assert!(device.is_idle(151, 50));
        assert!(!device.is_revoked());
        let json = serde_json::to_string(&device).unwrap();
        assert_eq!(serde_json::from_str::<Device>(&json).unwrap(), device);
    }
}
