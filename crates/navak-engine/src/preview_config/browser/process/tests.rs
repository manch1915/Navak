use std::io::{BufRead as _, Write as _};

use super::*;
use crate::preview_config::browser::BrowserViews;
use crate::preview_config::browser::tests::{fixture, view};

const FIXTURE_MODE: &str = "NAVAK_TEST_PREVIEW_PROCESS_MODE";
const FIXTURE_TEST: &str = "preview_config::browser::process::lifecycle_tests::preview_job_child";

#[test]
#[ignore = "private subprocess for the preview job test"]
fn preview_job_child() {
    let Ok(mode) = std::env::var(FIXTURE_MODE) else {
        return;
    };
    assert!(matches!(
        mode.as_str(),
        "silent" | "crash" | "healthy" | "outside" | "open-refused" | "refusal-eof" | "failed-exit"
    ));
    let mut out = std::io::stdout().lock();
    // Separate libtest's banner from the fixture's bounded control frames.
    writeln!(out, "\n{{\"op\":\"pong\"}}").unwrap();
    out.flush().unwrap();
    let mut document = 3u64;
    let mut pinned = false;
    for line in std::io::stdin().lock().lines() {
        let frame: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        let reply = match frame["op"].as_str() {
            Some("open")
                if matches!(
                    mode.as_str(),
                    "open-refused" | "refusal-eof" | "failed-exit"
                ) =>
            {
                writeln!(out, r#"{{"op":"error","code":"timeout"}}"#).unwrap();
                out.flush().unwrap();
                if mode == "refusal-eof" {
                    std::process::exit(1);
                }
                continue;
            }
            Some("open") => {
                let pid = if mode == "outside" {
                    frame["parent_pid"].as_u64().unwrap() as u32
                } else {
                    std::process::id()
                };
                writeln!(out, "{{\"op\":\"ready\",\"browser_pid\":{}}}", pid).unwrap();
                out.flush().unwrap();
                continue;
            }
            Some("ping") if mode == "crash" => std::process::exit(73),
            Some("ping") if mode == "silent" => continue,
            Some("ping") => "pong",
            Some("pin_document" | "release_document") => {
                let acquire = frame["op"] == "pin_document";
                if frame["tab"] == 7 && frame["document"] == document && pinned != acquire {
                    pinned = acquire;
                    let op = if acquire {
                        "document_pinned"
                    } else {
                        "document_released"
                    };
                    writeln!(out, r#"{{"op":"{op}","tab":7,"document":{document}}}"#).unwrap();
                } else {
                    writeln!(out, r#"{{"op":"error","code":"capture"}}"#).unwrap();
                }
                out.flush().unwrap();
                continue;
            }
            Some("frame_document") => {
                assert_eq!(frame["tab"], 7);
                writeln!(
                    out,
                    r#"{{"op":"frame_document","tab":7,"document":{document}}}"#
                )
                .unwrap();
                out.flush().unwrap();
                continue;
            }
            Some("capture_frame") => {
                if frame["document"].as_u64() != Some(document) {
                    writeln!(out, r#"{{"op":"error","code":"capture"}}"#).unwrap();
                    out.flush().unwrap();
                    continue;
                }
                assert_eq!(frame["tab"], 7);
                // One opaque red pixel. A response exists only for an explicit frame command.
                writeln!(out,r#"{{"op":"frame","tab":7,"document":{document},"png":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg=="}}"#).unwrap();
                out.flush().unwrap();
                continue;
            }
            Some("reload") => {
                assert!(!pinned);
                document += 1;
                "applied"
            }
            Some("viewport") => {
                assert!(matches!(
                    frame["preset"].as_str(),
                    Some("responsive" | "phone" | "tablet")
                ));
                "applied"
            }
            Some("close") if mode == "silent" => {
                fs::write("close-received", b"fixture").unwrap();
                // The owned job terminates this child before the independent safety deadline.
                std::thread::sleep(Duration::from_secs(30));
                std::process::exit(71);
            }
            Some("close") => "closed",
            _ => panic!("unexpected fixture frame"),
        };
        writeln!(out, "{{\"op\":\"{reply}\"}}").unwrap();
        out.flush().unwrap();
        if reply == "closed" {
            std::process::exit(i32::from(mode == "failed-exit"));
        }
    }
}

#[tokio::test]
async fn cancelled_open_must_drain_its_refusal_and_prove_exit_before_reusing_the_profile()
-> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    fs::create_dir(Paths::under(home.path()).data_dir())?;
    let (_, manager) = fixture().await;
    for mode in ["open-refused", "refusal-eof", "failed-exit"] {
        let views = BrowserViews::new(std::path::PathBuf::new());
        let mut helper = spawn_fixture(home.path(), mode).await?;
        let job = helper.job.clone();
        let udf = helper.udf.clone();
        helper.browser = BrowserProcess::Opening;
        helper
            .send(Frame::Open {
                parent_hwnd: 1,
                parent_pid: std::process::id(),
                origin: "http://127.0.0.1:1/",
                rect: [0, 0, 1, 1],
                profile: "owner",
                udf: &udf,
            })
            .await?;
        let clean = timeout(Duration::from_secs(9), views.close_helper(helper)).await?;
        assert_eq!(clean.is_ok(), mode == "open-refused", "{mode}");
        assert_eq!(job.accounting()?.active_processes, 0);
        assert_eq!(
            views.state().reserve(view(&manager, 1, 1)).is_ok(),
            mode == "open-refused",
            "{mode}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_runtime_reported_outside_the_job_keeps_the_profile_closed_even_after_a_late_ready()
-> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    fs::create_dir(Paths::under(home.path()).data_dir())?;
    let (rect, origin) = ([0, 0, 1, 1], "http://127.0.0.1:1/");
    let (_, manager) = fixture().await;
    for late in [false, true] {
        let views = BrowserViews::new(std::path::PathBuf::new());
        let mut helper = spawn_fixture(home.path(), "outside").await?;
        let job = helper.job.clone();
        if late {
            let udf = helper.udf.clone();
            helper.browser = BrowserProcess::Opening;
            helper
                .send(Frame::Open {
                    parent_hwnd: 1,
                    parent_pid: std::process::id(),
                    origin,
                    rect,
                    profile: "owner",
                    udf: &udf,
                })
                .await?;
        } else {
            assert!(
                helper
                    .open(1, std::process::id(), origin, rect)
                    .await
                    .is_err()
            );
        }
        // The outside process is this test itself. The helper may only observe it.
        assert!(
            timeout(Duration::from_secs(9), views.close_helper(helper))
                .await?
                .is_err()
        );
        assert_eq!(job.accounting()?.active_processes, 0);
        assert!(views.state().reserve(view(&manager, 1, 1)).is_err());
    }
    Ok(())
}

async fn spawn_fixture(root: &Path, mode: &str) -> Result<Helper, Box<dyn std::error::Error>> {
    let exe = std::env::current_exe()?;
    let image = File::open(&exe)?;
    let paths = Paths::under(root);
    let profile = ProfileDir::prepare(&paths, root, Profile::Owner)?;
    let mut command = Command::from(navak_win::spawn::command(&exe));
    command
        .args([
            "--exact",
            FIXTURE_TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(FIXTURE_MODE, mode)
        .env(HOME_OVERRIDE_ENV, root)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(navak_win::spawn::no_window_flags(
            navak_win::CREATE_SUSPENDED,
        ))
        .kill_on_drop(true);
    let mut helper = Helper::spawn(Prepared {
        command,
        profile,
        _image: image,
    })?;
    timeout(Duration::from_secs(8), async {
        let mut line = String::new();
        loop {
            line.clear();
            if helper.output.read_line(&mut line).await? == 0 {
                return Err(std::io::Error::other("fixture exited during startup"));
            }
            if line.trim_end() == r#"{"op":"pong"}"# {
                return Ok(());
            }
        }
    })
    .await??;
    Ok(helper)
}

#[tokio::test]
async fn silent_preview_is_reaped_and_the_next_open_succeeds()
-> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    fs::create_dir(Paths::under(home.path()).data_dir())?;
    let views = BrowserViews::new(std::path::PathBuf::new());
    let (_, manager) = fixture().await;
    let first = view(&manager, 1, 1);
    views.state().reserve(first.clone())?;
    let mut helper = spawn_fixture(home.path(), "silent").await?;
    let first_job = helper.job.clone();
    let (hwnd, pid, origin, rect) = (1, std::process::id(), "http://127.0.0.1:1/", [0, 0, 1, 1]);
    helper.open(hwnd, pid, origin, rect).await?;
    assert_eq!(
        timeout(Duration::from_secs(5), helper.ping())
            .await?
            .unwrap_err()
            .code,
        ErrorCode::Unavailable
    );
    assert!(first_job.accounting()?.active_processes > 0);
    assert!(
        matches!(&helper.browser, BrowserProcess::Identified(process) if process.is_running()?)
    );
    views.state().close(first.key);
    timeout(Duration::from_secs(9), views.close_helper(helper)).await??;
    assert!(home.path().join("close-received").is_file());
    assert_eq!(first_job.accounting()?.active_processes, 0);

    let crashed = view(&manager, 1, 2);
    views.state().reserve(crashed.clone())?;
    let mut helper = spawn_fixture(home.path(), "crash").await?;
    let crashed_job = helper.job.clone();
    helper.open(hwnd, pid, origin, rect).await?;
    assert!(helper.ping().await.is_err());
    views.state().close(crashed.key);
    timeout(Duration::from_secs(9), views.close_helper(helper)).await??;
    assert_eq!(crashed_job.accounting()?.active_processes, 0);

    let next = view(&manager, 1, 3);
    views.state().reserve(next.clone())?;
    assert!(views.state().is_current(next.key));
    let mut replacement = spawn_fixture(home.path(), "healthy").await?;
    let next_job = replacement.job.clone();
    replacement.open(hwnd, pid, origin, rect).await?;
    replacement.ping().await?;
    replacement.reload().await?;
    for preset in [
        navak_ipc::PreviewViewport::Phone,
        navak_ipc::PreviewViewport::Tablet,
        navak_ipc::PreviewViewport::Responsive,
    ] {
        replacement.viewport(preset).await?;
    }
    timeout(Duration::from_secs(9), views.close_helper(replacement)).await??;
    assert_eq!(next_job.accounting()?.active_processes, 0);
    Ok(())
}

#[tokio::test]
async fn ten_explicit_private_pipe_frames_publish_one_session_gif()
-> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let data = Paths::under(home.path()).data_dir().to_owned();
    fs::create_dir(&data)?;
    let mut helper = spawn_fixture(home.path(), "healthy").await?;
    helper
        .open(
            1,
            std::process::id(),
            "http://127.0.0.1:9001/",
            [0, 0, 160, 120],
        )
        .await?;
    let dir = data.join("recordings").join("session-local");
    let mut frames = Vec::new();
    let doc = helper.frame_document(7).await?.ok_or_else(unavailable)?;
    for _ in 0..10 {
        frames.push(helper.capture(7, doc).await?.ok_or_else(unavailable)?);
    }
    let prepared = navak_artifacts::recording::PreparedGif::stage_while(&dir, &frames, || true)?;
    assert!(helper.pin_document(7, doc).await?);
    let saved = prepared.publish()?;
    helper.release_document(7, doc).await?;
    helper.reload().await?;
    assert!(!helper.pin_document(7, doc).await?);
    assert_ne!(helper.frame_document(7).await?, Some(doc));
    assert!(
        helper.capture(7, doc).await?.is_none(),
        "old generation captured after same-tab reload"
    );
    helper.close().await?;
    assert_eq!(fs::read(&saved)?.get(..6), Some(b"GIF89a".as_slice()));
    assert_eq!(dir.read_dir()?.count(), 1);
    Ok(())
}
