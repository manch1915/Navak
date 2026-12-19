//! Masking output that arrives in pieces.

use std::fmt;
use std::sync::Arc;

use crate::redactor::{Redacted, Redactor, Span};

/// Bytes kept back at the end of the stream so that a secret cut by a chunk boundary
/// is seen whole by the next scan. Longer than any built-in token.
pub const HOLD: usize = 1024;

/// Most bytes kept back while waiting for the end of a line or of a private key block.
/// Past it the text is let out at the last space; a private key block is then masked
/// up to its `-----END` line, however long it is.
pub const MAX_HOLD: usize = 64 * 1024;

const PRIVATE_KEY: &str = "private-key";
const PEM_END: &str = "-----END";

/// Masks a stream of text chunks, such as the output of a command.
///
/// Each [`StreamRedactor::push`] returns the masked text that can be shown now; the last
/// part of the stream stays back (whole lines, at least [`HOLD`] bytes, at most
/// [`MAX_HOLD`] bytes, or a private key block until its end) so that a secret split
/// between chunks is still found. [`StreamRedactor::finish`] returns the rest. Span
/// ranges count bytes from the start of the stream. Already recognized ranges stay masked
/// across forced cuts. Owner expressions with unbounded context can become recognizable
/// after earlier bytes have already been emitted.
pub struct StreamRedactor<'r> {
    redactor: &'r Redactor,
    buf: String,
    /// Stream offset of `buf[0]`.
    base: usize,
    /// Confirmed ranges whose matching context fell outside the bounded buffer.
    confirmed: Vec<Span>,
    /// The label for a confirmed range starting at byte zero was already emitted.
    continued: bool,
    /// A private key block was let out unfinished: everything up to its end is masked.
    pem_open: bool,
    hold: usize,
    pem_id: Arc<str>,
}

impl<'r> StreamRedactor<'r> {
    /// A stream masked by `redactor`.
    pub fn new(redactor: &'r Redactor) -> Self {
        Self {
            redactor,
            buf: String::new(),
            base: 0,
            confirmed: Vec::new(),
            continued: false,
            pem_open: false,
            hold: HOLD.max(redactor.known_hold()),
            pem_id: Arc::from(PRIVATE_KEY),
        }
    }

    /// Adds `chunk` and returns what can be shown of the stream so far.
    pub fn push(&mut self, chunk: &str) -> Redacted {
        self.buf.push_str(chunk);
        let mut out = Redacted::default();
        if self.pem_open {
            self.close_pem(&mut out, false);
            if self.pem_open {
                return out;
            }
        }
        self.emit(&mut out, false);
        out
    }

    /// Ends the stream and returns the rest of it, masked.
    pub fn finish(mut self) -> Redacted {
        let mut out = Redacted::default();
        if self.pem_open {
            self.close_pem(&mut out, true);
        }
        self.emit(&mut out, true);
        out
    }

    /// Drops the body of an open private key block up to its `-----END ...-----` line.
    fn close_pem(&mut self, out: &mut Redacted, last: bool) {
        let end = self.buf.find(PEM_END).and_then(|at| {
            let after = at + PEM_END.len();
            self.buf
                .get(after..)
                .and_then(|rest| rest.find("-----"))
                .map(|close| after + close + "-----".len())
        });
        let drop_to = match end {
            Some(end) => {
                self.pem_open = false;
                end
            }
            None if last => {
                self.pem_open = false;
                self.buf.len()
            }
            // Keep a tail that may hold the start of the `-----END` line.
            None => floor_boundary(&self.buf, self.buf.len().saturating_sub(128)),
        };
        if drop_to > 0 {
            out.spans.push(Span {
                range: self.base..self.base + drop_to,
                rule: Arc::clone(&self.pem_id),
            });
            self.buf.drain(..drop_to);
            self.base += drop_to;
        }
    }

    fn emit(&mut self, out: &mut Redacted, last: bool) {
        let mut minimum = self.buf.len().saturating_sub(MAX_HOLD.max(self.hold));
        while !self.buf.is_char_boundary(minimum) {
            minimum += 1;
        }
        let mut cut = if last {
            self.buf.len()
        } else {
            self.cut().max(minimum)
        };
        if cut == 0 {
            return;
        }
        let spans = self.redactor.find_confirmed(&self.buf, &self.confirmed);
        let mut missing = self.missing_after(&spans, cut);
        // Retain the prefix needed to recognize (and extend) a captured value. Only a
        // context longer than the buffer requires carrying already observed byte ranges.
        let earlier = floor_boundary(&self.buf, cut.saturating_sub(self.hold)).max(minimum);
        for next in [earlier, minimum] {
            if missing.is_empty() {
                break;
            }
            if next >= cut {
                continue;
            }
            cut = next;
            if cut == 0 {
                return;
            }
            missing = self.missing_after(&spans, cut);
        }
        self.confirmed = missing;
        let previous_label = self.continued;
        self.continued = false;
        let mut shown: Vec<Span> = Vec::new();
        for span in spans.into_iter().take_while(|s| s.range.start < cut) {
            if span.range.end > cut {
                let unfinished = *span.rule == *PRIVATE_KEY
                    && !(previous_label && span.range.start == 0)
                    && !self
                        .buf
                        .get(span.range.clone())
                        .is_some_and(|t| t.contains(PEM_END));
                self.pem_open |= unfinished;
                self.continued = !unfinished;
                shown.push(Span {
                    range: span.range.start..cut,
                    rule: span.rule,
                });
            } else {
                shown.push(span);
            }
        }
        let head = self.buf.get(..cut).unwrap_or_default();
        let rendered = self.redactor.render(head, &shown);
        if previous_label
            && let Some(first) = shown.first()
            && first.range.start == 0
        {
            let label = self.redactor.lang().label(&first.rule);
            out.text
                .push_str(rendered.strip_prefix(&label).unwrap_or(&rendered));
        } else {
            out.text.push_str(&rendered);
        }
        if self.pem_open {
            self.confirmed.clear();
        }
        out.spans.extend(shown.into_iter().map(|s| Span {
            range: s.range.start + self.base..s.range.end + self.base,
            rule: s.rule,
        }));
        self.buf.drain(..cut);
        self.base += cut;
    }

    /// Which observed ranges a scan of the retained suffix would lose, relative to that suffix.
    fn missing_after(&self, spans: &[Span], cut: usize) -> Vec<Span> {
        let remaining = &spans[spans.partition_point(|s| s.range.end <= cut)..];
        if remaining.is_empty() {
            return Vec::new();
        }
        let suffix = self.redactor.find(&self.buf[cut..]);
        remaining
            .iter()
            .filter_map(|s| {
                let start = s.range.start.saturating_sub(cut);
                let end = s.range.end - cut;
                if s.range.start >= cut
                    && suffix
                        .binary_search_by_key(&start, |found| found.range.start)
                        .is_ok_and(|i| suffix[i].range.end == end && suffix[i].rule == s.rule)
                {
                    None
                } else {
                    Some(Span {
                        range: start..end,
                        rule: Arc::clone(&s.rule),
                    })
                }
            })
            .collect()
    }

    /// Where the part that can be shown now ends: after the last line that ends at least
    /// `hold` bytes before the end; for a line longer than [`MAX_HOLD`], at a space.
    fn cut(&self) -> usize {
        let len = self.buf.len();
        if len <= self.hold {
            return 0;
        }
        let target = floor_boundary(&self.buf, len - self.hold);
        let head = self.buf.get(..target).unwrap_or_default();
        if let Some(nl) = head.rfind('\n') {
            return nl + 1;
        }
        if len <= MAX_HOLD {
            return 0;
        }
        head.char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(target, |(at, c)| at + c.len_utf8())
    }
}

// By hand: the buffer holds text not yet masked, often the start of a secret cut by a
// chunk boundary, so only its length is shown.
impl fmt::Debug for StreamRedactor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamRedactor")
            .field("held", &self.buf.len())
            .field("base", &self.base)
            .field("pem_open", &self.pem_open)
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
