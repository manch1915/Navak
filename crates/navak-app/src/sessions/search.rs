//! Fuzzy search over session titles and project names, without any drawing.
//!
//! The sidebar searches in three steps, so the window's thread never scores
//! the whole list:
//!
//! 1. On the window's thread, [`Source`] copies what is searched (titles,
//!    project names, last activity) out of the list: a clone per session.
//! 2. On a background thread, [`Corpus::fold`] lower-cases it once and
//!    [`search`] scores every session against the [`Query`], checking its
//!    [`Ticket`] as it goes, so a newer keystroke stops an older search.
//! 3. Back on the window's thread, the result is applied only if its ticket
//!    is still the newest ([`Searches::is_current`]); [`highlights`] then
//!    finds the matched characters of the rows actually drawn.
//!
//! Folding is our own, one character for one character: lower case, and
//! «ё» as «е», which `nucleo` does not do. Keeping one character per
//! character lets matched positions point straight back into the original
//! title for highlighting.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use navak_core::model::Timestamp;
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::SessionKey;

/// How many sessions are scored between two looks at the ticket.
const CANCEL_CHECK_EVERY: usize = 256;

/// Folds one character: lower case when that is a single character, and
/// «ё» as «е». Anything else stays, so the folded text has exactly as many
/// characters as the original.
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

/// `text` folded for searching: lower case, «ё» as «е», one character per
/// character of `text`.
pub fn fold(text: &str) -> String {
    text.chars().map(fold_char).collect()
}

/// A folded text in the form the matcher reads.
#[derive(Clone, Debug)]
enum Folded {
    Ascii(Box<[u8]>),
    Unicode(Box<[char]>),
}

impl Folded {
    fn new(text: &str) -> Self {
        let folded = fold(text);
        if folded.is_ascii() {
            Self::Ascii(folded.into_bytes().into_boxed_slice())
        } else {
            Self::Unicode(folded.chars().collect())
        }
    }

    fn as_utf32(&self) -> Utf32Str<'_> {
        match self {
            Self::Ascii(bytes) => Utf32Str::Ascii(bytes),
            Self::Unicode(chars) => Utf32Str::Unicode(chars),
        }
    }
}

/// One session as copied out of the list.
#[derive(Clone, Debug)]
pub struct SourceEntry {
    /// The session's row key.
    pub key: SessionKey,
    /// Its title, as shown.
    pub title: String,
    /// Index of its project's name in [`Source::projects`], if known.
    pub project: Option<usize>,
    /// Its last activity: the tie-break between equal scores.
    pub activity: Timestamp,
}

/// What is searched, copied on the window's thread and folded elsewhere.
#[derive(Clone, Debug, Default)]
pub struct Source {
    /// One entry per session in the list (archived ones are not in it).
    pub entries: Vec<SourceEntry>,
    /// Project names, as shown.
    pub projects: Vec<String>,
}

#[derive(Debug)]
struct CorpusEntry {
    key: SessionKey,
    title: Folded,
    project: Option<usize>,
    activity: Timestamp,
}

/// The folded form of a [`Source`]: built once per change of the list and
/// shared by every search until the next change.
#[derive(Debug, Default)]
pub struct Corpus {
    entries: Vec<CorpusEntry>,
    projects: Vec<Folded>,
}

impl Corpus {
    /// Folds every title and project name once.
    pub fn fold(source: &Source) -> Self {
        Self {
            entries: source
                .entries
                .iter()
                .map(|entry| CorpusEntry {
                    key: entry.key,
                    title: Folded::new(&entry.title),
                    project: entry.project,
                    activity: entry.activity,
                })
                .collect(),
            projects: source
                .projects
                .iter()
                .map(|name| Folded::new(name))
                .collect(),
        }
    }

    /// How many sessions it holds.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it holds no sessions.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A parsed query: one fuzzy atom per word, every word must match.
#[derive(Clone, Debug)]
pub struct Query {
    atoms: Vec<Atom>,
}

impl Query {
    /// Parses `text`; `None` when it has no words. No word carries special
    /// syntax (`!`, `^`, `$`): titles hold such characters as plain text.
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

/// One session that matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The session's row key.
    pub key: SessionKey,
    /// Higher is better.
    pub score: u32,
    /// Its last activity.
    pub activity: Timestamp,
}

/// The score of one session: each word scores against the title and the
/// project name and takes the better one; a word that matches neither drops
/// the session.
fn score(
    corpus: &Corpus,
    entry: &CorpusEntry,
    query: &Query,
    matcher: &mut Matcher,
) -> Option<u32> {
    let project = entry
        .project
        .and_then(|index| corpus.projects.get(index))
        .map(Folded::as_utf32);
    let mut total = 0u32;
    for atom in &query.atoms {
        let in_title = atom.score(entry.title.as_utf32(), matcher);
        let in_project = project.and_then(|project| atom.score(project, matcher));
        total += u32::from(in_title.max(in_project)?);
    }
    Some(total)
}

/// Scores every session in `corpus`: best first, equal scores by newer
/// activity, then by key so the order is total. `None` when `ticket` was
/// cancelled on the way.
pub fn search(
    corpus: &Corpus,
    query: &Query,
    matcher: &mut Matcher,
    ticket: &Ticket,
) -> Option<Vec<Hit>> {
    let mut hits = Vec::new();
    for (index, entry) in corpus.entries.iter().enumerate() {
        if index % CANCEL_CHECK_EVERY == 0 && ticket.is_cancelled() {
            return None;
        }
        if let Some(score) = score(corpus, entry, query, matcher) {
            hits.push(Hit {
                key: entry.key,
                score,
                activity: entry.activity,
            });
        }
    }
    hits.sort_unstable_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(b.activity.cmp(&a.activity))
            .then(a.key.cmp(&b.key))
    });
    Some(hits)
}

thread_local! {
    /// `Matcher::new` allocates about 135 KB of scratch space; each thread
    /// keeps one instead of building one per search.
    static MATCHER: RefCell<Option<Matcher>> = const { RefCell::new(None) };
}

/// Runs `f` with this thread's matcher.
pub fn with_matcher<T>(f: impl FnOnce(&mut Matcher) -> T) -> T {
    MATCHER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let matcher = slot.get_or_insert_with(|| Matcher::new(Config::DEFAULT));
        f(matcher)
    })
}

/// What [`run`] hands back: the folded corpus, for the next search to
/// reuse, and the hits.
#[derive(Debug)]
pub struct Outcome {
    /// The corpus the search ran over.
    pub corpus: Arc<Corpus>,
    /// Every match, best first.
    pub hits: Vec<Hit>,
}

/// What a search runs over: a corpus folded earlier, or a fresh copy of the
/// list to fold first.
#[derive(Debug)]
pub enum Input {
    /// The corpus of an earlier search over the same list.
    Folded(Arc<Corpus>),
    /// The list changed since: fold this first.
    Source(Source),
}

/// One whole search, meant for a background thread: fold if needed, then
/// score. `None` when the ticket was cancelled.
pub fn run(input: Input, query: &Query, ticket: &Ticket) -> Option<Outcome> {
    let corpus = match input {
        Input::Folded(corpus) => corpus,
        Input::Source(source) => {
            if ticket.is_cancelled() {
                return None;
            }
            Arc::new(Corpus::fold(&source))
        }
    };
    let hits = with_matcher(|matcher| search(&corpus, query, matcher, ticket))?;
    Some(Outcome { corpus, hits })
}

/// The matched characters of one row, as byte ranges of the shown texts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Highlights {
    /// Ranges in the title.
    pub title: Vec<Range<usize>>,
    /// Ranges in the project name.
    pub project: Vec<Range<usize>>,
}

/// Which characters of `title` and `project` the query matched: each word
/// marks its characters in the field that scored it (the same choice as
/// [`search`]). Meant for the few rows on screen; slower than scoring.
pub fn highlights(query: &Query, title: &str, project: &str, matcher: &mut Matcher) -> Highlights {
    let folded_title = Folded::new(title);
    let folded_project = Folded::new(project);
    let mut in_title = Vec::new();
    let mut in_project = Vec::new();
    let mut scratch = Vec::new();
    for atom in &query.atoms {
        let title_score = atom.score(folded_title.as_utf32(), matcher);
        let project_score = atom.score(folded_project.as_utf32(), matcher);
        let (haystack, into) = match (title_score, project_score) {
            (Some(t), Some(p)) if p > t => (&folded_project, &mut in_project),
            (None, Some(_)) => (&folded_project, &mut in_project),
            (Some(_), _) => (&folded_title, &mut in_title),
            (None, None) => continue,
        };
        scratch.clear();
        if atom
            .indices(haystack.as_utf32(), matcher, &mut scratch)
            .is_some()
        {
            into.extend_from_slice(&scratch);
        }
    }
    Highlights {
        title: char_ranges(title, in_title),
        project: char_ranges(project, in_project),
    }
}

/// Turns character positions into merged byte ranges of `text`.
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

/// The next cursor position among `len` results after a step of `delta`:
/// stops at both ends, starts at the first result.
pub fn step_cursor(cursor: Option<usize>, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(cursor) = cursor else {
        return Some(if delta < 0 { len - 1 } else { 0 });
    };
    Some(cursor.saturating_add_signed(delta).min(len - 1))
}

/// Hands out [`Ticket`]s: only the newest one is current.
#[derive(Clone, Debug, Default)]
pub struct Searches {
    newest: Arc<AtomicU64>,
}

impl Searches {
    /// A ticket for a new search; every older ticket is cancelled.
    pub fn begin(&self) -> Ticket {
        let generation = self.newest.fetch_add(1, Ordering::AcqRel) + 1;
        Ticket {
            generation,
            newest: self.newest.clone(),
        }
    }

    /// Cancels every ticket handed out so far.
    pub fn cancel(&self) {
        self.newest.fetch_add(1, Ordering::AcqRel);
    }

    /// Whether `ticket` belongs to the newest search: only its result may
    /// be shown.
    pub fn is_current(&self, ticket: &Ticket) -> bool {
        Arc::ptr_eq(&self.newest, &ticket.newest) && !ticket.is_cancelled()
    }
}

/// One search's claim to be the newest; travels with the search to its
/// thread.
#[derive(Clone, Debug)]
pub struct Ticket {
    generation: u64,
    newest: Arc<AtomicU64>,
}

impl Ticket {
    /// Whether a newer search started (or searching stopped) since.
    pub fn is_cancelled(&self) -> bool {
        self.newest.load(Ordering::Acquire) != self.generation
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    const PROJECTS: [&str; 3] = ["navak", "лоция", "harbor-api"];

    fn source(titles: &[(&str, usize, Timestamp)]) -> Source {
        Source {
            entries: titles
                .iter()
                .enumerate()
                .map(|(index, (title, project, activity))| SourceEntry {
                    key: SessionKey(index as u32),
                    title: (*title).to_owned(),
                    project: Some(*project),
                    activity: *activity,
                })
                .collect(),
            projects: PROJECTS.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    /// The keys found for `query`, best first.
    fn found(source: &Source, query: &str) -> Vec<u32> {
        let corpus = Corpus::fold(source);
        let query = Query::parse(query).expect("a query with words");
        let ticket = Searches::default().begin();
        let hits = with_matcher(|matcher| search(&corpus, &query, matcher, &ticket))
            .expect("not cancelled");
        hits.iter().map(|hit| hit.key.0).collect()
    }

    fn sample() -> Source {
        source(&[
            ("Миграция на Postgres 17", 0, 10),
            ("Ёлка: проверка «ё» и й", 1, 20),
            ("Fix the flaky retry test on Windows", 2, 30),
            ("Ревью PR: очередь сообщений", 0, 40),
            ("Сборка релиза", 1, 50),
        ])
    }

    #[test]
    fn cyrillic_matches_in_any_case() {
        let list = sample();
        assert_eq!(found(&list, "миграция"), [0]);
        assert_eq!(found(&list, "МИГРАЦИЯ"), [0]);
        assert_eq!(found(&list, "МиГрАц"), [0]);
        assert_eq!(found(&list, "сборка"), [4]);
    }

    #[test]
    fn yo_and_ye_are_one_letter() {
        let list = sample();
        assert_eq!(found(&list, "елка"), [1]);
        assert_eq!(found(&list, "ёлка"), [1]);
        assert_eq!(found(&list, "ЁЛКА"), [1]);
        // And the other way round: «ё» typed, «е» in the title.
        assert!(found(&list, "сообщёний").contains(&3));
    }

    #[test]
    fn latin_matches_fuzzily_and_ignores_case() {
        let list = sample();
        assert_eq!(found(&list, "flaky"), [2]);
        assert_eq!(found(&list, "FLKY"), [2]);
        assert_eq!(found(&list, "postgres"), [0]);
    }

    #[test]
    fn every_word_of_the_query_must_match_somewhere() {
        let list = sample();
        // Both words in the title.
        assert_eq!(found(&list, "retry windows"), [2]);
        // One word in the title, one in the project name.
        assert_eq!(found(&list, "ревью navak"), [3]);
        assert_eq!(found(&list, "ревью лоция"), Vec::<u32>::new());
        // Word order does not matter.
        assert_eq!(found(&list, "windows retry"), [2]);
    }

    #[test]
    fn the_project_name_alone_finds_its_sessions() {
        let list = sample();
        let mut keys = found(&list, "лоция");
        keys.sort_unstable();
        assert_eq!(keys, [1, 4]);
    }

    #[test]
    fn better_matches_come_first_and_ties_go_to_newer_activity() {
        let list = source(&[
            ("тест контраста", 0, 100),
            ("т е с т", 0, 300),
            ("тест", 0, 200),
            ("тест", 0, 400),
        ]);
        let keys = found(&list, "тест");
        // The scattered match is last; the two exact titles tie and the
        // newer one wins.
        assert_eq!(keys.last(), Some(&1));
        assert_eq!(&keys[..2], [3, 2]);
    }

    #[test]
    fn a_query_without_words_is_no_query() {
        assert!(Query::parse("").is_none());
        assert!(Query::parse("   \t ").is_none());
        assert!(Query::parse(" a ").is_some());
    }

    #[test]
    fn highlights_point_into_the_original_title() {
        let query = Query::parse("ЕЛКА").expect("words");
        let marks = with_matcher(|m| highlights(&query, "Ёлка: проверка", "лоция", m));
        // «Ёлка» is four two-byte letters at the start.
        assert_eq!(marks.title, vec![0..8]);
        assert!(marks.project.is_empty());
        assert_eq!(&"Ёлка: проверка"[marks.title[0].clone()], "Ёлка");
    }

    #[test]
    fn highlights_go_to_the_field_that_matched() {
        let query = Query::parse("fix лоция").expect("words");
        let marks = with_matcher(|m| highlights(&query, "Fix the test", "лоция", m));
        assert_eq!(marks.title, vec![0..3]);
        assert_eq!(marks.project, vec![0.."лоция".len()]);
    }

    #[test]
    fn folding_keeps_one_character_per_character() {
        for text in ["Ёлка", "İstanbul", "ẞ", "Straße", "e\u{308}"] {
            assert_eq!(fold(text).chars().count(), text.chars().count(), "{text}");
        }
        assert_eq!(fold("ЁЛКА Ё"), "елка е");
    }

    #[test]
    fn the_cursor_stops_at_both_ends() {
        assert_eq!(step_cursor(None, 0, 1), None);
        assert_eq!(step_cursor(None, 3, 1), Some(0));
        assert_eq!(step_cursor(None, 3, -1), Some(2));
        assert_eq!(step_cursor(Some(0), 3, 1), Some(1));
        assert_eq!(step_cursor(Some(2), 3, 1), Some(2));
        assert_eq!(step_cursor(Some(0), 3, -1), Some(0));
        // A shorter result list pulls a far cursor back in.
        assert_eq!(step_cursor(Some(9), 3, 1), Some(2));
    }

    #[test]
    fn a_newer_search_cancels_the_older_one() {
        let searches = Searches::default();
        let first = searches.begin();
        assert!(searches.is_current(&first));
        let second = searches.begin();
        assert!(first.is_cancelled());
        assert!(!searches.is_current(&first));
        assert!(searches.is_current(&second));
        searches.cancel();
        assert!(!searches.is_current(&second));
        // A ticket of another panel is never current here.
        assert!(!Searches::default().is_current(&Searches::default().begin()));
    }

    #[test]
    fn a_cancelled_search_stops_and_returns_nothing() {
        let searches = Searches::default();
        let ticket = searches.begin();
        searches.begin();
        let query = Query::parse("тест").expect("words");
        assert!(run(Input::Source(sample()), &query, &ticket).is_none());
        let corpus = Arc::new(Corpus::fold(&sample()));
        assert!(run(Input::Folded(corpus), &query, &ticket).is_none());
    }

    /// Two searches race on real threads; the slow, older one finishes last
    /// and must not be taken. Bounded by a wall-clock timeout.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stale_result_is_not_applied() {
        let searches = Searches::default();
        let applied = Arc::new(std::sync::Mutex::new(Vec::<Vec<u32>>::new()));
        let big = Source {
            entries: (0..20_000)
                .map(|n| SourceEntry {
                    key: SessionKey(n),
                    title: format!("Сборка релиза номер {n}"),
                    project: Some(0),
                    activity: i64::from(n),
                })
                .collect(),
            projects: vec!["navak".to_owned()],
        };
        let small = sample();

        let older = searches.begin();
        let (release_older, wait_older) = tokio::sync::oneshot::channel::<()>();
        let slow = {
            let searches = searches.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                // Held back until the newer search has been applied.
                let _ = wait_older.await;
                let query = Query::parse("сборка").expect("words");
                let outcome = tokio::task::spawn_blocking(move || {
                    let corpus = Arc::new(Corpus::fold(&big));
                    let hits =
                        with_matcher(|m| search(&corpus, &query, m, &Searches::default().begin()));
                    (older, hits)
                })
                .await
                .expect("joined");
                let (older, hits) = outcome;
                if searches.is_current(&older)
                    && let Some(hits) = hits
                {
                    applied
                        .lock()
                        .expect("unpoisoned")
                        .push(hits.iter().map(|hit| hit.key.0).collect());
                }
            })
        };

        let newer = searches.begin();
        let query = Query::parse("сборка").expect("words");
        let outcome = tokio::task::spawn_blocking(move || {
            let outcome = run(Input::Source(small), &query, &newer);
            (newer, outcome)
        })
        .await
        .expect("joined");
        let (newer, outcome) = outcome;
        assert!(searches.is_current(&newer));
        if let Some(outcome) = outcome {
            applied
                .lock()
                .expect("unpoisoned")
                .push(outcome.hits.iter().map(|hit| hit.key.0).collect());
        }
        let _ = release_older.send(());
        tokio::time::timeout(Duration::from_secs(10), slow)
            .await
            .expect("the older search finished in time")
            .expect("joined");

        let applied = applied.lock().expect("unpoisoned");
        assert_eq!(*applied, vec![vec![4]], "only the newer result is shown");
    }

    /// Release-mode timing on 5 000 titles: `cargo test --release -p
    /// navak-app --lib sessions::search::tests::timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, run in release by hand"]
    fn timing() {
        const TITLES: [&str; 8] = [
            "Ревью PR #{n}: очередь сообщений",
            "Миграция на Postgres 17",
            "Карточки инструментов в ленте",
            "Fix the flaky retry test on Windows",
            "Очень длинное название сессии, которое не помещается в панель и должно обрезаться многоточием",
            "Ёлка: проверка «ё» и й в заголовке №{n}",
            "Refactor the summary pager to use cursors",
            "Отчёт по заказам за ноябрь",
        ];
        let source = Source {
            entries: (0..5_000u32)
                .map(|n| SourceEntry {
                    key: SessionKey(n),
                    title: TITLES[n as usize % TITLES.len()].replace("{n}", &n.to_string()),
                    project: Some(n as usize % PROJECTS.len()),
                    activity: i64::from(n),
                })
                .collect(),
            projects: PROJECTS.iter().map(|name| (*name).to_owned()).collect(),
        };
        let median = |mut samples: Vec<f64>| {
            samples.sort_by(f64::total_cmp);
            (samples[samples.len() / 2], samples[samples.len() - 1])
        };
        let mut fold_ms = Vec::new();
        for _ in 0..20 {
            let start = Instant::now();
            std::hint::black_box(Corpus::fold(&source));
            fold_ms.push(start.elapsed().as_secs_f64() * 1e3);
        }
        let corpus = Corpus::fold(&source);
        let ticket = Searches::default().begin();
        for typed in [
            "с",
            "сб",
            "сбо",
            "сбор",
            "сборк",
            "ёлка",
            "flaky retry",
            "ревью сообщ",
        ] {
            let query = Query::parse(typed).expect("words");
            let mut score_ms = Vec::new();
            let mut found = 0;
            for _ in 0..20 {
                let start = Instant::now();
                let hits = with_matcher(|m| search(&corpus, &query, m, &ticket));
                score_ms.push(start.elapsed().as_secs_f64() * 1e3);
                found = hits.map_or(0, |hits| hits.len());
            }
            let (median, worst) = median(score_ms);
            println!("score {typed:?}: found {found}, median {median:.3} ms, worst {worst:.3} ms");
        }
        let (median, worst) = median(fold_ms);
        println!("fold 5000: median {median:.3} ms, worst {worst:.3} ms");
    }
}
