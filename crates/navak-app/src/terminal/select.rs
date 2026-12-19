//! A selection in a terminal: from an anchor to a head in reading order,
//! over the whole buffer (scrollback lines first, then the screen), the
//! head's column not included; and the text it covers.

use std::ops::Range;

use super::screen::Screen;
use super::text::line_text;

/// A place in the buffer: a line (0 is the oldest scrollback line) and a
/// column boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    /// The line.
    pub line: u64,
    /// The column boundary: 0 is before the first column.
    pub col: u16,
}

/// A selection. See the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Where it started.
    pub anchor: Point,
    /// Where it ends now.
    pub head: Point,
}

impl Selection {
    /// A selection that starts and ends at `at`: nothing yet.
    pub fn at(at: Point) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    /// Start and end in reading order.
    pub fn ordered(&self) -> (Point, Point) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// Covers nothing.
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The columns it covers on `line` of a screen `cols` wide.
    pub fn cols_on(&self, line: u64, cols: u16) -> Option<Range<u16>> {
        let (start, end) = self.ordered();
        if self.is_empty() || line < start.line || line > end.line {
            return None;
        }
        let from = if line == start.line { start.col } else { 0 };
        let to = if line == end.line { end.col } else { cols };
        (from < to).then_some(from..to.min(cols))
    }

    /// Moves both ends by `lines` (the scrollback grew under them).
    pub fn shift(&mut self, lines: u64) {
        self.anchor.line += lines;
        self.head.line += lines;
    }

    /// Moves the head one step: `dx` columns, `dy` lines, held within a
    /// buffer of `total` lines `cols` wide.
    pub fn step(&mut self, dx: i32, dy: i64, cols: u16, total: u64) {
        let mut col = i32::from(self.head.col) + dx;
        let mut line = self.head.line as i64 + dy;
        if col < 0 {
            if line > 0 {
                line -= 1;
                col = i32::from(cols);
            } else {
                col = 0;
            }
        } else if col > i32::from(cols) {
            if (line as u64) + 1 < total {
                line += 1;
                col = 0;
            } else {
                col = i32::from(cols);
            }
        }
        let line = line.clamp(0, total.saturating_sub(1) as i64) as u64;
        self.head = Point {
            line,
            col: col.clamp(0, i32::from(cols)) as u16,
        };
    }
}

/// The text `selection` covers on `screen`: each line without trailing
/// spaces, lines joined with `\r\n` unless the first was wrapped into the
/// next. Lines whose scrollback page was not read are left out.
pub fn text(screen: &Screen, selection: &Selection) -> String {
    let (start, end) = selection.ordered();
    let cols = screen.cols();
    let mut out = String::new();
    for line in start.line..=end.line {
        let Some(term_line) = screen.line_at(line) else {
            continue;
        };
        let Some(range) = selection.cols_on(line, cols) else {
            if line != end.line {
                out.push_str("\r\n");
            }
            continue;
        };
        let text = line_text(term_line);
        out.push_str(text.slice(range));
        if line != end.line && !term_line.wrapped {
            out.push_str("\r\n");
        }
    }
    out
}
