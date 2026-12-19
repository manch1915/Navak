//! The release secret key: generation, file format, signing.
//!
//! # File format (version 1)
//!
//! Two lines of text, the layout of an unencrypted minisign secret key (`minisign -G -W`):
//!
//! ```text
//! untrusted comment: navak release secret key v1 (minisign, unencrypted)
//! <base64 of 158 bytes>
//! ```
//!
//! The first line carries the format version. The 158 bytes are, in order: `Ed` (signature
//! algorithm), two zero bytes (no key derivation: the key is not encrypted), `B2` (checksum
//! algorithm), 32 bytes of salt and two little-endian `u64` limits (all zero, unused without
//! derivation), the 8-byte key id, the 64-byte Ed25519 secret key (32-byte seed, then the
//! 32-byte public key) and a 32-byte BLAKE2b-256 checksum of `Ed`, the key id and the secret
//! key. Any `untrusted comment:` line is accepted on reading, so a key made by `minisign -W`
//! reads too; a password-protected minisign key is refused.
//!
//! Error messages never quote the key text or any byte of it.

use blake2::digest::consts::U32;
use blake2::{Blake2b, Blake2b512, Digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};

/// First line of a key file written by this tool.
pub(crate) const KEY_FILE_HEADER: &str =
    "untrusted comment: navak release secret key v1 (minisign, unencrypted)";

const SIG_ALG: &[u8; 2] = b"Ed";
const KDF_NONE: &[u8; 2] = &[0, 0];
const CHK_ALG: &[u8; 2] = b"B2";
const KEY_ID_LEN: usize = 8;
const SEED_LEN: usize = 32;
const PUBLIC_LEN: usize = 32;
const CHECKSUM_LEN: usize = 32;
/// Salt (32) and the two limits (8 + 8), unused without key derivation.
const KDF_PARAMS_LEN: usize = 48;
const SECRET_BLOB_LEN: usize =
    2 + 2 + 2 + KDF_PARAMS_LEN + KEY_ID_LEN + SEED_LEN + PUBLIC_LEN + CHECKSUM_LEN;

/// Why a key could not be made or read. The texts are fixed: they never carry key bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyError {
    /// The system random source failed.
    Random,
    /// No base64 line after the comment.
    Missing,
    /// The key line is not base64.
    Encoding,
    /// The decoded key has the wrong length.
    Length,
    /// Not an Ed25519 minisign key, or an unknown checksum algorithm.
    Algorithm,
    /// The key is password-protected.
    Encrypted,
    /// The checksum does not match: the key is damaged.
    Checksum,
    /// The public half does not belong to the secret half.
    Mismatch,
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Random => "the system random source failed",
            Self::Missing => "no key line found (expected a comment line, then a base64 line)",
            Self::Encoding => "the key line is not valid base64",
            Self::Length => "the key has the wrong length",
            Self::Algorithm => "not an Ed25519 minisign secret key",
            Self::Encrypted => {
                "the key is password-protected; this tool reads only unencrypted keys"
            }
            Self::Checksum => "the key checksum does not match: the key is damaged",
            Self::Mismatch => "the public half of the key does not match the secret half",
        })
    }
}

impl std::error::Error for KeyError {}

/// A release secret key.
pub(crate) struct SecretKey {
    pair: Ed25519KeyPair,
    seed: [u8; SEED_LEN],
    key_id: [u8; KEY_ID_LEN],
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretKey")
            .field("key_id", &self.key_id_hex())
            .finish_non_exhaustive()
    }
}

impl SecretKey {
    /// A fresh key from the system random source.
    pub(crate) fn generate() -> Result<Self, KeyError> {
        let rng = SystemRandom::new();
        let mut seed = [0u8; SEED_LEN];
        rng.fill(&mut seed).map_err(|_| KeyError::Random)?;
        let mut key_id = [0u8; KEY_ID_LEN];
        rng.fill(&mut key_id).map_err(|_| KeyError::Random)?;
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| KeyError::Random)?;
        Ok(Self { pair, seed, key_id })
    }

    /// Reads the text of a key file (or of the secret that holds it).
    ///
    /// `untrusted comment:` lines and blank lines are skipped; the first other line is the key.
    pub(crate) fn from_text(text: &str) -> Result<Self, KeyError> {
        let line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
            .ok_or(KeyError::Missing)?;
        let blob = decode_base64(line).ok_or(KeyError::Encoding)?;
        Self::from_blob(&blob)
    }

    fn from_blob(blob: &[u8]) -> Result<Self, KeyError> {
        if blob.len() != SECRET_BLOB_LEN {
            return Err(KeyError::Length);
        }
        let (sig_alg, rest) = blob.split_at(2);
        let (kdf_alg, rest) = rest.split_at(2);
        let (chk_alg, rest) = rest.split_at(2);
        let (_kdf_params, rest) = rest.split_at(KDF_PARAMS_LEN);
        let (key_id, rest) = rest.split_at(KEY_ID_LEN);
        let (seed, rest) = rest.split_at(SEED_LEN);
        let (public, checksum) = rest.split_at(PUBLIC_LEN);
        if sig_alg != SIG_ALG || chk_alg != CHK_ALG {
            return Err(KeyError::Algorithm);
        }
        if kdf_alg != KDF_NONE {
            return Err(KeyError::Encrypted);
        }
        let mut key_id_arr = [0u8; KEY_ID_LEN];
        key_id_arr.copy_from_slice(key_id);
        let mut seed_arr = [0u8; SEED_LEN];
        seed_arr.copy_from_slice(seed);
        if checksum_of(&key_id_arr, seed, public)[..] != checksum[..] {
            return Err(KeyError::Checksum);
        }
        let pair = Ed25519KeyPair::from_seed_and_public_key(seed, public)
            .map_err(|_| KeyError::Mismatch)?;
        Ok(Self {
            pair,
            seed: seed_arr,
            key_id: key_id_arr,
        })
    }

    /// The key file text (see the module documentation).
    pub(crate) fn to_text(&self) -> String {
        let public = self.pair.public_key().as_ref();
        let mut blob = Vec::with_capacity(SECRET_BLOB_LEN);
        blob.extend_from_slice(SIG_ALG);
        blob.extend_from_slice(KDF_NONE);
        blob.extend_from_slice(CHK_ALG);
        blob.extend_from_slice(&[0u8; KDF_PARAMS_LEN]);
        blob.extend_from_slice(&self.key_id);
        blob.extend_from_slice(&self.seed);
        blob.extend_from_slice(public);
        blob.extend_from_slice(&checksum_of(&self.key_id, &self.seed, public));
        format!("{KEY_FILE_HEADER}\n{}\n", encode_base64(&blob))
    }

    /// The public key as the second line of `minisign.pub`: `Ed`, the key id, the key.
    pub(crate) fn public_base64(&self) -> String {
        let mut bin = Vec::with_capacity(2 + KEY_ID_LEN + PUBLIC_LEN);
        bin.extend_from_slice(SIG_ALG);
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(self.pair.public_key().as_ref());
        encode_base64(&bin)
    }

    /// The key id as minisign prints it: the little-endian `u64`, upper-case hex.
    pub(crate) fn key_id_hex(&self) -> String {
        format!("{:016X}", u64::from_le_bytes(self.key_id))
    }

    /// A prehashed (`ED`) minisign signature over `data` whose trusted comment names
    /// `file_name` and the Unix time `timestamp`, as `minisign -S` writes it.
    pub(crate) fn sign(&self, data: &[u8], file_name: &str, timestamp: u64) -> String {
        let digest = Blake2b512::digest(data);
        let signature = self.pair.sign(&digest);
        let mut bin = Vec::with_capacity(2 + KEY_ID_LEN + 64);
        bin.extend_from_slice(b"ED");
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(signature.as_ref());
        let trusted = format!("timestamp:{timestamp}\tfile:{file_name}\thashed");
        let mut global = signature.as_ref().to_vec();
        global.extend_from_slice(trusted.as_bytes());
        let global = self.pair.sign(&global);
        format!(
            "untrusted comment: signature from navak release key {}\n{}\ntrusted comment: {trusted}\n{}\n",
            self.key_id_hex(),
            encode_base64(&bin),
            encode_base64(global.as_ref())
        )
    }
}

fn checksum_of(key_id: &[u8], seed: &[u8], public: &[u8]) -> [u8; CHECKSUM_LEN] {
    let mut hasher = Blake2b::<U32>::new();
    hasher.update(SIG_ALG);
    hasher.update(key_id);
    hasher.update(seed);
    hasher.update(public);
    hasher.finalize().into()
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub(crate) fn encode_base64(data: &[u8]) -> String {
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
                out.push(char::from(BASE64[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64 with padding; `None` for anything else.
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let last = bytes.len() / 4 - 1;
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && index != last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &chunk[..4 - pad] {
            let value = BASE64.iter().position(|&t| t == c)?;
            n = (n << 6) | u32::try_from(value).ok()?;
        }
        n <<= 6 * pad;
        let decoded = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&decoded[..3 - pad]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for len in 0..10 {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let text = encode_base64(&data);
            if len == 0 {
                assert_eq!(decode_base64(&text), None);
            } else {
                assert_eq!(decode_base64(&text), Some(data));
            }
        }
        assert_eq!(decode_base64("ab=c"), None);
        assert_eq!(decode_base64("abc"), None);
        assert_eq!(decode_base64("a!cd"), None);
    }

    #[test]
    fn a_key_survives_its_file_format() {
        let key = SecretKey::generate().unwrap();
        let text = key.to_text();
        assert!(text.starts_with(KEY_FILE_HEADER));
        let again = SecretKey::from_text(&text).unwrap();
        assert_eq!(again.public_base64(), key.public_base64());
        assert_eq!(again.key_id_hex(), key.key_id_hex());
        // The bare base64 line, as a CI secret may hold it, reads as well.
        let line = text.lines().nth(1).unwrap();
        assert!(SecretKey::from_text(line).is_ok());
    }

    #[test]
    fn a_password_protected_key_is_refused() {
        let key = SecretKey::generate().unwrap();
        let mut blob = decode_base64(key.to_text().lines().nth(1).unwrap()).unwrap();
        blob[2..4].copy_from_slice(b"Sc");
        let text = encode_base64(&blob);
        assert_eq!(
            SecretKey::from_text(&text).unwrap_err(),
            KeyError::Encrypted
        );
    }

    #[test]
    fn a_damaged_key_is_refused_by_its_checksum() {
        let key = SecretKey::generate().unwrap();
        let mut blob = decode_base64(key.to_text().lines().nth(1).unwrap()).unwrap();
        blob[60] ^= 1;
        assert_eq!(
            SecretKey::from_text(&encode_base64(&blob)).unwrap_err(),
            KeyError::Checksum
        );
        assert_eq!(
            SecretKey::from_text("untrusted comment: x\n").unwrap_err(),
            KeyError::Missing
        );
        assert_eq!(SecretKey::from_text("AAAA").unwrap_err(), KeyError::Length);
    }
}
