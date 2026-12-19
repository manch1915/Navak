//! Fuzzy matching for the `/` and `@` menus: one atom per word of the
//! query, every word must match, «ё» is «е» and case does not count.
//!
//! The folding is the session search's ([`crate::sessions::search::fold`]),
//! one character per character, so matched positions point straight back
//! into the shown text. Paths score with `nucleo`'s path bonuses (a match
//! after `/` or at the start of a name is worth more).

use std::cell::RefCell;
use std::ops::Range;

use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::sessions::search::fold;

/// One character folded as [`fold`] folds it.
fn fold_char(c: char) -> char {
    match c {
        'ё' | 'Ё' => 'е',
        _ => {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(single), None) => single,
                _ => c,
            }
        }
    }
}

/// A parsed query of a menu.
#[derive(Clone, Debug)]
pub struct Needle {
    atoms: Vec<Atom>,
}

impl Needle {
    /// Parses `text`; `None` when it has no words (everything matches).
    pub fn parse(text: &str) -> Option<Self> {
        let atoms: Vec<Atom> = fold(text)
            .split_whitespace()
            .map(|word| {
                Atom::new(
                    word,
                    CaseMatching::Ignore,
                    Normalization::Smart,
                    AtomKind::Fuzzy,
                    false,
                )
            })
            .collect();
        (!atoms.is_empty()).then_some(Self { atoms })
    }
}

/// Which matcher scores: plain words or paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Command and skill names.
    Words,
    /// Paths with `/` between their parts.
    Paths,
}

thread_local! {
    /// One matcher of each kind per thread: `Matcher::new` allocates about
    /// 135 KB of scratch space.
    static MATCHERS: RefCell<[Option<Matcher>; 2]> = const { RefCell::new([None, None]) };
}

/// Runs `f` with this thread's matcher of `kind`.
pub fn with_matcher<T>(kind: Kind, f: impl FnOnce(&mut Matcher) -> T) -> T {
    MATCHERS.with(|cell| {
        let mut slots = cell.borrow_mut();
        let (slot, config) = match kind {
            Kind::Words => (&mut slots[0], Config::DEFAULT),
            Kind::Paths => (&mut slots[1], Config::DEFAULT.match_paths()),
        };
        f(slot.get_or_insert_with(|| Matcher::new(config)))
    })
}

/// Scratch space for scoring many texts without allocating per text.
#[derive(Debug, Default)]
pub struct Scratch {
    chars: Vec<char>,
    indices: Vec<u32>,
}

impl Scratch {
    /// `text` as the matcher reads it: ASCII as it is (case is ignored by
    /// the atoms), anything else folded into this scratch space.
    fn haystack<'a>(&'a mut self, text: &'a str) -> Utf32Str<'a> {
        if text.is_ascii() {
            return Utf32Str::Ascii(text.as_bytes());
        }
        self.chars.clear();
        // Folded straight into the scratch space: no string per text.
        self.chars.extend(text.chars().map(fold_char));
        Utf32Str::Unicode(&self.chars)
    }
}

/// The score of `text` against `needle` (higher is better), or `None` when
/// a word does not match. No needle matches everything with score 0.
pub fn score(
    needle: Option<&Needle>,
    text: &str,
    matcher: &mut Matcher,
    scratch: &mut Scratch,
) -> Option<u32> {
    let Some(needle) = needle else {
        return Some(0);
    };
    let haystack = scratch.haystack(text);
    let mut total = 0u32;
    for atom in &needle.atoms {
        total += u32::from(atom.score(haystack, matcher)?);
    }
    Some(total)
}

/// The byte ranges of `text` the needle's words matched, joined where they
/// touch; empty without a needle or a match.
pub fn highlights(
    needle: Option<&Needle>,
    text: &str,
    matcher: &mut Matcher,
    scratch: &mut Scratch,
) -> Vec<Range<usize>> {
    let Some(needle) = needle else {
        return Vec::new();
    };
    let mut positions = Vec::new();
    for atom in &needle.atoms {
        let mut indices = std::mem::take(&mut scratch.indices);
        indices.clear();
        let haystack = scratch.haystack(text);
        if atom.indices(haystack, matcher, &mut indices).is_some() {
            positions.extend_from_slice(&indices);
        }
        scratch.indices = indices;
    }
    char_ranges(text, positions)
}

/// Character positions of `text` as joined byte ranges.
fn char_ranges(text: &str, mut positions: Vec<u32>) -> Vec<Range<usize>> {
    positions.sort_unstable();
    positions.dedup();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut wanted = positions.into_iter().peekable();
    for (index, (start, c)) in text.char_indices().enumerate() {
        let Some(&next) = wanted.peek() else {
            break;
        };
        if next as usize != index {
            continue;
        }
        wanted.next();
        let end = start + c.len_utf8();
        match ranges.last_mut() {
            Some(last) if last.end == start => last.end = end,
            _ => ranges.push(start..end),
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scored(kind: Kind, query: &str, text: &str) -> Option<u32> {
        let needle = Needle::parse(query);
        with_matcher(kind, |matcher| {
            score(needle.as_ref(), text, matcher, &mut Scratch::default())
        })
    }

    #[test]
    fn yo_is_ye_and_case_does_not_count() {
        assert!(scored(Kind::Words, "елка", "Ёлка-проверка").is_some());
        assert!(scored(Kind::Words, "ЁЛКА", "елка").is_some());
        assert!(scored(Kind::Words, "Deep", "deep-research").is_some());
        assert!(scored(Kind::Words, "дрв", "дерево").is_some());
        assert_eq!(scored(Kind::Words, "xyz", "deep-research"), None);
        assert_eq!(scored(Kind::Words, "", "anything"), Some(0));
    }

    #[test]
    fn folding_into_scratch_matches_the_session_search() {
        for text in [
            "Ёлка",
            "ÄÖÜ straße",
            "İstanbul",
            "日本語",
            "Отчёт за НОЯБРЬ",
        ] {
            let ours: String = text.chars().map(fold_char).collect();
            assert_eq!(ours, fold(text), "{text}");
        }
    }

    #[test]
    fn every_word_must_match() {
        assert!(scored(Kind::Paths, "src main", "crates/app/src/main.rs").is_some());
        assert_eq!(
            scored(Kind::Paths, "src tests", "crates/app/src/main.rs"),
            None
        );
    }

    #[test]
    fn a_match_at_a_name_scores_above_one_inside_a_folder_name() {
        let name = scored(Kind::Paths, "main", "src/main.rs");
        let inside = scored(Kind::Paths, "main", "domains/x.rs");
        assert!(name > inside, "{name:?} vs {inside:?}");
    }

    #[test]
    fn highlights_point_into_the_shown_text() {
        let needle = Needle::parse("елк");
        let ranges = with_matcher(Kind::Words, |matcher| {
            highlights(needle.as_ref(), "Ёлка", matcher, &mut Scratch::default())
        });
        assert_eq!(ranges, vec![0.."Ёлк".len()]);
    }
}
