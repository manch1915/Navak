use super::*;
use navak_update::testing::TestKey;
use std::fs;

pub(super) fn package(key: &TestKey, manifest: &[u8], wasm: &[u8]) -> Vec<u8> {
    let entries = [
        (navak_plugins::MANIFEST_FILE, manifest),
        (navak_plugins::WASM_FILE, wasm),
    ];
    let payload = navak_plugins::encode_payload(&entries).unwrap();
    navak_plugins::seal(&payload, &key.sign(&payload)).unwrap()
}

pub(super) async fn target(service: &Plugins, request: PluginRequest) -> PluginInfo {
    match service.apply(request).await.unwrap() {
        PluginResult::Package { plugin } => plugin,
        _ => panic!("expected one plugin"),
    }
}

#[tokio::test]
async fn reinstall_repairs_legacy_key_metadata_and_a_damaged_archive() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate().unwrap();
    fs::write(
        dir.path().join("plugins.toml"),
        format!(
            "[[publishers]]\nid='navak-example'\npublic_key='{}'",
            key.public_base64()
        ),
    )
    .unwrap();
    let service = Plugins::new(
        Store::open(dir.path().join("engine.db")).unwrap(),
        dir.path(),
        crate::secrets::Masking::detached(),
    );
    let file = dir.path().join("hello.navakplugin");
    let archive = package(
        &key,
        include_bytes!("../../../../examples/plugins/hello/plugin.toml"),
        b"\0asm\x0d\0\x01\0",
    );
    fs::write(&file, &archive).unwrap();
    let path = file.to_str().unwrap();
    let inspect = || PluginRequest::Inspect {
        path: path.to_owned(),
    };
    let install = |review| PluginRequest::Install {
        path: path.to_owned(),
        review,
    };
    let preview = target(&service, inspect()).await;
    target(&service, install(preview.review)).await;
    for missing_key in [true, false] {
        let old = service.existing("hello".into()).await.unwrap().unwrap();
        service
            .store
            .call(move |db| {
                let revision = if missing_key {
                    let mut record: serde_json::Value = serde_json::from_str(&old.record).unwrap();
                    record.as_object_mut().unwrap().remove("signing_key");
                    db.set_plugin_record("hello", &old.revision, &record.to_string())?
                } else {
                    db.install_plugin(
                        "hello",
                        Some(&old.revision),
                        &old.digest,
                        &old.record,
                        b"damaged",
                    )?
                };
                assert!(revision.is_some());
                Ok(())
            })
            .await
            .unwrap();
        let preview = target(&service, inspect()).await;
        assert!(!preview.installed);
        let fixed = target(&service, install(preview.review)).await;
        assert!(fixed.installed && fixed.trusted);
        let verified = target(&service, inspect()).await;
        assert!(verified.installed && verified.trusted);
        assert_eq!(
            target(&service, install(verified.review)).await.review,
            fixed.review
        );
    }
}

async fn exercise(wasm: &[u8]) {
    let area = tempfile::tempdir().unwrap();
    let config = area.path();
    let trusted = TestKey::generate().unwrap();
    fs::write(
        config.join("plugins.toml"),
        format!(
            "[[publishers]]\nid = 'navak-example'\npublic_key = '{}'\n",
            trusted.public_base64()
        ),
    )
    .unwrap();
    let db_path = area.path().join("engine.db");
    let store = Store::open(&db_path).unwrap();
    let service = Plugins::new(store, config, crate::secrets::Masking::detached());
    let source = area.path().join("hello.navakplugin");
    let original = package(
        &trusted,
        include_bytes!("../../../../examples/plugins/hello/plugin.toml"),
        wasm,
    );
    fs::write(&source, &original).unwrap();
    let path = source.to_str().unwrap().to_owned();
    let PluginResult::Package { plugin } = service
        .apply(PluginRequest::Inspect { path: path.clone() })
        .await
        .unwrap()
    else {
        panic!("missing preview")
    };
    assert_eq!(plugin.id, "hello");
    assert!(!plugin.installed && !plugin.enabled && plugin.operations.is_empty());
    let review = plugin.review;
    assert!(
        matches!(service.apply(PluginRequest::List { after: None }).await.unwrap(),
        PluginResult::Page { plugins, next_after: None } if plugins.is_empty())
    );
    let install = PluginRequest::Install {
        path: path.clone(),
        review: review.clone(),
    };
    let changed = package(
        &trusted,
        include_bytes!("../../../../examples/plugins/hello/plugin.toml"),
        b"\0asm\x0d\0\x01\0changed",
    );
    fs::write(&source, changed).unwrap();
    assert_eq!(
        service.apply(install.clone()).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    fs::write(&source, &original).unwrap();
    let PluginResult::Package { plugin: installed } = service.apply(install).await.unwrap() else {
        panic!("missing installed plugin")
    };
    assert!(installed.installed && !installed.enabled);
    fs::remove_file(&source).unwrap();
    drop(service);
    // The selected file is gone. Reopen the actual database and enable the signed
    // bytes that were reviewed, using the trust list still present in settings.
    let reopened = Plugins::new(
        Store::open(&db_path).unwrap(),
        config,
        crate::secrets::Masking::detached(),
    );
    let change = |review: &str, enabled| PluginRequest::SetEnabled {
        id: "hello".into(),
        review: review.to_owned(),
        enabled,
    };
    let PluginResult::Package { plugin: enabled } = reopened
        .apply(change(&installed.review, true))
        .await
        .unwrap()
    else {
        panic!("missing grant")
    };
    assert!(enabled.enabled);
    let declared = |review: &str| PluginRequest::ListPanels {
        id: "hello".into(),
        review: review.into(),
    };
    assert_eq!(
        reopened
            .apply(declared(&installed.review))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let current = target(&reopened, declared(&enabled.review)).await;
    assert_eq!(
        current.panels,
        vec![("greeting".to_owned(), "Greeting".to_owned())]
    );
    reopened.masking.learn("Greeting");
    assert!(
        !target(&reopened, declared(&enabled.review))
            .await
            .panels
            .iter()
            .any(|(_, title)| title.contains("Greeting"))
    );

    assert_eq!(
        reopened
            .apply(change(&installed.review, false))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let update = std::str::from_utf8(include_bytes!(
        "../../../../examples/plugins/hello/plugin.toml"
    ))
    .unwrap()
    .replace("version = \"0.1.0\"", "version = \"0.1.1\"");
    fs::write(&source, package(&trusted, update.as_bytes(), wasm)).unwrap();
    assert!(
        matches!(reopened.apply(PluginRequest::Inspect {path: path.clone()}).await.unwrap(),
        PluginResult::Package {plugin} if !plugin.installed && plugin.trusted && plugin.enabled_after_install == Some(true))
    );
    fs::write(config.join("plugins.toml"), "publishers = []").unwrap();
    assert!(
        matches!(reopened.apply(PluginRequest::List {after:None}).await.unwrap(),
        PluginResult::Page {plugins,..} if plugins.len()==1 && !plugins[0].trusted && !plugins[0].enabled)
    );
    let selected_command = PluginRequest::RunCommand {
        id: "hello".into(),
        review: enabled.review.clone(),
        command: "check".into(),
    };
    assert_eq!(
        reopened
            .apply(selected_command.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let PluginResult::Package { plugin: disabled } = reopened
        .apply(change(&enabled.review, false))
        .await
        .unwrap()
    else {
        panic!("missing disabled plugin")
    };
    assert!(!disabled.enabled);
    fs::write(
        config.join("plugins.toml"),
        format!(
            "[[publishers]]\nid = 'navak-example'\npublic_key = '{}'\n",
            trusted.public_base64()
        ),
    )
    .unwrap();
    assert_eq!(
        reopened.apply(selected_command).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    fs::write(config.join("plugins.toml"), "publishers = []").unwrap();
    assert!(
        reopened
            .apply(change(&disabled.review, true))
            .await
            .is_err()
    );
    let stored = reopened.existing("hello".into()).await.unwrap().unwrap();
    assert!(!record(&stored).unwrap().enabled);
    assert_eq!(
        reopened
            .store
            .call(move |db| db.plugin_archive("hello", &stored.revision))
            .await
            .unwrap(),
        Some(original)
    );
}

#[tokio::test]
async fn installed_storage_follows_the_owner_decision_and_current_trust_file() {
    use navak_plugins::storage::StorageError;
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate().unwrap();
    let config = dir.path().join("plugins.toml");
    fs::write(
        &config,
        format!(
            "[[publishers]]\nid='navak-example'\npublic_key='{}'",
            key.public_base64()
        ),
    )
    .unwrap();
    let service = Plugins::new(
        Store::open(dir.path().join("engine.db")).unwrap(),
        dir.path(),
        crate::secrets::Masking::detached(),
    );
    let path = dir.path().join("hello.navakplugin");
    let manifest = include_str!("../../../../examples/plugins/hello/plugin.toml");
    let manifest = format!("{manifest}\n[permissions]\nstorage = true\n");
    fs::write(
        &path,
        package(&key, manifest.as_bytes(), b"\0asm\x0d\0\x01\0"),
    )
    .unwrap();
    let path = path.to_str().unwrap().to_owned();
    let preview = target(&service, PluginRequest::Inspect { path: path.clone() }).await;
    let installed = target(
        &service,
        PluginRequest::Install {
            path,
            review: preview.review,
        },
    )
    .await;
    let revision = service
        .existing("hello".into())
        .await
        .unwrap()
        .unwrap()
        .revision;
    assert_eq!(
        service
            .installed_storage("hello", &revision, || true)
            .unwrap_err(),
        StorageError::Denied
    );
    let enabled = target(
        &service,
        PluginRequest::SetEnabled {
            id: "hello".into(),
            review: installed.review,
            enabled: true,
        },
    )
    .await;
    let revision = service
        .existing("hello".into())
        .await
        .unwrap()
        .unwrap()
        .revision;
    let storage = service
        .installed_storage("hello", &revision, || true)
        .unwrap();
    storage.set("fixture".into(), "test".into()).unwrap();
    let trusted = fs::read(&config).unwrap();
    fs::write(&config, "publishers = []").unwrap();
    assert_eq!(storage.get("fixture".into()), Err(StorageError::Denied));
    fs::write(&config, trusted).unwrap();
    assert_eq!(storage.get("fixture".into()), Err(StorageError::Denied));
    let storage = service
        .installed_storage("hello", &revision, || true)
        .unwrap();
    let disabled = target(
        &service,
        PluginRequest::SetEnabled {
            id: "hello".into(),
            review: enabled.review,
            enabled: false,
        },
    )
    .await;
    assert_eq!(
        storage.set("fixture".into(), "updated".into()),
        Err(StorageError::Denied)
    );
    target(
        &service,
        PluginRequest::SetEnabled {
            id: "hello".into(),
            review: disabled.review,
            enabled: true,
        },
    )
    .await;
    assert_eq!(storage.get("fixture".into()), Err(StorageError::Denied));
    let current = service.existing("hello".into()).await.unwrap().unwrap();
    assert_eq!(
        service
            .installed_storage("hello", &current.revision, || true)
            .unwrap()
            .get("fixture".into())
            .unwrap()
            .as_deref(),
        Some("test")
    );
}

#[tokio::test]
async fn a_reviewed_plugin_survives_reopen_and_cannot_use_a_changed_trust_list() {
    exercise(b"\0asm\x0d\0\x01\0").await;
}

#[tokio::test]
async fn metadata_of_a_maximum_size_valid_manifest_fits_the_installation_record() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate().unwrap();
    fs::write(
        dir.path().join("plugins.toml"),
        format!(
            "[[publishers]]\nid='navak-example'\npublic_key='{}'",
            key.public_base64()
        ),
    )
    .unwrap();
    let template = include_str!("../../../../examples/plugins/hello/plugin.toml");
    let suffix = "a".repeat(navak_plugins::MAX_MANIFEST_BYTES - template.len() - 1);
    let version = format!("0.1.0+{suffix}");
    let manifest = template.replacen(
        "version = \"0.1.0\"",
        &format!("version = \"{version}\""),
        1,
    );
    assert_eq!(manifest.len(), navak_plugins::MAX_MANIFEST_BYTES);
    let file = dir.path().join("long.navakplugin");
    let bytes = package(&key, manifest.as_bytes(), b"\0asm\x0d\0\x01\0");
    fs::write(&file, bytes).unwrap();
    let store = Store::open(dir.path().join("test.db")).unwrap();
    let service = Plugins::new(store, dir.path(), crate::secrets::Masking::detached());
    let path = file.to_str().unwrap().to_owned();
    let PluginResult::Package { plugin } = service
        .apply(PluginRequest::Inspect { path: path.clone() })
        .await
        .unwrap()
    else {
        panic!("missing inspected manifest")
    };
    assert_eq!(plugin.version, version);
    assert!(
        matches!(service.apply(PluginRequest::Install{path,review:plugin.review}).await.unwrap(), PluginResult::Package{plugin} if plugin.installed)
    );
}

#[tokio::test]
#[ignore = "requires the compiled Hello component in NAVAK_HELLO_WASM"]
async fn the_engine_installs_the_built_signed_hello() {
    let wasm =
        fs::read(std::env::var_os("NAVAK_HELLO_WASM").expect("set NAVAK_HELLO_WASM")).unwrap();
    assert!(wasm.starts_with(b"\0asm\x0d\0\x01\0"));
    exercise(&wasm).await;
}

async fn expect_error(service: &Plugins, request: PluginRequest, code: ErrorCode) {
    assert_eq!(service.apply(request).await.unwrap_err().code, code);
}

async fn install_fixture(service: &Plugins, source: &std::path::Path) -> PluginInfo {
    let path = source.to_str().unwrap().to_owned();
    let inspected = target(service, PluginRequest::Inspect { path: path.clone() }).await;
    target(
        service,
        PluginRequest::Install {
            path,
            review: inspected.review,
        },
    )
    .await
}

#[tokio::test]
#[ignore = "run via host_process::commands::engine_disables_the_trapping_signed_revision"]
async fn three_guest_failures_disable_only_the_running_installation() {
    let dir = tempfile::tempdir().unwrap();
    let trust = dir.path().join("plugins.toml");
    let key = TestKey::generate().unwrap();
    let trusted = format!(
        "[[publishers]]\nid='navak-example'\npublic_key='{}'",
        key.public_base64()
    );
    fs::write(&trust, &trusted).unwrap();
    let source = dir.path().join("hello.navakplugin");
    let wasm = fs::read(std::env::var_os("NAVAK_HELLO_WASM").unwrap()).unwrap();
    let manifest = include_str!("../../../../examples/plugins/hello/plugin.toml");
    // The host accepts both declared panels. The real Hello guest returns an
    // ordinary WIT error for the second and a greeting for the first.
    let manifest = format!("{manifest}\n[[panels]]\nid='other'\ntitle='Other'\n");
    fs::write(&source, package(&key, manifest.as_bytes(), &wasm)).unwrap();
    let open = || {
        Plugins::new(
            Store::open(dir.path().join("engine.db")).unwrap(),
            dir.path(),
            crate::secrets::Masking::detached(),
        )
    };
    let service = open();
    let installed = install_fixture(&service, &source).await;
    let enable = |review| PluginRequest::SetEnabled {
        id: "hello".into(),
        review,
        enabled: true,
    };
    let enabled = target(&service, enable(installed.review.clone())).await;
    let render = |review: &str, panel: &str| PluginRequest::RenderPanel {
        id: "hello".into(),
        review: review.into(),
        panel: panel.into(),
    };
    for _ in 0..3 {
        expect_error(
            &service,
            render(&installed.review, "other"),
            ErrorCode::Conflict,
        )
        .await;
        expect_error(
            &service,
            render(&enabled.review, "undeclared"),
            ErrorCode::Conflict,
        )
        .await;
    }
    fs::write(&trust, "publishers=[]").unwrap();
    expect_error(
        &service,
        render(&enabled.review, "other"),
        ErrorCode::Conflict,
    )
    .await;
    fs::write(&trust, &trusted).unwrap();
    for _ in 0..3 {
        expect_error(
            &service,
            render(&enabled.review, "other"),
            ErrorCode::Unavailable,
        )
        .await;
    }
    assert!(matches!(
        service
            .apply(render(&enabled.review, "greeting"))
            .await
            .unwrap(),
        PluginResult::Panel { .. }
    ));
    let command_wasm = fs::read(std::env::var_os("NAVAK_PLUGIN_TRAP_WASM").unwrap()).unwrap();
    let next_manifest = format!("{manifest}\n[[commands]]\nid='check'\ntitle='Check'\n");
    fs::write(
        &source,
        package(&key, next_manifest.as_bytes(), &command_wasm),
    )
    .unwrap();
    let enabled = install_fixture(&service, &source).await;
    assert!(enabled.enabled);
    let crash = |review: &str| PluginRequest::RunCommand {
        id: "hello".into(),
        review: review.into(),
        command: "check".into(),
    };
    for _ in 0..2 {
        expect_error(&service, crash(&enabled.review), ErrorCode::Unavailable).await;
        assert!(matches!(
            service
                .apply(render(&enabled.review, "greeting"))
                .await
                .unwrap(),
            PluginResult::Panel { .. }
        ));
    }
    drop(service);
    let service = open();
    expect_error(&service, crash(&enabled.review), ErrorCode::Unavailable).await;
    let PluginResult::Page { plugins, .. } = service
        .apply(PluginRequest::List { after: None })
        .await
        .unwrap()
    else {
        panic!("no list")
    };
    assert_eq!(plugins.len(), 1);
    let off = &plugins[0];
    assert!(!off.enabled);
    assert_eq!(off.digest, enabled.digest);
    assert_ne!(off.review, enabled.review);
    for review in [&enabled.review, &off.review] {
        expect_error(&service, render(review, "greeting"), ErrorCode::Conflict).await;
    }
    fs::write(&trust, "publishers=[]").unwrap();
    assert!(service.apply(enable(off.review.clone())).await.is_err());
    fs::write(&trust, &trusted).unwrap();
    let resumed = target(&service, enable(off.review.clone())).await;
    assert!(resumed.enabled);
    expect_error(&service, crash(&resumed.review), ErrorCode::Unavailable).await;
    assert!(matches!(
        service
            .apply(render(&resumed.review, "greeting"))
            .await
            .unwrap(),
        PluginResult::Panel { .. }
    ));
}
