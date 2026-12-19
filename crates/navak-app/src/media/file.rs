//! Reading a picture the engine left on disk (`sessions.image` as a file,
//! protocol 1.10) straight into the scaling decoder.
//!
//! The path comes from the engine's answer and is treated as data: only a
//! file in the shown session's folder of the engine's picture stores is
//! opened ([`ImageStores`], found by the window itself, never from an
//! answer), only a local absolute path of a regular file, its size must match
//! what the engine said and stay within [`MAX_FILE_BYTES`], and the format
//! is read from the content. The file is read through a small buffer as it
//! decodes, so neither its bytes nor a base64 copy sit in the window's
//! memory.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use super::ImageFailure;
use super::decode::{Decoded, scale_reader};

/// The largest picture read from disk: what the engine sends as bytes.
pub const MAX_FILE_BYTES: u64 = navak_ipc::MAX_IMAGE_BYTES;
/// The read buffer between the file and the decoder.
const BUFFER: usize = 64 << 10;

/// Why a picture on disk was not decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFailure {
    /// The file is not there (pushed out of the engine's cache, the session
    /// deleted): worth asking the engine again.
    Gone,
    /// Anything else, as the thumbnail shows it.
    Picture(ImageFailure),
}

impl From<ImageFailure> for FileFailure {
    fn from(why: ImageFailure) -> Self {
        Self::Picture(why)
    }
}

/// The folders the window agrees to read pictures from: the engine's cache
/// of transcript pictures and its attachments, each a folder per session,
/// under the engine's data directory.
#[derive(Clone, Debug)]
pub struct ImageStores {
    roots: [PathBuf; 2],
}

impl ImageStores {
    /// The stores under `data_dir`.
    pub fn under(data_dir: &Path) -> Self {
        Self {
            roots: [feed_images_dir(data_dir), data_dir.join(ATTACHMENTS)],
        }
    }

    /// The file to open for `path`, a picture of `session`: the path as the
    /// file system resolves it, when that lies in the session's folder of
    /// a store. Checked by name before anything is looked up on disk, then
    /// again after links are resolved, so a link inside a store does not
    /// lead out of it.
    ///
    /// # Errors
    /// [`FileFailure::Gone`] for a file of the session's folder that is not
    /// there, [`ImageFailure::Failed`] for anything else refused.
    pub fn admit(&self, path: &Path, session: &str) -> Result<PathBuf, FileFailure> {
        let refused = || FileFailure::Picture(ImageFailure::Failed);
        if !is_session_name(session) || !local_absolute(path) {
            return Err(refused());
        }
        let root = self
            .roots
            .iter()
            .find(|root| in_session(root, path, session))
            .ok_or_else(refused)?;
        let real = std::fs::canonicalize(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => FileFailure::Gone,
            _ => refused(),
        })?;
        let real_root = std::fs::canonicalize(root).map_err(|_| refused())?;
        if !in_session(&real_root, &real, session) {
            return Err(refused());
        }
        Ok(real)
    }
}

/// Whether `path` lies below `root`'s folder for `session`.
fn in_session(root: &Path, path: &Path, session: &str) -> bool {
    path.strip_prefix(root).is_ok_and(|rest| {
        let mut parts = rest.components();
        parts.next() == Some(Component::Normal(session.as_ref())) && parts.next().is_some()
    })
}

/// A session id as the engine names its folders: nothing that could step
/// out of a store or name a device.
fn is_session_name(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The engine's cache of pictures read from transcripts, under its data
/// directory (`navak-engine`'s `feed_images_dir`).
pub const FEED_IMAGES: &str = "feed-images";
/// The engine's cache of transcript pictures under `data_dir`; a folder
/// per session below it.
pub fn feed_images_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(FEED_IMAGES)
}

/// The engine's attachments, under its data directory.
pub const ATTACHMENTS: &str = "attachments";

/// The stores of the engine this window talks to, from the window's own
/// environment (`NAVAK_HOME` or the profile folders), never from an answer.
/// The window starts the engine with the same environment, so both resolve
/// the same data directory. `None` when the environment names none.
pub fn image_stores() -> Option<&'static ImageStores> {
    static STORES: OnceLock<Option<ImageStores>> = OnceLock::new();
    STORES
        .get_or_init(|| {
            navak_core::paths::Paths::from_env()
                .ok()
                .map(|paths| ImageStores::under(paths.data_dir()))
        })
        .as_ref()
}

/// Opens the picture at `path`, which the engine said holds `bytes` bytes,
/// and decodes it scaled to fit `max_w`×`max_h` physical pixels.
pub fn scale_file(
    path: &Path,
    bytes: u64,
    stores: &ImageStores,
    session: &str,
    max_w: u32,
    max_h: u32,
) -> Result<Decoded, FileFailure> {
    let path = stores.admit(path, session)?;
    let file = open_checked(&path, bytes)?;
    // The size was checked on the open handle; a file that grows after it
    // is still read no further than the engine said.
    let input = BufReader::with_capacity(BUFFER, Bounded::new(file, bytes));
    Ok(scale_reader(input, max_w, max_h)?)
}

/// Opens `path` for reading after the checks of the module documentation.
pub fn open_checked(path: &Path, bytes: u64) -> Result<File, FileFailure> {
    if bytes > MAX_FILE_BYTES {
        return Err(ImageFailure::TooLarge.into());
    }
    if !local_absolute(path) {
        return Err(ImageFailure::Failed.into());
    }
    let file = File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => FileFailure::Gone,
        _ => FileFailure::Picture(ImageFailure::Failed),
    })?;
    // Checked on the handle, not the name: what was opened is what is read.
    let meta = file
        .metadata()
        .map_err(|_| FileFailure::Picture(ImageFailure::Failed))?;
    if !meta.is_file() {
        return Err(ImageFailure::Failed.into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(ImageFailure::TooLarge.into());
    }
    if meta.len() != bytes {
        // Not the picture the engine described: half written or replaced.
        return Err(ImageFailure::Broken.into());
    }
    Ok(file)
}

/// Whether `path` is an absolute path on a local drive: no device
/// namespace (`\\.\pipe\…`, `\\?\GLOBALROOT\…`), no network share, no `..`.
/// A pipe or device would block or answer something else, and a share
/// would send the user's credentials to another machine.
fn local_absolute(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    #[cfg(windows)]
    {
        use std::path::Prefix;
        match components.next() {
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) => {}
            _ => return false,
        }
    }
    components.all(|part| !matches!(part, Component::ParentDir | Component::Prefix(_)))
}

/// A reader that ends after `limit` bytes and can seek within them.
struct Bounded {
    file: File,
    limit: u64,
    at: u64,
}

impl Bounded {
    fn new(file: File, limit: u64) -> Self {
        Self { file, limit, at: 0 }
    }
}

impl Read for Bounded {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.limit.saturating_sub(self.at);
        let room = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        if room == 0 {
            return Ok(0);
        }
        let n = self.file.read(&mut buf[..room])?;
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Bounded {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.limit.checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        }
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        self.at = self.file.seek(SeekFrom::Start(at))?;
        Ok(self.at)
    }
}
