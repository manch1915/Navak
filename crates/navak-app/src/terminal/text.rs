//! A terminal line as text: the runs' characters in one string, each run
//! padded with spaces to the columns it covers, and where every character
//! stands. The view draws the string; selection, copying and links read
//! columns through it.

use std::ops::Range;

use navak_ipc::TermLine;
use unicode_width::UnicodeWidthChar as _;

/// One character of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Byte offset in [`LineText::text`].
    pub byte: usize,
    /// First column.
    pub col: u16,
    /// Columns it covers: 1, or 2 for a wide character.
    pub width: u8,
}

/// A line as text. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineText {
    /// The characters, padded to the columns.
    pub text: String,
    /// Every character with zero width joined to the one before.
    pub cells: Vec<Cell>,
    /// Byte ranges of `text` and the run each comes from (`None`: padding
    /// before a run, in the default look).
    pub runs: Vec<(Range<usize>, Option<usize>)>,
}

impl LineText {
    /// The byte offset where column `col` starts; the end of the text past
    /// the last character. A column inside a wide character gives its
    /// start.
    pub fn byte_at_col(&self, col: u16) -> usize {
        for cell in &self.cells {
            if col < cell.col + u16::from(cell.width) {
                return cell.byte;
            }
        }
        self.text.len()
    }

    /// The column of the character at byte `byte`.
    pub fn col_at_byte(&self, byte: usize) -> u16 {
        let mut col = 0;
        for cell in &self.cells {
            if cell.byte >= byte {
                return cell.col;
            }
            col = cell.col + u16::from(cell.width);
        }
        col
    }

    /// The text of columns `cols`, as typed: no trailing spaces.
    pub fn slice(&self, cols: Range<u16>) -> &str {
        let start = self.byte_at_col(cols.start);
        let end = self.byte_at_col(cols.end).max(start);
        self.text[start..end].trim_end_matches(' ')
    }
}

/// Whether `ch` is safe to draw: control characters would move or hide
/// what follows.
fn shown(ch: char) -> char {
    if ch.is_control() { ' ' } else { ch }
}

/// The text of `line`.
pub fn line_text(line: &TermLine) -> LineText {
    let mut out = LineText::default();
    let mut col: u16 = 0;
    for (index, run) in line.runs.iter().enumerate() {
        if run.col > col {
            let start = out.text.len();
            while col < run.col {
                out.cells.push(Cell {
                    byte: out.text.len(),
                    col,
                    width: 1,
                });
                out.text.push(' ');
                col += 1;
            }
            out.runs.push((start..out.text.len(), None));
        }
        let start = out.text.len();
        let end_col = run.col.saturating_add(run.width);
        for ch in run.text.chars() {
            let ch = shown(ch);
            let width = ch.width().unwrap_or(0);
            if width == 0 {
                // A combining mark rides on the character before.
                if out.cells.is_empty() {
                    continue;
                }
                out.text.push(ch);
                continue;
            }
            out.cells.push(Cell {
                byte: out.text.len(),
                col,
                width: width.min(2) as u8,
            });
            out.text.push(ch);
            col = col.saturating_add(width.min(2) as u16);
        }
        while col < end_col {
            out.cells.push(Cell {
                byte: out.text.len(),
                col,
                width: 1,
            });
            out.text.push(' ');
            col += 1;
        }
        if out.text.len() > start {
            out.runs.push((start..out.text.len(), Some(index)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use navak_ipc::TermRun;

    use super::*;

    fn run(col: u16, width: u16, text: &str) -> TermRun {
        TermRun {
            col,
            width,
            text: text.to_owned(),
            ..TermRun::default()
        }
    }

    #[test]
    fn runs_are_padded_to_their_columns_and_wide_characters_take_two() {
        let line = TermLine {
            runs: vec![run(0, 4, "ab"), run(4, 4, "界x"), run(10, 2, "z")],
            wrapped: false,
        };
        let text = line_text(&line);
        assert_eq!(text.text, "ab  界x   z ");
        assert_eq!(text.byte_at_col(4), 4);
        // Column 5 is the second half of the wide character.
        assert_eq!(text.byte_at_col(5), 4);
        assert_eq!(text.byte_at_col(6), 7);
        assert_eq!(text.col_at_byte(7), 6);
        assert_eq!(text.slice(0..4), "ab");
        assert_eq!(text.slice(4..7), "界x");
        assert_eq!(text.slice(10..12), "z");
        assert_eq!(text.runs.len(), 4, "{:?}", text.runs);
        assert_eq!(text.runs[2].1, None);
    }

    #[test]
    fn control_characters_are_not_drawn() {
        let line = TermLine {
            runs: vec![run(0, 3, "a\u{1b}b")],
            wrapped: false,
        };
        assert_eq!(line_text(&line).text, "a b");
    }
}
