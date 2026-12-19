//! An excerpt of a hit made ready to draw: the engine's byte ranges of the
//! matches turned into ranges of the text the window shows, which differs
//! from the engine's (hidden characters named by their code, line breaks
//! flattened).
//!
//! The ranges come from another program, so none is trusted: one past the
//! end is cut to it, one inside a character is widened to the character's
//! edges, overlapping ones are merged and empty ones dropped.

use std::ops::Range;

use navak_ipc::SearchHighlight;

/// The text to draw on one line and the matched ranges in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Excerpt {
    /// The text, on one line.
    pub text: String,
    /// Byte ranges of the matches in [`Self::text`], in order, apart, each
    /// on character boundaries.
    pub marks: Vec<Range<usize>>,
}

impl Excerpt {
    /// The matched pieces, for tests and screen readers.
    pub fn marked(&self) -> Vec<&str> {
        self.marks.iter().map(|r| &self.text[r.clone()]).collect()
    }
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn ceil_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// The engine's ranges in `raw`, cleaned: on boundaries, sorted, merged.
pub fn ranges(raw: &str, highlights: &[SearchHighlight]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = highlights
        .iter()
        .map(|h| {
            let start = floor_boundary(raw, h.start as usize);
            let end = ceil_boundary(raw, h.end as usize);
            start..end
        })
        .filter(|r| r.start < r.end)
        .collect();
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn clean(piece: &str) -> String {
    crate::outbox::visible(piece)
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

/// The excerpt `raw` with its matches, ready to draw on one line.
pub fn excerpt(raw: &str, highlights: &[SearchHighlight]) -> Excerpt {
    let mut out = Excerpt::default();
    let mut at = 0;
    for range in ranges(raw, highlights) {
        out.text.push_str(&clean(&raw[at..range.start]));
        let start = out.text.len();
        out.text.push_str(&clean(&raw[range.clone()]));
        if out.text.len() > start {
            out.marks.push(start..out.text.len());
        }
        at = range.end;
    }
    out.text.push_str(&clean(&raw[at..]));
    out
}
