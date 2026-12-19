//! The scheduler on a made-up clock with a launcher that only records what it was asked.

use navak_core::model::{AgentKind, QueueItem};
use navak_store::Db;

use super::*;

type Wall = navak_schedule::Timestamp;

fn at(text: &str) -> Wall {
    text.parse().unwrap()
}

/// A clock the test moves by hand.
struct FakeClock {
    now: Mutex<(Wall, Duration)>,
}

impl FakeClock {
    fn new(wall: &str) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new((at(wall), Duration::ZERO)),
        })
    }

    /// Both clocks move forward to `wall`, as when the computer is awake.
    fn go(&self, wall: &str) {
        let mut now = self.now.lock().unwrap();
        let to = at(wall);
        let step = to.as_millisecond() - now.0.as_millisecond();
        now.1 += Duration::from_millis(u64::try_from(step.max(0)).unwrap());
        now.0 = to;
    }

    /// The wall clock jumps to `wall` while the monotonic one moves by `mono`: sleep,
    /// or a clock set by hand.
    fn jump(&self, wall: &str, mono: Duration) {
        let mut now = self.now.lock().unwrap();
        now.0 = at(wall);
        now.1 += mono;
    }
}

impl Clock for FakeClock {
    fn wall(&self) -> Wall {
        self.now.lock().unwrap().0
    }

    fn monotonic(&self) -> Duration {
        self.now.lock().unwrap().1
    }
}

/// Records every call; sessions are named `s1`, `s2`, …
#[derive(Clone, Default)]
struct FakeLauncher {
    log: Arc<Mutex<Vec<String>>>,
    /// What the store says of each message by id; a message not here is being answered.
    messages: Arc<Mutex<HashMap<i64, MessageState>>>,
    fail_create: bool,
    /// Custom providers are not connected.
    providers_down: bool,
    /// `send` waits for this before it returns, once the message is noted.
    send_gate: Option<Arc<tokio::sync::Notify>>,
    /// Signal when the first send begins, then hold just that send for an owner edit.
    first_send: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

impl FakeLauncher {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// The store now holds `message` as `state`.
    fn set_message(&self, message: i64, state: MessageState) {
        self.messages.lock().unwrap().insert(message, state);
    }
}

impl Launcher for FakeLauncher {
    async fn provider_ready(&self, task: &ScheduledTask) -> bool {
        !(self.providers_down && task.provider.is_some())
    }

    async fn create(&self, task: &ScheduledTask) -> Result<SessionId, RpcError> {
        if self.fail_create {
            return Err(RpcError::bad_request("the task's folder does not exist"));
        }
        let mut log = self.log.lock().unwrap();
        log.push(format!("create {}", task.id));
        let n = log.iter().filter(|l| l.starts_with("create")).count();
        Ok(SessionId(format!("s{n}")))
    }

    /// Messages are numbered 1, 2, … in the order they are sent.
    async fn send(
        &self,
        session: &SessionId,
        _prompt: &str,
        _run_id: i64,
    ) -> Result<QueueItemId, RpcError> {
        let n = {
            let mut log = self.log.lock().unwrap();
            log.push(format!("send {session}"));
            log.iter().filter(|l| l.starts_with("send")).count()
        };
        if n == 1
            && let Some((entered, release)) = &self.first_send
        {
            entered.notify_one();
            release.notified().await;
        }
        if let Some(gate) = &self.send_gate {
            gate.notified().await;
        }
        Ok(QueueItemId(i64::try_from(n).unwrap()))
    }

    async fn message_state(
        &self,
        _session: &SessionId,
        message: QueueItemId,
    ) -> Option<MessageState> {
        Some(
            self.messages
                .lock()
                .unwrap()
                .get(&message.0)
                .copied()
                .unwrap_or(MessageState::Open(QueueStatus::Sending)),
        )
    }

    async fn stop(&self, session: &SessionId, message: QueueItemId) {
        self.log
            .lock()
            .unwrap()
            .push(format!("stop {session} {}", message.0));
    }
}

struct Harness {
    scheduler: Scheduler<FakeLauncher>,
    clock: Arc<FakeClock>,
    launcher: FakeLauncher,
    events: Arc<Mutex<Vec<Event>>>,
    store: Store,
    dir: tempfile::TempDir,
}

fn scheduler_on(
    store: &Store,
    clock: &Arc<FakeClock>,
    launcher: &FakeLauncher,
    events: &Arc<Mutex<Vec<Event>>>,
    settings: ScheduleSettings,
) -> Scheduler<FakeLauncher> {
    let sink = Arc::clone(events);
    Scheduler::new(
        store.clone(),
        launcher.clone(),
        Arc::clone(clock) as Arc<dyn Clock>,
        Arc::new(move |event| sink.lock().unwrap().push(event)),
        settings,
    )
}

fn harness_with(wall: &str, settings: ScheduleSettings, launcher: FakeLauncher) -> Harness {
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let clock = FakeClock::new(wall);
    let events = Arc::new(Mutex::new(Vec::new()));
    let scheduler = scheduler_on(&store, &clock, &launcher, &events, settings);
    Harness {
        scheduler,
        clock,
        launcher,
        events,
        store,
        dir: tempfile::tempdir().unwrap(),
    }
}

fn harness(wall: &str) -> Harness {
    harness_with(
        wall,
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
        FakeLauncher::default(),
    )
}

fn draft(h: &Harness, cron: &str, zone: &str) -> TaskDraft {
    draft_in(h.dir.path(), cron, zone)
}

fn draft_in(folder: &Path, cron: &str, zone: &str) -> TaskDraft {
    TaskDraft {
        provider: None,
        id: None,
        name: "report".to_owned(),
        description: None,
        prompt: "write the report".to_owned(),
        cron: Some(cron.to_owned()),
        time_zone: zone.to_owned(),
        cwd: Some(folder.display().to_string()),
        agent: AgentKind::Claude,
        model: None,
        permission_mode: None,
        enabled: true,
        max_run_secs: None,
        max_turns: None,
        catch_up_days: None,
    }
}

async fn add(h: &Harness, draft: TaskDraft) -> i64 {
    h.scheduler.save(draft).await.unwrap().task.id
}

async fn tick_at(h: &Harness, wall: &str) {
    h.clock.go(wall);
    h.scheduler.tick().await;
}

/// Runs of the task, oldest first: start time in UTC, status, reason, start times stood for.
async fn runs(h: &Harness, task: i64) -> Vec<(String, RunStatus, RunReason, u32)> {
    let mut page = h
        .scheduler
        .runs(ScheduleRunsQuery {
            task_id: Some(task),
            before: None,
            limit: Some(200),
        })
        .await
        .unwrap()
        .runs;
    page.reverse();
    page.into_iter()
        .map(|r| {
            (
                Wall::from_millisecond(r.slot).unwrap().to_string(),
                r.status,
                r.reason,
                r.slot_count,
            )
        })
        .collect()
}

/// The end of the turn of session `sN`'s message, which is message `N`: every run here
/// creates one session and sends one message.
fn turn_end(session: &str, outcome: TurnOutcome) -> ManagerEvent {
    let n = session.trim_start_matches('s').parse().unwrap();
    queue_changed(session, n, QueueStatus::Done, Some(outcome))
}

fn queue_changed(
    session: &str,
    item: i64,
    status: QueueStatus,
    outcome: Option<TurnOutcome>,
) -> ManagerEvent {
    ManagerEvent::QueueChanged {
        answer_starts: false,
        session_id: SessionId(session.to_owned()),
        item: QueueItem {
            id: QueueItemId(item),
            session_id: SessionId(session.to_owned()),
            position: 0,
            text: String::new(),
            status,
            created_at: 0,
            attachments: Vec::new(),
            delivery: DeliveryMode::AfterTurn,
            delivered_at: None,
            taken_at: None,
        },
        outcome,
    }
}

fn tool_result(session: &str, parent: Option<&str>) -> ManagerEvent {
    ManagerEvent::Agent {
        session_id: SessionId(session.to_owned()),
        event: AgentEvent::ToolResult {
            tool_use_id: "t".to_owned(),
            content: String::new(),
            is_error: false,
            parent_tool_use_id: parent.map(str::to_owned),
            id: None,
            truncated: None,
            images: Vec::new(),
            tasks: None,
            tool_kind: None,
        },
    }
}

const RUNNING: RunStatus = RunStatus::Running;

#[tokio::test]
async fn a_task_should_start_once_at_its_time_and_end_when_its_turn_ends() {
    // Monday 08:00 in Yerevan (UTC+4).
    let h = harness("2026-12-07T04:00:00Z");
    let id = add(&h, draft(&h, "0 9 * * *", "Asia/Yerevan")).await;

    tick_at(&h, "2026-12-07T04:59:30Z").await;
    let before = runs(&h, id).await;
    tick_at(&h, "2026-12-07T05:00:20Z").await;
    tick_at(&h, "2026-12-07T05:00:50Z").await;
    let started = runs(&h, id).await;
    h.scheduler
        .on_event(&turn_end("s1", TurnOutcome::Completed))
        .await;

    assert!(before.is_empty());
    assert_eq!(
        started,
        vec![(
            "2026-12-07T05:00:00Z".to_owned(),
            RUNNING,
            RunReason::OnTime,
            1
        )]
    );
    assert_eq!(h.launcher.log(), ["create 1", "send s1"]);
    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T05:00:00Z".to_owned(),
            RunStatus::Done,
            RunReason::OnTime,
            1
        )]
    );
    let names: Vec<_> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.name().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "schedule.changed",
            "schedule.run",
            "schedule.run",
            "schedule.run"
        ]
    );
}

#[tokio::test]
async fn a_run_should_carry_the_next_start_and_the_task_view_its_last_run() {
    // Monday 08:00 in Yerevan (UTC+4).
    let h = harness("2026-12-07T04:00:00Z");
    let id = add(&h, draft(&h, "0 9 * * *", "Asia/Yerevan")).await;
    let before = h.scheduler.list().await.unwrap().tasks;

    tick_at(&h, "2026-12-07T05:00:20Z").await;
    h.scheduler
        .on_event(&turn_end("s1", TurnOutcome::Completed))
        .await;
    let next_starts: Vec<_> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::ScheduleRun { next_run_at, .. } => Some(*next_run_at),
            _ => None,
        })
        .collect();
    let listed = h.scheduler.list().await.unwrap().tasks;
    let detail = h.scheduler.get(id).await.unwrap();
    let switched = h.scheduler.set_enabled(id, false).await.unwrap();

    let tomorrow = Some(at("2026-12-08T05:00:00Z").as_millisecond());
    assert_eq!(before[0].last_run, None);
    assert!(!next_starts.is_empty());
    assert!(
        next_starts.iter().all(|at| *at == tomorrow),
        "{next_starts:?}"
    );
    let last = listed[0].last_run.as_ref().unwrap();
    assert_eq!((last.task_id, last.status), (id, RunStatus::Done));
    assert_eq!(detail.task.last_run.as_ref(), Some(last));
    assert_eq!(switched.last_run.as_ref(), Some(last));
    assert_eq!(switched.next_run_at, None);
}

#[tokio::test]
async fn days_missed_while_off_should_catch_up_once_and_record_the_rest_as_skipped() {
    let h = harness("2026-12-07T04:00:00Z");
    let id = add(&h, draft(&h, "0 9 * * *", "Asia/Yerevan")).await;

    // The engine was off from Monday 08:00 to Thursday 12:00.
    tick_at(&h, "2026-12-10T08:00:00Z").await;
    tick_at(&h, "2026-12-10T08:00:30Z").await;

    assert_eq!(
        runs(&h, id).await,
        vec![
            (
                "2026-12-07T05:00:00Z".to_owned(),
                RunStatus::Skipped,
                RunReason::Missed,
                3
            ),
            (
                "2026-12-10T05:00:00Z".to_owned(),
                RUNNING,
                RunReason::CatchUp,
                1
            ),
        ]
    );
    assert_eq!(h.launcher.log(), ["create 1", "send s1"]);
}

#[tokio::test]
async fn a_start_older_than_the_catch_up_window_should_be_skipped_without_a_run() {
    let h = harness("2026-12-07T04:00:00Z");
    let mut weekly = draft(&h, "0 9 * * 1", "Asia/Yerevan");
    weekly.catch_up_days = Some(1);
    let id = add(&h, weekly).await;

    // Off from Monday 7th 08:00 to Wednesday 16th 08:00: Monday 14th is two days old.
    tick_at(&h, "2026-12-16T04:00:00Z").await;

    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T05:00:00Z".to_owned(),
            RunStatus::Skipped,
            RunReason::OutsideCatchUpWindow,
            2
        ),]
    );
    assert!(h.launcher.log().is_empty());
}

#[tokio::test]
async fn a_wake_and_a_clock_set_back_should_be_noticed_and_never_start_a_time_twice() {
    let h = harness("2026-12-07T04:00:00Z");
    let (restart, mut observed) = tokio::sync::mpsc::unbounded_channel();
    let restart_poll = || {
        let _ = restart.send(());
    };
    let id = add(&h, draft(&h, "0 9 * * *", "Asia/Yerevan")).await;
    h.scheduler.tick().await;

    // Asleep from 08:00 to 13:00: the monotonic clock moved half a minute.
    h.clock
        .jump("2026-12-07T09:00:00Z", Duration::from_secs(30));
    h.scheduler.tick_with_wake(false, &restart_poll).await;
    assert_eq!(observed.try_recv(), Ok(()));
    let woke = (h.scheduler.jumps(), runs(&h, id).await);
    // Then the clock is set back to 08:30 and runs to past 09:00 again.
    h.clock
        .jump("2026-12-07T04:30:00Z", Duration::from_secs(30));
    h.scheduler.tick_with_wake(false, &restart_poll).await;
    assert_eq!(observed.try_recv(), Ok(()));
    tick_at(&h, "2026-12-07T05:00:20Z").await;
    h.scheduler
        .on_event(&turn_end("s1", TurnOutcome::Completed))
        .await;
    tick_at(&h, "2026-12-07T05:00:50Z").await;

    assert_eq!(
        woke,
        (
            1,
            vec![(
                "2026-12-07T05:00:00Z".to_owned(),
                RUNNING,
                RunReason::CatchUp,
                1
            )]
        )
    );
    assert_eq!(h.scheduler.jumps(), 2);
    assert_eq!(h.launcher.log(), ["create 1", "send s1"]);
    assert_eq!(runs(&h, id).await.len(), 1);
}

#[tokio::test]
async fn two_installations_run_only_their_own_schedule_after_reopening() {
    let roots = tempfile::tempdir().unwrap();
    let desk = navak_core::paths::Paths::under(&roots.path().join("desk"));
    let laptop = navak_core::paths::Paths::under(&roots.path().join("laptop"));
    for home in [&desk, &laptop] {
        std::fs::create_dir_all(home.data_dir()).unwrap();
    }
    let desk_db = desk.data_dir().join("navak.db");
    let laptop_db = laptop.data_dir().join("navak.db");
    let copied_db = laptop.data_dir().join("restored.db");
    let clock = FakeClock::new("2026-12-07T00:00:00Z");
    let now = clock.wall().as_millisecond();
    let mut draft = draft_in(roots.path(), "0 1 * * *", "UTC");
    let (id, original) = {
        let mut db = Db::open(&desk_db).unwrap();
        let task = db.save_schedule_task(&draft, None, now).unwrap();
        // A copied database may still contain the source installation's active run.
        db.claim_schedule_run(task.id, now - 1, RunReason::Manual, now - 1, true)
            .unwrap()
            .unwrap();
        (task.id, db.schedule_identity(task.id).unwrap().unwrap())
    };
    draft.enabled = false;
    {
        let mut db = Db::open(&laptop_db).unwrap();
        let task = db.save_schedule_task(&draft, None, now).unwrap();
        let identity = db.schedule_identity(task.id).unwrap().unwrap();
        assert_eq!(id, task.id);
        assert_ne!(identity.id, original.id);
        assert_ne!(identity.owner, original.owner);
        assert_eq!(&identity.owner, db.installation_id());
    }
    // A closed, synthetic database restore. The destination keeps its installation marker.
    std::fs::copy(&desk_db, &copied_db).unwrap();
    let launch = |path: &Path, launcher: &FakeLauncher| {
        let store = Store::spawn(Db::open(path).unwrap()).unwrap();
        scheduler_on(
            &store,
            &clock,
            launcher,
            &Arc::default(),
            ScheduleSettings {
                enabled: true,
                ..Default::default()
            },
        )
    };
    clock.go("2026-12-07T01:00:10Z");
    let owner = FakeLauncher::default();
    let scheduler = launch(&desk_db, &owner);
    scheduler.recover().await;
    scheduler.tick().await;
    assert_eq!(owner.log(), ["create 1", "send s1"]);
    assert!(scheduler.list().await.unwrap().tasks[0].running);
    assert!(scheduler.get(id).await.unwrap().task.running);
    let other = FakeLauncher::default();
    for _ in 0..2 {
        let foreign = launch(&copied_db, &other);
        foreign.recover().await;
        foreign.tick().await;
        assert_eq!(
            foreign.run_now(id).await.unwrap_err().code,
            ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into())
        );
        assert_eq!(
            foreign.delete(id).await.unwrap_err().code,
            ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into())
        );
        let list = foreign.list().await.unwrap();
        let detail = foreign.get(id).await.unwrap();
        assert!(!list.tasks[0].running);
        assert!(!detail.task.running);
        assert_eq!(detail.runs.len(), 1);
        assert_eq!(detail.runs[0].status, RunStatus::Running);
        assert_eq!(list.tasks[0].last_run.as_ref(), detail.runs.first());
        assert_eq!(detail.task.last_run.as_ref(), detail.runs.first());
        let db = Db::open(&copied_db).unwrap();
        assert_eq!(db.schedule_identity(id).unwrap(), Some(original.clone()));
        let retained = db.latest_schedule_run(id).unwrap().unwrap();
        assert_eq!(
            (retained.slot, retained.status),
            (now - 1, RunStatus::Running)
        );
        assert_eq!(db.schedule_cursors().unwrap(), [(id, now)]);
    }
    assert!(other.log().is_empty());
    let local = launch(&laptop_db, &other);
    local.tick().await;
    assert!(other.log().is_empty());
    assert_eq!(local.run_now(id).await.unwrap().reason, RunReason::Manual);
    assert_eq!(other.log(), ["create 1", "send s1"]);
}

#[tokio::test]
async fn a_wake_respects_tasks_disabled_or_reenabled_while_its_first_prompt_starts() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
        FakeLauncher {
            first_send: Some((Arc::clone(&entered), Arc::clone(&release))),
            ..FakeLauncher::default()
        },
    );
    let first = add(&h, draft(&h, "0 1 * * *", "UTC")).await;
    let disabled = add(&h, draft(&h, "0 1 * * *", "UTC")).await;
    let reset = add(&h, draft(&h, "0 2 * * *", "UTC")).await;
    h.clock.jump("2026-12-07T01:05:00Z", Duration::from_secs(1));
    let owner = async {
        entered.notified().await;
        h.scheduler.set_enabled(disabled, false).await.unwrap();
        h.scheduler.set_enabled(reset, false).await.unwrap();
        h.clock.go("2026-12-07T03:05:00Z");
        h.scheduler.set_enabled(reset, true).await.unwrap();
        release.notify_one();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(h.scheduler.tick_with_wake(true, &|| {}), owner);
    })
    .await
    .unwrap();
    assert_eq!(
        h.launcher.log(),
        [format!("create {first}"), "send s1".into()]
    );
    assert!(runs(&h, disabled).await.is_empty());
    tick_at(&h, "2026-12-07T03:06:00Z").await;
    assert!(
        runs(&h, reset).await.is_empty(),
        "the 02:00 slot passed while disabled"
    );
    assert_eq!(
        h.scheduler.run_now(disabled).await.unwrap().reason,
        RunReason::Manual
    );
}

#[tokio::test]
async fn a_start_while_the_previous_run_goes_should_be_overlapped_not_started() {
    let h = harness("2026-12-07T00:00:00Z");
    let id = add(&h, draft(&h, "*/10 * * * *", "UTC")).await;

    tick_at(&h, "2026-12-07T00:10:10Z").await;
    tick_at(&h, "2026-12-07T00:20:10Z").await;
    h.scheduler
        .on_event(&turn_end("s1", TurnOutcome::Completed))
        .await;
    tick_at(&h, "2026-12-07T00:30:10Z").await;

    assert_eq!(
        runs(&h, id).await,
        vec![
            (
                "2026-12-07T00:10:00Z".to_owned(),
                RunStatus::Done,
                RunReason::OnTime,
                1
            ),
            (
                "2026-12-07T00:20:00Z".to_owned(),
                RunStatus::Overlapped,
                RunReason::PreviousRunActive,
                1
            ),
            (
                "2026-12-07T00:30:00Z".to_owned(),
                RUNNING,
                RunReason::OnTime,
                1
            ),
        ]
    );
    assert_eq!(
        h.launcher.log(),
        ["create 1", "send s1", "create 1", "send s2"]
    );
}

/// Ticks every quarter of an hour from `from` to `to` (UTC), ending each run as soon as
/// it is seen so overlap cannot hide a second start.
async fn walk(h: &Harness, from: &str, to: &str) {
    let mut t = at(from);
    let end = at(to);
    let mut ended = 0;
    while t <= end {
        tick_at(h, &t.to_string()).await;
        let created = h
            .launcher
            .log()
            .iter()
            .filter(|l| l.starts_with("create"))
            .count();
        while ended < created {
            ended += 1;
            h.scheduler
                .on_event(&turn_end(&format!("s{ended}"), TurnOutcome::Completed))
                .await;
        }
        t = t.checked_add(SignedDuration::from_mins(15)).unwrap();
    }
}

#[tokio::test]
async fn a_fixed_time_in_a_daylight_saving_gap_or_repeat_should_run_exactly_once() {
    let h = harness("2026-03-28T12:00:00Z");
    let id = add(&h, draft(&h, "30 1 * * *", "Europe/London")).await;

    // 01:30 does not exist on 29 March in London: it runs at 02:00 BST, 01:00 UTC.
    walk(&h, "2026-03-28T23:00:00Z", "2026-03-29T03:00:00Z").await;
    let spring = runs(&h, id).await;
    // 01:30 happens twice on 25 October: it runs on the first pass, 00:30 UTC.
    // Switched off over the summer, on again the evening before.
    h.scheduler.set_enabled(id, false).await.unwrap();
    h.clock.go("2026-10-24T22:00:00Z");
    h.scheduler.set_enabled(id, true).await.unwrap();
    walk(&h, "2026-10-24T23:00:00Z", "2026-10-25T03:00:00Z").await;
    let autumn = runs(&h, id).await;

    assert_eq!(
        spring,
        vec![(
            "2026-03-29T01:00:00Z".to_owned(),
            RunStatus::Done,
            RunReason::OnTime,
            1
        )]
    );
    assert_eq!(
        autumn[1..],
        [(
            "2026-10-25T00:30:00Z".to_owned(),
            RunStatus::Done,
            RunReason::OnTime,
            1
        )]
    );
}

#[tokio::test]
async fn a_start_claimed_before_a_restart_should_end_interrupted_and_never_start() {
    let h = harness("2026-12-07T04:00:00Z");
    let id = add(&h, draft(&h, "0 9 * * *", "Asia/Yerevan")).await;
    // The previous engine wrote the claim and stopped before creating the session.
    let slot = at("2026-12-07T05:00:00Z").as_millisecond();
    h.store
        .call(move |db| db.claim_schedule_run(id, slot, RunReason::OnTime, slot + 5000, false))
        .await
        .unwrap()
        .unwrap();

    h.clock.go("2026-12-07T05:00:20Z");
    let launcher = FakeLauncher::default();
    let restarted = scheduler_on(
        &h.store,
        &h.clock,
        &launcher,
        &h.events,
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
    );
    restarted.recover().await;
    restarted.tick().await;
    restarted.tick().await;

    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T05:00:00Z".to_owned(),
            RunStatus::Interrupted,
            RunReason::EngineStopped,
            1
        )]
    );
    assert!(launcher.log().is_empty());
}

#[tokio::test]
async fn a_run_over_its_time_budget_should_be_stopped() {
    let h = harness("2026-12-07T00:00:00Z");
    let mut task = draft(&h, "0 1 * * *", "UTC");
    task.max_run_secs = Some(60);
    let id = add(&h, task).await;

    tick_at(&h, "2026-12-07T01:00:10Z").await;
    tick_at(&h, "2026-12-07T01:00:40Z").await;
    let within = runs(&h, id).await;
    tick_at(&h, "2026-12-07T01:01:20Z").await;
    // The turn's late end changes nothing.
    h.scheduler
        .on_event(&turn_end("s1", TurnOutcome::Interrupted))
        .await;

    assert_eq!(within[0].1, RUNNING);
    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T01:00:00Z".to_owned(),
            RunStatus::Interrupted,
            RunReason::TimeBudget,
            1
        )]
    );
    assert_eq!(h.launcher.log(), ["create 1", "send s1", "stop s1 1"]);
}

#[tokio::test]
async fn a_run_over_its_limit_share_should_be_stopped() {
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: Some(5),
        },
        FakeLauncher::default(),
    );
    let share = Arc::new(Mutex::new(0.40_f64));
    let read = Arc::clone(&share);
    h.scheduler
        .set_limit_reader(Arc::new(move |_| Some(*read.lock().unwrap())));
    let id = add(&h, draft(&h, "0 1 * * *", "UTC")).await;

    tick_at(&h, "2026-12-07T01:00:10Z").await;
    *share.lock().unwrap() = 0.43;
    tick_at(&h, "2026-12-07T01:00:40Z").await;
    let within = runs(&h, id).await;
    *share.lock().unwrap() = 0.46;
    tick_at(&h, "2026-12-07T01:01:10Z").await;

    assert_eq!(within[0].1, RUNNING);
    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T01:00:00Z".to_owned(),
            RunStatus::Interrupted,
            RunReason::LimitBudget,
            1
        )]
    );
    assert_eq!(h.launcher.log(), ["create 1", "send s1", "stop s1 1"]);
}

#[tokio::test]
async fn a_custom_provider_run_ignores_the_subscription_budget_of_its_cli() {
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: Some(5),
        },
        FakeLauncher::default(),
    );
    let share = Arc::new(Mutex::new(0.40_f64));
    let read = Arc::clone(&share);
    h.scheduler
        .set_limit_reader(Arc::new(move |_| Some(*read.lock().unwrap())));
    let custom = add(
        &h,
        TaskDraft {
            provider: Some(navak_core::provider::ProviderId::parse("p-work").unwrap()),
            ..draft(&h, "0 1 * * *", "UTC")
        },
    )
    .await;
    let subscription = add(&h, draft(&h, "0 1 * * *", "UTC")).await;

    tick_at(&h, "2026-12-07T01:00:10Z").await;
    *share.lock().unwrap() = 0.46;
    tick_at(&h, "2026-12-07T01:01:10Z").await;

    assert_eq!(runs(&h, custom).await[0].1, RUNNING);
    assert_eq!(runs(&h, subscription).await[0].2, RunReason::LimitBudget);
}

#[tokio::test]
async fn a_wake_from_sleep_should_tick_at_once_and_catch_up_once() {
    let h = harness("2026-12-07T00:00:00Z");
    let id = add(&h, draft(&h, "0 1 * * *", "UTC")).await;
    let (notified, mut wakes) = tokio::sync::mpsc::unbounded_channel();
    let ticking = tokio::spawn(h.scheduler.clone().run_forever(move || {
        let _ = notified.send(());
    }));
    // The interval's first tick comes at once and records where the clocks stood.
    let first = tokio::time::timeout(Duration::from_secs(5), async {
        while h.scheduler.state().last_tick.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    // Asleep for hours: the wall clock jumps, the monotonic one barely moves, and no
    // regular tick is due for another half minute.
    h.clock.jump("2026-12-07T03:00:00Z", Duration::from_secs(1));
    h.scheduler.wake_handle().notify_one();
    let woke = tokio::time::timeout(Duration::from_secs(5), async {
        while runs(&h, id).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let after_wake = runs(&h, id).await;
    ticking.abort();

    assert!(first.is_ok() && woke.is_ok());

    assert_eq!(h.scheduler.jumps(), 1);
    assert_eq!(wakes.try_recv(), Ok(()));
    assert!(wakes.try_recv().is_err());
    assert_eq!(
        after_wake,
        vec![(
            "2026-12-07T01:00:00Z".to_owned(),
            RUNNING,
            RunReason::CatchUp,
            1
        )]
    );
}

#[tokio::test]
async fn a_run_over_its_turn_budget_should_be_stopped_and_sub_agent_tools_should_not_count() {
    let h = harness("2026-12-07T00:00:00Z");
    let mut task = draft(&h, "0 1 * * *", "UTC");
    task.max_turns = Some(2);
    let id = add(&h, task).await;
    tick_at(&h, "2026-12-07T01:00:10Z").await;

    h.scheduler.on_event(&tool_result("s1", None)).await;
    h.scheduler
        .on_event(&tool_result("s1", Some("agent")))
        .await;
    let after_one = runs(&h, id).await;
    h.scheduler.on_event(&tool_result("s1", None)).await;

    assert_eq!(after_one[0].1, RUNNING);
    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T01:00:00Z".to_owned(),
            RunStatus::Interrupted,
            RunReason::TurnBudget,
            1
        )]
    );
    assert_eq!(h.launcher.log(), ["create 1", "send s1", "stop s1 1"]);
}

#[tokio::test]
async fn a_failed_start_should_be_recorded_and_not_retried() {
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
        FakeLauncher {
            fail_create: true,
            ..FakeLauncher::default()
        },
    );
    let id = add(&h, draft(&h, "0 1 * * *", "UTC")).await;

    tick_at(&h, "2026-12-07T01:00:10Z").await;
    tick_at(&h, "2026-12-07T01:00:40Z").await;

    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T01:00:00Z".to_owned(),
            RunStatus::Failed,
            RunReason::StartFailed,
            1
        )]
    );
}

#[tokio::test]
async fn a_run_whose_provider_is_not_connected_should_be_skipped_and_never_start() {
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
        FakeLauncher {
            providers_down: true,
            ..FakeLauncher::default()
        },
    );
    let id = add(
        &h,
        TaskDraft {
            provider: Some(navak_core::provider::ProviderId::parse("p-gone").unwrap()),
            ..draft(&h, "0 1 * * *", "UTC")
        },
    )
    .await;

    tick_at(&h, "2026-12-07T01:00:10Z").await;

    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T01:00:00Z".to_owned(),
            RunStatus::Skipped,
            RunReason::ProviderUnavailable,
            1
        )]
    );
    assert_eq!(h.launcher.log(), Vec::<String>::new());
}

#[tokio::test]
async fn with_the_scheduler_off_nothing_should_start_and_nothing_should_be_caught_up_later() {
    let off = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: false,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
        FakeLauncher::default(),
    );
    let id = add(&off, draft(&off, "0 1 * * *", "UTC")).await;
    tick_at(&off, "2026-12-07T01:00:10Z").await;
    tick_at(&off, "2026-12-07T02:00:00Z").await;

    // The engine starts again with the scheduler on.
    let launcher = FakeLauncher::default();
    let on = scheduler_on(
        &off.store,
        &off.clock,
        &launcher,
        &off.events,
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
    );
    off.clock.go("2026-12-07T02:00:30Z");
    on.tick().await;

    assert!(runs(&off, id).await.is_empty());
    assert!(off.launcher.log().is_empty() && launcher.log().is_empty());
}

#[tokio::test]
async fn run_now_should_start_a_switched_off_task_and_refuse_a_second_run_while_it_goes() {
    let h = harness("2026-12-07T00:00:00Z");
    let mut task = draft(&h, "0 1 * * *", "UTC");
    task.enabled = false;
    let id = add(&h, task).await;

    let run = h.scheduler.run_now(id).await.unwrap();
    h.clock.go("2026-12-07T00:00:05Z");
    let second = h.scheduler.run_now(id).await;

    assert_eq!(
        (run.status, run.reason, run.session_id),
        (RUNNING, RunReason::Manual, Some(SessionId("s1".to_owned())))
    );
    assert_eq!(second.unwrap_err().code, ErrorCode::Conflict);
}

#[tokio::test]
async fn save_should_refuse_a_bad_schedule_zone_or_folder() {
    let h = harness("2026-12-07T00:00:00Z");
    let mut bad_cron = draft(&h, "0 9 * *", "UTC");
    bad_cron.name = "x".to_owned();
    let bad_zone = draft(&h, "0 9 * * *", "Mars/Olympus");
    let mut relative = draft(&h, "0 9 * * *", "UTC");
    relative.cwd = Some("work".to_owned());

    for draft in [bad_cron, bad_zone, relative] {
        let err = h.scheduler.save(draft).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest, "{}", err.message);
    }
    assert!(h.scheduler.list().await.unwrap().tasks.is_empty());
}

#[tokio::test]
async fn import_should_show_desktop_tasks_and_create_them_switched_off_once() {
    let claude = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for (folder, text) in [
        (
            "daily",
            "---\nname: daily\ndescription: Collect\n---\n\nDo the thing.\n",
        ),
        ("loose", "Just a prompt."),
    ] {
        let dir = claude.path().join("scheduled-tasks").join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), text).unwrap();
    }
    let state = data
        .path()
        .join("claude-code-sessions")
        .join("acc")
        .join("org");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        state.join("scheduled-tasks.json"),
        r#"{"scheduledTasks":[{"id":"daily","cronExpression":"0 9 * * 1-5","cwd":"C:\\work","enabled":true}]}"#,
    )
    .unwrap();
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths {
                claude_dir: Some(claude.path().to_path_buf()),
                desktop_dirs: Some(vec![data.path().to_path_buf()]),
            },
            max_limit_percent: None,
        },
        FakeLauncher::default(),
    );

    let preview = h.scheduler.import_preview(Vec::new()).await.unwrap();
    let folders = ["daily", "gone", "daily", "gone"]
        .map(String::from)
        .to_vec();
    let selected = h.scheduler.import_preview(folders.clone()).await.unwrap();
    assert_eq!(selected.candidates.len(), 1);
    assert_eq!(selected.candidates[0].folder, "daily");
    assert!(h.scheduler.list().await.unwrap().tasks.is_empty());
    let first = h
        .scheduler
        .import(ImportSchedule { folders })
        .await
        .unwrap();
    let second = h.scheduler.import(ImportSchedule::default()).await.unwrap();

    let shown: Vec<_> = preview
        .candidates
        .iter()
        .map(|c| {
            (
                c.folder.as_str(),
                c.cron.as_deref(),
                c.enabled_in_desktop,
                c.needs_manual_setup,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("daily", Some("0 9 * * 1-5"), true, false),
            ("loose", None, false, true)
        ]
    );
    assert_eq!(preview.schedule_source, ImportScheduleSource::Undocumented);
    let [created] = first.created.as_slice() else {
        panic!("{first:?}")
    };
    assert_eq!(
        (
            created.task.enabled,
            created.task.cron.as_deref(),
            created.task.cwd.as_deref(),
            created.task.prompt.as_str()
        ),
        (
            false,
            Some("0 9 * * 1-5"),
            Some(r"C:\work"),
            "Do the thing."
        )
    );
    assert_eq!(first.not_found, ["gone"]);
    assert_eq!(second.already_imported, ["daily"]);
    assert_eq!(
        second.created.len(),
        1,
        "the loose task comes in on the second import"
    );
    assert!(h.launcher.log().is_empty());
}

// ----- run ends the event bus dropped -----

/// An event that means nothing to the runs.
fn noise() -> ManagerEvent {
    ManagerEvent::SessionDeleted(SessionId("other".to_owned()))
}

#[tokio::test]
async fn a_run_whose_end_the_bus_dropped_should_end_when_the_follower_lags() {
    let h = harness("2026-12-07T04:00:00Z");
    let id = add(&h, draft(&h, "0 * * * *", "Asia/Yerevan")).await;
    tick_at(&h, "2026-12-07T04:59:30Z").await;
    tick_at(&h, "2026-12-07T05:00:20Z").await;

    // The turn ended and the store has it; the follower fell behind and lost the event.
    h.launcher
        .set_message(1, MessageState::Closed(QueueStatus::Done));
    let (tx, rx) = broadcast::channel(2);
    tx.send(turn_end("s1", TurnOutcome::Completed)).unwrap();
    for _ in 0..10 {
        tx.send(noise()).unwrap();
    }
    drop(tx);
    h.scheduler.clone().follow(rx).await;
    tick_at(&h, "2026-12-07T06:00:20Z").await;

    assert_eq!(
        runs(&h, id).await,
        vec![
            (
                "2026-12-07T05:00:00Z".to_owned(),
                RunStatus::Done,
                RunReason::OnTime,
                1
            ),
            (
                "2026-12-07T06:00:00Z".to_owned(),
                RUNNING,
                RunReason::OnTime,
                1
            ),
        ]
    );
}

#[tokio::test]
async fn a_run_whose_message_was_answered_unheard_should_end_on_the_ticks() {
    let h = harness("2026-12-07T04:00:00Z");
    let id = add(&h, draft(&h, "0 9 * * *", "Asia/Yerevan")).await;
    tick_at(&h, "2026-12-07T04:59:30Z").await;
    tick_at(&h, "2026-12-07T05:00:20Z").await;

    // An open message keeps its run going; one the session failed or deleted ends it.
    h.launcher
        .set_message(1, MessageState::Open(QueueStatus::Sending));
    tick_at(&h, "2026-12-07T05:00:50Z").await;
    tick_at(&h, "2026-12-07T05:01:20Z").await;
    let open = runs(&h, id).await;
    h.launcher.set_message(1, MessageState::SessionFailed);
    tick_at(&h, "2026-12-07T05:01:50Z").await;
    // One look is not enough: the event that ends the run may still be on its way.
    let first_look = runs(&h, id).await;
    tick_at(&h, "2026-12-07T05:02:20Z").await;
    let run_now = h.scheduler.run_now(id).await.map(|run| run.status).ok();

    assert_eq!(open[0].1, RUNNING);
    assert_eq!(first_look[0].1, RUNNING);
    assert_eq!(
        runs(&h, id).await[0],
        (
            "2026-12-07T05:00:00Z".to_owned(),
            RunStatus::Failed,
            RunReason::TurnFailed,
            1
        )
    );
    assert_eq!(run_now, Some(RUNNING));
}

#[tokio::test]
async fn a_run_answered_unheard_should_end_as_answered_though_its_budget_ran_out_meanwhile() {
    let h = harness("2026-12-07T00:00:00Z");
    let mut task = draft(&h, "0 1 * * *", "UTC");
    task.max_run_secs = Some(60);
    let id = add(&h, task).await;
    tick_at(&h, "2026-12-07T01:00:10Z").await;

    // The turn ended and its event was lost; the second look comes after the budget.
    h.launcher
        .set_message(1, MessageState::Closed(QueueStatus::Done));
    tick_at(&h, "2026-12-07T01:00:40Z").await;
    tick_at(&h, "2026-12-07T01:01:20Z").await;

    assert_eq!(
        runs(&h, id).await,
        vec![(
            "2026-12-07T01:00:00Z".to_owned(),
            RunStatus::Done,
            RunReason::OnTime,
            1
        )]
    );
    // Whatever the session runs now is not the run's: nothing is stopped.
    assert_eq!(h.launcher.log(), ["create 1", "send s1"]);
}

// ----- what belongs to a run in its session -----

#[tokio::test]
async fn a_run_should_not_end_on_another_message_of_its_session() {
    let h = harness("2026-12-07T00:00:00Z");
    let id = add(&h, draft(&h, "0 1 * * *", "UTC")).await;
    tick_at(&h, "2026-12-07T01:00:10Z").await;

    // A person queues messages in the run's session: one is withdrawn, one answered.
    h.scheduler
        .on_event(&queue_changed("s1", 7, QueueStatus::Cancelled, None))
        .await;
    h.scheduler
        .on_event(&queue_changed(
            "s1",
            8,
            QueueStatus::Done,
            Some(TurnOutcome::Interrupted),
        ))
        .await;
    let after_others = runs(&h, id).await;
    h.scheduler
        .on_event(&turn_end("s1", TurnOutcome::Completed))
        .await;

    assert_eq!(after_others[0].1, RUNNING);
    assert_eq!(runs(&h, id).await[0].1, RunStatus::Done);
}

#[tokio::test]
async fn tool_results_of_another_message_should_not_count_for_the_run() {
    let h = harness("2026-12-07T00:00:00Z");
    let mut task = draft(&h, "0 1 * * *", "UTC");
    task.max_turns = Some(1);
    let id = add(&h, task).await;
    tick_at(&h, "2026-12-07T01:00:10Z").await;

    // The run's message waits behind a person's turn, whose tools run now.
    h.launcher
        .set_message(1, MessageState::Open(QueueStatus::Queued));
    h.scheduler.on_event(&tool_result("s1", None)).await;
    h.scheduler.on_event(&tool_result("s1", None)).await;
    let while_waiting = runs(&h, id).await;
    h.launcher
        .set_message(1, MessageState::Open(QueueStatus::Sending));
    h.scheduler.on_event(&tool_result("s1", None)).await;

    assert_eq!(while_waiting[0].1, RUNNING);
    assert_eq!(
        runs(&h, id).await[0],
        (
            "2026-12-07T01:00:00Z".to_owned(),
            RunStatus::Interrupted,
            RunReason::TurnBudget,
            1
        )
    );
    assert_eq!(h.launcher.log(), ["create 1", "send s1", "stop s1 1"]);
}

#[tokio::test]
async fn a_run_stopped_before_its_prompt_was_queued_should_withdraw_the_prompt() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
        FakeLauncher {
            send_gate: Some(Arc::clone(&gate)),
            ..FakeLauncher::default()
        },
    );
    let mut task = draft(&h, "0 1 * * *", "UTC");
    task.enabled = false;
    task.max_run_secs = Some(60);
    let id = add(&h, task).await;

    let scheduler = h.scheduler.clone();
    let started = tokio::spawn(async move { scheduler.run_now(id).await });
    while !h.launcher.log().iter().any(|line| line == "send s1") {
        tokio::task::yield_now().await;
    }
    // The budget runs out while the session is still taking the prompt.
    tick_at(&h, "2026-12-07T00:01:10Z").await;
    let while_sending = h.launcher.log();
    gate.notify_one();
    let run = started.await.unwrap().unwrap();

    // Nothing to stop until the prompt is known; then it is withdrawn.
    assert_eq!(while_sending, ["create 1", "send s1"]);
    assert_eq!(h.launcher.log(), ["create 1", "send s1", "stop s1 1"]);
    assert_eq!(
        (run.status, run.reason),
        (RunStatus::Interrupted, RunReason::TimeBudget)
    );
}

/// Two runs go over their budget on one tick. While the first is being ended, the second
/// one's prompt gets queued; the second must still have its prompt stopped, though the
/// budget check looked at it before the prompt was known.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_queued_while_its_run_was_being_stopped_should_be_stopped_too() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let h = harness_with(
        "2026-12-07T00:00:00Z",
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
        FakeLauncher {
            send_gate: Some(Arc::clone(&gate)),
            ..FakeLauncher::default()
        },
    );
    // The first run ended by the budget check lets both prompts be queued, then waits
    // (without returning to the check) until the other run has recorded its prompt.
    let first_ended: Arc<Mutex<Option<i64>>> = Arc::default();
    let other_queued = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let publish: Publish = {
        let (gate, first_ended, other_queued) = (
            Arc::clone(&gate),
            Arc::clone(&first_ended),
            Arc::clone(&other_queued),
        );
        Arc::new(move |event| {
            let Event::ScheduleRun { run, .. } = event else {
                return;
            };
            let ended = *first_ended.lock().unwrap();
            match (ended, run.status) {
                (None, RunStatus::Interrupted) => {
                    *first_ended.lock().unwrap() = Some(run.id);
                    gate.notify_one();
                    gate.notify_one();
                    let deadline = std::time::Instant::now() + Duration::from_secs(10);
                    while !other_queued.load(std::sync::atomic::Ordering::SeqCst)
                        && std::time::Instant::now() < deadline
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                (Some(first), RunStatus::Running)
                    if run.id != first && run.session_id.is_some() =>
                {
                    other_queued.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                _ => {}
            }
        })
    };
    let scheduler = Scheduler::new(
        h.store.clone(),
        h.launcher.clone(),
        Arc::clone(&h.clock) as Arc<dyn Clock>,
        publish,
        ScheduleSettings {
            enabled: true,
            import: ImportPaths::default(),
            max_limit_percent: None,
        },
    );
    let mut ids = Vec::new();
    for _ in 0..2 {
        let mut task = draft(&h, "0 1 * * *", "UTC");
        task.enabled = false;
        task.max_run_secs = Some(60);
        ids.push(scheduler.save(task).await.unwrap().task.id);
    }

    let started: Vec<_> = ids
        .iter()
        .map(|&id| {
            let scheduler = scheduler.clone();
            tokio::spawn(async move { scheduler.run_now(id).await })
        })
        .collect();
    while h
        .launcher
        .log()
        .iter()
        .filter(|line| line.starts_with("send"))
        .count()
        < 2
    {
        tokio::task::yield_now().await;
    }
    // Both sends wait at the gate by now.
    tokio::time::sleep(Duration::from_millis(100)).await;
    h.clock.go("2026-12-07T00:01:10Z");
    scheduler.tick().await;
    for start in started {
        start.await.unwrap().unwrap();
    }

    assert!(
        other_queued.load(std::sync::atomic::Ordering::SeqCst),
        "the order was not reproduced: {:?}",
        h.launcher.log()
    );
    let mut stopped: Vec<String> = h
        .launcher
        .log()
        .into_iter()
        .filter(|line| line.starts_with("stop"))
        .collect();
    stopped.sort();
    let mut sessions: Vec<String> = stopped
        .iter()
        .map(|line| line.split(' ').nth(1).unwrap().to_owned())
        .collect();
    sessions.dedup();
    assert_eq!(sessions, ["s1", "s2"], "{:?}", h.launcher.log());
    for id in ids {
        assert_eq!(runs(&h, id).await[0].1, RunStatus::Interrupted, "task {id}");
    }
}

// ----- stopping a run's turn in a real session -----

/// The fake `claude` built with the examples, copied into `dir` next to its log.
fn fake_agent(dir: &Path) -> PathBuf {
    // The test binary sits somewhere under the target folder; the examples sit in
    // `<profile>/examples` above it.
    let exe = std::env::current_exe().unwrap();
    let built = exe
        .ancestors()
        .map(|dir| dir.join("examples").join("fake_agent.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("no examples/fake_agent.exe above {}", exe.display()));
    let copy = dir.join("claude.exe");
    std::fs::copy(&built, &copy).unwrap();
    copy
}

/// Waits up to 30 s until `pick` takes the message's status, and returns it.
async fn message_until(
    store: &Store,
    item: QueueItemId,
    pick: impl Fn(QueueStatus) -> bool,
) -> QueueStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = store
            .call(move |db| db.queue_item(item))
            .await
            .unwrap()
            .status;
        if pick(status) {
            return status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the message stayed {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn open(status: QueueStatus) -> bool {
    matches!(status, QueueStatus::Queued | QueueStatus::Sending)
}

/// A session on the fake `claude` in `dir`.
async fn real_session(dir: &Path) -> (Store, SessionManager, SessionId) {
    let exe = fake_agent(dir);
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let manager = SessionManager::new(store.clone(), navak_sessions::ManagerConfig::new(exe))
        .await
        .unwrap();
    let session = manager
        .create(NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: dir.display().to_string(),
            title: None,
            class: SessionClass::Background,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        })
        .await
        .unwrap()
        .id;
    (store, manager, session)
}

/// Queues the run's prompt the way the scheduler does.
async fn queue_run(manager: &SessionManager, session: &SessionId, prompt: &str) -> QueueItemId {
    manager
        .send_once(
            session,
            prompt,
            DeliveryMode::AfterTurn,
            &[],
            Some("schedule-run-1"),
        )
        .await
        .unwrap()
        .item
        .id
}

/// How many interrupts the fake `claude` in `dir` was sent.
fn interrupts(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("claude.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.ends_with(" interrupt"))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_run_should_not_kill_the_turn_the_user_started_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let (store, manager, session) = real_session(dir.path()).await;
    let run = queue_run(&manager, &session, "sleep:30").await;
    message_until(&store, run, |s| s == QueueStatus::Sending).await;

    stop_turn(&manager, &store, &session, run, Duration::from_secs(2)).await;
    let run_end = message_until(&store, run, |s| !open(s)).await;
    // The person writes into the run's session while the stop's grace runs.
    let mine = manager.send(&session, "sleep:5", false).await.unwrap().id;
    message_until(&store, mine, |s| s == QueueStatus::Sending).await;
    let mine_end = message_until(&store, mine, |s| !open(s)).await;
    manager.shutdown().await;

    assert_eq!(run_end, QueueStatus::Done);
    assert_eq!(mine_end, QueueStatus::Done, "the person's turn was killed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_run_whose_prompt_waits_should_withdraw_it_and_leave_the_users_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (store, manager, session) = real_session(dir.path()).await;
    // A person's turn runs; the run's prompt waits behind it.
    let mine = manager.send(&session, "sleep:3", false).await.unwrap().id;
    message_until(&store, mine, |s| s == QueueStatus::Sending).await;
    let run = queue_run(&manager, &session, "the run").await;

    stop_turn(&manager, &store, &session, run, Duration::from_secs(1)).await;
    let mine_end = message_until(&store, mine, |s| !open(s)).await;
    // Time for a prompt still queued to go out after the turn.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let run_end = store
        .call(move |db| db.queue_item(run))
        .await
        .unwrap()
        .status;
    manager.shutdown().await;

    assert_eq!(run_end, QueueStatus::Cancelled);
    assert_eq!(mine_end, QueueStatus::Done);
    assert_eq!(
        interrupts(dir.path()),
        0,
        "the person's turn was interrupted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_run_already_answered_should_leave_the_users_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (store, manager, session) = real_session(dir.path()).await;
    let run = queue_run(&manager, &session, "the run").await;
    message_until(&store, run, |s| !open(s)).await;
    let mine = manager.send(&session, "sleep:3", false).await.unwrap().id;
    message_until(&store, mine, |s| s == QueueStatus::Sending).await;

    stop_turn(&manager, &store, &session, run, Duration::from_secs(1)).await;
    let mine_end = message_until(&store, mine, |s| !open(s)).await;
    manager.shutdown().await;

    assert_eq!(mine_end, QueueStatus::Done);
    assert_eq!(
        interrupts(dir.path()),
        0,
        "the person's turn was interrupted"
    );
}
