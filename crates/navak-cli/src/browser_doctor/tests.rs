use super::*;
use crate::args::{BrowserAction, Cli, Command};
use clap::Parser as _;

#[cfg(windows)]
#[test]
fn firefox_diagnostics_require_its_own_manifest_host_and_engine() -> anyhow::Result<()> {
    use navak_browser_host::manifest::{Family, FirefoxManifest, HostManifest};
    use navak_browser_host::registry::Browser;
    use navak_win::user_env::{delete_user_key_tree, write_string_value};
    use std::fs;
    let dir = tempfile::tempdir()?;
    let root = format!(
        r"Software\NavakTest\FirefoxDoctor-{}",
        dir.path().file_name().unwrap().to_string_lossy()
    );
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = delete_user_key_tree(&self.0);
        }
    }
    let cleanup = Cleanup(root);
    let key = format!(r"{}\{}", cleanup.0, Browser::Firefox.key());
    let path = Family::Firefox.path(dir.path());
    let host = dir.path().join("navak-browser-host.exe");
    let check = || windows::inspect_family("Firefox", &key, &path, Family::Firefox);
    assert_eq!(check().status, "missing");
    write_string_value(&key, "", path.to_str().unwrap(), 1)?;
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&host, b"host")?;
    let correct = FirefoxManifest::for_exe(&host)?;
    fs::write(&path, serde_json::to_vec(&correct)?)?;
    assert_eq!(check().status, "broken");
    fs::write(dir.path().join("navak-engine.exe"), b"engine")?;
    assert_eq!(check().status, "ready");
    let mut out = Vec::new();
    assert_eq!(
        write_rows(&[check()], true, true, &mut out)?,
        ExitCode::SUCCESS
    );
    let rows: serde_json::Value = serde_json::from_slice(&out)?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["browser"], "Firefox");
    assert_eq!(rows[0]["status"], "ready");
    fs::write(&path, HostManifest::for_exe(&host)?.to_json()?)?;
    assert_eq!(check().status, "broken");
    let mut wrong = correct;
    wrong
        .allowed_extensions
        .push("other@example.invalid".into());
    fs::write(&path, serde_json::to_vec(&wrong)?)?;
    assert_eq!(check().status, "broken");
    Ok(())
}

#[test]
fn firefox_selection_is_explicit_for_each_registration_command() {
    for (command, expected) in [
        ("install", "install"),
        ("uninstall", "uninstall"),
        ("doctor", "doctor"),
    ] {
        for (args, family) in [
            (
                vec!["navak", "browser", command, "--json"],
                Family::Chromium,
            ),
            (
                vec![
                    "navak",
                    "browser",
                    command,
                    "--browser",
                    "firefox",
                    "--json",
                ],
                Family::Firefox,
            ),
        ] {
            let parsed = Cli::try_parse_from(args).unwrap();
            let (name, options) = match parsed.command {
                Command::Browser {
                    action: BrowserAction::Install(o),
                } => ("install", o),
                Command::Browser {
                    action: BrowserAction::Uninstall(o),
                } => ("uninstall", o),
                Command::Browser {
                    action: BrowserAction::Doctor(o),
                } => ("doctor", o),
                _ => panic!("expected a registration command"),
            };
            assert_eq!(name, expected);
            assert_eq!(options.browser.family(), family);
            assert!(options.json);
        }
    }
}

#[test]
fn browser_doctor_parses_text_and_json_without_engine_arguments() {
    for (args, json) in [
        (vec!["navak", "browser", "doctor"], false),
        (vec!["navak", "browser", "doctor", "--json"], true),
    ] {
        let parsed = Cli::try_parse_from(args).unwrap();
        assert!(
            matches!(parsed.command, Command::Browser { action: BrowserAction::Doctor(options) } if options.json == json)
        );
    }
    let mut text = Vec::new();
    let supported = ["Chrome", "Edge"].map(|name| Registration::new(name, "ready", "fixture.exe"));
    assert_eq!(
        write_report(supported, false, &mut text).unwrap(),
        ExitCode::SUCCESS
    );
    let text = String::from_utf8(text).unwrap();
    assert!(
        text.contains("Chrome  ready")
            && text.contains("Edge  ready")
            && text.contains("Firefox  not_checked")
    );
    let mut json = Vec::new();
    let missing = [
        Registration::new("Chrome", "ready", "fixture.exe"),
        Registration::new("Edge", "missing", "test registry"),
    ];
    assert_eq!(
        write_report(missing, true, &mut json).unwrap(),
        ExitCode::FAILURE
    );
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&json).unwrap();
    assert_eq!(rows[1]["status"], "missing");
    assert_eq!(rows[2]["status"], "not_checked");
}

#[cfg(windows)]
#[test]
fn isolated_registry_and_files_distinguish_missing_broken_and_ready() {
    use navak_browser_host::{
        manifest::{HostManifest, manifest_path},
        registry::Browser,
    };
    use navak_win::user_env::{delete_user_key_tree, write_string_value};
    use std::fs;

    struct TestKey(String);
    impl Drop for TestKey {
        fn drop(&mut self) {
            let _ = delete_user_key_tree(&self.0);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = TestKey(format!(
        r"Software\NavakTest\BrowserDoctor-{}",
        dir.path().file_name().unwrap().to_string_lossy()
    ));
    let key = format!(r"{}\{}", root.0, Browser::Chrome.key());
    let edge = format!(r"{}\{}", root.0, Browser::Edge.key());
    let (path, extended) =
        crate::browser_registration::fixture_spellings(&manifest_path(dir.path()));
    let check = || windows::inspect("Chrome", &key, &path);
    write_string_value(&edge, "", path.to_str().unwrap(), 1).unwrap();
    write_string_value(&key, "decoy", path.to_str().unwrap(), 1).unwrap();
    assert_eq!(check().status, "missing");
    write_string_value(&key, "", path.to_str().unwrap(), 2).unwrap();
    assert_eq!(check().status, "broken");
    write_string_value(&key, "", "wrong.json", 1).unwrap();
    assert_eq!(check().status, "broken");
    let decoy = dir.path().join("another-manifest.json");
    write_string_value(&key, "", decoy.to_str().unwrap(), 1).unwrap();
    assert!(check().detail.contains("must point to"));
    write_string_value(&key, "", path.to_str().unwrap(), 1).unwrap();
    assert_eq!(check().status, "broken");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"invalid manifest").unwrap();
    assert_eq!(check().status, "broken");

    let exe = dir.path().join("navak-browser-host.exe");
    let correct = HostManifest::for_exe(&exe).unwrap();
    fs::write(&path, correct.to_json().unwrap()).unwrap();
    assert_eq!(check().status, "broken");
    fs::write(&exe, b"file presence fixture").unwrap();
    let engine = dir.path().join("navak-engine.exe");
    let incomplete = check();
    assert_eq!(
        incomplete.status, "broken",
        "an isolated host cannot connect"
    );
    assert!(incomplete.detail.contains("navak-engine.exe"));
    fs::write(&engine, b"engine presence fixture").unwrap();
    assert_eq!(check().status, "ready");
    assert_eq!(windows::inspect("Edge", &edge, &path).status, "ready");
    assert_eq!(windows::inspect("Chrome", &key, &extended).status, "ready");
    write_string_value(&key, "", extended.to_str().unwrap(), 1).unwrap();
    assert_eq!(check().status, "ready");
    write_string_value(&key, "", path.to_str().unwrap(), 1).unwrap();
    let target = dir.path().join("second-directory");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("navak-browser-host.exe"), b"fixture").unwrap();
    let link = dir.path().join("linked-directory");
    navak_win::junction::create(&link, &target).unwrap();
    let linked = HostManifest::for_exe(&link.join("navak-browser-host.exe")).unwrap();
    fs::write(&path, linked.to_json().unwrap()).unwrap();
    let linked_status = check().status;
    navak_win::junction::remove(&link).unwrap();
    assert_eq!(linked_status, "broken");
    let another = dir.path().join("other.exe");
    fs::write(&another, b"file presence fixture").unwrap();
    for invalid in [
        HostManifest {
            path: another.display().to_string(),
            ..correct.clone()
        },
        HostManifest {
            name: "another.host".into(),
            ..correct.clone()
        },
        HostManifest {
            kind: "invalid".into(),
            ..correct.clone()
        },
        HostManifest {
            allowed_origins: vec![
                navak_browser_host::extension_origin(),
                "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/".into(),
            ],
            ..correct
        },
    ] {
        fs::write(&path, invalid.to_json().unwrap()).unwrap();
        assert_eq!(check().status, "broken");
    }
}
