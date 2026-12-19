//! The local owner's real CLI and engine install a freshly signed Hello component.
use super::common::{TestEnv, stderr};
use navak_update::testing::TestKey;
use serde_json::Value;

fn render(receipt: &str) -> [&str; 7] {
    [
        "plugins",
        "render-panel",
        "hello",
        "greeting",
        "--review",
        receipt,
        "--json",
    ]
}

fn json(env: &TestEnv, args: &[&str]) -> serde_json::Result<Value> {
    let output = env.navak(args);
    assert!(output.status.success(), "{}", stderr(&output));
    serde_json::from_slice(&output.stdout)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the CLI and plugin host beside the engine and the component in NAVAK_HELLO_WASM"]
async fn the_console_installs_and_confirms_the_reviewed_hello_after_restart()
-> serde_json::Result<()> {
    let mut env = TestEnv::new("signed-plugin");
    env.isolate_claude();
    for (name, folder) in [
        ("USERPROFILE", "profile"),
        ("HOME", "profile"),
        ("APPDATA", "profile/roaming"),
        ("LOCALAPPDATA", "profile/local"),
        ("CLAUDE_CONFIG_DIR", "unused-cli"),
        ("CODEX_HOME", "unused-codex"),
    ] {
        let isolated = env.home().join(folder);
        std::fs::create_dir_all(&isolated).unwrap();
        env.extra_env
            .push((name.to_owned(), isolated.display().to_string()));
    }
    let wasm = std::fs::read(std::env::var_os("NAVAK_HELLO_WASM").unwrap()).unwrap();
    assert!(wasm.starts_with(b"\0asm\x0d\0\x01\0"));
    let key = TestKey::generate().unwrap();
    let cfg = env.home().join("config").join("plugins.toml");
    std::fs::write(
        &cfg,
        format!(
            "[[publishers]]\nid = 'navak-example'\npublic_key = '{}'\n",
            key.public_base64()
        ),
    )
    .unwrap();
    let payload = navak_plugins::encode_payload(&[
        (
            "plugin.toml",
            include_bytes!("../../../../examples/plugins/hello/plugin.toml"),
        ),
        ("plugin.wasm", &wasm),
    ])
    .unwrap();
    let path = env.work.join("hello.navakplugin");
    std::fs::write(
        &path,
        navak_plugins::seal(&payload, &key.sign(&payload)).unwrap(),
    )
    .unwrap();
    let which = env.start_engine().await;
    let p = path.to_str().unwrap();
    let preview = json(&env, &["plugins", "inspect", p, "--json"])?;
    let review = preview["plugin"]["review"].as_str().unwrap();
    assert_eq!(preview["plugin"]["installed"], false);
    assert_eq!(
        json(&env, &["plugins", "list", "--json"])?["plugins"],
        serde_json::json!([])
    );
    let installed = json(
        &env,
        &["plugins", "install", p, "--review", review, "--json"],
    )?;
    assert_eq!(installed["plugin"]["id"], "hello");
    assert_eq!(installed["plugin"]["enabled"], false);
    std::fs::remove_file(path).unwrap();
    assert!(env.navak(&["engine", "stop"]).status.success());
    assert!(env.wait_engine_exit(which).await.success());
    env.start_engine().await;
    let grant = installed["plugin"]["review"].as_str().unwrap();
    let enabled = json(
        &env,
        &["plugins", "enable", "hello", "--review", grant, "--json"],
    )?;
    assert_eq!(enabled["plugin"]["enabled"], true);
    assert!(!env.navak(&render(grant)).status.success());
    let current = enabled["plugin"]["review"].as_str().unwrap();
    let panel = json(&env, &render(current))?;
    assert_eq!(
        panel,
        serde_json::json!({"kind":"panel","panel":{"root":{"kind":"text","text":"Hello from Navak!"},"node_count":1}})
    );
    let trust = std::fs::read(&cfg).unwrap();
    std::fs::write(&cfg, "publishers=[]").unwrap();
    assert!(!env.navak(&render(current)).status.success());
    std::fs::write(&cfg, trust).unwrap();
    assert!(
        !env.navak(&["plugins", "disable", "hello", "--review", grant, "--json"])
            .status
            .success()
    );
    let grant = enabled["plugin"]["review"].as_str().unwrap();
    assert_eq!(
        json(
            &env,
            &["plugins", "disable", "hello", "--review", grant, "--json"]
        )?["plugin"]["enabled"],
        false
    );
    assert!(!env.navak(&render(current)).status.success());
    // A good grant and a fresh receipt still cannot authorize changed archive bytes.
    let page = json(&env, &["plugins", "list", "--json"])?;
    let disabled_review = page["plugins"][0]["review"].as_str().unwrap();
    let reenabled = json(
        &env,
        &[
            "plugins",
            "enable",
            "hello",
            "--review",
            disabled_review,
            "--json",
        ],
    )?;
    assert_eq!(reenabled["plugin"]["enabled"], true);
    let store = navak_store::Store::open(env.db_path()).unwrap();
    store
        .call(|db| {
            let row = db.plugin_record("hello")?.unwrap();
            let mut bytes = db.plugin_archive("hello", &row.revision)?.unwrap();
            *bytes.last_mut().unwrap() ^= 1;
            assert!(
                db.install_plugin(
                    "hello",
                    Some(&row.revision),
                    &row.digest,
                    &row.record,
                    &bytes
                )?
                .is_some()
            );
            Ok(())
        })
        .await
        .unwrap();
    let damaged = json(&env, &["plugins", "list", "--json"])?;
    assert_eq!(damaged["plugins"][0]["enabled"], true);
    assert!(
        !env.navak(&render(damaged["plugins"][0]["review"].as_str().unwrap()))
            .status
            .success()
    );
    assert!(env.fake_pids().is_empty());
    Ok(())
}
