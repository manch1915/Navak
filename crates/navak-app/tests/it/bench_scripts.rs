//! The measurement scripts start the stand-in engine and the window with the
//! same `NAVAK_HOME`. The window reads pictures only from the engine's data
//! directory as its own environment names it; an engine started before the
//! variable is set writes them into the user's profile instead, the window
//! refuses every one, and the memory figure is measured without pictures.

#![allow(clippy::expect_used, reason = "a test fails by panicking")]

fn script(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts")
        .join(name);
    std::fs::read_to_string(&path).expect("read the script")
}

#[test]
fn installed_preview_checks_foreground_around_the_window_tests() {
    let text = script("test-installed-preview.ps1");
    let (setup, phases) = text
        .split_once("foreach ($caseName in $cases)")
        .expect("find each offscreen phase");
    assert!(setup.contains("$env:NAVAK_TEST_OFFSCREEN = '1'"));
    assert!(setup.contains("if ($PrepareOwner)"));
    assert!(
        setup.contains(
            "& $client 'preview_window::prepare_owner_review_of_installed_fixture' --exact"
        )
    );
    assert_eq!(
        setup.matches("'preview_window::installed_window_").count(),
        3
    );
    let (before, result) = phases
        .split_once("& $client $caseName --exact")
        .expect("run a single selected window test");
    assert!(before.contains("$frontBefore = [NavakPreviewFront]::GetForegroundWindow()"));
    assert!(result.contains("$frontAfter = [NavakPreviewFront]::GetForegroundWindow()"));
    assert!(result.contains("if ($frontBefore -ne $frontAfter) { throw"));
}

#[cfg(windows)]
#[test]
#[ignore = "requires PowerShell 7 for installed-preview fixture management"]
fn installed_preview_publishes_receipts_and_cleans_only_its_own_files() {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/preview-files.ps1");
    let output = navak_win::spawn::command("pwsh.exe")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(fixture)
        .output()
        .expect("run the preview filesystem tests");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn installed_preview_has_a_receipt_before_reporting_a_resumable_run() {
    let script = script("test-installed-preview.ps1");
    let (_, manual) = script
        .split_once("if ($PrepareOwner)")
        .expect("find the owner review");
    let publication = manual
        .find("Publish-PreviewReceipt $caseParent $runId $expectedReceipt")
        .expect("publish the receipt");
    let retained = manual
        .find("$retained = $true")
        .expect("mark the reviewed fixture resumable");
    assert!(publication < retained);
}

fn assert_home_is_set_before_the_engine_starts(name: &str) {
    assert_set_before_start(
        name,
        "$env:NAVAK_HOME =",
        "Start-Process -FilePath $fakeExe",
    );
}

fn assert_set_before_start(name: &str, setting: &str, start: &str) {
    let text = script(name);
    let set = text
        .find(setting)
        .unwrap_or_else(|| panic!("{name} does not contain {setting}"));
    let engine = text
        .find(start)
        .unwrap_or_else(|| panic!("{name} does not start the engine with {start}"));
    assert!(
        set < engine,
        "{name} starts the engine before {setting}: its data goes to another \
         directory than the window reads"
    );
}

#[test]
fn the_bench_starts_the_engine_with_the_windows_navak_home() {
    assert_home_is_set_before_the_engine_starts("feed-bench.ps1");
}

#[test]
fn the_shots_start_the_engine_with_the_windows_navak_home() {
    assert_home_is_set_before_the_engine_starts("feed-shot.ps1");
}

#[test]
fn the_checks_start_the_engine_with_the_windows_navak_home() {
    assert_home_is_set_before_the_engine_starts("feed-check.ps1");
}

#[test]
fn the_composer_check_starts_the_engine_with_the_windows_navak_home() {
    assert_home_is_set_before_the_engine_starts("composer-check.ps1");
}

#[test]
fn the_queue_check_starts_the_engine_with_the_windows_navak_home() {
    assert_home_is_set_before_the_engine_starts("queue-check.ps1");
}

/// The queue check runs against the stand-in engine only, on its own pipe:
/// it sends, stops and edits messages, which must never reach real sessions.
#[test]
fn the_queue_check_talks_to_the_stand_in_engine_on_its_own_pipe() {
    let name = "queue-check.ps1";
    assert_set_before_start(
        name,
        "$env:NAVAK_PIPE =",
        "Start-Process -FilePath $fakeExe",
    );
    let text = script(name);
    assert!(
        text.contains("'--queue', 1"),
        "{name} must start the stand-in with its queue"
    );
    assert!(
        text.contains("--no-engine-start") && !text.contains("navak-engine"),
        "{name} must never start the real engine"
    );
}

/// The switches check changes sessions' settings: only on the stand-in
/// engine, on its own pipe, in its own home.
#[test]
fn the_switches_check_talks_to_the_stand_in_engine_on_its_own_pipe() {
    let name = "switches-check.ps1";
    assert_home_is_set_before_the_engine_starts(name);
    assert_set_before_start(
        name,
        "$env:NAVAK_PIPE =",
        "Start-Process -FilePath $fakeExe",
    );
    let text = script(name);
    assert!(
        text.contains("--no-engine-start") && !text.contains("navak-engine"),
        "{name} must never start the real engine"
    );
}

/// The Codex scenes change presets: only on the stand-in engine, on its own
/// pipe, in its own home.
#[test]
fn the_codex_check_talks_to_the_stand_in_engine_on_its_own_pipe() {
    let name = "codex-check.ps1";
    assert_home_is_set_before_the_engine_starts(name);
    assert_set_before_start(
        name,
        "$env:NAVAK_PIPE =",
        "Start-Process -FilePath $fakeExe",
    );
    let text = script(name);
    assert!(
        text.contains("--no-engine-start") && !text.contains("navak-engine"),
        "{name} must never start the real engine"
    );
}

#[test]
fn the_requests_check_starts_the_engine_with_the_windows_navak_home() {
    assert_home_is_set_before_the_engine_starts("requests-check.ps1");
    assert_set_before_start(
        "requests-check.ps1",
        "$env:NAVAK_PIPE =",
        "Start-Process -FilePath $fakeExe",
    );
}

/// The measurement on a real transcript starts the real engine: started
/// before `NAVAK_HOME` and `NAVAK_PIPE` are set, it would open the user's own
/// Navak profile or collide with the user's running engine.
#[test]
fn the_real_feed_bench_starts_the_engine_in_a_temporary_home_on_its_own_pipe() {
    let name = "feed-real.ps1";
    let start = "Start-Process -FilePath $EngineExe";
    assert_set_before_start(name, "$env:NAVAK_HOME = $navakHome", start);
    assert_set_before_start(name, "$env:NAVAK_PIPE =", start);
    let text = script(name);
    assert!(
        text.contains("$navakHome = Join-Path $work")
            && text.contains("$work = Join-Path ([IO.Path]::GetTempPath())"),
        "{name} must keep NAVAK_HOME in a temporary folder"
    );
    assert!(
        !text.contains("sessions.send") && !text.contains("sessions.wake"),
        "{name} must only read: it may not send to or wake a session"
    );
}

/// The task check sends messages and takes suggestions: it must run against
/// the stand-in engine only, on its own pipe, with its task lists.
#[test]
fn the_tasks_check_talks_to_the_stand_in_engine_on_its_own_pipe() {
    let name = "tasks-check.ps1";
    assert_home_is_set_before_the_engine_starts(name);
    assert_set_before_start(
        name,
        "$env:NAVAK_PIPE =",
        "Start-Process -FilePath $fakeExe",
    );
    let text = script(name);
    assert!(
        text.contains("'--tasks', $Tasks"),
        "{name} must start the stand-in with its task lists"
    );
    assert!(
        text.contains("--no-engine-start") && !text.contains("navak-engine"),
        "{name} must never start or reach the real engine"
    );
}

/// The palette check pins a session and writes the palette's usage file:
/// only on the stand-in engine, on its own pipe, in a temporary home.
#[test]
fn the_palette_check_talks_to_the_stand_in_engine_on_its_own_pipe() {
    let name = "palette-check.ps1";
    assert_home_is_set_before_the_engine_starts(name);
    assert_set_before_start(
        name,
        "$env:NAVAK_PIPE =",
        "Start-Process -FilePath $fakeExe",
    );
    let text = script(name);
    assert!(
        text.contains("--no-engine-start") && !text.contains("navak-engine"),
        "{name} must never start the real engine"
    );
    assert!(
        text.contains("$work = Join-Path ([IO.Path]::GetTempPath())")
            && text.contains("$env:NAVAK_HOME = Join-Path $work"),
        "{name} must keep NAVAK_HOME in a temporary folder"
    );
}

/// The panel checks restart, stop and release MCP servers and kill
/// sessions: only on the stand-in engine, on its own pipe, in its own home.
#[test]
fn the_panel_checks_talk_to_the_stand_in_engine_on_their_own_pipe() {
    for name in ["mcp-panel-check.ps1", "resources-check.ps1"] {
        assert_home_is_set_before_the_engine_starts(name);
        assert_set_before_start(
            name,
            "$env:NAVAK_PIPE =",
            "Start-Process -FilePath $fakeExe",
        );
        let text = script(name);
        assert!(
            text.contains("--no-engine-start") && !text.contains("navak-engine"),
            "{name} must never start the real engine"
        );
    }
}

/// The single-window check starts windows that claim "one window per pipe"
/// and take request files: each must have its own pipe and home, set before
/// it starts, or it would raise the owner's window and eat its requests.
#[test]
fn the_single_window_check_gives_every_window_its_own_pipe_and_home() {
    let name = "single-window-check.ps1";
    for setting in ["$env:NAVAK_HOME =", "$env:NAVAK_PIPE ="] {
        assert_set_before_start(name, setting, "Start-Process -FilePath $exe");
    }
    let text = script(name);
    assert!(
        text.contains("$work = Join-Path ([IO.Path]::GetTempPath())")
            && text.contains("$dir = Join-Path $work $name")
            && text.contains("$PID\" }"),
        "{name} must keep its homes and pipes private to the run"
    );
    assert!(
        text.contains("--no-engine-start") && !text.contains("navak-engine"),
        "{name} must never start an engine"
    );
}

/// The split check answers a request and keeps a layout file: only on the
/// stand-in engine, on its own pipe, in a temporary home.
#[test]
fn the_changes_check_starts_the_real_engine_on_its_own_pipe_and_home() {
    let name = "changes-check.ps1";
    let start = "Start-Process -FilePath $engineExe";
    assert_set_before_start(name, "$env:NAVAK_HOME =", start);
    assert_set_before_start(name, "$env:NAVAK_PIPE =", start);
    let text = script(name);
    assert!(
        text.contains("$work = Join-Path ([IO.Path]::GetTempPath())")
            && text.contains("$home_ = Join-Path $work 'home'")
            && text.contains("$env:NAVAK_HOME = $home_"),
        "{name} must keep NAVAK_HOME in a temporary folder"
    );
    assert!(
        text.contains("--no-engine-start") && text.contains("fake_agent.exe"),
        "{name} must not let the window start an engine, nor run the real agent"
    );
}

#[test]
fn the_files_scenes_start_the_real_engine_on_their_own_pipe_with_the_fakes() {
    let name = "files-check.ps1";
    for setting in [
        "$env:NAVAK_HOME =",
        "$env:NAVAK_PIPE =",
        "$env:NAVAK_CODEX =",
    ] {
        assert_set_before_start(name, setting, "Start-Process -FilePath $engineExe");
    }
    let text = script(name);
    assert!(
        text.contains("--no-engine-start")
            && text.contains("fake_agent.exe")
            && text.contains("fake_codex.exe"),
        "{name} must not let the window start an engine, nor run a real agent"
    );
    assert!(
        text.contains("$work = Join-Path ([IO.Path]::GetTempPath())")
            && text.contains("$home_ = Join-Path $work"),
        "{name} must keep its home in a temporary folder"
    );
}

#[test]
fn the_split_check_talks_to_the_stand_in_engine_on_its_own_pipe() {
    let name = "split-check.ps1";
    assert_home_is_set_before_the_engine_starts(name);
    assert_set_before_start(
        name,
        "$env:NAVAK_PIPE =",
        "Start-Process -FilePath $fakeExe",
    );
    let text = script(name);
    assert!(
        text.contains("--no-engine-start") && !text.contains("navak-engine"),
        "{name} must never start the real engine"
    );
    assert!(
        text.contains("$work = Join-Path ([IO.Path]::GetTempPath())")
            && text.contains("$env:NAVAK_HOME = Join-Path $work"),
        "{name} must keep NAVAK_HOME in a temporary folder"
    );
}

#[test]
fn the_terminal_check_starts_its_engine_in_its_own_home_on_its_own_pipe() {
    for setting in [
        "$env:NAVAK_HOME =",
        "$env:NAVAK_PIPE =",
        "$env:HOME = $env:USERPROFILE",
        "$env:NAVAK_TEST_TERMINAL_NO_PROFILE = '1'",
    ] {
        assert_set_before_start(
            "term-check.ps1",
            setting,
            "Start-Process -FilePath $engineExe",
        );
    }
    let text = script("term-check.ps1");
    assert!(
        text.contains("'--no-engine-start'") && text.contains("'--no-focus'"),
        "the window must not start an engine of its own or take focus"
    );
}
