//! The history index end to end: scan Claude Code transcripts, fold them into
//! the store, rescan.

// Helpers outside `#[test]` functions are not covered by `allow-unwrap-in-tests`;
// here a failure should fail the test just the same.
#![expect(clippy::unwrap_used, reason = "test helpers")]

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use navak_agents::claude::history::{self, TranscriptMeta};
use navak_core::model::{AgentKind, SessionOrigin};
use navak_store::{Db, HistoryRecord, ImportStats, SessionFilter};

/// The engine's conversion: a transcript without a recorded working directory
/// cannot be resumed in the right place, so it is not imported.
fn to_records(metas: &[TranscriptMeta]) -> Vec<HistoryRecord> {
    metas
        .iter()
        .filter_map(|m| {
            Some(HistoryRecord {
                agent: AgentKind::Claude,
                agent_session_id: m.agent_session_id.clone(),
                cwd: m.cwd.clone()?,
                title: m.title.clone().unwrap_or_default(),
                created_at: m.created_at.unwrap_or(m.mtime),
                last_activity_at: m.last_activity_at.unwrap_or(m.mtime),
                transcript_path: m.path.to_string_lossy().into_owned(),
                transcript_mtime: m.mtime,
                transcript_size: m.size,
            })
        })
        .collect()
}

fn index(db: &mut Db, dir: &Path) -> (history::ScanResult, ImportStats) {
    let known = db.transcript_stamps(AgentKind::Claude).unwrap();
    let scan = history::scan(dir, &known).unwrap();
    let stats = db.import_history(&to_records(&scan.changed)).unwrap();
    (scan, stats)
}

fn transcript(dir: &Path, project: &str, id: &str, text: &str, ts: &str) {
    let folder = dir.join(project);
    fs::create_dir_all(&folder).unwrap();
    let content = serde_json::to_string(text).unwrap();
    fs::write(
        folder.join(format!("{id}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":{content}}},\"timestamp\":\"{ts}\",\"cwd\":\"C:\\\\{project}\"}}\n"
        ),
    )
    .unwrap();
}

fn titles(db: &Db) -> Vec<String> {
    db.sessions(&SessionFilter::default())
        .unwrap()
        .into_iter()
        .map(|s| s.title)
        .collect()
}

#[test]
fn scan_import_and_rescan_should_touch_only_changed_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    transcript(root, "alpha", "s1", "first", "2026-01-01T00:00:00Z");
    transcript(root, "alpha", "s2", "second", "2026-01-02T00:00:00Z");
    transcript(root, "beta", "s3", "third", "2026-01-03T00:00:00Z");
    let mut db = Db::open_in_memory().unwrap();

    let (_, first) = index(&mut db, root);
    let after_first = titles(&db);
    let (rescan, second) = index(&mut db, root);

    let mut file = OpenOptions::new()
        .append(true)
        .open(root.join("alpha").join("s1.jsonl"))
        .unwrap();
    writeln!(
        file,
        r#"{{"type":"custom-title","customTitle":"renamed","timestamp":"2026-02-01T00:00:00Z"}}"#
    )
    .unwrap();
    drop(file);
    let (third_scan, third) = index(&mut db, root);

    assert_eq!(
        (
            first,
            after_first,
            rescan.changed.len(),
            rescan.unchanged.len(),
            second,
            third_scan.changed.len(),
            third,
            titles(&db),
        ),
        (
            ImportStats {
                inserted: 3,
                updated: 0,
                unchanged: 0
            },
            vec!["third".to_owned(), "second".to_owned(), "first".to_owned()],
            0,
            3,
            ImportStats::default(),
            1,
            ImportStats {
                inserted: 0,
                updated: 1,
                unchanged: 0
            },
            vec![
                "renamed".to_owned(),
                "third".to_owned(),
                "second".to_owned()
            ],
        )
    );
}

#[test]
fn imported_sessions_should_be_grouped_into_projects_by_cwd() {
    let dir = tempfile::tempdir().unwrap();
    transcript(dir.path(), "alpha", "s1", "a", "2026-01-01T00:00:00Z");
    transcript(dir.path(), "alpha", "s2", "b", "2026-01-01T00:00:00Z");
    transcript(dir.path(), "beta", "s3", "c", "2026-01-01T00:00:00Z");
    let mut db = Db::open_in_memory().unwrap();

    index(&mut db, dir.path());

    let mut names: Vec<_> = db.projects().unwrap().into_iter().map(|p| p.name).collect();
    names.sort();
    assert_eq!(names, ["alpha", "beta"]);
}

/// Runs against the real `~/.claude/projects` with an on-disk database.
/// Prints only counts and timings: titles and paths are private.
#[test]
#[ignore = "reads the real Claude Code history of this machine"]
fn real_history_index_timings() {
    let Some(projects) = history::default_projects_dir() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut db = Db::open(tmp.path().join("navak.db")).unwrap();

    let t = Instant::now();
    let cold = history::scan(&projects, &HashMap::new()).unwrap();
    let cold_scan = t.elapsed();
    let records = to_records(&cold.changed);
    let t = Instant::now();
    let imported = db.import_history(&records).unwrap();
    let import_time = t.elapsed();

    let t = Instant::now();
    let known = db.transcript_stamps(AgentKind::Claude).unwrap();
    let stamps_time = t.elapsed();
    let t = Instant::now();
    let warm = history::scan(&projects, &known).unwrap();
    let warm_scan = t.elapsed();
    let warm_import = db.import_history(&to_records(&warm.changed)).unwrap();

    let busiest = db
        .projects()
        .unwrap()
        .into_iter()
        .max_by_key(|p| {
            db.sessions(&SessionFilter {
                project: Some(p.id),
                limit: u32::MAX,
                ..SessionFilter::default()
            })
            .map_or(0, |s| s.len())
        })
        .map(|p| p.id);
    let filter = SessionFilter {
        project: busiest,
        origin: Some(SessionOrigin::Imported),
        query: Some("a".to_owned()),
        limit: 50,
        ..SessionFilter::default()
    };
    let t = Instant::now();
    let page = db.sessions(&filter).unwrap();
    let list_time = t.elapsed();
    let all = db
        .sessions(&SessionFilter {
            limit: u32::MAX,
            ..SessionFilter::default()
        })
        .unwrap();

    println!(
        "cold scan: {} transcripts in {cold_scan:?} ({} failed, {} without cwd)",
        cold.changed.len(),
        cold.failed.len(),
        cold.changed.len() - records.len()
    );
    println!("bulk upsert: {imported:?} in {import_time:?}");
    println!("stamps: {} in {stamps_time:?}", known.len());
    println!(
        "warm scan: {} changed, {} unchanged in {warm_scan:?}; upsert {warm_import:?}",
        warm.changed.len(),
        warm.unchanged.len()
    );
    println!(
        "filtered list (project + origin + title query, limit 50): {} rows in {list_time:?}; {} sessions total, {} projects",
        page.len(),
        all.len(),
        db.projects().unwrap().len()
    );
}
