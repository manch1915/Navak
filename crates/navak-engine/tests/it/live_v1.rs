//! Live checks of v1 with the real `claude` and `codex` CLIs:
//! `cargo test -p navak-engine --test it live_v1:: -- --ignored --test-threads=1`.
//!
//! Each runs in an isolated `NAVAK_HOME` and pipe, with the smallest models and
//! one short turn per session. Repositories are temporary ones of the test.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;
use crate::live::{codex_live_env, delete_codex_thread, live_env};

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use common::{TestEnv, wait_item};
use navak_core::event::AgentEvent;
use navak_core::limits::LimitWindow;
use navak_core::model::{AgentKind, NewSession, QueueStatus, SessionId, SessionState};
use navak_core::provider::ProviderStatus;
use navak_ipc::{Client, Event, NewWorktree};

/// The test's git: no global or system configuration, a fixed identity.
fn isolate_git(env: &mut TestEnv) {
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
    let output = navak_win::spawn::command("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .envs(env.extra_env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Sends `text` to `session` and waits up to four minutes for the end of its turn. It
/// takes the connection's only event stream: two turns at once need two connections.
/// A failed session or a permission prompt fails the test: nobody is there to answer.
async fn turn(client: &Client, session: &SessionId, text: &str) -> String {
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    let sent = client.send(session.clone(), text, false).await.unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(240), async {
        loop {
            match events.next().await {
                Some(Event::SessionEvent {
                    session_id,
                    event: AgentEvent::TurnCompleted(summary),
                    ..
                }) if session_id == *session => break summary.result.unwrap_or_default(),
                Some(Event::SessionState {
                    session_id,
                    state: SessionState::Failed,
                    last_error,
                    ..
                }) if session_id == *session => {
                    panic!("the session failed: {last_error:?}")
                }
                Some(Event::RequestOpened { request }) => {
                    panic!("the turn reached a permission prompt: {request:?}")
                }
                Some(_) => {}
                None => panic!("the event stream closed"),
            }
        }
    })
    .await
    .expect("no end of the turn within four minutes");
    wait_item(client, session, sent.id, QueueStatus::Done).await;
    answer
}

fn codex_session(new: &mut NewSession) {
    new.agent = AgentKind::Codex;
    new.model = Some("gpt-6-luna".to_owned());
    new.effort = Some("low".to_owned());
    // A throw-away worktree and one file edit: nobody is there to approve it.
    new.permission_mode = Some("full-access".to_owned());
}

/// Deletes the Codex threads of `sessions` from Codex's own history.
async fn forget_codex(env: &TestEnv, client: &Client, config: &[String], sessions: &[&SessionId]) {
    for id in sessions {
        let thread = client
            .session((*id).clone())
            .await
            .unwrap()
            .agent_session_id;
        client.delete_session((*id).clone()).await.unwrap();
        if let Some(thread) = thread {
            delete_codex_thread(&env.work, config.to_vec(), &thread).await;
        }
    }
}

const FILE: &str = "top = 1\nalpha\nbeta\ngamma\ndelta\nepsilon\nzeta\nbottom = 1\n";

/// PLAN 5.5: a Claude session and a Codex session in one repository, each in a
/// worktree of its own, edit different lines of one file; each branch gets only its
/// own edit, the main copy is untouched, and both branches merge without a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs logged-in claude and codex CLIs; uses both subscriptions"]
async fn live_claude_and_codex_in_two_worktrees_should_merge_without_a_conflict() {
    let (mut env, codex_config) = codex_live_env("live-v1-worktrees");
    isolate_git(&mut env);
    let repo: PathBuf = env.home().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&env, &repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("notes.txt"), FILE).unwrap();
    git(&env, &repo, &["add", "-A"]);
    git(&env, &repo, &["commit", "-q", "-m", "first"]);
    env.start_engine().await;
    let client = env.client().await;

    let mut new_claude = env.new_session();
    new_claude.cwd = repo.display().to_string();
    // A throw-away worktree and one file edit: nobody is there to approve it.
    new_claude.permission_mode = Some("bypassPermissions".to_owned());
    let mut new_codex = env.new_session();
    new_codex.cwd = repo.display().to_string();
    codex_session(&mut new_codex);
    let in_worktree = |slug: &str| NewWorktree {
        slug: Some(slug.to_owned()),
        ..NewWorktree::default()
    };
    let claude = client
        .create_session_in_worktree(new_claude, in_worktree("claude"))
        .await
        .unwrap();
    let codex = client
        .create_session_in_worktree(new_codex, in_worktree("codex"))
        .await
        .unwrap();
    let (wt_claude, wt_codex) = (
        claude.worktree.clone().unwrap(),
        codex.worktree.clone().unwrap(),
    );

    let edit = |from: &str, to: &str| {
        format!(
            "In the file notes.txt of the current folder, change the line `{from}` to `{to}` \
             with your file edit tool. Change nothing else and run no shell commands. \
             Then reply with the single word: done"
        )
    };
    let (to_claude, to_codex) = (edit("top = 1", "top = 2"), edit("bottom = 1", "bottom = 2"));
    // A connection has one event stream: each turn is watched over its own.
    let (claude_client, codex_client) = (env.client().await, env.client().await);
    let (claude_answer, codex_answer) = tokio::join!(
        turn(&claude_client, &claude.id, &to_claude),
        turn(&codex_client, &codex.id, &to_codex),
    );
    eprintln!("claude: {claude_answer}\ncodex: {codex_answer}");
    let read = |dir: &str| std::fs::read_to_string(Path::new(dir).join("notes.txt")).unwrap();
    let (in_claude, in_codex) = (read(&wt_claude.path), read(&wt_codex.path));

    let claude_file = FILE.replace("top = 1", "top = 2");
    let codex_file = FILE.replace("bottom = 1", "bottom = 2");
    // CRLF a tool may write is not a difference of content here.
    assert_eq!(
        in_claude.replace("\r\n", "\n"),
        claude_file,
        "Claude's worktree"
    );
    assert_eq!(
        in_codex.replace("\r\n", "\n"),
        codex_file,
        "Codex's worktree"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("notes.txt")).unwrap(),
        FILE
    );
    assert_eq!(git(&env, &repo, &["status", "--porcelain"]), "");

    for (wt, name) in [(&wt_claude, "claude"), (&wt_codex, "codex")] {
        let dir = Path::new(&wt.path);
        git(&env, dir, &["add", "notes.txt"]);
        git(
            &env,
            dir,
            &["commit", "-q", "-m", &format!("edit by {name}")],
        );
    }
    git(
        &env,
        &repo,
        &["merge", "-q", "--no-edit", &wt_claude.branch],
    );
    git(&env, &repo, &["merge", "-q", "--no-edit", &wt_codex.branch]);
    forget_codex(&env, &client, &codex_config, &[&codex.id]).await;
    let merged = std::fs::read_to_string(repo.join("notes.txt"))
        .unwrap()
        .replace("\r\n", "\n");
    eprintln!(
        "merged {} and {}:\n{merged}",
        wt_claude.branch, wt_codex.branch
    );
    assert_eq!(
        merged,
        FILE.replace("top = 1", "top = 2")
            .replace("bottom = 1", "bottom = 2")
    );
    assert_eq!(git(&env, &repo, &["status", "--porcelain"]), "");
}

/// PLAN 6.11: limits of the subscription come from the real agents through the
/// engine. One short turn of each; `limits.get` then has a row per agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs logged-in claude and codex CLIs; uses both subscriptions"]
async fn live_limits_should_arrive_from_both_real_agents() {
    let (mut env, codex_config) = codex_live_env("live-v1-limits");
    env.start_engine().await;
    let client = env.client().await;
    let before = client.limits_get().await.unwrap();
    let claude = client.create_session(env.new_session()).await.unwrap();
    let mut new_codex = env.new_session();
    codex_session(&mut new_codex);
    let codex = client.create_session(new_codex).await.unwrap();

    let pong = "Reply with the single word: pong. Use no tools.";
    turn(&client, &claude.id, pong).await;
    turn(&client, &codex.id, pong).await;
    let rows = |agent: AgentKind| {
        let client = &client;
        async move {
            let view = client.limits_get().await.unwrap();
            view.accounts
                .into_iter()
                .find(|a| a.agent == agent && a.provider.is_none() && !a.windows.is_empty())
        }
    };
    // Codex answers `account/rateLimits/read` beside the turn: it may trail it.
    let codex_row = common::eventually("Codex's limits", || rows(AgentKind::Codex)).await;
    let claude_row = rows(AgentKind::Claude).await;
    forget_codex(&env, &client, &codex_config, &[&codex.id]).await;

    let show = |row: &navak_ipc::AgentLimits| {
        row.windows
            .iter()
            .map(|w| {
                format!(
                    "{:?} used={} resets_at={} source={:?} current={}",
                    w.window,
                    w.used
                        .map_or_else(|| "-".to_owned(), |u| format!("{:.0}%", u * 100.0)),
                    w.resets_at
                        .map_or_else(|| "-".to_owned(), |r| r.to_string()),
                    w.source,
                    w.current
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    eprintln!("codex: state={:?} {}", codex_row.state, show(&codex_row));
    match &claude_row {
        Some(row) => eprintln!("claude: state={:?} {}", row.state, show(row)),
        None => eprintln!("claude: no limits after a turn in `-p` mode"),
    }

    assert!(before.accounts.is_empty(), "{before:?}");
    assert!(
        codex_row
            .windows
            .iter()
            .any(|w| w.window == LimitWindow::FiveHour && w.used.is_some()),
        "{codex_row:?}"
    );
    let claude_row = claude_row.expect(
        "the real claude gave no limits through the engine: no `rate_limit_event` in `-p` mode",
    );
    assert!(
        claude_row.windows.iter().any(|w| w.resets_at.is_some()),
        "{claude_row:?}"
    );
}

/// M6a «Провайдер как понятие»: with no `codex` to be found the engine and a Claude
/// session work, Codex shows as not installed, and the engine's log has no warning
/// or error about Codex. Nothing is uninstalled: the engine's `NAVAK_CODEX` names a
/// missing file and its `PATH` leaves out every folder with a `codex` in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a logged-in claude CLI; uses the subscription"]
async fn live_engine_without_codex_should_run_claude_and_show_codex_not_installed() {
    let mut env = live_env("live-v1-no-codex");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let has_codex = |dir: &Path| {
        ["codex.exe", "codex.cmd", "codex.ps1", "codex"]
            .iter()
            .any(|name| dir.join(name).exists())
    };
    let (kept, dropped): (Vec<PathBuf>, Vec<PathBuf>) =
        std::env::split_paths(&path).partition(|dir| !has_codex(dir));
    eprintln!("PATH without {} folder(s) holding codex", dropped.len());
    env.extra_env.push((
        "PATH".to_owned(),
        std::env::join_paths(kept)
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    ));
    let mut config = std::fs::read_to_string(env.config_path()).unwrap();
    config.push_str("[log]\nlevel = 'debug'\n");
    std::fs::write(env.config_path(), config).unwrap();
    env.start_engine().await;
    let client = env.client().await;

    let session = client.create_session(env.new_session()).await.unwrap();
    let answer = turn(
        &client,
        &session.id,
        "Reply with exactly one word: pong. Use no tools.",
    )
    .await;
    let providers = client.providers_list().await.unwrap();
    let limits = client.limits_get().await;
    let status = client.status().await.unwrap();
    drop(client);

    let state = |id: &str| {
        providers
            .providers
            .iter()
            .find(|p| p.id.as_str() == id)
            .map(|p| p.state.status)
    };
    let mut log = env.engine_stderr(0);
    if let Ok(dir) = std::fs::read_dir(env.home().join("data").join("logs")) {
        for entry in dir.flatten() {
            log.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
        }
    }
    let codex_lines: Vec<&str> = log
        .lines()
        .filter(|line| line.to_lowercase().contains("codex"))
        .collect();
    eprintln!(
        "answer: {answer}\nclaude: {:?}, codex: {:?}\ncodex lines of the log:\n{}",
        state("claude"),
        state("codex"),
        codex_lines.join("\n")
    );

    assert!(answer.to_lowercase().contains("pong"), "{answer}");
    assert_eq!(state("claude"), Some(ProviderStatus::Connected));
    assert_eq!(state("codex"), Some(ProviderStatus::NotInstalled));
    assert!(limits.is_ok(), "{limits:?}");
    assert!(
        status
            .agent_cli
            .as_ref()
            .is_none_or(|cli| cli.problem.is_none()),
        "{status:?}"
    );
    let bad: Vec<&&str> = codex_lines
        .iter()
        .filter(|line| line.contains("WARN") || line.contains("ERROR"))
        .collect();
    assert!(bad.is_empty(), "warnings or errors about Codex: {bad:#?}");
}
