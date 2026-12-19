//! The file tree of a session's folder and handing a session over to another agent, end
//! to end: the real engine, the fake agents, the system git in a throwaway repository with
//! the user's configuration shut out.

#![allow(
    clippy::unwrap_used,
    reason = "helpers shared by the tests fail the test by panicking"
)]

use crate::common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use common::{TestEnv, engine_exe, wait_item, wait_state};
use navak_core::event::AgentEvent;
use navak_core::model::{AgentKind, QueueItemId, QueueStatus, SessionId, SessionState};
use navak_core::request::{RequestAnswer, RequestDecision};
use navak_ipc::{
    Client, ClientError, ErrorCode, Event, EventStream, FileContent, FileEncoding, FileKind,
    FileMark, FilesList, FilesRead,
};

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

fn git(env: &TestEnv, cwd: &Path, args: &[&str]) {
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
}

/// A repository: `a.txt` and `src/lib.rs` committed, `target/` ignored.
fn repository(env: &TestEnv) -> PathBuf {
    let repo = env.home().join("репо");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(env, &repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    std::fs::write(repo.join("src").join("lib.rs"), "pub fn f() {}\n").unwrap();
    git(env, &repo, &["add", "-A"]);
    git(env, &repo, &["commit", "-q", "-m", "first"]);
    repo
}

fn list_query(id: &SessionId, path: &str) -> FilesList {
    FilesList {
        session_id: id.clone(),
        path: path.to_owned(),
        cursor: None,
        limit: None,
    }
}

fn code(result: Result<impl std::fmt::Debug, ClientError>) -> ErrorCode {
    match result {
        Err(ClientError::Rpc(err)) => err.code,
        other => panic!("expected an error from the engine, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_folder_should_list_with_marks_and_read_in_pages() {
    let mut env = TestEnv::new("files-list");
    isolate(&mut env);
    let repo = repository(&env);
    std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(repo.join("src").join("new.rs"), "// new\n").unwrap();
    std::fs::create_dir_all(repo.join("target")).unwrap();
    std::fs::write(repo.join("bin.dat"), [0_u8, 1, 2, 3, 0, 5]).unwrap();
    let outside = env.home().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "not yours").unwrap();
    navak_win::junction::create(&repo.join("link"), &outside).unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.cwd = repo.display().to_string();
    let id = client.create_session(new).await.unwrap().id;

    let root = client.files_list(list_query(&id, "")).await.unwrap();
    let mut first = list_query(&id, "");
    first.limit = Some(2);
    let page1 = client.files_list(first.clone()).await.unwrap();
    first.cursor = page1.next_cursor.clone();
    let page2 = client.files_list(first).await.unwrap();
    let src = client.files_list(list_query(&id, "src")).await.unwrap();
    let through_link = client.files_list(list_query(&id, "link")).await;
    let escape = client.files_list(list_query(&id, "../outside")).await;
    let text = client
        .files_read(FilesRead {
            session_id: id.clone(),
            path: "a.txt".to_owned(),
            offset: None,
            page_bytes: None,
        })
        .await
        .unwrap();
    let binary = client
        .files_read(FilesRead {
            session_id: id.clone(),
            path: "bin.dat".to_owned(),
            offset: None,
            page_bytes: Some(16),
        })
        .await
        .unwrap();
    let paged = client
        .files_read(FilesRead {
            session_id: id.clone(),
            path: "a.txt".to_owned(),
            offset: Some(0),
            page_bytes: Some(16),
        })
        .await
        .unwrap();
    let missing = client
        .files_read(FilesRead {
            session_id: id.clone(),
            path: "nope.txt".to_owned(),
            offset: None,
            page_bytes: None,
        })
        .await;
    let link_file = client
        .files_read(FilesRead {
            session_id: id.clone(),
            path: "link/secret.txt".to_owned(),
            offset: None,
            page_bytes: None,
        })
        .await;

    let node = |name: &str| root.nodes.iter().find(|n| n.name == name).unwrap().clone();
    let names: Vec<&str> = root.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(
        names,
        ["link", "src", "target", ".gitignore", "a.txt", "bin.dat"],
        "directories first, `.git` left out"
    );
    assert!(root.git);
    assert_eq!(root.total, 6);
    assert_eq!(node("a.txt").git, Some(FileMark::Modified));
    assert_eq!(node("a.txt").size, Some(8));
    assert_eq!(node("bin.dat").git, Some(FileMark::Untracked));
    assert!(node("src").marks_inside);
    assert!(node("target").ignored);
    assert_eq!(node("link").kind, FileKind::DirLink);
    assert_eq!(
        src.nodes
            .iter()
            .map(|n| (n.name.as_str(), n.git))
            .collect::<Vec<_>>(),
        [("lib.rs", None), ("new.rs", Some(FileMark::Untracked))]
    );
    let paged_names: Vec<String> = page1
        .nodes
        .iter()
        .chain(&page2.nodes)
        .map(|n| n.name.clone())
        .collect();
    assert_eq!(paged_names, ["link", "src", "target", ".gitignore"]);
    assert_eq!(code(through_link), ErrorCode::BadRequest);
    assert_eq!(code(escape), ErrorCode::BadRequest);
    assert_eq!(code(missing), ErrorCode::NotFound);
    assert_eq!(code(link_file), ErrorCode::BadRequest);
    assert_eq!(
        text.content,
        FileContent::Text {
            encoding: FileEncoding::Utf8,
            text: "one\ntwo\n".to_owned(),
            lossy: false
        }
    );
    assert_eq!((text.len, text.next_offset), (8, None));
    assert_eq!(
        binary.content,
        FileContent::Binary {
            data: "AAECAwAF".to_owned()
        }
    );
    assert_eq!(paged.next_offset, None, "16 bytes hold the whole file");
}

/// The next `files.changed` on `events`, if one comes within `within`.
async fn next_change(events: &mut EventStream, within: Duration) -> Option<Event> {
    tokio::time::timeout(within, async {
        loop {
            match events.next().await {
                Some(event @ Event::FilesChanged { .. }) => return Some(event),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await
    .ok()
    .flatten()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watch_should_bring_changes_to_its_connection_only_until_unwatched() {
    let mut env = TestEnv::new("files-watch");
    env.start_engine().await;
    let client = env.client().await;
    let other = env.client().await;
    let id = client.create_session(env.new_session()).await.unwrap().id;
    std::fs::create_dir_all(env.work.join("src")).unwrap();
    let mut events = client.events();
    let mut other_events = other.events();
    other.subscribe(None).await.unwrap();
    client.subscribe(Some(id.clone())).await.unwrap();

    client.files_watch(id.clone(), "src").await.unwrap();
    client.files_watch(id.clone(), "src").await.unwrap();
    std::fs::write(env.work.join("src").join("made.txt"), "x").unwrap();
    let change = next_change(&mut events, Duration::from_secs(10)).await;
    let leaked = next_change(&mut other_events, Duration::from_millis(500)).await;
    let not_a_dir = client.files_watch(id.clone(), "src/made.txt").await;
    client.files_unwatch(id.clone(), "src").await.unwrap();
    // Unwatching what is not watched is not an error.
    client.files_unwatch(id.clone(), "src").await.unwrap();
    std::fs::write(env.work.join("src").join("later.txt"), "x").unwrap();
    let after = next_change(&mut events, Duration::from_millis(800)).await;

    match change {
        Some(Event::FilesChanged {
            session_id,
            path,
            names,
            rescan,
        }) => {
            assert_eq!((session_id, path.as_str()), (id.clone(), "src"));
            assert!(
                rescan || names.contains(&"made.txt".to_owned()),
                "{names:?}"
            );
        }
        other => panic!("expected a change, got {other:?}"),
    }
    assert_eq!(leaked, None, "another connection got a change");
    assert_eq!(code(not_a_dir), ErrorCode::BadRequest);
    assert_eq!(after, None, "a change came after unwatch");
}

/// `fake_codex.exe`, copied into the test's home and named to the engine.
fn with_fake_codex(env: &mut TestEnv) {
    let built = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_codex.exe");
    assert!(
        built.is_file(),
        "{} is missing; `cargo test --workspace` builds it",
        built.display()
    );
    let copy = env.home().join("codex-fake.exe");
    std::fs::copy(&built, &copy).unwrap();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        copy.display().to_string(),
    ));
}

async fn run_turn(client: &Client, id: &SessionId, text: &str) {
    let sent = client.send(id.clone(), text, false).await.unwrap();
    wait_item(client, id, sent.id, QueueStatus::Done).await;
    wait_state(client, id, SessionState::Idle).await;
}

/// Waits until message `item` is done, allowing whatever the agent asks meanwhile.
async fn finish_answering(client: &Client, id: &SessionId, item: QueueItemId) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = common::item(client, id, item).await.status;
        if status == QueueStatus::Done {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "message is still {status:?}"
        );
        for request in client.requests(Some(id.clone())).await.unwrap() {
            let _ = client
                .answer_request(request.id, RequestAnswer::new(RequestDecision::AllowOnce))
                .await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn user_texts(page: &navak_ipc::TranscriptPage) -> Vec<String> {
    page.items
        .iter()
        .filter_map(|item| match &item.event {
            AgentEvent::UserMessage { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

const KEY: &str = "sk-ant-api03-Zx9Yw8Vu7Ts6Rq5Po4Nm3Lk2Ji1Hg0FeDcBa";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_should_hand_over_from_claude_to_codex_and_back() {
    let mut env = TestEnv::new("handoff");
    env.signed_in_test_profiles();
    let history = env.home().join("history").display().to_string();
    std::fs::write(format!("{}.transcripts", env.fake.display()), history).unwrap();
    with_fake_codex(&mut env);
    env.start_engine().await;
    let client = env.client().await;
    let claude = client.create_session(env.new_session()).await.unwrap();
    run_turn(
        &client,
        &claude.id,
        &format!("Fix the login form. The staging key is {KEY}"),
    )
    .await;
    let before = client
        .list_sessions(Default::default())
        .await
        .unwrap()
        .total;

    let preview = client
        .handoff_preview(claude.id.clone(), AgentKind::Codex)
        .await
        .unwrap();
    let after_preview = client
        .list_sessions(Default::default())
        .await
        .unwrap()
        .total;
    let done = client
        .handoff_create(claude.id.clone(), AgentKind::Codex, &preview.text, "op-1")
        .await
        .unwrap();
    let again = client
        .handoff_create(claude.id.clone(), AgentKind::Codex, &preview.text, "op-1")
        .await
        .unwrap();
    let total = client
        .list_sessions(Default::default())
        .await
        .unwrap()
        .total;
    let codex = done.session.clone();
    // The summary has a "Task" heading, and the fake Codex asks on "ask": allow it.
    finish_answering(&client, &codex.id, done.item.id).await;
    wait_state(&client, &codex.id, SessionState::Idle).await;
    let codex_feed = client.transcript(codex.id.clone(), None, 50).await.unwrap();

    // And back: the Codex session's summary goes to a new Claude session.
    let back_preview = client
        .handoff_preview(codex.id.clone(), AgentKind::Claude)
        .await
        .unwrap();
    let back = client
        .handoff_create(
            codex.id.clone(),
            AgentKind::Claude,
            "Edited by the user. Continue.",
            "op-2",
        )
        .await
        .unwrap();
    wait_item(&client, &back.session.id, back.item.id, QueueStatus::Done).await;
    let empty = client
        .handoff_create(codex.id.clone(), AgentKind::Claude, "  ", "op-3")
        .await;
    let no_op = client
        .handoff_create(codex.id.clone(), AgentKind::Claude, "text", "bad id!")
        .await;

    assert_eq!(after_preview, before, "the first step creates nothing");
    assert!(
        preview.text.contains("Fix the login form."),
        "{}",
        preview.text
    );
    assert!(preview.text.contains("# Handoff from Claude Code"));
    assert!(!preview.text.contains(KEY), "{}", preview.text);
    assert!(preview.redacted >= 1);
    assert_eq!(codex.agent, AgentKind::Codex);
    assert_eq!(codex.cwd, claude.cwd);
    assert_eq!(codex.project_id, claude.project_id);
    assert_eq!(codex.handoff_from.as_ref(), Some(&claude.id));
    assert!(!codex.title.contains("sk-ant-"), "{}", codex.title);
    assert!(
        preview
            .history_path
            .as_deref()
            .is_some_and(|p| p.ends_with(".jsonl") && !p.starts_with(r"\\?\")),
        "{:?}",
        preview.history_path
    );
    assert!(!done.already_done);
    assert!(again.already_done);
    assert_eq!(again.session.id, codex.id);
    assert_eq!(again.item.id, done.item.id);
    assert_eq!(total, before + 1, "a repeat creates no second session");
    let delivered = user_texts(&codex_feed);
    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert!(delivered[0].starts_with("# Handoff from Claude Code"));
    assert!(back_preview.text.contains("# Handoff from Codex"));
    assert!(
        back_preview.text.contains("Handoff from Claude Code"),
        "the task of the Codex session is the first summary: {}",
        back_preview.text
    );
    assert_eq!(back.session.agent, AgentKind::Claude);
    assert_eq!(back.session.handoff_from.as_ref(), Some(&codex.id));
    assert!(
        env.delivered()
            .iter()
            .any(|m| m.contains("Edited by the user. Continue.")),
        "{:?}",
        env.delivered()
    );
    assert_eq!(code(empty), ErrorCode::BadRequest);
    assert_eq!(code(no_op), ErrorCode::BadRequest);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_should_not_widen_the_permission_mode() {
    let mut env = TestEnv::new("handoff-mode");
    env.signed_in_test_profiles();
    with_fake_codex(&mut env);
    env.start_engine().await;
    let client = env.client().await;
    let mut planning = env.new_session();
    planning.permission_mode = Some("plan".to_owned());
    let planning = client.create_session(planning).await.unwrap();

    let done = client
        .handoff_create(planning.id.clone(), AgentKind::Codex, "Go on.", "op-1")
        .await
        .unwrap();

    assert_eq!(
        done.session.permission_mode.as_deref(),
        Some("read-only"),
        "a planning session handed over may write"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_repeat_of_a_handoff_should_not_queue_its_text_again() {
    let mut env = TestEnv::new("handoff-late-repeat");
    env.signed_in_test_profiles();
    env.start_engine().await;
    let client = env.client().await;
    let from = client.create_session(env.new_session()).await.unwrap();
    let done = client
        .handoff_create(from.id.clone(), AgentKind::Claude, "Summary text.", "op-1")
        .await
        .unwrap();
    // Later messages push the first one out of the window that recognizes repeated sends.
    for n in 0..260 {
        client
            .send(done.session.id.clone(), &format!("later {n}"), false)
            .await
            .unwrap();
    }

    let again = client
        .handoff_create(from.id.clone(), AgentKind::Claude, "Summary text.", "op-1")
        .await
        .unwrap();
    let copies = client
        .queue(done.session.id.clone())
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.text == "Summary text." && item.id != done.item.id)
        .count();

    let other_agent = client
        .handoff_create(from.id.clone(), AgentKind::Codex, "Summary text.", "op-1")
        .await;
    let other_text = client
        .handoff_create(from.id.clone(), AgentKind::Claude, "Edited.", "op-1")
        .await;
    client
        .delete_session(done.session.id.clone())
        .await
        .unwrap();
    let after_delete = client
        .handoff_create(from.id.clone(), AgentKind::Claude, "Summary text.", "op-1")
        .await;
    let sessions = client
        .list_sessions(Default::default())
        .await
        .unwrap()
        .total;

    assert!(again.already_done);
    assert_eq!(again.item.id, done.item.id);
    assert_eq!(copies, 0, "the summary was queued again");
    assert_eq!(code(other_agent), ErrorCode::Conflict);
    assert_eq!(code(other_text), ErrorCode::Conflict);
    assert_eq!(code(after_delete), ErrorCode::NotFound);
    assert_eq!(sessions, 1, "the deleted session came back");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_untitled_source_should_not_give_a_key_to_the_new_title() {
    let mut env = TestEnv::new("handoff-title");
    env.signed_in_test_profiles();
    env.start_engine().await;
    let client = env.client().await;
    let from = client.create_session(env.new_session()).await.unwrap();
    assert!(from.title.trim().is_empty(), "{}", from.title);

    let done = client
        .handoff_create(
            from.id.clone(),
            AgentKind::Claude,
            &format!("Deploy with {KEY} today.\nThen check the logs."),
            "op-1",
        )
        .await
        .unwrap();
    let stored = client.session(done.session.id.clone()).await.unwrap();
    wait_item(&client, &done.session.id, done.item.id, QueueStatus::Done).await;
    let warned = client
        .handoff_preview_text(from.id.clone(), AgentKind::Claude, &format!("use {KEY}"))
        .await
        .unwrap();

    assert!(
        !done.session.title.contains("sk-ant-"),
        "{}",
        done.session.title
    );
    assert!(!stored.title.contains("sk-ant-"), "{}", stored.title);
    assert!(stored.title.starts_with("Deploy with"), "{}", stored.title);
    assert!(done.secret_like, "the client is not told of the key");
    assert!(warned.secret_like, "the preview does not warn of the key");
    assert!(
        env.delivered().iter().any(|m| m.contains(KEY)),
        "the confirmed text goes to the agent as the user confirmed it"
    );
}
