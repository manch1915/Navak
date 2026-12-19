//! The signed update manifest (`latest.json`) and the rules a client applies to it.
//!
//! Order matters: the minisign signature is checked over the raw bytes first, and only bytes
//! that carry a valid signature from a trusted key are handed to the JSON parser. After that
//! come the rules: format, channel, expiry, version strictly newer, file names and hashes.

use std::time::SystemTime;

use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::Deserialize;

use crate::name::{NameError, check_file_name};
use crate::time::{parse_utc, unix_seconds};

/// Largest manifest accepted, checked before the signature: it is a short JSON document.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// Largest signature file accepted: a minisign signature is four short lines.
pub const MAX_SIGNATURE_BYTES: usize = 4 * 1024;

/// The only manifest format this crate reads.
pub const MANIFEST_FORMAT: u32 = 1;

/// How far the client clock may run behind a manifest's publication date.
const CLOCK_SKEW_SECONDS: i64 = 24 * 60 * 60;

/// A minisign public key the client trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey(PublicKey);

impl TrustedKey {
    /// Reads a key from its base64 line (the second line of `minisign.pub`).
    ///
    /// # Errors
    /// Returns [`ManifestError::Key`] when the text is not a minisign Ed25519 public key.
    pub fn from_base64(line: &str) -> Result<Self, ManifestError> {
        PublicKey::from_base64(line.trim())
            .map(Self)
            .map_err(|e| ManifestError::Key(e.to_string()))
    }
}

/// The keys an update may be signed with: the primary one and, for a key change, a backup.
///
/// A release signed with the backup key is accepted as is; that is how the publisher moves
/// to the backup key when the primary one is lost or retired. The real keys are passed in by
/// the application; this crate holds none.
#[derive(Debug, Clone)]
pub struct TrustedKeys {
    /// The key releases are normally signed with.
    pub primary: TrustedKey,
    /// The key that takes over from the primary one, if any.
    pub backup: Option<TrustedKey>,
}

/// Which of the trusted keys signed a manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySlot {
    /// The primary key.
    Primary,
    /// The backup key: the publisher has moved to it.
    Backup,
}

/// What the running client is and when it checks.
#[derive(Debug, Clone)]
pub struct UpdatePolicy {
    /// Version of the running application; only a strictly newer one is offered.
    pub current: Version,
    /// Release channel the client follows, for example `stable`.
    pub channel: String,
    /// The moment of the check, compared with the manifest's `expires`.
    pub now: SystemTime,
}

/// The update package the manifest points at.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    /// Where to download it from.
    pub url: String,
    /// File name to store it under in the updates folder (checked, never used as a path).
    pub name: String,
    /// Exact size in bytes.
    pub size: u64,
    /// SHA-256 of the whole file, lowercase hex.
    pub sha256: String,
}

/// One file inside the package, for checking after it is unpacked.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageFile {
    /// Plain file name (checked like the package name).
    pub name: String,
    /// Exact size in bytes.
    pub size: u64,
    /// SHA-256, lowercase hex.
    pub sha256: String,
}

/// A manifest that passed the signature check and every rule.
///
/// It can only be obtained from [`verify_manifest`], so code that takes one knows the package
/// it names comes from a trusted key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedManifest {
    version: Version,
    channel: String,
    pub_date: String,
    expires: String,
    notes: Option<String>,
    package: Package,
    files: Vec<PackageFile>,
    signed_by: KeySlot,
}

impl VerifiedManifest {
    /// The offered version, strictly newer than the running one.
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// The release channel, equal to the client's.
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// Publication time as written in the manifest (`YYYY-MM-DDTHH:MM:SSZ`).
    pub fn pub_date(&self) -> &str {
        &self.pub_date
    }

    /// Expiry time as written in the manifest (`YYYY-MM-DDTHH:MM:SSZ`).
    pub fn expires(&self) -> &str {
        &self.expires
    }

    /// Release notes, if any.
    pub fn notes(&self) -> Option<&str> {
        self.notes.as_deref()
    }

    /// The package to download.
    pub fn package(&self) -> &Package {
        &self.package
    }

    /// The files inside the package.
    pub fn files(&self) -> &[PackageFile] {
        &self.files
    }

    /// Which key signed the manifest.
    pub fn signed_by(&self) -> KeySlot {
        self.signed_by
    }
}

/// Why a manifest was refused.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// A trusted key could not be read.
    #[error("invalid public key: {0}")]
    Key(String),
    /// The manifest is larger than allowed.
    #[error("manifest is too large")]
    TooLarge,
    /// The signature file is malformed.
    #[error(
        "expected a prehashed Ed25519 (ED) .minisig signature. Unsupported or malformed signature format ({0})"
    )]
    SignatureFormat(String),
    /// The signature was made by a key that is neither the primary nor the backup one.
    #[error("manifest is signed by an untrusted key")]
    UntrustedKey,
    /// The signature does not match the manifest bytes (the manifest was altered).
    #[error("manifest signature does not match its contents")]
    BadSignature,
    /// The signed bytes are not a manifest this crate can read.
    #[error("malformed manifest: {0}")]
    Format(String),
    /// The manifest format number is not [`MANIFEST_FORMAT`].
    #[error("unsupported manifest format {0}")]
    UnsupportedFormat(u32),
    /// The manifest is for another release channel.
    #[error("manifest is for channel {found:?}, expected {expected:?}")]
    Channel {
        /// Channel the client follows.
        expected: String,
        /// Channel the manifest names.
        found: String,
    },
    /// The manifest is outside its validity: expired, the clock is well
    /// before its publication, or its dates are out of order.
    #[error("manifest expired at {0}")]
    Expired(String),
    /// A date field is not `YYYY-MM-DDTHH:MM:SSZ`.
    #[error("invalid date {0:?}")]
    Date(String),
    /// The offered version is not strictly newer than the running one.
    #[error("offered version {offered} is not newer than {current}")]
    NotNewer {
        /// Version in the manifest.
        offered: Version,
        /// Running version.
        current: Version,
    },
    /// A file name in the manifest is unsafe.
    #[error("unsafe file name {name:?}: {reason}")]
    FileName {
        /// The refused name.
        name: String,
        /// The rule it broke.
        reason: NameError,
    },
    /// A SHA-256 is not 64 lowercase hex digits, or a size is zero.
    #[error("invalid hash or size for {0:?}")]
    Digest(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    format: u32,
    version: String,
    channel: String,
    pub_date: String,
    expires: String,
    #[serde(default)]
    notes: Option<String>,
    package: Package,
    #[serde(default)]
    files: Vec<PackageFile>,
}

/// Checks the signature of `manifest` (the bytes of `latest.json`) against `keys`, then
/// parses it and applies the rules of `policy`.
///
/// `signature` is the text of `latest.json.minisig`. Legacy (non-prehashed) minisign
/// signatures are refused.
///
/// # Errors
/// Returns the first check that failed; nothing is parsed before the signature is valid.
pub fn verify_manifest(
    manifest: &[u8],
    signature: &str,
    keys: &TrustedKeys,
    policy: &UpdatePolicy,
) -> Result<VerifiedManifest, ManifestError> {
    let signed_by = verify_manifest_signature(manifest, signature, keys)?;
    let raw: RawManifest =
        serde_json::from_slice(manifest).map_err(|e| ManifestError::Format(e.to_string()))?;
    apply_rules(raw, signed_by, policy)
}

/// Verifies the detached release signature over the exact bytes of the manifest.
/// The update client also applies version, channel and expiry rules in [`verify_manifest`].
///
/// # Errors
/// Returns a size, signature format, untrusted key or invalid signature error.
pub fn verify_manifest_signature(
    manifest: &[u8],
    signature: &str,
    keys: &TrustedKeys,
) -> Result<KeySlot, ManifestError> {
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::TooLarge);
    }
    if signature.len() > MAX_SIGNATURE_BYTES {
        return Err(ManifestError::SignatureFormat(
            "signature exceeds the size limit".into(),
        ));
    }
    // minisign-verify 0.3 reads the first four lines and ignores any further records.
    // It checks the packet lengths and algorithm itself. Accept only the complete
    // detached envelope that the release signer emits.
    if !signature.starts_with("untrusted comment: ") || signature.lines().count() != 4 {
        return Err(ManifestError::SignatureFormat(
            "invalid four-line signature envelope".into(),
        ));
    }
    let signature =
        Signature::decode(signature).map_err(|e| ManifestError::SignatureFormat(e.to_string()))?;
    let mut outcome = Err(ManifestError::UntrustedKey);
    let slots = [
        (KeySlot::Primary, Some(&keys.primary)),
        (KeySlot::Backup, keys.backup.as_ref()),
    ];
    for (slot, key) in slots {
        let Some(key) = key else { continue };
        match key.0.verify(manifest, &signature, false) {
            Ok(()) => return Ok(slot),
            // Signed by another key: try the next one.
            Err(minisign_verify::Error::UnexpectedKeyId) => {}
            // The right key, but the bytes do not match: the manifest was altered.
            Err(minisign_verify::Error::InvalidSignature) => {
                outcome = Err(ManifestError::BadSignature)
            }
            Err(e) => return Err(ManifestError::SignatureFormat(e.to_string())),
        }
    }
    outcome
}

fn apply_rules(
    raw: RawManifest,
    signed_by: KeySlot,
    policy: &UpdatePolicy,
) -> Result<VerifiedManifest, ManifestError> {
    if raw.format != MANIFEST_FORMAT {
        return Err(ManifestError::UnsupportedFormat(raw.format));
    }
    if raw.channel != policy.channel {
        return Err(ManifestError::Channel {
            expected: policy.channel.clone(),
            found: raw.channel,
        });
    }
    let published =
        parse_utc(&raw.pub_date).ok_or_else(|| ManifestError::Date(raw.pub_date.clone()))?;
    let expires =
        parse_utc(&raw.expires).ok_or_else(|| ManifestError::Date(raw.expires.clone()))?;
    let now = unix_seconds(policy.now);
    // A clock set back well before publication would otherwise revive an
    // expired release; a day of skew between the two clocks is tolerated.
    if expires <= published || now >= expires || now.saturating_add(CLOCK_SKEW_SECONDS) < published
    {
        return Err(ManifestError::Expired(raw.expires));
    }
    let version =
        Version::parse(&raw.version).map_err(|e| ManifestError::Format(format!("version: {e}")))?;
    // Release precedence: build metadata alone does not make a release newer.
    if version.cmp_precedence(&policy.current) != std::cmp::Ordering::Greater {
        return Err(ManifestError::NotNewer {
            offered: version,
            current: policy.current.clone(),
        });
    }
    check_entry(&raw.package.name, raw.package.size, &raw.package.sha256)?;
    for file in &raw.files {
        check_entry(&file.name, file.size, &file.sha256)?;
    }
    Ok(VerifiedManifest {
        version,
        channel: raw.channel,
        pub_date: raw.pub_date,
        expires: raw.expires,
        notes: raw.notes,
        package: raw.package,
        files: raw.files,
        signed_by,
    })
}

fn check_entry(name: &str, size: u64, sha256: &str) -> Result<(), ManifestError> {
    check_file_name(name).map_err(|reason| ManifestError::FileName {
        name: name.to_owned(),
        reason,
    })?;
    let hex_ok = sha256.len() == 64
        && sha256
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    if size == 0 || !hex_ok {
        return Err(ManifestError::Digest(name.to_owned()));
    }
    Ok(())
}
