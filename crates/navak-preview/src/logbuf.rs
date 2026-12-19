//! The dev server's output: the last lines in memory, secrets masked before they are kept.
//!
//! A line is masked when it arrives. Registering a new value also masks retained lines
//! and schedules a rewrite of this run's own disk log. The supervisor keeps the last
//! stopped run available until the next launch; the new file has a different identity.

mod disk;
#[cfg(windows)]
pub(crate) use disk::recovery::watch as watch_disk;

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use disk::DiskLog;
use navak_redact::{GrowthSubscription, KnownSecrets, Lang, LiveRedactor, Redactor};

/// Masks text before a launch preview or log can retain it.
pub trait PreviewMask: std::fmt::Debug + Send + Sync {
    /// The underlying process mask, when new credentials can arrive during this run.
    fn live_mask(&self) -> Option<&LiveRedactor> {
        None
    }

    /// Applies the rules and all currently known secret values.
    fn mask_text(&self, text: &str) -> String;

    /// Masks project-local credentials too, including any overlap with the shared set.
    fn mask_with_known(&self, text: &str, extra: &KnownSecrets) -> String {
        if extra.find_ranges(text).is_empty() {
            self.mask_text(text)
        } else {
            "…".into()
        }
    }
}

impl PreviewMask for Redactor {
    fn mask_text(&self, text: &str) -> String {
        self.redact(text).text
    }

    fn mask_with_known(&self, text: &str, extra: &KnownSecrets) -> String {
        self.redact_with_known(text, extra)
    }
}

impl PreviewMask for LiveRedactor {
    fn live_mask(&self) -> Option<&LiveRedactor> {
        Some(self)
    }

    fn mask_text(&self, text: &str) -> String {
        self.get().redact(text).text
    }

    fn mask_with_known(&self, text: &str, extra: &KnownSecrets) -> String {
        self.get().redact_with_known(text, extra)
    }
}

/// Keeps project credentials in this launch or inventory read. The owner's mask still updates live.
pub(crate) fn scoped_mask(
    base: Arc<dyn PreviewMask>,
    values: BTreeSet<String>,
) -> Arc<dyn PreviewMask> {
    if values.is_empty() {
        return base;
    }
    let (short, full): (Vec<_>, Vec<_>) = values
        .into_iter()
        .partition(|v| v.len() < navak_redact::MIN_KNOWN_LEN);
    Arc::new(ProjectMask {
        base,
        short,
        full: KnownSecrets::from_values(full),
    })
}

struct ProjectMask {
    base: Arc<dyn PreviewMask>,
    short: Vec<String>,
    full: KnownSecrets,
}

impl std::fmt::Debug for ProjectMask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectMask").finish_non_exhaustive()
    }
}

impl PreviewMask for ProjectMask {
    fn live_mask(&self) -> Option<&LiveRedactor> {
        self.base.live_mask()
    }

    fn mask_text(&self, text: &str) -> String {
        if self.short.iter().any(|value| text.contains(value)) {
            return "…".into();
        }
        self.base.mask_with_known(text, &self.full)
    }
}

/// Lines kept by default (the research note asks for 2 000).
pub const DEFAULT_MAX_LINES: usize = 2_000;
/// Bytes kept by default.
pub const DEFAULT_MAX_BYTES: usize = 1024 * 1024;
/// Longest line kept; the rest is cut and marked.
pub const MAX_LINE_BYTES: usize = 8 * 1024;
/// Largest log file written per run.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const CUT_MARK: &str = " [line cut]";

/// Where a line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogStream {
    /// The server's standard output.
    Stdout,
    /// The server's standard error.
    Stderr,
    /// A note from Navak itself (start, port, stop).
    Navak,
}

/// One kept line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Number of the line in this run, from 1.
    pub seq: u64,
    /// Where it came from.
    pub stream: LogStream,
    /// The text, secrets masked, cut at [`MAX_LINE_BYTES`].
    pub text: String,
}

impl LogLine {
    /// Whether the line looks like an error: it came on standard error, or it names an
    /// error, failure, exception or panic.
    pub fn looks_like_error(&self) -> bool {
        if self.stream == LogStream::Stderr {
            return true;
        }
        let lower = self.text.to_ascii_lowercase();
        ["error", "fail", "exception", "panic", "fatal"]
            .iter()
            .any(|word| lower.contains(word))
    }
}

struct KeptLine {
    line: LogLine,
    cut: bool,
}

/// Retain the last disk object's identity even if a later launch cannot publish a log.
#[derive(Clone, Default)]
pub(crate) struct DiskGeneration {
    #[cfg(windows)]
    object: Option<(Arc<std::fs::File>, [u8; 24])>,
}

/// The ring buffer.
struct Ring {
    lines: VecDeque<KeptLine>,
    bytes: usize,
    max_lines: usize,
    max_bytes: usize,
    next_seq: u64,
    file: Option<DiskLog>,
}

impl Ring {
    fn push(
        &mut self,
        stream: LogStream,
        text: String,
        cut: bool,
    ) -> (u64, Option<disk::WriteTicket>) {
        self.next_seq += 1;
        let seq = self.next_seq;
        let ticket = self
            .file
            .as_ref()
            .map(|file| file.append(stream, &text, cut));
        self.bytes += text.len();
        self.lines.push_back(KeptLine {
            line: LogLine { seq, stream, text },
            cut,
        });
        self.trim();
        (seq, ticket)
    }

    fn trim(&mut self) {
        while self.lines.len() > self.max_lines || self.bytes > self.max_bytes {
            match self.lines.pop_front() {
                Some(old) => self.bytes -= old.line.text.len(),
                None => break,
            }
        }
    }

    fn remask(&mut self, known: &KnownSecrets, lang: Lang) {
        self.bytes = 0;
        for kept in &mut self.lines {
            let text = &mut kept.line.text;
            remask_line(text, kept.cut, known, lang, MAX_LINE_BYTES);
            self.bytes += text.len();
        }
        self.trim();
    }
}

fn remask_line(text: &mut String, cut: bool, known: &KnownSecrets, lang: Lang, limit: usize) {
    let original = if cut {
        text.strip_suffix(CUT_MARK).unwrap_or(text)
    } else {
        text.as_str()
    };
    let replacement = if cut {
        known.redact_prefix(original, lang)
    } else {
        known.redact(original, lang)
    };
    if !replacement.is_clean() {
        *text = if replacement.text.len() <= limit {
            replacement.text
        } else {
            // Keep safe suffixes and later records when the descriptive labels would
            // exceed the line or file budget. Each match occupies at least one byte.
            let mut compact = String::with_capacity(original.len());
            let mut offset = 0;
            for span in replacement.spans {
                compact.push_str(&original[offset..span.range.start]);
                compact.push('*');
                offset = span.range.end;
            }
            compact.push_str(&original[offset..]);
            compact
        };
        if cut {
            text.push_str(CUT_MARK);
        }
    }
}

fn cut_line(text: &mut String) -> bool {
    if text.len() <= MAX_LINE_BYTES {
        return false;
    }
    text.truncate(text.floor_char_boundary(MAX_LINE_BYTES));
    true
}

/// A shared, masking log of one server run. Cheap to clone.
#[derive(Clone)]
pub struct LogSink {
    ring: Arc<Mutex<Ring>>,
    redactor: Arc<dyn PreviewMask>,
    _subscription: Option<Arc<GrowthSubscription>>,
}

impl std::fmt::Debug for LogSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogSink").finish_non_exhaustive()
    }
}

impl LogSink {
    /// An empty log keeping at most `max_lines` lines and `max_bytes` bytes. With
    /// `file`, mirror the run to a new or previously verified log generation.
    pub fn new(
        redactor: Arc<dyn PreviewMask>,
        max_lines: usize,
        max_bytes: usize,
        file: Option<&Path>,
    ) -> Self {
        #[cfg(windows)]
        if let Some(dir) = file.and_then(Path::parent) {
            watch_disk(dir, redactor.as_ref());
        }
        Self::for_generation(
            redactor,
            max_lines,
            max_bytes,
            file,
            &mut DiskGeneration::default(),
        )
    }

    pub(crate) fn for_generation(
        redactor: Arc<dyn PreviewMask>,
        max_lines: usize,
        max_bytes: usize,
        file: Option<&Path>,
        generation: &mut DiskGeneration,
    ) -> Self {
        let file = file.and_then(|path| DiskLog::new(path, generation).ok());
        let ring = Arc::new(Mutex::new(Ring {
            lines: VecDeque::new(),
            bytes: 0,
            max_lines: max_lines.max(1),
            max_bytes: max_bytes.max(MAX_LINE_BYTES),
            next_seq: 0,
            file,
        }));
        let subscription = redactor.live_mask().map(|live| {
            let weak = Arc::downgrade(&ring);
            let lang = live.get().lang();
            Arc::new(live.known().subscribe_growth(move |known| {
                if let Some(ring) = weak.upgrade() {
                    let mut ring = ring.lock().unwrap_or_else(PoisonError::into_inner);
                    ring.remask(&known, lang);
                    if let Some(file) = &ring.file {
                        file.remask(known, lang);
                    }
                }
            }))
        });
        Self {
            ring,
            redactor,
            _subscription: subscription,
        }
    }

    /// Masks `raw`, cuts it if too long and keeps it. Returns its number.
    pub fn push(&self, stream: LogStream, raw: &str) -> u64 {
        let raw = raw.trim_end_matches(['\r', '\n']);
        // A growth callback must see this line if registration races with insertion.
        let mut ring = self.lock();
        let mut text = self.redactor.mask_text(raw);
        let cut = cut_line(&mut text);
        if cut {
            text.push_str(CUT_MARK);
        }
        let (seq, ticket) = ring.push(stream, text, cut);
        drop(ring);
        if let Some(ticket) = ticket {
            ticket.wait();
        }
        seq
    }

    /// The last `n` lines, oldest first; with `errors_only`, only lines that
    /// [look like errors](LogLine::looks_like_error).
    pub fn tail(&self, n: usize, errors_only: bool) -> Vec<LogLine> {
        let ring = self.lock();
        let mut out: Vec<LogLine> = ring
            .lines
            .iter()
            .rev()
            .map(|kept| &kept.line)
            .filter(|line| !errors_only || line.looks_like_error())
            .take(n)
            .cloned()
            .collect();
        out.reverse();
        out
    }

    /// Lines numbered above `seq`, oldest first.
    pub fn since(&self, seq: u64) -> Vec<LogLine> {
        let ring = self.lock();
        ring.lines
            .iter()
            .map(|kept| &kept.line)
            .filter(|line| line.seq > seq)
            .cloned()
            .collect()
    }

    /// How many bytes of text the buffer holds.
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_redact::{KnownSecrets, Lang, Rules};

    fn sink(lines: usize, bytes: usize, file: Option<&Path>) -> LogSink {
        let redactor = Redactor::new(
            Rules::builtin().unwrap(),
            KnownSecrets::from_values(["known-value-for-the-log-test"]),
            Lang::En,
        );
        LogSink::new(Arc::new(redactor), lines, bytes, file)
    }

    #[test]
    fn old_lines_fall_out_by_count() {
        let log = sink(3, DEFAULT_MAX_BYTES, None);
        for i in 0..5 {
            log.push(LogStream::Stdout, &format!("line {i}\n"));
        }
        let tail = log.tail(10, false);
        assert_eq!(
            tail.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            ["line 2", "line 3", "line 4"]
        );
        assert_eq!(tail[0].seq, 3);
        assert_eq!(log.since(4).len(), 1);
    }

    #[test]
    fn old_lines_fall_out_by_bytes_and_long_lines_are_cut() {
        let log = sink(1000, MAX_LINE_BYTES * 2, None);
        let long = "é".repeat(MAX_LINE_BYTES);
        log.push(LogStream::Stdout, &long);
        let kept = &log.tail(1, false)[0].text;
        assert!(kept.ends_with(CUT_MARK));
        assert!(kept.len() <= MAX_LINE_BYTES + CUT_MARK.len());
        for _ in 0..10 {
            log.push(LogStream::Stdout, &"x".repeat(4000));
        }
        assert!(log.bytes() <= MAX_LINE_BYTES * 2);
    }

    #[test]
    fn secrets_never_reach_the_buffer_or_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs").join("server.log");
        let log = sink(100, DEFAULT_MAX_BYTES, Some(&path));
        log.push(LogStream::Stdout, "using known-value-for-the-log-test now");
        let text = &log.tail(1, false)[0].text;
        assert!(!text.contains("known-value-for-the-log-test"), "{text}");
        assert!(text.contains("known-secret"), "{text}");
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(!file.contains("known-value-for-the-log-test"));
        assert!(file.starts_with("out: using"));
    }

    #[test]
    fn a_running_preview_masks_a_newly_configured_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.log");
        let known = navak_redact::SharedKnown::new();
        let mask = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let log = LogSink::new(Arc::new(mask), 16, DEFAULT_MAX_BYTES, Some(&path));
        log.push(LogStream::Stdout, "ready");
        let value = "rotated-fixture-value";
        log.push(LogStream::Stdout, &format!("before {value}"));
        assert!(known.add([value]));
        log.push(LogStream::Stderr, &format!("error using {value}"));
        assert!(!log.tail(1, true)[0].text.contains(value));
        assert!(!std::fs::read_to_string(path).unwrap().contains(value));
    }

    #[test]
    fn a_closed_temporary_mask_remains_applied_to_preview_history() {
        let known = navak_redact::SharedKnown::new();
        let live = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let mask = scoped_mask(
            Arc::new(live),
            BTreeSet::from(["project-only-fixture".into()]),
        );
        let log = LogSink::new(mask, 10, DEFAULT_MAX_BYTES, None);
        let value = "future-preview-marker";
        log.push(LogStream::Stdout, "ready");
        log.push(
            LogStream::Stderr,
            &format!("error using {value} and project-only-fixture"),
        );
        let prefix = "x".repeat(MAX_LINE_BYTES - "future-preview".len());
        log.push(LogStream::Stdout, &format!("{prefix}{value}"));
        let copy = log.clone();
        assert!(!format!("{log:?}").contains(value));
        drop(known.scope(value).unwrap());
        let tail = copy.tail(3, false);
        assert!(
            !tail[1].text.contains(value),
            "already retained line was returned unmasked"
        );
        assert!(!tail[1].text.contains("project-only-fixture"));
        assert!(!tail[2].text.contains("future-preview"));
        assert!(tail[2].text.ends_with(CUT_MARK));
        assert_eq!(tail[0].text, "ready");
        assert_eq!(log.since(1), tail[1..]);
        assert_eq!(log.tail(1, true), tail[1..2]);
        assert_eq!(
            log.bytes(),
            tail.iter().map(|line| line.text.len()).sum::<usize>()
        );
    }

    #[test]
    fn disk_remasks_evicted_and_cut_records_after_scope_close() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let known = navak_redact::SharedKnown::new();
        let mask = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let log = LogSink::new(Arc::new(mask), 1, DEFAULT_MAX_BYTES, Some(&path));
        let value = "late-synthetic-marker";
        let prefix = " ".repeat(MAX_LINE_BYTES - 8);
        log.push(LogStream::Stderr, &format!("before {value} after"));
        log.push(LogStream::Stdout, &format!("{prefix}{value}"));
        log.push(LogStream::Navak, "ready");
        assert_eq!(log.tail(4, false).len(), 1);
        drop(known.scope(value).unwrap());
        drop(log);
        let disk = std::fs::read_to_string(path).unwrap();
        assert!(!disk.contains(&value[..8]));
        assert!(disk.starts_with("err: before "));
        assert!(disk.contains(" after\nout: "));
        assert!(disk.ends_with(" [line cut]\nnavak: ready\n"));
    }

    #[test]
    fn disk_restart_is_a_new_generation_even_with_a_surviving_sink() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let known = navak_redact::SharedKnown::new();
        let mask = Arc::new(LiveRedactor::new(
            Rules::builtin().unwrap(),
            known.clone(),
            Lang::En,
        ));
        let old = LogSink::new(mask.clone(), 1, DEFAULT_MAX_BYTES, Some(&path));
        old.push(LogStream::Stdout, "old-run-fixture");
        let new = LogSink::new(mask, 1, DEFAULT_MAX_BYTES, Some(&path));
        new.push(LogStream::Stderr, "new run");
        old.push(LogStream::Navak, "late from old reader");
        drop(known.scope("old-run-fixture").unwrap());
        drop(old);
        drop(new);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "err: new run\n");
    }

    #[test]
    fn disk_rejects_hard_links_and_a_substituted_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let other = dir.path().join("other");
        std::fs::write(&other, "untouched").unwrap();
        std::fs::hard_link(&other, &path).unwrap();
        let log = sink(2, DEFAULT_MAX_BYTES, Some(&path));
        log.push(LogStream::Stdout, "ignored on disk");
        drop(log);
        assert_eq!(std::fs::read(&other).unwrap(), b"untouched");

        std::fs::remove_file(&path).unwrap();
        let known = navak_redact::SharedKnown::new();
        let mask = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let log = LogSink::new(Arc::new(mask), 1, DEFAULT_MAX_BYTES, Some(&path));
        log.push(LogStream::Stdout, "late-test-fixture");
        std::fs::rename(&path, dir.path().join("moved")).unwrap();
        std::fs::rename(&other, &path).unwrap();
        drop(known.scope("late-test-fixture").unwrap());
        log.push(LogStream::Stderr, "again");
        drop(log);
        assert_eq!(std::fs::read(path).unwrap(), b"untouched");
    }

    #[cfg(windows)]
    #[test]
    fn disk_rejects_a_junction_above_a_missing_log_directory() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let redirected = dir.path().join("redirected");
        navak_win::junction::create(&redirected, outside.path()).unwrap();
        let path = redirected.join("missing").join("preview.log");
        let log = sink(2, DEFAULT_MAX_BYTES, Some(&path));
        log.push(LogStream::Stdout, "kept in memory");
        assert!(!outside.path().join("missing").exists());
    }

    #[cfg(windows)]
    #[test]
    fn subsequent_generations_require_the_previous_file_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let unrelated = dir.path().join("other.log");
        std::fs::write(&unrelated, "keep this record").unwrap();
        let mut generation = DiskGeneration::default();
        let redactor = sink(1, DEFAULT_MAX_BYTES, None).redactor;
        let mut open = |path: &Path| {
            LogSink::for_generation(
                redactor.clone(),
                1,
                DEFAULT_MAX_BYTES,
                Some(path),
                &mut generation,
            )
        };
        open(&path).push(LogStream::Stdout, "first run");
        for _ in 0..2 {
            open(&unrelated).push(LogStream::Stdout, "in memory");
            assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep this record");
        }
        open(&path).push(LogStream::Stdout, "next run");
        assert_eq!(std::fs::read(&path).unwrap(), b"out: next run\n");
    }

    #[cfg(windows)]
    #[test]
    fn open_log_pins_its_ancestors_until_close() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("project");
        let path = parent.join("logs").join("preview.log");
        let moved = dir.path().join("moved");
        let log = sink(2, DEFAULT_MAX_BYTES, Some(&path));
        assert!(std::fs::rename(&parent, &moved).is_err());
        log.push(LogStream::Stdout, "retained");
        assert_eq!(std::fs::read(&path).unwrap(), b"out: retained\n");
        drop(log);
        std::fs::rename(&parent, &moved).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn disk_retries_the_masked_history_after_a_denied_rewrite() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let known = navak_redact::SharedKnown::new();
        let mask = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let log = LogSink::new(Arc::new(mask), 1, DEFAULT_MAX_BYTES, Some(&path));
        let value = "late-test-fixture";
        log.push(LogStream::Stdout, value);
        let before = std::fs::read(&path).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        drop(known.scope(value).unwrap());
        log.push(LogStream::Navak, "while locked");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(held);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::fs::read_to_string(&path).unwrap().contains(value) {
            assert!(
                std::time::Instant::now() < until,
                "idle retry did not publish"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        log.push(LogStream::Navak, "after release");
        let disk = std::fs::read_to_string(path).unwrap();
        assert!(!disk.contains(value));
        assert!(disk.ends_with("navak: while locked\nnavak: after release\n"));
    }

    #[test]
    #[cfg(windows)]
    fn idle_log_recovers_when_its_single_name_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let alias = dir.path().join("temporary-alias");
        let known = navak_redact::SharedKnown::new();
        let mask = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let log = LogSink::new(Arc::new(mask), 1, DEFAULT_MAX_BYTES, Some(&path));
        let value = "late-synthetic-marker";
        log.push(LogStream::Stdout, value);
        std::fs::hard_link(&path, &alias).unwrap();
        drop(known.scope(value).unwrap());
        log.push(LogStream::Navak, "retained");
        assert_eq!(
            std::fs::read_to_string(&alias).unwrap(),
            format!("out: {value}\n")
        );
        std::fs::remove_file(alias).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let disk = std::fs::read_to_string(&path).unwrap();
            if !disk.contains(value) && disk.ends_with("navak: retained\n") {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "idle repair did not resume"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn disk_preserves_concurrent_writes_and_successive_temporary_masks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.log");
        let known = navak_redact::SharedKnown::new();
        let mask = LiveRedactor::new(Rules::builtin().unwrap(), known.clone(), Lang::En);
        let log = LogSink::new(Arc::new(mask), 1, DEFAULT_MAX_BYTES, Some(&path));
        let first = "first-synthetic-marker";
        let second = "second-synthetic-marker";
        log.push(
            LogStream::Stderr,
            &format!("before {first} and {second} after"),
        );
        std::thread::scope(|scope| {
            for worker in 0..3 {
                let sink = log.clone();
                scope.spawn(move || {
                    for i in 0..12 {
                        sink.push(LogStream::Stdout, &format!("worker {worker} line {i}"));
                    }
                });
            }
            drop(known.scope(first).unwrap());
            drop(known.scope(second).unwrap());
        });
        drop(log);
        let disk = std::fs::read_to_string(path).unwrap();
        assert!(!disk.contains(first) && !disk.contains(second));
        assert_eq!(disk.lines().count(), 37);
        for worker in 0..3 {
            for i in 0..12 {
                assert!(
                    disk.lines()
                        .any(|s| s == format!("out: worker {worker} line {i}"))
                );
            }
        }
    }

    #[test]
    fn the_error_filter_keeps_stderr_and_error_words() {
        let log = sink(100, DEFAULT_MAX_BYTES, None);
        log.push(LogStream::Stdout, "compiled");
        log.push(LogStream::Stderr, "warning: something");
        log.push(LogStream::Stdout, "Error: cannot find module");
        log.push(LogStream::Stdout, "ready");
        let errors = log.tail(10, true);
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[1].text, "Error: cannot find module");
    }
}
