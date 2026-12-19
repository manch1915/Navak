//! Exercises the provider backend against a new session bus and a disposable GNOME keyring.
#![cfg(target_os = "linux")]

use navak_credentials::{Secret, Store};
use navak_providers::{AddressPolicy, ApiUrl, BoundKey, Compat, Endpoint, KeyError, ProviderKeys};
use std::{env, fs, io, path::Path, process::Command};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const FIXTURE: &str = "NAVAK_TEST_PRIVATE_SERVICE_ROOT";
const CASE: &str = "a_provider_key_survives_a_private_secret_service_restart";
const FIRST: &[u8] = b"navak-disposable-provider-test-key-271";
const NEXT: &[u8] = b"navak-disposable-provider-test-key-496";

fn check_private_files(dir: &Path) -> io::Result<usize> {
    let mut keyrings = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            keyrings += check_private_files(&entry.path())?;
        } else if entry.file_type()?.is_file() {
            let bytes = fs::read(entry.path())?;
            for sample in [FIRST, NEXT] {
                assert!(!bytes.windows(sample.len()).any(|w| w == sample));
            }
            if !bytes.is_empty() && entry.path().extension().is_some_and(|e| e == "keyring") {
                keyrings += 1;
            }
        }
    }
    Ok(keyrings)
}

fn exercise(root: &Path) -> TestResult {
    let home = root.join("home");
    let runtime = root.join("runtime");
    let address = format!("unix:path={}", runtime.join("bus").display());
    if root.parent() != Some(Path::new("/tmp"))
        || !root
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("navak-keyring-"))
        || env::var_os("HOME").as_deref() != Some(home.as_os_str())
        || env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
        || env::var("DBUS_SESSION_BUS_ADDRESS")?.split(',').next() != Some(address.as_str())
    {
        return Err("expected the private bus and home created by this test".into());
    }
    let profile = home.join("navak");
    let other = home.join("other");
    fs::create_dir_all(&profile)?;
    fs::create_dir_all(&other)?;
    let open = |dir: &Path| {
        Store::desktop(dir).map(|s| ProviderKeys::with_linux_store("test/provider/", s))
    };
    let endpoint = |url| {
        ApiUrl::parse(url, AddressPolicy::default())
            .map(|addr| Endpoint::new(Compat::OpenAiResponses, addr))
    };
    let expected = endpoint("https://fixture.example")?;
    let keys = open(&profile)?;
    let stamp = root.join("revision");
    match env::var("NAVAK_KEYRING_TEST_PHASE")?.as_str() {
        "write" => {
            assert!(keys.get("example", expected.origin())?.is_none());
            keys.set(
                "example",
                &BoundKey::entered_for(&expected, Secret::new(FIRST.to_vec()))?,
            )?;
            let (value, first_revision) = keys
                .get_versioned("example", expected.origin())?
                .ok_or("missing initial key")?;
            assert!(value.secret().expose() == FIRST);
            keys.set(
                "example",
                &BoundKey::entered_for(&expected, Secret::new(NEXT.to_vec()))?,
            )?;
            let reopened = open(&profile)?;
            let (value, revision) = reopened
                .get_versioned("example", expected.origin())?
                .ok_or("missing replacement")?;
            assert!(value.secret().expose() == NEXT);
            assert_ne!(first_revision, revision);
            assert!(matches!(
                reopened.get("example", endpoint("https://other.example")?.origin()),
                Err(KeyError::AddressMismatch)
            ));
            assert!(
                reopened
                    .stored_keys()?
                    .iter()
                    .any(|key| key.expose() == NEXT)
            );
            assert!(open(&other)?.get("example", expected.origin())?.is_none());
            fs::write(stamp, revision.to_string())?;
            assert!(check_private_files(&home)? > 0);
        }
        "reopen" => {
            let (value, revision) = keys
                .get_versioned("example", expected.origin())?
                .ok_or("key lost after service restart")?;
            assert!(value.secret().expose() == NEXT);
            assert_eq!(revision, fs::read_to_string(stamp)?.parse::<u64>()?);
            assert!(keys.remove("example")?);
            assert!(open(&profile)?.get("example", expected.origin())?.is_none());
        }
        _ => return Err("unknown private test phase".into()),
    }
    Ok(())
}

#[test]
#[ignore = "requires dbus-run-session, dbus-send and gnome-keyring-daemon"]
fn a_provider_key_survives_a_private_secret_service_restart() -> TestResult {
    if let Some(root) = env::var_os(FIXTURE) {
        return exercise(Path::new(&root));
    }
    let temp = tempfile::Builder::new()
        .prefix("navak-keyring-")
        .tempdir_in("/tmp")?;
    let root = temp.path();
    let home = root.join("home");
    let runtime = root.join("runtime");
    fs::create_dir(&home)?;
    fs::create_dir(&runtime)?;
    let config = root.join("session.conf");
    fs::write(
        &config,
        format!(
            "<busconfig><type>session</type><listen>unix:path={}/bus</listen><auth>EXTERNAL</auth><policy context=\"default\"><allow own=\"*\"/><allow send_destination=\"*\"/><allow receive_sender=\"*\"/></policy></busconfig>",
            runtime.display()
        ),
    )?;
    let result = Command::new("dbus-run-session")
        .arg("--config-file")
        .arg(config)
        .args([
            "--",
            "/bin/sh",
            "-eu",
            "-c",
            include_str!("support/desktop_service.sh"),
            "navak-keyring",
        ])
        .arg(env::current_exe()?)
        .arg(CASE)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env(FIXTURE, root)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("GNOME_KEYRING_CONTROL", runtime.join("keyring"))
        .output()?;
    let stdout = String::from_utf8(result.stdout)?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "private keyring test failed: {stdout}\n{}",
            String::from_utf8_lossy(&result.stderr)
        ))
        .into());
    }
    assert_eq!(stdout.matches("1 passed; 0 failed").count(), 2);
    Ok(())
}
