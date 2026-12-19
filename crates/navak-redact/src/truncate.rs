//! Cutting text to a size without letting a secret through: mask first, then cut.

use crate::known::KnownSecrets;
use crate::redactor::{Lang, Redacted, Redactor, Span};

/// A masked text cut to a size.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Truncated {
    /// The masked text, at most the asked size, ending on a char boundary and never
    /// inside a label.
    pub text: String,
    /// The secrets whose labels are in `text`, with their ranges in the original text.
    pub spans: Vec<Span>,
    /// Whether anything was cut off.
    pub cut: bool,
}

impl Redactor {
    /// `text` masked and then cut to at most `max_bytes` bytes.
    ///
    /// Masking runs on the whole text first, so a secret that the cut would have split
    /// (and that then no rule would recognise) is still masked. The cut falls on a char
    /// boundary and before a label it would split.
    pub fn redact_truncated(&self, text: &str, max_bytes: usize) -> Truncated {
        truncate(self.redact(text), self.lang(), max_bytes)
    }
}

impl KnownSecrets {
    /// `text` with its known values masked and then cut to at most `max_bytes` bytes, as
    /// [`Redactor::redact_truncated`] but with no rules.
    pub fn redact_truncated(&self, text: &str, lang: Lang, max_bytes: usize) -> Truncated {
        truncate(self.redact(text, lang), lang, max_bytes)
    }
}

/// `masked` cut to `max_bytes`, not inside a char or a label.
fn truncate(masked: Redacted, lang: Lang, max_bytes: usize) -> Truncated {
    let Redacted { mut text, spans } = masked;
    if text.len() <= max_bytes {
        return Truncated {
            text,
            spans,
            cut: false,
        };
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    // Where each label sits in the masked text: the original offsets shifted by the
    // difference between each label and the secret it replaced.
    let mut kept = 0;
    let mut shift: isize = 0;
    for span in &spans {
        let label = lang.label(&span.rule).len();
        let start = span.range.start.saturating_add_signed(shift);
        let end = start + label;
        if end <= cut {
            kept += 1;
        } else {
            if start < cut {
                cut = start;
            }
            break;
        }
        shift += label as isize - span.range.len() as isize;
    }
    text.truncate(cut);
    let mut spans = spans;
    spans.truncate(kept);
    Truncated {
        text,
        spans,
        cut: true,
    }
}
