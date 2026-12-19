//! Background download of the package a verified manifest names.
//!
//! The file is written to `<name>.part` in the updates folder, resumed with an HTTP `Range`
//! request after a break, checked for size and SHA-256 and only then renamed to `<name>`.
//! Nothing is run or unpacked here: the result is a verified file on disk.

use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use sha2::{Digest, Sha256};
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::manifest::VerifiedManifest;
use crate::name::{NameError, PARTIAL_SUFFIX, check_file_name};

/// Default ceiling for any package, whatever the manifest says: 512 MiB.
pub const DEFAULT_HARD_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Name of the updates folder inside the data folder.
const UPDATES_DIR: &str = "updates";

/// Read buffer for hashing a finished file.
const HASH_BUFFER: usize = 64 * 1024;

/// Limits and retry rules of a [`Downloader`].
#[derive(Debug, Clone)]
pub struct DownloadLimits {
    /// Ceiling on the package size, checked before any request and while receiving.
    pub hard_max_bytes: u64,
    /// Refuse plain `http://` URLs, redirects included.
    pub require_https: bool,
    /// How many times one [`Downloader::prepare`] call tries (at least once).
    pub attempts: u32,
    /// Pause between tries.
    pub retry_delay: Duration,
}

impl Default for DownloadLimits {
    fn default() -> Self {
        Self {
            hard_max_bytes: DEFAULT_HARD_MAX_BYTES,
            require_https: true,
            attempts: 4,
            retry_delay: Duration::from_secs(5),
        }
    }
}

/// How far a download has got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    /// Bytes on disk so far.
    pub downloaded: u64,
    /// Size the manifest promises.
    pub total: u64,
}

/// A downloaded and verified package, ready to be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedUpdate {
    /// Full path of the verified file.
    pub path: PathBuf,
    /// Version the package installs.
    pub version: semver::Version,
    /// Its size in bytes.
    pub size: u64,
    /// Its SHA-256, lowercase hex.
    pub sha256: String,
}

/// Why a download failed.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// The updates folder could not be determined from the environment.
    #[error("cannot locate the updates folder: {0}")]
    Location(String),
    /// The HTTP client could not be built.
    #[error("cannot build the HTTP client: {0}")]
    Client(String),
    /// The package name is unsafe (the manifest check should have caught it).
    #[error("unsafe package name: {0}")]
    Name(#[from] NameError),
    /// The URL is malformed or not `https://` while HTTPS is required.
    #[error("refused package URL: {0}")]
    Url(String),
    /// The manifest promises more bytes than the hard ceiling allows.
    #[error("package of {size} bytes is over the {limit} byte limit")]
    TooLarge {
        /// Size from the manifest.
        size: u64,
        /// Hard ceiling.
        limit: u64,
    },
    /// The server sent, or announced, more bytes than the manifest promises.
    #[error("server sent more than the expected {expected} bytes")]
    SizeExceeded {
        /// Size from the manifest.
        expected: u64,
    },
    /// The connection or the server failed; the partial file is kept for the next try.
    #[error("network error: {0}")]
    Network(String),
    /// The server answered with an unexpected status.
    #[error("server answered {0}")]
    Status(u16),
    /// The manifest exceeds [`crate::MAX_MANIFEST_BYTES`].
    #[error("the manifest is larger than allowed")]
    ManifestTooLarge,
    /// The signature exceeds [`crate::MAX_SIGNATURE_BYTES`].
    #[error("signature exceeds the limit for a prehashed Ed25519 (ED) .minisig file")]
    SignatureTooLarge,
    /// The server answered a range request with a different range; the partial file was dropped.
    #[error("server returned a range that does not continue the partial file")]
    RangeMismatch,
    /// The body ended before the expected size; the partial file is kept.
    #[error("download stopped at {received} of {expected} bytes")]
    Incomplete {
        /// Bytes on disk.
        received: u64,
        /// Size from the manifest.
        expected: u64,
    },
    /// The file does not hash to the manifest's SHA-256; it was deleted.
    #[error("package hash mismatch: expected {expected}, got {actual}; file deleted")]
    HashMismatch {
        /// SHA-256 from the manifest.
        expected: String,
        /// SHA-256 of what was received.
        actual: String,
    },
    /// Reading or writing the updates folder failed.
    #[error("updates folder I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl DownloadError {
    /// Whether another try may succeed (a break, a busy server, a confused range).
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network(_) | Self::Incomplete { .. } | Self::RangeMismatch => true,
            Self::Status(code) => *code == 408 || *code == 429 || *code >= 500,
            _ => false,
        }
    }
}

/// The default updates folder: `%LOCALAPPDATA%\Navak\updates`, or `<NAVAK_HOME>\data\updates`.
///
/// # Errors
/// Returns [`DownloadError::Location`] when the profile variables are missing.
pub fn default_updates_dir() -> Result<PathBuf, DownloadError> {
    let paths =
        navak_core::paths::Paths::from_env().map_err(|e| DownloadError::Location(e.to_string()))?;
    Ok(updates_dir(&paths))
}

/// The updates folder for already resolved Navak directories.
pub fn updates_dir(paths: &navak_core::paths::Paths) -> PathBuf {
    paths.data_dir().join(UPDATES_DIR)
}

/// Downloads update packages into one folder.
#[derive(Debug, Clone)]
pub struct Downloader {
    client: reqwest::Client,
    dir: PathBuf,
    limits: DownloadLimits,
}

impl Downloader {
    /// A downloader with an HTTPS client (rustls with the `ring` provider, certificates checked
    /// by the Windows certificate store) and the given limits.
    ///
    /// # Errors
    /// Returns [`DownloadError::Client`] when the HTTP client cannot be built.
    pub fn new(dir: PathBuf, limits: DownloadLimits) -> Result<Self, DownloadError> {
        let client = http_client_builder(&limits)
            .build()
            .map_err(|e| DownloadError::Client(e.to_string()))?;
        Ok(Self {
            client,
            dir,
            limits,
        })
    }

    /// A downloader around a client configured elsewhere (tests, proxies). The limits'
    /// HTTPS rule is applied to the builder here, so a supplied client cannot follow a
    /// redirect to plain HTTP either.
    ///
    /// # Errors
    /// Returns [`DownloadError::Client`] when the HTTP client cannot be built.
    pub fn with_client_builder(
        builder: reqwest::ClientBuilder,
        dir: PathBuf,
        limits: DownloadLimits,
    ) -> Result<Self, DownloadError> {
        ensure_crypto_provider();
        let client = builder
            .https_only(limits.require_https)
            .build()
            .map_err(|e| DownloadError::Client(e.to_string()))?;
        Ok(Self {
            client,
            dir,
            limits,
        })
    }

    /// The folder packages are written to.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Reads the manifest at `url` and its signature at `url` + `.minisig`, under the same
    /// HTTPS rule as packages, stopping at [`crate::MAX_MANIFEST_BYTES`] and
    /// [`crate::MAX_SIGNATURE_BYTES`]. Nothing is parsed: the bytes go to
    /// [`crate::verify_manifest`].
    ///
    /// # Errors
    /// [`DownloadError::Url`] for a refused address, [`DownloadError::Network`] or
    /// [`DownloadError::Status`] when the server fails, [`DownloadError::ManifestTooLarge`]
    /// or [`DownloadError::SignatureTooLarge`] when the respective size limit is exceeded.
    pub async fn fetch_manifest(&self, url: &str) -> Result<(Vec<u8>, String), DownloadError> {
        let manifest_url = self.checked_url(url)?;
        let signature_url = self.checked_url(&format!("{url}.minisig"))?;
        let manifest = self
            .fetch_small(manifest_url, crate::MAX_MANIFEST_BYTES)
            .await?;
        let signature = self
            .fetch_small(signature_url, crate::MAX_SIGNATURE_BYTES)
            .await
            .map_err(|error| match error {
                DownloadError::ManifestTooLarge => DownloadError::SignatureTooLarge,
                other => other,
            })?;
        // The unsigned comment may use a local encoding. The parser checks the
        // encoded signature records and authenticates the trusted comment.
        Ok((manifest, String::from_utf8_lossy(&signature).into_owned()))
    }

    fn checked_url(&self, url: &str) -> Result<reqwest::Url, DownloadError> {
        let parsed = reqwest::Url::parse(url).map_err(|e| DownloadError::Url(e.to_string()))?;
        let scheme_ok = match parsed.scheme() {
            "https" => true,
            "http" => !self.limits.require_https,
            _ => false,
        };
        if scheme_ok {
            Ok(parsed)
        } else {
            Err(DownloadError::Url(format!(
                "scheme {:?} not allowed",
                parsed.scheme()
            )))
        }
    }

    async fn fetch_small(&self, url: reqwest::Url, limit: usize) -> Result<Vec<u8>, DownloadError> {
        let mut response = self.client.get(url).send().await.map_err(network)?;
        let status = response.status();
        if status != StatusCode::OK {
            return Err(DownloadError::Status(status.as_u16()));
        }
        let announced = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if announced.is_some_and(|len| len > limit as u64) {
            return Err(DownloadError::ManifestTooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if body.len().saturating_add(chunk.len()) > limit {
                return Err(DownloadError::ManifestTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Starts [`prepare`](Self::prepare) on the tokio runtime and returns at once.
    ///
    /// The receiver reports progress; the handle resolves when the file is ready or the
    /// download failed. Must be called from inside a tokio runtime.
    pub fn spawn(
        self,
        manifest: VerifiedManifest,
    ) -> (
        JoinHandle<Result<PreparedUpdate, DownloadError>>,
        watch::Receiver<Progress>,
    ) {
        let (tx, rx) = watch::channel(Progress {
            downloaded: 0,
            total: manifest.package().size,
        });
        let handle = tokio::spawn(async move { self.prepare(&manifest, &tx).await });
        (handle, rx)
    }

    /// Downloads the manifest's package, resuming a partial file and retrying per the limits,
    /// and verifies it. Returns at once when a verified file is already in place.
    ///
    /// # Errors
    /// Returns the error of the last try, or the first error that a retry cannot fix.
    pub async fn prepare(
        &self,
        manifest: &VerifiedManifest,
        progress: &watch::Sender<Progress>,
    ) -> Result<PreparedUpdate, DownloadError> {
        let attempts = self.limits.attempts.max(1);
        let mut tries = 0;
        loop {
            tries += 1;
            match self.attempt(manifest, progress).await {
                Ok(ready) => return Ok(ready),
                Err(e) if e.is_retryable() && tries < attempts => {
                    tracing::warn!(error = %e, tries, "update download failed, retrying");
                    tokio::time::sleep(self.limits.retry_delay).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn attempt(
        &self,
        manifest: &VerifiedManifest,
        progress: &watch::Sender<Progress>,
    ) -> Result<PreparedUpdate, DownloadError> {
        let package = manifest.package();
        check_file_name(&package.name)?;
        if package.size > self.limits.hard_max_bytes {
            return Err(DownloadError::TooLarge {
                size: package.size,
                limit: self.limits.hard_max_bytes,
            });
        }
        let url = self.checked_url(&package.url)?;

        fs::create_dir_all(&self.dir).await?;
        let target = self.dir.join(&package.name);
        let partial = self.dir.join(format!("{}{PARTIAL_SUFFIX}", package.name));
        let ready = PreparedUpdate {
            path: target.clone(),
            version: manifest.version().clone(),
            size: package.size,
            sha256: package.sha256.clone(),
        };

        // A verified file from an earlier run: nothing to fetch.
        if let Some(len) = file_len(&target).await? {
            if len == package.size && sha256_file(&target).await? == package.sha256 {
                progress.send_replace(Progress {
                    downloaded: len,
                    total: package.size,
                });
                return Ok(ready);
            }
            remove_if_present(&target).await?;
        }

        let mut have = staged_len(&partial).await?;
        if have > package.size {
            remove_if_present(&partial).await?;
            have = 0;
        }
        if have < package.size {
            self.fetch(url, &partial, have, package.size, progress)
                .await?;
        }

        let actual = sha256_file(&partial).await?;
        if actual != package.sha256 {
            remove_if_present(&partial).await?;
            return Err(DownloadError::HashMismatch {
                expected: package.sha256.clone(),
                actual,
            });
        }
        fs::rename(&partial, &target).await?;
        // No path: it names the user's profile folder.
        tracing::info!(version = %ready.version, size = ready.size, "update package ready");
        Ok(ready)
    }

    /// Appends the rest of the file to `partial`, starting at byte `have`.
    async fn fetch(
        &self,
        url: reqwest::Url,
        partial: &Path,
        have: u64,
        size: u64,
        progress: &watch::Sender<Progress>,
    ) -> Result<(), DownloadError> {
        let mut request = self.client.get(url);
        if have > 0 {
            request = request.header(RANGE, format!("bytes={have}-"));
        }
        let mut response = request.send().await.map_err(network)?;
        let status = response.status();

        let start = match status {
            StatusCode::PARTIAL_CONTENT if have > 0 => {
                let range = response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range);
                match range {
                    Some((first, total)) if first == have => {
                        if total.is_some_and(|t| t > size) {
                            remove_if_present(partial).await?;
                            return Err(DownloadError::SizeExceeded { expected: size });
                        }
                        have
                    }
                    _ => {
                        remove_if_present(partial).await?;
                        return Err(DownloadError::RangeMismatch);
                    }
                }
            }
            // A full body, whether or not a range was asked for: start over.
            StatusCode::OK => 0,
            StatusCode::RANGE_NOT_SATISFIABLE if have > 0 => {
                remove_if_present(partial).await?;
                return Err(DownloadError::RangeMismatch);
            }
            other => return Err(DownloadError::Status(other.as_u16())),
        };

        let announced = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if announced.is_some_and(|len| start.saturating_add(len) > size) {
            remove_if_present(partial).await?;
            return Err(DownloadError::SizeExceeded { expected: size });
        }

        let mut file = if start == 0 {
            // A fresh entry, never one already at that name: an existing one
            // could be a link to a file elsewhere.
            remove_if_present(partial).await?;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(partial)
                .await?
        } else {
            OpenOptions::new().append(true).open(partial).await?
        };
        let mut written = start;
        progress.send_replace(Progress {
            downloaded: written,
            total: size,
        });

        let outcome = loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let len = chunk.len() as u64;
                    if written.saturating_add(len) > size {
                        break Err(DownloadError::SizeExceeded { expected: size });
                    }
                    file.write_all(&chunk).await?;
                    written += len;
                    progress.send_replace(Progress {
                        downloaded: written,
                        total: size,
                    });
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(network(e)),
            }
        };
        // Keep what arrived before a break so the next try can resume from it.
        file.flush().await?;
        file.sync_all().await?;
        drop(file);

        match outcome {
            Err(e @ DownloadError::SizeExceeded { .. }) => {
                remove_if_present(partial).await?;
                Err(e)
            }
            Err(e) => Err(e),
            Ok(()) if written < size => Err(DownloadError::Incomplete {
                received: written,
                expected: size,
            }),
            Ok(()) => Ok(()),
        }
    }
}

/// The HTTP client settings [`Downloader::new`] uses, for callers that add their own (a proxy,
/// or no proxy in tests). Installs the TLS crypto provider the client needs.
pub fn http_client_builder(limits: &DownloadLimits) -> reqwest::ClientBuilder {
    ensure_crypto_provider();
    reqwest::Client::builder()
        .https_only(limits.require_https)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .user_agent(concat!("Navak/", env!("CARGO_PKG_VERSION")))
}

/// rustls needs a process-wide crypto provider; `ring` builds with the MSVC toolchain alone.
/// If something else already installed one, that one stays.
fn ensure_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// The URL is left out: a signed package URL may carry a private path or query.
fn network(e: reqwest::Error) -> DownloadError {
    DownloadError::Network(e.without_url().to_string())
}

/// `bytes <first>-<last>/<total or *>` → `(first, total)`.
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (span, total) = rest.split_once('/')?;
    let (first, last) = span.split_once('-')?;
    let first: u64 = first.trim().parse().ok()?;
    let last: u64 = last.trim().parse().ok()?;
    if last < first {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    Some((first, total))
}

async fn file_len(path: &Path) -> Result<Option<u64>, DownloadError> {
    match fs::metadata(path).await {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
        Ok(_) => Err(DownloadError::Io(std::io::Error::other(format!(
            "{} is not a file",
            path.display()
        )))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Bytes already staged in `partial`. Anything but a plain file there (a link
/// that may lead out of the folder) is removed, and the download starts over.
async fn staged_len(partial: &Path) -> Result<u64, DownloadError> {
    match fs::symlink_metadata(partial).await {
        Ok(meta) if meta.file_type().is_file() => Ok(meta.len()),
        Ok(_) => {
            remove_if_present(partial).await?;
            Ok(0)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

async fn remove_if_present(path: &Path) -> Result<(), DownloadError> {
    match fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

async fn sha256_file(path: &Path) -> Result<String, DownloadError> {
    let mut file = File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_BUFFER];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(to_hex(&hasher.finalize()))
}

/// SHA-256 of everything `reader` yields, lowercase hex, read in blocks.
///
/// For a caller that holds the file open (so it cannot change between the hash and its
/// use) and checks it against [`PreparedUpdate::sha256`] again.
///
/// # Errors
/// Returns the read error.
pub fn sha256_of(mut reader: impl std::io::Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_BUFFER];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(to_hex(&hasher.finalize()))
}

/// Lowercase hex of `bytes`.
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_forms() {
        assert_eq!(parse_content_range("bytes 10-19/20"), Some((10, Some(20))));
        assert_eq!(parse_content_range("bytes 0-0/*"), Some((0, None)));
        assert_eq!(parse_content_range("bytes 5-4/20"), None);
        assert_eq!(parse_content_range("bytes */20"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }

    #[test]
    fn sha256_of_a_reader() {
        assert_eq!(
            sha256_of(&b"abc"[..]).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hex_is_lowercase() {
        assert_eq!(to_hex(&[0x00, 0xab, 0xff]), "00abff");
    }

    #[test]
    fn retryable_errors() {
        assert!(DownloadError::Network("x".into()).is_retryable());
        assert!(DownloadError::Status(503).is_retryable());
        assert!(!DownloadError::Status(404).is_retryable());
        assert!(
            !DownloadError::HashMismatch {
                expected: String::new(),
                actual: String::new()
            }
            .is_retryable()
        );
        assert!(!DownloadError::SizeExceeded { expected: 1 }.is_retryable());
    }

    #[tokio::test]
    async fn a_supplied_client_should_refuse_plain_http_when_https_is_required() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/package.zip", closed.local_addr().unwrap());
        drop(closed);
        // A builder with its own settings, as a caller with a proxy would pass.
        let builder = reqwest::Client::builder().no_proxy();
        let downloader = Downloader::with_client_builder(
            builder,
            PathBuf::from("unused"),
            DownloadLimits::default(),
        )
        .unwrap();

        let err = downloader.client.get(url).send().await.unwrap_err();

        // Refused before any connection: the same rule covers every redirect hop.
        assert!(err.is_builder(), "{err:?}");
    }

    #[test]
    fn updates_dir_sits_in_the_data_folder() {
        let root = Path::new("C:/navak-home");
        let paths = navak_core::paths::Paths::under(root);
        assert_eq!(updates_dir(&paths), root.join("data").join(UPDATES_DIR));
    }
}
