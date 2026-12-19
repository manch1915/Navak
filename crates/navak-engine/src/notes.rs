//! `notes.*`: the folder of markdown notes for the memory screen, through `navak-notes`.
//!
//! The folder comes from `[notes] folder` in the settings; without it every method is
//! refused with a reason. Every call walks or reads the folder on a blocking thread with
//! limits, one walk at a time (a second call waits for the first); nothing is kept between
//! calls. A list reads only the start of each note; a search reads one note at a time and
//! keeps only its best hits, so a call holds a few megabytes at most. A quick note is written as a new file only
//! (never over another), inside the folder, with values that look like secrets masked.

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use navak_ipc::{
    CaptureNote, ErrorCode, ListNotes, NoteCaptured, NoteHit, NoteHits, NoteList, NoteObservation,
    NoteRelation, NoteSummary, NoteView, ReadNote, RpcError, SearchNotes,
};
use navak_notes::TextFilter;
use navak_notes::memory::{
    Draft, Hit, MemoryDir, NoteSearch as _, ReadMode, ScanLimits, SimpleSearch, safe_file_name,
};

/// Limits on one walk of the notes folder: a large Basic Memory folder fits, and a
/// folder that is not one (a whole drive) stops early instead of filling the memory.
const SCAN_LIMITS: ScanLimits = ScanLimits {
    max_files: 5_000,
    max_file_bytes: 512 * 1024,
    max_depth: 16,
    max_dirs: 2_000,
    max_entries_per_dir: 20_000,
    max_total_bytes: SEARCH_BYTES,
};
/// Bytes one search reads, all notes together. Notes are read one at a time, so this
/// bounds the time of a call, not its memory.
const SEARCH_BYTES: u64 = 16 * 1024 * 1024;
/// Bytes one list reads, all notes together.
const LIST_BYTES: u64 = 8 * 1024 * 1024;
/// What a list reads of each note: the front matter and the first heading.
const HEAD_BYTES: u64 = 8 * 1024;
/// Largest note `notes.read` returns: the reply must fit a frame after JSON escaping.
const MAX_READ_BYTES: usize = 2 * 1024 * 1024;

/// The `notes.*` methods.
#[derive(Clone)]
pub(crate) struct NotesOps {
    folder: Option<PathBuf>,
    /// The engine's masking; quick notes are refused when its rules did not load.
    masking: crate::secrets::Masking,
    /// One walk of the folder at a time.
    walks: Arc<tokio::sync::Semaphore>,
}

impl std::fmt::Debug for NotesOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotesOps")
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

impl NotesOps {
    /// The methods for the notes folder `folder`, or refusals without one. What is written
    /// is masked with `masking` first.
    pub(crate) fn new(folder: Option<PathBuf>, masking: crate::secrets::Masking) -> Self {
        if masking.redactor().is_none() {
            tracing::error!("notes: the masking rules did not load; quick notes are refused");
        }
        Self {
            folder,
            masking,
            walks: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    async fn walk_permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, RpcError> {
        Arc::clone(&self.walks)
            .acquire_owned()
            .await
            .map_err(|_| RpcError::new(ErrorCode::Unavailable, "the engine is stopping"))
    }

    fn dir(&self) -> Result<MemoryDir, RpcError> {
        let Some(folder) = &self.folder else {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "no notes folder is set ([notes] folder in the settings)",
            ));
        };
        MemoryDir::open(folder.clone()).map_err(|e| {
            RpcError::new(
                ErrorCode::Unavailable,
                format!("the notes folder cannot be used: {e}"),
            )
        })
    }

    /// `notes.list`.
    pub(crate) async fn list(&self, query: ListNotes) -> Result<NoteList, RpcError> {
        let dir = self.dir()?;
        let prefix = match query.folder.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(folder) => Some(folder_prefix(folder)?),
        };
        let limit = query
            .limit
            .unwrap_or(navak_ipc::DEFAULT_NOTES_LIMIT)
            .min(navak_ipc::MAX_NOTES_LIMIT) as usize;
        let offset = query.offset.unwrap_or(0) as usize;
        let permit = self.walk_permit().await?;
        blocking(move || {
            let _permit = permit;
            let limits = ScanLimits {
                max_total_bytes: LIST_BYTES,
                ..SCAN_LIMITS
            };
            // Only the start of each note is read, and only the fields of a row are kept.
            let mut notes: Vec<(NoteSummary, Option<SystemTime>)> = Vec::new();
            let report = dir.walk_notes(&limits, ReadMode::Head(HEAD_BYTES), &mut |n| {
                if prefix.as_ref().is_none_or(|p| n.rel_path.starts_with(p)) {
                    notes.push((
                        NoteSummary {
                            modified: n.modified.and_then(millis),
                            path: n.rel_path,
                            title: n.title,
                            note_type: n.note_type,
                            tags: n.tags,
                        },
                        n.modified,
                    ));
                }
            });
            notes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.path.cmp(&b.0.path)));
            Ok(NoteList {
                root: dir.root().display().to_string(),
                total: u32::try_from(notes.len()).unwrap_or(u32::MAX),
                notes: notes
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .map(|(n, _)| n)
                    .collect(),
                skipped: u32::try_from(report.skipped.len()).unwrap_or(u32::MAX),
                limited: report.limited,
            })
        })
        .await
    }

    /// `notes.search`.
    pub(crate) async fn search(&self, query: SearchNotes) -> Result<NoteHits, RpcError> {
        let dir = self.dir()?;
        let text = query.query.trim().to_owned();
        if text.is_empty() {
            return Ok(NoteHits::default());
        }
        let limit = query
            .limit
            .unwrap_or(navak_ipc::DEFAULT_NOTE_HITS)
            .clamp(1, navak_ipc::MAX_NOTE_HITS) as usize;
        let permit = self.walk_permit().await?;
        blocking(move || {
            let _permit = permit;
            // One note at a time: each is scored alone and dropped; only the best hits stay.
            let mut best: Vec<Hit> = Vec::new();
            let report = dir.walk_notes(&SCAN_LIMITS, ReadMode::Whole, &mut |note| {
                let found = SimpleSearch::new(std::slice::from_ref(&note)).search(&text, 1);
                best.extend(found);
                if best.len() > limit * 2 {
                    keep_best(&mut best, limit);
                }
            });
            keep_best(&mut best, limit);
            Ok(NoteHits {
                hits: best
                    .into_iter()
                    .map(|h| NoteHit {
                        path: h.rel_path,
                        title: h.title,
                        snippet: h.snippet,
                    })
                    .collect(),
                limited: report.limited,
            })
        })
        .await
    }

    /// `notes.read`.
    pub(crate) async fn read(&self, query: ReadNote) -> Result<NoteView, RpcError> {
        let dir = self.dir()?;
        blocking(move || {
            let note = dir.read(&query.path).map_err(notes_error)?;
            if note.doc.text.len() > MAX_READ_BYTES {
                return Err(RpcError::new(
                    ErrorCode::TooLarge,
                    format!("the note is larger than {MAX_READ_BYTES} bytes"),
                ));
            }
            Ok(NoteView {
                path: note.rel_path.clone(),
                title: note.title.clone(),
                note_type: note.note_type.clone(),
                tags: note.tags.clone(),
                fingerprint: note.doc.fingerprint.as_hex().to_owned(),
                observations: note
                    .observations
                    .iter()
                    .map(|o| NoteObservation {
                        category: o.category.clone(),
                        content: o.content.clone(),
                        tags: o.tags.clone(),
                    })
                    .collect(),
                relations: note
                    .relations
                    .iter()
                    .map(|r| NoteRelation {
                        kind: r.kind.clone(),
                        target: r.target.clone(),
                    })
                    .collect(),
                modified: note.modified.and_then(millis),
                text: note.doc.text,
            })
        })
        .await
    }

    /// `notes.capture`. `source` names the session the text comes from.
    pub(crate) async fn capture(
        &self,
        capture: CaptureNote,
        source: Option<String>,
    ) -> Result<NoteCaptured, RpcError> {
        let dir = self.dir()?;
        let Some(redactor) = self.masking.redactor() else {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "the masking rules did not load; quick notes are refused",
            ));
        };
        if capture.text.len() > navak_ipc::MAX_CAPTURE_BYTES {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!(
                    "the text is larger than {} bytes",
                    navak_ipc::MAX_CAPTURE_BYTES
                ),
            ));
        }
        if capture.text.trim().is_empty() {
            return Err(RpcError::bad_request("the text is empty"));
        }
        let mut draft = Draft::capture(capture.text, source, capture.title, capture.folder);
        draft.tags = capture.tags;
        let preview = capture.preview;
        blocking(move || {
            let filter: &dyn TextFilter = redactor.as_ref();
            let title = filter.apply(draft.title.trim()).trim().to_owned();
            if preview {
                let text = draft.render(filter).map_err(notes_error)?;
                let stem = safe_file_name(&title);
                let folder = draft.folder.trim_matches(['/', '\\']);
                let rel = if folder.is_empty() {
                    format!("{stem}.md")
                } else {
                    format!("{folder}/{stem}.md")
                };
                // Checked as a write would check it, so a preview never promises a place
                // the write then refuses.
                dir.note_path(&rel).map_err(notes_error)?;
                return Ok(NoteCaptured {
                    path: rel,
                    title,
                    text,
                    written: false,
                });
            }
            let note = dir.commit_draft(&draft, filter).map_err(notes_error)?;
            Ok(NoteCaptured {
                path: note.rel_path.clone(),
                title: note.title.clone(),
                text: note.doc.text,
                written: true,
            })
        })
        .await
    }
}

/// The note path prefix of a folder filter, checked like a note path.
fn folder_prefix(folder: &str) -> Result<String, RpcError> {
    let names: Vec<&str> = folder
        .split(['/', '\\'])
        .filter(|n| !n.is_empty())
        .collect();
    if names
        .iter()
        .any(|n| *n == "." || *n == ".." || n.contains(':'))
    {
        return Err(RpcError::bad_request(
            "`folder` must stay inside the notes folder",
        ));
    }
    Ok(format!("{}/", names.join("/")))
}

/// The `limit` best hits, best first; ties keep the order of the walk.
fn keep_best(hits: &mut Vec<Hit>, limit: usize) {
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    hits.truncate(limit);
}

fn millis(t: SystemTime) -> Option<navak_core::model::Timestamp> {
    t.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| RpcError::internal(format!("notes task failed: {e}")))?
}

/// The protocol error for a `navak-notes` failure.
pub(crate) fn notes_error(err: navak_notes::Error) -> RpcError {
    use navak_notes::Error as E;
    let code = match &err {
        E::Conflict(_) => ErrorCode::Changed,
        E::PathNotAllowed { .. } | E::Invalid(_) | E::NotUtf8(_) => ErrorCode::BadRequest,
        E::TooLarge { .. } => ErrorCode::TooLarge,
        E::NotFound(_) => ErrorCode::NotFound,
        E::Io { .. } => ErrorCode::Internal,
    };
    RpcError::new(code, err.to_string())
}
