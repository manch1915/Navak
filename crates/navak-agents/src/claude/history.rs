//! Index of Claude Code's own history: metadata of the transcripts it keeps in
//! `<config>/projects/<encoded-cwd>/<session-id>.jsonl`.
//!
//! Transcripts grow to hundreds of megabytes and single lines to several, so a
//! file is never read whole. The scanner reads a bounded window at the end (the
//! last timestamp and any title record Claude Code appends) and a bounded run
//! of lines at the start (the working directory, the start time and the first
//! real user message). Files whose size and modification time match what the
//! caller already knows are not opened at all.
//!
//! The encoded directory name is lossy (every non-alphanumeric character
//! becomes `-`), so the working directory is taken from the `cwd` field the
//! transcript records on its first lines.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use navak_core::model::Timestamp;
use serde::Deserialize;

/// Modification time (Unix ms) and size in bytes of a transcript, used to tell
/// whether it changed since it was indexed.
pub type FileStamp = (Timestamp, u64);

/// Bytes read from the end of a file. Title records and the last timestamp sit
/// in the final few lines; 64 KiB covered every one of 300 sampled transcripts.
const TAIL_BYTES: u64 = 64 * 1024;
/// Lines read from the start at most. The first user message was within the
/// first 400 lines in every sampled transcript, usually within 20.
const HEAD_MAX_LINES: usize = 500;
/// Bytes read from the start at most. Early lines carry large hook output and
/// tool listings; 99% of sampled transcripts reach the first user message
/// within 1.6 MB.
const HEAD_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Bytes of one line kept in memory. Longer lines are cut: their prefix still
/// yields the working directory or the start of a message.
const LINE_CAP: usize = 512 * 1024;
/// Titles longer than this are cut, in characters.
const TITLE_MAX_CHARS: usize = 80;
/// Threads used to read changed files. Reading is I/O-bound; parallel reads hide
/// disk latency. On 3,700 real transcripts 8 threads took 2.8 s against 4.2 s
/// with 4; the threads exist only for the duration of a scan.
const MAX_THREADS: usize = 8;

/// What the index knows about one transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptMeta {
    /// Claude Code's session id (the file stem), used with `--resume`.
    pub agent_session_id: String,
    /// The transcript file.
    pub path: PathBuf,
    /// Working directory of the session, from the transcript.
    pub cwd: Option<String>,
    /// Display title: a title record from the transcript, else the first real
    /// user message, one line, at most 80 characters.
    pub title: Option<String>,
    /// Time of the first timestamped record.
    pub created_at: Option<Timestamp>,
    /// Time of the latest timestamped record near the end of the file.
    pub last_activity_at: Option<Timestamp>,
    /// File size in bytes when it was read.
    pub size: u64,
    /// File modification time when it was read.
    pub mtime: Timestamp,
}

/// Result of [`scan`].
#[derive(Debug, Default)]
pub struct ScanResult {
    /// Transcripts that are new or whose stamp changed, read and parsed.
    pub changed: Vec<TranscriptMeta>,
    /// Transcripts whose stamp matched the known one; not opened.
    pub unchanged: Vec<PathBuf>,
    /// Known paths that no longer exist.
    pub removed: Vec<PathBuf>,
    /// Transcripts that could not be read, with the reason. Usually transient
    /// (a file being rotated); the next scan retries them.
    pub failed: Vec<(PathBuf, io::Error)>,
}

/// Claude Code's projects directory: `$CLAUDE_CONFIG_DIR/projects` when the
/// variable is set, else `~/.claude/projects`.
pub fn default_projects_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir).join("projects"));
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|h| !h.is_empty())?;
    Some(PathBuf::from(home).join(".claude").join("projects"))
}

/// Removes the history Claude Code wrote for working directories inside
/// `root`, a temporary folder a live test ran the real CLI in, so test runs
/// do not pile up in the user's project list. Returns how many project
/// folders were removed.
///
/// Refuses (returns 0) unless `root` lies strictly inside the system's
/// temporary folder: only a test's own folder is ever touched.
///
/// # Errors
/// A folder that exists but cannot be removed.
pub fn forget_temp_history(root: &Path) -> io::Result<usize> {
    match default_projects_dir() {
        Some(projects) => forget_history_under(&projects, root, &std::env::temp_dir()),
        None => Ok(0),
    }
}

/// [`forget_temp_history`] with the projects folder and the temporary root
/// given.
///
/// # Errors
/// A folder that exists but cannot be removed.
fn forget_history_under(projects_dir: &Path, root: &Path, temp: &Path) -> io::Result<usize> {
    let (Ok(real_root), Ok(temp)) = (fs::canonicalize(root), fs::canonicalize(temp)) else {
        return Ok(0);
    };
    if real_root == temp || !real_root.starts_with(&temp) || !real_root.is_dir() {
        return Ok(0);
    }
    let projects = match fs::canonicalize(projects_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        other => other?,
    };
    let prefixes = [root, real_root.as_path()].map(|path| {
        let text = path.to_string_lossy();
        super::transcript::encode_cwd(text.strip_prefix(r"\\?\").unwrap_or(&text))
            .to_ascii_lowercase()
    });
    let mut removed = 0;
    for entry in fs::read_dir(&projects)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !prefixes.iter().any(|prefix| {
            name.strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        }) || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let project = fs::canonicalize(entry.path())?;
        if project != entry.path() || project.parent() != Some(projects.as_path()) {
            continue;
        }
        // The folder name is lossy: a sibling named "<test>-work" and
        // "<test>/work" share it. Only remove verified session files.
        let mut touched = false;
        for transcript in fs::read_dir(&project)? {
            let transcript = transcript?;
            let path = transcript.path();
            if path
                .extension()
                .is_none_or(|extension| extension != "jsonl")
                || !transcript.file_type()?.is_file()
                || !test_transcript(&path, &real_root)?
            {
                continue;
            }
            // A CLI session's UUID also names the directory holding its
            // subagent transcripts and tool output.
            if path
                .file_stem()
                .and_then(|id| id.to_str())
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
            {
                let session_dir = path.with_extension("");
                if let Ok(real) = fs::canonicalize(&session_dir)
                    && real == session_dir
                    && real.is_dir()
                {
                    fs::remove_dir_all(real)?;
                }
            }
            fs::remove_file(path)?;
            touched = true;
        }
        if touched {
            match fs::remove_dir(&project) {
                Ok(()) => removed += 1,
                Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok(removed)
}

/// Uses only a top-level cwd from a CLI record and resolves the real
/// directory before removing anything, including through directory links.
fn test_transcript(path: &Path, root: &Path) -> io::Result<bool> {
    #[derive(Deserialize)]
    struct Location {
        cwd: PathBuf,
    }
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    let mut bytes = 0;
    for _ in 0..HEAD_MAX_LINES {
        let Some((len, truncated)) = read_capped_line(&mut reader, &mut line, LINE_CAP)? else {
            break;
        };
        if !truncated && let Ok(record) = serde_json::from_slice::<Location>(&line) {
            return Ok(record.cwd.is_absolute()
                && fs::canonicalize(record.cwd).is_ok_and(|cwd| cwd.starts_with(root)));
        }
        bytes += len;
        if bytes >= HEAD_MAX_BYTES {
            break;
        }
    }
    Ok(false)
}

/// Lists the session transcripts under `projects_dir` and reads the ones that
/// are not in `known` with the same stamp.
///
/// Sub-agent transcripts (in nested folders, or named `agent-*.jsonl`) are not
/// sessions and are skipped. A missing `projects_dir` yields an empty result.
///
/// # Errors
/// Fails only when `projects_dir` exists but cannot be listed; problems with
/// single files land in [`ScanResult::failed`].
pub fn scan(projects_dir: &Path, known: &HashMap<PathBuf, FileStamp>) -> io::Result<ScanResult> {
    let found = match list_transcripts(projects_dir) {
        Ok(found) => found,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };

    let mut result = ScanResult::default();
    let mut seen = HashSet::with_capacity(found.len());
    let mut to_read = Vec::new();
    for (path, stamp) in found {
        seen.insert(path.clone());
        if known.get(&path) == Some(&stamp) {
            result.unchanged.push(path);
        } else {
            to_read.push((path, stamp));
        }
    }
    result.removed = known
        .keys()
        .filter(|path| !seen.contains(*path))
        .cloned()
        .collect();
    result.removed.sort();

    let (changed, failed) = read_all(to_read);
    result.changed = changed;
    result.failed = failed;
    Ok(result)
}

/// Reads one transcript's metadata.
///
/// # Errors
/// Fails when the file cannot be opened or read.
pub fn read_transcript(path: &Path, stamp: FileStamp) -> io::Result<TranscriptMeta> {
    read_with_sidechain(path, stamp).map(|(meta, _)| meta)
}

fn read_with_sidechain(path: &Path, stamp: FileStamp) -> io::Result<(TranscriptMeta, bool)> {
    let (mtime, size) = stamp;
    let mut file = File::open(path)?;

    let tail_start = size.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = Vec::with_capacity(usize::try_from(size - tail_start).unwrap_or(0));
    // `take` because the agent may be appending while we read.
    (&mut file).take(TAIL_BYTES).read_to_end(&mut tail)?;
    let tail_info = parse_tail(&tail, tail_start > 0);

    let head_info = if tail_start == 0 {
        // The whole file is already in memory.
        parse_head(&mut tail.as_slice(), tail_info.title.is_none())?
    } else {
        file.seek(SeekFrom::Start(0))?;
        parse_head(
            &mut BufReader::with_capacity(64 * 1024, &mut file),
            tail_info.title.is_none(),
        )?
    };

    // Ordinary transcripts stay on the bounded head/tail path. Only a
    // candidate needs proof that it contains no main conversation.
    let sidechain_only = if (head_info.saw_sidechain || tail_info.saw_sidechain)
        && head_info.first_user_title.is_none()
    {
        if tail_start == 0 {
            solely_sidechain(&mut tail.as_slice())?
        } else {
            file.seek(SeekFrom::Start(0))?;
            solely_sidechain(&mut BufReader::new(file.take(size)))?
        }
    } else {
        false
    };
    let agent_session_id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok((
        TranscriptMeta {
            agent_session_id,
            path: path.to_path_buf(),
            cwd: head_info.cwd,
            title: tail_info.title.or(head_info.first_user_title),
            created_at: head_info.created_at,
            last_activity_at: tail_info.last_timestamp.or(head_info.created_at),
            size,
            mtime,
        },
        sidechain_only,
    ))
}

/// A top-level export of a worker conversation can have an ordinary UUID
/// for its file name. A mixed, incomplete or unrecognised file is kept.
fn solely_sidechain(reader: &mut impl BufRead) -> io::Result<bool> {
    #[derive(Deserialize)]
    struct Role<'a> {
        #[serde(rename = "type", default)]
        kind: &'a str,
        #[serde(rename = "isSidechain", default)]
        sidechain: bool,
    }
    let mut line = Vec::new();
    let mut seen = false;
    while let Some((_, truncated)) = read_capped_line(reader, &mut line, LINE_CAP)? {
        if line.is_empty() {
            continue;
        }
        if truncated {
            return Ok(false);
        }
        let Ok(role) = serde_json::from_slice::<Role<'_>>(&line) else {
            return Ok(false);
        };
        if matches!(role.kind, "user" | "assistant") {
            if !role.sidechain {
                return Ok(false);
            }
            seen = true;
        }
    }
    Ok(seen)
}

fn list_transcripts(projects_dir: &Path) -> io::Result<Vec<(PathBuf, FileStamp)>> {
    let mut found = Vec::new();
    for project in fs::read_dir(projects_dir)? {
        let project = project?;
        if !project.file_type()?.is_dir() {
            continue;
        }
        // A project directory that vanishes mid-scan is not worth failing over.
        let Ok(entries) = fs::read_dir(project.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.ends_with(".jsonl") || name.starts_with("agent-") {
                continue;
            }
            // On Windows this comes from the directory listing itself, so the
            // unchanged-file path costs no extra system call per file.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            found.push((entry.path(), (mtime_ms(meta.modified().ok()), meta.len())));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

fn mtime_ms(time: Option<SystemTime>) -> Timestamp {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

type Failed = Vec<(PathBuf, io::Error)>;

fn read_all(files: Vec<(PathBuf, FileStamp)>) -> (Vec<TranscriptMeta>, Failed) {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_THREADS)
        .min(files.len().max(1));
    let next = AtomicUsize::new(0);
    let out = Mutex::new((Vec::with_capacity(files.len()), Vec::new()));

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut changed = Vec::new();
                let mut failed = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, stamp)) = files.get(i) else {
                        break;
                    };
                    match read_with_sidechain(path, *stamp) {
                        Ok((meta, false)) => changed.push(meta),
                        Ok((_, true)) => {}
                        Err(e) => failed.push((path.clone(), e)),
                    }
                }
                // A poisoned lock only means another reader panicked; its
                // partial results are still valid to merge.
                let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
                out.0.append(&mut changed);
                out.1.append(&mut failed);
            });
        }
    });

    let (mut changed, failed) = out.into_inner().unwrap_or_else(|e| e.into_inner());
    changed.sort_by(|a: &TranscriptMeta, b| a.path.cmp(&b.path));
    (changed, failed)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct TailInfo {
    title: Option<String>,
    last_timestamp: Option<Timestamp>,
    saw_sidechain: bool,
}

/// Title records Claude Code appends: a title the user set, one it generated,
/// and (older versions) a summary.
#[derive(Deserialize)]
struct TitleRecord {
    #[serde(rename = "customTitle")]
    custom_title: Option<String>,
    #[serde(rename = "aiTitle")]
    ai_title: Option<String>,
    summary: Option<String>,
}

fn parse_tail(tail: &[u8], starts_mid_line: bool) -> TailInfo {
    let mut lines = tail.split(|&b| b == b'\n');
    if starts_mid_line {
        lines.next();
    }
    let mut last_timestamp = None;
    let mut saw_sidechain = false;
    let (mut custom, mut ai, mut summary) = (None, None, None);
    for line in lines {
        saw_sidechain |= sidechain_marker(line);
        if let Some(ts) = all_timestamps(line).max() {
            last_timestamp = last_timestamp.max(Some(ts));
        }
        let head = &line[..line.len().min(64)];
        let is_title = [
            &b"\"type\":\"custom-title\""[..],
            b"\"type\":\"ai-title\"",
            b"\"type\":\"summary\"",
        ]
        .iter()
        .any(|needle| find(head, needle).is_some());
        if !is_title {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<TitleRecord>(line) else {
            continue;
        };
        // Later records win: the user may rename a session several times.
        let clean = |t: Option<String>| t.and_then(|t| one_line(&t));
        custom = clean(record.custom_title).or(custom);
        ai = clean(record.ai_title).or(ai);
        summary = clean(record.summary).or(summary);
    }
    TailInfo {
        title: custom.or(ai).or(summary),
        last_timestamp,
        saw_sidechain,
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct HeadInfo {
    cwd: Option<String>,
    created_at: Option<Timestamp>,
    first_user_title: Option<String>,
    saw_sidechain: bool,
}

fn parse_head(reader: &mut impl BufRead, want_title: bool) -> io::Result<HeadInfo> {
    let mut info = HeadInfo::default();
    let mut line = Vec::new();
    let mut read_bytes = 0u64;
    for _ in 0..HEAD_MAX_LINES {
        let done = info.cwd.is_some()
            && info.created_at.is_some()
            && (!want_title || info.first_user_title.is_some());
        if done || read_bytes >= HEAD_MAX_BYTES {
            break;
        }
        let Some((consumed, truncated)) = read_capped_line(reader, &mut line, LINE_CAP)? else {
            break;
        };
        read_bytes += consumed;
        if !info.saw_sidechain {
            info.saw_sidechain = sidechain_marker(&line);
        }
        if info.created_at.is_none() {
            info.created_at = all_timestamps(&line).next();
        }
        if info.cwd.is_none() {
            info.cwd = string_field(&line, b"\"cwd\":\"").filter(|c| !c.is_empty());
        }
        if want_title && info.first_user_title.is_none() {
            info.first_user_title = user_text(&line, truncated).and_then(|t| clean_title(&t));
        }
    }
    Ok(info)
}

fn sidechain_marker(line: &[u8]) -> bool {
    find(&line[..line.len().min(1024)], br#""isSidechain":true"#).is_some()
}

/// Reads one line into `buf`, keeping at most `cap` bytes of it and skipping
/// the rest, so a multi-megabyte line costs I/O but not memory. Returns the
/// bytes consumed and whether the line was cut, or `None` at end of input.
fn read_capped_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    cap: usize,
) -> io::Result<Option<(u64, bool)>> {
    buf.clear();
    let mut consumed = 0u64;
    let mut truncated = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok((consumed > 0).then_some((consumed, truncated)));
        }
        let (chunk, used, end) = match available.iter().position(|&b| b == b'\n') {
            Some(i) => (&available[..i], i + 1, true),
            None => (available, available.len(), false),
        };
        let room = cap.saturating_sub(buf.len());
        if chunk.len() > room {
            truncated = true;
        }
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        reader.consume(used);
        consumed += used as u64;
        if end {
            return Ok(Some((consumed, truncated)));
        }
    }
}

/// The fields of a user record that matter for the title.
#[derive(Deserialize)]
struct UserRecord {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "isMeta", default)]
    is_meta: bool,
    #[serde(rename = "isSidechain", default)]
    is_sidechain: bool,
    #[serde(rename = "isCompactSummary", default)]
    is_compact_summary: bool,
    message: Option<UserMessage>,
}

#[derive(Deserialize)]
struct UserMessage {
    content: Option<Content>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

/// Text the user typed in this record, if it is a user record with text.
/// A cut line cannot be parsed as JSON, so its message text is recovered from
/// the prefix; flags such as `isMeta` come after the content and are unknown
/// then, but meta records are short and never cut.
fn user_text(line: &[u8], truncated: bool) -> Option<String> {
    let head = &line[..line.len().min(256)];
    find(head, b"\"type\":\"user\"")?;
    if truncated {
        return string_field(line, b"\"content\":\"")
            .or_else(|| string_field(line, b"\"text\":\""));
    }
    let record: UserRecord = serde_json::from_slice(line).ok()?;
    if record.kind != "user" || record.is_meta || record.is_sidechain || record.is_compact_summary {
        return None;
    }
    match record.message?.content? {
        Content::Text(text) => Some(text),
        Content::Blocks(blocks) => blocks
            .into_iter()
            .find(|b| b.kind == "text")
            .and_then(|b| b.text),
    }
}

/// Wrappers Claude Code puts around injected context; their content is not
/// what the user typed.
const DROPPED_TAGS: &[&str] = &[
    "system-reminder",
    "local-command-caveat",
    "local-command-stdout",
    "local-command-stderr",
    "command-message",
    "tools-used-before-summary",
];
/// Messages that start with these are written by the harness or another
/// agent, not by the user.
const NOT_FROM_USER: &[&str] = &["<task-notification", "<agent-message"];

/// Whether otherwise plain conversation text carries a Claude harness
/// wrapper. The caller can omit the whole joined message when it cannot
/// establish which pieces of a mixed or split block a person wrote.
pub fn contains_harness_wrapper(text: &str) -> bool {
    text.match_indices('<').any(|(start, _)| {
        let tag = text[start + 1..]
            .strip_prefix('/')
            .unwrap_or(&text[start + 1..]);
        let end = tag
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '/'))
            .unwrap_or(tag.len());
        let name = &tag[..end];
        DROPPED_TAGS.contains(&name)
            || NOT_FROM_USER.iter().any(|marker| {
                marker
                    .strip_prefix('<')
                    .is_some_and(|prefix| name.starts_with(prefix))
            })
            || matches!(name, "scheduled-task" | "command-name" | "command-args")
    })
}

/// Turns a raw user message into a title, or `None` when nothing the user
/// typed remains (a bare `/clear`, a notification, only injected context).
fn clean_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    // A scheduled run wraps a long boilerplate prompt; the task's name says more.
    if trimmed.starts_with("<scheduled-task")
        && let Some(name) = attribute(trimmed, "name")
    {
        return one_line(&name);
    }

    let mut text = raw.to_owned();
    for tag in DROPPED_TAGS {
        text = remove_blocks(&text, tag);
    }
    if let Some(name) = inner(&text, "command-name") {
        let args = inner(&text, "command-args").unwrap_or_default();
        let rest = remove_blocks(&remove_blocks(&text, "command-name"), "command-args");
        if args.trim().is_empty() && rest.trim().is_empty() {
            // `/clear`, `/model` and friends say nothing about the session.
            return None;
        }
        text = format!("{} {} {}", name.trim(), args.trim(), rest.trim());
    }
    let start = text.trim_start();
    if NOT_FROM_USER.iter().any(|p| start.starts_with(p)) {
        return None;
    }
    one_line(&text)
}

/// Collapses whitespace to single spaces and cuts to [`TITLE_MAX_CHARS`].
fn one_line(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = 0;
    for word in text.split_whitespace() {
        if chars > 0 {
            out.push(' ');
            chars += 1;
        }
        for c in word.chars() {
            if chars >= TITLE_MAX_CHARS {
                out.push('…');
                return Some(out);
            }
            out.push(c);
            chars += 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Removes every `<tag ...>...</tag>` block; an unclosed block runs to the end.
fn remove_blocks(text: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_tag(rest, &open) {
        out.push_str(&rest[..start]);
        out.push(' ');
        rest = match rest[start..].find(&close) {
            Some(end) => &rest[start + end + close.len()..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Position of `<tag` followed by `>` or whitespace, so `<command-name` does
/// not match `<command-names`.
fn find_tag(text: &str, open: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = text[from..].find(open) {
        let at = from + i;
        match text[at + open.len()..].chars().next() {
            Some(c) if c == '>' || c.is_whitespace() => return Some(at),
            None => return Some(at),
            _ => from = at + open.len(),
        }
    }
    None
}

/// Content of the first `<tag ...>...</tag>` block.
fn inner(text: &str, tag: &str) -> Option<String> {
    let start = find_tag(text, &format!("<{tag}"))?;
    let body_start = start + text[start..].find('>')? + 1;
    let close = format!("</{tag}>");
    let body_end = text[body_start..]
        .find(&close)
        .map_or(text.len(), |e| body_start + e);
    Some(text[body_start..body_end].to_owned())
}

/// Value of `name="..."` in the first tag of `text`.
fn attribute(text: &str, name: &str) -> Option<String> {
    let tag_end = text.find('>')?;
    let tag = &text[..tag_end];
    let key = format!(" {name}=\"");
    let start = tag.find(&key)? + key.len();
    let len = tag[start..].find('"')?;
    Some(tag[start..start + len].to_owned())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Decodes the JSON string that starts right after `key` (which ends with the
/// opening quote). Tolerates a string cut off by a truncated line.
///
/// Matching the raw bytes is safe from false hits inside other strings: there a
/// quote is escaped, so `"cwd":"` can only appear as structure.
fn string_field(line: &[u8], key: &[u8]) -> Option<String> {
    let start = find(line, key)? + key.len();
    Some(decode_json_string(&line[start..]))
}

/// Decodes JSON string content up to the closing quote or the end of input.
fn decode_json_string(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len().min(1024));
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => break,
            b'\\' => {
                let Some(&esc) = bytes.get(i + 1) else { break };
                i += 2;
                let c = match esc {
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    b'u' => {
                        let Some(unit) = hex4(bytes.get(i..i + 4)) else {
                            break;
                        };
                        i += 4;
                        let code = if (0xD800..0xDC00).contains(&unit)
                            && bytes.get(i..i + 2) == Some(b"\\u")
                        {
                            match hex4(bytes.get(i + 2..i + 6)) {
                                Some(low) if (0xDC00..0xE000).contains(&low) => {
                                    i += 6;
                                    0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00)
                                }
                                _ => unit,
                            }
                        } else {
                            unit
                        };
                        char::from_u32(code).unwrap_or('\u{FFFD}')
                    }
                    other => char::from(other),
                };
                let mut tmp = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    // A cut may split a UTF-8 sequence; lossy conversion drops just that char.
    String::from_utf8_lossy(&out).into_owned()
}

fn hex4(bytes: Option<&[u8]>) -> Option<u32> {
    let text = std::str::from_utf8(bytes?).ok()?;
    u32::from_str_radix(text, 16).ok()
}

/// Every `"timestamp":"<ISO 8601>"` value in a line, as Unix ms.
fn all_timestamps(line: &[u8]) -> impl Iterator<Item = Timestamp> + '_ {
    const KEY: &[u8] = b"\"timestamp\":\"";
    let mut from = 0;
    std::iter::from_fn(move || {
        loop {
            let at = from + find(line.get(from..)?, KEY)? + KEY.len();
            from = at;
            let end = line[at..].iter().position(|&b| b == b'"')?;
            if let Some(ts) = parse_iso8601(&line[at..at + end]) {
                return Some(ts);
            }
        }
    })
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fff]` followed by `Z` or `±HH:MM` into Unix ms.
pub(crate) fn parse_iso8601(s: &[u8]) -> Option<Timestamp> {
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(range)?;
        if part.is_empty() || !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    if s.get(4) != Some(&b'-') || s.get(7) != Some(&b'-') || !matches!(s.get(10), Some(b'T' | b' '))
    {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let mut i = 19;
    let mut millis = 0;
    if s.get(i) == Some(&b'.') {
        i += 1;
        let digits = s[i..].iter().take_while(|b| b.is_ascii_digit()).count();
        let frac = num(i..i + digits.min(3))?;
        millis = frac * 10i64.pow(3 - digits.min(3) as u32);
        i += digits;
    }
    let offset_minutes = match s.get(i) {
        Some(b'Z') | None => 0,
        Some(&sign @ (b'+' | b'-')) => {
            let h = num(i + 1..i + 3)?;
            let m = num(i + 4..i + 6)?;
            let total = h * 60 + m;
            if sign == b'+' { total } else { -total }
        }
        Some(_) => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_minutes * 60;
    Some(seconds * 1000 + millis)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const T0: &str = "2026-09-28T07:34:10.276Z";
    const T0_MS: i64 = 1_790_580_850_276;

    /// A user record with fields in the order Claude Code writes them (the
    /// `json!` macro would sort them, putting `cwd` before the message).
    fn user(text: &str, ts: &str) -> String {
        let content = serde_json::to_string(text).unwrap();
        format!(
            r#"{{"parentUuid":null,"isSidechain":false,"type":"user","message":{{"role":"user","content":{content}}},"uuid":"u","timestamp":"{ts}","cwd":"C:\\Projects\\demo","sessionId":"s"}}"#
        )
    }

    fn write(dir: &Path, rel: &str, lines: &[String]) -> PathBuf {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = File::create(&path).unwrap();
        for line in lines {
            writeln!(f, "{line}").unwrap();
        }
        path
    }

    fn stamp(path: &Path) -> FileStamp {
        let meta = fs::metadata(path).unwrap();
        (mtime_ms(meta.modified().ok()), meta.len())
    }

    #[test]
    fn parse_iso8601_should_read_claude_timestamps() {
        assert_eq!(parse_iso8601(T0.as_bytes()), Some(T0_MS));
    }

    #[test]
    fn parse_iso8601_should_apply_offsets_and_missing_fractions() {
        assert_eq!(
            (
                parse_iso8601(b"1970-01-01T00:00:00Z"),
                parse_iso8601(b"1970-01-01T01:00:00.5+01:00"),
                parse_iso8601(b"not a date"),
            ),
            (Some(0), Some(500), None)
        );
    }

    #[test]
    fn decode_json_string_should_handle_escapes_and_cuts() {
        assert_eq!(
            (
                decode_json_string(br#"C:\\Projects\\x","next""#),
                decode_json_string(br#"a\u00e9\ud83d\ude00\n"#),
                decode_json_string(br#"cut \u00"#),
            ),
            (
                r"C:\Projects\x".to_owned(),
                "a\u{e9}\u{1F600}\n".to_owned(),
                "cut ".to_owned()
            )
        );
    }

    #[test]
    fn clean_title_should_strip_injected_context() {
        let raw = "<system-reminder>\nrules\n</system-reminder>\n  Fix the   login\nbug ";

        assert_eq!(clean_title(raw).as_deref(), Some("Fix the login bug"));
    }

    #[test]
    fn clean_title_should_skip_bare_commands_and_notifications() {
        let clear = "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>";
        let note = "<task-notification><task-id>1</task-id></task-notification>";

        assert_eq!((clean_title(clear), clean_title(note)), (None, None));
    }

    #[test]
    fn clean_title_should_keep_commands_with_arguments() {
        let raw = "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>PR 42</command-args>";

        assert_eq!(clean_title(raw).as_deref(), Some("/review PR 42"));
    }

    #[test]
    fn clean_title_should_name_scheduled_runs_by_task() {
        let raw = "<scheduled-task name=\"daily-mail\" file=\"x\">\nThis is an automated run.</scheduled-task>";

        assert_eq!(clean_title(raw).as_deref(), Some("daily-mail"));
    }

    #[test]
    fn one_line_should_truncate_to_eighty_chars() {
        let long = "й".repeat(100);

        let title = one_line(&long).unwrap();

        assert_eq!(title.chars().count(), TITLE_MAX_CHARS + 1);
    }

    #[test]
    fn read_capped_line_should_bound_memory_and_consume_the_whole_line() {
        let input = format!("{}\nnext\n", "x".repeat(100));
        let mut reader = input.as_bytes();
        let mut buf = Vec::new();

        let first = read_capped_line(&mut reader, &mut buf, 10).unwrap();
        let first_len = buf.len();
        let second = read_capped_line(&mut reader, &mut buf, 10).unwrap();

        assert_eq!(
            (first, first_len, second, buf.as_slice()),
            (Some((101, true)), 10, Some((5, false)), &b"next"[..])
        );
    }

    #[test]
    fn read_transcript_should_take_cwd_title_and_times_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "p/abc.jsonl",
            &[
                r#"{"type":"mode","mode":"normal","sessionId":"abc"}"#.to_owned(),
                user("<system-reminder>x</system-reminder>", T0),
                user("Hello there", "2026-09-28T07:35:00.000Z"),
                user("later", "2026-09-28T08:00:00.000Z"),
            ],
        );

        let meta = read_transcript(&path, stamp(&path)).unwrap();

        assert_eq!(
            (
                meta.agent_session_id.as_str(),
                meta.cwd.as_deref(),
                meta.title.as_deref(),
                meta.created_at,
                meta.last_activity_at
            ),
            (
                "abc",
                Some(r"C:\Projects\demo"),
                Some("Hello there"),
                Some(T0_MS),
                Some(T0_MS + 1_549_724)
            )
        );
    }

    #[test]
    fn read_transcript_should_prefer_the_latest_custom_title() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "p/abc.jsonl",
            &[
                user("Hello there", T0),
                r#"{"type":"ai-title","aiTitle":"Generated","sessionId":"abc"}"#.to_owned(),
                r#"{"type":"custom-title","customTitle":"Old name","sessionId":"abc"}"#.to_owned(),
                r#"{"type":"custom-title","customTitle":"New name","sessionId":"abc"}"#.to_owned(),
            ],
        );

        let meta = read_transcript(&path, stamp(&path)).unwrap();

        assert_eq!(meta.title.as_deref(), Some("New name"));
    }

    #[test]
    fn read_transcript_should_skip_meta_and_tool_result_messages() {
        let dir = tempfile::tempdir().unwrap();
        let meta_line = serde_json::json!({
            "type": "user", "isMeta": true,
            "message": {"role": "user", "content": "Caveat: generated"},
            "timestamp": T0, "cwd": "C:\\p"
        })
        .to_string();
        let tool_result = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "tool_result", "content": "out"}]},
            "timestamp": T0, "cwd": "C:\\p"
        })
        .to_string();
        let blocks = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "image"}, {"type": "text", "text": "Look at this"}]},
            "timestamp": T0, "cwd": "C:\\p"
        })
        .to_string();
        let path = write(dir.path(), "p/a.jsonl", &[meta_line, tool_result, blocks]);

        let meta = read_transcript(&path, stamp(&path)).unwrap();

        assert_eq!(meta.title.as_deref(), Some("Look at this"));
    }

    #[test]
    fn read_transcript_should_bound_reading_of_huge_lines() {
        let dir = tempfile::tempdir().unwrap();
        let huge_hook = format!(
            r#"{{"type":"attachment","attachment":{{"stdout":"{}"}},"timestamp":"{T0}","cwd":"C:\\p"}}"#,
            "x".repeat(3 * LINE_CAP)
        );
        let huge_user = user(&format!("Please {}", "y".repeat(2 * LINE_CAP)), T0);
        let path = write(dir.path(), "p/a.jsonl", &[huge_hook, huge_user]);

        let meta = read_transcript(&path, stamp(&path)).unwrap();

        // The hook line is cut before its cwd, so cwd comes from the user line,
        // whose cut prefix still yields the message start.
        assert_eq!(
            (
                meta.cwd,
                meta.title.map(|t| t.chars().take(8).collect::<String>())
            ),
            (None, Some("Please y".to_owned()))
        );
    }

    #[test]
    fn forget_history_should_remove_only_the_folders_of_a_test_root_inside_temp() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("Temp");
        let root = temp.join(".tmpAbc123");
        let projects = dir.path().join("projects");
        let enc = |p: &Path| super::super::transcript::encode_cwd(&p.to_string_lossy());
        let names = [
            enc(&root.join("work")),
            enc(&root.join("repo")),
            format!("{}9", enc(&root)), // `.tmpAbc1239`: another test's root
            "C--Projects-docpilot".to_owned(),
        ];
        for name in &names {
            fs::create_dir_all(projects.join(name)).unwrap();
        }
        let work = root.join("work");
        let repo = root.join("repo");
        let sibling = temp.join(".tmpAbc123-work");
        for (cwd, file) in [(&work, "work"), (&repo, "repo"), (&sibling, "other")] {
            fs::create_dir_all(cwd).unwrap();
            let record = serde_json::json!({"cwd": cwd});
            fs::write(
                projects.join(enc(cwd)).join(format!("{file}.jsonl")),
                record.to_string(),
            )
            .unwrap();
        }
        assert_eq!(enc(&work), enc(&sibling));

        let outside = forget_history_under(&projects, &dir.path().join("mine"), &temp).unwrap();
        let removed = forget_history_under(&projects, &root, &temp).unwrap();

        let left: Vec<bool> = names.iter().map(|n| projects.join(n).exists()).collect();
        assert_eq!((outside, removed), (0, 1));
        assert_eq!(left, [true, false, true, true]);
        assert!(!projects.join(&names[0]).join("work.jsonl").exists());
        assert!(projects.join(&names[0]).join("other.jsonl").is_file());
        assert_eq!(
            forget_history_under(&projects, &temp, &temp).unwrap(),
            0,
            "the temporary folder itself is never a test root"
        );
    }

    #[test]
    fn scan_should_skip_subagents_and_unchanged_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let a = write(root, "p1/a.jsonl", &[user("A", T0)]);
        let b = write(root, "p2/b.jsonl", &[user("B", T0)]);
        write(root, "p1/agent-1.jsonl", &[user("sub", T0)]);
        write(root, "p1/a/subagents/agent-2.jsonl", &[user("sub", T0)]);
        let side = user("worker", T0).replace(r#""isSidechain":false"#, r#""isSidechain":true"#);
        write(root, "p1/worker-session.jsonl", std::slice::from_ref(&side));
        let mixed = write(root, "p1/mixed.jsonl", &[side, user("main", T0)]);
        let gone = root.join("p9/gone.jsonl");
        let known = HashMap::from([(a.clone(), stamp(&a)), (gone.clone(), (1, 1))]);

        let result = scan(root, &known).unwrap();

        let changed: Vec<_> = result.changed.iter().map(|m| m.path.clone()).collect();
        assert_eq!(
            (changed, result.unchanged, result.removed),
            (vec![mixed, b], vec![a], vec![gone])
        );
    }

    #[test]
    fn scan_should_return_nothing_for_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();

        let result = scan(&dir.path().join("missing"), &HashMap::new()).unwrap();

        assert!(result.changed.is_empty() && result.unchanged.is_empty());
    }

    /// Runs against the real `~/.claude/projects`. Prints only counts and
    /// timings: titles and paths are private.
    #[test]
    #[ignore = "reads the real Claude Code history of this machine"]
    fn real_history_scan_timings() {
        let Some(dir) = default_projects_dir() else {
            return;
        };
        let started = std::time::Instant::now();
        let cold = scan(&dir, &HashMap::new()).unwrap();
        let cold_time = started.elapsed();

        let known: HashMap<_, _> = cold
            .changed
            .iter()
            .map(|m| (m.path.clone(), (m.mtime, m.size)))
            .collect();
        let started = std::time::Instant::now();
        let warm = scan(&dir, &known).unwrap();
        let warm_time = started.elapsed();

        let with = |f: fn(&TranscriptMeta) -> bool| cold.changed.iter().filter(|m| f(m)).count();
        let bytes: u64 = cold.changed.iter().map(|m| m.size).sum();
        println!(
            "cold: {} transcripts ({} MB) in {:?}; failed {}; with cwd {}, title {}, created {}, last activity {}",
            cold.changed.len(),
            bytes / 1_000_000,
            cold_time,
            cold.failed.len(),
            with(|m| m.cwd.is_some()),
            with(|m| m.title.is_some()),
            with(|m| m.created_at.is_some()),
            with(|m| m.last_activity_at.is_some()),
        );
        println!(
            "warm: {} changed, {} unchanged in {:?}",
            warm.changed.len(),
            warm.unchanged.len(),
            warm_time
        );
        assert!(warm_time < std::time::Duration::from_secs(1));
    }
}
