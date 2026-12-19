//! `just budget`: the engine's idle memory against its budgets.
//!
//! Starts the release engine in four scenarios in a throw-away home and pipe:
//! 1. with an empty history and no MCP servers, waits until it is idle and
//!    measures it (the MCP gateway runs, with nothing to serve);
//! 2. the same with [`MCP_SERVERS`] servers in `mcp.toml`, none of them
//!    running, against the 30 MB budget of the gateway stage;
//! 3. pointed at the user's real Claude Code history (read only, indexed into
//!    the throw-away database), waits for the import, then measures again;
//! 4. with one session of the fake agent (`examples/fake_agent.rs`) whose
//!    turns fill the catch-up buffer of the event bus, and a client still
//!    subscribed to it: the cost of a live feed.
//!
//! With `NAVAK_TEST_OFFSCREEN=1` the temporary profiles disable the tray and use a
//! generated transcript for the import scenario.
//!
//! Fails when a working set exceeds its budget. Never touches the real Navak
//! data, pipe, credentials or running engine.

use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode, Stdio};
use std::time::{Duration, Instant};

use navak_ipc::{Call, Client, ClientConfig, RescanSummary};

const BUDGET_BYTES: u64 = 40 * 1024 * 1024;
/// The whole engine with the gateway and configured, idle MCP servers.
const MCP_BUDGET_BYTES: u64 = 30 * 1024 * 1024;
/// Servers configured for the second measurement.
const MCP_SERVERS: usize = 20;
const SETTLE: Duration = Duration::from_secs(10);

pub(super) fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("budget: {err}");
            ExitCode::FAILURE
        }
    }
}

fn engine_exe() -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    // target/<profile>/examples/budget.exe → target/<profile>/navak-engine.exe
    let engine = me
        .parent()
        .and_then(Path::parent)
        .map(|dir| dir.join("navak-engine.exe"))
        .ok_or("cannot find the target directory")?;
    if engine.is_file() {
        Ok(engine)
    } else {
        Err(format!("{} is missing; build it first", engine.display()))
    }
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
}

fn run() -> Result<bool, String> {
    let engine = engine_exe()?;
    let home = tempfile::tempdir().map_err(|e| e.to_string())?;
    let empty_history = home.path().join("empty-history");
    std::fs::create_dir_all(&empty_history).map_err(|e| e.to_string())?;
    let pipe = format!(r"\\.\pipe\navak-budget-{}", std::process::id());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;

    let offscreen = matches!(std::env::var("NAVAK_TEST_OFFSCREEN").as_deref(), Ok("1"));
    println!("engine: {}", engine.display());
    if offscreen {
        println!("offscreen test profile: tray disabled; synthetic import");
    }
    write_config(home.path(), &empty_history, offscreen)?;
    let idle = runtime.block_on(measure(&engine, home.path(), &pipe, false))?;
    println!(
        "idle, empty history:      working set {}, private {}",
        mb(idle.0),
        mb(idle.1)
    );
    let mut ok = idle.0 <= BUDGET_BYTES;

    write_mcp_config(home.path(), MCP_SERVERS)?;
    let with_servers = runtime.block_on(measure(&engine, home.path(), &pipe, false))?;
    println!(
        "idle, {MCP_SERVERS} MCP servers:      working set {}, private {} (budget {})",
        mb(with_servers.0),
        mb(with_servers.1),
        mb(MCP_BUDGET_BYTES)
    );
    ok &= with_servers.0 <= MCP_BUDGET_BYTES;
    std::fs::remove_file(home.path().join("config").join("mcp.toml")).map_err(|e| e.to_string())?;
    let history = if offscreen {
        Some(synthetic_history(home.path())?)
    } else {
        navak_agents::claude::history::default_projects_dir().filter(|dir| dir.is_dir())
    };
    match history {
        Some(projects) => {
            write_config(home.path(), &projects, offscreen)?;
            let imported = runtime.block_on(measure(&engine, home.path(), &pipe, true))?;
            let kind = if offscreen { "synthetic" } else { "real" };
            println!(
                "idle, {kind} history:       working set {}, private {}",
                mb(imported.0),
                mb(imported.1)
            );
            ok &= imported.0 <= BUDGET_BYTES;
        }
        None => println!("no Claude Code history on this machine; second measurement skipped"),
    }
    let fake = engine.with_file_name("examples").join("fake_agent.exe");
    if fake.is_file() {
        write_feed_config(home.path(), &empty_history, &fake, offscreen)?;
        let feed = runtime.block_on(measure_feed(&engine, home.path(), &pipe))?;
        println!(
            "idle, 1 session, subscribed, full catch-up buffer: working set {}, private {} (budget {})",
            mb(feed.0),
            mb(feed.1),
            mb(MCP_BUDGET_BYTES)
        );
        ok &= feed.0 <= MCP_BUDGET_BYTES;
    } else {
        println!("{} is missing; feed measurement skipped", fake.display());
    }
    println!(
        "budget {}: {}",
        mb(BUDGET_BYTES),
        if ok { "OK" } else { "EXCEEDED" }
    );
    Ok(ok)
}

fn synthetic_history(home: &Path) -> Result<PathBuf, String> {
    let projects = home.join("fixture-projects");
    let bucket = projects.join("budget-project");
    let work = home.join("fixture-work");
    std::fs::create_dir_all(&bucket).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let session = uuid::Uuid::new_v4().to_string();
    let row = serde_json::json!({
        "type": "user", "sessionId": session, "uuid": uuid::Uuid::new_v4().to_string(),
        "parentUuid": null, "cwd": work, "timestamp": "2026-01-01T00:00:00Z",
        "message": {"role": "user", "content": "Synthetic idle budget check"}
    });
    std::fs::write(bucket.join(format!("{session}.jsonl")), format!("{row}\n"))
        .map_err(|e| e.to_string())?;
    Ok(projects)
}

/// Turns sent to fill the catch-up buffer: each carries a 16 KiB message the
/// fake agent echoes four times (user echo, delta, answer, result), about
/// 70 KB of events, so 20 turns pass the 1 MiB the bus keeps.
const FEED_TURNS: usize = 20;

fn write_feed_config(
    home: &Path,
    history: &Path,
    fake: &Path,
    offscreen: bool,
) -> Result<(), String> {
    let text = format!(
        "schema_version = 4\n[sessions]\nidle_sleep_seconds = 600\n[claude]\npath = {}\n\
         [history]\nrescan_minutes = 0\nprojects_dir = {}\n[notifications]\nenabled = false\n[search]\nenabled = false\n",
        toml::Value::String(fake.to_string_lossy().into_owned()),
        toml::Value::String(history.to_string_lossy().into_owned())
    );
    save_config(home, text, offscreen)
}

/// Like [`measure`], with a session whose events fill the bus's catch-up
/// buffer and a client that stays subscribed while the engine is measured.
async fn measure_feed(engine: &Path, home: &Path, pipe: &str) -> Result<(u64, u64), String> {
    use navak_core::model::{AgentKind, NewSession, QueueStatus, SessionClass};

    let mut child = spawn(engine, home, pipe)?;
    let started = Instant::now();
    let client = loop {
        if let Some(client) = connect(pipe).await {
            break client;
        }
        if started.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            return Err("the engine did not answer".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let work = home.join("feed-work");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let session = client
        .create_session(NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: work.display().to_string(),
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    let mut events = client.events();
    client
        .resume_events(session.id.clone(), None)
        .await
        .map_err(|e| e.to_string())?;
    let text = "feed ".repeat(16 * 1024 / 5);
    for _ in 0..FEED_TURNS {
        let item = client
            .send(session.id.clone(), text.clone(), false)
            .await
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            while let Ok(Some(_)) =
                tokio::time::timeout(Duration::from_millis(1), events.next()).await
            {}
            let queue = client
                .queue(session.id.clone())
                .await
                .map_err(|e| e.to_string())?;
            if queue
                .iter()
                .any(|i| i.id == item.id && i.status == QueueStatus::Done)
            {
                break;
            }
            if Instant::now() > deadline {
                return Err("a fake turn did not finish".to_owned());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let tail = client
        .transcript(session.id.clone(), None, 1)
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "feed: {FEED_TURNS} turns sent, {} events numbered",
        tail.live.map_or(0, |p| p.seq)
    );
    tokio::time::sleep(SETTLE).await;
    let memory =
        navak_win::process::memory_of(child.id()).map_err(|e| format!("reading memory: {e}"))?;
    let _ = client.shutdown_engine().await;
    drop(events);
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            return Err("the engine did not stop".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok((memory.working_set_bytes, memory.private_bytes))
}

fn write_config(home: &Path, history: &Path, offscreen: bool) -> Result<(), String> {
    // Periodic rescans off: the measurement must see an engine at rest.
    let text = format!(
        "schema_version = 4\n[history]\nrescan_minutes = 0\nprojects_dir = {}\n[notifications]\nenabled = false\n[search]\nenabled = false\n",
        toml::Value::String(history.to_string_lossy().into_owned())
    );
    save_config(home, text, offscreen)
}

fn save_config(home: &Path, mut text: String, offscreen: bool) -> Result<(), String> {
    let dir = home.join("config");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if offscreen {
        text.push_str("[tray]\nenabled = false\n");
    }
    std::fs::write(dir.join("config.toml"), text).map_err(|e| e.to_string())
}

/// `count` stdio servers whose program does not exist: the gateway must
/// serve them without starting anything, and nothing here can start them.
fn write_mcp_config(home: &Path, count: usize) -> Result<(), String> {
    let mut text = String::new();
    for i in 0..count {
        text.push_str(&format!(
            "[[servers]]\nname = \"budget-{i}\"\npolicy = \"{}\"\n\
             [servers.transport]\ntype = \"stdio\"\ncommand = \"navak-budget-absent-{i}.exe\"\n\n",
            ["parallel", "serial", "exclusive"][i % 3]
        ));
    }
    text.push_str("[[profiles]]\nname = \"half\"\nservers = [\"budget-0\", \"budget-1\"]\n");
    std::fs::write(home.join("config").join("mcp.toml"), text).map_err(|e| e.to_string())
}

async fn connect(pipe: &str) -> Option<Client> {
    let mut config = ClientConfig::new("budget", "0");
    config.pipe_name = pipe.to_owned();
    Client::connect_with(config).await.ok()
}

/// Starts the engine, optionally imports the history, lets it settle and
/// returns (working set, private bytes).
async fn measure(
    engine: &Path,
    home: &Path,
    pipe: &str,
    import: bool,
) -> Result<(u64, u64), String> {
    let mut child = spawn(engine, home, pipe)?;
    let started = Instant::now();
    let client = loop {
        if let Some(client) = connect(pipe).await {
            break client;
        }
        if started.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            return Err("the engine did not answer".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let mcp = client.mcp_status().await.map_err(|e| e.to_string())?;
    if let Some(problem) = &mcp.config_error {
        return Err(format!("mcp.toml was refused: {problem}"));
    }
    let running = mcp
        .servers
        .iter()
        .filter(|s| s.state != navak_core::mcp::ServerState::Stopped)
        .count();
    if !mcp.servers.is_empty() {
        println!(
            "gateway: {} servers configured, {running} not stopped",
            mcp.servers.len()
        );
    }
    if import {
        let begun = Instant::now();
        let summary: RescanSummary = client
            .call_with_timeout(Call::HistoryRescan, Duration::from_secs(600))
            .await
            .map_err(|e| e.to_string())?;
        let page = client
            .list_sessions(navak_ipc::ListSessions::default())
            .await
            .map_err(|e| e.to_string())?;
        println!(
            "history: {} transcripts scanned, {} sessions indexed, import took {:.1} s",
            summary.scanned,
            page.total,
            begun.elapsed().as_secs_f64()
        );
    }
    // Disconnect so the measured engine has no client at all.
    drop(client);
    tokio::time::sleep(SETTLE).await;
    let memory =
        navak_win::process::memory_of(child.id()).map_err(|e| format!("reading memory: {e}"))?;
    if let Some(client) = connect(pipe).await {
        let _ = client.shutdown_engine().await;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            return Err("the engine did not stop".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok((memory.working_set_bytes, memory.private_bytes))
}

fn spawn(engine: &Path, home: &Path, pipe: &str) -> Result<Child, String> {
    navak_win::spawn::command(engine)
        .env("NAVAK_HOME", home)
        .env("NAVAK_PIPE", pipe)
        // No secret is read (nothing starts), and none could be the owner's.
        .env(navak_engine::SECRET_PREFIX_ENV, "NavakBudget/mcp/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("starting {}: {e}", engine.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offscreen_profiles_disable_the_tray_for_import_gateway_and_feed() -> Result<(), String> {
        let home = tempfile::tempdir().map_err(|error| error.to_string())?;
        let history = synthetic_history(home.path())?;
        let fake = home.path().join("fixture's agent.exe");
        let config = home.path().join("config/config.toml");
        for offscreen in [false, true] {
            write_config(home.path(), &history, offscreen)?;
            write_mcp_config(home.path(), MCP_SERVERS)?;
            let idle = navak_core::config::Config::load(&config).map_err(|e| e.to_string())?;
            assert_eq!(idle.tray.enabled, !offscreen);
            write_feed_config(home.path(), &history, &fake, offscreen)?;
            let feed = navak_core::config::Config::load(&config).map_err(|e| e.to_string())?;
            assert_eq!(feed.tray.enabled, !offscreen);
        }
        assert_eq!(
            std::fs::read_dir(history.join("budget-project"))
                .map_err(|e| e.to_string())?
                .count(),
            1
        );
        Ok(())
    }
}
