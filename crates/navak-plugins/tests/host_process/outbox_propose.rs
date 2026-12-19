use super::*;

#[test]
fn signed_proposal_returns_only_a_pending_card_id_during_its_command() -> TestResult {
    let dir = tempfile::tempdir()?;
    let key = navak_update::testing::TestKey::generate()?;
    let wasm = component::guest_module(include_str!("outbox_propose.wat"))?;
    let package = |rights: &str| -> TestResult<Vec<u8>> {
        let manifest = format!(
            "{}\n[permissions]\n{rights}\n",
            std::str::from_utf8(commands::MANIFEST)?
        );
        let payload = navak_plugins::encode_payload(&[
            (navak_plugins::MANIFEST_FILE, manifest.as_bytes()),
            (navak_plugins::WASM_FILE, &wasm),
        ])?;
        Ok(navak_plugins::seal(&payload, &key.sign(&payload))?)
    };
    let run = |archive: &[u8], version, frames: &[Value]| {
        child(
            &package_requests_version(archive, "palette", "tester", &key, frames, version)?,
            dir.path(),
        )
    };
    let approved = package("outbox_propose=true")?;
    let read_only = package("read_session=true")?;
    let activate = json!({"action":"activate"});
    let panel = json!({"action":"render_panel","panel":"count","state":"{}"});
    let cmd = json!({"action":"run_command","command":"check"});
    let close = json!({"action":"close"});
    let held = json!({"status":"held","id":"33333333-3333-4333-8333-333333333333"});
    let result = run(
        &approved,
        7,
        &[
            activate.clone(),
            panel.clone(),
            cmd.clone(),
            held,
            panel.clone(),
            close.clone(),
        ],
    )?;
    assert!(result.status.success() && result.stderr.is_empty());
    let replies = messages(&result.stdout)?;
    let kinds: Vec<_> = replies
        .iter()
        .filter_map(|value| value["kind"].as_str())
        .collect();
    assert_eq!(
        kinds,
        [
            "ready",
            "commands",
            "panel",
            "outbox_propose",
            "command_finished",
            "panel",
            "closed"
        ]
    );
    let request = &replies[3]["request"];
    assert_eq!(request["kind"], "artifact_publish");
    assert_eq!(request["summary"], "Review file");
    let payload: Value =
        serde_json::from_str(request["payload_json"].as_str().ok_or("missing payload")?)?;
    assert_eq!(payload["artifact_id"], "art-1111111111111111");
    assert_eq!(payload["version"], 1);
    assert_eq!(payload["operation"], "22222222-2222-4222-8222-222222222222");
    assert_eq!(replies[2]["panel"]["root"]["text"], "denied");
    assert_eq!(replies[5]["panel"]["root"]["text"], "denied");

    for answer in [
        None,
        Some(json!({"status":"denied"})),
        Some(json!({"status":"limit"})),
        Some(json!({"status":"unavailable"})),
        Some(json!({"status":"held","id":"invalid"})),
    ] {
        let mut frames = vec![activate.clone(), cmd.clone()];
        frames.extend(answer);
        let result = run(&approved, 7, &frames)?;
        assert!(!result.status.success() && result.stderr.is_empty());
        let replies = messages(&result.stdout)?;
        assert_eq!(
            replies
                .iter()
                .filter(|r| r["kind"] == "outbox_propose")
                .count(),
            1
        );
        assert!(!replies.iter().any(|r| r["kind"] == "command_finished"));
    }
    let denied = run(&read_only, 4, &[activate, cmd])?;
    assert!(!denied.status.success() && denied.stderr.is_empty());
    assert!(
        !messages(&denied.stdout)?
            .iter()
            .any(|r| r["kind"] == "outbox_propose")
    );
    for (archive, version) in [(&approved, 6), (&read_only, 7)] {
        let result = run(archive, version, &[])?;
        assert!(!result.status.success() && result.stdout.is_empty() && result.stderr.is_empty());
    }
    Ok(())
}
