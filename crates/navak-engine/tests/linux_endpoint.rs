//! Two real foreground engines using disposable XDG directories and Unix sockets.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

struct Engine(Child);
impl Engine {
    fn start(data: &Path, runtime: &Path, home: Option<&Path>) -> Self {
        let executable = std::env::var_os("CARGO_BIN_EXE_navak-engine")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_navak-engine").into());
        let mut cmd = Command::new(executable);
        cmd.env_clear()
            .env("HOME", data)
            .env("XDG_DATA_HOME", data)
            .env("XDG_RUNTIME_DIR", runtime)
            .env("XDG_CONFIG_HOME", data)
            .env("XDG_STATE_HOME", data)
            .arg("--foreground")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(home) = home {
            cmd.env("NAVAK_HOME", home);
        }
        Self(
            cmd.spawn()
                .unwrap_or_else(|e| panic!("start foreground engine: {e}")),
        )
    }
    fn wait(&mut self) -> ExitStatus {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self
                .0
                .try_wait()
                .unwrap_or_else(|e| panic!("wait for engine exit: {e}"))
            {
                return status;
            }
            assert!(Instant::now() < end, "engine did not exit");
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    fn connect(&mut self, path: &Path) -> BufReader<UnixStream> {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(stream) = UnixStream::connect(path) {
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap_or_else(|e| panic!("set socket read timeout: {e}"));
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap_or_else(|e| panic!("set socket write timeout: {e}"));
                return BufReader::new(stream);
            }
            if let Some(status) = self
                .0
                .try_wait()
                .unwrap_or_else(|e| panic!("check engine during startup: {e}"))
            {
                panic!(
                    "engine exited with {status} before serving {}",
                    path.display()
                );
            }
            assert!(Instant::now() < end, "engine did not serve");
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    fn stop(&mut self) {
        rustix::process::kill_process(
            rustix::process::Pid::from_child(&self.0),
            rustix::process::Signal::TERM,
        )
        .unwrap_or_else(|e| panic!("send SIGTERM to foreground engine: {e}"));
        let status = self.wait();
        assert!(status.success(), "foreground engine exited with {status}");
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
fn call(peer: &mut BufReader<UnixStream>, value: Value) -> Value {
    writeln!(peer.get_mut(), "{value}").unwrap_or_else(|e| panic!("write IPC request: {e}"));
    let mut line = String::new();
    let bytes = peer
        .read_line(&mut line)
        .unwrap_or_else(|e| panic!("read IPC reply: {e}"));
    assert!(bytes > 0, "engine closed the socket before replying");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("decode IPC reply: {e}"))
}

#[test]
#[ignore = "requires the matching Linux navak binary in NAVAK_TEST_CLI"]
fn console_reports_paths_and_foreground_status_without_starting_an_engine() {
    let cli = std::env::var_os("NAVAK_TEST_CLI").expect("set NAVAK_TEST_CLI");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("portable");
    let cmd = |args: &[&str]| {
        Command::new(&cli)
            .env_clear()
            .env("HOME", tmp.path())
            .env("NAVAK_HOME", &home)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(cmd(&["--help"]).status.success());
    let version = cmd(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("navak ", env!("CARGO_PKG_VERSION"))
    );
    let paths = cmd(&["paths"]);
    assert!(paths.status.success());
    let output = String::from_utf8(paths.stdout).unwrap();
    let expected = navak_core::paths::Paths::under(&home);
    let sock = navak_ipc::unix_socket_path(&expected);
    assert!(output.contains(expected.config_file().to_str().unwrap()));
    assert!(output.contains(sock.to_str().unwrap()));
    let stopped = cmd(&["engine", "status", "--json"]);
    assert_eq!(stopped.status.code(), Some(3));
    assert_eq!(
        serde_json::from_slice::<Value>(&stopped.stdout).unwrap(),
        json!({"running":false})
    );
    assert_eq!(cmd(&["sessions", "--json"]).status.code(), Some(3));
    assert!(!home.exists());

    let mut engine = Engine::start(tmp.path(), tmp.path(), Some(&home));
    drop(engine.connect(&sock));
    let running = cmd(&["engine", "status", "--json"]);
    assert!(
        running.status.success(),
        "{}",
        String::from_utf8_lossy(&running.stderr)
    );
    let reply: Value = serde_json::from_slice(&running.stdout).unwrap();
    assert_eq!(reply["running"], true);
    assert_eq!(reply["status"]["pid"], engine.0.id());
    assert_eq!(
        reply["status"]["supported_methods"],
        json!([
            "hello",
            "engine.status",
            "projects.list",
            "projects.page",
            "sessions.list"
        ])
    );
    assert_eq!(reply["status"]["session_service"], false);
    let text = cmd(&["engine", "status"]);
    assert!(text.status.success());
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .contains(&format!("PID {}", engine.0.id()))
    );
    let cli_json = |args: &[&str]| {
        let result = cmd(args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let dbpath = expected.data_dir().join("navak.db");
    let mut peer = engine.connect(&sock);
    assert!(call(&mut peer, hello(1))["result"].is_object());
    let denied = call(
        &mut peer,
        json!({"id":8,"method":"sessions.create","params":{"agent":"claude","cwd":"/fixture/example","class":"interactive"}}),
    );
    assert_eq!(denied["error"]["code"], "unknown_method");
    drop(peer);
    assert_eq!(cli_json(&["sessions", "--json"])["total"], 0);
    assert!(!dbpath.exists());
    {
        use navak_core::model::{AgentKind, NewSession, SessionClass};
        let mut db = navak_store::Db::open(&dbpath).unwrap();
        assert_eq!(cli_json(&["sessions", "--json"])["total"], 0);
        let wide = "wide".repeat(10_000);
        for title in ["First line", "Second line", "Archived", &wide, &wide] {
            let row = db
                .create_session(&NewSession {
                    agent: AgentKind::Claude,
                    cwd: "/fixture/example".into(),
                    title: Some(title.into()),
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                    provider: None,
                })
                .unwrap();
            if title == "Archived" {
                db.set_agent_session_id(&row.id, "conv-1").unwrap();
            }
            if title == "Archived" || title == wide {
                db.archive_session(&row.id).unwrap();
            }
        }
    }
    let before = fs::read(&dbpath).unwrap();
    let page = cli_json(&[
        "sessions",
        "--project",
        "EXAMPLE",
        "--state",
        "asleep",
        "--query",
        "LINE",
        "--limit",
        "1",
        "--json",
    ]);
    assert_eq!(page["total"], 2);
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
    let page = cli_json(&["sessions", "--origin", "navak", "--limit", "0", "--json"]);
    assert_eq!(page["sessions"].as_array().unwrap().len(), 2);
    let wide = cli_json(&[
        "sessions",
        "--archived",
        "--all",
        "--query",
        "wide",
        "--json",
    ]);
    assert_eq!(wide["total"], 2);
    assert_eq!(wide["sessions"].as_array().unwrap().len(), 2);
    let archived = cli_json(&["sessions", "--agent-session-id", "conv-1", "--json"]);
    assert_eq!(archived["sessions"][0]["title"], "Archived");
    let table = cmd(&["sessions", "--all"]);
    assert!(table.status.success());
    let table = String::from_utf8(table.stdout).unwrap();
    assert!(table.contains("TITLE") && table.contains("First line") && table.contains("example"));
    assert_eq!(fs::read(&dbpath).unwrap(), before);
    assert!(
        fs::read(dbpath.with_extension("db-wal"))
            .unwrap_or_default()
            .is_empty()
    );
    {
        use navak_core::model::{AgentKind, NewSession, SessionClass};
        let mut db = navak_store::Db::open(&dbpath).unwrap();
        let padding = "p".repeat(700);
        for i in 0..140 {
            let end = match i {
                0 => "left/shared".into(),
                70 => format!("other/{}", "界".repeat(80)),
                139 => "right/shared".into(),
                _ => format!("other/p{i}"),
            };
            db.create_session(&NewSession {
                agent: AgentKind::Codex,
                cwd: format!("/fixture/{padding}/{end}"),
                title: Some(format!("catalog-item-{i}")),
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
                provider: None,
            })
            .unwrap();
        }
        let table = cmd(&["sessions", "--all", "--query", "catalog-item"]);
        assert!(table.status.success());
        let table = String::from_utf8(table.stdout).unwrap();
        assert!(
            table.contains("shared (left)")
                && table.contains("shared (right)")
                && table.contains(&"界".repeat(80))
        );
        for (wanted, title) in [
            ("shared (left)".to_owned(), "catalog-item-0"),
            (
                format!("/fixture/{padding}/right/shared"),
                "catalog-item-139",
            ),
        ] {
            let page = cli_json(&["sessions", "--project", &wanted, "--json"]);
            assert_eq!(page["total"], 1);
            assert_eq!(page["sessions"][0]["title"], title);
        }
        db.create_session(&NewSession {
            agent: AgentKind::Codex,
            cwd: format!("/fixture/{}/oversized", "x".repeat(65_536)),
            title: Some("oversized project".into()),
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
            provider: None,
        })
        .unwrap();
        let large = cmd(&["sessions", "--query", "catalog-item", "--limit", "1"]);
        assert!(!large.status.success());
        assert!(
            String::from_utf8(large.stderr)
                .unwrap()
                .contains("one project entry exceeds")
        );
        let json = cli_json(&[
            "sessions",
            "--json",
            "--query",
            "catalog-item",
            "--limit",
            "1",
        ]);
        assert_eq!(json["total"], 140);
    }
    let repeated = cmd(&["engine", "start"]);
    assert!(
        repeated.status.success(),
        "{}",
        String::from_utf8_lossy(&repeated.stderr)
    );
    assert_eq!(
        cli_json(&["engine", "status", "--json"])["status"]["pid"],
        engine.0.id()
    );
    engine.stop();

    let data = tmp.path().join("xdg-data");
    let run = tmp.path().join("xdg-runtime");
    let xdg_cli = |args: &[&str]| {
        Command::new(&cli)
            .env_clear()
            .env("XDG_CONFIG_HOME", &data)
            .env("XDG_DATA_HOME", &data)
            .env("XDG_STATE_HOME", &data)
            .env("XDG_RUNTIME_DIR", &run)
            .args(args)
            .output()
            .unwrap()
    };
    let xdg_paths = xdg_cli(&["paths"]);
    assert!(xdg_paths.status.success());
    let sock = run.join("navak/run/engine.sock");
    assert!(
        String::from_utf8(xdg_paths.stdout)
            .unwrap()
            .contains(sock.to_str().unwrap())
    );
    let mut xdg_engine = Engine::start(&data, &run, None);
    drop(xdg_engine.connect(&sock));
    let running = xdg_cli(&["engine", "status", "--json"]);
    assert!(running.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&running.stdout).unwrap()["status"]["pid"],
        xdg_engine.0.id()
    );
    xdg_engine.stop();
}
fn hello(major: u32) -> Value {
    json!({"id":7,"method":"hello","params":{"protocol_version":{"major":major,"minor":0},"client_name":"navak-app","client_version":"0"}})
}
fn socket(runtime: &Path) -> PathBuf {
    runtime.join("navak/run/engine.sock")
}
fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .unwrap_or_else(|e| panic!("read mode of {}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn project_pages_validate_limits_and_do_not_create_a_catalog() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("portable");
    let mut engine = Engine::start(tmp.path(), tmp.path(), Some(&home));
    let paths = navak_core::paths::Paths::under(&home);
    let mut peer = engine.connect(&navak_ipc::unix_socket_path(&paths));
    let mut greeting = hello(1);
    greeting["params"]["protocol_version"]["minor"] = json!(75);
    assert!(call(&mut peer, greeting)["result"].is_object());
    for params in [
        json!({"limit":0}),
        json!({"limit":129}),
        json!({"limit":1,"cursor":{"after":5,"through":5}}),
    ] {
        let bad = call(
            &mut peer,
            json!({"id":10,"method":"projects.page","params":params}),
        );
        assert_eq!(bad["error"]["code"], "bad_request");
    }
    let empty = call(
        &mut peer,
        json!({"id":11,"method":"projects.page","params":{"limit":1}}),
    );
    assert_eq!(empty["result"], json!({"projects":[]}));
    assert!(!paths.data_dir().join("navak.db").exists());
    engine.stop();
}

#[test]
fn one_data_lock_survives_runtime_relocation_and_recovers_after_a_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let run = tmp.path().join("runtime");
    let other_run = tmp.path().join("different-runtime");
    let sock = socket(&run);
    let mut first = Engine::start(&data, &run, None);
    let mut peer = first.connect(&sock);
    let welcome = call(&mut peer, hello(1));
    assert_eq!(welcome["result"]["pid"], first.0.id());
    assert_eq!(mode(&sock), 0o600);
    assert_eq!(mode(sock.parent().unwrap()), 0o700);
    assert_eq!(mode(&data.join("navak")), 0o700);
    assert_eq!(mode(&data.join("navak/engine.lock")), 0o600);
    assert!(!data.join("navak/navak.db").exists());

    let mut second = Engine::start(&data, &other_run, None);
    assert_eq!(second.wait().code(), Some(3));
    assert!(!other_run.exists());
    let mut address_collision = Engine::start(&tmp.path().join("other-data"), &run, None);
    assert_eq!(address_collision.wait().code(), Some(3));
    let status = call(&mut peer, json!({"id":8,"method":"engine.status"}));
    let legacy: navak_ipc::EngineStatus = serde_json::from_value(status["result"].clone()).unwrap();
    assert_eq!(legacy.pid, first.0.id());
    assert!(legacy.uptime_ms > 0);
    assert_eq!(legacy.live_process_limit, 0);
    let earlier:navak_ipc::EngineStatus=serde_json::from_value(json!({"engine_version":"0.1.0","pid":17,"uptime_ms":4,"sessions":{},"live_process_limit":2})).unwrap();
    assert!(earlier.supported_methods.is_none() && earlier.session_service.is_none());
    assert_eq!(
        status["result"]["supported_methods"],
        json!(["hello", "engine.status", "projects.list", "sessions.list"])
    );
    assert_eq!(status["result"]["session_service"], false);
    let too_new = call(
        &mut peer,
        json!({"id":8,"method":"projects.page","params":{"limit":1}}),
    );
    assert_eq!(too_new["error"]["code"], "unsupported_version");
    let denied = call(&mut peer, json!({"id":9,"method":"engine.shutdown"}));
    assert_eq!(denied["error"]["code"], "unknown_method");
    assert!(call(&mut peer, json!({"id":10,"method":"engine.status"}))["result"].is_object());

    first.0.kill().unwrap();
    first.wait();
    assert!(fs::symlink_metadata(&sock).unwrap().file_type().is_socket());
    let mut restarted = Engine::start(&data, &run, None);
    assert_eq!(
        call(&mut restarted.connect(&sock), hello(1))["result"]["pid"],
        restarted.0.id()
    );
    restarted.stop();
    assert!(!sock.exists());
    assert!(data.join("navak/engine.lock").is_file());
}

#[test]
fn home_relocates_the_endpoint_and_only_a_compatible_hello_opens_it() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let outside = tmp.path().join("unused-xdg");
    let sock = navak_ipc::unix_socket_path(&navak_core::paths::Paths::under(&home));
    let mut engine = Engine::start(&outside, &outside, Some(&home));
    let error = call(
        &mut engine.connect(&sock),
        json!({"id":12,"method":"engine.status"}),
    );
    assert_eq!(error["error"]["code"], "handshake_required");
    assert_eq!(
        call(&mut engine.connect(&sock), hello(2))["error"]["code"],
        "unsupported_version"
    );
    let mut peer = engine.connect(&sock);
    assert!(call(&mut peer, hello(1))["result"].is_object());
    assert_eq!(
        call(&mut peer, hello(1))["error"]["code"],
        "handshake_required"
    );
    assert!(home.join("data/engine.lock").is_file());
    assert!(!outside.exists());
    // A replacement at the name during service shutdown belongs to its creator.
    fs::remove_file(&sock).unwrap();
    fs::write(&sock, b"fixture").unwrap();
    engine.stop();
    assert_eq!(fs::read(&sock).unwrap(), b"fixture");
    let mut refused = Engine::start(&outside, &outside, Some(&home));
    assert_eq!(refused.wait().code(), Some(1));
    assert_eq!(fs::read(&sock).unwrap(), b"fixture");
}

#[test]
fn linked_or_public_data_roots_are_refused_without_modifying_them() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let other = tmp.path().join("other");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&other).unwrap();
    symlink(&other, home.join("data")).unwrap();
    let mut engine = Engine::start(&home, &home, Some(&home));
    assert_eq!(engine.wait().code(), Some(1));
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    fs::remove_file(home.join("data")).unwrap();
    fs::create_dir(home.join("data")).unwrap();
    fs::set_permissions(home.join("data"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut engine = Engine::start(&home, &home, Some(&home));
    assert_eq!(engine.wait().code(), Some(1));
    assert_eq!(mode(&home.join("data")), 0o755);
}

#[test]
fn an_existing_private_read_only_data_directory_uses_its_existing_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let private = data.join("navak");
    let runtime = tmp.path().join("runtime");
    fs::create_dir_all(&private).unwrap();
    let lock = private.join("engine.lock");
    fs::write(&lock, b"retained fixture").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o500)).unwrap();

    let mut engine = Engine::start(&data, &runtime, None);
    let welcome = call(&mut engine.connect(&socket(&runtime)), hello(1));
    assert_eq!(welcome["result"]["pid"], engine.0.id());
    engine.stop();
    assert_eq!(mode(&private), 0o500);
    assert_eq!(mode(&lock), 0o600);
    assert_eq!(fs::read(&lock).unwrap(), b"retained fixture");
    assert!(!socket(&runtime).exists());
    // Restore write access to this test's directory so TempDir can remove the lock.
    fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap();
}
