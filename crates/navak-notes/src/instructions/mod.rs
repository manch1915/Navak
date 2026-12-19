//! Agent instruction files: which ones an agent loads for a folder, what text it gets from
//! them, and reading and saving one file.
//!
//! The rules follow each agent's documentation as of December 2026:
//!
//! - **Claude Code.** The managed file; `CLAUDE.md` and `rules/**/*.md` in the user's
//!   Claude folder; then, for every folder from the top down to the working folder,
//!   `CLAUDE.md`, `.claude/CLAUDE.md` and `CLAUDE.local.md` (nearer folders last);
//!   `AGENTS.md` and `.claude/AGENTS.md` in the same folders only when none of them has a
//!   Claude file ([`AgentsMdMode`]); the project's `.claude/rules/**/*.md` without a
//!   `paths` field; the first 200 lines or 25 000 bytes of the auto memory `MEMORY.md`.
//!   Files in folders below the working folder, and rules with `paths`, load later, on
//!   demand. `@path` imports are expanded up to four steps deep; block HTML comments are
//!   removed; a file over 4 MiB is skipped.
//! - **Codex.** The first non-empty of `AGENTS.override.md` and `AGENTS.md` in the Codex
//!   home; then, from the project root down to the working folder, at most one file per
//!   folder (`AGENTS.override.md`, `AGENTS.md`, then the configured fallback names); all
//!   joined with blank lines and cut at 32 KiB in total.
//!
//! [`resolve`] lists the files, [`preview`] builds the merged text with the source of every
//! piece, [`read_file`] and [`save_file`] edit one file.
//!
//! Every path the module reads comes from the [`Request`]: home folders are parameters, so
//! tests run on temporary folders.

mod claude;
mod codex;
mod edit;
mod markdown;
mod preview;
mod walk;

use std::path::{Path, PathBuf};

pub use edit::{MAX_EDIT_BYTES, WriteRoots, read_file, save_file};
pub use preview::{Cut, Preview, PreviewSource, Reason, Segment, SourceStatus, Warning, preview};

/// The agent whose view of the instruction files is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Agent {
    /// Claude Code (`claude`).
    ClaudeCode,
    /// Codex (`codex`).
    Codex,
}

/// Whether Claude Code reads `AGENTS.md` next to `CLAUDE.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentsMdMode {
    /// `AGENTS.md` is read only when no folder on the way has a Claude file (the default).
    #[default]
    ClaudeMdOrAgentsMd,
    /// Both are read; a folder's `AGENTS.md` comes after its Claude files.
    ClaudeMdAndAgentsMd,
}

/// Claude Code settings that change which files load.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeSettings {
    /// How `AGENTS.md` is treated.
    pub agents_md: AgentsMdMode,
    /// `claudeMdExcludes`: patterns over absolute paths (`*`, `**`, `?`; `/` or `\`) of
    /// files that are not loaded. The managed file cannot be excluded.
    pub excludes: Vec<String>,
}

/// Codex settings that change which files load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexSettings {
    /// `project_doc_fallback_filenames`: names tried after `AGENTS.md` in each folder.
    pub fallback_filenames: Vec<String>,
    /// `project_doc_max_bytes`: the merged text is cut at this many bytes.
    pub max_bytes: usize,
}

impl Default for CodexSettings {
    fn default() -> Self {
        Self {
            fallback_filenames: Vec::new(),
            max_bytes: 32 * 1024,
        }
    }
}

/// Size limits; the defaults are the agents' own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Claude Code skips a file larger than this (4 MiB).
    pub max_file_bytes: u64,
    /// Claude Code cuts a file loaded on demand at this many characters (40 000 for a
    /// 200K context window).
    pub on_demand_chars: usize,
    /// Lines per file Claude Code recommends; a longer file gets a warning (200).
    pub recommended_lines: usize,
    /// How many import steps Claude Code follows (4).
    pub import_depth: usize,
    /// Lines of `MEMORY.md` loaded at start (200).
    pub memory_lines: usize,
    /// Bytes of `MEMORY.md` loaded at start (25 000).
    pub memory_bytes: usize,
    /// Folders below the working folder looked at for files loaded on demand.
    pub max_scan_dirs: usize,
    /// How deep below the working folder to look.
    pub max_scan_depth: usize,
    /// How deep below a `rules` folder to look.
    pub max_rule_depth: usize,
    /// Folders looked into below one `rules` folder.
    pub max_rule_dirs: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file_bytes: 4 * 1024 * 1024,
            on_demand_chars: 40_000,
            recommended_lines: 200,
            import_depth: 4,
            memory_lines: 200,
            memory_bytes: 25_000,
            max_scan_dirs: 2_000,
            max_scan_depth: 8,
            max_rule_depth: 8,
            max_rule_dirs: 500,
        }
    }
}

/// What to resolve: the agent, the folder it starts in and where its files live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The agent.
    pub agent: Agent,
    /// The folder the agent starts in (absolute).
    pub cwd: PathBuf,
    /// The project root, usually the git root. Codex reads from here down; Claude Code
    /// reads `.claude/rules` from here down. `None`: the working folder alone.
    pub project_root: Option<PathBuf>,
    /// The highest folder Claude Code's upward walk reaches. `None`: the root of the
    /// working folder's drive, as the agent does.
    pub top: Option<PathBuf>,
    /// The user's home folder, for `@~/` imports.
    pub home: Option<PathBuf>,
    /// The agent's own folder: `~/.claude` for Claude Code, `CODEX_HOME` for Codex.
    pub agent_home: Option<PathBuf>,
    /// Claude Code's managed instruction file, such as
    /// `C:\Program Files\ClaudeCode\CLAUDE.md`.
    pub managed_file: Option<PathBuf>,
    /// Claude Code's auto memory index (`MEMORY.md`), when auto memory is on.
    pub auto_memory: Option<PathBuf>,
    /// Claude Code settings.
    pub claude: ClaudeSettings,
    /// Codex settings.
    pub codex: CodexSettings,
    /// Size limits.
    pub limits: Limits,
    /// Whether [`preview`] runs instruction files through its filter too. The auto memory
    /// index always goes through it.
    pub mask_rules: bool,
}

/// Folders a preview may read from; see [`Request::read_roots`]. Unlike
/// [`WriteRoots`] it may hold the root of a drive, and it cannot be used to save a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRoots(Vec<PathBuf>);

impl ReadRoots {
    /// The folders.
    pub fn as_slice(&self) -> &[PathBuf] {
        &self.0
    }
}

impl Request {
    /// A request with the agents' default settings and no home folders.
    pub fn new(agent: Agent, cwd: impl Into<PathBuf>) -> Self {
        Self {
            agent,
            cwd: cwd.into(),
            project_root: None,
            top: None,
            home: None,
            agent_home: None,
            managed_file: None,
            auto_memory: None,
            claude: ClaudeSettings::default(),
            codex: CodexSettings::default(),
            limits: Limits::default(),
            mask_rules: false,
        }
    }

    /// The folders files may be read from: the walk's top (or the working folder's drive),
    /// the project root, the working folder and every home folder given.
    pub fn read_roots(&self) -> ReadRoots {
        let top = self
            .top
            .clone()
            .unwrap_or_else(|| drive_root(&self.cwd).to_owned());
        let mut roots = vec![top, self.cwd.clone()];
        roots.extend(self.project_root.iter().cloned());
        roots.extend(self.home.iter().cloned());
        roots.extend(self.agent_home.iter().cloned());
        for file in [&self.managed_file, &self.auto_memory]
            .into_iter()
            .flatten()
        {
            roots.extend(file.parent().map(Path::to_path_buf));
        }
        ReadRoots(roots)
    }

    /// The folders a project file may import from without the agent asking first.
    pub(crate) fn workspace_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.cwd.clone()];
        roots.extend(self.project_root.iter().cloned());
        roots
    }
}

/// The first component of an absolute path (`C:\`, or `/`).
fn drive_root(path: &Path) -> &Path {
    path.ancestors().last().unwrap_or(path)
}

/// Where an instruction file comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    /// Claude Code's managed file.
    Managed,
    /// `CLAUDE.md` in the user's Claude folder.
    User,
    /// A file under `rules/` in the user's Claude folder.
    UserRule,
    /// `CLAUDE.md`, `.claude/CLAUDE.md` or `AGENTS.md` in a folder on the way.
    Project,
    /// `CLAUDE.local.md` in a folder on the way.
    Local,
    /// A file under a project's `.claude/rules/`.
    ProjectRule,
    /// Claude Code's auto memory `MEMORY.md`.
    AutoMemory,
    /// A file in the Codex home folder.
    CodexHome,
    /// A Codex file between the project root and the working folder.
    CodexProject,
    /// A file brought in by an `@path` import.
    Import,
}

impl Origin {
    /// Whether the file belongs to the user rather than to a project: its imports may
    /// reach anywhere the agent can read without asking.
    pub fn is_personal(self) -> bool {
        matches!(
            self,
            Self::Managed | Self::User | Self::UserRule | Self::AutoMemory | Self::CodexHome
        )
    }
}

/// When the agent reads a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    /// At the start of every session.
    Startup,
    /// Later, when the agent reads or edits a file in the folder.
    WhenFolderTouched,
    /// Later, when the agent reads or edits a file matching one of these patterns.
    WhenPathsMatch(Vec<String>),
}

/// Whether a file the list names is read, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// The file exists and is read.
    Read,
    /// The file does not exist; it could be created here.
    Absent,
    /// Matched by `claudeMdExcludes`.
    Excluded,
    /// Claude Code does not read `AGENTS.md` because a Claude file is on the way.
    ShadowedByClaudeMd,
    /// Codex reads another file of the same folder first.
    ShadowedInFolder,
    /// Empty (Codex skips it).
    Empty,
    /// Larger than the agent reads.
    TooLarge,
    /// The same file is already in the list under another role.
    Duplicate,
}

/// One instruction file in load order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesFile {
    /// Where the file is (or would be).
    pub path: PathBuf,
    /// What kind of file it is.
    pub origin: Origin,
    /// When the agent reads it.
    pub load: Load,
    /// Whether it is read.
    pub state: FileState,
    /// Size in bytes, if the file exists.
    pub size: Option<u64>,
}

/// The instruction files `request.agent` loads in `request.cwd`, in load order: files
/// read at start first, then files read on demand. Files that exist but are not read are
/// in the list with the reason; the main file of the agent's home and of the working
/// folder are listed as [`FileState::Absent`] when missing, so they can be created.
pub fn resolve(request: &Request) -> Vec<RulesFile> {
    match request.agent {
        Agent::ClaudeCode => claude::resolve(request),
        Agent::Codex => codex::resolve(request),
    }
}

/// The file's size, if it is a regular file (links are not followed).
pub(crate) fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map(|m| m.len())
}

/// The folders from `top` down to `cwd`, `top` first; just `cwd` when it is not below
/// `top`.
pub(crate) fn chain(top: &Path, cwd: &Path) -> Vec<PathBuf> {
    if !cwd.starts_with(top) {
        return vec![cwd.to_owned()];
    }
    let mut dirs: Vec<PathBuf> = cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(top))
        .map(Path::to_path_buf)
        .collect();
    dirs.reverse();
    dirs
}

/// The canonical path, for telling whether two paths name the same file.
pub(crate) fn same_file_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_runs_from_top_down_to_cwd() {
        let top = Path::new("/a");
        let got = chain(top, Path::new("/a/b/c"));
        assert_eq!(
            got,
            vec![
                PathBuf::from("/a"),
                PathBuf::from("/a/b"),
                PathBuf::from("/a/b/c")
            ]
        );
        assert_eq!(chain(top, Path::new("/x")), vec![PathBuf::from("/x")]);
    }
}
