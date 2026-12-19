//! Finding secrets in a text and replacing them with labels.

use std::ops::Range;
use std::sync::Arc;

use crate::known::KnownSecrets;
use crate::rules::Rules;

/// Rule id of a value from [`KnownSecrets`].
pub const KNOWN_SECRET: &str = "known-secret";

/// Language of the label that replaces a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    /// `‹секрет: github-token›`.
    #[default]
    Ru,
    /// `‹secret: github-token›`.
    En,
}

impl Lang {
    /// The label put in place of a secret found by `rule`. It holds neither the length nor
    /// any character of the secret.
    pub fn label(self, rule: &str) -> String {
        match self {
            Self::Ru => format!("‹секрет: {rule}›"),
            Self::En => format!("‹secret: {rule}›"),
        }
    }
}

/// One masked secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// Byte range of the secret in the original text (for [`crate::StreamRedactor`], in
    /// the whole stream so far).
    pub range: Range<usize>,
    /// Id of the rule that found it, or [`KNOWN_SECRET`].
    pub rule: Arc<str>,
}

/// A text with its secrets masked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Redacted {
    /// The text with each secret replaced by its label.
    pub text: String,
    /// Where the secrets were in the original text, in order and without overlaps.
    pub spans: Vec<Span>,
}

impl Redacted {
    /// Whether nothing was masked.
    pub fn is_clean(&self) -> bool {
        self.spans.is_empty()
    }
}

/// Finds and masks secrets: values from [`KnownSecrets`] exactly, everything else by
/// [`Rules`].
///
/// Time is linear in the length of the text: the keyword prefilter is one pass, and the
/// `regex` crate runs without backtracking. A call takes text of any length; for output
/// that comes in pieces use [`crate::StreamRedactor`].
#[derive(Debug)]
pub struct Redactor {
    // Both behind `Arc` so that [`Redactor::with_known`] makes a redactor with other
    // known values without compiling the rules again.
    rules: Arc<Rules>,
    known: Arc<KnownSecrets>,
    lang: Lang,
    known_id: Arc<str>,
}

/// A secret found before overlapping ones are merged.
struct Found {
    start: usize,
    end: usize,
    /// Lower names the merged span: known values first, then rules in file order.
    priority: usize,
}

impl Redactor {
    /// A redactor with the given rules, known values and label language.
    pub fn new(rules: Rules, known: KnownSecrets, lang: Lang) -> Self {
        Self {
            rules: Arc::new(rules),
            known: Arc::new(known),
            lang,
            known_id: Arc::from(KNOWN_SECRET),
        }
    }

    /// A redactor with the same rules and language as this one and `known` as its known
    /// values. Cheap: the compiled rules are shared, not built again.
    pub fn with_known(&self, known: Arc<KnownSecrets>) -> Self {
        Self {
            rules: Arc::clone(&self.rules),
            known,
            lang: self.lang,
            known_id: Arc::clone(&self.known_id),
        }
    }

    /// A redactor with the same known values and language as this one and no rules: only
    /// known values are masked.
    pub fn without_rules(&self) -> Self {
        Self {
            rules: Arc::new(Rules::empty()),
            known: Arc::clone(&self.known),
            lang: self.lang,
            known_id: Arc::clone(&self.known_id),
        }
    }

    /// The label language.
    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// Replaces the known values (for instance after the credential store changed).
    pub fn set_known(&mut self, known: KnownSecrets) {
        self.known = Arc::new(known);
    }

    /// Bytes a stream keeps back so that a known value cut by a chunk boundary is found.
    pub(crate) fn known_hold(&self) -> usize {
        self.known.hold()
    }

    /// The known values this redactor masks.
    pub fn known(&self) -> &KnownSecrets {
        &self.known
    }

    /// `text` with its secrets replaced by labels.
    pub fn redact(&self, text: &str) -> Redacted {
        let spans = self.find(text);
        Redacted {
            text: self.render(text, &spans),
            spans,
        }
    }

    /// Where the secrets of `text` are: sorted, overlaps merged.
    pub fn find(&self, text: &str) -> Vec<Span> {
        self.find_with(text, None, &[])
    }

    /// Masks an additional, operation-local set without copying or changing the owner's set.
    /// All matches are merged on the original text, including overlaps between the two sets.
    pub fn redact_with_known(&self, text: &str, extra: &KnownSecrets) -> String {
        self.render(text, &self.find_with(text, Some(extra), &[]))
    }

    pub(crate) fn find_confirmed(&self, text: &str, confirmed: &[Span]) -> Vec<Span> {
        self.find_with(text, None, confirmed)
    }

    fn find_with(&self, text: &str, extra: Option<&KnownSecrets>, confirmed: &[Span]) -> Vec<Span> {
        let mut found = Vec::new();
        for span in confirmed {
            let priority = self
                .rules
                .rules
                .iter()
                .position(|rule| Arc::ptr_eq(&rule.id, &span.rule))
                .map_or(0, |index| index + 1);
            found.push(Found {
                start: span.range.start,
                end: span.range.end,
                priority,
            });
        }
        let mut known = Vec::new();
        self.known.find(text, &mut known);
        if let Some(extra) = extra {
            extra.find(text, &mut known);
        }
        found.extend(known.into_iter().map(|(start, end)| Found {
            start,
            end,
            priority: 0,
        }));

        let wanted = self.rules.candidates(text);
        for (index, rule) in self.rules.rules.iter().enumerate() {
            if !wanted.get(index).copied().unwrap_or(true) {
                continue;
            }
            for caps in rule.regex.captures_iter(text) {
                let (Some(whole), Some(secret)) = (caps.get_group(0), caps.get_group(rule.group))
                else {
                    continue;
                };
                let value = &text[secret.start..secret.end];
                let whole = &text[whole.start..whole.end];
                if value.is_empty()
                    || entropy(value) < rule.entropy
                    || rule.allow.iter().any(|r| r.is_match(value))
                    || rule.allow_match.iter().any(|r| r.is_match(whole))
                    || self.rules.allow.iter().any(|r| r.is_match(value))
                {
                    continue;
                }
                found.push(Found {
                    start: secret.start,
                    end: secret.end,
                    priority: index + 1,
                });
            }
        }
        self.merge(found)
    }

    fn merge(&self, mut found: Vec<Found>) -> Vec<Span> {
        found.sort_unstable_by_key(|f| (f.start, f.priority));
        let mut merged: Vec<(usize, usize, usize)> = Vec::with_capacity(found.len());
        for f in found {
            match merged.last_mut() {
                Some(last) if f.start < last.1 => {
                    last.1 = last.1.max(f.end);
                    last.2 = last.2.min(f.priority);
                }
                _ => merged.push((f.start, f.end, f.priority)),
            }
        }
        merged
            .into_iter()
            .map(|(start, end, priority)| Span {
                range: start..end,
                rule: self.rule_id(priority),
            })
            .collect()
    }

    fn rule_id(&self, priority: usize) -> Arc<str> {
        priority
            .checked_sub(1)
            .and_then(|i| self.rules.rules.get(i))
            .map_or_else(|| Arc::clone(&self.known_id), |r| Arc::clone(&r.id))
    }

    /// `text` with `spans` (relative to `text`, sorted, apart) replaced by labels.
    pub(crate) fn render(&self, text: &str, spans: &[Span]) -> String {
        render_with(text, spans, self.lang)
    }
}

/// `text` with `spans` (relative to `text`, sorted, apart) replaced by labels in `lang`.
pub(crate) fn render_with(text: &str, spans: &[Span], lang: Lang) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for span in spans {
        out.push_str(text.get(at..span.range.start).unwrap_or_default());
        out.push_str(&lang.label(&span.rule));
        at = span.range.end;
    }
    out.push_str(text.get(at..).unwrap_or_default());
    out
}

/// Shannon entropy of the bytes of `value`, in bits per byte.
pub(crate) fn entropy(value: &str) -> f64 {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for &b in bytes {
        if let Some(c) = counts.get_mut(usize::from(b)) {
            *c += 1;
        }
    }
    let len = bytes.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = f64::from(c) / len;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entropy_of_one_repeated_byte_is_zero() {
        assert!(entropy("aaaaaaaa").abs() < f64::EPSILON);
    }

    #[test]
    fn entropy_of_eight_distinct_bytes_is_three() {
        assert!((entropy("abcdefgh") - 3.0).abs() < 1e-9);
    }

    #[test]
    fn label_holds_rule_id_only() {
        assert_eq!(Lang::En.label("github-token"), "‹secret: github-token›");
        assert_eq!(Lang::Ru.label("jwt"), "‹секрет: jwt›");
    }
}
