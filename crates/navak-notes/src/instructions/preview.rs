//! The merged text an agent gets from its instruction files, with the source of every
//! piece.

use std::collections::HashSet;
use std::io::Read as _;
use std::ops::Range;
use std::path::{Component, Path, PathBuf, Prefix};

use super::markdown::{imports, strip_block_comments};
use super::{Agent, FileState, Load, Origin, Request, RulesFile, resolve};
use crate::TextFilter;
use crate::text::canonical_roots;

/// Put between two files in the merged text.
const SEPARATOR: &str = "\n\n";

/// What the agent gets at the start of a session, and what comes later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// The agent.
    pub agent: Agent,
    /// The merged text read at start. Files are joined with a blank line; their line ends
    /// are kept as on disk.
    pub text: String,
    /// Every file looked at, in load order, imports right after the file that imports them.
    pub sources: Vec<PreviewSource>,
    /// Which part of [`Preview::text`] comes from which part of which file, in order.
    pub segments: Vec<Segment>,
    /// Where Codex's size limit cut the text, if it did.
    pub cut: Option<Cut>,
}

/// A file in the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewSource {
    /// The file.
    pub path: PathBuf,
    /// What kind of file it is.
    pub origin: Origin,
    /// When the agent reads it.
    pub load: Load,
    /// Whether its text is in the preview.
    pub status: SourceStatus,
    /// For an import: the index in [`Preview::sources`] of the file that imports it.
    pub imported_by: Option<usize>,
    /// Import steps from a file the agent loads on its own (0 for those).
    pub depth: usize,
    /// Size on disk in bytes, if the file exists.
    pub size: Option<u64>,
    /// Number of lines, if the file was read.
    pub lines: Option<usize>,
    /// Things to tell the user about the file.
    pub warnings: Vec<Warning>,
}

/// Whether a file's text is in the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceStatus {
    /// All of it (less removed comments).
    Included,
    /// The start of it: the rest is past a limit.
    Partial {
        /// Bytes of the file that made it in.
        kept_bytes: usize,
    },
    /// Read later, on demand (see [`PreviewSource::load`]); not in the start text.
    Later,
    /// Not read, for this reason.
    Left(Reason),
}

/// Why a file's text is not in the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// The file does not exist yet.
    Absent,
    /// An import names a file that does not exist.
    Missing,
    /// Matched by `claudeMdExcludes`.
    Excluded,
    /// `AGENTS.md` is not read because a Claude file is on the way.
    ShadowedByClaudeMd,
    /// Codex reads another file of the same folder.
    ShadowedInFolder,
    /// Empty; Codex skips it.
    Empty,
    /// Larger than the agent reads.
    TooLarge {
        /// Size in bytes.
        size: u64,
        /// The limit in bytes.
        limit: u64,
    },
    /// Not UTF-8 text.
    NotUtf8,
    /// Already in the preview.
    Duplicate,
    /// An import of a file that is already being imported higher up.
    Cycle,
    /// More import steps than the agent follows.
    TooDeep,
    /// Outside every folder the preview may read.
    OutsideRoots,
    /// A project file imports a file outside the project: the agent asks the user once
    /// per project before loading it.
    NeedsApproval,
    /// A network path; the agent does not load those.
    NetworkPath,
    /// Codex's size limit was reached before this file.
    AfterCut,
    /// Could not be read.
    Unreadable,
}

/// A piece of [`Preview::text`] and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Index in [`Preview::sources`].
    pub source: usize,
    /// Byte range in [`Preview::text`].
    pub text: Range<usize>,
    /// Byte range in the file as stored on disk (a byte order mark counts).
    pub file: Range<usize>,
}

/// Where the size limit cut the merged text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    /// Byte offset in [`Preview::text`] where the text stops.
    pub at: usize,
    /// The limit in bytes.
    pub limit: usize,
    /// Bytes of the cut file that did not make it in (later files are not counted).
    pub dropped_bytes: usize,
}

/// Something to tell the user about a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Longer than the agent recommends.
    LongFile {
        /// Lines in the file.
        lines: usize,
        /// Recommended maximum.
        recommended: usize,
    },
    /// Loaded on demand, and longer than the agent loads that way: the end will be cut.
    OnDemandCut {
        /// Characters in the file.
        chars: usize,
        /// Characters loaded.
        limit: usize,
    },
    /// Only the start of the auto memory index is loaded.
    MemoryCut {
        /// Lines loaded.
        lines: usize,
        /// Bytes loaded.
        bytes: usize,
    },
    /// Block HTML comments were removed.
    CommentsRemoved,
}

struct Builder<'a> {
    request: &'a Request,
    filter: &'a dyn TextFilter,
    read_roots: Vec<PathBuf>,
    workspace: Vec<PathBuf>,
    preview: Preview,
    included: HashSet<PathBuf>,
}

/// A stretch of a file's text in the preview.
struct Piece {
    /// Byte range in the file's text (without a byte order mark).
    file: Range<usize>,
    /// What is shown instead, if the filter masked the stretch.
    masked: Option<String>,
}

/// One file to place in the preview.
struct Item {
    path: PathBuf,
    origin: Origin,
    load: Load,
    imported_by: Option<usize>,
    depth: usize,
    size: Option<u64>,
    /// Whether its text goes through the filter.
    mask: bool,
}

/// Builds the preview of what `request.agent` gets in `request.cwd`.
///
/// Problems with single files (missing, too large, not UTF-8, an import out of bounds)
/// become a [`Reason`] on that file; the rest of the preview is built as usual.
///
/// The text of the auto memory index goes through `filter` (secrets an agent wrote down
/// are masked); instruction files and their imports do too when [`Request::mask_rules`]
/// is set. [`Segment`]s stay exact: a masked secret is a segment of its own whose text
/// range holds the mask and whose file range holds the secret.
pub fn preview(request: &Request, filter: &dyn TextFilter) -> Preview {
    let mut b = Builder {
        request,
        filter,
        read_roots: canonical_roots(request.read_roots().as_slice()),
        workspace: canonical_roots(&request.workspace_roots()),
        preview: Preview {
            agent: request.agent,
            text: String::new(),
            sources: Vec::new(),
            segments: Vec::new(),
            cut: None,
        },
        included: HashSet::new(),
    };
    for file in resolve(request) {
        b.place(file);
    }
    b.preview
}

impl Builder<'_> {
    fn push(&mut self, item: &Item, status: SourceStatus) -> usize {
        self.preview.sources.push(PreviewSource {
            path: item.path.clone(),
            origin: item.origin,
            load: item.load.clone(),
            status,
            imported_by: item.imported_by,
            depth: item.depth,
            size: item.size,
            lines: None,
            warnings: Vec::new(),
        });
        self.preview.sources.len() - 1
    }

    fn place(&mut self, file: RulesFile) {
        let item = Item {
            path: file.path,
            origin: file.origin,
            load: file.load,
            imported_by: None,
            depth: 0,
            mask: file.origin == Origin::AutoMemory || self.request.mask_rules,
            size: file.size,
        };
        let reason = match file.state {
            FileState::Read => None,
            FileState::Absent => Some(Reason::Absent),
            FileState::Excluded => Some(Reason::Excluded),
            FileState::ShadowedByClaudeMd => Some(Reason::ShadowedByClaudeMd),
            FileState::ShadowedInFolder => Some(Reason::ShadowedInFolder),
            FileState::Empty => Some(Reason::Empty),
            FileState::Duplicate => Some(Reason::Duplicate),
            FileState::TooLarge => Some(Reason::TooLarge {
                size: item.size.unwrap_or(0),
                limit: self.request.limits.max_file_bytes,
            }),
        };
        if let Some(reason) = reason {
            self.push(&item, SourceStatus::Left(reason));
            return;
        }
        if item.load != Load::Startup {
            self.later(&item);
            return;
        }
        if self.preview.cut.is_some() {
            self.push(&item, SourceStatus::Left(Reason::AfterCut));
            return;
        }
        let personal = item.origin.is_personal();
        let mut stack = Vec::new();
        self.include(&item, personal, &mut stack);
    }

    /// A file read on demand: listed, with a warning if the agent will cut it.
    fn later(&mut self, item: &Item) {
        let index = self.push(item, SourceStatus::Later);
        let limit = self.request.limits.on_demand_chars;
        if item.size.is_some_and(|size| size > limit as u64)
            && let Ok(bytes) =
                crate::text::read_bytes(&item.path, self.request.limits.max_file_bytes)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            let chars = text.chars().count();
            if chars > limit {
                self.preview.sources[index]
                    .warnings
                    .push(Warning::OnDemandCut { chars, limit });
            }
        }
    }

    /// Reads the file's bytes: the whole file for Claude Code (up to its limit), the part
    /// that can still fit for Codex.
    fn read(&self, path: &Path) -> Result<(Vec<u8>, bool), Reason> {
        let limit = match self.request.agent {
            Agent::ClaudeCode => self.request.limits.max_file_bytes,
            Agent::Codex => self.request.codex.max_bytes as u64 + 8,
        };
        let meta = std::fs::metadata(path).map_err(|_| Reason::Missing)?;
        if self.request.agent == Agent::ClaudeCode && meta.len() > limit {
            return Err(Reason::TooLarge {
                size: meta.len(),
                limit,
            });
        }
        let file = std::fs::File::open(path).map_err(|_| Reason::Unreadable)?;
        let mut bytes = Vec::new();
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|_| Reason::Unreadable)?;
        Ok((bytes, meta.len() > limit))
    }

    fn include(&mut self, item: &Item, personal: bool, stack: &mut Vec<PathBuf>) {
        let (bytes, partial_read) = match self.read(&item.path) {
            Ok(read) => read,
            Err(reason) => {
                self.push(item, SourceStatus::Left(reason));
                return;
            }
        };
        let bom = if bytes.starts_with(b"\xEF\xBB\xBF") {
            3
        } else {
            0
        };
        let text = match std::str::from_utf8(&bytes[bom..]) {
            Ok(text) => text,
            // A read cut short may end inside a character.
            Err(e) if partial_read && e.error_len().is_none() => {
                match std::str::from_utf8(&bytes[bom..bom + e.valid_up_to()]) {
                    Ok(text) => text,
                    Err(_) => {
                        self.push(item, SourceStatus::Left(Reason::NotUtf8));
                        return;
                    }
                }
            }
            Err(_) => {
                self.push(item, SourceStatus::Left(Reason::NotUtf8));
                return;
            }
        };
        let key = super::same_file_key(&item.path);
        self.included.insert(key.clone());
        let index = self.push(item, SourceStatus::Included);
        let lines = text.lines().count();
        self.preview.sources[index].lines = Some(lines);

        let kept = self.kept_ranges(item, text, index);
        if self.request.agent == Agent::ClaudeCode && lines > self.request.limits.recommended_lines
        {
            self.preview.sources[index]
                .warnings
                .push(Warning::LongFile {
                    lines,
                    recommended: self.request.limits.recommended_lines,
                });
        }
        let pieces = self.pieces(item, text, &kept);
        self.append(index, text, &pieces, bom);

        if self.request.agent == Agent::ClaudeCode {
            let content: String = kept.iter().map(|r| &text[r.clone()]).collect();
            stack.push(key);
            for raw in imports(&content) {
                self.import(&raw, item, index, personal, stack);
            }
            stack.pop();
        }
    }

    /// The ranges of `text` the agent keeps: comments removed (Claude Code), the front
    /// matter of a rule left out, the memory index cut to its limits.
    fn kept_ranges(&mut self, item: &Item, text: &str, index: usize) -> Vec<Range<usize>> {
        if self.request.agent == Agent::Codex {
            return std::iter::once(0..text.len()).collect();
        }
        let mut kept = strip_block_comments(text);
        let whole: usize = kept.iter().map(ExactSizeIterator::len).sum();
        if whole != text.len() {
            self.preview.sources[index]
                .warnings
                .push(Warning::CommentsRemoved);
        }
        let mut start = 0;
        let mut end = text.len();
        if matches!(item.origin, Origin::ProjectRule | Origin::UserRule)
            && let Some(found) = crate::frontmatter::locate(text)
        {
            start = found.body_start;
        }
        if item.origin == Origin::AutoMemory {
            let limits = &self.request.limits;
            let by_lines = text
                .split_inclusive('\n')
                .take(limits.memory_lines)
                .map(str::len)
                .sum::<usize>();
            let mut cut = by_lines.min(limits.memory_bytes);
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            if cut < text.len() {
                end = cut;
                let lines = text[..cut].lines().count();
                self.preview.sources[index]
                    .warnings
                    .push(Warning::MemoryCut { lines, bytes: cut });
                self.preview.sources[index].status = SourceStatus::Partial { kept_bytes: cut };
            }
        }
        for r in &mut kept {
            r.start = r.start.clamp(start, end);
            r.end = r.end.clamp(start, end);
        }
        kept.retain(|r| !r.is_empty());
        kept
    }

    /// The kept ranges split into what is shown as is and what the filter masks.
    fn pieces(&self, item: &Item, text: &str, kept: &[Range<usize>]) -> Vec<Piece> {
        let mut out = Vec::with_capacity(kept.len());
        for range in kept {
            if !item.mask {
                out.push(Piece {
                    file: range.clone(),
                    masked: None,
                });
                continue;
            }
            let mut at = range.start;
            for r in self.filter.replacements(&text[range.clone()]) {
                let start = range.start + r.original.start;
                let end = range.start + r.original.end;
                if start > at {
                    out.push(Piece {
                        file: at..start,
                        masked: None,
                    });
                }
                out.push(Piece {
                    file: start..end,
                    masked: Some(r.masked),
                });
                at = end;
            }
            if at < range.end {
                out.push(Piece {
                    file: at..range.end,
                    masked: None,
                });
            }
        }
        out
    }

    /// Appends the pieces of a file to the merged text, applying Codex's limit. A masked
    /// piece goes in whole or not at all.
    fn append(&mut self, index: usize, text: &str, pieces: &[Piece], bom: usize) {
        if pieces.is_empty() {
            return;
        }
        let file_len = text.len();
        let out = &mut self.preview.text;
        let sep = if out.is_empty() { "" } else { SEPARATOR };
        let mut budget = usize::MAX;
        if self.request.agent == Agent::Codex {
            let limit = self.request.codex.max_bytes;
            let room = limit.saturating_sub(out.len());
            if room <= sep.len() {
                self.preview.sources[index].status = SourceStatus::Left(Reason::AfterCut);
                self.preview.cut = Some(Cut {
                    at: out.len(),
                    limit,
                    dropped_bytes: file_len,
                });
                return;
            }
            budget = room - sep.len();
        }
        out.push_str(sep);
        let mut used_text = 0;
        let mut used = 0;
        let mut cut_short = false;
        for piece in pieces {
            let left = budget - used_text;
            let (shown, file) = match &piece.masked {
                Some(masked) if masked.len() <= left => (masked.as_str(), piece.file.clone()),
                Some(_) => {
                    cut_short = true;
                    break;
                }
                None if piece.file.len() <= left => (&text[piece.file.clone()], piece.file.clone()),
                None => {
                    let mut end = piece.file.start + left;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    cut_short = true;
                    (&text[piece.file.start..end], piece.file.start..end)
                }
            };
            if !file.is_empty() {
                let at = out.len();
                out.push_str(shown);
                self.preview.segments.push(Segment {
                    source: index,
                    text: at..out.len(),
                    file: file.start + bom..file.end + bom,
                });
                used_text += shown.len();
                used += file.len();
            }
            if cut_short {
                break;
            }
        }
        if cut_short {
            self.preview.sources[index].status = SourceStatus::Partial { kept_bytes: used };
            // The read itself may have stopped early; the size on disk tells what is left.
            let size = self.preview.sources[index]
                .size
                .map_or(file_len + bom, |s| usize::try_from(s).unwrap_or(usize::MAX));
            self.preview.cut = Some(Cut {
                at: out.len(),
                limit: self.request.codex.max_bytes,
                dropped_bytes: size.saturating_sub(used + bom),
            });
        }
    }

    fn import(
        &mut self,
        raw: &str,
        parent: &Item,
        parent_index: usize,
        personal: bool,
        stack: &mut Vec<PathBuf>,
    ) {
        let depth = parent.depth + 1;
        let base = parent.path.parent().unwrap_or(Path::new(""));
        let (path, early) = match import_target(raw, base, self.request.home.as_deref()) {
            Ok(path) => (path, None),
            Err(reason) => (base.join(raw), Some(reason)),
        };
        let item = Item {
            size: super::file_size(&path),
            path,
            origin: Origin::Import,
            load: Load::Startup,
            imported_by: Some(parent_index),
            depth,
            mask: parent.mask,
        };
        if let Some(reason) = early {
            self.push(&item, SourceStatus::Left(reason));
            return;
        }
        let reason = if depth > self.request.limits.import_depth {
            Some(Reason::TooDeep)
        } else {
            match std::fs::canonicalize(&item.path) {
                Err(_) => Some(Reason::Missing),
                Ok(canonical) if stack.contains(&canonical) => Some(Reason::Cycle),
                Ok(canonical) if self.included.contains(&canonical) => Some(Reason::Duplicate),
                Ok(canonical) if !self.read_roots.iter().any(|r| canonical.starts_with(r)) => {
                    Some(Reason::OutsideRoots)
                }
                Ok(canonical)
                    if !personal && !self.workspace.iter().any(|r| canonical.starts_with(r)) =>
                {
                    Some(Reason::NeedsApproval)
                }
                Ok(canonical) if !std::fs::metadata(&canonical).is_ok_and(|m| m.is_file()) => {
                    Some(Reason::Missing)
                }
                Ok(_) => None,
            }
        };
        match reason {
            Some(reason) => {
                self.push(&item, SourceStatus::Left(reason));
            }
            None => self.include(&item, personal, stack),
        }
    }
}

/// Where an import points: `~/` from the home folder, an absolute path as is, anything
/// else from the importing file's folder; `.` and `..` resolved as text.
fn import_target(raw: &str, base: &Path, home: Option<&Path>) -> Result<PathBuf, Reason> {
    if raw.starts_with("\\\\") || raw.starts_with("//") {
        return Err(Reason::NetworkPath);
    }
    let joined = if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        home.ok_or(Reason::OutsideRoots)?.join(rest)
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        base.join(raw)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => {
                if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
                    return Err(Reason::NetworkPath);
                }
                out.push(component);
            }
            Component::RootDir | Component::Normal(_) => out.push(component),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(Reason::OutsideRoots);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_targets_resolve_as_text() {
        let base = Path::new("/p/docs");
        assert_eq!(
            import_target("a.md", base, None),
            Ok(PathBuf::from("/p/docs/a.md"))
        );
        assert_eq!(
            import_target("../b.md", base, None),
            Ok(PathBuf::from("/p/b.md"))
        );
        assert_eq!(
            import_target("~/x.md", base, Some(Path::new("/h"))),
            Ok(PathBuf::from("/h/x.md"))
        );
        assert_eq!(
            import_target("~/x.md", base, None),
            Err(Reason::OutsideRoots)
        );
        assert_eq!(
            import_target("//srv/share/x.md", base, None),
            Err(Reason::NetworkPath)
        );
    }
}
