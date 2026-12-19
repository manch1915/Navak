//! Finding, starting, stopping and connecting to the engine.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use navak_ipc::{Client, ClientError};

/// Overrides where `navak` looks for the engine executable.
pub(crate) const ENGINE_ENV: &str = "NAVAK_ENGINE";
/// Overrides the name of the sign-in registry value. Tests set it so they
/// never touch the real `Navak` value.
pub(crate) const AUTOSTART_VALUE_ENV: &str = "NAVAK_AUTOSTART_VALUE";
/// The sign-in registry value under `HKCU\…\Run`.
pub(crate) const AUTOSTART_VALUE: &str = "Navak";

/// How long a freshly started engine gets to answer.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a stopping engine gets to put sessions to sleep and exit.
const STOP_TIMEOUT: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_millis(100);

pub(crate) const CLIENT_NAME: &str = "navak-cli";

/// Connects to a running engine.
pub(crate) async fn connect() -> Result<Client, ClientError> {
    Client::connect(CLIENT_NAME, env!("CARGO_PKG_VERSION")).await
}

/// Connects, starting the engine first when it is not running and `autostart` allows.
pub(crate) async fn connect_or_start(autostart: bool) -> anyhow::Result<Client> {
    match connect().await {
        Ok(client) => Ok(client),
        Err(ClientError::EngineNotRunning { .. }) if autostart => {
            eprintln!("starting the Navak engine...");
            let pid = start_detached().await?;
            eprintln!("engine started, pid {pid}");
            Ok(connect().await?)
        }
        Err(ClientError::EngineNotRunning { .. }) => {
            bail!("the Navak engine is not running; start it with `navak engine start`")
        }
        Err(err) => Err(err.into()),
    }
}

/// Where the engine executable is: `NAVAK_ENGINE`, or next to this program.
pub(crate) fn engine_executable() -> anyhow::Result<PathBuf> {
    if let Some(path) = std::env::var_os(ENGINE_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let me = std::env::current_exe().context("finding the navak executable")?;
    let engine = me.with_file_name("navak-engine.exe");
    if !engine.is_file() {
        bail!(
            "the engine is not installed next to navak: {} does not exist",
            engine.display()
        );
    }
    Ok(engine)
}

/// The autostart registry value name.
pub(crate) fn autostart_value() -> String {
    std::env::var(AUTOSTART_VALUE_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| AUTOSTART_VALUE.to_owned())
}

/// The settings folder, where the user's autostart choice is kept.
fn choice_dir() -> Option<std::path::PathBuf> {
    navak_core::paths::Paths::from_env()
        .ok()
        .map(|paths| paths.config_dir().to_path_buf())
}

/// Starts the engine fully detached and waits until it answers. Returns its pid.
///
/// Detached through [`navak_win::spawn_detached`], not `std::process::Command`: the
/// engine must not inherit this process's handles, or a caller reading our output
/// through a pipe (`navak sessions --json | jq`) would wait until the engine exits.
pub(crate) async fn start_detached() -> anyhow::Result<u32> {
    let program = engine_executable()?;
    let pid = navak_win::spawn_detached(&program, &[], None)
        .with_context(|| format!("starting {}", program.display()))?;
    wait_until_ready(pid).await
}

/// Waits until a just-started engine answers `engine.status`.
async fn wait_until_ready(started: u32) -> anyhow::Result<u32> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(client) = connect().await
            && let Ok(status) = client.status().await
        {
            // Another engine may have won a race; then it is the one we want.
            return Ok(status.pid);
        }
        if !process_alive(started) {
            bail!(
                "the engine exited at once; its log is in the logs directory shown by `navak paths`"
            );
        }
        if Instant::now() >= deadline {
            bail!("the engine did not answer within {START_TIMEOUT:?}");
        }
        tokio::time::sleep(POLL).await;
    }
}

/// `navak engine start`.
pub(crate) async fn start(foreground: bool) -> anyhow::Result<ExitCode> {
    if let Ok(client) = connect().await {
        println!(
            "the Navak engine is already running (pid {})",
            client.welcome().pid
        );
        return Ok(ExitCode::SUCCESS);
    }
    if foreground {
        return run_foreground().await;
    }
    let pid = start_detached().await?;
    println!("Navak engine started (pid {pid})");
    Ok(ExitCode::SUCCESS)
}

/// Runs the engine in this console. Ctrl+C reaches the engine too (same
/// console); this process only waits for it to finish its shutdown.
async fn run_foreground() -> anyhow::Result<ExitCode> {
    let program = engine_executable()?;
    // The one child that keeps a console: the engine shares this one, so
    // Ctrl+C here reaches it. A console-less child would never see it.
    let mut child = tokio::process::Command::new(&program)
        .arg("--foreground")
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status.context("waiting for the engine")?,
            // Swallow Ctrl+C here: the engine got it as well and is stopping.
            _ = tokio::signal::ctrl_c() => {}
        }
    };
    Ok(match status.code() {
        Some(0) => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        None => ExitCode::FAILURE,
    })
}

/// `navak engine stop`: asks for a graceful shutdown and waits for the process to end.
pub(crate) async fn stop() -> anyhow::Result<ExitCode> {
    let client = match connect().await {
        Ok(client) => client,
        Err(ClientError::EngineNotRunning { .. }) => {
            println!("the Navak engine is not running");
            return Ok(ExitCode::SUCCESS);
        }
        Err(err) => return Err(err.into()),
    };
    let pid = client.welcome().pid;
    client.shutdown_engine().await?;
    drop(client);
    let deadline = Instant::now() + STOP_TIMEOUT;
    while process_alive(pid) {
        if Instant::now() >= deadline {
            bail!("the engine (pid {pid}) did not stop within {STOP_TIMEOUT:?}");
        }
        tokio::time::sleep(POLL).await;
    }
    println!("Navak engine stopped");
    Ok(ExitCode::SUCCESS)
}

/// `navak engine prepare-update`: asks the engine to get ready for an update
/// and waits until its process is gone, so its files can be replaced.
pub(crate) async fn prepare_update(
    turn_wait: Option<Duration>,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let client = match connect().await {
        Ok(client) => client,
        Err(ClientError::EngineNotRunning { .. }) => {
            println!("the Navak engine is not running");
            return Ok(ExitCode::SUCCESS);
        }
        Err(err) => return Err(err.into()),
    };
    let pid = client.welcome().pid;
    let ready = match client.prepare_update(turn_wait).await {
        Ok(ready) => ready,
        Err(ClientError::UnsupportedVersion { message }) => {
            bail!("{message}; stop it with `navak engine stop` instead")
        }
        Err(ClientError::Rpc(err)) if err.code == navak_ipc::ErrorCode::UnknownMethod => {
            bail!(
                "the engine does not know engine.prepare_update (it is older than protocol 1.14); stop it with `navak engine stop` instead"
            )
        }
        Err(err) => return Err(err.into()),
    };
    drop(client);
    if json {
        crate::commands::print_json(&ready)?;
    } else {
        print!("{}", crate::format::update_ready_text(&ready));
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    while process_alive(pid) {
        if Instant::now() >= deadline {
            bail!(
                "the engine (pid {pid}) saved everything but did not exit within {STOP_TIMEOUT:?}"
            );
        }
        tokio::time::sleep(POLL).await;
    }
    if !json {
        println!("Navak engine stopped; it can be replaced now");
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether a process with this id still runs.
fn process_alive(pid: u32) -> bool {
    match navak_win::process::snapshot() {
        Ok(snapshot) => snapshot.get(pid).is_some(),
        // Cannot tell; assume it ended rather than wait for nothing.
        Err(_) => false,
    }
}

/// `navak engine autostart on|off|status`.
pub(crate) fn autostart(mode: crate::args::AutostartMode) -> anyhow::Result<ExitCode> {
    use crate::args::AutostartMode;
    let value = autostart_value();
    match mode {
        // The user's choice is remembered in the settings folder, so a later installation
        // does not turn back on what the user turned off.
        AutostartMode::On => {
            let engine = engine_executable()?;
            let dir = choice_dir();
            let line = navak_win::autostart::turn_on_by_user(
                &navak_win::autostart::RunKey,
                &value,
                &engine,
                dir.as_deref(),
            )
            .with_context(|| format!("writing the sign-in entry {value:?}"))?;
            println!("autostart on: {line}");
        }
        AutostartMode::Off => {
            let dir = choice_dir();
            navak_win::autostart::turn_off_by_user(
                &navak_win::autostart::RunKey,
                &value,
                dir.as_deref(),
            )
            .with_context(|| format!("removing the sign-in entry {value:?}"))?;
            println!("autostart off");
        }
        AutostartMode::Status => {
            match navak_win::autostart::is_enabled(&value)
                .with_context(|| format!("reading the sign-in entry {value:?}"))?
            {
                Some(line) => println!("autostart on: {line}"),
                None => println!("autostart off"),
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
