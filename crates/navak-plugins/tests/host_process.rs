//! End-to-end checks of the private plugin host pipe.
#![cfg(feature = "wasmtime-runtime")]

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::process::{Output, Stdio};

#[cfg(windows)]
use navak_win::spawn::command;
#[cfg(not(windows))]
#[path = "support/portable_command.rs"]
mod portable_command;
#[cfg(not(windows))]
use portable_command::command;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn framed(data: &[u8], output: &mut Vec<u8>) -> TestResult {
    output.write_all(&u32::try_from(data.len())?.to_le_bytes())?;
    output.write_all(data)?;
    Ok(())
}

fn child(input: &[u8], home: &Path) -> TestResult<Output> {
    let mut command = command(env!("CARGO_BIN_EXE_navak-plugin-host"));
    command.env_clear().current_dir(home);
    for key in ["SystemRoot", "WINDIR", "SystemDrive"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        command.env(key, home);
    }
    let mut proc = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    proc.stdin.take().ok_or("missing pipe")?.write_all(input)?;
    Ok(proc.wait_with_output()?)
}

fn messages(bytes: &[u8]) -> TestResult<Vec<Value>> {
    let mut data = Cursor::new(bytes);
    let mut values = Vec::new();
    while data.position() < bytes.len() as u64 {
        let mut len = [0; 4];
        data.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if !(1..=512 * 1024).contains(&len) {
            return Err("invalid response size".into());
        }
        let mut value = vec![0; len];
        data.read_exact(&mut value)?;
        values.push(serde_json::from_slice(&value)?);
    }
    Ok(values)
}

fn package_requests(
    bytes: &[u8],
    id: &str,
    publisher: &str,
    key: &navak_update::testing::TestKey,
    calls: &[Value],
) -> TestResult<Vec<u8>> {
    package_requests_version(bytes, id, publisher, key, calls, 1)
}

fn package_requests_version(
    bytes: &[u8],
    id: &str,
    publisher: &str,
    key: &navak_update::testing::TestKey,
    calls: &[Value],
    version: u8,
) -> TestResult<Vec<u8>> {
    let header = json!({"version":version,"id":id,"digest":format!("{:x}",Sha256::digest(bytes)),
        "publisher":{"id":publisher,"public_key":key.public_base64()}});
    let mut wire = Vec::new();
    framed(&serde_json::to_vec(&header)?, &mut wire)?;
    framed(bytes, &mut wire)?;
    for call in calls {
        framed(&serde_json::to_vec(call)?, &mut wire)?;
    }
    Ok(wire)
}

#[cfg(feature = "wasmtime-fixtures")]
#[path = "host_process/commands.rs"]
mod commands;
#[cfg(feature = "wasmtime-fixtures")]
#[path = "support/component.rs"]
mod component;
#[cfg(feature = "wasmtime-fixtures")]
#[path = "host_process/http_fetch.rs"]
mod http_fetch;
#[path = "host_process/outbox_propose.rs"]
mod outbox_propose;
#[cfg(all(windows, feature = "wasmtime-fixtures"))]
#[path = "host_process/palette_window.rs"]
mod palette_window;
#[cfg(feature = "wasmtime-fixtures")]
#[path = "host_process/session_feed.rs"]
mod session_feed;
#[cfg(feature = "wasmtime-fixtures")]
#[path = "host_process/storage.rs"]
mod storage;

#[test]
fn rejects_an_oversized_open_before_reading_its_payload() -> TestResult {
    let temp = tempfile::tempdir()?;
    let result = child(&u32::MAX.to_le_bytes(), temp.path())?;
    assert!(!result.status.success());
    assert!(result.stdout.is_empty() && result.stderr.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires the compiled wasm32-wasip2 Hello component"]
fn verifies_the_signed_archive_and_renders_the_owned_panel_in_the_child() -> TestResult {
    let temp = tempfile::tempdir()?;
    let wasm =
        std::fs::read(std::env::var_os("NAVAK_HELLO_WASM").ok_or("missing Hello component")?)?;
    let manifest = include_bytes!("../../../examples/plugins/hello/plugin.toml");
    let key = navak_update::testing::TestKey::generate()?;
    let payload = navak_plugins::encode_payload(&[
        (navak_plugins::MANIFEST_FILE, manifest),
        (navak_plugins::WASM_FILE, &wasm),
    ])?;
    let mut archive = navak_plugins::seal(&payload, &key.sign(&payload))?;
    let input = |bytes: &[u8]| {
        package_requests(
            bytes,
            "hello",
            "navak-example",
            &key,
            &[
                json!({"action":"activate"}),
                json!({"action":"render_panel","panel":"greeting","state":"{}"}),
                json!({"action":"close"}),
            ],
        )
    };
    let result = child(&input(&archive)?, temp.path())?;
    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        messages(&result.stdout)?,
        vec![
            json!({"kind":"ready"}),
            json!({"kind":"commands","commands":[]}),
            json!({"kind":"panel","panel":{"root":{"kind":"text","text":"Hello from Navak!"},"node_count":1}}),
            json!({"kind":"closed"})
        ]
    );
    *archive.last_mut().ok_or("empty signed archive")? ^= 1;
    let rejected = child(&input(&archive)?, temp.path())?;
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty() && rejected.stderr.is_empty());
    assert_eq!(std::fs::read_dir(temp.path())?.count(), 0);
    Ok(())
}
