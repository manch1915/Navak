//! 5.2: creating worktrees with the real git in a temporary repository.

use crate::common;

use std::fs;

use common::{Sandbox, write_in};
use navak_git::{CreateRequest, Error, SkipReason, State};

#[test]
fn a_worktree_should_get_its_branch_copies_and_shared_caches() {
    let sandbox = Sandbox::new();
    sandbox.write(".env", "TOKEN_NAME=x\n");
    sandbox.write("node_modules/pkg/index.js", "module.exports = 1;\n");
    let worktrees = sandbox.worktrees();

    let created = worktrees
        .create(
            &CreateRequest::new(&sandbox.repo, "s1", "fix-login")
                .copy_files([".env", "missing.txt"])
                .link_dirs(["node_modules", "absent_cache"]),
        )
        .unwrap();
    let wt = &created.worktree;

    // <data>\worktrees\<4 hex>\<repo>
    let bucket = wt.path.parent().unwrap();
    let bucket_name = bucket.file_name().unwrap().to_str().unwrap();
    assert_eq!(bucket_name.len(), 4);
    assert!(bucket_name.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(bucket.parent().unwrap(), sandbox.data.join("worktrees"));
    assert_eq!(wt.path.file_name().unwrap(), "repo");
    assert_eq!(wt.branch, "navak/s1-fix-login");
    assert_eq!(wt.state, State::Active);

    assert_eq!(
        sandbox
            .git_in(&wt.path, &["branch", "--show-current"])
            .trim(),
        "navak/s1-fix-login"
    );
    assert_eq!(
        fs::read_to_string(wt.path.join("a.txt")).unwrap(),
        "one\ntwo\nthree\nfour\nfive\n"
    );
    assert_eq!(
        fs::read_to_string(wt.path.join(".env")).unwrap(),
        "TOKEN_NAME=x\n"
    );
    assert!(navak_win::junction::is_link_dir(&wt.path.join("node_modules")).unwrap());
    assert_eq!(
        fs::read_to_string(wt.path.join("node_modules/pkg/index.js")).unwrap(),
        "module.exports = 1;\n"
    );
    let mut skipped: Vec<_> = created
        .skipped
        .iter()
        .map(|(p, r)| (p.as_git(), *r))
        .collect();
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        skipped,
        vec![
            ("absent_cache".to_owned(), SkipReason::Missing),
            ("missing.txt".to_owned(), SkipReason::Missing),
        ]
    );

    // Locked until the caller says the session started.
    let list = sandbox.git_in(&sandbox.repo, &["worktree", "list", "--porcelain"]);
    assert!(list.contains("locked"), "{list}");
    worktrees.unlock(wt).unwrap();
    let list = sandbox.git_in(&sandbox.repo, &["worktree", "list", "--porcelain"]);
    assert!(!list.contains("locked"), "{list}");

    // The main checkout is untouched.
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["status", "--porcelain"]),
        ""
    );
    assert_eq!(worktrees.list().unwrap(), vec![wt.clone()]);
}

#[test]
fn a_branch_should_never_be_taken_twice() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let first = worktrees
        .create(&CreateRequest::new(&sandbox.repo, "s1", "task"))
        .unwrap();

    let again = worktrees.create(&CreateRequest::new(&sandbox.repo, "s1", "task"));
    assert!(
        matches!(&again, Err(Error::BranchExists(b)) if b == "navak/s1-task"),
        "{again:?}"
    );
    assert_eq!(sandbox.buckets(), 1);

    // A branch made by hand with the same name is refused the same way.
    sandbox.git_in(&sandbox.repo, &["branch", "navak/s2-task"]);
    assert!(matches!(
        worktrees.create(&CreateRequest::new(&sandbox.repo, "s2", "task")),
        Err(Error::BranchExists(_))
    ));

    let second = worktrees
        .create(&CreateRequest::new(&sandbox.repo, "s3", "task"))
        .unwrap();
    assert_ne!(first.worktree.path, second.worktree.path);
    assert_ne!(first.worktree.branch, second.worktree.branch);
}

#[test]
fn outside_names_should_be_refused_before_anything_is_made() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let requests = [
        CreateRequest::new(&sandbox.repo, "../x", "task"),
        CreateRequest::new(&sandbox.repo, "s1", "-rf"),
        CreateRequest::new(&sandbox.repo, "s1", "a\nb"),
        CreateRequest::new(&sandbox.repo, "s1", "task").copy_files(["../secret.txt"]),
        CreateRequest::new(&sandbox.repo, "s1", "task").copy_files([r"C:\Windows\win.ini"]),
        CreateRequest::new(&sandbox.repo, "s1", "task").copy_files(["nul"]),
        CreateRequest::new(&sandbox.repo, "s1", "task").copy_files([".git/config"]),
        CreateRequest::new(&sandbox.repo, "s1", "task").link_dirs([r"\\server\share"]),
        CreateRequest::new(&sandbox.repo, "s1", "task").link_dirs(["a/../../b"]),
        CreateRequest::new(&sandbox.repo, "s1", "task").base("--output=x"),
        CreateRequest::new(&sandbox.repo, "s1", "task").base("HEAD\n--all"),
        CreateRequest::new(&sandbox.repo, "s1", "task").base("no-such-branch"),
    ];
    for request in &requests {
        let result = worktrees.create(request);
        assert!(
            matches!(result, Err(Error::InvalidInput { .. })),
            "{request:?}: {result:?}"
        );
    }
    assert!(!sandbox.data.exists());
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["branch", "--list", "navak/*"]),
        ""
    );
}

#[test]
fn a_folder_outside_a_repository_should_be_refused() {
    let sandbox = Sandbox::new();
    let plain = sandbox.dir.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let result = sandbox
        .worktrees()
        .create(&CreateRequest::new(&plain, "s1", "task"));
    // The temp folder may itself sit inside some repository on a developer machine; only
    // assert when git agrees it is not one.
    if sandbox
        .git_raw(&plain, &["rev-parse", "--show-toplevel"])
        .status
        .success()
    {
        return;
    }
    assert!(matches!(result, Err(Error::NotARepository)), "{result:?}");
}

#[test]
fn submodules_should_be_refused() {
    let sandbox = Sandbox::new();
    sandbox.write(
        ".gitmodules",
        "[submodule \"x\"]\n\tpath = x\n\turl = ./x\n",
    );
    sandbox.commit_all("modules");
    let result = sandbox
        .worktrees()
        .create(&CreateRequest::new(&sandbox.repo, "s1", "task"));
    assert!(matches!(result, Err(Error::Submodules)), "{result:?}");
}

#[test]
fn a_base_revision_should_be_used() {
    let sandbox = Sandbox::new();
    let first = sandbox
        .git_in(&sandbox.repo, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    sandbox.write("b.txt", "later\n");
    sandbox.commit_all("second");
    let created = sandbox
        .worktrees()
        .create(&CreateRequest::new(&sandbox.repo, "s1", "old").base("HEAD~1"))
        .unwrap();
    assert_eq!(created.worktree.base, first);
    assert!(!created.worktree.path.join("b.txt").exists());
}

#[test]
fn a_tracked_path_should_not_be_overwritten_by_a_copy_or_a_link() {
    let sandbox = Sandbox::new();
    sandbox.write("cache/keep.txt", "tracked\n");
    sandbox.commit_all("tracked cache");
    let created = sandbox
        .worktrees()
        .create(
            &CreateRequest::new(&sandbox.repo, "s1", "task")
                .copy_files(["a.txt"])
                .link_dirs(["cache"]),
        )
        .unwrap();
    let mut skipped: Vec<_> = created
        .skipped
        .iter()
        .map(|(p, r)| (p.as_git(), *r))
        .collect();
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        skipped,
        vec![
            ("a.txt".to_owned(), SkipReason::Exists),
            ("cache".to_owned(), SkipReason::Exists),
        ]
    );
    assert!(!navak_win::junction::is_link_dir(&created.worktree.path.join("cache")).unwrap());
}

#[test]
fn a_link_on_the_way_out_of_the_repository_should_not_be_followed() {
    let sandbox = Sandbox::new();
    // `outside` is not part of the repository; `escape` in the repository points to it.
    let outside = sandbox.dir.path().join("outside");
    write_in(&outside, "secret.txt", "do not copy\n");
    fs::create_dir(outside.join("cache")).unwrap();
    navak_win::junction::create(&sandbox.repo.join("escape"), &outside).unwrap();
    fs::write(
        sandbox.repo.join(".gitignore"),
        ".env\n/node_modules/\n/escape\n",
    )
    .unwrap();
    sandbox.commit_all("ignore escape");

    let created = sandbox
        .worktrees()
        .create(
            &CreateRequest::new(&sandbox.repo, "s1", "task")
                .copy_files(["escape/secret.txt"])
                .link_dirs(["escape", "escape/cache"]),
        )
        .unwrap();
    let mut skipped: Vec<_> = created
        .skipped
        .iter()
        .map(|(p, r)| (p.as_git(), *r))
        .collect();
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        skipped,
        vec![
            ("escape".to_owned(), SkipReason::WrongKind),
            ("escape/cache".to_owned(), SkipReason::Outside),
            ("escape/secret.txt".to_owned(), SkipReason::Outside),
        ]
    );
    assert!(!created.worktree.path.join("escape").exists());
    navak_win::junction::remove(&sandbox.repo.join("escape")).unwrap();
}

#[test]
fn two_sessions_in_one_repository_should_not_touch_each_other() {
    let sandbox = Sandbox::new();
    let worktrees = sandbox.worktrees();
    let one = worktrees
        .create(&CreateRequest::new(&sandbox.repo, "s1", "top"))
        .unwrap()
        .worktree;
    let two = worktrees
        .create(&CreateRequest::new(&sandbox.repo, "s2", "bottom"))
        .unwrap()
        .worktree;

    fs::write(one.path.join("a.txt"), "ONE\ntwo\nthree\nfour\nfive\n").unwrap();
    fs::write(two.path.join("a.txt"), "one\ntwo\nthree\nfour\nFIVE\n").unwrap();
    sandbox.git_in(&one.path, &["commit", "-q", "-am", "top"]);
    sandbox.git_in(&two.path, &["commit", "-q", "-am", "bottom"]);

    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["show", "navak/s1-top:a.txt"]),
        "ONE\ntwo\nthree\nfour\nfive\n"
    );
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["show", "navak/s2-bottom:a.txt"]),
        "one\ntwo\nthree\nfour\nFIVE\n"
    );
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["status", "--porcelain"]),
        ""
    );
    assert_eq!(
        fs::read_to_string(sandbox.repo.join("a.txt")).unwrap(),
        "one\ntwo\nthree\nfour\nfive\n"
    );
    assert_eq!(
        sandbox
            .git_in(&sandbox.repo, &["branch", "--show-current"])
            .trim(),
        "main"
    );
}

#[test]
fn paths_too_long_for_windows_should_be_refused_before_anything_is_made() {
    let sandbox = Sandbox::new();
    // The worktree is `<tmp>\data\worktrees\abcd\repo`, 20 characters longer than the
    // repository `<tmp>\repo`. A file at 250 characters in the repository lands at 270.
    let repo_len = sandbox.repo.as_os_str().len();
    let mut rel = String::new();
    while repo_len + 1 + rel.len() + 41 < 240 {
        if !rel.is_empty() {
            rel.push('/');
        }
        rel.push_str(&"d".repeat(40));
    }
    let fill = 250 - (repo_len + 1 + rel.len() + 1);
    rel.push('/');
    rel.push_str(&"f".repeat(fill));
    // Git needs long paths to add a file past 248-ish only on some versions; 250 is under
    // MAX_PATH, so this commit works without it.
    write_in(&sandbox.repo, &rel, "deep\n");
    sandbox.commit_all("deep file");

    let worktrees = sandbox.worktrees();
    let refused = worktrees.create(&CreateRequest::new(&sandbox.repo, "s1", "deep"));
    let Err(Error::PathTooLong(too_long)) = refused else {
        panic!("expected a refusal, got {refused:?}");
    };
    assert_eq!(too_long.file.as_deref(), Some(rel.as_str()));
    assert!(too_long.len >= 260);
    assert!(too_long.to_string().contains("core.longpaths"));
    assert_eq!(sandbox.buckets(), 0);
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["branch", "--list", "navak/*"]),
        ""
    );

    // With git's long paths on, the same worktree is made and flagged for a warning.
    sandbox.git_in(&sandbox.repo, &["config", "core.longpaths", "true"]);
    let created = worktrees
        .create(&CreateRequest::new(&sandbox.repo, "s1", "deep"))
        .unwrap();
    assert!(created.budget.over_max_path());
    assert!(created.worktree.path.join(&rel).exists());
}

#[test]
fn a_data_folder_too_deep_for_windows_should_be_refused() {
    let sandbox = Sandbox::new();
    let deep = sandbox.dir.path().join("x".repeat(240));
    let worktrees = navak_git::Worktrees::new(sandbox.git(), &deep);
    let refused = worktrees.create(&CreateRequest::new(&sandbox.repo, "s1", "task"));
    let Err(Error::PathTooLong(too_long)) = refused else {
        panic!("expected a refusal, got {refused:?}");
    };
    assert!(too_long.file.is_none());
    assert!(!deep.exists());
}

#[test]
fn a_copy_into_a_linked_folder_should_not_write_into_the_shared_cache() {
    let sandbox = Sandbox::new();
    // Through the junction the target is the source itself; the copy must not rewrite it.
    sandbox.write("node_modules/settings.json", "repo copy\n");
    let created = sandbox
        .worktrees()
        .create(
            &CreateRequest::new(&sandbox.repo, "s1", "task")
                .link_dirs(["node_modules"])
                .copy_files(["node_modules/settings.json"]),
        )
        .unwrap();
    let skipped: Vec<_> = created
        .skipped
        .iter()
        .map(|(p, r)| (p.as_git(), *r))
        .collect();
    assert_eq!(
        skipped,
        vec![("node_modules/settings.json".to_owned(), SkipReason::Exists)]
    );
    assert_eq!(
        fs::read_to_string(sandbox.repo.join("node_modules/settings.json")).unwrap(),
        "repo copy\n"
    );
}

#[test]
fn a_failure_after_the_checkout_should_take_everything_back() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let sandbox = Sandbox::new();
    sandbox.write(".env", "TOKEN_NAME=x\n");
    sandbox.write("node_modules/pkg/index.js", "y\n");
    // Another program holds the file to copy: the copy fails after `worktree add` and the
    // junction are done (links come before copies).
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(sandbox.repo.join(".env"))
        .unwrap();
    let result = sandbox.worktrees().create(
        &CreateRequest::new(&sandbox.repo, "s1", "task")
            .link_dirs(["node_modules"])
            .copy_files([".env"]),
    );
    drop(held);

    assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
    assert_eq!(sandbox.buckets(), 0);
    assert_eq!(sandbox.git_worktrees().len(), 1);
    assert_eq!(
        sandbox.git_in(&sandbox.repo, &["branch", "--list", "navak/*"]),
        ""
    );
    assert!(sandbox.repo.join("node_modules/pkg/index.js").exists());
}

#[test]
fn a_cache_folder_git_does_not_ignore_should_not_be_linked() {
    let sandbox = Sandbox::new();
    // `vendor` is not ignored: git would walk into a junction there and offer its files
    // for a commit.
    sandbox.write("vendor/lib.js", "x\n");
    sandbox.write("node_modules/pkg/index.js", "y\n");
    let created = sandbox
        .worktrees()
        .create(
            &CreateRequest::new(&sandbox.repo, "s1", "task").link_dirs(["vendor", "node_modules"]),
        )
        .unwrap();
    let skipped: Vec<_> = created
        .skipped
        .iter()
        .map(|(p, r)| (p.as_git(), *r))
        .collect();
    assert_eq!(skipped, vec![("vendor".to_owned(), SkipReason::NotIgnored)]);
    assert!(!created.worktree.path.join("vendor").exists());
    assert!(navak_win::junction::is_link_dir(&created.worktree.path.join("node_modules")).unwrap());
}
