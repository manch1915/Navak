//! Files clients hand over for later messages: kept on disk per session,
//! never in memory.
//!
//! Layout: `<root>/<session id>/<attachment id>/` holds `file[.ext]` (the
//! bytes), `name` (the name the client gave, for display only: it never
//! becomes a path) and, while an upload in pieces is unfinished, `.pending`.
//! The directory of a session is also given to the agent (`--add-dir`), so it
//! may read the files it is told about.
//!
//! Every directory below the root must be a plain directory: a junction or a
//! link found there is never entered, written through, swept or handed to the
//! agent. All operations take one lock, so a quota check, a write and the
//! state of an upload never interleave with another request. Everything here
//! is blocking file work; callers run it on a blocking thread.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Seek, Write};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::path::{Component, Prefix};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use navak_core::model::{Attachment, AttachmentKind, SessionId};

/// Marker of an unfinished upload.
const PENDING: &str = ".pending";

/// The file that holds the client's name of an attachment.
const NAME_FILE: &str = "name";

/// Stem of the file that holds the bytes; an extension may follow.
const DATA_STEM: &str = "file";

/// Prefix of an empty marker `sent-<message uuid>-<n>`: the attachment was
/// the `n`-th picture of the message the engine wrote under that uuid. It
/// lets the feed hand out the attachment's own file for that picture instead
/// of a copy decoded from the transcript; it goes with the attachment.
const SENT_PREFIX: &str = "sent-";

/// Bytes read from the start of a file to tell its type and picture size.
const HEAD_BYTES: u64 = 256 * 1024;

/// Bytes of a signature: enough for every picture format [`navak_agents::image::sniff`] knows.
const SIGNATURE_BYTES: usize = 16;

/// Longest kept name, in characters.
const MAX_NAME_CHARS: usize = 100;

/// `FILE_ATTRIBUTE_REPARSE_POINT`: junctions, symbolic links and the like.
#[cfg(windows)]
const REPARSE_POINT: u32 = 0x400;

/// `FILE_FLAG_OPEN_REPARSE_POINT`: open a link itself rather than its target.
#[cfg(windows)]
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Limits of the attachment store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachmentLimits {
    /// Largest file, in bytes.
    pub max_file_bytes: u64,
    /// Largest picture, in bytes: what the model accepts in one image block.
    pub max_image_bytes: u64,
    /// Pictures of one message together, in bytes; they travel in one line
    /// of the agent's input.
    pub max_image_bytes_per_message: u64,
    /// All attachments of one session together, in bytes.
    pub max_session_bytes: u64,
    /// Attachments, finished or not, one session may hold.
    pub max_session_entries: usize,
    /// Unfinished uploads one session may hold.
    pub max_session_pending: usize,
    /// All attachments of all sessions together, in bytes.
    pub max_store_bytes: u64,
    /// Attachments one message may carry.
    pub max_per_message: usize,
    /// Attachments older than this are deleted by [`AttachmentStore::sweep`].
    pub max_age: Duration,
    /// Unfinished uploads older than this are deleted by the sweep.
    pub max_pending_age: Duration,
}

impl Default for AttachmentLimits {
    /// 32 MiB per file, 5 MiB per picture and 10 MiB of pictures per message,
    /// 256 MiB and 200 attachments (8 unfinished) per session, 2 GiB in all,
    /// 20 per message; kept 7 days, unfinished uploads 1 hour.
    fn default() -> Self {
        Self {
            max_file_bytes: 32 * 1024 * 1024,
            max_image_bytes: 5 * 1024 * 1024,
            max_image_bytes_per_message: 10 * 1024 * 1024,
            max_session_bytes: 256 * 1024 * 1024,
            max_session_entries: 200,
            max_session_pending: 8,
            max_store_bytes: 2 * 1024 * 1024 * 1024,
            max_per_message: 20,
            max_age: Duration::from_secs(7 * 24 * 60 * 60),
            max_pending_age: Duration::from_secs(60 * 60),
        }
    }
}

/// Why an attachment request failed.
#[derive(Debug, thiserror::Error)]
pub enum AttachmentError {
    /// No such attachment (or upload) in the session.
    #[error("no attachment {0} in this session")]
    NotFound(String),
    /// The file, the picture or the session's attachments would exceed a limit.
    #[error("{0}")]
    TooLarge(String),
    /// The request cannot be served as given.
    #[error("{0}")]
    BadRequest(String),
    /// The request contradicts the upload's state (a piece out of order, an
    /// unfinished upload sent with a message).
    #[error("{0}")]
    Conflict(String),
    /// The disk failed.
    #[error("attachment storage failed: {0}")]
    Io(#[from] io::Error),
}

type Result<T> = std::result::Result<T, AttachmentError>;

/// A finished attachment and where its file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAttachment {
    /// What clients see.
    pub info: Attachment,
    /// The file.
    pub path: PathBuf,
}

/// What the store remembers between requests.
#[derive(Debug, Default)]
struct State {
    /// Sessions deleted in this engine run: no upload may recreate them.
    deleted: HashSet<String>,
}

/// The attachment store under one root directory.
#[derive(Debug)]
pub struct AttachmentStore {
    root: PathBuf,
    limits: AttachmentLimits,
    state: Mutex<State>,
}

/// One piece of an upload.
#[derive(Debug, Clone, Copy)]
pub struct Piece<'a> {
    /// The upload to continue; `None` starts a new one.
    pub upload: Option<&'a str>,
    /// File name; required to start an upload.
    pub name: Option<&'a str>,
    /// Where the piece goes: the bytes received so far. Checked, so a
    /// repeated or lost piece is refused instead of corrupting the file.
    pub offset: u64,
    /// The bytes.
    pub data: &'a [u8],
    /// This is the last piece.
    pub last: bool,
}

/// What a session (or the whole store) holds.
#[derive(Debug, Default, Clone, Copy)]
struct Usage {
    bytes: u64,
    entries: usize,
    pending: usize,
}

pub(crate) fn valid_session(session: &SessionId) -> Result<&str> {
    let id = session.as_str();
    if is_session_name(id) {
        Ok(id)
    } else {
        Err(AttachmentError::BadRequest("invalid session id".to_owned()))
    }
}

pub(crate) fn is_session_name(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_attachment_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_id(id: &str) -> Result<&str> {
    if is_attachment_id(id) {
        Ok(id)
    } else {
        Err(AttachmentError::NotFound(id.chars().take(40).collect()))
    }
}

/// A message uuid as the engine writes them: 36 hex digits and dashes.
fn is_message_uuid(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Whether `path` is a directory itself, not a junction or link to one.
pub(crate) fn is_plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !is_link(&m))
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        metadata.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(unix)]
    {
        metadata.file_type().is_symlink()
    }
}

/// Whether the path is a regular file itself, not a link to one.
pub(crate) fn is_plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !is_link(&m))
}

fn redirected() -> AttachmentError {
    AttachmentError::BadRequest(
        "the attachment directory is a link, not a plain directory".to_owned(),
    )
}

/// Windows names that open a device instead of a file, whatever follows
/// them: `CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9` and the
/// superscript digits Windows also accepts there, with trailing spaces.
#[cfg(windows)]
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = upper.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let rest: Vec<char> = chars.collect();
    (prefix == "COM" || prefix == "LPT")
        && rest.len() == 1
        && (rest[0].is_ascii_digit() || matches!(rest[0], '\u{b9}' | '\u{b2}' | '\u{b3}'))
}

/// The client's name for display: no directories, no control or reserved
/// characters, no leading dots or trailing dots and spaces, at most
/// [`MAX_NAME_CHARS`]. It is never used as a path: the bytes live in
/// `file[.ext]`.
pub fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut cleaned = cleaned
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' '])
        .to_owned();
    if let Some((at, _)) = cleaned.char_indices().nth(MAX_NAME_CHARS) {
        cleaned.truncate(at);
        cleaned = cleaned.trim_end_matches(['.', ' ']).to_owned();
    }
    if cleaned.is_empty() {
        "attachment".to_owned()
    } else {
        cleaned
    }
}

/// The data file's name: `file` plus the client's extension when it is a
/// short run of ASCII letters and digits.
fn data_file_name(name: &str) -> String {
    let extension = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 10 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_ascii_lowercase);
    match extension {
        Some(extension) => format!("{DATA_STEM}.{extension}"),
        None => DATA_STEM.to_owned(),
    }
}

/// MIME type of a file that is not a picture, from its extension.
fn media_type_of_name(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "txt" | "log" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "toml" | "yaml" | "yml"
        | "ini" | "cfg" | "c" | "h" | "cpp" | "cs" | "go" | "java" | "kt" | "php" | "rb" | "sh"
        | "ps1" | "sql" | "css" => "text/plain",
        _ => "application/octet-stream",
    }
}

fn read_head(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    fs::File::open(path)?.take(limit).read_to_end(&mut head)?;
    Ok(head)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A path the engine may read for a client: an absolute path on a local
/// drive (`C:\…`). Network shares, `\\?\` and `\\.\` paths (devices, pipes)
/// are refused before anything is opened.
#[cfg(windows)]
fn open_source(source: &Path) -> Result<(fs::File, u64)> {
    let refused = || {
        AttachmentError::BadRequest(
            "only a file on a local drive can be attached by path (C:\\...)".to_owned(),
        )
    };
    match source.components().next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => {}
        _ => return Err(refused()),
    }
    if !source.is_absolute() {
        return Err(refused());
    }
    if source
        .file_name()
        .and_then(|n| n.to_str())
        .is_none_or(is_device_name)
    {
        return Err(refused());
    }
    let not_a_file =
        || AttachmentError::BadRequest("the path is not a readable regular file".to_owned());
    if !is_plain_file(source) {
        return Err(not_a_file());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    options.custom_flags(OPEN_REPARSE_POINT);
    let file = options.open(source).map_err(|_| not_a_file())?;
    let opened = file.metadata().map_err(|_| not_a_file())?;
    if !opened.is_file() || is_link(&opened) {
        return Err(not_a_file());
    }
    Ok((file, opened.len()))
}

/// Open a pinned regular inode on a known local filesystem. A rename after
/// validation cannot redirect the read, and probing never opens a device for I/O.
#[cfg(target_os = "linux")]
fn open_source(source: &Path) -> Result<(fs::File, u64)> {
    use linux_raw_sys::general::{
        BTRFS_SUPER_MAGIC, EXFAT_SUPER_MAGIC, EXT4_SUPER_MAGIC, F2FS_SUPER_MAGIC,
        MSDOS_SUPER_MAGIC, RAMFS_MAGIC, TMPFS_MAGIC, XFS_SUPER_MAGIC,
    };
    use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, fstatfs, openat2};
    use std::os::fd::AsRawFd;

    let refused = || {
        AttachmentError::BadRequest(
            "expected an absolute path to a readable regular file on a local filesystem".to_owned(),
        )
    };
    if !source.is_absolute() {
        return Err(refused());
    }
    let fd = openat2(
        CWD,
        source,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| refused())?;
    let pinned = fs::File::from(fd);
    let metadata = pinned.metadata().map_err(|_| refused())?;
    if !metadata.is_file() {
        return Err(refused());
    }
    let fs_type = fstatfs(&pinned).map_err(|_| refused())?.f_type as u32;
    if !matches!(
        fs_type,
        EXT4_SUPER_MAGIC
            | XFS_SUPER_MAGIC
            | BTRFS_SUPER_MAGIC
            | F2FS_SUPER_MAGIC
            | MSDOS_SUPER_MAGIC
            | EXFAT_SUPER_MAGIC
            | TMPFS_MAGIC
            | RAMFS_MAGIC
    ) {
        return Err(refused());
    }
    let file =
        fs::File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd())).map_err(|_| refused())?;
    Ok((file, metadata.len()))
}

/// Copies at most `limit + 1` bytes, so a source that grew past the limit
/// is noticed without copying all of it.
fn copy_bounded(from: &mut impl Read, to: &mut fs::File, limit: u64) -> io::Result<u64> {
    io::copy(&mut from.take(limit.saturating_add(1)), to)
}

impl AttachmentStore {
    /// A store under `root`; nothing is created until the first attachment.
    pub fn new(root: impl Into<PathBuf>, limits: AttachmentLimits) -> Self {
        Self {
            root: root.into(),
            limits,
            state: Mutex::new(State::default()),
        }
    }

    /// The limits in force.
    pub fn limits(&self) -> &AttachmentLimits {
        &self.limits
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The directory of a session's attachments (it may not exist).
    ///
    /// # Errors
    /// [`AttachmentError::BadRequest`] for an id that is not a plain name.
    pub fn session_dir(&self, session: &SessionId) -> Result<PathBuf> {
        Ok(self.root.join(valid_session(session)?))
    }

    /// The session's directory for the agent's `--add-dir`: created if
    /// missing, and only when it is a plain directory inside the root.
    ///
    /// # Errors
    /// [`AttachmentError::BadRequest`] when it is a link or lies elsewhere.
    pub fn agent_dir(&self, session: &SessionId) -> Result<PathBuf> {
        let _guard = self.lock();
        let dir = self.ensure_session_dir(session)?;
        let root = fs::canonicalize(&self.root)?;
        let canonical = fs::canonicalize(&dir)?;
        if canonical.parent() != Some(root.as_path()) {
            return Err(redirected());
        }
        Ok(dir)
    }

    /// Creates the session's directory, or checks the one that is there.
    fn ensure_session_dir(&self, session: &SessionId) -> Result<PathBuf> {
        let dir = self.session_dir(session)?;
        fs::create_dir_all(&self.root)?;
        if fs::symlink_metadata(&dir).is_err() {
            fs::create_dir(&dir)?;
        }
        if !is_plain_dir(&dir) {
            return Err(redirected());
        }
        Ok(dir)
    }

    /// The directory of an existing attachment, checked down from the root.
    fn existing(&self, session: &SessionId, id: &str) -> Result<PathBuf> {
        let session_dir = self.session_dir(session)?;
        let dir = session_dir.join(valid_id(id)?);
        if !is_plain_dir(&session_dir) || !is_plain_dir(&dir) {
            return Err(AttachmentError::NotFound(id.to_owned()));
        }
        Ok(dir)
    }

    /// Refuses a new entry when the session or the store is full.
    fn admit(&self, session: &SessionId, state: &State, bytes: u64, pending: bool) -> Result<()> {
        let id = valid_session(session)?;
        if state.deleted.contains(id) {
            return Err(AttachmentError::NotFound(format!("session {id}")));
        }
        let mine = self.usage(Some(session));
        let limits = &self.limits;
        if mine.entries >= limits.max_session_entries {
            return Err(AttachmentError::TooLarge(format!(
                "a session may hold at most {} attachments",
                limits.max_session_entries
            )));
        }
        if pending && mine.pending >= limits.max_session_pending {
            return Err(AttachmentError::TooLarge(format!(
                "a session may have at most {} unfinished uploads",
                limits.max_session_pending
            )));
        }
        self.check_bytes(session, bytes, 0)
    }

    /// Refuses `total` bytes of one file when the session or the store would
    /// pass its byte limit; `counted` bytes of the file are on disk already.
    fn check_bytes(&self, session: &SessionId, total: u64, counted: u64) -> Result<()> {
        let limits = &self.limits;
        if total > limits.max_file_bytes {
            return Err(AttachmentError::TooLarge(format!(
                "a file may have at most {} bytes, this one has {total}",
                limits.max_file_bytes
            )));
        }
        let added = total.saturating_sub(counted);
        let held = self.usage(Some(session)).bytes;
        if held + added > limits.max_session_bytes {
            return Err(AttachmentError::TooLarge(format!(
                "the session's attachments may take at most {} bytes; {held} are in use",
                limits.max_session_bytes
            )));
        }
        let all = self.usage(None).bytes;
        if all + added > limits.max_store_bytes {
            return Err(AttachmentError::TooLarge(format!(
                "all attachments together may take at most {} bytes; {all} are in use",
                limits.max_store_bytes
            )));
        }
        Ok(())
    }

    /// Refuses a picture of `total` bytes past the picture limit.
    fn check_picture(&self, head: &[u8], total: u64) -> Result<()> {
        if navak_agents::image::sniff(head).is_some() && total > self.limits.max_image_bytes {
            return Err(AttachmentError::TooLarge(format!(
                "a picture may have at most {} bytes, this one has {total}; scale it down",
                self.limits.max_image_bytes
            )));
        }
        Ok(())
    }

    /// What one session (or, with `None`, every session) holds. Links are
    /// not entered, so they hold nothing.
    fn usage(&self, session: Option<&SessionId>) -> Usage {
        let sessions: Vec<PathBuf> = match session {
            Some(session) => self.session_dir(session).into_iter().collect(),
            None => fs::read_dir(&self.root)
                .map(|entries| {
                    entries
                        .filter_map(std::result::Result::ok)
                        .map(|e| e.path())
                        .collect()
                })
                .unwrap_or_default(),
        };
        let mut usage = Usage::default();
        for dir in sessions.iter().filter(|d| is_plain_dir(d)) {
            let Ok(items) = fs::read_dir(dir) else {
                continue;
            };
            for item in items.filter_map(std::result::Result::ok) {
                let path = item.path();
                if !is_plain_dir(&path) {
                    continue;
                }
                usage.entries += 1;
                if path.join(PENDING).exists() {
                    usage.pending += 1;
                }
                if let Ok(Some(data)) = data_file(&path) {
                    usage.bytes += fs::symlink_metadata(path.join(data)).map_or(0, |m| m.len());
                }
            }
        }
        usage
    }

    /// Copies an existing file into the session's attachments.
    ///
    /// Only a regular file on a local drive is accepted; the copy stops at
    /// the file limit, so a file that grows meanwhile cannot pass it.
    ///
    /// # Errors
    /// [`AttachmentError::BadRequest`] when `source` is not such a file,
    /// [`AttachmentError::TooLarge`] past a limit.
    pub fn put_path(
        &self,
        session: &SessionId,
        source: &Path,
        name: Option<&str>,
    ) -> Result<Attachment> {
        let (mut file, size) = open_source(source)?;
        let name = clean_name(
            name.or_else(|| source.file_name().and_then(|n| n.to_str()))
                .unwrap_or_default(),
        );
        let state = self.lock();
        self.admit(session, &state, size, false)?;
        let dir = self.ensure_session_dir(session)?.join(new_id());
        fs::create_dir(&dir)?;
        let result = (|| {
            fs::write(dir.join(NAME_FILE), name.as_bytes())?;
            let target = dir.join(data_file_name(&name));
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)?;
            let copied = copy_bounded(&mut file, &mut out, self.limits.max_file_bytes)?;
            drop(out);
            let head = read_head(&target, SIGNATURE_BYTES as u64)?;
            self.check_picture(&head, copied)?;
            self.check_bytes(session, copied, copied)?;
            self.describe(&dir)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        drop(state);
        result.map(|stored| stored.info)
    }

    /// Writes one piece of an upload; the answer describes the attachment so
    /// far, `pending` until the last piece.
    ///
    /// # Errors
    /// [`AttachmentError::NotFound`] for an unknown upload or a deleted
    /// session, [`AttachmentError::Conflict`] for a piece at the wrong offset
    /// or after the last one, [`AttachmentError::TooLarge`] past a limit (the
    /// upload is then dropped).
    pub fn put_piece(&self, session: &SessionId, piece: Piece<'_>) -> Result<Attachment> {
        let state = self.lock();
        let dir = match piece.upload {
            None => {
                if piece.offset != 0 {
                    return Err(AttachmentError::Conflict(
                        "a new upload starts at offset 0".to_owned(),
                    ));
                }
                let name = clean_name(piece.name.unwrap_or_default());
                self.admit(session, &state, piece.data.len() as u64, !piece.last)?;
                let dir = self.ensure_session_dir(session)?.join(new_id());
                fs::create_dir(&dir)?;
                let created = (|| {
                    fs::write(dir.join(PENDING), b"")?;
                    fs::write(dir.join(NAME_FILE), name.as_bytes())?;
                    fs::File::create(dir.join(data_file_name(&name)))?;
                    Ok::<_, io::Error>(())
                })();
                if let Err(err) = created {
                    let _ = fs::remove_dir_all(&dir);
                    return Err(err.into());
                }
                dir
            }
            Some(upload) => {
                if state.deleted.contains(session.as_str()) {
                    return Err(AttachmentError::NotFound(upload.to_owned()));
                }
                let dir = self.existing(session, upload)?;
                if !dir.join(PENDING).exists() {
                    return Err(AttachmentError::Conflict(
                        "the upload is already complete".to_owned(),
                    ));
                }
                dir
            }
        };
        let result = self.append(session, &dir, piece);
        if matches!(result, Err(AttachmentError::TooLarge(_))) {
            let _ = fs::remove_dir_all(&dir);
        }
        drop(state);
        result
    }

    /// Appends a piece to the upload in `dir`; called under the lock.
    fn append(&self, session: &SessionId, dir: &Path, piece: Piece<'_>) -> Result<Attachment> {
        let data = data_file(dir)?.ok_or_else(|| AttachmentError::NotFound(String::new()))?;
        let path = dir.join(data);
        if !is_plain_file(&path) {
            return Err(redirected());
        }
        let have = fs::metadata(&path)?.len();
        if piece.offset != have {
            return Err(AttachmentError::Conflict(format!(
                "the upload has {have} bytes, the piece starts at {}",
                piece.offset
            )));
        }
        let total = have + piece.data.len() as u64;
        // The signature may be split between pieces: judge the joined start.
        let mut head = read_head(&path, SIGNATURE_BYTES as u64)?;
        head.extend(piece.data.iter().take(SIGNATURE_BYTES));
        self.check_picture(&head, total)?;
        self.check_bytes(session, total, have)?;
        let mut file = fs::OpenOptions::new().write(true).open(&path)?;
        file.seek(io::SeekFrom::Start(have))?;
        if let Err(err) = file.write_all(piece.data) {
            // Back to what was accepted, so the same piece can be sent again.
            let _ = file.set_len(have);
            return Err(err.into());
        }
        drop(file);
        if piece.last {
            fs::remove_file(dir.join(PENDING))?;
        }
        self.describe(dir).map(|stored| stored.info)
    }

    /// A finished attachment of the session.
    ///
    /// # Errors
    /// [`AttachmentError::NotFound`] when it does not exist (deleted, expired),
    /// [`AttachmentError::Conflict`] while its upload is unfinished.
    pub fn get(&self, session: &SessionId, id: &str) -> Result<StoredAttachment> {
        let _guard = self.lock();
        let dir = self.existing(session, id)?;
        let stored = self.describe(&dir)?;
        if stored.info.pending {
            return Err(AttachmentError::Conflict(format!(
                "the upload of attachment {id} is not finished"
            )));
        }
        if !is_plain_file(&stored.path) {
            return Err(AttachmentError::NotFound(id.to_owned()));
        }
        Ok(stored)
    }

    /// Deletes one attachment; `false` when there was none.
    ///
    /// # Errors
    /// The disk failed.
    pub fn remove(&self, session: &SessionId, id: &str) -> Result<bool> {
        let _guard = self.lock();
        let Ok(dir) = self.existing(session, id) else {
            return Ok(false);
        };
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// Deletes every attachment of a session; no upload may recreate them
    /// afterwards. A session directory that is a link loses only the link.
    ///
    /// # Errors
    /// The disk failed.
    pub fn remove_session(&self, session: &SessionId) -> Result<()> {
        let mut state = self.lock();
        let dir = self.session_dir(session)?;
        state.deleted.insert(session.as_str().to_owned());
        let removed = if is_plain_dir(&dir) {
            fs::remove_dir_all(&dir)
        } else if fs::symlink_metadata(&dir).is_ok() {
            // A junction: `remove_dir` takes the link, never its target.
            fs::remove_dir(&dir)
        } else {
            Ok(())
        };
        match removed {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }

    /// Remembers that the attachments `pictures` went, in this order, as the
    /// pictures of the message written under `message_uuid` (one the engine
    /// generated, never one read from elsewhere). See [`Self::sent_picture`].
    ///
    /// # Errors
    /// [`AttachmentError::BadRequest`] for a uuid that is not one, or the disk
    /// failed.
    pub fn mark_sent(
        &self,
        session: &SessionId,
        message_uuid: &str,
        pictures: &[String],
    ) -> Result<()> {
        if !is_message_uuid(message_uuid) {
            return Err(AttachmentError::BadRequest("invalid message id".to_owned()));
        }
        let _guard = self.lock();
        for (index, id) in pictures.iter().enumerate() {
            let Ok(dir) = self.existing(session, id) else {
                continue;
            };
            fs::write(
                dir.join(format!("{SENT_PREFIX}{message_uuid}-{index}")),
                b"",
            )?;
        }
        Ok(())
    }

    /// The attachment that went as the `index`-th picture of the message
    /// `message_uuid`, if it is still here and still a picture.
    ///
    /// Directory entries are compared with the asked name; nothing asked
    /// becomes part of a path.
    ///
    /// # Errors
    /// The disk failed.
    pub fn sent_picture(
        &self,
        session: &SessionId,
        message_uuid: &str,
        index: usize,
    ) -> Result<Option<StoredAttachment>> {
        if !is_message_uuid(message_uuid) {
            return Ok(None);
        }
        let marker = format!("{SENT_PREFIX}{message_uuid}-{index}");
        let _guard = self.lock();
        let Ok(session_dir) = self.session_dir(session) else {
            return Ok(None);
        };
        if !is_plain_dir(&session_dir) {
            return Ok(None);
        }
        for item in fs::read_dir(&session_dir)?.filter_map(std::result::Result::ok) {
            let dir = item.path();
            let named = item.file_name().to_str().is_some_and(is_attachment_id);
            if !named || !is_plain_dir(&dir) || !is_plain_file(&dir.join(&marker)) {
                continue;
            }
            // An entry that cannot be described (its data went, or is a link)
            // is a miss: the caller then finds the picture in the transcript.
            let Ok(stored) = self.describe(&dir) else {
                return Ok(None);
            };
            let usable = !stored.info.pending
                && stored.info.kind == AttachmentKind::Image
                && is_plain_file(&stored.path);
            return Ok(usable.then_some(stored));
        }
        Ok(None)
    }

    /// Deletes attachments older than [`AttachmentLimits::max_age`] and
    /// unfinished uploads older than [`AttachmentLimits::max_pending_age`]
    /// (by last write), then empty session directories. Only entries of the
    /// store's own shape are touched; links are left alone. Returns how many
    /// attachments went.
    pub fn sweep(&self, now: SystemTime) -> usize {
        let _guard = self.lock();
        let Ok(sessions) = fs::read_dir(&self.root) else {
            return 0;
        };
        let older = |path: &Path, age: Duration| {
            fs::symlink_metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|elapsed| elapsed > age)
        };
        let mut removed = 0;
        for session in sessions.filter_map(std::result::Result::ok) {
            let session_dir = session.path();
            let named = session.file_name().to_str().is_some_and(is_session_name);
            if !named || !is_plain_dir(&session_dir) {
                continue;
            }
            let Ok(items) = fs::read_dir(&session_dir) else {
                continue;
            };
            for item in items.filter_map(std::result::Result::ok) {
                let dir = item.path();
                let named = item.file_name().to_str().is_some_and(is_attachment_id);
                if !named || !is_plain_dir(&dir) {
                    continue;
                }
                let pending = dir.join(PENDING).exists();
                let age = if pending {
                    self.limits.max_pending_age
                } else {
                    self.limits.max_age
                };
                let file = data_file(&dir).ok().flatten().map(|name| dir.join(name));
                let stale = file.as_deref().map_or(older(&dir, age), |f| older(f, age));
                if stale && fs::remove_dir_all(&dir).is_ok() {
                    removed += 1;
                }
            }
            // Fails while anything is left, which is what we want.
            let _ = fs::remove_dir(&session_dir);
        }
        removed
    }

    fn describe(&self, dir: &Path) -> Result<StoredAttachment> {
        let id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let data = data_file(dir)?.ok_or_else(|| AttachmentError::NotFound(id.clone()))?;
        let path = dir.join(&data);
        // Checked before anything is opened: a link in a restored or tampered
        // directory is never read through.
        if !is_plain_file(&path) {
            return Err(AttachmentError::NotFound(id));
        }
        let name_file = dir.join(NAME_FILE);
        let name = if is_plain_file(&name_file) {
            read_head(&name_file, 4 * MAX_NAME_CHARS as u64)
                .map(|bytes| clean_name(&String::from_utf8_lossy(&bytes)))
                .unwrap_or_else(|_| "attachment".to_owned())
        } else {
            "attachment".to_owned()
        };
        let bytes = fs::symlink_metadata(&path)?.len();
        let pending = dir.join(PENDING).exists();
        let head = if pending {
            Vec::new()
        } else {
            read_head(&path, HEAD_BYTES)?
        };
        let (kind, media_type, size) = match navak_agents::image::sniff(&head) {
            Some(media_type) => (
                AttachmentKind::Image,
                media_type.to_owned(),
                navak_agents::image::dimensions_of(&head),
            ),
            None => (
                AttachmentKind::File,
                media_type_of_name(&name).to_owned(),
                None,
            ),
        };
        Ok(StoredAttachment {
            info: Attachment {
                id,
                name,
                kind,
                media_type,
                bytes,
                width: size.map(|s| s.width),
                height: size.map(|s| s.height),
                pending,
            },
            path,
        })
    }
}

/// The name of the data file in an attachment directory.
fn data_file(dir: &Path) -> Result<Option<String>> {
    for entry in fs::read_dir(dir)?.filter_map(std::result::Result::ok) {
        if let Some(name) = entry.file_name().to_str()
            && (name == DATA_STEM || name.starts_with("file."))
        {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

    fn png() -> Vec<u8> {
        navak_agents::base64::decode(PNG_3X2).unwrap()
    }

    fn sid() -> SessionId {
        SessionId("0f7c2e5a-1111-4222-8333-944455556666".to_owned())
    }

    fn store(limits: AttachmentLimits) -> (tempfile::TempDir, AttachmentStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = AttachmentStore::new(dir.path().join("attachments"), limits);
        (dir, store)
    }

    fn piece<'a>(upload: Option<&'a str>, offset: u64, data: &'a [u8], last: bool) -> Piece<'a> {
        Piece {
            upload,
            name: Some("shot.png"),
            offset,
            data,
            last,
        }
    }

    #[test]
    fn a_picture_by_path_should_be_copied_and_described_from_its_bytes() {
        let (dir, store) = store(AttachmentLimits::default());
        let source = dir.path().join("photo.bin");
        fs::write(&source, png()).unwrap();

        let info = store.put_path(&sid(), &source, None).unwrap();

        assert_eq!(
            (
                info.kind,
                info.media_type.as_str(),
                info.width,
                info.height,
                info.name.as_str()
            ),
            (
                AttachmentKind::Image,
                "image/png",
                Some(3),
                Some(2),
                "photo.bin"
            )
        );
        let stored = store.get(&sid(), &info.id).unwrap();
        assert_eq!(fs::read(stored.path).unwrap(), png());
    }

    #[test]
    fn an_upload_in_pieces_should_be_pending_until_the_last_piece() {
        let (_dir, store) = store(AttachmentLimits::default());
        let bytes = png();
        let (first, rest) = bytes.split_at(10);

        let started = store
            .put_piece(&sid(), piece(None, 0, first, false))
            .unwrap();
        let unfinished = store.get(&sid(), &started.id);
        let done = store
            .put_piece(&sid(), piece(Some(&started.id), 10, rest, true))
            .unwrap();

        assert!(started.pending);
        assert!(matches!(unfinished, Err(AttachmentError::Conflict(_))));
        assert_eq!(
            (done.pending, done.kind, done.bytes),
            (false, AttachmentKind::Image, bytes.len() as u64)
        );
        assert_eq!(
            fs::read(store.get(&sid(), &done.id).unwrap().path).unwrap(),
            bytes
        );
    }

    #[test]
    fn a_piece_at_the_wrong_offset_or_after_the_end_should_be_refused() {
        let (_dir, store) = store(AttachmentLimits::default());
        let started = store
            .put_piece(&sid(), piece(None, 0, b"abc", false))
            .unwrap();

        let repeated = store.put_piece(&sid(), piece(Some(&started.id), 0, b"abc", false));
        store
            .put_piece(&sid(), piece(Some(&started.id), 3, b"d", true))
            .unwrap();
        let after_end = store.put_piece(&sid(), piece(Some(&started.id), 4, b"e", true));
        let unknown = store.put_piece(&sid(), piece(Some(&"0".repeat(32)), 0, b"x", true));

        assert!(matches!(repeated, Err(AttachmentError::Conflict(_))));
        assert!(matches!(after_end, Err(AttachmentError::Conflict(_))));
        assert!(matches!(unknown, Err(AttachmentError::NotFound(_))));
    }

    #[test]
    fn limits_of_file_picture_and_session_should_give_too_large() {
        let limits = AttachmentLimits {
            max_file_bytes: 100,
            max_image_bytes: 50,
            max_session_bytes: 150,
            ..AttachmentLimits::default()
        };
        let (_dir, store) = store(limits);
        let mut big_picture = png();
        big_picture.resize(60, 0);

        let picture = store.put_piece(&sid(), piece(None, 0, &big_picture, true));
        let file = store.put_piece(&sid(), piece(None, 0, &[b'x'; 101], true));
        store
            .put_piece(&sid(), piece(None, 0, &[b'x'; 100], true))
            .unwrap();
        let over_session = store.put_piece(&sid(), piece(None, 0, &[b'x'; 60], true));
        let grown = store
            .put_piece(&sid(), piece(None, 0, &[b'x'; 40], false))
            .unwrap();
        let grown_past = store.put_piece(&sid(), piece(Some(&grown.id), 40, &[b'x'; 20], true));

        for result in [picture, file, over_session, grown_past] {
            assert!(
                matches!(result, Err(AttachmentError::TooLarge(_))),
                "{result:?}"
            );
        }
        // A refused upload leaves nothing behind.
        assert!(matches!(
            store.get(&sid(), &grown.id),
            Err(AttachmentError::NotFound(_))
        ));
        assert_eq!(store.usage(Some(&sid())).bytes, 100);
    }

    #[test]
    fn deleting_a_session_and_sweeping_old_files_should_clean_up() {
        let (dir, store) = store(AttachmentLimits::default());
        let kept = store
            .put_piece(&sid(), piece(None, 0, b"new", true))
            .unwrap();
        let other = SessionId("other".to_owned());
        store.put_piece(&other, piece(None, 0, b"x", true)).unwrap();
        store
            .put_piece(&other, piece(None, 0, b"half", false))
            .unwrap();

        let later = SystemTime::now() + Duration::from_secs(2 * 60 * 60);
        let swept_pending = store.sweep(later);
        let much_later = SystemTime::now() + Duration::from_secs(8 * 24 * 60 * 60);
        store.remove_session(&sid()).unwrap();
        let swept_old = store.sweep(much_later);

        assert_eq!((swept_pending, swept_old), (1, 1));
        assert!(matches!(
            store.get(&sid(), &kept.id),
            Err(AttachmentError::NotFound(_))
        ));
        let left = fs::read_dir(dir.path().join("attachments"))
            .unwrap()
            .count();
        assert_eq!(left, 0, "empty session directories are removed");
    }

    #[test]
    fn names_should_be_cleaned_for_display() {
        assert_eq!(
            clean_name(r"C:\dir\report: final?.pdf"),
            "report_ final_.pdf"
        );
        assert_eq!(clean_name("../../.hidden. "), "hidden");
        assert_eq!(clean_name(""), "attachment");
        let long = format!("{}.pdf", "я".repeat(300));
        assert_eq!(clean_name(&long).chars().count(), MAX_NAME_CHARS);
    }

    #[cfg(windows)]
    #[test]
    fn device_names_should_be_recognised_in_every_form() {
        for name in [
            "CON",
            "nul .txt",
            "com1.log",
            "LPT\u{b9}",
            "Com\u{b3}.x",
            "aux",
        ] {
            assert!(is_device_name(name), "{name:?}");
        }
        for name in ["console", "com10", "lpt", "nul-ish.txt"] {
            assert!(!is_device_name(name), "{name:?}");
        }
    }

    #[test]
    fn the_bytes_should_live_under_a_fixed_name_whatever_the_client_called_them() {
        assert_eq!(data_file_name("Report.PDF"), "file.pdf");
        assert_eq!(data_file_name("con"), "file");
        assert_eq!(data_file_name("x.t xt"), "file");
    }

    #[test]
    fn ids_that_are_not_plain_names_should_never_reach_the_disk() {
        let (_dir, store) = store(AttachmentLimits::default());

        assert!(matches!(
            store.get(&sid(), r"..\..\x"),
            Err(AttachmentError::NotFound(_))
        ));
        assert!(store.session_dir(&SessionId(r"..\x".to_owned())).is_err());
        assert!(!store.remove(&sid(), "../x").unwrap());
    }

    #[cfg(unix)]
    use std::os::unix::fs::symlink as symlink_file;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file;

    #[cfg(unix)]
    fn junction(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A directory junction at `link` pointing to `target` (no privilege needed).
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let status = navak_win::spawn::command("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }

    #[test]
    fn a_redirected_session_directory_should_never_be_swept_or_deleted_into() {
        let (dir, store) = store(AttachmentLimits::default());
        let outside = dir.path().join("outside");
        fs::create_dir_all(outside.join("0123456789abcdef0123456789abcdef")).unwrap();
        fs::write(
            outside
                .join("0123456789abcdef0123456789abcdef")
                .join("keep.txt"),
            b"x",
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("attachments")).unwrap();
        junction(&store.session_dir(&sid()).unwrap(), &outside);

        let removed = store.remove(&sid(), "0123456789abcdef0123456789abcdef");
        let much_later = SystemTime::now() + Duration::from_secs(30 * 24 * 60 * 60);
        store.sweep(much_later);
        let _ = store.remove_session(&sid());

        assert!(
            outside
                .join("0123456789abcdef0123456789abcdef")
                .join("keep.txt")
                .exists(),
            "a file outside the store was deleted (remove gave {removed:?})"
        );
    }

    #[test]
    fn a_piece_into_a_redirected_session_directory_should_be_refused() {
        let (dir, store) = store(AttachmentLimits::default());
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(dir.path().join("attachments")).unwrap();
        junction(&store.session_dir(&sid()).unwrap(), &outside);

        let put = store.put_piece(&sid(), piece(None, 0, b"x", true));

        assert!(put.is_err(), "stored through a redirect: {put:?}");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn only_a_plain_local_file_path_should_be_imported() {
        let (dir, store) = store(AttachmentLimits::default());
        let source = dir.path().join("plain.txt");
        fs::write(&source, b"text").unwrap();
        let verbatim = PathBuf::from(format!(r"\\?\{}", source.display()));
        let refused = [
            verbatim,
            PathBuf::from(r"\\.\pipe\navak-no-such-pipe"),
            PathBuf::from(r"\\localhost\no-such-share\plain.txt"),
            PathBuf::from(r"\\.\NUL"),
        ];

        for path in &refused {
            let result = store.put_path(&sid(), path, None);
            assert!(
                matches!(result, Err(AttachmentError::BadRequest(_))),
                "{}: {result:?}",
                path.display()
            );
        }
        assert!(store.put_path(&sid(), &source, None).is_ok());
    }

    #[test]
    fn a_file_growing_during_the_copy_should_never_be_stored_past_the_limit() {
        let limits = AttachmentLimits {
            max_file_bytes: 1024 * 1024,
            ..AttachmentLimits::default()
        };
        let (dir, store) = store(limits);
        let source = dir.path().join("growing.log");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        for _ in 0..40 {
            fs::write(&source, b"start").unwrap();
            stop.store(false, std::sync::atomic::Ordering::SeqCst);
            let writer = {
                let source = source.clone();
                let stop = std::sync::Arc::clone(&stop);
                std::thread::spawn(move || {
                    let mut file = fs::OpenOptions::new().append(true).open(&source).unwrap();
                    let chunk = vec![b'x'; 512 * 1024];
                    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                        let _ = file.write_all(&chunk);
                    }
                })
            };
            let result = store.put_path(&sid(), &source, None);
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            writer.join().unwrap();
            if let Ok(info) = result {
                assert!(
                    info.bytes <= limits.max_file_bytes,
                    "stored {} bytes, the limit is {}",
                    info.bytes,
                    limits.max_file_bytes
                );
                store.remove(&sid(), &info.id).unwrap();
            }
        }
    }

    #[test]
    fn a_picture_signature_split_across_pieces_should_still_meet_the_picture_limit() {
        let limits = AttachmentLimits {
            max_image_bytes: 100,
            ..AttachmentLimits::default()
        };
        let (_dir, store) = store(limits);
        let mut picture = png();
        picture.resize(200, 0);

        for split in 1..16 {
            let (first, rest) = picture.split_at(split);
            let started = store
                .put_piece(&sid(), piece(None, 0, first, false))
                .unwrap();
            let done = store.put_piece(&sid(), piece(Some(&started.id), split as u64, rest, true));
            assert!(
                matches!(done, Err(AttachmentError::TooLarge(_))),
                "split at {split}: {done:?}"
            );
        }
    }

    #[test]
    fn parallel_pieces_at_the_same_offset_should_commit_exactly_one() {
        let (_dir, store) = store(AttachmentLimits::default());
        let store = std::sync::Arc::new(store);
        for _ in 0..20 {
            let started = store
                .put_piece(&sid(), piece(None, 0, b"head", false))
                .unwrap();
            let gate = std::sync::Arc::new(std::sync::Barrier::new(8));
            // All workers must exist before any joins: they meet at the gate.
            let mut workers = Vec::new();
            for n in 0..8u8 {
                let store = std::sync::Arc::clone(&store);
                let gate = std::sync::Arc::clone(&gate);
                let id = started.id.clone();
                workers.push(std::thread::spawn(move || {
                    let data = vec![b'a' + n; 64 * 1024];
                    gate.wait();
                    store
                        .put_piece(&sid(), piece(Some(&id), 4, &data, false))
                        .is_ok()
                }));
            }
            let mut accepted = 0;
            for worker in workers {
                if worker.join().unwrap() {
                    accepted += 1;
                }
            }
            let stored = store
                .put_piece(&sid(), piece(Some(&started.id), 4 + 64 * 1024, b"", true))
                .map(|info| info.bytes);
            assert_eq!(
                (accepted, stored.ok()),
                (1, Some(4 + 64 * 1024)),
                "more than one piece was written at the same offset"
            );
        }
    }

    #[test]
    fn a_device_like_name_should_still_store_the_bytes_in_a_plain_file() {
        let (_dir, store) = store(AttachmentLimits::default());

        for name in ["nul .txt", "COM\u{b9}.txt", "LPT\u{b2}", "con.tar.gz"] {
            let info = store
                .put_piece(
                    &sid(),
                    Piece {
                        upload: None,
                        name: Some(name),
                        offset: 0,
                        data: b"kept",
                        last: true,
                    },
                )
                .unwrap();
            let stored = store.get(&sid(), &info.id).unwrap();
            assert_eq!(
                fs::read(&stored.path).unwrap(),
                b"kept",
                "{name:?} went to {}",
                stored.path.display()
            );
        }
    }

    #[test]
    fn an_upload_after_the_session_was_deleted_should_be_refused_and_leave_nothing() {
        let (_dir, store) = store(AttachmentLimits::default());
        store.put_piece(&sid(), piece(None, 0, b"x", true)).unwrap();

        store.remove_session(&sid()).unwrap();
        let late = store.put_piece(&sid(), piece(None, 0, b"late", true));

        assert!(
            matches!(late, Err(AttachmentError::NotFound(_))),
            "{late:?}"
        );
        assert!(!store.session_dir(&sid()).unwrap().exists());
    }

    fn entries(store: &AttachmentStore, session: &SessionId) -> usize {
        fs::read_dir(store.session_dir(session).unwrap()).map_or(0, Iterator::count)
    }

    #[test]
    fn empty_and_unfinished_uploads_should_count_against_the_entry_limits() {
        let limits = AttachmentLimits {
            max_session_entries: 3,
            max_session_pending: 1,
            ..AttachmentLimits::default()
        };
        let (_dir, store) = store(limits);
        store.put_piece(&sid(), piece(None, 0, b"", false)).unwrap();

        let second_pending = store.put_piece(&sid(), piece(None, 0, b"", false));
        store.put_piece(&sid(), piece(None, 0, b"", true)).unwrap();
        store.put_piece(&sid(), piece(None, 0, b"", true)).unwrap();
        let fourth = store.put_piece(&sid(), piece(None, 0, b"", true));

        assert!(matches!(second_pending, Err(AttachmentError::TooLarge(_))));
        assert!(matches!(fourth, Err(AttachmentError::TooLarge(_))));
        assert_eq!(
            entries(&store, &sid()),
            3,
            "a refused upload left a directory"
        );
    }

    #[test]
    fn the_store_limit_should_hold_across_sessions() {
        let limits = AttachmentLimits {
            max_store_bytes: 100,
            ..AttachmentLimits::default()
        };
        let (_dir, store) = store(limits);
        let other = SessionId("other".to_owned());
        store
            .put_piece(&sid(), piece(None, 0, &[b'x'; 80], true))
            .unwrap();

        let over = store.put_piece(&other, piece(None, 0, &[b'x'; 30], true));

        assert!(
            matches!(over, Err(AttachmentError::TooLarge(_))),
            "{over:?}"
        );
        assert_eq!(entries(&store, &other), 0);
    }

    #[test]
    fn the_agent_should_only_get_a_plain_session_directory_inside_the_store() {
        let (dir, store) = store(AttachmentLimits::default());
        let plain = store.agent_dir(&sid()).unwrap();
        let other = SessionId("other".to_owned());
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        junction(&store.session_dir(&other).unwrap(), &outside);

        let redirected = store.agent_dir(&other);

        assert_eq!(plain, store.session_dir(&sid()).unwrap());
        assert!(
            matches!(redirected, Err(AttachmentError::BadRequest(_))),
            "{redirected:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_path_through_a_directory_link_should_be_refused() {
        let (dir, store) = store(AttachmentLimits::default());
        let source_dir = dir.path().join("source");
        fs::create_dir(&source_dir).unwrap();
        fs::write(source_dir.join("sample"), b"sample").unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(source_dir, &alias).unwrap();
        assert!(matches!(
            store.put_path(&sid(), &alias.join("sample"), None),
            Err(AttachmentError::BadRequest(_))
        ));
        assert!(!store.session_dir(&sid()).unwrap().exists());
    }

    #[test]
    fn a_linked_source_file_should_not_be_imported() {
        let (dir, store) = store(AttachmentLimits::default());
        let target = dir.path().join("target.txt");
        fs::write(&target, b"secret").unwrap();
        let link = dir.path().join("link.txt");
        // File links need a privilege a test may not have; then there is nothing to check.
        if symlink_file(&target, &link).is_err() {
            return;
        }

        let imported = store.put_path(&sid(), &link, None);

        assert!(
            matches!(imported, Err(AttachmentError::BadRequest(_))),
            "{imported:?}"
        );
    }

    const MESSAGE: &str = "6a1f0c2e-3b4d-4e5f-8a9b-0c1d2e3f4a5b";

    #[test]
    fn a_sent_picture_should_be_found_by_its_message_and_place() {
        let (dir, store) = store(AttachmentLimits::default());
        let source = dir.path().join("photo.png");
        fs::write(&source, png()).unwrap();
        let first = store.put_path(&sid(), &source, None).unwrap();
        let second = store.put_path(&sid(), &source, None).unwrap();
        // The same picture twice, then the other one.
        let order = [first.id.clone(), first.id, second.id.clone()];
        store.mark_sent(&sid(), MESSAGE, &order).unwrap();

        for (index, id) in order.iter().enumerate() {
            let found = store.sent_picture(&sid(), MESSAGE, index).unwrap().unwrap();
            assert_eq!(&found.info.id, id);
            assert_eq!(fs::read(&found.path).unwrap(), png());
        }
        assert_eq!(store.sent_picture(&sid(), MESSAGE, 3).unwrap(), None);
        let other = "6a1f0c2e-3b4d-4e5f-8a9b-000000000000";
        assert_eq!(store.sent_picture(&sid(), other, 0).unwrap(), None);
        // Gone with the attachment.
        store.remove(&sid(), &second.id).unwrap();
        assert_eq!(store.sent_picture(&sid(), MESSAGE, 2).unwrap(), None);
    }

    #[test]
    fn a_message_id_that_is_not_a_uuid_should_find_and_mark_nothing() {
        let (dir, store) = store(AttachmentLimits::default());
        let source = dir.path().join("photo.png");
        fs::write(&source, png()).unwrap();
        let info = store.put_path(&sid(), &source, None).unwrap();
        let hostile = r"..\..\..\..\..\..\..\..\..\..\..\..\x";
        assert!(matches!(
            store.mark_sent(&sid(), hostile, std::slice::from_ref(&info.id)),
            Err(AttachmentError::BadRequest(_))
        ));
        store
            .mark_sent(&sid(), MESSAGE, std::slice::from_ref(&info.id))
            .unwrap();
        assert_eq!(store.sent_picture(&sid(), hostile, 0).unwrap(), None);
        assert_eq!(store.sent_picture(&sid(), "*", 0).unwrap(), None);
    }

    #[test]
    fn a_sent_file_that_is_not_a_picture_should_not_be_served_as_one() {
        let (dir, store) = store(AttachmentLimits::default());
        let source = dir.path().join("notes.txt");
        fs::write(&source, b"hello").unwrap();
        let info = store.put_path(&sid(), &source, None).unwrap();
        store
            .mark_sent(&sid(), MESSAGE, std::slice::from_ref(&info.id))
            .unwrap();
        assert_eq!(store.sent_picture(&sid(), MESSAGE, 0).unwrap(), None);
    }

    /// A sent picture whose data entry the store finds through `found.path`.
    fn sent(store: &AttachmentStore, dir: &Path) -> StoredAttachment {
        let source = dir.join("photo.png");
        fs::write(&source, png()).unwrap();
        let info = store.put_path(&sid(), &source, None).unwrap();
        store
            .mark_sent(&sid(), MESSAGE, std::slice::from_ref(&info.id))
            .unwrap();
        store.sent_picture(&sid(), MESSAGE, 0).unwrap().unwrap()
    }

    #[test]
    fn a_sent_picture_whose_data_went_missing_should_be_a_miss_not_a_failure() {
        let (dir, store) = store(AttachmentLimits::default());
        let found = sent(&store, dir.path());
        fs::remove_file(&found.path).unwrap();

        let again = store.sent_picture(&sid(), MESSAGE, 0);

        assert!(
            matches!(again, Ok(None)),
            "a marked attachment without data failed the lookup: {again:?}"
        );
    }

    #[test]
    fn a_sent_picture_linked_outside_the_store_should_not_be_opened() {
        #[cfg(windows)]
        use std::os::windows::fs::OpenOptionsExt as _;
        let (dir, store) = store(AttachmentLimits::default());
        let found = sent(&store, dir.path());
        let outside = dir.path().join("outside.png");
        fs::write(&outside, png()).unwrap();
        fs::remove_file(&found.path).unwrap();
        // File links need a privilege a test may not have; then there is nothing to check.
        if symlink_file(&outside, &found.path).is_err() {
            return;
        }
        // Held without sharing: any attempt to open it through the link fails.
        #[cfg(windows)]
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&outside)
            .unwrap();

        let again = store.sent_picture(&sid(), MESSAGE, 0);

        assert!(
            matches!(again, Ok(None)),
            "the store opened a file outside it before checking the entry: {again:?}"
        );
    }
}
