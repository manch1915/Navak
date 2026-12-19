//! SQLite FTS5 index in its own database file: a contentless FTS5 table for
//! the text, and a plain table with indexes for project, session, time, tool
//! and role. Two tokenizers: `unicode61` (words) and `trigram` (substrings).

use std::path::Path;

use rusqlite::{Connection, params};

use crate::doc::Doc;
use crate::query::anyhow_lite::Result;
use crate::query::{Engine, Hit, Search, Text};

/// Tokenizer of the FTS5 table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tok {
    Unicode61,
    Trigram,
}

impl Tok {
    fn sql(self) -> &'static str {
        match self {
            Tok::Unicode61 => "unicode61 remove_diacritics 2",
            Tok::Trigram => "trigram",
        }
    }
}

fn configure(db: &Connection) -> Result<()> {
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-65536; PRAGMA temp_store=MEMORY;",
    )?;
    Ok(())
}

/// Writer side.
pub struct Builder {
    db: Connection,
    next_id: i64,
    in_tx: usize,
}

const BATCH: usize = 20_000;

impl Builder {
    pub fn create(path: &Path, tok: Tok) -> Result<Self> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let db = Connection::open(path)?;
        Self::init(db, tok)
    }

    pub fn in_memory(tok: Tok) -> Result<Self> {
        Self::init(Connection::open_in_memory()?, tok)
    }

    fn init(db: Connection, tok: Tok) -> Result<Self> {
        configure(&db)?;
        db.execute_batch(&format!(
            "CREATE TABLE docs(id INTEGER PRIMARY KEY, project TEXT NOT NULL, session TEXT NOT NULL,
                               ts INTEGER NOT NULL, tool TEXT NOT NULL, role TEXT NOT NULL);
             CREATE INDEX docs_project_ts ON docs(project, ts);
             CREATE INDEX docs_tool ON docs(tool);
             CREATE INDEX docs_session ON docs(session);
             CREATE VIRTUAL TABLE fts USING fts5(text, content='', contentless_delete=1, tokenize='{}');",
            tok.sql()
        ))?;
        Ok(Self {
            db,
            next_id: 0,
            in_tx: 0,
        })
    }

    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        configure(&db)?;
        let next_id: i64 = db.query_row("SELECT coalesce(max(id), -1) + 1 FROM docs", [], |r| {
            r.get(0)
        })?;
        Ok(Self {
            db,
            next_id,
            in_tx: 0,
        })
    }

    pub fn add(&mut self, d: &Doc) -> Result<u64> {
        if self.in_tx == 0 {
            self.db.execute_batch("BEGIN")?;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.db
            .prepare_cached("INSERT INTO docs(id, project, session, ts, tool, role) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?
            .execute(params![id, d.project, d.session, d.ts, d.tool, d.role])?;
        self.db
            .prepare_cached("INSERT INTO fts(rowid, text) VALUES (?1, ?2)")?
            .execute(params![id, d.text])?;
        self.in_tx += 1;
        if self.in_tx >= BATCH {
            self.commit()?;
        }
        Ok(id as u64)
    }

    pub fn commit(&mut self) -> Result<()> {
        if self.in_tx > 0 {
            self.db.execute_batch("COMMIT")?;
            self.in_tx = 0;
        }
        Ok(())
    }

    /// Commits, merges the FTS5 segments and folds the WAL into the file.
    pub fn finish(mut self) -> Result<()> {
        self.commit()?;
        self.db.execute_batch(
            "INSERT INTO fts(fts) VALUES('optimize'); PRAGMA wal_checkpoint(TRUNCATE);",
        )?;
        Ok(())
    }

    pub fn into_reader(mut self, tok: Tok) -> Result<Reader> {
        self.commit()?;
        Ok(Reader { db: self.db, tok })
    }
}

/// Read side.
pub struct Reader {
    db: Connection,
    tok: Tok,
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

impl Reader {
    pub fn open(path: &Path, tok: Tok) -> Result<Self> {
        let db = Connection::open(path)?;
        configure(&db)?;
        Ok(Self { db, tok })
    }

    pub fn busiest_project(&self) -> Result<String> {
        Ok(self.db.query_row(
            "SELECT project FROM docs GROUP BY project ORDER BY count(*) DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?)
    }

    fn match_expr(&self, t: &Text) -> String {
        match t {
            Text::Word(w) | Text::Phrase(w) | Text::Ident(w) => quote(w),
            Text::All(w) => w
                .split_whitespace()
                .map(quote)
                .collect::<Vec<_>>()
                .join(" "),
            Text::Prefix(p) => match self.tok {
                Tok::Unicode61 => format!("{} *", quote(p)),
                Tok::Trigram => quote(p),
            },
        }
    }

    pub fn run(&self, s: &Search) -> Result<Vec<Hit>> {
        // Unary `+` keeps SQLite from driving the join by the metadata
        // indexes: on real history that plan scanned a whole project (2 s).
        let mut sql = String::from(
            "SELECT d.id, d.session, d.ts FROM fts JOIN docs d ON d.id = fts.rowid WHERE fts MATCH ?1",
        );
        let mut args: Vec<rusqlite::types::Value> = vec![self.match_expr(&s.text).into()];
        if let Some(p) = &s.project {
            args.push(p.clone().into());
            sql.push_str(&format!(" AND +d.project = ?{}", args.len()));
        }
        if let Some(t) = &s.tool {
            args.push(t.clone().into());
            sql.push_str(&format!(" AND +d.tool = ?{}", args.len()));
        }
        if let Some((a, b)) = s.ts_range {
            args.push(a.into());
            sql.push_str(&format!(" AND +d.ts >= ?{}", args.len()));
            args.push(b.into());
            sql.push_str(&format!(" AND +d.ts <= ?{}", args.len()));
        }
        args.push((s.limit as i64).into());
        sql.push_str(&format!(" ORDER BY fts.rank LIMIT ?{}", args.len()));
        let mut st = self.db.prepare_cached(&sql)?;
        let rows = st.query_map(rusqlite::params_from_iter(args), |r| {
            Ok(Hit {
                id: r.get::<_, i64>(0)? as u64,
                session: r.get(1)?,
                ts: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

impl Engine for Reader {
    fn search(&mut self, s: &Search) -> Result<Vec<Hit>> {
        self.run(s)
    }
}
