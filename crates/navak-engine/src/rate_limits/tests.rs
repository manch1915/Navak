//! The limits on a made-up clock, fed with what the agents' recordings carry.

use std::sync::atomic::{AtomicI64, Ordering};

use navak_core::limits::LimitWindow;
use navak_sessions::ManagerConfig;
use navak_store::Db;
use serde_json::{Value, json};

use super::*;

/// Resets of the recorded windows, in Unix seconds.
const CLAUDE_RESET: i64 = 1_796_724_000;
const CODEX_RESET: i64 = 1_796_366_539;
/// An hour before the Codex window resets, in Unix milliseconds.
const BEFORE: Timestamp = (CODEX_RESET - 3600) * 1000;

/// A clock the test moves by hand.
struct FakeClock(AtomicI64);

impl FakeClock {
    fn at(ms: Timestamp) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(ms)))
    }

    fn set(&self, ms: Timestamp) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> Timestamp {
        self.0.load(Ordering::SeqCst)
    }
}

struct Harness {
    limits: RateLimits,
    manager: SessionManager,
    store: Store,
    clock: Arc<FakeClock>,
    events: Arc<Mutex<Vec<Event>>>,
}

async fn manager(store: &Store) -> SessionManager {
    // No session sends anything here: the CLI is never started.
    SessionManager::new(
        store.clone(),
        ManagerConfig::new(r"C:\nonexistent\claude.exe"),
    )
    .await
    .unwrap()
}

async fn harness_on(store: Store, settings: LimitsConfig, now: Timestamp) -> Harness {
    let manager = manager(&store).await;
    let clock = FakeClock::at(now);
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let limits = RateLimits::new(
        store.clone(),
        manager.clone(),
        clock.clone(),
        settings,
        Arc::new(move |event| seen.lock().unwrap().push(event)),
    );
    limits.load(&store).await;
    Harness {
        limits,
        manager,
        store,
        clock,
        events,
    }
}

async fn harness() -> Harness {
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    harness_on(store, LimitsConfig::default(), BEFORE).await
}

impl Harness {
    fn limits_of(&self, agent: AgentKind) -> AgentLimits {
        self.limits
            .view()
            .accounts
            .into_iter()
            .find(|a| a.agent == agent)
            .expect("the agent is known")
    }

    fn announced(&self) -> Vec<(AgentKind, LimitState, bool)> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::LimitsChanged { limits } => {
                    Some((limits.agent, limits.state, limits.queue_held))
                }
                _ => None,
            })
            .collect()
    }

    /// Waits until the store holds `count` snapshots.
    async fn stored(&self, count: usize) -> Vec<LimitsSnapshot> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let stored = self.store.call(|db| db.limits()).await.unwrap();
            if stored.len() == count {
                return stored;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "not stored: {stored:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// The `rate_limit_info` recorded in `claude/basic.jsonl`, with the share of the week
/// set to `utilization`.
fn claude_event(utilization: f64, status: &str) -> Value {
    json!({
        "status": status,
        "resetsAt": CLAUDE_RESET,
        "rateLimitType": "seven_day",
        "overageStatus": "rejected",
        "overageDisabledReason": "org_level_disabled",
        "isUsingOverage": false,
        "unifiedWindows": {"seven_day": {"utilization": utilization, "resetsAt": CLAUDE_RESET}}
    })
}

/// The `account/rateLimits/updated` params recorded in `codex/cmd_accept.jsonl`, with
/// the five-hour window at `percent`.
fn codex_event(percent: u32) -> Value {
    json!({"rateLimits": {
        "limitId": "codex", "limitName": null, "normalModelSlug": null,
        "primary": {"usedPercent": percent, "windowDurationMins": 300, "resetsAt": CODEX_RESET},
        "secondary": {"usedPercent": 32, "windowDurationMins": 10080, "resetsAt": 1_796_888_676},
        "credits": {"hasCredits": false, "unlimited": false, "balance": "0"},
        "individualLimit": null, "spendControlReached": null, "planType": "example",
        "rateLimitReachedType": null
    }})
}

fn claude(h: &Harness, utilization: f64, status: &str) {
    let update = navak_agents::claude::limits::from_stream_event(
        &claude_event(utilization, status),
        h.clock.now_ms(),
    );
    h.limits.on_update(&update);
}

fn codex(h: &Harness, percent: u32) {
    let update =
        navak_agents::codex::limits::from_notification(&codex_event(percent), h.clock.now_ms());
    h.limits.on_update(&update);
}

#[tokio::test]
async fn usage_below_the_warning_threshold_should_be_shown_without_a_hold() {
    let h = harness().await;

    codex(&h, 38);
    claude(&h, 0.08, "allowed");

    assert_eq!(
        h.announced(),
        [
            (AgentKind::Codex, LimitState::Normal, false),
            (AgentKind::Claude, LimitState::Normal, false)
        ]
    );
    let week = h.limits_of(AgentKind::Claude);
    assert_eq!(
        (
            week.windows[0].window.clone(),
            week.windows[0].used,
            week.windows[0].age_ms
        ),
        (LimitWindow::Week, Some(0.08), 0)
    );
}

#[tokio::test]
async fn the_warning_threshold_should_warn_and_hold_nothing() {
    let h = harness().await;

    codex(&h, 80);

    assert_eq!(
        (h.announced(), h.manager.is_limit_held(AgentKind::Codex)),
        (vec![(AgentKind::Codex, LimitState::Warning, false)], false)
    );
}

#[tokio::test]
async fn the_pause_threshold_should_hold_only_that_agents_queue() {
    let h = harness().await;

    codex(&h, 95);

    assert_eq!(
        (
            h.announced(),
            h.manager.is_limit_held(AgentKind::Codex),
            h.manager.is_limit_held(AgentKind::Claude),
            h.limits_of(AgentKind::Codex).resume_at
        ),
        (
            vec![(AgentKind::Codex, LimitState::Paused, true)],
            true,
            false,
            Some(CODEX_RESET * 1000 + 60_000)
        )
    );
}

#[tokio::test]
async fn a_hold_should_carry_its_end_and_be_handed_on_when_set_and_when_lifted() {
    let h = harness().await;
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    h.limits.on_hold_announced(Arc::new(move |agent, told| {
        sink.lock().unwrap().push((agent, told));
    }));

    codex(&h, 95);
    let held_until = h.manager.limit_resume_at(AgentKind::Codex);
    wait_heard(&heard, 1).await;
    h.clock.set(CODEX_RESET * 1000 + 60_000);
    h.limits.tick();
    wait_heard(&heard, 2).await;

    assert_eq!(held_until, Some(CODEX_RESET * 1000 + 60_000));
    assert_eq!(h.manager.limit_resume_at(AgentKind::Codex), None);
    // No session has anything going on here: nobody was told, all is left to the hook.
    assert_eq!(
        *heard.lock().unwrap(),
        [
            (AgentKind::Codex, Vec::new()),
            (AgentKind::Codex, Vec::new())
        ]
    );
}

async fn wait_heard(heard: &Mutex<Vec<(AgentKind, Vec<SessionId>)>>, count: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while heard.lock().unwrap().len() < count {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hook was not called"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_refusal_of_claude_should_hold_whatever_the_share() {
    let h = harness().await;

    claude(&h, 0.5, "rejected");

    assert!(h.manager.is_limit_held(AgentKind::Claude));
    assert!(h.limits_of(AgentKind::Claude).rejection.is_some());
}

#[tokio::test]
async fn the_hold_should_end_by_itself_after_the_reset() {
    let h = harness().await;
    codex(&h, 99);

    h.clock.set(CODEX_RESET * 1000 + 59_000);
    h.limits.tick();
    let within_margin = h.manager.is_limit_held(AgentKind::Codex);
    h.clock.set(CODEX_RESET * 1000 + 60_000);
    h.limits.tick();

    assert_eq!(
        (within_margin, h.manager.is_limit_held(AgentKind::Codex)),
        (true, false)
    );
    assert_eq!(
        h.announced().last(),
        Some(&(AgentKind::Codex, LimitState::Normal, false))
    );
}

#[tokio::test]
async fn a_clock_set_back_should_keep_the_hold_and_a_jump_past_the_reset_should_end_it() {
    let h = harness().await;
    codex(&h, 99);

    h.clock.set(BEFORE - 86_400_000);
    h.limits.tick();
    let after_going_back = h.manager.is_limit_held(AgentKind::Codex);
    // The computer slept through the reset.
    h.clock.set(CODEX_RESET * 1000 + 3_600_000);
    h.limits.tick();

    assert_eq!(
        (after_going_back, h.manager.is_limit_held(AgentKind::Codex)),
        (true, false)
    );
}

#[tokio::test]
async fn fresh_data_below_the_threshold_should_end_the_hold_at_once() {
    let h = harness().await;
    codex(&h, 97);
    let held = h.manager.is_limit_held(AgentKind::Codex);

    h.clock.set(BEFORE + 1000);
    codex(&h, 12);

    assert_eq!(
        (held, h.manager.is_limit_held(AgentKind::Codex)),
        (true, false)
    );
}

#[tokio::test]
async fn data_from_before_the_reset_should_not_count_as_used_up() {
    let h = harness().await;
    // Stamped long before the reset, read long after it.
    codex(&h, 100);
    h.clock.set(CODEX_RESET * 1000 + 86_400_000);
    h.limits.tick();

    let limits = h.limits_of(AgentKind::Codex);
    let five_hour = limits
        .windows
        .iter()
        .find(|w| w.window == LimitWindow::FiveHour)
        .unwrap();
    assert_eq!(
        (
            limits.state,
            limits.queue_held,
            five_hour.current,
            five_hour.state,
            five_hour.age_ms
        ),
        (
            LimitState::Normal,
            false,
            false,
            LimitState::Normal,
            CODEX_RESET * 1000 + 86_400_000 - BEFORE
        )
    );
}

#[tokio::test]
async fn with_the_queue_pause_off_the_state_should_show_but_nothing_be_held() {
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let h = harness_on(
        store,
        LimitsConfig {
            pause_queue: false,
            ..LimitsConfig::default()
        },
        BEFORE,
    )
    .await;

    codex(&h, 99);

    assert_eq!(
        h.announced(),
        [(AgentKind::Codex, LimitState::Paused, false)]
    );
    assert!(!h.manager.is_limit_held(AgentKind::Codex));
}

#[tokio::test]
async fn custom_thresholds_should_decide() {
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let h = harness_on(
        store,
        LimitsConfig {
            warn_percent: 30,
            pause_percent: 40,
            pause_queue: true,
        },
        BEFORE,
    )
    .await;

    codex(&h, 38);

    assert_eq!(
        h.announced(),
        [(AgentKind::Codex, LimitState::Warning, false)]
    );
}

#[tokio::test]
async fn a_pause_should_hold_again_after_an_engine_restart_and_end_on_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let h = harness_on(Store::open(&path).unwrap(), LimitsConfig::default(), BEFORE).await;
        codex(&h, 96);
        claude(&h, 0.2, "allowed");
        h.stored(2).await;
        h.manager.shutdown().await;
    }

    let h = harness_on(
        Store::open(&path).unwrap(),
        LimitsConfig::default(),
        BEFORE + 60_000,
    )
    .await;
    let after_restart = (
        h.manager.is_limit_held(AgentKind::Codex),
        h.manager.is_limit_held(AgentKind::Claude),
        h.announced(),
    );
    h.clock.set(CODEX_RESET * 1000 + 60_000);
    h.limits.tick();

    assert_eq!(
        after_restart,
        (
            true,
            false,
            vec![(AgentKind::Codex, LimitState::Paused, true)]
        )
    );
    assert!(!h.manager.is_limit_held(AgentKind::Codex));
}

#[tokio::test]
async fn the_last_value_of_each_window_should_be_stored() {
    let h = harness().await;
    codex(&h, 40);
    h.stored(1).await;

    h.clock.set(BEFORE + 5000);
    codex(&h, 41);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let stored = h.stored(1).await;
        let used = stored[0]
            .window(&LimitWindow::FiveHour)
            .and_then(|limit| limit.used);
        if used == Some(0.41) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{used:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn the_next_decision_should_be_due_at_the_earliest_reset() {
    let h = harness().await;
    codex(&h, 99);

    let next = h.limits.next_change(BEFORE);

    assert_eq!(next, Some(CODEX_RESET * 1000));
}
