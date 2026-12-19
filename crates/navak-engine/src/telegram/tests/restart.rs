use super::*;
use crate::{Engine, EngineOptions};
use navak_core::{config::Config, paths::Paths};
use navak_win::credential::{Secret, write};
use std::path::Path;
use std::sync::atomic::AtomicBool;

const BOT: i64 = 9191;
const GENERATION: &str = "NAVAK_TEST_TELEGRAM_GENERATION";
const TEST: &str = "telegram::tests::restart::the_engine_restarts_with_the_paired_bot_and_answers_the_next_message";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engine_restarts_with_the_paired_bot_and_answers_the_next_message() {
    if let Ok(n) = std::env::var(GENERATION) {
        let prefix = std::env::var(crate::SECRET_PREFIX_ENV).unwrap();
        assert!(prefix.starts_with("NavakTest/telegram-restart-"));
        let root = std::env::var_os("NAVAK_HOME").unwrap();
        run_generation(Path::new(&root), n.parse().unwrap()).await;
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let paths = Paths::under(root);
    std::fs::create_dir_all(paths.data_dir()).unwrap();
    let mut db = navak_store::Db::open(paths.data_dir().join("navak.db")).unwrap();
    db.verify_telegram_bot(BOT).unwrap();
    db.set_telegram_owner(BOT, fixture::OWNER, fixture::OWNER)
        .unwrap();
    db.set_setting(settings::ENABLED, "true").unwrap();
    drop(db);
    let prefix = format!("NavakTest/telegram-restart-{}/", uuid::Uuid::new_v4());
    let credential = TestCredential(credential_target(Some(&prefix)));
    write(
        &credential.0,
        &Secret::new(fixture::TOKEN.as_bytes().to_vec()),
    )
    .unwrap();
    for n in 1..=2 {
        // Each boot has a fresh process (including its session manager and credential reader).
        let result = navak_win::spawn::command(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env(GENERATION, n.to_string())
            .env(crate::SECRET_PREFIX_ENV, &prefix)
            .env("NAVAK_HOME", root)
            .env("CLAUDE_CONFIG_DIR", root.join("fixture-claude"))
            .env("CODEX_HOME", root.join("fixture-codex"))
            .env(crate::CODEX_PATH_ENV, root.join("absent-codex.exe"))
            .current_dir(root)
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && output.contains("1 passed"),
            "{output}"
        );
    }
}

async fn run_generation(root: &Path, generation: u32) {
    assert!(matches!(generation, 1 | 2));
    let update = i64::from(generation) + 7;
    let acknowledged = Arc::new(tokio::sync::Notify::new());
    let ready = Arc::clone(&acknowledged);
    let answered = AtomicBool::new(false);
    let server = fixture::Server::start(move |_, seen| match seen.method.as_str() {
        "getMe" => fixture::Reply::ok(json!({
            "id": BOT, "is_bot": true, "first_name": "Fixture"
        })),
        "getUpdates" if seen.body["offset"].as_i64().unwrap_or(0) <= update => {
            let message = fixture::private_text(update, fixture::OWNER, "/sessions");
            fixture::Reply::ok(json!([message]))
        }
        "getUpdates" => {
            if answered.load(Ordering::SeqCst) {
                ready.notify_one();
            }
            fixture::Reply::ok(json!([])).delayed(Duration::from_millis(10))
        }
        "sendMessage" => {
            answered.store(true, Ordering::SeqCst);
            fixture::Reply::ok(json!({
                "message_id": 10,
                "date": 1_796_000_000,
                "chat": { "id": fixture::OWNER, "type": "private" }
            }))
        }
        _ => fixture::Reply::ok(json!(true)),
    })
    .await;

    let mut config = Config::default();
    config.claude.path = Some(root.join("absent-claude.exe"));
    config.history.projects_dir = Some(root.join("empty-history"));
    config.history.rescan_minutes = 0;
    config.search.enabled = false;
    config.notifications.enabled = false;
    config.tray.enabled = false;
    let mut engine = Engine::bind(EngineOptions {
        paths: Paths::under(root),
        config,
        pipe_name: format!(r"\\.\pipe\navak-test-telegram-{}", std::process::id()),
    })
    .await
    .unwrap();
    engine.use_telegram_fixture(ServiceConfig {
        api: ApiConfig {
            base_url: server.base.clone(),
            require_https: false,
            ..Default::default()
        },
        poll: navak_telegram::PollConfig {
            clock: WallClock::fixed(1_796_000_001),
            ..Default::default()
        },
        ..Default::default()
    });
    tokio::time::timeout(Duration::from_secs(25), engine.run(acknowledged.notified()))
        .await
        .expect("the paired bot should answer without a window")
        .unwrap();
    let seen = server.seen();
    let first_offset = &seen.iter().find(|r| r.method == "getUpdates").unwrap().body["offset"];
    assert_eq!(first_offset.as_i64(), (generation == 2).then_some(update));
    let sent: Vec<_> = seen.iter().filter(|r| r.method == "sendMessage").collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body["chat_id"], fixture::OWNER);
    assert!(
        seen.iter()
            .any(|r| r.method == "setMySettings" && r.body["can_join_groups"] == false)
    );
}
