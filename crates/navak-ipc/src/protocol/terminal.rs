//! Terminals of a session: a shell on a pseudoconsole that the engine runs in the session's
//! folder, its screen in snapshots and changes. Added in protocol 1.19.
//!
//! A terminal belongs to a session and starts in the session's folder (its worktree, or its
//! `cwd`), never in a folder the client names. The shell comes from a closed list of shells
//! found on the machine; a client cannot run a command of its own choosing.
//!
//! Events of a terminal (`terminal.output`, `terminal.exited`) come only to connections that
//! subscribed to it (`terminals.open` subscribes the caller); a connection that ends loses
//! its subscriptions.

use navak_core::model::SessionId;
use serde::{Deserialize, Serialize};

/// Widest screen `terminals.open` and `terminals.resize` accept, in columns.
pub const MAX_TERMINAL_COLUMNS: u16 = 400;
/// Tallest screen `terminals.open` and `terminals.resize` accept, in rows.
pub const MAX_TERMINAL_ROWS: u16 = 200;
/// Largest `data` of one `terminals.input`, in bytes.
pub const MAX_TERMINAL_INPUT_BYTES: usize = 64 * 1024;
/// Most scrollback lines one `terminals.snapshot` returns; a larger `history_count` is cut
/// to it.
pub const MAX_TERMINAL_HISTORY_PAGE: u32 = 500;

/// The engine's id of a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TerminalId(pub String);

impl std::fmt::Display for TerminalId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A shell a terminal can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalShell {
    /// `cmd.exe`.
    Cmd,
    /// Windows PowerShell (`powershell.exe`).
    Powershell,
    /// PowerShell 7 (`pwsh.exe`).
    Pwsh,
    /// A shell this build does not know.
    #[serde(other)]
    Other,
}

/// Parameters of `terminals.open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTerminal {
    /// The session whose folder the terminal starts in.
    pub session_id: SessionId,
    /// Screen width, 1 to [`MAX_TERMINAL_COLUMNS`].
    pub cols: u16,
    /// Screen height, 1 to [`MAX_TERMINAL_ROWS`].
    pub rows: u16,
    /// One of the shells of `terminals.list`; absent: Windows PowerShell when present,
    /// otherwise `cmd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<TerminalShell>,
}

/// Parameters of methods that address one terminal: `terminals.close`,
/// `terminals.subscribe`, `terminals.unsubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRef {
    /// The terminal.
    pub id: TerminalId,
}

/// Parameters of `terminals.input`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInput {
    /// The terminal.
    pub id: TerminalId,
    /// Text and VT key sequences as typed: `\r` for Enter, `\u0003` for Ctrl+C, `\u001b[A`
    /// for Up. At most [`MAX_TERMINAL_INPUT_BYTES`] bytes.
    pub data: String,
}

/// Parameters of `terminals.resize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizeTerminal {
    /// The terminal.
    pub id: TerminalId,
    /// New width, 1 to [`MAX_TERMINAL_COLUMNS`].
    pub cols: u16,
    /// New height, 1 to [`MAX_TERMINAL_ROWS`].
    pub rows: u16,
}

/// Parameters of `terminals.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalsQuery {
    /// Only the terminals of this session; absent: all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// Parameters of `terminals.snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshotQuery {
    /// The terminal.
    pub id: TerminalId,
    /// First scrollback line of the page, 0 being the oldest kept; absent: the page ends at
    /// the newest scrollback line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_start: Option<u64>,
    /// Scrollback lines wanted, at most [`MAX_TERMINAL_HISTORY_PAGE`]; absent: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_count: Option<u32>,
    /// First screen row wanted: the `lines_next` of an earlier snapshot whose screen did not
    /// fit one answer. Absent: the top row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_start: Option<u16>,
}

/// One terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    /// Its id.
    pub id: TerminalId,
    /// The session it belongs to.
    pub session_id: SessionId,
    /// The shell it runs.
    pub shell: TerminalShell,
    /// Screen width.
    pub cols: u16,
    /// Screen height.
    pub rows: u16,
    /// The shell's exit code, once it has exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
}

/// Result of `terminals.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalList {
    /// The terminals, oldest first.
    pub terminals: Vec<TerminalInfo>,
    /// The shells found on this machine, which `terminals.open` accepts.
    pub shells: Vec<TerminalShell>,
}

/// A cell color. Absent in a run: the theme's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TermColor {
    /// One of the 256 palette colors; 0–15 are the theme's ANSI colors. A number on the wire.
    Indexed(u8),
    /// A 24-bit color, `[r, g, b]` on the wire.
    Rgb([u8; 3]),
}

/// Consecutive cells of one line with the same look.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermRun {
    /// First column of the run.
    pub col: u16,
    /// Columns the run covers; a wide character takes two.
    pub width: u16,
    /// The characters; wide characters appear once.
    pub text: String,
    /// Text color; absent: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<TermColor>,
    /// Background color; absent: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<TermColor>,
    /// Bold.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    /// Faint.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dim: bool,
    /// Italic.
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    /// Underlined.
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    /// Struck out.
    #[serde(default, skip_serializing_if = "is_false")]
    pub strikeout: bool,
    /// Foreground and background swapped.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverse: bool,
    /// Invisible text: draw the background only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

/// One line of the screen or of the scrollback.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermLine {
    /// The line's cells in runs, left to right, covering every column.
    pub runs: Vec<TermRun>,
    /// The line goes on in the next one: it was wrapped, not ended.
    #[serde(default, skip_serializing_if = "is_false")]
    pub wrapped: bool,
}

/// A changed row of the screen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermRow {
    /// Row from the top of the screen, 0-based.
    pub row: u16,
    /// Its content now.
    pub line: TermLine,
}

/// Where the cursor is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermCursor {
    /// Row from the top of the screen, 0-based.
    pub row: u16,
    /// Column, 0-based.
    pub col: u16,
    /// The program wants it shown.
    pub visible: bool,
}

/// What the program asked of the terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermModes {
    /// The alternate screen (a full-screen program), which has no scrollback.
    #[serde(default, skip_serializing_if = "is_false")]
    pub alternate_screen: bool,
    /// Mouse reports.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mouse_reporting: bool,
    /// Bracketed paste.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bracketed_paste: bool,
    /// Application cursor keys: arrows send `ESC O A`, not `ESC [ A`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub app_cursor_keys: bool,
}

/// Result of `terminals.snapshot`: the whole screen as of `seq`, and a page of scrollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshot {
    /// The terminal.
    pub id: TerminalId,
    /// The screen is the one of the `terminal.output` with this `seq`: later outputs apply
    /// on top of it, earlier and equal ones are already in it.
    pub seq: u64,
    /// Screen width.
    pub cols: u16,
    /// Screen height.
    pub rows: u16,
    /// Rows of the screen, top to bottom, from row `lines_start`: every row, unless the
    /// screen does not fit one answer (see `lines_next`).
    pub lines: Vec<TermLine>,
    /// The screen row of the first of `lines`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lines_start: u16,
    /// The first row left out of `lines` because the answer would not fit a frame: ask
    /// again with this `lines_start`, and start over if that answer has another `seq`.
    /// Absent: `lines` reach the bottom of the screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_next: Option<u16>,
    /// The cursor.
    pub cursor: TermCursor,
    /// What the program asked of the terminal.
    #[serde(default)]
    pub modes: TermModes,
    /// Scrollback lines kept above the screen.
    pub history_len: u64,
    /// Index of the first line of `history` (0 is the oldest kept line).
    #[serde(default)]
    pub history_start: u64,
    /// The scrollback page asked for, oldest first; may be shorter than asked when the
    /// page would not fit one answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<TermLine>,
    /// The shell's exit code, once it has exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
}

// `skip_serializing_if` passes a reference.
fn is_false(value: &bool) -> bool {
    !*value
}

// `skip_serializing_if` passes a reference.
fn is_zero(value: &u16) -> bool {
    *value == 0
}
