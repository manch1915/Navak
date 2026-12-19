//! Diff-only reviews and Codex sessions through the engine on a scripted Responses API.

use super::*;
use navak_fake_llm::{KeyCheck, KeyHeader};
use navak_ipc::{
    ClientError, ErrorCode, NoteKind, ReviewEstimateQuery, ReviewPicks, ReviewState, ReviewerPick,
};

mod local_codex;
mod local_session;
mod phone;

// The engine creates a separate CODEX_HOME for a Responses provider on each session.
// The trusted Navak settings choose the Windows implementation on both start and resume.
const FIXTURE_WINDOWS_SANDBOX: &str = r#"windows.sandbox="unelevated""#;

fn configure_fixture_sandbox(env: &TestEnv) {
    let path = env.config_path();
    let mut config = navak_core::config::Config::load(&path).unwrap();
    config.codex.config.push(FIXTURE_WINDOWS_SANDBOX.to_owned());
    config.save(&path).unwrap();
}

fn responses_draft(name: &str, url: &str, key: &str) -> SaveProvider {
    SaveProvider {
        compat: Compat::OpenAiResponses,
        ..draft(name, url, Some(key))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_new_uses_the_saved_responses_account_and_explicit_model() {
    let _serial = common::credential_test_lock().await;
    let mut env = TestEnv::new("cli-default-responses");
    env.isolate_claude();
    let codex = crate::reviews::fake_codex(&env, "cli-default");
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.into(),
        codex.display().to_string(),
    ));
    for (name, dir) in [
        ("CODEX_HOME", "empty-codex"),
        ("CLAUDE_CONFIG_DIR", "empty-claude"),
    ] {
        let path = env.home().join(dir);
        std::fs::create_dir(&path).unwrap();
        env.extra_env
            .push((name.into(), path.display().to_string()));
    }
    env.start_engine().await;
    let client = env.client().await;
    let provider = client
        .providers_save(responses_draft(
            "Office",
            "http://127.0.0.1:9/v1",
            &random_key(),
        ))
        .await
        .unwrap()
        .provider
        .id;
    let selected = env.navak(&["providers", "default", provider.as_str()]);
    assert!(selected.status.success(), "{}", common::stderr(&selected));

    let created = env.navak(&["new", "--model", "fake-other", "--json"]);
    assert!(created.status.success(), "{}", common::stderr(&created));
    let printed: navak_core::model::Session = serde_json::from_slice(&created.stdout).unwrap();
    let saved = client.session(printed.id).await.unwrap();
    assert_eq!(saved.agent, AgentKind::Codex);
    assert_eq!(saved.provider, Some(provider));
    assert_eq!(saved.model.as_deref(), Some("fake-other"));
}

fn review_query(id: &SessionId, a: &ProviderId, b: &ProviderId) -> ReviewEstimateQuery {
    let side = |provider: &ProviderId, model: &str| {
        Some(ReviewerPick {
            provider: provider.clone(),
            model: Some(model.to_owned()),
        })
    };
    let mut query = crate::reviews::query(id);
    query.provider = Some(ReviewPicks {
        a: side(a, "fake-main"),
        b: side(b, "fake-other"),
    });
    query
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_review_sends_only_the_masked_prompt_and_accepts_only_text() {
    let _serial = common::credential_test_lock().await;
    let (env, codex, client, session, repo) = crate::reviews::setup("responses-review").await;
    let key = random_key();
    let start_api = |answer: &str| {
        FakeLlm::start(Options {
            key: Some(key.clone()),
            text: answer.to_owned(),
            record_bodies: true,
            watch: vec![("diff token".into(), crate::reviews::KEY.into())],
            ..Options::default()
        })
    };
    let a = start_api(r#"{"findings":[]}"#).await.unwrap();
    let b = start_api(r#"{"verdicts":[],"findings":[]}"#).await.unwrap();
    let mut ids = Vec::new();
    for (name, api) in [("First", &a), ("Second", &b)] {
        let settings = responses_draft(name, &format!("{}/v1", api.base_url()), &key);
        ids.push(client.providers_save(settings).await.unwrap().provider.id);
    }
    let mut q = review_query(&session, &ids[0], &ids[1]);
    q.timeout_seconds = Some(2);
    let run = || async {
        let estimate = client.review_estimate(q.clone()).await.unwrap();
        let id = client
            .review_start(estimate.estimate_id)
            .await
            .unwrap()
            .run
            .id;
        eventually("Responses review to finish", || async {
            let run = client.review(&id).await.unwrap().run;
            run.state.is_finished().then_some(run)
        })
        .await
    };
    assert_eq!(run().await.state, ReviewState::Done);
    for (api, model) in [(&a, "fake-main"), (&b, "fake-other")] {
        let requests = api.requests();
        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.path, "/v1/responses");
        assert_eq!(req.key, KeyCheck::Matched(KeyHeader::Bearer));
        assert!(req.leaked.is_empty() && !req.key_elsewhere);
        let body: serde_json::Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["model"], model);
        assert_eq!(body["tools"], serde_json::json!([]));
        assert_eq!(body["tool_choice"], "none");
        assert_eq!(body["stream"], false);
        assert_eq!(body["store"], false);
        assert_eq!(body["text"]["format"]["strict"], true);
        assert_eq!(body["text"]["format"]["schema"]["type"], "object");
        let input = body["input"].as_str().unwrap();
        assert!(input.contains("[redacted]") && input.contains("src/lib.rs"));
        assert!(!input.contains(repo.to_str().unwrap()));
    }
    // An unsolicited tool call cannot be executed, retried on a CLI or sent back
    // to the provider as a tool result.
    a.set_fault(
        Fault::Reply {
            status: 200,
            headers: Vec::new(),
            body: serde_json::json!({"object":"response","model":"fake-main","status":"completed",
            "output":[{"type":"function_call","name":"unavailable","arguments":"{}"}]})
            .to_string(),
        },
        None,
    );
    let refused = run().await;
    assert_eq!(refused.state, ReviewState::Partial);
    assert!(
        refused
            .notes
            .iter()
            .any(|n| n.kind == NoteKind::ProviderIncompatible)
    );
    assert_eq!(a.requests().len(), 2);
    a.set_fault(Fault::Hang, None);
    let expired = run().await;
    assert_eq!(expired.state, ReviewState::Partial);
    assert!(expired.notes.iter().any(|n| n.kind == NoteKind::TimedOut));
    let codex_log = std::fs::read_to_string(format!("{}.log", codex.display())).unwrap_or_default();
    assert!(!codex_log.contains("method turn/start"));
    assert!(
        !env.fake_log()
            .iter()
            .any(|line| line.starts_with("review "))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_a_responses_review_key_or_endpoint_invalidates_the_pair() {
    let _serial = common::credential_test_lock().await;
    let (_env, _codex, client, session, _repo) = crate::reviews::setup("responses-stale").await;
    let a = FakeLlm::start(Options::default()).await.unwrap();
    let b = FakeLlm::start(Options::default()).await.unwrap();
    let key = random_key();
    let first = client
        .providers_save(responses_draft("First", &a.base_url(), &key))
        .await
        .unwrap()
        .provider;
    let second = client
        .providers_save(responses_draft("Second", &b.base_url(), &key))
        .await
        .unwrap()
        .provider;
    let q = review_query(&session, &first.id, &second.id);
    let estimate = client.review_estimate(q.clone()).await.unwrap();
    client
        .providers_set_key(second.id.clone(), SecretValue::new(random_key()))
        .await
        .unwrap();
    let revoked = client.review_start(estimate.estimate_id).await;
    assert!(matches!(revoked, Err(ClientError::Rpc(e)) if e.code == ErrorCode::Unavailable));

    let estimate = client.review_estimate(q.clone()).await.unwrap();
    client
        .providers_save(SaveProvider {
            id: Some(first.id),
            expected_revision: Some(first.revision),
            ..responses_draft("First", &format!("{}/v1", a.base_url()), &key)
        })
        .await
        .unwrap();
    let moved = client.review_start(estimate.estimate_id).await;
    assert!(matches!(moved, Err(ClientError::Rpc(e)) if e.code == ErrorCode::Unavailable));
    assert!(a.requests().is_empty() && b.requests().is_empty());

    a.set_fault(Fault::Hang, None);
    let estimate = client.review_estimate(q).await.unwrap();
    let id = client
        .review_start(estimate.estimate_id)
        .await
        .unwrap()
        .run
        .id;
    eventually("first provider to receive the complete prompt", || async {
        a.requests().iter().any(|r| r.body_complete).then_some(())
    })
    .await;
    // A slow response must not keep the owners of *either* account from changing it.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.providers_set_key(second.id, SecretValue::new(random_key())),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        client.review_cancel(id).await.unwrap().state,
        ReviewState::Cancelled
    );
    assert!(b.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unlisted_responses_model_is_refused_before_session_settings_change() {
    let (_serial, env, client) = engine("responses-model-selection").await;
    let mut settings = draft("Demo Codex", "http://127.0.0.1:9/v1", Some(&random_key()));
    settings.compat = Compat::OpenAiResponses;
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.provider = Some(client.providers_save(settings).await.unwrap().provider.id);
    let id = client.create_session(new).await.unwrap().id;
    let err = client
        .configure(
            id.clone(),
            SessionSettings {
                model: Some("u".repeat(128)),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("does not offer"));
    assert_eq!(
        client.session(id).await.unwrap().model.as_deref(),
        Some("fake-main")
    );

    let mut builtin = env.new_session();
    builtin.agent = AgentKind::Codex;
    let builtin = client.create_session(builtin).await.unwrap();
    let oversized = client
        .configure(
            builtin.id,
            SessionSettings {
                model: Some("m".repeat(101)),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(oversized.to_string().contains("is not a model name"));
}
