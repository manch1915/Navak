//! Normal loopback path through the engine, its relay, and a scripted app-server.

use super::*;
use navak_fake_llm::ReplyKind;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_responses_session_calls_the_local_fixture_and_resumes_the_same_thread() {
    let _serial = common::credential_test_lock().await;
    let mut env = TestEnv::new("local-responses");
    env.isolate_claude();
    configure_fixture_sandbox(&env);
    // The installed CLI has no subscription login. The session uses its
    // selected provider's credential and never needs an account in these homes.
    for (variable, folder) in [
        ("CODEX_HOME", "empty-codex"),
        ("CLAUDE_CONFIG_DIR", "unused-cli"),
    ] {
        let path = env.home().join(folder);
        std::fs::create_dir(&path).unwrap();
        env.extra_env
            .push((variable.to_owned(), path.display().to_string()));
    }
    let codex = crate::reviews::fake_codex(&env, "responses");
    std::fs::write(codex.with_extension("exe.local-responses"), []).unwrap();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        codex.display().to_string(),
    ));

    let key = random_key();
    let long_model = "m".repeat(101);
    let longest_model = "n".repeat(128);
    let api = FakeLlm::start(Options {
        key: Some(key.clone()),
        models: vec![
            "fake-main".into(),
            long_model.clone(),
            longest_model.clone(),
        ],
        command: Some("Write-Output navak-fixture".into()),
        max_tool_calls: 1,
        final_text: "local tool acknowledged".into(),
        text: "local session continued".into(),
        ..Options::default()
    })
    .await
    .unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let mut settings = responses_draft("Local Responses", &format!("{}/v1", api.base_url()), &key);
    for model in [&long_model, &longest_model] {
        settings
            .models
            .push(serde_json::from_value(serde_json::json!({"id": model})).unwrap());
    }
    let provider = client.providers_save(settings).await.unwrap().provider;
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.provider = Some(provider.id);
    let id = client.create_session(new).await.unwrap().id;
    for model in [&long_model, &longest_model] {
        client
            .configure(
                id.clone(),
                SessionSettings {
                    model: Some(model.to_string()),
                    ..SessionSettings::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            client.session(id.clone()).await.unwrap().model.as_deref(),
            Some(model.as_str())
        );
    }
    let mut events = client.events();
    client.subscribe(Some(id.clone())).await.unwrap();
    assert_eq!(
        turn(&client, &id, &mut events, "Use the fixture tool").await,
        "local tool acknowledged"
    );
    let first = client
        .session(id.clone())
        .await
        .unwrap()
        .agent_session_id
        .unwrap();
    client.sleep(id.clone()).await.unwrap();
    let asleep = wait_state(&client, &id, SessionState::Asleep).await;
    assert_eq!(asleep.model.as_deref(), Some(longest_model.as_str()));
    assert!(
        navak_core::paths::Paths::under(env.home())
            .responses_home(&id)
            .join("config.toml")
            .is_file()
    );
    assert_eq!(
        turn(&client, &id, &mut events, "Continue in the same thread").await,
        "local session continued"
    );
    assert_eq!(
        client
            .session(id.clone())
            .await
            .unwrap()
            .agent_session_id
            .as_ref(),
        Some(&first)
    );
    client.sleep(id.clone()).await.unwrap();
    wait_state(&client, &id, SessionState::Asleep).await;

    let requests = api.requests();
    let replies: Vec<_> = requests.iter().map(|r| &r.reply).collect();
    assert_eq!(
        replies,
        [
            &ReplyKind::ToolCall,
            &ReplyKind::FinalText,
            &ReplyKind::Text
        ]
    );
    assert_eq!(requests[1].tool_output.as_deref(), Some("navak-fixture"));
    for r in requests {
        assert_eq!(r.path, "/v1/responses");
        assert_eq!(r.model.as_deref(), Some(longest_model.as_str()));
        assert_eq!(r.key, KeyCheck::Matched(KeyHeader::Bearer));
        assert!(!r.key_elsewhere);
    }
    let log = std::fs::read_to_string(codex.with_extension("exe.log")).unwrap();
    let starts: Vec<_> = log
        .lines()
        .filter(|line| line.starts_with("start ") && line.contains("model_providers.skiff_"))
        .collect();
    assert!(
        starts.len() >= 2,
        "expected a provider launch on start and resume"
    );
    assert!(
        starts
            .iter()
            .all(|line| line.contains(FIXTURE_WINDOWS_SANDBOX))
    );
    assert!(files_holding(env.home(), &key).is_empty());
}
