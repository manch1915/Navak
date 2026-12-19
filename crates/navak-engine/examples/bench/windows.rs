//! `just bench`: how fast the engine is ready, and how fast `navak sessions` answers.
//!
//! - engine ready: process start until the first `engine.status` answer, with
//!   a fresh throw-away home each run (includes creating the database);
//! - `navak sessions`: the whole CLI process, start to exit, against a running
//!   engine with a few sessions.
//!
//! Prints every run and the median. Uses the release binaries next to this example.

use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_ipc::{Client, ClientConfig};

const RUNS: usize = 7;

pub(super) fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("bench: {err}");
            ExitCode::FAILURE
        }
    }
}

fn target_dir() -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    me.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot find the target directory".to_owned())
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn run() -> Result<(), String> {
    let target = target_dir()?;
    let engine = target.join("navak-engine.exe");
    let cli = target.join("navak.exe");
    for exe in [&engine, &cli] {
        if !exe.is_file() {
            return Err(format!("{} is missing; build it first", exe.display()));
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let mut ready = Vec::new();
        for run in 0..RUNS {
            let home = tempfile::tempdir().map_err(|e| e.to_string())?;
            let pipe = format!(r"\\.\pipe\navak-bench-{}-{run}", std::process::id());
            write_config(home.path())?;
            let (took, client, mut child) = start(&engine, home.path(), &pipe).await?;
            println!("engine ready, run {}: {}", run + 1, ms(took));
            ready.push(took);
            stop(client, &mut child).await?;
        }

        let home = tempfile::tempdir().map_err(|e| e.to_string())?;
        let pipe = format!(r"\\.\pipe\navak-bench-{}-cli", std::process::id());
        write_config(home.path())?;
        let (_, client, mut child) = start(&engine, home.path(), &pipe).await?;
        for _ in 0..20 {
            client
                .create_session(NewSession {
                    provider: None,
                    agent: AgentKind::Claude,
                    cwd: home.path().display().to_string(),
                    title: Some("bench".to_owned()),
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        let mut listing = Vec::new();
        for run in 0..RUNS {
            let begun = Instant::now();
            let status = navak_win::spawn::command(&cli)
                .args(["sessions", "--no-autostart"])
                .env("NAVAK_HOME", home.path())
                .env("NAVAK_PIPE", &pipe)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            let took = begun.elapsed();
            if !status.success() {
                return Err(format!("navak sessions failed: {status}"));
            }
            println!("navak sessions, run {}: {}", run + 1, ms(took));
            listing.push(took);
        }
        stop(client, &mut child).await?;
        println!("median engine ready:   {}", ms(median(ready)));
        println!("median navak sessions: {}", ms(median(listing)));
        Ok(())
    })
}

fn write_config(home: &Path) -> Result<(), String> {
    let dir = home.join("config");
    let history = home.join("history");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&history).map_err(|e| e.to_string())?;
    let text = format!(
        "schema_version = 4\n[history]\nrescan_minutes = 0\nprojects_dir = '{}'\n[notifications]\nenabled = false\n[search]\nenabled = false\n",
        history.display()
    );
    std::fs::write(dir.join("config.toml"), text).map_err(|e| e.to_string())
}

async fn start(
    engine: &Path,
    home: &Path,
    pipe: &str,
) -> Result<(Duration, Client, std::process::Child), String> {
    let begun = Instant::now();
    let child = navak_win::spawn::command(engine)
        .env("NAVAK_HOME", home)
        .env("NAVAK_PIPE", pipe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    loop {
        let mut config = ClientConfig::new("bench", "0");
        config.pipe_name = pipe.to_owned();
        if let Ok(client) = Client::connect_with(config).await
            && client.status().await.is_ok()
        {
            return Ok((begun.elapsed(), client, child));
        }
        if begun.elapsed() > Duration::from_secs(20) {
            return Err("the engine did not answer".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn stop(client: Client, child: &mut std::process::Child) -> Result<(), String> {
    client.shutdown_engine().await.map_err(|e| e.to_string())?;
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            return Err("the engine did not stop".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}
