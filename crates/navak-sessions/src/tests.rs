//! Offline tests of the session manager, driven through the scripted fake.
//!
//! Most tests run in real time with an idle timeout far beyond the test, so
//! no timer can fire by surprise. Tests about timers run on tokio's paused
//! clock instead; their waits are bounded in real time, not virtual time,
//! because a paused clock jumps ahead whenever the runtime waits for the
//! store thread. The same jumps can fire an idle timer early, so a test that
//! needs a session to stay idle runs in real time.

use std::sync::Arc;
use std::time::Duration;

use navak_agents::claude::PermissionMode;
use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{
    AgentKind, DeliveryMode, InterruptState, NewSession, QueueItem, QueueStatus, Session,
    SessionClass, SessionId, SessionSettings, SessionState, SettingApplied,
};
use navak_store::{Db, Store};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::fake::{FakeSpawner, Input};
use crate::{Error, LiveChange, ManagerConfig, ManagerEvent, SessionManager, SpawnDefaults};

/// Upper bound for any wait in a real-time test.
const WAIT: Duration = Duration::from_secs(10);

fn config() -> ManagerConfig {
    let mut config = ManagerConfig::new(r"C:\fake\claude.exe");
    config.idle_timeout = Duration::from_secs(3600);
    config.shutdown_grace = Duration::from_secs(1);
    config.spawn = SpawnDefaults {
        strict_mcp_config: true,
        mcp_config: vec![r#"{"mcpServers":{}}"#.to_owned()],
        setting_sources: Some(String::new()),
        prompt_suggestions: false,
        extra_args: vec!["--max-turns".into(), "3".into()],
    };
    config
}

struct Harness {
    manager: SessionManager,
    fake: FakeSpawner,
    store: Store,
    events: broadcast::Receiver<ManagerEvent>,
    /// Waits without a timeout (paused clock).
    paused: bool,
}

fn memory_store() -> Store {
    Store::spawn(Db::open_in_memory().unwrap()).unwrap()
}

async fn harness_with(config: ManagerConfig, manual: bool, store: Store) -> Harness {
    let fake = FakeSpawner::new(manual);
    let manager = SessionManager::with_spawner(store.clone(), config, Arc::new(fake.clone()))
        .await
        .unwrap();
    let events = manager.subscribe();
    Harness {
        manager,
        fake,
        store,
        events,
        paused: false,
    }
}

async fn harness(manual: bool) -> Harness {
    harness_with(config(), manual, memory_store()).await
}

fn new_session(class: SessionClass) -> NewSession {
    NewSession {
        provider: None,
        agent: AgentKind::Claude,
        cwd: r"C:\work\demo".to_owned(),
        title: None,
        class,
        model: Some("haiku".to_owned()),
        effort: Some("low".to_owned()),
        permission_mode: Some("plan".to_owned()),
        mcp_profile: None,
    }
}

impl Harness {
    async fn no_live_processes(&self) -> bool {
        #[cfg(windows)]
        {
            self.manager.resources().await.unwrap().is_empty()
        }
        #[cfg(target_os = "linux")]
        {
            self.manager.session_roots().is_empty()
        }
    }

    async fn create(&self, class: SessionClass) -> Session {
        self.manager.create(new_session(class)).await.unwrap()
    }

    /// Reads events until `pick` returns something.
    async fn next<T>(&mut self, mut pick: impl FnMut(&ManagerEvent) -> Option<T>) -> T {
        let events = &mut self.events;
        let wait = async {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        if let Some(found) = pick(&event) {
                            return found;
                        }
                    }
                    Err(RecvError::Lagged(n)) => panic!("test subscriber lagged by {n}"),
                    Err(RecvError::Closed) => panic!("event stream closed"),
                }
            }
        };
        if self.paused {
            paused_bounded(wait).await
        } else {
            match tokio::time::timeout(WAIT, wait).await {
                Ok(found) => found,
                Err(_) => panic!("expected event did not arrive within {WAIT:?}"),
            }
        }
    }

    async fn state(&mut self, id: &SessionId, wanted: SessionState) {
        let reached = state_reached(id, wanted);
        self.next(|event| reached(event).then_some(())).await;
    }

    /// Waits until each of `wanted` has matched an event, in any order, and
    /// returns their indices in the order they matched. Waiting for two events
    /// one after the other would drop the second if it came first.
    async fn all(&mut self, wanted: &[&dyn Fn(&ManagerEvent) -> bool]) -> Vec<usize> {
        let mut seen = Vec::new();
        self.next(|event| {
            if let Some(i) = (0..wanted.len()).find(|i| !seen.contains(i) && wanted[*i](event)) {
                seen.push(i);
            }
            (seen.len() == wanted.len()).then(|| seen.clone())
        })
        .await
    }

    /// Waits until the item reaches `wanted`; returns the turn outcome reported with it.
    async fn item(&mut self, item: &QueueItem, wanted: QueueStatus) -> Option<TurnOutcome> {
        let id = item.id;
        self.next(|event| match event {
            ManagerEvent::QueueChanged { item, outcome, .. }
                if item.id == id && item.status == wanted =>
            {
                Some(*outcome)
            }
            _ => None,
        })
        .await
    }

    async fn stored(&self, id: &SessionId) -> Session {
        let id = id.clone();
        self.store.call(move |db| db.session(&id)).await.unwrap()
    }

    async fn status_of(&self, item: &QueueItem) -> QueueStatus {
        let id = item.id;
        self.store
            .call(move |db| db.queue_item(id))
            .await
            .unwrap()
            .status
    }

    async fn send(&self, id: &SessionId, text: &str) -> QueueItem {
        self.manager.send(id, text, false).await.unwrap()
    }
}

/// Polls `cond` in real time until it holds.
async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Matches the session reaching `wanted`.
fn state_reached(id: &SessionId, wanted: SessionState) -> impl Fn(&ManagerEvent) -> bool {
    let id = id.clone();
    move |event| {
        matches!(event, ManagerEvent::StateChanged { session_id, state, .. }
            if *session_id == id && *state == wanted)
    }
}

/// Matches the item reaching `wanted`.
fn item_reached(item: &QueueItem, wanted: QueueStatus) -> impl Fn(&ManagerEvent) -> bool {
    let id = item.id;
    move |event| {
        matches!(event, ManagerEvent::QueueChanged { item, .. }
            if item.id == id && item.status == wanted)
    }
}

/// Wall-clock bound for one wait on the paused clock.
const PAUSED_WAIT: Duration = Duration::from_secs(30);

/// Runs `wait` with a wall-clock bound. A virtual timeout cannot do this on
/// the paused clock: it would fire whenever the runtime waits for the store
/// thread. A watcher thread wakes the runtime instead, so an event that never
/// comes fails the test rather than hanging it.
async fn paused_bounded<T>(wait: impl std::future::Future<Output = T>) -> T {
    let (expired, on_expiry) = tokio::sync::oneshot::channel::<()>();
    let (done, cancelled) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("paused-wait-watchdog".to_owned())
        .stack_size(64 * 1024)
        .spawn(move || {
            // Returns early, with `Disconnected`, once the wait has ended.
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                cancelled.recv_timeout(PAUSED_WAIT)
            {
                let _ = expired.send(());
            }
        })
        .expect("start the watchdog thread");
    let found = tokio::select! {
        found = wait => found,
        Ok(()) = on_expiry => panic!(
            "expected event did not arrive within {PAUSED_WAIT:?} of real time (paused clock)"
        ),
    };
    drop(done);
    found
}

#[tokio::test]
async fn first_send_should_wake_the_session_and_answer() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;

    let item = h.send(&s.id, "Hello there\nsecond line").await;
    h.item(&item, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;

    let stored = h.stored(&s.id).await;
    let spawn = &h.fake.spawns()[0];
    assert_eq!(
        (
            stored.agent_session_id.as_deref(),
            stored.title.as_str(),
            spawn.cwd.to_string_lossy().into_owned(),
            spawn.model.as_deref(),
            spawn.effort.as_deref(),
            spawn.permission_mode.as_cli_str(),
            spawn.resume.clone(),
            spawn.strict_mcp_config,
            spawn.setting_sources.as_deref(),
            spawn.extra_args.len(),
        ),
        (
            Some("agent-0"),
            "Hello there",
            r"C:\work\demo".to_owned(),
            Some("haiku"),
            Some("low"),
            "plan",
            None,
            true,
            Some(""),
            2,
        )
    );
}

#[tokio::test]
async fn three_queued_messages_should_go_one_turn_at_a_time_in_order() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let items = [
        h.send(&s.id, "one").await,
        h.send(&s.id, "two").await,
        h.send(&s.id, "three").await,
    ];
    let mut seen_while_running = Vec::new();

    for (n, item) in items.iter().enumerate() {
        h.item(item, QueueStatus::Sending).await;
        let process = h.fake.process(0);
        eventually("the message is written", || process.texts().len() > n).await;
        seen_while_running.push(process.texts());
        process.start_turn().await;
        process.complete_turn().await;
        h.item(item, QueueStatus::Done).await;
    }
    h.state(&s.id, SessionState::Idle).await;

    assert_eq!(
        (seen_while_running, h.fake.spawned()),
        (
            vec![
                vec!["one".to_owned()],
                vec!["one".to_owned(), "two".to_owned()],
                vec!["one".to_owned(), "two".to_owned(), "three".to_owned()],
            ],
            1
        )
    );
}

#[tokio::test(start_paused = true)]
async fn idle_timeout_should_sleep_and_the_next_send_should_resume_the_same_conversation() {
    let mut config = config();
    config.idle_timeout = Duration::from_secs(600);
    let mut h = harness_with(config, false, memory_store()).await;
    h.paused = true;
    let s = h.create(SessionClass::Interactive).await;
    h.send(&s.id, "first").await;
    h.state(&s.id, SessionState::Idle).await;
    let idle_since = tokio::time::Instant::now();

    h.state(&s.id, SessionState::Asleep).await;
    let slept_after = idle_since.elapsed();
    let processes_while_asleep = h.fake.live();
    let pid_while_asleep = h.manager.runtime(&s.id).pid;
    let second = h.send(&s.id, "second").await;
    h.item(&second, QueueStatus::Done).await;

    let spawns = h.fake.spawns();
    assert_eq!(
        (
            slept_after >= Duration::from_secs(600),
            processes_while_asleep,
            pid_while_asleep,
            spawns.len(),
            spawns[1].resume.as_deref(),
            h.stored(&s.id).await.agent_session_id.as_deref(),
        ),
        (true, 0, None, 2, Some("agent-0"), Some("agent-0"))
    );
}

#[tokio::test]
async fn sleep_should_be_refused_while_a_turn_runs() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;

    let refused = h.manager.sleep(&s.id).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.state(&s.id, SessionState::Idle).await;
    h.manager.sleep(&s.id).await.unwrap();

    assert!(
        matches!(refused, Err(Error::Busy(_)))
            && h.stored(&s.id).await.state == SessionState::Asleep
            && h.fake.live() == 0
            && h.no_live_processes().await
    );
}

#[tokio::test]
async fn interrupt_should_end_the_item_done_and_pause_the_rest_of_the_queue() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    let interrupted = h.manager.interrupt(&s.id).await.unwrap();
    let outcome = h.item(&first, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;
    let paused = h.manager.runtime(&s.id).paused;
    let second_while_paused = h.status_of(&second).await;
    h.manager.resume_queue(&s.id).await.unwrap();
    h.item(&second, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    eventually("the second message is written", || {
        process.texts().len() == 2
    })
    .await;

    assert_eq!(
        (
            interrupted,
            outcome,
            paused,
            second_while_paused,
            h.fake.process(0).inputs(),
            h.manager.runtime(&s.id).paused,
        ),
        (
            true,
            Some(TurnOutcome::Interrupted),
            true,
            QueueStatus::Queued,
            vec![
                Input::User("first".into()),
                Input::Interrupt,
                Input::User("second".into())
            ],
            false,
        )
    );
}

#[tokio::test]
async fn steer_without_a_running_turn_should_be_an_ordinary_send() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;

    let item = h.manager.send(&s.id, "hi", true).await.unwrap();
    h.item(&item, QueueStatus::Done).await;

    assert_eq!(h.fake.process(0).texts(), ["hi"]);
}

#[tokio::test]
async fn a_full_class_should_evict_the_least_recently_active_idle_session() {
    let mut config = config();
    config.max_interactive = 2;
    let mut h = harness_with(config, false, memory_store()).await;
    let older = h.create(SessionClass::Interactive).await;
    let newer = h.create(SessionClass::Interactive).await;
    let third = h.create(SessionClass::Interactive).await;
    h.send(&older.id, "a").await;
    h.state(&older.id, SessionState::Idle).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    h.send(&newer.id, "b").await;
    h.state(&newer.id, SessionState::Idle).await;

    let item = h.send(&third.id, "c").await;
    h.all(&[
        &state_reached(&older.id, SessionState::Asleep),
        &item_reached(&item, QueueStatus::Done),
    ])
    .await;

    assert_eq!(
        (
            h.stored(&newer.id).await.state,
            h.fake.max_live(),
            h.fake.live()
        ),
        (SessionState::Idle, 2, 2)
    );
}

#[tokio::test]
async fn sessions_should_wait_in_order_when_every_process_is_busy() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = harness_with(config, true, memory_store()).await;
    let busy = h.create(SessionClass::Interactive).await;
    let second = h.create(SessionClass::Interactive).await;
    let third = h.create(SessionClass::Interactive).await;
    let first_item = h.send(&busy.id, "busy").await;
    h.item(&first_item, QueueStatus::Sending).await;

    let second_item = h.send(&second.id, "second").await;
    let third_item = h.send(&third.id, "third").await;
    h.slot_wait(&second.id, true).await;
    h.slot_wait(&third.id, true).await;
    let waiting = (
        h.manager.runtime(&second.id).waiting_for_slot,
        h.manager.runtime(&third.id).waiting_for_slot,
        h.fake.spawned(),
    );
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.all(&[
        &state_reached(&busy.id, SessionState::Asleep),
        &item_reached(&second_item, QueueStatus::Sending),
    ])
    .await;
    let third_still_waiting = h.manager.runtime(&third.id).waiting_for_slot;
    let process = h.fake.process(1);
    process.start_turn().await;
    process.complete_turn().await;
    h.item(&third_item, QueueStatus::Sending).await;
    let third_process = h.fake.process(2);
    eventually("the third message is written", || {
        !third_process.texts().is_empty()
    })
    .await;

    assert_eq!(
        (
            waiting,
            third_still_waiting,
            h.fake.max_live(),
            h.fake.process(1).texts(),
            h.fake.process(2).texts(),
        ),
        (
            (true, true, 1),
            true,
            1,
            vec!["second".to_owned()],
            vec!["third".to_owned()],
        )
    );
}

#[tokio::test]
async fn background_sessions_should_have_their_own_limit() {
    let mut config = config();
    config.max_interactive = 1;
    config.max_background = 1;
    let mut h = harness_with(config, true, memory_store()).await;
    let interactive = h.create(SessionClass::Interactive).await;
    let background = h.create(SessionClass::Background).await;
    let second_background = h.create(SessionClass::Background).await;
    let a = h.send(&interactive.id, "interactive").await;
    h.item(&a, QueueStatus::Sending).await;

    let b = h.send(&background.id, "background").await;
    h.item(&b, QueueStatus::Sending).await;
    h.send(&second_background.id, "queued background").await;
    h.slot_wait(&second_background.id, true).await;

    assert_eq!(
        (
            h.fake.spawned(),
            h.manager.runtime(&second_background.id).waiting_for_slot,
            h.manager.runtime(&interactive.id).waiting_for_slot,
        ),
        (2, true, false)
    );
}

#[tokio::test]
async fn a_process_dying_mid_turn_should_fail_the_session_and_pause_the_queue() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    h.fake
        .process(0)
        .die(&["Error: something went wrong", "No conversation found"]);
    h.item(&first, QueueStatus::Interrupted).await;
    h.state(&s.id, SessionState::Failed).await;
    let stored = h.stored(&s.id).await;
    let after_failure = (
        stored.last_error.clone(),
        h.status_of(&second).await,
        h.manager.runtime(&s.id).paused,
        h.fake.live(),
    );
    // The next explicit send retries from scratch, oldest queued message first.
    h.send(&s.id, "third").await;
    h.item(&second, QueueStatus::Sending).await;
    let retry = h.fake.process(1);
    eventually("the retried message is written", || {
        !retry.texts().is_empty()
    })
    .await;

    assert_eq!(
        (after_failure, h.fake.spawned(), h.fake.process(1).texts()),
        (
            (
                Some("Error: something went wrong\nNo conversation found".to_owned()),
                QueueStatus::Queued,
                true,
                0
            ),
            2,
            vec!["second".to_owned()]
        )
    );
}

#[tokio::test]
async fn a_process_dying_while_idle_should_fail_the_session() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    h.send(&s.id, "hi").await;
    h.state(&s.id, SessionState::Idle).await;

    h.fake.process(0).die(&["crashed"]);
    h.state(&s.id, SessionState::Failed).await;

    assert_eq!(
        (h.stored(&s.id).await.last_error, h.fake.live()),
        (Some("crashed".to_owned()), 0)
    );
}

#[tokio::test]
async fn a_spawn_failure_should_fail_the_session_and_the_next_send_should_retry() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    h.fake.fail_next("the system cannot find the file");

    let first = h.send(&s.id, "first").await;
    h.state(&s.id, SessionState::Failed).await;
    let failed = (
        h.stored(&s.id).await.last_error.unwrap_or_default(),
        h.status_of(&first).await,
        h.manager.runtime(&s.id).paused,
    );
    let second = h.send(&s.id, "second").await;
    h.item(&second, QueueStatus::Done).await;

    assert!(
        failed.0.contains("the system cannot find the file")
            && failed.1 == QueueStatus::Queued
            && failed.2
            && h.fake.process(0).texts() == ["first", "second"],
        "{failed:?}"
    );
}

#[tokio::test]
async fn delete_should_stop_the_process_and_remove_the_session() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    h.send(&s.id, "hi").await;
    h.state(&s.id, SessionState::Idle).await;

    h.manager.delete(&s.id).await.unwrap();
    h.next(|event| matches!(event, ManagerEvent::SessionDeleted(id) if *id == s.id).then_some(()))
        .await;

    let id = s.id.clone();
    let gone = h.store.call(move |db| db.session(&id)).await;
    assert!(
        matches!(gone, Err(navak_store::Error::SessionNotFound(_)))
            && h.fake.live() == 0
            && !h.fake.process(0).is_alive()
    );
}

#[tokio::test]
async fn shutdown_should_put_every_session_to_sleep() {
    let mut h = harness(true).await;
    let idle = h.create(SessionClass::Interactive).await;
    let busy = h.create(SessionClass::Background).await;
    let first = h.send(&idle.id, "idle one").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.state(&idle.id, SessionState::Idle).await;
    let running = h.send(&busy.id, "still running").await;
    h.item(&running, QueueStatus::Sending).await;

    h.manager.shutdown().await;
    let refused = h.manager.send(&idle.id, "late", false).await;

    assert!(
        h.stored(&idle.id).await.state == SessionState::Asleep
            && h.stored(&busy.id).await.state == SessionState::Asleep
            && h.status_of(&running).await == QueueStatus::Interrupted
            && h.fake.live() == 0
            && matches!(refused, Err(Error::ShuttingDown))
    );
}

#[tokio::test]
async fn events_should_follow_the_lifecycle_and_come_after_persistence() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "hi").await;

    h.state(&s.id, SessionState::Waking).await;
    let at_waking = h.stored(&s.id).await.state;
    h.item(&item, QueueStatus::Sending).await;
    let at_sending = h.status_of(&item).await;
    h.fake.process(0).start_turn().await;
    h.state(&s.id, SessionState::Active).await;
    let at_active = h.stored(&s.id).await.state;
    h.next(|e| {
        matches!(
            e,
            ManagerEvent::Agent {
                event: AgentEvent::SessionStarted(_),
                ..
            }
        )
        .then_some(())
    })
    .await;
    h.fake.process(0).complete_turn().await;
    h.next(|e| {
        matches!(
            e,
            ManagerEvent::Agent {
                event: AgentEvent::TurnCompleted(_),
                ..
            }
        )
        .then_some(())
    })
    .await;
    h.item(&item, QueueStatus::Done).await;
    let at_done = h.status_of(&item).await;
    h.state(&s.id, SessionState::Idle).await;
    let at_idle = h.stored(&s.id).await.state;

    assert_eq!(
        (at_waking, at_sending, at_active, at_done, at_idle),
        (
            SessionState::Waking,
            QueueStatus::Sending,
            SessionState::Active,
            QueueStatus::Done,
            SessionState::Idle
        )
    );
}

#[tokio::test]
async fn a_slow_subscriber_should_not_stall_delivery() {
    let mut config = config();
    config.event_capacity = 4;
    let h = harness_with(config, false, memory_store()).await;
    let mut slow = h.manager.subscribe();
    let s = h.create(SessionClass::Interactive).await;

    let items = [
        h.send(&s.id, "a").await,
        h.send(&s.id, "b").await,
        h.send(&s.id, "c").await,
    ];
    let last = items[2].id;
    let store = h.store.clone();
    let id = s.id.clone();
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let queue = store.call({
            let id = id.clone();
            move |db| db.queue(&id)
        });
        let queue = queue.await.unwrap();
        if queue.iter().all(|i| i.status == QueueStatus::Done) && queue.iter().any(|i| i.id == last)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "queue never finished: {queue:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert!(matches!(slow.recv().await, Err(RecvError::Lagged(_))));
}

#[tokio::test]
async fn a_codex_session_on_a_spawner_without_codex_should_fail_without_a_claude_process() {
    let mut h = harness(false).await;
    let mut new = new_session(SessionClass::Interactive);
    new.agent = AgentKind::Codex;
    new.permission_mode = None;
    new.effort = None;
    let s = h.manager.create(new).await.unwrap();

    h.send(&s.id, "hi").await;
    h.state(&s.id, SessionState::Failed).await;

    let failed = h.stored(&s.id).await;
    assert!(
        failed
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("Codex sessions")),
        "{failed:?}"
    );
    assert!(h.fake.spawns().is_empty());
}

#[tokio::test]
async fn an_explicit_title_should_be_kept() {
    let mut h = harness(false).await;
    let mut new = new_session(SessionClass::Interactive);
    new.title = Some("Mine".to_owned());
    let s = h.manager.create(new).await.unwrap();

    let item = h.send(&s.id, "something else").await;
    h.item(&item, QueueStatus::Done).await;

    assert_eq!(h.stored(&s.id).await.title, "Mine");
}

#[tokio::test]
async fn the_actor_should_retire_once_the_session_is_asleep() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    h.send(&s.id, "hi").await;
    h.state(&s.id, SessionState::Idle).await;

    h.manager.sleep(&s.id).await.unwrap();
    let registry_len = || h.manager.registered();
    eventually("the actor retires", || registry_len() == 0).await;
    let again = h.send(&s.id, "again").await;
    h.item(&again, QueueStatus::Done).await;

    assert_eq!(h.fake.spawned(), 2);
}

#[tokio::test]
async fn queue_edits_should_change_what_is_delivered_and_in_which_order() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;
    let second = h.send(&s.id, "second").await;
    let third = h.send(&s.id, "third").await;
    let fourth = h.send(&s.id, "fourth").await;

    h.manager
        .edit_queued(second.id, "second, edited")
        .await
        .unwrap();
    h.manager.move_queued(fourth.id, 0).await.unwrap();
    let cancelled = h.manager.cancel_queued(third.id).await.unwrap();
    h.fake.process(0).complete_turn().await;
    h.item(&fourth, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;
    h.fake.process(0).complete_turn().await;
    h.item(&second, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    eventually("both remaining messages are written", || {
        process.texts().len() == 3
    })
    .await;

    assert_eq!(
        (cancelled.status, h.fake.process(0).texts()),
        (
            QueueStatus::Cancelled,
            vec![
                "first".to_owned(),
                "fourth".to_owned(),
                "second, edited".to_owned()
            ]
        )
    );
}

#[tokio::test]
async fn queue_edits_should_be_refused_once_the_message_was_sent() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;

    let result = h.manager.cancel_queued(first.id).await;

    assert!(matches!(
        result,
        Err(Error::Store(navak_store::Error::NotQueued { .. }))
    ));
}

#[tokio::test]
async fn queue_edits_should_announce_the_change() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let second = h.send(&s.id, "second").await;

    h.manager.cancel_queued(second.id).await.unwrap();

    assert_eq!(h.item(&second, QueueStatus::Cancelled).await, None);
}

// ----- paused-clock helpers -----

/// A harness on the paused clock: waits have no timeout, and sleeping moves
/// virtual time past any window the manager uses.
async fn paused_harness(config: ManagerConfig, manual: bool, store: Store) -> Harness {
    let mut h = harness_with(config, manual, store).await;
    h.paused = true;
    h
}

impl Harness {
    /// Lets every session finish what it started: on the paused clock a sleep
    /// can end while an actor still waits for the store thread, so before and
    /// after time passes the store is drained with round trips (it serves
    /// requests in order, so each one waits for the work queued before it).
    async fn settle(&self) {
        for _ in 0..50 {
            let _ = self.store.call(|_| Ok(())).await;
            tokio::task::yield_now().await;
        }
    }

    /// Lets virtual time pass well beyond the idle timeout of [`config`].
    async fn let_hours_pass(&self) {
        self.settle().await;
        tokio::time::sleep(Duration::from_secs(4 * 3600)).await;
        self.settle().await;
    }

    /// Waits until the session starts or stops waiting for a slot.
    async fn slot_wait(&mut self, id: &SessionId, wanted: bool) {
        self.next(|event| match event {
            ManagerEvent::RuntimeChanged {
                session_id,
                waiting_for_slot,
                ..
            } if session_id == id && *waiting_for_slot == wanted => Some(()),
            _ => None,
        })
        .await;
    }
}

/// A store in a temporary file, plus a second connection to the same file
/// for injecting faults with triggers.
fn file_store() -> (Store, rusqlite::Connection, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("navak.db");
    let store = Store::open(&path).unwrap();
    let side = rusqlite::Connection::open(&path).unwrap();
    (store, side, dir)
}

impl Harness {
    async fn item_status(&self, item: &QueueItem) -> QueueStatus {
        self.status_of(item).await
    }
}

// ----- steering by acknowledgment (finding 1) -----

#[tokio::test]
async fn steer_folded_into_the_running_turn_should_finish_with_it() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "long task").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;

    let steered = h.manager.send(&s.id, "also this", true).await.unwrap();
    let written_at_once = process.texts();
    let written_starts = h
        .next(|event| match event {
            ManagerEvent::QueueChanged {
                item,
                answer_starts,
                ..
            } if item.id == steered.id && item.delivered_at.is_some() => Some(*answer_starts),
            _ => None,
        })
        .await;
    process.take_in().await;
    let taken_starts = h
        .next(|event| match event {
            ManagerEvent::QueueChanged {
                item,
                answer_starts,
                ..
            } if item.id == steered.id && item.taken_at.is_some() => Some(*answer_starts),
            _ => None,
        })
        .await;
    assert!(!written_starts && taken_starts);
    process.complete_turn_acks_first().await;
    // The folded message's own acknowledgment comes first, before the turn ends.
    h.item(&first, QueueStatus::Done).await;
    let steered_outcome = h.item(&steered, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;

    assert_eq!(
        (steered.status, written_at_once, steered_outcome),
        (
            QueueStatus::Sending,
            vec!["long task".to_owned(), "also this".to_owned()],
            Some(TurnOutcome::Completed)
        )
    );
}

#[tokio::test(start_paused = true)]
async fn a_steered_message_started_late_should_keep_the_session_busy_until_answered() {
    let mut h = paused_harness(config(), true, memory_store()).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "long task").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    let steered = h.manager.send(&s.id, "also this", true).await.unwrap();
    let next = h.send(&s.id, "after that").await;

    // The running turn ends without taking the steered message in, and the
    // CLI is slow to start the next turn: hours pass.
    process.complete_turn().await;
    h.item(&first, QueueStatus::Done).await;
    h.let_hours_pass().await;
    let while_waiting = (
        h.item_status(&steered).await,
        h.item_status(&next).await,
        h.stored(&s.id).await.state,
        process.is_alive(),
        process.texts().len(),
    );
    process.start_turn().await;
    process.complete_turn().await;
    h.item(&steered, QueueStatus::Done).await;
    h.item(&next, QueueStatus::Sending).await;

    assert_eq!(
        while_waiting,
        (
            QueueStatus::Sending,
            QueueStatus::Queued,
            SessionState::Active,
            true,
            2
        )
    );
}

#[tokio::test(start_paused = true)]
async fn a_turn_the_manager_did_not_start_should_block_sleep_and_eviction() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = paused_harness(config, true, memory_store()).await;
    let a = h.create(SessionClass::Interactive).await;
    let b = h.create(SessionClass::Interactive).await;
    let first = h.send(&a.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.state(&a.id, SessionState::Idle).await;

    // A turn with nothing of ours in it, e.g. a message the CLI held back.
    process.bare_turn().await;
    h.state(&a.id, SessionState::Active).await;
    let waiting = h.send(&b.id, "b").await;
    h.slot_wait(&b.id, true).await;
    let refused = h.manager.sleep(&a.id).await;
    h.let_hours_pass().await;
    let during = (
        process.is_alive(),
        h.fake.spawned(),
        h.manager.runtime(&b.id).waiting_for_slot,
    );
    process.complete_turn().await;
    h.all(&[
        &state_reached(&a.id, SessionState::Asleep),
        &item_reached(&waiting, QueueStatus::Sending),
    ])
    .await;

    assert!(
        matches!(refused, Err(Error::Busy(_))) && during == (true, 1, true),
        "{during:?}"
    );
}

// ----- interrupt aimed at the message it was meant for (finding 6) -----

#[tokio::test]
async fn an_interrupt_aimed_at_a_finished_turn_should_not_stop_the_next_message() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    eventually("the first turn runs", || h.manager.turn_mark(&s.id).running).await;
    // The caller saw `first` running...
    let mark = h.manager.turn_mark(&s.id);
    process.complete_turn().await;
    h.item(&second, QueueStatus::Sending).await;
    eventually("the second message is written", || {
        process.texts().len() == 2
    })
    .await;

    // ...and by now it is done.
    let stale = h.manager.interrupt_at(&s.id, mark, false).await.unwrap();
    let after_stale = (
        process.inputs().contains(&Input::Interrupt),
        h.manager.runtime(&s.id).paused,
    );
    let current = h.manager.interrupt(&s.id).await.unwrap();

    assert_eq!((stale, after_stale, current), (false, (false, false), true));
}

// ----- the registry after a dead actor (finding 2) -----

#[tokio::test]
async fn a_panicked_session_task_should_be_replaced_and_its_state_repaired() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = harness_with(config, false, memory_store()).await;
    let s = h.create(SessionClass::Interactive).await;
    let other = h.create(SessionClass::Interactive).await;

    let doomed = h.send(&s.id, crate::fake::PANIC_TEXT).await;
    h.item(&doomed, QueueStatus::Interrupted).await;
    h.state(&s.id, SessionState::Failed).await;
    let repaired = (
        h.manager.runtime(&s.id).paused,
        h.fake.live(),
        h.stored(&s.id).await.last_error.is_some(),
    );
    // The slot was freed: another session can start.
    let elsewhere = h.send(&other.id, "elsewhere").await;
    h.item(&elsewhere, QueueStatus::Done).await;
    // And the session itself still answers requests.
    let again = tokio::time::timeout(WAIT, h.manager.send(&s.id, "again", false))
        .await
        .expect("a request to the recovered session must not hang")
        .unwrap();
    h.item(&again, QueueStatus::Done).await;

    assert_eq!(repaired, (true, 0, true));
}

#[tokio::test]
async fn a_request_that_finds_a_dead_actor_should_start_a_fresh_one() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    h.manager.plant_dead_actor(&s.id);

    let item = tokio::time::timeout(WAIT, h.manager.send(&s.id, "hello", false))
        .await
        .expect("a request must not spin on a dead channel")
        .unwrap();
    h.item(&item, QueueStatus::Done).await;
}

// ----- store failures (finding 3) -----

#[tokio::test]
async fn preview_lease_sleep_retires_the_view_even_when_the_state_write_fails() {
    let (store, side, _dir) = file_store();
    let mut h = harness_with(config(), false, store).await;
    let a = h.create(SessionClass::Interactive).await;
    let b = h.create(SessionClass::Interactive).await;
    let opened_asleep = h.manager.preview_lease(&a.id).unwrap();
    let other = h.manager.preview_lease(&b.id).unwrap();
    let item = h.send(&a.id, "wake").await;
    h.item(&item, QueueStatus::Done).await;
    h.state(&a.id, SessionState::Idle).await;
    assert!(
        opened_asleep.is_current(),
        "normal wake must preserve the view"
    );
    side.execute_batch(
        "CREATE TRIGGER fail_sleep BEFORE UPDATE OF state ON sessions
         WHEN NEW.state = 'asleep' BEGIN SELECT RAISE(ABORT, 'injected sleep write'); END;",
    )
    .unwrap();
    h.manager.sleep(&a.id).await.unwrap();
    assert_eq!(h.fake.live(), 0);
    assert_eq!(h.stored(&a.id).await.state, SessionState::Idle);
    assert!(!opened_asleep.is_current());
    opened_asleep.revoked().await;
    assert!(h.manager.preview_lease(&a.id).unwrap().is_current());
    assert!(other.is_current());
}

#[tokio::test]
async fn preview_lease_failed_delete_retires_old_grants_and_releases_the_open_fence() {
    let (store, side, _dir) = file_store();
    let h = harness_with(config(), false, store).await;
    let session = h.create(SessionClass::Interactive).await;
    let old = h.manager.preview_lease(&session.id).unwrap();
    side.execute_batch(
        "CREATE TRIGGER fail_delete BEFORE DELETE ON sessions
         BEGIN SELECT RAISE(ABORT, 'injected delete'); END;",
    )
    .unwrap();
    assert!(h.manager.delete(&session.id).await.is_err());
    assert!(!old.is_current());
    assert!(h.manager.preview_lease(&session.id).unwrap().is_current());
    assert_eq!(h.stored(&session.id).await.state, SessionState::Asleep);
}

#[tokio::test]
async fn preview_lease_a_superseded_import_cannot_reopen_while_its_publication_finishes() {
    let (store, side, _dir) = file_store();
    let h = harness_with(config(), false, store).await;
    let imported = h.create(SessionClass::Interactive).await;
    let owner = h.create(SessionClass::Interactive).await;
    side.execute(
        "UPDATE sessions SET origin='imported', agent_session_id='fixture-thread' WHERE id=?1",
        [imported.id.as_str()],
    )
    .unwrap();
    assert!(h.manager.preview_project(&imported.id).await.is_ok());
    // The store retains the old row and its displayed agent id until an
    // already approved publication finishes. The canonical owner has changed.
    side.execute(
        "UPDATE sessions SET agent_session_id=NULL WHERE id=?1",
        [imported.id.as_str()],
    )
    .unwrap();
    side.execute(
        "INSERT INTO settings(key, value) VALUES (?1, 'fixture-thread')",
        [format!("merging_import:{}", imported.id)],
    )
    .unwrap();
    side.execute(
        "UPDATE sessions SET agent_session_id='fixture-thread' WHERE id=?1",
        [owner.id.as_str()],
    )
    .unwrap();
    assert!(h.manager.session(&imported.id).await.is_ok());
    assert!(h.manager.preview_project(&imported.id).await.is_err());
    assert!(h.manager.preview_project(&owner.id).await.is_ok());
}

#[tokio::test]
async fn a_store_failure_while_claiming_should_pause_the_queue_and_idle() {
    let (store, side, _dir) = file_store();
    let mut h = harness_with(config(), false, store).await;
    let s = h.create(SessionClass::Interactive).await;
    side.execute_batch(
        "CREATE TRIGGER fail_claim BEFORE UPDATE OF status ON queue_items
         WHEN NEW.status = 'sending' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .unwrap();

    let item = h.send(&s.id, "hello").await;
    h.state(&s.id, SessionState::Idle).await;
    let stuck = (
        h.item_status(&item).await,
        h.manager.runtime(&s.id).paused,
        h.fake.live(),
    );
    side.execute_batch("DROP TRIGGER fail_claim;").unwrap();
    h.manager.resume_queue(&s.id).await.unwrap();
    h.item(&item, QueueStatus::Done).await;

    assert_eq!(stuck, (QueueStatus::Queued, true, 1));
}

#[tokio::test]
async fn a_store_failure_while_waking_should_fail_the_session_and_free_the_slot() {
    let (store, side, _dir) = file_store();
    let mut config = config();
    config.max_interactive = 1;
    let mut h = harness_with(config, false, store).await;
    let s = h.create(SessionClass::Interactive).await;
    let other = h.create(SessionClass::Interactive).await;
    side.execute_batch(
        "CREATE TRIGGER fail_wake BEFORE UPDATE OF state ON sessions
         WHEN NEW.state = 'waking' AND NEW.id = (SELECT id FROM sessions ORDER BY created_at, id LIMIT 1)
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .unwrap();
    let first_id = h
        .store
        .call(|db| {
            db.sessions(&navak_store::SessionFilter::default())
                .map(|mut all| {
                    all.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
                    all[0].id.clone()
                })
        })
        .await
        .unwrap();
    let (failing, working) = if first_id == s.id {
        (&s, &other)
    } else {
        (&other, &s)
    };

    h.send(&failing.id, "hello").await;
    h.state(&failing.id, SessionState::Failed).await;
    let failed = (
        h.stored(&failing.id).await.last_error.unwrap_or_default(),
        h.manager.runtime(&failing.id).paused,
        h.fake.spawned(),
    );
    let item = h.send(&working.id, "works").await;
    h.item(&item, QueueStatus::Done).await;

    assert!(
        failed.0.contains("injected") && failed.1 && failed.2 == 0,
        "{failed:?}"
    );
}

// ----- a CLI that stops reading stdin (finding 4) -----

#[tokio::test(start_paused = true)]
async fn a_write_that_never_completes_should_fail_the_process() {
    let mut h = paused_harness(config(), false, memory_store()).await;
    h.fake.stall_writes();
    let s = h.create(SessionClass::Interactive).await;

    let item = h.send(&s.id, "hello").await;
    h.item(&item, QueueStatus::Interrupted).await;
    h.state(&s.id, SessionState::Failed).await;

    assert_eq!((h.manager.runtime(&s.id).paused, h.fake.live()), (true, 0));
}

// ----- shutdown deadline (finding 5) -----

#[tokio::test(start_paused = true)]
async fn shutdown_should_keep_its_deadline_when_an_inbox_is_full() {
    let mut config = config();
    config.write_timeout = Duration::from_secs(10 * 3600);
    let h = paused_harness(config, false, memory_store()).await;
    h.fake.stall_writes();
    let s = h.create(SessionClass::Interactive).await;
    h.send(&s.id, "stuck").await;
    // The actor is stuck writing; fill its inbox behind it.
    for _ in 0..(crate::actor::INBOX_CAPACITY + 8) {
        let manager = h.manager.clone();
        let id = s.id.clone();
        tokio::spawn(async move {
            let _ = manager.resume_queue(&id).await;
        });
    }
    tokio::task::yield_now().await;

    let started = tokio::time::Instant::now();
    h.manager.shutdown().await;

    assert!(started.elapsed() <= Duration::from_secs(1 + 15));
}

#[tokio::test(start_paused = true)]
async fn shutdown_during_a_spawn_should_stop_the_new_process_without_sending() {
    let mut h = paused_harness(config(), false, memory_store()).await;
    h.fake.set_spawn_delay(Duration::from_secs(5));
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "hello").await;
    h.state(&s.id, SessionState::Waking).await;

    h.manager.shutdown().await;

    assert_eq!(
        (
            h.fake.live(),
            h.fake.process(0).texts().len(),
            h.item_status(&item).await,
            h.stored(&s.id).await.state,
        ),
        (0, 0, QueueStatus::Queued, SessionState::Asleep)
    );
}

// ----- compare-and-set delivery (finding 7) -----

#[tokio::test]
async fn a_cancel_that_lands_first_should_win_over_delivery() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;

    // Another writer cancels straight in the store, bypassing the actor.
    let id = second.id;
    h.store
        .call(move |db| db.cancel_queue_item(id))
        .await
        .unwrap();
    process.complete_turn().await;
    h.state(&s.id, SessionState::Idle).await;

    assert_eq!(
        (h.item_status(&second).await, process.texts()),
        (QueueStatus::Cancelled, vec!["first".to_owned()])
    );
}

// ----- sleep, delete and eviction races (finding 8 and the reviewer's list) -----

#[tokio::test(start_paused = true)]
async fn sleep_while_waiting_for_a_slot_should_cancel_the_wait_and_pause() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = paused_harness(config, true, memory_store()).await;
    let busy = h.create(SessionClass::Interactive).await;
    let waiting = h.create(SessionClass::Interactive).await;
    let first = h.send(&busy.id, "busy").await;
    h.item(&first, QueueStatus::Sending).await;
    let queued = h.send(&waiting.id, "waits").await;

    h.manager.sleep(&waiting.id).await.unwrap();
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.state(&busy.id, SessionState::Idle).await;
    h.let_hours_pass().await;

    assert_eq!(
        (
            h.manager.runtime(&waiting.id).paused,
            h.manager.runtime(&waiting.id).waiting_for_slot,
            h.item_status(&queued).await,
            h.fake.spawned(),
        ),
        (true, false, QueueStatus::Queued, 1)
    );
}

#[tokio::test(start_paused = true)]
async fn a_slot_freed_during_a_limit_hold_should_not_start_the_waiting_session() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = paused_harness(config, true, memory_store()).await;
    let busy = h.create(SessionClass::Interactive).await;
    let waiting = h.create(SessionClass::Interactive).await;
    let first = h.send(&busy.id, "busy").await;
    h.item(&first, QueueStatus::Sending).await;
    let queued = h.send(&waiting.id, "waits").await;

    h.manager.hold_for_limits(AgentKind::Claude, true);
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.state(&busy.id, SessionState::Idle).await;
    h.let_hours_pass().await;
    let held = (
        h.manager.runtime(&waiting.id).waiting_for_slot,
        h.item_status(&queued).await,
        h.fake.spawned(),
    );
    h.manager.hold_for_limits(AgentKind::Claude, false);
    h.manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();
    h.item(&queued, QueueStatus::Sending).await;

    assert_eq!(held, (false, QueueStatus::Queued, 1));
    assert_eq!(h.fake.spawned(), 2);
}

#[tokio::test(start_paused = true)]
async fn interrupt_should_cancel_a_wait_for_a_slot() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = paused_harness(config, true, memory_store()).await;
    let busy = h.create(SessionClass::Interactive).await;
    let waiting = h.create(SessionClass::Interactive).await;
    let first = h.send(&busy.id, "busy").await;
    h.item(&first, QueueStatus::Sending).await;
    h.send(&waiting.id, "waits").await;

    let cancelled = h.manager.interrupt(&waiting.id).await.unwrap();
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.state(&busy.id, SessionState::Idle).await;
    // Past the idle window: `busy` sleeps, and nothing wakes `waiting`.
    h.state(&busy.id, SessionState::Asleep).await;
    h.let_hours_pass().await;

    assert_eq!(
        (cancelled, h.manager.runtime(&waiting.id), h.fake.spawned(),),
        (
            true,
            crate::RuntimeStatus {
                paused: true,
                waiting_for_slot: false,
                pid: None,
                outbox_unguarded: false,
            },
            1,
        )
    );
}

#[tokio::test(start_paused = true)]
async fn start_should_recover_from_a_crash_without_resending_anything() {
    let store = memory_store();
    let (session, sending, queued) = store
        .call(|db| {
            let s = db.create_session(&new_session(SessionClass::Interactive))?;
            let sending = db.push_queue_item(&s.id, "was running")?;
            let queued = db.push_queue_item(&s.id, "was waiting")?;
            db.set_queue_status(sending.id, QueueStatus::Sending)?;
            db.set_session_state(&s.id, SessionState::Active, None)?;
            Ok((s, sending, queued))
        })
        .await
        .unwrap();

    let h = paused_harness(config(), false, store).await;
    h.let_hours_pass().await;

    assert_eq!(
        (
            h.manager.recovery().interrupted.clone(),
            h.stored(&session.id).await.state,
            h.item_status(&sending).await,
            h.item_status(&queued).await,
            h.manager.runtime(&session.id).paused,
            h.fake.spawned(),
        ),
        (
            vec![sending.id],
            SessionState::Asleep,
            QueueStatus::Interrupted,
            QueueStatus::Queued,
            true,
            0
        )
    );
}

#[tokio::test(start_paused = true)]
async fn delete_while_waiting_for_a_slot_should_leave_no_waiter_behind() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = paused_harness(config, true, memory_store()).await;
    let busy = h.create(SessionClass::Interactive).await;
    let doomed = h.create(SessionClass::Interactive).await;
    let later = h.create(SessionClass::Interactive).await;
    let first = h.send(&busy.id, "busy").await;
    h.item(&first, QueueStatus::Sending).await;
    h.send(&doomed.id, "waits").await;

    h.manager.delete(&doomed.id).await.unwrap();
    let next = h.send(&later.id, "later").await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.item(&next, QueueStatus::Sending).await;
    // `Sending` is stored before the write; the turn waits for the write.
    h.fake.process(1).start_turn().await;

    let id = doomed.id.clone();
    let gone = h.store.call(move |db| db.session(&id)).await;
    assert!(
        matches!(gone, Err(navak_store::Error::SessionNotFound(_))),
        "{gone:?}"
    );
    assert_eq!(
        (
            h.fake.spawned(),
            h.fake.process(1).texts(),
            h.fake.max_live()
        ),
        (2, vec!["later".to_owned()], 1)
    );
}

#[tokio::test]
async fn delete_mid_turn_should_stop_the_process() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    h.manager.delete(&s.id).await.unwrap();
    h.next(|event| matches!(event, ManagerEvent::SessionDeleted(id) if *id == s.id).then_some(()))
        .await;

    assert!(h.fake.live() == 0 && !h.fake.process(0).is_alive());
}

// Real time, not the paused clock: on the paused clock A's idle timer can
// fire while the runtime waits for the store, and A would then sleep on its
// own instead of being evicted.
#[tokio::test]
async fn a_send_to_a_session_being_evicted_should_wait_its_turn() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = harness_with(config, false, memory_store()).await;
    let gate = h.fake.hold_shutdowns();
    let a = h.create(SessionClass::Interactive).await;
    let b = h.create(SessionClass::Interactive).await;
    let first = h.send(&a.id, "a1").await;
    h.item(&first, QueueStatus::Done).await;
    h.state(&a.id, SessionState::Idle).await;

    // B needs the only slot, so A is asked to sleep. B announces its wait only
    // after the eviction is in A's inbox, so the message for A comes after it
    // and finds A's process shutting down (held there by the gate).
    let from_b = h.send(&b.id, "b1").await;
    h.slot_wait(&b.id, true).await;
    let again = h.send(&a.id, "a2").await;
    let while_evicting = (
        h.item_status(&again).await,
        h.fake.process(0).is_alive(),
        h.fake.spawned(),
    );
    gate.open();
    let order = h
        .all(&[
            &item_reached(&from_b, QueueStatus::Done),
            &item_reached(&again, QueueStatus::Done),
        ])
        .await;

    assert_eq!(
        (
            while_evicting,
            order,
            h.fake.max_live(),
            h.fake.spawned(),
            h.fake.process(1).texts(),
            h.fake.process(2).texts()
        ),
        (
            (QueueStatus::Queued, true, 1),
            vec![0, 1],
            1,
            3,
            vec!["b1".to_owned()],
            vec!["a2".to_owned()]
        )
    );
}

/// Polls `fut` once, without yielding to the runtime.
async fn poll_once<F: std::future::Future>(
    mut fut: std::pin::Pin<&mut F>,
) -> std::task::Poll<F::Output> {
    std::future::poll_fn(|cx| std::task::Poll::Ready(fut.as_mut().poll(cx))).await
}

/// An eviction is only a request (see `slots`): a session that gets a message
/// before it acts on the request keeps its process and answers first, and the
/// waiting session gets the slot once the first one is idle again.
///
/// The order is built by hand. A waiter that goes through its own actor asks
/// for the slot only after a round trip to the store thread, and whether that
/// ends before or after the message reaches the idle session is up to the
/// thread scheduler; in the other order the session rightly sleeps first (see
/// `a_send_to_a_session_being_evicted_should_wait_its_turn`).
#[tokio::test]
async fn an_idle_session_that_gets_work_before_its_eviction_should_keep_its_process() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = harness_with(config, false, memory_store()).await;
    let a = h.create(SessionClass::Interactive).await;
    let first = h.send(&a.id, "a1").await;
    h.item(&first, QueueStatus::Done).await;
    h.state(&a.id, SessionState::Idle).await;

    // On the current-thread runtime A cannot run before this test yields, so
    // A's inbox ends up holding the message and then the eviction, with A
    // still idle when the eviction is asked for. `unconstrained` keeps the
    // task budget from postponing the send past the first poll.
    let waiter = SessionId("waiter".to_owned());
    let (waits_for_a, evicted, acquired, again) = {
        let mut send = std::pin::pin!(tokio::task::unconstrained(
            h.manager.send(&a.id, "a2", false)
        ));
        let waits_for_a = poll_once(send.as_mut()).await.is_pending();
        let (acquired, evictions) = h
            .manager
            .slots()
            .acquire(SessionClass::Interactive, &waiter);
        let evicted: Vec<SessionId> = evictions.iter().map(|e| e.id.clone()).collect();
        evictions
            .into_iter()
            .for_each(crate::slots::Eviction::deliver);
        (waits_for_a, evicted, acquired, send.await.unwrap())
    };
    h.item(&again, QueueStatus::Done).await;
    h.state(&a.id, SessionState::Asleep).await;
    let handed_over = match acquired {
        crate::slots::Acquired::Waiting(rx) => tokio::time::timeout(WAIT, rx).await,
        crate::slots::Acquired::Granted(_) => panic!("the only slot is A's"),
    };

    assert_eq!(
        (
            waits_for_a,
            evicted,
            h.fake.spawned(),
            h.fake.process(0).texts(),
            matches!(handed_over, Ok(Ok(_)))
        ),
        (
            true,
            vec![a.id.clone()],
            1,
            vec!["a1".to_owned(), "a2".to_owned()],
            true
        )
    );
}

/// End to end with a real second session: a message that A has stored before
/// B asks for the slot is answered on A's process, and B gets the slot after.
#[tokio::test]
async fn work_stored_before_another_session_asks_for_the_slot_should_be_answered_first() {
    let mut config = config();
    config.max_interactive = 1;
    let mut h = harness_with(config, false, memory_store()).await;
    let a = h.create(SessionClass::Interactive).await;
    let b = h.create(SessionClass::Interactive).await;
    let first = h.send(&a.id, "a1").await;
    h.item(&first, QueueStatus::Done).await;
    h.state(&a.id, SessionState::Idle).await;

    // `send` returns once A has stored the message, so any eviction B's
    // request causes reaches A's inbox after it.
    let again = h.send(&a.id, "a2").await;
    let from_b = h.send(&b.id, "b1").await;
    let order = h
        .all(&[
            &item_reached(&from_b, QueueStatus::Done),
            &item_reached(&again, QueueStatus::Done),
        ])
        .await;

    assert_eq!(
        (
            order,
            h.fake.max_live(),
            h.fake.spawned(),
            h.fake.process(0).texts(),
            h.fake.process(1).texts()
        ),
        (
            vec![1, 0],
            1,
            2,
            vec!["a1".to_owned(), "a2".to_owned()],
            vec!["b1".to_owned()]
        )
    );
}

/// `(session, profile)` of every attach.
type Attached = Arc<std::sync::Mutex<Vec<(SessionId, Option<String>)>>>;

/// Records what the manager asks of the MCP provider.
#[derive(Clone, Default)]
struct FakeMcp {
    attached: Attached,
    detached: Arc<std::sync::atomic::AtomicUsize>,
    refuse: Option<String>,
}

impl crate::McpProvider for FakeMcp {
    fn attach(
        &self,
        session: &Session,
    ) -> crate::BoxFuture<'static, Result<crate::McpAttachment, String>> {
        self.attached
            .lock()
            .unwrap()
            .push((session.id.clone(), session.mcp_profile.clone()));
        let result = match &self.refuse {
            Some(message) => Err(message.clone()),
            None => {
                let detached = Arc::clone(&self.detached);
                Ok(
                    crate::McpAttachment::new(vec![format!("gateway-{}.json", session.id)])
                        .on_detach(move || {
                            detached.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }),
                )
            }
        };
        Box::pin(async move { result })
    }
}

impl FakeMcp {
    fn detached(&self) -> usize {
        self.detached.load(std::sync::atomic::Ordering::SeqCst)
    }
}

async fn mcp_harness(mcp: FakeMcp) -> Harness {
    let fake = FakeSpawner::new(false);
    let store = memory_store();
    let manager = SessionManager::with_mcp(
        store.clone(),
        config(),
        Arc::new(fake.clone()),
        Some(Arc::new(mcp)),
    )
    .await
    .unwrap();
    let events = manager.subscribe();
    Harness {
        manager,
        fake,
        store,
        events,
        paused: false,
    }
}

#[tokio::test]
async fn a_provider_should_put_its_mcp_config_first_and_make_it_strict() {
    let mcp = FakeMcp::default();
    let mut h = mcp_harness(mcp.clone()).await;
    let mut new = new_session(SessionClass::Interactive);
    new.mcp_profile = Some("web".to_owned());
    let s = h.manager.create(new).await.unwrap();

    let item = h.send(&s.id, "hi").await;
    h.item(&item, QueueStatus::Done).await;

    let spawn = &h.fake.spawns()[0];
    assert_eq!(
        (
            spawn.mcp_config.clone(),
            spawn.strict_mcp_config,
            mcp.attached.lock().unwrap().clone(),
            mcp.detached(),
        ),
        (
            vec![
                format!("gateway-{}.json", s.id),
                r#"{"mcpServers":{}}"#.to_owned()
            ],
            true,
            vec![(s.id.clone(), Some("web".to_owned()))],
            0,
        )
    );
}

#[tokio::test]
async fn sleep_should_detach_the_mcp_servers_once_the_process_is_gone() {
    let mcp = FakeMcp::default();
    let mut h = mcp_harness(mcp.clone()).await;
    let s = h.create(SessionClass::Interactive).await;
    h.send(&s.id, "hi").await;
    h.state(&s.id, SessionState::Idle).await;
    let while_awake = mcp.detached();

    h.manager.sleep(&s.id).await.unwrap();

    assert_eq!((while_awake, mcp.detached(), h.fake.live()), (0, 1, 0));
}

#[tokio::test]
async fn delete_should_detach_the_mcp_servers() {
    let mcp = FakeMcp::default();
    let mut h = mcp_harness(mcp.clone()).await;
    let s = h.create(SessionClass::Interactive).await;
    h.send(&s.id, "hi").await;
    h.state(&s.id, SessionState::Idle).await;

    h.manager.delete(&s.id).await.unwrap();

    assert_eq!((mcp.detached(), h.fake.live()), (1, 0));
}

#[tokio::test]
async fn a_refused_mcp_attach_should_fail_the_session_without_a_process() {
    let mcp = FakeMcp {
        refuse: Some("no profile is called \"ghost\"".to_owned()),
        ..FakeMcp::default()
    };
    let mut h = mcp_harness(mcp).await;
    let s = h.create(SessionClass::Interactive).await;

    h.send(&s.id, "hi").await;
    h.state(&s.id, SessionState::Failed).await;

    let stored = h.stored(&s.id).await;
    assert!(
        h.fake.spawned() == 0
            && stored
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("ghost")),
        "{stored:?}"
    );
}

/// Matches a `SessionUpdated` of `id` for which `check` holds.
fn updated(id: &SessionId, check: impl Fn(&Session) -> bool) -> impl Fn(&ManagerEvent) -> bool {
    let id = id.clone();
    move |event| matches!(event, ManagerEvent::SessionUpdated(s) if s.id == id && check(s))
}

#[tokio::test]
async fn a_finished_turn_should_stay_unread_until_marked_read_or_answered() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "hello").await;
    // The unread mark is stored and announced before the item is done.
    h.item(&item, QueueStatus::Done).await;
    let unread = h.stored(&s.id).await.unread_since;

    let read = h.manager.mark_read(&s.id).await.unwrap();
    h.all(&[&updated(&s.id, |s| s.unread_since.is_none())])
        .await;
    let again = h.send(&s.id, "more").await;
    h.item(&again, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;
    let before_answer = h.stored(&s.id).await.unread_since;
    h.send(&s.id, "and more").await;
    // Read from the announcement of the answer, not from the store: the
    // fake answers at once, and its turn end sets a new mark.
    let after_answer = h
        .next(|event| match event {
            ManagerEvent::SessionUpdated(session) if session.id == s.id => {
                Some(session.unread_since)
            }
            _ => None,
        })
        .await;

    assert_eq!(
        (
            unread.is_some(),
            read.unread_since,
            before_answer.is_some(),
            after_answer
        ),
        (true, None, true, None)
    );
}

#[tokio::test]
async fn an_interrupted_turn_should_not_become_unread() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    h.manager.interrupt(&s.id).await.unwrap();
    h.item(&item, QueueStatus::Done).await;

    assert_eq!(h.stored(&s.id).await.unread_since, None);
}

#[tokio::test]
async fn archive_should_refuse_a_running_turn_and_put_an_idle_session_to_sleep() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;

    let refused = h.manager.archive(&s.id).await;
    process.complete_turn().await;
    h.state(&s.id, SessionState::Idle).await;
    let archived = h.manager.archive(&s.id).await.unwrap();
    let live_after = h.fake.live();
    h.manager.unarchive(&s.id).await.unwrap();
    let restored = h.stored(&s.id).await;

    assert!(
        matches!(
            refused,
            Err(Error::Store(navak_store::Error::SessionBusy(_)))
        ) && archived.archived
            && archived.state == SessionState::Asleep
            && live_after == 0
            && !restored.archived,
        "refused {refused:?}, archived {archived:?}, live {live_after}"
    );
}

#[tokio::test]
async fn a_message_to_an_archived_session_should_bring_it_back() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    h.manager.archive(&s.id).await.unwrap();

    let item = h.send(&s.id, "back to work").await;
    h.item(&item, QueueStatus::Done).await;

    assert!(!h.stored(&s.id).await.archived);
}

#[tokio::test]
async fn pin_and_rename_should_be_stored_and_announced() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;

    h.manager.set_pinned(&s.id, true).await.unwrap();
    let renamed = h
        .manager
        .rename(&s.id, Some("  Мой   проект ".to_owned()))
        .await
        .unwrap();
    let order = h
        .all(&[
            &updated(&s.id, |s| s.pinned),
            &updated(&s.id, |s| s.custom_title.as_deref() == Some("Мой проект")),
        ])
        .await;
    let reset = h.manager.rename(&s.id, Some(" ".to_owned())).await.unwrap();

    assert_eq!(
        (
            renamed.title.as_str(),
            order.len(),
            reset.custom_title,
            reset.pinned
        ),
        ("Мой проект", 2, None, true)
    );
}

#[tokio::test]
async fn a_session_renamed_before_its_first_message_should_still_get_an_automatic_title() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    h.manager
        .rename(&s.id, Some("Mine".to_owned()))
        .await
        .unwrap();
    let item = h.send(&s.id, "Fix the login").await;
    h.item(&item, QueueStatus::Done).await;

    let back = h.manager.rename(&s.id, None).await.unwrap();

    assert_eq!(back.title, "Fix the login");
}

#[tokio::test]
async fn a_process_dying_mid_turn_should_want_the_users_attention() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    h.fake.process(0).die(&["Error: boom"]);
    h.state(&s.id, SessionState::Failed).await;

    assert!(h.stored(&s.id).await.unread_since.is_some());
}

mod attachments {
    use navak_agents::claude::UserBlock;
    use navak_core::model::AttachmentKind;

    use super::*;
    use crate::{AttachmentError, Piece};

    const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

    async fn with_store(dir: &std::path::Path) -> Harness {
        let mut config = config();
        config.attachments_dir = Some(dir.join("attachments"));
        harness_with(config, false, memory_store()).await
    }

    fn put(h: &Harness, session: &SessionId, name: &str, data: &[u8]) -> String {
        let store = h.manager.attachment_store().unwrap();
        let piece = Piece {
            upload: None,
            name: Some(name),
            offset: 0,
            data,
            last: true,
        };
        store.put_piece(session, piece).unwrap().id
    }

    #[tokio::test]
    async fn a_picture_and_a_file_should_reach_the_agent_as_an_image_block_and_a_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = with_store(dir.path()).await;
        let session = h.create(SessionClass::Interactive).await;
        let png = navak_agents::base64::decode(PNG_3X2).unwrap();
        let picture = put(&h, &session.id, "shot.png", &png);
        let notes = put(&h, &session.id, "notes.txt", b"hello");

        let item = h
            .manager
            .send_with(&session.id, "look", false, &[picture, notes])
            .await
            .unwrap();
        h.item(&item, QueueStatus::Done).await;

        let kinds: Vec<_> = item.attachments.iter().map(|a| a.kind).collect();
        assert_eq!(kinds, [AttachmentKind::Image, AttachmentKind::File]);
        let blocks = h.fake.process(0).blocks();
        let [message] = blocks.as_slice() else {
            panic!("expected one message with blocks, got {blocks:?}");
        };
        let [
            UserBlock::Text(text),
            UserBlock::Image {
                media_type,
                path,
                bytes,
            },
        ] = message.as_slice()
        else {
            panic!("expected text then a picture, got {message:?}");
        };
        let session_dir = dir.path().join("attachments").join(&session.id.0);
        assert!(
            text.starts_with("look\n\nAttached files:\n- notes.txt: "),
            "{text}"
        );
        assert!(text.contains(&session_dir.display().to_string()), "{text}");
        assert!(text.ends_with("file.txt"), "{text}");
        assert_eq!(
            (media_type.as_str(), std::fs::read(path).unwrap(), *bytes),
            ("image/png", png.clone(), png.len() as u64)
        );
        // The agent may read the session's attachment directory.
        assert_eq!(h.fake.spawns()[0].add_dirs, [session_dir]);
    }

    #[tokio::test]
    async fn unknown_unfinished_or_too_many_attachments_should_be_refused_before_queueing() {
        let dir = tempfile::tempdir().unwrap();
        let h = with_store(dir.path()).await;
        let session = h.create(SessionClass::Interactive).await;
        let store = h.manager.attachment_store().unwrap();
        let half = store
            .put_piece(
                &session.id,
                Piece {
                    upload: None,
                    name: Some("a.bin"),
                    offset: 0,
                    data: b"half",
                    last: false,
                },
            )
            .unwrap();
        let send = |ids: Vec<String>| {
            let manager = h.manager.clone();
            let id = session.id.clone();
            async move { manager.send_with(&id, "x", false, &ids).await }
        };

        let unknown = send(vec!["0".repeat(32)]).await;
        let unfinished = send(vec![half.id.clone()]).await;
        let many = send(vec![half.id.clone(); 21]).await;

        assert!(matches!(
            unknown,
            Err(Error::Attachment(AttachmentError::NotFound(_)))
        ));
        assert!(matches!(
            unfinished,
            Err(Error::Attachment(AttachmentError::Conflict(_)))
        ));
        assert!(matches!(
            many,
            Err(Error::Attachment(AttachmentError::BadRequest(_)))
        ));
        assert!(h.manager.queue(&session.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn pictures_of_one_message_past_the_turn_budget_should_be_refused_before_queueing() {
        let dir = tempfile::tempdir().unwrap();
        let h = with_store(dir.path()).await;
        let session = h.create(SessionClass::Interactive).await;
        let mut picture = navak_agents::base64::decode(PNG_3X2).unwrap();
        picture.resize(5 * 1024 * 1024, 0);
        let ids: Vec<String> = (0..3)
            .map(|n| put(&h, &session.id, &format!("p{n}.png"), &picture))
            .collect();

        let sent = h.manager.send_with(&session.id, "look", false, &ids).await;

        assert!(
            matches!(sent, Err(Error::Attachment(AttachmentError::TooLarge(_)))),
            "{sent:?}"
        );
        assert!(h.manager.queue(&session.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_message_whose_attachments_cannot_be_read_should_hold_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = with_store(dir.path()).await;
        let session = h.create(SessionClass::Interactive).await;
        let unreadable = navak_core::model::Attachment {
            id: "unreadable".to_owned(),
            name: "unreadable".to_owned(),
            kind: AttachmentKind::File,
            media_type: "application/octet-stream".to_owned(),
            bytes: 0,
            width: None,
            height: None,
            pending: false,
        };
        let id = session.id.clone();
        let item = h
            .store
            .call(move |db| db.push_queue_item_with(&id, "with files", &[unreadable]))
            .await
            .unwrap();

        h.manager.resume_queue(&session.id).await.unwrap();
        let paused = h
            .next(|event| match event {
                ManagerEvent::RuntimeChanged { queue_paused, .. } => Some(*queue_paused),
                ManagerEvent::QueueChanged { item: changed, .. }
                    if changed.id == item.id && changed.status != QueueStatus::Queued =>
                {
                    Some(false)
                }
                _ => None,
            })
            .await;

        assert!(paused, "the message left the queue");
        assert_eq!(h.status_of(&item).await, QueueStatus::Queued);
        assert_eq!(h.fake.spawned(), 0, "nothing should be started for it");
    }

    #[tokio::test]
    async fn deleting_a_session_should_delete_its_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let h = with_store(dir.path()).await;
        let session = h.create(SessionClass::Interactive).await;
        put(&h, &session.id, "a.txt", b"x");
        let session_dir = dir.path().join("attachments").join(&session.id.0);
        assert!(session_dir.is_dir());

        h.manager.delete(&session.id).await.unwrap();

        assert!(!session_dir.exists());
    }

    #[tokio::test]
    async fn without_a_store_attachments_should_be_refused() {
        let h = harness(false).await;
        let session = h.create(SessionClass::Interactive).await;

        let sent = h
            .manager
            .send_with(&session.id, "x", false, &["0".repeat(32)])
            .await;

        assert!(matches!(
            sent,
            Err(Error::Attachment(AttachmentError::BadRequest(_)))
        ));
    }

    #[test]
    fn blocks_of_a_message_should_list_files_and_name_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::AttachmentStore::new(dir.path(), crate::AttachmentLimits::default());
        let session = SessionId("s".to_owned());
        let file = store
            .put_piece(
                &session,
                Piece {
                    upload: None,
                    name: Some("a.md"),
                    offset: 0,
                    data: b"# a",
                    last: true,
                },
            )
            .unwrap();
        let mut gone = file.clone();
        gone.id = "f".repeat(32);
        gone.name = "old.pdf".to_owned();

        let blocks =
            crate::actor::message_parts(Some(&store), &session, "", &[file.clone(), gone]).0;

        let path = dir.path().join("s").join(&file.id).join("file.md");
        assert_eq!(
            blocks,
            [UserBlock::Text(format!(
                "Attached files:\n- a.md: {}\n\n(Attachments no longer available: old.pdf)",
                path.display()
            ))]
        );
    }
}

// ----- delivery modes, steering a waiting message, stop and settings -----

#[tokio::test]
async fn steering_a_waiting_message_should_send_it_into_the_running_turn_ahead_of_the_rest() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "long task").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    let waiting = h.send(&s.id, "later").await;
    let urgent = h.send(&s.id, "look at this").await;

    let steered = h.manager.steer_queued(urgent.id).await.unwrap();
    let written = process.texts();
    let queue = h.manager.queue(&s.id).await.unwrap();

    let rows: Vec<_> = queue
        .iter()
        .map(|item| (item.text.as_str(), item.status, item.delivery))
        .collect();
    assert_eq!(
        (steered.status, steered.delivery, written),
        (
            QueueStatus::Sending,
            DeliveryMode::Steer,
            vec!["long task".to_owned(), "look at this".to_owned()]
        )
    );
    assert_eq!(
        rows,
        [
            ("long task", QueueStatus::Sending, DeliveryMode::AfterTurn),
            ("look at this", QueueStatus::Sending, DeliveryMode::Steer),
            ("later", QueueStatus::Queued, DeliveryMode::AfterTurn),
        ]
    );
    assert_eq!(h.status_of(&waiting).await, QueueStatus::Queued);
}

#[tokio::test]
async fn steering_a_message_already_taken_should_be_refused_and_send_nothing_twice() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "long task").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);

    let again = h.manager.steer_queued(first.id).await;

    assert!(
        matches!(
            again,
            Err(Error::Store(navak_store::Error::NotQueued { .. }))
        ),
        "{again:?}"
    );
    assert_eq!(process.texts(), ["long task"]);
}

#[tokio::test]
async fn steering_a_waiting_message_without_a_turn_should_send_it_first() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "one").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    let second = h.send(&s.id, "two").await;
    let third = h.send(&s.id, "three").await;
    // Paused, as after a stop: nothing goes on its own.
    process.start_turn().await;
    h.manager.interrupt(&s.id).await.unwrap();
    h.item(&first, QueueStatus::Done).await;

    h.manager.steer_queued(third.id).await.unwrap();
    h.item(&third, QueueStatus::Sending).await;
    eventually("the steered message is written", || {
        process.texts().len() == 2
    })
    .await;

    assert_eq!(process.texts(), ["one", "three"]);
    assert_eq!(h.status_of(&second).await, QueueStatus::Queued);
}

#[tokio::test]
async fn a_slash_command_should_not_go_into_a_running_turn() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "long task").await;
    h.item(&first, QueueStatus::Sending).await;
    let command = h.send(&s.id, "  /review").await;

    let steered = h.manager.steer_queued(command.id).await;
    let sent = h
        .manager
        .send_as(&s.id, "/compact", DeliveryMode::Steer, &[])
        .await;

    assert!(matches!(steered, Err(Error::BadRequest(_))), "{steered:?}");
    assert!(matches!(sent, Err(Error::BadRequest(_))), "{sent:?}");
    let texts: Vec<_> = h
        .manager
        .queue(&s.id)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.text)
        .collect();
    assert_eq!(texts, ["long task", "  /review"]);
}

#[tokio::test]
async fn a_delivered_message_should_carry_when_it_was_written_and_taken_in() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "hello").await;
    let written = h
        .next(|event| match event {
            ManagerEvent::QueueChanged {
                item,
                answer_starts,
                ..
            } if item.delivered_at.is_some() => {
                assert!(*answer_starts);
                Some(item.clone())
            }
            _ => None,
        })
        .await;
    let process = h.fake.process(0);

    process.start_turn().await;
    let taken = h
        .next(|event| match event {
            ManagerEvent::QueueChanged { item, .. } if item.taken_at.is_some() => {
                Some(item.clone())
            }
            _ => None,
        })
        .await;

    assert!(written.delivered_at.is_some() && written.taken_at.is_none());
    assert_eq!(
        (taken.id, taken.status, taken.delivered_at),
        (first.id, QueueStatus::Sending, written.delivered_at)
    );
}

fn interrupt_state(event: &ManagerEvent) -> Option<InterruptState> {
    match event {
        ManagerEvent::InterruptChanged { state, .. } => Some(*state),
        _ => None,
    }
}

#[tokio::test]
async fn a_stop_that_keeps_the_queue_going_should_send_the_next_message_after_the_turn() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    let stopped = h.manager.interrupt_with(&s.id, true).await.unwrap();
    let requested = h.next(interrupt_state).await;
    let confirmed = h.next(interrupt_state).await;
    h.item(&second, QueueStatus::Sending).await;

    assert_eq!(
        (
            stopped,
            requested,
            confirmed,
            h.manager.runtime(&s.id).paused
        ),
        (
            true,
            InterruptState::Requested,
            InterruptState::Confirmed,
            false
        )
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_the_turn_does_not_answer_should_be_reported_as_not_confirmed() {
    let mut h = paused_harness(config(), true, memory_store()).await;
    h.fake.ignore_interrupts();
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "stuck").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    h.manager.interrupt(&s.id).await.unwrap();
    let requested = h.next(interrupt_state).await;
    let after_the_wait = h.next(interrupt_state).await;

    assert_eq!(
        (requested, after_the_wait, h.status_of(&first).await),
        (
            InterruptState::Requested,
            InterruptState::TimedOut,
            QueueStatus::Sending
        )
    );
}

#[tokio::test]
async fn settings_should_reach_a_live_process_now_and_a_sleeping_one_at_its_next_start() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "hello").await;
    h.item(&first, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;

    let (live_row, live) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                model: Some("sonnet".to_owned()),
                permission_mode: Some("bypassPermissions".to_owned()),
                mcp_profile: Some("web".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    let updated = h
        .next(|event| match event {
            ManagerEvent::SessionUpdated(session) => Some(session.model.clone()),
            _ => None,
        })
        .await;
    let changes: Vec<_> = h
        .fake
        .process(0)
        .inputs()
        .into_iter()
        .filter(|input| matches!(input, Input::Change(_)))
        .collect();
    h.manager.sleep(&s.id).await.unwrap();
    let (_, asleep) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                effort: Some("high".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    let second = h.send(&s.id, "again").await;
    h.item(&second, QueueStatus::Done).await;
    let spawn = &h.fake.spawns()[1];

    assert_eq!(
        (
            live.model,
            live.effort,
            live.permission_mode,
            live.mcp_profile
        ),
        (
            Some(SettingApplied::Now),
            None,
            Some(SettingApplied::Now),
            Some(SettingApplied::NextStart)
        )
    );
    assert_eq!(
        changes,
        [
            Input::Change(LiveChange::Model("sonnet".to_owned())),
            Input::Change(LiveChange::PermissionMode("bypassPermissions".to_owned())),
        ]
    );
    assert_eq!(
        (
            live_row.model.as_deref(),
            live_row.mcp_profile.as_deref(),
            updated.as_deref()
        ),
        (Some("sonnet"), Some("web"), Some("sonnet"))
    );
    assert_eq!(asleep.effort, Some(SettingApplied::NextStart));
    assert_eq!(
        (
            spawn.model.as_deref(),
            spawn.effort.as_deref(),
            spawn.permission_mode.as_cli_str()
        ),
        (Some("sonnet"), Some("high"), "bypassPermissions")
    );
}

#[tokio::test]
async fn unknown_settings_should_be_refused_and_change_nothing() {
    let h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;

    let effort = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                model: Some("sonnet".to_owned()),
                effort: Some("extreme".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await;
    let mode = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                permission_mode: Some("yolo".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await;

    assert!(matches!(effort, Err(Error::BadRequest(_))), "{effort:?}");
    assert!(matches!(mode, Err(Error::BadRequest(_))), "{mode:?}");
    assert_eq!(h.stored(&s.id).await.model.as_deref(), Some("haiku"));
}

#[tokio::test(start_paused = true)]
async fn a_paused_queue_should_stay_paused_once_the_session_has_nothing_left_to_do() {
    let mut h = paused_harness(config(), false, memory_store()).await;
    h.fake.stall_writes();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "hello").await;
    h.item(&item, QueueStatus::Interrupted).await;
    h.state(&s.id, SessionState::Failed).await;

    // Nothing is queued: the actor winds down, the pause stays.
    eventually("the actor retires", || h.manager.registered() == 0).await;

    assert!(h.manager.runtime(&s.id).paused);
}

// ----- delivery records, stops aimed at turns, live settings -----

#[tokio::test(start_paused = true)]
async fn a_message_whose_write_never_finished_should_carry_no_delivery_time() {
    let mut h = paused_harness(config(), false, memory_store()).await;
    h.fake.stall_writes();
    let s = h.create(SessionClass::Interactive).await;

    let item = h.send(&s.id, "hello").await;
    let claimed = h
        .next(|event| match event {
            ManagerEvent::QueueChanged { item: changed, .. }
                if changed.id == item.id && changed.status == QueueStatus::Sending =>
            {
                Some(changed.clone())
            }
            _ => None,
        })
        .await;
    h.item(&item, QueueStatus::Interrupted).await;
    let stored = h.manager.queue(&s.id).await.unwrap()[0].clone();

    assert_eq!((claimed.delivered_at, stored.delivered_at), (None, None));
}

#[tokio::test]
async fn a_written_message_should_be_stamped_after_the_write() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "hello").await;

    let stamped = h
        .next(|event| match event {
            ManagerEvent::QueueChanged { item: changed, .. }
                if changed.id == item.id && changed.delivered_at.is_some() =>
            {
                Some(changed.clone())
            }
            _ => None,
        })
        .await;

    assert_eq!(stamped.status, QueueStatus::Sending);
    assert_eq!(h.fake.process(0).texts(), ["hello"]);
}

#[tokio::test]
async fn a_stop_asked_for_one_turn_should_not_stop_the_turn_after_it() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    let steered = h.manager.send(&s.id, "also this", true).await.unwrap();
    eventually("the first turn runs", || h.manager.turn_mark(&s.id).running).await;
    // The stop is asked for while the first turn runs...
    let mark = h.manager.turn_mark(&s.id);
    // ...and reaches the session only after that turn ended and the steered
    // message started a turn of its own.
    process.complete_turn().await;
    h.item(&first, QueueStatus::Done).await;
    process.start_turn().await;
    eventually("the next turn runs", || {
        let now = h.manager.turn_mark(&s.id);
        now.running && now != mark
    })
    .await;

    let stopped = h.manager.interrupt_at(&s.id, mark, false).await.unwrap();

    assert!(!stopped);
    assert!(!process.inputs().contains(&Input::Interrupt));
    assert_eq!(h.status_of(&steered).await, QueueStatus::Sending);
}

#[tokio::test]
async fn a_paused_session_with_nothing_queued_should_let_its_actor_go_and_stay_paused() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;
    h.manager.interrupt(&s.id).await.unwrap();
    h.item(&item, QueueStatus::Done).await;
    h.manager.sleep(&s.id).await.unwrap();

    eventually("the actor retires", || h.manager.registered() == 0).await;

    assert!(h.manager.runtime(&s.id).paused);
    let next = h.send(&s.id, "again").await;
    h.item(&next, QueueStatus::Sending).await;
    assert!(!h.manager.runtime(&s.id).paused);
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_keeps_the_queue_going_should_lift_an_earlier_pause() {
    let mut h = paused_harness(config(), true, memory_store()).await;
    h.fake.ignore_interrupts();
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "stuck").await;
    let second = h.send(&s.id, "next").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    // The first stop pauses the queue and is never answered.
    h.manager.interrupt(&s.id).await.unwrap();

    h.manager.interrupt_with(&s.id, true).await.unwrap();
    process.complete_turn().await;
    h.item(&second, QueueStatus::Sending).await;

    assert!(!h.manager.runtime(&s.id).paused);
}

#[tokio::test]
async fn a_stop_that_cannot_be_written_should_fail_without_a_requested_event() {
    let mut h = harness(true).await;
    h.fake.fail_interrupts();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    let stopped = h.manager.interrupt(&s.id).await;
    let later = h.send(&s.id, "marker").await;
    let requested = h
        .next(|event| match event {
            ManagerEvent::InterruptChanged { .. } => Some(true),
            ManagerEvent::QueueChanged { item, .. } if item.id == later.id => Some(false),
            _ => None,
        })
        .await;

    assert!(matches!(stopped, Err(Error::AgentWrite(_))), "{stopped:?}");
    assert!(!requested, "a stop that was never written was announced");
}

#[tokio::test]
async fn a_settings_change_the_process_has_not_answered_should_not_hold_up_the_session() {
    let mut h = harness(true).await;
    let gate = h.fake.hold_changes();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    let manager = h.manager.clone();
    let id = s.id.clone();
    let configuring = tokio::spawn(async move {
        manager
            .configure(
                &id,
                SessionSettings {
                    model: Some("sonnet".to_owned()),
                    ..SessionSettings::default()
                },
            )
            .await
    });
    eventually("the change is asked for", || {
        process
            .inputs()
            .iter()
            .any(|input| matches!(input, Input::Change(_)))
    })
    .await;

    let started = std::time::Instant::now();
    let stopped = h.manager.interrupt(&s.id).await.unwrap();
    let waited = started.elapsed();
    gate.open();
    let (_, applied) = configuring.await.unwrap().unwrap();

    assert!(stopped);
    assert!(
        waited < Duration::from_secs(1),
        "the stop waited {waited:?} for the settings change"
    );
    assert_eq!(applied.model, Some(SettingApplied::Now));
}

#[tokio::test]
async fn the_queue_should_wait_for_a_permission_change_before_the_next_turn() {
    let mut h = harness(true).await;
    let gate = h.fake.hold_changes();
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    let next = h.send(&s.id, "next").await;
    let manager = h.manager.clone();
    let id = s.id.clone();
    let configuring = tokio::spawn(async move {
        manager
            .configure(
                &id,
                SessionSettings {
                    model: Some("sonnet".to_owned()),
                    permission_mode: Some("plan".to_owned()),
                    ..SessionSettings::default()
                },
            )
            .await
    });
    eventually("the model change is sent", || {
        process
            .inputs()
            .iter()
            .any(|input| matches!(input, Input::Change(_)))
    })
    .await;

    // The turn ends while the changes wait for their answers.
    process.complete_turn().await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    let before_answers = process.texts();
    gate.open();
    let (_, applied) = configuring.await.unwrap().unwrap();
    h.item(&next, QueueStatus::Sending).await;
    eventually("the next message is written", || process.texts().len() == 2).await;

    let order: Vec<_> = process
        .inputs()
        .into_iter()
        .map(|input| match input {
            Input::User(text) => text,
            Input::Change(LiveChange::Model(_)) => "model".to_owned(),
            Input::Change(LiveChange::PermissionMode(_)) => "mode".to_owned(),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(before_answers, ["first"]);
    assert_eq!(order, ["first", "model", "mode", "next"]);
    assert_eq!(applied.permission_mode, Some(SettingApplied::Now));
}

#[tokio::test(start_paused = true)]
async fn three_unanswered_settings_should_be_answered_well_inside_a_client_call() {
    let mut h = paused_harness(config(), true, memory_store()).await;
    h.fake.stall_changes();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;

    let started = tokio::time::Instant::now();
    let (_, applied) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                model: Some("sonnet".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: Some("plan".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();

    assert!(
        started.elapsed() <= Duration::from_secs(15),
        "took {:?}",
        started.elapsed()
    );
    assert!(applied.model.is_some() && applied.effort.is_some());
    assert!(applied.permission_mode.is_some());
}

#[tokio::test]
async fn a_line_the_agent_echoes_on_its_own_should_not_start_a_turn() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.state(&s.id, SessionState::Idle).await;

    process.echo_own_line().await;
    let next = h.send(&s.id, "next").await;
    h.item(&next, QueueStatus::Sending).await;
    eventually("the next message is written", || process.texts().len() == 2).await;

    assert_eq!(process.texts(), ["first", "next"]);
}

#[tokio::test(start_paused = true)]
async fn a_setting_the_agent_answers_too_late_should_be_reported_unknown() {
    let mut h = paused_harness(config(), true, memory_store()).await;
    let _gate = h.fake.hold_changes();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;

    let (_, applied) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                model: Some("sonnet".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(applied.model, Some(SettingApplied::Unknown));
}

#[tokio::test]
async fn a_refused_setting_should_be_reported_for_the_next_start() {
    let mut h = harness(true).await;
    h.fake.refuse_changes("no such model");
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;

    let (_, applied) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                model: Some("sonnet".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(applied.model, Some(SettingApplied::NextStart));
}

#[tokio::test]
async fn each_settings_answer_should_carry_the_row_it_stored() {
    let mut h = harness(true).await;
    let gate = h.fake.hold_changes();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let change = |model: &str| {
        let manager = h.manager.clone();
        let id = s.id.clone();
        let model = model.to_owned();
        tokio::spawn(async move {
            manager
                .configure(
                    &id,
                    SessionSettings {
                        model: Some(model),
                        ..SessionSettings::default()
                    },
                )
                .await
        })
    };
    let first = change("sonnet");
    let process = h.fake.process(0);
    eventually("the first change is sent", || {
        process
            .inputs()
            .iter()
            .any(|input| matches!(input, Input::Change(_)))
    })
    .await;
    let second = change("opus");
    tokio::task::yield_now().await;
    gate.open();

    for (answer, model) in [
        (first.await.unwrap(), "sonnet"),
        (second.await.unwrap(), "opus"),
    ] {
        match answer {
            Ok((row, applied)) => {
                assert_eq!(applied.model, Some(SettingApplied::Now));
                assert_eq!(row.model.as_deref(), Some(model), "a row of another change");
            }
            Err(err) => assert!(matches!(err, Error::Busy(_)), "{err:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_settings_change_should_not_turn_an_overdue_stop_into_a_confirmed_one() {
    let mut h = paused_harness(config(), true, memory_store()).await;
    h.fake.ignore_interrupts();
    let gate = h.fake.hold_changes();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    h.manager.interrupt(&s.id).await.unwrap();
    assert_eq!(h.next(interrupt_state).await, InterruptState::Requested);
    let asked = tokio::time::Instant::now();
    // Halfway through the stop's wait, a settings change starts; its own
    // wait outlasts the stop's.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let manager = h.manager.clone();
    let id = s.id.clone();
    let configuring = tokio::spawn(async move {
        manager
            .configure(
                &id,
                SessionSettings {
                    effort: Some("high".to_owned()),
                    ..SessionSettings::default()
                },
            )
            .await
    });

    // The stop's wait runs out on time, settings change or not...
    let first = h.next(interrupt_state).await;
    let after = asked.elapsed();
    // ...and the turn that ends later does not confirm it after the fact.
    process.complete_turn().await;
    gate.open();
    let _ = configuring.await;
    let id = item.id;
    let mut later = Vec::new();
    h.next(|event| {
        later.extend(interrupt_state(event));
        matches!(event, ManagerEvent::QueueChanged { item, .. }
            if item.id == id && item.status == QueueStatus::Done)
        .then_some(())
    })
    .await;

    assert_eq!(first, InterruptState::TimedOut);
    assert!(
        after <= Duration::from_secs(11),
        "timed out after {after:?}"
    );
    assert_eq!(later, []);
}

#[tokio::test]
async fn a_stricter_mode_the_agent_did_not_confirm_should_end_the_running_turn() {
    let mut h = harness(true).await;
    h.fake.refuse_changes("not now");
    let s = h.create(SessionClass::Interactive).await;
    let looser = SessionSettings {
        permission_mode: Some("acceptEdits".to_owned()),
        ..SessionSettings::default()
    };
    h.manager.configure(&s.id, looser).await.unwrap();
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;

    let (_, applied) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                permission_mode: Some("plan".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    // The turn may still run under the old, looser mode: it does not go on.
    h.item(&item, QueueStatus::Interrupted).await;
    eventually("the process is gone", || !process.is_alive()).await;
    let next = h.send(&s.id, "next").await;
    h.item(&next, QueueStatus::Sending).await;

    assert_eq!(applied.permission_mode, Some(SettingApplied::NextStart));
    assert_eq!(h.fake.spawns()[1].permission_mode, PermissionMode::Plan);
}

#[tokio::test]
async fn a_looser_mode_the_agent_did_not_confirm_should_wait_for_the_turn_to_end() {
    let mut h = harness(true).await;
    h.fake.refuse_changes("not now");
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    let queued = h.send(&s.id, "after").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;

    h.manager
        .configure(
            &s.id,
            SessionSettings {
                permission_mode: Some("acceptEdits".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    // The old mode is the stricter one: the turn finishes under it...
    process.complete_turn().await;
    h.item(&item, QueueStatus::Done).await;
    // ...and the next message gets a process started with the new one.
    h.item(&queued, QueueStatus::Sending).await;

    assert_eq!(process.texts(), ["work"]);
    assert_eq!(
        h.fake.spawns()[1].permission_mode,
        PermissionMode::AcceptEdits
    );
}

#[tokio::test]
async fn a_refused_restriction_after_an_unconfirmed_looser_mode_should_end_the_turn() {
    let mut h = harness(true).await;
    h.fake.script_changes(vec![
        crate::fake::ChangeAnswer::TimedOut,
        crate::fake::ChangeAnswer::Refused("not now".to_owned()),
    ]);
    let s = h.create(SessionClass::Interactive).await;
    let mode = |m: &str| SessionSettings {
        permission_mode: Some(m.to_owned()),
        ..SessionSettings::default()
    };
    h.manager.configure(&s.id, mode("plan")).await.unwrap();
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;

    let (_, looser) = h
        .manager
        .configure(&s.id, mode("bypassPermissions"))
        .await
        .unwrap();
    let (_, back) = h.manager.configure(&s.id, mode("plan")).await.unwrap();
    let status = h.status_of(&item).await;

    assert_eq!(looser.permission_mode, Some(SettingApplied::Unknown));
    assert_eq!(back.permission_mode, Some(SettingApplied::NextStart));
    assert_eq!(status, QueueStatus::Interrupted);
}

#[tokio::test]
async fn a_refused_restriction_should_keep_showing_an_unconfirmed_looser_mode() {
    let mut h = harness(true).await;
    h.fake.script_changes(vec![
        crate::fake::ChangeAnswer::TimedOut,
        crate::fake::ChangeAnswer::Refused("not now".to_owned()),
    ]);
    let s = h.create(SessionClass::Interactive).await;
    let mode = |m: &str| SessionSettings {
        permission_mode: Some(m.to_owned()),
        ..SessionSettings::default()
    };
    h.manager.configure(&s.id, mode("plan")).await.unwrap();
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.item(&item, QueueStatus::Done).await;

    h.manager
        .configure(&s.id, mode("bypassPermissions"))
        .await
        .unwrap();
    h.manager.configure(&s.id, mode("plan")).await.unwrap();
    let live = h.manager.live_settings(&s.id).unwrap();

    // The stored row says plan; the process may still run without asking.
    assert_eq!(
        h.stored(&s.id).await.permission_mode.as_deref(),
        Some("plan")
    );
    assert_eq!(
        live.settings.permission_mode.as_deref(),
        Some("bypassPermissions")
    );
    assert_eq!(live.unconfirmed, [crate::LiveSetting::PermissionMode]);
}

// ----- requests of the agent for the user -----

mod requests {
    use navak_core::model::{AttentionReason, SessionState};
    use navak_core::request::{
        MAX_REQUEST_INPUT_BYTES, QuestionAnswer, RequestAnswer, RequestClosed, RequestDecision,
        RequestId, RequestKind,
    };
    use serde_json::json;

    use super::*;

    fn closed(event: &ManagerEvent) -> Option<(RequestId, RequestClosed)> {
        match event {
            ManagerEvent::RequestClosed {
                request_id, reason, ..
            } => Some((request_id.clone(), *reason)),
            _ => None,
        }
    }

    fn opened(event: &ManagerEvent) -> Option<navak_core::request::PendingRequest> {
        match event {
            ManagerEvent::RequestOpened(request) => Some((**request).clone()),
            _ => None,
        }
    }

    /// A session whose first turn runs; its process.
    async fn turn(h: &mut Harness) -> (Session, crate::fake::FakeControl) {
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "work").await;
        h.item(&item, QueueStatus::Sending).await;
        let process = h.fake.process(0);
        process.start_turn().await;
        (s, process)
    }

    async fn attention(h: &Harness, id: &SessionId) -> Option<AttentionReason> {
        let id = id.clone();
        h.store
            .call(move |db| db.session_summary(&id))
            .await
            .unwrap()
            .and_then(|summary| summary.attention)
            .map(|attention| attention.reason)
    }

    /// The mark once it stops saying "waiting", or the waiting mark after
    /// the usual wait: the store is written after the state is announced.
    async fn attention_once_settled(h: &Harness, id: &SessionId) -> Option<AttentionReason> {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let now = attention(h, id).await;
            let waiting = matches!(
                now,
                Some(AttentionReason::Permission | AttentionReason::Question)
            );
            if !waiting || tokio::time::Instant::now() >= deadline {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn answers(process: &crate::fake::FakeControl) -> Vec<(String, serde_json::Value)> {
        process
            .inputs()
            .into_iter()
            .filter_map(|input| match input {
                Input::Answer(id, body) => Some((id, body)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn two_agents_using_the_same_request_id_should_get_requests_of_their_own() {
        let mut h = harness(true).await;
        let (first, a) = turn(&mut h).await;
        let second = h.create(SessionClass::Interactive).await;
        let item = h.send(&second.id, "work").await;
        h.item(&item, QueueStatus::Sending).await;
        let b = h.fake.process(1);
        b.start_turn().await;

        a.ask_as("same", "Bash", json!({"command": "a"})).await;
        let of_a = h.next(opened).await;
        b.ask_as("same", "Bash", json!({"command": "b"})).await;
        let of_b = h.next(opened).await;
        let both = h.manager.requests(None).len();
        h.manager
            .answer_request(&of_a.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await
            .unwrap();

        assert_ne!(of_a.id, of_b.id, "both requests are announced under one id");
        assert_eq!(both, 2);
        assert_eq!(answers(&a).len(), 1);
        assert!(answers(&b).is_empty());
        assert_eq!(h.manager.requests(Some(&second.id)), [of_b]);
        assert_eq!(of_a.session_id, first.id);
    }

    #[tokio::test]
    async fn with_only_older_clients_connected_a_request_should_be_refused_at_once() {
        let mut h = harness(true).await;
        h.manager
            .set_answer_route(std::sync::Arc::new(|| crate::AnswerRoute::OnlyOlderClients));
        let (_, process) = turn(&mut h).await;

        process.ask("Bash", json!({"command": "make"})).await;
        eventually("the agent gets an answer", || !answers(&process).is_empty()).await;

        let sent = answers(&process);
        assert_eq!(sent[0].1["behavior"], "deny", "the turn waits for nobody");
        assert!(
            sent[0].1["message"]
                .as_str()
                .is_some_and(|m| m.contains("newer Navak")),
            "{sent:?}"
        );
        assert!(h.manager.requests(None).is_empty());
    }

    #[tokio::test]
    async fn a_request_that_cannot_be_read_should_be_refused_instead_of_holding_the_turn() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;

        process.ask_malformed("broken-1").await;
        eventually("the agent gets an answer", || !answers(&process).is_empty()).await;

        let sent = answers(&process);
        assert_eq!(sent[0].0, "broken-1");
        assert_eq!(sent[0].1["behavior"], "deny");
        assert!(h.manager.requests(None).is_empty());
        assert_eq!(attention(&h, &s.id).await, None);
    }

    #[tokio::test]
    async fn requests_past_the_limit_of_one_session_should_be_refused_not_kept() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;

        for n in 0..=16 {
            process
                .ask_as(&format!("r{n}"), "Bash", json!({"command": "make"}))
                .await;
        }
        eventually("the agent hears about the one too many", || {
            !answers(&process).is_empty()
        })
        .await;

        let sent = answers(&process);
        assert_eq!(
            h.manager.requests(None).len(),
            16,
            "more requests kept than allowed"
        );
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "r16");
        assert_eq!(sent[0].1["behavior"], "deny");
    }

    #[tokio::test]
    async fn requests_past_the_engine_limit_should_be_refused_in_any_session() {
        let mut config = config();
        config.request_limits.total = 2;
        let mut h = harness_with(config, true, memory_store()).await;
        let (_, first) = turn(&mut h).await;
        let other = h.create(SessionClass::Interactive).await;
        let item = h.send(&other.id, "work").await;
        h.item(&item, QueueStatus::Sending).await;
        let second = h.fake.process(1);
        second.start_turn().await;

        first.ask_as("a", "Bash", json!({"command": "make"})).await;
        first.ask_as("b", "Bash", json!({"command": "make"})).await;
        // Two sessions are read by two tasks: without this wait the third
        // request can be counted before the second and the refusal lands on
        // the other agent.
        eventually("both requests of the first session are held", || {
            h.manager.requests(None).len() == 2
        })
        .await;
        second.ask_as("c", "Bash", json!({"command": "make"})).await;
        eventually("the agent hears about the one too many", || {
            !answers(&second).is_empty()
        })
        .await;

        assert_eq!(h.manager.requests(None).len(), 2);
        assert_eq!(answers(&second)[0].1["behavior"], "deny");
        assert!(answers(&first).is_empty());
    }

    #[tokio::test]
    async fn requests_past_the_held_input_budget_should_be_refused() {
        let mut config = config();
        config.request_limits.held_input_bytes = 1024;
        let mut h = harness_with(config, true, memory_store()).await;
        let (_, process) = turn(&mut h).await;

        process
            .ask_as("big", "Write", json!({"content": "x".repeat(2048)}))
            .await;
        eventually("the agent hears it was not shown", || {
            !answers(&process).is_empty()
        })
        .await;

        assert!(h.manager.requests(None).is_empty());
        assert_eq!(answers(&process)[0].1["behavior"], "deny");
    }

    #[tokio::test]
    async fn the_shown_request_should_stay_small_whatever_the_agent_sends() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        let long = "x".repeat(100 * 1024);

        process
            .ask_with(
                "big",
                json!({
                    "tool_name": "Bash",
                    "description": long,
                    "decision_reason": long,
                    "input": {"command": "make"},
                    "permission_suggestions": [{"type": "addRules", "behavior": "allow",
                        "destination": "localSettings",
                        "rules": [{"toolName": "Bash", "ruleContent": long}]}],
                }),
            )
            .await;
        let request = h.next(opened).await;

        let shown = serde_json::to_vec(&request).unwrap().len();
        assert!(
            shown < 32 * 1024,
            "a request the agent padded is shown at {shown} bytes"
        );
    }

    #[tokio::test]
    async fn with_nobody_connected_a_request_should_wait_for_a_client() {
        let mut h = harness(true).await;
        h.manager
            .set_answer_route(std::sync::Arc::new(|| crate::AnswerRoute::Nobody));
        let (_, process) = turn(&mut h).await;

        process.ask("Bash", json!({"command": "make"})).await;
        h.next(opened).await;

        assert!(answers(&process).is_empty());
        assert_eq!(h.manager.requests(None).len(), 1);
    }

    #[tokio::test]
    async fn once_a_stop_is_written_its_turns_requests_should_take_no_answer() {
        let mut h = harness(true).await;
        h.fake.ignore_interrupts();
        let (s, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        // The agent has the stop but has not withdrawn the request yet.
        h.manager.interrupt(&s.id).await.unwrap();
        let late = h
            .manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await;
        process.ask("Bash", json!({"command": "again"})).await;
        eventually("the second request is refused", || {
            answers(&process).len() == 1
        })
        .await;

        assert!(
            matches!(late, Err(Error::RequestNotOpen(_))),
            "answered after the stop: {late:?}"
        );
        assert_eq!(h.next(closed).await.1, RequestClosed::TurnStopped);
        assert_eq!(answers(&process)[0].1["behavior"], "deny");
        assert!(h.manager.requests(None).is_empty());
    }

    #[tokio::test]
    async fn the_list_should_keep_the_order_requests_were_asked_in() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;

        let mut asked = Vec::new();
        for n in 0..12 {
            process
                .ask("Bash", json!({"command": format!("step {n}")}))
                .await;
            asked.push(h.next(opened).await.id);
        }
        let listed: Vec<_> = h.manager.requests(None).into_iter().map(|r| r.id).collect();

        assert_eq!(listed, asked, "the list is not in the order of asking");
    }

    #[tokio::test]
    async fn a_session_task_that_dies_should_close_its_requests() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        let first = h.next(opened).await;
        process.ask("Bash", json!({"command": "make test"})).await;
        h.next(opened).await;

        // Writing this answer kills the session task (so the answer itself
        // gets no reply) while the other request is still open.
        let mut answer = RequestAnswer::new(RequestDecision::Deny);
        answer.message = Some(crate::fake::PANIC_TEXT.to_owned());
        let _ = h.manager.answer_request(&first.id, answer).await;
        let (_, reason) = h.next(closed).await;
        h.state(&s.id, SessionState::Failed).await;
        let marked = attention_once_settled(&h, &s.id).await;
        eventually("the stale request is gone", || {
            h.manager.requests(None).is_empty()
        })
        .await;

        assert_ne!(marked, Some(AttentionReason::Permission));
        assert_eq!(reason, RequestClosed::ProcessEnded);
    }

    #[tokio::test]
    async fn a_follow_up_or_a_look_should_not_hide_a_request_still_waiting() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        h.send(&s.id, "and then this").await;
        let after_send = attention(&h, &s.id).await;
        h.manager.mark_read(&s.id).await.unwrap();
        let after_look = attention(&h, &s.id).await;
        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await
            .unwrap();
        h.next(closed).await;
        let answered = attention(&h, &s.id).await;

        assert_eq!(
            (after_send, after_look),
            (
                Some(AttentionReason::Permission),
                Some(AttentionReason::Permission)
            ),
            "the session stopped showing that it waits"
        );
        assert_eq!(answered, None);
    }

    #[tokio::test]
    async fn a_steer_should_reach_the_agent_only_after_its_open_request_closed() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        process
            .ask("Bash", json!({"command": "rm -rf build"}))
            .await;
        let request = h.next(opened).await;

        let held = h.manager.send(&s.id, "yes, do it", true).await.unwrap();
        let while_open = process.texts();
        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::Deny))
            .await
            .unwrap();
        h.next(closed).await;
        let inputs = process.inputs();

        assert_eq!(
            (held.status, held.delivered_at),
            (QueueStatus::Queued, None)
        );
        assert_eq!(while_open, ["work"]);
        // After the decision, and once: into the turn that goes on.
        let answer = inputs
            .iter()
            .position(|input| matches!(input, Input::Answer(..)))
            .expect("the answer went out");
        let steered: Vec<_> = inputs
            .iter()
            .enumerate()
            .filter(|(_, input)| **input == Input::User("yes, do it".into()))
            .map(|(at, _)| at)
            .collect();
        assert_eq!(steered.len(), 1, "{inputs:?}");
        assert!(steered[0] > answer, "{inputs:?}");
    }

    #[tokio::test]
    async fn prompt_suggestions_should_be_asked_for_only_when_configured() {
        let mut off = harness(true).await;
        turn(&mut off).await;
        let mut config = config();
        config.spawn.prompt_suggestions = true;
        let mut on = harness_with(config, true, memory_store()).await;
        turn(&mut on).await;

        assert!(!off.fake.spawns()[0].prompt_suggestions);
        assert!(on.fake.spawns()[0].prompt_suggestions);
    }

    #[tokio::test]
    async fn every_process_should_be_started_with_requests_coming_to_navak() {
        let mut h = harness(true).await;
        turn(&mut h).await;

        assert!(h.fake.spawns()[0].permission_prompts);
    }

    #[tokio::test]
    async fn a_tool_request_should_be_announced_listed_and_mark_the_session() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;

        let id = process
            .ask("Bash", json!({"command": "rm -rf build"}))
            .await;
        let request = h.next(opened).await;
        let stored = attention(&h, &s.id).await;

        // The agent's own id stays inside the engine.
        assert_ne!(request.id.as_str(), id);
        assert_eq!(request.kind, RequestKind::Permission);
        assert_eq!(request.input, json!({"command": "rm -rf build"}));
        assert_eq!(request.suggestions.len(), 1);
        assert_eq!(h.manager.requests(None), std::slice::from_ref(&request));
        assert!(
            h.manager
                .requests(Some(&SessionId("other".into())))
                .is_empty()
        );
        assert_eq!(stored, Some(AttentionReason::Permission));
    }

    #[tokio::test]
    async fn phone_denial_commits_before_transport_and_never_retries_a_lost_receipt() {
        use navak_remote::{Clock, DeviceId, Scope, SystemClock, TokenHash};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.db");
        let mut h = harness_with(config(), true, Store::open(&path).unwrap()).await;
        let (_session, process) = turn(&mut h).await;
        let _agent_id = process.ask("FixtureTool", json!({})).await;
        let request = h.next(opened).await;
        let device = DeviceId::parse(&"1".repeat(32)).unwrap();
        let credential = TokenHash::of("synthetic-proof");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("INSERT INTO remote_devices(id,name,public_key,token_sha256,scopes,created_at,last_seen_at)
            VALUES(?1,'Fixture',?2,?3,4,0,?4)",rusqlite::params![device.as_str(), &[2u8;32][..],credential.as_bytes().as_slice(),SystemClock.now()]).unwrap();
        // A deferred FK makes the INSERT succeed and COMMIT fail on the store connection.
        conn.execute_batch("CREATE TABLE fixture_parent(id INTEGER PRIMARY KEY);
            CREATE TABLE fixture_child(id INTEGER REFERENCES fixture_parent(id) DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER fixture_commit AFTER INSERT ON phone_rejections BEGIN INSERT INTO fixture_child VALUES(1); END;").unwrap();
        let seq = h.manager.phone_permissions()[0].0;
        let card = h.manager.phone_permission(seq).unwrap();
        let proof = || navak_store::PhoneReject {
            card: card.clone(),
            device: device.clone(),
            scopes: [Scope::Approve].into_iter().collect(),
            credential,
            idle_limit: navak_remote::GateConfig::default().idle_limit,
            check: Box::new(|_| Ok((Box::new(()), "fixture-ref".into()))),
        };
        let result = h.manager.deny_phone_request(proof()).await;
        assert!(matches!(result, Err(Error::Store(_))));
        assert!(answers(&process).is_empty());
        assert!(
            h.manager
                .request_is_pending(&request.session_id, &request.id)
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM phone_rejections", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        conn.execute_batch("DROP TRIGGER fixture_commit").unwrap();
        process.lose_next_answer_receipt();
        assert!(matches!(
            h.manager.deny_phone_request(proof()).await,
            Err(Error::PhoneDeliveryUnconfirmed)
        ));
        assert_eq!(answers(&process).len(), 1);
        assert!(matches!(
            h.manager.deny_phone_request(proof()).await,
            Err(Error::RequestNotOpen(_))
        ));
        assert!(matches!(
            h.manager
                .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
                .await,
            Err(Error::RequestNotOpen(_))
        ));
        assert_eq!(answers(&process).len(), 1);
        let row: (String, String, i64, i64) = conn
            .query_row(
                "SELECT device_id,locator,delivered,count(*) FROM phone_rejections",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, (device.as_str().into(), request.id.0, 0, 1));
        // Start both callers together on a fresh request. Both choices are negative.
        let _agent_id = process.ask("FixtureTool", json!({})).await;
        let racing = h.next(opened).await;
        let sequence = h.manager.phone_permissions()[0].0;
        let remote = navak_store::PhoneReject {
            card: h.manager.phone_permission(sequence).unwrap(),
            ..proof()
        };
        let (phone, local) = tokio::join!(
            h.manager.deny_phone_request(remote),
            h.manager
                .answer_request(&racing.id, RequestAnswer::new(RequestDecision::Cancel))
        );
        assert_ne!(phone.is_ok(), local.is_ok());
        assert!(phone.is_ok() || matches!(phone, Err(Error::RequestNotOpen(_))));
        assert!(local.is_ok() || matches!(local, Err(Error::RequestNotOpen(_))));
        assert_eq!(answers(&process).len(), 2);
        let delivered: i64 = conn
            .query_row(
                "SELECT count(*) FROM phone_rejections WHERE locator=? AND delivered=1",
                [racing.id.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(delivered, i64::from(phone.is_ok()));

        // A local cancel can be written before its receipt is lost. A phone
        // which already holds the card must not claim or transmit a denial.
        let _agent_id = process.ask("FixtureTool", json!({})).await;
        let cancelling = h.next(opened).await;
        let sequence = h.manager.phone_permissions()[0].0;
        let remote = navak_store::PhoneReject {
            card: h.manager.phone_permission(sequence).unwrap(),
            ..proof()
        };
        process.lose_next_answer_receipt();
        assert!(matches!(
            h.manager
                .answer_request(&cancelling.id, RequestAnswer::new(RequestDecision::Cancel))
                .await,
            Err(Error::AgentWrite(navak_agents::Error::ControlTimeout))
        ));
        assert!(matches!(
            h.manager.deny_phone_request(remote).await,
            Err(Error::RequestNotOpen(_))
        ));
        assert_eq!(answers(&process).len(), 3);
        let claims: i64 = conn
            .query_row(
                "SELECT count(*) FROM phone_rejections WHERE locator=?",
                [cancelling.id.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(claims, 0);

        let _agent_id = process.ask("Bash", json!({"command":"echo fixture"})).await;
        let pending = h.next(opened).await;
        let seq = h.manager.phone_permissions()[0].0;
        let claim = || navak_store::PhoneReject {
            card: h.manager.phone_permission(seq).unwrap(),
            ..proof()
        };
        // A packet already in flight cannot be retried as a denial. Attribution
        // and the unknown delivery state survive independently of the transport.
        let denial = claim();
        let masks = Default::default();
        let allow = navak_store::PhoneDecision::AllowOnce {
            while_permitted: Box::new(|commit| commit()),
            masks,
            generation: 0,
            expires: i64::MAX,
        };
        process.lose_next_answer_receipt();
        assert!(matches!(
            h.manager.decide_phone_request(claim(), allow).await,
            Err(Error::PhoneDeliveryUnconfirmed)
        ));
        assert!(matches!(
            h.manager.deny_phone_request(denial).await,
            Err(Error::RequestNotOpen(_))
        ));
        let record: (String, String, i64) = conn
            .query_row(
                "SELECT device_id,decision,delivered FROM phone_rejections WHERE locator=?",
                [pending.id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(record, (device.as_str().into(), "allow_once".into(), 0));
        assert_eq!(answers(&process).len(), 4);
    }

    #[tokio::test]
    async fn allowing_should_send_the_answer_close_the_request_and_clear_the_mark() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        let id = process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await
            .unwrap();
        let (closed_id, reason) = h.next(closed).await;
        let stored = attention(&h, &s.id).await;

        assert_eq!((&closed_id, reason), (&request.id, RequestClosed::Answered));
        assert_eq!(
            answers(&process),
            [(
                id,
                json!({"behavior": "allow", "updatedInput": {"command": "make"}})
            )]
        );
        assert!(h.manager.requests(None).is_empty());
        assert_eq!(stored, None);
    }

    #[tokio::test]
    async fn a_decision_the_request_does_not_offer_should_be_refused_before_the_agent_hears_it() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        // The fake's rule names no command, so nothing can be remembered.
        let id = process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        let session = h
            .manager
            .answer_request(
                &request.id,
                RequestAnswer::new(RequestDecision::AllowSession),
            )
            .await;
        let still_open = h.manager.requests(None).len();
        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::Deny))
            .await
            .unwrap();

        assert_eq!(
            request.allowed_decisions,
            [
                RequestDecision::AllowOnce,
                RequestDecision::Deny,
                RequestDecision::Cancel
            ]
        );
        assert!(
            matches!(&session, Err(Error::BadRequest(text)) if text.contains("does not offer allow_session")),
            "{session:?}"
        );
        assert_eq!(still_open, 1);
        let written = answers(&process);
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].0, id);
        assert_eq!(written[0].1["behavior"], json!("deny"));
    }

    #[tokio::test]
    async fn a_request_with_one_narrow_rule_should_offer_allow_session_and_label_the_rule() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        process
            .ask_with(
                "r1",
                json!({"tool_name": "Bash", "input": {"command": "make"},
                       "permission_suggestions": [{"type": "addRules", "behavior": "allow",
                           "destination": "localSettings",
                           "rules": [{"toolName": "Bash", "ruleContent": "make"}]}]}),
            )
            .await;
        let request = h.next(opened).await;

        assert!(
            request
                .allowed_decisions
                .contains(&RequestDecision::AllowSession)
        );
        assert_eq!(request.suggestions[0].label, "Allow Bash(make)");
        h.manager
            .answer_request(
                &request.id,
                RequestAnswer::new(RequestDecision::AllowSession),
            )
            .await
            .unwrap();
        assert_eq!(
            answers(&process)[0].1["updatedPermissions"][0]["destination"],
            json!("session")
        );
    }

    /// A gate with a fixed verdict that keeps what it was asked.
    struct StubGate {
        verdict: Option<crate::GateVerdict>,
        seen: std::sync::Mutex<Vec<crate::GateRequest>>,
    }

    impl crate::RequestGate for StubGate {
        fn check(
            &self,
            request: crate::GateRequest,
        ) -> crate::BoxFuture<'static, crate::GateVerdict> {
            self.seen.lock().unwrap().push(request);
            match self.verdict.clone() {
                Some(verdict) => Box::pin(async move { verdict }),
                // Never answers.
                None => Box::pin(std::future::pending()),
            }
        }
    }

    fn stub_gate(h: &Harness, verdict: Option<crate::GateVerdict>) -> Arc<StubGate> {
        let gate = Arc::new(StubGate {
            verdict,
            seen: std::sync::Mutex::new(Vec::new()),
        });
        h.manager.set_request_gate(gate.clone());
        gate
    }

    fn narrow_rule(command: &str) -> serde_json::Value {
        json!({"tool_name": "Bash", "tool_use_id": "toolu_1", "input": {"command": command},
               "permission_suggestions": [{"type": "addRules", "behavior": "allow",
                   "destination": "localSettings",
                   "rules": [{"toolName": "Bash", "ruleContent": command}]}]})
    }

    #[tokio::test]
    async fn a_request_the_gate_refuses_should_never_be_shown_and_the_agent_should_read_why() {
        let mut h = harness(true).await;
        let gate = stub_gate(
            &h,
            Some(crate::GateVerdict::Refuse(
                "queued for the owner".to_owned(),
            )),
        );
        let (s, process) = turn(&mut h).await;

        process.ask_with("r1", narrow_rule("git push")).await;
        eventually("the agent gets an answer", || !answers(&process).is_empty()).await;

        let sent = answers(&process);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "r1");
        assert_eq!(
            sent[0].1,
            json!({"behavior": "deny", "message": "queued for the owner"})
        );
        assert!(h.manager.requests(None).is_empty());
        assert_eq!(attention(&h, &s.id).await, None);
        let seen = gate.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            (
                &seen[0].session_id,
                seen[0].agent,
                seen[0].agent_request_id.as_str(),
                seen[0].tool_name.as_str(),
                seen[0].tool_use_id.as_deref(),
                &seen[0].input["command"],
            ),
            (
                &s.id,
                AgentKind::Claude,
                "r1",
                "Bash",
                Some("toolu_1"),
                &json!("git push")
            )
        );
    }

    #[tokio::test]
    async fn a_request_to_ask_every_time_should_offer_no_way_to_remember_the_answer() {
        let mut h = harness(true).await;
        stub_gate(&h, Some(crate::GateVerdict::AskEveryTime));
        let (_, process) = turn(&mut h).await;
        process.ask_with("r1", narrow_rule("./release.sh")).await;
        let request = h.next(opened).await;

        let session = h
            .manager
            .answer_request(
                &request.id,
                RequestAnswer::new(RequestDecision::AllowSession),
            )
            .await;
        let mut remembered = RequestAnswer::new(RequestDecision::AllowOnce);
        remembered.suggestion = Some(0);
        let rule = h.manager.answer_request(&request.id, remembered).await;
        let once = h
            .manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await;

        assert_eq!(
            request.allowed_decisions,
            [
                RequestDecision::AllowOnce,
                RequestDecision::Deny,
                RequestDecision::Cancel
            ]
        );
        assert!(request.suggestions.is_empty());
        assert!(matches!(session, Err(Error::BadRequest(_))), "{session:?}");
        assert!(
            matches!(&rule, Err(Error::BadRequest(text)) if text.contains("no suggestion number 0")),
            "{rule:?}"
        );
        once.unwrap();
        let sent = answers(&process);
        assert_eq!(sent.len(), 1, "only the one-time allow reached the agent");
        assert_eq!(sent[0].1["behavior"], json!("allow"));
        assert_eq!(sent[0].1.get("updatedPermissions"), None);
    }

    #[tokio::test]
    async fn a_request_a_rule_allows_should_be_allowed_once_unseen_but_a_question_shown() {
        let mut h = harness(true).await;
        stub_gate(&h, Some(crate::GateVerdict::Allow));
        let (_, process) = turn(&mut h).await;

        process.ask_with("r1", narrow_rule("cargo build")).await;
        eventually("the agent gets an answer", || !answers(&process).is_empty()).await;
        process
            .ask_with(
                "r2",
                json!({"tool_name": "AskUserQuestion", "input": {"questions": []}}),
            )
            .await;
        let question = h.next(opened).await;

        let sent = answers(&process);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "r1");
        assert_eq!(sent[0].1["behavior"], json!("allow"));
        assert_eq!(sent[0].1.get("updatedPermissions"), None);
        assert_eq!(question.tool_name, "AskUserQuestion");
        assert!(
            !question
                .allowed_decisions
                .contains(&RequestDecision::AllowSession)
        );
        assert_eq!(h.manager.requests(None).len(), 1);
    }

    #[tokio::test]
    async fn a_gate_that_does_not_answer_should_refuse_instead_of_showing() {
        let mut config = config();
        config.write_timeout = Duration::from_millis(200);
        let mut h = harness_with(config, true, memory_store()).await;
        stub_gate(&h, None);
        let (_, process) = turn(&mut h).await;

        process.ask_with("r1", narrow_rule("git push")).await;
        eventually("the agent gets an answer", || !answers(&process).is_empty()).await;

        let sent = answers(&process);
        assert_eq!(sent[0].1["behavior"], json!("deny"));
        assert!(
            sent[0].1["message"]
                .as_str()
                .is_some_and(|m| m.contains("could not check")),
            "{sent:?}"
        );
        assert!(h.manager.requests(None).is_empty());
    }

    #[tokio::test]
    async fn of_two_answers_at_once_only_one_should_count() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        let allow = RequestAnswer::new(RequestDecision::AllowOnce);
        let deny = RequestAnswer::new(RequestDecision::Deny);
        let (first, second) = tokio::join!(
            h.manager.answer_request(&request.id, allow),
            h.manager.answer_request(&request.id, deny)
        );

        let refused = [&first, &second]
            .iter()
            .filter(|r| matches!(r, Err(Error::RequestNotOpen(_))))
            .count();
        assert_eq!(
            (first.is_ok() as usize + second.is_ok() as usize, refused),
            (1, 1),
            "{first:?} {second:?}"
        );
        assert_eq!(answers(&process).len(), 1);
    }

    #[tokio::test]
    async fn an_answer_to_a_withdrawn_request_should_be_refused() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        let id = process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        process.withdraw(&id).await;
        let (_, reason) = h.next(closed).await;
        let late = h
            .manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await;

        assert_eq!(reason, RequestClosed::CancelledByAgent);
        assert!(matches!(late, Err(Error::RequestNotOpen(_))), "{late:?}");
        assert!(answers(&process).is_empty());
    }

    #[tokio::test]
    async fn stopping_the_turn_should_close_its_request_as_stopped() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        h.next(opened).await;

        h.manager.interrupt(&s.id).await.unwrap();
        let (_, reason) = h.next(closed).await;

        assert_eq!(reason, RequestClosed::TurnStopped);
        assert!(h.manager.requests(None).is_empty());
    }

    #[tokio::test]
    async fn a_turn_that_ends_with_a_request_open_should_close_it() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        h.next(opened).await;

        process.complete_turn().await;
        let (_, reason) = h.next(closed).await;

        assert_eq!(reason, RequestClosed::TurnStopped);
    }

    #[tokio::test]
    async fn a_process_that_dies_should_close_its_requests_and_clear_the_mark() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        h.next(opened).await;

        process.die(&["boom"]);
        let (_, reason) = h.next(closed).await;
        h.state(&s.id, SessionState::Failed).await;
        let marked = attention_once_settled(&h, &s.id).await;

        assert_eq!(reason, RequestClosed::ProcessEnded);
        assert_ne!(marked, Some(AttentionReason::Permission));
    }

    #[tokio::test]
    async fn deleting_the_session_should_close_its_requests_as_deleted() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        h.next(opened).await;

        h.manager.delete(&s.id).await.unwrap();
        let (_, reason) = h.next(closed).await;

        assert_eq!(reason, RequestClosed::SessionDeleted);
        assert!(h.manager.requests(None).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_waiting_for_an_answer_should_not_sleep_however_long_it_waits() {
        let mut config = config();
        config.idle_timeout = Duration::from_secs(60);
        let mut h = paused_harness(config, true, memory_store()).await;
        let (s, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        h.next(opened).await;

        tokio::time::sleep(Duration::from_secs(3 * 3600)).await;

        assert!(process.is_alive());
        assert_eq!(h.stored(&s.id).await.state, SessionState::Active);
        assert_eq!(h.manager.requests(None).len(), 1);
    }

    #[tokio::test]
    async fn a_question_should_mark_the_session_and_take_answers() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        let input = json!({"questions": [{"question": "Colour?", "header": "Colour",
            "multiSelect": false, "options": [{"label": "Red"}, {"label": "Blue"}]}]});
        let id = process.ask("AskUserQuestion", input.clone()).await;
        let request = h.next(opened).await;
        let marked = attention(&h, &s.id).await;

        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.answers = Some(
            [(
                "Colour?".to_owned(),
                QuestionAnswer::One("Синий".to_owned()),
            )]
            .into_iter()
            .collect(),
        );
        h.manager.answer_request(&request.id, answer).await.unwrap();

        assert_eq!(request.kind, RequestKind::Question);
        assert_eq!(marked, Some(AttentionReason::Question));
        let sent = answers(&process);
        assert_eq!(sent[0].0, id);
        assert_eq!(
            sent[0].1["updatedInput"]["answers"],
            json!({"Colour?": "Синий"})
        );
        assert_eq!(sent[0].1["updatedInput"]["questions"], input["questions"]);
    }

    #[tokio::test]
    async fn an_answer_that_does_not_fit_should_be_refused_and_leave_the_request_open() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.suggestion = Some(5);
        let refused = h.manager.answer_request(&request.id, answer).await;

        assert!(matches!(refused, Err(Error::BadRequest(_))), "{refused:?}");
        assert_eq!(h.manager.requests(None).len(), 1);
        assert!(answers(&process).is_empty());
    }

    #[tokio::test]
    async fn a_large_input_should_stay_out_of_the_announcement_but_be_answered_in_full() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        let content = "x".repeat(MAX_REQUEST_INPUT_BYTES + 1);
        process
            .ask("Write", json!({"file_path": "big.txt", "content": content}))
            .await;
        let request = h.next(opened).await;

        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await
            .unwrap();

        assert_eq!(request.input, serde_json::Value::Null);
        assert!(request.input_bytes > MAX_REQUEST_INPUT_BYTES as u64);
        let sent = answers(&process);
        assert_eq!(
            sent[0].1["updatedInput"]["content"].as_str().map(str::len),
            Some(content.len())
        );
    }

    #[tokio::test]
    async fn stopping_at_a_request_should_interrupt_and_hold_the_queue() {
        let mut h = harness(true).await;
        let (s, process) = turn(&mut h).await;
        h.send(&s.id, "later").await;
        process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::Cancel))
            .await
            .unwrap();

        assert_eq!(answers(&process)[0].1["interrupt"], json!(true));
        assert!(h.manager.runtime(&s.id).paused);
    }

    // ----- the whole input of a waiting request (`requests.input`) -----

    /// A file of 200 KiB to write (280 KiB of JSON, with quotes and line
    /// ends escaped): too large for the announcement, small enough to be
    /// sent whole.
    fn big_write() -> serde_json::Value {
        json!({"file_path": "big.txt", "content": "ab\"c\n".repeat(40 * 1024)})
    }

    /// A running turn waiting on [`big_write`]; the request and the input the
    /// engine hands out for it.
    async fn waiting_on_a_big_write(
        h: &mut Harness,
    ) -> (
        Session,
        crate::fake::FakeControl,
        navak_core::request::PendingRequest,
        std::sync::Arc<serde_json::Value>,
    ) {
        let (s, process) = turn(h).await;
        process.ask("Write", big_write()).await;
        let request = h.next(opened).await;
        let (input, _) = h.manager.request_input(&request.id).unwrap();
        (s, process, request, input)
    }

    /// Waits until nothing but the test holds `input`: the engine let go
    /// of its copy (the actor may drop it just after announcing the close).
    async fn let_go(input: &std::sync::Arc<serde_json::Value>) {
        eventually("the engine lets go of the input", || {
            std::sync::Arc::strong_count(input) == 1
        })
        .await;
    }

    #[tokio::test]
    async fn a_large_input_should_be_left_out_of_the_announcement_and_sent_whole_on_asking() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        let original = big_write();
        assert!(serde_json::to_vec(&original).unwrap().len() > 200 * 1024);
        process.ask("Write", original.clone()).await;
        let request = h.next(opened).await;

        let (input, bytes) = h.manager.request_input(&request.id).unwrap();

        assert_eq!(request.input, serde_json::Value::Null);
        assert_eq!(*input, original);
        assert_eq!(
            serde_json::to_vec(&*input).unwrap(),
            serde_json::to_vec(&original).unwrap()
        );
        assert_eq!(bytes, request.input_bytes);
        assert_eq!(h.manager.requests(None)[0].input, serde_json::Value::Null);
    }

    #[tokio::test]
    async fn a_small_input_should_be_sent_whole_too() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        let (input, bytes) = h.manager.request_input(&request.id).unwrap();

        assert_eq!(*input, request.input);
        assert_eq!(bytes, request.input_bytes);
    }

    #[tokio::test]
    async fn an_answered_request_should_not_be_found_and_its_input_let_go() {
        let mut h = harness(true).await;
        let (_, process, request, input) = waiting_on_a_big_write(&mut h).await;

        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::AllowOnce))
            .await
            .unwrap();
        let after = h.manager.request_input(&request.id);

        assert!(matches!(after, Err(Error::RequestNotOpen(_))), "{after:?}");
        let_go(&input).await;
        // The answer still carried the input whole.
        assert_eq!(answers(&process)[0].1["updatedInput"], *input);
    }

    #[tokio::test]
    async fn an_unknown_request_should_not_be_found() {
        let h = harness(true).await;

        let found = h.manager.request_input(&RequestId("nope".to_owned()));

        assert!(matches!(found, Err(Error::RequestNotOpen(_))), "{found:?}");
    }

    #[tokio::test]
    async fn a_stopped_turn_should_let_go_of_its_requests_input() {
        let mut h = harness(true).await;
        let (s, _, request, input) = waiting_on_a_big_write(&mut h).await;

        h.manager.interrupt(&s.id).await.unwrap();
        assert_eq!(h.next(closed).await.1, RequestClosed::TurnStopped);

        let after = h.manager.request_input(&request.id);
        assert!(matches!(after, Err(Error::RequestNotOpen(_))), "{after:?}");
        let_go(&input).await;
    }

    #[tokio::test]
    async fn a_killed_session_should_let_go_of_its_requests_input() {
        let mut h = harness(true).await;
        let (s, _, request, input) = waiting_on_a_big_write(&mut h).await;

        h.manager.kill(&s.id).await.unwrap();
        assert_eq!(h.next(closed).await.1, RequestClosed::ProcessEnded);

        let after = h.manager.request_input(&request.id);
        assert!(matches!(after, Err(Error::RequestNotOpen(_))), "{after:?}");
        let_go(&input).await;
    }

    #[tokio::test]
    async fn a_process_that_dies_should_let_go_of_its_requests_input() {
        let mut h = harness(true).await;
        let (_, process, request, input) = waiting_on_a_big_write(&mut h).await;

        process.die(&["boom"]);
        assert_eq!(h.next(closed).await.1, RequestClosed::ProcessEnded);

        let after = h.manager.request_input(&request.id);
        assert!(matches!(after, Err(Error::RequestNotOpen(_))), "{after:?}");
        let_go(&input).await;
    }

    #[tokio::test]
    async fn a_deleted_session_should_let_go_of_its_requests_input() {
        let mut h = harness(true).await;
        let (s, _, request, input) = waiting_on_a_big_write(&mut h).await;

        h.manager.delete(&s.id).await.unwrap();
        assert_eq!(h.next(closed).await.1, RequestClosed::SessionDeleted);

        let after = h.manager.request_input(&request.id);
        assert!(matches!(after, Err(Error::RequestNotOpen(_))), "{after:?}");
        let_go(&input).await;
    }

    #[tokio::test]
    async fn an_input_past_the_largest_sent_should_be_refused_but_still_answerable() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        let content = "x".repeat(navak_core::request::MAX_REQUEST_FULL_INPUT_BYTES);
        process
            .ask("Write", json!({"file_path": "big.txt", "content": content}))
            .await;
        let request = h.next(opened).await;

        let refused = h.manager.request_input(&request.id);
        h.manager
            .answer_request(&request.id, RequestAnswer::new(RequestDecision::Deny))
            .await
            .unwrap();

        match refused {
            Err(Error::RequestInputTooLarge { bytes, max, .. }) => {
                assert_eq!(bytes, request.input_bytes);
                assert_eq!(
                    max,
                    navak_core::request::MAX_REQUEST_FULL_INPUT_BYTES as u64
                );
            }
            other => panic!("expected too large, got {other:?}"),
        }
        assert_eq!(answers(&process)[0].1["behavior"], "deny");
    }

    #[tokio::test]
    async fn an_input_of_exactly_the_largest_sent_should_be_sent() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;
        // `{"content":"…"}` around the text: 14 bytes.
        let content = "x".repeat(navak_core::request::MAX_REQUEST_FULL_INPUT_BYTES - 14);
        process.ask("Write", json!({"content": content})).await;
        let request = h.next(opened).await;

        let sent = h.manager.request_input(&request.id);

        assert_eq!(
            request.input_bytes,
            navak_core::request::MAX_REQUEST_FULL_INPUT_BYTES as u64
        );
        assert!(sent.is_ok(), "{sent:?}");
    }

    /// A write whose input is `kib` KiB of JSON, give or take a few bytes.
    fn write_of(kib: usize) -> serde_json::Value {
        json!({"content": "x".repeat(kib * 1024 - 14)})
    }

    #[tokio::test]
    async fn the_default_budget_should_hold_eight_full_inputs_and_refuse_the_ninth_saying_why() {
        assert_eq!(
            crate::RequestLimits::default().held_input_bytes,
            8 * 1024 * 1024
        );
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;

        for n in 0..8 {
            process
                .ask_as(&format!("w{n}"), "Write", write_of(1000))
                .await;
            h.next(opened).await;
        }
        process.ask_as("w8", "Write", write_of(1000)).await;
        eventually("the agent hears the ninth was not shown", || {
            !answers(&process).is_empty()
        })
        .await;

        assert_eq!(h.manager.requests(None).len(), 8);
        let (id, body) = &answers(&process)[0];
        assert_eq!(id, "w8");
        assert_eq!(body["behavior"], "deny");
        let message = body["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("1000 KiB") && message.contains("8000 KiB of the 8192 KiB"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn an_input_past_the_whole_budget_should_be_refused_saying_so() {
        let mut h = harness(true).await;
        let (_, process) = turn(&mut h).await;

        process.ask_as("huge", "Write", write_of(9 * 1024)).await;
        eventually("the agent hears it was not shown", || {
            !answers(&process).is_empty()
        })
        .await;

        assert!(h.manager.requests(None).is_empty());
        let body = &answers(&process)[0].1;
        assert_eq!(body["behavior"], "deny");
        let message = body["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("9216 KiB, more than the 8192 KiB"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn inputs_past_the_held_budget_should_not_be_kept_and_those_kept_still_sent() {
        // Two writes of 280 KiB of JSON fit a budget of 600 KiB; the third
        // does not.
        let mut config = config();
        config.request_limits.held_input_bytes = 600 * 1024;
        let mut h = harness_with(config, true, memory_store()).await;
        let (_, process) = turn(&mut h).await;

        process.ask_as("a", "Write", big_write()).await;
        let first = h.next(opened).await;
        process.ask_as("b", "Write", big_write()).await;
        let second = h.next(opened).await;
        process.ask_as("c", "Write", big_write()).await;
        eventually("the agent hears the third was not shown", || {
            !answers(&process).is_empty()
        })
        .await;

        assert_eq!(h.manager.requests(None).len(), 2);
        assert_eq!(answers(&process)[0].0, "c");
        assert_eq!(answers(&process)[0].1["behavior"], "deny");
        assert!(h.manager.request_input(&first.id).is_ok());
        assert!(h.manager.request_input(&second.id).is_ok());
    }
}

// ----- killing a session's processes on request -----

mod kill {
    use navak_core::model::KillOutcome;
    use navak_core::request::{RequestAnswer, RequestClosed, RequestDecision, RequestId};
    use serde_json::json;

    use super::*;
    use crate::actor::KILLED_BY_USER;
    #[cfg(windows)]
    use crate::fake::FAKE_JOB_CPU_MS;

    fn closed(event: &ManagerEvent) -> Option<(RequestId, RequestClosed)> {
        match event {
            ManagerEvent::RequestClosed {
                request_id, reason, ..
            } => Some((request_id.clone(), *reason)),
            _ => None,
        }
    }

    fn opened(event: &ManagerEvent) -> Option<RequestId> {
        match event {
            ManagerEvent::RequestOpened(request) => Some(request.id.clone()),
            _ => None,
        }
    }

    /// The state event of a kill: asleep, with the kill as the reason.
    fn killed_event(id: &SessionId) -> impl Fn(&ManagerEvent) -> Option<Option<String>> {
        let id = id.clone();
        move |event| match event {
            ManagerEvent::StateChanged {
                session_id,
                state: SessionState::Asleep,
                last_error,
            } if *session_id == id => Some(last_error.clone()),
            _ => None,
        }
    }

    async fn preview(h: &Harness, id: &SessionId) -> Option<String> {
        let id = id.clone();
        h.store
            .call(move |db| db.session_summary(&id))
            .await
            .unwrap()
            .and_then(|summary| summary.preview)
    }

    #[tokio::test]
    async fn kill_should_end_the_turn_interrupted_pause_the_queue_and_leave_the_session_asleep() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let first = h.send(&s.id, "first").await;
        let second = h.send(&s.id, "second").await;
        h.item(&first, QueueStatus::Sending).await;
        h.fake.process(0).start_turn().await;

        let outcome = h.manager.kill(&s.id).await.unwrap();
        let ended = h.item(&first, QueueStatus::Interrupted).await;
        let reason = h.next(killed_event(&s.id)).await;
        let stored = h.stored(&s.id).await;

        assert_eq!(
            (
                outcome,
                ended,
                reason.as_deref(),
                stored.state,
                stored.last_error.as_deref(),
                h.manager.runtime(&s.id),
                h.status_of(&second).await,
                h.fake.live(),
                h.no_live_processes().await,
                preview(&h, &s.id).await.as_deref(),
            ),
            (
                KillOutcome::Killed,
                Some(TurnOutcome::Interrupted),
                Some(KILLED_BY_USER),
                SessionState::Asleep,
                Some(KILLED_BY_USER),
                crate::RuntimeStatus {
                    paused: true,
                    waiting_for_slot: false,
                    pid: None,
                    outbox_unguarded: false,
                },
                QueueStatus::Queued,
                0,
                true,
                Some(KILLED_BY_USER),
            )
        );
    }

    #[tokio::test]
    async fn the_next_message_after_a_kill_should_start_the_same_conversation_with_the_queue_kept()
    {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let first = h.send(&s.id, "first").await;
        let second = h.send(&s.id, "second").await;
        h.item(&first, QueueStatus::Sending).await;
        h.fake.process(0).start_turn().await;
        h.manager.kill(&s.id).await.unwrap();
        h.next(killed_event(&s.id)).await;

        let third = h.send(&s.id, "third").await;
        h.item(&second, QueueStatus::Sending).await;
        let process = h.fake.process(1);
        process.start_turn().await;
        process.complete_turn().await;
        h.item(&second, QueueStatus::Done).await;
        process.start_turn().await;
        process.complete_turn().await;
        h.item(&third, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;
        let stored = h.stored(&s.id).await;

        assert_eq!(
            (
                h.fake.spawns()[1].resume.as_deref(),
                process.texts(),
                stored.last_error,
                h.manager.runtime(&s.id).paused,
            ),
            (
                Some("agent-0"),
                vec!["second".to_owned(), "third".to_owned()],
                None,
                false,
            )
        );
    }

    #[tokio::test]
    async fn kill_should_close_open_requests_because_the_process_ended() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "work").await;
        h.item(&item, QueueStatus::Sending).await;
        let process = h.fake.process(0);
        process.start_turn().await;
        process.ask("Bash", json!({"command": "make"})).await;
        let request = h.next(opened).await;

        h.manager.kill(&s.id).await.unwrap();
        let (closed_id, reason) = h.next(closed).await;
        let late = h
            .manager
            .answer_request(&request, RequestAnswer::new(RequestDecision::AllowOnce))
            .await;

        assert_eq!(
            (closed_id, reason, h.manager.requests(None).len()),
            (request, RequestClosed::ProcessEnded, 0)
        );
        assert!(
            matches!(late, Err(Error::RequestNotOpen(_))),
            "an answer after the kill: {late:?}"
        );
    }

    #[tokio::test]
    async fn kill_of_an_idle_session_should_kill_it_and_a_second_kill_should_find_nothing_running()
    {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;

        let first = h.manager.kill(&s.id).await.unwrap();
        let second = h.manager.kill(&s.id).await.unwrap();

        assert_eq!(
            (first, second, h.stored(&s.id).await.state, h.fake.live()),
            (
                KillOutcome::Killed,
                KillOutcome::NotRunning,
                SessionState::Asleep,
                0
            )
        );
    }

    #[tokio::test]
    async fn kill_of_a_sleeping_session_should_change_nothing() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;
        h.manager.sleep(&s.id).await.unwrap();

        let outcome = h.manager.kill(&s.id).await.unwrap();
        let stored = h.stored(&s.id).await;

        assert_eq!(
            (
                outcome,
                stored.state,
                stored.last_error,
                h.manager.runtime(&s.id).paused,
                h.fake.spawned(),
            ),
            (
                KillOutcome::NotRunning,
                SessionState::Asleep,
                None,
                false,
                1
            )
        );
    }

    #[tokio::test]
    async fn kill_of_an_unknown_session_should_fail() {
        let h = harness(false).await;

        let outcome = h.manager.kill(&SessionId("missing".to_owned())).await;

        assert!(outcome.is_err(), "kill of a missing session: {outcome:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn kill_while_waiting_for_a_slot_should_cancel_the_start_and_pause() {
        let mut config = config();
        config.max_interactive = 1;
        let mut h = paused_harness(config, true, memory_store()).await;
        let busy = h.create(SessionClass::Interactive).await;
        let waiting = h.create(SessionClass::Interactive).await;
        let first = h.send(&busy.id, "busy").await;
        h.item(&first, QueueStatus::Sending).await;
        let queued = h.send(&waiting.id, "waits").await;
        h.slot_wait(&waiting.id, true).await;

        let outcome = h.manager.kill(&waiting.id).await.unwrap();
        let process = h.fake.process(0);
        process.start_turn().await;
        process.complete_turn().await;
        h.state(&busy.id, SessionState::Idle).await;
        h.let_hours_pass().await;

        assert_eq!(
            (
                outcome,
                h.manager.runtime(&waiting.id).paused,
                h.manager.runtime(&waiting.id).waiting_for_slot,
                h.item_status(&queued).await,
                h.fake.spawned(),
            ),
            (
                KillOutcome::StartCancelled,
                true,
                false,
                QueueStatus::Queued,
                1
            )
        );
    }

    /// The process is still starting when the kill arrives: the kill is
    /// answered once the start is over, and kills what started.
    #[tokio::test]
    async fn kill_while_the_process_starts_should_kill_it_once_started() {
        let mut h = harness(true).await;
        h.fake.set_spawn_delay(Duration::from_millis(300));
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "work").await;
        h.state(&s.id, SessionState::Waking).await;

        let outcome = h.manager.kill(&s.id).await.unwrap();
        let ended = h.item(&item, QueueStatus::Interrupted).await;
        h.next(killed_event(&s.id)).await;

        assert_eq!(
            (
                outcome,
                ended,
                h.fake.spawned(),
                h.fake.live(),
                h.manager.runtime(&s.id).paused
            ),
            (
                KillOutcome::Killed,
                Some(TurnOutcome::Interrupted),
                1,
                0,
                true
            )
        );
    }

    /// A graceful sleep that hangs in its grace period (the gate holds the
    /// process) is cut short by a kill; both callers get their answer.
    #[tokio::test]
    async fn kill_during_a_graceful_sleep_should_cut_the_grace_short() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;
        let _gate = h.fake.hold_shutdowns();

        let (alive_while_held, slept, killed) = {
            let sleep = h.manager.sleep(&s.id);
            tokio::pin!(sleep);
            // The gate is never opened: the sleep cannot finish on its own.
            tokio::select! {
                biased;
                done = &mut sleep => panic!("the held sleep finished: {done:?}"),
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            let alive_while_held = h.fake.process(0).is_alive();
            let (slept, killed) = tokio::time::timeout(WAIT, async {
                tokio::join!(&mut sleep, h.manager.kill(&s.id))
            })
            .await
            .expect("the kill must end the held sleep");
            (alive_while_held, slept, killed)
        };
        let reason = h.next(killed_event(&s.id)).await;

        assert_eq!(
            (
                alive_while_held,
                slept.is_ok(),
                killed.ok(),
                reason.as_deref(),
                h.fake.live(),
            ),
            (
                true,
                true,
                Some(KillOutcome::Killed),
                Some(KILLED_BY_USER),
                0
            )
        );
    }

    /// The turn ends just as the kill arrives. Whichever comes first, the
    /// item ends once and for good, and the session takes the next message.
    #[tokio::test]
    async fn kill_racing_the_end_of_a_turn_should_leave_one_final_outcome() {
        for _ in 0..20 {
            let mut h = harness(true).await;
            let s = h.create(SessionClass::Interactive).await;
            let item = h.send(&s.id, "work").await;
            h.item(&item, QueueStatus::Sending).await;
            let process = h.fake.process(0);
            process.start_turn().await;

            let ((), outcome) = tokio::join!(process.complete_turn(), h.manager.kill(&s.id));
            h.next(killed_event(&s.id)).await;
            let ended = h.status_of(&item).await;
            let next = h.send(&s.id, "next").await;
            h.item(&next, QueueStatus::Sending).await;
            let again = h.fake.process(1);
            again.start_turn().await;
            again.complete_turn().await;
            h.item(&next, QueueStatus::Done).await;

            assert_eq!(outcome.ok(), Some(KillOutcome::Killed));
            assert!(
                matches!(ended, QueueStatus::Done | QueueStatus::Interrupted),
                "the item ended {ended:?}"
            );
            assert_eq!(h.status_of(&item).await, ended, "the item changed again");
        }
    }

    /// The user answers a request just as the kill arrives: the answer is
    /// either delivered before the kill or refused as no longer open; the
    /// request never stays listed.
    #[tokio::test]
    async fn kill_racing_an_answer_should_never_leave_the_request_open() {
        for _ in 0..20 {
            let mut h = harness(true).await;
            let s = h.create(SessionClass::Interactive).await;
            let item = h.send(&s.id, "work").await;
            h.item(&item, QueueStatus::Sending).await;
            let process = h.fake.process(0);
            process.start_turn().await;
            process.ask("Bash", json!({"command": "make"})).await;
            let request = h.next(opened).await;

            let (answered, killed) = tokio::join!(
                h.manager
                    .answer_request(&request, RequestAnswer::new(RequestDecision::AllowOnce)),
                h.manager.kill(&s.id)
            );
            h.next(killed_event(&s.id)).await;

            assert_eq!(killed.ok(), Some(KillOutcome::Killed));
            assert!(
                matches!(answered, Ok(()) | Err(Error::RequestNotOpen(_))),
                "the answer racing the kill: {answered:?}"
            );
            assert!(h.manager.requests(None).is_empty());
        }
    }

    /// A message waits while a graceful stop runs; the kill that cuts the
    /// stop short pauses the queue, so nothing starts the session again.
    #[tokio::test]
    async fn kill_during_a_graceful_stop_should_keep_the_queue_paused() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;
        let _gate = h.fake.hold_shutdowns();

        let (later, killed) = {
            let sleep = h.manager.sleep(&s.id);
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                done = &mut sleep => panic!("the held sleep finished: {done:?}"),
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            let later = h.send(&s.id, "later").await;
            let (_, killed) = tokio::time::timeout(WAIT, async {
                tokio::join!(&mut sleep, h.manager.kill(&s.id))
            })
            .await
            .expect("the kill must end the held sleep");
            (later, killed)
        };
        h.next(killed_event(&s.id)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(
            (
                killed.ok(),
                h.fake.spawned(),
                h.status_of(&later).await,
                h.manager.runtime(&s.id).paused,
            ),
            (Some(KillOutcome::Killed), 1, QueueStatus::Queued, true),
            "the kill let the queue start the session again"
        );
    }

    /// The agent wrote its conversation (and told its adapter the id), but
    /// the session has not seen the id yet when the kill comes: the next
    /// message must still continue that conversation.
    #[tokio::test]
    async fn a_kill_before_the_first_turn_is_seen_should_keep_the_conversation() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let first = h.send(&s.id, "first").await;
        h.item(&first, QueueStatus::Sending).await;
        h.fake.process(0).announce_id();

        h.manager.kill(&s.id).await.unwrap();
        h.next(killed_event(&s.id)).await;
        let second = h.send(&s.id, "second").await;
        h.item(&second, QueueStatus::Sending).await;

        assert_eq!(
            h.fake.spawns()[1].resume.as_deref(),
            Some("agent-0"),
            "the next start lost the conversation the killed process had begun"
        );
    }

    /// Every turn end the feed sees until the kill's asleep state.
    async fn turn_ends_until_killed(h: &mut Harness, id: &SessionId) -> Vec<TurnOutcome> {
        let mut ends = Vec::new();
        let killed = killed_event(id);
        h.next(|event| {
            if let ManagerEvent::Agent {
                event: AgentEvent::TurnCompleted(summary),
                ..
            } = event
            {
                ends.push(summary.outcome);
            }
            killed(event).map(|_| ())
        })
        .await;
        ends
    }

    #[tokio::test]
    async fn kill_of_a_running_turn_should_end_it_in_the_feed() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "work").await;
        h.item(&item, QueueStatus::Sending).await;
        h.fake.process(0).start_turn().await;
        // The feed has seen the turn begin.
        h.next(|event| {
            matches!(
                event,
                ManagerEvent::Agent {
                    event: AgentEvent::SessionStarted(_),
                    ..
                }
            )
            .then_some(())
        })
        .await;

        h.manager.kill(&s.id).await.unwrap();
        let ends = turn_ends_until_killed(&mut h, &s.id).await;

        assert_eq!(
            ends,
            [TurnOutcome::Interrupted],
            "the killed turn did not end in the feed"
        );
    }

    #[tokio::test]
    async fn kill_between_turns_should_end_no_turn_in_the_feed() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;

        h.manager.kill(&s.id).await.unwrap();
        let ends = turn_ends_until_killed(&mut h, &s.id).await;

        assert_eq!(ends, []);
    }

    /// A descendant outlives the root for a moment after the kill: the kill
    /// is answered only once the job is empty.
    #[tokio::test]
    async fn kill_should_answer_only_once_the_job_is_empty() {
        let mut h = harness(false).await;
        h.fake.linger_after_kill(Some(Duration::from_millis(300)));
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;

        let outcome = h.manager.kill(&s.id).await.unwrap();
        let active_at_answer = h.fake.process(0).tree_active();

        assert_eq!(
            (outcome, active_at_answer),
            (KillOutcome::Killed, false),
            "the kill was answered while the job still held a process"
        );
    }

    /// A descendant that never goes: the kill fails after its wait instead
    /// of reporting success.
    #[tokio::test]
    async fn kill_should_fail_when_the_job_does_not_empty_in_time() {
        let mut config = config();
        config.kill_drain = Duration::from_millis(200);
        let mut h = harness_with(config, false, memory_store()).await;
        h.fake.linger_after_kill(None);
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;

        let outcome = h.manager.kill(&s.id).await;

        assert!(
            matches!(outcome, Err(Error::StillRunning(_))),
            "a kill whose job kept a process: {outcome:?}"
        );
    }

    /// The resource list reads the job's accounting next to the tree.
    #[tokio::test]
    #[cfg(windows)]
    async fn resources_should_carry_the_job_accounting_of_a_live_session() {
        let mut h = harness(false).await;
        h.fake.use_pid(std::process::id());
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "hi").await;
        h.item(&item, QueueStatus::Done).await;

        let roots = h.manager.session_roots();
        let snapshot = navak_win::process::snapshot().unwrap();
        let live = roots.resources_in(&snapshot);
        h.manager.kill(&s.id).await.unwrap();
        let after = h.manager.session_roots().resources_in(&snapshot);

        assert_eq!(
            (
                live.len(),
                live[0].session_id.clone(),
                live[0].processes[0].pid,
                live[0].job.map(|job| job.cpu_time_ms),
                after.len(),
            ),
            (1, s.id, std::process::id(), Some(FAKE_JOB_CPU_MS), 0)
        );
    }
}

// ----- suggestions of the next message -----

mod suggestions {
    use super::*;

    /// Every suggestion seen until `item` reaches `wanted`.
    async fn suggestions_until(
        h: &mut Harness,
        item: &QueueItem,
        wanted: QueueStatus,
    ) -> Vec<AgentEvent> {
        let mut seen = Vec::new();
        let reached = item_reached(item, wanted);
        h.next(|event| {
            if let ManagerEvent::Agent {
                event: suggestion @ AgentEvent::PromptSuggestion { .. },
                ..
            } = event
            {
                seen.push(suggestion.clone());
            }
            reached(event).then_some(())
        })
        .await;
        seen
    }

    #[tokio::test]
    async fn a_suggestion_arriving_after_the_next_turn_started_should_not_reach_clients() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let first = h.send(&s.id, "first").await;
        let second = h.send(&s.id, "second").await;
        h.item(&first, QueueStatus::Sending).await;
        let process = h.fake.process(0);
        process.start_turn().await;
        process.complete_turn_as("result-a").await;
        h.item(&second, QueueStatus::Sending).await;
        process.start_turn().await;

        // The first turn's suggestion, late: the second turn already runs.
        process.suggest("late").await;
        process.complete_turn_as("result-b").await;
        let seen = suggestions_until(&mut h, &second, QueueStatus::Done).await;

        assert!(
            seen.is_empty(),
            "a stale suggestion reached clients while the next turn ran: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_suggestion_after_the_turn_should_name_the_turn_it_follows() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let item = h.send(&s.id, "first").await;
        h.item(&item, QueueStatus::Sending).await;
        let process = h.fake.process(0);
        process.start_turn().await;
        process.complete_turn_as("result-a").await;
        h.item(&item, QueueStatus::Done).await;

        process.suggest("next").await;
        let seen = h
            .next(|event| match event {
                ManagerEvent::Agent {
                    event: AgentEvent::PromptSuggestion { text, turn_id },
                    ..
                } => Some((text.clone(), turn_id.clone())),
                _ => None,
            })
            .await;

        assert_eq!(seen, ("next".to_owned(), Some("result-a".to_owned())));
    }
}

// ----- a send repeated under the client's own message id -----

mod repeats {
    use navak_core::model::DeliveryMode::{AfterTurn, Steer};

    use super::*;

    const ID: &str = "6a1f0c2e-3b4d-4e5f-8a9b-0c1d2e3f4a5b";

    async fn once(h: &Harness, s: &SessionId, text: &str, id: &str) -> navak_store::Pushed {
        h.manager
            .send_once(s, text, AfterTurn, &[], Some(id))
            .await
            .unwrap()
    }

    async fn queue_len(h: &Harness, s: &SessionId) -> usize {
        let id = s.clone();
        h.store.call(move |db| db.queue(&id)).await.unwrap().len()
    }

    #[tokio::test]
    async fn a_repeat_after_the_answer_should_queue_nothing_and_name_the_first_message() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;

        let first = once(&h, &s.id, "hi", ID).await;
        h.item(&first.item, QueueStatus::Done).await;
        let again = once(&h, &s.id, "hi", ID).await;

        assert_eq!(
            (
                first.already_accepted,
                again.already_accepted,
                again.item.id,
                again.item.status,
                queue_len(&h, &s.id).await,
                h.fake.process(0).texts(),
            ),
            (
                false,
                true,
                first.item.id,
                QueueStatus::Done,
                1,
                vec!["hi".to_owned()]
            )
        );
    }

    #[tokio::test]
    async fn retirement_between_pick_admission_and_queue_insert_rolls_back_the_message() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let warm = h.send(&s.id, "warm").await;
        h.item(&warm, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;
        let picks: Vec<_> = serde_json::from_value(serde_json::json!([
            {"tag":"button","selector":":root"}
        ]))
        .unwrap();
        let lease = h.manager.preview_lease(&s.id).unwrap();
        let proof = crate::PickedSend::new(s.id.clone(), ID.into(), picks.clone(), lease, |_| {
            panic!("a retired session cannot commit through the peer gate")
        });

        h.manager.sleep(&s.id).await.unwrap();
        assert!(h.manager.preview_lease(&s.id).unwrap().is_current());
        let result = h
            .manager
            .enqueue_picked(proof, "look", AfterTurn, &[])
            .await;
        assert!(matches!(
            result,
            Err(Error::Store(navak_store::Error::PickedSendExpired))
        ));
        assert!(
            h.manager
                .repeated_send(&s.id, ID, "look", &[], &picks)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(queue_len(&h, &s.id).await, 1);
        assert_eq!(h.fake.process(0).texts(), ["warm"]);
    }

    #[tokio::test]
    async fn picked_send_retries_compare_the_ordered_elements_and_deliver_once() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let picks: Vec<navak_core::preview::PreviewPickedElement> =
            serde_json::from_value(serde_json::json!([
                {"tag":"main","selector":":root"},
                {"tag":"button","selector":":root > :nth-child(2)"}
            ]))
            .unwrap();
        let send = || {
            let proof = crate::PickedSend::new(
                s.id.clone(),
                ID.into(),
                picks.clone(),
                h.manager.preview_lease(&s.id).unwrap(),
                |write| write.commit(),
            );
            h.manager.enqueue_picked(proof, "look", AfterTurn, &[])
        };
        let (a, b) = tokio::join!(send(), send());
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.item.id, b.item.id);
        assert_ne!(a.already_accepted, b.already_accepted);
        h.item(&a.item, QueueStatus::Done).await;
        let receipt = h
            .manager
            .repeated_send(&s.id, ID, "look", &[], &picks)
            .await
            .unwrap()
            .unwrap();
        assert!(receipt.already_accepted);
        assert_eq!(receipt.item.id, a.item.id);
        assert_eq!(h.fake.process(0).texts(), ["look"]);
        assert_eq!(queue_len(&h, &s.id).await, 1);

        let mut reordered = picks;
        reordered.reverse();
        for different in [reordered.as_slice(), &[]] {
            assert!(matches!(
                h.manager
                    .repeated_send(&s.id, ID, "look", &[], different)
                    .await,
                Err(Error::Store(navak_store::Error::ClientMessageIdReused(_)))
            ));
        }
    }

    #[tokio::test]
    async fn two_equal_sends_at_once_should_make_one_message() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;

        let (a, b) = tokio::join!(once(&h, &s.id, "hi", ID), once(&h, &s.id, "hi", ID));
        h.item(&a.item, QueueStatus::Sending).await;
        let process = h.fake.process(0);
        process.start_turn().await;
        process.complete_turn().await;
        h.item(&a.item, QueueStatus::Done).await;

        assert_eq!(
            (
                a.item.id == b.item.id,
                u8::from(a.already_accepted) + u8::from(b.already_accepted),
                queue_len(&h, &s.id).await,
                process.texts(),
            ),
            (true, 1, 1, vec!["hi".to_owned()])
        );
    }

    #[tokio::test]
    async fn the_same_id_with_another_text_should_be_refused() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let first = once(&h, &s.id, "hi", ID).await;
        h.item(&first.item, QueueStatus::Done).await;

        let other = h
            .manager
            .send_once(&s.id, "something else", AfterTurn, &[], Some(ID))
            .await;

        assert!(
            matches!(
                other,
                Err(Error::Store(navak_store::Error::ClientMessageIdReused(_)))
            ),
            "{other:?}"
        );
        assert_eq!(queue_len(&h, &s.id).await, 1);
    }

    #[tokio::test]
    async fn the_same_id_in_another_session_should_be_a_new_message() {
        let mut h = harness(false).await;
        let a = h.create(SessionClass::Interactive).await;
        let b = h.create(SessionClass::Interactive).await;

        let first = once(&h, &a.id, "hi", ID).await;
        let second = once(&h, &b.id, "hi", ID).await;
        h.item(&second.item, QueueStatus::Done).await;

        assert_eq!(
            (first.already_accepted, second.already_accepted),
            (false, false)
        );
    }

    #[tokio::test]
    async fn an_id_pushed_out_of_the_window_should_be_a_new_message() {
        let mut config = config();
        config.repeat_window = navak_store::RepeatWindow {
            items: 2,
            max_age_ms: 60_000,
        };
        let mut h = harness_with(config, false, memory_store()).await;
        let s = h.create(SessionClass::Interactive).await;
        let first = once(&h, &s.id, "hi", ID).await;
        h.item(&first.item, QueueStatus::Done).await;
        for text in ["two", "three"] {
            let item = h.send(&s.id, text).await;
            h.item(&item, QueueStatus::Done).await;
        }

        let late = once(&h, &s.id, "hi", ID).await;

        assert_eq!(
            (late.already_accepted, late.item.id == first.item.id),
            (false, false)
        );
    }

    #[tokio::test]
    async fn a_repeat_while_a_turn_runs_should_not_queue_it_again() {
        let mut h = harness(true).await;
        let s = h.create(SessionClass::Interactive).await;
        let busy = h.send(&s.id, "busy").await;
        h.item(&busy, QueueStatus::Sending).await;
        h.fake.process(0).start_turn().await;

        let first = once(&h, &s.id, "next", ID).await;
        let again = once(&h, &s.id, "next", ID).await;
        let steered = h
            .manager
            .send_once(&s.id, "into it", Steer, &[], Some("steer-1"))
            .await
            .unwrap();
        let steered_again = h
            .manager
            .send_once(&s.id, "into it", Steer, &[], Some("steer-1"))
            .await
            .unwrap();

        assert_eq!(
            (
                again.already_accepted,
                again.item.id == first.item.id,
                steered_again.already_accepted,
                steered_again.item.id == steered.item.id,
                queue_len(&h, &s.id).await,
                h.fake
                    .process(0)
                    .texts()
                    .iter()
                    .filter(|t| *t == "into it")
                    .count(),
            ),
            (true, true, true, true, 3, 1)
        );
    }

    #[tokio::test]
    async fn a_repeat_to_a_sleeping_session_should_not_wake_it() {
        let mut h = harness(false).await;
        let s = h.create(SessionClass::Interactive).await;
        let first = once(&h, &s.id, "hi", ID).await;
        h.item(&first.item, QueueStatus::Done).await;
        h.state(&s.id, SessionState::Idle).await;
        h.manager.sleep(&s.id).await.unwrap();

        let again = once(&h, &s.id, "hi", ID).await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(
            (
                again.already_accepted,
                h.fake.spawned(),
                h.stored(&s.id).await.state
            ),
            (true, 1, SessionState::Asleep)
        );
    }

    #[tokio::test]
    async fn a_repeat_with_attachments_should_match_them_and_survive_their_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config();
        config.attachments_dir = Some(dir.path().join("attachments"));
        let mut h = harness_with(config, false, memory_store()).await;
        let s = h.create(SessionClass::Interactive).await;
        let store = h.manager.attachment_store().unwrap();
        let put = |name: &str| {
            store
                .put_piece(
                    &s.id,
                    crate::Piece {
                        upload: None,
                        name: Some(name),
                        offset: 0,
                        data: b"hello",
                        last: true,
                    },
                )
                .unwrap()
                .id
        };
        let notes = put("notes.txt");
        let other = put("other.txt");
        let first = h
            .manager
            .send_once(
                &s.id,
                "see",
                AfterTurn,
                std::slice::from_ref(&notes),
                Some(ID),
            )
            .await
            .unwrap();
        h.item(&first.item, QueueStatus::Done).await;
        store.remove(&s.id, &notes).unwrap();

        let again = h
            .manager
            .send_once(
                &s.id,
                "see",
                AfterTurn,
                std::slice::from_ref(&notes),
                Some(ID),
            )
            .await;
        let swapped = h
            .manager
            .send_once(&s.id, "see", AfterTurn, &[other], Some(ID))
            .await;

        assert!(
            again
                .as_ref()
                .is_ok_and(|p| p.already_accepted && p.item.id == first.item.id),
            "{again:?}"
        );
        assert!(
            matches!(
                swapped,
                Err(Error::Store(navak_store::Error::ClientMessageIdReused(_)))
            ),
            "{swapped:?}"
        );
    }

    #[tokio::test]
    async fn a_repeat_should_be_recognized_by_a_restarted_engine() {
        let store = memory_store();
        let first = {
            let mut h = harness_with(config(), false, store.clone()).await;
            let s = h.create(SessionClass::Interactive).await;
            let first = once(&h, &s.id, "hi", ID).await;
            h.item(&first.item, QueueStatus::Done).await;
            h.manager.shutdown().await;
            first
        };
        let h = harness_with(config(), false, store).await;

        let again = once(&h, &first.item.session_id, "hi", ID).await;

        assert_eq!(
            (again.already_accepted, again.item.id),
            (true, first.item.id)
        );
    }
}

// ----- live settings and draining for an update (protocol 1.14) -----

fn mode(text: &str) -> SessionSettings {
    SessionSettings {
        permission_mode: Some(text.to_owned()),
        ..SessionSettings::default()
    }
}

#[tokio::test]
async fn a_mode_the_process_did_not_take_should_stay_live_beside_the_stored_one() {
    let mut h = harness(true).await;
    h.fake.refuse_changes("not now");
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    let at_start = h.manager.live_settings(&s.id);

    let (row, applied) = h
        .manager
        .configure(&s.id, mode("acceptEdits"))
        .await
        .unwrap();
    let after_change = h.manager.live_settings(&s.id);

    assert_eq!(applied.permission_mode, Some(SettingApplied::NextStart));
    assert_eq!(row.permission_mode.as_deref(), Some("acceptEdits"));
    let at_start = at_start.unwrap();
    assert_eq!(at_start.settings.permission_mode.as_deref(), Some("plan"));
    assert_eq!(at_start.settings.model.as_deref(), Some("haiku"));
    // Stored and live part: the process still runs under `plan`.
    assert_eq!(after_change, Some(at_start));
}

#[tokio::test]
async fn after_sleep_and_wake_the_live_settings_should_be_the_stored_ones() {
    let mut h = harness(true).await;
    h.fake.refuse_changes("not now");
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    h.manager
        .configure(&s.id, mode("acceptEdits"))
        .await
        .unwrap();
    process.complete_turn().await;
    h.state(&s.id, SessionState::Idle).await;

    h.manager.sleep(&s.id).await.unwrap();
    let asleep = h.manager.live_settings(&s.id);
    let next = h.send(&s.id, "next").await;
    h.item(&next, QueueStatus::Sending).await;
    let woken = h.manager.live_settings(&s.id).unwrap();

    assert_eq!(asleep, None);
    assert_eq!(
        woken.settings.permission_mode.as_deref(),
        Some("acceptEdits")
    );
    assert_eq!(woken.unconfirmed, []);
    assert_eq!(
        h.fake.spawns()[1].permission_mode,
        PermissionMode::AcceptEdits
    );
}

#[tokio::test]
async fn a_setting_the_process_took_should_be_live_at_once() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;

    let (_, applied) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                model: Some("sonnet".to_owned()),
                permission_mode: Some("acceptEdits".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    let live = h.manager.live_settings(&s.id).unwrap();

    assert_eq!(
        (applied.model, applied.permission_mode),
        (Some(SettingApplied::Now), Some(SettingApplied::Now))
    );
    assert_eq!(live.settings.model.as_deref(), Some("sonnet"));
    assert_eq!(
        live.settings.permission_mode.as_deref(),
        Some("acceptEdits")
    );
    assert_eq!(live.settings.effort.as_deref(), Some("low"));
    assert_eq!(live.unconfirmed, []);
}

#[tokio::test(start_paused = true)]
async fn a_setting_answered_too_late_should_be_live_but_unconfirmed() {
    let mut h = paused_harness(config(), true, memory_store()).await;
    let _gate = h.fake.hold_changes();
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "work").await;
    h.item(&item, QueueStatus::Sending).await;

    let (_, applied) = h
        .manager
        .configure(
            &s.id,
            SessionSettings {
                model: Some("sonnet".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    let live = h.manager.live_settings(&s.id).unwrap();

    assert_eq!(applied.model, Some(SettingApplied::Unknown));
    assert_eq!(live.settings.model.as_deref(), Some("haiku"));
    assert_eq!(live.unconfirmed, [crate::LiveSetting::Model]);
}

#[tokio::test]
async fn a_session_without_a_process_should_have_no_live_settings() {
    let h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;

    assert_eq!(h.manager.live_settings(&s.id), None);
}

#[tokio::test]
async fn draining_should_let_the_running_turn_finish_and_start_nothing_new() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let other = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    let waiting = h.send(&s.id, "waiting").await;
    eventually("the turn counts as busy", || {
        h.manager.busy_sessions() == std::slice::from_ref(&s.id)
    })
    .await;

    h.manager.begin_drain();
    let refused = h.manager.send(&other.id, "late", false).await;
    let manager = h.manager.clone();
    let wait = tokio::spawn(async move {
        manager
            .wait_for_turns(tokio::time::Instant::now() + WAIT)
            .await
    });
    process.complete_turn().await;
    let still_busy = wait.await.unwrap();
    let report = h.manager.shutdown().await;

    assert!(matches!(refused, Err(Error::ShuttingDown)), "{refused:?}");
    assert_eq!(still_busy, Vec::<SessionId>::new());
    assert_eq!(report.not_stopped, Vec::<SessionId>::new());
    assert_eq!(h.status_of(&first).await, QueueStatus::Done);
    assert_eq!(h.status_of(&waiting).await, QueueStatus::Queued);
    assert_eq!(process.texts(), ["first"]);
    assert_eq!(h.fake.spawns().len(), 1);
    assert_eq!(h.stored(&s.id).await.state, SessionState::Asleep);
}

#[tokio::test]
async fn a_turn_that_outlasts_the_wait_should_be_named_and_then_interrupted() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;
    eventually("the turn counts as busy", || {
        !h.manager.busy_sessions().is_empty()
    })
    .await;

    h.manager.begin_drain();
    let still_busy = h
        .manager
        .wait_for_turns(tokio::time::Instant::now() + Duration::from_millis(50))
        .await;
    h.manager.shutdown().await;

    assert_eq!(still_busy, std::slice::from_ref(&s.id));
    assert_eq!(h.status_of(&first).await, QueueStatus::Interrupted);
}

#[tokio::test]
async fn a_second_shutdown_should_report_nothing_and_change_nothing() {
    let h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let item = h.send(&s.id, "queued").await;

    // Whether the message was still queued or already on its way when the
    // first shutdown arrived depends on timing; the second one must leave
    // whatever the first decided.
    let first = h.manager.shutdown().await;
    let after_first = h.status_of(&item).await;
    let second = h.manager.shutdown().await;

    assert_eq!((first.not_stopped, second.not_stopped), (vec![], vec![]));
    assert_eq!(h.status_of(&item).await, after_first);
}

#[tokio::test]
async fn a_message_seen_sending_should_already_count_as_busy() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;

    // The wake, the claim and the write are one step of the actor; a wait
    // for turns that starts as soon as the message shows `sending` must
    // already see it.
    h.item(&first, QueueStatus::Sending).await;

    assert_eq!(h.manager.busy_sessions(), std::slice::from_ref(&s.id));
}

#[tokio::test]
async fn a_message_read_before_draining_should_stay_queued_after_the_wait() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.complete_turn().await;
    h.item(&first, QueueStatus::Done).await;
    eventually("the session is idle", || {
        h.manager.busy_sessions().is_empty()
    })
    .await;
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    h.manager
        .hold_after_queue_read(crate::manager::QueueReadHold {
            reached: reached_tx,
            release: release_rx,
        });

    // The actor of the idle session reads "waiting" from the queue and stops
    // right there, before it claims the message.
    let waiting = h.send(&s.id, "waiting").await;
    reached.await.unwrap();
    h.manager.begin_drain();
    let still_busy = h
        .manager
        .wait_for_turns(tokio::time::Instant::now() + WAIT)
        .await;
    release.send(()).unwrap();
    let report = h.manager.shutdown().await;

    assert_eq!(still_busy, Vec::<SessionId>::new());
    assert_eq!(report.not_stopped, Vec::<SessionId>::new());
    assert_eq!(process.texts(), ["first"]);
    assert_eq!(h.status_of(&waiting).await, QueueStatus::Queued);
}

// ----- subscription limits -----

fn limits_update() -> navak_core::limits::LimitsUpdate {
    navak_core::limits::LimitsUpdate::new(AgentKind::Claude)
}

/// Matches a runtime announcement of `id` with the limit hold as `held`.
fn limit_runtime(id: &SessionId, held: bool) -> impl Fn(&ManagerEvent) -> bool {
    let id = id.clone();
    move |event| {
        matches!(event, ManagerEvent::RuntimeChanged { session_id, limit_paused, .. }
            if *session_id == id && *limit_paused == held)
    }
}

#[tokio::test]
async fn a_limits_update_should_reach_the_sink() {
    let mut h = harness(true).await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_seen = Arc::clone(&seen);
    h.manager.set_limits_sink(Arc::new(move |update| {
        sink_seen.lock().unwrap().push(update.agent);
    }));
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;

    process.report_limits(limits_update()).await;
    eventually("the sink hears the update", || {
        !seen.lock().unwrap().is_empty()
    })
    .await;

    assert_eq!(*seen.lock().unwrap(), [AgentKind::Claude]);
}

#[tokio::test]
async fn a_limit_hold_should_let_the_running_turn_finish_and_keep_the_next_message() {
    let mut h = harness(true).await;
    let manager = h.manager.clone();
    // The sink holds right away, as the engine does past the pause threshold.
    h.manager.set_limits_sink(Arc::new(move |update| {
        manager.hold_for_limits(update.agent, true);
    }));
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    let process = h.fake.process(0);
    process.start_turn().await;
    process.report_limits(limits_update()).await;
    eventually("the hold is set", || {
        h.manager.is_limit_held(AgentKind::Claude)
    })
    .await;

    process.complete_turn().await;
    let outcome = h.item(&first, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;
    let second_while_held = h.status_of(&second).await;
    let paused_while_held = h.manager.runtime(&s.id).paused;
    h.manager.hold_for_limits(AgentKind::Claude, false);
    h.manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();
    h.item(&second, QueueStatus::Sending).await;
    eventually("the second message is written", || {
        process.texts().len() == 2
    })
    .await;

    assert_eq!(
        (
            outcome,
            second_while_held,
            paused_while_held,
            process.texts()
        ),
        (
            Some(TurnOutcome::Completed),
            QueueStatus::Queued,
            false,
            vec!["first".to_owned(), "second".to_owned()]
        )
    );
}

#[tokio::test]
async fn the_hold_should_be_announced_in_the_runtime_of_the_agents_sessions() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;

    h.manager.hold_for_limits(AgentKind::Claude, true);
    h.manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();
    h.next(|event| limit_runtime(&s.id, true)(event).then_some(()))
        .await;
    h.manager.hold_for_limits(AgentKind::Claude, false);
    h.manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();
    h.next(|event| limit_runtime(&s.id, false)(event).then_some(()))
        .await;
}

#[tokio::test]
async fn the_runtime_should_name_the_held_agent_and_when_the_hold_ends() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    h.item(&first, QueueStatus::Sending).await;

    let set = h
        .manager
        .hold_for_limits_until(AgentKind::Claude, true, Some(5_000));
    let same = h
        .manager
        .hold_for_limits_until(AgentKind::Claude, true, Some(5_000));
    let moved = h
        .manager
        .hold_for_limits_until(AgentKind::Claude, true, Some(9_000));
    let told = h
        .manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();
    let announced = h
        .next(|event| match event {
            ManagerEvent::RuntimeChanged {
                session_id,
                limit_paused: true,
                agent,
                limit_resume_at,
                ..
            } if *session_id == s.id => Some((*agent, *limit_resume_at)),
            _ => None,
        })
        .await;

    assert_eq!((set, same, moved), (true, false, true));
    assert_eq!(told, std::slice::from_ref(&s.id));
    assert_eq!(announced, (AgentKind::Claude, Some(9_000)));
    assert_eq!(h.manager.limit_resume_at(AgentKind::Claude), Some(9_000));
    h.manager.hold_for_limits(AgentKind::Claude, false);
    assert_eq!(h.manager.limit_resume_at(AgentKind::Claude), None);
}

#[tokio::test]
async fn a_hold_of_another_agent_should_not_stop_the_queue() {
    let mut h = harness(true).await;
    h.manager.hold_for_limits(AgentKind::Codex, true);
    let s = h.create(SessionClass::Interactive).await;

    let first = h.send(&s.id, "first").await;

    h.item(&first, QueueStatus::Sending).await;
}

#[tokio::test]
async fn lifting_the_hold_should_not_resume_a_queue_a_person_paused() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;
    h.manager.hold_for_limits(AgentKind::Claude, true);
    h.manager.interrupt(&s.id).await.unwrap();
    h.item(&first, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;

    h.manager.hold_for_limits(AgentKind::Claude, false);
    h.manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();

    assert_eq!(
        (h.manager.runtime(&s.id).paused, h.status_of(&second).await),
        (true, QueueStatus::Queued)
    );
}

#[tokio::test]
async fn resuming_the_queue_should_not_lift_the_hold() {
    let mut h = harness(true).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let second = h.send(&s.id, "second").await;
    h.item(&first, QueueStatus::Sending).await;
    h.fake.process(0).start_turn().await;
    h.manager.interrupt(&s.id).await.unwrap();
    h.item(&first, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;
    h.manager.hold_for_limits(AgentKind::Claude, true);

    h.manager.resume_queue(&s.id).await.unwrap();
    let after_resume = (
        h.manager.runtime(&s.id).paused,
        h.status_of(&second).await,
        h.manager.is_limit_held(AgentKind::Claude),
    );
    h.manager.hold_for_limits(AgentKind::Claude, false);
    h.manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();
    h.item(&second, QueueStatus::Sending).await;

    assert_eq!(after_resume, (false, QueueStatus::Queued, true));
}

#[tokio::test]
async fn lifting_the_hold_should_start_a_session_whose_message_waited_asleep() {
    let mut h = harness(true).await;
    h.manager.hold_for_limits(AgentKind::Claude, true);
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "first").await;
    let spawned_while_held = h.fake.spawned();
    let status_while_held = h.status_of(&first).await;

    h.manager.hold_for_limits(AgentKind::Claude, false);
    h.manager
        .announce_limit_hold(AgentKind::Claude)
        .await
        .unwrap();
    h.item(&first, QueueStatus::Sending).await;

    assert_eq!(
        (spawned_while_held, status_while_held),
        (0, QueueStatus::Queued)
    );
}

#[tokio::test]
async fn a_process_replaced_for_mcp_should_finish_its_turn_and_start_anew_for_the_next_message() {
    let mut h = harness(false).await;
    let s = h.create(SessionClass::Interactive).await;
    let first = h.send(&s.id, "hello").await;
    h.item(&first, QueueStatus::Done).await;
    h.state(&s.id, SessionState::Idle).await;

    let replaced = h.manager.replace_for_mcp(&s.id).await.unwrap();
    let spawns_before = h.fake.spawns().len();
    let second = h.send(&s.id, "again").await;
    h.item(&second, QueueStatus::Done).await;
    h.manager.sleep(&s.id).await.unwrap();
    let asleep = h.manager.replace_for_mcp(&s.id).await.unwrap();

    assert!(replaced, "a live process was not marked for replacement");
    assert_eq!(
        (spawns_before, h.fake.spawns().len()),
        (1, 2),
        "the next message did not go to a new process"
    );
    assert!(!asleep, "an asleep session has no process to replace");
}

// ----- the project list -----

#[tokio::test]
async fn a_rescan_should_fold_worktree_sessions_into_their_repository_and_list_it_once() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo = repo.to_string_lossy().into_owned();
    let tree = format!(r"{repo}\.claude\worktrees\agent-1");
    let history = root.path().join("history");
    for (folder, id, cwd, ts) in [
        ("a", "s1", repo.as_str(), "2026-12-01T10:00:00Z"),
        ("b", "s2", tree.as_str(), "2026-12-02T10:00:00Z"),
    ] {
        let dir = history.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({
            "type": "user", "isSidechain": false, "uuid": "u", "sessionId": id,
            "timestamp": ts, "cwd": cwd,
            "message": {"role": "user", "content": "hello"},
        });
        std::fs::write(dir.join(format!("{id}.jsonl")), format!("{line}\n")).unwrap();
    }
    let mut config = config();
    config.history_dir = Some(history);
    let h = harness_with(config, false, memory_store()).await;

    h.manager.rescan_history().await.unwrap();
    let projects = h.manager.projects().await.unwrap();

    // (Hidden as temporary here: the test's folder is under %TEMP%.)
    let listed: Vec<_> = projects.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(listed, ["repo"], "one project, the worktree folded in");
    let sessions = h
        .store
        .call(|db| db.sessions(&navak_store::SessionFilter::default()))
        .await
        .unwrap();
    assert!(sessions.iter().all(|s| s.project_id == projects[0].id));
    assert_eq!(sessions.len(), 2);
}

/// The hold a provider plan gives its process: kept while the process lives, let go
/// once it is gone or never started.
mod provider_plan_hold {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use navak_agents::claude::provider_env::{
        ApiKey, AuthHeader, CheckedCli, CustomEndpoint, ProviderLaunch,
    };
    use navak_core::provider::ProviderId;

    use super::*;
    use crate::{
        BoxFuture, CommandGuard, LaunchGuard, PlanBasis, ProcessHold, ProviderPlan,
        ProviderPlanner, SecretEnv,
    };

    /// Flags its own drop: stands in for what a process needs from its provider.
    struct Watched(Arc<AtomicBool>);

    impl Drop for Watched {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    /// Plans every process on one launch, each plan with a fresh watched hold.
    struct Planner {
        launch: Arc<ProviderLaunch>,
        holds: Mutex<Vec<Arc<AtomicBool>>>,
    }

    impl Planner {
        /// Whether the hold of the `n`th plan was let go.
        fn dropped(&self, n: usize) -> bool {
            self.holds.lock().unwrap()[n].load(Ordering::Acquire)
        }

        fn planned(&self) -> usize {
            self.holds.lock().unwrap().len()
        }
    }

    impl ProviderPlanner for Planner {
        fn plan(&self, _session: &Session) -> BoxFuture<'static, Result<ProviderPlan, String>> {
            let flag = Arc::new(AtomicBool::new(false));
            self.holds.lock().unwrap().push(Arc::clone(&flag));
            let plan = ProviderPlan::Claude(Arc::clone(&self.launch), PlanBasis::new(()))
                .holding(ProcessHold::new(Watched(flag)));
            Box::pin(async move { Ok(plan) })
        }

        fn confirm(
            &self,
            _session: &Session,
            _plan: &ProviderPlan,
        ) -> BoxFuture<'static, Result<ProcessHold, String>> {
            Box::pin(async { Ok(ProcessHold::new(())) })
        }
    }

    /// Points the process at an empty settings folder, so no settings of the machine
    /// running the tests can make the launch refuse.
    struct EmptyConfigDir(std::path::PathBuf);

    impl LaunchGuard for EmptyConfigDir {
        fn guard(&self, _session: &Session) -> BoxFuture<'static, Result<CommandGuard, String>> {
            let guard = CommandGuard {
                env: SecretEnv(vec![(
                    "CLAUDE_CONFIG_DIR".into(),
                    self.0.clone().into_os_string(),
                )]),
                ..CommandGuard::default()
            };
            Box::pin(async move { Ok(guard) })
        }

        fn check_mode(
            &self,
            _agent: AgentKind,
            _mode: Option<String>,
        ) -> BoxFuture<'static, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct ProviderHarness {
        h: Harness,
        planner: Arc<Planner>,
        session: Session,
        _dir: tempfile::TempDir,
    }

    /// A manager whose session runs on a custom provider, with a `claude` that only
    /// answers `--version` (the fake spawner never runs it).
    async fn provider_harness() -> ProviderHarness {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude.cmd");
        std::fs::write(&exe, "@echo 2.1.999 (Claude Code)\r\n").unwrap();
        let config_dir = dir.path().join("config");
        std::fs::create_dir(&config_dir).unwrap();
        let cli = CheckedCli::probe(&exe).await.unwrap();
        let endpoint = CustomEndpoint {
            base_url: "https://api.example.com/anthropic".to_owned(),
            auth: AuthHeader::Bearer,
            key: ApiKey::new("test-key-0123456789"),
            main_model: "test-model".to_owned(),
            fast_model: None,
            subagent_model: None,
            context_window: None,
            simple_system_prompt: false,
            disable_experimental_betas: false,
        };
        let launch = navak_agents::claude::provider_env::launch(
            &endpoint,
            std::iter::empty::<(String, String)>(),
            &cli,
        )
        .unwrap();
        let mut config = config();
        config.agent_executable = exe;
        let h = harness_with(config, false, memory_store()).await;
        let planner = Arc::new(Planner {
            launch: Arc::new(launch),
            holds: Mutex::new(Vec::new()),
        });
        h.manager
            .set_provider_planner(Arc::clone(&planner) as Arc<dyn ProviderPlanner>);
        h.manager
            .set_launch_guard(Arc::new(EmptyConfigDir(config_dir)));
        let mut new = new_session(SessionClass::Interactive);
        new.provider = Some(ProviderId::parse("p-test").unwrap());
        new.permission_mode = None;
        let session = h.manager.create(new).await.unwrap();
        ProviderHarness {
            h,
            planner,
            session,
            _dir: dir,
        }
    }

    impl ProviderHarness {
        /// Sends a message and waits until its process has answered it and is idle.
        async fn start(&mut self) {
            let item = self.h.send(&self.session.id, "hello").await;
            self.h.item(&item, QueueStatus::Done).await;
            self.h.state(&self.session.id, SessionState::Idle).await;
        }
    }

    #[tokio::test]
    async fn the_hold_should_live_as_long_as_the_process() {
        let mut p = provider_harness().await;
        p.start().await;
        // Long enough for anything the start left behind to be dropped.
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(
            (p.planner.planned(), p.planner.dropped(0), p.h.fake.live()),
            (1, false, 1)
        );
    }

    #[tokio::test]
    async fn the_hold_should_be_let_go_once_the_process_ended() {
        let mut p = provider_harness().await;
        p.start().await;

        p.h.fake.process(0).die(&["crashed"]);
        p.h.state(&p.session.id, SessionState::Failed).await;

        assert_eq!((p.planner.dropped(0), p.h.fake.live()), (true, 0));
    }

    #[tokio::test]
    async fn the_hold_should_be_let_go_once_the_process_was_killed() {
        let mut p = provider_harness().await;
        p.start().await;

        p.h.manager.kill(&p.session.id).await.unwrap();

        assert_eq!((p.planner.dropped(0), p.h.fake.live()), (true, 0));
    }

    #[tokio::test]
    async fn the_hold_should_be_kept_until_a_graceful_stop_is_over() {
        let mut p = provider_harness().await;
        p.start().await;
        let gate = p.h.fake.hold_shutdowns();

        let sleep = p.h.manager.sleep(&p.session.id);
        tokio::pin!(sleep);
        // The gate holds the process in its grace period: the sleep cannot finish yet.
        tokio::select! {
            biased;
            done = &mut sleep => panic!("the held sleep finished: {done:?}"),
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        let while_stopping = (p.planner.dropped(0), p.h.fake.process(0).is_alive());
        gate.open();
        tokio::time::timeout(WAIT, &mut sleep)
            .await
            .expect("the sleep must end once the gate opens")
            .unwrap();

        assert_eq!(
            (while_stopping, p.planner.dropped(0)),
            ((false, true), true)
        );
    }

    #[tokio::test]
    async fn the_hold_should_be_let_go_when_the_process_never_started() {
        let mut p = provider_harness().await;
        p.h.fake.fail_next("the system cannot find the file");

        p.h.send(&p.session.id, "hello").await;
        p.h.state(&p.session.id, SessionState::Failed).await;

        assert_eq!(
            (
                p.planner.planned(),
                p.planner.dropped(0),
                p.h.fake.spawned()
            ),
            (1, true, 0)
        );
    }

    #[tokio::test]
    async fn each_process_should_get_the_hold_of_its_own_plan() {
        let mut p = provider_harness().await;
        p.start().await;
        p.h.manager.sleep(&p.session.id).await.unwrap();
        p.start().await;

        assert_eq!(
            (
                p.planner.planned(),
                p.planner.dropped(0),
                p.planner.dropped(1)
            ),
            (2, true, false)
        );
    }
}
