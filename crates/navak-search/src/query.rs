//! The owner's search string and filters, and how they become a tantivy query.
//!
//! The string has three kinds of items, all of which must match: plain words, a phrase in
//! double quotes, and a prefix ending in `*`. Nothing else is syntax: every other
//! character is text, so no input can produce a syntax error. An unclosed quote runs to
//! the end of the string.

use std::ops::Bound;

use tantivy::Term;
use tantivy::query::{
    AllQuery, BooleanQuery, EmptyQuery, Occur, PhrasePrefixQuery, PhraseQuery, Query as TQuery,
    RangeQuery, RegexQuery, TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption};

use crate::analyzer::{MAX_TERM_BYTES, Stemmers, Word, normalize, words};
use crate::schema::Fields;

/// Longest search string looked at, in characters; the rest is ignored.
pub const MAX_QUERY_CHARS: usize = 1024;
/// Most items (words, phrases, prefixes) of a search string that are used.
const MAX_ITEMS: usize = 32;
/// Most hits on one page.
pub const MAX_PAGE: usize = 100;
/// Shortest prefix, in characters, searched as a prefix; a shorter one is a word.
const MIN_PREFIX_CHARS: usize = 2;

/// A search: the owner's string, filters and the page wanted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// What the owner typed. Empty means every document that passes the filters.
    pub text: String,
    /// Only this project (exact match).
    pub project: Option<String>,
    /// Only this agent CLI (exact match).
    pub agent: Option<String>,
    /// Only events of this tool (exact match).
    pub tool: Option<String>,
    /// Only events at or after this time, Unix seconds.
    pub from: Option<i64>,
    /// Only events at or before this time, Unix seconds.
    pub to: Option<i64>,
    /// Hits to skip (page start).
    pub offset: usize,
    /// Hits on the page, 1 to [`MAX_PAGE`].
    pub limit: usize,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            text: String::new(),
            project: None,
            agent: None,
            tool: None,
            from: None,
            to: None,
            offset: 0,
            limit: 20,
        }
    }
}

impl Query {
    /// A search for `text` with no filters, first page.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// One item of the search string.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    Word(String),
    Phrase(String),
    Prefix(String),
}

fn parse(text: &str) -> Vec<Item> {
    let text: String = text.chars().take(MAX_QUERY_CHARS).collect();
    let mut items = Vec::new();
    let mut chunk = String::new();
    let mut phrase: Option<String> = None;
    let flush = |chunk: &mut String, items: &mut Vec<Item>| {
        if chunk.is_empty() {
            return;
        }
        let stars = chunk.trim_end_matches('*');
        if stars.len() < chunk.len() && !stars.is_empty() {
            items.push(Item::Prefix(stars.to_owned()));
        } else {
            items.push(Item::Word(std::mem::take(chunk)));
        }
        chunk.clear();
    };
    for c in text.chars() {
        if let Some(p) = phrase.as_mut() {
            if c == '"' {
                items.push(Item::Phrase(std::mem::take(p)));
                phrase = None;
            } else {
                p.push(c);
            }
        } else if c == '"' {
            flush(&mut chunk, &mut items);
            phrase = Some(String::new());
        } else if c.is_whitespace() {
            flush(&mut chunk, &mut items);
        } else {
            chunk.push(c);
        }
    }
    flush(&mut chunk, &mut items);
    if let Some(p) = phrase {
        items.push(Item::Phrase(p));
    }
    items.truncate(MAX_ITEMS);
    items
}

/// Builds tantivy queries for one field with the index analyzer.
pub(crate) struct Builder<'a> {
    fields: &'a Fields,
    stem: Stemmers,
}

impl<'a> Builder<'a> {
    pub(crate) fn new(fields: &'a Fields) -> Self {
        Self {
            fields,
            stem: Stemmers::new(),
        }
    }

    fn term(&self, s: &str) -> Option<Term> {
        self.stem
            .term(s)
            .map(|t| Term::from_field_text(self.fields.text, &t))
    }

    fn term_query(t: Term) -> Box<dyn TQuery> {
        Box::new(TermQuery::new(t, IndexRecordOption::WithFreqs))
    }

    /// Terms of `ws` as the index lays them out: parts of split words, one position each.
    fn sequence(&self, src: &str, ws: &[Word]) -> Vec<(usize, Option<Term>)> {
        let mut out = Vec::new();
        let mut at = 0;
        for w in ws {
            if w.parts.is_empty() {
                out.push((at, src.get(w.start..w.end).and_then(|s| self.term(s))));
                at += 1;
            } else {
                for &(a, b) in &w.parts {
                    out.push((at, src.get(a..b).and_then(|s| self.term(s))));
                    at += 1;
                }
            }
        }
        out
    }

    /// Terms in order; a term too long for the index makes the phrase unmatchable.
    fn phrase(seq: Vec<(usize, Option<Term>)>) -> Box<dyn TQuery> {
        let mut terms = Vec::with_capacity(seq.len());
        for (at, t) in seq {
            match t {
                Some(t) => terms.push((at, t)),
                None => return Box::new(EmptyQuery),
            }
        }
        let base = terms.first().map_or(0, |(at, _)| *at);
        match terms.len() {
            0 => Box::new(EmptyQuery),
            1 => {
                let (_, t) = terms.remove(0);
                Self::term_query(t)
            }
            _ => Box::new(PhraseQuery::new_with_offset(
                terms.into_iter().map(|(at, t)| (at - base, t)).collect(),
            )),
        }
    }

    /// One word: its whole form, or the run of its parts.
    fn word(&self, src: &str, w: &Word) -> Box<dyn TQuery> {
        let whole = src.get(w.start..w.end).and_then(|s| self.term(s));
        if w.parts.is_empty() {
            return whole.map_or_else(|| Box::new(EmptyQuery) as Box<dyn TQuery>, Self::term_query);
        }
        let parts = Self::phrase(self.sequence(src, std::slice::from_ref(w)));
        match whole {
            Some(t) => Box::new(BooleanQuery::new(vec![
                (Occur::Should, Self::term_query(t)),
                (Occur::Should, parts),
            ])),
            None => parts,
        }
    }

    fn text(&self, src: &str) -> Option<Box<dyn TQuery>> {
        let ws = words(src);
        match ws.as_slice() {
            [] => None,
            [w] => Some(self.word(src, w)),
            _ => Some(Self::phrase(self.sequence(src, &ws))),
        }
    }

    fn prefix(&self, src: &str) -> Option<Box<dyn TQuery>> {
        let ws = words(src);
        let last = ws.last()?;
        // The prefix is the last part of the last word, not stemmed.
        let (a, b) = last.parts.last().copied().unwrap_or((last.start, last.end));
        let tail = normalize(src.get(a..b)?);
        if tail.chars().count() < MIN_PREFIX_CHARS || tail.len() > MAX_TERM_BYTES {
            return self.text(src);
        }
        if ws.len() == 1 {
            let whole = normalize(src.get(last.start..last.end)?);
            if whole.len() > MAX_TERM_BYTES {
                return self.text(src);
            }
            let regex: Box<dyn TQuery> = match RegexQuery::from_pattern(
                &format!("{}.*", regex_escape(&whole)),
                self.fields.text,
            ) {
                Ok(q) => Box::new(q),
                Err(_) => Box::new(EmptyQuery),
            };
            // A stem can be shorter than the typed prefix (`ошибка*` → `ошибк`).
            let mut clauses = vec![(Occur::Should, regex)];
            if let Some(t) = self.term(&whole) {
                clauses.push((Occur::Should, Self::term_query(t)));
            }
            return Some(Box::new(BooleanQuery::new(clauses)));
        }
        let mut seq = self.sequence(src, &ws);
        seq.pop();
        let next = seq.last().map_or(0, |(at, _)| at + 1);
        let mut terms = Vec::with_capacity(seq.len() + 1);
        for (at, t) in seq {
            match t {
                Some(t) => terms.push((at, t)),
                None => return Some(Box::new(EmptyQuery)),
            }
        }
        terms.push((next, Term::from_field_text(self.fields.text, &tail)));
        Some(Box::new(PhrasePrefixQuery::new_with_offset(terms)))
    }

    fn exact(field: Field, value: &str) -> Box<dyn TQuery> {
        Box::new(TermQuery::new(
            Term::from_field_text(field, value),
            IndexRecordOption::Basic,
        ))
    }

    /// The whole search as one tantivy query.
    pub(crate) fn build(&self, q: &Query) -> Box<dyn TQuery> {
        let mut clauses: Vec<(Occur, Box<dyn TQuery>)> = Vec::new();
        let items = parse(&q.text);
        let had_items = !items.is_empty();
        for item in items {
            let sub = match &item {
                Item::Word(s) | Item::Phrase(s) => self.text(s),
                Item::Prefix(s) => self.prefix(s),
            };
            if let Some(sub) = sub {
                clauses.push((Occur::Must, sub));
            }
        }
        // Text with no searchable word in it (`***`, `:-)`) finds nothing rather than all.
        if had_items && clauses.is_empty() {
            return Box::new(EmptyQuery);
        }
        let f = self.fields;
        for (field, value) in [
            (f.project, &q.project),
            (f.agent, &q.agent),
            (f.tool, &q.tool),
        ] {
            if let Some(v) = value {
                clauses.push((Occur::Must, Self::exact(field, v)));
            }
        }
        if q.from.is_some() || q.to.is_some() {
            let bound = |v: Option<i64>| {
                v.map_or(Bound::Unbounded, |v| {
                    Bound::Included(Term::from_field_i64(f.time, v))
                })
            };
            clauses.push((
                Occur::Must,
                Box::new(RangeQuery::new(bound(q.from), bound(q.to))),
            ));
        }
        if clauses.is_empty() {
            return Box::new(AllQuery);
        }
        Box::new(BooleanQuery::new(clauses))
    }
}

/// Escapes regular-expression syntax; words hold only letters, digits and `_`, so this is
/// a guard rather than a need.
fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~\"<>@".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_words_phrases_and_prefixes() {
        assert_eq!(
            parse(r#"ошибка "не работает" конфиг* x"#),
            vec![
                Item::Word("ошибка".into()),
                Item::Phrase("не работает".into()),
                Item::Prefix("конфиг".into()),
                Item::Word("x".into()),
            ]
        );
    }

    #[test]
    fn odd_input_never_fails() {
        for s in [
            "\"",
            "***",
            "a\"b",
            "(()) : ^ ~ \\",
            "\"unclosed phrase",
            "* * *",
            "",
            "\u{0}",
        ] {
            let _ = parse(s);
        }
        assert_eq!(
            parse("\"unclosed phrase"),
            vec![Item::Phrase("unclosed phrase".into())]
        );
        assert_eq!(parse("***"), vec![Item::Word("***".into())]);
    }

    #[test]
    fn long_strings_are_cut() {
        let s = "word ".repeat(10_000);
        assert_eq!(parse(&s).len(), MAX_ITEMS);
    }
}
