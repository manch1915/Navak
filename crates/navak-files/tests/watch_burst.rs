//! 7.2: a burst of 5 000 changes in a watched directory: bounded batches, bounded memory,
//! nothing lost (every name is reported or the directory is marked for a rescan).
//!
//! Its own test binary: the counting allocator sees every thread of the process.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

mod common;

use std::collections::HashSet;
use std::fs;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{project, rel};
use navak_files::{Change, DEBOUNCE, MAX_NAMES_PER_DIR, Watcher};
use navak_win::heap;

#[global_allocator]
static ALLOC: heap::Counting = heap::Counting;

const FILES: usize = 5_000;
/// Stops a hung test; the test itself waits for a condition.
const DEADLINE: Duration = Duration::from_secs(120);
/// Heap the watch may hold above the start, whatever the rate of events.
const HEAP_LIMIT: usize = 8 * 1024 * 1024;

#[test]
fn a_burst_of_5000_events_should_give_bounded_batches_and_memory() {
    let (dir, root) = project();
    let burst = dir.path().join("burst");
    fs::create_dir(&burst).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(root, move |batch| {
        let _ = tx.send(batch);
    });
    watcher.watch(&rel("burst")).unwrap();

    let base = heap::reset_peak();
    let started = Instant::now();
    for i in 0..FILES {
        fs::write(burst.join(format!("f{i:05}.txt")), b"x").unwrap();
    }

    let mut names = HashSet::new();
    let mut rescan = false;
    let mut batches = 0_usize;
    let end = started + DEADLINE;
    while !rescan && names.len() < FILES {
        let left = end
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("only {} names and no rescan", names.len()));
        let batch = rx.recv_timeout(left).unwrap();
        batches += 1;
        assert_eq!(batch.len(), 1, "one change per watched directory");
        for change in batch {
            match change {
                Change::Entries { dir, names: got } => {
                    assert_eq!(dir, rel("burst"));
                    assert!(got.len() <= MAX_NAMES_PER_DIR);
                    names.extend(got);
                }
                Change::Rescan { dir } => {
                    assert_eq!(dir, rel("burst"));
                    rescan = true;
                }
            }
        }
    }
    // Dropping the watcher joins its merging thread, so every batch is in the channel.
    drop(watcher);
    let elapsed = started.elapsed();
    let peak = heap::peak().saturating_sub(base);
    for batch in rx.try_iter() {
        batches += 1;
        assert_eq!(batch.len(), 1, "one change per watched directory");
    }
    eprintln!(
        "{FILES} files in {elapsed:?}: {batches} batches, {} names, rescan {rescan}, peak heap {peak} bytes",
        names.len()
    );

    // Batches are at least one merge window apart, so their number follows the time the
    // burst took, not the number of events.
    let windows = (elapsed.as_millis() / DEBOUNCE.as_millis()) as usize + 1;
    assert!(
        batches <= windows,
        "{batches} batches in {elapsed:?} (at most {windows})"
    );
    assert!(
        peak < HEAP_LIMIT,
        "peak heap {peak} bytes above the start during the burst"
    );
}
