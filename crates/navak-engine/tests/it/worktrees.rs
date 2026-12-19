//! Worktrees of sessions and the `git.*` methods end to end: the real engine, the fake
//! agent, the system git in a throwaway repository with the user's configuration shut out.

#![allow(
    clippy::unwrap_used,
    reason = "helpers shared by the tests fail the test by panicking"
)]

use crate::common;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use common::{TestEnv, stdout, wait_item};
use navak_core::model::{HunkMark, NewSession, QueueStatus, SessionId};
use navak_core::review::{LineComment, LineSide};
use navak_ipc::{
    ApplyAction, Client, ClientError, DiffTarget, ErrorCode, GitApply, GitChange, GitDiff,
    GitDiffQuery, NewWorktree, OpenTerminal, RemovalOutcome, RemoveWorktree, TerminalShell,
};

const TEN: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n";
const TWO_CHANGES: &str = "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\nFOURTEEN\n15\n";

/// The test's git environment: no global or system configuration, a fixed identity.
fn isolate(env: &mut TestEnv) {
    let global = env.home().join("gitconfig");
    std::fs::write(&global, b"").unwrap();
    for (key, value) in [
        ("GIT_CONFIG_GLOBAL", global.display().to_string()),
        ("GIT_CONFIG_NOSYSTEM", "1".to_owned()),
        ("GIT_AUTHOR_NAME", "Test".to_owned()),
        ("GIT_AUTHOR_EMAIL", "test@example.invalid".to_owned()),
        ("GIT_COMMITTER_NAME", "Test".to_owned()),
        ("GIT_COMMITTER_EMAIL", "test@example.invalid".to_owned()),
        ("LC_ALL", "C".to_owned()),
    ] {
        env.extra_env.push((key.to_owned(), value));
    }
}

/// Runs git with the test's environment; asserts success and returns stdout.
fn git(env: &TestEnv, cwd: &Path, args: &[&str]) -> String {
    let mut command = navak_win::spawn::command("git");
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .envs(env.extra_env.iter().map(|(k, v)| (k, v)));
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A repository with `a.txt` (fifteen lines) committed on `main`.
fn repository(env: &TestEnv) -> PathBuf {
    let repo = env.home().join("репозиторий");
    std::fs::create_dir_all(&repo).unwrap();
    git(env, &repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), TEN).unwrap();
    git(env, &repo, &["add", "-A"]);
    git(env, &repo, &["commit", "-q", "-m", "first"]);
    repo
}

fn session_in(env: &TestEnv, dir: &Path) -> NewSession {
    let mut new = env.new_session();
    new.cwd = dir.display().to_string();
    new
}

async fn diff(client: &Client, id: &SessionId, target: DiffTarget) -> GitDiff {
    client
        .git_diff(GitDiffQuery {
            session_id: id.clone(),
            target,
            base: None,
            untracked: None,
        })
        .await
        .unwrap()
}

fn apply(id: &SessionId, diff: &GitDiff, path: &str, hunk: Option<u32>) -> GitApply {
    let file = diff.files.iter().find(|f| f.path == path).unwrap();
    GitApply {
        session_id: id.clone(),
        target: diff.target,
        path: path.to_owned(),
        hunk,
        revision: file.revision.clone(),
        action: ApplyAction::Stage,
        confirmed: false,
    }
}

fn code(result: Result<(), ClientError>) -> Option<ErrorCode> {
    match result {
        Err(ClientError::Rpc(err)) => Some(err.code),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_sessions_in_two_worktrees_should_keep_apart_and_leave_the_main_copy_alone() {
    let mut env = TestEnv::new("git-worktrees");
    isolate(&mut env);
    let repo = repository(&env);
    env.start_engine().await;
    let client = env.client().await;

    let mut sessions = Vec::new();
    for slug in ["one", "two"] {
        let session = client
            .create_session_in_worktree(
                session_in(&env, &repo),
                NewWorktree {
                    slug: Some(slug.to_owned()),
                    ..NewWorktree::default()
                },
            )
            .await
            .unwrap();
        sessions.push(session);
    }
    let (one, two) = (&sessions[0], &sessions[1]);
    let (wt_one, wt_two) = (one.worktree.clone().unwrap(), two.worktree.clone().unwrap());
    assert_eq!(one.cwd, wt_one.path);
    assert_ne!(one.cwd, two.cwd);
    assert!(Path::new(&one.cwd).starts_with(env.home().join("data").join("worktrees")));
    assert!(wt_one.branch.starts_with("navak/") && wt_one.branch.ends_with("-one"));

    let first = client
        .send(one.id.clone(), "append:a.txt:from-one", false)
        .await
        .unwrap();
    let second = client
        .send(two.id.clone(), "append:a.txt:from-two", false)
        .await
        .unwrap();
    wait_item(&client, &one.id, first.id, QueueStatus::Done).await;
    wait_item(&client, &two.id, second.id, QueueStatus::Done).await;

    let read = |dir: &str| std::fs::read_to_string(Path::new(dir).join("a.txt")).unwrap();
    assert_eq!(read(&wt_one.path), format!("{TEN}from-one\n"));
    assert_eq!(read(&wt_two.path), format!("{TEN}from-two\n"));
    assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), TEN);

    // Each change goes onto its own branch through the protocol.
    for (session, line) in [(one, "from-one"), (two, "from-two")] {
        let status = client.git_status(session.id.clone()).await.unwrap();
        assert_eq!(status.entries.len(), 1, "{status:?}");
        assert_eq!(status.entries[0].worktree, GitChange::Modified);
        let unstaged = diff(&client, &session.id, DiffTarget::Unstaged).await;
        client
            .git_apply(apply(&session.id, &unstaged, "a.txt", None))
            .await
            .unwrap();
        client
            .git_commit(session.id.clone(), format!("add {line}"))
            .await
            .unwrap();
        let branch = &session.worktree.as_ref().unwrap().branch;
        let shown = git(&env, &repo, &["show", &format!("{branch}:a.txt")]);
        assert_eq!(shown, format!("{TEN}{line}\n"));
    }
    assert_eq!(git(&env, &repo, &["status", "--porcelain"]), "");
    assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), TEN);

    // The list names the sessions; the console client shows the same.
    let list = client.worktrees().await.unwrap();
    assert_eq!(list.worktrees.len(), 2);
    for (worktree, session) in list.worktrees.iter().zip([one, two]) {
        assert_eq!(worktree.sessions, std::slice::from_ref(&session.id));
    }
    let printed = stdout(&env.navak(&["worktree", "list"]));
    assert!(printed.contains(&wt_one.branch), "{printed}");
    let printed = stdout(&env.navak(&["git", "status", one.id.as_str()]));
    assert!(printed.contains("clean"), "{printed}");

    // A clean worktree goes; its branch stays, it has the only copy of a commit.
    let removed = client
        .remove_worktree(RemoveWorktree {
            path: wt_one.path.clone(),
            force: false,
            dry_run: false,
        })
        .await
        .unwrap();
    assert_eq!(removed.outcome, RemovalOutcome::Removed);
    assert!(removed.branch_kept);
    assert_eq!(removed.stopped_sessions, std::slice::from_ref(&one.id));
    assert!(!Path::new(&wt_one.path).exists());

    // Unsaved work is reported first and only goes with `force`.
    std::fs::write(Path::new(&wt_two.path).join("notes.txt"), "mine\n").unwrap();
    let refused = client
        .remove_worktree(RemoveWorktree {
            path: wt_two.path.clone(),
            force: false,
            dry_run: false,
        })
        .await
        .unwrap();
    assert_eq!(refused.outcome, RemovalOutcome::NotClean);
    assert_eq!(refused.pending.unwrap().untracked, ["notes.txt"]);
    assert!(Path::new(&wt_two.path).join("notes.txt").exists());
    let forced = client
        .remove_worktree(RemoveWorktree {
            path: wt_two.path.clone(),
            force: true,
            dry_run: false,
        })
        .await
        .unwrap();
    assert_eq!(forced.outcome, RemovalOutcome::Removed);
    assert_eq!(git(&env, &repo, &["status", "--porcelain"]), "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_worktree_should_close_its_terminals_and_not_reopen_one_at_the_old_path() {
    let mut env = TestEnv::for_terminal("git-worktree-terminals");
    isolate(&mut env);
    let repo = repository(&env);
    env.start_engine().await;
    let client = env.client().await;
    let session = client
        .create_session_in_worktree(
            session_in(&env, &repo),
            NewWorktree {
                slug: Some("term".to_owned()),
                ..NewWorktree::default()
            },
        )
        .await
        .unwrap();
    let worktree = session.worktree.clone().unwrap();
    let open = || OpenTerminal {
        session_id: session.id.clone(),
        cols: 80,
        rows: 10,
        shell: Some(TerminalShell::Cmd),
    };
    let terminal = client.terminal_open(open()).await.unwrap();

    let removed = client
        .remove_worktree(RemoveWorktree {
            path: worktree.path.clone(),
            force: true,
            dry_run: false,
        })
        .await
        .unwrap();
    let left = client.terminals(None).await.unwrap().terminals;
    // An ordinary folder appears where the worktree was.
    std::fs::create_dir_all(&worktree.path).unwrap();
    let reopened = client.terminal_open(open()).await;
    for info in client.terminals(None).await.unwrap().terminals {
        client.terminal_close(info.id).await.ok();
    }

    let reopened = reopened.map(|_| ()).err().and_then(|err| match err {
        ClientError::Rpc(err) => Some(err.code),
        _ => None,
    });
    let outlived = left.iter().any(|t| t.id == terminal.id);

    assert_eq!(
        (outlived, removed.outcome, reopened),
        (false, RemovalOutcome::Removed, Some(ErrorCode::NotFound)),
        "(the worktree's terminal outlived its removal, the removal, a terminal reopened in \
         a folder that is no longer the session's worktree)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accepted_and_rejected_hunks_should_be_remembered_across_an_engine_restart() {
    let mut env = TestEnv::new("git-marks");
    isolate(&mut env);
    let repo = repository(&env);
    let engine = env.start_engine().await;
    let client = env.client().await;
    let session = client
        .create_session(session_in(&env, &repo))
        .await
        .unwrap();
    std::fs::write(repo.join("a.txt"), TWO_CHANGES).unwrap();

    let unstaged = diff(&client, &session.id, DiffTarget::Unstaged).await;
    let hunks = &unstaged.files[0].hunks;
    assert_eq!(hunks.len(), 2);
    let (first_id, second_id) = (hunks[0].id.clone(), hunks[1].id.clone());
    assert!(hunks.iter().all(|h| h.mark.is_none()));

    // A discard needs the user's word.
    let mut discard = apply(&session.id, &unstaged, "a.txt", Some(1));
    discard.action = ApplyAction::Discard;
    assert_eq!(
        code(client.git_apply(discard.clone()).await),
        Some(ErrorCode::ConfirmationRequired)
    );
    client
        .git_apply(apply(&session.id, &unstaged, "a.txt", Some(0)))
        .await
        .unwrap();
    // The diff the client holds is now stale for the file.
    discard.confirmed = true;
    assert_eq!(
        code(client.git_apply(discard.clone()).await),
        Some(ErrorCode::Changed)
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        TWO_CHANGES
    );
    let unstaged = diff(&client, &session.id, DiffTarget::Unstaged).await;
    let mut discard = apply(&session.id, &unstaged, "a.txt", Some(0));
    discard.action = ApplyAction::Discard;
    discard.confirmed = true;
    client.git_apply(discard).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        TWO_CHANGES.replace("FOURTEEN", "14")
    );

    client.shutdown_engine().await.unwrap();
    env.wait_engine_exit(engine).await;
    env.start_engine().await;
    let client = env.client().await;

    let staged = diff(&client, &session.id, DiffTarget::Staged).await;
    assert_eq!(staged.files[0].hunks[0].id, first_id);
    assert_eq!(staged.files[0].hunks[0].mark, Some(HunkMark::Accepted));
    // The rejected change, made again, is recognised.
    std::fs::write(repo.join("a.txt"), TWO_CHANGES).unwrap();
    let unstaged = diff(&client, &session.id, DiffTarget::Unstaged).await;
    let again = &unstaged.files[0].hunks;
    assert_eq!(again.len(), 1);
    assert_eq!(
        (again[0].id.as_str(), again[0].mark),
        (second_id.as_str(), Some(HunkMark::Rejected))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn comments_on_lines_should_reach_the_agent_as_one_message() {
    let mut env = TestEnv::new("git-comments");
    isolate(&mut env);
    let repo = repository(&env);
    env.start_engine().await;
    let client = env.client().await;
    let session = client
        .create_session(session_in(&env, &repo))
        .await
        .unwrap();

    let item = client
        .send_comments(
            session.id.clone(),
            "Please look:",
            vec![
                LineComment {
                    path: "a.txt".to_owned(),
                    line: 2,
                    side: LineSide::New,
                    quote: "TWO".to_owned(),
                    text: "lower case".to_owned(),
                },
                LineComment {
                    path: "b.txt".to_owned(),
                    line: 7,
                    side: LineSide::Old,
                    quote: String::new(),
                    text: "keep it".to_owned(),
                },
            ],
        )
        .await
        .unwrap();
    wait_item(&client, &session.id, item.id, QueueStatus::Done).await;
    let empty = client
        .send_comments(
            session.id.clone(),
            "",
            vec![LineComment {
                path: "a.txt".to_owned(),
                line: 0,
                side: LineSide::New,
                quote: String::new(),
                text: "x".to_owned(),
            }],
        )
        .await;

    let expected = "Please look:\n\na.txt:2 — lower case\n> TWO\n\nb.txt:7 (removed) — keep it";
    assert_eq!(item.text, expected);
    assert_eq!(env.delivered(), [expected.replace('\n', "\\n")]);
    assert!(
        matches!(&empty, Err(ClientError::Rpc(err)) if err.code == ErrorCode::BadRequest),
        "{empty:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_of_a_session_outside_a_repository_should_say_so() {
    let mut env = TestEnv::new("git-none");
    isolate(&mut env);
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    let status = client.git_status(session.id.clone()).await;

    assert!(
        matches!(&status, Err(ClientError::Rpc(err)) if err.code == ErrorCode::NotARepository),
        "{status:?}"
    );
}
