use super::*;

fn counter() -> TestResult<Vec<u8>> {
    let body = r#"
    (call $get (i32.const 96) (i32.const 2) (i32.const 112))
    (if (i32.load8_u (i32.const 112)) (then unreachable))
    (if (i32.load8_u (i32.const 116))
      (then
        (if (i32.ne (i32.load (i32.const 124)) (i32.const 1)) (then unreachable))
        (if (i32.ne (i32.load8_u (i32.load (i32.const 120))) (i32.const 49)) (then unreachable))
        (i32.store8 (i32.const 100) (i32.const 50)))
      (else (i32.store8 (i32.const 100) (i32.const 49))))
    (call $set (i32.const 96) (i32.const 2) (i32.const 100) (i32.const 1) (i32.const 112))
    (if (i32.load8_u (i32.const 112)) (then unreachable))
    (return (i32.const 0))
    "#;
    let source = include_str!("../../src/wasmtime_runtime/fixture.wat")
        .replace(";; test command body", body);
    component::guest_module(&source)
}

fn archive(key: &navak_update::testing::TestKey, rights: &str) -> TestResult<Vec<u8>> {
    let manifest = format!(
        "{}\n[permissions]\n{rights}\n",
        std::str::from_utf8(commands::MANIFEST)?
            .replace("id = \"palette\"", "id = \"storage-fixture\"")
    );
    let payload = navak_plugins::encode_payload(&[
        (navak_plugins::MANIFEST_FILE, manifest.as_bytes()),
        (navak_plugins::WASM_FILE, &counter()?),
    ])?;
    Ok(navak_plugins::seal(&payload, &key.sign(&payload))?)
}

#[test]
fn a_verified_storage_guest_uses_only_the_bound_parent_channel() -> TestResult {
    let home = tempfile::tempdir()?;
    let key = navak_update::testing::TestKey::generate()?;
    let bytes = archive(&key, "storage=true")?;
    let calls = [
        json!({"action":"activate"}),
        json!({"action":"run_command","command":"check"}),
        json!({"status":"value","value":null}),
        json!({"status":"stored"}),
        json!({"action":"close"}),
    ];
    let input = |bytes: &[u8], version: u8| {
        package_requests_version(bytes, "storage-fixture", "tester", &key, &calls, version)
    };
    let result = child(&input(&bytes, 2)?, home.path())?;
    assert!(result.status.success() && result.stderr.is_empty());
    let replies = messages(&result.stdout)?;
    assert_eq!(replies.len(), 6);
    assert_eq!(replies[0], json!({"kind":"ready"}));
    assert_eq!(
        replies[2],
        json!({"kind":"storage","call":{"op":"get","key":"hi"}})
    );
    assert_eq!(
        replies[3],
        json!({"kind":"storage","call":{"op":"set","key":"hi","value":"1"}})
    );
    assert_eq!(replies[4], json!({"kind":"command_finished"}));
    assert_eq!(replies[5], json!({"kind":"closed"}));
    for wire in [
        input(&bytes, 1)?,
        input(&archive(&key, "storage=true\nsend_to_session=true")?, 2)?,
    ] {
        let refused = child(&wire, home.path())?;
        assert!(!refused.status.success() && refused.stdout.is_empty());
    }
    Ok(())
}

#[cfg(all(windows, feature = "installed-storage"))]
#[test]
#[ignore = "requires matching engine, CLI and window beside the plugin host"]
fn the_normal_palette_persists_private_storage_between_signed_host_processes() -> TestResult {
    let case = tempfile::tempdir()?;
    let bin = std::env::var_os("NAVAK_PALETTE_TEST_BIN")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            Path::new(env!("CARGO_BIN_EXE_navak-plugin-host"))
                .parent()
                .map(Path::to_owned)
        })
        .ok_or("missing installation directory")?;
    let key = navak_update::testing::TestKey::generate()?;
    std::fs::write(
        case.path().join("storage-fixture.navakplugin"),
        archive(&key, "storage=true")?,
    )?;
    let cfg = case.path().join("home/config");
    std::fs::create_dir_all(&cfg)?;
    std::fs::write(
        cfg.join("plugins.toml"),
        format!(
            "[[publishers]]\nid='tester'\npublic_key='{}'\n",
            key.public_base64()
        ),
    )?;
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host_process/palette-window.ps1");
    let status = navak_win::spawn::command("powershell.exe")
        .current_dir(case.path())
        .env(
            "PSModuleAnalysisCachePath",
            case.path().join("powershell-module-cache"),
        )
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(script)
        .arg(case.path())
        .arg(bin)
        .arg("-PrivateStorage")
        .status()?;
    assert!(status.success());
    let mut db = navak_store::Db::open(case.path().join("home/data/navak.db"))?;
    let row = db
        .plugin_record("storage-fixture")?
        .ok_or("installed record missing")?;
    let record: navak_plugins::PluginRecord = serde_json::from_str(&row.record)?;
    assert!(!record.enabled);
    let scope = navak_store::plugins::PluginStorageScope {
        id: record.id,
        revision: row.revision,
        publisher: record.publisher.to_string(),
        signing_key: record.signing_key.ok_or("signing key missing")?,
    };
    assert_eq!(
        db.plugin_storage_get(&scope, "hi", || true)?.as_deref(),
        Some("2")
    );
    Ok(())
}
