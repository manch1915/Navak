//! The parts of markdown that decide what Claude Code sends: code fences, block HTML
//! comments and `@path` imports.

use std::ops::Range;

/// An open code fence: its character and length.
#[derive(Clone, Copy)]
struct Fence {
    ch: u8,
    len: usize,
}

/// A fence opening or closing on `line`, if any (up to three spaces of indent).
fn fence_of(line: &str) -> Option<(Fence, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let ch = *rest.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = rest.bytes().take_while(|&b| b == ch).count();
    (len >= 3).then_some((Fence { ch, len }, &rest[len..]))
}

/// Tracks code fences line by line.
#[derive(Default)]
struct Fences {
    open: Option<Fence>,
}

impl Fences {
    /// Feeds one line; true if the line is part of a code block (fences included).
    fn in_code(&mut self, line: &str) -> bool {
        let bare = line.trim_end_matches(['\n', '\r']);
        match self.open {
            Some(open) => {
                if let Some((fence, rest)) = fence_of(bare)
                    && fence.ch == open.ch
                    && fence.len >= open.len
                    && rest.trim().is_empty()
                {
                    self.open = None;
                }
                true
            }
            None => match fence_of(bare) {
                // A backtick fence's info string may not hold a backtick.
                Some((fence, rest)) if !(fence.ch == b'`' && rest.contains('`')) => {
                    self.open = Some(fence);
                    true
                }
                _ => false,
            },
        }
    }
}

/// The byte ranges of `text` left after removing block HTML comments: a comment that
/// starts a line (after up to three spaces) outside code, through its `-->` (or the end of
/// the text). A line left blank by the removal goes with it.
pub(crate) fn strip_block_comments(text: &str) -> Vec<Range<usize>> {
    let mut kept = Vec::new();
    let mut chunk_start = 0;
    let mut fences = Fences::default();
    let mut in_comment = false;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        let end = offset + line.len();
        offset = end;
        if in_comment {
            if let Some(i) = line.find("-->") {
                in_comment = false;
                chunk_start = after_comment(text, start + i + 3, end);
            }
            continue;
        }
        if fences.in_code(line) {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent <= 3 && line[indent..].starts_with("<!--") {
            if start > chunk_start {
                kept.push(chunk_start..start);
            }
            let after = start + indent + 4;
            match text[after..end].find("-->") {
                Some(i) => chunk_start = after_comment(text, after + i + 3, end),
                None => in_comment = true,
            }
        }
    }
    if !in_comment && chunk_start < text.len() {
        kept.push(chunk_start..text.len());
    }
    kept
}

/// Where kept text resumes after a comment ending at `close` on a line ending at
/// `line_end`: the next line if nothing but blanks follows, else right after `-->`.
fn after_comment(text: &str, close: usize, line_end: usize) -> usize {
    if text[close..line_end].trim().is_empty() {
        line_end
    } else {
        close
    }
}

/// The `@path` imports in `text`, in order: an `@` at the start of a line or after a
/// space, outside code blocks and code spans, not followed by a quote. `\ ` stands for a
/// space in the path.
pub(crate) fn imports(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut fences = Fences::default();
    for line in text.split_inclusive('\n') {
        if fences.in_code(line) {
            continue;
        }
        let line = line.trim_end_matches(['\n', '\r']);
        let bytes = line.as_bytes();
        let runs = backtick_runs(bytes);
        let mut run = 0;
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'`' => {
                    while run < runs.len() && runs[run].start < i {
                        run += 1;
                    }
                    // A code span runs to the next run of the same length, if any.
                    i = match runs.get(run).filter(|r| r.start == i) {
                        Some(r) => match r.closed_by {
                            Some(close) => runs[close].start + runs[close].len,
                            None => i + r.len,
                        },
                        None => i + 1,
                    };
                }
                b'@' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                    let (path, next) = import_path(line, i + 1);
                    if let Some(path) = path {
                        found.push(path);
                    }
                    i = next;
                }
                _ => i += 1,
            }
        }
    }
    found
}

/// A run of backticks in a line.
struct Run {
    start: usize,
    len: usize,
    /// The index of the next run of the same length, which closes a code span opened here.
    closed_by: Option<usize>,
}

/// The backtick runs of a line, each with the next run of the same length; one pass
/// forward and one back, so the time is linear in the line.
fn backtick_runs(bytes: &[u8]) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let len = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            runs.push(Run {
                start: i,
                len,
                closed_by: None,
            });
            i += len;
        } else {
            i += 1;
        }
    }
    let mut next_of_len = std::collections::HashMap::new();
    for k in (0..runs.len()).rev() {
        runs[k].closed_by = next_of_len.insert(runs[k].len, k);
    }
    runs
}

/// Reads an import path starting at byte `start` (just after the `@`).
fn import_path(line: &str, start: usize) -> (Option<String>, usize) {
    let rest = &line[start..];
    if rest.starts_with('"') || rest.starts_with('\'') {
        return (None, start + 1);
    }
    let mut path = String::new();
    let mut chars = rest.char_indices().peekable();
    let mut end = rest.len();
    while let Some((i, c)) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some((_, ' '))) {
            path.push(' ');
            chars.next();
        } else if c.is_whitespace() {
            end = i;
            break;
        } else {
            path.push(c);
        }
    }
    let next = start + end.max(1);
    ((!path.is_empty()).then_some(path), next.min(line.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(text: &str) -> String {
        strip_block_comments(text)
            .into_iter()
            .map(|r| &text[r])
            .collect()
    }

    #[test]
    fn block_comments_are_removed_but_not_inline_or_in_code() {
        let text = "a\n<!-- hidden -->\nb <!-- inline --> c\n```\n<!-- code -->\n```\n  <!-- multi\nline -->tail\nend";
        assert_eq!(
            kept(text),
            "a\nb <!-- inline --> c\n```\n<!-- code -->\n```\ntail\nend"
        );
    }

    #[test]
    fn unclosed_comment_runs_to_the_end() {
        assert_eq!(kept("keep\n<!-- open\nlost\n"), "keep\n");
    }

    #[test]
    fn imports_skip_code_quotes_and_emails() {
        let text = "See @docs/a.md and @my\\ notes.md\n`@not/this.md` mail me@x.com\n@\"quoted.md\"\n```\n@code.md\n```\n@~/home.md";
        assert_eq!(imports(text), vec!["docs/a.md", "my notes.md", "~/home.md"]);
    }
}
