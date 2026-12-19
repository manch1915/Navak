//! The whole input of a permission request as the lines of the card's
//! viewer: every field, an edit as its diff (or both its sides while the
//! diff is not ready), nothing left out.
//!
//! The viewer draws only the lines in view, so a long input costs what is on
//! screen. Its rows are all one height, so a line never wraps by itself:
//! [`wrap`] cuts it to the viewer's width in columns of the code face, and
//! each row going on from the one above starts with [`GOES_ON`]. Nothing is
//! ever past the edge.

use std::collections::HashSet;

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::diff::{DiffDoc, DiffInput, LineKind, Shown};

use super::answer::Subject;
use super::display::{Lines, visible};

/// The mark that starts a row going on from the one above.
pub const GOES_ON: &str = "↪ ";

/// The fewest columns a row is cut to, however narrow the viewer.
pub const MIN_COLUMNS: usize = 8;

/// What a group of lines is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heading {
    /// The command.
    Command,
    /// The path.
    Path,
    /// The web address.
    Url,
    /// The search pattern.
    Pattern,
    /// The plan.
    Plan,
    /// A field by its name (through [`visible`]).
    Field(String),
    /// An input that is not an object.
    Input,
    /// The edit's diff.
    Diff,
    /// The text replaced in hunk `n` (from 0).
    Before(usize),
    /// The text put in, in hunk `n`.
    After(usize),
}

/// One line of the viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShownLine {
    /// What the lines below are.
    Heading(Heading),
    /// A line of a field.
    Text(String),
    /// A line the edit adds.
    Added(String),
    /// A line the edit removes.
    Removed(String),
    /// A line the edit keeps.
    Context(String),
    /// The gap between two hunks of a diff.
    Gap,
}

impl ShownLine {
    /// The line's text, if it has any.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) | Self::Added(text) | Self::Removed(text) | Self::Context(text) => {
                Some(text)
            }
            Self::Heading(_) | Self::Gap => None,
        }
    }
}

/// The edit of a request, as far as the card has it.
#[derive(Clone, Copy, Debug)]
pub enum Edit<'a> {
    /// Its diff, computed.
    Diff(&'a DiffDoc),
    /// Its two sides, while the diff is not ready or cannot be computed.
    Sides(&'a DiffInput),
}

/// The viewer's lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputLines {
    /// The lines, headings included.
    pub lines: Vec<ShownLine>,
    /// Lines of text (headings and gaps not counted).
    pub text_lines: usize,
    /// The widest line, by index, to size the viewer by.
    pub widest: usize,
}

impl InputLines {
    fn heading(&mut self, heading: Heading) {
        self.lines.push(ShownLine::Heading(heading));
    }

    /// Adds `text`, already through [`visible`], one line per line. `make`
    /// gives the line its kind.
    fn text(&mut self, text: &str, make: fn(String) -> ShownLine) {
        for line in text.split('\n') {
            self.push(make(line.to_owned()));
        }
    }

    fn push(&mut self, line: ShownLine) {
        if let Some(text) = line.text() {
            self.text_lines += 1;
            let widest = self.lines.get(self.widest).and_then(ShownLine::text);
            if widest.is_none_or(|widest| text.chars().count() > widest.chars().count()) {
                self.widest = self.lines.len();
            }
        }
        self.lines.push(line);
    }
}

/// `lines` with the secrets in their text masked by `masker`, line by
/// line; off, as they are.
pub fn mask_lines(lines: InputLines, masker: &crate::secrets::Masker) -> InputLines {
    mask_lines_counted(lines, masker).0
}

/// [`mask_lines`], and how many secrets it masked: the card says that part
/// of what it shows is hidden.
pub fn mask_lines_counted(
    lines: InputLines,
    masker: &crate::secrets::Masker,
) -> (InputLines, usize) {
    if !masker.is_on() {
        return (lines, 0);
    }
    let mut out = InputLines::default();
    let mut count = 0;
    for line in lines.lines {
        let mut masked = |text: String, make: fn(String) -> ShownLine| match masker.mask(&text) {
            Some(found) => {
                count += found.secrets.len();
                make(found.text)
            }
            None => make(text),
        };
        out.push(match line {
            ShownLine::Text(text) => masked(text, ShownLine::Text),
            ShownLine::Added(text) => masked(text, ShownLine::Added),
            ShownLine::Removed(text) => masked(text, ShownLine::Removed),
            ShownLine::Context(text) => masked(text, ShownLine::Context),
            other @ (ShownLine::Heading(_) | ShownLine::Gap) => other,
        });
    }
    (out, count)
}

/// The viewer's lines for a request about `what`, with its edit `edit`.
pub fn input_lines(what: &Subject, edit: Option<Edit<'_>>) -> InputLines {
    let mut out = InputLines::default();
    for (heading, text) in [
        (Heading::Command, &what.command),
        (Heading::Path, &what.path),
        (Heading::Url, &what.url),
        (Heading::Pattern, &what.pattern),
        (Heading::Plan, &what.plan),
    ] {
        if let Some(text) = text {
            out.heading(heading);
            out.text(text, ShownLine::Text);
        }
    }
    for (key, value) in &what.rest {
        out.heading(if key.is_empty() {
            Heading::Input
        } else {
            Heading::Field(key.clone())
        });
        out.text(value, ShownLine::Text);
    }
    match edit {
        Some(Edit::Diff(doc)) => {
            out.heading(Heading::Diff);
            // Every fold open: an unchanged line is still part of the input.
            let open: HashSet<u32> = (0..doc.folds.len() as u32).collect();
            for row in doc.shown(&open) {
                match row {
                    Shown::Line(at) => {
                        let Some(line) = doc.lines.get(at as usize) else {
                            continue;
                        };
                        let text = visible(doc.text(line), Lines::Escape);
                        let make: fn(String) -> ShownLine = match line.kind {
                            LineKind::Added => ShownLine::Added,
                            LineKind::Removed => ShownLine::Removed,
                            LineKind::Context => ShownLine::Context,
                        };
                        out.text(&text, make);
                    }
                    Shown::Hunk(_) => out.lines.push(ShownLine::Gap),
                    // All folds are open; none is drawn closed.
                    Shown::Fold(_) => {}
                }
            }
        }
        Some(Edit::Sides(input)) => {
            for (n, hunk) in input.hunks.iter().enumerate() {
                out.heading(Heading::Before(n));
                out.text(&visible(&hunk.old, Lines::Keep), ShownLine::Removed);
                out.heading(Heading::After(n));
                out.text(&visible(&hunk.new, Lines::Keep), ShownLine::Added);
            }
        }
        None => {}
    }
    out
}

/// Columns `grapheme` takes in the code face, with room to spare: a wide or
/// emoji grapheme counts 2, anything else at least 1. A fallback font may
/// draw a symbol wider than the table says; the viewer also leaves a column
/// free for that.
pub fn columns_of(grapheme: &str) -> usize {
    let width = grapheme.width();
    let emoji = (grapheme.chars().count() > 1 && !grapheme.is_ascii())
        || grapheme.chars().any(|c| u32::from(c) >= 0x1F000);
    if emoji { width.max(2) } else { width.max(1) }
}

/// Cuts `text` into pieces of at most `columns` columns (at least
/// [`MIN_COLUMNS`]), never inside a grapheme. Empty text is one empty piece.
pub fn cut(text: &str, columns: usize) -> Vec<String> {
    let columns = columns.max(MIN_COLUMNS);
    let mut pieces = Vec::new();
    let mut piece = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let width = columns_of(grapheme);
        if used + width > columns && !piece.is_empty() {
            pieces.push(std::mem::take(&mut piece));
            used = 0;
        }
        piece.push_str(grapheme);
        used += width;
    }
    if !piece.is_empty() || pieces.is_empty() {
        pieces.push(piece);
    }
    pieces
}

/// The rows of `lines` in a viewer `columns` wide. A text row going on from
/// the one above starts with [`GOES_ON`]; a diff row keeps its sign (`+`,
/// `-` or a space) in front on every row, so a long added line reads as
/// added all the way. A field name too long for a row goes on the same way.
pub fn wrap(lines: &InputLines, columns: usize) -> Vec<ShownLine> {
    let columns = columns.max(MIN_COLUMNS);
    let mut rows = Vec::with_capacity(lines.lines.len());
    for line in &lines.lines {
        match line {
            ShownLine::Text(text) => cut_into(&mut rows, text, "", columns, ShownLine::Text),
            ShownLine::Added(text) => cut_into(&mut rows, text, "+ ", columns, ShownLine::Added),
            ShownLine::Removed(text) => {
                cut_into(&mut rows, text, "- ", columns, ShownLine::Removed);
            }
            ShownLine::Context(text) => {
                cut_into(&mut rows, text, "  ", columns, ShownLine::Context);
            }
            ShownLine::Heading(Heading::Field(name)) => {
                cut_into(&mut rows, name, "", columns, |piece| {
                    ShownLine::Heading(Heading::Field(piece))
                });
            }
            other => rows.push(other.clone()),
        }
    }
    rows
}

/// Adds `text` to `rows` cut to `columns`, each row led by `sign` and every
/// row after the first also by [`GOES_ON`].
fn cut_into(
    rows: &mut Vec<ShownLine>,
    text: &str,
    sign: &str,
    columns: usize,
    make: fn(String) -> ShownLine,
) {
    let room = columns.saturating_sub(sign.width());
    let mut rest = text;
    let mut first = true;
    loop {
        let width = if first {
            room
        } else {
            room.saturating_sub(GOES_ON.width())
        };
        let piece = cut(rest, width).into_iter().next().unwrap_or_default();
        rest = &rest[piece.len()..];
        rows.push(make(if first {
            format!("{sign}{piece}")
        } else {
            format!("{sign}{GOES_ON}{piece}")
        }));
        first = false;
        if rest.is_empty() {
            break;
        }
    }
}

/// Columns of the code face in a viewer `width` wide whose characters are
/// `advance` wide (both in pixels). One column stays free: a symbol drawn by
/// a fallback font may be a little wider than the table says.
pub fn columns_for(width: f32, advance: f32) -> usize {
    if !(width.is_finite() && advance.is_finite()) || advance <= 0.0 || width <= 0.0 {
        return MIN_COLUMNS;
    }
    // Truncation is the point: a partial column holds no character.
    let whole = (width / advance).floor() as usize;
    whole.saturating_sub(1).max(MIN_COLUMNS)
}
