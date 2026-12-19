use super::*;

pub(super) const MANIFEST: &[u8] = br#"format = 1
id = "palette"
name = "Palette fixture"
version = "1.0.0"
api = "0.1.0"
publisher = "tester"

[[commands]]
id = "check"
title = "Check"

[[commands]]
id = "dormant"
title = "Dormant"

[[panels]]
id = "count"
title = "Count"
"#;

#[test]
fn runs_only_a_registered_palette_command_and_calls_it_once() -> TestResult {
    let home = tempfile::tempdir()?;
    let wasm = component::guest_module(include_str!("command.wat"))?;
    let key = navak_update::testing::TestKey::generate()?;
    let payload = navak_plugins::encode_payload(&[
        (navak_plugins::MANIFEST_FILE, MANIFEST),
        (navak_plugins::WASM_FILE, &wasm),
    ])?;
    let archive = navak_plugins::seal(&payload, &key.sign(&payload))?;
    let send = |calls: &[Value]| -> TestResult<Output> {
        let input = package_requests(&archive, "palette", "tester", &key, calls)?;
        child(&input, home.path())
    };
    let activate = json!({"action":"activate"});
    let run = json!({"action":"run_command","command":"check"});
    let count = json!({"action":"render_panel","panel":"count","state":"{}"});
    let commands = json!({"kind":"commands","commands":[{"id":"check","title":"Check"}]});

    let early = send(std::slice::from_ref(&run))?;
    assert!(!early.status.success());
    assert_eq!(messages(&early.stdout)?, [json!({"kind":"ready"})]);

    for id in ["dormant", "unknown"] {
        let refused = send(&[
            activate.clone(),
            json!({"action":"run_command","command":id}),
        ])?;
        assert!(!refused.status.success());
        assert_eq!(
            messages(&refused.stdout)?,
            [json!({"kind":"ready"}), commands.clone()]
        );
    }

    let answer = send(&[
        activate,
        count.clone(),
        run,
        count,
        json!({"action":"close"}),
    ])?;
    assert!(answer.status.success());
    let panel = |text: &str| json!({"kind":"panel","panel":{"root":{"kind":"text","text":text},"node_count":1}});
    assert_eq!(
        messages(&answer.stdout)?,
        [
            json!({"kind":"ready"}),
            commands,
            panel("0"),
            json!({"kind":"command_finished"}),
            panel("1"),
            json!({"kind":"closed"})
        ]
    );
    assert_eq!(std::fs::read_dir(home.path())?.count(), 0);
    Ok(())
}

#[test]
fn signed_guest_trap_is_reported_without_disclosing_guest_data() -> TestResult {
    let home = tempfile::tempdir()?;
    let key = navak_update::testing::TestKey::generate()?;
    let wasm = trapping_command()?;
    let payload = navak_plugins::encode_payload(&[
        (navak_plugins::MANIFEST_FILE, MANIFEST),
        (navak_plugins::WASM_FILE, &wasm),
    ])?;
    let archive = navak_plugins::seal(&payload, &key.sign(&payload))?;
    let input = package_requests(
        &archive,
        "palette",
        "tester",
        &key,
        &[
            json!({"action":"activate"}),
            json!({"action":"run_command","command":"check"}),
        ],
    )?;
    let answer = child(&input, home.path())?;
    assert!(!answer.status.success());
    assert!(answer.stderr.is_empty());
    assert_eq!(
        messages(&answer.stdout)?,
        [
            json!({"kind":"ready"}),
            json!({"kind":"commands","commands":[{"id":"check","title":"Check"}]}),
            json!({"kind":"guest_failed"})
        ]
    );
    Ok(())
}

fn trapping_command() -> TestResult<Vec<u8>> {
    let source = include_str!("command.wat").replace(
        "(i32.store8 (i32.const 96) (i32.add (i32.load8_u (i32.const 96)) (i32.const 1)))",
        "unreachable",
    );
    component::guest_module(&source)
}

#[cfg(windows)]
#[test]
#[ignore = "requires NAVAK_ENGINE_TEST_EXE, its sibling packaged host and NAVAK_HELLO_WASM"]
fn engine_disables_the_trapping_signed_revision() -> TestResult {
    let area = tempfile::tempdir()?;
    let wasm = area.path().join("command.wasm");
    std::fs::write(&wasm, trapping_command()?)?;
    let engine =
        std::env::var_os("NAVAK_ENGINE_TEST_EXE").ok_or("missing engine test executable")?;
    let test = "plugins::tests::three_guest_failures_disable_only_the_running_installation";
    let result = command(engine)
        .args(["--exact", test, "--ignored", "--test-threads=1"])
        .env("NAVAK_PLUGIN_TRAP_WASM", &wasm)
        .current_dir(area.path())
        .output()?;
    let stdout = String::from_utf8(result.stdout)?;
    assert!(
        result.status.success() && stdout.contains("1 passed"),
        "{stdout}"
    );
    Ok(())
}
