//! Test-only minisign signer and manifest builder.
//!
//! Keys are generated fresh in every test run; nothing here is a real release key.

#![allow(dead_code, unreachable_pub, missing_docs)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blake2::{Blake2b512, Digest};
use navak_update::{TrustedKey, TrustedKeys, UpdatePolicy, VerifiedManifest, Version};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};

/// A throwaway minisign key pair.
pub struct TestKey {
    pair: Ed25519KeyPair,
    key_id: [u8; 8],
}

impl TestKey {
    pub fn generate() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let mut key_id = [0u8; 8];
        rng.fill(&mut key_id).unwrap();
        Self { pair, key_id }
    }

    /// The `minisign.pub` base64 line: `Ed` + key id + public key.
    pub fn public_base64(&self) -> String {
        let mut bin = Vec::with_capacity(42);
        bin.extend_from_slice(b"Ed");
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(self.pair.public_key().as_ref());
        base64(&bin)
    }

    pub fn trusted(&self) -> TrustedKey {
        TrustedKey::from_base64(&self.public_base64()).unwrap()
    }

    /// A prehashed (`ED`) minisign signature over `data`, as `minisign -S -H` writes it.
    pub fn sign(&self, data: &[u8]) -> String {
        let digest = Blake2b512::digest(data);
        self.sign_raw(b"ED", &digest)
    }

    /// A legacy (`Ed`) signature over the raw bytes.
    pub fn sign_legacy(&self, data: &[u8]) -> String {
        self.sign_raw(b"Ed", data)
    }

    fn sign_raw(&self, algorithm: &[u8; 2], message: &[u8]) -> String {
        let signature = self.pair.sign(message);
        let mut bin = Vec::with_capacity(74);
        bin.extend_from_slice(algorithm);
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

pub fn keys(primary: &TestKey, backup: Option<&TestKey>) -> TrustedKeys {
    TrustedKeys {
        primary: primary.trusted(),
        backup: backup.map(TestKey::trusted),
    }
}

/// 2026-12-04T00:00:00Z.
pub fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_796_342_400)
}

pub fn policy(current: &str) -> UpdatePolicy {
    UpdatePolicy {
        current: Version::parse(current).unwrap(),
        channel: "stable".into(),
        now: now(),
    }
}

/// Fields of a manifest under test.
#[derive(Clone)]
pub struct Spec {
    pub version: String,
    pub channel: String,
    pub pub_date: String,
    pub expires: String,
    pub url: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

impl Spec {
    pub fn new(url: &str, body: &[u8]) -> Self {
        Self {
            version: "0.2.0".into(),
            channel: "stable".into(),
            pub_date: "2026-12-01T00:00:00Z".into(),
            expires: "2027-01-01T00:00:00Z".into(),
            url: url.into(),
            name: "Navak-0.2.0-win-x64.zip".into(),
            size: body.len() as u64,
            sha256: sha256_hex(body),
        }
    }

    pub fn json(&self) -> Vec<u8> {
        serde_json::json!({
            "format": 1,
            "version": self.version,
            "channel": self.channel,
            "pub_date": self.pub_date,
            "expires": self.expires,
            "notes": "Test release",
            "package": {
                "url": self.url,
                "name": self.name,
                "size": self.size,
                "sha256": self.sha256,
            },
            "files": [
                { "name": "navak.exe", "size": 3, "sha256": sha256_hex(b"exe") },
            ],
        })
        .to_string()
        .into_bytes()
    }
}

/// A manifest signed by `key` and verified against it.
pub fn verified(spec: &Spec) -> VerifiedManifest {
    let key = TestKey::generate();
    let json = spec.json();
    navak_update::verify_manifest(&json, &key.sign(&json), &keys(&key, None), &policy("0.1.0"))
        .unwrap()
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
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
