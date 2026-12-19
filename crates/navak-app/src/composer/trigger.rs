//! What is being typed before the caret: an open `@` (a file) or `/` (a
//! command) query that a menu would complete.
//!
//! Rules, as the agents read the same text:
//!
//! - `/` opens only as the first character of the message (after leading
//!   whitespace): the agent runs a message as a command only then.
//! - `@` opens at the start of a line, after whitespace or after an opening
//!   bracket or quote. After a letter or a digit it is part of a word or an
//!   address (`mail@example.com`, `почта@пример.рф`) and opens nothing.
//! - `\@` and `\/` are written as typed.
//! - The query runs to the caret without whitespace; `@"` starts a quoted
//!   path that may hold spaces, `@` and backticks until its closing quote
//!   (`\"` is a quote inside it).
//! - Nothing opens inside code: between backticks on a line, or inside a
//!   fenced block. A fence closes only on a run of the same character at
//!   least as long as the one that opened it.
//! - A query never crosses a chip.
//!
//! The line is read from its start to the caret, so the state at the caret
//! (code, an open quoted path) is the one a reader sees.

use std::ops::Range;

use super::buffer::Chip;

/// Which menu an open query is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKind {
    /// `@`: files and folders.
    Mention,
    /// `/`: commands and skills.
    Command,
}

/// An open query before the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// The menu it opens.
    pub kind: TriggerKind,
    /// From the trigger character to the caret: what a picked item
    /// replaces.
    pub range: Range<usize>,
    /// What was typed after the trigger (without the opening quote).
    pub text: String,
    /// Whether the query is a quoted path (`@"…`).
    pub quoted: bool,
}

/// Characters after which `@` opens a query.
fn opens_after(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | '[' | '{' | '"' | '\'' | '«' | '“' | '‘' | '<')
}

/// The open query before `caret` in `text`, if any.
pub fn query_at(text: &str, caret: usize, chips: &[Chip]) -> Option<Query> {
    if caret > text.len() || !text.is_char_boundary(caret) {
        return None;
    }
    let (fenced, line_start) = fence_state(text, caret);
    let line = &text[line_start..caret];
    if fenced || is_fence(line).is_some() {
        return None;
    }
    let lexed = lex(line);
    if lexed.code {
        return None;
    }
    let crosses_chip = |range: &Range<usize>| {
        chips
            .iter()
            .any(|chip| chip.range.start < range.end && chip.range.end > range.start)
    };
    if let Some(query) = command_query(text, caret)
        && !crosses_chip(&query.range)
    {
        return Some(query);
    }
    let (at, quoted) = lexed.mention?;
    let at = line_start + at;
    let range = at..caret;
    if crosses_chip(&range) {
        return None;
    }
    let typed = &text[at + 1..caret];
    let typed = if quoted { &typed[1..] } else { typed };
    Some(Query {
        kind: TriggerKind::Mention,
        range,
        text: typed.to_owned(),
        quoted,
    })
}

/// `/name` as the start of the message, with the caret in the name.
fn command_query(text: &str, caret: usize) -> Option<Query> {
    let start = text.len() - text.trim_start().len();
    if !text[start..].starts_with('/') || caret <= start {
        return None;
    }
    let typed = &text[start + 1..caret];
    if typed.chars().any(char::is_whitespace) || typed.contains('/') {
        return None;
    }
    Some(Query {
        kind: TriggerKind::Command,
        range: start..caret,
        text: typed.to_owned(),
        quoted: false,
    })
}

/// What a line holds at its end.
#[derive(Debug, Default)]
struct Lexed {
    /// A backtick span is open.
    code: bool,
    /// The open mention: where its `@` is in the line, and whether it is
    /// a quoted path.
    mention: Option<(usize, bool)>,
}

/// Reads `line` from its start: code spans, escapes and the mention open
/// at its end.
fn lex(line: &str) -> Lexed {
    let mut code: Option<usize> = None;
    let mut mention: Option<(usize, bool)> = None;
    let mut previous: Option<char> = None;
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map(|&(_, c)| c);
        match mention {
            // Inside a quoted path everything belongs to the path up to
            // its closing quote.
            Some((at, true)) if i > at + 1 => {
                if c == '\\' {
                    chars.next();
                } else if c == '"' {
                    mention = None;
                }
                previous = Some(c);
                continue;
            }
            Some((_, true)) => {
                previous = Some(c);
                continue;
            }
            _ => {}
        }
        if let Some(length) = code {
            if c == '`' {
                let mut run = 1;
                while chars.peek().is_some_and(|&(_, c)| c == '`') {
                    chars.next();
                    run += 1;
                }
                if run == length {
                    code = None;
                }
            }
            previous = Some(c);
            continue;
        }
        match c {
            '\\' if matches!(next, Some('@' | '`' | '/')) => {
                chars.next();
                previous = next;
                mention = None;
                continue;
            }
            '`' => {
                let mut run = 1;
                while chars.peek().is_some_and(|&(_, c)| c == '`') {
                    chars.next();
                    run += 1;
                }
                code = Some(run);
                mention = None;
            }
            '@' if previous.is_none_or(opens_after) => {
                mention = Some((i, next == Some('"')));
            }
            c if c.is_whitespace() => mention = None,
            _ => {}
        }
        previous = Some(c);
    }
    Lexed {
        code: code.is_some(),
        mention,
    }
}

/// Whether a fenced block is open on the line of `caret`, and where that
/// line starts.
fn fence_state(text: &str, caret: usize) -> (bool, usize) {
    let mut open: Option<(char, usize)> = None;
    let mut line_start = 0;
    for line in text[..caret].split_inclusive('\n') {
        if !line.ends_with('\n') {
            break;
        }
        if let Some((mark, run, rest)) = is_fence(line) {
            open = match open {
                None => Some((mark, run)),
                Some((opened, length))
                    if opened == mark && run >= length && rest.trim().is_empty() =>
                {
                    None
                }
                other => other,
            };
        }
        line_start += line.len();
    }
    (open.is_some(), line_start)
}

/// A fence line: its character, the length of its run and what follows.
fn is_fence(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start();
    let mark = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = trimmed.chars().take_while(|&c| c == mark).count();
    (run >= 3).then(|| (mark, run, &trimmed[run..]))
}

/// Whether `caret` stands inside code: a fenced block or a backtick span on
/// its line.
pub fn in_code(text: &str, caret: usize) -> bool {
    if caret > text.len() || !text.is_char_boundary(caret) {
        return false;
    }
    let (fenced, line_start) = fence_state(text, caret);
    let line = &text[line_start..caret];
    fenced || is_fence(line).is_some() || lex(line).code
}
