//! Throwaway minisign keys and signatures, for tests of other crates and the installer's
//! smoke test (feature `testing`, off by default).
//!
//! Nothing here is a release key: keys are generated per test run, or per smoke run by the
//! `update_test_sign` example, and only a build with the window's `update-test-key` feature
//! trusts one.

use std::io;

use blake2::{Blake2b512, Digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};

use crate::{TrustedKey, TrustedKeys};

/// Length of a minisign key id.
const KEY_ID_LEN: usize = 8;

/// A throwaway minisign key pair.
pub struct TestKey {
    pair: Ed25519KeyPair,
    pkcs8: Vec<u8>,
    key_id: [u8; KEY_ID_LEN],
}

impl std::fmt::Debug for TestKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestKey").finish_non_exhaustive()
    }
}

impl TestKey {
    /// A fresh key pair.
    ///
    /// # Errors
    /// Fails only when the system random source does.
    pub fn generate() -> io::Result<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| io::Error::other("cannot generate a key"))?;
        let mut key_id = [0u8; KEY_ID_LEN];
        rng.fill(&mut key_id)
            .map_err(|_| io::Error::other("no random bytes"))?;
        Self::from_parts(key_id, pkcs8.as_ref())
    }

    /// The key written by [`Self::to_bytes`].
    ///
    /// # Errors
    /// Fails when the bytes are not such a key.
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() <= KEY_ID_LEN {
            return Err(io::Error::other("not a test key"));
        }
        let mut key_id = [0u8; KEY_ID_LEN];
        key_id.copy_from_slice(&bytes[..KEY_ID_LEN]);
        Self::from_parts(key_id, &bytes[KEY_ID_LEN..])
    }

    fn from_parts(key_id: [u8; KEY_ID_LEN], pkcs8: &[u8]) -> io::Result<Self> {
        let pair =
            Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| io::Error::other("not a test key"))?;
        Ok(Self {
            pair,
            pkcs8: pkcs8.to_vec(),
            key_id,
        })
    }

    /// The secret key, for a later [`Self::from_bytes`] (key id, then PKCS#8).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.key_id.to_vec();
        out.extend_from_slice(&self.pkcs8);
        out
    }

    /// The `minisign.pub` base64 line: `Ed`, the key id, the public key.
    pub fn public_base64(&self) -> String {
        let mut bin = Vec::with_capacity(42);
        bin.extend_from_slice(b"Ed");
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(self.pair.public_key().as_ref());
        base64(&bin)
    }

    /// The public key as the client trusts it.
    ///
    /// # Errors
    /// Never for a key made here.
    pub fn trusted(&self) -> Result<TrustedKey, crate::ManifestError> {
        TrustedKey::from_base64(&self.public_base64())
    }

    /// Only this key, as the primary one.
    ///
    /// # Errors
    /// Never for a key made here.
    pub fn trusted_keys(&self) -> Result<TrustedKeys, crate::ManifestError> {
        Ok(TrustedKeys {
            primary: self.trusted()?,
            backup: None,
        })
    }

    /// A prehashed (`ED`) minisign signature over `data`, as `minisign -S` writes it.
    pub fn sign(&self, data: &[u8]) -> String {
        let digest = Blake2b512::digest(data);
        let signature = self.pair.sign(&digest);
        let mut bin = Vec::with_capacity(74);
        bin.extend_from_slice(b"ED");
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(signature.as_ref());
        let trusted = "timestamp:1796342400\tfile:latest.json\thashed";
        let mut global = signature.as_ref().to_vec();
        global.extend_from_slice(trusted.as_bytes());
        let global = self.pair.sign(&global);
        format!(
            "untrusted comment: test signature\n{}\ntrusted comment: {trusted}\n{}\n",
            base64(&bin),
            base64(global.as_ref())
        )
    }
}

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(TABLE[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_key_signs_what_the_client_accepts() {
        let key = TestKey::generate().unwrap();
        let again = TestKey::from_bytes(&key.to_bytes()).unwrap();
        let json = br#"{"format":1}"#;
        let signature = again.sign(json);
        let keys = key.trusted_keys().unwrap();
        let policy = crate::UpdatePolicy {
            current: semver::Version::new(0, 1, 0),
            channel: "stable".into(),
            now: std::time::SystemTime::now(),
        };
        // The signature holds; the document itself is then refused as malformed.
        let error = crate::verify_manifest(json, &signature, &keys, &policy).unwrap_err();
        assert!(matches!(error, crate::ManifestError::Format(_)), "{error}");
    }
}
