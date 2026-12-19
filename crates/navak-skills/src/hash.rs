//! Content hash of a skill folder, as the `skills` CLI records it in `skills-lock.json`
//! (version 2).
//!
//! Every file except `metadata.json` files and the `.git`, `__pycache__` and
//! `__pypackages__` folders; paths relative to the skill folder with `/`; CRLF turned
//! into LF in files without a NUL byte; files sorted by the UTF-8 bytes of their paths;
//! `path NUL length NUL content` of each fed into one SHA-256; lowercase hex.

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::fsutil::{self, Links, WalkOptions};
use crate::skill::{EntryKind, ReadLimits, SkillFile, read_limited};

/// Folders the hash leaves out.
pub const EXCLUDED_DIRS: [&str; 3] = [".git", "__pycache__", "__pypackages__"];

/// Whether a relative path is left out of the hash.
pub fn is_excluded(rel: &str) -> bool {
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return part == "metadata.json";
        }
        if EXCLUDED_DIRS.contains(&part) {
            return true;
        }
    }
    false
}

/// Hashes `(path, bytes)` pairs. Excluded paths are skipped; order does not matter.
pub fn content_hash<'a, I>(files: I) -> String
where
    I: IntoIterator<Item = (&'a str, &'a [u8])>,
{
    let mut list: Vec<(&str, &[u8])> = files.into_iter().filter(|(p, _)| !is_excluded(p)).collect();
    list.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut hasher = Sha256::new();
    for (path, bytes) in list {
        let normalized;
        let content: &[u8] = if bytes.contains(&0) {
            bytes
        } else {
            normalized = crlf_to_lf(bytes);
            &normalized
        };
        hasher.update(path.as_bytes());
        hasher.update([0u8]);
        hasher.update(content.len().to_string().as_bytes());
        hasher.update([0u8]);
        hasher.update(content);
    }
    to_hex(&hasher.finalize())
}

/// Hashes the loaded files of a skill.
///
/// # Errors
/// [`Error::Limit`] when a file that counts is a link or was not loaded: the hash would be
/// wrong without it.
pub fn hash_files(files: &[SkillFile]) -> Result<String> {
    let mut pairs = Vec::with_capacity(files.len());
    for f in files {
        if is_excluded(&f.path) {
            continue;
        }
        match (&f.kind, &f.contents) {
            (EntryKind::File, Some(bytes)) => pairs.push((f.path.as_str(), bytes.as_slice())),
            _ => {
                return Err(Error::Limit(format!(
                    "{} was not loaded and cannot be hashed",
                    f.path
                )));
            }
        }
    }
    Ok(content_hash(pairs))
}

/// Hashes a folder on disk. A link counts as what it points to when that stays inside the
/// folder and outside `.git`; other links are left out, as the `skills` CLI does for a
/// local source.
///
/// # Errors
/// [`Error::Io`] when the folder or a file cannot be read, [`Error::Limit`] past `limits`.
pub fn hash_dir(dir: &Path, limits: &ReadLimits) -> Result<String> {
    let root = std::fs::canonicalize(dir).map_err(|e| Error::io(dir, e))?;
    let (entries, notes) = fsutil::walk(
        dir,
        &WalkOptions {
            max_depth: limits.max_depth,
            max_entries: limits.max_files.saturating_add(1),
            links: Links::FollowWithin(root),
            skip_dirs: &EXCLUDED_DIRS,
        },
    )?;
    if entries.len() > limits.max_files || !notes.is_empty() {
        return Err(Error::Limit(format!(
            "{} could not be read whole",
            dir.display()
        )));
    }
    let mut loaded = Vec::with_capacity(entries.len());
    let mut total: u64 = 0;
    for e in &entries {
        if is_excluded(&e.rel) || e.kind != EntryKind::File {
            continue;
        }
        let bytes = read_limited(&e.path, limits.max_file_bytes)
            .map_err(|err| Error::io(&e.path, err))?
            .ok_or_else(|| Error::Limit(format!("{} is too large", e.rel)))?;
        total = total.saturating_add(bytes.len() as u64);
        if total > limits.max_total_bytes {
            return Err(Error::Limit("skill folder is too large".into()));
        }
        loaded.push((e.rel.clone(), bytes));
    }
    Ok(content_hash(
        loaded.iter().map(|(p, b)| (p.as_str(), b.as_slice())),
    ))
}

fn crlf_to_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[usize::from(b >> 4)] as char);
        s.push(DIGITS[usize::from(b & 0x0f)] as char);
    }
    s
}
