//! Builds the project list from a Claude Code history folder into a
//! throwaway in-memory index and prints counts and timings only (no names,
//! no message text). Reads the history; writes nothing.
//!
//! `cargo run -p navak-sessions --example project_list_probe -- [projects_dir]`

use std::collections::HashMap;
use std::time::Instant;

use navak_core::model::{AgentKind, HiddenReason};
use navak_sessions::folders::{FolderCache, moves, present};
use navak_store::{Db, HistoryRecord};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = match std::env::args_os().nth(1) {
        Some(dir) => dir.into(),
        None => navak_agents::claude::history::default_projects_dir().ok_or("no history folder")?,
    };
    let started = Instant::now();
    let scan = navak_agents::claude::history::scan(&dir, &HashMap::new())?;
    let records: Vec<HistoryRecord> = scan
        .changed
        .into_iter()
        .filter_map(|meta| {
            Some(HistoryRecord {
                agent: AgentKind::Claude,
                agent_session_id: meta.agent_session_id,
                cwd: meta.cwd?,
                title: String::new(),
                created_at: meta.created_at.unwrap_or(meta.mtime),
                last_activity_at: meta.last_activity_at.unwrap_or(meta.mtime),
                transcript_path: meta.path.to_string_lossy().into_owned(),
                transcript_mtime: meta.mtime,
                transcript_size: meta.size,
            })
        })
        .collect();
    let mut db = Db::open_in_memory()?;
    db.import_history(&records)?;
    println!(
        "sessions {}, scan+import {} ms",
        records.len(),
        started.elapsed().as_millis()
    );
    let before = db.projects_with_activity()?.len();

    let mut cache = FolderCache::system();
    let rows = db.projects_with_activity()?;
    let mut moved = 0;
    for (project, to) in moves(&rows, &mut cache) {
        moved += db.move_project_sessions(project.id, &to)?;
    }

    let cold = Instant::now();
    let projects = present(db.projects_with_activity()?, &mut cache);
    let cold = cold.elapsed();
    let warm = Instant::now();
    let rows = db.projects_with_activity()?;
    let again = present(rows, &mut cache);
    let warm = warm.elapsed();
    assert_eq!(projects, again);

    let count =
        |reason: Option<HiddenReason>| projects.iter().filter(|p| p.hidden == reason).count();
    println!("folders before {before}, worktree sessions moved {moved}");
    println!(
        "main list {}, hidden {} (temporary {}, scratch {}, missing {})",
        count(None),
        projects.len() - count(None),
        count(Some(HiddenReason::Temporary)),
        count(Some(HiddenReason::Scratch)),
        count(Some(HiddenReason::Missing)),
    );
    println!(
        "list after a rescan (cold cache) {:.1} ms, warm {:.1} ms",
        cold.as_secs_f64() * 1e3,
        warm.as_secs_f64() * 1e3
    );
    Ok(())
}
