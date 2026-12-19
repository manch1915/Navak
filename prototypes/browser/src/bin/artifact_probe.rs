//! Run the real offscreen helper with a loopback control, an HTML document, and Mermaid.
//! Usage: artifact_probe <installed-artifact-lib> [<render/label/index.html>]

#![windows_subsystem = "windows"]

#[path = "artifact_probe/counter.rs"]
mod counter;
#[path = "artifact_probe/exports.rs"]
mod exports;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use browser_proto::artifact_policy::{Kind, OFFLINE_BROWSER_ARGS, finish, policy};
use browser_proto::{Helper, Job};
use counter::Counter;
use serde_json::{Value, json};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

const TIMEOUT: Duration = Duration::from_secs(30);
const LIMIT: u64 = 160 * 1024 * 1024;

fn with_helper<T>(
    args: &[String],
    test: impl FnOnce(&mut Helper, &Job, u32) -> Result<T>,
) -> Result<T> {
    let job = Job::new()?;
    let mut helper = Helper::spawn(args, &job)?;
    let result = (|| {
        let ready = helper.wait_event("ready", TIMEOUT)?;
        ensure!(ready["success"] == true, "navigation failed: {ready}");
        let pid = u32::try_from(
            ready["browser_pid"]
                .as_u64()
                .context("missing browser pid")?,
        )?;
        ensure!(pid != 0, "missing browser process");
        test(&mut helper, &job, pid)
    })();
    let shutdown = (|| {
        let exit = helper.call("exit", "", TIMEOUT);
        let exited = helper.wait_exit(Duration::from_secs(10));
        let fatal = helper.log.lock().ok().and_then(|log| {
            log.iter()
                .find(|e| e["ev"] == "fatal")
                .map(|e| e["error"].to_string())
        });
        ensure!(fatal.is_none(), "helper: {}", fatal.unwrap_or_default());
        let exit = exit?;
        ensure!(exit["ok"] == true && exited, "helper did not exit: {exit}");
        ensure!(
            exit["browser_exited"] == true,
            "WebView2 did not confirm shutdown: {exit}"
        );
        ensure!(
            helper
                .child
                .try_wait()?
                .is_some_and(|status| status.success()),
            "helper failed to clean up"
        );
        Ok(())
    })();
    finish(result, shutdown)
}

fn wait_state(helper: &mut Helper, ready: impl Fn(&Value) -> bool) -> Result<Value> {
    let start = Instant::now();
    loop {
        let state = helper.call("artifact-state", "", TIMEOUT)?;
        ensure!(state["ok"] == true, "artifact-state failed: {state}");
        if ready(&state) {
            return Ok(state);
        }
        ensure!(
            start.elapsed() < TIMEOUT,
            "artifact-state timed out: {state}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn args(kind: &str, index: &Path, library: &Path) -> Result<Vec<String>> {
    Ok(vec![
        "--artifact".into(),
        kind.into(),
        "--index".into(),
        index.to_str().context("invalid index path")?.into(),
        "--library".into(),
        library.to_str().context("invalid library path")?.into(),
    ])
}

fn fixture(root: &Path, label: &str, kind: Kind, content: &str) -> Result<PathBuf> {
    let dir = root.join(label);
    std::fs::create_dir(&dir)?;
    let index = dir.join("index.html");
    let csp = policy(&format!("{label}.navak-artifact.invalid"), kind);
    std::fs::write(
        &index,
        format!(
            "<!doctype html><html><head><meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\"><meta charset=utf-8><meta name=referrer content=no-referrer>{content}</html>"
        ),
    )?;
    Ok(index)
}

fn private_bytes(job: &Job, helper: u32, browser: u32) -> Result<Value> {
    let mut pids: BTreeSet<_> = job.pids()?.into_iter().collect();
    let descendants = browser_proto::tree(&browser_proto::snapshot()?, helper);
    pids.extend(descendants.into_iter().map(|p| p.pid));
    ensure!(
        pids.contains(&helper) && pids.contains(&browser) && pids.len() >= 2,
        "helper or browser missing from the measured group"
    );
    let mut bytes = 0u64;
    let mut rows = Vec::new();
    for pid in pids {
        let mem = browser_proto::memory(pid)
            .with_context(|| format!("private bytes unavailable for pid {pid}"))?;
        ensure!(
            mem.private > 0,
            "empty private-byte measurement for pid {pid}"
        );
        bytes = bytes
            .checked_add(mem.private)
            .context("private bytes overflow")?;
        rows.push(json!({"pid":pid,"private_bytes":mem.private}));
    }
    Ok(
        json!({"available":true,"private_bytes":bytes,"private_mib":bytes as f64 / 1_048_576.,
        "limit_bytes":LIMIT,"within_budget":bytes <= LIMIT,"processes":rows}),
    )
}

fn verify(root: &Path, library: &Path, prepared: Option<&Path>) -> Result<Value> {
    let counter = Counter::start()?;
    let control_profile = root.join("control-profile");
    let control_args = vec![
        "--udf".into(),
        control_profile
            .to_str()
            .context("invalid control UDF")?
            .into(),
        "--url".into(),
        format!("{}/control", counter.origin),
        "--browser-args".into(),
        // Chromium's host-resolver-rules also match IP literals. Only the positive
        // control can reach this run's loopback fixture. Protected views keep the blanket rule.
        OFFLINE_BROWSER_ARGS.replace("MAP * ~NOTFOUND", "MAP * ~NOTFOUND, EXCLUDE 127.0.0.1"),
    ];
    with_helper(&control_args, |_, _, _| counter.wait_for_control(TIMEOUT))
        .context("loopback positive control")?;
    let control = counter.measurement()?;

    let html = counter.isolation_fixture();
    let html = fixture(root, "00112233445566778899aabbccddeeff", Kind::Html, &html)?;
    let isolated = with_helper(&args("html", &html, library)?, |helper, _, _| {
        for verb in ["artifact-export-svg", "artifact-export-png"] {
            ensure!(
                helper.call(verb, "", TIMEOUT)?["ok"] == false,
                "HTML accepted diagram export"
            );
        }
        ensure!(
            helper.call("info", "", TIMEOUT)?["ok"] == false,
            "artifact mode accepted a general browser command"
        );
        let state = wait_state(helper, |s| {
            s["dom"]["title"] == "fetch-blocked image-blocked"
                && s["navigation_denials"].as_u64().is_some_and(|n| n > 0)
                && s["popup_denials"].as_u64().is_some_and(|n| n > 0)
                && s["forbidden"].as_u64().is_some_and(|n| n > 0)
        })?;
        ensure!(
            state["url"]
                == "https://00112233445566778899aabbccddeeff.navak-artifact.invalid/index.html"
                && state["documents"] == 1
                && state["assets"] == 0,
            "unexpected HTML state: {state}"
        );
        Ok(state)
    })
    .context("isolated HTML document")?;

    let diagram = match prepared {
        Some(index) => index.to_owned(),
        None => fixture(
            root,
            "102132435465768798a9bacbdcedfe0f",
            Kind::Mermaid,
            r#"<link rel=stylesheet href="https://navak-lib.invalid/mermaid.css"></head><body><pre class="mermaid">flowchart LR
A[Start] --&gt; B[Finish]</pre><script type=module src="https://navak-lib.invalid/mermaid-init.mjs"></script></body>"#,
        )?,
    };
    let (diagram, memory, exports) = with_helper(
        &args("mermaid", &diagram, library)?,
        |helper, job, pid| {
            let state = wait_state(helper, |s| s["dom"]["diagram"].is_object())?;
            let svg = &state["dom"]["diagram"];
            ensure!(
                state["documents"] == 1
                    && state["assets"] == 3
                    && svg["strict"] == "strict"
                    && svg["width"].as_f64().unwrap_or_default() > 0.
                    && svg["height"].as_f64().unwrap_or_default() > 0.,
                "unexpected diagram: {state}"
            );
            if prepared.is_none() {
                ensure!(
                    svg["nodes"] == 2 && svg["edges"] == 1,
                    "unexpected flow: {svg}"
                );
            }
            let memory = private_bytes(job, helper.pid(), pid).unwrap_or_else(|e|
            json!({"available":false,"within_budget":false,"limit_bytes":LIMIT,"error":format!("{e:#}")}));
            let exports = exports::verify(helper, svg, prepared.is_none())?;
            Ok((state, memory, exports))
        },
    )?;
    ensure!(
        [&isolated, &diagram]
            .iter()
            .all(|s| s["host_objects"] == false && s["web_messages"] == false),
        "host bridge enabled"
    );
    let after = counter.measurement()?;
    ensure!(
        control == after,
        "loopback activity after control: before={control} after={after}"
    );
    Ok(
        json!({"control":control, "html":isolated, "diagram":diagram, "exports":exports, "loopback_connections_after_control":0, "memory":memory}),
    )
}

fn run() -> Result<()> {
    let mut inputs = std::env::args_os().skip(1);
    let library = inputs
        .next()
        .context("usage: artifact_probe <artifact-lib> [render/label/index.html]")?;
    let page = inputs.next();
    ensure!(inputs.next().is_none(), "unexpected argument");
    let root = browser_proto::temp_udf("artifact-probe")?;
    // SAFETY: this API only reads the desktop's current foreground handle.
    let foreground = unsafe { GetForegroundWindow() };
    let result = verify(&root, Path::new(&library), page.as_deref().map(Path::new));
    let cleaned = browser_proto::remove_udf(&root);
    let same_window = unsafe { GetForegroundWindow() } == foreground;
    let result = result.and_then(|mut report| {
        report["profile_removed"] = cleaned.into();
        report["foreground_unchanged"] = same_window.into();
        println!("{report}");
        ensure!(same_window, "foreground window changed");
        ensure!(
            report["memory"]["within_budget"] == true,
            "private-memory acceptance failed: {}",
            report["memory"]
        );
        Ok(())
    });
    finish(
        result,
        if cleaned {
            Ok(())
        } else {
            Err(anyhow!(
                "temporary profile still in use: {}",
                root.display()
            ))
        },
    )
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
