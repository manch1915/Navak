use super::*;
use std::ffi::OsString;
use std::net::TcpListener;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

use crate::outbox::Outbox;
use crate::outbox_exec::{OwnerPush, SendSettings, Sender, VerifiedOwner};
use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_core::outbox::{
    NewOutboxEntry, OutboxActor, OutboxFailure, OutboxState, OutboxStep, TextSource,
};
use serde_json::Value;

const BOT: i64 = 2377;
const MESSAGE: i64 = 511;
const REPOSITORY: &str = "fixture-owner/fixture-project";
const BRANCH: &str = "feature/x";
const LIMIT: Duration = Duration::from_secs(12);

struct DuringVerification {
    entered: tokio::sync::oneshot::Sender<()>,
    resume: std::sync::mpsc::Receiver<()>,
}

struct BranchFixture {
    settings: Settings,
    sender: Sender,
    outbox: Outbox,
    approved: tokio::sync::mpsc::UnboundedReceiver<String>,
    updates: Arc<Mutex<Vec<Value>>>,
    server: fixture::Server,
    repository_id: Arc<AtomicU64>,
    pause: Arc<Mutex<Option<DuringVerification>>>,
    rules: crate::tool_rules::ToolRules,
    id: String,
    key: String,
    proxy: TcpListener,
    dir: tempfile::TempDir,
}

impl BranchFixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let config = dir.path().join("fixture.gitconfig");
        // Even a sender regression can only reach this fixture's loopback socket.
        std::fs::write(&config, format!("[http]\n\tproxy = {proxy_url}\n")).unwrap();
        let env: Vec<(OsString, OsString)> = [
            ("GIT_CONFIG_GLOBAL", config.into_os_string()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("HOME", dir.path().as_os_str().into()),
            ("XDG_CONFIG_HOME", dir.path().as_os_str().into()),
            ("GIT_AUTHOR_NAME", "Fixture".into()),
            ("GIT_COMMITTER_NAME", "Fixture".into()),
            ("GIT_AUTHOR_EMAIL", "fixture@example.invalid".into()),
            ("GIT_COMMITTER_EMAIL", "fixture@example.invalid".into()),
            ("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z".into()),
            ("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z".into()),
            ("HTTPS_PROXY", proxy_url.into()),
            ("NO_PROXY", "".into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
        let sha = init_git(&repo, &env);
        std::fs::write(
            dir.path().join("telegram-branches.toml"),
            format!("[[branch]]\nrepository = '{REPOSITORY}'\nname = '{BRANCH}'\n"),
        )
        .unwrap();
        let repository_id = Arc::new(AtomicU64::new(901));
        let remote = repository_id.clone();
        let pause = Arc::new(Mutex::new(None::<DuringVerification>));
        let gate = pause.clone();
        let branches = Branches::new(OwnerPush::with_observer(
            dir.path(),
            dir.path(),
            move |target| {
                assert_eq!(target.repository, REPOSITORY);
                assert_eq!(target.branch, BRANCH);
                if let Some(pause) = gate.lock().unwrap().take() {
                    pause.entered.send(()).unwrap();
                    pause.resume.recv_timeout(LIMIT).unwrap();
                }
                Some((
                    VerifiedOwner {
                        user_id: 631,
                        repository_id: remote.load(Ordering::SeqCst),
                    },
                    Some(target.commit.clone()),
                ))
            },
        ));
        let updates = Arc::new(Mutex::new(Vec::<Value>::new()));
        let queue = updates.clone();
        let server = fixture::Server::start(move |_, seen| match seen.method.as_str() {
            "getMe" => fixture::Reply::ok(json!({"id":BOT,"is_bot":true,"first_name":"Fixture"})),
            "getUpdates" => fixture::Reply::ok(json!(std::mem::take(&mut *queue.lock().unwrap())))
                .delayed(Duration::from_millis(5)),
            "sendMessage" => fixture::Reply::ok(json!({"message_id":MESSAGE,"date":1,
                "chat":{"id":seen.body["chat_id"],"type":"private"},"text":seen.body["text"]})),
            _ => fixture::Reply::ok(json!(true)),
        })
        .await;
        let store = Store::open(dir.path().join("fixture.db")).unwrap();
        let cwd = repo.display().to_string();
        let session_cwd = cwd.clone();
        let session = store
            .call(move |db| {
                db.verify_telegram_bot(BOT)?;
                db.set_telegram_owner(BOT, fixture::OWNER, fixture::OWNER)?;
                db.create_session(&NewSession {
                    agent: AgentKind::Codex,
                    provider: None,
                    cwd: session_cwd,
                    title: Some("Branch fixture".into()),
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                })
                .map(|s| s.id)
            })
            .await
            .unwrap();
        let manager = SessionManager::new(
            store.clone(),
            navak_sessions::ManagerConfig::new(dir.path().join("unused.exe")),
        )
        .await
        .unwrap();
        let notices = Notices::default().with_branches(branches.clone());
        let publish = notices.clone();
        let outbox = Outbox::with_publish(
            store.clone(),
            Arc::new(move |event| publish.outbox_event(event)),
        );
        let rules = crate::tool_rules::ToolRules::load(dir.path(), Arc::new(|_| {}));
        outbox.set_tool_rules(rules.clone());
        let sender = Sender::new(
            outbox.clone(),
            SendSettings {
                timeout: Duration::from_secs(3),
                env,
                work_dir: dir.path().join("push"),
            },
        )
        .with_branches(branches);
        let (signal, approved) = tokio::sync::mpsc::unbounded_channel();
        outbox.on_approved(signal);
        let mut settings = Settings::new(
            store.clone(),
            manager,
            Masking::detached(),
            None,
            false,
            (true, Some(Token(Some(fixture::token())))),
        )
        .with_notices(notices.with_outbox(outbox.clone()));
        settings.use_fixture(ServiceConfig {
            api: ApiConfig {
                base_url: server.base.clone(),
                require_https: false,
                ..Default::default()
            },
            send_interval: Duration::from_millis(1),
            ..Default::default()
        });
        settings.launch().await;
        let mut handle = settings.handle();
        tokio::time::timeout(LIMIT, handle.wait_for(Option::is_some))
            .await
            .unwrap()
            .unwrap();
        let entry = outbox
            .enqueue_command(
                NewOutboxEntry {
                    session_id: session,
                    class: "git_push".into(),
                    recipient: "origin".into(),
                    text: format!("git push origin {BRANCH}"),
                    source: TextSource::Agent,
                    translation: None,
                    idempotency_key: "branch-fixture".into(),
                    cwd: Some(cwd),
                    created_at: crate::providers::ops::now_ms(),
                },
                navak_outbox::Shell::Posix,
            )
            .await
            .unwrap()
            .0;
        // The keyboard must also have its sendMessage receipt associated with the private chat.
        tokio::time::timeout(LIMIT, async {
            loop {
                if store
                    .call(|db| {
                        for generation in [0, 1] {
                            if db
                                .earlier_telegram_prompts(BOT, generation, None, 4)?
                                .contains(&(fixture::OWNER, MESSAGE))
                            {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    })
                    .await
                    .unwrap()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let cards: Vec<_> = server
            .seen()
            .into_iter()
            .filter(|r| r.method == "sendMessage" && r.body.get("reply_markup").is_some())
            .collect();
        assert_eq!(cards.len(), 1);
        let card = &cards[0].body;
        assert_eq!(card["chat_id"], fixture::OWNER);
        assert_eq!(
            card["text"],
            format!(
                "«Branch fixture»: новое в «Исходящих»\ngit push → {REPOSITORY}\n{BRANCH}\n{sha}"
            )
        );
        let send = &card["reply_markup"]["inline_keyboard"][0][0];
        assert_eq!(send["text"], "Отправить");
        let key = send["callback_data"].as_str().unwrap().to_owned();
        Self {
            settings,
            sender,
            outbox,
            approved,
            updates,
            server,
            repository_id,
            pause,
            rules,
            id: entry.id,
            key,
            proxy,
            dir,
        }
    }

    async fn press(&self, updates: &[(i64, i64)]) {
        self.updates
            .lock()
            .unwrap()
            .extend(updates.iter().map(|&(seq, user)| {
                let mut update = fixture::press(seq, user, fixture::OWNER, &self.key);
                update["callback_query"]["message"]["message_id"] = json!(MESSAGE);
                update
            }));
        let next = updates.last().unwrap().0 + 1;
        tokio::time::timeout(LIMIT, async {
            loop {
                if self.server.seen().iter().any(|r| {
                    r.method == "getUpdates"
                        && r.body["offset"]
                            .as_i64()
                            .is_some_and(|offset| offset >= next)
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn assert_pending(&mut self) {
        let detail = self.outbox.get(self.id.clone()).await.unwrap();
        assert_eq!(detail.entry.state, OutboxState::Pending);
        assert!(
            !detail
                .log
                .iter()
                .any(|line| line.step == OutboxStep::Approve)
        );
        assert!(matches!(
            self.approved.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_deny_added_during_branch_verification_prevents_git_from_running() {
    let mut f = BranchFixture::new().await;
    f.press(&[(1, fixture::OWNER)]).await;
    let id = tokio::time::timeout(LIMIT, f.approved.recv())
        .await
        .unwrap()
        .unwrap();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    *f.pause.lock().unwrap() = Some(DuringVerification { entered, resume });
    let sender = f.sender.clone();
    let result = tokio::spawn(async move { sender.send(id).await });
    tokio::time::timeout(LIMIT, waiting).await.unwrap().unwrap();
    f.rules.save("version = 1\n[[rule]]\nid = 'stop-push'\naction = 'deny'\ntool = 'Bash'\ncommand = 'git push'\n").await.unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(LIMIT, result).await.unwrap().unwrap();
    let detail = f.outbox.get(f.id.clone()).await.unwrap();
    assert_eq!(detail.entry.failure, Some(OutboxFailure::DeniedByRule));
    assert_eq!(
        f.proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    f.settings.stop().await;
}

fn init_git(cwd: &Path, env: &[(OsString, OsString)]) -> String {
    let git = |args: &[&str]| {
        let mut cmd = navak_win::spawn::command("git");
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                cmd.env_remove(key);
            }
        }
        let output = cmd
            .current_dir(cwd)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "local fixture Git command failed");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "--template=", "-b", BRANCH]);
    git(&["commit", "--allow-empty", "-q", "-m", "Fixture"]);
    git(&[
        "remote",
        "add",
        "origin",
        &format!("https://github.com/{REPOSITORY}.git"),
    ]);
    git(&["rev-parse", "HEAD"])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_branch_card_approves_once_and_withdrawn_grant_stops_the_sender() {
    let mut f = BranchFixture::new().await;
    f.press(&[(1, fixture::STRANGER)]).await;
    f.assert_pending().await;
    f.press(&[(2, fixture::OWNER), (3, fixture::OWNER)]).await;
    let signal = tokio::time::timeout(LIMIT, f.approved.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(signal, f.id);
    assert!(matches!(
        f.approved.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    let detail = f.outbox.get(f.id.clone()).await.unwrap();
    assert_eq!(detail.entry.state, OutboxState::Approved);
    let approvals: Vec<_> = detail
        .log
        .iter()
        .filter(|l| l.step == OutboxStep::Approve)
        .map(|l| (l.actor, l.telegram_user_id))
        .collect();
    assert_eq!(approvals, [(OutboxActor::Telegram, Some(fixture::OWNER))]);
    std::fs::write(f.dir.path().join("telegram-branches.toml"), "branch = []").unwrap();
    f.sender.send(signal).await;
    let detail = f.outbox.get(f.id.clone()).await.unwrap();
    assert_eq!(detail.entry.state, OutboxState::Failed);
    assert_eq!(detail.entry.failure, Some(OutboxFailure::DeniedByRule));
    assert_eq!(
        f.proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    f.settings.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replaced_github_repository_after_card_display_cannot_approve() {
    let mut f = BranchFixture::new().await;
    f.repository_id.store(902, Ordering::SeqCst);
    f.press(&[(1, fixture::OWNER)]).await;
    f.assert_pending().await;
    f.settings.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_hidden_by_a_new_mask_cannot_be_approved_from_an_older_card() {
    let mut f = BranchFixture::new().await;
    f.outbox.masking().learn(REPOSITORY);
    f.press(&[(1, fixture::OWNER)]).await;
    f.assert_pending().await;
    f.settings.stop().await;
}
