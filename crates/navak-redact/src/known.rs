//! Exact secret values the caller knows (from the Windows credential store, provider
//! keys, MCP secrets), found in every form they take in text.

use std::fmt;
use std::ops::Range;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use zeroize::Zeroizing;

use crate::forms::{self, Form, Kind, WIDEN_LEFT, WIDEN_RIGHT};
use crate::redactor::{KNOWN_SECRET, Lang, Redacted, Span};

/// Values shorter than this are not masked: a two-letter value would mask every
/// occurrence of those letters in the text.
pub const MIN_KNOWN_LEN: usize = 6;

/// Secret values to mask wherever they occur, with no expression involved.
///
/// Each value is looked for as it is and in the forms it takes inside other text: as
/// the inside of a JSON string (with and without `\/` and `\uXXXX` escapes, and escaped
/// twice), URL-encoded (`%2B` and `%2b`, with `+` for a space), in base64 (standard and
/// URL-safe alphabets, at each of the three byte positions, with or without `=`
/// padding) and in hex (both cases). All forms of all values are found in one pass.
///
/// The stored values and stored forms are wiped from memory when the set is dropped and
/// never show in [`fmt::Debug`] output, which prints how many there are. Copies freed
/// without wiping: the search automaton's own copy of the forms (when the set is
/// dropped), and, while the forms are made, a JSON or URL encoding that came out equal
/// to the value itself and the smaller buffer a JSON encoding outgrows as it is written.
#[derive(Default)]
pub struct KnownSecrets {
    values: Vec<Zeroizing<String>>,
    forms: Vec<Form>,
    matcher: Option<AhoCorasick>,
    /// Long patterns are matched directly, without constructing a trie of their prefixes.
    compiled: usize,
    ignored: usize,
    /// Longest form, in bytes.
    longest: usize,
    /// Whether any form is widened after it is found.
    widened: bool,
}

impl KnownSecrets {
    /// No known values.
    pub fn new() -> Self {
        Self::default()
    }

    /// The given values. Empty values, values shorter than [`MIN_KNOWN_LEN`] bytes and
    /// repeats are left out; [`KnownSecrets::ignored`] counts the short ones.
    pub fn from_values<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut kept: Vec<Zeroizing<String>> = Vec::new();
        let mut ignored = 0;
        for value in values {
            let value = Zeroizing::new(value.into());
            if value.is_empty() {
                continue;
            }
            if value.len() < MIN_KNOWN_LEN {
                ignored += 1;
                continue;
            }
            if !kept.contains(&value) {
                kept.push(value);
            }
        }
        Self::build(kept, ignored)
    }

    /// This set with `more` values added (for instance a value the gateway has just
    /// learned).
    pub fn extended<I, S>(&self, more: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut next = Self::from_values(
            self.values
                .iter()
                .map(|v| v.as_str().to_owned())
                .chain(more.into_iter().map(Into::into)),
        );
        next.ignored += self.ignored;
        next
    }

    /// The union for a single masking job spanning several revisions. The caller
    /// can release every snapshot once the already masked documents are durable.
    pub fn union<'a>(sets: impl IntoIterator<Item = &'a Self>) -> Self {
        Self::from_values(sets.into_iter().flat_map(Self::values))
    }

    fn build(values: Vec<Zeroizing<String>>, ignored: usize) -> Self {
        let mut all: Vec<Form> = values.iter().flat_map(|v| forms::forms(v)).collect();
        // One pattern per string; an exact form wins over a base64 one with the same text
        // so that nothing is widened that need not be.
        all.sort_by(|a, b| a.text.cmp(&b.text).then(a.kind.cmp(&b.kind)));
        all.dedup_by(|later, first| later.text == first.text);
        // Building the failure links of long repetitive credentials can take quadratic
        // time. Keep ordinary forms in the automaton and use direct substring search
        // for long ones. Every form is still available for streaming and fingerprints.
        const MAX_COMPILED_FORM: usize = 4096;
        all.sort_by_key(|form| form.text.len() > MAX_COMPILED_FORM);
        let compiled = all.partition_point(|form| form.text.len() <= MAX_COMPILED_FORM);
        let matcher = if compiled == 0 {
            None
        } else {
            // Leftmost-longest: of two forms where one holds the other, the longer wins.
            AhoCorasickBuilder::new()
                .match_kind(MatchKind::LeftmostLongest)
                .build(all[..compiled].iter().map(|f| f.text.as_bytes()))
                .ok()
        };
        let compiled = if matcher.is_some() { compiled } else { 0 };
        let longest = all.iter().map(|f| f.text.len()).max().unwrap_or(0);
        let widened = all.iter().any(|f| f.kind != Kind::Exact);
        Self {
            values,
            forms: all,
            matcher,
            compiled,
            ignored,
            longest,
            widened,
        }
    }

    /// How many values are masked.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether no value is masked.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// How many values were too short to mask.
    pub fn ignored(&self) -> usize {
        self.ignored
    }

    /// How many strings are looked for: every form of every value, repeats removed.
    pub fn patterns(&self) -> usize {
        self.forms.len()
    }

    /// Bytes a stream has to keep back so that a value cut by a chunk boundary is still
    /// found whole: the longest form minus one, plus the base64 characters a match may
    /// be widened by on each side. Zero when the set is empty.
    pub fn hold(&self) -> usize {
        if self.longest == 0 {
            return 0;
        }
        let widen = if self.widened {
            WIDEN_LEFT + WIDEN_RIGHT
        } else {
            0
        };
        self.longest - 1 + widen
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &str> {
        self.values.iter().map(|value| value.as_str())
    }

    /// Whether text contains any known value in one of its recognized forms.
    pub fn matches(&self, text: &str) -> bool {
        self.matcher
            .as_ref()
            .is_some_and(|matcher| matcher.is_match(text))
            || self.forms[self.compiled..]
                .iter()
                .any(|form| text.contains(form.text.as_str()))
    }

    pub(crate) fn forms(&self) -> &[Form] {
        &self.forms
    }

    /// Byte ranges of the known values in `text`, widened, in the order found. Ranges
    /// may touch or overlap; [`KnownSecrets::find_ranges`] merges them.
    pub(crate) fn find(&self, text: &str, out: &mut Vec<(usize, usize)>) {
        let bytes = text.as_bytes();
        if let Some(matcher) = &self.matcher {
            for hit in matcher.find_iter(bytes) {
                let kind = self.forms[hit.pattern().as_usize()].kind;
                out.push(kind.widen(bytes, hit.start(), hit.end()));
            }
        }
        for form in &self.forms[self.compiled..] {
            out.extend(
                text.match_indices(form.text.as_str())
                    .map(|(start, hit)| form.kind.widen(bytes, start, start + hit.len())),
            );
        }
    }

    /// Byte ranges of the known values in `text`: sorted, overlaps merged.
    pub fn find_ranges(&self, text: &str) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        self.find(text, &mut found);
        merge(found)
    }

    /// Earliest possible start of a form cut at the end of a stored prefix, including
    /// the adjacent base64 character that carries bits of that value.
    pub fn incomplete_suffix(&self, text: &str) -> Option<usize> {
        let input = text.as_bytes();
        let mut first = input.len();
        for form in &self.forms {
            let pattern = form.text.as_bytes();
            let lower = input.len().saturating_sub(pattern.len().saturating_sub(1));
            let upper = first.saturating_add(WIDEN_LEFT).min(input.len());
            for pos in lower..upper {
                if input[pos] == pattern[0] && pattern.starts_with(&input[pos..]) {
                    first = first.min(form.kind.widen(input, pos, input.len()).0);
                    break;
                }
            }
        }
        (first < input.len()).then_some(first)
    }

    /// `text` with every known value replaced by the [`KNOWN_SECRET`] label. Rules are
    /// not run; for both use [`crate::Redactor`].
    pub fn redact(&self, text: &str, lang: Lang) -> Redacted {
        self.redact_with_cut(text, lang, None)
    }

    /// Masks complete matches and the part of a known form cut by the end of `text`.
    pub fn redact_prefix(&self, text: &str, lang: Lang) -> Redacted {
        self.redact_with_cut(text, lang, self.incomplete_suffix(text))
    }

    fn redact_with_cut(&self, text: &str, lang: Lang, cut: Option<usize>) -> Redacted {
        let mut found = Vec::new();
        self.find(text, &mut found);
        if let Some(start) = cut.filter(|s| *s < text.len() && text.is_char_boundary(*s)) {
            found.push((start, text.len()));
        }
        let rule: std::sync::Arc<str> = std::sync::Arc::from(KNOWN_SECRET);
        let spans: Vec<Span> = merge(found)
            .into_iter()
            .map(|range| Span {
                range,
                rule: std::sync::Arc::clone(&rule),
            })
            .collect();
        Redacted {
            text: crate::redactor::render_with(text, &spans, lang),
            spans,
        }
    }
}

/// `found` sorted with overlapping ranges merged.
pub(crate) fn merge(mut found: Vec<(usize, usize)>) -> Vec<Range<usize>> {
    found.sort_unstable();
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(found.len());
    for (start, end) in found {
        match merged.last_mut() {
            Some(last) if start < last.end => last.end = last.end.max(end),
            _ => merged.push(start..end),
        }
    }
    merged
}

impl fmt::Debug for KnownSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KnownSecrets")
            .field("count", &self.values.len())
            .field("ignored", &self.ignored)
            .finish_non_exhaustive()
    }
}
