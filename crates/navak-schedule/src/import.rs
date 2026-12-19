//! Reading Claude Desktop's scheduled tasks so they can be offered for moving to Navak.
//!
//! Nothing here writes: files are only read, and nothing of Claude's changes.
//!
//! - Each task is a folder `<Claude settings folder>/scheduled-tasks/<name>/SKILL.md`
//!   (documented): a YAML header with `name` and `description`, the prompt below it. The
//!   settings folder is `CLAUDE_CONFIG_DIR` when set, otherwise `~/.claude`
//!   ([`claude_config_dir`]).
//! - Schedule, folder and on/off are not in that file. Claude Desktop keeps them in its
//!   data folder in a format that is not documented ([`desktop_data_dirs`]); they are
//!   read when found and readable, and every task whose schedule could not be taken says
//!   so in its [`Note`]s and comes in switched off.
//!
//! Files are read through [`navak_files`], which refuses links, junctions and devices on
//! the way and checks the size on the open file, so a task folder or file that leads out
//! of the tasks folder is skipped. A task's prompt never appears in an error or in
//! `Debug` output.
//!
//! [`plan_import`] turns candidates into Navak tasks as a pure function and recognises a
//! task imported before by its name and a hash of its prompt.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use navak_files::{Content, ReadOptions, RelPath, Root};
use sha2::{Digest, Sha256};

use crate::Schedule;
use crate::import_desktop::{self, DesktopState};
use crate::import_frontmatter::{self, HeaderKind};
use crate::plan::OverlapPolicy;

/// The folder under the Claude settings folder that holds one folder per task.
pub const TASKS_DIR: &str = "scheduled-tasks";
/// The file in a task's folder that holds its header and prompt.
pub const TASK_FILE: &str = "SKILL.md";
/// At most this many task folders are read; the rest are counted in
/// [`ImportReport::over_limit`].
pub const MAX_TASKS: usize = 200;
/// A task file larger than this is skipped.
pub const MAX_TASK_FILE_BYTES: u64 = 256 * 1024;
/// A Claude Desktop state file larger than this is not read.
pub const MAX_DESKTOP_STATE_BYTES: u64 = 4 * 1024 * 1024;
/// At most this many Claude Desktop state files (one per account) are read.
pub const MAX_DESKTOP_FILES: usize = 16;

/// The Claude settings folder: `CLAUDE_CONFIG_DIR` when set and not empty, otherwise
/// `<home>/.claude`.
pub fn claude_config_dir(config_dir_var: Option<&OsStr>, home: &Path) -> PathBuf {
    match config_dir_var {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home.join(".claude"),
    }
}

/// Existing folders where Claude Desktop may keep its data: `%APPDATA%\Claude`, and each
/// folder under `%LOCALAPPDATA%\Claude-Data` (where an install can move its data).
pub fn desktop_data_dirs(app_data: Option<&Path>, local_app_data: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(app_data) = app_data {
        let dir = app_data.join("Claude");
        if dir.is_dir() {
            dirs.push(dir);
        }
    }
    if let Some(local) = local_app_data {
        let base = local.join("Claude-Data");
        for name in import_desktop::plain_dirs(&base) {
            dirs.push(base.join(name));
        }
    }
    dirs
}

/// Where to read from.
#[derive(Debug, Clone, Copy)]
pub struct ImportSources<'a> {
    /// The Claude settings folder, see [`claude_config_dir`].
    pub config_dir: &'a Path,
    /// Claude Desktop data folders, see [`desktop_data_dirs`]; may be empty.
    pub desktop_data_dirs: &'a [PathBuf],
    /// The IANA time zone Claude Desktop's schedules are read in: the computer's own,
    /// since Desktop runs them in local time.
    pub time_zone: &'a str,
}

/// Why reading could not start at all.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ImportError {
    /// The tasks folder exists but is not a plain local folder, or cannot be opened.
    #[error("the scheduled tasks folder cannot be read: {0}")]
    TasksDir(#[source] navak_files::Error),
}

/// What reading found.
#[derive(Debug, Default)]
pub struct ImportReport {
    /// Tasks that can be offered, sorted by folder name.
    pub candidates: Vec<ImportCandidate>,
    /// Task folders that were not read, and why.
    pub skipped: Vec<SkippedTask>,
    /// Task folders not looked at because of [`MAX_TASKS`].
    pub over_limit: usize,
    /// Whether Claude Desktop's own record of schedules was found.
    pub schedule_source: ScheduleSource,
}

/// Where schedules came from.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScheduleSource {
    /// No Claude Desktop state file was found: every task needs its schedule set by hand.
    #[default]
    NotFound,
    /// Claude Desktop's state files, in a format that is not documented and may change.
    Undocumented {
        /// State files found.
        files: usize,
        /// Of them, files that could not be read or had another shape.
        unreadable: usize,
    },
}

/// One task found, ready to be shown and offered for import.
#[derive(Clone)]
pub struct ImportCandidate {
    /// The task's folder name, Claude Desktop's id for it.
    pub folder: String,
    /// The `name` from the header, or the folder name.
    pub name: String,
    /// The `description` from the header.
    pub description: Option<String>,
    /// The prompt: the file text after the header, line endings as `\n`.
    pub prompt: String,
    /// The schedule, already checked by [`Schedule::parse`].
    pub schedule: Option<Schedule>,
    /// The folder the task runs in.
    pub cwd: Option<PathBuf>,
    /// Whether the task was on in Claude Desktop; always `false` without a schedule.
    pub enabled: bool,
    /// What was missing or guessed.
    pub notes: Vec<Note>,
}

impl ImportCandidate {
    /// The key a later import recognises this task by.
    pub fn key(&self) -> ImportKey {
        ImportKey::new(&self.name, &self.prompt)
    }

    /// Whether something must be set by hand before the task can run as in Claude Desktop.
    pub fn needs_manual_setup(&self) -> bool {
        self.notes.iter().any(|n| n.needs_manual_setup())
    }
}

impl fmt::Debug for ImportCandidate {
    // The prompt is the user's text: only its length is shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportCandidate")
            .field("folder", &self.folder)
            .field("name", &self.name)
            .field("description", &self.description)
            .field("prompt_len", &self.prompt.len())
            .field(
                "schedule",
                &self.schedule.as_ref().map(Schedule::expression),
            )
            .field("cwd", &self.cwd)
            .field("enabled", &self.enabled)
            .field("notes", &self.notes)
            .finish()
    }
}

/// Something missing or guessed about a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Note {
    /// The file has no header; the whole file is the prompt.
    NoHeader,
    /// The file starts a header that is never closed; the whole file is the prompt.
    UnclosedHeader,
    /// Some header lines could not be read and were left out.
    BrokenHeaderLines,
    /// The header has no `name`; the folder name is used.
    NameFromFolder,
    /// The prompt is empty.
    EmptyPrompt,
    /// Some bytes of the file were not valid text and were replaced.
    LossyText,
    /// Schedule, folder and on/off come from Claude Desktop's undocumented state file.
    UndocumentedSource,
    /// No schedule was found for the task: set it by hand.
    ScheduleNotFound,
    /// The schedule is recorded in a form that is not understood: set it by hand.
    ScheduleUnreadable,
    /// The recorded schedule is not a valid five-field cron expression: set it by hand.
    ScheduleInvalid,
    /// Claude Desktop has differing records for this task: set it up by hand.
    ScheduleAmbiguous,
    /// The task's folder was not found: set it by hand.
    CwdNotFound,
    /// Whether the task was on is not known; it comes in switched off.
    EnabledUnknown,
}

impl Note {
    /// Whether this note asks for something to be set by hand.
    pub fn needs_manual_setup(self) -> bool {
        matches!(
            self,
            Self::ScheduleNotFound
                | Self::ScheduleUnreadable
                | Self::ScheduleInvalid
                | Self::ScheduleAmbiguous
                | Self::CwdNotFound
        )
    }
}

/// A task folder that was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedTask {
    /// The folder name.
    pub folder: String,
    /// Why.
    pub reason: SkipReason,
}

/// Why a task folder was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkipReason {
    /// The folder or its task file is a link or junction, which is not followed.
    Link,
    /// The folder has no task file.
    NoTaskFile,
    /// The task file is larger than [`MAX_TASK_FILE_BYTES`].
    TooLarge {
        /// Size of the file.
        len: u64,
    },
    /// The task file is not text.
    NotText,
    /// The folder name is not a valid file name.
    BadName,
    /// The task file could not be read.
    Unreadable,
}

/// How a task is recognised on a later import: its name and the SHA-256 of its prompt.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImportKey {
    /// The task's name.
    pub name: String,
    /// Lowercase hex SHA-256 of the prompt's UTF-8 bytes.
    pub prompt_sha256: String,
}

impl ImportKey {
    /// The key of a task with this name and prompt.
    pub fn new(name: &str, prompt: &str) -> Self {
        let digest = Sha256::digest(prompt.as_bytes());
        let prompt_sha256 = digest.iter().map(|b| format!("{b:02x}")).collect();
        Self {
            name: name.to_owned(),
            prompt_sha256,
        }
    }
}

/// A Navak task made from a candidate.
#[derive(Clone)]
pub struct NewTask {
    /// Name shown in Navak.
    pub name: String,
    /// Description shown in Navak.
    pub description: Option<String>,
    /// The prompt.
    pub prompt: String,
    /// The schedule; `None` until set by hand.
    pub schedule: Option<Schedule>,
    /// The folder to run in; `None` until set by hand.
    pub cwd: Option<PathBuf>,
    /// On only when it was on in Claude Desktop and has a schedule and a folder.
    pub enabled: bool,
    /// Skip a start while the previous run goes on, as Claude Desktop does.
    pub overlap: OverlapPolicy,
    /// Recognises this task on a later import.
    pub key: ImportKey,
    /// What is still missing or was guessed.
    pub notes: Vec<Note>,
}

impl fmt::Debug for NewTask {
    // The prompt is the user's text: only its length is shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewTask")
            .field("name", &self.name)
            .field("prompt_len", &self.prompt.len())
            .field(
                "schedule",
                &self.schedule.as_ref().map(Schedule::expression),
            )
            .field("cwd", &self.cwd)
            .field("enabled", &self.enabled)
            .field("overlap", &self.overlap)
            .field("key", &self.key)
            .field("notes", &self.notes)
            .finish()
    }
}

/// What to do with one candidate.
#[derive(Debug, Clone)]
pub enum ImportAction {
    /// Create this task.
    Create(Box<NewTask>),
    /// A task with the same name and prompt was imported before, or appears twice.
    AlreadyImported {
        /// The candidate's folder name.
        folder: String,
        /// The key that matched.
        key: ImportKey,
    },
}

/// Turns candidates into Navak tasks; `existing` are the keys of tasks imported before.
/// One action per candidate, in order.
pub fn plan_import(candidates: &[ImportCandidate], existing: &[ImportKey]) -> Vec<ImportAction> {
    let mut seen: Vec<ImportKey> = existing.to_vec();
    candidates
        .iter()
        .map(|c| {
            let key = c.key();
            if seen.contains(&key) {
                return ImportAction::AlreadyImported {
                    folder: c.folder.clone(),
                    key,
                };
            }
            seen.push(key.clone());
            ImportAction::Create(Box::new(NewTask {
                name: c.name.clone(),
                description: c.description.clone(),
                prompt: c.prompt.clone(),
                schedule: c.schedule.clone(),
                cwd: c.cwd.clone(),
                enabled: c.enabled && c.schedule.is_some() && c.cwd.is_some(),
                overlap: OverlapPolicy::Skip,
                key,
                notes: c.notes.clone(),
            }))
        })
        .collect()
}

/// Reads every task and, when found, Claude Desktop's record of schedules.
///
/// A missing tasks folder gives an empty report.
///
/// # Errors
///
/// [`ImportError::TasksDir`] when the tasks folder exists but is reached through a link,
/// is not on a local drive or cannot be opened.
pub fn read_candidates(sources: &ImportSources<'_>) -> Result<ImportReport, ImportError> {
    read_selected_candidates(sources, &[])
}

/// Reads only the named folders, or performs bounded discovery for an empty selection.
///
/// # Errors
/// Returns the same root errors as [`read_candidates`].
pub fn read_selected_candidates(
    sources: &ImportSources<'_>,
    selected: &[String],
) -> Result<ImportReport, ImportError> {
    let tasks_dir = sources.config_dir.join(TASKS_DIR);
    let mut report = ImportReport::default();
    if !tasks_dir.exists() {
        return Ok(report);
    }
    let root = Root::new(&tasks_dir).map_err(ImportError::TasksDir)?;

    let mut record = |folder, task| match task {
        Ok(candidate) => report.candidates.push(candidate),
        Err(reason) => report.skipped.push(SkippedTask { folder, reason }),
    };
    if selected.is_empty() {
        let folders = task_folders(root.path());
        report.over_limit = folders.len().saturating_sub(MAX_TASKS);
        for (folder, is_link) in folders.into_iter().take(MAX_TASKS) {
            let task = read_task(&root, &folder, is_link);
            record(folder, task);
        }
    } else {
        let folders = selected.iter().collect::<std::collections::BTreeSet<_>>();
        report.over_limit = folders.len().saturating_sub(MAX_TASKS);
        for folder in folders.into_iter().take(MAX_TASKS) {
            if let Some(task) = read_selected_task(&root, folder) {
                record(folder.clone(), task);
            }
        }
    }

    let wanted = report
        .candidates
        .iter()
        .map(|task| task.folder.as_str())
        .collect();
    let mut desktop = DesktopState::default();
    for dir in sources.desktop_data_dirs {
        import_desktop::read_state(dir, &wanted, &mut desktop);
    }
    if desktop.files_found > 0 {
        report.schedule_source = ScheduleSource::Undocumented {
            files: desktop.files_found,
            unreadable: desktop.files_unreadable,
        };
    }
    for candidate in &mut report.candidates {
        apply_desktop(candidate, &desktop, sources.time_zone);
    }
    Ok(report)
}

// Pin the directory across the exact spelling check and read. Windows also accepts
// different case and short-name aliases when opening a path.
fn read_selected_task(root: &Root, folder: &str) -> Option<Result<ImportCandidate, SkipReason>> {
    if RelPath::root().join(folder).is_err() {
        return Some(Err(SkipReason::BadName));
    }
    let dir = root.path().join(folder);
    let _held = match Root::pin_local_dir(&dir) {
        Ok(held) => held,
        Err(navak_files::Error::NotFound | navak_files::Error::NotADirectory) => return None,
        Err(navak_files::Error::Link) => return Some(Err(SkipReason::Link)),
        Err(_) => return Some(Err(SkipReason::Unreadable)),
    };
    match std::fs::canonicalize(&dir) {
        Ok(actual) if actual.file_name() == Some(OsStr::new(folder)) => {
            Some(read_task(root, folder, false))
        }
        Ok(_) => None,
        Err(_) => Some(Err(SkipReason::Unreadable)),
    }
}

/// Folder names in the tasks folder, sorted, each with whether it is a link.
fn task_folders(dir: &Path) -> Vec<(String, bool)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, bool)> = entries
        .take(MAX_TASKS * 4)
        .filter_map(Result::ok)
        .filter_map(|e| {
            let kind = e.file_type().ok()?;
            let name = e.file_name().into_string().ok()?;
            // `symlink_metadata` reports junctions and links to folders as links.
            (kind.is_dir() || kind.is_symlink()).then_some((name, kind.is_symlink()))
        })
        .collect();
    out.sort();
    out
}

fn read_task(root: &Root, folder: &str, is_link: bool) -> Result<ImportCandidate, SkipReason> {
    if is_link {
        return Err(SkipReason::Link);
    }
    let rel = RelPath::parse(folder)
        .and_then(|dir| dir.join(TASK_FILE))
        .map_err(|_| SkipReason::BadName)?;
    let options = ReadOptions {
        page_bytes: MAX_TASK_FILE_BYTES as usize,
        max_file_bytes: MAX_TASK_FILE_BYTES,
        ..ReadOptions::default()
    };
    let text = read_text(root, &rel, &options)?;
    let parsed = import_frontmatter::parse(&text.text);

    let mut notes = Vec::new();
    match parsed.header {
        HeaderKind::None => notes.push(Note::NoHeader),
        HeaderKind::Unclosed => notes.push(Note::UnclosedHeader),
        HeaderKind::Closed => {}
    }
    if parsed.broken_lines {
        notes.push(Note::BrokenHeaderLines);
    }
    if text.lossy {
        notes.push(Note::LossyText);
    }
    let name = parsed.name.unwrap_or_else(|| {
        notes.push(Note::NameFromFolder);
        folder.to_owned()
    });
    if parsed.body.is_empty() {
        notes.push(Note::EmptyPrompt);
    }
    Ok(ImportCandidate {
        folder: folder.to_owned(),
        name,
        description: parsed.description,
        prompt: parsed.body,
        schedule: None,
        cwd: None,
        enabled: false,
        notes,
    })
}

/// Fills schedule, folder and on/off from Claude Desktop's record.
fn apply_desktop(candidate: &mut ImportCandidate, desktop: &DesktopState, time_zone: &str) {
    let notes = &mut candidate.notes;
    let Some(entry) = desktop.entries.get(&candidate.folder) else {
        notes.push(Note::ScheduleNotFound);
        notes.push(Note::CwdNotFound);
        return;
    };
    notes.push(Note::UndocumentedSource);
    if entry.ambiguous {
        notes.push(Note::ScheduleAmbiguous);
        return;
    }
    match &entry.cron {
        Some(expr) => match Schedule::parse(expr, time_zone) {
            Ok(schedule) => candidate.schedule = Some(schedule),
            Err(_) => notes.push(Note::ScheduleInvalid),
        },
        None if entry.odd_fields => notes.push(Note::ScheduleUnreadable),
        None => notes.push(Note::ScheduleNotFound),
    }
    match &entry.cwd {
        Some(cwd) => candidate.cwd = Some(cwd.clone()),
        None => notes.push(Note::CwdNotFound),
    }
    match entry.enabled {
        Some(on) => candidate.enabled = on && candidate.schedule.is_some(),
        None => notes.push(Note::EnabledUnknown),
    }
}

/// Text of a file read through [`navak_files`], line endings as `\n`.
pub(crate) struct Text {
    pub(crate) text: String,
    pub(crate) lossy: bool,
}

/// Reads the whole of a small text file below `root`; links, devices and files over the
/// limit are refused.
pub(crate) fn read_text(
    root: &Root,
    rel: &RelPath,
    options: &ReadOptions,
) -> Result<Text, SkipReason> {
    let page = navak_files::read(root, rel, options).map_err(|err| match err {
        navak_files::Error::Link => SkipReason::Link,
        navak_files::Error::NotFound => SkipReason::NoTaskFile,
        navak_files::Error::TooLarge { len, .. } => SkipReason::TooLarge { len },
        _ => SkipReason::Unreadable,
    })?;
    // The file grew past the limit between the size check and the read.
    if page.next_offset.is_some() {
        return Err(SkipReason::TooLarge { len: page.len });
    }
    match page.content {
        Content::Text { text, lossy, .. } => Ok(Text {
            text: text.replace("\r\n", "\n").replace('\r', "\n"),
            lossy,
        }),
        Content::Binary(_) => Err(SkipReason::NotText),
    }
}
