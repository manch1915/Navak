//! Changes reviews on configured accounts use only the accounts in the estimate.

use super::{Client, ProviderId, SaveProvider, SessionId, TestEnv, add, draft, engine, random_key};
use crate::common::eventually;
use crate::reviews::{KEY, query, repository};
use navak_ipc::{
    ClientError, ErrorCode, ReviewPicks, ReviewRun, ReviewState, ReviewerPick, SecretValue,
};

const EARLY: &str = "pebble-winter-light";
const LATE: &str = "leaf-sunrise-cottage";

async fn session(env: &TestEnv, client: &Client, provider: &ProviderId) -> SessionId {
    let mut new = env.new_session();
    new.cwd = repository(env).display().to_string();
    new.provider = Some(provider.clone());
    client.create_session(new).await.unwrap().id
}

fn secret_fixture(env: &TestEnv) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(env.home().join("репо/src/lib.rs"))
        .unwrap();
    writeln!(file, "// {EARLY} and {LATE}").unwrap();
    scripts(
        env,
        &format!(
            "!ask\n{}",
            serde_json::json!({"findings":[{
                "id":"1","file":"src/lib.rs","line":2,"severity":"high",
                "scenario":format!("first reviewer mentions {EARLY} and {LATE}"), "reproduce":format!("try {KEY}")
            }]})
        ),
    );
    std::fs::write(format!("{}.review-verify", env.fake.display()), serde_json::json!({
        "verdicts":[{"finding_id":"A1","verdict":"VALID","evidence":format!("second reviewer mentions {LATE}")}],"findings":[]
    }).to_string()).unwrap();
}

async fn assert_masked(env: &TestEnv, client: &Client, run: &ReviewRun) {
    let report = client.review(&run.id).await.unwrap();
    assert_eq!(report.findings.len(), 1);
    assert!(report.findings[0].scenario.contains("[redacted]"));
    assert_eq!(
        report.findings[0].evidence.as_deref(),
        Some("second reviewer mentions [redacted]")
    );
    let messages: Vec<String> = env
        .fake_log()
        .into_iter()
        .filter(|line| line.starts_with("user Review step:"))
        .collect();
    assert_eq!(messages.len(), 2);
    assert!(messages[1].contains("first reviewer mentions [redacted] and [redacted]"));
    for secret in [EARLY, LATE, KEY] {
        assert!(messages.iter().all(|message| !message.contains(secret)));
        assert!(!serde_json::to_string(&report).unwrap().contains(secret));
    }
}

async fn finished(client: &Client, run: &str) -> ReviewRun {
    eventually("custom review to finish", || async {
        let run = client.review(run).await.unwrap().run;
        run.state.is_finished().then_some(run)
    })
    .await
}

fn scripts(env: &TestEnv, first: &str) {
    std::fs::write(format!("{}.review-find", env.fake.display()), first).unwrap();
    std::fs::write(
        format!("{}.review-verify", env.fake.display()),
        r#"{"verdicts":[],"findings":[]}"#,
    )
    .unwrap();
}

fn assert_unavailable(result: Result<navak_ipc::ReviewStarted, ClientError>) {
    assert!(
        matches!(result, Err(ClientError::Rpc(ref e)) if e.code == ErrorCode::Unavailable),
        "{result:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_custom_review_should_send_only_the_masked_diff_to_the_confirmed_endpoints() {
    let (_serial, env, client) = engine("review-custom").await;
    let origin_a = "http://127.0.0.1:9/first";
    let origin_b = "http://127.0.0.1:9/second";
    let a = add(&client, "First", origin_a, EARLY).await;
    let b = add(&client, "Second", origin_b, &random_key()).await;
    let session = session(&env, &client, &a).await;
    secret_fixture(&env);

    // With no opted-in secondary, B stays on this same account and uses another model.
    let shared = client
        .review_estimate(query(&session))
        .await
        .unwrap()
        .provider
        .unwrap();
    assert!(shared.single_provider);
    assert_eq!((&shared.a.provider, &shared.b.provider), (&a, &a));
    assert_eq!(shared.a.model.as_deref(), Some("fake-main"));
    assert_eq!(shared.b.model.as_deref(), Some("fake-other"));

    let mut request = query(&session);
    request.provider = Some(ReviewPicks {
        a: None,
        b: Some(ReviewerPick {
            provider: b.clone(),
            model: Some("fake-other".to_owned()),
        }),
    });
    let estimate = client.review_estimate(request.clone()).await.unwrap();
    // A replaced credential, even for the same URL, requires a new estimate.
    client
        .providers_set_key(b.clone(), SecretValue::new(random_key()))
        .await
        .unwrap();
    assert_unavailable(client.review_start(estimate.estimate_id).await);
    assert!(!env.fake_log().iter().any(|l| l == "review find"));

    let estimate = client.review_estimate(request).await.unwrap();
    assert_eq!(estimate.redacted, 2);
    add(&client, "Extra", origin_b, LATE).await;
    let picks = estimate.provider.unwrap();
    assert_eq!((&picks.a.provider, &picks.b.provider), (&a, &b));
    assert!(!picks.single_provider);
    let start = client.review_start(estimate.estimate_id).await.unwrap();
    let run = finished(&client, &start.run.id).await;
    assert_masked(&env, &client, &run).await;
    assert_eq!(run.state, ReviewState::Done, "{run:?}");
    assert_eq!(run.provider, Some(picks));
    assert!(
        run.notes
            .iter()
            .any(|n| n.kind == navak_ipc::NoteKind::RequestsRefused)
    );
    let starts: Vec<Vec<String>> = env
        .fake_log()
        .iter()
        .filter_map(|l| l.strip_prefix("start "))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(starts.len(), 2);
    let contexts: Vec<serde_json::Value> = env
        .fake_log()
        .iter()
        .filter_map(|l| l.strip_prefix("diff-only-context "))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        contexts,
        vec![
            serde_json::json!({"empty_work":true, "empty_profile":true, "separate":true, "no_instructions":true});
            2
        ]
    );
    for (args, (url, model)) in starts
        .iter()
        .zip([(origin_a, "fake-main"), (origin_b, "fake-other")])
    {
        let value = |flag: &str| {
            args.windows(2)
                .find(|w| w[0] == flag)
                .map(|w| w[1].as_str())
        };
        assert_eq!(value("--tools"), Some(""));
        assert!(args.iter().any(|a| a == "--disable-slash-commands"));
        assert_eq!(value("--permission-mode"), Some("default"));
        assert_eq!(value("--model"), Some(model));
        assert_eq!(value("--setting-sources"), Some(""));
        assert!(args.iter().any(|a| a == "--strict-mcp-config"));
        assert!(args.iter().any(|a| a == "--no-session-persistence"));
        let pinned: serde_json::Value = serde_json::from_str(value("--settings").unwrap()).unwrap();
        assert_eq!(pinned["env"]["ANTHROPIC_BASE_URL"], url);
        assert_eq!(pinned["disableAllHooks"], true);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_builtin_review_should_mask_known_values_in_each_prompt_and_the_report() {
    let (_serial, env, client) = engine("review-builtin-secrets").await;
    std::fs::write(env.home().join("claude-config/signed-in.fake"), "").unwrap();
    add(&client, "Saved", "http://127.0.0.1:9", EARLY).await;
    let builtin = ProviderId::builtin(navak_core::model::AgentKind::Claude);
    let session = session(&env, &client, &builtin).await;
    secret_fixture(&env);
    let pick = ReviewerPick {
        provider: builtin,
        model: Some("fake-main".to_owned()),
    };
    let mut q = query(&session);
    q.provider = Some(ReviewPicks {
        a: Some(pick.clone()),
        b: Some(pick),
    });
    let estimate = client.review_estimate(q).await.unwrap();
    assert_eq!(estimate.redacted, 2);
    add(&client, "Learned", "http://127.0.0.1:9", LATE).await;
    let run = client.review_start(estimate.estimate_id).await.unwrap().run;
    let done = finished(&client, &run.id).await;
    assert_eq!(done.state, ReviewState::Done);
    assert_masked(&env, &client, &done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_either_estimated_provider_should_stop_the_next_submission() {
    let (_serial, env, client) = engine("review-custom-revoke").await;
    let a = add(
        &client,
        "Primary",
        "http://127.0.0.1:9/first",
        &random_key(),
    )
    .await;
    let saved = client
        .providers_save(SaveProvider {
            reviewer: true,
            ..draft("Peer", "http://127.0.0.1:9/peer", Some(&random_key()))
        })
        .await
        .unwrap()
        .provider;
    let session = session(&env, &client, &a).await;
    let estimate = client.review_estimate(query(&session)).await.unwrap();
    let picks = estimate.provider.unwrap();
    assert_eq!((&picks.a.provider, &picks.b.provider), (&a, &saved.id));
    // A different path on the same origin can still route to a different account.
    client
        .providers_save(SaveProvider {
            id: Some(saved.id.clone()),
            expected_revision: Some(saved.revision),
            reviewer: true,
            ..draft("Peer", "http://127.0.0.1:9/moved", None)
        })
        .await
        .unwrap();
    assert_unavailable(client.review_start(estimate.estimate_id).await);
    scripts(&env, "!sleep 3\n{\"findings\":[]}");
    let estimate = client.review_estimate(query(&session)).await.unwrap();
    let start = client.review_start(estimate.estimate_id).await.unwrap();
    eventually("A to receive the diff", || async {
        env.fake_log()
            .iter()
            .any(|l| l == "review find")
            .then_some(())
    })
    .await;
    // A has its diff. Changing A also invalidates B before B receives anything.
    client
        .providers_set_key(a, SecretValue::new(random_key()))
        .await
        .unwrap();
    let run = finished(&client, &start.run.id).await;
    assert_eq!(run.state, ReviewState::Partial);
    assert!(!env.fake_log().iter().any(|l| l == "review verify"));
}
