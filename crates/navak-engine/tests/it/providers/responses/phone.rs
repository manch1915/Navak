//! The phone reads a Responses conversation from this session's private home.
use super::*;
use crate::phone_send::{Phone, TestResult};
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_reads_its_responses_reply_after_the_engine_restarts() -> TestResult {
    let _serial = common::credential_test_lock().await;
    let mut env = TestEnv::new("phone-responses");
    env.isolate_claude();
    let (phone, listener) = Phone::prepare(&mut env)?;
    let project = tempfile::Builder::new()
        .prefix("navak-phone-responses-")
        .tempdir()?;
    let codex = crate::reviews::fake_codex(&env, "phone-responses");
    let today = jiff::Timestamp::now().to_string();
    std::fs::write(
        codex.with_extension("exe.local-responses"),
        today.get(..10).ok_or("no UTC date")?,
    )?;
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.into(),
        codex.display().to_string(),
    ));
    let key = random_key();
    let api = FakeLlm::start(Options {
        key: Some(key.clone()),
        models: vec!["fake-main".into()],
        text: "answer from the local Responses API".into(),
        ..Options::default()
    })
    .await?;
    drop(listener);
    let first = env.start_engine().await;
    let desktop = env.client().await;
    let provider = desktop
        .providers_save(responses_draft(
            "Phone Responses",
            &format!("{}/v1", api.base_url()),
            &key,
        ))
        .await?
        .provider;
    let mut draft = env.new_session();
    draft.agent = AgentKind::Codex;
    draft.provider = Some(provider.id);
    draft.cwd = project.path().display().to_string();
    let id = desktop.create_session(draft).await?.id;
    desktop
        .rename_session(id.clone(), Some("Local API chat".into()))
        .await?;
    let list = phone
        .post("/v1/read", Some("sessions.list"), &json!({"limit":10}))
        .await?;
    assert_eq!(list["sessions"][0]["id"], id.as_str());
    assert_eq!(list["sessions"][0]["title"], "Local API chat");
    let transcript = json!({"id":id,"limit":10});
    assert_eq!(
        phone
            .post("/v1/read", Some("sessions.transcript"), &transcript)
            .await?["messages"],
        json!([]),
        "the new chat opens before the first phone message"
    );

    let op = uuid::Uuid::new_v4().to_string();
    let message = "hello from the paired phone";
    let send = json!({"id":id,"text":message,"client_message_id":op});
    let receipt = json!({"accepted":true,"client_message_id":op});
    assert_eq!(phone.post("/v1/send", None, &send).await?, receipt);
    eventually("the local Responses turn to finish", || async {
        desktop
            .queue(id.clone())
            .await
            .ok()?
            .iter()
            .any(|item| item.status == QueueStatus::Done)
            .then_some(())
    })
    .await;
    let thread = desktop
        .session(id.clone())
        .await?
        .agent_session_id
        .ok_or("no provider thread")?;
    assert_eq!(uuid::Uuid::parse_str(&thread)?.to_string(), thread);
    let messages = json!([
        {"role":"user","text":message},
        {"role":"assistant","text":"answer from the local Responses API"}
    ]);
    assert_eq!(
        phone
            .post("/v1/read", Some("sessions.transcript"), &transcript)
            .await?["messages"],
        messages
    );
    desktop.shutdown_engine().await?;
    assert!(env.wait_engine_exit(first).await.success());
    env.start_engine().await;
    assert_eq!(phone.post("/v1/send", None, &send).await?, receipt);
    assert_eq!(
        phone
            .post("/v1/read", Some("sessions.transcript"), &transcript)
            .await?["messages"],
        messages
    );
    assert_eq!(env.client().await.queue(id).await?.len(), 1);
    let requests = api.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].key, KeyCheck::Matched(KeyHeader::Bearer));
    assert!(!requests[0].key_elsewhere);
    Ok(())
}
