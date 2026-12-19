//! tantivy index: Russian stemmer (and optionally Russian stop words) over a
//! lower-cased simple tokenizer; project, tool, role and session as exact
//! strings; time as a fast i64 for ranges.

use std::ops::Bound;
use std::path::Path;

use tantivy::collector::TopDocs;
use tantivy::query::{
    BooleanQuery, EmptyQuery, Occur, PhraseQuery, Query, RangeQuery, RegexQuery, TermQuery,
};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
    TextOptions, Value,
};
use tantivy::tokenizer::{
    Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer, StopWordFilter, TextAnalyzer,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

use crate::doc::Doc;
use crate::query::anyhow_lite::Result;
use crate::query::{Engine, Hit, Search, Text};

/// Analyzer variants under comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Analyzer {
    /// Lower case, Russian stop words, Russian stemmer.
    RuStemStop,
    /// Lower case, Russian stemmer, no stop words.
    RuStem,
}

impl Analyzer {
    fn build(self) -> TextAnalyzer {
        let base = TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(64))
            .filter(LowerCaser)
            .dynamic();
        let base = match (self, StopWordFilter::new(Language::Russian)) {
            (Analyzer::RuStemStop, Some(stop)) => base.filter_dynamic(stop),
            _ => base,
        };
        base.filter_dynamic(Stemmer::new(Language::Russian)).build()
    }
}

#[derive(Clone, Copy)]
struct Fields {
    id: Field,
    project: Field,
    session: Field,
    ts: Field,
    tool: Field,
    role: Field,
    text: Field,
}

fn schema() -> (Schema, Fields) {
    let mut sb = Schema::builder();
    let text_opts = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer("hist")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let f = Fields {
        id: sb.add_u64_field("id", STORED | FAST),
        project: sb.add_text_field("project", STRING),
        session: sb.add_text_field("session", STRING | STORED),
        ts: sb.add_i64_field("ts", INDEXED | FAST | STORED),
        tool: sb.add_text_field("tool", STRING),
        role: sb.add_text_field("role", STRING),
        text: sb.add_text_field("text", text_opts),
    };
    (sb.build(), f)
}

fn fields_of(schema: &Schema) -> Result<Fields> {
    Ok(Fields {
        id: schema.get_field("id")?,
        project: schema.get_field("project")?,
        session: schema.get_field("session")?,
        ts: schema.get_field("ts")?,
        tool: schema.get_field("tool")?,
        role: schema.get_field("role")?,
        text: schema.get_field("text")?,
    })
}

/// Builder that adds records to an index on disk (or in memory for tests).
pub struct Builder {
    writer: IndexWriter,
    f: Fields,
    next_id: u64,
}

impl Builder {
    /// New index in `dir` with `threads` indexing threads and a total memory budget.
    pub fn create(dir: &Path, an: Analyzer, threads: usize, budget: usize) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (schema, f) = schema();
        let index = Index::create_in_dir(dir, schema)?;
        index.tokenizers().register("hist", an.build());
        let writer = index.writer_with_num_threads(threads, budget)?;
        Ok(Self {
            writer,
            f,
            next_id: 0,
        })
    }

    /// Index in memory, for the quality check.
    pub fn in_ram(an: Analyzer) -> Result<(Self, Index)> {
        let (schema, f) = schema();
        let index = Index::create_in_ram(schema);
        index.tokenizers().register("hist", an.build());
        let writer = index.writer_with_num_threads(1, 15_000_000)?;
        Ok((
            Self {
                writer,
                f,
                next_id: 0,
            },
            index,
        ))
    }

    /// Opens an existing index for appending; ids continue after `next_id`.
    pub fn open(dir: &Path, an: Analyzer, next_id: u64) -> Result<Self> {
        let index = Index::open_in_dir(dir)?;
        index.tokenizers().register("hist", an.build());
        let f = fields_of(&index.schema())?;
        let writer = index.writer_with_num_threads(1, 15_000_000)?;
        Ok(Self { writer, f, next_id })
    }

    pub fn add(&mut self, d: &Doc) -> Result<u64> {
        let f = self.f;
        let id = self.next_id;
        self.next_id += 1;
        let mut doc = TantivyDocument::default();
        doc.add_u64(f.id, id);
        doc.add_text(f.project, &d.project);
        doc.add_text(f.session, &d.session);
        doc.add_i64(f.ts, d.ts);
        doc.add_text(f.tool, &d.tool);
        doc.add_text(f.role, &d.role);
        doc.add_text(f.text, &d.text);
        self.writer.add_document(doc)?;
        Ok(id)
    }

    pub fn commit(&mut self) -> Result<()> {
        self.writer.commit()?;
        Ok(())
    }

    /// Commits and waits for background merges to finish.
    pub fn finish(mut self) -> Result<()> {
        self.writer.commit()?;
        self.writer.wait_merging_threads()?;
        Ok(())
    }
}

/// Read side.
pub struct Reader {
    index: Index,
    reader: IndexReader,
    f: Fields,
}

impl Reader {
    pub fn open(dir: &Path, an: Analyzer) -> Result<Self> {
        let index = Index::open_in_dir(dir)?;
        Self::from_index(index, an)
    }

    pub fn from_index(index: Index, an: Analyzer) -> Result<Self> {
        index.tokenizers().register("hist", an.build());
        let f = fields_of(&index.schema())?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self { index, reader, f })
    }

    pub fn reload(&self) -> Result<()> {
        self.reader.reload()?;
        Ok(())
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    pub fn busiest_project(&self) -> Result<String> {
        let mut counts: std::collections::HashMap<Vec<u8>, u64> = Default::default();
        let searcher = self.reader.searcher();
        for seg in searcher.segment_readers() {
            let inv = seg.inverted_index(self.f.project)?;
            let mut stream = inv.terms().stream()?;
            while stream.advance() {
                *counts.entry(stream.key().to_vec()).or_default() +=
                    u64::from(stream.value().doc_freq);
            }
        }
        let best = counts
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .map(|(k, _)| k)
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&best).into_owned())
    }

    fn tokens(&self, s: &str) -> Result<Vec<(usize, Term)>> {
        let mut an = self.index.tokenizer_for_field(self.f.text)?;
        let mut ts = an.token_stream(s);
        let mut out = Vec::new();
        while ts.advance() {
            let t = ts.token();
            out.push((t.position, Term::from_field_text(self.f.text, &t.text)));
        }
        Ok(out)
    }

    fn text_query(&self, t: &Text) -> Result<Box<dyn Query>> {
        let seq = |toks: Vec<(usize, Term)>| -> Box<dyn Query> {
            match toks.len() {
                0 => Box::new(EmptyQuery),
                1 => Box::new(TermQuery::new(
                    toks[0].1.clone(),
                    IndexRecordOption::WithFreqs,
                )),
                _ => {
                    let base = toks[0].0;
                    Box::new(PhraseQuery::new_with_offset(
                        toks.into_iter().map(|(p, t)| (p - base, t)).collect(),
                    ))
                }
            }
        };
        Ok(match t {
            Text::Word(w) | Text::Phrase(w) | Text::Ident(w) => seq(self.tokens(w)?),
            Text::All(w) => {
                let toks = self.tokens(w)?;
                if toks.is_empty() {
                    Box::new(EmptyQuery)
                } else {
                    Box::new(BooleanQuery::new(
                        toks.into_iter()
                            .map(|(_, t)| {
                                (
                                    Occur::Must,
                                    Box::new(TermQuery::new(t, IndexRecordOption::WithFreqs))
                                        as Box<dyn Query>,
                                )
                            })
                            .collect(),
                    ))
                }
            }
            Text::Prefix(p) => {
                // Stems are prefixes of the words they come from, so a lower-cased
                // prefix (not stemmed) finds every form.
                let pat = format!("{}.*", regex_escape(&p.to_lowercase()));
                Box::new(RegexQuery::from_pattern(&pat, self.f.text)?)
            }
        })
    }

    /// Runs a search and loads id, session and time of the top hits.
    pub fn run(&self, s: &Search) -> Result<Vec<Hit>> {
        let mut clauses: Vec<(Occur, Box<dyn Query>)> =
            vec![(Occur::Must, self.text_query(&s.text)?)];
        if let Some(p) = &s.project {
            let t = Term::from_field_text(self.f.project, p);
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(t, IndexRecordOption::Basic)),
            ));
        }
        if let Some(tool) = &s.tool {
            let t = Term::from_field_text(self.f.tool, tool);
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(t, IndexRecordOption::Basic)),
            ));
        }
        if let Some((a, b)) = s.ts_range {
            clauses.push((
                Occur::Must,
                Box::new(RangeQuery::new(
                    Bound::Included(Term::from_field_i64(self.f.ts, a)),
                    Bound::Included(Term::from_field_i64(self.f.ts, b)),
                )),
            ));
        }
        let q = BooleanQuery::new(clauses);
        let searcher = self.reader.searcher();
        let top = searcher.search(&q, &TopDocs::with_limit(s.limit).order_by_score())?;
        let mut out = Vec::with_capacity(top.len());
        for (_, addr) in top {
            let d: TantivyDocument = searcher.doc(addr)?;
            out.push(Hit {
                id: d.get_first(self.f.id).and_then(|v| v.as_u64()).unwrap_or(0),
                session: d
                    .get_first(self.f.session)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned(),
                ts: d.get_first(self.f.ts).and_then(|v| v.as_i64()).unwrap_or(0),
            });
        }
        let _ = self.f.role;
        Ok(out)
    }
}

impl Engine for Reader {
    fn search(&mut self, s: &Search) -> Result<Vec<Hit>> {
        self.run(s)
    }
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
