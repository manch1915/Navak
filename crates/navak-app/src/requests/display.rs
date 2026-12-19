//! Text of a request as the card shows it: the one place every field of a
//! card passes through before it is drawn.
//!
//! A command, path, address or rule comes from the agent, and through it from
//! whatever the agent read. Characters that draw nothing or reorder what
//! follows (C0 and C1 controls, the directional marks, embeddings, overrides
//! and isolates, zero-width characters, line and paragraph separators) would
//! let it show one thing and run another: `cat notes\u{202E}txt.exe` reads as
//! `cat notesexe.txt`. Each of them is written out as `\u{…}` instead, so
//! the card shows every character, in the order it goes out.

/// What happens to line breaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lines {
    /// A break stays a break, with a visible mark before it: a multi-line
    /// command stays readable and no break goes unseen.
    Keep,
    /// A break is written out like any other control character: for text
    /// that is one line by nature (a path, an address, a rule), where a
    /// break would make one item read as two.
    Escape,
}

/// The mark put before a kept line break.
pub const BREAK_MARK: char = '↵';

/// Whether `c` draws nothing or changes how the text around it is laid out.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'                  // Arabic letter mark
                | '\u{180E}'            // Mongolian vowel separator
                | '\u{200B}'..='\u{200F}' // zero widths, LRM, RLM
                | '\u{2028}'..='\u{202E}' // separators, embeddings, overrides
                | '\u{2060}'..='\u{2064}' // word joiner, invisible operators
                | '\u{2066}'..='\u{2069}' // isolates
                | '\u{206A}'..='\u{206F}' // deprecated format controls
                | '\u{FEFF}'            // zero-width no-break space
                | '\u{FFF9}'..='\u{FFFB}' // interlinear annotation
        )
}

/// `text` as the card shows it. See the module documentation.
pub fn visible(text: &str, lines: Lines) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' if lines == Lines::Keep => {
                shown.push(BREAK_MARK);
                shown.push('\n');
            }
            c if hidden(c) => {
                shown.push_str(&format!("\\u{{{:X}}}", u32::from(c)));
            }
            c => shown.push(c),
        }
    }
    shown
}

/// The mark that ends a label cut by [`label`].
pub const CUT_MARK: char = '…';

/// `text` from the engine or an agent as one line of a label: every hidden
/// character written out as [`visible`] does, line breaks too, and at most
/// `max_bytes` bytes (then [`CUT_MARK`]), cut between characters. A name,
/// a title or a diagnostic shown next to trusted words must neither reorder
/// them nor push them out of sight.
pub fn label(text: &str, max_bytes: usize) -> String {
    let mut shown = visible(text, Lines::Escape);
    if shown.len() > max_bytes {
        let mut end = max_bytes;
        while !shown.is_char_boundary(end) {
            end -= 1;
        }
        shown.truncate(end);
        shown.push(CUT_MARK);
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_is_one_bounded_line_of_visible_characters() {
        assert_eq!(label("Задача 日本 ok", 64), "Задача 日本 ok");
        assert_eq!(label("a\u{202E}b\nc", 64), "a\\u{202E}b\\u{A}c");
        let long = label(&"ж".repeat(100), 9);
        assert_eq!(long, "жжжж…");
    }

    #[test]
    fn every_hidden_character_is_written_out_once() {
        assert_eq!(
            visible("a\u{FEFF}b\u{200B}c", Lines::Keep),
            "a\\u{FEFF}b\\u{200B}c"
        );
        assert_eq!(visible("a\u{2028}b", Lines::Keep), "a\\u{2028}b");
        assert_eq!(visible("\r\n", Lines::Keep), "\\u{D}↵\n");
        assert_eq!(visible("\r\n", Lines::Escape), "\\u{D}\\u{A}");
        assert_eq!(visible("", Lines::Keep), "");
    }
}
