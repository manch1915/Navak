//! 6.2: staging, unstaging and discarding hunks and files against the real git.

#![allow(
    clippy::unwrap_used,
    reason = "helpers shared by the tests fail the test by panicking"
)]

use crate::common;

use std::fs;

use common::Sandbox;
use navak_git::{Action, Diff, DiffOptions, DiffTarget, Error, FileDiff, FileStatus, Part, Repo};

const TEN: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n";
const TWO_CHANGES: &str = "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\nFOURTEEN\n15\n";

const DISCARD: Action = Action::Discard { confirmed: true };

fn repo(sandbox: &Sandbox) -> Repo {
    Repo::open(sandbox.git(), &sandbox.repo).unwrap()
}

fn diff(repo: &Repo, target: DiffTarget) -> Diff {
    repo.diff(&target, &DiffOptions::default()).unwrap()
}

fn only(diff: &Diff, path: &str) -> FileDiff {
    diff.files
        .iter()
        .find(|f| f.path == path)
        .cloned()
        .unwrap_or_else(|| panic!("{path} missing"))
}

fn read(sandbox: &Sandbox, rel: &str) -> String {
    fs::read_to_string(sandbox.repo.join(rel)).unwrap()
}

/// `file.txt` committed with fifteen lines, then two far-apart lines changed.
fn two_hunks(path: &str) -> Sandbox {
    let sandbox = Sandbox::new();
    sandbox.write(path, TEN);
    sandbox.commit_all("numbers");
    sandbox.write(path, TWO_CHANGES);
    sandbox
}

#[test]
fn staging_one_hunk_should_leave_the_other_unstaged() {
    let path = "папка/мой файл.txt";
    let sandbox = two_hunks(path);
    let repo = repo(&sandbox);
    let file = only(&diff(&repo, DiffTarget::Unstaged), path);
    assert_eq!(file.hunks.len(), 2);
    repo.apply(&file, Part::Hunk(1), Action::Stage).unwrap();

    let staged = only(&diff(&repo, DiffTarget::Staged), path);
    assert_eq!(staged.hunks.len(), 1);
    assert!(staged.hunks[0].lines.iter().any(|l| l.text == "FOURTEEN"));
    let unstaged = only(&diff(&repo, DiffTarget::Unstaged), path);
    assert_eq!(unstaged.hunks.len(), 1);
    assert!(unstaged.hunks[0].lines.iter().any(|l| l.text == "TWO"));
    assert_eq!(read(&sandbox, path), TWO_CHANGES);
}

#[test]
fn unstaging_one_hunk_should_keep_it_in_the_working_tree() {
    let sandbox = two_hunks("file.txt");
    let repo = repo(&sandbox);
    sandbox.git_in(&sandbox.repo, &["add", "file.txt"]);
    let staged = only(&diff(&repo, DiffTarget::Staged), "file.txt");
    repo.apply(&staged, Part::Hunk(0), Action::Unstage).unwrap();
    let staged = only(&diff(&repo, DiffTarget::Staged), "file.txt");
    assert_eq!(staged.hunks.len(), 1);
    assert!(staged.hunks[0].lines.iter().any(|l| l.text == "FOURTEEN"));
    assert_eq!(read(&sandbox, "file.txt"), TWO_CHANGES);
}

#[test]
fn discarding_without_confirmation_should_change_nothing() {
    let sandbox = two_hunks("file.txt");
    sandbox.write("new.txt", "mine\n");
    let repo = repo(&sandbox);
    let all = diff(&repo, DiffTarget::Unstaged);
    for (path, part) in [
        ("file.txt", Part::Hunk(0)),
        ("file.txt", Part::File),
        ("new.txt", Part::File),
    ] {
        let result = repo.apply(
            &only(&all, path),
            part,
            Action::Discard { confirmed: false },
        );
        assert!(
            matches!(result, Err(Error::NotConfirmed)),
            "{path}: {result:?}"
        );
    }
    assert_eq!(read(&sandbox, "file.txt"), TWO_CHANGES);
    assert_eq!(read(&sandbox, "new.txt"), "mine\n");
}

#[test]
fn discarding_a_hunk_should_revert_only_it_and_keep_crlf() {
    let sandbox = Sandbox::new();
    let crlf = TEN.replace('\n', "\r\n");
    fs::write(sandbox.repo.join("crlf.txt"), &crlf).unwrap();
    sandbox.commit_all("crlf");
    fs::write(
        sandbox.repo.join("crlf.txt"),
        TWO_CHANGES.replace('\n', "\r\n"),
    )
    .unwrap();
    let repo = repo(&sandbox);
    let file = only(&diff(&repo, DiffTarget::Unstaged), "crlf.txt");
    repo.apply(&file, Part::Hunk(0), DISCARD).unwrap();
    let expected = TWO_CHANGES.replace("TWO", "2").replace('\n', "\r\n");
    assert_eq!(read(&sandbox, "crlf.txt"), expected);
}

#[test]
fn a_file_changed_after_the_diff_should_not_be_staged_or_discarded() {
    let sandbox = two_hunks("file.txt");
    let repo = repo(&sandbox);
    let file = only(&diff(&repo, DiffTarget::Unstaged), "file.txt");
    // Someone edits the file between showing the diff and pressing the button.
    let edited = TWO_CHANGES.replace("8\n", "EIGHT\n");
    sandbox.write("file.txt", &edited);

    for (part, action) in [
        (Part::Hunk(0), Action::Stage),
        (Part::Hunk(1), DISCARD),
        (Part::File, Action::Stage),
        (Part::File, DISCARD),
    ] {
        let result = repo.apply(&file, part, action);
        assert!(
            matches!(&result, Err(Error::Changed(p)) if p == "file.txt"),
            "{part:?} {action:?}: {result:?}"
        );
    }
    assert_eq!(read(&sandbox, "file.txt"), edited);
    assert!(diff(&repo, DiffTarget::Staged).files.is_empty());
}

#[test]
fn the_revision_should_hold_while_nothing_changes_and_move_with_an_edit() {
    let sandbox = two_hunks("file.txt");
    sandbox.write("bin.dat", "a\0b");
    let repo = repo(&sandbox);
    let first = diff(&repo, DiffTarget::Unstaged);
    let again = diff(&repo, DiffTarget::Unstaged);
    sandbox.write("file.txt", &TWO_CHANGES.replace("8\n", "EIGHT\n"));
    // Same length, same "binary" diff: only the fingerprint tells them apart.
    sandbox.write("bin.dat", "a\0c");
    let edited = diff(&repo, DiffTarget::Unstaged);

    for path in ["file.txt", "bin.dat"] {
        assert_eq!(
            only(&first, path).revision(),
            only(&again, path).revision(),
            "{path}"
        );
        assert_ne!(
            only(&first, path).revision(),
            only(&edited, path).revision(),
            "{path}"
        );
    }
}

#[test]
fn a_hunk_that_no_longer_applies_to_the_index_should_be_refused_by_the_check() {
    let sandbox = two_hunks("file.txt");
    let repo = repo(&sandbox);
    let file = only(&diff(&repo, DiffTarget::Unstaged), "file.txt");
    // The working tree is as shown, but the index moved on: the hunk's old side is gone.
    sandbox.git_in(&sandbox.repo, &["add", "file.txt"]);
    let result = repo.apply(&file, Part::Hunk(0), Action::Stage);
    assert!(matches!(result, Err(Error::Changed(_))), "{result:?}");
}

#[test]
fn a_staged_file_changed_in_the_index_should_not_be_unstaged() {
    let sandbox = two_hunks("file.txt");
    let repo = repo(&sandbox);
    sandbox.git_in(&sandbox.repo, &["add", "file.txt"]);
    let staged = only(&diff(&repo, DiffTarget::Staged), "file.txt");
    sandbox.write("file.txt", TEN);
    sandbox.git_in(&sandbox.repo, &["add", "file.txt"]);
    sandbox.write("file.txt", TWO_CHANGES);
    sandbox.git_in(&sandbox.repo, &["add", "file.txt"]);
    // Same content as shown: allowed.
    repo.apply(&staged, Part::File, Action::Unstage).unwrap();
    sandbox.git_in(&sandbox.repo, &["add", "file.txt"]);
    let staged = only(&diff(&repo, DiffTarget::Staged), "file.txt");
    sandbox.write("file.txt", "other\n");
    sandbox.git_in(&sandbox.repo, &["add", "file.txt"]);
    let result = repo.apply(&staged, Part::File, Action::Unstage);
    assert!(matches!(result, Err(Error::Changed(_))), "{result:?}");
}

#[test]
fn whole_files_should_stage_and_discard_new_deleted_and_modified() {
    let sandbox = two_hunks("file.txt");
    sandbox.write("новый файл.txt", "new\n");
    sandbox.write("doomed.txt", "bye\n");
    fs::remove_file(sandbox.repo.join("a.txt")).unwrap();
    let repo = repo(&sandbox);
    let all = diff(&repo, DiffTarget::Unstaged);

    repo.apply(&only(&all, "новый файл.txt"), Part::File, Action::Stage)
        .unwrap();
    repo.apply(&only(&all, "a.txt"), Part::File, Action::Stage)
        .unwrap();
    repo.apply(&only(&all, "file.txt"), Part::File, DISCARD)
        .unwrap();
    repo.apply(&only(&all, "doomed.txt"), Part::File, DISCARD)
        .unwrap();

    let staged = diff(&repo, DiffTarget::Staged);
    assert_eq!(only(&staged, "новый файл.txt").status, FileStatus::Added);
    assert_eq!(only(&staged, "a.txt").status, FileStatus::Deleted);
    assert_eq!(staged.files.len(), 2);
    assert_eq!(read(&sandbox, "file.txt"), TEN);
    assert!(!sandbox.repo.join("doomed.txt").exists());
    assert!(diff(&repo, DiffTarget::Unstaged).files.is_empty());
}

#[test]
fn a_staged_rename_should_unstage_both_paths() {
    let sandbox = Sandbox::new();
    sandbox.git_in(&sandbox.repo, &["mv", "a.txt", "b c.txt"]);
    let repo = repo(&sandbox);
    let renamed = only(&diff(&repo, DiffTarget::Staged), "b c.txt");
    assert!(matches!(renamed.status, FileStatus::Renamed(_)));
    let hunk = repo.apply(&renamed, Part::Hunk(0), Action::Unstage);
    assert!(matches!(hunk, Err(Error::InvalidInput { .. })), "{hunk:?}");
    repo.apply(&renamed, Part::File, Action::Unstage).unwrap();
    assert!(diff(&repo, DiffTarget::Staged).files.is_empty());
    assert!(sandbox.repo.join("b c.txt").exists());
}

#[test]
fn actions_that_do_not_fit_the_diff_should_be_refused() {
    let sandbox = two_hunks("file.txt");
    let repo = repo(&sandbox);
    let base = sandbox.git_in(&sandbox.repo, &["rev-parse", "HEAD"]);
    let unstaged = only(&diff(&repo, DiffTarget::Unstaged), "file.txt");
    let against_base = only(
        &diff(&repo, DiffTarget::Base(base.trim().to_owned())),
        "file.txt",
    );
    for (file, action) in [
        (&unstaged, Action::Unstage),
        (&against_base, Action::Stage),
        (&against_base, DISCARD),
    ] {
        let result = repo.apply(file, Part::Hunk(0), action);
        assert!(
            matches!(result, Err(Error::InvalidInput { .. })),
            "{result:?}"
        );
    }
    let missing = repo.apply(&unstaged, Part::Hunk(9), Action::Stage);
    assert!(
        matches!(missing, Err(Error::InvalidInput { .. })),
        "{missing:?}"
    );
    assert_eq!(read(&sandbox, "file.txt"), TWO_CHANGES);
}

#[test]
fn staging_a_binary_file_should_work_whole_but_not_by_hunk() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.repo.join("x.bin"), b"\0\x01").unwrap();
    sandbox.commit_all("bin");
    fs::write(sandbox.repo.join("x.bin"), b"\0\x02").unwrap();
    let repo = repo(&sandbox);
    let file = only(&diff(&repo, DiffTarget::Unstaged), "x.bin");
    let by_hunk = repo.apply(&file, Part::Hunk(0), Action::Stage);
    assert!(
        matches!(by_hunk, Err(Error::InvalidInput { .. })),
        "{by_hunk:?}"
    );
    repo.apply(&file, Part::File, Action::Stage).unwrap();
    assert_eq!(diff(&repo, DiffTarget::Staged).files.len(), 1);
}
