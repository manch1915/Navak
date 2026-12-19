//! Full owner path through the installed engine, private host and offscreen window.
use super::*;
use std::fs;

#[test]
#[ignore = "requires packaged Windows binaries and NAVAK_HELLO_WASM"]
fn signed_commands_run_from_the_normal_palette_in_both_themes() -> TestResult {
    let case = tempfile::tempdir()?;
    let bin = std::env::var_os("NAVAK_PALETTE_TEST_BIN")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            Path::new(env!("CARGO_BIN_EXE_navak-plugin-host"))
                .parent()
                .map(Path::to_owned)
        })
        .ok_or("missing plugin host installation directory")?;
    let hello = fs::read(std::env::var_os("NAVAK_HELLO_WASM").ok_or("missing Hello component")?)?;
    let guest = component::guest_module(include_str!("command.wat"))?;
    let manifest = std::str::from_utf8(commands::MANIFEST)?.replace("tester", "navak-example");
    // The canonical option<string> follows id and title in the registered record.
    // The other package must never satisfy confirmation of the selected one.
    let shortcut_guest = component::guest_module(
        &include_str!("command.wat")
            .replace(
                ";; Palette commands receive an empty JSON object.",
                "unreachable",
            )
            .replace(
                "(data (i32.const 200)",
                r#"(data (i32.const 160) "\01\00\00\00\e0\00\00\00\06\00\00\00")
  (data (i32.const 224) "ctrl-k")
  (data (i32.const 200)"#,
            ),
    )?;
    let key = navak_update::testing::TestKey::generate()?;
    for (id, manifest, wasm) in [
        (
            "first",
            manifest
                .replace("id = \"palette\"", "id = \"first\"")
                .replace(
                    "title = \"Check\"",
                    "title = \"Check\"\nkeybinding = \"ctrl-k\"",
                ),
            &shortcut_guest,
        ),
        (
            // A distinctive package ID keeps the query unique across localized built-in commands.
            "second-zqxj",
            manifest.replace("id = \"palette\"", "id = \"second-zqxj\""),
            &guest,
        ),
        (
            "hello",
            include_str!("../../../../examples/plugins/hello/plugin.toml").to_owned(),
            &hello,
        ),
    ] {
        let payload = navak_plugins::encode_payload(&[
            (navak_plugins::MANIFEST_FILE, manifest.as_bytes()),
            (navak_plugins::WASM_FILE, wasm),
        ])?;
        fs::write(
            case.path().join(format!("{id}.navakplugin")),
            navak_plugins::seal(&payload, &key.sign(&payload))?,
        )?;
    }
    let config = case.path().join("home/config");
    fs::create_dir_all(&config)?;
    let rotated = navak_update::testing::TestKey::generate()?;
    fs::write(
        case.path().join("rotated.toml"),
        format!(
            "[[publishers]]\nid='navak-example'\npublic_key='{}'\n",
            rotated.public_base64()
        ),
    )?;
    fs::write(
        config.join("plugins.toml"),
        format!(
            "[[publishers]]\nid='navak-example'\npublic_key='{}'\n",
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
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .arg(case.path())
        .arg(bin)
        .status()?;
    assert!(status.success());
    Ok(())
}
