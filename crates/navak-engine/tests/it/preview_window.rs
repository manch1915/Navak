use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use super::common::TestEnv;
use navak_core::model::SessionId;
use navak_win::pipe_peer::PeerProcess;
use tokio::io::AsyncWriteExt as _;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Keep handles only to processes of this preview, so that PID reuse and other installed
/// WebViews cannot affect the result.
#[derive(Default)]
struct PreviewProcesses {
    handles: HashMap<u32, PeerProcess>,
    saw_runtime: bool,
    private_bytes: u64,
    process_count: usize,
}

impl PreviewProcesses {
    fn sample(&mut self, engine: u32) -> TestResult {
        let snapshot = navak_win::process::snapshot()?;
        self.private_bytes = 0;
        self.process_count = 0;
        for helper in snapshot.tree(engine) {
            if !helper.name.eq_ignore_ascii_case("navak-browser.exe") {
                continue;
            }
            for child in snapshot.tree(helper.pid) {
                let runtime = child.name.eq_ignore_ascii_case("msedgewebview2.exe");
                if child.pid != helper.pid && !runtime {
                    continue;
                }
                self.private_bytes += child.private_bytes;
                self.process_count += 1;
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.handles.entry(child.pid)
                    && let Ok(handle) = PeerProcess::open(child.pid)
                {
                    entry.insert(handle);
                    self.saw_runtime |= runtime;
                }
            }
        }
        Ok(())
    }

    fn exited(&self) -> TestResult<bool> {
        for process in self.handles.values() {
            if process.is_running()? {
                return Ok(false);
            }
        }
        Ok(self.saw_runtime)
    }
}

/// The real app holds the owner connection, parents the native viewport and uses the
/// regular Start and Open buttons after a person reviewed this disposable project.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires packaged app, engine, browser helper and a fixture server"]
async fn installed_window_shows_its_local_page_and_hides_it_for_the_command_palette() -> TestResult
{
    run_installed_window(Scenario::Open).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires packaged app, engine, browser helper and a fixture server"]
async fn installed_window_explains_why_a_debugging_marker_kept_the_page_closed() -> TestResult {
    run_installed_window(Scenario::DebugMarker).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires packaged app, engine, browser helper and a fixture server"]
async fn installed_window_records_only_frames_explicitly_added_by_the_owner() -> TestResult {
    run_installed_window(Scenario::Recording).await
}

#[derive(Clone, Copy)]
enum Scenario {
    Open,
    Recording,
    DebugMarker,
}

const OPEN_BROWSER_PANEL: &[&str] = &[
    "key:ctrl-k",
    "until:palette=open",
    "type:webview2",
    "until:hits=1",
    "key:enter",
    "until:panel_tab=browser",
    "until:preview_rows=1",
];

struct InstalledPreview {
    engine: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl InstalledPreview {
    fn paths() -> TestResult<Self> {
        let engine =
            PathBuf::from(std::env::var_os("NAVAK_MEASURE_ENGINE").ok_or("missing test engine")?);
        let run = PathBuf::from(
            std::env::var_os("NAVAK_PREVIEW_TEST_RUN")
                .ok_or("run scripts/test-installed-preview.ps1")?,
        );
        if !run.is_absolute()
            || !run
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("navak-preview-"))
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        {
            return Err("missing disposable preview installation".into());
        }
        for (name, dir) in [
            ("NAVAK_HOME", "home"),
            ("USERPROFILE", "user"),
            ("LOCALAPPDATA", "user/AppData/Local"),
            ("APPDATA", "user/AppData/Roaming"),
            ("TEMP", "user/AppData/Local/Temp"),
            ("TMP", "user/AppData/Local/Temp"),
            ("CLAUDE_CONFIG_DIR", "fixture-cli"),
            ("CODEX_HOME", "fixture-codex"),
        ] {
            if std::env::var_os(name).map(PathBuf::from).as_ref() != Some(&run.join(dir)) {
                return Err(
                    format!("{name} must belong to the disposable preview installation").into(),
                );
            }
        }
        Ok(Self {
            engine,
            home: run.join("home"),
            project: run.join("local/preview-project"),
        })
    }

    fn example() -> PathBuf {
        super::common::engine_exe()
            .with_file_name("examples")
            .join("fake_dev_server.exe")
    }

    fn phase_guard(&self) -> TestResult<std::fs::File> {
        // Also covers a child test which is still finishing after its script was interrupted.
        let guard = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.home.join("preview-phase.lock"))?;
        guard.try_lock()?;
        Ok(guard)
    }

    fn launch_file(&self) -> String {
        let server = self.project.join("fake_dev_server.exe");
        let events = self.project.join("viewport-events");
        format!(
            "[[server]]\nname='Fixture'\ncommand={}\nargs=['--lifetime','75','--viewport-log',{},'--marker',{}]\nport=4217\nauto_port=true\n",
            toml::Value::String(server.to_string_lossy().into_owned()),
            toml::Value::String(events.to_string_lossy().into_owned()),
            toml::Value::String(
                self.project
                    .join("server-started")
                    .to_string_lossy()
                    .into_owned()
            ),
        )
    }

    fn seed(&self, env: &TestEnv) -> TestResult<SessionId> {
        std::fs::create_dir(&self.project)?;
        std::fs::create_dir(self.project.join(".navak"))?;
        std::fs::copy(Self::example(), self.project.join("fake_dev_server.exe"))?;
        std::fs::write(self.project.join(".navak/launch.toml"), self.launch_file())?;
        let mut config = navak_core::config::Config::load(&env.config_path())?;
        config.claude.path = Some(self.home.join("no-claude.exe"));
        config.history.projects_dir = Some(self.home.join("history"));
        config.save(&self.home.join("config/config.toml"))?;
        std::fs::create_dir(self.home.join("data"))?;
        let mut draft = env.new_session();
        draft.agent = navak_core::model::AgentKind::Codex;
        draft.cwd = self.project.to_string_lossy().into_owned();
        draft.title = Some("LocalPreviewFixture".into());
        let session = navak_store::Db::open(self.home.join("data/navak.db"))?
            .create_session(&draft)?
            .id;
        std::fs::write(self.home.join("session-id"), session.as_str())?;
        Ok(session)
    }

    fn use_home(&self, env: &mut TestEnv) {
        env.extra_env.push((
            "NAVAK_HOME".into(),
            self.home.to_string_lossy().into_owned(),
        ));
    }

    fn approved_session(&self) -> TestResult<SessionId> {
        let session = SessionId(std::fs::read_to_string(self.home.join("session-id"))?);
        if std::fs::read_to_string(self.project.join(".navak/launch.toml"))? != self.launch_file()
            || std::fs::read(self.project.join("fake_dev_server.exe"))?
                != std::fs::read(Self::example())?
        {
            return Err("the fixture launch file or executable changed after preparation".into());
        }
        let db = navak_store::Db::open(self.home.join("data/navak.db"))?;
        for id in db.outbox_ids_in(navak_ipc::OutboxState::Approved)? {
            if let Some((origin, cwd, target)) = db.preview_review_target(&id)?
                && origin == session
                && std::path::Path::new(&cwd) == self.project
                && db.preview_approved(&session, &target)?
            {
                return Ok(session);
            }
        }
        Err("positive preview scenarios incomplete: the owner has not approved this fixture".into())
    }

    fn window(&self, env: &TestEnv, chain: &[&str]) -> std::process::Command {
        let mut command = navak_win::spawn::command(self.engine.with_file_name("navak-app.exe"));
        command
            .env("NAVAK_HOME", &self.home)
            .env("NAVAK_PIPE", &env.pipe)
            .env("NAVAK_TEST_OFFSCREEN", "1")
            .args([
                "--offscreen",
                "--no-focus",
                "--no-engine-start",
                "--act=pick:LocalPreviewFixture",
            ])
            .arg(format!("--palette-act={}", chain.join(",")));
        command
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "interactive preparation, selected explicitly by the owner"]
async fn prepare_owner_review_of_installed_fixture() -> TestResult {
    if std::env::var("NAVAK_PREVIEW_MANUAL_REVIEW").as_deref() != Ok("1") {
        return Err("manual review was not requested".into());
    }
    let mut env = TestEnv::new("installed-preview-owner");
    let fixture = InstalledPreview::paths()?;
    let _phase = fixture.phase_guard()?;
    fixture.seed(&env)?;
    fixture.use_home(&mut env);
    env.start_engine().await;
    // This visible, ordinary window receives no probe, keystrokes or supplied decision.
    let mut window = navak_win::spawn::command(fixture.engine.with_file_name("navak-app.exe"));
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("NAVAK_TEST_")
        {
            window.env_remove(key);
        }
    }
    window
        .arg("--no-engine-start")
        .env("NAVAK_HOME", &fixture.home)
        .env("NAVAK_PIPE", &env.pipe);
    let status = tokio::process::Command::from(window)
        .kill_on_drop(true)
        .status()
        .await?;
    if !status.success() {
        return Err("owner review window exited unsuccessfully".into());
    }
    fixture.approved_session()?;
    if fixture.project.join("server-started").try_exists()? {
        return Err(
            "manual preparation expects review only; the fixture server was already started".into(),
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the packaged app and engine and the fixture server"]
async fn installed_review_waits_for_owner_without_starting_server() -> TestResult {
    let mut env = TestEnv::new("installed-preview-review");
    let fixture = InstalledPreview::paths()?;
    let _phase = fixture.phase_guard()?;
    let session = fixture.seed(&env)?;
    let database = fixture.home.join("data/navak.db");
    fixture.use_home(&mut env);
    let engine_index = env.start_engine().await;

    let mut chain = OPEN_BROWSER_PANEL.to_vec();
    chain.extend([
        "tab-to:review",
        "key:enter",
        "until:preview_review_held=true",
        "expect:preview_running=false",
        "quit",
    ]);
    let output = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::from(fixture.window(&env, &chain))
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && report.contains("PALETTE failed=0")
            && report.contains("step=until(preview_review_held=true)"),
        "{report}"
    );
    let db = navak_store::Db::open(&database)?;
    let pending = db.outbox_ids_in(navak_ipc::OutboxState::Pending)?;
    let [id] = pending.as_slice() else {
        panic!("expected one pending review, found {}", pending.len());
    };
    let entry = db.outbox_entry(id)?;
    assert_eq!(entry.session_id, session);
    assert_eq!(entry.class, navak_store::PREVIEW_LAUNCH_CLASS);
    let (_, _, target) = db
        .preview_review_target(id)?
        .ok_or("missing launch review target")?;
    assert!(!db.preview_approved(&session, &target)?);
    assert!(!fixture.project.join("server-started").try_exists()?);
    assert!(
        navak_win::process::snapshot()?
            .tree(env.engine_pid(engine_index))
            .iter()
            .all(|process| !process.name.eq_ignore_ascii_case("fake_dev_server.exe"))
    );
    Ok(())
}

fn recording_files(folder: &std::path::Path) -> TestResult<HashSet<PathBuf>> {
    match std::fs::read_dir(folder) {
        Ok(entries) => Ok(entries
            .map(|entry| entry.map(|file| file.path()))
            .collect::<Result<_, _>>()?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(error) => Err(error.into()),
    }
}

async fn run_installed_window(scenario: Scenario) -> TestResult {
    let mut env = TestEnv::new("installed-preview-window");
    let fixture = InstalledPreview::paths()?;
    let _phase = fixture.phase_guard()?;
    let session = fixture.approved_session()?;
    fixture.use_home(&mut env);
    let events = fixture.project.join("viewport-events");
    std::fs::write(&events, "")?;
    let recordings = navak_core::paths::Paths::under(&fixture.home)
        .data_dir()
        .join("recordings")
        .join(format!("session-{session}"));
    let prior_recordings = recording_files(&recordings)?;
    let engine_index = env.start_engine().await;
    let _debug_marker = if let Scenario::DebugMarker = scenario {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let paths = navak_core::paths::Paths::under(&fixture.home);
        let profile = navak_win::webview_policy::ProfileDir::prepare(
            &paths,
            fixture.engine.parent().ok_or("missing engine directory")?,
            navak_win::webview_policy::Profile::Owner,
        )?;
        // The marker belongs to this case, including if the test process exits abruptly.
        Some(
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(profile.udf().join("DevToolsActivePort"))?,
        )
    } else {
        None
    };
    let mut chain = OPEN_BROWSER_PANEL.to_vec();
    chain.extend([
        "tab-to:start",
        "key:enter",
        "until:preview_running=true",
        "tab-to:page",
        "key:enter",
    ]);
    let theme = std::env::var("NAVAK_PREVIEW_TEST_THEME").ok();
    let theme = theme
        .as_deref()
        .filter(|name| matches!(*name, "dark" | "light"));
    let expected = match scenario {
        Scenario::Open => {
            chain.extend([
                "until:preview_visible=true",
                "until:location=true",
                "expect:preview_preset=responsive",
                "tab-to:launch-details",
                "expect:launch_details=collapsed",
                "key:enter",
                "until:launch_details=expanded",
                "key:space",
                "until:launch_details=collapsed",
                "tab-to:phone",
                "key:enter",
                "until:preview_preset=phone",
                "until:fixture_css=phone",
                "tab-to:tablet",
                "key:space",
                "until:preview_preset=tablet",
                "until:fixture_css=tablet",
                if theme.is_some() {
                    "wait:180"
                } else {
                    "wait:6"
                },
                "tab-to:responsive",
                "key:enter",
                "until:preview_preset=responsive",
                "tab-to:reload",
                "key:enter",
                "until:preview_reloads=1",
                "expect:preview_visible=true",
                "tab-to:address",
                "key:enter",
                "until:editing=true",
                "address:",
                "key:enter",
                "until:rejected=true",
                // Filling the field requires keyboard focus to have stayed with the editor.
                "address:/details?day=monday",
                "key:enter",
                "until:editing=false",
                "until:back=true",
                "until:tabs=1",
                "tab-to:address",
                "key:enter",
                "until:editing=true",
                "address:/unfinished",
                "tab-to:new-tab",
                "key:enter",
                "until:active_tab=2",
                "until:location=true",
                "expect:tabs=2",
                "expect:back=false",
                if theme.is_some() {
                    "wait:180"
                } else {
                    "wait:6"
                },
                "tab-to:tab-1",
                "key:enter",
                "until:active_tab=1",
                "until:back=true",
                "expect:editing=true",
                "key:ctrl-k",
                "until:palette=open",
                "expect:preview_visible=false",
                "expect:preview_stage=covered",
                "expect:tabs=2",
                "key:escape",
                "until:palette=closed",
                "until:preview_visible=true",
                "expect:active_tab=1",
                "expect:editing=true",
                "expect:back=true",
                "tab-to:go",
                "key:enter",
                "until:editing=false",
                "tab-to:tab-2",
                "key:enter",
                "until:active_tab=2",
                "until:location=true",
                "tab-to:close-tab",
                "key:enter",
                "until:tabs=1",
                "until:back=true",
                "tab-to:back",
                "key:enter",
                "until:forward=true",
                "tab-to:forward",
                "key:enter",
                "until:forward=false",
                "tab-to:address",
                "key:enter",
                "until:editing=true",
                "address:https://outside.invalid/",
                "key:enter",
                "until:rejected=true",
                "expect:preview_visible=true",
                // Return to the rejected editor itself. Address(...) only succeeds
                // when the editor owns focus, so an extra Tab would mask a regression.
                "key:ctrl-k",
                "until:palette=open",
                "expect:preview_visible=false",
                "key:escape",
                "until:palette=closed",
                "until:preview_visible=true",
                "expect:rejected=true",
                "address:/corrected-draft",
                "key:escape",
                "until:editing=false",
                "tab-to:restart",
                "key:enter",
                "until:preview_restarts=1",
                "expect:preview_stage=closed",
                "expect:preview_visible=false",
                "tab-to:page",
                "key:enter",
                "until:preview_visible=true",
                "expect:preview_preset=responsive",
                "tab-to:page",
                "key:enter",
                "until:preview_stage=closed",
                "expect:preview_visible=false",
                "wait:360",
            ]);
            "step=until(preview_visible=true)"
        }
        Scenario::Recording => {
            chain.extend([
                "until:preview_visible=true",
                "until:location=true",
                "until:active_tab=1",
                "tab-to:preview-record-start",
                "key:enter",
                "until:recording=0",
                "tab-to:preview-record-add",
                "key:enter",
                "until:recording=1",
                "tab-to:preview-record-cancel",
                "key:enter",
                "until:recording=idle",
                "tab-to:preview-record-start",
                "key:enter",
                "until:recording=0",
                "tab-to:preview-record-add",
                "key:enter",
                "until:recording=1",
                "tab-to:preview-record-add",
                "key:enter",
                "until:recording=2",
                "tab-to:preview-record-save",
                "key:enter",
                "until:recording=saved",
                "tab-to:page",
                "key:enter",
                "until:preview_stage=closed",
            ]);
            "step=until(recording=saved)"
        }
        Scenario::DebugMarker => {
            chain.extend([
                "until:preview_stage=blocked_debug_port",
                "expect:preview_visible=false",
            ]);
            "step=until(preview_stage=blocked_debug_port)"
        }
    };
    chain.push("quit");
    let mut command = fixture.window(&env, &chain);
    if let Some(theme) = theme {
        command.arg(format!("--theme={theme}"));
    }
    if matches!(scenario, Scenario::Open) {
        command.stdin(std::process::Stdio::piped());
    }
    // Keep the probe's last observed state even when a later step times out.
    let trace = env.home().join("preview-window.trace");
    command.stdout(std::fs::File::create(&trace)?);
    let mut window = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    let mut fixture_input = window.stdin.take();
    let mut css_receipts = [("phone", b'P'), ("tablet", b'T')].into_iter().peekable();
    let mut processes = PreviewProcesses::default();
    let mut exited_before_window = false;
    let mut measurements = [None; 2];
    let mut sample = tokio::time::interval(Duration::from_millis(100));
    sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let out = tokio::time::timeout(Duration::from_secs(80), async {
        loop {
            tokio::select! {
                biased;
                out = window.wait() => break TestResult::Ok(out?),
                _ = sample.tick() => {
                    if let Some(input) = fixture_input.as_mut()
                        && let Some(&(preset, receipt)) = css_receipts.peek()
                        && let Ok(observed) = std::fs::read_to_string(&events)
                        && observed.lines().any(|event| event == preset)
                        && observed.lines().any(|event| event == "touch")
                    {
                        input.write_all(&[receipt]).await?;
                        css_receipts.next();
                    }
                    let previous = processes.handles.len();
                    processes.sample(env.engine_pid(engine_index))?;
                    if let Ok(trace) = std::fs::read_to_string(&trace) {
                        if let Some(failure) = trace.lines().find(|line| line.starts_with("PALETTE expect_failed")) {
                            let reasons: Vec<_> = env.engine_stderr(engine_index)
                                .lines()
                                .filter(|line| line.contains("preview: page could not open"))
                                .map(str::to_owned)
                                .collect();
                            let events = std::fs::read_to_string(&events).unwrap_or_default();
                            let entries = events.lines().filter(|event| *event == "entry").count();
                            let documents = events.lines().filter(|event| *event == "document").count();
                            return Err(format!(
                                "offscreen preview: {failure}\n{reasons:?}, saw_runtime={}, processes={}, entries={entries}, documents={documents}",
                                processes.saw_runtime, processes.process_count,
                            ).into());
                        }
                        if theme.is_some() && let Some(last) = trace.lines().last() {
                            for (i, state) in ["tabs=1 active_tab=1", "tabs=2 active_tab=2"].iter().enumerate() {
                                if measurements[i].is_none() && last.contains(state) && last.contains("location=true") && processes.saw_runtime {
                                    measurements[i] = Some((processes.process_count, processes.private_bytes));
                                }
                            }
                        }
                    }
                    if previous != processes.handles.len() {
                        exited_before_window = false;
                    }
                    exited_before_window |= processes.exited()?;
                }
            }
        }
    })
    .await;
    let report = std::fs::read_to_string(trace)?;
    let out = out.map_err(|_| {
        let steps: Vec<_> = report
            .lines()
            .rev()
            .filter(|s| s.starts_with("PALETTE"))
            .take(4)
            .collect();
        format!("offscreen window timed out, latest steps: {steps:?}")
    })??;
    let engine_log = env.engine_stderr(engine_index);
    for (i, sample) in measurements.into_iter().enumerate() {
        if let Some((processes, bytes)) = sample {
            println!(
                "preview_tabs={} processes={processes} private_bytes={bytes}",
                i + 1
            );
        }
    }
    let page_diagnostics: Vec<_> = engine_log
        .lines()
        .filter(|line| line.contains("preview: page could not open"))
        .collect();
    assert!(
        out.success()
            && report.contains("PALETTE done")
            && !report.contains("expect_failed")
            && report.contains(expected),
        "{report}\n{page_diagnostics:?}"
    );
    match scenario {
        Scenario::Open => {
            let events = std::fs::read_to_string(events)?;
            for expected in ["phone", "tablet", "touch"] {
                assert!(
                    events.lines().any(|event| event == expected),
                    "missing CSS event {expected}: {events}"
                );
            }
            assert_eq!(
                events.lines().filter(|event| *event == "entry").count(),
                3,
                "only a new tab or view should request the project root: {events}"
            );
            assert!(
                events.lines().filter(|event| *event == "document").count() >= 3,
                "the opened, reloaded and reopened views should reach the schedule: {events}"
            );
            assert!(
                events.lines().any(|event| event == "details"),
                "the address editor did not navigate to the chosen route: {events}"
            );
            assert!(
                events.lines().any(|event| event == "saved-draft"),
                "the address draft did not survive switching tabs and opening the command palette"
            );
            assert!(
                processes.saw_runtime,
                "the preview never started its WebView2 runtime"
            );
            assert!(
                exited_before_window && processes.exited()?,
                "preview processes outlived the explicit close of the project page"
            );
        }
        Scenario::Recording => {
            let after = recording_files(&recordings)?;
            assert!(
                prior_recordings.is_subset(&after),
                "previous recordings must survive a retry"
            );
            let mut added = after.difference(&prior_recordings);
            let path = added.next().ok_or("missing saved recording")?;
            assert!(added.next().is_none(), "only the saved take may remain");
            assert_eq!(path.extension().and_then(|s| s.to_str()), Some("gif"));
            assert!(
                std::fs::metadata(path)?.len() <= navak_artifacts::recording::MAX_GIF_BYTES as u64
            );
            let mut gif = gif::DecodeOptions::new().read_info(std::fs::File::open(path)?)?;
            assert!(gif.width() > 0 && gif.height() > 0);
            let mut count = 0;
            while gif.read_next_frame()?.is_some() {
                count += 1;
            }
            assert_eq!(
                count, 2,
                "only explicit frame additions belong to the saved GIF"
            );
        }
        Scenario::DebugMarker => assert!(
            processes.handles.is_empty(),
            "browser started with the debugging marker"
        ),
    }
    Ok(())
}
