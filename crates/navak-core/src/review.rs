//! Comments on lines of a diff, and the one message they become.
//!
//! The diff view lets the user leave comments on lines; on sending, all of them go to the
//! agent as one ordinary user message, each as `file:line — text` with the line quoted
//! below it. Nothing about the agent's protocol changes: the agent reads a message.

use serde::{Deserialize, Serialize};

/// Most comments one message may carry.
pub const MAX_COMMENTS: usize = 100;
/// Longest comment text, in bytes.
pub const MAX_COMMENT_BYTES: usize = 8 * 1024;
/// Longest path of a comment, in bytes.
pub const MAX_COMMENT_PATH_BYTES: usize = 1024;
/// Longest quoted line, in characters; a longer one is cut and ends with `…`.
pub const MAX_QUOTE_CHARS: usize = 500;

/// Which side of the diff a commented line is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSide {
    /// The line as it is now (added or unchanged); its number in the current file.
    #[default]
    New,
    /// A removed line; its number in the file before the change.
    Old,
}

impl LineSide {
    fn is_new(&self) -> bool {
        *self == Self::New
    }
}

/// One comment on one line of a diff. Added in protocol 1.17.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineComment {
    /// Path of the file from the top of the working tree, `/`-separated.
    pub path: String,
    /// Line number, from 1, on `side`.
    pub line: u32,
    /// Which side `line` counts on; the new side when absent.
    #[serde(default, skip_serializing_if = "LineSide::is_new")]
    pub side: LineSide,
    /// The text of the commented line, quoted under the comment; may be empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub quote: String,
    /// What the user wrote.
    pub text: String,
}

/// Why a set of comments was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommentError {
    /// More than [`MAX_COMMENTS`].
    #[error("at most {MAX_COMMENTS} comments go in one message")]
    TooMany,
    /// A comment without text.
    #[error("comment {0} has no text")]
    Empty(usize),
    /// A comment text longer than [`MAX_COMMENT_BYTES`].
    #[error("comment {0} is longer than {MAX_COMMENT_BYTES} bytes")]
    TooLong(usize),
    /// A path that is empty, too long or holds a control character.
    #[error("comment {0} has an invalid path")]
    BadPath(usize),
    /// Line 0.
    #[error("comment {0} has no line number (lines count from 1)")]
    BadLine(usize),
}

/// Checks comments from a client before they become a message. Numbers in the errors
/// count from 1.
pub fn check_comments(comments: &[LineComment]) -> Result<(), CommentError> {
    if comments.len() > MAX_COMMENTS {
        return Err(CommentError::TooMany);
    }
    for (index, comment) in comments.iter().enumerate() {
        let n = index + 1;
        if comment.text.trim().is_empty() {
            return Err(CommentError::Empty(n));
        }
        if comment.text.len() > MAX_COMMENT_BYTES {
            return Err(CommentError::TooLong(n));
        }
        if comment.path.trim().is_empty()
            || comment.path.len() > MAX_COMMENT_PATH_BYTES
            || comment.path.chars().any(char::is_control)
        {
            return Err(CommentError::BadPath(n));
        }
        if comment.line == 0 {
            return Err(CommentError::BadLine(n));
        }
    }
    Ok(())
}

/// The message for `text` and `comments`: the text first (when there is one), then each
/// comment as `path:line — text`, the line quoted below it with `> `, comments apart by a
/// blank line. A removed line is marked `(removed)` after its number. Quotes are one line:
/// line breaks become spaces and a long one is cut.
pub fn comments_message(text: &str, comments: &[LineComment]) -> String {
    let mut message = String::new();
    let text = text.trim();
    if !text.is_empty() {
        message.push_str(text);
    }
    for comment in comments {
        if !message.is_empty() {
            message.push_str("\n\n");
        }
        message.push_str(&comment.path);
        message.push(':');
        message.push_str(&comment.line.to_string());
        if comment.side == LineSide::Old {
            message.push_str(" (removed)");
        }
        message.push_str(" — ");
        message.push_str(comment.text.trim());
        let quote = one_line(&comment.quote);
        if !quote.trim().is_empty() {
            message.push_str("\n> ");
            message.push_str(&quote);
        }
    }
    message
}

/// `quote` on one line, at most [`MAX_QUOTE_CHARS`] characters.
fn one_line(quote: &str) -> String {
    let flat: String = quote
        .trim_end_matches(['\r', '\n'])
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    if flat.chars().count() <= MAX_QUOTE_CHARS {
        return flat;
    }
    let mut cut: String = flat.chars().take(MAX_QUOTE_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(path: &str, line: u32, quote: &str, text: &str) -> LineComment {
        LineComment {
            path: path.to_owned(),
            line,
            side: LineSide::New,
            quote: quote.to_owned(),
            text: text.to_owned(),
        }
    }

    #[test]
    fn comments_should_become_one_message_in_the_template() {
        let mut removed = comment("src/old.rs", 3, "fn gone() {}", "why was this removed?");
        removed.side = LineSide::Old;
        let comments = [
            comment(
                "папка/мой файл.rs",
                12,
                "    let x = 1;\r\n",
                "  rename x  ",
            ),
            removed,
            comment("README.md", 1, "", "typo in the title"),
        ];

        let message = comments_message("Please fix these:", &comments);

        assert_eq!(
            message,
            "Please fix these:\n\n\
             папка/мой файл.rs:12 — rename x\n>     let x = 1;\n\n\
             src/old.rs:3 (removed) — why was this removed?\n> fn gone() {}\n\n\
             README.md:1 — typo in the title"
        );
    }

    #[test]
    fn without_text_the_message_should_start_with_the_first_comment() {
        let message = comments_message("  ", &[comment("a.rs", 2, "b", "c")]);

        assert_eq!(message, "a.rs:2 — c\n> b");
    }

    #[test]
    fn a_long_or_broken_quote_should_stay_on_one_line() {
        let long = "x".repeat(MAX_QUOTE_CHARS + 10);
        let message = comments_message("", &[comment("a", 1, &format!("one\ntwo{long}"), "t")]);
        let quote = message.lines().nth(1).unwrap();

        assert!(quote.starts_with("> one two"), "{quote}");
        assert_eq!(quote.chars().count(), 2 + MAX_QUOTE_CHARS);
        assert!(quote.ends_with('…'));
    }

    #[test]
    fn bad_comments_should_be_refused_with_their_number() {
        let good = comment("a.rs", 1, "", "t");
        let cases = [
            (comment("a.rs", 1, "", "  "), CommentError::Empty(2)),
            (comment("a.rs", 0, "", "t"), CommentError::BadLine(2)),
            (comment("a\nb", 1, "", "t"), CommentError::BadPath(2)),
            (comment("", 1, "", "t"), CommentError::BadPath(2)),
            (
                comment("a.rs", 1, "", &"t".repeat(MAX_COMMENT_BYTES + 1)),
                CommentError::TooLong(2),
            ),
        ];
        for (bad, expected) in cases {
            assert_eq!(check_comments(&[good.clone(), bad]), Err(expected));
        }
        assert_eq!(
            check_comments(&vec![good.clone(); MAX_COMMENTS + 1]),
            Err(CommentError::TooMany)
        );
        assert_eq!(check_comments(&[good]), Ok(()));
    }
}
