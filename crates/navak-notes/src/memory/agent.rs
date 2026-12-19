//! The agents' own memory files, listed and read but never written.
//!
//! Claude Code keeps auto memory as `MEMORY.md` plus topic files in its project memory
//! folder; Codex keeps generated memories in `memories_v2/` (or `memories/` in an older
//! profile) under its home and asks people not to edit them by hand.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::instructions::Agent;
use crate::text::{self, TextDoc};
use crate::{Error, TextFilter};

/// Files listed per folder at most.
const MAX_FILES: usize = 2_000;
/// Folder levels walked below a memory folder.
const MAX_DEPTH: usize = 4;
/// Largest memory file read.
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;

/// What a memory file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMemoryKind {
    /// Claude Code's `MEMORY.md`, loaded at the start of a session.
    ClaudeIndex,
    /// Another file in Claude Code's memory folder, read by the agent when needed.
    ClaudeTopic,
    /// A file in a Codex memories folder.
    Codex,
}

/// One agent memory file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMemoryFile {
    /// The agent that owns it.
    pub agent: Agent,
    /// What it is.
    pub kind: AgentMemoryKind,
    /// Where it is.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// When it was last changed.
    pub modified: Option<SystemTime>,
}

/// Lists the agents' memory files: `claude_memory_dir` is Claude Code's memory folder for
/// the project (`~/.claude/projects/<project>/memory`), `codex_home` is `CODEX_HOME`.
/// `MEMORY.md` comes first, then the other files sorted by path. Hidden files and links
/// are left out.
pub fn agent_memory_files(
    claude_memory_dir: Option<&Path>,
    codex_home: Option<&Path>,
) -> Vec<AgentMemoryFile> {
    let mut out = Vec::new();
    if let Some(dir) = claude_memory_dir {
        let mut files = list(dir, |p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        });
        // MEMORY.md first.
        files.sort_by_key(|(p, _)| (p != &dir.join("MEMORY.md"), p.clone()));
        out.extend(files.into_iter().map(|(path, meta)| AgentMemoryFile {
            agent: Agent::ClaudeCode,
            kind: if path == dir.join("MEMORY.md") {
                AgentMemoryKind::ClaudeIndex
            } else {
                AgentMemoryKind::ClaudeTopic
            },
            size: meta.len(),
            modified: meta.modified().ok(),
            path,
        }));
    }
    if let Some(home) = codex_home {
        for folder in ["memories_v2", "memories"] {
            out.extend(
                list(&home.join(folder), |_| true)
                    .into_iter()
                    .map(|(path, meta)| AgentMemoryFile {
                        agent: Agent::Codex,
                        kind: AgentMemoryKind::Codex,
                        size: meta.len(),
                        modified: meta.modified().ok(),
                        path,
                    }),
            );
        }
    }
    out
}

/// Reads an agent memory file for showing. The path must be inside one of `roots` (the
/// folders passed to [`agent_memory_files`]); the text goes through `filter`, so secrets
/// an agent wrote down are masked on screen. The returned fingerprint is of the file on
/// disk.
pub fn read_agent_memory_file(
    path: &Path,
    roots: &[PathBuf],
    filter: &dyn TextFilter,
) -> Result<TextDoc, Error> {
    text::check_absolute(path)?;
    let canonical = fs::canonicalize(path).map_err(|e| Error::io(path, e))?;
    if !text::canonical_roots(roots)
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        return Err(Error::not_allowed(path, "outside the agent memory folders"));
    }
    let mut doc = text::read_doc(path, MAX_READ_BYTES)?;
    let masked = filter.apply(&doc.text).into_owned();
    doc.masked = masked != doc.text;
    doc.text = masked;
    Ok(doc)
}

fn list(dir: &Path, keep: impl Fn(&Path) -> bool) -> Vec<(PathBuf, fs::Metadata)> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_owned(), 0)];
    while let Some((folder, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() && depth < MAX_DEPTH {
                stack.push((path, depth + 1));
            } else if kind.is_file()
                && keep(&path)
                && let Ok(meta) = entry.metadata()
            {
                out.push((path, meta));
                if out.len() >= MAX_FILES {
                    break;
                }
            }
        }
        if out.len() >= MAX_FILES {
            break;
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
