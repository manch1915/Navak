//! Incremental rescans of Claude Code's own history into the session index.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use navak_agents::claude::history::{ScanResult, TranscriptMeta, scan};
use navak_core::model::{AgentKind, Timestamp};
use navak_store::{HistoryRecord, ImportStats, Store};

use crate::error::{Error, Result};
use crate::folders::FolderCache;

/// What one history rescan found and changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RescanStats {
    /// Transcripts that were new or changed and were read.
    pub read: usize,
    /// Transcripts whose size and modification time were unchanged; not opened.
    pub unchanged_files: usize,
    /// Read transcripts skipped because they record no working directory.
    pub skipped_without_cwd: usize,
    /// Transcripts that could not be read (retried on the next scan).
    pub failed: usize,
    /// Indexed transcripts that no longer exist on disk (left in the index).
    pub removed: usize,
    /// What the import changed in the database.
    pub import: ImportStats,
}

/// Turns one transcript into an index record. `None` without a working
/// directory: such a session cannot be resumed in the right place.
fn to_record(meta: TranscriptMeta) -> Option<HistoryRecord> {
    let cwd = meta.cwd?;
    let fallback: Timestamp = meta.mtime;
    Some(HistoryRecord {
        agent: AgentKind::Claude,
        agent_session_id: meta.agent_session_id,
        cwd,
        // Empty means untitled; the interface shows its own placeholder.
        title: meta.title.unwrap_or_default(),
        created_at: meta.created_at.unwrap_or(fallback),
        last_activity_at: meta.last_activity_at.unwrap_or(fallback),
        transcript_path: meta.path.to_string_lossy().into_owned(),
        transcript_mtime: meta.mtime,
        transcript_size: meta.size,
    })
}

/// Converts a scan into records and counts, without touching the store.
fn records(result: ScanResult) -> (Vec<HistoryRecord>, RescanStats) {
    let mut stats = RescanStats {
        read: result.changed.len(),
        unchanged_files: result.unchanged.len(),
        failed: result.failed.len(),
        removed: result.removed.len(),
        ..RescanStats::default()
    };
    for (path, err) in &result.failed {
        tracing::debug!(path = %path.display(), %err, "transcript not readable this time");
    }
    let mut out = Vec::with_capacity(result.changed.len());
    for meta in result.changed {
        match to_record(meta) {
            Some(record) => out.push(record),
            None => stats.skipped_without_cwd += 1,
        }
    }
    (out, stats)
}

/// Scans `projects_dir` against what the store already indexed and imports
/// what changed. The scan reads files on a blocking thread, so the async
/// runtime is never held up by disk I/O.
pub(crate) async fn rescan(store: &Store, projects_dir: &Path) -> Result<RescanStats> {
    let known = store
        .call(|db| db.transcript_stamps(AgentKind::Claude))
        .await?;
    let dir = projects_dir.to_path_buf();
    let result = tokio::task::spawn_blocking(move || scan(&dir, &known))
        .await?
        .map_err(Error::History)?;
    let (records, mut stats) = records(result);
    if !records.is_empty() {
        stats.import = store.call(move |db| db.import_history(&records)).await?;
    }
    Ok(stats)
}

/// Moves the sessions of every worktree project to the project of its
/// repository. Folders are looked at afresh (on a blocking thread): one may
/// have been deleted or turned into a worktree since the last rescan.
pub(crate) async fn rehome_worktrees(
    store: &Store,
    folders: &Arc<Mutex<FolderCache>>,
) -> Result<usize> {
    let rows = store.call(|db| db.projects_with_activity()).await?;
    let folders = Arc::clone(folders);
    let moves = tokio::task::spawn_blocking(move || {
        let mut cache = folders.lock().unwrap_or_else(PoisonError::into_inner);
        cache.clear();
        crate::folders::moves(&rows, &mut cache)
    })
    .await?;
    if moves.is_empty() {
        return Ok(0);
    }
    let moved = store
        .call(move |db| {
            let mut moved = 0;
            for (project, to) in &moves {
                moved += db.move_project_sessions(project.id, to)?;
            }
            Ok(moved)
        })
        .await?;
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn meta(cwd: Option<&str>) -> TranscriptMeta {
        TranscriptMeta {
            agent_session_id: "a".to_owned(),
            path: PathBuf::from(r"C:\h\a.jsonl"),
            cwd: cwd.map(str::to_owned),
            title: None,
            created_at: None,
            last_activity_at: Some(30),
            size: 7,
            mtime: 40,
        }
    }

    #[test]
    fn to_record_should_fill_missing_dates_from_the_mtime() {
        let record = to_record(meta(Some(r"C:\p"))).unwrap();

        assert_eq!(
            (
                record.created_at,
                record.last_activity_at,
                record.title.as_str()
            ),
            (40, 30, "")
        );
    }

    #[test]
    fn records_should_skip_transcripts_without_cwd() {
        let result = ScanResult {
            changed: vec![meta(None), meta(Some(r"C:\p"))],
            ..ScanResult::default()
        };

        let (records, stats) = records(result);

        assert_eq!(
            (records.len(), stats.read, stats.skipped_without_cwd),
            (1, 2, 1)
        );
    }
}
