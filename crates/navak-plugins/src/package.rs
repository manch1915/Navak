//! The `.navakplugin` package: a signed envelope around a flat list of files.
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! "NAVAKPLG"            8 bytes, MAGIC
//! format                u8, PACKAGE_FORMAT
//! signature length      u16
//! signature             minisign signature text (prehashed Ed25519) over the payload
//! payload               everything after the signature, to the end of the file:
//!   entry count         u32
//!   per entry:          path length u16, path (UTF-8, `/` separators), size u64, bytes
//! ```
//!
//! The format has regular files only: no folders, links, modes or times, so nothing in a
//! package can point outside the plugin folder. The signature is checked over the raw
//! payload bytes before any entry is decoded; a package from an unknown publisher or with a
//! bad signature never gets further than the header. Compression is left out on purpose:
//! decoding stays a bounded copy, with no decompression bomb to guard against.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::manifest::{MANIFEST_FILE, Manifest, ManifestError, WASM_FILE, parse_manifest};
use crate::paths::{check_relative_path, fold_key};
use crate::publishers::{PublisherId, SignatureCheck, TrustedPublishers};

/// The first bytes of every package.
pub const MAGIC: &[u8; 8] = b"NAVAKPLG";
/// The only package format this crate reads.
pub const PACKAGE_FORMAT: u8 = 1;
/// Largest signature accepted: a minisign signature is four short lines.
const MAX_SIGNATURE_BYTES: usize = 4 * 1024;
/// A source component has a distinct header from a core module and native code.
const COMPONENT_HEADER: &[u8; 8] = b"\0asm\x0d\0\x01\0";

/// Size and count limits of a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageLimits {
    /// Largest package file, header included.
    pub max_package_bytes: u64,
    /// Most files.
    pub max_files: usize,
    /// Largest single file.
    pub max_file_bytes: u64,
    /// Largest sum of file sizes.
    pub max_total_bytes: u64,
}

impl Default for PackageLimits {
    fn default() -> Self {
        Self {
            max_package_bytes: 48 * 1024 * 1024,
            max_files: 256,
            max_file_bytes: 32 * 1024 * 1024,
            max_total_bytes: 48 * 1024 * 1024,
        }
    }
}

/// One file of a package.
#[derive(Clone, PartialEq, Eq)]
pub struct PackageEntry {
    /// Checked relative path with `/` separators.
    pub path: String,
    /// The contents.
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for PackageEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageEntry")
            .field("path", &self.path)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// A package whose signature, contents and manifest passed every check.
/// [`crate::install_files`] writes these same bytes to disk.
///
/// ```compile_fail,E0616
/// fn clear_file(package: &mut navak_plugins::VerifiedPackage) {
///     package.entries[0].bytes.clear();
/// }
/// ```
#[derive(Debug, Clone)]
pub struct VerifiedPackage {
    publisher: PublisherId,
    signing_key: String,
    manifest: Manifest,
    entries: Vec<PackageEntry>,
    wasm_sha256: String,
}

impl VerifiedPackage {
    pub(crate) fn signing_key(&self) -> &str {
        &self.signing_key
    }

    /// The publisher whose key signed the package and whose ID appears in the manifest.
    pub fn publisher(&self) -> &PublisherId {
        &self.publisher
    }

    /// The parsed manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Every signed file, including `plugin.toml` and `plugin.wasm`.
    ///
    /// ```compile_fail,E0596
    /// fn clear_file(package: &mut navak_plugins::VerifiedPackage) {
    ///     package.entries()[0].bytes.clear();
    /// }
    /// ```
    pub fn entries(&self) -> &[PackageEntry] {
        &self.entries
    }

    /// Lowercase hex SHA-256 of `plugin.wasm`, the key of a compiled-code cache.
    pub fn wasm_sha256(&self) -> &str {
        &self.wasm_sha256
    }
}

/// Why a package was refused.
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    /// Reading the package file failed.
    #[error("reading the package: {0}")]
    Io(#[from] std::io::Error),
    /// Past [`PackageLimits::max_package_bytes`].
    #[error("package is larger than {0} bytes")]
    TooLarge(u64),
    /// Not a package, or a format this crate does not read, or a truncated header.
    #[error("not a Navak plugin package: {0}")]
    Format(String),
    /// The signature text cannot be read, or uses a refused (legacy) form.
    #[error("package signature cannot be read: {0}")]
    SignatureFormat(String),
    /// None of the trusted publishers' keys made the signature.
    #[error("package is signed by an unknown publisher")]
    UnknownPublisher,
    /// A trusted key made the signature, but not over these bytes: the package was altered.
    #[error("package signature does not match its contents")]
    BadSignature,
    /// The payload is malformed (counts or sizes that do not add up, trailing bytes).
    #[error("package contents are malformed: {0}")]
    Payload(String),
    /// A path could leave the plugin folder, or collides with another one.
    #[error("unsafe path {path:?} in package: {reason}")]
    UnsafePath {
        /// The path as written.
        path: String,
        /// Why.
        reason: &'static str,
    },
    /// A count or size limit was exceeded.
    #[error("package limit exceeded: {0}")]
    Limit(String),
    /// `plugin.toml` or `plugin.wasm` is missing, or `plugin.wasm` is not WebAssembly.
    #[error("package is missing {0}")]
    Missing(&'static str),
    /// `plugin.toml` was refused.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// The manifest names a different publisher than the one whose key signed the package.
    #[error("manifest names publisher {named}, but the package is signed by {signer}")]
    PublisherMismatch {
        /// `publisher` in the manifest.
        named: PublisherId,
        /// The publisher whose key signed it.
        signer: PublisherId,
    },
}

/// Reads and verifies a package file. The size is checked before reading.
///
/// # Errors
/// See [`verify_package`]; [`PackageError::Io`] when the file cannot be read.
pub fn read_package_file(
    path: &Path,
    publishers: &TrustedPublishers,
    limits: &PackageLimits,
) -> Result<VerifiedPackage, PackageError> {
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len > limits.max_package_bytes {
        return Err(PackageError::TooLarge(limits.max_package_bytes));
    }
    let mut bytes = Vec::new();
    // The file may grow between the size check and the read.
    file.take(limits.max_package_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    verify_package(&bytes, publishers, limits)
}

/// Verifies a package held in memory: header, then signature, then contents, then manifest.
///
/// # Errors
/// The first check that failed. [`PackageError::UnknownPublisher`] and
/// [`PackageError::BadSignature`] come before any entry is decoded.
pub fn verify_package(
    bytes: &[u8],
    publishers: &TrustedPublishers,
    limits: &PackageLimits,
) -> Result<VerifiedPackage, PackageError> {
    if bytes.len() as u64 > limits.max_package_bytes {
        return Err(PackageError::TooLarge(limits.max_package_bytes));
    }
    let (signature, payload) = split_envelope(bytes)?;
    let publisher = match publishers.check(payload, signature) {
        SignatureCheck::Valid(id) => id,
        SignatureCheck::UnknownKey => return Err(PackageError::UnknownPublisher),
        SignatureCheck::Invalid => return Err(PackageError::BadSignature),
        SignatureCheck::Malformed(e) => return Err(PackageError::SignatureFormat(e)),
    };
    let entries = decode_payload(payload, limits)?;
    let manifest_bytes =
        find(&entries, MANIFEST_FILE).ok_or(PackageError::Missing(MANIFEST_FILE))?;
    let wasm = find(&entries, WASM_FILE).ok_or(PackageError::Missing(WASM_FILE))?;
    if !wasm.starts_with(COMPONENT_HEADER) {
        return Err(PackageError::Missing(
            "a WebAssembly component in plugin.wasm",
        ));
    }
    let wasm_sha256 = wasm_sha256(wasm);
    let manifest = parse_manifest(manifest_bytes)?;
    if manifest.publisher != publisher {
        return Err(PackageError::PublisherMismatch {
            named: manifest.publisher,
            signer: publisher,
        });
    }
    let signing_key = publishers
        .key_line(&publisher)
        .ok_or(PackageError::UnknownPublisher)?
        .to_owned();
    Ok(VerifiedPackage {
        publisher,
        signing_key,
        manifest,
        entries,
        wasm_sha256,
    })
}

fn find<'a>(entries: &'a [PackageEntry], path: &str) -> Option<&'a [u8]> {
    entries
        .iter()
        .find(|e| e.path == path)
        .map(|e| e.bytes.as_slice())
}

/// Splits the header off: returns the signature text and the payload.
fn split_envelope(bytes: &[u8]) -> Result<(&str, &[u8]), PackageError> {
    let mut r = Reader { rest: bytes };
    let magic = r.take(MAGIC.len()).map_err(|_| format_error("too short"))?;
    // Legacy envelopes sign the same raw payload with the same version and key checks.
    if magic != MAGIC && magic != b"SKIFFPLG" {
        return Err(format_error("wrong magic"));
    }
    let format = r.take(1).map_err(|_| format_error("too short"))?[0];
    if format != PACKAGE_FORMAT {
        return Err(format_error(&format!(
            "package format {format} is not supported"
        )));
    }
    let sig_len = usize::from(r.u16().map_err(|_| format_error("too short"))?);
    if sig_len > MAX_SIGNATURE_BYTES {
        return Err(format_error("signature too long"));
    }
    let signature = r
        .take(sig_len)
        .map_err(|_| format_error("truncated signature"))?;
    let signature = std::str::from_utf8(signature)
        .map_err(|_| PackageError::SignatureFormat("not UTF-8".into()))?;
    Ok((signature, r.rest))
}

fn format_error(reason: &str) -> PackageError {
    PackageError::Format(reason.to_owned())
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], PackageError> {
        if self.rest.len() < n {
            return Err(PackageError::Payload("truncated".into()));
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn u16(&mut self) -> Result<u16, PackageError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, PackageError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, PackageError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
}

fn decode_payload(
    payload: &[u8],
    limits: &PackageLimits,
) -> Result<Vec<PackageEntry>, PackageError> {
    let mut r = Reader { rest: payload };
    let count = r.u32()? as usize;
    if count > limits.max_files {
        return Err(PackageError::Limit(format!(
            "{count} files, at most {} allowed",
            limits.max_files
        )));
    }
    let mut entries = Vec::with_capacity(count);
    // Folded path -> whether it is a file; folders are the prefixes of file paths.
    let mut seen: HashMap<String, bool> = HashMap::new();
    let mut total: u64 = 0;
    for _ in 0..count {
        let path_len = usize::from(r.u16()?);
        let path = std::str::from_utf8(r.take(path_len)?)
            .map_err(|_| PackageError::Payload("path is not UTF-8".into()))?
            .to_owned();
        let parts = check_relative_path(&path).map_err(|reason| PackageError::UnsafePath {
            path: path.clone(),
            reason,
        })?;
        let size = r.u64()?;
        if size > limits.max_file_bytes {
            return Err(PackageError::Limit(format!("{path} is too large")));
        }
        total = total.saturating_add(size);
        if total > limits.max_total_bytes {
            return Err(PackageError::Limit("files are too large in total".into()));
        }
        let size = usize::try_from(size).map_err(|_| PackageError::Payload("size".into()))?;
        let bytes = r.take(size)?.to_vec();
        register(&mut seen, &path, &parts)?;
        entries.push(PackageEntry { path, bytes });
    }
    if !r.rest.is_empty() {
        return Err(PackageError::Payload("bytes after the last file".into()));
    }
    Ok(entries)
}

/// Refuses a path that differs from another only in case, or that goes through a file (`a`
/// and `a/b`), either way round.
fn register(
    seen: &mut HashMap<String, bool>,
    path: &str,
    parts: &[&str],
) -> Result<(), PackageError> {
    let unsafe_path = |reason| PackageError::UnsafePath {
        path: path.to_owned(),
        reason,
    };
    let mut prefix = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            prefix.push('/');
        }
        prefix.push_str(&fold_key(part));
        let is_file = i + 1 == parts.len();
        match seen.get(&prefix) {
            Some(true) if is_file => {
                return Err(unsafe_path("duplicate path (names differ only in case)"));
            }
            Some(true) => return Err(unsafe_path("path goes through a file")),
            Some(false) if is_file => return Err(unsafe_path("file has the name of a folder")),
            _ => {}
        }
        seen.insert(prefix.clone(), is_file);
    }
    Ok(())
}

/// Encodes files as a payload, in the given order. For packaging tools and tests; it checks
/// nothing, so a tool should run [`verify_package`] on what it built.
///
/// # Errors
/// [`PackageError::Payload`] when a path is longer than 65 535 bytes or there are more than
/// `u32::MAX` files.
pub fn encode_payload(files: &[(&str, &[u8])]) -> Result<Vec<u8>, PackageError> {
    let count =
        u32::try_from(files.len()).map_err(|_| PackageError::Payload("too many files".into()))?;
    let mut out = Vec::new();
    out.extend_from_slice(&count.to_le_bytes());
    for (path, bytes) in files {
        let len =
            u16::try_from(path.len()).map_err(|_| PackageError::Payload("path too long".into()))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    Ok(out)
}

/// Wraps a payload and its minisign signature (`minisign -S -E` over the payload file) into a
/// package.
///
/// # Errors
/// [`PackageError::Format`] when the signature is longer than the format allows.
pub fn seal(payload: &[u8], signature: &str) -> Result<Vec<u8>, PackageError> {
    if signature.len() > MAX_SIGNATURE_BYTES {
        return Err(format_error("signature too long"));
    }
    let len = u16::try_from(signature.len()).map_err(|_| format_error("signature too long"))?;
    let mut out = Vec::with_capacity(MAGIC.len() + 3 + signature.len() + payload.len());
    out.extend_from_slice(MAGIC);
    out.push(PACKAGE_FORMAT);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(signature.as_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

pub(crate) fn wasm_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::publishers::TrustedPublisher;
    use navak_update::testing::TestKey;

    pub(crate) const WASM: &[u8] = b"\0asm\x0d\0\x01\0fake component";

    pub(crate) fn manifest_for(publisher: &str) -> String {
        format!(
            "format = 1\nid = \"hello\"\nname = \"Hello\"\nversion = \"0.1.0\"\n\
             publisher = \"{publisher}\"\napi = \"0.1.0\"\n\n\
             [[commands]]\nid = \"greet\"\ntitle = \"Say hello\"\n\n\
             [[panels]]\nid = \"main\"\ntitle = \"Hello\"\n\n\
             [[tool_cards]]\ntool = \"Bash\"\n"
        )
    }

    pub(crate) fn trusted(id: &str, key: &TestKey) -> TrustedPublishers {
        TrustedPublishers::from_entries(&[TrustedPublisher {
            id: PublisherId::new(id).unwrap(),
            public_key: key.public_base64(),
        }])
        .unwrap()
    }

    pub(crate) fn build(key: &TestKey, files: &[(&str, &[u8])]) -> Vec<u8> {
        let payload = encode_payload(files).unwrap();
        seal(&payload, &key.sign(&payload)).unwrap()
    }

    pub(crate) fn good_package(key: &TestKey) -> Vec<u8> {
        let manifest = manifest_for("acme");
        build(
            key,
            &[
                (MANIFEST_FILE, manifest.as_bytes()),
                (WASM_FILE, WASM),
                ("assets/icon.svg", b"<svg/>"),
            ],
        )
    }

    fn verify(
        bytes: &[u8],
        publishers: &TrustedPublishers,
    ) -> Result<VerifiedPackage, PackageError> {
        verify_package(bytes, publishers, &PackageLimits::default())
    }

    #[test]
    fn a_signed_package_from_a_trusted_publisher_verifies() {
        let key = TestKey::generate().unwrap();
        let pkg = verify(&good_package(&key), &trusted("acme", &key)).unwrap();
        assert_eq!(pkg.publisher().as_str(), "acme");
        assert_eq!(pkg.manifest().id, "hello");
        assert_eq!(pkg.entries().len(), 3);
        assert_eq!(pkg.wasm_sha256(), format!("{:x}", Sha256::digest(WASM)));
        assert_eq!(pkg.wasm_sha256().len(), 64);
    }

    #[test]
    #[ignore = "requires the built wasm32-wasip2 Hello example in NAVAK_HELLO_WASM"]
    fn signed_hello_example_installs() {
        const MANIFEST: &[u8] = include_bytes!("../../../examples/plugins/hello/plugin.toml");
        let path = std::env::var_os("NAVAK_HELLO_WASM").expect("set NAVAK_HELLO_WASM");
        let wasm = std::fs::read(path).expect("read the built Hello component");
        assert!(
            wasm.starts_with(b"\0asm\x0d\0\x01\0"),
            "expected a WebAssembly component"
        );

        let key = TestKey::generate().unwrap();
        let signed = build(&key, &[(MANIFEST_FILE, MANIFEST), (WASM_FILE, &wasm)]);
        let package = verify(&signed, &trusted("navak-example", &key)).unwrap();
        assert!(package.manifest().has_panel("greeting"));
        assert!(package.manifest().permissions.is_empty());

        let root = tempfile::tempdir().unwrap();
        let installed = crate::install_files(&package, root.path()).unwrap();
        assert_eq!(installed, root.path().join("hello"));
        assert_eq!(
            std::fs::read(installed.join(MANIFEST_FILE)).unwrap(),
            MANIFEST
        );
        assert!(std::fs::read(installed.join(WASM_FILE)).unwrap() == wasm);
    }

    #[test]
    fn a_package_from_an_unknown_publisher_is_refused_before_unpacking() {
        let key = TestKey::generate().unwrap();
        let stranger = TestKey::generate().unwrap();
        // The payload is garbage: had it been decoded, the error would be a payload error.
        let payload = b"\xff\xff\xff\xffnot a payload";
        let bytes = seal(payload, &stranger.sign(payload)).unwrap();
        assert!(matches!(
            verify(&bytes, &trusted("acme", &key)),
            Err(PackageError::UnknownPublisher)
        ));
        assert!(matches!(
            verify(&good_package(&stranger), &trusted("acme", &key)),
            Err(PackageError::UnknownPublisher)
        ));
        // Nobody trusted at all.
        assert!(matches!(
            verify(&good_package(&key), &TrustedPublishers::new()),
            Err(PackageError::UnknownPublisher)
        ));
    }

    #[test]
    fn a_package_with_a_wrong_signature_is_refused_before_unpacking() {
        let key = TestKey::generate().unwrap();
        let publishers = trusted("acme", &key);
        // Signed over other bytes, with a payload that would not decode.
        let payload = b"\xff\xff\xff\xffnot a payload";
        let bytes = seal(payload, &key.sign(b"something else")).unwrap();
        assert!(matches!(
            verify(&bytes, &publishers),
            Err(PackageError::BadSignature)
        ));
        // One byte of plugin.wasm changed after signing.
        let mut bytes = good_package(&key);
        let at = bytes.windows(4).rposition(|w| w == b"fake").unwrap();
        bytes[at] ^= 1;
        assert!(matches!(
            verify(&bytes, &publishers),
            Err(PackageError::BadSignature)
        ));
        // No signature.
        let payload = encode_payload(&[(WASM_FILE, WASM)]).unwrap();
        let bytes = seal(&payload, "").unwrap();
        assert!(matches!(
            verify(&bytes, &publishers),
            Err(PackageError::SignatureFormat(_))
        ));
    }

    #[test]
    fn the_manifest_must_name_the_signer() {
        let key = TestKey::generate().unwrap();
        let manifest = manifest_for("other");
        let bytes = build(
            &key,
            &[(MANIFEST_FILE, manifest.as_bytes()), (WASM_FILE, WASM)],
        );
        assert!(matches!(
            verify(&bytes, &trusted("acme", &key)),
            Err(PackageError::PublisherMismatch { .. })
        ));
    }

    #[test]
    fn required_files_must_be_there() {
        let key = TestKey::generate().unwrap();
        let publishers = trusted("acme", &key);
        let manifest = manifest_for("acme");
        let no_wasm = build(&key, &[(MANIFEST_FILE, manifest.as_bytes())]);
        assert!(matches!(
            verify(&no_wasm, &publishers),
            Err(PackageError::Missing(_))
        ));
        let no_manifest = build(&key, &[(WASM_FILE, WASM)]);
        assert!(matches!(
            verify(&no_manifest, &publishers),
            Err(PackageError::Missing(_))
        ));
        for invalid in [b"MZ\x90".as_slice(), b"\0asm", b"\0asm\x01\0\0\0"] {
            let not_component = build(
                &key,
                &[(MANIFEST_FILE, manifest.as_bytes()), (WASM_FILE, invalid)],
            );
            assert!(matches!(
                verify(&not_component, &publishers),
                Err(PackageError::Missing(_))
            ));
        }
        let bad_manifest = build(&key, &[(MANIFEST_FILE, b"format = 9"), (WASM_FILE, WASM)]);
        assert!(matches!(
            verify(&bad_manifest, &publishers),
            Err(PackageError::Manifest(_))
        ));
    }

    #[test]
    fn unsafe_paths_are_refused() {
        let key = TestKey::generate().unwrap();
        let publishers = trusted("acme", &key);
        let manifest = manifest_for("acme");
        for bad in [
            "../evil.dll",
            "a/../../evil",
            "C:/Windows/evil",
            "/abs",
            "a\\b",
            "nul",
            "Plugin.WASM",
            "plugin.wasm/x",
        ] {
            let bytes = build(
                &key,
                &[
                    (MANIFEST_FILE, manifest.as_bytes()),
                    (WASM_FILE, WASM),
                    (bad, b"x"),
                ],
            );
            assert!(
                matches!(
                    verify(&bytes, &publishers),
                    Err(PackageError::UnsafePath { .. })
                ),
                "{bad} passed"
            );
        }
        // A file named like a folder used before it.
        let bytes = build(
            &key,
            &[
                ("assets/icon.svg", b"x"),
                ("assets", b"x"),
                (MANIFEST_FILE, manifest.as_bytes()),
                (WASM_FILE, WASM),
            ],
        );
        assert!(matches!(
            verify(&bytes, &publishers),
            Err(PackageError::UnsafePath { .. })
        ));
    }

    #[test]
    fn limits_are_enforced() {
        let key = TestKey::generate().unwrap();
        let publishers = trusted("acme", &key);
        let manifest = manifest_for("acme");
        let bytes = good_package(&key);
        let small = PackageLimits {
            max_package_bytes: 10,
            ..PackageLimits::default()
        };
        assert!(matches!(
            verify_package(&bytes, &publishers, &small),
            Err(PackageError::TooLarge(10))
        ));
        let few = PackageLimits {
            max_files: 2,
            ..PackageLimits::default()
        };
        assert!(matches!(
            verify_package(&bytes, &publishers, &few),
            Err(PackageError::Limit(_))
        ));
        let tiny_file = PackageLimits {
            max_file_bytes: 8,
            ..PackageLimits::default()
        };
        assert!(matches!(
            verify_package(&bytes, &publishers, &tiny_file),
            Err(PackageError::Limit(_))
        ));
        let tiny_total = PackageLimits {
            max_total_bytes: manifest.len() as u64 + 4,
            ..PackageLimits::default()
        };
        assert!(matches!(
            verify_package(&bytes, &publishers, &tiny_total),
            Err(PackageError::Limit(_))
        ));
    }

    #[test]
    fn malformed_envelopes_and_payloads_are_refused() {
        let key = TestKey::generate().unwrap();
        let publishers = trusted("acme", &key);
        for bytes in [
            &b""[..],
            b"NAVAKPL",
            b"NOTAPKG!\x01\0\0",
            b"NAVAKPLG\x02\0\0",
            b"NAVAKPLG\x01\xff",
        ] {
            assert!(matches!(
                verify(bytes, &publishers),
                Err(PackageError::Format(_))
            ));
        }
        // A size that claims more than there is, signed: refused as a payload error.
        let mut payload = encode_payload(&[(WASM_FILE, WASM)]).unwrap();
        payload.truncate(payload.len() - 1);
        let bytes = seal(&payload, &key.sign(&payload)).unwrap();
        assert!(matches!(
            verify(&bytes, &publishers),
            Err(PackageError::Payload(_))
        ));
        // Trailing bytes.
        let mut payload = encode_payload(&[(WASM_FILE, WASM)]).unwrap();
        payload.push(0);
        let bytes = seal(&payload, &key.sign(&payload)).unwrap();
        assert!(matches!(
            verify(&bytes, &publishers),
            Err(PackageError::Payload(_))
        ));
    }

    #[test]
    fn a_package_file_is_read_with_its_size_checked() {
        let key = TestKey::generate().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hello.navakplugin");
        std::fs::write(&path, good_package(&key)).unwrap();
        let pkg =
            read_package_file(&path, &trusted("acme", &key), &PackageLimits::default()).unwrap();
        assert_eq!(pkg.manifest().id, "hello");
        let small = PackageLimits {
            max_package_bytes: 16,
            ..PackageLimits::default()
        };
        assert!(matches!(
            read_package_file(&path, &trusted("acme", &key), &small),
            Err(PackageError::TooLarge(16))
        ));
    }
}
