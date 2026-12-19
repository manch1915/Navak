//! Opening the index folder, writing sessions and searching.

use std::fs;
use std::ops::Range;
use std::path::Path;

mod remask;
pub use remask::RemaskStats;
use tantivy::collector::{Count, TopDocs};
use tantivy::schema::Value;
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::TextAnalyzer;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

use crate::analyzer::{HistoryTokenizer, TOKENIZER};
use crate::document::{PreparedSession, Role};
use crate::error::{Result, SearchError};
use crate::query::{Builder, MAX_PAGE, Query};
use crate::schema::{self, Fields, SCHEMA_VERSION, VERSION_FILE};

/// Characters of text around the matches shown in an excerpt.
const EXCERPT_CHARS: usize = 200;

/// Smallest arena tantivy accepts per indexing thread.
const MIN_BUDGET_PER_THREAD: usize = 15_000_000;
/// Most indexing threads tantivy runs.
const MAX_THREADS: usize = 8;

/// How much the writer may hold in memory before it flushes a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriterOptions {
    /// Total arena budget in bytes, shared by the threads. Raised to tantivy's minimum of
    /// 15 MB per thread when lower.
    pub memory_budget: usize,
    /// Indexing threads, 1 to 8.
    pub threads: usize,
}

impl WriterOptions {
    /// Default arena: 50 MB, one thread (see `docs/DECISIONS.md`).
    pub const DEFAULT_BUDGET: usize = 50_000_000;
}

impl Default for WriterOptions {
    fn default() -> Self {
        Self {
            memory_budget: Self::DEFAULT_BUDGET,
            threads: 1,
        }
    }
}

/// A search index in a folder of its own.
///
/// Opening it is cheap; searching reloads the reader first, so documents committed by a
/// writer (in this process or another) are seen by the next search.
pub struct SearchIndex {
    index: Index,
    reader: IndexReader,
    fields: Fields,
}

impl std::fmt::Debug for SearchIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchIndex").finish_non_exhaustive()
    }
}

impl SearchIndex {
    /// Opens the index in `dir`, creating the folder and an empty index when the folder is
    /// missing or empty.
    ///
    /// Refuses, without touching anything: a folder with other files in it
    /// ([`SearchError::Foreign`]), an index of another schema version
    /// ([`SearchError::SchemaVersion`]) and damaged index files ([`SearchError::Corrupt`]).
    /// The last two are fixed by deleting the folder and indexing again.
    pub fn open_or_create(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let (expected, fields) = schema::build();
        let index = match schema::read_version(dir)? {
            Some(found) if found != SCHEMA_VERSION => {
                return Err(SearchError::SchemaVersion {
                    found,
                    expected: SCHEMA_VERSION,
                });
            }
            Some(_) if dir.join("meta.json").is_file() => {
                let index = Index::open_in_dir(dir)?;
                if index.schema() != expected {
                    return Err(SearchError::Corrupt);
                }
                index
            }
            Some(_) => {
                // Version written, index not yet: a creation that stopped half way.
                if has_entries_besides(dir, VERSION_FILE)? {
                    return Err(SearchError::Corrupt);
                }
                Index::create_in_dir(dir, expected)?
            }
            None => {
                if has_entries_besides(dir, "")? {
                    return Err(SearchError::Foreign);
                }
                // Version first: a crash before the index is written leaves a folder the
                // next open finishes, not one it mistakes for someone else's.
                schema::write_version(dir)?;
                Index::create_in_dir(dir, expected)?
            }
        };
        index
            .tokenizers()
            .register(TOKENIZER, TextAnalyzer::builder(HistoryTokenizer).build());
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            index,
            reader,
            fields,
        })
    }

    /// Takes the index's writer lock. Only one writer exists per index at a time, across
    /// processes: a second one gets [`SearchError::Locked`].
    pub fn writer(&self, options: WriterOptions) -> Result<HistoryWriter> {
        let threads = options.threads.clamp(1, MAX_THREADS);
        let budget = options.memory_budget.max(MIN_BUDGET_PER_THREAD * threads);
        let writer = self.index.writer_with_num_threads(threads, budget)?;
        Ok(HistoryWriter {
            writer,
            fields: self.fields,
        })
    }

    /// The stamp of the last commit in the folder. A caller that keeps its own record of
    /// what is indexed stores the stamp of the commit the record matches, and treats a
    /// different stamp here as "the record and the index disagree".
    pub fn committed_opstamp(&self) -> Result<u64> {
        Ok(self.index.load_metas()?.opstamp)
    }

    /// Documents in the last committed state of the index.
    pub fn num_docs(&self) -> Result<u64> {
        self.reader.reload()?;
        Ok(self.reader.searcher().num_docs())
    }

    /// Runs a search and returns one page of hits, best first.
    pub fn search(&self, q: &Query) -> Result<SearchPage> {
        self.search_hiding(q, &|_| Vec::new(), "")
    }

    /// As [`SearchIndex::search`], with the byte ranges `hide` names in a document's text
    /// replaced by `label` in its excerpt. `hide` sees the whole stored text, so a range
    /// the excerpt's edge falls inside is replaced whole: the excerpt is widened to hold
    /// it, and never shows a piece of it. An excerpt with anything replaced carries no
    /// highlights (they point into the text as it was).
    ///
    /// For values that became secret after their text was indexed.
    pub fn search_hiding(
        &self,
        q: &Query,
        hide: &dyn Fn(&str) -> Vec<Range<usize>>,
        label: &str,
    ) -> Result<SearchPage> {
        self.reader.reload()?;
        let searcher = self.reader.searcher();
        let query = Builder::new(&self.fields).build(q);
        let limit = q.limit.clamp(1, MAX_PAGE);
        let top = TopDocs::with_limit(limit)
            .and_offset(q.offset)
            .order_by_score();
        let (top, total) = searcher.search(&*query, &(top, Count))?;
        let mut excerpts = SnippetGenerator::create(&searcher, &*query, self.fields.text)?;
        excerpts.set_max_num_chars(EXCERPT_CHARS);
        let f = &self.fields;
        let mut hits = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let text = |field| {
                doc.get_first(field)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            let snippet = excerpts.snippet_from_doc(&doc);
            let full = text(f.text);
            let hidden = hide(&full);
            let excerpt = if !hidden.is_empty() {
                Excerpt::hiding(&full, snippet.fragment(), &hidden, label)
            } else if snippet.fragment().is_empty() {
                Excerpt::head(&full)
            } else {
                Excerpt {
                    text: snippet.fragment().to_owned(),
                    highlights: snippet.highlighted().to_vec(),
                }
            };
            let tool = text(f.tool);
            hits.push(Hit {
                session: text(f.session),
                agent: text(f.agent),
                project: text(f.project),
                role: Role::parse(&text(f.role)).unwrap_or(Role::Assistant),
                tool: (!tool.is_empty()).then_some(tool),
                position: doc
                    .get_first(f.position)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                time: doc.get_first(f.time).and_then(|v| v.as_i64()).unwrap_or(0),
                score,
                excerpt,
            });
        }
        Ok(SearchPage { total, hits })
    }
}

fn has_entries_besides(dir: &Path, allowed: &str) -> Result<bool> {
    for e in fs::read_dir(dir)? {
        if e?.file_name() != allowed {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Writes sessions into the index. Changes become visible to searches after
/// [`HistoryWriter::commit`]; a commit costs tens of milliseconds, so batch them.
pub struct HistoryWriter {
    writer: IndexWriter,
    fields: Fields,
}

impl std::fmt::Debug for HistoryWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryWriter").finish_non_exhaustive()
    }
}

impl HistoryWriter {
    /// Replaces every document of the session with `session`'s documents: indexing the
    /// same session twice leaves one copy.
    pub fn replace_session(&mut self, session: &PreparedSession) -> Result<()> {
        self.delete_session(&session.meta().session);
        self.append_session(session)
    }

    /// Adds `session`'s documents and keeps the ones already there: for the lines
    /// appended to a transcript since it was last read.
    pub fn append_session(&mut self, session: &PreparedSession) -> Result<()> {
        let f = self.fields;
        let meta = session.meta();
        for d in &session.docs {
            let mut doc = TantivyDocument::default();
            doc.add_text(f.text, &d.text);
            doc.add_text(f.session, &meta.session);
            doc.add_text(f.project, &meta.project);
            doc.add_text(f.agent, &meta.agent);
            doc.add_text(f.role, d.role.as_str());
            doc.add_text(f.tool, &d.tool);
            doc.add_i64(f.time, d.time);
            doc.add_u64(f.position, d.position);
            self.writer.add_document(doc)?;
        }
        Ok(())
    }

    /// Removes every document of every session; visible after the next commit.
    ///
    /// The next commit still gets a stamp above the last one: tantivy rewinds its stamp
    /// counter to the last commit here, which would give the commit after a clear the
    /// same stamp as the commit before it.
    pub fn clear(&mut self) -> Result<()> {
        self.writer.delete_all_documents()?;
        // A delete of a key no document has: changes nothing, moves the counter on.
        self.writer
            .delete_term(Term::from_field_text(self.fields.session, ""));
        Ok(())
    }

    /// Removes every document of the session.
    pub fn delete_session(&mut self, session: &str) {
        self.writer
            .delete_term(Term::from_field_text(self.fields.session, session));
    }

    /// Makes the changes so far durable and visible to searches. Returns the commit's
    /// stamp, the one [`SearchIndex::committed_opstamp`] reports from then on.
    pub fn commit(&mut self) -> Result<u64> {
        Ok(self.writer.commit()?)
    }

    /// Drops the changes since the last commit.
    pub fn rollback(&mut self) -> Result<()> {
        self.writer.rollback()?;
        Ok(())
    }

    /// Commits, waits for background merges and releases the lock. Returns the stamp
    /// of the commit.
    pub fn finish(mut self) -> Result<u64> {
        let stamp = self.writer.commit()?;
        self.writer.wait_merging_threads()?;
        Ok(stamp)
    }
}

/// One page of a search.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchPage {
    /// Hits in the whole index, not only on this page.
    pub total: usize,
    /// The hits of this page, best first.
    pub hits: Vec<Hit>,
}

/// One found event.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// Session id.
    pub session: String,
    /// Agent CLI.
    pub agent: String,
    /// Project.
    pub project: String,
    /// Who produced the event.
    pub role: Role,
    /// Tool name, for tool calls and outputs.
    pub tool: Option<String>,
    /// Position in the transcript, as given in [`crate::Event::position`].
    pub position: u64,
    /// Unix seconds.
    pub time: i64,
    /// Relevance.
    pub score: f32,
    /// Part of the redacted text around the matches.
    pub excerpt: Excerpt,
}

/// A piece of the indexed (already redacted) text with the matches marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    /// The text.
    pub text: String,
    /// Byte ranges of the matches in `text`. Prefix searches mark nothing.
    pub highlights: Vec<Range<usize>>,
}

impl Excerpt {
    /// The part of `full` the excerpt `fragment` shows (its head when there is none, or
    /// when it cannot be found), widened to hold every range of `hidden` it touches, with
    /// those ranges replaced by `label`. `hidden` is sorted and apart, on char boundaries.
    fn hiding(full: &str, fragment: &str, hidden: &[Range<usize>], label: &str) -> Self {
        let found = (!fragment.is_empty())
            .then(|| full.find(fragment))
            .flatten();
        let (mut start, mut end) = match found {
            Some(at) => (at, at + fragment.len()),
            None => (0, Self::head(full).text.len()),
        };
        for range in hidden {
            if range.start < end && range.end > start {
                start = start.min(range.start);
                end = end.max(range.end);
            }
        }
        let mut text = String::with_capacity(end - start);
        let mut at = start;
        for range in hidden {
            if range.end <= start || range.start >= end {
                continue;
            }
            text.push_str(full.get(at..range.start).unwrap_or_default());
            text.push_str(label);
            at = range.end;
        }
        text.push_str(full.get(at..end).unwrap_or_default());
        Self {
            text,
            highlights: Vec::new(),
        }
    }

    fn head(text: &str) -> Self {
        let end = text
            .char_indices()
            .nth(EXCERPT_CHARS)
            .map_or(text.len(), |(i, _)| i);
        Self {
            text: text[..end].to_owned(),
            highlights: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LABEL: &str = "[hidden]";

    #[test]
    fn an_excerpt_whose_edge_falls_inside_a_hidden_value_should_hold_none_of_it() {
        let full = "before plain-owner-value after the end";
        let value = 7..24;
        // The excerpt the snippet generator chose ends inside the value.
        let fragment = &full[..15];

        let excerpt = Excerpt::hiding(full, fragment, &[value], LABEL);

        assert_eq!(excerpt.text, "before [hidden]");
        assert!(excerpt.highlights.is_empty());
    }

    #[test]
    fn an_excerpt_starting_inside_a_hidden_value_should_hold_none_of_it() {
        let full = "before plain-owner-value after the end";
        let fragment = &full[12..30];

        let excerpt = Excerpt::hiding(full, fragment, std::slice::from_ref(&(7..24)), LABEL);

        assert_eq!(excerpt.text, "[hidden] after");
    }

    #[test]
    fn a_hidden_value_outside_the_excerpt_should_leave_it_as_it_is() {
        let full = "before plain-owner-value after the end";
        let fragment = &full[25..38];

        let excerpt = Excerpt::hiding(full, fragment, std::slice::from_ref(&(7..24)), LABEL);

        assert_eq!(excerpt.text, "after the end");
    }
}
