//! 5.3: reports of unsaved work, removal, leftovers, the start-up sweep and `keep_count`.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::fs;
use std::os::windows::fs::OpenOptionsExt as _;

use common::Sandbox;
use navak_git::{
    CreateRequest, Error, ProcessesStopped, RECORD_FILE, Removal, RemoveOptions, State, Worktree,
};

fn create(sandbox: &Sandbox, id: &str) -> Worktree {
    sandbox
        .worktrees()
        .create(&CreateRequest::new(&sandbox.repo, id, "task").link_dirs(["node_modules"]))
        .unwrap()
        .worktree
}

fn stopped() -> ProcessesStopped {
    ProcessesStopped::confirmed()
}

#[test]
fn removing_a_worktree_should_leave_the_junction_target_whole() {
    let sandbox = Sandbox::new();
    sandbox.write("node_modules/pkg/index.js", "module.exports = 1;\n");
    sandbox.write("node_modules/.bin/tool.cmd", "@echo off\n");
    let worktrees = sandbox.worktrees();
    let wt = create(&sandbox, "s1");
    assert!(navak_win::junction::is_link_dir(&wt.path.join("node_modules")).unwrap());

    let pending = worktrees.pending(&wt).unwrap();
    assert!(pending.is_empty(), "{pending:?}");

    let removal = worktrees
        .remove(&wt, RemoveOptions::clean_only(), stopped())
        .unwrap();
    assert_eq!(removal, Removal::Removed { branch_kept: false });

    assert_eq!(
        fs::read_to_string(sandbox.repo.join("node_modules/pkg/index.js")).unwrap(),
        "module.exports = 1;\n"
    );
    assert!(sandbox.repo.join("node_modules/.bin/tool.cmd").exists());
    assert!(!wt.bucket.exists());
    assert_eq!(sandbox.git_worktrees().len(), 1);
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["branch", "--list", "navak/*"]),
        ""
    );
    assert!(worktrees.list().unwrap().is_empty());
}

#[test]
fn a_forced_removal_should_still_leave_the_junction_target_whole() {
    let sandbox = Sandbox::new();
    sandbox.write("node_modules/pkg/index.js", "module.exports = 1;\n");
    let worktrees = sandbox.worktrees();
    let wt = create(&sandbox, "s1");
    fs::write(wt.path.join("scratch.txt"), "x").unwrap();

    let removal = worktrees
        .remove(&wt, RemoveOptions::force(), stopped())
        .unwrap();
    assert!(matches!(removal, Removal::Removed { .. }));
    assert!(sandbox.repo.join("node_modules/pkg/index.js").exists());
    assert!(!wt.path.exists());
}

#[test]
fn unsaved_work_should_be_reported_and_block_removal_unless_forced() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let wt = create(&sandbox, "s1");
    fs::write(wt.path.join("b.txt"), "new\n").unwrap();
    sandbox.git_in(&wt.path, &["add", "b.txt"]);
    sandbox.git_in(&wt.path, &["commit", "-q", "-m", "local work"]);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    fs::write(wt.path.join("notes.md"), "untracked\n").unwrap();
    fs::write(wt.path.join(".env"), "ignored\n").unwrap();

    let pending = worktrees.pending(&wt).unwrap();
    assert_eq!(pending.changed, vec!["a.txt".to_owned()]);
    assert_eq!(pending.untracked, vec!["notes.md".to_owned()]);
    assert_eq!(pending.unpushed.len(), 1);
    assert_eq!(pending.unpushed[0].subject, "local work");
    assert!(pending.has_unique_commits);

    let refused = worktrees.remove(&wt, RemoveOptions::clean_only(), stopped());
    let Err(Error::NotClean(report)) = refused else {
        panic!("expected a refusal, got {refused:?}");
    };
    assert_eq!(report.changed_total, 1);
    assert_eq!(report.untracked_total, 1);
    assert!(wt.path.join("notes.md").exists());
    assert_eq!(worktrees.list().unwrap().len(), 1);

    let removal = worktrees
        .remove(&wt, RemoveOptions::force(), stopped())
        .unwrap();
    // The commit lives on in its branch.
    assert_eq!(removal, Removal::Removed { branch_kept: true });
    assert!(!wt.path.exists());
    assert_eq!(
        sandbox.git_in(
            &sandbox.repo,
            &["log", "-1", "--format=%s", "navak/s1-task"]
        ),
        "local work\n"
    );
}

#[test]
fn commits_alone_should_not_block_removal_and_keep_the_branch() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let wt = create(&sandbox, "s1");
    fs::write(wt.path.join("a.txt"), "committed\n").unwrap();
    sandbox.git_in(&wt.path, &["commit", "-q", "-am", "work"]);

    let removal = worktrees
        .remove(&wt, RemoveOptions::clean_only(), stopped())
        .unwrap();
    assert_eq!(removal, Removal::Removed { branch_kept: true });

    // Once merged into main the commits are found elsewhere and the next removal of a
    // worktree on that branch would delete it; here: merging and removing another.
    sandbox.git_in(
        &sandbox.repo,
        &["merge", "-q", "--ff-only", "navak/s1-task"],
    );
    let other = create(&sandbox, "s2");
    let removal = worktrees
        .remove(&other, RemoveOptions::clean_only(), stopped())
        .unwrap();
    assert_eq!(removal, Removal::Removed { branch_kept: false });
}

#[test]
fn a_held_file_should_leave_a_leftover_that_the_next_start_removes() {
    let sandbox = Sandbox::new();
    sandbox.write("node_modules/pkg/index.js", "module.exports = 1;\n");
    let worktrees = sandbox.worktrees();
    let wt = create(&sandbox, "s1");

    // A process of the session that did not let go of an ignored build output: no sharing
    // at all. (A tracked file held like this shows as changed and blocks removal earlier.)
    fs::write(wt.path.join(".env"), "built\n").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(wt.path.join(".env"))
        .unwrap();
    let removal = worktrees
        .remove(&wt, RemoveOptions::clean_only(), stopped())
        .unwrap();
    assert!(matches!(removal, Removal::Deferred { .. }), "{removal:?}");
    assert!(wt.path.join(".env").exists());
    // The junction went first, so nothing behind it is at risk.
    assert!(!wt.path.join("node_modules").exists());
    assert!(sandbox.repo.join("node_modules/pkg/index.js").exists());

    // Still held at the next start: stays a leftover.
    let report = worktrees.sweep().unwrap();
    assert_eq!(report.leftovers.len(), 1, "{report:?}");
    assert!(wt.bucket.exists());

    drop(held);
    let report = worktrees.sweep().unwrap();
    assert_eq!(report.finished, vec![wt.path.clone()], "{report:?}");
    assert!(report.leftovers.is_empty());
    assert!(!wt.bucket.exists());
    assert_eq!(sandbox.git_worktrees().len(), 1);
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["branch", "--list", "navak/*"]),
        ""
    );
    assert!(sandbox.repo.join("node_modules/pkg/index.js").exists());
}

/// A removal that a held file stopped, with `before` written ahead of the decision; the
/// worktree and the still-open handle come back.
fn failed_removal(
    sandbox: &Sandbox,
    options: RemoveOptions,
    before: Option<&str>,
) -> (Worktree, fs::File) {
    let worktrees = sandbox.worktrees();
    let wt = create(sandbox, "s1");
    if let Some(name) = before {
        fs::write(wt.path.join(name), "before the decision\n").unwrap();
    }
    fs::write(wt.path.join(".env"), "built\n").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(wt.path.join(".env"))
        .unwrap();
    let removal = worktrees.remove(&wt, options, stopped()).unwrap();
    assert!(matches!(removal, Removal::Deferred { .. }), "{removal:?}");
    assert!(wt.path.is_dir());
    (wt, held)
}

#[test]
fn a_file_written_after_a_failed_removal_should_stop_the_sweep() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let (wt, held) = failed_removal(&sandbox, RemoveOptions::clean_only(), None);

    // The owner edits the leftover by hand before the next start.
    fs::write(wt.path.join("notes.md"), "written by hand\n").unwrap();
    drop(held);
    let report = worktrees.sweep().unwrap();

    assert_eq!(
        fs::read_to_string(wt.path.join("notes.md")).ok().as_deref(),
        Some("written by hand\n"),
        "the sweep removed a file written after the decision: {report:?}"
    );
    assert!(report.finished.is_empty(), "{report:?}");
    let listed = worktrees.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, State::Active);
}

#[test]
fn a_file_written_after_a_failed_forced_removal_should_stop_the_sweep() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let (wt, held) = failed_removal(&sandbox, RemoveOptions::force(), Some("scratch.txt"));

    fs::write(wt.path.join("notes.md"), "written by hand\n").unwrap();
    drop(held);
    let report = worktrees.sweep().unwrap();

    assert_eq!(
        fs::read_to_string(wt.path.join("notes.md")).ok().as_deref(),
        Some("written by hand\n"),
        "the sweep removed a file written after the decision: {report:?}"
    );
    assert!(report.finished.is_empty(), "{report:?}");
    let listed = worktrees.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, State::Active);
    // A later removal starts from the owner's choice again, not from the old force.
    let refused = worktrees.remove(&listed[0], RemoveOptions::clean_only(), stopped());
    assert!(refused.is_err(), "{refused:?}");
    assert!(wt.path.join("notes.md").exists());
}

#[test]
fn a_whole_worktree_with_unsaved_files_should_not_be_removed_by_the_sweep() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let wt = create(&sandbox, "s1");
    // A removal that stopped before git touched the checkout (a junction that would not
    // go, say), with the owner's edits made afterwards.
    let record = wt.bucket.join(RECORD_FILE);
    let text = fs::read_to_string(&record).unwrap();
    fs::write(&record, text.replace("\"active\"", "\"removing\"")).unwrap();
    fs::write(wt.path.join("a.txt"), "edited by hand\n").unwrap();
    fs::write(wt.path.join("notes.md"), "written by hand\n").unwrap();

    let report = worktrees.sweep().unwrap();

    assert_eq!(
        fs::read_to_string(wt.path.join("notes.md")).ok().as_deref(),
        Some("written by hand\n"),
        "the sweep removed unsaved files: {report:?}"
    );
    assert_eq!(
        fs::read_to_string(wt.path.join("a.txt")).unwrap(),
        "edited by hand\n"
    );
    assert!(report.finished.is_empty(), "{report:?}");
    assert_eq!(worktrees.list().unwrap()[0].state, State::Active);
    assert_eq!(sandbox.git_worktrees().len(), 2);
}

#[test]
fn a_forced_removal_with_nothing_new_should_still_be_finished_by_the_sweep() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let (wt, held) = failed_removal(&sandbox, RemoveOptions::force(), Some("scratch.txt"));

    drop(held);
    let report = worktrees.sweep().unwrap();

    assert_eq!(report.finished, vec![wt.path.clone()], "{report:?}");
    assert!(!wt.bucket.exists());
}

#[test]
fn the_sweep_should_finish_a_crashed_creation_and_a_folder_deleted_by_hand() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let crashed = create(&sandbox, "s1");
    let deleted = create(&sandbox, "s2");
    let alive = create(&sandbox, "s3");

    // Creation that never finished: the record still says so.
    let record = crashed.bucket.join(RECORD_FILE);
    let text = fs::read_to_string(&record).unwrap();
    fs::write(&record, text.replace("\"active\"", "\"creating\"")).unwrap();
    // A checkout removed in Explorer; git still lists it until a prune.
    sandbox.git_in(
        &sandbox.repo,
        &["worktree", "unlock", deleted.path.to_str().unwrap()],
    );
    fs::remove_dir_all(&deleted.path).unwrap();
    // Something under the root that is not ours.
    let stranger = sandbox.data.join("worktrees").join("zzzz");
    fs::create_dir(&stranger).unwrap();
    let odd = sandbox.data.join("worktrees").join("abcd");
    fs::create_dir(&odd).unwrap();
    fs::write(odd.join(RECORD_FILE), "{ not json").unwrap();

    let report = worktrees.sweep().unwrap();
    let mut finished = report.finished.clone();
    finished.sort();
    let mut expected = vec![crashed.path.clone(), deleted.path];
    expected.sort();
    assert_eq!(finished, expected, "{report:?}");
    assert_eq!(report.unknown, vec![odd.clone()]);
    assert_eq!(report.pruned, vec![crashed.repo]);
    assert!(stranger.exists());
    assert!(odd.exists());
    assert!(alive.path.exists());
    assert_eq!(sandbox.git_worktrees().len(), 2);
    assert_eq!(
        sandbox
            .git_in(&sandbox.repo, &["branch", "--list", "navak/*"])
            .trim(),
        "+ navak/s3-task"
    );
}

#[test]
fn keep_count_should_keep_sessions_in_use_and_the_newest() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let oldest = create(&sandbox, "s1");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let dirty = create(&sandbox, "s2");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let clean = create(&sandbox, "s3");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let newest = create(&sandbox, "s4");
    fs::write(dirty.path.join("work.txt"), "x").unwrap();

    // Keep 2: the oldest is in use, so one slot is left for the newest.
    let plan = worktrees
        .plan_cleanup(2, std::slice::from_ref(&oldest.path))
        .unwrap();
    let removable: Vec<_> = plan.removable.iter().map(|c| &c.worktree.path).collect();
    let owner: Vec<_> = plan.needs_owner.iter().map(|c| &c.worktree.path).collect();
    assert_eq!(removable, vec![&clean.path]);
    assert_eq!(owner, vec![&dirty.path]);
    assert_eq!(plan.needs_owner[0].pending.untracked, vec!["work.txt"]);

    // Planning removes nothing.
    for wt in [&oldest, &dirty, &clean, &newest] {
        assert!(wt.path.exists());
    }
    let plan = worktrees.plan_cleanup(15, &[]).unwrap();
    assert!(plan.removable.is_empty() && plan.needs_owner.is_empty());
}
