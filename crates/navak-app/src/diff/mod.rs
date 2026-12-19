//! Line diffs of file edits, for the edit cards of the feed.
//!
//! An `Edit` carries the text it replaced and the text it put in, a
//! `MultiEdit` several such pairs; each pair is one hunk. The hunk's lines
//! are compared with `similar` (Myers, with a deadline), changed lines that
//! pair up are compared again by words to mark what changed inside them, and
//! long runs of unchanged lines become folds.
//!
//! The work is bounded: input past [`MAX_INPUT_BYTES`] or [`MAX_INPUT_LINES`]
//! is not compared at all ([`DiffError::TooLarge`]), lines past
//! [`INLINE_LINE_BYTES`] get no marks inside, and the comparison checks a
//! cancel flag as it goes, so a diff whose row left the screen stops early
//! ([`store`]).
//!
//! Line numbers of the file are known only when the tool's result shows the
//! edited lines numbered (`cat -n`, as older Claude Code versions answered);
//! otherwise the gutter shows no numbers rather than made-up ones.

pub mod store;
pub mod view;

use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::SharedString;
use serde_json::Value;
use similar::{Algorithm, ChangeTag, DiffTag, TextDiff};

/// Most bytes, both sides of all hunks together, that are compared; past
/// it the card offers the text instead.
pub const MAX_INPUT_BYTES: usize = 2 << 20;
/// Most lines, both sides together, that are compared.
pub const MAX_INPUT_LINES: usize = 40_000;
/// Input up to this size and [`SYNC_LINES`] is compared in the frame that
/// first draws it, so a small edit opens with its diff instead of a
/// placeholder. The line comparison grows with lines times differences:
/// 3,900 short lines all different took 1.5 s in a debug build, while the
/// worst input under both limits takes well under a millisecond (test
/// `the_largest_input_compared_in_the_frame_takes_a_small_part_of_it`).
pub const SYNC_BYTES: usize = 4 << 10;
/// Most lines, both sides together, compared in the frame.
pub const SYNC_LINES: usize = 64;

/// Whether `input` is small enough to compare in the frame that draws it.
pub fn in_frame(input: &DiffInput) -> bool {
    input.bytes() <= SYNC_BYTES && input.lines() <= SYNC_LINES
}

/// A changed line longer than this gets no marks inside it.
pub const INLINE_LINE_BYTES: usize = 1_000;
/// Unchanged lines kept on each side of a change.
pub const CONTEXT_LINES: usize = 3;
/// A run of unchanged lines folds only when it hides at least this many.
pub const MIN_FOLDED: usize = 4;
/// The line comparison gives up on the minimal diff after this long and
/// returns a coarser but correct one.
pub const DEADLINE: Duration = Duration::from_millis(500);
/// Paired lines sharing less than this are marked as whole lines: marking
/// nearly every word adds noise.
const MIN_INLINE_SIMILARITY: f32 = 0.25;
/// What the engine puts where it cut a long argument string.
const CUT_MARK: &str = " bytes cut]\u{2026}";

/// One replaced piece of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HunkInput {
    /// The text replaced.
    pub old: String,
    /// The text put in.
    pub new: String,
    /// Line number of the new text's first line in the file, when known.
    pub new_start: Option<usize>,
}

/// What to compare: the hunks of one edit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffInput {
    /// The hunks, in the order the edit gave them.
    pub hunks: Vec<HunkInput>,
}

impl DiffInput {
    /// The hunks of an `Edit` (`old_string`, `new_string`) or `MultiEdit`
    /// (`edits`), numbered from `result` when it shows the edited lines
    /// numbered. `None` when the input has no pair.
    pub fn from_edit(input: &Value, result: Option<&str>) -> Option<Self> {
        let pairs = crate::feed_view::row::edit_pairs(input);
        if pairs.is_empty() {
            return None;
        }
        let snippet = result.and_then(numbered_snippet);
        let hunks = pairs
            .into_iter()
            .map(|(old, new)| HunkInput {
                old: old.to_owned(),
                new: new.to_owned(),
                new_start: snippet
                    .as_ref()
                    .and_then(|file| locate(&file.code, new).map(|at| file.first + at)),
            })
            .collect();
        Some(Self { hunks })
    }

    /// Bytes of both sides of all hunks.
    pub fn bytes(&self) -> usize {
        self.hunks.iter().map(|h| h.old.len() + h.new.len()).sum()
    }

    /// Lines of both sides of all hunks.
    pub fn lines(&self) -> usize {
        self.hunks
            .iter()
            .map(|h| line_count(&h.old) + line_count(&h.new))
            .sum()
    }

    /// Whether the input is past the limits.
    pub fn too_large(&self) -> Option<DiffError> {
        let (bytes, lines) = (self.bytes(), self.lines());
        (bytes > MAX_INPUT_BYTES || lines > MAX_INPUT_LINES)
            .then_some(DiffError::TooLarge { bytes, lines })
    }
}

/// The numbered lines of an edit's result: from its start, or after the
/// line that announces them (`… the result of running `cat -n` …`).
fn numbered_snippet(result: &str) -> Option<crate::feed_view::row::NumberedFile> {
    use crate::feed_view::row::numbered_file;
    numbered_file(result).or_else(|| {
        let (head, rest) = result.split_once('\n')?;
        head.contains("cat -n")
            .then(|| numbered_file(rest))
            .flatten()
    })
}

/// Lines of `text`; a final newline opens no line.
fn line_count(text: &str) -> usize {
    let breaks = text.bytes().filter(|&b| b == b'\n').count();
    breaks + usize::from(!text.is_empty() && !text.ends_with('\n'))
}

/// Where the lines of `needle` start among the lines of `haystack`, both
/// split on newlines.
fn locate(haystack: &str, needle: &str) -> Option<usize> {
    let needle: Vec<&str> = needle.lines().collect();
    if needle.is_empty() || needle.iter().all(|line| line.trim().is_empty()) {
        return None;
    }
    let lines: Vec<&str> = haystack.lines().collect();
    lines
        .windows(needle.len())
        .position(|window| window == needle.as_slice())
}

/// Why there is no diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffError {
    /// The input is past [`MAX_INPUT_BYTES`] or [`MAX_INPUT_LINES`].
    TooLarge {
        /// Bytes of the input.
        bytes: usize,
        /// Lines of the input.
        lines: usize,
    },
    /// The row left the screen before the comparison ended.
    Cancelled,
}

/// What a line of the diff is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// On both sides.
    Context,
    /// Only in the old text.
    Removed,
    /// Only in the new text.
    Added,
}

/// One line of the diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    /// What it is.
    pub kind: LineKind,
    /// Its hunk.
    pub hunk: u32,
    /// Its index among the old text's lines, when it is there.
    pub old: Option<u32>,
    /// Its index among the new text's lines, when it is there.
    pub new: Option<u32>,
    /// Byte ranges of the parts that changed inside the line.
    pub inline: Vec<Range<u32>>,
    /// The line has no line ending while the other side's last line has
    /// one (or the other way round).
    pub no_newline: bool,
}

/// A run of unchanged lines that is folded until opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fold {
    /// Index of its first line in [`DiffDoc::lines`].
    pub start: u32,
    /// Lines it hides.
    pub len: u32,
}

/// The text of one side of a hunk, with where its lines start.
#[derive(Clone, Debug)]
pub struct Side {
    /// The text.
    pub text: SharedString,
    starts: Vec<usize>,
}

impl Side {
    fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            text.match_indices('\n')
                .map(|(at, _)| at + 1)
                .filter(|&at| at < text.len()),
        );
        if text.is_empty() {
            starts.clear();
        }
        Self {
            text: SharedString::from(text.to_owned()),
            starts,
        }
    }

    /// Line `index` without its line ending.
    pub fn line(&self, index: usize) -> &str {
        let Some(&start) = self.starts.get(index) else {
            return "";
        };
        let end = self
            .starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.text.len());
        self.text
            .get(start..end)
            .unwrap_or_default()
            .trim_end_matches(['\n', '\r'])
    }

    /// Number of lines.
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    /// Whether the side is empty.
    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }
}

/// One hunk's two sides and where they sit in the file.
#[derive(Clone, Debug)]
pub struct HunkDoc {
    /// The text replaced.
    pub old: Side,
    /// The text put in.
    pub new: Side,
    /// Line number of the old text's first line, when known.
    pub old_start: Option<usize>,
    /// Line number of the new text's first line, when known.
    pub new_start: Option<usize>,
}

/// A computed diff.
#[derive(Clone, Debug)]
pub struct DiffDoc {
    /// The hunks.
    pub hunks: Vec<HunkDoc>,
    /// All lines, hunk after hunk.
    pub lines: Vec<DiffLine>,
    /// Runs of unchanged lines folded at first, in order.
    pub folds: Vec<Fold>,
    /// Lines added.
    pub added: usize,
    /// Lines removed.
    pub removed: usize,
    /// The index in [`Self::lines`] of the longest line, for the width.
    pub longest: usize,
    /// The engine cut an argument: the diff is of what it kept.
    pub cut: bool,
}

/// What a row of the drawn diff is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// A line, by index in [`DiffDoc::lines`].
    Line(u32),
    /// A closed fold, by index in [`DiffDoc::folds`].
    Fold(u32),
    /// The gap before hunk `n` (from the second hunk on).
    Hunk(u32),
}

impl DiffDoc {
    /// Bytes the diff holds, roughly: for measurements.
    pub fn held_bytes(&self) -> usize {
        let sides: usize = self
            .hunks
            .iter()
            .flat_map(|hunk| [&hunk.old, &hunk.new])
            .map(|side| side.text.len() + size_of_val(side.starts.as_slice()))
            .sum();
        let lines: usize = self
            .lines
            .iter()
            .map(|line| size_of::<DiffLine>() + size_of_val(line.inline.as_slice()))
            .sum();
        sides + lines + size_of_val(self.folds.as_slice())
    }

    /// The text of `line`.
    pub fn text(&self, line: &DiffLine) -> &str {
        let Some(hunk) = self.hunks.get(line.hunk as usize) else {
            return "";
        };
        match (line.new, line.old) {
            (Some(new), _) => hunk.new.line(new as usize),
            (None, Some(old)) => hunk.old.line(old as usize),
            (None, None) => "",
        }
    }

    /// The file's line numbers of `line`, old and new, when known.
    pub fn numbers(&self, line: &DiffLine) -> (Option<usize>, Option<usize>) {
        let Some(hunk) = self.hunks.get(line.hunk as usize) else {
            return (None, None);
        };
        let at = |start: Option<usize>, index: Option<u32>| Some(start? + index? as usize);
        (at(hunk.old_start, line.old), at(hunk.new_start, line.new))
    }

    /// Whether any line number is known: the gutter is drawn only then.
    pub fn numbered(&self) -> bool {
        self.hunks
            .iter()
            .any(|hunk| hunk.new_start.is_some() || hunk.old_start.is_some())
    }

    /// Which of the first `count` of `shown` is widest: the drawn list
    /// takes its width from that row.
    pub fn widest_row(&self, shown: &[Shown], count: usize) -> usize {
        // The longest line of all is the answer whenever it is drawn.
        if let Some(at) = shown
            .iter()
            .take(count)
            .position(|row| *row == Shown::Line(self.longest as u32))
        {
            return at;
        }
        let width = |row: &Shown| match row {
            Shown::Line(at) => self
                .lines
                .get(*at as usize)
                .map_or(0, |line| self.text(line).len()),
            _ => 0,
        };
        let mut widest = (0, 0);
        for (index, row) in shown.iter().take(count).enumerate() {
            let len = width(row);
            if len > widest.1 {
                widest = (index, len);
            }
        }
        widest.0
    }

    /// The rows to draw with the folds in `open` opened.
    pub fn shown(&self, open: &HashSet<u32>) -> Vec<Shown> {
        let mut rows = Vec::with_capacity(self.lines.len().min(4096));
        let mut folds = self.folds.iter().enumerate().peekable();
        let mut index = 0;
        let mut hunk = 0;
        while index < self.lines.len() {
            let line_hunk = self.lines[index].hunk;
            if line_hunk != hunk {
                hunk = line_hunk;
                rows.push(Shown::Hunk(hunk));
            }
            if let Some((n, fold)) = folds.peek().copied()
                && fold.start as usize == index
            {
                folds.next();
                if !open.contains(&(n as u32)) {
                    rows.push(Shown::Fold(n as u32));
                    index += fold.len as usize;
                    continue;
                }
            }
            rows.push(Shown::Line(index as u32));
            index += 1;
        }
        rows
    }
}

/// Compares `input`. `cancel` is read as the work goes on; once set, the
/// comparison stops with [`DiffError::Cancelled`].
pub fn compute(input: &DiffInput, cancel: &AtomicBool) -> Result<DiffDoc, DiffError> {
    if let Some(error) = input.too_large() {
        return Err(error);
    }
    let deadline = Instant::now() + DEADLINE;
    let cancelled = || cancel.load(Ordering::Relaxed);
    let mut doc = DiffDoc {
        hunks: Vec::with_capacity(input.hunks.len()),
        lines: Vec::new(),
        folds: Vec::new(),
        added: 0,
        removed: 0,
        longest: 0,
        cut: false,
    };
    let old_starts = old_starts(&input.hunks);
    for (h, (hunk, old_start)) in input.hunks.iter().zip(old_starts).enumerate() {
        if cancelled() {
            return Err(DiffError::Cancelled);
        }
        doc.cut |= hunk.old.contains(CUT_MARK) || hunk.new.contains(CUT_MARK);
        let first = doc.lines.len();
        let old_lines: Vec<&str> = hunk.old.split_inclusive('\n').collect();
        let new_lines: Vec<&str> = hunk.new.split_inclusive('\n').collect();
        let diff = TextDiff::configure()
            .algorithm(Algorithm::Myers)
            .deadline(deadline)
            .diff_slices(&old_lines, &new_lines);
        let line = |kind, old: Option<usize>, new: Option<usize>| DiffLine {
            kind,
            hunk: h as u32,
            old: old.map(|i| i as u32),
            new: new.map(|i| i as u32),
            inline: Vec::new(),
            no_newline: false,
        };
        for op in diff.ops() {
            if cancelled() {
                return Err(DiffError::Cancelled);
            }
            let (tag, old, new) = op.as_tag_tuple();
            match tag {
                DiffTag::Equal => doc.lines.extend(
                    old.zip(new)
                        .map(|(o, n)| line(LineKind::Context, Some(o), Some(n))),
                ),
                DiffTag::Delete => doc
                    .lines
                    .extend(old.map(|o| line(LineKind::Removed, Some(o), None))),
                DiffTag::Insert => doc
                    .lines
                    .extend(new.map(|n| line(LineKind::Added, None, Some(n)))),
                DiffTag::Replace => {
                    let removed_at = doc.lines.len();
                    doc.lines
                        .extend(old.clone().map(|o| line(LineKind::Removed, Some(o), None)));
                    let added_at = doc.lines.len();
                    doc.lines
                        .extend(new.clone().map(|n| line(LineKind::Added, None, Some(n))));
                    for k in 0..old.len().min(new.len()) {
                        if k % 64 == 0 && cancelled() {
                            return Err(DiffError::Cancelled);
                        }
                        let a = strip(old_lines[old.start + k]);
                        let b = strip(new_lines[new.start + k]);
                        let (left, right) = inline_changes(a, b, deadline);
                        doc.lines[removed_at + k].inline = left;
                        doc.lines[added_at + k].inline = right;
                    }
                }
            }
        }
        mark_missing_newline(&mut doc.lines[first..], &hunk.old, &hunk.new);
        fold_context(&doc.lines, first, &mut doc.folds);
        doc.hunks.push(HunkDoc {
            old: Side::new(&hunk.old),
            new: Side::new(&hunk.new),
            old_start,
            new_start: hunk.new_start,
        });
    }
    for line in &doc.lines {
        match line.kind {
            LineKind::Added => doc.added += 1,
            LineKind::Removed => doc.removed += 1,
            LineKind::Context => {}
        }
    }
    let mut longest = 0;
    for (index, line) in doc.lines.iter().enumerate() {
        let len = doc.text(line).len();
        if len > longest {
            longest = len;
            doc.longest = index;
        }
    }
    Ok(doc)
}

/// Line numbers of the old sides: a hunk's old text starts where its new
/// text does, less what the hunks above it added. Known only when every
/// hunk's place is.
fn old_starts(hunks: &[HunkInput]) -> Vec<Option<usize>> {
    if hunks.iter().any(|h| h.new_start.is_none()) {
        return vec![None; hunks.len()];
    }
    hunks
        .iter()
        .map(|hunk| {
            let start = hunk.new_start?;
            let shift: isize = hunks
                .iter()
                .filter(|other| other.new_start.is_some_and(|at| at < start))
                .map(|other| line_count(&other.new) as isize - line_count(&other.old) as isize)
                .sum();
            usize::try_from(start as isize - shift).ok()
        })
        .collect()
}

fn strip(line: &str) -> &str {
    line.trim_end_matches(['\n', '\r'])
}

/// The changed parts of two paired lines, by words, as byte ranges of
/// each; nothing when the lines are long or have little in common.
pub fn inline_changes(
    old: &str,
    new: &str,
    deadline: Instant,
) -> (Vec<Range<u32>>, Vec<Range<u32>>) {
    if old.len() > INLINE_LINE_BYTES || new.len() > INLINE_LINE_BYTES || old == new {
        return (Vec::new(), Vec::new());
    }
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .deadline(deadline)
        .diff_unicode_words(old, new);
    // Shared spaces between words say nothing about the lines: only shared
    // words count towards their likeness.
    let shared: usize = diff
        .iter_all_changes()
        .filter(|change| change.tag() == ChangeTag::Equal)
        .map(|change| change.value().trim().len())
        .sum();
    let total = old.trim().len() + new.trim().len();
    if total == 0 || (2 * shared) as f32 / (total as f32) < MIN_INLINE_SIMILARITY {
        return (Vec::new(), Vec::new());
    }
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let (mut at_old, mut at_new) = (0u32, 0u32);
    for change in diff.iter_all_changes() {
        let len = change.value().len() as u32;
        match change.tag() {
            ChangeTag::Equal => {
                at_old += len;
                at_new += len;
            }
            ChangeTag::Delete => {
                push_range(&mut left, at_old..at_old + len);
                at_old += len;
            }
            ChangeTag::Insert => {
                push_range(&mut right, at_new..at_new + len);
                at_new += len;
            }
        }
    }
    (left, right)
}

/// Adds `range`, joining it to the last one when they touch.
fn push_range(ranges: &mut Vec<Range<u32>>, range: Range<u32>) {
    match ranges.last_mut() {
        Some(last) if last.end == range.start => last.end = range.end,
        _ => ranges.push(range),
    }
}

/// Marks the last line of the side that has no final line ending when the
/// other side has one.
fn mark_missing_newline(lines: &mut [DiffLine], old: &str, new: &str) {
    let ends = |text: &str| text.is_empty() || text.ends_with('\n');
    let (old_ends, new_ends) = (ends(old), ends(new));
    if old_ends == new_ends {
        return;
    }
    let last_old = line_count(old).checked_sub(1);
    let last_new = line_count(new).checked_sub(1);
    for line in lines.iter_mut() {
        let at_end = if !old_ends {
            line.kind != LineKind::Added && line.old.map(|i| i as usize) == last_old
        } else {
            line.kind != LineKind::Removed && line.new.map(|i| i as usize) == last_new
        };
        if at_end {
            line.no_newline = true;
        }
    }
}

/// Adds the folds of the unchanged runs among `lines[first..]` (one hunk).
fn fold_context(lines: &[DiffLine], first: usize, folds: &mut Vec<Fold>) {
    let end = lines.len();
    let mut at = first;
    while at < end {
        if lines[at].kind != LineKind::Context {
            at += 1;
            continue;
        }
        let run_start = at;
        while at < end && lines[at].kind == LineKind::Context {
            at += 1;
        }
        let keep_before = if run_start == first { 0 } else { CONTEXT_LINES };
        let keep_after = if at == end && run_start != first {
            0
        } else {
            CONTEXT_LINES
        };
        // A hunk of nothing but context keeps its first lines only.
        let (keep_before, keep_after) = if run_start == first && at == end {
            (CONTEXT_LINES, 0)
        } else {
            (keep_before, keep_after)
        };
        let len = at - run_start;
        if len >= keep_before + keep_after + MIN_FOLDED {
            folds.push(Fold {
                start: (run_start + keep_before) as u32,
                len: (len - keep_before - keep_after) as u32,
            });
        }
    }
}

#[cfg(test)]
mod tests;
