//! Live tests with the real `claude` CLI: `cargo test -p navak-engine -- --ignored`.
//!
//! They need a logged-in CLI and use the subscription, so they are kept
//! minimal: haiku, no MCP servers, no settings files, one-word prompts. Each
//! runs in an isolated `NAVAK_HOME` and pipe.

// Helpers outside `#[test]` functions fail the test by panicking.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::collections::HashSet;
use std::time::Duration;

use common::{Settings, TestEnv, next_event, stderr, stdout, wait_item, wait_state};
use navak_core::event::AgentEvent;
use navak_core::model::{QueueStatus, SessionState};
use navak_ipc::{Event, ResourceSnapshot};

pub(crate) fn live_env(name: &str) -> TestEnv {
    let mut env = TestEnv::with(name, Settings::default());
    env.clean_claude_history = true;
    let history = env.home().join("history");
    let config = format!(
        "schema_version = 4\n\
         [sessions]\nidle_sleep_seconds = 5\ndefault_model = 'haiku'\n\
         [claude]\nstrict_mcp_config = true\nmcp_config = []\nsetting_sources = ''\n\
         [history]\nrescan_minutes = 0\nprojects_dir = '{}'\n\
         [search]\nenabled = false\n\
         [notifications]\nenabled = false\n",
        history.display()
    );
    std::fs::write(env.config_path(), config).unwrap();
    // Not needed by the real CLI; keeps the fake out of process lookups.
    env.fake = env.home().join("unused.exe");
    env
}

/// Pids of a snapshot's session processes.
fn session_pids(snapshot: &ResourceSnapshot) -> HashSet<(u32, String)> {
    snapshot
        .sessions
        .iter()
        .flat_map(|s| s.processes.iter().map(|p| (p.pid, p.name.clone())))
        .collect()
}

/// Which of `pids` still run (same pid and name).
fn still_running(pids: &HashSet<(u32, String)>) -> Vec<(u32, String)> {
    let snapshot = navak_win::process::snapshot().unwrap();
    pids.iter()
        .filter(|(pid, name)| snapshot.get(*pid).is_some_and(|p| &p.name == name))
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a logged-in claude CLI; uses the subscription"]
async fn live_new_should_get_an_answer() {
    let mut env = live_env("live-new");
    env.start_engine().await;

    let output = env.navak(&["new", "--follow", "Reply with exactly one word: pong"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).to_lowercase().contains("pong"),
        "{}",
        stdout(&output)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a logged-in claude CLI; uses the subscription"]
async fn live_idle_session_should_sleep_without_a_process_and_wake_with_its_context() {
    let mut env = live_env("live-sleep");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();

    let first = client
        .send(
            session.id.clone(),
            "Remember the word pelican. Reply with exactly one word: ok",
            false,
        )
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    let tree = session_pids(&client.resources().await.unwrap());
    wait_state(&client, &session.id, SessionState::Asleep).await;
    let ps = env.navak(&["ps", "--json"]);
    let asleep: ResourceSnapshot = serde_json::from_slice(&ps.stdout).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let left = still_running(&tree);

    let second = client
        .send(
            session.id.clone(),
            "Which word did I ask you to remember? Reply with that one word only.",
            false,
        )
        .await
        .unwrap();
    let mut seen = Vec::new();
    let mut answers = Vec::new();
    while answers.len() < 2 {
        let result = next_event(&mut events, &mut seen, |event| match event {
            Event::SessionEvent {
                event: AgentEvent::TurnCompleted(summary),
                ..
            } => Some(summary.result.clone().unwrap_or_default()),
            _ => None,
        })
        .await;
        answers.push(result);
    }
    wait_item(&client, &session.id, second.id, QueueStatus::Done).await;

    assert!(!tree.is_empty(), "the session had no process while awake");
    assert_eq!((asleep.sessions.len(), left), (0, Vec::new()));
    assert!(
        answers[1].to_lowercase().contains("pelican"),
        "the woken session forgot: {answers:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a logged-in claude CLI; uses the subscription"]
async fn live_hard_kill_mid_turn_should_leave_no_claude_process() {
    let mut env = live_env("live-kill");
    let engine = env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client
        .send(
            session.id.clone(),
            "Write the numbers from 1 to 300, one per line, nothing else.",
            false,
        )
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Sending).await;
    let tree = common::eventually("the claude process tree", || async {
        let pids = session_pids(&client.resources().await.unwrap());
        (!pids.is_empty()).then_some(pids)
    })
    .await;
    drop(client);

    env.kill_engine(engine);
    let mut left = still_running(&tree);
    for _ in 0..50 {
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        left = still_running(&tree);
    }

    assert_eq!(left, Vec::new(), "processes of the killed engine survived");
    env.start_engine().await;
    let client = env.client().await;
    let item = common::item(&client, &session.id, sent.id).await;
    assert_eq!(item.status, QueueStatus::Interrupted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a logged-in claude CLI; uses the subscription"]
async fn live_session_with_a_profile_should_see_only_its_servers_and_call_through_the_gateway() {
    use navak_core::mcp::{CallOutcome, McpConfig, Profile, ServerName, ServerSpec, Transport};

    let mut env = live_env("live-mcp");
    // MCP tools are listed up front instead of behind the CLI's tool search,
    // so `system/init` shows exactly which ones the session got.
    env.extra_env
        .push(("ENABLE_TOOL_SEARCH".to_owned(), "false".to_owned()));
    let fake = env.install_fake_mcp("live");
    let spec = |name: &str| {
        ServerSpec::new(
            ServerName::new(name).unwrap(),
            Transport::Stdio {
                command: fake.display().to_string(),
                args: vec!["--fake".to_owned()],
                cwd: None,
                env: std::collections::BTreeMap::new(),
                secret_env: Vec::new(),
            },
        )
    };
    let config = McpConfig {
        servers: vec![spec("echo1"), spec("echo2")],
        profiles: vec![Profile {
            name: "one".to_owned(),
            servers: vec![ServerName::new("echo1").unwrap()],
        }],
    };
    navak_mcp::save_config(&env.mcp_toml_path(), &config).unwrap();
    env.allow_fake_mcp_tools();
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.mcp_profile = Some("one".to_owned());
    // The working directory is a throw-away temp dir and the prompt asks for
    // one MCP call only; without this mode a non-interactive CLI refuses it.
    new.permission_mode = Some("bypassPermissions".to_owned());
    let session = client.create_session(new).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();

    let sent = client
        .send(
            session.id.clone(),
            "Call the MCP tool mcp__echo1__echo with text pelican-42 and reply with exactly what it returned.",
            false,
        )
        .await
        .unwrap();
    let mut seen = Vec::new();
    let info = next_event(&mut events, &mut seen, |event| match event {
        Event::SessionEvent {
            event: AgentEvent::SessionStarted(info),
            ..
        } => Some(info.clone()),
        _ => None,
    })
    .await;
    let answer = next_event(&mut events, &mut seen, |event| match event {
        Event::SessionEvent {
            event: AgentEvent::TurnCompleted(summary),
            ..
        } => Some(summary.result.clone().unwrap_or_default()),
        _ => None,
    })
    .await;
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let calls = client
        .mcp_calls(navak_ipc::McpCalls::default())
        .await
        .unwrap();

    let servers: Vec<(String, String)> = info
        .mcp_servers
        .iter()
        .map(|s| (s.name.clone(), s.status.clone()))
        .collect();
    assert_eq!(
        servers,
        vec![("echo1".to_owned(), "connected".to_owned())],
        "{info:?}"
    );
    assert!(
        info.tools.iter().any(|t| t == "mcp__echo1__echo")
            && !info.tools.iter().any(|t| t.starts_with("mcp__echo2__")),
        "{:?}",
        info.tools
    );
    assert!(answer.contains("pelican-42"), "{answer}");
    assert!(
        calls.iter().any(|c| c.server.as_str() == "echo1"
            && c.name.as_deref() == Some("echo")
            && c.client.as_deref() == Some(session.id.as_str())
            && c.outcome == CallOutcome::Ok),
        "{calls:?}"
    );
}

/// The MCP servers of the user's Codex config by name, and whether each is
/// reached by `url`. Only section headers and key names are read, never
/// values.
fn codex_user_servers() -> Vec<(String, bool)> {
    let home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|home| std::path::PathBuf::from(home).join(".codex"))
        });
    let Some(text) = home.and_then(|home| std::fs::read_to_string(home.join("config.toml")).ok())
    else {
        return Vec::new();
    };
    let mut servers: Vec<(String, bool)> = Vec::new();
    let mut current = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix("[mcp_servers.")
            .and_then(|rest| rest.strip_suffix(']'))
            .filter(|name| !name.contains('.') && !name.contains('"'))
        {
            servers.push((name.to_owned(), false));
            current = true;
        } else if line.starts_with('[') {
            current = false;
        } else if current
            && line
                .split('=')
                .next()
                .is_some_and(|key| key.trim() == "url")
            && let Some(last) = servers.last_mut()
        {
            last.1 = true;
        }
    }
    servers
}

/// Deletes `thread` from Codex's saved history through Codex itself, with
/// the user's MCP servers switched off.
pub(crate) async fn delete_codex_thread(cwd: &std::path::Path, config: Vec<String>, thread: &str) {
    use navak_agents::codex::{CodexSession, SpawnOptions, locate};
    let mut options = SpawnOptions::new(locate(None).unwrap(), cwd);
    options.config = config;
    options.disable = vec!["apps".to_owned(), "plugins".to_owned()];
    let (session, outputs) = CodexSession::spawn(&options).await.unwrap();
    drop(outputs);
    let requester = session.connection().requester();
    requester
        .initialize("0.1.0", Duration::from_secs(30))
        .await
        .unwrap();
    let deleted = requester
        .request(
            "thread/delete",
            serde_json::json!({ "threadId": thread }),
            Duration::from_secs(30),
        )
        .await;
    eprintln!("thread/delete: {}", deleted.is_ok());
    session.shutdown().await.unwrap();
}

/// A live environment for Codex sessions: the real Codex, the user's own
/// MCP servers switched off by name, apps and plugins off, and an
/// `mcp.toml` with two servers of the fake (`echo1`, `echo2`) and a profile
/// `one` with `echo1` only. Returns the `-c` values it gave Codex.
pub(crate) fn codex_live_env(name: &str) -> (TestEnv, Vec<String>) {
    use navak_core::mcp::{McpConfig, Profile, ServerName, ServerSpec, Transport};

    let mut env = live_env(name);
    // The real Codex: the test environment names a missing one otherwise.
    let codex = navak_agents::codex::locate(None).unwrap();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        codex.display().to_string(),
    ));
    let user_servers = codex_user_servers();
    let mut codex_config = vec!["plugins={}".to_owned()];
    for (name, is_url) in &user_servers {
        let target = if *is_url {
            "url=\"http://127.0.0.1:1/mcp\""
        } else {
            "command=\"cmd.exe\""
        };
        codex_config.push(format!("mcp_servers.{name}={{{target}, enabled=false}}"));
    }
    let quoted: Vec<String> = codex_config
        .iter()
        .map(|value| format!("'{value}'"))
        .collect();
    let mut file = std::fs::read_to_string(env.config_path()).unwrap();
    file.push_str(&format!(
        "[codex]\nconfig = [{}]\ndisable = ['apps', 'plugins']\n",
        quoted.join(", ")
    ));
    std::fs::write(env.config_path(), file).unwrap();
    let fake = env.install_fake_mcp("live-codex");
    let spec = |name: &str| {
        ServerSpec::new(
            ServerName::new(name).unwrap(),
            Transport::Stdio {
                command: fake.display().to_string(),
                args: vec!["--fake".to_owned()],
                cwd: None,
                env: std::collections::BTreeMap::new(),
                secret_env: Vec::new(),
            },
        )
    };
    let config = McpConfig {
        servers: vec![spec("echo1"), spec("echo2")],
        profiles: vec![Profile {
            name: "one".to_owned(),
            servers: vec![ServerName::new("echo1").unwrap()],
        }],
    };
    navak_mcp::save_config(&env.mcp_toml_path(), &config).unwrap();
    env.allow_fake_mcp_tools();
    (env, codex_config)
}

/// Keep the other CLI and its profile outside a Codex-only scenario.
fn codex_only_env(name: &str) -> (TestEnv, Vec<String>) {
    let (mut env, codex) = codex_live_env(name);
    env.isolate_claude();
    (env, codex)
}

/// A Codex session with an MCP profile calls a server of the gateway; the
/// call is in the gateway's log under the session, and `mcp.status` counts
/// the servers Codex loads from its own config, and a shell command of the
/// same turn sees the token's variable empty. (That the token stays off the
/// command line is tested offline, on the arguments.) The user's own
/// servers are switched off by name (they
/// still count: Codex lists them), apps and plugins are off, the session
/// runs in a temporary folder with a small model; one turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a signed-in codex CLI; uses the subscription"]
async fn live_codex_session_with_a_profile_should_call_through_the_gateway() {
    use navak_core::mcp::CallOutcome;
    use navak_core::model::AgentKind;

    let (mut env, codex_config) = codex_only_env("live-codex-mcp");
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.effort = Some("low".to_owned());
    new.mcp_profile = Some("one".to_owned());
    // A throw-away folder and one MCP call: nobody is there to approve it.
    new.permission_mode = Some("full-access".to_owned());
    let session = client.create_session(new).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();

    let sent = client
        .send(
            session.id.clone(),
            "First call the MCP tool `echo` of the MCP server `navak_echo1` with text pelican-42. \
             Then run exactly this PowerShell command with your shell tool: \
             Write-Output $env:NAVAK_MCP_TOKEN.Length \
             Reply with what the MCP tool returned and then `envlen=` followed by the \
             number the command printed, nothing else.",
            false,
        )
        .await
        .unwrap();
    // A Codex turn with MCP servers starting takes longer than `next_event`
    // waits: the events are read here, up to three minutes.
    let answer = tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            match events.next().await {
                Some(Event::SessionEvent {
                    event: AgentEvent::TurnCompleted(summary),
                    ..
                }) => break summary.result.unwrap_or_default(),
                Some(Event::SessionState {
                    state: SessionState::Failed,
                    last_error,
                    ..
                }) => panic!("the Codex session failed: {last_error:?}"),
                Some(_) => {}
                None => panic!("the event stream closed"),
            }
        }
    })
    .await
    .expect("no end of the Codex turn within three minutes");
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let status = common::eventually("the Codex servers counted", || async {
        let status = client.mcp_status().await.unwrap();
        (!status.codex_unmanaged.is_empty()).then_some(status)
    })
    .await;
    let calls = client
        .mcp_calls(navak_ipc::McpCalls::default())
        .await
        .unwrap();
    let thread = client
        .session(session.id.clone())
        .await
        .unwrap()
        .agent_session_id;
    client.delete_session(session.id.clone()).await.unwrap();
    if let Some(thread) = thread {
        delete_codex_thread(&env.work, codex_config, &thread).await;
    }

    eprintln!("answer: {answer}");
    assert!(answer.contains("pelican-42"), "{answer}");
    // A command Codex runs in the same turn does not see the gateway's token. The
    // command is one the outbox's hook can read: in `full-access` it refuses any other.
    assert!(answer.contains("envlen=0"), "{answer}");
    assert!(
        calls.iter().any(|c| c.server.as_str() == "echo1"
            && c.name.as_deref() == Some("echo")
            && c.client.as_deref() == Some(session.id.as_str())
            && c.outcome == CallOutcome::Ok),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.server.as_str() == "echo2"),
        "{calls:?}"
    );
    assert_eq!(
        status
            .codex_unmanaged
            .iter()
            .map(|c| (c.session_id.clone(), c.servers))
            .collect::<Vec<_>>(),
        vec![(
            session.id.clone(),
            u32::try_from(codex_user_servers().len()).unwrap()
        )]
    );
}

/// What a feed needs from a real turn: the user's message, record ids that
/// match the transcript, tokens, and contiguous event numbers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a logged-in claude CLI; uses the subscription"]
async fn live_turn_should_feed_the_window_with_numbered_events_and_a_matching_transcript() {
    let mut env = live_env("live-feed");
    // Claude Code writes transcripts under the user's own config folder;
    // the engine reads them there (read only).
    let config = "schema_version = 4\n\
         [sessions]\nidle_sleep_seconds = 30\ndefault_model = 'haiku'\n\
         [claude]\nstrict_mcp_config = true\nmcp_config = []\nsetting_sources = ''\n\
         [history]\nrescan_minutes = 0\n\
         [search]\nenabled = false\n\
         [notifications]\nenabled = false\n";
    std::fs::write(env.config_path(), config).unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    let start = client
        .resume_events(session.id.clone(), None)
        .await
        .unwrap();

    client
        .send(
            session.id.clone(),
            "Reply with exactly one word: alpha",
            false,
        )
        .await
        .unwrap();
    let mut live = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(120), events.next())
            .await
            .unwrap()
            .unwrap();
        if let Event::SessionEvent {
            session_id,
            event,
            seq,
            ..
        } = event
            && session_id == session.id
        {
            let done = matches!(event, AgentEvent::TurnCompleted(_));
            live.push((seq.unwrap(), event));
            if done {
                break;
            }
        }
    }
    let numbers: Vec<u64> = live.iter().map(|(seq, _)| *seq).collect();
    let expected: Vec<u64> =
        (start.position.seq + 1..=start.position.seq + live.len() as u64).collect();
    let user_id = live.iter().find_map(|(_, e)| match e {
        AgentEvent::UserMessage { id, text, .. } if text.contains("alpha") => id.clone(),
        _ => None,
    });
    let answer_ids: Vec<String> = live
        .iter()
        .filter_map(|(_, e)| match e {
            AgentEvent::AssistantMessage {
                id: Some(id),
                usage: Some(_),
                ..
            } => Some(id.clone()),
            _ => None,
        })
        .collect();
    let tokens = live.iter().find_map(|(_, e)| match e {
        AgentEvent::TurnCompleted(summary) => summary.usage,
        _ => None,
    });
    eprintln!(
        "live: {} events, user message id {user_id:?}, {} answer record(s), turn tokens {tokens:?}",
        live.len(),
        answer_ids.len()
    );

    // The transcript may trail the stream by a moment.
    let mut page = client
        .transcript(session.id.clone(), None, 50)
        .await
        .unwrap();
    for _ in 0..20 {
        if page.items.iter().any(|i| i.seq.is_none()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        page = client
            .transcript(session.id.clone(), None, 50)
            .await
            .unwrap();
    }
    let from_file: Vec<String> = page
        .items
        .iter()
        .filter(|item| item.seq.is_none())
        .filter_map(|item| item.event.item_key())
        .collect();
    eprintln!("transcript keys: {from_file:?}");

    assert_eq!(numbers, expected);
    let user_id = user_id.expect("no user message in the live stream");
    assert!(!answer_ids.is_empty(), "no answer with an id and tokens");
    let tokens = tokens.expect("no tokens in the turn summary");
    assert!(tokens.output_tokens > 0 && tokens.context_tokens() > 0);
    assert!(
        from_file.contains(&format!("m:{user_id}")),
        "the transcript keeps the user message under another id: {from_file:?}"
    );
    assert!(
        answer_ids
            .iter()
            .all(|id| from_file.contains(&format!("m:{id}"))),
        "the transcript keeps answers under other ids: {from_file:?} vs {answer_ids:?}"
    );
}

// Keep account identifiers, user-defined window labels and raw provider errors out of test logs.
fn codex_subscription(limits: &navak_ipc::LimitsView) -> Option<(bool, String)> {
    use navak_core::limits::LimitWindow;
    let account = limits
        .accounts
        .iter()
        .find(|a| a.agent == navak_core::model::AgentKind::Codex && a.provider.is_none())?;
    let windows: Vec<_> = account
        .windows
        .iter()
        .map(|w| {
            let kind = match &w.window {
                LimitWindow::FiveHour => "5h",
                LimitWindow::Week => "weekly",
                LimitWindow::Other(_) => "other",
            };
            (kind, w.used, w.source, w.state, w.current, w.resets_at)
        })
        .collect();
    let refusal = account.rejection.as_ref().map(|r| r.source);
    Some((
        account.queue_held,
        format!(
            "held={}, threshold={}%, state={:?}, refusal={refusal:?}, windows={windows:?}",
            account.queue_held, limits.pause_percent, account.state
        ),
    ))
}

/// The default preset (`auto`, `workspace-write`): the sandbox Codex reports
/// for a new thread and for a resumed one passes Navak's check, with and
/// without an MCP profile. Three short turns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a signed-in codex CLI; uses the subscription"]
async fn live_codex_auto_sessions_should_start_and_resume_within_their_sandbox() {
    use navak_core::model::AgentKind;

    let (mut env, codex_config) = codex_only_env("live-codex-auto");
    env.start_engine().await;
    let client = env.client().await;
    let new = |profile: Option<&str>| {
        let mut new = env.new_session();
        new.agent = AgentKind::Codex;
        new.effort = Some("low".to_owned());
        new.mcp_profile = profile.map(str::to_owned);
        new.permission_mode = Some("auto".to_owned());
        new
    };
    let plain = client.create_session(new(None)).await.unwrap();
    let with_profile = client.create_session(new(Some("one"))).await.unwrap();
    let turn = |id: navak_core::model::SessionId, phase: &'static str| {
        let client = &client;
        async move {
            let limits = client.limits_get().await.unwrap();
            if let Some((true, detail)) = codex_subscription(&limits) {
                return Err(format!("{phase}: queue held before send, {detail}"));
            }
            let mut events = client.events();
            client.subscribe(Some(id.clone())).await.unwrap();
            let sent = client
                .send(
                    id.clone(),
                    "Reply with the single word: pong. Use no tools.",
                    false,
                )
                .await
                .unwrap();
            let completed = tokio::time::timeout(Duration::from_secs(180), async {
                while let Some(event) = events.next().await {
                    match event {
                        Event::SessionEvent {
                            session_id,
                            event: AgentEvent::TurnCompleted(summary),
                            ..
                        } if session_id == id => return Ok(summary),
                        Event::SessionState {
                            session_id,
                            state: SessionState::Failed,
                            last_error,
                            ..
                        } if session_id == id => {
                            return Err(format!("{phase}: session failed: {last_error:?}"));
                        }
                        Event::RequestOpened { request } if request.session_id == id => {
                            return Err(format!(
                                "{phase}: waiting for an unexpected owner decision"
                            ));
                        }
                        _ => {}
                    }
                }
                Err(format!("{phase}: event stream closed"))
            })
            .await;
            let summary = match completed {
                Ok(result) => result?,
                Err(_) => {
                    let session = client.session(id.clone()).await.unwrap();
                    let item = common::item(client, &id, sent.id).await;
                    let runtime = client.session_runtime(id.clone()).await.unwrap();
                    let limits = client.limits_get().await.unwrap();
                    let subscription = codex_subscription(&limits).map(|(_, detail)| detail);
                    return Err(format!(
                        "{phase}: timeout, session {:?}, item {:?}, queue_paused={}, \
                         waiting_for_slot={}, limit_paused={}, hold={:?}, subscription={subscription:?}, error {:?}",
                        session.state,
                        item.status,
                        runtime.queue_paused,
                        runtime.waiting_for_slot,
                        runtime.limit_paused,
                        runtime.limit_hold,
                        session.last_error
                    ));
                }
            };
            if summary.outcome != navak_core::event::TurnOutcome::Completed
                || !summary.result.as_deref().is_some_and(|text| {
                    text.trim()
                        .trim_end_matches('.')
                        .eq_ignore_ascii_case("pong")
                })
            {
                return Err(format!(
                    "{phase}: {:?}, answer {:?}",
                    summary.outcome, summary.result
                ));
            }
            wait_item(client, &id, sent.id, QueueStatus::Done).await;
            Ok(())
        }
    };

    let result = async {
        turn(plain.id.clone(), "new thread").await?;
        turn(with_profile.id.clone(), "thread with profile").await?;
        client.sleep(with_profile.id.clone()).await.unwrap();
        wait_state(&client, &with_profile.id, SessionState::Asleep).await;
        turn(with_profile.id.clone(), "resumed thread").await
    }
    .await;
    for id in [plain.id, with_profile.id] {
        let thread = client.session(id.clone()).await.unwrap().agent_session_id;
        client.delete_session(id).await.unwrap();
        if let Some(thread) = thread {
            delete_codex_thread(&env.work, codex_config.clone(), &thread).await;
        }
    }
    result.unwrap();
}

/// The review of a diff by both real agents on a small repository with a known defect:
/// a mean that divides by the length of a list that may be empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs logged-in claude and codex CLIs; uses both subscriptions"]
async fn live_review_should_find_and_confirm_a_known_defect() {
    let mut env = live_env("live-review");
    let codex = navak_agents::codex::locate(None).unwrap();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        codex.display().to_string(),
    ));
    let repo = env.home().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let output = navak_win::spawn::command("git")
            .args(args)
            .current_dir(&repo)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "t@example.invalid"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(
        repo.join("src").join("lib.rs"),
        "/// The mean of the values.\npub fn mean(v: &[i64]) -> i64 {\n    0\n}\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "first"]);
    std::fs::write(
        repo.join("src").join("lib.rs"),
        "/// The mean of the values.\npub fn mean(v: &[i64]) -> i64 {\n    \
         v.iter().sum::<i64>() / v.len() as i64\n}\n",
    )
    .unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.cwd = repo.display().to_string();
    let session = client.create_session(new).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();

    let estimate = client
        .review_estimate(navak_ipc::ReviewEstimateQuery {
            provider: None,
            session_id: session.id.clone(),
            target: None,
            base: None,
            agent_a: None,
            agent_b: None,
            timeout_seconds: Some(600),
        })
        .await
        .unwrap();
    let run = client.review_start(estimate.estimate_id).await.unwrap().run;
    let wait = async {
        loop {
            match events.next().await.unwrap() {
                Event::ReviewDone { run: done } if done.id == run.id => return,
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(1800), wait)
        .await
        .unwrap();
    let report = client.review(run.id).await.unwrap();

    assert!(
        matches!(report.run.state, navak_ipc::ReviewState::Done),
        "{report:#?}"
    );
    assert!(
        report.findings.iter().any(|f| f.file == "src/lib.rs"
            && (2..=4).contains(&f.line)
            && f.status == navak_ipc::FindingStatus::Confirmed),
        "the division by an empty list was not found and confirmed: {report:#?}"
    );
    // Neither agent's run became a session.
    let sessions = client
        .list_sessions(navak_ipc::ListSessions::default())
        .await
        .unwrap();
    assert_eq!(sessions.sessions.len(), 1);
}
