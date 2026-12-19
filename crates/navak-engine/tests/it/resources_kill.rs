//! `resources.kill` through a real engine: a child of a fake session is ended only while
//! it is the process the snapshot showed; another creation time (a reused pid), the engine
//! itself and a process outside the session are refused.

use crate::common;

use common::{TestEnv, eventually, wait_item};
use navak_core::model::QueueStatus;
use navak_ipc::ErrorCode;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resources_kill_should_refuse_a_reused_pid_and_end_a_real_child_of_the_session() {
    let mut env = TestEnv::new("resources-kill");
    let engine = env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "sleep:60 spawn-child go", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    // The session's tree as the window sees it: the agent and its child.
    let child = eventually("the child in the session's tree", || async {
        let snapshot = client.resources().await.ok()?;
        let tree = snapshot
            .sessions
            .iter()
            .find(|s| s.session_id == session.id)?;
        let root = tree.processes.first()?.pid;
        let fakes = env.fake_pids();
        tree.processes
            .iter()
            .find(|p| p.pid != root && fakes.contains(&p.pid))
            .map(|p| p.pid)
    })
    .await;
    let created = navak_win::process::snapshot()
        .unwrap()
        .created(child)
        .unwrap();
    // The snapshot names each process by its creation time too.
    let shown = client.resources().await.unwrap();
    let shown = shown
        .sessions
        .iter()
        .flat_map(|s| &s.processes)
        .find(|p| p.pid == child)
        .and_then(|p| p.created_at);
    assert_eq!(shown, Some(created));
    // The window must name it so; left to the engine's last snapshot, it is refused.
    let window = env.client_named("navak-app").await;
    let unnamed = window
        .kill_process(session.id.clone(), child, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&unnamed, navak_ipc::ClientError::Rpc(e) if e.code == ErrorCode::BadRequest),
        "{unnamed:?}"
    );
    assert!(env.fake_pids().contains(&child));

    // Another creation time under the same pid: a reused pid, not ended.
    let reused = client
        .kill_process(session.id.clone(), child, Some(created + 1))
        .await
        .unwrap_err();
    assert!(
        matches!(&reused, navak_ipc::ClientError::Rpc(e) if e.code == ErrorCode::Conflict),
        "{reused:?}"
    );
    assert!(env.fake_pids().contains(&child));
    // The engine itself and a process outside every session are refused.
    let itself = client
        .kill_process(session.id.clone(), env.engine_pid(engine), None)
        .await
        .unwrap_err();
    assert!(
        matches!(&itself, navak_ipc::ClientError::Rpc(e) if e.code == ErrorCode::BadRequest),
        "{itself:?}"
    );
    let outside = client
        .kill_process(session.id.clone(), std::process::id(), Some(1))
        .await
        .unwrap_err();
    assert!(
        matches!(&outside, navak_ipc::ClientError::Rpc(e) if e.code == ErrorCode::NotFound),
        "{outside:?}"
    );

    // The creation time the last snapshot read: the child is ended.
    client
        .kill_process(session.id.clone(), child, None)
        .await
        .unwrap();
    eventually("the child to end", || async {
        (!env.fake_pids().contains(&child)).then_some(())
    })
    .await;
}
