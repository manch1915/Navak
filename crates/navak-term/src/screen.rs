//! The terminal screen: output bytes parsed into a grid with bounded scrollback, and plain
//! snapshots of it for a client to draw.
//!
//! Parsing is `alacritty_terminal` (VT parser and grid). This module only adapts it: it feeds
//! bytes in, collects the replies the terminal owes the program (cursor position reports and
//! the like), and copies cells out into [`Snapshot`] and [`Line`], which hold no
//! `alacritty_terminal` types, so callers do not depend on that crate's version.

use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line as GridLine};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    self, Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink,
    KeyboardModes, KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys, NamedColor,
    PrivateMode, Processor, Rgb, ScpCharPath, ScpUpdateMode, StandardCharset, StdSyncHandler,
    TabulationClearMode,
};

/// Scrollback lines kept by default. A full scrollback of 2 000 lines at 120 columns takes
/// about 8 MB of heap; see `docs/DECISIONS.md` for the measurement behind the choice.
pub const DEFAULT_HISTORY_LINES: usize = 2_000;

/// Upper bound for the scrollback setting.
pub const MAX_HISTORY_LINES: usize = 100_000;

/// Combining marks kept on one cell; more are dropped. Real text needs a handful.
pub const MAX_CELL_MARKS: usize = 16;

/// Narrowest screen. A wide character takes two columns, and the parser writes its second
/// half past the edge of a one-column grid; a request for one column gets two.
pub const MIN_COLUMNS: u16 = 2;

/// Longest operating system command (a window title, a color, a link) kept while it is
/// being read. A longer one is dropped whole: the parser would keep growing its buffer.
pub const MAX_CONTROL_STRING_BYTES: usize = 64 * 1024;

/// A cell color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Color {
    /// The theme's default foreground or background (whichever the field is).
    Default,
    /// One of the 256 palette colors; 0–15 are the theme's ANSI colors.
    Indexed(u8),
    /// A 24-bit color.
    Rgb(u8, u8, u8),
}

/// How a run of cells looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Style {
    /// Text color.
    pub fg: Color,
    /// Background color.
    pub bg: Color,
    /// Bold text.
    pub bold: bool,
    /// Faint text.
    pub dim: bool,
    /// Italic text.
    pub italic: bool,
    /// Any kind of underline.
    pub underline: bool,
    /// Struck-out text.
    pub strikeout: bool,
    /// Foreground and background swapped.
    pub inverse: bool,
    /// Invisible text (draw the background only).
    pub hidden: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            fg: Color::Default,
            bg: Color::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strikeout: false,
            inverse: false,
            hidden: false,
        }
    }
}

/// Consecutive cells of one line with the same [`Style`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// First column of the run.
    pub column: u16,
    /// Columns the run covers; a wide character takes two.
    pub width: u16,
    /// The characters, combining marks included; wide characters appear once.
    pub text: String,
    /// How the run looks.
    pub style: Style,
}

/// One line of the screen or of the scrollback.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Line {
    /// The line's cells in runs of equal style, left to right, covering every column.
    pub runs: Vec<Run>,
    /// The line continues on the next one (it was wrapped, not ended by a newline).
    pub wrapped: bool,
}

impl Line {
    /// The line's text without trailing blanks.
    pub fn text(&self) -> String {
        let text: String = self.runs.iter().map(|run| run.text.as_str()).collect();
        text.trim_end().to_owned()
    }
}

/// Where the cursor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Row from the top of the screen, 0-based.
    pub row: u16,
    /// Column, 0-based.
    pub column: u16,
    /// The program wants the cursor shown.
    pub visible: bool,
}

/// The visible screen at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Screen width in columns.
    pub columns: u16,
    /// The screen's rows, top to bottom.
    pub lines: Vec<Line>,
    /// The cursor.
    pub cursor: Cursor,
    /// Lines in the scrollback above the screen; see [`Screen::history`].
    pub history_len: usize,
    /// The program switched to the alternate screen (a full-screen program such as an
    /// editor), which has no scrollback.
    pub alternate_screen: bool,
    /// The program asked for mouse reports.
    pub mouse_reporting: bool,
    /// The program asked for bracketed paste.
    pub bracketed_paste: bool,
    /// The program asked for application cursor keys (arrows send `ESC O A`, not `ESC [ A`).
    pub app_cursor_keys: bool,
}

/// Size of the grid, as `alacritty_terminal` wants it.
#[derive(Debug, Clone, Copy)]
struct GridSize {
    columns: usize,
    rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Collects what the terminal must write back to the program.
#[derive(Clone, Default)]
struct Replies(Arc<Mutex<Vec<u8>>>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(text.as_bytes());
        }
    }
}

/// A parsed terminal screen with bounded scrollback.
pub struct Screen {
    term: Term<Replies>,
    parser: Processor<StdSyncHandler>,
    replies: Replies,
    /// Where the bytes stand with respect to an operating system command.
    control: ControlString,
    /// The bytes handed to the parser, reused between calls.
    passed: Vec<u8>,
}

/// Tracks operating system commands (`ESC ]` … `BEL` or `ESC \`) in the output, the one
/// kind of control string the parser keeps in memory until it ends, so that an endless one
/// can be cut off. Follows the parser's own rules: `ESC ]` starts one from any state; `BEL`,
/// `CAN`, `SUB` and `ESC` end it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlString {
    /// Outside one.
    None,
    /// The last byte was `ESC`.
    Escape,
    /// Inside one, with this many bytes read.
    Reading(usize),
    /// Inside one that grew too long and was cancelled: the rest is skipped.
    Skipping,
}

const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1A;
const ESC: u8 = 0x1B;

impl std::fmt::Debug for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screen")
            .field("columns", &self.term.columns())
            .field("rows", &self.term.screen_lines())
            .field("history_len", &self.term.grid().history_size())
            .finish_non_exhaustive()
    }
}

impl Screen {
    /// An empty screen of `columns` × `rows` (at least [`MIN_COLUMNS`] by 1) keeping up to `history_lines`
    /// (capped at [`MAX_HISTORY_LINES`]) lines of scrollback.
    pub fn new(columns: u16, rows: u16, history_lines: usize) -> Self {
        let size = GridSize {
            columns: usize::from(columns.max(MIN_COLUMNS)),
            rows: usize::from(rows.max(1)),
        };
        let config = Config {
            scrolling_history: history_lines.min(MAX_HISTORY_LINES),
            ..Config::default()
        };
        let replies = Replies::default();
        Self {
            term: Term::new(config, &size, replies.clone()),
            parser: Processor::new(),
            replies,
            control: ControlString::None,
            passed: Vec::new(),
        }
    }

    /// Parses program output. Returns the bytes the terminal owes the program in reply
    /// (cursor position and device status reports), to be written to its input.
    pub fn advance(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut passed = std::mem::take(&mut self.passed);
        passed.clear();
        for &byte in bytes {
            let (next, pass) = self.control.next(byte);
            self.control = next;
            match pass {
                Pass::Byte => passed.push(byte),
                Pass::Skip => {}
                Pass::Cancel => {
                    // What the parser read of the record is dropped, not applied.
                    self.parse(&passed, false);
                    passed.clear();
                    self.parse(&[CAN], true);
                }
            }
        }
        self.parse(&passed, false);
        if passed.capacity() <= 2 * READ_SIZE_HINT {
            self.passed = passed;
        }
        // A synchronized update (`CSI ? 2026 h`) holds output back until it ends or times
        // out; past its deadline it is applied, as a terminal would on its next frame.
        if self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|deadline| deadline <= std::time::Instant::now())
        {
            self.parser
                .stop_sync(&mut Bounded::new(&mut self.term, false));
        }
        std::mem::take(
            &mut *self
                .replies
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn parse(&mut self, bytes: &[u8], muted: bool) {
        if !bytes.is_empty() {
            self.parser
                .advance(&mut Bounded::new(&mut self.term, muted), bytes);
        }
    }

    /// Applies any output held back by an unfinished synchronized update.
    pub fn flush(&mut self) {
        if self.parser.sync_bytes_count() > 0 {
            self.parser
                .stop_sync(&mut Bounded::new(&mut self.term, false));
        }
    }

    /// Changes the size (at least [`MIN_COLUMNS`] wide); lines reflow as in a terminal
    /// emulator.
    pub fn resize(&mut self, columns: u16, rows: u16) {
        self.term.resize(GridSize {
            columns: usize::from(columns.max(MIN_COLUMNS)),
            rows: usize::from(rows.max(1)),
        });
    }

    /// Screen width in columns.
    pub fn columns(&self) -> u16 {
        u16::try_from(self.term.columns()).unwrap_or(u16::MAX)
    }

    /// Screen height in rows.
    pub fn rows(&self) -> u16 {
        u16::try_from(self.term.screen_lines()).unwrap_or(u16::MAX)
    }

    /// Lines in the scrollback right now.
    pub fn history_len(&self) -> usize {
        self.term.grid().history_size()
    }

    /// The visible screen.
    pub fn snapshot(&self) -> Snapshot {
        let grid = self.term.grid();
        let rows = grid.screen_lines();
        let lines = (0..rows).map(|row| self.line(grid_line(row))).collect();
        let mode = *self.term.mode();
        let mut point = grid.cursor.point;
        if grid[point].flags.contains(Flags::WIDE_CHAR_SPACER) && point.column.0 > 0 {
            point.column -= 1;
        }
        Snapshot {
            columns: self.columns(),
            lines,
            cursor: Cursor {
                row: u16::try_from(point.line.0.max(0)).unwrap_or(u16::MAX),
                column: u16::try_from(point.column.0).unwrap_or(u16::MAX),
                visible: mode.contains(TermMode::SHOW_CURSOR),
            },
            history_len: grid.history_size(),
            alternate_screen: mode.contains(TermMode::ALT_SCREEN),
            mouse_reporting: mode.intersects(TermMode::MOUSE_MODE),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            app_cursor_keys: mode.contains(TermMode::APP_CURSOR),
        }
    }

    /// Up to `count` scrollback lines starting `start` lines from the oldest one (0 is the
    /// oldest kept line); fewer when the range runs past the newest scrollback line.
    pub fn history(&self, start: usize, count: usize) -> Vec<Line> {
        let len = self.history_len();
        let end = start.saturating_add(count).min(len);
        (start.min(end)..end)
            .filter_map(|index| i32::try_from(len - index).ok())
            .map(|above| self.line(GridLine(-above)))
            .collect()
    }

    fn line(&self, line: GridLine) -> Line {
        let row = &self.term.grid()[line];
        let columns = self.term.columns();
        let mut runs: Vec<Run> = Vec::new();
        for column in 0..columns {
            let cell = &row[Column(column)];
            let style = style_of(cell);
            let spacer = cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
            match runs.last_mut() {
                Some(run) if run.style == style => run.width = run.width.saturating_add(1),
                _ => runs.push(Run {
                    column: u16::try_from(column).unwrap_or(u16::MAX),
                    width: 1,
                    text: String::new(),
                    style,
                }),
            }
            if let Some(run) = runs.last_mut()
                && !(spacer && cell.flags.contains(Flags::WIDE_CHAR_SPACER))
            {
                // A leading spacer stands in a column a wide character could not fit into.
                run.text.push(if spacer { ' ' } else { printable(cell.c) });
                if let Some(marks) = cell.zerowidth() {
                    run.text.extend(marks);
                }
            }
        }
        let wrapped = columns > 0 && row[Column(columns - 1)].flags.contains(Flags::WRAPLINE);
        Line { runs, wrapped }
    }
}

/// Output read at a time by a session; the scratch buffer of [`Screen::advance`] is kept up
/// to twice that.
const READ_SIZE_HINT: usize = 64 * 1024;

/// What to do with one byte of output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Hand it to the parser.
    Byte,
    /// Drop it: it belongs to a command already cancelled.
    Skip,
    /// Drop it and cancel the command being read: it grew too long.
    Cancel,
}

impl ControlString {
    fn next(self, byte: u8) -> (Self, Pass) {
        match (self, byte) {
            (Self::Skipping, BEL | CAN | SUB) => (Self::None, Pass::Skip),
            (Self::Skipping, ESC) | (_, ESC) => (Self::Escape, Pass::Byte),
            (Self::Skipping, _) => (Self::Skipping, Pass::Skip),
            (Self::Reading(_), BEL | CAN | SUB) => (Self::None, Pass::Byte),
            (Self::Reading(read), _) if read >= MAX_CONTROL_STRING_BYTES => {
                (Self::Skipping, Pass::Cancel)
            }
            (Self::Reading(read), _) => (Self::Reading(read + 1), Pass::Byte),
            (Self::Escape, b']') => (Self::Reading(0), Pass::Byte),
            // Other C0 controls run without leaving the escape.
            (Self::Escape, 0x00..=0x17 | 0x19 | 0x1C..=0x1F) => (Self::Escape, Pass::Byte),
            (Self::Escape | Self::None, _) => (Self::None, Pass::Byte),
        }
    }
}

/// The terminal as the parser sees it: every action goes through to it, with two limits.
/// A combining mark is dropped once its cell holds [`MAX_CELL_MARKS`]; and while `muted`,
/// nothing goes through (the end of a cancelled command, which the parser would apply).
///
/// Every method of the parser's `Handler` that the terminal implements is forwarded: one
/// left out would silently do nothing. The list matches `vte` 0.15, the version
/// `alacritty_terminal` 0.26 uses (the terminal leaves `set_mouse_cursor_icon` alone).
struct Bounded<'a> {
    term: &'a mut Term<Replies>,
    muted: bool,
}

impl<'a> Bounded<'a> {
    fn new(term: &'a mut Term<Replies>, muted: bool) -> Self {
        Self { term, muted }
    }

    /// The cell a zero-width character would join, found as the terminal finds it.
    fn mark_cell(&self) -> (GridLine, Column) {
        let cursor = &self.term.grid().cursor;
        let line = cursor.point.line;
        let mut column = cursor.point.column;
        if !cursor.input_needs_wrap {
            column.0 = column.0.saturating_sub(1);
        }
        if self.term.grid()[line][column]
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
        {
            column.0 = column.0.saturating_sub(1);
        }
        (line, column)
    }
}

macro_rules! forward {
    ($(fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*);)*) => {
        $(
            fn $name(&mut self $(, $arg: $ty)*) {
                if !self.muted {
                    Handler::$name(&mut *self.term $(, $arg)*);
                }
            }
        )*
    };
}

impl Handler for Bounded<'_> {
    fn input(&mut self, c: char) {
        if self.muted {
            return;
        }
        // Printable ASCII always occupies one cell, so it cannot append a combining mark.
        if matches!(c, ' '..='~') {
            Handler::input(&mut *self.term, c);
            return;
        }
        let (line, column) = self.mark_cell();
        Handler::input(&mut *self.term, c);
        let cell = &mut self.term.grid_mut()[line][column];
        let Some(marks) = cell.zerowidth().filter(|m| m.len() > MAX_CELL_MARKS) else {
            return;
        };
        // The cell keeps its first marks; the rest of what it carries stays as it was.
        let kept = marks[..MAX_CELL_MARKS].to_vec();
        let underline = cell.underline_color();
        let link = cell.hyperlink();
        cell.extra = None;
        cell.set_underline_color(underline);
        cell.set_hyperlink(link);
        for mark in kept {
            cell.push_zerowidth(mark);
        }
    }

    forward! {
        fn set_title(&mut self, title: Option<String>);
        fn set_cursor_style(&mut self, style: Option<CursorStyle>);
        fn set_cursor_shape(&mut self, shape: CursorShape);
        fn goto(&mut self, line: i32, col: usize);
        fn goto_line(&mut self, line: i32);
        fn goto_col(&mut self, col: usize);
        fn insert_blank(&mut self, count: usize);
        fn move_up(&mut self, count: usize);
        fn move_down(&mut self, count: usize);
        fn identify_terminal(&mut self, intermediate: Option<char>);
        fn device_status(&mut self, arg: usize);
        fn move_forward(&mut self, col: usize);
        fn move_backward(&mut self, col: usize);
        fn move_down_and_cr(&mut self, row: usize);
        fn move_up_and_cr(&mut self, row: usize);
        fn put_tab(&mut self, count: u16);
        fn backspace(&mut self);
        fn carriage_return(&mut self);
        fn linefeed(&mut self);
        fn bell(&mut self);
        fn substitute(&mut self);
        fn newline(&mut self);
        fn set_horizontal_tabstop(&mut self);
        fn scroll_up(&mut self, count: usize);
        fn scroll_down(&mut self, count: usize);
        fn insert_blank_lines(&mut self, count: usize);
        fn delete_lines(&mut self, count: usize);
        fn erase_chars(&mut self, count: usize);
        fn delete_chars(&mut self, count: usize);
        fn move_backward_tabs(&mut self, count: u16);
        fn move_forward_tabs(&mut self, count: u16);
        fn save_cursor_position(&mut self);
        fn restore_cursor_position(&mut self);
        fn clear_line(&mut self, mode: LineClearMode);
        fn clear_screen(&mut self, mode: ClearMode);
        fn clear_tabs(&mut self, mode: TabulationClearMode);
        fn set_tabs(&mut self, interval: u16);
        fn reset_state(&mut self);
        fn reverse_index(&mut self);
        fn terminal_attribute(&mut self, attr: Attr);
        fn set_mode(&mut self, mode: Mode);
        fn unset_mode(&mut self, mode: Mode);
        fn report_mode(&mut self, mode: Mode);
        fn set_private_mode(&mut self, mode: PrivateMode);
        fn unset_private_mode(&mut self, mode: PrivateMode);
        fn report_private_mode(&mut self, mode: PrivateMode);
        fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>);
        fn set_keypad_application_mode(&mut self);
        fn unset_keypad_application_mode(&mut self);
        fn set_active_charset(&mut self, index: CharsetIndex);
        fn configure_charset(&mut self, index: CharsetIndex, charset: StandardCharset);
        fn set_color(&mut self, index: usize, color: Rgb);
        fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str);
        fn reset_color(&mut self, index: usize);
        fn clipboard_store(&mut self, clipboard: u8, base64: &[u8]);
        fn clipboard_load(&mut self, clipboard: u8, terminator: &str);
        fn decaln(&mut self);
        fn push_title(&mut self);
        fn pop_title(&mut self);
        fn text_area_size_pixels(&mut self);
        fn text_area_size_chars(&mut self);
        fn set_hyperlink(&mut self, link: Option<Hyperlink>);
        fn report_keyboard_mode(&mut self);
        fn push_keyboard_mode(&mut self, mode: KeyboardModes);
        fn pop_keyboard_modes(&mut self, to_pop: u16);
        fn set_keyboard_mode(&mut self, mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
        fn set_modify_other_keys(&mut self, mode: ModifyOtherKeys);
        fn report_modify_other_keys(&mut self);
        fn set_scp(&mut self, char_path: ScpCharPath, update_mode: ScpUpdateMode);
    }
}

/// Grid line of a screen row (0 is the top of the screen).
fn grid_line(row: usize) -> GridLine {
    GridLine(i32::try_from(row).unwrap_or(i32::MAX))
}

/// A cell character as text: the grid stores tabs and NULs as they came.
fn printable(c: char) -> char {
    if c == '\0' || c == '\t' { ' ' } else { c }
}

fn style_of(cell: &Cell) -> Style {
    let flags = cell.flags;
    Style {
        fg: color_of(cell.fg),
        bg: color_of(cell.bg),
        bold: flags.contains(Flags::BOLD),
        dim: flags.contains(Flags::DIM),
        italic: flags.contains(Flags::ITALIC),
        underline: flags.intersects(Flags::ALL_UNDERLINES),
        strikeout: flags.contains(Flags::STRIKEOUT),
        inverse: flags.contains(Flags::INVERSE),
        hidden: flags.contains(Flags::HIDDEN),
    }
}

fn color_of(color: ansi::Color) -> Color {
    match color {
        ansi::Color::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        ansi::Color::Indexed(index) => Color::Indexed(index),
        ansi::Color::Named(named) => named_color(named),
    }
}

/// Palette index of a named color; the default and cursor colors stay the theme's.
fn named_color(named: NamedColor) -> Color {
    let index = match named {
        NamedColor::Black | NamedColor::DimBlack => 0,
        NamedColor::Red | NamedColor::DimRed => 1,
        NamedColor::Green | NamedColor::DimGreen => 2,
        NamedColor::Yellow | NamedColor::DimYellow => 3,
        NamedColor::Blue | NamedColor::DimBlue => 4,
        NamedColor::Magenta | NamedColor::DimMagenta => 5,
        NamedColor::Cyan | NamedColor::DimCyan => 6,
        NamedColor::White | NamedColor::DimWhite => 7,
        NamedColor::BrightBlack => 8,
        NamedColor::BrightRed => 9,
        NamedColor::BrightGreen => 10,
        NamedColor::BrightYellow => 11,
        NamedColor::BrightBlue => 12,
        NamedColor::BrightMagenta => 13,
        NamedColor::BrightCyan => 14,
        NamedColor::BrightWhite => 15,
        NamedColor::Foreground
        | NamedColor::Background
        | NamedColor::Cursor
        | NamedColor::BrightForeground
        | NamedColor::DimForeground => return Color::Default,
    };
    Color::Indexed(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_with(text: &str) -> Screen {
        let mut screen = Screen::new(20, 5, 100);
        screen.advance(text.as_bytes());
        screen
    }

    #[test]
    fn plain_text_should_appear_on_the_screen_with_the_cursor_after_it() {
        let snapshot = screen_with("hello\r\nworld").snapshot();

        assert_eq!(snapshot.lines[0].text(), "hello");
        assert_eq!(snapshot.lines[1].text(), "world");
        assert_eq!(
            snapshot.cursor,
            Cursor {
                row: 1,
                column: 5,
                visible: true
            }
        );
    }

    #[test]
    fn colors_and_attributes_should_split_a_line_into_runs() {
        let snapshot = screen_with("a\x1b[1;31mbc\x1b[0;38;2;1;2;3md").snapshot();
        let runs = &snapshot.lines[0].runs;

        assert_eq!(runs[0].text, "a");
        assert_eq!(runs[0].style, Style::default());
        assert_eq!(runs[1].text, "bc");
        assert_eq!(runs[1].column, 1);
        assert_eq!(runs[1].style.fg, Color::Indexed(1));
        assert!(runs[1].style.bold);
        assert_eq!(runs[2].text, "d");
        assert_eq!(runs[2].style.fg, Color::Rgb(1, 2, 3));
        let width: u16 = runs.iter().map(|run| run.width).sum();
        assert_eq!(width, 20, "runs cover every column");
    }

    #[test]
    fn cyrillic_and_wide_characters_should_keep_their_columns() {
        let snapshot = screen_with("привет 中文!").snapshot();
        let line = &snapshot.lines[0];

        assert_eq!(line.text(), "привет 中文!");
        // 6 letters, a space, two wide characters of two columns each, then `!`.
        assert_eq!(snapshot.cursor.column, 12);
    }

    #[test]
    fn scrollback_should_stop_at_its_limit() {
        let mut screen = Screen::new(10, 3, 50);
        for n in 0..500 {
            screen.advance(format!("line {n}\r\n").as_bytes());
        }

        assert_eq!(screen.history_len(), 50);
        let history = screen.history(0, 2);
        // 500 lines and a blank one below them: the screen shows 498, 499 and the blank,
        // the 50 lines above it are 448..=497.
        assert_eq!(history[0].text(), "line 448");
        assert_eq!(history[1].text(), "line 449");
        assert_eq!(screen.history(49, 10).len(), 1);
        assert_eq!(screen.history(50, 10).len(), 0);
    }

    #[test]
    fn a_cursor_position_request_should_be_answered() {
        let mut screen = Screen::new(20, 5, 0);
        let reply = screen.advance(b"ab\x1b[6n");

        assert_eq!(reply, b"\x1b[1;3R");
    }

    #[test]
    fn resizing_should_change_the_snapshot_size() {
        let mut screen = screen_with("abc");
        screen.resize(40, 10);
        let snapshot = screen.snapshot();

        assert_eq!(snapshot.columns, 40);
        assert_eq!(snapshot.lines.len(), 10);
        assert_eq!(snapshot.lines[0].text(), "abc");
    }

    fn all_text(snapshot: &Snapshot) -> String {
        snapshot
            .lines
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_wide_character_on_a_one_column_screen_should_not_stop_the_parser() {
        let parsed = std::panic::catch_unwind(|| {
            let mut screen = Screen::new(1, 3, 10);
            screen.advance("中a文b".as_bytes());
            screen.advance(b"\r\nok");
            let mut resized = Screen::new(4, 3, 10);
            resized.resize(1, 3);
            resized.advance("中文".as_bytes());
            (screen.snapshot(), resized.snapshot())
        });
        let (snapshot, resized) =
            parsed.unwrap_or_else(|_| panic!("a wide character stopped the parser"));

        for snapshot in [&snapshot, &resized] {
            assert!(snapshot.cursor.column < snapshot.columns, "{snapshot:?}");
            assert!(usize::from(snapshot.cursor.row) < snapshot.lines.len());
        }
        assert!(all_text(&snapshot).contains("ok"), "{snapshot:?}");
    }

    #[test]
    fn combining_marks_should_be_kept_per_cell_up_to_a_bound() {
        let mut screen = Screen::new(20, 3, 10);
        screen.advance("e\u{301}x".as_bytes());
        // Marks keep landing on one cell: the cursor goes back right after it each time.
        let mut marks = String::from("\x1b[2;1Ha");
        for _ in 0..2_000 {
            marks.push_str("\x1b[2;2H");
            marks.push_str(&"\u{301}".repeat(8));
        }
        screen.advance(marks.as_bytes());
        screen.advance(&"\u{302}".repeat(50_000).into_bytes());
        let snapshot = screen.snapshot();

        assert_eq!(
            snapshot.lines[0].text(),
            "e\u{301}x",
            "ordinary text is kept"
        );
        let cell = snapshot.lines[1].text();
        assert!(cell.starts_with('a'));
        assert!(
            cell.chars().count() <= 1 + MAX_CELL_MARKS,
            "one cell holds {} characters",
            cell.chars().count()
        );
    }

    /// Private memory of this process, in bytes.
    #[cfg(windows)]
    fn private_bytes() -> i64 {
        navak_win::process::memory_of(std::process::id())
            .map(|memory| i64::try_from(memory.private_bytes).unwrap_or(i64::MAX))
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[cfg(windows)]
    #[test]
    fn an_unfinished_control_string_should_not_grow_the_parser_without_a_bound() {
        let mut screen = Screen::new(20, 3, 10);
        screen.advance(b"\x1b]0;");
        let chunk = vec![b'x'; 64 * 1024];
        let before = private_bytes();
        // 48 MiB of one title that never ends.
        for _ in 0..768 {
            screen.advance(&chunk);
        }
        let grown = private_bytes() - before;
        screen.advance(b"\x07ok");

        assert!(
            grown < 16 * 1024 * 1024,
            "the parser kept {} MiB",
            grown / 1024 / 1024
        );
        assert_eq!(screen.snapshot().lines[0].text(), "ok");
    }

    #[test]
    fn ordinary_commands_should_still_end_where_the_parser_ends_them() {
        let mut screen = Screen::new(20, 3, 10);
        // Ended by BEL, by `ESC \`, cancelled by CAN, then a long one cut off mid-way and an
        // ordinary one after it.
        screen.advance(b"\x1b]0;one\x07a\x1b]2;two\x1b\\b\x1b]0;x\x18c");
        let mut long = b"\x1b]0;".to_vec();
        long.extend(std::iter::repeat_n(b'y', MAX_CONTROL_STRING_BYTES + 10));
        long.extend_from_slice(b"\x07d\x1b\x0a]0;z\x07e");
        screen.advance(&long);
        let snapshot = screen.snapshot();

        assert_eq!(snapshot.lines[0].text(), "abcd");
        // The line feed inside `ESC LF ]` runs and the command after it is still one.
        assert_eq!(snapshot.lines[1].text().trim(), "e");
    }

    #[test]
    fn the_alternate_screen_should_be_reported() {
        assert!(screen_with("\x1b[?1049h").snapshot().alternate_screen);
        assert!(!screen_with("x").snapshot().alternate_screen);
    }
}
