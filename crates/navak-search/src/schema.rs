//! Index schema and its version file.

use std::fs;
use std::io;
use std::path::Path;

use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions,
};

use crate::analyzer::TOKENIZER;
use crate::error::{Result, SearchError};

/// Version of the schema and the analyzer. Bump it whenever either changes in a way that
/// makes an old index answer differently; an index of another version is refused with
/// [`SearchError::SchemaVersion`]. Schema 3 dropped the `account` field of schema 2.
pub const SCHEMA_VERSION: u32 = 3;

/// File in the index folder that holds [`SCHEMA_VERSION`].
pub const VERSION_FILE: &str = "skiff-search.version";

const VERSION_PREFIX: &str = "skiff-search schema ";

#[derive(Debug, Clone, Copy)]
pub(crate) struct Fields {
    pub(crate) text: Field,
    pub(crate) session: Field,
    pub(crate) project: Field,
    pub(crate) agent: Field,
    pub(crate) role: Field,
    pub(crate) tool: Field,
    pub(crate) time: Field,
    pub(crate) position: Field,
}

pub(crate) fn build() -> (Schema, Fields) {
    let mut b = Schema::builder();
    // The redacted text is stored for excerpts; lz4 keeps it small.
    let text = TextOptions::default()
        .set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(TOKENIZER)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        )
        .set_stored();
    let f = Fields {
        text: b.add_text_field("text", text),
        session: b.add_text_field("session", STRING | STORED),
        project: b.add_text_field("project", STRING | STORED),
        agent: b.add_text_field("agent", STRING | STORED),
        role: b.add_text_field("role", STRING | STORED),
        tool: b.add_text_field("tool", STRING | STORED),
        time: b.add_i64_field("time", INDEXED | FAST | STORED),
        position: b.add_u64_field("position", STORED),
    };
    (b.build(), f)
}

/// Complete contents of the marker, including its newline. Used when a pinned
/// cache is initialized or repaired without removing its directory.
pub fn version_marker() -> String {
    format!("{VERSION_PREFIX}{SCHEMA_VERSION}\n")
}

/// Writes the version file of a new index.
pub(crate) fn write_version(dir: &Path) -> Result<()> {
    fs::write(dir.join(VERSION_FILE), version_marker())?;
    Ok(())
}

/// Reads the version file: `None` when there is none.
pub(crate) fn read_version(dir: &Path) -> Result<Option<u32>> {
    let text = match fs::read_to_string(dir.join(VERSION_FILE)) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(SearchError::Corrupt),
        Err(e) => return Err(e.into()),
    };
    text.trim()
        .strip_prefix(VERSION_PREFIX)
        .and_then(|v| v.parse::<u32>().ok())
        .map(Some)
        .ok_or(SearchError::Corrupt)
}
