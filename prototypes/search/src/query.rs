//! What a search asks for, independent of the engine.

/// Text part of a search.
#[derive(Debug, Clone)]
pub enum Text {
    /// A single word; engines with a stemmer match its other forms.
    Word(String),
    /// Every word must occur, anywhere in the record.
    All(String),
    /// The words in this order, next to each other.
    Phrase(String),
    /// Words starting with this prefix.
    Prefix(String),
    /// An identifier or path from code, matched as the sequence of its parts.
    Ident(String),
}

/// A search: text plus optional filters.
#[derive(Debug, Clone)]
pub struct Search {
    pub name: &'static str,
    pub text: Text,
    pub project: Option<String>,
    pub ts_range: Option<(i64, i64)>,
    pub tool: Option<String>,
    pub limit: usize,
}

impl Search {
    pub fn new(name: &'static str, text: Text) -> Self {
        Self {
            name,
            text,
            project: None,
            ts_range: None,
            tool: None,
            limit: 20,
        }
    }
}

/// One hit: record id, session and time, as a results list would show them.
#[derive(Debug, Clone)]
pub struct Hit {
    pub id: u64,
    #[allow(dead_code)]
    pub session: String,
    #[allow(dead_code)]
    pub ts: i64,
}

/// An engine that can index records and answer searches.
pub trait Engine {
    fn search(&mut self, s: &Search) -> anyhow_lite::Result<Vec<Hit>>;
}

/// Minimal error plumbing so the prototype needs no extra crate.
pub mod anyhow_lite {
    pub type Error = Box<dyn std::error::Error + Send + Sync>;
    pub type Result<T> = std::result::Result<T, Error>;
}
