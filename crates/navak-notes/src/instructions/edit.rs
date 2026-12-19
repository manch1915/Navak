//! Reading and saving one instruction file.

use std::path::{Path, PathBuf};

use super::walk::has_md_extension;
use crate::text::{self, Fingerprint, LineEnding, TextDoc};
use crate::{Error, TextFilter};

/// Largest instruction file the editor opens: Claude Code skips larger files anyway.
pub const MAX_EDIT_BYTES: u64 = 4 * 1024 * 1024;

/// Folders instruction files may be opened for editing and saved in.
///
/// A type of its own so that the wider set of folders a preview may read
/// ([`super::ReadRoots`], which can hold the root of a drive) can never be passed where a
/// write is allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRoots(Vec<PathBuf>);

impl WriteRoots {
    /// The given folders. Each must be absolute and below the root of its drive: a drive
    /// root, a relative path or a path with `.` or `..` steps is refused.
    pub fn new(roots: Vec<PathBuf>) -> Result<Self, Error> {
        for root in &roots {
            text::check_absolute(root)?;
            if root.parent().is_none() {
                return Err(Error::not_allowed(root, "the root of a drive"));
            }
        }
        Ok(Self(roots))
    }

    /// The folders.
    pub fn as_slice(&self) -> &[PathBuf] {
        &self.0
    }
}

fn check(path: &Path, roots: &WriteRoots) -> Result<PathBuf, Error> {
    if !has_md_extension(path) {
        return Err(Error::not_allowed(path, "not a markdown file"));
    }
    text::check_writable(path, roots.as_slice())
}

/// Reads an instruction file inside one of `roots`. The text goes through `filter`; if
/// that changes it, [`TextDoc::masked`] is set and the text is for showing only.
pub fn read_file(
    path: &Path,
    roots: &WriteRoots,
    filter: &dyn TextFilter,
) -> Result<TextDoc, Error> {
    let checked = check(path, roots)?;
    let mut doc = text::read_doc(&checked, MAX_EDIT_BYTES)?;
    doc.path = path.to_owned();
    let shown = filter.apply(&doc.text);
    if shown != doc.text {
        doc.text = shown.into_owned();
        doc.masked = true;
    }
    Ok(doc)
}

/// Saves `text` to an instruction file inside one of `roots`.
///
/// With `expected`, the file must still have that fingerprint (else [`Error::Conflict`]);
/// its line endings and byte order mark are kept. With `None` the file must not exist yet
/// and is created with `\n` line ends and no byte order mark; missing folders inside the
/// root are created. The write is atomic. Returns the file as saved.
pub fn save_file(
    path: &Path,
    roots: &WriteRoots,
    text: &str,
    expected: Option<&Fingerprint>,
) -> Result<TextDoc, Error> {
    let checked = check(path, roots)?;
    let (line_ending, bom) = match expected {
        Some(fp) => {
            let current = text::read_doc(&checked, MAX_EDIT_BYTES).map_err(|e| match e {
                Error::NotFound(_) => Error::Conflict(path.to_owned()),
                other => other,
            })?;
            if current.fingerprint != *fp {
                return Err(Error::Conflict(path.to_owned()));
            }
            (current.line_ending, current.bom)
        }
        None => (LineEnding::Lf, false),
    };
    let bytes = text::encode(text, line_ending, bom);
    if bytes.len() as u64 > MAX_EDIT_BYTES {
        return Err(Error::TooLarge {
            path: path.to_owned(),
            size: bytes.len() as u64,
            limit: MAX_EDIT_BYTES,
        });
    }
    let fingerprint = text::write_atomic(&checked, &bytes, expected, MAX_EDIT_BYTES)?;
    let (text, line_ending, bom) =
        text::decode(&bytes).map_err(|text::NotUtf8| Error::NotUtf8(path.to_owned()))?;
    Ok(TextDoc {
        path: path.to_owned(),
        text,
        line_ending,
        bom,
        fingerprint,
        masked: false,
    })
}
