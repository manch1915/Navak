//! `secrets.fingerprints` through a real engine: the window gets keyed fingerprints of the
//! known values when it subscribes and again when the engine learns one, and never the
//! values in any form.

use crate::common;

use common::{TestEnv, next_event, wait_item};
use navak_core::mcp::ServerName;
use navak_core::model::QueueStatus;
use navak_ipc::{Event, KnownFingerprints, ListSummaries, SecretValue, SummaryView};
use navak_redact::Fingerprints;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_telegram_token_stays_out_of_engine_arguments_logs_and_home() {
    use navak_ipc::TelegramSettings;

    struct TestCredential(String);
    impl Drop for TestCredential {
        fn drop(&mut self) {
            let _ = navak_win::credential::delete(&self.0);
        }
    }

    let _serial = common::credential_test_lock().await;
    let mut env = TestEnv::new("telegram-token");
    // Simulate a restored credential and a fresh database without a saved enabled setting.
    // A disabled bot must learn its token without making a Bot API request.
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let credential = TestCredential(format!("{}telegram-bot", env.secret_prefix));
    navak_win::credential::write(
        &credential.0,
        &navak_win::Secret::from(format!("555001:{secret}")),
    )
    .unwrap();
    let index = env.start_engine().await;
    let client = env.client().await;
    let status = client
        .telegram_settings(TelegramSettings::Status)
        .await
        .unwrap();
    assert!(status.has_token && !status.enabled && !status.running);
    assert!(!serde_json::to_string(&status).unwrap().contains(&secret));
    assert_fingerprints_mask(&client, &secret).await.unwrap();
    let pid = env.engine_pid(index);
    let line = navak_win::spawn::command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(
            "(Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}').CommandLine"
        ))
        .output()
        .unwrap();
    assert!(line.status.success());
    let line = String::from_utf8_lossy(&line.stdout);
    assert!(line.contains("--foreground"));
    assert!(!line.contains(&secret));

    client.shutdown_engine().await.unwrap();
    assert!(env.wait_engine_exit(index).await.success());
    assert!(!common::files_under(&env.home().join("data/logs")).is_empty());
    assert!(common::files_holding(env.home(), &secret).is_empty());
}

/// Made up, with `/` and `+` so that its JSON, URL and base64 forms all differ from it.
fn value() -> String {
    ["fake/owner+value", "-for-fingerprints-", "0042"].concat()
}

fn fingerprints(event: &Event) -> Option<KnownFingerprints> {
    match event {
        Event::SecretsFingerprints(prints) => Some((**prints).clone()),
        _ => None,
    }
}

fn base64(bytes: &[u8], alphabet: &[u8; 64]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            out.push(char::from(alphabet[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

/// The value as it is and as each encoding the engine looks for would write it.
fn forms(value: &str) -> Vec<String> {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let hex: String = value.bytes().map(|b| format!("{b:02x}")).collect();
    vec![
        value.to_owned(),
        value.replace('/', "\\/"),
        value.replace('/', "%2F").replace('+', "%2B"),
        base64(value.as_bytes(), STD),
        base64(value.as_bytes(), URL),
        hex.clone(),
        hex.to_uppercase(),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_window_should_get_fingerprints_on_subscribe_and_new_ones_after_a_value_is_learned() {
    let mut env = TestEnv::new("secret-prints");
    env.start_engine().await;
    let client = env.client().await;
    let mut events = client.events();
    let mut seen = Vec::new();
    let value = value();
    let text = format!(
        "token {value} and in base64 {}",
        forms(&value)[3].trim_end_matches('=')
    );

    client.subscribe_engine().await.unwrap();
    let first = next_event(&mut events, &mut seen, fingerprints).await;
    let before: Fingerprints = serde_json::from_value(first.fingerprints.0.clone()).unwrap();
    client
        .mcp_secret_set(
            ServerName::new("vault").unwrap(),
            "TOKEN",
            SecretValue::new(value.clone()),
        )
        .await
        .unwrap();
    let second = next_event(&mut events, &mut seen, fingerprints).await;
    let after: Fingerprints = serde_json::from_value(second.fingerprints.0.clone()).unwrap();

    // The settings' default: the feed is masked by the rules too.
    assert!(first.feed_rules && second.feed_rules);
    assert!(before.find_ranges(&text).is_empty());
    let found = after.find_ranges(&text);
    assert_eq!(found.len(), 2, "{found:?}");
    let start = text.find(&value).unwrap();
    assert_eq!(found[0], start..start + value.len());
    for event in &seen {
        let wire = serde_json::to_string(event).unwrap();
        for form in forms(&value) {
            assert!(
                !wire.contains(form.trim_end_matches('=')),
                "an event carries a form of the value"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_title_from_a_first_message_with_secrets_should_be_stored_masked() {
    let mut env = TestEnv::new("secret-title");
    env.start_engine().await;
    let client = env.client().await;
    let value = value();
    // A key shape the built-in rules know, made up and put together at run time.
    let token = ["gh", "p_", &"Zq8wXv3Lm9".repeat(3), "TrKp2Y"].concat();
    client
        .mcp_secret_set(
            ServerName::new("vault").unwrap(),
            "TOKEN",
            SecretValue::new(value.clone()),
        )
        .await
        .unwrap();
    let session = client.create_session(env.new_session()).await.unwrap();

    let sent = client
        .send(
            session.id.clone(),
            &format!("use {value} and {token} now"),
            false,
        )
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let stored = client.session(session.id.clone()).await.unwrap();
    let listed = client
        .session_summaries(ListSummaries {
            view: SummaryView::All,
            ..ListSummaries::default()
        })
        .await
        .unwrap();

    let want =
        "use \u{2039}secret: known-secret\u{203A} and \u{2039}secret: github-token\u{203A} now";
    // The session's own record: the header, the tray and a toast read it.
    assert_eq!(stored.title, want);
    // The sidebar's row.
    let row = listed
        .summaries
        .iter()
        .find(|summary| summary.id == session.id)
        .unwrap();
    assert_eq!(row.title, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_mask_snapshot_allows_diagnostics_and_recovers_in_the_same_process() {
    // The only records used here are below this test's disposable credential prefix.
    struct Record(String);
    impl Drop for Record {
        fn drop(&mut self) {
            let _ = navak_win::credential::delete(&self.0);
        }
    }
    let _serial = common::credential_test_lock().await;
    let mut env = TestEnv::new("mask-startup");
    env.isolate_claude();
    let record = Record(format!("{}provider/p-broken/key", env.secret_prefix));
    let damaged = navak_win::Secret::from("invalid-test-mask-record".to_owned());
    navak_win::credential::write(&record.0, &damaged).unwrap();
    let start = env.spawn_engine();
    let pid = env.engine_pid(start);
    let restricted = wait_for_mask_service(&env, false).await;
    assert_eq!(restricted["status"]["pid"], pid);
    assert!(restricted["resources"].is_null());
    assert!(
        restricted["status"]["agent_cli"]["problem"]
            .as_str()
            .unwrap()
            .contains("provider keys")
    );
    assert!(!restricted.to_string().contains("invalid-test-mask-record"));
    assert!(!env.navak(&["sessions", "--json"]).status.success());
    assert!(env.fake_pids().is_empty());
    let valid = navak_win::Secret::from(
        r#"{"v":1,"origin":"https://example.com:443","key":"fixture-recovered-key-4321"}"#
            .to_owned(),
    );
    navak_win::credential::write(&record.0, &valid).unwrap();
    let ready = wait_for_mask_service(&env, true).await;
    assert_fingerprints_mask(&env.client().await, "fixture-recovered-key-4321")
        .await
        .unwrap();
    assert_eq!(ready["status"]["pid"], pid);
    assert!(env.navak(&["sessions", "--json"]).status.success());
    assert!(env.navak(&["engine", "stop"]).status.success());
    assert!(env.wait_engine_exit(start).await.success());

    navak_win::credential::write(&record.0, &damaged).unwrap();
    let stopped = env.spawn_engine();
    wait_for_mask_service(&env, false).await;
    assert!(env.navak(&["engine", "stop"]).status.success());
    assert!(env.wait_engine_exit(stopped).await.success());
}

async fn wait_for_mask_service(env: &TestEnv, ready: bool) -> serde_json::Value {
    use std::time::{Duration, Instant};
    let end = Instant::now() + Duration::from_secs(45);
    loop {
        let out = env.navak(&["engine", "status", "--json"]);
        if out.status.success()
            && let Ok(data) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
            && data["running"] == true
            && (data["status"]["session_service"] != false) == ready
        {
            return data;
        }
        assert!(Instant::now() < end, "engine status did not change");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn assert_fingerprints_mask(
    client: &navak_ipc::Client,
    value: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut events = client.events();
    client.subscribe_engine().await?;
    let state = next_event(&mut events, &mut Vec::new(), fingerprints).await;
    let known: Fingerprints = serde_json::from_value(state.fingerprints.0)?;
    let ranges = known.find_ranges(value);
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0], 0..value.len());
    Ok(())
}
