//! Reading a Claude Code transcript as feed pages, newest first.
//!
//! Claude Code appends one JSON record per line to
//! `<config>/projects/<encoded-cwd>/<session-id>.jsonl` and never rewrites
//! earlier lines, so a byte offset that starts a line stays valid while the
//! file grows. A page is read backwards from such an offset (or from the end):
//! the file is never read whole, and a page costs the lines it returns plus
//! one read chunk. Single lines reach several megabytes (embedded pictures),
//! so a line is read whole only when it is kept, and lines longer than
//! [`MAX_LINE_BYTES`] are skipped.
//!
//! Records become the same [`AgentEvent`]s the live stream carries, so a client
//! builds its feed from pages and live events with one code path. Most record
//! kinds (attachments, file snapshots, hook summaries, titles, settings) are
//! internal to Claude Code and produce nothing. The format is undocumented and
//! changes between versions; unknown fields are ignored.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use navak_core::event::{AgentEvent, FeedItem, TurnOutcome, TurnSummary};
use serde_json::Value;

use super::history::parse_iso8601;
use super::parse::{
    assistant_message, cut_input, cut_text, flatten_text, tool_results, user_message,
};
use super::wire;
use navak_core::event::{ContentBlock, PREVIEW_HEAD_BYTES, PREVIEW_TAIL_BYTES};

/// Items a page holds when the caller does not say.
pub const DEFAULT_PAGE_ITEMS: usize = 200;
/// Most items one page holds.
pub const MAX_PAGE_ITEMS: usize = 1000;
/// Bytes a page's items may take as JSON. Keeps a page well inside one IPC
/// frame (8 MiB) together with its envelope; every item is already bounded
/// by the preview limits of [`navak_core::event`].
pub const PAGE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Lines longer than this are skipped rather than read into memory. The
/// longest line in 300 sampled transcripts was 1.3 MB (a pasted screenshot);
/// a picture under the agent's 5 MB limit is under 7 MB as base64, and a
/// tool output the engine still serves (4 MiB) escapes to at most twice that
/// in common cases (backslashes, line breaks).
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Bytes read per step when walking backwards; a line longer than this is
/// found by its start first and then read once at its exact size.
const CHUNK_BYTES: usize = 64 * 1024;

/// One page of a transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptPage {
    /// Items oldest first.
    pub items: Vec<FeedItem>,
    /// Offset of the first line this page read: pass it as `before` for the
    /// previous page. `None` when the page reached the start of the file.
    pub before: Option<u64>,
}

/// The whole output of one tool call, read back from the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// Text output, every text block joined.
    pub content: String,
    /// Whether the tool reported a failure.
    pub is_error: bool,
}

/// One embedded picture, read back from the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageData {
    /// MIME type.
    pub media_type: String,
    /// The picture, base64-encoded as Claude Code stored it.
    pub base64: String,
}

/// Finds the transcript of `agent_session_id`: the recorded `known` path if
/// it exists, else `<projects_dir>/<encoded cwd>/<id>.jsonl`, else any project
/// folder holding `<id>.jsonl` (the folder name encoding is lossy and has
/// changed between versions).
///
/// Every candidate is resolved (links, `..`) and must lie inside
/// `projects_dir`, and the id must be a plain file name: a recorded path or
/// an id that points elsewhere never makes the engine read another file.
pub fn locate(
    projects_dir: &Path,
    known: Option<&Path>,
    cwd: &str,
    agent_session_id: &str,
) -> Option<PathBuf> {
    let root = fs::canonicalize(projects_dir).ok()?;
    let inside = |path: &Path| -> Option<PathBuf> {
        let real = fs::canonicalize(path).ok()?;
        (real.starts_with(&root) && real.is_file()).then_some(real)
    };
    if let Some(path) = known.and_then(inside) {
        return Some(path);
    }
    let plain = !agent_session_id.is_empty()
        && agent_session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !plain {
        return None;
    }
    let file = format!("{agent_session_id}.jsonl");
    if let Some(path) = inside(&projects_dir.join(encode_cwd(cwd)).join(&file)) {
        return Some(path);
    }
    fs::read_dir(&root)
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| inside(&entry.path().join(&file)))
}

/// Claude Code's folder name for a working directory: every character other
/// than an ASCII letter or digit becomes `-`.
pub fn encode_cwd(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Reads the page that ends right before byte `before` (or at the end of the
/// file): whole lines, newest first, until `limit` items or [`PAGE_MAX_BYTES`].
/// A line is never split across pages, so a page may hold a few more items
/// than `limit` when one record yields several (tool results). The byte
/// budget is hard: a line that would cross it starts the next page, and a
/// line larger than the whole budget is cut further ([`squeeze`]).
///
/// # Errors
/// Fails when the file cannot be opened or read. Lines that are not JSON (a
/// record still being written) are skipped.
pub fn read_page(path: &Path, before: Option<u64>, limit: usize) -> io::Result<TranscriptPage> {
    read_page_bounded(path, before, limit, PAGE_MAX_BYTES)
}

/// [`read_page`] with an explicit byte budget, for tests.
///
/// # Errors
/// As [`read_page`].
pub fn read_page_bounded(
    path: &Path,
    before: Option<u64>,
    limit: usize,
    max_bytes: usize,
) -> io::Result<TranscriptPage> {
    let limit = limit.clamp(1, MAX_PAGE_ITEMS);
    let mut lines = ReverseLines::open(path, before)?;
    let mut groups: Vec<Vec<FeedItem>> = Vec::new();
    let mut count = 0;
    let mut bytes = 0;
    let mut first_read = before.unwrap_or(lines.end);
    let mut deferred = false;
    while count < limit && bytes < max_bytes {
        let Some((start, line)) = lines.next_line()? else {
            break;
        };
        let mut items = line_items(&line);
        drop(line);
        if items.is_empty() {
            first_read = start;
            continue;
        }
        let mut size = encoded_len(&items);
        if size > max_bytes {
            items = squeeze(items, max_bytes);
            size = encoded_len(&items);
        }
        if count > 0 && bytes + size > max_bytes {
            // The cursor stays after this line: the next page starts with it.
            deferred = true;
            break;
        }
        first_read = start;
        bytes += size;
        count += items.len();
        groups.push(items);
    }
    let before = (first_read > 0 && (deferred || !lines.exhausted())).then_some(first_read);
    let items = groups.into_iter().rev().flatten().collect();
    Ok(TranscriptPage { items, before })
}

/// Bytes `items` take as JSON, counted without building the JSON.
fn encoded_len(items: &[FeedItem]) -> usize {
    items
        .iter()
        .map(|item| {
            let mut counter = ByteCounter(0);
            serde_json::to_writer(&mut counter, item).map_or(0, |()| counter.0)
        })
        .sum()
}

/// A writer that only counts what is written to it.
struct ByteCounter(usize);

impl io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Items of one record that alone exceed `max_bytes` (many long blocks):
/// texts cut to the preview size, tool arguments to short strings, and if
/// that is still too much, trailing blocks replaced by one `cut` block.
fn squeeze(items: Vec<FeedItem>, max_bytes: usize) -> Vec<FeedItem> {
    let mut items: Vec<FeedItem> = items
        .into_iter()
        .map(|mut item| {
            if let AgentEvent::AssistantMessage { blocks, .. } = &mut item.event {
                for block in blocks.iter_mut() {
                    match block {
                        ContentBlock::Text { text } | ContentBlock::Thinking { text } => {
                            *text = cut_text(
                                std::mem::take(text),
                                PREVIEW_HEAD_BYTES,
                                PREVIEW_TAIL_BYTES,
                            );
                        }
                        ContentBlock::ToolUse { input, .. } => {
                            *input = cut_input(std::mem::take(input), 1024);
                        }
                        ContentBlock::Other { .. } => {}
                    }
                }
            }
            item
        })
        .collect();
    while encoded_len(&items) > max_bytes {
        let Some(blocks) = items
            .iter_mut()
            .rev()
            .find_map(|item| match &mut item.event {
                AgentEvent::AssistantMessage { blocks, .. }
                    if blocks.len() > 1
                        || !matches!(blocks.first(), Some(ContentBlock::Other { .. })) =>
                {
                    Some(blocks)
                }
                _ => None,
            })
        else {
            break;
        };
        // Drop the last real block; one `cut` marker stands for all dropped.
        if matches!(blocks.last(), Some(ContentBlock::Other { wire_type }) if wire_type == "cut") {
            blocks.pop();
        }
        blocks.pop();
        blocks.push(ContentBlock::Other {
            wire_type: "cut".to_owned(),
        });
    }
    items
}

/// Bytes at the start of a transcript a cursor's fingerprint covers.
const FINGERPRINT_BYTES: u64 = 4096;

/// A fingerprint of the file a cursor at `offset` points into: FNV-1a of
/// its first bytes up to `offset` (at most 4 KiB), which an append-only file
/// never changes. `None` when `offset` is not where a line starts: past the
/// end, or not right after a line break.
///
/// A cursor carries it so that a file replaced under the same name (a
/// session cleared, a rewritten transcript) is refused rather than read at
/// an offset that means nothing there.
///
/// # Errors
/// Fails when the file cannot be read.
pub fn fingerprint(path: &Path, offset: u64) -> io::Result<Option<u64>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if offset > len {
        return Ok(None);
    }
    if offset > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::Start(offset - 1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            return Ok(None);
        }
    }
    let take = offset.min(FINGERPRINT_BYTES);
    let mut head = vec![0; usize::try_from(take).unwrap_or(0)];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut head)?;
    let hash = head.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    Ok(Some(hash))
}

/// The feed items of one transcript line; nothing for lines that are not
/// JSON or not records a feed shows.
pub fn line_items(line: &[u8]) -> Vec<FeedItem> {
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    let at = value
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|ts| parse_iso8601(ts.as_bytes()));
    record_events(value)
        .into_iter()
        .map(|event| FeedItem {
            at,
            seq: None,
            event,
        })
        .collect()
}

fn flag(value: &Value, name: &str) -> bool {
    value.get(name).and_then(Value::as_bool).unwrap_or(false)
}

/// The events one transcript record stands for.
///
/// Skipped: sub-agent records (`isSidechain`), context Claude Code injected
/// (`isMeta`), the summary that replaces history after compaction
/// (`isCompactSummary`; the boundary itself becomes
/// [`AgentEvent::ContextCompacted`]) and every record kind that is not a
/// message or a turn marker.
pub fn record_events(value: Value) -> Vec<AgentEvent> {
    if flag(&value, "isSidechain") || flag(&value, "isMeta") || flag(&value, "isCompactSummary") {
        return Vec::new();
    }
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let subtype = value.get("subtype").and_then(Value::as_str);
    match (kind, subtype) {
        ("assistant", _) => serde_json::from_value::<wire::AssistantEnvelope>(value)
            .ok()
            .and_then(|envelope| assistant_message(envelope, "assistant").ok())
            .into_iter()
            .collect(),
        ("user", _) => {
            let Ok(envelope) = serde_json::from_value::<wire::UserEnvelope>(value) else {
                return Vec::new();
            };
            let has_results = envelope.message.content.as_array().is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            });
            if has_results {
                tool_results(
                    envelope.message.content,
                    envelope.parent_tool_use_id.as_deref(),
                    envelope.uuid.as_deref(),
                    envelope.tool_use_result.as_ref(),
                    "user",
                )
                .unwrap_or_default()
            } else {
                let message = user_message(envelope.message.content, envelope.uuid);
                match &message {
                    AgentEvent::UserMessage { text, images, .. }
                        if text.is_empty() && images.is_empty() =>
                    {
                        Vec::new()
                    }
                    _ => vec![message],
                }
            }
        }
        ("system", Some("turn_duration")) => {
            let field = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
            vec![AgentEvent::TurnCompleted(TurnSummary {
                // Claude Code writes this marker only after a turn that ran
                // to its end; interrupted turns leave none.
                outcome: TurnOutcome::Completed,
                result: None,
                terminal_reason: None,
                duration_ms: value.get("durationMs").and_then(Value::as_u64).unwrap_or(0),
                total_cost_usd: None,
                session_id: field("sessionId"),
                turn_id: None,
                usage: None,
                duration_api_ms: None,
                num_turns: None,
                id: field("uuid"),
            })]
        }
        ("system", Some("compact_boundary")) => vec![AgentEvent::ContextCompacted],
        _ => Vec::new(),
    }
}

/// The whole output of tool call `tool_use_id`, searching from the end.
///
/// # Errors
/// Fails when the file cannot be read.
pub fn find_tool_output(path: &Path, tool_use_id: &str) -> io::Result<Option<ToolOutput>> {
    let needle = id_needle(tool_use_id);
    let mut lines = ReverseLines::open(path, None)?;
    while let Some((_, line)) = lines.next_line()? {
        if !may_hold(&line, needle.as_deref()) {
            continue;
        }
        if let Some(block) = tool_result_block(&line, tool_use_id) {
            return Ok(Some(ToolOutput {
                content: flatten_text(block.get("content").unwrap_or(&Value::Null)),
                is_error: block
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            }));
        }
    }
    Ok(None)
}

/// The picture an [`navak_core::event::ImageRef::id`] names: `t:<call>:<n>`
/// for the `n`-th picture of a tool result, `u:<record>:<n>` for the `n`-th
/// picture of a user message.
///
/// # Errors
/// Fails when the file cannot be read.
pub fn find_image(path: &Path, image_id: &str) -> io::Result<Option<ImageData>> {
    let Some((kind, rest)) = image_id.split_once(':') else {
        return Ok(None);
    };
    let Some((owner, index)) = rest.rsplit_once(':') else {
        return Ok(None);
    };
    let Ok(index) = index.parse::<usize>() else {
        return Ok(None);
    };
    if kind != "t" && kind != "u" {
        return Ok(None);
    }
    let needle = id_needle(owner);
    let mut lines = ReverseLines::open(path, None)?;
    while let Some((_, line)) = lines.next_line()? {
        if !may_hold(&line, needle.as_deref()) {
            continue;
        }
        let Ok(mut record) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        // A picture's line is megabytes: drop it before taking the picture
        // out of the parsed record, and move the text rather than copy it.
        drop(line);
        let Some(blocks) = picture_blocks(&mut record, kind, owner) else {
            continue;
        };
        let picture = blocks
            .iter_mut()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("image"))
            .nth(index)
            .and_then(|b| b.get_mut("source"))
            .filter(|s| s.get("type").and_then(Value::as_str) == Some("base64"));
        return Ok(picture.and_then(|source| {
            let media_type =
                crate::image::known_media_type(source.get("media_type")?.as_str()?).to_owned();
            match source.get_mut("data")?.take() {
                Value::String(base64) => Some(ImageData { media_type, base64 }),
                _ => None,
            }
        }));
    }
    Ok(None)
}

/// The content blocks of the record that owns a picture: the result of tool
/// call `owner` (`kind` `t`) or the user message `owner` (`u`).
fn picture_blocks<'a>(
    record: &'a mut Value,
    kind: &str,
    owner: &str,
) -> Option<&'a mut Vec<Value>> {
    if kind == "u" && record.get("uuid").and_then(Value::as_str) != Some(owner) {
        return None;
    }
    let blocks = record.pointer_mut("/message/content")?.as_array_mut()?;
    if kind == "u" {
        return Some(blocks);
    }
    blocks
        .iter_mut()
        .find(|b| {
            b.get("type").and_then(Value::as_str) == Some("tool_result")
                && b.get("tool_use_id").and_then(Value::as_str) == Some(owner)
        })?
        .get_mut("content")?
        .as_array_mut()
}

/// The bytes every line naming `id` contains, whatever the JSON spacing:
/// the quoted id. `None` for ids a writer might escape differently; those
/// lines are all parsed.
fn id_needle(id: &str) -> Option<Vec<u8>> {
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        .then(|| format!("\"{id}\"").into_bytes())
}

/// A cheap check before parsing; the match itself compares parsed values.
fn may_hold(line: &[u8], needle: Option<&[u8]>) -> bool {
    needle.is_none_or(|needle| find(line, needle).is_some())
}

fn tool_result_block(line: &[u8], tool_use_id: &str) -> Option<Value> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let blocks = value.pointer("/message/content")?.as_array()?;
    blocks
        .iter()
        .find(|b| {
            b.get("type").and_then(Value::as_str) == Some("tool_result")
                && b.get("tool_use_id").and_then(Value::as_str) == Some(tool_use_id)
        })
        .cloned()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Lines of a file from a given offset backwards.
struct ReverseLines {
    file: File,
    /// Offset of `buf[0]`.
    start: u64,
    /// Bytes `[start, unread end)`; always ends right after a line break or
    /// at the offset reading began from.
    buf: Vec<u8>,
    /// Where reading began: the end of the file, or the caller's offset.
    end: u64,
}

impl ReverseLines {
    fn open(path: &Path, before: Option<u64>) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let end = before.map_or(len, |b| b.min(len));
        Ok(Self {
            file,
            start: end,
            buf: Vec::new(),
            end,
        })
    }

    fn exhausted(&self) -> bool {
        self.start == 0 && self.buf.is_empty()
    }

    /// Prepends up to `want` bytes from before `start`.
    fn read_back(&mut self, want: usize) -> io::Result<()> {
        let take = (want as u64).min(self.start);
        let from = self.start - take;
        let mut chunk = vec![0; usize::try_from(take).unwrap_or(usize::MAX)];
        self.file.seek(SeekFrom::Start(from))?;
        self.file.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&self.buf);
        self.buf = chunk;
        self.start = from;
        Ok(())
    }

    /// The previous line and the offset it starts at, without its line break.
    fn next_line(&mut self) -> io::Result<Option<(u64, Vec<u8>)>> {
        loop {
            if self.buf.is_empty() && self.start == 0 {
                return Ok(None);
            }
            let body_end = match self.buf.last() {
                Some(b'\n') => self.buf.len() - 1,
                _ => self.buf.len(),
            };
            if let Some(i) = self.buf[..body_end].iter().rposition(|&b| b == b'\n') {
                let mut line = self.buf.split_off(i + 1);
                line.truncate(body_end - (i + 1));
                trim_cr_in_place(&mut line);
                let at = self.start + i as u64 + 1;
                return Ok(Some((at, line)));
            }
            if self.start == 0 {
                let mut line = std::mem::take(&mut self.buf);
                line.truncate(body_end);
                trim_cr_in_place(&mut line);
                return Ok(Some((0, line)));
            }
            if self.buf.len() < CHUNK_BYTES {
                self.read_back(CHUNK_BYTES)?;
                continue;
            }
            if let Some(line) = self.long_line(body_end)? {
                return Ok(Some(line));
            }
        }
    }

    /// The line that ends at `body_end` of the buffer and starts before it.
    ///
    /// Growing the buffer until it holds such a line costs several times the
    /// line (each step copies what was read so far, the vector doubles, the
    /// line is copied out again), and pictures make lines of megabytes. So
    /// the start is found first, reading backwards through one reused chunk,
    /// and the line is then read once into a buffer of its exact size. `None`
    /// when the line is over [`MAX_LINE_BYTES`] and was skipped.
    fn long_line(&mut self, body_end: usize) -> io::Result<Option<(u64, Vec<u8>)>> {
        let line_start = self.line_start()?;
        let head = usize::try_from(self.start - line_start).unwrap_or(usize::MAX);
        let len = head.saturating_add(body_end);
        if len > MAX_LINE_BYTES {
            tracing::warn!(bytes = len, "transcript line too long; skipped");
        } else {
            let mut line = Vec::with_capacity(len);
            line.resize(head, 0);
            self.file.seek(SeekFrom::Start(line_start))?;
            self.file.read_exact(&mut line)?;
            line.extend_from_slice(&self.buf[..body_end]);
            trim_cr_in_place(&mut line);
            self.buf = Vec::new();
            self.start = line_start;
            return Ok(Some((line_start, line)));
        }
        self.buf = Vec::new();
        self.start = line_start;
        Ok(None)
    }

    /// Where the line that goes on past `start` begins: right after the
    /// last line break before `start`, or the start of the file.
    fn line_start(&mut self) -> io::Result<u64> {
        let mut chunk = vec![0; CHUNK_BYTES];
        let mut pos = self.start;
        while pos > 0 {
            let take = pos.min(CHUNK_BYTES as u64);
            let from = pos - take;
            let part = &mut chunk[..usize::try_from(take).unwrap_or(CHUNK_BYTES)];
            self.file.seek(SeekFrom::Start(from))?;
            self.file.read_exact(part)?;
            if let Some(i) = part.iter().rposition(|&b| b == b'\n') {
                return Ok(from + i as u64 + 1);
            }
            pos = from;
        }
        Ok(0)
    }
}

fn trim_cr_in_place(line: &mut Vec<u8>) {
    if line.last() == Some(&b'\r') {
        line.pop();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn write(lines: &[&str]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        file
    }

    fn user(uuid: &str, text: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"{uuid}","timestamp":"2026-01-02T03:04:05.000Z","message":{{"role":"user","content":"{text}"}}}}"#
        )
    }

    fn texts(page: &TranscriptPage) -> Vec<String> {
        page.items
            .iter()
            .filter_map(|item| match &item.event {
                AgentEvent::UserMessage { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn pages_should_walk_back_without_gaps_or_repeats() {
        let lines: Vec<String> = (0..25)
            .map(|i| user(&format!("u{i}"), &format!("m{i}")))
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let file = write(&refs);

        let mut seen = Vec::new();
        let mut before = None;
        let mut pages = 0;
        loop {
            let page = read_page(file.path(), before, 10).unwrap();
            let mut chunk = texts(&page);
            chunk.extend(seen);
            seen = chunk;
            pages += 1;
            match page.before {
                Some(next) => before = Some(next),
                None => break,
            }
        }
        let expected: Vec<String> = (0..25).map(|i| format!("m{i}")).collect();
        assert_eq!(seen, expected);
        assert_eq!(pages, 3);
    }

    #[test]
    fn a_cursor_should_stay_valid_while_the_file_grows() {
        let lines: Vec<String> = (0..6)
            .map(|i| user(&format!("u{i}"), &format!("m{i}")))
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut file = write(&refs);
        let last = read_page(file.path(), None, 3).unwrap();
        writeln!(file, "{}", user("u6", "m6")).unwrap();
        let older = read_page(file.path(), last.before, 3).unwrap();
        assert_eq!(texts(&older), ["m0", "m1", "m2"]);
        assert_eq!(older.before, None);
    }

    #[test]
    fn internal_records_and_broken_lines_should_be_skipped() {
        let file = write(&[
            r#"{"type":"attachment","uuid":"a"}"#,
            r#"{"type":"user","isMeta":true,"uuid":"m","message":{"content":"injected"}}"#,
            r#"{"type":"assistant","isSidechain":true,"uuid":"s","message":{"content":[{"type":"text","text":"sub"}]}}"#,
            &user("u1", "real"),
            r#"{"type":"assistant","uuid":"half"#,
        ]);
        let page = read_page(file.path(), None, 50).unwrap();
        assert_eq!(texts(&page), ["real"]);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].at, Some(1_767_323_045_000));
    }

    #[test]
    fn the_byte_budget_should_end_a_page_early() {
        let big = "x".repeat(10_000);
        let lines: Vec<String> = (0..10).map(|i| user(&format!("u{i}"), &big)).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let file = write(&refs);
        let page = read_page_bounded(file.path(), None, 100, 25_000).unwrap();
        // Two fit; the third would cross the budget and opens the next page.
        assert_eq!(page.items.len(), 2);
        assert!(page.before.is_some());
    }

    #[test]
    fn lines_spanning_many_chunks_should_be_read_whole() {
        let big = "y".repeat(300_000);
        let file = write(&[&user("u0", "first"), &user("u1", &big), &user("u2", "last")]);
        let page = read_page(file.path(), None, 50).unwrap();
        let lens: Vec<usize> = page
            .items
            .iter()
            .map(|item| match &item.event {
                AgentEvent::UserMessage {
                    text, truncated, ..
                } => text.len() + usize::from(truncated.is_some()),
                _ => 0,
            })
            .collect();
        assert_eq!(lens, [5, 16 * 1024 + 1, 4]);
    }

    #[test]
    fn full_tool_output_and_pictures_should_be_found_by_their_ids() {
        let body = "z".repeat(50_000);
        let tool = format!(
            r#"{{"type":"user","uuid":"r1","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":[{{"type":"text","text":"{body}"}},{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"QUJD"}}}}]}}]}}}}"#
        );
        let pasted = r#"{"type":"user","uuid":"p1","message":{"content":[{"type":"text","text":"see"},{"type":"image","source":{"type":"base64","media_type":"image/gif","data":"R0lG"}}]}}"#;
        let file = write(&[&tool, pasted, &user("u9", "later")]);

        let output = find_tool_output(file.path(), "toolu_1").unwrap().unwrap();
        assert_eq!((output.content.len(), output.is_error), (50_000, true));
        assert_eq!(find_tool_output(file.path(), "toolu_x").unwrap(), None);

        let shot = find_image(file.path(), "t:toolu_1:0").unwrap().unwrap();
        assert_eq!(
            (shot.media_type.as_str(), shot.base64.as_str()),
            ("image/png", "QUJD")
        );
        let paste = find_image(file.path(), "u:p1:0").unwrap().unwrap();
        assert_eq!(paste.base64, "R0lG");
        assert_eq!(find_image(file.path(), "u:p1:1").unwrap(), None);
        assert_eq!(find_image(file.path(), "garbage").unwrap(), None);
    }

    #[test]
    fn encode_cwd_should_match_claude_code_folder_names() {
        assert_eq!(encode_cwd(r"C:\Projects\navak"), "C--Projects-navak");
        assert_eq!(encode_cwd("/home/a.b/c_d"), "-home-a-b-c-d");
    }

    fn answer(uuid: &str, text_bytes: usize) -> String {
        format!(
            r#"{{"type":"assistant","uuid":"{uuid}","message":{{"content":[{{"type":"text","text":"{}"}}]}}}}"#,
            "a".repeat(text_bytes)
        )
    }

    #[test]
    fn a_page_should_stay_within_its_byte_budget() {
        let file = write(&[
            &user("u0", "small"),
            &answer("a1", 30_000),
            &user("u2", "last"),
        ]);
        let budget = 20_000;
        let page = read_page_bounded(file.path(), None, 50, budget).unwrap();
        let bytes: usize = page
            .items
            .iter()
            .map(|item| serde_json::to_vec(item).unwrap().len())
            .sum();
        assert!(
            bytes <= budget,
            "the page holds {bytes} bytes, its budget is {budget}"
        );
    }

    #[test]
    fn one_huge_record_should_not_make_a_page_larger_than_a_frame() {
        let file = write(&[&user("u0", "small"), &answer("a1", 9 * 1024 * 1024)]);
        let page = read_page(file.path(), None, 50).unwrap();
        let bytes: usize = page
            .items
            .iter()
            .map(|item| serde_json::to_vec(item).unwrap().len())
            .sum();
        assert!(
            bytes <= PAGE_MAX_BYTES,
            "the page holds {bytes} bytes, more than its {PAGE_MAX_BYTES}"
        );
    }

    #[test]
    fn lookups_should_not_depend_on_json_spacing() {
        let file = write(&[
            r#"{"type":"user","uuid":"r1","message":{"content":[{"type" : "tool_result", "tool_use_id" : "toolu_s", "content" : [{"type":"text","text":"spaced"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"QUJD"}}]}]}}"#,
            r#"{"type":"user", "uuid" : "p1","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/gif","data":"R0lG"}}]}}"#,
        ]);
        let output = find_tool_output(file.path(), "toolu_s").unwrap();
        let shot = find_image(file.path(), "t:toolu_s:0").unwrap();
        let pasted = find_image(file.path(), "u:p1:0").unwrap();
        assert_eq!(output.map(|o| o.content), Some("spaced".to_owned()));
        assert!(
            shot.is_some() && pasted.is_some(),
            "pictures not found: {shot:?} {pasted:?}"
        );
    }

    #[test]
    fn locate_should_refuse_paths_outside_the_projects_folder() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(
            projects.join("p").join("s1.jsonl"),
            "{}
",
        )
        .unwrap();
        let outside = root.path().join("secret.jsonl");
        std::fs::write(
            &outside, "{}
",
        )
        .unwrap();

        // A recorded path outside the folder is not used.
        assert_eq!(locate(&projects, Some(&outside), "p", "nope"), None);
        // Nor one that climbs out with `..`.
        let climbing = projects
            .join("p")
            .join("..")
            .join("..")
            .join("secret.jsonl");
        assert_eq!(locate(&projects, Some(&climbing), "p", "nope"), None);
        // An id that is a path is not a file name.
        assert_eq!(locate(&projects, None, "p", "../../secret"), None);
        assert_eq!(locate(&projects, None, "p", r"..\..\secret"), None);
        // A file inside is found, resolved.
        let found = locate(&projects, None, "p", "s1").unwrap();
        assert!(found.ends_with("s1.jsonl"), "{found:?}");
    }

    #[test]
    fn locate_should_not_follow_a_link_out_of_the_projects_folder() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        std::fs::create_dir_all(projects.join("p")).unwrap();
        let outside = root.path().join("secret.jsonl");
        std::fs::write(
            &outside, "{}
",
        )
        .unwrap();
        let link = projects.join("p").join("s2.jsonl");
        #[cfg(unix)]
        use std::os::unix::fs::symlink as symlink_file;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file;
        if let Err(err) = symlink_file(&outside, &link) {
            // Creating links needs developer mode or elevation on Windows.
            eprintln!("skipped: cannot create a symbolic link here: {err}");
            return;
        }
        assert_eq!(locate(&projects, None, "p", "s2"), None);
        assert_eq!(locate(&projects, Some(&link), "p", "s2"), None);
    }

    #[test]
    fn a_line_over_the_limit_at_the_start_of_the_file_should_be_skipped() {
        let huge = answer("a0", MAX_LINE_BYTES + 1);
        let file = write(&[&huge, &user("u1", "after")]);
        let page = read_page(file.path(), None, 50).unwrap();
        assert_eq!(texts(&page), ["after"]);
        assert_eq!(page.before, None);
    }

    #[test]
    fn a_line_pushed_to_the_next_page_should_start_it() {
        let last = "l".repeat(10_000);
        let file = write(&[
            &user("u0", "small"),
            &answer("a1", 30_000),
            &user("u2", &last),
        ]);
        let first = read_page_bounded(file.path(), None, 50, 35_000).unwrap();
        let second = read_page_bounded(file.path(), first.before, 50, 35_000).unwrap();
        assert_eq!(texts(&first), [last]);
        assert_eq!(second.items.len(), 2);
        assert!(matches!(
            &second.items[1].event,
            AgentEvent::AssistantMessage { .. }
        ));
        assert_eq!(second.before, None);
    }
}
