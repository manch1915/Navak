//! Walking the notes folder.

use std::fs;
use std::path::{Path, PathBuf};

use super::{MemoryDir, Note};
use crate::Error;

/// Folders never walked, besides hidden ones (`.git`, `.obsidian`, `.basic-memory` …).
const SERVICE_DIRS: &[&str] = &["node_modules", "__pycache__"];

/// Limits for [`MemoryDir::scan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanLimits {
    /// Notes read at most; the walk stops there.
    pub max_files: usize,
    /// A larger note is skipped.
    pub max_file_bytes: u64,
    /// Folder levels below the notes folder.
    pub max_depth: usize,
    /// Folders walked at most, the notes folder included.
    pub max_dirs: usize,
    /// Entries read from one folder at most (files and folders, hidden ones included).
    pub max_entries_per_dir: usize,
    /// Bytes read by one walk at most, all notes together; the walk stops there.
    pub max_total_bytes: u64,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_files: 20_000,
            max_file_bytes: 1024 * 1024,
            max_depth: 16,
            max_dirs: 5_000,
            max_entries_per_dir: 50_000,
            max_total_bytes: 256 * 1024 * 1024,
        }
    }
}

/// Why a note was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// Larger than [`ScanLimits::max_file_bytes`].
    TooLarge(u64),
    /// Not UTF-8 text.
    NotUtf8,
    /// A link; links are not followed.
    Link,
    /// Could not be read.
    Unreadable,
}

/// A markdown file the walk did not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// Path from the notes folder, `/` between names.
    pub rel_path: String,
    /// Why.
    pub reason: SkipReason,
}

/// What a walk found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    /// Notes, sorted by path.
    pub notes: Vec<Note>,
    /// Markdown files that were not read.
    pub skipped: Vec<Skipped>,
    /// Whether a limit stopped the walk (more files or deeper folders exist).
    pub limited: bool,
}

/// How much of each note a walk reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// The whole file.
    Whole,
    /// Only the first bytes: enough for the front matter and the first heading of a list,
    /// without holding the bodies. The [`Note`] then carries only that start of the text,
    /// and its fingerprint is of those bytes, not of the file.
    Head(u64),
}

/// What [`MemoryDir::walk_notes`] reports besides the notes it handed over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkReport {
    /// Notes handed to the visitor.
    pub notes: usize,
    /// Markdown files that were not read.
    pub skipped: Vec<Skipped>,
    /// Whether a limit stopped the walk (more files, bytes or deeper folders exist).
    pub limited: bool,
}

pub(super) fn scan(dir: &MemoryDir, limits: &ScanLimits) -> Scan {
    let mut notes = Vec::new();
    let report = walk_notes(dir, limits, ReadMode::Whole, &mut |note| notes.push(note));
    notes.sort_by(|a: &Note, b: &Note| a.rel_path.cmp(&b.rel_path));
    Scan {
        notes,
        skipped: report.skipped,
        limited: report.limited,
    }
}

pub(super) fn walk_notes(
    dir: &MemoryDir,
    limits: &ScanLimits,
    mode: ReadMode,
    visit: &mut dyn FnMut(Note),
) -> WalkReport {
    let mut state = Walk {
        limits,
        mode,
        dirs: 1,
        bytes: 0,
        report: WalkReport::default(),
    };
    if limits.max_dirs == 0 {
        state.report.limited = true;
        return state.report;
    }
    walk(dir, dir.root(), 0, &mut state, visit);
    state.report
}

struct Walk<'a> {
    limits: &'a ScanLimits,
    mode: ReadMode,
    dirs: usize,
    /// Bytes read so far, counted before each read.
    bytes: u64,
    report: WalkReport,
}

fn walk(
    dir: &MemoryDir,
    folder: &Path,
    depth: usize,
    st: &mut Walk<'_>,
    visit: &mut dyn FnMut(Note),
) {
    let limits = st.limits;
    let Ok(read) = fs::read_dir(folder) else {
        return;
    };
    // Read the folder as a stream and stop at the limit, so a folder of millions of
    // entries costs no more than the limit.
    let mut entries: Vec<(PathBuf, fs::FileType, String)> = Vec::new();
    for (seen, entry) in read.enumerate() {
        if seen >= limits.max_entries_per_dir {
            st.report.limited = true;
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if let Ok(kind) = entry.file_type() {
            entries.push((entry.path(), kind, name));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, kind, name) in entries {
        if st.report.notes >= limits.max_files {
            st.report.limited = true;
            return;
        }
        let is_md = name.to_ascii_lowercase().ends_with(".md");
        if kind.is_symlink() {
            if is_md {
                st.report
                    .skipped
                    .push(skipped(dir, &path, SkipReason::Link));
            }
        } else if kind.is_dir() {
            if SERVICE_DIRS.contains(&name.as_str()) {
                continue;
            }
            if depth + 1 > limits.max_depth || st.dirs >= limits.max_dirs {
                st.report.limited = true;
                continue;
            }
            st.dirs += 1;
            walk(dir, &path, depth + 1, st, visit);
            if st.report.limited && st.bytes >= limits.max_total_bytes {
                return;
            }
        } else if kind.is_file() && is_md {
            let size = fs::metadata(&path).map_or(0, |m| m.len());
            if size > limits.max_file_bytes {
                st.report
                    .skipped
                    .push(skipped(dir, &path, SkipReason::TooLarge(size)));
                continue;
            }
            let cost = match st.mode {
                ReadMode::Whole => size,
                ReadMode::Head(head) => size.min(head),
            };
            if st.bytes.saturating_add(cost) > limits.max_total_bytes {
                st.report.limited = true;
                st.bytes = limits.max_total_bytes;
                return;
            }
            st.bytes = st.bytes.saturating_add(cost);
            let read = match st.mode {
                ReadMode::Whole => dir.read_at(&path, limits.max_file_bytes),
                ReadMode::Head(head) => dir.read_head_at(&path, head),
            };
            match read {
                Ok(note) => {
                    st.report.notes += 1;
                    visit(note);
                }
                Err(Error::NotUtf8(_)) => {
                    st.report
                        .skipped
                        .push(skipped(dir, &path, SkipReason::NotUtf8));
                }
                Err(Error::TooLarge { size, .. }) => {
                    st.report
                        .skipped
                        .push(skipped(dir, &path, SkipReason::TooLarge(size)));
                }
                Err(_) => st
                    .report
                    .skipped
                    .push(skipped(dir, &path, SkipReason::Unreadable)),
            }
        }
    }
}

fn skipped(dir: &MemoryDir, path: &Path, reason: SkipReason) -> Skipped {
    Skipped {
        rel_path: dir.rel_of(path),
        reason,
    }
}
