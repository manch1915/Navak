//! History search through a real engine and the `navak` console, on sample
//! transcripts in a temporary folder: the first search opens the index and starts
//! indexing, and a search that is off says so.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use common::{TestEnv, eventually, stderr, stdout};
use navak_ipc::{ErrorCode, SearchQuery};

const SESSION: &str = "0f0f0f0f-1111-2222-3333-444444444444";

fn write_transcript(env: &TestEnv) {
    let dir = env.home().join("history").join("C--work-alpha");
    std::fs::create_dir_all(&dir).unwrap();
    let line = serde_json::json!({
        "type": "user", "cwd": "C:/work/alpha", "timestamp": "2026-12-01T10:00:00Z",
        "sessionId": SESSION, "message": {"role": "user", "content": "Миграция базы упала"}
    });
    std::fs::write(dir.join(format!("{SESSION}.jsonl")), format!("{line}\n")).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_finds_history_and_the_console_prints_it() {
    let mut env = TestEnv::new("search-on");
    write_transcript(&env);
    let codex = env.home().join("codex-sessions");
    std::fs::write(
        env.config_path(),
        format!(
            "schema_version = 8\n\
             [claude]\npath = '{fake}'\n\
             [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
             [notifications]\nenabled = false\n\
             [tray]\nenabled = false\n\
             [search]\nenabled = true\nstart_delay_secs = 3600\nrescan_minutes = 0\n\
             codex_sessions_dir = '{codex}'\n",
            fake = env.fake.display(),
            history = env.home().join("history").display(),
            codex = codex.display(),
        ),
    )
    .unwrap();
    env.start_engine().await;
    let client = env.client().await;

    let query = SearchQuery {
        text: "миграции".to_owned(),
        ..SearchQuery::default()
    };
    let found = eventually("the transcript indexed", || async {
        let page = client.search(query.clone()).await.unwrap();
        (page.total == 1).then_some(page)
    })
    .await;
    let status = client.search_status().await.unwrap();
    let out = env.navak(&["search", "миграция", "--agent", "claude"]);

    assert_eq!(found.hits[0].agent_session_id, SESSION);
    assert_eq!(found.hits[0].project, "C:/work/alpha");
    assert!(status.enabled && status.open, "{status:?}");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("[[Миграция]]"), "{text}");
    assert!(text.contains("1 of 1 found"), "{text}");
    assert!(env.home().join("data").join("index").is_dir());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_that_is_off_is_refused_with_the_setting_to_change() {
    let mut env = TestEnv::new("search-off");
    env.start_engine().await;
    let client = env.client().await;

    let refused = client.search(SearchQuery::default()).await.unwrap_err();
    let status = client.search_status().await.unwrap();
    let out = env.navak(&["search", "x"]);

    match refused {
        navak_ipc::ClientError::Rpc(e) => {
            assert_eq!(e.code, ErrorCode::Unavailable);
            assert!(e.message.contains("[search] enabled"), "{}", e.message);
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(!status.enabled);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("search is off"), "{}", stderr(&out));
    assert!(!env.home().join("data").join("index").exists());
}
