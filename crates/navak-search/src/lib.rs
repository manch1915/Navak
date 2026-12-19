//! Full-text index over the history of agent sessions.
//!
//! The index lives in a folder of its own (tantivy). Each document is one event of a
//! session: a message, a tool call or a tool's output, with its session, agent, project,
//! role, tool, time and position in the transcript.
//!
//! - **Text in.** [`PreparedSession`] turns already parsed [`Event`]s into documents.
//!   Every text passes through [`navak_redact::Redactor`] first and tool output is cut to
//!   [`TOOL_OUTPUT_CAP`] bytes, so the index holds no secret the redactor finds. Reading
//!   transcript files is not this crate's job.
//! - **Words.** Russian and English stemming (`ошибкой` finds `ошибка`, `решен` finds
//!   `решён`), no stop words (`"не работает"` does not find `поиск работает`), and
//!   `snake_case` / `CamelCase` words indexed whole and by parts (`Manager` finds
//!   `SessionManager`).
//! - **Writing.** [`HistoryWriter`] replaces a session's documents as a whole, deletes a
//!   session and commits on request; its memory budget is a parameter
//!   ([`WriterOptions`]).
//! - **Searching.** [`Query`] takes the owner's string (words, `"a phrase"`, `prefix*`;
//!   any other character is plain text, so no input is a syntax error) and filters by
//!   project, agent, tool and time range, a page at a time. A [`Hit`] carries the session,
//!   position, time and an [`Excerpt`] of the redacted text with the matches marked.
//! - **Safety.** The folder carries a schema version ([`SCHEMA_VERSION`]); another
//!   version, a damaged or foreign folder, a writer lock held elsewhere or a full disk are
//!   [`SearchError`]s with plain messages that never hold paths or query text.
//!
//! ```
//! use navak_redact::{KnownSecrets, Lang, Redactor, Rules};
//! use navak_search::{Event, PreparedSession, Query, Role, SearchIndex, SessionMeta, WriterOptions};
//!
//! let dir = tempfile::tempdir().unwrap();
//! let index = SearchIndex::open_or_create(&dir.path().join("index")).unwrap();
//! let redactor = Redactor::new(Rules::builtin().unwrap(), KnownSecrets::new(), Lang::En);
//! let meta = SessionMeta {
//!     session: "s1".into(),
//!     agent: "claude".into(),
//!     project: "C:/p".into(),
//! };
//! let events = [Event {
//!     position: 7,
//!     time: 1_765_000_000,
//!     role: Role::Assistant,
//!     tool: None,
//!     text: "Сборка упала с ошибкой".into(),
//! }];
//! let mut writer = index.writer(WriterOptions::default()).unwrap();
//! writer.replace_session(&PreparedSession::new(meta, events, &redactor)).unwrap();
//! writer.commit().unwrap();
//!
//! let page = index.search(&Query::new("ошибка")).unwrap();
//! assert_eq!(page.hits[0].position, 7);
//! ```

#![warn(missing_docs)]

mod analyzer;
mod document;
mod error;
mod index;
mod query;
mod schema;

pub use document::{Event, PreparedSession, Role, SessionMeta, TOOL_OUTPUT_CAP};
pub use error::{Result, SearchError};
pub use index::{Excerpt, HistoryWriter, Hit, RemaskStats, SearchIndex, SearchPage, WriterOptions};
pub use query::{MAX_PAGE, MAX_QUERY_CHARS, Query};
pub use schema::{SCHEMA_VERSION, VERSION_FILE, version_marker};
