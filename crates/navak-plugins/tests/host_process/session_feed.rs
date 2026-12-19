use super::*;

#[test]
fn message_channel_matches_the_signed_permission_and_propagates_one_receipt() -> TestResult {
    let home = tempfile::tempdir()?;
    let key = navak_update::testing::TestKey::generate()?;
    let component = component::guest_module(include_str!("session_send.wat"))?;
    let package = |permissions: &str| -> TestResult<Vec<u8>> {
        let manifest = format!(
            "{}\n[permissions]\n{permissions}\n",
            std::str::from_utf8(commands::MANIFEST)?
        );
        let payload = navak_plugins::encode_payload(&[
            (navak_plugins::MANIFEST_FILE, manifest.as_bytes()),
            (navak_plugins::WASM_FILE, &component),
        ])?;
        Ok(navak_plugins::seal(&payload, &key.sign(&payload))?)
    };
    let rights = package("send_to_session=true")?;
    let read_only = package("read_session=true")?;
    let selected = "11111111-1111-4111-8111-111111111111";
    let execute = json!({"action":"run_command","command":"check","args":json!({"session":selected}).to_string()});
    let run = |archive: &[u8], version, frames: &[Value]| {
        child(
            &package_requests_version(archive, "palette", "tester", &key, frames, version)?,
            home.path(),
        )
    };
    let result = run(
        &rights,
        5,
        &[
            json!({"action":"activate"}),
            execute.clone(),
            json!("denied"),
            json!("queued"),
            json!({"action":"close"}),
        ],
    )?;
    assert!(result.status.success() && result.stderr.is_empty());
    let replies = messages(&result.stdout)?;
    assert_eq!(replies.len(), 6);
    assert_eq!(
        replies[2],
        json!({"kind":"send_to_session","session":"22222222-2222-4222-8222-222222222222","text":"wrong"})
    );
    assert_eq!(
        replies[3],
        json!({"kind":"send_to_session","session":selected,"text":"hello"})
    );
    assert_eq!(replies[4], json!({"kind":"command_finished"}));
    assert_eq!(replies[5], json!({"kind":"closed"}));
    for (archive, version) in [(&rights, 4), (&rights, 2), (&read_only, 5)] {
        let refused = run(archive, version, &[])?;
        assert!(!refused.status.success() && refused.stdout.is_empty());
    }
    let without_write = run(&read_only, 4, &[json!({"action":"activate"}), execute])?;
    assert!(!without_write.status.success());
    assert!(
        messages(&without_write.stdout)?
            .iter()
            .all(|r| r["kind"] != "send_to_session")
    );
    Ok(())
}

#[test]
fn session_feed_waits_for_publication_and_requires_a_reviewed_component() -> TestResult {
    let home = tempfile::tempdir()?;
    let key = navak_update::testing::TestKey::generate()?;
    let component = component::guest_module(include_str!("session_feed.wat"))?;
    let package = |permissions: &str| -> TestResult<Vec<u8>> {
        let manifest = format!(
            "{}\n[permissions]\n{permissions}\n",
            std::str::from_utf8(commands::MANIFEST)?
        );
        let payload = navak_plugins::encode_payload(&[
            (navak_plugins::MANIFEST_FILE, manifest.as_bytes()),
            (navak_plugins::WASM_FILE, &component),
        ])?;
        Ok(navak_plugins::seal(&payload, &key.sign(&payload))?)
    };
    let rights = package("read_session=true")?;
    let session = "11111111-1111-4111-8111-111111111111";
    let render = json!({"action":"render_panel","panel":"count","state":json!({"session":session}).to_string()});
    let run = |archive: &[u8], version: u8, frames: &[Value]| {
        let input = package_requests_version(archive, "palette", "tester", &key, frames, version)?;
        child(&input, home.path())
    };
    for (ack, expected) in [(true, "[]"), (false, "denied")] {
        let frames = [
            json!({"action":"activate"}),
            render.clone(),
            json!({"status":"page","json":"[]"}),
            json!(u8::from(ack)),
            json!({"action":"close"}),
        ];
        let result = run(&rights, 4, &frames)?;
        assert!(result.status.success() && result.stderr.is_empty());
        let replies = messages(&result.stdout)?;
        assert_eq!(replies[2], json!({"kind":"read_session","session":session}));
        assert_eq!(replies[3], json!({"kind":"feed_buffered"}));
        assert_eq!(replies[4]["panel"]["root"]["text"], expected);
        assert_eq!(replies[5], json!({"kind":"closed"}));
    }
    for (archive, version) in [
        (&rights, 2),
        (&rights, 3),
        (&package("storage=true")?, 4),
        (&package("read_session=true\nsend_to_session=true")?, 4),
    ] {
        let refused = run(archive, version, &[])?;
        assert!(!refused.status.success() && refused.stdout.is_empty());
    }
    Ok(())
}

#[cfg(all(windows, feature = "installed-storage"))]
#[test]
#[ignore = "requires the matching CLI, engine and plugin host in NAVAK_PLUGIN_FEED_BIN"]
fn installed_session_feed_reads_only_the_owners_selected_conversation() -> TestResult {
    installed_session_case(false)
}

#[cfg(all(windows, feature = "installed-storage"))]
#[test]
#[ignore = "requires matching CLI, engine, plugin host and examples/fake_codex in NAVAK_PLUGIN_FEED_BIN"]
fn installed_command_sends_once_to_the_selected_session_through_its_queue() -> TestResult {
    installed_session_case(true)
}

#[cfg(all(windows, feature = "installed-storage"))]
fn installed_session_case(sending: bool) -> TestResult {
    use navak_core::model::{AgentKind, NewSession, SessionClass};
    let case = tempfile::tempdir()?;
    let bin = std::env::var_os("NAVAK_PLUGIN_FEED_BIN").ok_or("missing disposable installation")?;
    let project = tempfile::Builder::new()
        .prefix("navak-plugin-project-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    std::fs::create_dir(project.path().join(".git"))?;
    let home = case.path().join("home");
    std::fs::create_dir_all(home.join("data"))?;
    std::fs::create_dir_all(home.join("config"))?;
    let cwd = project
        .path()
        .to_str()
        .ok_or("invalid fixture path")?
        .to_owned();
    let mut db = navak_store::Db::open(home.join("data/navak.db"))?;
    let mut rows = Vec::new();
    for (thread, text) in [
        (
            "11111111-1111-4111-8111-111111111111",
            "First fixture answer",
        ),
        (
            "22222222-2222-4222-8222-222222222222",
            "Second fixture answer",
        ),
    ] {
        let row = db.create_session(&NewSession {
            agent: AgentKind::Codex,
            cwd: cwd.clone(),
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
            provider: None,
        })?;
        if !sending {
            db.set_agent_session_id(&row.id, thread)?;
        }
        rows.push(json!({"session":row.id,"created":row.created_at,"thread":thread,"text":text,"cwd":cwd}));
    }
    drop(db);
    let other = rows[1]["session"]
        .as_str()
        .ok_or("missing second session")?;
    let (module, permission) = if sending {
        (include_str!("session_send.wat"), "send_to_session")
    } else {
        (include_str!("session_feed.wat"), "read_session")
    };
    let source = module.replace("22222222-2222-4222-8222-222222222222", other);
    let wasm = component::guest_module(&source)?;
    let key = navak_update::testing::TestKey::generate()?;
    let manifest = format!(
        "{}\n[[panels]]\nid='foreign'\ntitle='Other'\n[permissions]\n{permission}=true\n",
        std::str::from_utf8(commands::MANIFEST)?
    );
    let payload = navak_plugins::encode_payload(&[
        (navak_plugins::MANIFEST_FILE, manifest.as_bytes()),
        (navak_plugins::WASM_FILE, &wasm),
    ])?;
    std::fs::write(
        case.path().join("fixture.navakplugin"),
        navak_plugins::seal(&payload, &key.sign(&payload))?,
    )?;
    std::fs::write(
        home.join("config/plugins.toml"),
        format!(
            "[[publishers]]\nid='tester'\npublic_key='{}'\n",
            key.public_base64()
        ),
    )?;
    std::fs::write(case.path().join("rows.json"), serde_json::to_vec(&rows)?)?;
    let runner =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host_process/installed-feed.cjs");
    let status = navak_win::spawn::command("node")
        .arg(runner)
        .arg(case.path())
        .arg(bin)
        .arg(if sending { "send" } else { "read" })
        .status()?;
    assert!(status.success());
    Ok(())
}
