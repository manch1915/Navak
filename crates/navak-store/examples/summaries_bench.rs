//! Time of the session list over 5 000 sessions in a database file:
//! one page, a full walk over every page, and a search.
//!
//! `cargo run --release -p navak-store --example summaries_bench [db-path]`
//!
//! With a path the seeded database is kept there (for measuring the engine
//! on the same data); without one it lives in a temporary directory.

use std::error::Error;
use std::time::{Duration, Instant};

use navak_core::model::{AgentKind, AttentionReason, NewSession, SessionClass, SummaryOrder};
use navak_store::{Db, SummaryFilter};

const SESSIONS: usize = 5_000;
const RUNS: usize = 7;

fn main() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = match std::env::args().nth(1) {
        Some(path) => std::path::PathBuf::from(path),
        None => dir.path().join("navak.db"),
    };
    let mut db = Db::open(&path)?;
    let seeded = Instant::now();
    seed(&mut db)?;
    println!(
        "seeded {SESSIONS} sessions in {:.1} s into {}",
        seeded.elapsed().as_secs_f64(),
        path.display()
    );

    // `Some(false)` is the everyday list without the archive; `None` is all.
    for archived in [Some(false), None] {
        for order in [SummaryOrder::Activity, SummaryOrder::Created] {
            for limit in [500, 2_000] {
                let filter = SummaryFilter {
                    archived,
                    order,
                    limit,
                    ..SummaryFilter::default()
                };
                let first = median(|| page(&db, &filter).map(|_| ()))?;
                let walk = median(|| walk_rows(&db, &filter).map(|_| ()))?;
                let rows = walk_rows(&db, &filter)?;
                let view = if archived.is_some() { "active" } else { "all" };
                println!(
                    "{view}, {order:?}, {limit} per page: first page {}, all {rows} rows {}",
                    ms(first),
                    ms(walk)
                );
            }
        }
    }
    let search = median(|| {
        db.session_summaries(&SummaryFilter {
            query: Some("СБОРКА".to_owned()),
            ..SummaryFilter::default()
        })
        .map(|_| ())
        .map_err(Into::into)
    })?;
    println!("search over {SESSIONS} titles: {}", ms(search));
    Ok(())
}

fn seed(db: &mut Db) -> Result<(), Box<dyn Error>> {
    for i in 0..SESSIONS {
        let title = if i % 3 == 0 {
            format!("Починить сборку номер {i}")
        } else {
            format!("Fix the build number {i}")
        };
        let session = db.create_session(&NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: format!(r"C:\Projects\p{}", i % 40),
            title: Some(title),
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        })?;
        let at = 1_700_000_000_000 + i64::try_from(i)? * 1_000;
        db.touch_session(&session.id, at)?;
        if i % 10 == 0 {
            db.record_turn_end(
                &session.id,
                Some(&AttentionReason::TurnFinished),
                Some("Готово: тесты проходят"),
                at,
            )?;
        }
        if i % 7 == 0 {
            db.archive_session(&session.id)?;
        }
    }
    Ok(())
}

fn page(db: &Db, filter: &SummaryFilter) -> Result<usize, Box<dyn Error>> {
    Ok(db.session_summaries(filter)?.rows.len())
}

fn walk_rows(db: &Db, filter: &SummaryFilter) -> Result<usize, Box<dyn Error>> {
    let mut filter = filter.clone();
    let mut rows = 0;
    loop {
        let page = db.session_summaries(&filter)?;
        rows += page.rows.len();
        match page.next {
            Some(next) => filter.after = Some(next),
            None => return Ok(rows),
        }
    }
}

fn median(mut run: impl FnMut() -> Result<(), Box<dyn Error>>) -> Result<Duration, Box<dyn Error>> {
    let mut times = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let started = Instant::now();
        run()?;
        times.push(started.elapsed());
    }
    times.sort();
    Ok(times[RUNS / 2])
}

fn ms(time: Duration) -> String {
    format!("{:.2} ms", time.as_secs_f64() * 1000.0)
}
