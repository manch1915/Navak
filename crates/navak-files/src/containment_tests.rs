//! A directory of the tree swapped for a junction while a call runs, and roots reached
//! through links: nothing outside the root may come back.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::path::BETWEEN_STEPS;
use crate::{Change, Content, GitMarks, ReadOptions, RelPath, Root, Watcher, list, read};

/// `proj/a/secret.txt` inside the root, `outside/secret.txt` and `outside/marker.txt`
/// beside it.
struct Layout {
    _dir: tempfile::TempDir,
    proj: PathBuf,
    outside: PathBuf,
}

fn layout() -> Layout {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj");
    let outside = dir.path().join("outside");
    fs::create_dir_all(proj.join("a")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(proj.join("a").join("secret.txt"), b"inside").unwrap();
    fs::write(outside.join("secret.txt"), b"outside").unwrap();
    fs::write(outside.join("marker.txt"), b"x").unwrap();
    Layout {
        _dir: dir,
        proj,
        outside,
    }
}

/// Between the check and the use, `proj/a` moves away and a junction to `outside` takes
/// its name. Failures are ignored: a call that holds the directory may stop the swap.
fn swap_on_next_step(proj: &Path, outside: &Path) {
    let a = proj.join("a");
    let moved = proj.join("a_moved");
    let outside = outside.to_path_buf();
    BETWEEN_STEPS.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            if fs::rename(&a, &moved).is_ok() {
                let _ = navak_win::junction::create(&a, &outside);
            }
        }));
    });
}

fn clear_hook() {
    BETWEEN_STEPS.with(|hook| *hook.borrow_mut() = None);
}

fn rel(text: &str) -> RelPath {
    RelPath::parse(text).unwrap()
}

#[test]
fn a_directory_swapped_for_a_junction_during_a_read_should_not_expose_outside_bytes() {
    let l = layout();
    let root = Root::new(&l.proj).unwrap();
    swap_on_next_step(&l.proj, &l.outside);

    let page = read(&root, &rel("a/secret.txt"), &ReadOptions::default());
    clear_hook();

    if let Ok(page) = &page {
        assert_eq!(
            page.content,
            Content::Text {
                encoding: crate::Encoding::Utf8 { bom: false },
                text: "inside".to_owned(),
                lossy: false,
            },
            "a file outside the root was read"
        );
    }
}

#[test]
fn a_directory_swapped_for_a_junction_during_a_listing_should_not_expose_outside_entries() {
    let l = layout();
    let root = Root::new(&l.proj).unwrap();
    swap_on_next_step(&l.proj, &l.outside);

    let page = list::<()>(&root, &rel("a"), None, 0, &GitMarks::new());
    clear_hook();

    if let Ok(page) = &page {
        let names: Vec<&str> = page.nodes.iter().map(|n| n.name.as_str()).collect();
        assert!(
            !names.contains(&"marker.txt"),
            "entries outside the root were listed: {names:?}"
        );
    }
}

#[test]
fn a_directory_swapped_for_a_junction_during_a_watch_should_not_report_outside_changes() {
    let l = layout();
    let root = Root::new(&l.proj).unwrap();
    let heard: Arc<Mutex<Vec<Change>>> = Arc::default();
    let mut watcher = Watcher::new(root, {
        let heard = Arc::clone(&heard);
        move |batch| heard.lock().unwrap().extend(batch)
    })
    .with_debounce(Duration::from_millis(20));
    swap_on_next_step(&l.proj, &l.outside);

    let watched = watcher.watch(&rel("a"));
    clear_hook();
    fs::write(l.outside.join("new-outside.txt"), b"x").unwrap();
    std::thread::sleep(Duration::from_millis(600));
    drop(watcher);

    let heard = heard.lock().unwrap().clone();
    let leaked = heard.iter().any(|change| {
        matches!(change, Change::Entries { names, .. } if names.iter().any(|n| n == "new-outside.txt"))
    });
    assert!(
        !leaked,
        "a change outside the root was reported ({watched:?}): {heard:?}"
    );
}

#[test]
fn a_root_reached_through_a_junction_should_be_refused() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir_all(&real).unwrap();
    let link = dir.path().join("link");
    navak_win::junction::create(&link, &real).unwrap();

    assert!(
        Root::new(&link).is_err(),
        "a junction was taken as the root"
    );
    assert!(Root::new(&real).is_ok(), "a plain folder is a root");
}

#[test]
fn a_root_whose_parent_became_a_junction_should_not_serve_other_files() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("parent");
    fs::create_dir_all(parent.join("proj")).unwrap();
    fs::write(parent.join("proj").join("mine.txt"), b"mine").unwrap();
    let root = Root::new(&parent.join("proj")).unwrap();
    // The parent moves away; a junction of the same name leads to another tree.
    let other = dir.path().join("other");
    fs::create_dir_all(other.join("proj")).unwrap();
    fs::write(other.join("proj").join("theirs.txt"), b"theirs").unwrap();
    fs::rename(&parent, dir.path().join("parent_moved")).unwrap();
    navak_win::junction::create(&parent, &other).unwrap();

    let page = list::<()>(&root, &RelPath::root(), None, 0, &GitMarks::new());
    let read_back = read(&root, &rel("theirs.txt"), &ReadOptions::default());

    if let Ok(page) = &page {
        let names: Vec<&str> = page.nodes.iter().map(|n| n.name.as_str()).collect();
        assert!(
            !names.contains(&"theirs.txt"),
            "another tree was listed: {names:?}"
        );
    }
    assert!(read_back.is_err(), "a file of another tree was read");
}

#[test]
fn a_held_root_should_not_move_and_a_root_swapped_before_holding_should_be_refused() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("parent");
    fs::create_dir_all(parent.join("proj")).unwrap();
    let root = Root::new(&parent.join("proj")).unwrap();

    let held = root.hold().unwrap();
    let moved_root = fs::rename(parent.join("proj"), parent.join("proj_moved"));
    let moved_parent = fs::rename(&parent, dir.path().join("parent_moved"));
    drop(held);
    assert!(moved_root.is_err(), "the held root was renamed");
    assert!(
        moved_parent.is_err(),
        "a part above the held root was renamed"
    );

    // Once let go, the parent moves and a junction of the same name leads elsewhere.
    let other = dir.path().join("other");
    fs::create_dir_all(other.join("proj")).unwrap();
    fs::rename(&parent, dir.path().join("parent_moved")).unwrap();
    navak_win::junction::create(&parent, &other).unwrap();
    assert!(
        matches!(root.hold(), Err(crate::Error::Link)),
        "a root reached through a junction was held"
    );
}
