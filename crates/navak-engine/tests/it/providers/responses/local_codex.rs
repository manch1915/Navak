//! Opt-in positive provider flow using a disposable Windows profile and loopback only.

use super::*;
use navak_fake_llm::ReplyKind;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

fn powershell(script: &str) -> std::process::Output {
    let windows = std::env::var_os("SystemRoot").expect("Windows installation");
    let exe = Path::new(&windows).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    navak_win::spawn::command(exe)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .expect("local Windows observation")
}

// The provider relay is local. A third-party CLI may also try to contact unrelated
// services. Only run this opt-in check on a runner that already has loopback alone.
fn require_local_network() {
    let result = powershell(
        r#"$ErrorActionPreference='Stop'
        foreach ($nic in [Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
            if ($nic.OperationalStatus -eq 'Up' -and $nic.NetworkInterfaceType -ne 'Loopback' -and
                $nic.GetIPProperties().UnicastAddresses.Count -gt 0) { exit 2 }
        }"#,
    );
    assert!(
        result.status.success(),
        "this check needs a loopback-only Windows runner; no CLI was started"
    );
}

// Keep the same PID/creation-time identity while observing the test engine and its Codex.
async fn check_argv(client: &Client, session: &SessionId, key: &str) {
    let observed = client.resources().await.unwrap();
    let tree = observed
        .sessions
        .iter()
        .find(|s| &s.session_id == session)
        .expect("live test session");
    let mut saw_codex = false;
    for process in std::iter::once(&observed.engine).chain(tree.processes.iter().filter(|p| {
        p.name.to_ascii_lowercase().starts_with("codex") || p.name.eq_ignore_ascii_case("node.exe")
    })) {
        let started = process.created_at.expect("process creation time");
        let result = powershell(&format!(
            r#"$ErrorActionPreference='Stop'
            $p=Get-Process -Id {pid}; $null=$p.Handle
            if ($p.StartTime.ToFileTimeUtc() -ne {started}) {{ exit 2 }}
            $line=(Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}').CommandLine
            if (-not $line) {{ exit 3 }}
            $line"#,
            pid = process.pid
        ));
        assert!(
            result.status.success(),
            "could not verify the fixture process arguments"
        );
        let line = String::from_utf8_lossy(&result.stdout);
        assert!(!line.contains(key), "fixture key in process arguments");
        if process.pid == observed.engine.pid {
            assert!(line.contains("--foreground"), "unexpected engine");
        } else {
            saw_codex |= line.contains("app-server");
        }
    }
    assert!(saw_codex, "no session app-server command line was observed");
}

fn check_files(dir: &Path, key: &str, wide: &[u8]) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(
            meta.file_attributes() & 0x400,
            0,
            "unexpected reparse point in fixture"
        );
        if meta.is_dir() {
            check_files(&path, key, wide);
        } else {
            let data = std::fs::read(&path).expect("read every fixture file after shutdown");
            assert!(
                !data.windows(key.len()).any(|part| part == key.as_bytes())
                    && !data.windows(wide.len()).any(|part| part == wide),
                "fixture key in stored data or logs"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real Codex, loopback-only Windows runner and a ready standard Windows sandbox"]
async fn local_responses_tool_and_resume() {
    require_local_network();
    let _serial = common::credential_test_lock().await;
    let mut env = TestEnv::new("local-codex-responses");
    env.isolate_claude();
    configure_fixture_sandbox(&env);
    let cli = navak_agents::codex::locate(None).expect("installed Codex CLI");
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.into(),
        cli.display().to_string(),
    ));
    let user = env.home().join("user");
    let mut parts = user.components();
    let Some(std::path::Component::Prefix(drive)) = parts.next() else {
        panic!("fixture must be on a local drive");
    };
    let (std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter)) = drive.kind()
    else {
        panic!("fixture must be on a local drive");
    };
    env.extra_env
        .push(("HOMEDRIVE".into(), format!("{}:", char::from(letter))));
    env.extra_env
        .push(("HOMEPATH".into(), parts.as_path().display().to_string()));
    for (variable, name) in [
        ("USERPROFILE", "user"),
        ("HOME", "user"),
        ("APPDATA", "user/AppData/Roaming"),
        ("LOCALAPPDATA", "user/AppData/Local"),
        ("TEMP", "user/AppData/Local/Temp"),
        ("TMP", "user/AppData/Local/Temp"),
        ("CODEX_HOME", "empty-codex"),
        ("CLAUDE_CONFIG_DIR", "empty-claude"),
    ] {
        let dir = env.home().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        env.extra_env
            .push((variable.into(), dir.display().to_string()));
    }
    let key = random_key();
    let api = FakeLlm::start(Options {
        key: Some(key.clone()),
        models: vec!["fake-main".into()],
        command: Some("Write-Output navak-local-tool-ok".into()),
        max_tool_calls: 1,
        text: "fixture second turn".into(),
        final_text: "fixture first turn".into(),
        ..Options::default()
    })
    .await
    .unwrap();
    let index = env.start_engine().await;
    let client = env.client().await;
    let provider = client
        .providers_save(responses_draft(
            "Local fixture",
            &format!("{}/v1", api.base_url()),
            &key,
        ))
        .await
        .unwrap()
        .provider;
    let mut draft = env.new_session();
    draft.agent = AgentKind::Codex;
    draft.provider = Some(provider.id);
    draft.permission_mode = Some("auto".into());
    let id = client.create_session(draft).await.unwrap().id;
    let mut events = client.events();
    client.subscribe(Some(id.clone())).await.unwrap();
    let first = try_turn(&client, &id, &mut events, "Run the fixture's local tool.").await;
    if let Err(Some(detail)) = &first
        && detail.contains("Windows sandbox")
        && let Some(status) = ["notConfigured", "updateRequired", "unavailable"]
            .into_iter()
            .find(|status| detail.contains(*status))
    {
        assert!(
            !api.requests()
                .iter()
                .any(|r| r.reply == ReplyKind::ToolCall)
        );
        panic!("Windows sandbox is {status}; stopped before the fixture tool");
    }
    assert_eq!(first.ok().as_deref(), Some("fixture first turn"));
    assert!(api.requests().iter().any(|r| {
        r.reply == ReplyKind::FinalText
            && r.tool_output
                .as_deref()
                .is_some_and(|s| s.contains("navak-local-tool-ok"))
    }));
    let thread = client
        .session(id.clone())
        .await
        .unwrap()
        .agent_session_id
        .expect("first thread");
    check_argv(&client, &id, &key).await;
    client.sleep(id.clone()).await.unwrap();
    wait_state(&client, &id, SessionState::Asleep).await;
    let before = api.requests().len();
    assert_eq!(
        turn(
            &client,
            &id,
            &mut events,
            "Continue the same demo without tools."
        )
        .await,
        "fixture second turn"
    );
    let requests = api.requests();
    assert!(
        requests[before..]
            .iter()
            .any(|r| r.reply == ReplyKind::Text)
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.reply == ReplyKind::ToolCall)
            .count(),
        1
    );
    assert!(
        requests
            .iter()
            .filter(|r| r.method == "POST")
            .all(|r| r.path == "/v1/responses"
                && r.key == KeyCheck::Matched(KeyHeader::Bearer)
                && !r.key_elsewhere)
    );
    assert_eq!(
        client
            .session(id.clone())
            .await
            .unwrap()
            .agent_session_id
            .as_deref(),
        Some(thread.as_str())
    );
    check_argv(&client, &id, &key).await;
    client.shutdown_engine().await.unwrap();
    assert!(env.wait_engine_exit(index).await.success());
    assert!(
        std::fs::read_dir(env.home().join("data/logs"))
            .unwrap()
            .next()
            .is_some()
    );
    let wide = key
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    check_files(env.home(), &key, &wide);
}
