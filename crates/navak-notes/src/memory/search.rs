//! Finding notes by words, without an index.

use std::cmp::Reverse;
use std::time::SystemTime;

use super::Note;

/// Characters of text shown around the first match.
const SNIPPET_CHARS: usize = 160;

/// One note found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Path from the notes folder, `/` between names.
    pub rel_path: String,
    /// The note's title.
    pub title: String,
    /// Higher is better; only the order matters.
    pub score: u32,
    /// A line of text around the first match in the body (empty if only the title or
    /// tags matched).
    pub snippet: String,
}

/// Finds notes for a query. [`SimpleSearch`] does it by scanning; the engine's full-text
/// index can implement the same trait and take its place.
pub trait NoteSearch {
    /// Up to `limit` notes for `query`, best first.
    fn search(&self, query: &str, limit: usize) -> Vec<Hit>;
}

struct Entry {
    rel_path: String,
    title: String,
    title_lc: String,
    tags_lc: String,
    body: String,
    body_lc: String,
    /// Byte offset in `body` for each byte offset in `body_lc` that starts a character.
    lc_to_body: Vec<(usize, usize)>,
    modified: Option<SystemTime>,
}

/// Search by scanning every note: each word of the query must occur in the title, the
/// tags or the text (as a substring, ignoring case); a whole-phrase match in the title
/// ranks first, then words in the title, tags and text; ties go to the newer note.
pub struct SimpleSearch {
    entries: Vec<Entry>,
}

impl SimpleSearch {
    /// Prepares the notes for searching.
    pub fn new(notes: &[Note]) -> Self {
        let entries = notes
            .iter()
            .map(|note| {
                let body = note.body().to_owned();
                let (body_lc, lc_to_body) = lower_with_map(&body);
                Entry {
                    rel_path: note.rel_path.clone(),
                    title: note.title.clone(),
                    title_lc: note.title.to_lowercase(),
                    tags_lc: note.tags.join(" ").to_lowercase(),
                    body,
                    body_lc,
                    lc_to_body,
                    modified: note.modified,
                }
            })
            .collect();
        Self { entries }
    }
}

/// Lowercases `text`, remembering where each lowercased character came from.
fn lower_with_map(text: &str) -> (String, Vec<(usize, usize)>) {
    let mut out = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        map.push((out.len(), i));
        out.extend(c.to_lowercase());
    }
    (out, map)
}

fn words(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

impl NoteSearch for SimpleSearch {
    fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let words = words(query);
        if words.is_empty() || limit == 0 {
            return Vec::new();
        }
        let phrase = query.trim().to_lowercase();
        let mut found: Vec<(&Entry, u32)> = self
            .entries
            .iter()
            .filter_map(|e| score(e, &words, &phrase).map(|s| (e, s)))
            .collect();
        found.sort_by(|(a, sa), (b, sb)| {
            (Reverse(sa), Reverse(a.modified), &a.rel_path).cmp(&(
                Reverse(sb),
                Reverse(b.modified),
                &b.rel_path,
            ))
        });
        found
            .into_iter()
            .take(limit)
            .map(|(e, score)| Hit {
                rel_path: e.rel_path.clone(),
                title: e.title.clone(),
                score,
                snippet: snippet(e, &words),
            })
            .collect()
    }
}

fn score(e: &Entry, words: &[String], phrase: &str) -> Option<u32> {
    let mut score = 0u32;
    for word in words {
        let in_title = e.title_lc.contains(word.as_str());
        let in_tags = e.tags_lc.contains(word.as_str());
        let in_body = e.body_lc.matches(word.as_str()).take(10).count() as u32;
        if !in_title && !in_tags && in_body == 0 {
            return None;
        }
        score += u32::from(in_title) * 10 + u32::from(in_tags) * 5 + in_body;
    }
    if e.title_lc == phrase {
        score += 100;
    } else if e.title_lc.contains(phrase) {
        score += 50;
    }
    Some(score)
}

fn snippet(e: &Entry, words: &[String]) -> String {
    let Some(lc_at) = words
        .iter()
        .filter_map(|w| e.body_lc.find(w.as_str()))
        .min()
    else {
        return String::new();
    };
    let at = match e.lc_to_body.binary_search_by_key(&lc_at, |&(lc, _)| lc) {
        Ok(i) => e.lc_to_body[i].1,
        Err(i) => e.lc_to_body.get(i.saturating_sub(1)).map_or(0, |&(_, b)| b),
    };
    let line_start = e.body[..at].rfind('\n').map_or(0, |i| i + 1);
    let before: Vec<(usize, char)> = e.body[line_start..at].char_indices().collect();
    let start = if before.len() > SNIPPET_CHARS / 3 {
        line_start + before[before.len() - SNIPPET_CHARS / 3].0
    } else {
        line_start
    };
    let text: String = e.body[start..]
        .chars()
        .take_while(|&c| c != '\n')
        .take(SNIPPET_CHARS)
        .collect();
    text.trim().to_owned()
}
