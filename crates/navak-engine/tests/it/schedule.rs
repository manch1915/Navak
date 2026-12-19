//! Scheduled tasks through a real engine, a fake agent and the `navak` console: a task
//! started by hand runs as an ordinary session and its run ends when the turn ends; a
//! run the previous engine left going ends interrupted at start and never runs again.

use crate::common;

use common::{TestEnv, eventually, stderr, stdout};
use navak_core::model::{AgentKind, SessionClass};
use navak_ipc::{RunReason, RunStatus, ScheduleRunsQuery, TaskDraft};
use navak_store::Db;

fn draft(env: &TestEnv) -> TaskDraft {
    TaskDraft {
        provider: None,
        id: None,
        name: "nightly notes".to_owned(),
        description: None,
        prompt: "say hello".to_owned(),
        cron: Some("0 3 * * *".to_owned()),
        time_zone: "Asia/Yerevan".to_owned(),
        cwd: Some(env.work.display().to_string()),
        agent: AgentKind::Claude,
        model: None,
        permission_mode: None,
        enabled: false,
        max_run_secs: Some(600),
        max_turns: None,
        catch_up_days: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unavailable_builtin_should_skip_its_task_without_starting_a_session() {
    let mut env = TestEnv::new("schedule-offline-provider");
    env.start_engine().await;
    let client = env.client().await;
    let mut draft = draft(&env);
    draft.agent = AgentKind::Codex;
    let task = client.schedule_save(draft).await.unwrap();
    let refused = client.schedule_run_now(task.task.id).await.unwrap_err();
    assert!(
        matches!(refused, navak_ipc::ClientError::Rpc(refused) if refused.code == navak_ipc::ErrorCode::Unavailable)
    );
    let page = client
        .schedule_runs(ScheduleRunsQuery {
            task_id: Some(task.task.id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 1);
    assert_eq!(page.runs[0].reason, RunReason::ProviderUnavailable);
    assert!(page.runs[0].session_id.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_run_by_hand_should_run_as_a_session_and_end_with_its_turn() {
    let mut env = TestEnv::new("schedule");
    env.start_engine().await;
    let client = env.client().await;

    let task = client.schedule_save(draft(&env)).await.unwrap();
    let run = client.schedule_run_now(task.task.id).await.unwrap();
    let session_id = run.session_id.clone().unwrap();
    let done = eventually("the run to end", || async {
        let page = client
            .schedule_runs(ScheduleRunsQuery {
                task_id: Some(task.task.id),
                ..ScheduleRunsQuery::default()
            })
            .await
            .unwrap();
        page.runs
            .into_iter()
            .find(|r| r.id == run.id && r.status != RunStatus::Running)
    })
    .await;
    let session = client.session(session_id.clone()).await.unwrap();
    let listed = env.navak(&["schedule", "list"]);
    let runs = env.navak(&["schedule", "runs", "--task", &task.task.id.to_string()]);
    let deleted = client.schedule_delete(task.task.id).await;

    assert_eq!(
        (run.status, run.reason),
        (RunStatus::Running, RunReason::Manual)
    );
    assert_eq!(
        (done.status, done.reason),
        (RunStatus::Done, RunReason::Manual)
    );
    assert_eq!(
        (session.title.as_str(), session.class),
        ("nightly notes", SessionClass::Background)
    );
    assert!(env.delivered().iter().any(|m| m.contains("say hello")));
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(
        stdout(&listed).contains("nightly notes"),
        "{}",
        stdout(&listed)
    );
    assert!(stdout(&runs).contains("done"), "{}", stdout(&runs));
    assert!(deleted.is_ok(), "{deleted:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_left_going_by_the_previous_engine_should_end_interrupted_at_start() {
    let mut env = TestEnv::new("schedule-restart");
    std::fs::create_dir_all(env.db_path().parent().unwrap()).unwrap();
    let task_id = {
        let mut db = Db::open(env.db_path()).unwrap();
        let task = db.save_schedule_task(&draft(&env), None, 1).unwrap();
        db.claim_schedule_run(task.id, 1000, RunReason::OnTime, 1000, false)
            .unwrap()
            .unwrap();
        task.id
    };

    env.start_engine().await;
    let client = env.client().await;
    let runs = client
        .schedule_runs(ScheduleRunsQuery::default())
        .await
        .unwrap()
        .runs;

    assert_eq!(
        runs.iter()
            .map(|r| (r.task_id, r.slot, r.status, r.reason))
            .collect::<Vec<_>>(),
        [(
            task_id,
            1000,
            RunStatus::Interrupted,
            RunReason::EngineStopped
        )]
    );
    assert!(env.fake_pids().is_empty());
}
