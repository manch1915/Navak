//! 6.1: diffs of the working tree and the index against the real git.

#![allow(
    clippy::unwrap_used,
    reason = "helpers shared by the tests fail the test by panicking"
)]

use crate::common;

use std::fs;

use common::Sandbox;
use navak_git::{Content, DiffOptions, DiffTarget, FileDiff, FileStatus, LineKind, Repo};

fn repo(sandbox: &Sandbox) -> Repo {
    Repo::open(sandbox.git(), &sandbox.repo).unwrap()
}

fn file<'a>(files: &'a [FileDiff], path: &str) -> &'a FileDiff {
    files.iter().find(|f| f.path == path).unwrap_or_else(|| {
        panic!(
            "{path} not in {:?}",
            files.iter().map(|f| &f.path).collect::<Vec<_>>()
        )
    })
}

/// A repository with a Cyrillic path with spaces, a CRLF file, an empty file and a binary.
fn sample() -> Sandbox {
    let sandbox = Sandbox::new();
    sandbox.write("папка с пробелом/мой файл.txt", "один\nдва\nтри\n");
    fs::write(
        sandbox.repo.join("crlf.txt"),
        b"first\r\nsecond\r\nthird\r\n",
    )
    .unwrap();
    fs::write(sandbox.repo.join("bin.dat"), b"\0\x01\x02binary").unwrap();
    sandbox.write("empty.txt", "");
    sandbox.write("old name.txt", "keep 1\nkeep 2\nkeep 3\nkeep 4\nkeep 5\n");
    sandbox.commit_all("sample");
    sandbox
}

#[test]
fn unstaged_changes_should_split_into_files_hunks_and_numbered_lines() {
    let sandbox = sample();
    sandbox.write("папка с пробелом/мой файл.txt", "один\nДВА\nтри\n");
    fs::write(
        sandbox.repo.join("crlf.txt"),
        b"first\r\nSECOND\r\nthird\r\n",
    )
    .unwrap();
    fs::write(sandbox.repo.join("bin.dat"), b"\0\x01\x03binary").unwrap();
    fs::remove_file(sandbox.repo.join("a.txt")).unwrap();
    let diff = repo(&sandbox)
        .diff(&DiffTarget::Unstaged, &DiffOptions::default())
        .unwrap();
    assert!(!diff.truncated);

    let cyr = file(&diff.files, "папка с пробелом/мой файл.txt");
    assert_eq!(cyr.status, FileStatus::Modified);
    assert_eq!(cyr.content, Content::Text);
    assert_eq!(cyr.hunks.len(), 1);
    let lines = &cyr.hunks[0].lines;
    let removed = lines.iter().find(|l| l.kind == LineKind::Removed).unwrap();
    let added = lines.iter().find(|l| l.kind == LineKind::Added).unwrap();
    assert_eq!((removed.text.as_str(), removed.old_no), ("два", Some(2)));
    assert_eq!((added.text.as_str(), added.new_no), ("ДВА", Some(2)));

    let crlf = file(&diff.files, "crlf.txt");
    let added = crlf.hunks[0]
        .lines
        .iter()
        .find(|l| l.kind == LineKind::Added)
        .unwrap();
    assert_eq!(added.text, "SECOND");
    assert!(added.crlf);

    let bin = file(&diff.files, "bin.dat");
    assert_eq!(bin.content, Content::Binary);
    assert!(bin.hunks.is_empty());

    let gone = file(&diff.files, "a.txt");
    assert_eq!(gone.status, FileStatus::Deleted);
    assert_eq!(gone.hunks[0].lines.len(), 5);
}

#[test]
fn untracked_files_should_show_as_added_including_empty_and_binary() {
    let sandbox = sample();
    sandbox.write("новый файл.txt", "строка 1\nстрока 2");
    sandbox.write("пустой.txt", "");
    fs::write(sandbox.repo.join("new.bin"), b"a\0b").unwrap();
    sandbox.write(".env", "SECRET=1\n");
    let diff = repo(&sandbox)
        .diff(&DiffTarget::Unstaged, &DiffOptions::default())
        .unwrap();

    let new = file(&diff.files, "новый файл.txt");
    assert_eq!(new.status, FileStatus::Untracked);
    assert_eq!(new.hunks[0].new_lines, 2);
    assert!(new.hunks[0].lines[1].no_newline);
    let empty = file(&diff.files, "пустой.txt");
    assert_eq!(empty.content, Content::Text);
    assert!(empty.hunks.is_empty());
    assert_eq!(file(&diff.files, "new.bin").content, Content::Binary);
    assert!(
        diff.files.iter().all(|f| f.path != ".env"),
        "ignored file listed"
    );

    let without = repo(&sandbox)
        .diff(
            &DiffTarget::Unstaged,
            &DiffOptions::default().untracked(false),
        )
        .unwrap();
    assert!(without.files.is_empty());
}

#[test]
fn staged_changes_should_show_renames_and_new_empty_files() {
    let sandbox = sample();
    sandbox.git_in(&sandbox.repo, &["mv", "old name.txt", "новое имя.txt"]);
    sandbox.write(
        "новое имя.txt",
        "keep 1\nkeep 2\nkeep 3\nkeep 4\nchanged 5\n",
    );
    sandbox.write("added empty.txt", "");
    sandbox.git_in(&sandbox.repo, &["add", "-A"]);
    let diff = repo(&sandbox)
        .diff(&DiffTarget::Staged, &DiffOptions::default())
        .unwrap();
    let renamed = file(&diff.files, "новое имя.txt");
    assert!(matches!(renamed.status, FileStatus::Renamed(s) if s > 50));
    assert_eq!(renamed.old_path.as_deref(), Some("old name.txt"));
    assert_eq!(renamed.hunks.len(), 1);
    let empty = file(&diff.files, "added empty.txt");
    assert_eq!(empty.status, FileStatus::Added);
    assert!(empty.hunks.is_empty());
    assert_eq!(diff.files.len(), 2);
}

#[test]
fn a_file_over_the_limit_should_be_marked_truncated() {
    let sandbox = Sandbox::new();
    let before: String = (0..2000).map(|i| format!("line {i}\n")).collect();
    sandbox.write("big.txt", &before);
    sandbox.commit_all("big");
    let after: String = (0..2000)
        .map(|i| {
            if i % 10 == 0 {
                format!("changed {i}\n")
            } else {
                format!("line {i}\n")
            }
        })
        .collect();
    sandbox.write("big.txt", &after);
    sandbox.write("small.txt", "x\n");
    sandbox.git_in(&sandbox.repo, &["add", "small.txt"]);
    sandbox.write("small.txt", "y\n");
    let repo = repo(&sandbox);

    let diff = repo
        .diff(
            &DiffTarget::Unstaged,
            &DiffOptions::default().max_file_bytes(1000),
        )
        .unwrap();
    let big = file(&diff.files, "big.txt");
    assert!(big.truncated);
    assert!(!big.hunks.is_empty());
    assert!(big.hunks.len() < 200);
    assert!(!file(&diff.files, "small.txt").truncated);

    let diff = repo
        .diff(
            &DiffTarget::Unstaged,
            &DiffOptions::default().max_total_bytes(2000),
        )
        .unwrap();
    assert!(diff.truncated);
    assert!(file(&diff.files, "big.txt").truncated);
    assert!(file(&diff.files, "small.txt").truncated);
}

#[test]
fn a_big_untracked_file_should_be_listed_without_hunks() {
    let sandbox = Sandbox::new();
    sandbox.write("huge.txt", &"x\n".repeat(10_000));
    let diff = repo(&sandbox)
        .diff(
            &DiffTarget::Unstaged,
            &DiffOptions::default().max_file_bytes(1000),
        )
        .unwrap();
    let huge = file(&diff.files, "huge.txt");
    assert!(huge.truncated);
    assert!(huge.hunks.is_empty());
}

#[test]
fn a_diff_against_a_base_should_include_commits_and_the_working_tree() {
    let sandbox = Sandbox::new();
    let base = sandbox.git_in(&sandbox.repo, &["rev-parse", "HEAD"]);
    sandbox.write("committed.txt", "c\n");
    sandbox.commit_all("second");
    sandbox.write("a.txt", "one\ntwo\nthree\nfour\nFIVE\n");
    let diff = repo(&sandbox)
        .diff(
            &DiffTarget::Base(base.trim().to_owned()),
            &DiffOptions::default(),
        )
        .unwrap();
    let paths: Vec<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "committed.txt"]);
    assert!(
        repo(&sandbox)
            .diff(
                &DiffTarget::Base("--output=x".into()),
                &DiffOptions::default()
            )
            .is_err()
    );
}

#[test]
fn a_repository_without_commits_should_diff_its_index() {
    let sandbox = Sandbox::new();
    let fresh = sandbox.dir.path().join("fresh");
    fs::create_dir(&fresh).unwrap();
    sandbox.git_in(&fresh, &["init", "-q", "-b", "main"]);
    common::write_in(&fresh, "first.txt", "hello\n");
    sandbox.git_in(&fresh, &["add", "first.txt"]);
    let repo = Repo::open(sandbox.git(), &fresh).unwrap();
    let diff = repo
        .diff(&DiffTarget::Staged, &DiffOptions::default())
        .unwrap();
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].status, FileStatus::Added);
    assert_eq!(diff.files[0].hunks[0].lines[0].text, "hello");
}
