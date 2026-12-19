//! Text files: fingerprints, line endings, the byte order mark, path checks and atomic
//! writes shared by both modules.

use std::fmt;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf, Prefix};

use std::fmt::Write as _;

use crate::Error;

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// The SHA-256 of a file's bytes exactly as they are on disk.
///
/// A save passes the fingerprint it read; the save goes through only while the file
/// still has it, so a change made meanwhile by an agent, an editor or a notes server is
/// never overwritten.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint(String);

impl Fingerprint {
    /// The fingerprint of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
        let mut hex = String::with_capacity(64);
        for byte in digest.as_ref() {
            let _ = write!(hex, "{byte:02x}");
        }
        Self(hex)
    }

    /// The fingerprint as 64 lowercase hex digits, for sending over the protocol.
    pub fn as_hex(&self) -> &str {
        &self.0
    }

    /// Takes a fingerprint back from [`Fingerprint::as_hex`]; `None` for anything that is
    /// not 64 hex digits.
    pub fn from_hex(hex: &str) -> Option<Self> {
        (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| Self(hex.to_ascii_lowercase()))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({})", self.0.get(..12).unwrap_or(&self.0))
    }
}

/// How lines end in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    /// `\n` only (also a file with a single line or none).
    Lf,
    /// `\r\n` only. The text is handed out with `\n` and written back with `\r\n`.
    Crlf,
    /// Both kinds. The text is handed out and written back exactly as it is.
    Mixed,
}

/// A text file as read: its text, how it was stored and its [`Fingerprint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDoc {
    /// The path that was read.
    pub path: PathBuf,
    /// The text without the byte order mark; lines end in `\n` unless
    /// [`TextDoc::line_ending`] is [`LineEnding::Mixed`].
    pub text: String,
    /// How lines ended on disk; a save writes them back the same way.
    pub line_ending: LineEnding,
    /// Whether the file started with a UTF-8 byte order mark; a save keeps it.
    pub bom: bool,
    /// The fingerprint of the bytes on disk, to pass back when saving.
    pub fingerprint: Fingerprint,
    /// Whether [`TextDoc::text`] went through a filter that changed it (secrets masked):
    /// it then differs from the file and must not be saved back as the file's text.
    pub masked: bool,
}

/// Why bytes could not be taken as text.
pub(crate) struct NotUtf8;

/// Splits off the byte order mark and line endings.
pub(crate) fn decode(bytes: &[u8]) -> Result<(String, LineEnding, bool), NotUtf8> {
    let (bom, body) = match bytes.strip_prefix(BOM) {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let text = std::str::from_utf8(body).map_err(|_| NotUtf8)?;
    let crlf = text.matches("\r\n").count();
    let ending = if crlf == 0 {
        LineEnding::Lf
    } else if crlf == text.matches('\n').count() {
        LineEnding::Crlf
    } else {
        LineEnding::Mixed
    };
    let text = if ending == LineEnding::Crlf {
        text.replace("\r\n", "\n")
    } else {
        text.to_owned()
    };
    Ok((text, ending, bom))
}

/// Turns text back into the bytes of a file stored with `ending` and `bom`.
pub(crate) fn encode(text: &str, ending: LineEnding, bom: bool) -> Vec<u8> {
    let body = match ending {
        LineEnding::Crlf => text.replace("\r\n", "\n").replace('\n', "\r\n"),
        LineEnding::Lf | LineEnding::Mixed => text.to_owned(),
    };
    let mut out = Vec::with_capacity(body.len() + 3);
    if bom {
        out.extend_from_slice(BOM);
    }
    out.extend_from_slice(body.as_bytes());
    out
}

/// Reads at most `limit` bytes of a regular file; a larger file is an error.
/// Reads at most the first `head` bytes of a text file, as a [`TextDoc`] of that start.
/// A character cut by the end of the read is dropped; any other invalid UTF-8 is
/// [`Error::NotUtf8`]. The fingerprint is of the bytes read.
pub(crate) fn read_head(path: &Path, head: u64) -> Result<TextDoc, Error> {
    let meta = fs::symlink_metadata(path).map_err(|e| Error::io(path, e))?;
    if meta.file_type().is_symlink() {
        return Err(Error::not_allowed(path, "a link"));
    }
    if !meta.is_file() {
        return Err(Error::not_allowed(path, "not a file"));
    }
    let file = fs::File::open(path).map_err(|e| Error::io(path, e))?;
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len().min(head)).unwrap_or(0));
    file.take(head)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io(path, e))?;
    if let Err(err) = std::str::from_utf8(&bytes)
        && err.error_len().is_none()
    {
        bytes.truncate(err.valid_up_to());
    }
    let fingerprint = Fingerprint::of(&bytes);
    let (text, line_ending, bom) =
        decode(&bytes).map_err(|NotUtf8| Error::NotUtf8(path.to_owned()))?;
    Ok(TextDoc {
        path: path.to_owned(),
        text,
        line_ending,
        bom,
        fingerprint,
        masked: false,
    })
}

pub(crate) fn read_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, Error> {
    let meta = fs::symlink_metadata(path).map_err(|e| Error::io(path, e))?;
    if meta.file_type().is_symlink() {
        return Err(Error::not_allowed(path, "a link"));
    }
    if !meta.is_file() {
        return Err(Error::not_allowed(path, "not a file"));
    }
    if meta.len() > limit {
        return Err(Error::TooLarge {
            path: path.to_owned(),
            size: meta.len(),
            limit,
        });
    }
    let file = fs::File::open(path).map_err(|e| Error::io(path, e))?;
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    // The file may grow after the size check; never read more than the limit.
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io(path, e))?;
    if bytes.len() as u64 > limit {
        return Err(Error::TooLarge {
            path: path.to_owned(),
            size: bytes.len() as u64,
            limit,
        });
    }
    Ok(bytes)
}

/// Reads a text file into a [`TextDoc`].
pub(crate) fn read_doc(path: &Path, limit: u64) -> Result<TextDoc, Error> {
    let bytes = read_bytes(path, limit)?;
    let fingerprint = Fingerprint::of(&bytes);
    let (text, line_ending, bom) =
        decode(&bytes).map_err(|NotUtf8| Error::NotUtf8(path.to_owned()))?;
    Ok(TextDoc {
        path: path.to_owned(),
        text,
        line_ending,
        bom,
        fingerprint,
        masked: false,
    })
}

/// Windows device names that cannot be used as a file name, with or without an extension.
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3",
    "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Whether `name` is a Windows device name (`CON`, `con.md`, `COM1 .txt` and so on).
pub(crate) fn is_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) || {
        // Superscript digits do not fold with `eq_ignore_ascii_case`.
        let upper = stem.to_uppercase();
        RESERVED.contains(&upper.as_str())
    }
}

/// Checks one name of a path: not empty, no characters Windows refuses or reads specially,
/// no device name, no trailing dot or space.
pub(crate) fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Err("an empty or parent step");
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        return Err("a character Windows does not allow in a name");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("a name ending in a dot or a space");
    }
    if is_reserved_name(name) {
        return Err("a Windows device name");
    }
    Ok(())
}

/// Checks an absolute path as text: a local drive, no `.` or `..` steps, every name valid.
pub(crate) fn check_absolute(path: &Path) -> Result<(), Error> {
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
            _ => return Err(Error::not_allowed(path, "not on a local drive")),
        },
        // Paths without a drive are accepted where the platform has none.
        Some(Component::RootDir) if !cfg!(windows) => {}
        _ => return Err(Error::not_allowed(path, "not an absolute path")),
    }
    for component in components {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                let name = name
                    .to_str()
                    .ok_or_else(|| Error::not_allowed(path, "a name that is not Unicode"))?;
                check_name(name).map_err(|reason| Error::not_allowed(path, reason))?;
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(Error::not_allowed(path, "a `.` or `..` step"));
            }
        }
    }
    Ok(())
}

/// The canonical form of `path`, or of its nearest existing ancestor with the missing
/// names appended. Links on the existing part are resolved by the system.
pub(crate) fn canonical_or_planned(path: &Path) -> Result<PathBuf, Error> {
    let mut existing = path;
    let mut missing = Vec::new();
    loop {
        match fs::canonicalize(existing) {
            Ok(canonical) => {
                let mut out = canonical;
                for name in missing.iter().rev() {
                    out.push(name);
                }
                return Ok(out);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let name = existing
                    .file_name()
                    .ok_or_else(|| Error::not_allowed(path, "no existing folder above it"))?;
                missing.push(name.to_owned());
                existing = existing
                    .parent()
                    .ok_or_else(|| Error::not_allowed(path, "no existing folder above it"))?;
            }
            Err(e) => return Err(Error::io(path, e)),
        }
    }
}

/// Canonical forms of the roots that exist; roots that do not exist are left out.
pub(crate) fn canonical_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .collect()
}

/// Checks that `path` may be written: absolute and clean as text, inside one of `roots`
/// once links are resolved, and not itself a link. Returns the canonical path to write.
pub(crate) fn check_writable(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, Error> {
    check_absolute(path)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(Error::not_allowed(path, "a link"));
        }
        if !meta.is_file() {
            return Err(Error::not_allowed(path, "not a file"));
        }
    }
    let planned = canonical_or_planned(path)?;
    let roots = canonical_roots(roots);
    if !roots.iter().any(|root| planned.starts_with(root)) {
        return Err(Error::not_allowed(path, "outside the allowed folders"));
    }
    Ok(planned)
}

/// Writes `bytes` to `path` through a temporary file and a rename, if the file still has
/// the fingerprint `expected` (or, with `None`, does not exist yet). Creates missing
/// folders. The caller has checked the path.
pub(crate) fn write_atomic(
    path: &Path,
    bytes: &[u8],
    expected: Option<&Fingerprint>,
    limit: u64,
) -> Result<Fingerprint, Error> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::not_allowed(path, "no parent folder"))?;
    ensure_unchanged(path, expected, limit)?;
    fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".navak-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|e| Error::io(parent, e))?;
    temp.write_all(bytes)
        .map_err(|e| Error::io(temp.path(), e))?;
    temp.as_file().sync_all().map_err(|e| Error::io(path, e))?;
    match expected {
        None => {
            temp.persist_noclobber(path).map_err(|e| {
                if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                    Error::Conflict(path.to_owned())
                } else {
                    Error::io(path, e.error)
                }
            })?;
        }
        Some(_) => {
            // Checked again right before the rename to keep the window for a lost change
            // as small as the file system allows.
            ensure_unchanged(path, expected, limit)?;
            temp.persist(path).map_err(|e| Error::io(path, e.error))?;
        }
    }
    Ok(Fingerprint::of(bytes))
}

/// Fails with [`Error::Conflict`] unless the file has `expected` (or is absent for `None`).
/// Reads at most `limit` bytes: a larger file is [`Error::TooLarge`].
fn ensure_unchanged(path: &Path, expected: Option<&Fingerprint>, limit: u64) -> Result<(), Error> {
    let Some(fp) = expected else {
        // A new file: anything at the path, whatever its size, is a conflict.
        return match fs::symlink_metadata(path) {
            Ok(_) => Err(Error::Conflict(path.to_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io(path, e)),
        };
    };
    match read_bytes(path, limit) {
        Ok(bytes) if Fingerprint::of(&bytes) == *fp => Ok(()),
        Ok(_) | Err(Error::NotFound(_)) => Err(Error::Conflict(path.to_owned())),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_and_encode_round_trip_every_storage() {
        for bytes in [
            &b"a\nb\n"[..],
            b"a\r\nb\r\n",
            b"\xEF\xBB\xBFa\r\nb",
            b"a\r\nb\nc",
            b"",
        ] {
            let Ok((text, ending, bom)) = decode(bytes) else {
                panic!("valid text");
            };
            assert_eq!(encode(&text, ending, bom), bytes);
        }
    }

    #[test]
    fn crlf_text_is_handed_out_with_lf() {
        let Ok((text, ending, bom)) = decode(b"\xEF\xBB\xBFx\r\ny\r\n") else {
            panic!("valid text");
        };
        assert_eq!(text, "x\ny\n");
        assert_eq!(ending, LineEnding::Crlf);
        assert!(bom);
        assert_eq!(
            encode("x\ny\nz\n", ending, bom),
            b"\xEF\xBB\xBFx\r\ny\r\nz\r\n"
        );
    }

    #[test]
    fn reserved_names_are_found_with_any_case_and_extension() {
        for name in [
            "CON", "con.md", "Nul.txt", "COM1", "lpt9.md", "COM¹", "AUX .md",
        ] {
            assert!(is_reserved_name(name), "{name}");
        }
        for name in ["CONSOLE", "con-notes.md", "COM10", "заметка"] {
            assert!(!is_reserved_name(name), "{name}");
        }
    }

    #[test]
    fn n6_the_unchanged_check_reads_no_more_than_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.md");
        let bytes = vec![b'x'; 100];
        fs::write(&path, &bytes).unwrap();
        let fp = Fingerprint::of(&bytes);
        assert!(ensure_unchanged(&path, Some(&fp), 1_000).is_ok());
        let err = ensure_unchanged(&path, Some(&fp), 10);
        assert!(
            matches!(err, Err(Error::TooLarge { .. })),
            "a file over the limit must not be read whole: {err:?}"
        );
        // The write path refuses it too and leaves the file alone.
        let err = write_atomic(&path, b"new", Some(&fp), 10);
        assert!(matches!(err, Err(Error::TooLarge { .. })), "{err:?}");
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn fingerprint_hex_round_trips() {
        let fp = Fingerprint::of(b"abc");
        assert_eq!(
            fp.as_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Fingerprint::from_hex(fp.as_hex()), Some(fp));
        assert_eq!(Fingerprint::from_hex("xyz"), None);
    }
}
