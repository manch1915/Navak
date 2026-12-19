//! `notes.*`: a folder of markdown notes (the Basic Memory format) for the memory screen.
//! Added in protocol 1.35.
//!
//! The folder is set in the engine's settings (`[notes] folder`); without it every method
//! is refused with `unavailable` and a reason. `notes.list` and `notes.search` walk the
//! folder with limits, `notes.read` returns one note with the fingerprint of its bytes,
//! `notes.capture` writes a quick note from a session as a new file (never over another)
//! or, with `preview`, only shows what would be written. Values that look like secrets
//! are masked before anything reaches the disk.

use navak_core::model::{SessionId, Timestamp};
use serde::{Deserialize, Serialize};

/// Notes `notes.list` returns when the client names no limit.
pub const DEFAULT_NOTES_LIMIT: u32 = 200;
/// Most notes on one page of `notes.list`.
pub const MAX_NOTES_LIMIT: u32 = 2000;
/// Hits `notes.search` returns when the client names no limit.
pub const DEFAULT_NOTE_HITS: u32 = 20;
/// Most hits of `notes.search`.
pub const MAX_NOTE_HITS: u32 = 100;
/// Longest text `notes.capture` takes, in bytes.
pub const MAX_CAPTURE_BYTES: usize = 256 * 1024;

/// Parameters of `notes.list`; all optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListNotes {
    /// Only notes in this folder of the notes folder (and below it), `/` between names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Notes to skip: the start of the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Notes on the page; [`DEFAULT_NOTES_LIMIT`] when absent, at most
    /// [`MAX_NOTES_LIMIT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// One note in a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSummary {
    /// Path from the notes folder, `/` between names.
    pub path: String,
    /// The title.
    pub title: String,
    /// The `type` field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    /// The tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// When the file last changed, in milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<Timestamp>,
}

/// Result of `notes.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteList {
    /// The notes folder.
    pub root: String,
    /// The page, newest first.
    #[serde(default)]
    pub notes: Vec<NoteSummary>,
    /// Notes that match, on every page.
    pub total: u32,
    /// Notes left out of the walk (too large, not text, unreadable).
    #[serde(default)]
    pub skipped: u32,
    /// The walk stopped at its limits; some notes are not listed.
    #[serde(default)]
    pub limited: bool,
}

/// Parameters of `notes.search`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchNotes {
    /// Words, each of which must occur in the title, the tags or the text.
    pub query: String,
    /// Hits; [`DEFAULT_NOTE_HITS`] when absent, at most [`MAX_NOTE_HITS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// One note found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteHit {
    /// Path from the notes folder.
    pub path: String,
    /// The title.
    pub title: String,
    /// A line around the first match in the text; empty when only the title or tags
    /// matched.
    #[serde(default)]
    pub snippet: String,
}

/// Result of `notes.search`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteHits {
    /// Best first.
    #[serde(default)]
    pub hits: Vec<NoteHit>,
    /// The walk stopped at its limits; some notes were not searched.
    #[serde(default)]
    pub limited: bool,
}

/// Parameters of `notes.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadNote {
    /// Path from the notes folder, ending in `.md`.
    pub path: String,
}

/// One observation of a note: `- [category] text #tag (context)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteObservation {
    /// The category.
    pub category: String,
    /// The text.
    pub content: String,
    /// The tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// One relation of a note: `- relation [[Target]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteRelation {
    /// The kind (`links_to` for a bare link).
    pub kind: String,
    /// The note it points at.
    pub target: String,
}

/// Result of `notes.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteView {
    /// Path from the notes folder.
    pub path: String,
    /// The title.
    pub title: String,
    /// The `type` field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    /// The tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The whole text of the file, front matter included.
    pub text: String,
    /// SHA-256 of the file's bytes, 64 hex digits.
    pub fingerprint: String,
    /// The observations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<NoteObservation>,
    /// The relations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<NoteRelation>,
    /// When the file last changed, in milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<Timestamp>,
}

/// Parameters of `notes.capture`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureNote {
    /// The captured text, at most [`MAX_CAPTURE_BYTES`].
    pub text: String,
    /// The title; absent: proposed from the first line of the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The folder inside the notes folder, `/` between names; absent: the top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The session the text comes from; written as the note's `source`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Only show what would be written; nothing reaches the disk.
    #[serde(default)]
    pub preview: bool,
}

/// Result of `notes.capture`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteCaptured {
    /// The new note's path from the notes folder. For a preview, the path it would get
    /// when no note of that name exists yet (` 2`, ` 3` … are added otherwise).
    pub path: String,
    /// The title.
    pub title: String,
    /// The text written (or that would be), secrets masked.
    pub text: String,
    /// The note was written; `false` for a preview.
    pub written: bool,
}
