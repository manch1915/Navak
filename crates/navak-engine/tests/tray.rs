//! The notification-area icon of the engine: the setting that turns it on,
//! the menu's actions through the same handler a click uses, "Quit", the
//! window's single instance, and the icon coming back after `TaskbarCreated`.
//!
//! Tests that host the engine in this process take [`ICON`] first: the
//! icon libraries keep their click handlers process-wide, so one process has
//! one icon at a time. Every icon here lives a few seconds and is removed by
//! a graceful stop.

#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

mod common;

use std::sync::LazyLock;
use std::time::Duration;

use common::{Settings, TestEnv, eventually, wait_item};
use navak_core::model::{QueueStatus, SessionState};
use navak_core::paths::Paths;
use navak_engine::{Engine, EngineOptions, MenuAction, TRAY_WINDOW_CLASS, TrayOutcome};
use navak_win::notify_icon;
use navak_win::single_instance::{self, Acquired};

/// One in-process icon at a time.
static ICON: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

fn with_tray(name: &str, tray: bool) -> TestEnv {
    TestEnv::with(
        name,
        Settings {
            tray,
            ..Settings::default()
        },
    )
}

async fn in_process(env: &TestEnv) -> Engine {
    let config = navak_core::config::Config::load(&env.config_path()).unwrap();
    Engine::bind(EngineOptions {
        paths: Paths::under(env.home()),
        config,
        pipe_name: env.pipe.clone(),
    })
    .await
    .unwrap()
}

/// The icon's hidden windows of process `pid`, once at least one exists.
async fn icon_windows(pid: u32) -> Vec<isize> {
    eventually("the icon's window", || async {
        let windows = notify_icon::windows_of(TRAY_WINDOW_CLASS, pid);
        (!windows.is_empty()).then_some(windows)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_the_setting_off_the_engine_should_create_no_icon_or_window() {
    let mut env = with_tray("tray-off", false);
    let index = env.start_engine().await;
    let pid = env.engine_pid(index);
    // The icon would appear right after the engine answers; give it time to.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let windows = notify_icon::windows_of(TRAY_WINDOW_CLASS, pid);
    let in_process = in_process(&with_tray("tray-off-in-process", false)).await;

    assert_eq!(windows, Vec::<isize>::new());
    assert!(in_process.tray_control().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses the Windows notification area on a disposable desktop"]
async fn with_the_setting_on_the_engine_should_register_an_icon_and_remove_it_on_stop() {
    let mut env = with_tray("tray-on", true);
    let index = env.start_engine().await;
    let pid = env.engine_pid(index);

    let windows = icon_windows(pid).await;
    let registered = eventually("the shell to know the icon", || async {
        windows
            .iter()
            .find_map(|window| notify_icon::registered_id(*window, 1..=64).map(|id| (*window, id)))
    })
    .await;
    env.client().await.shutdown_engine().await.unwrap();
    let exit = env.wait_engine_exit(index).await;

    assert_eq!(windows.len(), 1, "{windows:?}");
    assert_eq!(exit.code(), Some(0));
    assert!(!notify_icon::is_registered(registered.0, registered.1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses the Windows notification area on a disposable desktop"]
async fn quit_in_the_menu_should_stop_the_engine_and_keep_sessions_and_queue() {
    let _icon = ICON.lock().await;
    let env = with_tray("tray-quit", true);
    let engine = in_process(&env).await;
    let tray = engine.tray_control().unwrap();
    let running = tokio::spawn(engine.run(std::future::pending()));
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "sleep:60 first", false)
        .await
        .unwrap();
    let second = client
        .send(session.id.clone(), "second", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    let window = eventually("the icon", || async {
        tray.status().await.and_then(|status| status.window)
    })
    .await;

    let outcome = tray.perform(MenuAction::Quit).await;
    let stopped = tokio::time::timeout(Duration::from_secs(30), running)
        .await
        .unwrap()
        .unwrap();
    drop(client);
    let left = env.wait_no_fake(Duration::from_secs(5)).await;

    assert_eq!(outcome, Some(TrayOutcome::Quitting));
    assert!(stopped.is_ok(), "{stopped:?}");
    assert_eq!(left, Vec::<u32>::new());
    assert_eq!(notify_icon::registered_id(window, 1..=64), None);

    // The next engine finds the session asleep and the waiting message queued.
    let next = in_process(&env).await;
    let stop = next.shutdown_handle();
    let serving = tokio::spawn(next.run(std::future::pending()));
    let client = env.client().await;
    let after = client.session(session.id.clone()).await.unwrap();
    let queue: Vec<_> = client
        .queue(session.id.clone())
        .await
        .unwrap()
        .into_iter()
        .map(|item| (item.id, item.status))
        .collect();
    stop.shutdown();
    serving.await.unwrap().unwrap();

    assert_eq!(after.state, SessionState::Asleep);
    assert_eq!(
        queue,
        [
            (first.id, QueueStatus::Interrupted),
            (second.id, QueueStatus::Queued)
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses the Windows notification area on a disposable desktop"]
async fn taskbar_created_should_register_a_forgotten_icon_again() {
    let _icon = ICON.lock().await;
    let env = with_tray("tray-taskbar", true);
    let engine = in_process(&env).await;
    let tray = engine.tray_control().unwrap();
    let stop = engine.shutdown_handle();
    let running = tokio::spawn(engine.run(std::future::pending()));
    let (window, id) = eventually("the shell to know the icon", || async {
        let status = tray.status().await?;
        Some((status.window?, status.shell_id?))
    })
    .await;

    // What a restarting explorer.exe does: forget every icon, then announce
    // the new taskbar. Only to this window; the real broadcast would make
    // every program on the desktop re-add its icons.
    let removed = notify_icon::remove(window, id);
    let forgotten = !notify_icon::is_registered(window, id);
    notify_icon::send_taskbar_created(window, 5_000).unwrap();
    let back = notify_icon::is_registered(window, id);
    stop.shutdown();
    running.await.unwrap().unwrap();

    assert_eq!((removed, forgotten, back), (true, true, true));
    assert!(!notify_icon::is_registered(window, id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses the Windows notification area on a disposable desktop"]
async fn open_should_ask_a_running_window_and_never_start_a_second_one() {
    let _icon = ICON.lock().await;
    // If the engine wrongly tried to start a window, it would look next to
    // this test executable; nothing must be there to start.
    let app = std::env::current_exe()
        .unwrap()
        .with_file_name("navak-app.exe");
    assert!(!app.exists(), "{} would be started", app.display());
    let env = with_tray("tray-open", true);
    let engine = in_process(&env).await;
    let tray = engine.tray_control().unwrap();
    let stop = engine.shutdown_handle();
    let running = tokio::spawn(engine.run(std::future::pending()));

    // No window yet: the engine tries to start one and reports that it is
    // not installed here.
    let without = tray.perform(MenuAction::OpenWindow).await;
    // A window holds the single-instance mutex of this engine's pipe.
    let Acquired::First(window) = single_instance::acquire(&env.pipe).unwrap() else {
        panic!("no other window of this test's pipe can exist");
    };
    let (heard_tx, heard) = std::sync::mpsc::channel();
    let _listener = window.listen(move || heard_tx.send(()).unwrap()).unwrap();
    let with = tray.perform(MenuAction::NewSession).await;
    let shown = heard.recv_timeout(Duration::from_secs(5));
    // The file is named for this engine's pipe, with the key that ends the
    // pipe's single-instance names.
    let mutex = single_instance::names(&env.pipe).mutex;
    let key = mutex
        .rsplit('\\')
        .next()
        .unwrap()
        .trim_start_matches("Navak.Window.");
    let request = std::fs::read_to_string(
        env.home()
            .join("data")
            .join(format!("window-request.{key}.txt")),
    );
    stop.shutdown();
    running.await.unwrap().unwrap();

    assert!(
        matches!(&without, Some(TrayOutcome::Failed(reason)) if reason.contains("not installed")),
        "{without:?}"
    );
    assert_eq!(with, Some(TrayOutcome::WindowAsked));
    assert!(shown.is_ok(), "the window was not asked to show itself");
    assert_eq!(request.unwrap(), "new-session\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses the Windows notification area on a disposable desktop"]
async fn the_menu_should_follow_the_engine_and_hiding_should_remove_the_icon_only() {
    let _icon = ICON.lock().await;
    let env = with_tray("tray-menu", true);
    let engine = in_process(&env).await;
    let tray = engine.tray_control().unwrap();
    let stop = engine.shutdown_handle();
    let running = tokio::spawn(engine.run(std::future::pending()));
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let slow = client
        .send(session.id.clone(), "sleep:20 slow", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, slow.id, QueueStatus::Sending).await;
    let working = eventually("the icon to show work", || async {
        let status = tray.status().await?;
        matches!(status.state, navak_core::tray::TrayState::Working { .. }).then_some(status)
    })
    .await;
    // A relocated home never offers the real sign-in entry.
    let autostart = tray.perform(MenuAction::ToggleAutostart).await;

    let hidden = tray.perform(MenuAction::ToggleIcon).await;
    let after = tray.status().await.unwrap();
    let still_serving = client.status().await.is_ok();
    stop.shutdown();
    running.await.unwrap().unwrap();

    assert!(
        working.tooltip.starts_with("Navak — "),
        "{}",
        working.tooltip
    );
    assert!(!working.menu.iter().any(|item| matches!(
        item,
        navak_core::tray::MenuItem::Action {
            action: MenuAction::ToggleAutostart,
            ..
        }
    )));
    assert_eq!(autostart, Some(TrayOutcome::Unavailable));
    assert_eq!(hidden, Some(TrayOutcome::IconHidden));
    assert_eq!(after.window, None);
    assert!(still_serving);
}
