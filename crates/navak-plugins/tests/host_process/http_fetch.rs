use super::*;

#[cfg(windows)]
#[test]
#[ignore = "requires NAVAK_ENGINE_TEST_EXE and the matching packaged navak-plugin-host.exe beside it"]
fn installed_https_panel_uses_the_registered_owner_and_local_tls() -> TestResult {
    let dir = tempfile::tempdir()?;
    let module = dir.path().join("fetch.wasm");
    std::fs::write(
        &module,
        component::guest_module(include_str!("http_fetch.wat"))?,
    )?;
    let engine =
        std::env::var_os("NAVAK_ENGINE_TEST_EXE").ok_or("missing engine test executable")?;
    let test =
        "plugins::panel::installed_http::signed_https_crosses_the_host_and_stops_at_revocation";
    let out = command(engine)
        .args(["--exact", test, "--ignored", "--test-threads=1"])
        .env("NAVAK_PLUGIN_HTTP_WASM", &module)
        .current_dir(dir.path())
        .output()?;
    let stdout = String::from_utf8(out.stdout)?;
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn a_signed_https_panel_requires_its_host_and_a_final_release() -> TestResult {
    let home = tempfile::tempdir()?;
    let key = navak_update::testing::TestKey::generate()?;
    let component = component::guest_module(include_str!("http_fetch.wat"))?;
    let package = |permissions: &str| -> TestResult<Vec<u8>> {
        let manifest = format!(
            "{}\n[[panels]]\nid='blocked'\ntitle='Blocked'\n[permissions]\n{permissions}\n",
            std::str::from_utf8(commands::MANIFEST)?
        );
        let payload = navak_plugins::encode_payload(&[
            (navak_plugins::MANIFEST_FILE, manifest.as_bytes()),
            (navak_plugins::WASM_FILE, &component),
        ])?;
        Ok(navak_plugins::seal(&payload, &key.sign(&payload))?)
    };
    let run = |archive: &[u8], version, frames: &[Value]| {
        child(
            &package_requests_version(archive, "palette", "tester", &key, frames, version)?,
            home.path(),
        )
    };
    let approved = package("http_hosts=['api.example.test']")?;
    let only_read = package("read_session=true")?;
    let activate = json!({"action":"activate"});
    let close = json!({"action":"close"});
    let render = |id| json!({"action":"render_panel","panel":id,"state":"{}"});
    for (release, label) in [(1, "synthetic response"), (0, "denied")] {
        let result = run(
            &approved,
            6,
            &[
                activate.clone(),
                render("count"),
                json!({"status":"body","text":"synthetic response"}),
                json!(release),
                close.clone(),
            ],
        )?;
        assert!(result.status.success() && result.stderr.is_empty());
        let replies = messages(&result.stdout)?;
        assert_eq!(replies.len(), 6);
        assert_eq!(
            replies[2],
            json!({"kind":"http_fetch","url":"https://api.example.test/value"})
        );
        assert_eq!(replies[3], json!({"kind":"http_buffered"}));
        assert_eq!(replies[4]["panel"]["root"]["text"], label);
        assert_eq!(replies[5], json!({"kind":"closed"}));
    }
    for (archive, version, panel) in [(&approved, 6, "blocked"), (&only_read, 4, "count")] {
        let result = run(
            archive,
            version,
            &[activate.clone(), render(panel), close.clone()],
        )?;
        assert!(result.status.success() && result.stderr.is_empty());
        let replies = messages(&result.stdout)?;
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[2]["panel"]["root"]["text"], "denied");
        assert!(replies.iter().all(|r| r["kind"] != "http_fetch"));
    }
    for (archive, version) in [
        (&approved, 2),
        (&approved, 4),
        (&approved, 5),
        (&only_read, 6),
    ] {
        let result = run(archive, version, &[])?;
        assert!(!result.status.success() && result.stdout.is_empty() && result.stderr.is_empty());
    }
    Ok(())
}
