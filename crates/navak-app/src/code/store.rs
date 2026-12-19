//! What the code blocks near the screen know: their highlight so far, which
//! are open, which was just copied.
//!
//! The view asks for a block's highlight while it draws
//! ([`CodeStore::observe`]); the answer is whatever is ready, at once, and
//! at most one background job per block is started for the rest. A job takes
//! the parser state where the last one stopped, so a block growing in a
//! stream is highlighted line by line once, not from the top on every piece.
//! A job's result is dropped when the block it was for has changed under it
//! (another text, another language) or is gone ([`CodeStore::apply`]).
//!
//! Highlights live only for the rows near the screen, like the markdown
//! state ([`CodeStore::retain`]); which blocks are open is kept for every
//! row, since it is a handful of keys.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::SharedString;

use super::syntax::{self, Resume, Span};
use crate::feed::EntryId;

/// Lines one job highlights before it hands back: a 2,000-line block shows
/// its colours in steps rather than after one long wait.
pub const JOB_LINES: usize = 400;

/// Bytes of code one job highlights at most (at least one line): a block
/// of long lines hands back as often as one of short ones.
pub const JOB_BYTES: usize = 64 << 10;

/// A block longer than this is drawn plain, without jobs: its colours would
/// hold a background thread for seconds and tens of megabytes of spans.
pub const BLOCK_BYTES: usize = 512 << 10;

/// How long the copy button says the code was copied.
pub const COPIED_FOR: Duration = Duration::from_millis(1500);

/// A code block: the row it is in and where it starts in the row's text
/// (`0` for the one block of a tool card).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CodeKey {
    /// The row.
    pub entry: EntryId,
    /// Byte offset of the block in the row's source.
    pub at: usize,
}

/// The highlighted lines of a block, first to last; shared with the view.
pub type Lines = Arc<LineSpans>;

/// Highlighted lines, kept in the parts the jobs gave them: a part is
/// shared, never copied, when the next one is added while the view still
/// holds the lines it drew.
#[derive(Clone, Debug, Default)]
pub struct LineSpans {
    parts: Vec<Arc<[Box<[Span]>]>>,
    /// The line after the last one of each part.
    ends: Vec<usize>,
}

impl LineSpans {
    /// Number of lines highlighted.
    pub fn len(&self) -> usize {
        self.ends.last().copied().unwrap_or(0)
    }

    /// Whether no line is highlighted yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The spans of line `index`.
    pub fn get(&self, index: usize) -> Option<&[Span]> {
        let part = self.ends.partition_point(|&end| end <= index);
        let first = part.checked_sub(1).map_or(0, |before| self.ends[before]);
        self.parts.get(part)?.get(index - first).map(|line| &**line)
    }

    /// The spans of every line, first to last.
    pub fn iter(&self) -> impl Iterator<Item = &[Span]> {
        self.parts
            .iter()
            .flat_map(|part| part.iter().map(|line| &**line))
    }

    fn push(&mut self, lines: Vec<Box<[Span]>>) {
        if lines.is_empty() {
            return;
        }
        let end = self.len() + lines.len();
        self.parts.push(lines.into());
        self.ends.push(end);
    }
}

/// Work for a background thread: highlight more of one block.
#[derive(Debug)]
pub struct Job {
    key: CodeKey,
    version: u64,
    lang: SharedString,
    code: SharedString,
    from: usize,
    to_end: bool,
    resume: Option<Resume>,
}

/// What a [`Job`] found.
#[derive(Debug)]
pub struct JobResult {
    key: CodeKey,
    version: u64,
    lines: Vec<Box<[Span]>>,
    at: usize,
    resume: Option<Resume>,
    unknown: bool,
}

impl Job {
    /// Highlights up to [`JOB_LINES`] lines or [`JOB_BYTES`] bytes. Runs off
    /// the interface thread:
    /// the first job of all also loads the grammars.
    pub fn run(self) -> JobResult {
        let Some(grammar) = syntax::grammar_for(&self.lang) else {
            return JobResult {
                key: self.key,
                version: self.version,
                lines: Vec::new(),
                at: self.from,
                resume: None,
                unknown: true,
            };
        };
        let mut resume = self.resume.unwrap_or_else(|| Resume::start(&grammar));
        let (lines, at) = syntax::highlight_lines(
            &grammar,
            &mut resume,
            &self.code,
            self.from,
            self.to_end,
            syntax::Budget {
                lines: JOB_LINES,
                bytes: JOB_BYTES,
            },
        );
        JobResult {
            key: self.key,
            version: self.version,
            lines,
            at,
            resume: Some(resume),
            unknown: false,
        }
    }
}

#[derive(Debug)]
struct Block {
    lang: SharedString,
    /// The text the highlight belongs to (lines up to `done`).
    code: SharedString,
    closed: bool,
    version: u64,
    lines: Lines,
    /// Byte after the last highlighted line.
    done: usize,
    /// Parser state at `done`; taken by the job in flight.
    resume: Option<Resume>,
    pending: bool,
    /// The job in flight highlights the last line even without a newline.
    pending_to_end: bool,
    /// Where the lines of `code` start, built once and extended as it grows.
    index: Option<Arc<LineIndex>>,
    /// The language has no grammar: nothing to do.
    unknown: bool,
}

impl Block {
    fn has_work(&self) -> bool {
        if self.pending
            || self.unknown
            || self.code.len() > BLOCK_BYTES
            || self.done >= self.code.len()
        {
            return false;
        }
        self.closed || self.code[self.done..].contains('\n')
    }

    /// Whether the highlight done or in flight may carry on into `code`,
    /// which extends the block's text: only if it stopped at the end of a
    /// real line. A last line taken whole because the fence was closed
    /// goes on in the longer text, and its parser state already took it as
    /// ended.
    fn continues_into(&self, code: &str) -> bool {
        if !code.starts_with(self.code.as_ref()) {
            return false;
        }
        let line_end = self.code.rfind('\n').map_or(0, |at| at + 1);
        let unfinished = self.code.len() > line_end;
        self.done <= line_end && !(unfinished && self.pending && self.pending_to_end)
    }
}

/// See the module documentation.
#[derive(Debug, Default)]
pub struct CodeStore {
    blocks: HashMap<CodeKey, Block>,
    expanded: HashSet<CodeKey>,
    copied: Option<(CodeKey, Instant)>,
    next_version: u64,
    jobs: u64,
    lines_done: u64,
    indexed_bytes: u64,
}

/// Where the lines of a block start, and its longest line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineIndex {
    /// Starts of the lines, with one at the end of the text when it ends
    /// with a newline (left out of [`LineIndex::starts`]).
    starts: Vec<usize>,
    /// Bytes of the text indexed.
    text_len: usize,
    longest: usize,
    longest_len: usize,
}

impl Default for LineIndex {
    fn default() -> Self {
        Self {
            starts: vec![0],
            text_len: 0,
            longest: 0,
            longest_len: 0,
        }
    }
}

impl LineIndex {
    /// Indexes the tail of `code` past what is indexed (`code` extends the
    /// text indexed so far); returns the bytes scanned.
    fn extend(&mut self, code: &str) -> usize {
        let from = self.text_len.min(code.len());
        // The last line may have grown: measure it again with the new ones.
        let last = self.starts.len().saturating_sub(1);
        self.starts.extend(
            code[from..]
                .match_indices('\n')
                .map(|(at, _)| from + at + 1),
        );
        self.text_len = code.len();
        for line in last..self.len() {
            let len = super::view::line_at(code, self.starts(), line).len();
            if len > self.longest_len || line == self.longest {
                self.longest = line;
                self.longest_len = len;
            }
        }
        code.len() - from
    }

    /// Byte offsets where the lines start; a final newline opens no line.
    pub fn starts(&self) -> &[usize] {
        match self.starts.split_last() {
            Some((&last, rest)) if !rest.is_empty() && last == self.text_len => rest,
            _ => &self.starts,
        }
    }

    /// Number of lines.
    pub fn len(&self) -> usize {
        self.starts().len()
    }

    /// Whether there are no lines (never: an empty block has one).
    pub fn is_empty(&self) -> bool {
        self.starts().is_empty()
    }

    /// The index of the longest line, by bytes.
    pub fn longest(&self) -> usize {
        self.longest
    }
}

impl CodeStore {
    /// The highlight of block `key` so far, for `code` in `lang` (closed:
    /// its fence is closed, so its last line is complete), and a job to
    /// start when there is more to do and none is running.
    pub fn observe(
        &mut self,
        key: CodeKey,
        lang: &SharedString,
        code: &SharedString,
        closed: bool,
    ) -> (Lines, Option<Job>) {
        let version = self.next_version;
        let block = self.blocks.entry(key).or_insert_with(|| Block {
            lang: lang.clone(),
            code: code.clone(),
            closed,
            version,
            lines: Lines::default(),
            done: 0,
            resume: None,
            pending: false,
            pending_to_end: false,
            index: None,
            unknown: false,
        });
        if block.version == version {
            self.next_version += 1;
        }
        let same = block.lang == *lang && block.code == *code;
        if !same {
            if !code.starts_with(block.code.as_ref()) {
                block.index = None;
            }
            if block.lang == *lang && block.continues_into(code) {
                // Grown: keep what is done.
                block.code = code.clone();
            } else {
                block.lang = lang.clone();
                block.code = code.clone();
                block.version = self.next_version;
                self.next_version += 1;
                block.lines = Lines::default();
                block.done = 0;
                block.resume = None;
                block.pending = false;
                block.unknown = false;
            }
        }
        block.closed = closed;
        let lines = block.lines.clone();
        let job = Self::job(&mut self.jobs, key, block);
        (lines, job)
    }

    fn job(jobs: &mut u64, key: CodeKey, block: &mut Block) -> Option<Job> {
        if !block.has_work() {
            return None;
        }
        block.pending = true;
        block.pending_to_end = block.closed;
        *jobs += 1;
        Some(Job {
            key,
            version: block.version,
            lang: block.lang.clone(),
            code: block.code.clone(),
            from: block.done,
            to_end: block.closed,
            resume: block.resume.take(),
        })
    }

    /// Whether `job`'s block is still held with the text it was made for:
    /// a job for a block that left or changed is not worth running.
    pub fn wants(&self, job: &Job) -> bool {
        self.blocks
            .get(&job.key)
            .is_some_and(|block| block.version == job.version)
    }

    /// Takes a job's result; returns the next job of the same block when
    /// there is more to do. A result for a block that changed or is gone is
    /// dropped.
    pub fn apply(&mut self, result: JobResult) -> Option<Job> {
        let block = self.blocks.get_mut(&result.key)?;
        if block.version != result.version {
            return None;
        }
        block.pending = false;
        block.unknown = result.unknown;
        if !result.lines.is_empty() {
            self.lines_done += result.lines.len() as u64;
            Arc::make_mut(&mut block.lines).push(result.lines);
        }
        block.done = result.at;
        block.resume = result.resume;
        Self::job(&mut self.jobs, result.key, block)
    }

    /// Where the lines of block `key` (holding `code`) start.
    /// Built once per text, extended by its new tail as the block grows.
    pub fn index(&mut self, key: CodeKey, code: &SharedString) -> Arc<LineIndex> {
        let Some(block) = self
            .blocks
            .get_mut(&key)
            .filter(|block| block.code == *code)
        else {
            // Not observed with this text: nothing to keep it with.
            let mut index = LineIndex::default();
            self.indexed_bytes += index.extend(code) as u64;
            return Arc::new(index);
        };
        let index = block.index.get_or_insert_with(Arc::default);
        if index.text_len != code.len() {
            self.indexed_bytes += Arc::make_mut(index).extend(code) as u64;
        }
        index.clone()
    }

    /// Bytes scanned for line starts so far, for tests and measurements.
    pub fn indexed_bytes(&self) -> u64 {
        self.indexed_bytes
    }

    /// Keeps the highlights of the rows `keep` says yes to.
    pub fn retain(&mut self, mut keep: impl FnMut(EntryId) -> bool) {
        self.blocks.retain(|key, _| keep(key.entry));
    }

    /// Drops everything: another session.
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.expanded.clear();
        self.copied = None;
    }

    /// Bytes the highlights and line indexes hold, roughly: for
    /// measurements.
    pub fn held_bytes(&self) -> usize {
        self.blocks
            .values()
            .map(|block| {
                let spans: usize = block
                    .lines
                    .iter()
                    .map(|line| size_of::<Box<[Span]>>() + size_of_val(line))
                    .sum();
                let index = block
                    .index
                    .as_ref()
                    .map_or(0, |index| size_of_val(index.starts()));
                spans + index
            })
            .sum()
    }

    /// Blocks holding a highlight.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    /// Whether no block holds a highlight.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Jobs started so far, for tests and measurements.
    pub fn jobs(&self) -> u64 {
        self.jobs
    }

    /// Lines highlighted so far, for tests and measurements.
    pub fn lines_done(&self) -> u64 {
        self.lines_done
    }

    /// Whether the long block `key` shows all its lines.
    pub fn is_expanded(&self, key: CodeKey) -> bool {
        self.expanded.contains(&key)
    }

    /// Shows all lines of `key`, or folds it again.
    pub fn toggle(&mut self, key: CodeKey) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
    }

    /// Notes that `key` was copied now.
    pub fn copied(&mut self, key: CodeKey, now: Instant) {
        self.copied = Some((key, now));
    }

    /// Whether `key` was copied less than [`COPIED_FOR`] ago.
    pub fn was_copied(&self, key: CodeKey, now: Instant) -> bool {
        self.copied
            .is_some_and(|(copied, at)| copied == key && now.duration_since(at) < COPIED_FOR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u32) -> CodeKey {
        CodeKey {
            entry: EntryId(n),
            at: 0,
        }
    }

    /// Runs `job` and every job it leads to, as the view's background tasks
    /// would.
    fn drain(store: &mut CodeStore, mut job: Option<Job>) {
        while let Some(next) = job {
            job = store.apply(next.run());
        }
    }

    #[test]
    fn a_streamed_block_is_highlighted_once_line_by_line() {
        let mut store = CodeStore::default();
        let rust = SharedString::from("rust");
        let mut code = String::new();
        for n in 0..300 {
            code.push_str(&format!("let x{n} = {n};\n"));
            // Every piece is one line; the view draws after each.
            let (_, job) = store.observe(key(1), &rust, &SharedString::from(code.clone()), false);
            drain(&mut store, job);
        }
        let (lines, job) = store.observe(key(1), &rust, &SharedString::from(code.clone()), true);
        assert!(job.is_none(), "nothing left once every line is done");
        assert_eq!(lines.len(), 300);
        assert_eq!(
            store.lines_done(),
            300,
            "each line once, not the whole block per piece"
        );
        assert_eq!(store.jobs(), 300);
    }

    #[test]
    fn one_job_at_a_time_per_block() {
        let mut store = CodeStore::default();
        let rust = SharedString::from("rust");
        let (_, first) = store.observe(key(1), &rust, &"a();\n".into(), false);
        let (_, second) = store.observe(key(1), &rust, &"a();\nb();\n".into(), false);
        assert!(first.is_some());
        assert!(second.is_none(), "the first job is still running");
        // Its result asks for the line that came meanwhile.
        let next = first.and_then(|job| store.apply(job.run()));
        assert!(next.is_some());
        drain(&mut store, next);
        let (lines, _) = store.observe(key(1), &rust, &"a();\nb();\n".into(), false);
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn a_result_for_an_older_text_is_dropped() {
        let mut store = CodeStore::default();
        let rust = SharedString::from("rust");
        let (_, old) = store.observe(key(1), &rust, &"fn old() {}\n".into(), true);
        // The text is replaced (another block took this place) before the
        // job comes back.
        let (_, new) = store.observe(key(1), &rust, &"let a = 1;\nlet b = 2;\n".into(), true);
        if let Some(old) = old {
            assert!(store.apply(old.run()).is_none());
        }
        let (lines, _) = store.observe(key(1), &rust, &"let a = 1;\nlet b = 2;\n".into(), true);
        assert!(lines.is_empty(), "the old block's colours never show");
        drain(&mut store, new);
        let (lines, _) = store.observe(key(1), &rust, &"let a = 1;\nlet b = 2;\n".into(), true);
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn an_unknown_language_stays_plain_without_error() {
        let mut store = CodeStore::default();
        let lang = SharedString::from("no-such-language");
        let (_, job) = store.observe(key(1), &lang, &"some text\n".into(), true);
        drain(&mut store, job);
        let (lines, job) = store.observe(key(1), &lang, &"some text\nmore\n".into(), true);
        assert!(lines.is_empty());
        assert!(job.is_none(), "no grammar, no more jobs");
    }

    #[test]
    fn a_result_for_a_row_gone_is_dropped() {
        let mut store = CodeStore::default();
        let (_, job) = store.observe(key(1), &"rust".into(), &"a();\n".into(), true);
        store.retain(|_| false);
        assert!(job.is_some_and(|job| store.apply(job.run()).is_none()));
        assert!(store.is_empty());
    }

    fn spans(lines: &Lines) -> Vec<Vec<Span>> {
        lines.iter().map(|line| line.to_vec()).collect()
    }

    fn fresh(text: &SharedString) -> Vec<Vec<Span>> {
        let mut store = CodeStore::default();
        let rust = SharedString::from("rust");
        let (_, job) = store.observe(key(1), &rust, text, true);
        drain(&mut store, job);
        spans(&store.observe(key(1), &rust, text, true).0)
    }

    #[test]
    fn a_longer_text_over_a_finished_last_line_is_highlighted_afresh() {
        let mut store = CodeStore::default();
        let rust = SharedString::from("rust");
        let (_, job) = store.observe(key(1), &rust, &"let n = 1".into(), true);
        drain(&mut store, job);
        // The final answer replaces the streamed one at the same place.
        let text = SharedString::from("let n = 12;\nreturn n;");
        let (_, job) = store.observe(key(1), &rust, &text, true);
        drain(&mut store, job);
        let (lines, _) = store.observe(key(1), &rust, &text, true);
        assert_eq!(spans(&lines), fresh(&text));
    }

    #[test]
    fn a_late_result_over_a_finished_last_line_does_not_land_in_a_longer_text() {
        let mut store = CodeStore::default();
        let rust = SharedString::from("rust");
        let (_, first) = store.observe(key(1), &rust, &"let n = 1".into(), true);
        let text = SharedString::from("let n = 12;\nreturn n;");
        let (_, second) = store.observe(key(1), &rust, &text, true);
        if let Some(first) = first {
            let next = store.apply(first.run());
            drain(&mut store, next);
        }
        drain(&mut store, second);
        let (lines, _) = store.observe(key(1), &rust, &text, true);
        assert_eq!(spans(&lines), fresh(&text));
    }

    #[test]
    fn colours_already_drawn_are_shared_not_copied_when_more_arrive() {
        let mut store = CodeStore::default();
        let rust = SharedString::from("rust");
        let code: String = (0..JOB_LINES * 2)
            .map(|n| format!("let x{n} = {n};\n"))
            .collect();
        let code = SharedString::from(code);
        let (_, job) = store.observe(key(1), &rust, &code, true);
        let next = job.and_then(|job| store.apply(job.run()));
        // The view holds what it drew while the next part comes.
        let (held, _) = store.observe(key(1), &rust, &code, true);
        let first = held.get(0).map(|line| line.as_ptr());
        assert!(first.is_some());
        drain(&mut store, next);
        let (after, _) = store.observe(key(1), &rust, &code, true);
        assert_eq!(after.len(), JOB_LINES * 2);
        assert_eq!(after.get(0).map(|line| line.as_ptr()), first);
    }

    #[test]
    fn a_block_past_the_byte_limit_stays_plain_without_jobs() {
        let mut store = CodeStore::default();
        let code = SharedString::from("let a = 1;\n".repeat(100_000));
        let (lines, job) = store.observe(key(1), &"rust".into(), &code, true);
        assert!(lines.is_empty());
        assert!(job.is_none(), "a megabyte of code is drawn plain");
    }

    #[test]
    fn one_job_highlights_a_bounded_number_of_bytes() {
        let mut store = CodeStore::default();
        // 400 lines of 300 bytes: 120 KB for one job.
        let line = format!("k = \"{}\"\n", "x".repeat(290));
        let code = SharedString::from(line.repeat(JOB_LINES));
        let (_, job) = store.observe(key(1), &"toml".into(), &code, true);
        if let Some(job) = job {
            store.apply(job.run());
        }
        assert!(store.lines_done() > 0);
        assert!(
            store.lines_done() < JOB_LINES as u64,
            "{} lines of 300 bytes in one job",
            store.lines_done()
        );
    }

    #[test]
    fn an_unchanged_block_is_indexed_once_and_a_growing_one_by_its_tail() {
        let mut store = CodeStore::default();
        let lang = SharedString::from("text");
        let code = SharedString::from("a\nbb\n");
        for _ in 0..3 {
            store.observe(key(1), &lang, &code, false);
            store.index(key(1), &code);
        }
        assert_eq!(store.indexed_bytes(), code.len() as u64);
        let grown = SharedString::from("a\nbb\ncccc");
        store.observe(key(1), &lang, &grown, false);
        let index = store.index(key(1), &grown);
        assert_eq!(store.indexed_bytes(), grown.len() as u64);
        assert_eq!(index.starts(), &[0, 2, 5]);
        assert_eq!(index.len(), 3);
        assert_eq!(index.longest(), 2);
    }

    #[test]
    fn the_copy_note_lasts_a_moment() {
        let mut store = CodeStore::default();
        let now = Instant::now();
        store.copied(key(1), now);
        assert!(store.was_copied(key(1), now + Duration::from_millis(100)));
        assert!(!store.was_copied(key(2), now));
        assert!(!store.was_copied(key(1), now + COPIED_FOR));
    }
}
