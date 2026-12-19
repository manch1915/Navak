//! 9.1, 9.2: status, branches, log, commit and switching against the real git; the time
//! limit on every call.

#![allow(
    clippy::unwrap_used,
    reason = "helpers shared by the tests fail the test by panicking"
)]

use crate::common;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::Sandbox;
use navak_git::{Change, Error, Repo};

fn repo(sandbox: &Sandbox) -> Repo {
    Repo::open(sandbox.git(), &sandbox.repo).unwrap()
}

fn fresh(sandbox: &Sandbox) -> PathBuf {
    let dir = sandbox.dir.path().join("fresh repo");
    fs::create_dir(&dir).unwrap();
    sandbox.git_in(&dir, &["init", "-q", "-b", "main"]);
    dir
}

#[test]
fn status_should_list_cyrillic_and_spaced_paths_with_their_changes() {
    let sandbox = Sandbox::new();
    sandbox.write("мой файл.txt", "a\n");
    sandbox.write("old name.txt", "same content here\n");
    sandbox.commit_all("files");
    sandbox.write("мой файл.txt", "b\n");
    sandbox.git_in(&sandbox.repo, &["mv", "old name.txt", "новое имя.txt"]);
    sandbox.write("новая папка/x y.txt", "x\n");
    let status = repo(&sandbox).status().unwrap();

    assert_eq!(status.branch.head.as_deref(), Some("main"));
    assert_eq!(status.branch.oid.as_ref().map(String::len), Some(40));
    assert_eq!(status.branch.upstream, None);
    let find = |p: &str| {
        status
            .entries
            .iter()
            .find(|e| e.path == p)
            .unwrap_or_else(|| panic!("{p} in {:?}", status.entries))
    };
    let changed = find("мой файл.txt");
    assert_eq!(
        (changed.index, changed.worktree),
        (Change::Unmodified, Change::Modified)
    );
    let renamed = find("новое имя.txt");
    assert_eq!(renamed.index, Change::Renamed);
    assert_eq!(renamed.orig_path.as_deref(), Some("old name.txt"));
    assert_eq!(find("новая папка/").worktree, Change::Untracked);
    assert_eq!(status.entries.len(), 3);
}

#[test]
fn a_detached_head_should_have_no_branch_name() {
    let sandbox = Sandbox::new();
    sandbox.git_in(&sandbox.repo, &["checkout", "-q", "--detach"]);
    let status = repo(&sandbox).status().unwrap();
    assert_eq!(status.branch.head, None);
    assert!(status.branch.oid.is_some());
    assert!(status.is_clean());
}

#[test]
fn a_repository_without_commits_should_have_status_but_no_log_or_branches() {
    let sandbox = Sandbox::new();
    let dir = fresh(&sandbox);
    common::write_in(&dir, "новый.txt", "x\n");
    let repo = Repo::open(sandbox.git(), &dir).unwrap();
    let status = repo.status().unwrap();
    assert_eq!(status.branch.oid, None);
    assert_eq!(status.branch.head.as_deref(), Some("main"));
    assert_eq!(status.entries[0].path, "новый.txt");
    assert!(repo.log(10).unwrap().is_empty());
    assert!(repo.branches().unwrap().is_empty());
}

#[test]
fn a_directory_outside_any_repository_should_be_refused() {
    let sandbox = Sandbox::new();
    let plain = sandbox.dir.path().join("plain");
    fs::create_dir(&plain).unwrap();
    // The temp folder may itself sit inside some repository on a developer's machine;
    // only a clear answer either way is required.
    match Repo::open(sandbox.git(), &plain) {
        Err(Error::NotARepository) | Ok(_) => {}
        Err(other) => panic!("{other:?}"),
    }
    assert!(matches!(
        Repo::open(sandbox.git(), &plain.join("missing")),
        Err(Error::NotARepository)
    ));
}

#[test]
fn branches_and_log_should_list_what_git_has() {
    let sandbox = Sandbox::new();
    sandbox.write("b.txt", "b\n");
    sandbox.commit_all("второй коммит");
    let repo = repo(&sandbox);
    repo.create_branch("feat/x", None).unwrap();
    repo.create_branch("old", Some("HEAD~1")).unwrap();

    let branches = repo.branches().unwrap();
    let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["feat/x", "main", "old"]);
    assert!(branches[1].current);
    assert!(!branches[0].current);
    assert_ne!(branches[0].oid, branches[2].oid);

    let log = repo.log(5).unwrap();
    let subjects: Vec<&str> = log.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, ["второй коммит", "first"]);
    assert_eq!(log[0].author, "Test");
    assert!(log[0].time > 0);
    assert_eq!(repo.log(1).unwrap().len(), 1);
}

#[test]
fn bad_or_taken_branch_names_should_be_refused_before_git_runs() {
    let sandbox = Sandbox::new();
    let repo = repo(&sandbox);
    for bad in ["-f", "a b", "x\ny", "../x", "a..b"] {
        assert!(
            matches!(
                repo.create_branch(bad, None),
                Err(Error::InvalidInput { .. })
            ),
            "{bad:?}"
        );
        assert!(
            matches!(repo.switch(bad), Err(Error::InvalidInput { .. })),
            "{bad:?}"
        );
    }
    assert!(matches!(
        repo.create_branch("x", Some("--orphan")),
        Err(Error::InvalidInput { .. })
    ));
    assert!(matches!(
        repo.create_branch("main", None),
        Err(Error::BranchExists(_))
    ));
    assert!(matches!(repo.switch("nope"), Err(Error::NoSuchBranch(_))));
}

#[test]
fn a_commit_should_take_its_message_from_stdin_not_the_command_line() {
    let sandbox = Sandbox::new();
    let trace = sandbox.dir.path().join("trace.txt");
    let git = sandbox.git().env("GIT_TRACE", &trace);
    let repo = Repo::open(git, &sandbox.repo).unwrap();
    sandbox.write("b.txt", "b\n");
    sandbox.git_in(&sandbox.repo, &["add", "b.txt"]);
    let message = "Исправить вход marker-7f3a\n\n# kept line\nbody";
    let oid = repo.commit(message).unwrap();

    let head = sandbox.git_in(&sandbox.repo, &["rev-parse", "HEAD"]);
    assert_eq!(oid, head.trim());
    let stored = sandbox.git_in(&sandbox.repo, &["log", "-1", "--format=%B"]);
    assert_eq!(stored.trim_end(), message);
    let trace = fs::read_to_string(&trace).unwrap();
    assert!(trace.contains("commit"), "{trace}");
    assert!(trace.contains("--file=-"), "{trace}");
    assert!(
        !trace.contains("marker-7f3a"),
        "message on the command line: {trace}"
    );
}

#[test]
fn a_commit_with_nothing_staged_or_no_message_should_be_refused() {
    let sandbox = Sandbox::new();
    let repo = repo(&sandbox);
    sandbox.write("a.txt", "changed but not staged\n");
    assert!(matches!(repo.commit("msg"), Err(Error::NothingToCommit)));
    sandbox.git_in(&sandbox.repo, &["add", "a.txt"]);
    assert!(matches!(
        repo.commit("  \n "),
        Err(Error::InvalidInput { .. })
    ));
    assert!(matches!(
        repo.commit("a\0b"),
        Err(Error::InvalidInput { .. })
    ));
}

#[test]
fn the_first_commit_of_an_empty_repository_should_work() {
    let sandbox = Sandbox::new();
    let dir = fresh(&sandbox);
    common::write_in(&dir, "a.txt", "a\n");
    sandbox.git_in(&dir, &["add", "a.txt"]);
    let repo = Repo::open(sandbox.git(), &dir).unwrap();
    let oid = repo.commit("first").unwrap();
    assert_eq!(repo.status().unwrap().branch.oid, Some(oid));
}

#[test]
fn switching_should_move_head_and_refuse_to_overwrite_unsaved_changes() {
    let sandbox = Sandbox::new();
    let repo = repo(&sandbox);
    repo.create_branch("other", None).unwrap();
    repo.switch("other").unwrap();
    assert_eq!(repo.status().unwrap().branch.head.as_deref(), Some("other"));
    sandbox.write("a.txt", "changed on other\n");
    sandbox.commit_all("other change");
    repo.switch("main").unwrap();

    sandbox.write("a.txt", "unsaved\n");
    let result = repo.switch("other");
    match result {
        Err(Error::LocalChanges(files)) => assert_eq!(files, ["a.txt"]),
        other => panic!("{other:?}"),
    }
    assert_eq!(repo.status().unwrap().branch.head.as_deref(), Some("main"));
    assert_eq!(
        fs::read_to_string(sandbox.repo.join("a.txt")).unwrap(),
        "unsaved\n"
    );
}

#[test]
fn a_git_call_past_its_time_limit_should_be_stopped_with_its_hook() {
    let sandbox = Sandbox::new();
    let marker = sandbox.dir.path().join("hook-finished");
    let hook = format!(
        "#!/bin/sh\nsleep 4\necho done > '{}'\n",
        marker.to_string_lossy().replace('\\', "/")
    );
    fs::write(sandbox.repo.join(".git/hooks/pre-commit"), hook).unwrap();
    sandbox.write("b.txt", "b\n");
    sandbox.git_in(&sandbox.repo, &["add", "b.txt"]);
    let git = sandbox.git().commit_timeout(Duration::from_secs(1));
    let repo = Repo::open(git, &sandbox.repo).unwrap();

    let started = Instant::now();
    let result = repo.commit("waits for the hook");
    assert!(
        matches!(
            &result,
            Err(Error::CommitTimeout {
                seconds: 1,
                lock_left: None
            })
        ),
        "{result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    // Had the hook survived, it would have written the marker by now.
    std::thread::sleep(Duration::from_secs(6));
    assert!(
        !marker.exists(),
        "the hook kept running after the time limit"
    );
    assert_eq!(
        sandbox
            .git_in(&sandbox.repo, &["log", "--format=%s"])
            .trim(),
        "first"
    );
}

#[test]
fn a_commit_stopped_by_its_time_limit_should_not_leave_the_index_locked() {
    let sandbox = Sandbox::new();
    // A lint-staged style hook: its own `git add` holds the index lock while a slow clean
    // filter runs, so the time limit ends the tree with the lock taken.
    fs::write(
        sandbox.repo.join(".git/hooks/pre-commit"),
        "#!/bin/sh\necho s > slow.txt\ngit -c filter.slow.clean='sleep 6; cat' add slow.txt\n",
    )
    .unwrap();
    fs::write(
        sandbox.repo.join(".git/info/attributes"),
        "slow.txt filter=slow\n",
    )
    .unwrap();
    sandbox.write("b.txt", "b\n");
    sandbox.git_in(&sandbox.repo, &["add", "b.txt"]);
    // The old single limit set as well: a commit now goes by its own one.
    let git = sandbox
        .git()
        .timeout(Duration::from_secs(1))
        .commit_timeout(Duration::from_secs(1));
    let repo = Repo::open(git, &sandbox.repo).unwrap();

    let result = repo.commit("waits for the hook");
    assert!(
        matches!(
            &result,
            Err(Error::CommitTimeout {
                seconds: 1,
                lock_left: None
            })
        ),
        "{result:?}"
    );
    let lock = sandbox.repo.join(".git/index.lock");
    assert!(
        !lock.exists(),
        "the stopped commit left {} behind",
        lock.display()
    );
    // The repository stays usable without a hand-made cleanup.
    sandbox.write("c.txt", "c\n");
    sandbox.git_in(&sandbox.repo, &["add", "c.txt"]);
    let message = result.unwrap_err().to_string();
    assert!(
        message.contains("before the commit") && message.contains("1 s"),
        "{message}"
    );
}

#[test]
fn a_lock_from_before_the_commit_should_be_left_alone() {
    let sandbox = Sandbox::new();
    fs::write(
        sandbox.repo.join(".git/hooks/pre-commit"),
        "#!/bin/sh\nsleep 6\n",
    )
    .unwrap();
    sandbox.write("b.txt", "b\n");
    sandbox.git_in(&sandbox.repo, &["add", "b.txt"]);
    // Another git's lock, there before the commit starts.
    let lock = sandbox.repo.join(".git/index.lock");
    fs::write(&lock, b"").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let git = sandbox.git().commit_timeout(Duration::from_secs(1));
    let repo = Repo::open(git, &sandbox.repo).unwrap();

    let result = repo.commit("meets a lock");
    assert!(result.is_err(), "{result:?}");
    assert!(lock.exists(), "a lock the commit did not make was removed");
    if let Err(Error::CommitTimeout { lock_left, .. }) = &result {
        assert!(
            lock_left
                .as_deref()
                .is_some_and(|left| left.ends_with(".git/index.lock")),
            "{lock_left:?}"
        );
    }
}
