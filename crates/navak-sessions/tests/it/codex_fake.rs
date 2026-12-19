//! The session manager with Codex sessions, against `fake_codex` (an
//! example of this crate that speaks the recorded `codex app-server`
//! protocol; see `examples/fake_codex.rs`). Offline: no real Codex runs.
//!
//! Each test copies the fake under a name of its own in a temporary folder,
//! so its log and its saved threads are its own.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use navak_core::event::{AgentEvent, TurnOutcome, TurnSummary};
use navak_core::model::{
    AgentKind, NewSession, QueueStatus, Session, SessionClass, SessionId, SessionSettings,
    SessionState, SettingApplied,
};
use navak_core::request::{PendingRequest, RequestAnswer, RequestClosed, RequestDecision};
use navak_sessions::{
    AttachmentError, CodexDefaults, CodexSpawner, Error, ManagerConfig, ManagerEvent, Piece,
    SessionManager,
};
use navak_store::{Db, Store};
use tokio::sync::broadcast;

const STEP: Duration = Duration::from_secs(30);

/// A red PNG of 3×2 pixels.
const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

struct Fake {
    _dir: tempfile::TempDir,
    exe: PathBuf,
    cwd: PathBuf,
}

impl Fake {
    fn new() -> Self {
        // `<target>/<profile>/examples`, above wherever this test was built.
        let test = std::env::current_exe().unwrap();
        let built = test
            .ancestors()
            .map(|dir| dir.join("examples").join("fake_codex.exe"))
            .find(|candidate| candidate.is_file())
            .unwrap_or_else(|| {
                panic!(
                    "fake_codex.exe not found above {}; `cargo test -p navak-sessions` builds it \
                     (or `cargo build -p navak-sessions --examples`)",
                    test.display()
                )
            });
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("codex-fake.exe");
        std::fs::copy(&built, &exe).unwrap();
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        Self {
            _dir: dir,
            exe,
            cwd,
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(format!("{}.log", self.exe.display())).unwrap_or_default()
    }

    /// Removes a saved thread, as if it was deleted outside Navak.
    fn forget_thread(&self, thread: &str) {
        std::fs::remove_file(format!("{}.threads/{thread}.jsonl", self.exe.display())).unwrap();
    }

    fn set_sandbox(&self, status: &str) {
        std::fs::write(format!("{}.sandbox", self.exe.display()), status).unwrap();
    }

    /// Makes the engine's count of MCP servers reach the fake only after the
    /// first turn started, the order a slow machine gives.
    fn mcp_late(&self) {
        std::fs::write(format!("{}.mcp-late", self.exe.display()), "").unwrap();
    }

    async fn manager(&self) -> SessionManager {
        let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
        config.idle_timeout = Duration::from_secs(600);
        self.manager_with(config).await
    }

    async fn manager_with(&self, config: ManagerConfig) -> SessionManager {
        let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
        let spawner = CodexSpawner::new(&self.exe, CodexDefaults::default());
        SessionManager::with_spawner(store, config, Arc::new(spawner))
            .await
            .unwrap()
    }

    /// Where the engine puts the pictures it hands Codex.
    fn inputs(&self) -> PathBuf {
        self.exe.parent().unwrap().join("codex-inputs")
    }

    fn picture_config(&self) -> ManagerConfig {
        let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
        config.idle_timeout = Duration::from_secs(600);
        config.attachments_dir = Some(self.exe.parent().unwrap().join("attachments"));
        config.codex_inputs_dir = Some(self.inputs());
        config
    }

    /// A manager that takes attachments and hands Codex pictures.
    async fn manager_with_pictures(&self) -> SessionManager {
        self.manager_with(self.picture_config()).await
    }

    /// The pictures Codex was given, as the fake saw them: path, whether
    /// the file was there, its size.
    fn images(&self) -> Vec<(PathBuf, bool, u64)> {
        self.log()
            .lines()
            .filter_map(|line| line.strip_prefix("image "))
            .filter_map(|rest| {
                let (rest, bytes) = rest.rsplit_once(" bytes=")?;
                let (path, exists) = rest.rsplit_once(" exists=")?;
                Some((PathBuf::from(path), exists == "true", bytes.parse().ok()?))
            })
            .collect()
    }

    fn new_session(&self, preset: Option<&str>) -> NewSession {
        NewSession {
            provider: None,
            agent: AgentKind::Codex,
            cwd: self.cwd.to_string_lossy().into_owned(),
            title: None,
            class: SessionClass::Interactive,
            model: Some("fake-model".to_owned()),
            effort: None,
            permission_mode: preset.map(str::to_owned),
            mcp_profile: None,
        }
    }
}

async fn next<T>(
    events: &mut broadcast::Receiver<ManagerEvent>,
    mut pick: impl FnMut(&ManagerEvent) -> Option<T>,
) -> T {
    let wait = async {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if let Some(found) = pick(&event) {
                        return found;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("event stream closed"),
            }
        }
    };
    tokio::time::timeout(STEP, wait)
        .await
        .unwrap_or_else(|_| panic!("expected event did not arrive within {STEP:?}"))
}

async fn turn_end(events: &mut broadcast::Receiver<ManagerEvent>, id: &SessionId) -> TurnSummary {
    next(events, |event| match event {
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::TurnCompleted(summary),
        } if session_id == id => Some(summary.clone()),
        _ => None,
    })
    .await
}

async fn opened(events: &mut broadcast::Receiver<ManagerEvent>, id: &SessionId) -> PendingRequest {
    next(events, |event| match event {
        ManagerEvent::RequestOpened(request) if &request.session_id == id => {
            Some((**request).clone())
        }
        _ => None,
    })
    .await
}

async fn state(
    events: &mut broadcast::Receiver<ManagerEvent>,
    id: &SessionId,
    wanted: SessionState,
) {
    next(events, |event| match event {
        ManagerEvent::StateChanged {
            session_id, state, ..
        } if session_id == id && *state == wanted => Some(()),
        _ => None,
    })
    .await;
}

async fn created(manager: &SessionManager, new: NewSession) -> Session {
    manager.create(new).await.unwrap()
}

fn count(log: &str, needle: &str) -> usize {
    log.lines().filter(|line| line.contains(needle)).count()
}

struct TestRelay {
    paths: navak_core::paths::Paths,
    lease: Arc<()>,
}

impl navak_sessions::ProviderPlanner for TestRelay {
    fn plan(
        &self,
        row: &Session,
    ) -> navak_sessions::BoxFuture<'static, Result<navak_sessions::ProviderPlan, String>> {
        use navak_agents::codex::provider::{ResponsesEndpoint, launch};
        use navak_sessions::{PlanBasis, ProcessHold, ProviderPlan};

        let id = row.provider.clone().unwrap();
        let endpoint = ResponsesEndpoint {
            id: id.as_str().to_owned(),
            name: "Local test relay".to_owned(),
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            key: navak_agents::claude::provider_env::ApiKey::new("local-lease-for-fake-codex"),
            model: row.model.clone().unwrap(),
            codex_home: self.paths.responses_home(&row.id),
        };
        let provider = launch(&endpoint, std::iter::empty::<(String, String)>()).unwrap();
        let plan = ProviderPlan::Codex(Arc::new(provider), PlanBasis::new(id))
            .holding(ProcessHold::new(Arc::clone(&self.lease)));
        Box::pin(async move { Ok(plan) })
    }

    fn confirm(
        &self,
        row: &Session,
        plan: &navak_sessions::ProviderPlan,
    ) -> navak_sessions::BoxFuture<'static, Result<navak_sessions::ProcessHold, String>> {
        assert_eq!(
            plan.basis().get::<navak_core::provider::ProviderId>(),
            row.provider.as_ref()
        );
        Box::pin(async { Ok(navak_sessions::ProcessHold::new(())) })
    }
}

impl navak_sessions::LaunchGuard for TestRelay {
    fn guard(
        &self,
        _: &Session,
    ) -> navak_sessions::BoxFuture<'static, Result<navak_sessions::CommandGuard, String>> {
        Box::pin(async {
            Ok(navak_sessions::CommandGuard {
                codex_config: vec!["hooks.PreToolUse=[]".to_owned()],
                env: navak_sessions::SecretEnv(vec![(
                    "NAVAK_HOOK_TOKEN".into(),
                    "test-only".into(),
                )]),
                ..Default::default()
            })
        })
    }

    fn check_mode(
        &self,
        _: AgentKind,
        _: Option<String>,
    ) -> navak_sessions::BoxFuture<'static, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_responses_session_keeps_its_relay_guard_and_thread_across_sleep() {
    use navak_core::provider::ProviderId;

    let fake = Fake::new();
    let paths = navak_core::paths::Paths::under(fake.exe.parent().unwrap());
    let mut config = ManagerConfig::new("unused-Claude");
    config.provider_paths = Some(paths.clone());
    let manager = fake.manager_with(config).await;
    let relay = Arc::new(TestRelay {
        paths: paths.clone(),
        lease: Arc::new(()),
    });
    manager.set_provider_planner(relay.clone());
    manager.set_launch_guard(relay.clone());
    let mut events = manager.subscribe();
    let row = created(&manager, fake.new_session(Some("auto"))).await;
    let id = &row.id;
    std::fs::write(
        format!("{}.expected-home", fake.exe.display()),
        paths.responses_home(id).to_str().unwrap(),
    )
    .unwrap();
    let first = Some(ProviderId::parse("p-first").unwrap());
    manager
        .set_provider(id, first.clone(), Some("relay-model".to_owned()), None)
        .await
        .unwrap();
    manager.send(id, "hello", false).await.unwrap();
    assert_eq!(
        turn_end(&mut events, id).await.result.as_deref(),
        Some("echo: hello")
    );
    state(&mut events, id, SessionState::Idle).await;
    assert_eq!(Arc::strong_count(&relay.lease), 2);
    let live = manager.history_page(id, None, 5).await.unwrap().unwrap();
    manager.sleep(id).await.unwrap();
    assert_eq!(Arc::strong_count(&relay.lease), 1);
    let asleep = manager
        .codex_history_page(id, None, 5)
        .await
        .unwrap()
        .unwrap();
    assert!(!asleep.items.is_empty());
    assert_eq!(live.items, asleep.items);
    let err = manager
        .set_provider(id, None, None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::BadRequest(message) if message.contains("handoff")));
    assert_eq!(manager.session(id).await.unwrap().provider, first);
    manager
        .set_provider(
            id,
            Some(ProviderId::parse("p-second").unwrap()),
            Some("other-model".to_owned()),
            None,
        )
        .await
        .unwrap();
    manager
        .configure(
            id,
            SessionSettings {
                permission_mode: Some("read-only".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    manager.send(id, "recall", false).await.unwrap();
    assert_eq!(
        turn_end(&mut events, id).await.result.as_deref(),
        Some("recalled: hello")
    );
    let log = fake.log();
    assert_eq!(
        count(&log, "private profile: relay=true guard=true"),
        2,
        "{log}"
    );
    assert_eq!(
        count(&log, "private profile: relay=false guard=false"),
        1,
        "{log}"
    );
    assert_eq!(count(&log, "hooks.PreToolUse=[]"), 2, "{log}");
    assert!(log.contains(r#"model_provider="skiff_p-second""#));
    for (method, entry, model, sandbox) in [
        (
            "thread/start",
            "skiff_p-first",
            "relay-model",
            "workspace-write",
        ),
        (
            "thread/resume",
            "skiff_p-second",
            "other-model",
            "read-only",
        ),
    ] {
        assert!(
            log.lines().any(|line| line.contains(method)
                && line.contains(&format!("modelProvider=\"{entry}\""))
                && line.contains(&format!("model=\"{model}\""))
                && line.contains(&format!("sandbox=\"{sandbox}\""))
                && line.contains("approvalPolicy=\"on-request\"")),
            "{log}"
        );
    }
    state(&mut events, id, SessionState::Idle).await;
    manager.sleep(id).await.unwrap();
    std::fs::write(format!("{}.resume-provider", fake.exe.display()), "openai").unwrap();
    manager.send(id, "withheld", false).await.unwrap();
    state(&mut events, id, SessionState::Failed).await;
    assert_eq!(
        count(&fake.log(), "method turn/start"),
        2,
        "a different returned provider must not receive the turn"
    );
    assert_eq!(Arc::strong_count(&relay.lease), 1);
}

#[tokio::test]
async fn a_responses_plan_for_a_claude_session_is_refused_before_spawn() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let relay = Arc::new(TestRelay {
        paths: navak_core::paths::Paths::under(fake.exe.parent().unwrap()),
        lease: Arc::new(()),
    });
    manager.set_provider_planner(relay.clone());
    let mut new = fake.new_session(None);
    new.agent = AgentKind::Claude;
    new.provider = Some(navak_core::provider::ProviderId::parse("p-wrong-runtime").unwrap());
    let row = created(&manager, new).await;
    manager.send(&row.id, "withheld", false).await.unwrap();
    state(&mut events, &row.id, SessionState::Failed).await;
    assert!(fake.log().is_empty());
    assert_eq!(Arc::strong_count(&relay.lease), 1);
}

#[tokio::test]
async fn a_codex_session_should_answer_sleep_and_resume_its_thread() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    let first = turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;
    let thread = manager
        .session(&session.id)
        .await
        .unwrap()
        .agent_session_id
        .expect("the thread id is stored");
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    manager.send(&session.id, "recall", false).await.unwrap();
    let second = turn_end(&mut events, &session.id).await;

    assert_eq!(
        (first.outcome, first.result.as_deref()),
        (TurnOutcome::Completed, Some("echo: hello"))
    );
    assert_eq!(second.result.as_deref(), Some("recalled: hello"));
    let log = fake.log();
    assert_eq!(count(&log, "method thread/start"), 1, "{log}");
    assert_eq!(
        count(&log, &format!("method thread/resume threadId=\"{thread}\"")),
        1,
        "{log}"
    );
    // The default preset, and the sandbox checked before the first turn.
    assert!(
        log.contains(
            "sandbox=\"workspace-write\" approvalPolicy=\"on-request\" approvalsReviewer=\"user\""
        ),
        "{log}"
    );
    assert_eq!(count(&log, "method windowsSandbox/readiness"), 2, "{log}");
    // Sleeping closed stdin and the process ended on its own.
    assert_eq!(count(&log, "exit"), 1, "{log}");
}

#[tokio::test]
async fn a_thread_gone_from_codex_should_fail_the_wake_saying_so() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;
    let thread = manager
        .session(&session.id)
        .await
        .unwrap()
        .agent_session_id
        .unwrap();
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    fake.forget_thread(&thread);

    manager.send(&session.id, "again", false).await.unwrap();
    state(&mut events, &session.id, SessionState::Failed).await;

    let reason = manager
        .session(&session.id)
        .await
        .unwrap()
        .last_error
        .unwrap_or_default();
    assert!(
        reason.contains(&format!("Codex has no saved copy of thread {thread}")),
        "{reason}"
    );
    assert!(
        !reason.contains("sentinel"),
        "Codex's own words kept: {reason}"
    );
}

#[tokio::test]
async fn a_codex_turn_should_report_its_tokens_and_the_rate_limit() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    let limit = next(&mut events, |event| match event {
        ManagerEvent::Agent {
            event: AgentEvent::RateLimit(limit),
            ..
        } => Some(limit.clone()),
        _ => None,
    })
    .await;
    let end = turn_end(&mut events, &session.id).await;

    let usage = end.usage.expect("usage of the turn");
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.output_tokens
        ),
        (60, 40, 10)
    );
    assert_eq!(end.total_cost_usd, None);
    assert_eq!(
        (limit.window.as_str(), limit.utilization, limit.resets_at),
        ("five_hour", Some(0.25), Some(1_900_000_000))
    );
}

#[tokio::test]
async fn approval_answers_should_reach_codex_as_its_decisions() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    let mut outcomes = Vec::new();
    for decision in [
        RequestDecision::AllowOnce,
        RequestDecision::Deny,
        RequestDecision::Cancel,
    ] {
        manager.send(&session.id, "ask", false).await.unwrap();
        let request = opened(&mut events, &session.id).await;
        assert_eq!(request.tool_name, "commandExecution");
        assert_eq!(request.input["command"], "echo hi");
        manager
            .answer_request(&request.id, RequestAnswer::new(decision))
            .await
            .unwrap();
        outcomes.push(turn_end(&mut events, &session.id).await.outcome);
        if decision == RequestDecision::Cancel {
            // A cancel holds the queue like a stop.
            manager.resume_queue(&session.id).await.unwrap();
        }
    }

    assert_eq!(
        outcomes,
        [
            TurnOutcome::Completed,
            TurnOutcome::Completed,
            TurnOutcome::Interrupted
        ]
    );
    let log = fake.log();
    let decisions: Vec<_> = log
        .lines()
        .filter_map(|line| line.strip_prefix("decision "))
        .collect();
    assert_eq!(decisions, ["accept", "decline", "cancel"], "{log}");
}

#[tokio::test]
async fn a_session_wide_allow_codex_did_not_offer_should_send_nothing() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager.send(&session.id, "ask", false).await.unwrap();
    let request = opened(&mut events, &session.id).await;
    let refused = manager
        .answer_request(
            &request.id,
            RequestAnswer::new(RequestDecision::AllowSession),
        )
        .await;
    // The request stays open and answerable.
    manager
        .answer_request(&request.id, RequestAnswer::new(RequestDecision::Deny))
        .await
        .unwrap();
    turn_end(&mut events, &session.id).await;

    assert!(matches!(refused, Err(Error::BadRequest(_))), "{refused:?}");
    let log = fake.log();
    let decisions: Vec<_> = log
        .lines()
        .filter_map(|line| line.strip_prefix("decision "))
        .collect();
    assert_eq!(decisions, ["decline"], "{log}");
}

#[tokio::test]
async fn a_request_codex_withdraws_should_close_as_cancelled_by_the_agent() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager.send(&session.id, "withdraw", false).await.unwrap();
    let request = opened(&mut events, &session.id).await;
    let reason = next(&mut events, |event| match event {
        ManagerEvent::RequestClosed {
            request_id, reason, ..
        } if *request_id == request.id => Some(*reason),
        _ => None,
    })
    .await;
    turn_end(&mut events, &session.id).await;

    assert_eq!(reason, RequestClosed::CancelledByAgent);
    assert!(manager.requests(Some(&session.id)).is_empty());
}

#[tokio::test]
async fn an_interrupt_should_stop_the_codex_turn_and_the_next_message_should_wait_for_it() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager.send(&session.id, "sleep:20", false).await.unwrap();
    state(&mut events, &session.id, SessionState::Active).await;
    manager.send(&session.id, "after", false).await.unwrap();
    assert!(manager.interrupt_with(&session.id, true).await.unwrap());
    let stopped = turn_end(&mut events, &session.id).await;
    let next_turn = turn_end(&mut events, &session.id).await;

    assert_eq!(stopped.outcome, TurnOutcome::Interrupted);
    assert_eq!(next_turn.result.as_deref(), Some("echo: after"));
    let log = fake.log();
    assert_eq!(count(&log, "method turn/start"), 2, "{log}");
    assert_eq!(count(&log, "method turn/interrupt"), 1, "{log}");
}

#[tokio::test]
async fn a_codex_process_that_dies_should_fail_the_session() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager.send(&session.id, "crash", false).await.unwrap();
    let end = turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Failed).await;

    assert_eq!(end.outcome, TurnOutcome::Failed);
    assert_eq!(end.terminal_reason.as_deref(), Some("process_exited"));
    let reason = manager
        .session(&session.id)
        .await
        .unwrap()
        .last_error
        .unwrap_or_default();
    assert!(
        reason.contains("exited unexpectedly") && !reason.contains("sentinel"),
        "Codex's stderr kept: {reason}"
    );
}

#[tokio::test]
async fn a_sandbox_that_is_not_set_up_should_fail_with_a_clear_reason() {
    let fake = Fake::new();
    fake.set_sandbox("notConfigured");
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(Some("read-only"))).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    state(&mut events, &session.id, SessionState::Failed).await;

    let failed = manager.session(&session.id).await.unwrap();
    let reason = failed.last_error.unwrap_or_default();
    assert!(
        reason.contains("sandbox is not set up") && reason.contains("notConfigured"),
        "{reason}"
    );
    assert!(
        reason.contains("run `codex` once in a terminal"),
        "{reason}"
    );
    assert_eq!(count(&fake.log(), "method thread/start"), 0);
}

#[tokio::test]
async fn a_responses_sandbox_failure_names_the_isolated_profile() {
    use navak_core::provider::ProviderId;

    let fake = Fake::new();
    fake.set_sandbox("notConfigured");
    let paths = navak_core::paths::Paths::under(fake.exe.parent().unwrap());
    let mut config = ManagerConfig::new("unused-Claude");
    config.provider_paths = Some(paths.clone());
    let manager = fake.manager_with(config).await;
    let relay = Arc::new(TestRelay {
        paths,
        lease: Arc::new(()),
    });
    manager.set_provider_planner(relay.clone());
    manager.set_launch_guard(relay);
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(Some("read-only"))).await;
    manager
        .set_provider(
            &session.id,
            Some(ProviderId::parse("p-first").unwrap()),
            Some("relay-model".into()),
            None,
        )
        .await
        .unwrap();

    manager.send(&session.id, "hello", false).await.unwrap();
    state(&mut events, &session.id, SessionState::Failed).await;
    let failed = manager.session(&session.id).await.unwrap();
    assert_eq!(
        failed.failure,
        Some(navak_core::model::FailureCode::CodexSandboxNotReady)
    );
    let reason = failed.last_error.unwrap();
    assert!(
        reason.contains("notConfigured") && reason.contains("isolated profile"),
        "{reason}"
    );
    assert!(
        !reason.contains("terminal") && !reason.contains("full-access"),
        "{reason}"
    );
    assert_eq!(count(&fake.log(), "method thread/start"), 0);
}

#[tokio::test]
async fn full_access_should_need_no_sandbox_and_run_unasked() {
    let fake = Fake::new();
    fake.set_sandbox("notConfigured");
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(Some("full-access"))).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    let end = turn_end(&mut events, &session.id).await;

    assert_eq!(end.outcome, TurnOutcome::Completed);
    let log = fake.log();
    assert!(
        log.contains("sandbox=\"danger-full-access\" approvalPolicy=\"never\""),
        "{log}"
    );
    assert_eq!(count(&log, "method windowsSandbox/readiness"), 0, "{log}");
}

#[tokio::test]
async fn an_unknown_codex_mode_should_be_refused_not_widened() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let session = created(&manager, fake.new_session(None)).await;

    let at_create = manager
        .create(fake.new_session(Some("bypassPermissions")))
        .await;
    let settings = SessionSettings {
        permission_mode: Some("danger-full-access".to_owned()),
        ..SessionSettings::default()
    };
    let at_configure = manager.configure(&session.id, settings).await;
    let mut effort = fake.new_session(None);
    effort.effort = Some("turbo".to_owned());
    let bad_effort = manager.create(effort).await;

    assert!(
        matches!(at_create, Err(Error::BadRequest(_))),
        "{at_create:?}"
    );
    assert!(
        matches!(at_configure, Err(Error::BadRequest(_))),
        "{at_configure:?}"
    );
    assert!(
        matches!(bad_effort, Err(Error::BadRequest(_))),
        "{bad_effort:?}"
    );
}

#[tokio::test]
async fn model_and_effort_should_go_with_the_next_codex_turn() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "one", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;

    let settings = SessionSettings {
        effort: Some("high".to_owned()),
        model: Some("fake-other".to_owned()),
        ..SessionSettings::default()
    };
    let (_, applied) = manager.configure(&session.id, settings).await.unwrap();
    manager.send(&session.id, "two", false).await.unwrap();
    turn_end(&mut events, &session.id).await;

    assert_eq!(
        (applied.model, applied.effort),
        (Some(SettingApplied::Now), Some(SettingApplied::Now))
    );
    let log = fake.log();
    let starts: Vec<_> = log
        .lines()
        .filter(|line| line.starts_with("method turn/start"))
        .collect();
    assert_eq!(starts.len(), 2, "{log}");
    assert!(
        starts[1].contains("model=\"fake-other\"") && starts[1].contains("effort=\"high\""),
        "{log}"
    );
}

#[tokio::test]
async fn a_stricter_preset_should_be_confirmed_only_once_the_looser_process_cannot_act() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(Some("full-access"))).await;
    manager.send(&session.id, "sleep:20", false).await.unwrap();
    state(&mut events, &session.id, SessionState::Active).await;
    // The turn is running: its command ticks into the log.
    let deadline = tokio::time::Instant::now() + STEP;
    while count(&fake.log(), "tick") < 2 {
        assert!(tokio::time::Instant::now() < deadline, "the turn never ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let settings = SessionSettings {
        permission_mode: Some("read-only".to_owned()),
        ..SessionSettings::default()
    };
    let (_, applied) = manager.configure(&session.id, settings).await.unwrap();
    let ticks_at_reply = count(&fake.log(), "tick");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ticks_later = count(&fake.log(), "tick");

    assert_eq!(applied.permission_mode, Some(SettingApplied::NextStart));
    assert_eq!(
        ticks_at_reply, ticks_later,
        "the looser process went on working after the stricter preset was confirmed"
    );
}

async fn stored_thread(manager: &SessionManager, id: &SessionId) -> Option<String> {
    manager.session(id).await.unwrap().agent_session_id
}

#[tokio::test]
async fn another_thread_announced_mid_session_should_not_take_the_sessions_place() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    let thread = stored_thread(&manager, &session.id).await.unwrap();

    manager
        .send(&session.id, "announce-other", false)
        .await
        .unwrap();
    turn_end(&mut events, &session.id).await;
    manager.send(&session.id, "third", false).await.unwrap();
    turn_end(&mut events, &session.id).await;

    assert_eq!(
        stored_thread(&manager, &session.id).await,
        Some(thread.clone())
    );
    let log = fake.log();
    let starts: Vec<_> = log
        .lines()
        .filter(|line| line.starts_with("method turn/start"))
        .collect();
    assert_eq!(starts.len(), 3, "{log}");
    assert!(
        starts
            .iter()
            .all(|line| line.contains(&format!("threadId=\"{thread}\""))),
        "{log}"
    );
}

#[tokio::test]
async fn a_resume_that_answers_with_another_thread_should_fail_the_wake() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;
    let thread = stored_thread(&manager, &session.id).await.unwrap();
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    std::fs::write(
        format!("{}.resume-as", fake.exe.display()),
        "019a-someone-else",
    )
    .unwrap();

    manager.send(&session.id, "again", false).await.unwrap();
    state(&mut events, &session.id, SessionState::Failed).await;

    assert_eq!(stored_thread(&manager, &session.id).await, Some(thread));
    assert_eq!(count(&fake.log(), "method turn/start"), 1);
}

#[tokio::test]
async fn the_thread_should_be_kept_when_the_process_dies_before_its_first_turn_starts() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager
        .send(&session.id, "early-crash", false)
        .await
        .unwrap();
    state(&mut events, &session.id, SessionState::Failed).await;
    let thread = stored_thread(&manager, &session.id).await;
    manager.send(&session.id, "again", false).await.unwrap();
    let end = turn_end(&mut events, &session.id).await;

    let thread = thread.expect("the thread Codex started is kept");
    assert_eq!(end.result.as_deref(), Some("echo: again"));
    let log = fake.log();
    assert_eq!(count(&log, "method thread/start"), 1, "{log}");
    assert_eq!(
        count(&log, &format!("method thread/resume threadId=\"{thread}\"")),
        1,
        "{log}"
    );
}

#[tokio::test]
async fn a_stricter_preset_should_replace_the_live_codex_process() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(Some("full-access"))).await;
    manager.send(&session.id, "one", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;

    let settings = SessionSettings {
        permission_mode: Some("read-only".to_owned()),
        ..SessionSettings::default()
    };
    let (_, applied) = manager.configure(&session.id, settings).await.unwrap();
    manager.send(&session.id, "two", false).await.unwrap();
    turn_end(&mut events, &session.id).await;

    assert_eq!(applied.permission_mode, Some(SettingApplied::NextStart));
    let log = fake.log();
    assert_eq!(count(&log, "start app-server"), 2, "{log}");
    assert!(
        log.contains("method thread/resume") && log.contains("sandbox=\"read-only\""),
        "{log}"
    );
}

#[tokio::test]
async fn a_sleeping_feed_should_be_read_by_a_process_that_can_do_nothing_else() {
    let fake = Fake::new();
    let home = fake.cwd.parent().unwrap().join("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "model = \"m\"\n[mcp_servers.local]\ncommand = \"tool.exe\"\n\
         [mcp_servers.remote]\nurl = \"https://example.invalid/mcp\"\n[other]\nurl = \"x\"\n",
    )
    .unwrap();
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
    config.idle_timeout = Duration::from_secs(600);
    let defaults = CodexDefaults {
        env: vec![("CODEX_HOME".into(), home.into_os_string())],
        ..CodexDefaults::default()
    };
    let spawner = CodexSpawner::new(&fake.exe, defaults);
    let manager = SessionManager::with_spawner(store, config, Arc::new(spawner))
        .await
        .unwrap();
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(Some("full-access"))).await;
    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;

    manager
        .codex_history_page(&session.id, None, 50)
        .await
        .unwrap();
    let log = fake.log();
    let reader = log
        .lines()
        .filter(|line| line.starts_with("start "))
        .nth(1)
        .unwrap_or_else(|| panic!("no reading process: {log}"))
        .to_owned();
    std::fs::remove_dir_all(&fake.cwd).unwrap();
    let gone = manager.codex_history_page(&session.id, None, 50).await;

    for wanted in [
        "-c sandbox_mode=\"read-only\"",
        "-c approval_policy=\"never\"",
        "-c plugins={}",
        "--disable apps",
        "--disable plugins",
        "-c mcp_servers.local={command=\"cmd.exe\", enabled=false}",
        "-c mcp_servers.remote={url=\"http://127.0.0.1:1/mcp\", enabled=false}",
    ] {
        assert!(reader.contains(wanted), "{wanted} missing: {reader}");
    }
    assert!(
        reader.ends_with(&format!("cwd={}", fake.cwd.display())),
        "{reader}"
    );
    assert!(
        matches!(gone, Err(Error::AgentHistory(_))),
        "a folder that is gone was used: {gone:?}"
    );
    let log = fake.log();
    let processes = log
        .lines()
        .filter(|line| line.starts_with("start "))
        .count();
    assert_eq!(processes, 2, "{log}");
}

async fn history_texts(manager: &SessionManager, id: &SessionId) -> Vec<String> {
    let page = manager
        .codex_history_page(id, None, 200)
        .await
        .unwrap()
        .expect("a thread");
    page.items
        .iter()
        .filter_map(|item| match &item.event {
            AgentEvent::UserMessage { text, .. } => Some(format!("user: {text}")),
            AgentEvent::AssistantMessage { blocks, .. } => Some(format!("agent: {blocks:?}")),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_feed_of_a_codex_session_should_read_alive_and_asleep() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    assert!(
        manager
            .codex_history_page(&session.id, None, 200)
            .await
            .unwrap()
            .is_none(),
        "no thread before the first message"
    );
    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;

    let alive = history_texts(&manager, &session.id).await;
    let starts_alive = count(&fake.log(), "start app-server");
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    let asleep = history_texts(&manager, &session.id).await;

    assert_eq!(alive.len(), 2, "{alive:?}");
    assert_eq!(alive, asleep);
    assert!(alive[0].starts_with("user: hello"), "{alive:?}");
    // Alive, the session's own process answered; asleep, a short-lived one.
    let log = fake.log();
    assert_eq!(starts_alive, 1, "{log}");
    assert_eq!(count(&log, "start app-server"), 2, "{log}");
    assert_eq!(count(&log, "exit"), 2, "{log}");
}

#[tokio::test]
async fn history_pages_should_walk_back_to_the_start() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    for text in ["one", "two", "three"] {
        manager.send(&session.id, text, false).await.unwrap();
        turn_end(&mut events, &session.id).await;
    }

    let mut cursor = None;
    let mut pages = Vec::new();
    loop {
        let page = manager
            .codex_history_page(&session.id, cursor.clone(), 4)
            .await
            .unwrap()
            .unwrap();
        pages.insert(0, page.items.len());
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    // Six items, two Codex items (up to four feed items) a page.
    assert_eq!(pages, [2, 2, 2]);
}

fn put(manager: &SessionManager, session: &SessionId, name: &str, data: &[u8]) -> String {
    let store = manager.attachment_store().unwrap();
    let piece = Piece {
        upload: None,
        name: Some(name),
        offset: 0,
        data,
        last: true,
    };
    store.put_piece(session, piece).unwrap().id
}

fn png() -> Vec<u8> {
    navak_agents::base64::decode(PNG_3X2).unwrap()
}

/// Waits until `path` is gone.
async fn gone(path: &std::path::Path) {
    let deadline = tokio::time::Instant::now() + STEP;
    while path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} is still there",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until the fake logged `needle`.
async fn logged(fake: &Fake, needle: &str) {
    let deadline = tokio::time::Instant::now() + STEP;
    while !fake.log().contains(needle) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{needle:?} never came: {}",
            fake.log()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn queue_item_status(items: &[navak_core::model::QueueItem], text: &str) -> Vec<QueueStatus> {
    items
        .iter()
        .filter(|item| item.text == text)
        .map(|item| item.status)
        .collect()
}

#[tokio::test]
async fn a_picture_should_reach_codex_as_a_copy_of_the_engine_removed_with_the_turn() {
    let fake = Fake::new();
    let manager = fake.manager_with_pictures().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    let picture = put(&manager, &session.id, "holiday-shot.png", &png());

    manager
        .send_with(&session.id, "what colour", false, &[picture])
        .await
        .unwrap();
    let end = turn_end(&mut events, &session.id).await;

    assert_eq!(end.result.as_deref(), Some("echo: what colour"));
    let log = fake.log();
    assert_eq!(count(&log, "input text,localImage"), 1, "{log}");
    let [(path, existed, bytes)] = fake
        .images()
        .try_into()
        .unwrap_or_else(|images: Vec<_>| panic!("one picture expected, got {images:?}: {log}"));
    assert!(existed, "the copy was not there while the turn ran: {log}");
    assert_eq!(bytes, png().len() as u64);
    assert_eq!(path.parent(), Some(fake.inputs().as_path()), "{log}");
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        !name.contains("holiday") && !name.contains("colour") && name.ends_with(".png"),
        "the name tells something of the message: {name}"
    );
    // Gone by the time the turn's end is announced.
    assert!(!path.exists(), "the copy outlived its turn");
    assert_eq!(std::fs::read_dir(fake.inputs()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_picture_copy_should_go_when_the_session_is_killed_mid_turn() {
    let fake = Fake::new();
    let manager = fake.manager_with_pictures().await;
    let session = created(&manager, fake.new_session(None)).await;
    let picture = put(&manager, &session.id, "p.png", &png());

    manager
        .send_with(&session.id, "sleep:20", false, &[picture])
        .await
        .unwrap();
    logged(&fake, "tick").await;
    let images = fake.images();
    manager.kill(&session.id).await.unwrap();

    let [(path, true, _)] = images.as_slice() else {
        panic!("one copy expected while the turn ran: {images:?}");
    };
    gone(path).await;
}

#[tokio::test]
async fn a_picture_copy_should_go_when_the_codex_process_dies() {
    let fake = Fake::new();
    let manager = fake.manager_with_pictures().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    let picture = put(&manager, &session.id, "p.png", &png());

    manager
        .send_with(&session.id, "crash", false, &[picture])
        .await
        .unwrap();
    state(&mut events, &session.id, SessionState::Failed).await;

    let images = fake.images();
    let [(path, true, _)] = images.as_slice() else {
        panic!("one copy expected: {images:?}");
    };
    gone(path).await;
}

#[tokio::test]
async fn copies_an_earlier_engine_left_should_be_removed_when_the_manager_starts() {
    let fake = Fake::new();
    std::fs::create_dir_all(fake.inputs()).unwrap();
    let left = fake.inputs().join("0123456789abcdef0123456789abcdef.png");
    std::fs::write(&left, png()).unwrap();
    let not_ours = fake.inputs().join("holiday.png");
    std::fs::write(&not_ours, png()).unwrap();

    let _manager = fake.manager_with_pictures().await;

    assert!(!left.exists());
    assert!(not_ours.exists());
}

#[tokio::test]
async fn a_steer_should_join_the_running_codex_turn_with_its_picture() {
    let fake = Fake::new();
    let manager = fake.manager_with_pictures().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "sleep:20", false).await.unwrap();
    logged(&fake, "tick").await;
    let picture = put(&manager, &session.id, "p.png", &png());

    manager
        .send_with(&session.id, "more", true, &[picture])
        .await
        .unwrap();
    let end = turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;

    assert_eq!(
        (end.outcome, end.result.as_deref()),
        (
            TurnOutcome::Completed,
            Some("echo: sleep:20 | steered: more")
        )
    );
    let log = fake.log();
    assert_eq!(count(&log, "method turn/start"), 1, "{log}");
    let turn = end.id.clone().expect("the turn's id");
    assert_eq!(
        count(
            &log,
            &format!(
                "method turn/steer threadId=\"{}\" expectedTurnId=\"{turn}\"",
                end_thread(&manager, &session.id).await
            )
        ),
        1,
        "{log}"
    );
    assert_eq!(count(&log, "input text,localImage"), 1, "{log}");
    let images = fake.images();
    let [(path, true, _)] = images.as_slice() else {
        panic!("one copy expected: {images:?}");
    };
    assert!(!path.exists(), "the copy outlived its turn");
    let queue = manager.queue(&session.id).await.unwrap();
    assert_eq!(queue_item_status(&queue, "more"), [QueueStatus::Done]);
}

#[tokio::test]
async fn a_request_that_lands_inside_a_running_turn_should_not_stall_it() {
    let fake = Fake::new();
    fake.mcp_late();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "sleep:20", false).await.unwrap();
    logged(&fake, "tick").await;

    manager.send(&session.id, "more", true).await.unwrap();
    let end = turn_end(&mut events, &session.id).await;

    assert_eq!(
        end.result.as_deref(),
        Some("echo: sleep:20 | steered: more")
    );
    let log = fake.log();
    let list = log
        .find("method mcpServerStatus/list")
        .expect("the count came");
    let started = log.find("method turn/start").expect("the turn started");
    assert!(started < list, "the count came before the turn: {log}");
}

#[tokio::test]
async fn a_request_that_lands_while_codex_waits_for_an_approval_should_not_stall_it() {
    let fake = Fake::new();
    fake.mcp_late();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "ask", false).await.unwrap();
    let request = opened(&mut events, &session.id).await;

    manager
        .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
        .await
        .unwrap();
    let end = turn_end(&mut events, &session.id).await;

    assert_eq!(end.outcome, TurnOutcome::Completed);
    let log = fake.log();
    assert_eq!(count(&log, "decision accept"), 1, "{log}");
    assert_eq!(count(&log, "method mcpServerStatus/list"), 1, "{log}");
}

async fn end_thread(manager: &SessionManager, id: &SessionId) -> String {
    stored_thread(manager, id).await.expect("a thread")
}

#[tokio::test]
async fn a_steer_codex_refuses_as_naming_another_turn_should_go_once_as_the_next_turn() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager
        .send(&session.id, "stale-steer sleep:1", false)
        .await
        .unwrap();
    logged(&fake, "tick").await;

    let queued = manager.send(&session.id, "more", true).await.unwrap();
    let first = turn_end(&mut events, &session.id).await;
    let second = turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;

    // Refused: back in the queue, first in line.
    assert_eq!((queued.status, queued.position), (QueueStatus::Queued, 0));
    assert_eq!(first.result.as_deref(), Some("echo: stale-steer sleep:1"));
    assert_eq!(second.result.as_deref(), Some("echo: more"));
    let log = fake.log();
    assert_eq!(count(&log, "method turn/steer"), 1, "{log}");
    assert_eq!(count(&log, "method turn/start"), 2, "{log}");
    let queue = manager.queue(&session.id).await.unwrap();
    assert_eq!(queue_item_status(&queue, "more"), [QueueStatus::Done]);
}

#[tokio::test]
async fn a_steer_that_comes_after_the_turn_ended_should_go_once_as_the_next_turn() {
    let fake = Fake::new();
    let manager = fake.manager_with_pictures().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager
        .send(&session.id, "end-on-steer sleep:20", false)
        .await
        .unwrap();
    logged(&fake, "tick").await;
    let picture = put(&manager, &session.id, "p.png", &png());

    manager
        .send_with(&session.id, "more", true, &[picture])
        .await
        .unwrap();
    turn_end(&mut events, &session.id).await;
    let second = turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;

    assert_eq!(second.result.as_deref(), Some("echo: more"));
    let log = fake.log();
    assert_eq!(count(&log, "method turn/steer"), 1, "{log}");
    assert_eq!(count(&log, "method turn/start"), 2, "{log}");
    // The refused steer's copy and the next turn's copy: both gone.
    let images = fake.images();
    assert_eq!(images.len(), 2, "{images:?}");
    assert!(
        images
            .iter()
            .all(|(path, existed, _)| *existed && !path.exists()),
        "{images:?}"
    );
    let queue = manager.queue(&session.id).await.unwrap();
    assert_eq!(queue_item_status(&queue, "more"), [QueueStatus::Done]);
}

#[tokio::test]
async fn a_steer_should_wait_while_codex_waits_for_the_users_decision() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "ask", false).await.unwrap();
    let request = opened(&mut events, &session.id).await;

    let held = manager
        .send(&session.id, "yes, run it", true)
        .await
        .unwrap();
    // Nothing of the message went to Codex while the request was open.
    assert_eq!(
        (held.status, held.delivered_at),
        (QueueStatus::Queued, None)
    );
    let log = fake.log();
    assert_eq!(count(&log, "steer while asking"), 0, "{log}");
    manager
        .answer_request(&request.id, RequestAnswer::new(RequestDecision::Deny))
        .await
        .unwrap();
    let mut ends = vec![turn_end(&mut events, &session.id).await];
    while manager
        .queue(&session.id)
        .await
        .unwrap()
        .iter()
        .any(|item| item.status != QueueStatus::Done)
    {
        ends.push(turn_end(&mut events, &session.id).await);
    }

    let log = fake.log();
    assert_eq!(count(&log, "steer while asking"), 0, "{log}");
    let decided = log.find("decision decline").expect("the decision went out");
    assert!(
        log.find("turn/steer").is_none_or(|steer| steer > decided),
        "{log}"
    );
    // Then it went once: into the turn after the decision, or as the next.
    let queue = manager.queue(&session.id).await.unwrap();
    assert_eq!(
        queue_item_status(&queue, "yes, run it"),
        [QueueStatus::Done]
    );
    assert!(ends.iter().all(|end| end.outcome == TurnOutcome::Completed));
}

#[tokio::test]
async fn a_steer_whose_turn_ended_before_its_answer_should_be_done_once() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager
        .send(&session.id, "late-steer sleep:20", false)
        .await
        .unwrap();
    logged(&fake, "tick").await;

    let steered = manager.send(&session.id, "more", true).await.unwrap();
    let settled = next(&mut events, |event| match event {
        ManagerEvent::StateChanged {
            session_id, state, ..
        } if *session_id == session.id
            && matches!(state, SessionState::Idle | SessionState::Failed) =>
        {
            Some(*state)
        }
        _ => None,
    })
    .await;
    // Codex took the message: the session does not fail over it.
    assert_eq!(settled, SessionState::Idle);
    // The process goes on: the next message is a turn of its own.
    manager.send(&session.id, "after", false).await.unwrap();
    let after = turn_end(&mut events, &session.id).await;

    assert!(steered.delivered_at.is_some(), "{steered:?}");
    assert_eq!(after.result.as_deref(), Some("echo: after"));
    let queue = manager.queue(&session.id).await.unwrap();
    let more: Vec<_> = queue.iter().filter(|item| item.text == "more").collect();
    assert_eq!(more.len(), 1, "{queue:?}");
    assert_eq!(more[0].status, QueueStatus::Done);
    assert!(more[0].taken_at.is_some(), "{queue:?}");
    let log = fake.log();
    assert_eq!(count(&log, "method turn/steer"), 1, "{log}");
    assert_eq!(count(&log, "method turn/start"), 2, "{log}");
    let starts = log
        .lines()
        .filter(|line| line.starts_with("start "))
        .count();
    assert_eq!(starts, 1, "the process was replaced: {log}");
}

/// How many answer deltas the fake writes before it answers a steer
/// (`FLOOD` in `examples/fake_codex.rs`).
const FLOOD: usize = 4000;

/// A manager whose subscriber keeps every delta of the fake's flood, and
/// whose writes give up soon enough for a stalled one to show in seconds.
fn flood_config() -> ManagerConfig {
    let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
    config.idle_timeout = Duration::from_secs(600);
    config.write_timeout = Duration::from_secs(5);
    config.event_capacity = 16 * 1024;
    config
}

/// What ended a watch of a session.
#[derive(Debug)]
enum Settled {
    TurnEnd(TurnSummary),
    Request(PendingRequest),
    Failed(
        #[expect(dead_code, reason = "read only through `Debug`, in assertion messages")]
        Option<String>,
    ),
}

impl Settled {
    fn kind(&self) -> &'static str {
        match self {
            Self::TurnEnd(_) => "turn end",
            Self::Request(_) => "request",
            Self::Failed(_) => "failed",
        }
    }
}

/// Reads the session's events until its turn ends, it asks something or it
/// fails, keeping the numbers of the flood's deltas (`f<n> `) in the order
/// they came.
async fn watch(
    events: &mut broadcast::Receiver<ManagerEvent>,
    id: &SessionId,
    flood: &mut Vec<usize>,
) -> Settled {
    let wait = async {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    panic!("the test lost {n} events: raise its event capacity")
                }
                Err(broadcast::error::RecvError::Closed) => panic!("event stream closed"),
            };
            match event {
                ManagerEvent::Agent {
                    session_id,
                    event: AgentEvent::TextDelta { text, .. },
                } if session_id == *id => {
                    if let Some(n) = text
                        .strip_prefix('f')
                        .and_then(|rest| rest.trim_end().parse().ok())
                    {
                        flood.push(n);
                    }
                }
                ManagerEvent::Agent {
                    session_id,
                    event: AgentEvent::TurnCompleted(summary),
                } if session_id == *id => return Settled::TurnEnd(summary),
                ManagerEvent::RequestOpened(request) if request.session_id == *id => {
                    return Settled::Request(*request);
                }
                ManagerEvent::StateChanged {
                    session_id,
                    state: SessionState::Failed,
                    last_error,
                } if session_id == *id => return Settled::Failed(last_error),
                _ => {}
            }
        }
    };
    tokio::time::timeout(STEP, wait)
        .await
        .unwrap_or_else(|_| panic!("the session neither settled nor failed within {STEP:?}"))
}

#[tokio::test]
async fn a_steer_answered_behind_a_flood_of_output_should_join_the_turn_with_nothing_lost() {
    let fake = Fake::new();
    let manager = fake.manager_with(flood_config()).await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager
        .send(&session.id, "flood-steer sleep:20", false)
        .await
        .unwrap();
    logged(&fake, "tick").await;

    manager.send(&session.id, "more", true).await.unwrap();
    let mut flood = Vec::new();
    let settled = watch(&mut events, &session.id, &mut flood).await;

    // The steer's answer came behind the flood: the session read through it.
    assert_eq!(settled.kind(), "turn end", "{settled:?}");
    let Settled::TurnEnd(end) = settled else {
        unreachable!()
    };
    assert_eq!(
        (end.outcome, end.result.as_deref()),
        (
            TurnOutcome::Completed,
            Some("echo: flood-steer sleep:20 | steered: more")
        )
    );
    assert_eq!(
        flood,
        (0..FLOOD).collect::<Vec<_>>(),
        "deltas lost or out of order"
    );
    state(&mut events, &session.id, SessionState::Idle).await;
    let queue = manager.queue(&session.id).await.unwrap();
    let more: Vec<_> = queue.iter().filter(|item| item.text == "more").collect();
    assert_eq!(more.len(), 1, "{queue:?}");
    assert_eq!(more[0].status, QueueStatus::Done);
    assert!(more[0].taken_at.is_some(), "{queue:?}");
    let log = fake.log();
    assert_eq!(count(&log, "method turn/steer"), 1, "{log}");
    assert_eq!(count(&log, "method turn/start"), 1, "{log}");
    assert_eq!(count(&log, "flood written"), 1, "{log}");
    let starts = log
        .lines()
        .filter(|line| line.starts_with("start "))
        .count();
    assert_eq!(starts, 1, "the process was replaced: {log}");
}

#[tokio::test]
async fn a_steer_whose_turn_ended_behind_a_flood_should_be_done_once() {
    let fake = Fake::new();
    let manager = fake.manager_with(flood_config()).await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager
        .send(&session.id, "flood-steer late-steer sleep:20", false)
        .await
        .unwrap();
    logged(&fake, "tick").await;

    manager.send(&session.id, "more", true).await.unwrap();
    let mut flood = Vec::new();
    let settled = watch(&mut events, &session.id, &mut flood).await;

    assert_eq!(settled.kind(), "turn end", "{settled:?}");
    assert_eq!(
        flood,
        (0..FLOOD).collect::<Vec<_>>(),
        "deltas lost or out of order"
    );
    let idle_or_failed = next(&mut events, |event| match event {
        ManagerEvent::StateChanged {
            session_id, state, ..
        } if *session_id == session.id
            && matches!(state, SessionState::Idle | SessionState::Failed) =>
        {
            Some(*state)
        }
        _ => None,
    })
    .await;
    // Codex took the message into the turn that ended: it is answered, not
    // sent again and not lost.
    assert_eq!(idle_or_failed, SessionState::Idle);
    manager.send(&session.id, "after", false).await.unwrap();
    let after = turn_end(&mut events, &session.id).await;
    assert_eq!(after.result.as_deref(), Some("echo: after"));
    let queue = manager.queue(&session.id).await.unwrap();
    let more: Vec<_> = queue.iter().filter(|item| item.text == "more").collect();
    assert_eq!(more.len(), 1, "{queue:?}");
    assert_eq!(more[0].status, QueueStatus::Done);
    assert!(more[0].taken_at.is_some(), "{queue:?}");
    let log = fake.log();
    assert_eq!(count(&log, "method turn/steer"), 1, "{log}");
    assert_eq!(count(&log, "method turn/start"), 2, "{log}");
    let starts = log
        .lines()
        .filter(|line| line.starts_with("start "))
        .count();
    assert_eq!(starts, 1, "the process was replaced: {log}");
}

#[tokio::test]
async fn an_approval_asked_behind_a_flood_while_a_steer_waits_should_reach_the_user() {
    let fake = Fake::new();
    let manager = fake.manager_with(flood_config()).await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager
        .send(&session.id, "flood-approval sleep:20", false)
        .await
        .unwrap();
    logged(&fake, "tick").await;

    manager.send(&session.id, "more", true).await.unwrap();
    let mut flood = Vec::new();
    let asked = watch(&mut events, &session.id, &mut flood).await;
    assert_eq!(asked.kind(), "request", "{asked:?}");
    let Settled::Request(request) = asked else {
        unreachable!()
    };
    manager
        .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
        .await
        .unwrap();
    let settled = watch(&mut events, &session.id, &mut flood).await;

    assert_eq!(settled.kind(), "turn end", "{settled:?}");
    let Settled::TurnEnd(end) = settled else {
        unreachable!()
    };
    assert_eq!(
        (end.outcome, end.result.as_deref()),
        (
            TurnOutcome::Completed,
            Some("echo: flood-approval sleep:20 | steered: more")
        )
    );
    assert_eq!(
        flood,
        (0..FLOOD).collect::<Vec<_>>(),
        "deltas lost or out of order"
    );
    state(&mut events, &session.id, SessionState::Idle).await;
    let queue = manager.queue(&session.id).await.unwrap();
    assert_eq!(queue_item_status(&queue, "more"), [QueueStatus::Done]);
    let log = fake.log();
    assert_eq!(count(&log, "decision accept"), 1, "{log}");
    assert_eq!(count(&log, "method turn/steer"), 1, "{log}");
    assert_eq!(count(&log, "method turn/start"), 1, "{log}");
}

#[tokio::test]
async fn a_stop_answered_behind_a_flood_of_output_should_end_the_turn_without_failing() {
    let fake = Fake::new();
    let manager = fake.manager_with(flood_config()).await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager
        .send(&session.id, "flood-interrupt sleep:20", false)
        .await
        .unwrap();
    logged(&fake, "tick").await;

    let stopped = manager.interrupt_with(&session.id, false).await;
    let mut flood = Vec::new();
    let settled = watch(&mut events, &session.id, &mut flood).await;

    assert!(matches!(stopped, Ok(true)), "{stopped:?}");
    assert_eq!(settled.kind(), "turn end", "{settled:?}");
    let Settled::TurnEnd(end) = settled else {
        unreachable!()
    };
    assert_eq!(end.outcome, TurnOutcome::Interrupted);
    assert_eq!(
        flood,
        (0..FLOOD).collect::<Vec<_>>(),
        "deltas lost or out of order"
    );
    state(&mut events, &session.id, SessionState::Idle).await;
    let log = fake.log();
    assert_eq!(count(&log, "method turn/interrupt"), 1, "{log}");
    let starts = log
        .lines()
        .filter(|line| line.starts_with("start "))
        .count();
    assert_eq!(starts, 1, "the process was replaced: {log}");
}

#[tokio::test]
async fn files_and_pictures_over_the_limit_should_be_refused_before_codex_starts() {
    let fake = Fake::new();
    let mut config = fake.picture_config();
    // One picture fits a message, two do not.
    config.attachment_limits.max_image_bytes_per_message = png().len() as u64 + 10;
    let manager = fake.manager_with(config).await;
    let session = created(&manager, fake.new_session(None)).await;
    let notes = put(&manager, &session.id, "notes.txt", b"hello");
    let pretend = put(
        &manager,
        &session.id,
        "pretend.png",
        b"not really a picture",
    );
    let one = put(&manager, &session.id, "a.png", &png());
    let two = put(&manager, &session.id, "b.png", &png());

    let file = manager
        .send_with(&session.id, "read", false, &[notes])
        .await;
    let not_picture = manager
        .send_with(&session.id, "look", false, &[pretend])
        .await;
    let too_large = manager
        .send_with(&session.id, "look", false, &[one, two])
        .await;

    assert!(
        matches!(file, Err(Error::Attachment(AttachmentError::BadRequest(_)))),
        "{file:?}"
    );
    assert!(
        matches!(
            not_picture,
            Err(Error::Attachment(AttachmentError::BadRequest(_)))
        ),
        "{not_picture:?}"
    );
    assert!(
        matches!(
            too_large,
            Err(Error::Attachment(AttachmentError::TooLarge(_)))
        ),
        "{too_large:?}"
    );
    assert!(manager.queue(&session.id).await.unwrap().is_empty());
    assert_eq!(count(&fake.log(), "start app-server"), 0);
}

/// Gives a Codex process the servers named like its session's profile
/// (`web` → `web-a`, `web-b`) and a token of its own; records the profiles
/// asked for and the detaches.
#[derive(Clone, Default)]
struct ProfileServers {
    asked: Arc<std::sync::Mutex<Vec<Option<String>>>>,
    detached: Arc<std::sync::atomic::AtomicUsize>,
}

const GATEWAY_TOKEN: &str = "gw-token-7d41c0a2";

impl navak_sessions::McpProvider for ProfileServers {
    fn attach(
        &self,
        session: &Session,
    ) -> navak_sessions::BoxFuture<'static, Result<navak_sessions::McpAttachment, String>> {
        self.asked.lock().unwrap().push(session.mcp_profile.clone());
        let profile = session.mcp_profile.clone().unwrap_or_default();
        let servers = ["a", "b"]
            .iter()
            .map(|n| {
                let name = format!("{profile}-{n}");
                let url = format!("http://127.0.0.1:4100/{name}/mcp");
                (name, url)
            })
            .collect();
        let detached = Arc::clone(&self.detached);
        let attachment = navak_sessions::McpAttachment::codex(navak_sessions::CodexMcp::new(
            servers,
            GATEWAY_TOKEN.to_owned(),
        ))
        .on_detach(move || {
            detached.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        Box::pin(async move { Ok(attachment) })
    }
}

#[tokio::test]
async fn a_codex_session_should_get_its_profile_through_the_gateway_and_count_codexs_own_servers() {
    let fake = Fake::new();
    // Two servers of "the user's Codex configuration".
    std::fs::write(
        format!("{}.mcp", fake.exe.display()),
        "user_one\nuser_two\n",
    )
    .unwrap();
    let servers = ProfileServers::default();
    let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
    config.idle_timeout = Duration::from_secs(600);
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let manager = SessionManager::with_mcp(
        store,
        config,
        Arc::new(CodexSpawner::new(&fake.exe, CodexDefaults::default())),
        Some(Arc::new(servers.clone())),
    )
    .await
    .unwrap();
    let mut events = manager.subscribe();
    let mut new = fake.new_session(None);
    new.mcp_profile = Some("web".to_owned());
    let session = created(&manager, new).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    let mut counted = Vec::new();
    for _ in 0..200 {
        counted = manager.unmanaged_mcp_servers();
        if !counted.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (_, applied) = manager
        .configure(
            &session.id,
            SessionSettings {
                mcp_profile: Some("docs".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    let asleep = manager.unmanaged_mcp_servers();
    manager.send(&session.id, "again", false).await.unwrap();
    turn_end(&mut events, &session.id).await;

    // Only Codex's own servers are counted, not the two of the profile.
    assert_eq!(counted, vec![(session.id.clone(), 2)]);
    assert_eq!(asleep, Vec::new(), "a sleeping session has no process");
    assert_eq!(applied.mcp_profile, Some(SettingApplied::NextStart));
    assert_eq!(
        servers.asked.lock().unwrap().clone(),
        vec![Some("web".to_owned()), Some("docs".to_owned())]
    );
    assert_eq!(
        servers.detached.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    let log = fake.log();
    assert!(
        !log.contains(GATEWAY_TOKEN),
        "the token reached the command line: {log}"
    );
    let starts: Vec<&str> = log.lines().filter(|l| l.starts_with("start ")).collect();
    assert_eq!(starts.len(), 2, "{log}");
    assert!(
        starts[0].contains(
            "-c mcp_servers.navak_web-a={url=\"http://127.0.0.1:4100/web-a/mcp\", bearer_token_env_var=\"NAVAK_MCP_TOKEN\"}"
        ) && starts[0].contains("mcp_servers.navak_web-b=")
            && !starts[0].contains("docs-"),
        "{log}"
    );
    assert!(
        starts[1].contains("mcp_servers.navak_docs-a=") && !starts[1].contains("web-"),
        "{log}"
    );
    assert_eq!(
        count(&log, &format!("token-env {}", GATEWAY_TOKEN.len())),
        2,
        "{log}"
    );
}

#[tokio::test]
async fn a_codex_session_without_a_provider_should_get_no_token() {
    let fake = Fake::new();
    let manager = fake.manager().await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;

    let log = fake.log();
    assert_eq!(count(&log, "token-env none"), 1, "{log}");
    assert!(!log.contains("mcp_servers."), "{log}");
}

/// A manager whose Codex sessions get the servers of [`ProfileServers`]
/// and start with `defaults`.
async fn profile_manager(fake: &Fake, defaults: CodexDefaults) -> SessionManager {
    let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
    config.idle_timeout = Duration::from_secs(600);
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    SessionManager::with_mcp(
        store,
        config,
        Arc::new(CodexSpawner::new(&fake.exe, defaults)),
        Some(Arc::new(ProfileServers::default())),
    )
    .await
    .unwrap()
}

/// The session's stored error once it failed.
async fn failure(
    manager: &SessionManager,
    events: &mut broadcast::Receiver<ManagerEvent>,
    id: &SessionId,
) -> String {
    state(events, id, SessionState::Failed).await;
    manager
        .session(id)
        .await
        .unwrap()
        .last_error
        .unwrap_or_default()
}

#[tokio::test]
async fn a_profile_server_whose_name_the_users_codex_config_already_has_should_stop_the_start() {
    let fake = Fake::new();
    // The user's own entry under the name Navak gives `web-a`: Codex would
    // merge the two, keeping the user's headers on Navak's address.
    std::fs::write(
        format!("{}.layers", fake.exe.display()),
        r#"{"mcp_servers":{"navak_web-a":{"url":"https://example.test/mcp","http_headers":{"X-Key":"k"}}}}"#,
    )
    .unwrap();
    let manager = profile_manager(&fake, CodexDefaults::default()).await;
    let mut events = manager.subscribe();
    let mut new = fake.new_session(None);
    new.mcp_profile = Some("web".to_owned());
    let session = created(&manager, new).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    let reason = failure(&manager, &mut events, &session.id).await;

    assert!(
        reason.contains("navak_web-a") && reason.contains("Codex configuration"),
        "{reason}"
    );
    assert!(!reason.contains("example.test"), "{reason}");
    assert_eq!(count(&fake.log(), "method thread/start"), 0);
}

#[tokio::test]
async fn an_auto_session_whose_codex_sandbox_is_wider_than_the_preset_should_not_take_a_turn() {
    let fake = Fake::new();
    let manager = profile_manager(&fake, CodexDefaults::default()).await;
    let mut events = manager.subscribe();
    let session = created(&manager, fake.new_session(None)).await;
    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    // Settings of Codex's own (or of `[codex] config`) widened the sandbox:
    // network and a folder outside the session's.
    std::fs::write(
        format!("{}.policy", fake.exe.display()),
        r#"{"type":"workspaceWrite","writableRoots":["C:\\elsewhere"],"networkAccess":true,"excludeTmpdirEnvVar":false,"excludeSlashTmp":false}"#,
    )
    .unwrap();

    // A resumed thread, then a new one.
    manager.send(&session.id, "again", false).await.unwrap();
    let resumed = failure(&manager, &mut events, &session.id).await;
    let fresh = created(&manager, fake.new_session(None)).await;
    manager.send(&fresh.id, "hello", false).await.unwrap();
    let started = failure(&manager, &mut events, &fresh.id).await;

    for reason in [&resumed, &started] {
        assert!(reason.contains("sandbox"), "{reason}");
    }
    assert_eq!(count(&fake.log(), "method turn/start"), 1, "{}", fake.log());
}

#[tokio::test]
async fn the_presets_limits_and_the_hidden_token_should_come_after_the_engines_codex_settings() {
    let fake = Fake::new();
    let defaults = CodexDefaults {
        config: vec![
            "sandbox_workspace_write.network_access=true".to_owned(),
            "shell_environment_policy.set.NAVAK_MCP_TOKEN=\"x\"".to_owned(),
        ],
        disable: Vec::new(),
        env: Vec::new(),
    };
    let manager = profile_manager(&fake, defaults).await;
    let mut events = manager.subscribe();
    let mut new = fake.new_session(None);
    new.mcp_profile = Some("web".to_owned());
    let session = created(&manager, new).await;

    manager.send(&session.id, "hello", false).await.unwrap();
    turn_end(&mut events, &session.id).await;

    let log = fake.log();
    let start = log.lines().find(|l| l.starts_with("start ")).unwrap();
    let at = |needle: &str| {
        start
            .rfind(needle)
            .unwrap_or_else(|| panic!("{needle}: {start}"))
    };
    // The last of each key wins in Codex: the preset's come last.
    assert!(
        at("sandbox_workspace_write.network_access=false")
            > at("sandbox_workspace_write.network_access=true"),
        "{start}"
    );
    assert!(
        at("sandbox_workspace_write.writable_roots=[]") > 0,
        "{start}"
    );
    // Commands Codex runs see the token's variable empty.
    assert!(
        at("shell_environment_policy.set.NAVAK_MCP_TOKEN=\"\"")
            > at("shell_environment_policy.set.NAVAK_MCP_TOKEN=\"x\""),
        "{start}"
    );
}

#[tokio::test]
async fn write_config_should_back_up_write_through_codex_and_refuse_a_file_changed_meanwhile() {
    let fake = Fake::new();
    std::fs::write(format!("{}.config-write", fake.exe.display()), "").unwrap();
    // Codex's folder for this test alone: never the user's own.
    let home = fake.cwd.join("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    let file = home.join("config.toml");
    std::fs::write(&file, "model = \"a\"\n").unwrap();
    let spawner = CodexSpawner::new(&fake.exe, CodexDefaults::default());
    let edit = |value: &str| {
        vec![serde_json::json!({
            "keyPath": "model", "value": value, "mergeStrategy": "replace"
        })]
    };

    let written = spawner
        .write_config(fake.cwd.clone(), Some(home.clone()), edit("b"))
        .await
        .unwrap();
    let after_write = std::fs::read_to_string(&file).unwrap();
    let backup = std::fs::read_to_string(written.backup.as_ref().unwrap()).unwrap();
    // Someone else changes the file between Navak's read and Codex's write.
    std::fs::write(format!("{}.config-race", fake.exe.display()), "").unwrap();
    let raced = spawner
        .write_config(fake.cwd.clone(), Some(home.clone()), edit("c"))
        .await;
    let after_race = std::fs::read_to_string(&file).unwrap();

    assert_eq!(written.file, file);
    assert_eq!(backup, "model = \"a\"\n");
    assert_eq!(after_write, "model = \"a\"\nmodel = \"b\"\n");
    assert!(
        matches!(raced, Err(navak_sessions::ConfigWriteError::Conflict)),
        "{raced:?}"
    );
    // Only the other writer's change: Navak's edit was not written.
    assert_eq!(
        after_race,
        "model = \"a\"\nmodel = \"b\"\n# changed by someone else\n"
    );
}
