//! Updates for Navak: a signed manifest and a verified package on disk.
//!
//! 1. [`verify_manifest`] checks the minisign signature of `latest.json` against the trusted
//!    keys (primary and backup) before parsing it, then the rules: format, channel, expiry,
//!    a version strictly newer than the running one, safe file names, well-formed hashes.
//! 2. [`Downloader`] fetches the package the [`VerifiedManifest`] names into the updates
//!    folder on the tokio runtime, resuming with HTTP `Range`, bounded by the manifest size
//!    and a hard ceiling, and keeps it only if its size and SHA-256 match.
//!
//! The crate never runs or unpacks anything, and holds no real keys: the application passes
//! its public keys in.

#![warn(missing_docs)]

mod download;
mod manifest;
mod name;
#[cfg(feature = "testing")]
pub mod testing;
mod time;

pub use download::{
    DEFAULT_HARD_MAX_BYTES, DownloadError, DownloadLimits, Downloader, PreparedUpdate, Progress,
    default_updates_dir, http_client_builder, sha256_of, updates_dir,
};
pub use manifest::{
    KeySlot, MANIFEST_FORMAT, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, ManifestError, Package,
    PackageFile, TrustedKey, TrustedKeys, UpdatePolicy, VerifiedManifest, verify_manifest,
    verify_manifest_signature,
};
pub use name::{NameError, check_file_name};
pub use semver::Version;
