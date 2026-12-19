//! One pass over the history: finds new, appended, replaced and removed transcripts
//! and brings the index up to date with them.
//!
//! Runs on a blocking thread. It is gentle with the machine: one indexing thread with a
//! small arena, a pause after every few megabytes read, and a commit every few seconds
//! rather than per file. It stops between files (and every few thousand lines) when the
//! engine stops or a rebuild is asked for; whatever it did not commit is dropped, and
//! the record still matches the last commit.

use std::fs;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use navak_core::model::AgentKind;
use navak_redact::Redactor;
use navak_search::{
    Event, HistoryWriter, PreparedSession, SearchIndex, SessionMeta, WriterOptions,
};
use sha2::{Digest as _, Sha256};

use super::parse::LineReader;
use super::state::{FileState, HEAD_BYTES, State, head_hash};

/// Arena of the writer: tantivy's minimum for one thread. A pass is background work;
/// a smaller arena only means more, smaller segments, which merges fold later.
pub(crate) const WRITER_BUDGET: usize = 15_000_000;
/// Longest line read; a longer one (a picture inlined as base64) is skipped whole.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Events handed to the writer at once, so a huge transcript never sits in memory whole.
const CHUNK_EVENTS: usize = 2_000;
/// Commit at least this often while a pass runs.
const COMMIT_EVERY: Duration = Duration::from_secs(5);
/// Pause after this many bytes read, so the pass leaves the disk and the processor to
/// the sessions.
const PAUSE_AFTER_BYTES: u64 = 4 * 1024 * 1024;
/// How long that pause is.
const PAUSE: Duration = Duration::from_millis(25);
/// Lines between checks whether to stop.
const LINES_PER_CHECK: usize = 2_000;
/// Deepest folder of Codex's sessions folder looked into (`YYYY/MM/DD`).
const CODEX_DEPTH: usize = 4;

/// Where the history is.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sources {
    /// Claude Code's projects folder of the user's own folders.
    pub(crate) claude: Option<PathBuf>,
    /// Codex's sessions folder of the user's own folders.
    pub(crate) codex: Option<PathBuf>,
    /// Further configuration folders of the agents, asked for at every pass: a folder
    /// that appears while the engine runs is indexed from the next pass on.
    pub(crate) extra: Option<HistoryFolders>,
}

/// Configuration folders of agent CLIs other than the user's own (a `CODEX_HOME` or
/// `CLAUDE_CONFIG_DIR` Navak gives a process), each with its agent; the history under
/// each is indexed like the user's own.
#[derive(Clone)]
pub(crate) struct HistoryFolders(
    pub(crate) std::sync::Arc<dyn Fn() -> Vec<(AgentKind, PathBuf)> + Send + Sync>,
);

impl std::fmt::Debug for HistoryFolders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryFolders").finish_non_exhaustive()
    }
}

/// Why a pass ended before the end.
#[derive(Debug)]
pub(crate) enum PassError {
    /// The engine stops or a rebuild was asked for.
    Interrupted,
    /// The index failed.
    Index(navak_search::SearchError),
    /// The record could not be written.
    State(io::ErrorKind),
    /// A transcript stopped being readable half way.
    Read(io::ErrorKind),
}

impl From<navak_search::SearchError> for PassError {
    fn from(e: navak_search::SearchError) -> Self {
        Self::Index(e)
    }
}

impl std::fmt::Display for PassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Interrupted => f.write_str("the pass was interrupted"),
            Self::Index(e) => e.fmt(f),
            Self::State(kind) => {
                write!(
                    f,
                    "the record of indexed files could not be written: {kind}"
                )
            }
            Self::Read(kind) => write!(f, "a transcript could not be read to the end: {kind}"),
        }
    }
}

/// What a finished pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PassStats {
    /// Transcripts in the index after the pass.
    pub(crate) files: usize,
    /// Read from the start (new, replaced or cut).
    pub(crate) full: usize,
    /// Read from where the last pass stopped.
    pub(crate) appended: usize,
    /// Gone from disk and removed from the index.
    pub(crate) removed: usize,
    /// Changed sources whose old prefix cannot safely be replayed.
    pub(crate) held_sources: usize,
    /// Documents written.
    pub(crate) documents: usize,
}

/// What a pass needs.
pub(crate) struct Pass<'a> {
    pub(crate) index: &'a SearchIndex,
    pub(super) history: &'a super::history::History,
    pub(crate) state_file: &'a Path,
    pub(crate) sources: &'a Sources,
    pub(crate) redactor: &'a Redactor,
    /// Clear the index first.
    pub(crate) clear: bool,
    /// Set when the pass should stop.
    pub(crate) stop: &'a dyn Fn() -> bool,
    /// Told the number of files in the index after each commit.
    pub(crate) progress: &'a dyn Fn(usize),
}

/// A transcript found on disk.
struct Found {
    path: PathBuf,
    agent: AgentKind,
    session: String,
    size: u64,
    mtime: i64,
}

impl Pass<'_> {
    /// Runs the pass.
    pub(crate) fn run(&self) -> Result<PassStats, PassError> {
        let mut state = State::load(self.state_file);
        let mut clear = self.clear;
        if state.opstamp != self.index.committed_opstamp()? {
            if !state.files.is_empty() {
                tracing::warn!("search: the index and its record disagree; building it again");
            }
            clear = true;
        }
        if clear {
            self.history.require_replayable()?;
            state = State::new();
        }
        let mut writer = self.index.writer(WriterOptions {
            memory_budget: WRITER_BUDGET,
            threads: 1,
        })?;
        if clear {
            writer.clear()?;
        }
        let mut stats = PassStats::default();
        let mut last_commit = Instant::now();
        let mut since_pause = 0_u64;
        let (found, complete) = self.list();
        let mut seen = std::collections::HashSet::with_capacity(found.len());
        for f in found {
            if (self.stop)() {
                return Err(PassError::Interrupted);
            }
            let key = f.path.to_string_lossy().into_owned();
            seen.insert(key.clone());
            let old = state.files.get(&key);
            if old.is_some_and(|o| o.size == f.size && o.mtime == f.mtime) {
                continue;
            }
            match self.index_file(&mut writer, &f, old, &mut stats) {
                Ok(Some(new)) => {
                    since_pause += new.offset.saturating_sub(old.map_or(0, |o| o.offset));
                    state.files.insert(key, new);
                }
                Ok(None) => {}
                Err(FileError::Protected) => {
                    stats.held_sources += 1;
                }
                Err(FileError::Interrupted) => return Err(PassError::Interrupted),
                Err(FileError::Index(e)) => return Err(PassError::Index(e)),
                Err(FileError::Broken(kind)) => return Err(PassError::Read(kind)),
                // Gone or locked between the listing and the read: the next pass retries.
                Err(FileError::Io(kind)) => {
                    tracing::debug!(?kind, "search: a transcript could not be read this time");
                }
            }
            if since_pause >= PAUSE_AFTER_BYTES {
                since_pause = 0;
                std::thread::sleep(PAUSE);
            }
            if last_commit.elapsed() >= COMMIT_EVERY {
                state.opstamp = writer.commit()?;
                state
                    .save(self.state_file)
                    .map_err(|e| PassError::State(e.kind()))?;
                (self.progress)(state.files.len());
                last_commit = Instant::now();
            }
        }
        // Only when every folder was listed: a folder that could not be read this time
        // would otherwise look like all its transcripts were deleted.
        if complete {
            let gone: Vec<String> = state
                .files
                .keys()
                .filter(|k| !seen.contains(*k))
                .cloned()
                .collect();
            for key in gone {
                if let Some(old) = state.files.remove(&key) {
                    writer.delete_session(&old.session);
                    stats.removed += 1;
                }
            }
        }
        if clear || stats.full != 0 || stats.appended != 0 || stats.removed != 0 {
            state.opstamp = writer.finish()?;
            state
                .save(self.state_file)
                .map_err(|e| PassError::State(e.kind()))?;
        }
        stats.files = state.files.len();
        (self.progress)(stats.files);
        Ok(stats)
    }

    /// Every transcript under the sources, and whether every folder could be read.
    fn list(&self) -> (Vec<Found>, bool) {
        let mut out = Vec::new();
        let mut complete = true;
        let mut folders: Vec<(AgentKind, PathBuf)> = Vec::new();
        if let Some(dir) = &self.sources.claude {
            folders.push((AgentKind::Claude, dir.clone()));
        }
        if let Some(dir) = &self.sources.codex {
            folders.push((AgentKind::Codex, dir.clone()));
        }
        if let Some(extra) = &self.sources.extra {
            for (agent, home) in (extra.0)() {
                // Where each CLI keeps its history under its configuration folder.
                let dir = match agent {
                    AgentKind::Claude => home.join("projects"),
                    AgentKind::Codex => home.join("sessions"),
                    AgentKind::Other(_) => continue,
                };
                folders.push((agent, dir));
            }
        }
        for (agent, dir) in folders {
            match agent {
                AgentKind::Claude => {
                    let mut pick = |name: &str| {
                        let stem = name.strip_suffix(".jsonl")?;
                        // Sub-agent transcripts are not sessions of their own.
                        if stem.starts_with("agent-") {
                            return None;
                        }
                        Some((AgentKind::Claude, stem.to_owned()))
                    };
                    complete &= walk(&dir, 1, &mut pick, &mut out);
                }
                AgentKind::Codex => {
                    let mut pick = |name: &str| {
                        let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
                        // `rollout-<time>-<thread id>`: the id is the last 36 characters.
                        let id = stem.get(stem.len().checked_sub(36)?..)?;
                        Some((AgentKind::Codex, id.to_owned()))
                    };
                    complete &= walk(&dir, CODEX_DEPTH, &mut pick, &mut out);
                }
                AgentKind::Other(_) => {}
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        (out, complete)
    }

    /// Indexes the part of `f` not yet in the index. `None` when nothing could be read.
    fn index_file(
        &self,
        writer: &mut HistoryWriter,
        f: &Found,
        old: Option<&FileState>,
        stats: &mut PassStats,
    ) -> Result<Option<FileState>, FileError> {
        let future_only = self.history.future_only()?;
        let protected = self.history.protected(&f.session)?
            || match old {
                Some(o) if o.session != f.session => self.history.protected(&o.session)?,
                _ => false,
            };
        let mut file = BufReader::with_capacity(64 * 1024, fs::File::open(&f.path)?);
        let identity = navak_win::file_rename::file_identity(file.get_ref());
        let identity = if future_only || protected {
            Some(identity.map_err(|_| FileError::Protected)?)
        } else {
            identity.ok()
        };
        let mut append_from = old.and_then(|o| {
            let same_agent = o.agent == agent_name(f.agent) && o.session == f.session;
            let not_cut = f.size >= o.offset;
            let same_head = o.head_len == 0
                || head_hash(&f.path, o.head_len).ok().flatten() == Some(o.head_hash);
            let same_file = !(future_only || protected) || o.file_identity == identity;
            (same_agent && not_cut && same_head && same_file).then_some(o)
        });
        let mut seal = append_from.and_then(|o| o.prefix_seal);
        if let Some(o) = append_from
            && (protected || future_only || seal.is_none())
        {
            let (end, actual, _) = prefix(&mut file, o.offset).map_err(FileError::from)?;
            // Never adopt a checksum calculated after the fact for a protected prefix.
            if end != o.offset || (protected || future_only) && seal != Some(actual) {
                append_from = None;
            } else {
                seal = Some(actual);
            }
        }
        let mut new = match append_from {
            Some(o) => FileState {
                size: f.size,
                mtime: f.mtime,
                ..o.clone()
            },
            None => {
                let head_len = f.size.min(HEAD_BYTES);
                FileState {
                    agent: agent_name(f.agent).to_owned(),
                    session: f.session.clone(),
                    project: String::new(),
                    size: f.size,
                    mtime: f.mtime,
                    offset: 0,
                    prefix_seal: Some([0; 32]),
                    file_identity: identity,
                    skip_partial: false,
                    head_len,
                    head_hash: head_hash(&f.path, head_len)?.unwrap_or(0),
                }
            }
        };
        if append_from.is_none() {
            if future_only {
                // A newly discovered or replaced file can contain old text at any offset.
                // Start after everything already observed, even when it first appears later.
                let (end, seal, partial) = prefix(&mut file, f.size).map_err(FileError::from)?;
                new.offset = end;
                new.prefix_seal = Some(seal);
                new.skip_partial = partial;
                writer.delete_session(&f.session);
                if let Some(o) = old
                    && o.session != f.session
                {
                    writer.delete_session(&o.session);
                }
                stats.full += 1;
                return Ok(Some(new));
            }
            if protected {
                return Err(FileError::Protected);
            }
        }
        // Opened before anything changes in the index: a file that cannot be read now
        // is skipped whole and tried again on the next pass.
        new.file_identity = identity;
        if append_from.is_some() {
            new.prefix_seal = seal;
        }
        file.seek(SeekFrom::Start(new.offset))?;
        if append_from.is_some() {
            stats.appended += 1;
        } else {
            // A file read again from the start replaces what the index had of it.
            writer.delete_session(&f.session);
            if let Some(o) = old
                && o.session != f.session
            {
                writer.delete_session(&o.session);
            }
            stats.full += 1;
        }
        // From here on the index has changed: a failure ends the pass, which drops
        // everything since the last commit, so the record and the index still agree.
        self.read_rest(writer, f, file, new, stats).map(Some)
    }

    fn read_rest(
        &self,
        writer: &mut HistoryWriter,
        f: &Found,
        mut file: BufReader<fs::File>,
        mut new: FileState,
        stats: &mut PassStats,
    ) -> Result<FileState, FileError> {
        let mut reader =
            LineReader::with_project((!new.project.is_empty()).then(|| new.project.clone()));
        reader.extra_tool_lookahead = self
            .redactor
            .known()
            .hold()
            .saturating_sub(navak_redact::MAX_HOLD);
        let mut position = new.offset;
        let mut seal = new.prefix_seal.unwrap_or([0; 32]);
        let mut line = Vec::new();
        let mut events = Vec::new();
        let mut lines = 0_usize;
        loop {
            line.clear();
            let (read, complete) =
                read_line_hashed(&mut file, &mut line, MAX_LINE_BYTES, &mut seal)
                    .map_err(|e| FileError::Broken(e.kind()))?;
            if read == 0 || !complete {
                // The end, or a line the agent is still writing: read it next time.
                break;
            }
            if new.skip_partial {
                new.skip_partial = false;
            } else if line.len() <= MAX_LINE_BYTES {
                reader.read(f.agent, position, &line, &mut events);
            }
            position += read;
            lines += 1;
            if lines.is_multiple_of(LINES_PER_CHECK) && (self.stop)() {
                return Err(FileError::Interrupted);
            }
            if events.len() >= CHUNK_EVENTS
                || reader.extra_tool_lookahead != 0 && line.len() > navak_redact::MAX_HOLD
            {
                stats.documents += self.write(writer, &new, &reader, &mut events)?;
            }
        }
        stats.documents += self.write(writer, &new, &reader, &mut events)?;
        new.offset = position;
        new.prefix_seal = Some(seal);
        if let Some(p) = reader.project {
            new.project = p;
        }
        Ok(new)
    }

    fn write(
        &self,
        writer: &mut HistoryWriter,
        file: &FileState,
        reader: &LineReader,
        events: &mut Vec<Event>,
    ) -> Result<usize, FileError> {
        if events.is_empty() {
            return Ok(0);
        }
        let meta = SessionMeta {
            session: file.session.clone(),
            agent: file.agent.clone(),
            project: reader
                .project
                .clone()
                .unwrap_or_else(|| file.project.clone()),
        };
        let prepared = PreparedSession::new(meta, events.drain(..), self.redactor);
        if prepared.has_known_redactions() {
            self.history.protect(&file.session)?;
        }
        writer.append_session(&prepared)?;
        Ok(prepared.len())
    }
}

enum FileError {
    Protected,
    Interrupted,
    Index(navak_search::SearchError),
    /// Reading failed before the index changed: skip the file this time.
    Io(io::ErrorKind),
    /// Reading failed after the index changed: end the pass.
    Broken(io::ErrorKind),
}

impl From<io::Error> for FileError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.kind())
    }
}

impl From<navak_search::SearchError> for FileError {
    fn from(e: navak_search::SearchError) -> Self {
        Self::Index(e)
    }
}

/// The name an agent has in the index.
pub(crate) fn agent_name(agent: AgentKind) -> &'static str {
    agent.as_str()
}

/// Collects `.jsonl` files under `root` down to `depth` folders, never following links.
/// `pick` decides from a file's name whether it is a transcript. Returns whether every
/// folder could be read; a missing root is an empty, complete listing.
fn walk(
    root: &Path,
    depth: usize,
    pick: &mut dyn FnMut(&str) -> Option<(AgentKind, String)>,
    out: &mut Vec<Found>,
) -> bool {
    let mut complete = true;
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    while let Some((dir, level)) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound && level == 0 => return true,
            Err(_) => {
                complete = false;
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            // `file_type` does not follow links: a link or junction is neither.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if level < depth {
                    stack.push((entry.path(), level + 1));
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some((agent, session)) = pick(name) else {
                continue;
            };
            let path = entry.path();
            if level == 0 && agent == AgentKind::Claude {
                // Claude Code keeps sessions one folder down, one folder per project.
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
            out.push(Found {
                path,
                agent,
                session,
                size: meta.len(),
                mtime,
            });
        }
    }
    complete
}

/// Reads one line into `buf`, keeping at most `cap` bytes of it (and one more, so the
/// caller can tell it was longer). Returns the bytes consumed and whether the line
/// ended with a newline.
/// Verify only changed protected transcripts. Normal appends extend the chain from
/// newly consumed lines; unchanged files never enter this function.
fn prefix(file: &mut (impl BufRead + Seek), limit: u64) -> io::Result<(u64, [u8; 32], bool)> {
    file.seek(SeekFrom::Start(0))?;
    let mut input = std::io::Read::take(&mut *file, limit);
    let mut buf = Vec::new();
    let mut seal = [0; 32];
    let mut end = 0;
    loop {
        buf.clear();
        let (n, complete) = read_line_hashed(&mut input, &mut buf, 0, &mut seal)?;
        if !complete {
            if end + n != limit {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            return Ok((end, seal, n != 0));
        }
        end += n;
    }
}

#[cfg(test)]
fn read_line_capped(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    cap: usize,
) -> io::Result<(u64, bool)> {
    read_line_hashed(reader, buf, cap, &mut [0; 32])
}

fn read_line_hashed(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    cap: usize,
    seal: &mut [u8; 32],
) -> io::Result<(u64, bool)> {
    let mut line_hash = Sha256::new();
    let mut consumed = 0_u64;
    loop {
        let available = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok((consumed, false));
        }
        let (chunk, done) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (&available[..=i], true),
            None => (available, false),
        };
        let room = (cap + 1).saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        line_hash.update(chunk);
        let n = chunk.len();
        reader.consume(n);
        consumed += n as u64;
        if done {
            *seal = Sha256::new()
                .chain_update(*seal)
                .chain_update(line_hash.finalize())
                .finalize()
                .into();
            return Ok((consumed, true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_without_a_newline_is_not_complete_and_a_long_line_is_capped() {
        let mut r = io::Cursor::new(b"abcdef\nxyz".to_vec());
        let mut buf = Vec::new();
        assert_eq!(read_line_capped(&mut r, &mut buf, 3).unwrap(), (7, true));
        assert_eq!(buf, b"abcd");
        buf.clear();
        assert_eq!(read_line_capped(&mut r, &mut buf, 10).unwrap(), (3, false));
        assert_eq!(buf, b"xyz");
    }
}
