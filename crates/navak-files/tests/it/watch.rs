//! 7.2: watching open directories on a real disk.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{project, rel, write};
use navak_files::{Change, Error, Watcher};

/// Generous: the test waits for a condition, this only stops a hung test.
const DEADLINE: Duration = Duration::from_secs(30);

fn watcher(root: navak_files::Root) -> (Watcher, mpsc::Receiver<Vec<Change>>) {
    let (tx, rx) = mpsc::channel();
    let watcher = Watcher::new(root, move |batch| {
        let _ = tx.send(batch);
    });
    (watcher, rx)
}

/// Waits until a batch mentions `name` in `dir`; `true` when it did.
fn wait_for(rx: &mpsc::Receiver<Vec<Change>>, dir: &str, name: &str) -> bool {
    let end = Instant::now() + DEADLINE;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let Ok(batch) = rx.recv_timeout(left) else {
            return false;
        };
        for change in batch {
            match change {
                Change::Entries { dir: d, names } if d == rel(dir) => {
                    if names.iter().any(|n| n == name) {
                        return true;
                    }
                }
                Change::Rescan { dir: d } if d == rel(dir) => return true,
                _ => {}
            }
        }
    }
    false
}

#[test]
fn a_new_file_in_a_watched_directory_should_be_reported() {
    let (dir, root) = project();
    write(dir.path(), "src/lib.rs", b"");
    let (mut watcher, rx) = watcher(root);
    assert!(!watcher.is_active());
    watcher.watch(&rel("src")).unwrap();
    watcher.watch(&rel("")).unwrap();
    watcher.watch(&rel("src")).unwrap();
    assert!(watcher.is_active());
    assert_eq!(watcher.watched(), vec![rel(""), rel("src")]);

    write(dir.path(), "src/new.rs", b"x");
    assert!(wait_for(&rx, "src", "new.rs"));
    write(dir.path(), "top.txt", b"x");
    assert!(wait_for(&rx, "", "top.txt"));
}

#[test]
fn the_git_directory_can_be_watched_for_head_and_index() {
    let (dir, root) = project();
    let (mut watcher, rx) = watcher(root);
    watcher.watch(&rel(".git")).unwrap();
    write(dir.path(), ".git/HEAD", b"ref: refs/heads/main\n");
    assert!(wait_for(&rx, ".git", "HEAD"));
}

#[test]
fn the_last_unwatch_should_stop_everything() {
    let (dir, root) = project();
    write(dir.path(), "a/x.txt", b"");
    write(dir.path(), "b/y.txt", b"");
    let (mut watcher, _rx) = watcher(root);
    watcher.watch(&rel("a")).unwrap();
    watcher.watch(&rel("b")).unwrap();
    watcher.unwatch(&rel("a"));
    assert!(watcher.is_active());
    watcher.unwatch(&rel("never-watched"));
    assert!(watcher.is_active());
    watcher.unwatch(&rel("b"));
    assert!(!watcher.is_active());
    assert!(watcher.watched().is_empty());
    // And it starts again.
    watcher.watch(&rel("a")).unwrap();
    assert!(watcher.is_active());
}

#[test]
fn files_links_and_missing_paths_should_not_be_watched() {
    let outside = tempfile::tempdir().unwrap();
    let (dir, root) = project();
    write(dir.path(), "file.txt", b"");
    navak_win::junction::create(&dir.path().join("link"), outside.path()).unwrap();
    let (mut watcher, _rx) = watcher(root);
    assert!(matches!(
        watcher.watch(&rel("file.txt")),
        Err(Error::NotADirectory)
    ));
    assert!(matches!(watcher.watch(&rel("link")), Err(Error::Link)));
    assert!(matches!(watcher.watch(&rel("gone")), Err(Error::NotFound)));
    assert!(!watcher.is_active(), "failed watches leave nothing running");
}

#[test]
fn removing_a_watched_directory_should_ask_for_a_rescan() {
    let (dir, root) = project();
    write(dir.path(), "tmp/a.txt", b"");
    let (mut watcher, rx) = watcher(root);
    watcher.watch(&rel("")).unwrap();
    watcher.watch(&rel("tmp")).unwrap();
    std::fs::remove_dir_all(dir.path().join("tmp")).unwrap();
    // The parent sees the name go; the directory itself may also report a rescan.
    assert!(wait_for(&rx, "", "tmp"));
}
