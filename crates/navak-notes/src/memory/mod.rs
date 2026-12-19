//! A folder of markdown notes in the Basic Memory format.
//!
//! The files are the source of truth: the Basic Memory server watches the same folder and
//! picks up changes made here. A note is markdown with optional YAML front matter
//! (`title`, `type`, `permalink`, `tags` and whatever else is there), observations
//! (`- [category] text #tag (context)`) and relations (`- relation_type [[Target]]`); a
//! bare `[[Target]]` is a `links_to` relation.
//!
//! - [`MemoryDir::scan`] walks the folder with limits on the number and size of files,
//!   skipping hidden and service folders, and returns [`Note`]s ready for an index.
//! - [`SimpleSearch`] finds notes by words in the title, tags and text without an index;
//!   it implements [`NoteSearch`], which an index can implement in its place.
//! - [`MemoryDir::save_text`], [`MemoryDir::update`] and [`MemoryDir::commit_draft`]
//!   write atomically, only over the version that was read, inside the folder, and keep
//!   every front matter field they do not change. A [`Draft`] is a note held in memory
//!   until it is committed. Text written goes through a [`TextFilter`] first.
//! - [`agent_memory_files`] lists the agents' own memory files, read only.

mod agent;
mod note;
mod scan;
mod search;
mod write;

use std::path::{Path, PathBuf};

pub use agent::{AgentMemoryFile, AgentMemoryKind, agent_memory_files, read_agent_memory_file};
pub use note::{LINKS_TO, Note, Observation, Relation};
pub use scan::{ReadMode, Scan, ScanLimits, SkipReason, Skipped, WalkReport};
pub use search::{Hit, NoteSearch, SimpleSearch};
pub use write::{Draft, NoteUpdate, safe_file_name};

use crate::Error;
use crate::text::{self, Fingerprint};
use crate::{TextFilter, frontmatter};

/// Largest note read or written.
pub const MAX_NOTE_BYTES: u64 = 4 * 1024 * 1024;

/// The notes folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDir {
    root: PathBuf,
}

impl MemoryDir {
    /// Opens an existing notes folder.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, Error> {
        let root = root.into();
        text::check_absolute(&root)?;
        let meta = std::fs::metadata(&root).map_err(|e| Error::io(&root, e))?;
        if !meta.is_dir() {
            return Err(Error::not_allowed(root, "not a folder"));
        }
        Ok(Self { root })
    }

    /// The folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Checks a note path given relative to the folder (`/` or `\` between names) and
    /// returns the full path: no absolute paths, `.` or `..` steps, hidden names, Windows
    /// device names or characters Windows refuses; ends in `.md`; inside the folder once
    /// links are resolved.
    pub fn note_path(&self, rel: &str) -> Result<PathBuf, Error> {
        let names = split_rel(rel)?;
        let last = names.last().copied().unwrap_or("");
        if !last.to_ascii_lowercase().ends_with(".md") {
            return Err(Error::not_allowed(rel, "not a markdown file"));
        }
        let mut path = self.root.clone();
        path.extend(names);
        text::check_writable(&path, std::slice::from_ref(&self.root))?;
        Ok(path)
    }

    /// Reads one note.
    pub fn read(&self, rel: &str) -> Result<Note, Error> {
        let path = self.note_path(rel)?;
        self.read_at(&path, MAX_NOTE_BYTES)
    }

    fn read_at(&self, path: &Path, limit: u64) -> Result<Note, Error> {
        let doc = text::read_doc(path, limit)?;
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        Ok(Note::parse(self.rel_of(path), doc, modified))
    }

    fn read_head_at(&self, path: &Path, head: u64) -> Result<Note, Error> {
        let doc = text::read_head(path, head)?;
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        Ok(Note::parse(self.rel_of(path), doc, modified))
    }

    /// Walks the folder like [`MemoryDir::scan`], handing each note to `visit` as soon as
    /// it is read instead of keeping them, so a caller that needs one note at a time (a
    /// list of titles, a search keeping its best hits) holds one note at a time. `mode`
    /// says how much of each file is read; [`ScanLimits::max_total_bytes`] caps the walk.
    pub fn walk_notes(
        &self,
        limits: &ScanLimits,
        mode: ReadMode,
        visit: &mut dyn FnMut(Note),
    ) -> WalkReport {
        scan::walk_notes(self, limits, mode, visit)
    }

    fn rel_of(&self, path: &Path) -> String {
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Walks the folder; see [`ScanLimits`].
    pub fn scan(&self, limits: &ScanLimits) -> Scan {
        scan::scan(self, limits)
    }

    /// Saves the whole text of a note.
    ///
    /// With `expected` the file must still have that fingerprint and keeps its line ends
    /// and byte order mark; with `None` it must not exist yet. Everything goes through
    /// `filter`: the body as text, front matter scalars and lists value by value. A secret
    /// the front matter cannot hold masked (in a key, a map, a line the crate cannot read)
    /// is refused with [`Error::Invalid`] and nothing is written.
    pub fn save_text(
        &self,
        rel: &str,
        text: &str,
        expected: Option<&Fingerprint>,
        filter: &dyn TextFilter,
    ) -> Result<Note, Error> {
        let path = self.note_path(rel)?;
        let filtered = filter_note_text(text, filter)?;
        self.write(&path, &filtered, expected)
    }

    /// Changes the title, tags or body of a note that still has the fingerprint
    /// `expected`. Only the front matter fields named change; every other field, known or
    /// not (including a `permalink` added by the indexer), stays byte for byte. The new
    /// title, tags and body go through `filter`, and so does the rest of the front matter
    /// (see [`MemoryDir::save_text`]). An edit the front matter cannot take safely (a
    /// header the crate cannot read, a key written twice) is [`Error::Invalid`].
    pub fn update(
        &self,
        rel: &str,
        change: &NoteUpdate,
        expected: &Fingerprint,
        filter: &dyn TextFilter,
    ) -> Result<Note, Error> {
        let path = self.note_path(rel)?;
        let current = self.read_at(&path, MAX_NOTE_BYTES).map_err(|e| match e {
            Error::NotFound(_) => Error::Conflict(path.clone()),
            other => other,
        })?;
        if current.doc.fingerprint != *expected {
            return Err(Error::Conflict(path));
        }
        let mut front = match &current.front {
            Some(front) => Some(front.filtered(filter)?),
            None => None,
        };
        if let Some(title) = &change.title {
            let title = filter.apply(title);
            if title.trim().is_empty() {
                return Err(Error::Invalid("empty title"));
            }
            front
                .get_or_insert_with(frontmatter::FrontMatter::new)
                .set_str("title", title.trim())?;
        }
        if let Some(tags) = &change.tags {
            let tags: Vec<String> = tags.iter().map(|t| filter.apply(t).into_owned()).collect();
            front
                .get_or_insert_with(frontmatter::FrontMatter::new)
                .set_list("tags", &tags)?;
        }
        let body = match &change.body {
            Some(body) => filter.apply(body).into_owned(),
            None => current.body().to_owned(),
        };
        let head_len = current.doc.text.len() - current.body().len();
        let mut text = if front == current.front {
            // Untouched front matter is copied as it was, fences and all.
            current.doc.text[..head_len].to_owned()
        } else {
            front
                .as_ref()
                .map(frontmatter::FrontMatter::render)
                .unwrap_or_default()
        };
        if current.front.is_none() && front.is_some() && !body.starts_with('\n') {
            text.push('\n');
        }
        text.push_str(&body);
        self.write(&path, &text, Some(expected))
    }

    /// Writes a draft as a new note in its folder, named from its title with
    /// [`safe_file_name`]; ` 2`, ` 3` … are added while the name is taken. Nothing is
    /// ever overwritten.
    pub fn commit_draft(&self, draft: &Draft, filter: &dyn TextFilter) -> Result<Note, Error> {
        let folder = split_folder(&draft.folder)?;
        let text = draft.render(filter)?;
        let stem = safe_file_name(&filter.apply(&draft.title));
        for n in 1..=100 {
            let name = if n == 1 {
                format!("{stem}.md")
            } else {
                format!("{stem} {n}.md")
            };
            let rel = folder
                .iter()
                .copied()
                .chain([name.as_str()])
                .collect::<Vec<_>>()
                .join("/");
            let path = self.note_path(&rel)?;
            match self.write(&path, &text, None) {
                Err(Error::Conflict(_)) => continue,
                other => return other,
            }
        }
        Err(Error::Invalid("no free file name for the note"))
    }

    fn write(
        &self,
        path: &Path,
        text: &str,
        expected: Option<&Fingerprint>,
    ) -> Result<Note, Error> {
        let (ending, bom) = match expected {
            Some(fp) => {
                let current = text::read_doc(path, MAX_NOTE_BYTES).map_err(|e| match e {
                    Error::NotFound(_) => Error::Conflict(path.to_owned()),
                    other => other,
                })?;
                if current.fingerprint != *fp {
                    return Err(Error::Conflict(path.to_owned()));
                }
                (current.line_ending, current.bom)
            }
            None => (text::LineEnding::Lf, false),
        };
        let bytes = text::encode(text, ending, bom);
        if bytes.len() as u64 > MAX_NOTE_BYTES {
            return Err(Error::TooLarge {
                path: path.to_owned(),
                size: bytes.len() as u64,
                limit: MAX_NOTE_BYTES,
            });
        }
        text::write_atomic(path, &bytes, expected, MAX_NOTE_BYTES)?;
        self.read_at(path, MAX_NOTE_BYTES)
    }
}

/// Runs a note's text through the filter: the body as text, the front matter field by
/// field so that it stays valid. Front matter without secrets is kept byte for byte.
fn filter_note_text(text: &str, filter: &dyn TextFilter) -> Result<String, Error> {
    let mut out = String::with_capacity(text.len());
    let start = match frontmatter::locate(text) {
        Some(found) => {
            let filtered = found.front.filtered(filter)?;
            if filtered == found.front {
                out.push_str(&text[..found.body_start]);
            } else {
                out.push_str(&filtered.render());
            }
            found.body_start
        }
        None => 0,
    };
    out.push_str(&filter.apply(&text[start..]));
    Ok(out)
}

/// Splits a relative path into checked names.
fn split_rel(rel: &str) -> Result<Vec<&str>, Error> {
    if rel.is_empty() {
        return Err(Error::not_allowed(rel, "an empty path"));
    }
    if rel.starts_with(['/', '\\']) || rel.contains(':') {
        return Err(Error::not_allowed(rel, "not a relative path"));
    }
    let names: Vec<&str> = rel.split(['/', '\\']).collect();
    for name in &names {
        text::check_name(name).map_err(|reason| Error::not_allowed(rel, reason))?;
        if name.starts_with('.') {
            return Err(Error::not_allowed(rel, "a hidden name"));
        }
    }
    Ok(names)
}

/// Splits a folder path (may be empty for the notes folder itself).
fn split_folder(folder: &str) -> Result<Vec<&str>, Error> {
    let folder = folder.trim_matches(['/', '\\']);
    if folder.is_empty() {
        return Ok(Vec::new());
    }
    split_rel(folder)
}
