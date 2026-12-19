//! A hook for changing text before it is shown or written, such as masking secrets.

use std::borrow::Cow;
use std::ops::Range;

/// One stretch of text a filter replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    /// Byte range in the original text.
    pub original: Range<usize>,
    /// What stands there instead.
    pub masked: String,
}

/// Changes text before it is written to a note or shown in a preview.
///
/// The engine passes a [`navak_redact::Redactor`] so that a token pasted into a quick note
/// is masked before it reaches the disk; tests and callers that want the text untouched
/// pass [`NoFilter`].
pub trait TextFilter {
    /// Returns the text to use in place of `text`.
    fn apply<'a>(&self, text: &'a str) -> Cow<'a, str>;

    /// The stretches [`TextFilter::apply`] replaces, in order and without overlaps, so
    /// that a caller can map the result back to the original. The default treats any
    /// change as one replacement of the whole text.
    fn replacements(&self, text: &str) -> Vec<Replacement> {
        match self.apply(text) {
            Cow::Borrowed(_) => Vec::new(),
            Cow::Owned(masked) if masked == text => Vec::new(),
            Cow::Owned(masked) => vec![Replacement {
                original: 0..text.len(),
                masked,
            }],
        }
    }
}

/// Leaves text as it is.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFilter;

impl TextFilter for NoFilter {
    fn apply<'a>(&self, text: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(text)
    }
}

impl TextFilter for navak_redact::Redactor {
    fn apply<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let out = self.redact(text);
        if out.is_clean() {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(out.text)
        }
    }

    fn replacements(&self, text: &str) -> Vec<Replacement> {
        let out = self.redact(text);
        let found: Vec<Replacement> = out
            .spans
            .iter()
            .map(|span| Replacement {
                original: span.range.clone(),
                masked: self.lang().label(&span.rule),
            })
            .collect();
        // Rebuild the masked text from the pieces; if it does not come out the same, fall
        // back to one replacement of the whole text rather than map wrong ranges.
        let mut rebuilt = String::with_capacity(out.text.len());
        let mut at = 0;
        for r in &found {
            if r.original.start < at || r.original.end > text.len() {
                at = usize::MAX;
                break;
            }
            rebuilt.push_str(&text[at..r.original.start]);
            rebuilt.push_str(&r.masked);
            at = r.original.end;
        }
        if at != usize::MAX
            && text.get(at..).is_some_and(|tail| {
                rebuilt.push_str(tail);
                rebuilt == out.text
            })
        {
            return found;
        }
        if out.is_clean() {
            Vec::new()
        } else {
            vec![Replacement {
                original: 0..text.len(),
                masked: out.text,
            }]
        }
    }
}
