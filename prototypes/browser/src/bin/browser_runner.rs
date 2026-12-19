//! Standalone measurements: the helper in its own off-screen window, in a
//! kill-on-close job. Startup time, CDP basics, memory of the WebView2
//! process tree, what is left after closing the tab and the helper, and what
//! the job does when the helper dies.
//!
//! Usage: `browser_runner [--runs N] [--idle-secs N] [--hosting windowed|w2v]
//! [--browser-args ARGS]`

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use browser_proto::{
    ForegroundTrace, Helper, Job, record_tree, remove_udf, results_dir, serve_page, snapshot,
    still_alive, temp_udf, tree, tree_memory,
};
use serde_json::{Value, json};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::TerminateProcess;

struct Opts {
    runs: usize,
    idle: Duration,
    hosting: String,
    browser_args: String,
}

fn parse() -> Result<Opts> {
    let mut o = Opts {
        runs: 3,
        idle: Duration::from_secs(10),
        hosting: "windowed".into(),
        browser_args: String::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let v = it.next().with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--runs" => o.runs = v.parse()?,
            "--idle-secs" => o.idle = Duration::from_secs_f64(v.parse()?),
            "--hosting" => o.hosting = v,
            "--browser-args" => o.browser_args = v,
            other => anyhow::bail!("unknown flag {other}"),
        }
    }
    Ok(o)
}

fn helper_args(o: &Opts, udf: &str, url: &str) -> Vec<String> {
    let mut a = vec![
        "--mode".into(),
        "standalone".into(),
        "--rect".into(),
        "0,0,1024,768".into(),
        "--udf".into(),
        udf.into(),
        "--url".into(),
        url.into(),
        "--hosting".into(),
        o.hosting.clone(),
    ];
    if !o.browser_args.is_empty() {
        a.push("--browser-args".into());
        a.push(o.browser_args.clone());
    }
    a
}

fn tree_now(root: u32) -> Value {
    match snapshot() {
        Ok(p) => tree_memory(&tree(&p, root)),
        Err(e) => json!({"error": e.to_string()}),
    }
}

/// Everything from start to exit for one helper.
fn full_run(
    o: &Opts,
    url: &str,
    tag: &str,
    udf_reuse: Option<&std::path::Path>,
    deep: bool,
    ours: &mut BTreeSet<u32>,
) -> Result<Value> {
    let udf = match udf_reuse {
        Some(p) => p.to_path_buf(),
        None => temp_udf(tag)?,
    };
    let job = Job::new()?;
    let t0 = Instant::now();
    let mut h = Helper::spawn(&helper_args(o, &udf.to_string_lossy(), url), &job)?;
    ours.insert(h.pid());
    let ready = h.wait_event("ready", Duration::from_secs(60))?;
    let ready_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let mut out = json!({
        "tag": tag,
        "udf_reused": udf_reuse.is_some(),
        "ready_ms_from_spawn": ready_ms,
        "ready_event": ready,
    });
    for p in record_tree(h.pid())? {
        ours.insert(p.0);
    }
    if deep {
        // CDP basics.
        let title = h.eval("document.title");
        let text = h.eval("document.body.innerText");
        let shot_path = results_dir()?.join("standalone-cdp-shot.png");
        let shot = h.call(
            "shot",
            &shot_path.to_string_lossy(),
            Duration::from_secs(20),
        );
        let press = h.cdp(
            "Input.dispatchMouseEvent",
            json!({"type": "mousePressed", "x": 140, "y": 160, "button": "left", "clickCount": 1}),
        );
        let release = h.cdp(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseReleased", "x": 140, "y": 160, "button": "left", "clickCount": 1}),
        );
        let clicks = h.eval("window.__clicks");
        let title_after = h.eval("document.title");
        out["cdp"] = json!({
            "title": title.map_err(|e| e.to_string()).unwrap_or_else(|e| json!(e)),
            "text": text.map_err(|e| e.to_string()).unwrap_or_else(|e| json!(e)),
            "screenshot": shot.map_err(|e| e.to_string()).unwrap_or_else(|e| json!(e)),
            "screenshot_path": shot_path,
            "mouse_pressed": press.is_ok(),
            "mouse_released": release.is_ok(),
            "clicks_after": clicks.unwrap_or(Value::Null),
            "title_after_click": title_after.unwrap_or(Value::Null),
        });
    }
    // Idle with one tab.
    std::thread::sleep(o.idle);
    let job_pids: BTreeSet<u32> = job.pids()?.into_iter().collect();
    let tree_pids: BTreeSet<u32> = record_tree(h.pid())?.into_iter().map(|p| p.0).collect();
    out["idle_one_tab"] = tree_now(h.pid());
    out["job_vs_tree"] = json!({
        "tree": tree_pids.len(),
        "in_job": job_pids.len(),
        "tree_not_in_job": tree_pids.difference(&job_pids).collect::<Vec<_>>(),
        "job_not_in_tree": job_pids.difference(&tree_pids).collect::<Vec<_>>(),
    });
    if deep {
        let low = h.call("memlow", "", Duration::from_secs(5))?;
        std::thread::sleep(Duration::from_secs(5));
        out["idle_memory_target_low"] = json!({"reply": low, "tree": tree_now(h.pid())});
    }
    let recorded = record_tree(h.pid())?;
    // Close the tab, keep the helper and its environment.
    let closed = h.call("close-tab", "", Duration::from_secs(10))?;
    std::thread::sleep(Duration::from_secs(5));
    out["after_close_tab"] = json!({"reply": closed, "tree": tree_now(h.pid())});
    // Exit the helper the clean way.
    let exit = h.call("exit", "", Duration::from_secs(15))?;
    let exited = h.wait_exit(Duration::from_secs(10));
    std::thread::sleep(Duration::from_secs(2));
    out["exit"] = json!({
        "reply": exit,
        "helper_exited": exited,
        "left_after_exit_before_job_close": still_alive(&recorded),
    });
    drop(job);
    std::thread::sleep(Duration::from_secs(1));
    out["left_after_job_close"] = json!(still_alive(&recorded));
    out["log"] = json!(h.log.lock().map(|l| l.clone()).unwrap_or_default());
    if udf_reuse.is_none() {
        out["udf_removed"] = json!(remove_udf(&udf));
    }
    Ok(out)
}

/// The helper is killed outright: does the job take the WebView2 tree with it?
fn crash_run(o: &Opts, url: &str, ours: &mut BTreeSet<u32>) -> Result<Value> {
    let udf = temp_udf("crash")?;
    let job = Job::new()?;
    let mut h = Helper::spawn(&helper_args(o, &udf.to_string_lossy(), url), &job)?;
    ours.insert(h.pid());
    h.wait_event("ready", Duration::from_secs(60))?;
    std::thread::sleep(Duration::from_secs(2));
    let recorded = record_tree(h.pid())?;
    for p in &recorded {
        ours.insert(p.0);
    }
    let job_pids = job.pids()?;
    // SAFETY: the helper's own process handle, alive while `h` is.
    unsafe {
        use std::os::windows::io::AsRawHandle;
        TerminateProcess(HANDLE(h.child.as_raw_handle()), 9)?;
    }
    h.wait_exit(Duration::from_secs(5));
    std::thread::sleep(Duration::from_secs(3));
    let orphans = still_alive(&recorded);
    drop(job);
    std::thread::sleep(Duration::from_secs(2));
    let after_job = still_alive(&recorded);
    let removed = remove_udf(&udf);
    Ok(json!({
        "tree_before_kill": recorded.iter().map(|p| json!({"pid": p.0, "exe": p.2})).collect::<Vec<_>>(),
        "job_pids_before_kill": job_pids,
        "alive_3s_after_helper_killed_job_open": orphans,
        "alive_after_job_closed": after_job,
        "udf_removed": removed,
    }))
}

fn main() -> Result<()> {
    let o = parse()?;
    let url = serve_page()?;
    let trace = ForegroundTrace::start();
    let mut ours = BTreeSet::from([std::process::id()]);
    let mut runs = Vec::new();
    let mut first_udf = None;
    for i in 0..o.runs {
        let tag = format!("cold-{i}");
        if i == 0 {
            first_udf = Some(temp_udf(&tag)?);
        }
        let profile = if i == 0 { first_udf.as_deref() } else { None };
        let r = full_run(&o, &url, &tag, profile, i == 0, &mut ours);
        runs.push(r.unwrap_or_else(|e| json!({"tag": tag, "error": format!("{e:#}")})));
    }
    if let Some(udf) = &first_udf {
        let r = full_run(&o, &url, "warm", Some(udf), false, &mut ours);
        runs.push(r.unwrap_or_else(|e| json!({"tag": "warm", "error": format!("{e:#}")})));
        let removed = remove_udf(udf);
        runs.push(json!({"tag": "cleanup", "cold0_udf_removed": removed}));
    }
    let crash =
        crash_run(&o, &url, &mut ours).unwrap_or_else(|e| json!({"error": format!("{e:#}")}));
    let fg = trace.finish(&ours);
    let report = json!({
        "hosting": o.hosting,
        "browser_args": o.browser_args,
        "runs": runs,
        "crash": crash,
        "foreground": fg,
    });
    let path = results_dir()?.join(format!("standalone-{}.json", o.hosting));
    std::fs::write(&path, serde_json::to_string_pretty(&report)?)?;
    // Short summary on stdout.
    for r in report["runs"].as_array().into_iter().flatten() {
        println!(
            "{} ready_ms={} idle_private_mb={} idle_ws_mb={} idle_pws_mb={} procs={} after_close_tab_procs={} left_after_exit={} left_after_job={} err={}",
            r["tag"],
            r["ready_ms_from_spawn"],
            r["idle_one_tab"]["private_mb"],
            r["idle_one_tab"]["ws_mb"],
            r["idle_one_tab"]["private_ws_mb"],
            r["idle_one_tab"]["count"],
            r["after_close_tab"]["tree"]["count"],
            r["exit"]["left_after_exit_before_job_close"],
            r["left_after_job_close"],
            r["error"],
        );
    }
    println!("crash: {}", report["crash"]);
    println!(
        "foreground ours_in_foreground={}",
        report["foreground"]["ours_in_foreground"]
    );
    println!("report: {}", path.display());
    anyhow::ensure!(
        report["foreground"]["ours_in_foreground"] == false,
        "offscreen run failed the foreground check"
    );
    anyhow::ensure!(
        report["crash"].get("error").is_none() && runs.iter().all(|run| run.get("error").is_none()),
        "one or more measurements failed; see {}",
        path.display()
    );
    Ok(())
}
