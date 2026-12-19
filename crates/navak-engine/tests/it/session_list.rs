//! End-to-end tests of the session list: summaries, list marks and the
//! summary subscription, against a real engine and the fake agent.

// Shared helpers live outside `#[test]` functions, where clippy's test exemption does not
// reach; panicking there is still the right way to fail a test.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use common::{TestEnv, next_event, stderr, stdout, wait_item, wait_state};
use navak_core::model::{AttentionReason, QueueStatus, SessionState};
use navak_ipc::{ClientError, ErrorCode, Event, ListSummaries, SummaryView};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_should_follow_a_turn_and_the_users_marks() {
    let mut env = TestEnv::new("list-flow");
    env.start_engine().await;
    let client = env.client().await;
    let list = env.client().await;
    let mut events = list.events();
    list.subscribe_summaries().await.unwrap();
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut seen = Vec::new();

    let sent = client
        .send(session.id.clone(), "Привет, список", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let unread = next_event(&mut events, &mut seen, |event| match event {
        Event::SummaryChanged { revision, summary }
            if summary.id == session.id && summary.attention.is_some() =>
        {
            Some((*revision, summary.clone()))
        }
        _ => None,
    })
    .await;
    wait_state(&client, &session.id, SessionState::Idle).await;
    let busy_free_archive = client.archive_session(session.id.clone(), true).await;
    client.mark_read(session.id.clone()).await.unwrap();
    client.pin_session(session.id.clone(), true).await.unwrap();
    client
        .rename_session(session.id.clone(), Some("Мой список".to_owned()))
        .await
        .unwrap();
    let last = next_event(&mut events, &mut seen, |event| match event {
        Event::SummaryChanged { summary, .. }
            if summary.id == session.id && summary.title == "Мой список" =>
        {
            Some(summary.clone())
        }
        _ => None,
    })
    .await;
    let archived_view = client
        .session_summaries(ListSummaries {
            view: SummaryView::Archived,
            ..ListSummaries::default()
        })
        .await
        .unwrap();
    let found = client
        .session_summaries(ListSummaries {
            view: SummaryView::All,
            query: Some("СПИСОК".to_owned()),
            ..ListSummaries::default()
        })
        .await
        .unwrap();

    // Every stored change of the list in this scenario (turn, sleep before
    // the archive, archive, read, pin, rename) was announced.
    let mut newest = seen
        .iter()
        .filter_map(|event| match event {
            Event::SummaryChanged { revision, .. } => Some(*revision),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    assert_list_in_step(&list, &mut events, &mut newest).await;
    let streamed = seen
        .iter()
        .any(|event| matches!(event, Event::SessionEvent { .. }));
    let archived = busy_free_archive.unwrap();
    assert_eq!(
        (
            unread.1.attention.map(|a| a.reason),
            unread.1.preview.is_some(),
            (archived.archived, archived.state),
            (last.pinned, last.attention.is_none(), last.archived),
            archived_view.summaries.len(),
            found.summaries.len(),
            found.revision > unread.0,
            streamed,
        ),
        (
            Some(AttentionReason::TurnFinished),
            true,
            (true, SessionState::Asleep),
            (true, true, true),
            1,
            1,
            true,
            false,
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archiving_a_session_in_the_middle_of_a_turn_should_be_a_conflict() {
    let mut env = TestEnv::new("list-busy");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client
        .send(session.id.clone(), "sleep:5 busy", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Sending).await;

    let refused = client
        .archive_session(session.id.clone(), true)
        .await
        .unwrap_err();
    let stored = client.session(session.id.clone()).await.unwrap();

    assert!(
        matches!(&refused, ClientError::Rpc(rpc) if rpc.code == ErrorCode::Conflict)
            && !stored.archived
            && stored.state.has_process(),
        "{refused} {stored:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_console_should_pin_rename_archive_and_list_summaries() {
    let mut env = TestEnv::new("list-cli");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let id = session.id.as_str();

    let outputs = [
        env.navak(&["pin", id]),
        env.navak(&["rename", id, "Сборка", "релиза"]),
        env.navak(&["archive", id]),
        env.navak(&["read", id]),
    ];
    let listed = env.navak(&["summaries", "--view", "archived", "--json"]);
    let active = env.navak(&["summaries"]);

    for output in &outputs {
        assert!(output.status.success(), "{}", stderr(output));
    }
    let json: serde_json::Value = serde_json::from_str(&stdout(&listed)).unwrap();
    let row = &json["summaries"][0];
    assert_eq!(
        (
            &row["title"],
            &row["pinned"],
            &row["archived"],
            json["summaries"].as_array().map(Vec::len),
            stdout(&active).contains("0 sessions"),
        ),
        (
            &serde_json::json!("Сборка релиза"),
            &serde_json::json!(true),
            &serde_json::json!(true),
            Some(1),
            true,
        )
    );
}

/// Waits until the newest `summary.*` event carries the list revision the
/// engine reports: every stored change of the list was announced.
async fn assert_list_in_step(
    client: &navak_ipc::Client,
    events: &mut navak_ipc::EventStream,
    newest: &mut u64,
) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let current = client
            .session_summaries(ListSummaries {
                view: SummaryView::All,
                limit: 0,
                ..ListSummaries::default()
            })
            .await
            .unwrap()
            .revision;
        if *newest == current {
            return;
        }
        let wait = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(
            wait.min(std::time::Duration::from_millis(200)),
            events.next(),
        )
        .await
        {
            Ok(Some(
                Event::SummaryChanged { revision, .. }
                | Event::SummaryRemoved { revision, .. }
                | Event::SummaryReset { revision },
            )) => *newest = (*newest).max(revision),
            Ok(Some(_)) | Err(_) => {}
            Ok(None) => panic!("event stream closed"),
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "list revision {current}, newest event {newest}: a change was stored without an event"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steered_message_should_be_announced_to_the_list() {
    let mut env = TestEnv::new("list-steer");
    env.start_engine().await;
    let client = env.client().await;
    let list = env.client().await;
    let mut events = list.events();
    list.subscribe_summaries().await.unwrap();
    let mut newest = 0;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client
        .send(session.id.clone(), "sleep:20 busy", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Sending).await;
    wait_state(&client, &session.id, SessionState::Active).await;
    assert_list_in_step(&list, &mut events, &mut newest).await;

    client
        .send(session.id.clone(), "and this too", true)
        .await
        .unwrap();

    assert_list_in_step(&list, &mut events, &mut newest).await;
}
