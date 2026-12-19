//! One offline artifact render, with an inherited request pipe and no command-line surface.
#![windows_subsystem = "windows"]

#[path = "../browser_helper/artifact_export.rs"]
mod artifact_export;
mod managed;
mod page;
#[cfg(test)]
mod page_smoke;
mod request;
mod view;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use browser_proto::artifact_policy::{finish, load_installed_diagram, load_installed_page};
use request::Operation;
use serde_json::{Value, json};

/// Private framing used with the engine that owns this renderer's Windows job.
fn announce_browser(pid: u32) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "NAVAK-RENDER/1 {pid}")?;
    out.flush()?;
    Ok(())
}

fn run() -> Result<Value> {
    ensure!(
        std::env::args_os().len() == 1,
        "renderer takes no arguments"
    );
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = std::io::stdin()
            .lock()
            .take(request::MAX_FRAME + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let bytes = rx
        .recv_timeout(Duration::from_secs(5))
        .context("request timed out")??;
    let request = request::parse(&bytes)?;
    let data = match std::env::var_os("NAVAK_HOME").filter(|v| !v.is_empty()) {
        Some(home) => PathBuf::from(home).join("data"),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA").context("missing LOCALAPPDATA")?)
            .join("Navak"),
    };
    let exe = std::env::current_exe()?;
    let load = match request.op {
        Operation::Diagram(_) => load_installed_diagram,
        Operation::Page { .. } => load_installed_page,
    };
    let doc = load(
        &request.page,
        &request.sha256,
        &data,
        exe.parent().context("missing installation")?,
    )
    .context("loading prepared artifact")?;
    // The engine owns the assigned TMP and recovers it after a crash. On accounts
    // where Windows overrides the temp path, refuse to allocate outside that lease.
    if let Some(assigned) = std::env::var_os("TMP").filter(|v| !v.is_empty()) {
        ensure!(
            PathBuf::from(assigned).canonicalize()? == std::env::temp_dir().canonicalize()?,
            "Windows temp directory differs from the assigned renderer directory"
        );
    }
    let managed = managed::ManagedLease::from_env(&data)?;
    let profile = browser_proto::artifact_temp().context("allocating temporary profile")?;
    let result = view::render(
        doc,
        request.op,
        &profile,
        Instant::now() + Duration::from_secs(30),
        managed.as_ref(),
    );
    if managed
        .as_ref()
        .is_some_and(managed::ManagedLease::acknowledged)
    {
        // The engine waits for the whole job and removes this lease on every outcome.
        return result;
    }
    let cleanup = if browser_proto::remove_udf(&profile) {
        Ok(())
    } else {
        Err(anyhow::anyhow!("temporary WebView2 profile still in use"))
    };
    finish(result, cleanup)
}

fn main() {
    let (code, response) = match run() {
        Ok(response) if response.get("pending_job_cleanup").is_some() => (3, response),
        Ok(response) => (0, response),
        Err(error) if error.is::<page::PageOutsideDocument>() => {
            (2, json!({"ok":false,"code":"page_out_of_range"}))
        }
        Err(error) => (
            1,
            json!({"ok":false,"error":format!("{error:#}").chars().take(512).collect::<String>()}),
        ),
    };
    let mut output = std::io::stdout().lock();
    if serde_json::to_writer(&mut output, &response).is_err()
        || output
            .write_all(b"\n")
            .and_then(|()| output.flush())
            .is_err()
    {
        std::process::exit(1);
    }
    std::process::exit(code);
}
