//! Masking known values in output that arrives in pieces, holding back as little as
//! possible.

use std::fmt;
use std::sync::Arc;

use crate::known::KnownSecrets;
use crate::redactor::{KNOWN_SECRET, Lang, Redacted, Span, render_with};

/// Past this many bytes held back by one unfinished run of secrets the stream lets the
/// masked part out with a label of its own, so memory stays bounded whatever comes in.
pub const KNOWN_MAX_HOLD: usize = 64 * 1024;

/// Masks the known values of a stream of text chunks, with no rules.
///
/// Unlike [`crate::StreamRedactor`], which holds back whole lines for its rules, this
/// one holds back only [`KnownSecrets::hold`] bytes: a value cut by a chunk boundary is
/// still found whole, and everything before the last `hold` bytes is let out at once.
/// The text let out over the whole stream equals [`KnownSecrets::redact`] of the whole
/// stream. Span ranges count bytes from the start of the stream.
pub struct KnownStream<'k> {
    known: &'k KnownSecrets,
    lang: Lang,
    buf: String,
    /// Stream offset of `buf[0]`.
    base: usize,
    hold: usize,
    rule: Arc<str>,
}

impl<'k> KnownStream<'k> {
    /// A stream masked with `known`, labels in `lang`.
    pub fn new(known: &'k KnownSecrets, lang: Lang) -> Self {
        Self {
            known,
            lang,
            buf: String::new(),
            base: 0,
            hold: known.hold(),
            rule: Arc::from(KNOWN_SECRET),
        }
    }

    /// Bytes held back now.
    pub fn held(&self) -> usize {
        self.buf.len()
    }

    /// Adds `chunk` and returns what can be shown of the stream so far.
    pub fn push(&mut self, chunk: &str) -> Redacted {
        self.buf.push_str(chunk);
        self.emit(false)
    }

    /// Ends the stream and returns the rest of it, masked.
    pub fn finish(mut self) -> Redacted {
        self.emit(true)
    }

    fn emit(&mut self, last: bool) -> Redacted {
        let ranges = self.known.find_ranges(&self.buf);
        let len = self.buf.len();
        let mut cut = if last {
            len
        } else {
            floor_boundary(&self.buf, len.saturating_sub(self.hold))
        };
        if let Some(r) = ranges.iter().find(|r| r.start < cut && r.end > cut) {
            cut = if len - r.start > self.hold + KNOWN_MAX_HOLD {
                // A run of overlapping secrets that does not end: let out the part found
                // so far as one label, so the buffer does not grow without bound.
                r.end
            } else {
                r.start
            };
        }
        if cut == 0 {
            return Redacted::default();
        }
        let shown: Vec<Span> = ranges
            .into_iter()
            .take_while(|r| r.start < cut)
            .map(|r| Span {
                range: r,
                rule: Arc::clone(&self.rule),
            })
            .collect();
        let head = self.buf.get(..cut).unwrap_or_default();
        let text = render_with(head, &shown, self.lang);
        let spans = shown
            .into_iter()
            .map(|s| Span {
                range: s.range.start + self.base..s.range.end + self.base,
                rule: s.rule,
            })
            .collect();
        self.buf.drain(..cut);
        self.base += cut;
        Redacted { text, spans }
    }
}

// By hand: the buffer holds text not yet masked, often the start of a value cut by a
// chunk boundary, so only its length is shown.
impl fmt::Debug for KnownStream<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KnownStream")
            .field("known", self.known)
            .field("lang", &self.lang)
            .field("held", &self.buf.len())
            .field("base", &self.base)
            .field("hold", &self.hold)
            .finish_non_exhaustive()
    }
}

/// The largest char boundary of `text` not past `at`.
fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}
