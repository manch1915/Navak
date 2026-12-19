//! Diffs of the working tree and the index, split into files, hunks and lines.
//!
//! One `git diff --raw -p -z` call gives both the file list (NUL-separated, names exactly as
//! stored) and the patch text; the two are paired in order and each pairing is checked
//! against the `diff --git` line, so a hunk can never be attributed to the wrong file.
//! Settings that would change the patch format (`diff.noprefix`, `diff.external`, textconv,
//! colour, `diff.suppressBlankEmpty`, `core.quotePath`) are overridden on the command line.
//!
//! Untracked files are not part of `git diff`; with [`DiffOptions::untracked`] they are
//! read here, within the size limit, and shown as added. Files reached through a link or
//! junction are not read.

use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::Hasher as _;
use std::io::Read as _;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::Error;
use crate::git::Input;
use crate::names::{check_base, check_repo_path};
use crate::repo::Repo;

/// Default for [`DiffOptions::max_file_bytes`]: 1 MiB.
pub const DEFAULT_MAX_FILE_BYTES: usize = 1024 * 1024;
/// Default for [`DiffOptions::max_total_bytes`]: 32 MiB.
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
/// Files up to this size get a content hash in their fingerprint; larger ones are compared
/// by size and modification time.
const HASH_LIMIT: u64 = 64 * 1024 * 1024;
/// Git looks this far into a file for a NUL byte to call it binary.
const BINARY_PROBE: usize = 8000;
/// `FILE_ATTRIBUTE_REPARSE_POINT`: symbolic links and junctions.
const REPARSE_POINT: u32 = 0x400;

/// What to compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffTarget {
    /// Index against the working tree: changes not staged yet.
    Unstaged,
    /// `HEAD` against the index: staged changes.
    Staged,
    /// A revision (for example a worktree's base commit) against the working tree. For
    /// viewing only: hunks of it cannot be staged or discarded.
    Base(String),
}

/// Limits and choices for [`Repo::diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiffOptions {
    /// Show untracked, not ignored files as added (not for [`DiffTarget::Staged`]).
    pub untracked: bool,
    /// Patch text kept per file; hunks past it are left out and the file is marked
    /// [`FileDiff::truncated`].
    pub max_file_bytes: usize,
    /// Patch text read in all; files past it get no hunks and [`Diff::truncated`] is set.
    pub max_total_bytes: usize,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            untracked: true,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
        }
    }
}

impl DiffOptions {
    /// Sets [`DiffOptions::untracked`].
    #[must_use]
    pub fn untracked(mut self, on: bool) -> Self {
        self.untracked = on;
        self
    }

    /// Sets [`DiffOptions::max_file_bytes`].
    #[must_use]
    pub fn max_file_bytes(mut self, bytes: usize) -> Self {
        self.max_file_bytes = bytes;
        self
    }

    /// Sets [`DiffOptions::max_total_bytes`].
    #[must_use]
    pub fn max_total_bytes(mut self, bytes: usize) -> Self {
        self.max_total_bytes = bytes;
        self
    }
}

/// A diff split by file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Diff {
    /// What was compared.
    pub target: DiffTarget,
    /// Changed files in git's order, then untracked ones.
    pub files: Vec<FileDiff>,
    /// Whether the patch went past [`DiffOptions::max_total_bytes`].
    pub truncated: bool,
}

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileStatus {
    /// New in the index or (against a base) in the working tree.
    Added,
    /// Content or mode changed.
    Modified,
    /// Removed.
    Deleted,
    /// Moved, with git's similarity in percent.
    Renamed(u8),
    /// Copied, with git's similarity in percent.
    Copied(u8),
    /// Became a link, a file or a submodule.
    TypeChanged,
    /// Part of an unresolved merge; no hunks.
    Unmerged,
    /// Not tracked; shown as added.
    Untracked,
}

/// What kind of content a file has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Content {
    /// Text, split into hunks.
    Text,
    /// Binary; no hunks.
    Binary,
    /// An untracked link, junction or something else that was not read.
    Link,
}

/// The changes of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileDiff {
    /// Path from the top of the working tree, `/`-separated, after the change.
    pub path: String,
    /// The path before a rename or the source of a copy.
    pub old_path: Option<String>,
    /// How it changed.
    pub status: FileStatus,
    /// Text, binary or not read.
    pub content: Content,
    /// Hunks, in order.
    pub hunks: Vec<Hunk>,
    /// Whether hunks were left out because of a size limit.
    pub truncated: bool,
    pub(crate) target: DiffTarget,
    /// The patch header (`diff --git` up to the first `@@`), for applying one hunk.
    pub(crate) header: Vec<u8>,
    /// The changed side when the diff was taken; compared again before acting on it.
    pub(crate) fingerprint: Option<Fingerprint>,
}

impl FileDiff {
    /// A short text that changes whenever this file's diff or its changed side changes:
    /// the patch header, every hunk as git printed it, and the fingerprint taken with the
    /// diff. A caller that showed a diff keeps it and compares it with the revision of a
    /// diff taken just before acting, so an action never applies to something the user did
    /// not see. Stable within one build of this crate, not across builds.
    pub fn revision(&self) -> String {
        use std::hash::Hash as _;
        let mut hasher = DefaultHasher::new();
        self.path.hash(&mut hasher);
        self.old_path.hash(&mut hasher);
        self.header.hash(&mut hasher);
        for hunk in &self.hunks {
            hunk.raw.hash(&mut hasher);
        }
        self.truncated.hash(&mut hasher);
        self.fingerprint.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

/// A run of changed lines with context.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Hunk {
    /// First line on the old side (0 for an empty side).
    pub old_start: u32,
    /// Lines on the old side.
    pub old_lines: u32,
    /// First line on the new side.
    pub new_start: u32,
    /// Lines on the new side.
    pub new_lines: u32,
    /// The function or section heading git printed after `@@`, if any.
    pub section: String,
    /// The lines.
    pub lines: Vec<Line>,
    /// The hunk exactly as git printed it.
    pub(crate) raw: Vec<u8>,
}

/// One line of a hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Line {
    /// Context, added or removed.
    pub kind: LineKind,
    /// Line number on the old side.
    pub old_no: Option<u32>,
    /// Line number on the new side.
    pub new_no: Option<u32>,
    /// The text without its line ending (invalid UTF-8 replaced).
    pub text: String,
    /// Whether the line ended with CR LF.
    pub crlf: bool,
    /// Whether this is the last line of its side and has no line ending.
    pub no_newline: bool,
}

/// The kind of a [`Line`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// Unchanged.
    Context,
    /// Only on the new side.
    Added,
    /// Only on the old side.
    Removed,
}

/// The state of a file's changed side, to notice a change between showing and acting.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Fingerprint {
    /// The file is not there.
    Absent,
    /// A link, junction or directory, not read.
    NotAFile,
    /// A file in the working tree.
    File {
        len: u64,
        hash: Option<u64>,
        modified: Option<SystemTime>,
    },
    /// An index entry with this blob id.
    Blob(String),
}

/// A working-tree file looked at without following links.
pub(crate) struct Inspected {
    pub(crate) fingerprint: Fingerprint,
    /// The first `keep` bytes.
    pub(crate) head: Vec<u8>,
    /// Whether the file is longer than what was kept.
    pub(crate) more: bool,
}

/// Looks at `rel` (`/`-separated) under `top`: keeps its first `keep` bytes and
/// fingerprints all of it. Links, junctions, directories and anything that resolves outside
/// `top` are not opened.
pub(crate) fn inspect(top: &Path, rel: &str, keep: usize) -> Result<Inspected, Error> {
    let nothing = |fingerprint| Inspected {
        fingerprint,
        head: Vec::new(),
        more: false,
    };
    let path = under(top, rel);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(nothing(Fingerprint::Absent));
        }
        Err(e) => return Err(Error::io("inspect", path, e)),
    };
    if meta.file_attributes() & REPARSE_POINT != 0 || !meta.is_file() {
        return Ok(nothing(Fingerprint::NotAFile));
    }
    if !inside(top, &path)? {
        return Ok(nothing(Fingerprint::NotAFile));
    }
    let len = meta.len();
    let modified = meta.modified().ok();
    let mut file = File::open(&path).map_err(|e| Error::io("open", &path, e))?;
    let mut hasher = DefaultHasher::new();
    let mut head = Vec::new();
    let mut seen = 0_u64;
    let mut buf = vec![0_u8; 64 * 1024];
    let hash_all = len <= HASH_LIMIT;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| Error::io("read", &path, e))?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if head.len() < keep {
            let room = keep - head.len();
            head.extend_from_slice(&chunk[..n.min(room)]);
        }
        seen += n as u64;
        if hash_all {
            hasher.write(chunk);
        } else if head.len() >= keep {
            break;
        }
    }
    Ok(Inspected {
        fingerprint: Fingerprint::File {
            len,
            hash: hash_all.then(|| hasher.finish()),
            modified,
        },
        more: seen.max(len) > head.len() as u64,
        head,
    })
}

/// `rel` (`/`-separated) as a path below `top`.
pub(crate) fn under(top: &Path, rel: &str) -> PathBuf {
    let mut path = top.to_path_buf();
    path.extend(rel.split('/'));
    path
}

/// Whether `path`, links resolved, is still below `top`.
pub(crate) fn inside(top: &Path, path: &Path) -> Result<bool, Error> {
    let top = fs::canonicalize(top).map_err(|e| Error::io("resolve", top, e))?;
    match fs::canonicalize(path) {
        Ok(real) => Ok(real.starts_with(&top) && real != top),
        Err(_) => Ok(false),
    }
}

impl Repo {
    /// The diff of `target`, split into files and hunks.
    pub fn diff(&self, target: &DiffTarget, options: &DiffOptions) -> Result<Diff, Error> {
        let mut args: Vec<&str> = vec![
            "-c",
            "core.quotePath=false",
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--raw",
            "-p",
            "-z",
            "--no-abbrev",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
            "--unified=3",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        match target {
            DiffTarget::Unstaged => {}
            DiffTarget::Staged => args.push("--cached"),
            DiffTarget::Base(rev) => {
                check_base(rev)?;
                args.push(rev);
            }
        }
        args.push("--");
        let run = self.git.run_with(
            Some(&self.top),
            &args,
            Input {
                stdin: None,
                max_stdout: Some(options.max_total_bytes),
            },
        )?;
        if run.code != 0 {
            return Err(crate::git::failed(&args, run));
        }
        let cut = run.stdout_cut;
        let (entries, patch) = parse_raw(&run.stdout);
        let chunks = split_chunks(patch);
        let mut files = Vec::with_capacity(entries.len());
        let mut next_chunk = 0;
        let mut paired: Vec<Option<&[u8]>> = vec![None; entries.len()];
        let mut from = 0;
        while next_chunk < chunks.len() {
            let chunk = chunks[next_chunk];
            let first = chunk.split(|b| *b == b'\n').next().unwrap_or_default();
            if let Some(found) = (from..entries.len()).find(|&i| entries[i].matches(first)) {
                paired[found] = Some(chunk);
                from = found + 1;
            }
            next_chunk += 1;
        }
        for (entry, chunk) in entries.into_iter().zip(paired) {
            let mut file = FileDiff {
                path: entry.path,
                old_path: entry.old_path,
                status: entry.status,
                content: Content::Text,
                hunks: Vec::new(),
                truncated: false,
                target: target.clone(),
                header: Vec::new(),
                fingerprint: None,
            };
            match chunk {
                Some(chunk) => {
                    let parsed = parse_chunk(chunk, options.max_file_bytes);
                    file.header = parsed.header;
                    file.hunks = parsed.hunks;
                    file.truncated = parsed.truncated;
                    if parsed.binary {
                        file.content = Content::Binary;
                    }
                }
                None => file.truncated = cut,
            }
            file.fingerprint = match target {
                DiffTarget::Unstaged => Some(inspect(&self.top, &file.path, 0)?.fingerprint),
                DiffTarget::Staged => Some(blob_fingerprint(&entry.new_oid)),
                DiffTarget::Base(_) => None,
            };
            files.push(file);
        }
        if options.untracked && *target != DiffTarget::Staged {
            files.extend(self.untracked(target, options)?);
        }
        Ok(Diff {
            target: target.clone(),
            files,
            truncated: cut,
        })
    }

    fn untracked(
        &self,
        target: &DiffTarget,
        options: &DiffOptions,
    ) -> Result<Vec<FileDiff>, Error> {
        let out = self.ok(&["ls-files", "--others", "--exclude-standard", "-z", "--"])?;
        let mut files = Vec::new();
        for path in out.split(|b| *b == 0).filter(|p| !p.is_empty()) {
            let path = String::from_utf8_lossy(path).into_owned();
            if check_repo_path(&path).is_err() {
                continue;
            }
            let seen = inspect(&self.top, &path, options.max_file_bytes)?;
            let mut file = FileDiff {
                path,
                old_path: None,
                status: FileStatus::Untracked,
                content: Content::Text,
                hunks: Vec::new(),
                truncated: false,
                target: target.clone(),
                header: Vec::new(),
                fingerprint: None,
            };
            match seen.fingerprint {
                Fingerprint::NotAFile | Fingerprint::Absent => file.content = Content::Link,
                Fingerprint::File { .. } => {
                    let probe = &seen.head[..seen.head.len().min(BINARY_PROBE)];
                    if probe.contains(&0) {
                        file.content = Content::Binary;
                    } else if seen.more {
                        file.truncated = true;
                    } else if !seen.head.is_empty() {
                        file.hunks.push(added_hunk(&seen.head));
                    }
                }
                Fingerprint::Blob(_) => {}
            }
            if matches!(target, DiffTarget::Unstaged) {
                file.fingerprint = Some(seen.fingerprint);
            }
            files.push(file);
        }
        Ok(files)
    }
}

fn blob_fingerprint(oid: &str) -> Fingerprint {
    if oid.is_empty() || oid.bytes().all(|b| b == b'0') {
        Fingerprint::Absent
    } else {
        Fingerprint::Blob(oid.to_owned())
    }
}

/// One file of the `--raw -z` list.
#[derive(Debug)]
struct RawEntry {
    path: String,
    old_path: Option<String>,
    status: FileStatus,
    new_oid: String,
    /// `a/<old>` and `b/<new>` as the `diff --git` line spells them.
    header_line: Vec<u8>,
}

impl RawEntry {
    fn matches(&self, first_line: &[u8]) -> bool {
        first_line == self.header_line.as_slice()
    }
}

/// Splits the output into the raw entries and the patch text after them.
fn parse_raw(out: &[u8]) -> (Vec<RawEntry>, &[u8]) {
    let mut entries = Vec::new();
    let mut rest = out;
    while rest.first() == Some(&b':') {
        let Some(entry) = raw_entry(&mut rest) else {
            // Cut in the middle of the list.
            return (entries, &[]);
        };
        entries.push(entry);
    }
    // The patch starts at its first `diff ` line.
    let start = rest
        .windows(5)
        .position(|w| w == b"diff ")
        .unwrap_or(rest.len());
    (entries, &rest[start..])
}

fn take_field<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let end = rest.iter().position(|b| *b == 0)?;
    let field = &rest[..end];
    *rest = &rest[end + 1..];
    Some(field)
}

fn raw_entry(rest: &mut &[u8]) -> Option<RawEntry> {
    let meta = String::from_utf8_lossy(take_field(rest)?).into_owned();
    // `:old_mode new_mode old_oid new_oid status`
    let mut fields = meta.trim_start_matches(':').split(' ');
    let _old_mode = fields.next()?;
    let _new_mode = fields.next()?;
    let _old_oid = fields.next()?;
    let new_oid = fields.next()?.to_owned();
    let code = fields.next()?;
    let letter = code.chars().next()?;
    let score: u8 = code.get(1..).and_then(|s| s.parse().ok()).unwrap_or(0);
    let first = String::from_utf8_lossy(take_field(rest)?).into_owned();
    let (old_path, path) = if matches!(letter, 'R' | 'C') {
        let second = String::from_utf8_lossy(take_field(rest)?).into_owned();
        (Some(first), second)
    } else {
        (None, first)
    };
    let status = match letter {
        'A' => FileStatus::Added,
        'D' => FileStatus::Deleted,
        'R' => FileStatus::Renamed(score),
        'C' => FileStatus::Copied(score),
        'T' => FileStatus::TypeChanged,
        'U' => FileStatus::Unmerged,
        _ => FileStatus::Modified,
    };
    let old_name = old_path.as_deref().unwrap_or(&path);
    let mut header_line = b"diff --git ".to_vec();
    if letter == 'U' {
        header_line = b"diff --cc ".to_vec();
        header_line.extend(quote(&path));
    } else {
        header_line.extend(quote(&format!("a/{old_name}")));
        header_line.push(b' ');
        header_line.extend(quote(&format!("b/{path}")));
    }
    Some(RawEntry {
        path,
        old_path,
        status,
        new_oid,
        header_line,
    })
}

/// A path as git writes it in a patch header with `core.quotePath=false`: as is, or in
/// double quotes with C escapes when it has a quote, a backslash or a control character.
fn quote(name: &str) -> Vec<u8> {
    let needs = name
        .bytes()
        .any(|b| b == b'"' || b == b'\\' || b < 0x20 || b == 0x7f);
    if !needs {
        return name.as_bytes().to_vec();
    }
    let mut out = vec![b'"'];
    for b in name.bytes() {
        match b {
            b'"' => out.extend(b"\\\""),
            b'\\' => out.extend(b"\\\\"),
            0x07 => out.extend(b"\\a"),
            0x08 => out.extend(b"\\b"),
            b'\t' => out.extend(b"\\t"),
            b'\n' => out.extend(b"\\n"),
            0x0b => out.extend(b"\\v"),
            0x0c => out.extend(b"\\f"),
            b'\r' => out.extend(b"\\r"),
            b if b < 0x20 || b == 0x7f => out.extend(format!("\\{b:03o}").bytes()),
            b => out.push(b),
        }
    }
    out.push(b'"');
    out
}

/// Splits patch text into per-file chunks at `diff --git` / `diff --cc` lines.
fn split_chunks(patch: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut pos = 0;
    while pos < patch.len() {
        let line_end = patch[pos..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(patch.len(), |i| pos + i + 1);
        let line = &patch[pos..line_end];
        if line.starts_with(b"diff --git ") || line.starts_with(b"diff --cc ") {
            starts.push(pos);
        }
        pos = line_end;
    }
    let mut chunks = Vec::with_capacity(starts.len());
    for (i, start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(patch.len());
        chunks.push(&patch[*start..end]);
    }
    chunks
}

struct ParsedChunk {
    header: Vec<u8>,
    hunks: Vec<Hunk>,
    binary: bool,
    truncated: bool,
}

fn lines_of(bytes: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let end = bytes[pos..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| pos + i + 1);
        lines.push(&bytes[pos..end]);
        pos = end;
    }
    lines
}

fn parse_chunk(chunk: &[u8], max_file_bytes: usize) -> ParsedChunk {
    let lines = lines_of(chunk);
    let mut parsed = ParsedChunk {
        header: Vec::new(),
        hunks: Vec::new(),
        binary: false,
        truncated: false,
    };
    let mut i = 0;
    while i < lines.len() && !lines[i].starts_with(b"@@ ") {
        let line = lines[i];
        if line.starts_with(b"Binary files ") || line.starts_with(b"GIT binary patch") {
            parsed.binary = true;
        } else if !line.starts_with(b"* Unmerged path ") {
            parsed.header.extend_from_slice(line);
        }
        i += 1;
    }
    let mut kept = 0_usize;
    while i < lines.len() {
        if !lines[i].starts_with(b"@@ ") {
            i += 1;
            continue;
        }
        match parse_hunk(&lines, &mut i) {
            Some(hunk) => {
                kept += hunk.raw.len();
                if kept > max_file_bytes {
                    parsed.truncated = true;
                    break;
                }
                parsed.hunks.push(hunk);
            }
            None => {
                // Cut short by the total limit.
                parsed.truncated = true;
                break;
            }
        }
    }
    parsed
}

/// `@@ -a,b +c,d @@ section`
fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32, String)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, section) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |r: &str| -> Option<(u32, u32)> {
        match r.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (old_start, old_lines) = range(old)?;
    let (new_start, new_lines) = range(new)?;
    Some((
        old_start,
        old_lines,
        new_start,
        new_lines,
        section.trim().to_owned(),
    ))
}

fn parse_hunk(lines: &[&[u8]], i: &mut usize) -> Option<Hunk> {
    let header_line = lines[*i];
    let header = String::from_utf8_lossy(header_line);
    let (old_start, old_lines, new_start, new_lines, section) =
        parse_hunk_header(header.trim_end_matches(['\r', '\n']))?;
    let mut raw = header_line.to_vec();
    let mut hunk_lines: Vec<Line> = Vec::new();
    let (mut old_left, mut new_left) = (old_lines, new_lines);
    let (mut old_no, mut new_no) = (old_start, new_start);
    *i += 1;
    while old_left > 0 || new_left > 0 {
        let line = *lines.get(*i)?;
        // A line cut by the output limit has no newline and is not complete.
        if !line.ends_with(b"\n") {
            return None;
        }
        let (kind, body) = match line.first() {
            Some(b' ') => (LineKind::Context, &line[1..]),
            Some(b'+') => (LineKind::Added, &line[1..]),
            Some(b'-') => (LineKind::Removed, &line[1..]),
            Some(b'\\') => {
                if let Some(last) = hunk_lines.last_mut() {
                    last.no_newline = true;
                }
                raw.extend_from_slice(line);
                *i += 1;
                continue;
            }
            _ => return None,
        };
        let mut body = body.strip_suffix(b"\n").unwrap_or(body);
        let crlf = body.ends_with(b"\r");
        if crlf {
            body = &body[..body.len() - 1];
        }
        let (o, n) = match kind {
            LineKind::Context => {
                old_left = old_left.checked_sub(1)?;
                new_left = new_left.checked_sub(1)?;
                (Some(old_no), Some(new_no))
            }
            LineKind::Removed => {
                old_left = old_left.checked_sub(1)?;
                (Some(old_no), None)
            }
            LineKind::Added => {
                new_left = new_left.checked_sub(1)?;
                (None, Some(new_no))
            }
        };
        if o.is_some() {
            old_no += 1;
        }
        if n.is_some() {
            new_no += 1;
        }
        hunk_lines.push(Line {
            kind,
            old_no: o,
            new_no: n,
            text: String::from_utf8_lossy(body).into_owned(),
            crlf,
            no_newline: false,
        });
        raw.extend_from_slice(line);
        *i += 1;
    }
    // A missing newline on the last line is reported after the counts run out.
    if let Some(line) = lines.get(*i)
        && line.starts_with(b"\\")
    {
        if let Some(last) = hunk_lines.last_mut() {
            last.no_newline = true;
        }
        raw.extend_from_slice(line);
        *i += 1;
    }
    Some(Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
        section,
        lines: hunk_lines,
        raw,
    })
}

/// The one hunk of a new file with `content`.
fn added_hunk(content: &[u8]) -> Hunk {
    let mut lines = Vec::new();
    for (no, line) in (1_u32..).zip(lines_of(content)) {
        let ends = line.ends_with(b"\n");
        let mut body = line.strip_suffix(b"\n").unwrap_or(line);
        let crlf = ends && body.ends_with(b"\r");
        if crlf {
            body = &body[..body.len() - 1];
        }
        lines.push(Line {
            kind: LineKind::Added,
            old_no: None,
            new_no: Some(no),
            text: String::from_utf8_lossy(body).into_owned(),
            crlf,
            no_newline: !ends,
        });
    }
    let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    Hunk {
        old_start: 0,
        old_lines: 0,
        new_start: 1,
        new_lines: count,
        section: String::new(),
        lines,
        raw: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunk_headers_should_parse_with_and_without_counts() {
        assert_eq!(
            parse_hunk_header("@@ -1,3 +1,4 @@ fn main()"),
            Some((1, 3, 1, 4, "fn main()".to_owned()))
        );
        assert_eq!(
            parse_hunk_header("@@ -0,0 +1 @@"),
            Some((0, 0, 1, 1, String::new()))
        );
        assert_eq!(parse_hunk_header("@@ nonsense"), None);
    }

    #[test]
    fn a_hunk_should_number_lines_and_note_crlf_and_missing_newline() {
        let patch = b"@@ -1,2 +1,2 @@\n a\r\n-b\r\n+B\n\\ No newline at end of file\n";
        let lines = lines_of(patch);
        let mut i = 0;
        let hunk = parse_hunk(&lines, &mut i).unwrap();
        assert_eq!(i, lines.len());
        assert_eq!(hunk.lines.len(), 3);
        assert_eq!(hunk.lines[0].old_no, Some(1));
        assert!(hunk.lines[0].crlf);
        assert_eq!(hunk.lines[0].text, "a");
        assert_eq!(hunk.lines[1].kind, LineKind::Removed);
        assert_eq!(hunk.lines[2].new_no, Some(2));
        assert!(hunk.lines[2].no_newline);
        assert!(!hunk.lines[2].crlf);
        assert_eq!(hunk.raw, patch.to_vec());
    }

    #[test]
    fn a_hunk_cut_short_should_be_dropped() {
        let lines = lines_of(b"@@ -1,3 +1,3 @@\n a\n-b\n");
        assert!(parse_hunk(&lines, &mut 0).is_none());
        let lines = lines_of(b"@@ -1,1 +1,1 @@\n-a\n+b");
        assert!(parse_hunk(&lines, &mut 0).is_none());
    }

    #[test]
    fn quoting_should_match_git_for_odd_names() {
        assert_eq!(quote("a/мой файл.txt"), "a/мой файл.txt".as_bytes());
        assert_eq!(quote("a/x\"y"), b"\"a/x\\\"y\"".to_vec());
        assert_eq!(quote("a/x\ty"), b"\"a/x\\ty\"".to_vec());
        assert_eq!(quote("a/x\x01"), b"\"a/x\\001\"".to_vec());
    }

    #[test]
    fn raw_entries_should_pair_with_their_patch_and_carry_renames() {
        let out = b":100644 100644 aaaa bbbb M\0a b.txt\0:100644 100644 cccc dddd R090\0old.txt\0new.txt\0\
diff --git a/a b.txt b/a b.txt\nindex aaaa..bbbb 100644\n--- a/a b.txt\n+++ b/a b.txt\n@@ -1 +1 @@\n-x\n+y\n\
diff --git a/old.txt b/new.txt\nsimilarity index 90%\nrename from old.txt\nrename to new.txt\n";
        let (entries, patch) = parse_raw(out);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].status, FileStatus::Renamed(90));
        assert_eq!(entries[1].old_path.as_deref(), Some("old.txt"));
        let chunks = split_chunks(patch);
        assert_eq!(chunks.len(), 2);
        let first = |c: &[u8]| c.split(|b| *b == b'\n').next().unwrap().to_vec();
        assert!(entries[0].matches(&first(chunks[0])));
        assert!(entries[1].matches(&first(chunks[1])));
        assert!(!entries[0].matches(&first(chunks[1])));
        let parsed = parse_chunk(chunks[0], usize::MAX);
        assert_eq!(parsed.hunks.len(), 1);
        assert!(parsed.header.starts_with(b"diff --git a/a b.txt"));
        assert!(parsed.header.ends_with(b"+++ b/a b.txt\n"));
    }

    #[test]
    fn the_per_file_limit_should_mark_the_file_truncated() {
        let chunk =
            b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n@@ -10 +10 @@\n-c\n+d\n";
        let parsed = parse_chunk(chunk, 25);
        assert_eq!(parsed.hunks.len(), 1);
        assert!(parsed.truncated);
    }

    #[test]
    fn a_new_file_should_become_one_added_hunk() {
        let hunk = added_hunk(b"one\r\ntwo");
        assert_eq!(hunk.new_lines, 2);
        assert!(hunk.lines[0].crlf);
        assert!(hunk.lines[1].no_newline);
        assert_eq!(hunk.lines[1].text, "two");
    }
}
