use super::*;
use crate::{Node, PackageLimits, parse_manifest};
use std::fs;
use tempfile::{TempDir, tempdir};
#[path = "../../tests/support/component.rs"]
mod component;
use component::guest_module;

#[path = "log_test.rs"]
mod log_test;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const FIXTURE_MANIFEST: &[u8] = br#"format = 1
id = "fixture"
name = "Fixture"
version = "1.0.0"
api = "0.1.0"
publisher = "tester"

[permissions]
storage = true

[[commands]]
id = "check"
title = "Check"

[[panels]]
id = "main"
title = "Fixture"

[[tool_cards]]
tool = "Demo"
"#;

fn request(bytes: &[u8]) -> TestResult<(TempDir, LoadRequest)> {
    let dir = tempdir()?;
    fs::write(dir.path().join(WASM_FILE), bytes)?;
    let manifest = parse_manifest(FIXTURE_MANIFEST)?;
    let request = LoadRequest {
        dir: dir.path().to_owned(),
        limits: RuntimeLimits::for_manifest(&manifest),
        manifest,
        wasm_sha256: crate::package::wasm_sha256(bytes),
    };
    Ok((dir, request))
}

fn install_signed(manifest: &[u8], wasm: &[u8]) -> TestResult<(TempDir, LoadRequest)> {
    let dir = tempdir()?;
    let publisher = parse_manifest(manifest)?.publisher;
    let key = navak_update::testing::TestKey::generate()?;
    let trusted = crate::package::tests::trusted(publisher.as_str(), &key);
    let bytes =
        crate::package::tests::build(&key, &[(crate::MANIFEST_FILE, manifest), (WASM_FILE, wasm)]);
    let package = crate::verify_package(&bytes, &trusted, &PackageLimits::default())?;
    let installed = crate::install_files(&package, dir.path())?;
    let req = LoadRequest {
        dir: installed,
        limits: RuntimeLimits::for_manifest(package.manifest()),
        manifest: package.manifest().clone(),
        wasm_sha256: package.wasm_sha256().to_owned(),
    };
    Ok((dir, req))
}
fn guest(body: &str) -> TestResult<Vec<u8>> {
    guest_module(&include_str!("fixture.wat").replace(";; test command body", body))
}

#[test]
fn start_sections_obey_the_deadline_and_the_initial_memory_limit() -> TestResult {
    let wat = include_str!("fixture.wat").replace(
        "(global $heap",
        "(func $begin (loop $wait (br $wait))) (start $begin) (global $heap",
    );
    let (_dir, mut req) = request(&guest_module(&wat)?)?;
    req.limits.call_timeout = Duration::from_millis(50);
    assert!(matches!(
        WasmtimeRuntime::default().load(&req),
        Err(CallError::Timeout)
    ));

    let wat = include_str!("fixture.wat").replace(
        "(memory (export \"memory\") 1)",
        "(memory (export \"memory\") 32)",
    );
    let (_dir, mut req) = request(&guest_module(&wat)?)?;
    req.limits.memory_bytes = 1024 * 1024;
    assert!(matches!(
        WasmtimeRuntime::default().load(&req),
        Err(CallError::MemoryLimit)
    ));
    Ok(())
}

#[test]
fn tables_are_limited_during_instantiation() -> TestResult {
    let source =
        include_str!("fixture.wat").replace("(global $heap", "(table 4097 funcref) (global $heap");
    let (_dir, req) = request(&guest_module(&source)?)?;
    assert!(matches!(
        WasmtimeRuntime::default().load(&req),
        Err(CallError::Load(_))
    ));
    Ok(())
}
#[test]
fn real_component_runs_in_a_sandbox_worker_and_gets_denied() -> TestResult {
    let (_dir, req) = install_signed(FIXTURE_MANIFEST, &guest("")?)?;
    let result = WasmtimeRuntime::default().spawn(req.dir, req.manifest, req.wasm_sha256, |sandbox| {
        assert_eq!(sandbox.activate()?, sandbox.manifest().commands);
        sandbox.run_command("check", "{}")?;
        sandbox.on_action("main", "click", "", &[])?;
        assert!(
            matches!(sandbox.render_panel("main", "")?.root, Node::Text { text } if text == "hi")
        );
        assert!(
            sandbox
                .render_tool_card(&ToolCall {
                    session: "demo".into(),
                    tool: "Demo".into(),
                    input_json: "{}".into(),
                    output_json: None
                })?
                .is_none()
        );
        Ok(())
    })?;
    result.join().unwrap()?;
    Ok(())
}

#[test]
fn activation_checks_the_wit_title_against_the_signed_manifest() -> TestResult {
    let source = include_str!("fixture.wat").replace("checkCheck", "checkOther");
    let (_dir, req) = install_signed(FIXTURE_MANIFEST, &guest_module(&source)?)?;
    let mut sandbox = Sandbox::load(
        &WasmtimeRuntime::default(),
        req.dir,
        req.manifest,
        req.wasm_sha256,
    )?;
    assert!(matches!(
        sandbox.activate(),
        Err(SandboxError::InvalidCommandRegistration)
    ));
    Ok(())
}

#[test]
fn declared_limits_apply_to_a_running_export() -> TestResult {
    let (_dir, mut req) = request(&guest("(drop (memory.grow (i32.const 1600)))")?)?;
    req.limits.memory_bytes = 1024 * 1024;
    let mut plugin = WasmtimeRuntime::default().load(&req)?;
    assert_eq!(
        plugin.run_command("check", "{}"),
        Err(CallError::MemoryLimit)
    );

    let (_dir, mut req) = request(&guest("(loop $wait (br $wait))")?)?;
    req.limits.call_timeout = Duration::from_millis(50);
    let mut plugin = WasmtimeRuntime::default().load(&req)?;
    let start = Instant::now();
    assert_eq!(plugin.run_command("check", "{}"), Err(CallError::Timeout));
    assert!(start.elapsed() <= crate::HARD_CALL_TIMEOUT);
    assert!(
        matches!(plugin.activate(), Err(CallError::Trap(message)) if message.contains("terminated"))
    );
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn linked_installation_directory_is_refused() -> TestResult {
    let (dir, mut req) = request(b"local fixture")?;
    let root = tempdir()?;
    let linked = root.path().join("linked");
    #[cfg(windows)]
    navak_win::junction::create(&linked, dir.path())?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), &linked)?;
    req.dir = linked;
    assert!(matches!(
        source::component_bytes(&req),
        Err(CallError::Load(_))
    ));
    Ok(())
}

#[test]
fn file_digest_is_checked_before_compilation() -> TestResult {
    let (dir, req) = request(b"original")?;
    fs::write(dir.path().join(WASM_FILE), b"changed")?;
    assert!(
        matches!(WasmtimeRuntime::default().load(&req), Err(CallError::Load(message)) if message.contains("signed package"))
    );
    let (_dir, req) = request(b"not WebAssembly")?;
    assert!(matches!(
        WasmtimeRuntime::default().load(&req),
        Err(CallError::Load(_))
    ));
    Ok(())
}

#[cfg(feature = "installed-storage")]
#[test]
fn installed_storage_round_trips_through_wit_and_rechecks_revision() -> TestResult {
    use crate::storage::tests::Library;
    let wasm = guest(
        r#"
        ;; After the first write, fall through to the default denial checks.
        (if (i32.eqz (global.get $did_write)) (then
          (call $set (i32.const 96) (i32.const 2) (i32.const 96) (i32.const 2) (i32.const 112))
          (if (i32.load8_u (i32.const 112)) (then unreachable))
          (call $get (i32.const 96) (i32.const 2) (i32.const 112))
          (if (i32.load8_u (i32.const 112)) (then unreachable))
          (if (i32.ne (i32.load8_u (i32.const 116)) (i32.const 1)) (then unreachable))
          (if (i32.ne (i32.load (i32.const 124)) (i32.const 2)) (then unreachable))
          (if (i32.ne (i32.load16_u (i32.load (i32.const 120))) (i32.const 0x6968)) (then unreachable))
          (global.set $did_write (i32.const 1))
          (return (i32.const 0))))"#,
    )?;
    let (_dir, req) = request(&wasm)?;
    let library = Library::new(navak_store::Store::spawn(
        navak_store::Db::open_in_memory()?
    )?);
    let rev = library.install(FIXTURE_MANIFEST, &wasm, true);
    let runtime = WasmtimeRuntime::default().with_installed_storage(library.open("fixture", &rev)?);
    let (_dir_other_id, mut other_id) = request(&wasm)?;
    other_id.manifest.id = "another-plugin".into();
    assert!(matches!(runtime.load(&other_id), Err(CallError::Load(_))));
    let mut instance = runtime.load(&req)?;
    instance.run_command("check", "{}")?;
    library.store.call_blocking(move |db| {
        let row = db.plugin_record("fixture")?.unwrap();
        let mut record: crate::PluginRecord = serde_json::from_str(&row.record).unwrap();
        record.enabled = false;
        assert!(
            db.set_plugin_record("fixture", &rev, &serde_json::to_string(&record).unwrap())?
                .is_some()
        );
        Ok(())
    })?;
    instance.run_command("check", "{}")?;
    let (_other, other_req) = request(&guest("")?)?;
    assert!(matches!(runtime.load(&other_req), Err(CallError::Load(_))));
    Ok(())
}

#[test]
fn native_precompiled_artifact_is_rejected_even_with_its_digest() -> TestResult {
    let engine = Engine::default();
    let source = wat::parse_str("(component)")?;
    let compiled = engine.precompile_component(&source)?;
    let (_dir, req) = request(&compiled)?;
    assert!(matches!(
        WasmtimeRuntime::default().load(&req),
        Err(CallError::Load(_))
    ));
    Ok(())
}
#[test]
fn wasi_ambient_imports_are_unavailable() -> TestResult {
    for interface in [
        "wasi:filesystem/types@0.2.0",
        "wasi:filesystem/preopens@0.2.0",
        "wasi:sockets/instance-network@0.2.0",
    ] {
        let wat =
            format!(r#"(component (import "{interface}" (instance (export "probe" (func)))))"#);
        let (_dir, req) = request(&wat::parse_str(wat)?)?;
        assert!(
            matches!(WasmtimeRuntime::default().load(&req), Err(CallError::Load(message)) if message.contains(interface)),
            "{interface}"
        );
    }
    Ok(())
}

#[test]
fn querying_the_wasi_environment_traps_before_reading_it() {
    let wasm = wat::parse_str(
        r#"(component
        (type $pairs (list (tuple string string)))
        (import "wasi:cli/environment@0.2.12"
            (instance $env (export "get-environment" (func (result $pairs)))))
        (alias export $env "get-environment" (func $get))
        (core module $mem
            (memory (export "memory") 1)
            (func (export "alloc") (param i32 i32 i32 i32) (result i32) (i32.const 256)))
        (core instance $m (instantiate $mem))
        (core func $lower (canon lower (func $get)
            (memory (core memory $m "memory")) (realloc (core func $m "alloc"))))
        (core module $caller
            (import "" "query" (func $query (param i32)))
            (func (export "check") (call $query (i32.const 0))))
        (core instance $c (instantiate $caller
            (with "" (instance (export "query" (func $lower))))))
        (func (export "check") (canon lift (core func $c "check"))))"#,
    )
    .unwrap();
    let engine = Engine::default();
    let component = Component::from_binary(&engine, &wasm).unwrap();
    let linker = component_linker(&engine, &component, false).unwrap();
    let mut store = Store::new(&engine, HostState::new(65536, "fixture".into(), None));
    let instance = linker.instantiate(&mut store, &component).unwrap();
    let check = instance
        .get_typed_func::<(), ()>(&mut store, "check")
        .unwrap();
    let error = check.call(&mut store, ()).unwrap_err();
    assert!(format!("{error:#}").contains("get-environment"));
}
#[test]
fn panel_only_linker_rejects_the_callable_navak_host_interface() {
    let bytes =
        wat::parse_str(r#"(component (import "navak:plugin/host@0.1.0" (instance)))"#).unwrap();
    let engine = Engine::default();
    let component = Component::from_binary(&engine, &bytes).unwrap();
    assert!(component_linker(&engine, &component, true).is_err());
}

#[test]
#[ignore = "requires the example compiled for wasm32-wasip2"]
fn packaged_hello_renders_its_greeting() -> TestResult {
    let wasm = fs::read(
        std::env::var_os("NAVAK_HELLO_WASM")
            .ok_or("provide the compiled Hello source component")?,
    )?;
    let (_dir, req) = install_signed(
        include_bytes!("../../../../examples/plugins/hello/plugin.toml"),
        &wasm,
    )?;
    let mut sandbox = Sandbox::load(
        &WasmtimeRuntime::default(),
        req.dir,
        req.manifest,
        req.wasm_sha256,
    )?;
    assert!(sandbox.activate()?.is_empty());
    assert!(
        matches!(sandbox.render_panel("greeting", "")?.root, Node::Text {text} if text=="Hello from Navak!")
    );
    Ok(())
}

fn test_store() -> wasmtime::Result<Store<HostState>> {
    let mut config = Config::new();
    config.epoch_interruption(true);
    let engine = Engine::new(&config)?;
    Ok(Store::new(
        &engine,
        HostState::new(65536, "fixture".into(), None),
    ))
}

#[test]
fn a_host_deadline_before_execution_is_not_a_guest_timeout() -> wasmtime::Result<()> {
    let mut store = test_store()?;
    let result = timed(&mut store, Duration::ZERO, |_| -> wasmtime::Result<()> {
        panic!("guest execution did not begin")
    });
    assert!(matches!(result, Err(CallError::Load(_))), "{result:?}");
    Ok(())
}

#[test]
fn a_late_load_failure_keeps_its_cause() -> wasmtime::Result<()> {
    let mut store = test_store()?;
    let result = timed(
        &mut store,
        Duration::from_millis(100),
        |_| -> wasmtime::Result<()> {
            thread::sleep(Duration::from_millis(150));
            Err(wasmtime::Error::new(load_error("fixture load failure")))
        },
    );
    assert_eq!(result, Err(load_error("fixture load failure")));
    Ok(())
}
