//! What the index holds of each transcript: how far it was read, and how to tell an
//! appended file from a replaced one.
//!
//! The record is a JSON file next to the index. It carries the stamp of the index commit
//! it matches; at the start of a pass a different stamp in the index (a crash between
//! the commit and the record, an index deleted by hand) means the two disagree, and the
//! index is cleared and built again rather than risk documents twice.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Format of the record; another one is read as empty, which rebuilds the index.
const STATE_VERSION: u32 = 1;

/// Bytes at the start of a file whose hash tells the same file from a replaced one.
pub(crate) const HEAD_BYTES: u64 = 4096;

/// The record of the whole index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct State {
    /// [`STATE_VERSION`].
    pub(crate) version: u32,
    /// Stamp of the index commit this record matches.
    pub(crate) opstamp: u64,
    /// Transcripts by full path.
    pub(crate) files: BTreeMap<String, FileState>,
}

/// One transcript in the index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileState {
    /// `claude` or `codex`.
    pub(crate) agent: String,
    /// The agent's id of the conversation; the index's session key.
    pub(crate) session: String,
    /// The session's working folder, once known.
    pub(crate) project: String,
    /// Size when last looked at.
    pub(crate) size: u64,
    /// Modification time when last looked at, Unix milliseconds.
    pub(crate) mtime: i64,
    /// Where the first line not yet read starts.
    pub(crate) offset: u64,
    /// Hash chain of complete raw lines up to offset. Legacy records have no seal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prefix_seal: Option<[u8; 32]>,
    /// Identity from the same open handle as the bytes; a new file can copy a whole prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) file_identity: Option<[u8; 24]>,
    /// Recovery observed an unfinished line. Skip it as a whole when completed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) skip_partial: bool,
    /// How many bytes at the start [`FileState::head_hash`] covers.
    pub(crate) head_len: u64,
    /// Hash of the first `head_len` bytes.
    pub(crate) head_hash: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            opstamp: 0,
            files: BTreeMap::new(),
        }
    }
}

impl State {
    /// An empty record in the current offsets format.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Reads the record; a missing, unreadable or foreign one is empty.
    pub(crate) fn load(path: &Path) -> Self {
        Self::read(path).ok().flatten().unwrap_or_default()
    }

    pub(super) fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(text) = super::local::read_file(path, None)? else {
            return Ok(None);
        };
        let state: Self = serde_json::from_slice(&text).map_err(|_| io::ErrorKind::InvalidData)?;
        if state.version != STATE_VERSION {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(state))
    }

    /// Writes the record whole: to a side file first, then over the old one, so a crash
    /// leaves either the old record or the new one.
    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        let text = serde_json::to_vec(self).map_err(io::Error::other)?;
        super::history::replace(path, &text)
    }
}

/// FNV-1a of the first `len` bytes of `path`; `None` when the file has fewer.
pub(crate) fn head_hash(path: &Path, len: u64) -> io::Result<Option<u64>> {
    let mut buf = Vec::new();
    fs::File::open(path)?.take(len).read_to_end(&mut buf)?;
    if (buf.len() as u64) < len {
        return Ok(None);
    }
    Ok(Some(fnv1a(&buf)))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_record_reads_back_and_a_foreign_one_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert_eq!(State::default().version, STATE_VERSION);
        let mut state = State::new();
        state.opstamp = 9;
        state.files.insert(
            "a".into(),
            FileState {
                size: 3,
                ..FileState::default()
            },
        );
        state.save(&path).unwrap();
        assert_eq!(State::load(&path), state);

        fs::write(&path, b"{\"version\":99,\"opstamp\":1,\"files\":{}}").unwrap();
        assert_eq!(State::load(&path), State::new());
        fs::write(&path, b"not json").unwrap();
        assert_eq!(State::load(&path), State::new());
    }

    #[test]
    fn the_head_hash_needs_the_whole_head() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        fs::write(&path, b"abcdef").unwrap();
        assert_eq!(head_hash(&path, 10).unwrap(), None);
        let a = head_hash(&path, 3).unwrap();
        fs::write(&path, b"abcXYZ").unwrap();
        assert_eq!(head_hash(&path, 3).unwrap(), a);
        fs::write(&path, b"xbcdef").unwrap();
        assert_ne!(head_hash(&path, 3).unwrap(), a);
    }
}
