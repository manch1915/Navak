//! Splitting text into searchable terms.
//!
//! A word is a run of letters, digits and `_`. Each word is lower-cased, `ё` becomes `е`,
//! and the word is stemmed: by the Russian stemmer when it holds a Cyrillic letter, by the
//! English one otherwise. A word written in `snake_case` or `CamelCase` is indexed twice:
//! whole (one term, so `parse_transcript_line` is one cheap term lookup) and as its parts
//! at consecutive positions (so `transcript` and `Manager` find it, and a phrase of parts
//! matches). Stop words are kept: `не` matters in «не работает».

use frostem::{Algorithm, Stemmer};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

/// Name the analyzer is registered under in the index.
pub(crate) const TOKENIZER: &str = "skiff_history";

/// Terms longer than this (in bytes, after lower-casing) are not indexed: long hashes and
/// base64 runs only bloat the dictionary.
pub(crate) const MAX_TERM_BYTES: usize = 64;

/// One word of a text: its byte range and the byte ranges of its parts. `parts` is empty
/// when the word does not split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Word {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) parts: Vec<(usize, usize)>,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The words of `text`, in order.
pub(crate) fn words(text: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        match (is_word_char(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                push_word(text, s, i, &mut out);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        push_word(text, s, text.len(), &mut out);
    }
    out
}

fn push_word(text: &str, start: usize, end: usize, out: &mut Vec<Word>) {
    let Some(raw) = text.get(start..end) else {
        return;
    };
    // `__init__` is the word `init`.
    let lead = raw.len() - raw.trim_start_matches('_').len();
    let trimmed = raw.trim_matches('_');
    if trimmed.is_empty() {
        return;
    }
    let start = start + lead;
    let end = start + trimmed.len();
    let mut parts = Vec::new();
    let mut seg_start = start;
    for (i, c) in trimmed.char_indices() {
        if c == '_' {
            camel_parts(text, seg_start, start + i, &mut parts);
            seg_start = start + i + 1;
        }
    }
    camel_parts(text, seg_start, end, &mut parts);
    if parts.len() <= 1 {
        parts.clear();
    }
    out.push(Word { start, end, parts });
}

/// Splits one `_`-free segment at case changes: `SessionManager` → `Session`, `Manager`;
/// `HTTPServer` → `HTTP`, `Server`; `Base64Decoder` → `Base64`, `Decoder`.
fn camel_parts(text: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
    let Some(seg) = text.get(start..end) else {
        return;
    };
    if seg.is_empty() {
        return;
    }
    let chars: Vec<(usize, char)> = seg.char_indices().collect();
    let mut from = 0;
    for k in 1..chars.len() {
        let prev = chars[k - 1].1;
        let cur = chars[k].1;
        let next = chars.get(k + 1).map(|&(_, c)| c);
        let split = cur.is_uppercase()
            && (prev.is_lowercase()
                || prev.is_numeric()
                || (prev.is_uppercase() && next.is_some_and(char::is_lowercase)));
        if split {
            let at = chars[k].0;
            out.push((start + from, start + at));
            from = at;
        }
    }
    out.push((start + from, end));
}

/// Lower case, `ё` as `е`.
pub(crate) fn normalize(s: &str) -> String {
    s.to_lowercase().replace('ё', "е")
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, '\u{0400}'..='\u{04FF}')
}

/// The two stemmers; built per token stream, as tantivy does with its own filter.
pub(crate) struct Stemmers {
    ru: Stemmer,
    en: Stemmer,
}

impl Stemmers {
    pub(crate) fn new() -> Self {
        Self {
            ru: Stemmer::new(Algorithm::Russian),
            en: Stemmer::new(Algorithm::English),
        }
    }

    /// The indexed term for a piece of text, or `None` when it is too long to index.
    pub(crate) fn term(&self, raw: &str) -> Option<String> {
        let norm = normalize(raw);
        if norm.len() > MAX_TERM_BYTES {
            return None;
        }
        let stemmer = if norm.chars().any(is_cyrillic) {
            &self.ru
        } else {
            &self.en
        };
        Some(stemmer.stem(&norm).into_owned())
    }
}

/// The index analyzer: see the module documentation.
#[derive(Debug, Clone, Default)]
pub(crate) struct HistoryTokenizer;

/// Tokens of one text, computed up front.
pub(crate) struct HistoryTokenStream {
    tokens: Vec<Token>,
    next: usize,
    current: Token,
}

impl Tokenizer for HistoryTokenizer {
    type TokenStream<'a> = HistoryTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> HistoryTokenStream {
        HistoryTokenStream {
            tokens: tokens(text),
            next: 0,
            current: Token::default(),
        }
    }
}

impl TokenStream for HistoryTokenStream {
    fn advance(&mut self) -> bool {
        match self.tokens.get_mut(self.next) {
            Some(t) => {
                self.current = std::mem::take(t);
                self.next += 1;
                true
            }
            None => false,
        }
    }

    fn token(&self) -> &Token {
        &self.current
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.current
    }
}

/// All tokens of `text` with positions: a split word takes as many positions as it has
/// parts, its whole form sits at the first of them.
pub(crate) fn tokens(text: &str) -> Vec<Token> {
    let stem = Stemmers::new();
    let mut out = Vec::new();
    let mut position = 0usize;
    let mut push = |from: usize, to: usize, position: usize, len: usize| {
        if let Some(term) = text.get(from..to).and_then(|s| stem.term(s)) {
            out.push(Token {
                offset_from: from,
                offset_to: to,
                position,
                text: term,
                position_length: len,
            });
        }
    };
    for w in words(text) {
        if w.parts.is_empty() {
            push(w.start, w.end, position, 1);
            position += 1;
        } else {
            push(w.start, w.end, position, w.parts.len());
            for (i, &(a, b)) in w.parts.iter().enumerate() {
                push(a, b, position + i, 1);
            }
            position += w.parts.len();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str) -> Vec<(usize, String)> {
        tokens(s)
            .into_iter()
            .map(|t| (t.position, t.text))
            .collect()
    }

    #[test]
    fn snake_and_camel_keep_the_whole_word() {
        let t = texts("parse_transcript_line SessionManager");
        let words: Vec<&str> = t.iter().map(|(_, s)| s.as_str()).collect();
        assert!(words.contains(&"transcript"), "{t:?}");
        assert!(words.contains(&"manag"), "{t:?}");
        assert!(words.contains(&"sessionmanag"), "{t:?}");
        assert!(
            words.iter().any(|w| w.starts_with("parse_transcript_lin")),
            "{t:?}"
        );
        // whole and first part share the position; the next word follows the parts
        assert_eq!(t[0].0, 0);
        assert_eq!(t[1].0, 0);
        assert_eq!(t.last().map(|x| x.0), Some(4));
    }

    #[test]
    fn camel_splits_acronyms_and_digits() {
        let parts = |s: &str| -> Vec<String> {
            let w = &words(s)[0];
            w.parts.iter().map(|&(a, b)| s[a..b].to_owned()).collect()
        };
        assert_eq!(parts("HTTPServer"), ["HTTP", "Server"]);
        assert_eq!(parts("Base64Decoder"), ["Base64", "Decoder"]);
        assert!(parts("plain").is_empty());
        assert!(parts("__init__").is_empty());
    }

    #[test]
    fn russian_forms_share_a_stem_and_yo_is_e() {
        let s = Stemmers::new();
        assert_eq!(s.term("ошибкой"), s.term("ошибка"));
        assert_eq!(s.term("решён"), s.term("решен"));
        assert_eq!(s.term("errors"), s.term("error"));
    }

    #[test]
    fn long_runs_are_dropped_but_keep_their_position() {
        let long = "a".repeat(100);
        let t = texts(&format!("x {long} y"));
        assert_eq!(t, vec![(0, "x".to_owned()), (2, "y".to_owned())]);
    }
}
