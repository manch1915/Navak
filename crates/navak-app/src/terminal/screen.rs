//! The screen of one terminal as the window keeps it: the rows of the last
//! `terminal.output`s laid over a `terminals.snapshot`, the cursor, the
//! modes, and the scrollback pages read so far.
//!
//! The rule of protocol 1.19: an output whose `seq` is one more than the
//! screen's applies; an older or equal one is already in; a gap or a
//! `resync` means changes were missed, so outputs wait while a snapshot is
//! read and those after its `seq` apply on top of it. A screen without a
//! base yet (subscribed, no snapshot) takes the output with `seq` 1, which
//! `terminals.open` guarantees carries every row.

use std::collections::BTreeMap;

use navak_ipc::{TermCursor, TermLine, TermModes, TerminalOutput, TerminalSnapshot};

/// Outputs kept while a snapshot is read; past it they are dropped and
/// another snapshot follows.
pub const PENDING_OUTPUTS: usize = 256;

/// Lines of one scrollback page the window asks for.
pub const HISTORY_PAGE: u32 = 100;

/// Scrollback pages kept at most; the farthest from the shown place go.
const HISTORY_PAGES_KEPT: usize = 24;

/// What the screen asks of the window after an output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Applied, or already in: draw again.
    Changed,
    /// Nothing changed.
    Same,
    /// Changes were missed: a snapshot is needed (once; later outputs wait).
    NeedSnapshot,
}

/// The screen. See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct Screen {
    cols: u16,
    rows: u16,
    lines: Vec<TermLine>,
    /// One number per row, raised when the row changes: the view rebuilds
    /// only rows whose number moved.
    revisions: Vec<u64>,
    next_revision: u64,
    cursor: TermCursor,
    modes: TermModes,
    history_len: u64,
    seq: u64,
    based: bool,
    /// A snapshot is asked for and not yet in.
    snapshotting: bool,
    pending: Vec<TerminalOutput>,
    history: BTreeMap<u64, Vec<TermLine>>,
    /// Pages whose lines may have moved since they were read.
    history_stale: bool,
}

impl Screen {
    /// A screen without a base.
    pub fn new() -> Self {
        Self::default()
    }

    /// Columns.
    pub fn cols(&self) -> u16 {
        self.cols
    }

    /// Rows.
    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// The rows, top to bottom.
    pub fn lines(&self) -> &[TermLine] {
        &self.lines
    }

    /// The change number of `row`.
    pub fn revision(&self, row: usize) -> u64 {
        self.revisions.get(row).copied().unwrap_or(0)
    }

    /// The cursor.
    pub fn cursor(&self) -> TermCursor {
        self.cursor
    }

    /// What the program asked of the terminal.
    pub fn modes(&self) -> TermModes {
        self.modes
    }

    /// Scrollback lines above the screen; none on the alternate screen
    /// (it has no scrollback of its own).
    pub fn history_len(&self) -> u64 {
        if self.modes.alternate_screen {
            0
        } else {
            self.history_len
        }
    }

    /// The `seq` the screen stands at.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Whether the screen has a base to draw.
    pub fn is_based(&self) -> bool {
        self.based
    }

    /// A snapshot is asked for and not in yet.
    pub fn is_snapshotting(&self) -> bool {
        self.snapshotting
    }

    /// Outputs waiting for the snapshot.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// The window asks for a snapshot (after [`Applied::NeedSnapshot`],
    /// or for a terminal it subscribed to late). Returns `false` when one
    /// is under way already.
    pub fn begin_snapshot(&mut self) -> bool {
        !std::mem::replace(&mut self.snapshotting, true)
    }

    /// The snapshot did not come; the next output asks again.
    pub fn snapshot_failed(&mut self) {
        self.snapshotting = false;
        self.based = false;
    }

    fn bump(&mut self, row: usize) {
        self.next_revision += 1;
        if let Some(slot) = self.revisions.get_mut(row) {
            *slot = self.next_revision;
        }
    }

    fn set_size(&mut self, cols: u16, rows: u16) {
        if self.cols == cols && self.rows == rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        let rows = usize::from(rows);
        self.lines.resize_with(rows, TermLine::default);
        self.revisions.resize(rows, 0);
        for row in 0..rows {
            self.bump(row);
        }
    }

    fn take_rows(&mut self, output: &TerminalOutput) {
        self.set_size(output.cols, output.rows);
        for changed in &output.lines {
            let row = usize::from(changed.row);
            if let Some(line) = self.lines.get_mut(row) {
                *line = changed.line.clone();
                self.bump(row);
            }
        }
        if self.history_len != output.history_len || self.modes != output.modes {
            self.history_stale = true;
        }
        self.cursor = output.cursor;
        self.modes = output.modes;
        self.history_len = output.history_len;
        self.seq = output.seq;
    }

    /// Takes a `terminal.output`.
    pub fn apply_output(&mut self, output: TerminalOutput) -> Applied {
        if self.snapshotting {
            if output.resync || self.pending.len() >= PENDING_OUTPUTS {
                // The snapshot under way may already be older than what was
                // missed; ask again once it is in.
                self.pending.clear();
                self.pending.push(output);
                return Applied::Same;
            }
            self.pending.push(output);
            return Applied::Same;
        }
        if output.resync {
            return Applied::NeedSnapshot;
        }
        if !self.based {
            // `terminals.open` subscribes before the shell starts: the first
            // output carries every row.
            if output.seq == 1 && output.lines.len() == usize::from(output.rows) {
                self.based = true;
                self.take_rows(&output);
                return Applied::Changed;
            }
            self.pending.push(output);
            return Applied::NeedSnapshot;
        }
        if output.seq <= self.seq {
            return Applied::Same;
        }
        if output.seq != self.seq + 1 {
            self.pending.push(output);
            return Applied::NeedSnapshot;
        }
        self.take_rows(&output);
        Applied::Changed
    }

    /// Takes a snapshot asked for with [`Self::begin_snapshot`], then the
    /// outputs that waited for it. Returns [`Applied::NeedSnapshot`] when
    /// those still leave a gap.
    pub fn apply_snapshot(&mut self, snapshot: &TerminalSnapshot) -> Applied {
        self.snapshotting = false;
        self.set_size(snapshot.cols, snapshot.rows);
        for (row, line) in snapshot.lines.iter().enumerate() {
            if let Some(slot) = self.lines.get_mut(row)
                && slot != line
            {
                *slot = line.clone();
                self.bump(row);
            }
        }
        self.cursor = snapshot.cursor;
        self.modes = snapshot.modes;
        if self.history_len != snapshot.history_len {
            self.history_stale = true;
        }
        self.history_len = snapshot.history_len;
        self.seq = snapshot.seq;
        self.based = true;
        self.take_history(snapshot);
        let mut waiting = std::mem::take(&mut self.pending);
        waiting.sort_by_key(|output| output.seq);
        for output in waiting {
            if output.resync && output.seq > self.seq {
                return Applied::NeedSnapshot;
            }
            if output.seq <= self.seq {
                continue;
            }
            if output.seq != self.seq + 1 {
                return Applied::NeedSnapshot;
            }
            self.take_rows(&output);
        }
        Applied::Changed
    }

    // --- Scrollback ----------------------------------------------------------------------

    /// The first line of the page `index` falls in.
    pub fn page_of(index: u64) -> u64 {
        index - index % u64::from(HISTORY_PAGE)
    }

    /// Takes the scrollback page a snapshot carries.
    pub fn take_history(&mut self, snapshot: &TerminalSnapshot) {
        if snapshot.history.is_empty() {
            return;
        }
        let start = snapshot.history_start;
        if Self::page_of(start) == start {
            self.history.insert(start, snapshot.history.clone());
        }
        if self.history.len() > HISTORY_PAGES_KEPT {
            // Keep the pages nearest the one just read.
            let mut far: Vec<u64> = self.history.keys().copied().collect();
            far.sort_by_key(|page| std::cmp::Reverse(page.abs_diff(start)));
            for page in far
                .into_iter()
                .take(self.history.len() - HISTORY_PAGES_KEPT)
            {
                self.history.remove(&page);
            }
        }
        self.history_stale = false;
    }

    /// The scrollback line `index` (0 is the oldest kept), when its page was
    /// read.
    pub fn history_line(&self, index: u64) -> Option<&TermLine> {
        let page = self.history.get(&Self::page_of(index))?;
        page.get(usize::try_from(index - Self::page_of(index)).ok()?)
    }

    /// Whether the pages read may show lines that moved since.
    pub fn history_stale(&self) -> bool {
        self.history_stale
    }

    /// Forgets the pages read: they are read again when shown.
    pub fn forget_history(&mut self) {
        self.history.clear();
        self.history_stale = false;
    }

    /// The line at `index` of the whole buffer: scrollback first, then the
    /// screen.
    pub fn line_at(&self, index: u64) -> Option<&TermLine> {
        let history = self.history_len();
        if index < history {
            self.history_line(index)
        } else {
            self.lines.get(usize::try_from(index - history).ok()?)
        }
    }

    /// Lines of the whole buffer: scrollback and screen.
    pub fn total_lines(&self) -> u64 {
        self.history_len() + u64::from(self.rows)
    }

    /// The pages among lines `range` not read yet.
    pub fn missing_pages(&self, range: std::ops::Range<u64>) -> Vec<u64> {
        let end = range.end.min(self.history_len());
        let mut pages = Vec::new();
        let mut at = range.start;
        while at < end {
            let page = Self::page_of(at);
            if !self.history.contains_key(&page) && !pages.contains(&page) {
                pages.push(page);
            }
            at = page + u64::from(HISTORY_PAGE);
        }
        pages
    }
}
