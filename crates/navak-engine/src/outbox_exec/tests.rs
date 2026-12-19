use std::sync::Mutex;

use navak_core::model::{AgentKind, NewSession, SessionClass, SessionId};
use navak_core::outbox::{NewOutboxEntry, OutboxState, OutboxStep, TextSource};
use navak_ipc::{DecideOutbox, EditOutbox, Event, OutboxDecision};
use navak_store::{Db, Store};
use tempfile::TempDir;

use super::*;

/// A working repository with one commit and a bare repository as its `origin`, both in
/// one temporary folder; git's own settings of the machine are kept out. `origin` is reached
/// over a stand-in for ssh ([`FAKE_SSH`], the owner's own `core.sshCommand`), so the bare
/// repository's hooks run on the far side as a real remote's would.
struct Repo {
    dir: TempDir,
    work: PathBuf,
    remote: PathBuf,
    env: Vec<(OsString, OsString)>,
}

fn slash(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// Stands for ssh: runs the command git gives it (`git-receive-pack '<path>'`) on this
/// machine, as the remote host would, without the pushing side's settings above the files.
const FAKE_SSH: &str = concat!(
    "#!/bin/sh\n",
    "unset GIT_CONFIG_COUNT GIT_ALLOW_PROTOCOL\n",
    "eval \"set -- $2\"\n",
    "exec git \"${1#git-}\" \"$2\"\n",
);

impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("gitconfig");
        let ssh = dir.path().join("fake-ssh.sh");
        std::fs::write(&ssh, FAKE_SSH).unwrap();
        std::fs::write(
            &config,
            format!(
                "[core]\n\tsshCommand = sh '{}'\n[ssh]\n\tvariant = simple\n",
                slash(&ssh)
            ),
        )
        .unwrap();
        let env: Vec<(OsString, OsString)> = [
            ("GIT_CONFIG_GLOBAL", config.as_os_str().to_owned()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", "Test".into()),
            ("GIT_AUTHOR_EMAIL", "test@example.invalid".into()),
            ("GIT_COMMITTER_NAME", "Test".into()),
            ("GIT_COMMITTER_EMAIL", "test@example.invalid".into()),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), v))
        .collect();
        let repo = Self {
            work: dir.path().join("work"),
            remote: dir.path().join("remote.git"),
            dir,
            env,
        };
        repo.git(
            repo.dir.path(),
            &["init", "-q", "--bare", "-b", "main", "remote.git"],
        );
        repo.git(repo.dir.path(), &["init", "-q", "-b", "main", "work"]);
        repo.commit("one");
        repo.git(&repo.work, &["remote", "add", "origin", &repo.origin()]);
        repo.receive_hook("");
        repo
    }

    /// The address of `origin`: the bare repository over the stand-in for ssh.
    fn origin(&self) -> String {
        format!("fake:{}", slash(&self.remote))
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let mut command = navak_win::spawn::command("git");
        // The test's own git leaves no trace where a test looks for the engine's.
        command.args(args).current_dir(cwd).env_remove("GIT_TRACE");
        for (key, value) in &self.env {
            command.env(key, value);
        }
        let out = command.output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(&self, name: &str) {
        std::fs::write(self.work.join(name), name).unwrap();
        self.git(&self.work, &["add", name]);
        self.git(&self.work, &["commit", "-q", "-m", name]);
    }

    fn hook(hooks: &Path, name: &str, body: &str) {
        std::fs::write(hooks.join(name), format!("#!/bin/sh\n{body}")).unwrap();
    }

    /// The remote's `pre-receive` hook: it counts every push that reaches the remote,
    /// then does `body` (`exit 1` turns the push away). On the remote's side, so the hooks
    /// of the working repository, which a send never runs, play no part.
    fn receive_hook(&self, body: &str) {
        Self::hook(
            &self.remote.join("hooks"),
            "pre-receive",
            &format!("echo push >> '{}'\n{body}", slash(&self.count_file())),
        );
    }

    fn count_file(&self) -> PathBuf {
        self.dir.path().join("pushes.txt")
    }

    /// How many pushes reached the remote.
    fn pushes(&self) -> usize {
        std::fs::read_to_string(self.count_file())
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn remote_main(&self) -> String {
        self.git(&self.remote, &["rev-parse", "refs/heads/main"])
    }

    fn settings(&self, timeout: Duration) -> SendSettings {
        SendSettings {
            timeout,
            env: self.env.clone(),
            work_dir: self.dir.path().join("push-dirs"),
        }
    }
}

/// One engine's outbox and sender on a database file.
struct Engine {
    outbox: Outbox,
    sender: Sender,
    events: Arc<Mutex<Vec<Event>>>,
}

impl Engine {
    async fn open(db: &Path, settings: SendSettings) -> Self {
        let store = Store::spawn(Db::open(db).unwrap()).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let outbox = Outbox::with_publish(
            store,
            Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())),
        );
        outbox.recover().await;
        let sender = Sender::new(outbox.clone(), settings);
        Self {
            outbox,
            sender,
            events,
        }
    }

    async fn hold(
        &self,
        session: &SessionId,
        key: &str,
        text: &str,
        cwd: Option<&Path>,
        shell: Option<Shell>,
    ) -> String {
        let new = NewOutboxEntry {
            session_id: session.clone(),
            class: "git_push".to_owned(),
            recipient: "git push".to_owned(),
            text: text.to_owned(),
            source: TextSource::Agent,
            translation: None,
            idempotency_key: key.to_owned(),
            cwd: cwd.map(|p| p.display().to_string()),
            created_at: now_ms(),
        };
        let entry = match shell {
            Some(shell) => self.outbox.enqueue_command(new, shell).await,
            None => self.outbox.enqueue(new).await,
        };
        entry.unwrap().0.id
    }

    async fn approve(&self, id: &str, op: &str) -> Result<(), navak_ipc::RpcError> {
        self.outbox
            .decide(DecideOutbox {
                id: id.to_owned(),
                decision: OutboxDecision::Approve,
                operation_id: op.to_owned(),
                expected_revision: Some(self.entry(id).await.revision),
            })
            .await
            .map(|_| ())
    }

    async fn retry(
        &self,
        id: &str,
        op: &str,
        may_have_left_ok: bool,
    ) -> Result<navak_ipc::OutboxDecided, navak_ipc::RpcError> {
        self.outbox
            .retry(navak_ipc::RetryOutbox {
                id: id.to_owned(),
                operation_id: op.to_owned(),
                may_have_left_ok,
                // As the window does: the revision of the entry as shown.
                expected_revision: Some(self.entry(id).await.revision),
            })
            .await
    }

    async fn steps(&self, id: &str, step: OutboxStep) -> usize {
        self.outbox
            .get(id.to_owned())
            .await
            .unwrap()
            .log
            .iter()
            .filter(|r| r.step == step)
            .count()
    }

    async fn entry(&self, id: &str) -> OutboxEntry {
        self.outbox.get(id.to_owned()).await.unwrap().entry
    }

    /// Waits until the entry is sent or failed.
    async fn finished(&self, id: &str) -> OutboxEntry {
        let until = Instant::now() + Duration::from_secs(120);
        loop {
            let entry = self.entry(id).await;
            if matches!(entry.state, OutboxState::Sent | OutboxState::Failed) {
                return entry;
            }
            assert!(
                Instant::now() < until,
                "the entry never finished: {entry:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn states(&self, id: &str) -> Vec<OutboxState> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::OutboxChanged { entry } if entry.id == id => Some(entry.state),
                _ => None,
            })
            .collect()
    }
}

fn session(db: &Path) -> SessionId {
    let mut db = Db::open(db).unwrap();
    db.create_session(&NewSession {
        provider: None,
        agent: AgentKind::Claude,
        cwd: r"C:\p".to_owned(),
        title: None,
        class: SessionClass::Interactive,
        model: None,
        effort: None,
        permission_mode: None,
        mcp_profile: None,
    })
    .unwrap()
    .id
}

async fn setup(timeout: Duration) -> (Repo, PathBuf, Engine, SessionId) {
    let repo = Repo::new();
    let db = repo.dir.path().join("navak.db");
    let engine = Engine::open(&db, repo.settings(timeout)).await;
    let session = session(&db);
    (repo, db, engine, session)
}

fn failure_of(entry: &OutboxEntry) -> (OutboxState, Option<OutboxFailure>) {
    (entry.state, entry.failure)
}

const PUSH: &str = "git push origin main";
const LONG: Duration = Duration::from_secs(120);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_push_should_run_once_and_be_checked_against_the_remote() {
    let (repo, _db, engine, session) = setup(LONG).await;
    engine.sender.start().await;
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;

    let (a, b) = tokio::join!(
        engine.approve(&id, "window-a"),
        engine.approve(&id, "window-b")
    );
    let done = engine.finished(&id).await;

    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert_eq!(failure_of(&done), (OutboxState::Sent, None));
    let result = done.result.unwrap();
    assert_eq!(
        (result.exit_code, result.check, result.revision),
        (Some(0), OutboxCheck::RemoteMatches, 0)
    );
    assert_eq!(repo.pushes(), 1);
    assert_eq!(
        repo.remote_main(),
        repo.git(&repo.work, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        engine.states(&id),
        [
            OutboxState::Approved,
            OutboxState::Sending,
            OutboxState::Sent
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_held_at_the_permission_point_should_run_with_its_shell_once_approved() {
    use navak_sessions::{GateRequest, RequestGate as _};

    let repo = Repo::new();
    let db = repo.dir.path().join("navak.db");
    let engine = Engine::open(&db, repo.settings(LONG)).await;
    let session = {
        let mut db = Db::open(&db).unwrap();
        db.create_session(&NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: repo.work.display().to_string(),
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        })
        .unwrap()
        .id
    };
    let store = Store::spawn(Db::open(&db).unwrap()).unwrap();
    let gate = crate::permission_gate::OutboxGate::new(engine.outbox.clone(), store);
    engine.sender.start().await;

    gate.check(GateRequest {
        session_id: session.clone(),
        agent: AgentKind::Claude,
        agent_request_id: "req-1".to_owned(),
        tool_name: "PowerShell".to_owned(),
        tool_use_id: Some("toolu_1".to_owned()),
        input: Arc::new(serde_json::json!({"command": PUSH})),
        suggestions: Arc::new(Vec::new()),
        edited: false,
    })
    .await;
    let held = engine
        .outbox
        .list(navak_ipc::OutboxQuery::default())
        .await
        .unwrap()
        .entries;
    assert_eq!(held.len(), 1);
    let id = held[0].id.clone();
    engine.approve(&id, "op").await.unwrap();
    let done = engine.finished(&id).await;

    assert_eq!(
        engine.outbox.shell_of(id.clone()).await.unwrap(),
        Some(OutboxShell::PowerShell)
    );
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert_eq!(repo.pushes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_sends_of_one_entry_at_once_should_run_it_once() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();

    tokio::join!(
        engine.sender.send(id.clone()),
        engine.sender.send(id.clone())
    );

    assert_eq!(engine.entry(&id).await.state, OutboxState::Sent);
    assert_eq!(repo.pushes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_approved_before_a_restart_should_run_once_after_it() {
    let (repo, db, first, session) = setup(LONG).await;
    let id = first
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    // Approved while no sender runs: the engine stopped right after the decision.
    first.approve(&id, "op").await.unwrap();
    drop(first);

    let second = Engine::open(&db, repo.settings(LONG)).await;
    second.sender.start().await;
    let done = second.finished(&id).await;
    let third = Engine::open(&db, repo.settings(LONG)).await;
    third.sender.start().await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(failure_of(&done), (OutboxState::Sent, None));
    assert_eq!(third.entry(&id).await.state, OutboxState::Sent);
    assert_eq!(repo.pushes(), 1);
    let sends = third
        .outbox
        .get(id.clone())
        .await
        .unwrap()
        .log
        .iter()
        .filter(|r| r.step == OutboxStep::Send)
        .count();
    assert_eq!(sends, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_left_sending_by_a_restart_should_not_run_again() {
    let (repo, db, first, session) = setup(LONG).await;
    let id = first
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    first.approve(&id, "op").await.unwrap();
    // The engine died between the mark and the end of the run.
    first.outbox.begin_sending(id.clone()).await.unwrap();
    drop(first);

    let second = Engine::open(&db, repo.settings(LONG)).await;
    second.sender.start().await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        failure_of(&second.entry(&id).await),
        (OutboxState::Failed, Some(OutboxFailure::Interrupted))
    );
    assert_eq!(repo.pushes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_that_makes_the_command_something_else_should_not_run() {
    let (repo, _db, engine, session) = setup(LONG).await;
    engine.sender.start().await;
    let mut ids = Vec::new();
    for (n, edited) in [
        "git push origin main && curl -X POST -d x https://example.invalid",
        "git push origin main; ./publish.sh",
        "git status",
    ]
    .into_iter()
    .enumerate()
    {
        let id = engine
            .hold(
                &session,
                &format!("k{n}"),
                PUSH,
                Some(&repo.work),
                Some(Shell::Posix),
            )
            .await;
        engine
            .outbox
            .edit(EditOutbox {
                id: id.clone(),
                text: edited.to_owned(),
                translation: None,
            })
            .await
            .unwrap();
        engine.approve(&id, "op").await.unwrap();
        ids.push(id);
    }

    for id in &ids {
        let done = engine.finished(id).await;
        assert_eq!(
            failure_of(&done),
            (OutboxState::Failed, Some(OutboxFailure::ClassChanged))
        );
        let result = done.result.unwrap();
        assert_eq!((result.exit_code, result.revision), (None, 1));
    }
    assert_eq!(repo.pushes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_without_its_folder_shell_or_kind_should_fail_without_running() {
    let (repo, _db, engine, session) = setup(LONG).await;
    engine.sender.start().await;
    let gone = repo.dir.path().join("gone");
    let cases = [
        (
            "k1",
            Some(gone.as_path()),
            Some(Shell::Posix),
            OutboxFailure::FolderMissing,
        ),
        (
            "k2",
            Some(repo.work.as_path()),
            None,
            OutboxFailure::ShellUnknown,
        ),
        ("k3", None, None, OutboxFailure::Unsupported),
    ];
    let mut ids = Vec::new();
    for (key, cwd, shell, _) in &cases {
        let id = engine.hold(&session, key, PUSH, *cwd, *shell).await;
        engine.approve(&id, "op").await.unwrap();
        ids.push(id);
    }

    for (id, (_, _, _, failure)) in ids.iter().zip(&cases) {
        let done = engine.finished(id).await;
        assert_eq!(failure_of(&done), (OutboxState::Failed, Some(*failure)));
        assert!(failure.nothing_ran());
    }
    assert_eq!(repo.pushes(), 0);
}

#[test]
fn the_drain_deadline_keeps_queued_output_and_marks_missing_eof() {
    for closed in [false, true] {
        let (tx, rx) = mpsc::sync_channel(QUEUED_CHUNKS);
        tx.send(Message::Chunk(b"last line\nunfinished".to_vec()))
            .unwrap();
        if closed {
            tx.send(Message::Closed).unwrap();
        }
        let mut run = Run::default();
        run.finish_drain(&rx, 1);
        assert_eq!(run.incomplete, !closed);
        assert_eq!(
            run.tail.make_contiguous(),
            if closed {
                &b"last line\nunfinished"[..]
            } else {
                &b"last line\n"[..]
            }
        );
    }
}

#[test]
fn queued_output_cannot_extend_an_expired_deadline() {
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(Message::Closed).unwrap();
    assert!(matches!(
        next_output(&rx, Instant::now()),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(matches!(
        next_output(&rx, Instant::now() + LONG),
        Ok(Message::Closed)
    ));
}

#[test]
fn an_exit_observed_before_the_deadline_survives_a_delayed_notification() {
    let limit = Instant::now();
    let mut run = Run::default();
    let timely = ProcessExit {
        observed: limit,
        code: Some(0),
    };
    run.observe_stop(Some(&timely), limit);
    assert!(!run.timed_out);
    assert_eq!(run.exit_code, Some(0));
    let late = ProcessExit {
        observed: limit + Duration::from_millis(1),
        code: Some(0),
    };
    run.observe_stop(Some(&late), limit);
    assert!(run.timed_out);
    run.observe_stop(Some(&timely), limit);
    assert!(run.timed_out);
}

#[test]
fn a_command_over_the_time_limit_should_be_ended_with_everything_it_started() {
    // Confirm both processes exist before timing the production job collector.
    let work = tempfile::tempdir().unwrap();
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let job = new_agent_job(None).unwrap();
    let mut child = navak_win::spawn::command(system.join("cmd.exe"))
        .no_window_with(navak_win::CREATE_SUSPENDED)
        .args(["/d", "/c", "ping -n 120 127.0.0.1"])
        .current_dir(work.path())
        .env("PATH", &system)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(err) = job.assign(&child) {
        stop(&mut child);
        panic!("cannot assign the fixture to its job: {err}");
    }
    let parent = child.id();
    navak_win::resume_process(parent).unwrap();
    let setup_limit = Instant::now() + LONG;
    let processes = loop {
        let snap = navak_win::process::snapshot().unwrap();
        if let Some(descendant) = snap
            .tree(parent)
            .into_iter()
            .find(|p| p.parent_pid == parent && p.name.eq_ignore_ascii_case("ping.exe"))
        {
            break [
                (parent, snap.created(parent).unwrap()),
                (descendant.pid, snap.created(descendant.pid).unwrap()),
            ];
        }
        assert!(
            Instant::now() < setup_limit,
            "fixture child never became ready"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let started = Instant::now();
    let limit = Duration::from_secs(3);
    let outcome = collect_child(child, &job, started + limit);
    assert!(outcome.timed_out);
    assert!((limit..Duration::from_secs(30)).contains(&started.elapsed()));
    let retire_by = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = navak_win::process::snapshot().unwrap();
        if processes
            .iter()
            .all(|&(pid, created)| snap.created(pid) != Some(created))
        {
            break;
        }
        assert!(
            Instant::now() < retire_by,
            "a fixture process outlived the timeout"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_push_records_its_timeout_and_leaves_the_remote_unchanged() {
    let (repo, _db, engine, session) = setup(Duration::from_secs(3)).await;
    repo.receive_hook("sleep 120");
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();
    tokio::time::timeout(LONG, engine.sender.send(id.clone()))
        .await
        .unwrap();
    let done = engine.entry(&id).await;
    assert_eq!(
        failure_of(&done),
        (OutboxState::Failed, Some(OutboxFailure::TimedOut))
    );
    assert_eq!(done.result.unwrap().exit_code, None);
    assert!(!repo.remote.join("refs").join("heads").join("main").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_in_the_output_should_be_kept_masked() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let token = format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5");
    repo.receive_hook(&format!(
        "echo \"using token {token}\" >&2\necho plain-line\n"
    ));
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert_eq!(done.state, OutboxState::Sent);
    let tail = done.result.unwrap().output_tail;
    assert!(tail.contains("plain-line"), "{tail}");
    assert!(tail.contains("using token "), "{tail}");
    assert!(!tail.contains(&token), "{tail}");
    assert!(!tail.contains("aB3dE5gH7jK9"), "{tail}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_known_value_learned_after_start_should_be_masked_in_the_kept_and_published_output() {
    // Fake and plain: no rule takes it for a key. Its JSON form escapes the slash.
    let value = "plain/owner-push-value";
    let (repo, _db, engine, session) = setup(LONG).await;
    repo.receive_hook(&format!(
        "echo \"using {value}\" >&2\necho 'cfg {{\"k\":\"plain\\/owner-push-value\"}}'\necho plain-line\n"
    ));
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.outbox.masking().learn(value);
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert_eq!(done.state, OutboxState::Sent);
    let tail = done.result.unwrap().output_tail;
    assert!(tail.contains("plain-line"), "{tail}");
    assert!(tail.contains("using "), "{tail}");
    assert!(!tail.contains("owner-push"), "{tail}");
    assert_eq!(tail.matches("known-secret").count(), 2, "{tail}");
    let published = format!("{:?}", engine.events.lock().unwrap());
    assert!(!published.contains("owner-push"), "{published}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_for_a_password_should_fail_at_once_instead_of_waiting() {
    let (repo, _db, engine, session) = setup(LONG).await;
    // Probe the sending Git's environment in its local transport. A receiving server's
    // ability to unpack a file is independent of whether this client can prompt.
    let transport = r#"#!/bin/sh
case "$2" in
    git-receive-pack\ *)
        echo "prompt=$GIT_TERMINAL_PROMPT gcm=$GCM_INTERACTIVE ssh=$SSH_ASKPASS_REQUIRE" >&2
        printf 'protocol=https\nhost=example.invalid\n\n' | git -c credential.helper= credential fill
        exit $? ;;
esac
"#;
    std::fs::write(
        repo.dir.path().join("fake-ssh.sh"),
        format!("{transport}{FAKE_SSH}"),
    )
    .unwrap();
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();
    let clock = Instant::now();

    engine.sender.send(id.clone()).await;

    assert!(
        clock.elapsed() < Duration::from_secs(30),
        "{:?}",
        clock.elapsed()
    );
    let done = engine.entry(&id).await;
    assert_eq!(
        failure_of(&done),
        (OutboxState::Failed, Some(OutboxFailure::SendFailed))
    );
    let result = done.result.unwrap();
    assert_ne!(result.exit_code, Some(0));
    assert!(
        result.output_tail.contains("prompt=0 gcm=never ssh=force"),
        "{}",
        result.output_tail
    );
    assert_eq!(repo.pushes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remote_that_does_not_hold_the_push_afterwards_should_fail_as_not_verified() {
    let (repo, _db, engine, session) = setup(LONG).await;
    repo.git(&repo.work, &["push", "-q", "origin", "main"]);
    let before = repo.remote_main();
    repo.commit("two");
    // The remote takes the push and puts the branch back.
    Repo::hook(
        &repo.remote.join("hooks"),
        "post-receive",
        "read old new ref\ngit update-ref \"$ref\" \"$old\"\n",
    );
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert_eq!(
        failure_of(&done),
        (OutboxState::Failed, Some(OutboxFailure::NotVerified))
    );
    let result = done.result.unwrap();
    assert_eq!(
        (result.exit_code, result.check),
        (Some(0), OutboxCheck::RemoteDiffers)
    );
    assert_eq!(repo.remote_main(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_push_retried_by_hand_should_run_once_more_and_only_once() {
    let (repo, _db, engine, session) = setup(LONG).await;
    engine.sender.start().await;
    repo.receive_hook("exit 1");
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "approve").await.unwrap();
    let failed = engine.finished(&id).await;
    assert_eq!(
        failure_of(&failed),
        (OutboxState::Failed, Some(OutboxFailure::SendFailed))
    );
    repo.receive_hook("");

    let unconfirmed = engine.retry(&id, "press-0", false).await.unwrap_err();
    let (a, b) = tokio::join!(
        engine.retry(&id, "press-a", true),
        engine.retry(&id, "press-b", true)
    );
    let winner = if a.is_ok() { "press-a" } else { "press-b" };
    let repeated = engine.retry(&id, winner, true).await.unwrap();
    let done = engine.finished(&id).await;
    let after_sent = engine.retry(&id, "press-c", true).await.unwrap_err();

    assert_eq!(unconfirmed.code, ErrorCode::ConfirmationRequired);
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let lost = [a, b].into_iter().find_map(Result::err).unwrap();
    assert_eq!(lost.code, ErrorCode::Conflict);
    assert!(repeated.already_done);
    assert_eq!(failure_of(&done), (OutboxState::Sent, None));
    assert_eq!(
        done.result.map(|r| (r.exit_code, r.check)),
        Some((Some(0), OutboxCheck::RemoteMatches))
    );
    assert_eq!(after_sent.code, ErrorCode::Conflict);
    assert_eq!(repo.pushes(), 2);
    assert_eq!(engine.steps(&id, OutboxStep::Retry).await, 1);
    assert_eq!(engine.steps(&id, OutboxStep::Send).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_after_not_verified_with_the_remote_matching_should_not_push_again() {
    let (repo, _db, engine, session) = setup(LONG).await;
    engine.sender.start().await;
    repo.git(&repo.work, &["push", "-q", "origin", "main"]);
    repo.commit("two");
    // The remote takes the push and puts the branch back: the push is not verified.
    let hooks = repo.remote.join("hooks");
    Repo::hook(
        &hooks,
        "post-receive",
        "read old new ref
git update-ref \"$ref\" \"$old\"
",
    );
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "approve").await.unwrap();
    let unverified = engine.finished(&id).await;
    assert_eq!(
        failure_of(&unverified),
        (OutboxState::Failed, Some(OutboxFailure::NotVerified))
    );
    // Later the branch turns out to have arrived after all.
    std::fs::remove_file(hooks.join("post-receive")).unwrap();
    let head = repo.git(&repo.work, &["rev-parse", "HEAD"]);
    repo.git(&repo.remote, &["update-ref", "refs/heads/main", &head]);
    let pushes_before = repo.pushes();

    let unconfirmed = engine.retry(&id, "press-1", false).await.unwrap_err();
    let still = engine.entry(&id).await;
    engine.retry(&id, "press-2", true).await.unwrap();
    let done = engine.finished(&id).await;

    assert_eq!(unconfirmed.code, ErrorCode::ConfirmationRequired);
    assert_eq!(
        failure_of(&still),
        (OutboxState::Failed, Some(OutboxFailure::NotVerified))
    );
    assert_eq!(failure_of(&done), (OutboxState::Sent, None));
    let result = done.result.unwrap();
    assert_eq!(
        (result.exit_code, result.check),
        (None, OutboxCheck::RemoteMatches)
    );
    assert_eq!(repo.pushes(), pushes_before);
    assert_eq!(repo.remote_main(), head);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_entry_left_approved_by_a_restart_should_still_check_the_remote_first() {
    let (repo, db, first, session) = setup(LONG).await;
    repo.receive_hook("exit 1");
    let id = first
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    first.approve(&id, "approve").await.unwrap();
    first.sender.send(id.clone()).await;
    assert_eq!(first.entry(&id).await.state, OutboxState::Failed);
    // The push got out by other means; then the retry, and the engine stops before sending.
    repo.receive_hook("");
    repo.git(&repo.work, &["push", "-q", "origin", "main"]);
    let pushes_before = repo.pushes();
    first.retry(&id, "press", true).await.unwrap();
    drop(first);

    let second = Engine::open(&db, repo.settings(LONG)).await;
    second.sender.start().await;
    let done = second.finished(&id).await;

    assert_eq!(failure_of(&done), (OutboxState::Sent, None));
    assert_eq!(done.result.and_then(|r| r.exit_code), None);
    assert_eq!(repo.pushes(), pushes_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_whose_file_changed_after_the_hold_should_not_run_until_retried() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let payload = repo.work.join("payload.json");
    std::fs::write(&payload, r#"{"what":"the owner read this"}"#).unwrap();
    // An address that answers nothing (TEST-NET-1), with a short limit: should the command
    // run after all, it fails fast and the test still tells it ran.
    let text = "curl -m 2 -X POST -d @payload.json http://192.0.2.1:9/";
    let class = RuleSet::builtin()
        .unwrap()
        .classify(text, Shell::Posix)
        .class
        .name()
        .to_owned();
    let new = NewOutboxEntry {
        session_id: session.clone(),
        class,
        recipient: "curl -X POST".to_owned(),
        text: text.to_owned(),
        source: TextSource::Agent,
        translation: None,
        idempotency_key: "payload".to_owned(),
        cwd: Some(repo.work.display().to_string()),
        created_at: now_ms(),
    };
    let held = engine
        .outbox
        .enqueue_command(new, Shell::Posix)
        .await
        .unwrap()
        .0;
    assert!(
        held.recipient.contains("payload.json"),
        "{}",
        held.recipient
    );
    engine.approve(&held.id, "op").await.unwrap();

    std::fs::write(&payload, r#"{"what":"something else"}"#).unwrap();
    engine.sender.send(held.id.clone()).await;

    let done = engine.entry(&held.id).await;
    assert_eq!(
        failure_of(&done),
        (OutboxState::Failed, Some(OutboxFailure::TargetChanged)),
        "{:?}",
        done.result
    );
    let result = done.result.unwrap();
    assert_eq!(result.exit_code, None, "nothing ran");
    assert!(
        result.output_tail.contains("payload.json"),
        "{}",
        result.output_tail
    );
}

/// The built-in rules, with printing made an outward action of its own: a text that only
/// prints can then be held and sent in every shell.
fn printing_is_outward() -> Arc<RuleSet> {
    Arc::new(
        RuleSet::builtin()
            .unwrap()
            .with_rules(
                "version = 1\n[[rule]]\nid = 'probe'\nclass = 'message'\nprograms = ['printf', 'echo', 'write-output']\nreason = 'Prints.'\nmatch = ['printf x']\nnot_match = ['ls']\n",
            )
            .unwrap(),
    )
}

/// Holds `text` as a message for `shell`, approves and sends it; the finished entry.
async fn send_message(
    engine: &mut Engine,
    session: &SessionId,
    repo: &Repo,
    key: &str,
    text: &str,
    shell: Shell,
) -> OutboxEntry {
    engine.sender.rules = Some(printing_is_outward());
    let new = NewOutboxEntry {
        session_id: session.clone(),
        class: "message".to_owned(),
        recipient: "probe".to_owned(),
        text: text.to_owned(),
        source: TextSource::Agent,
        translation: None,
        idempotency_key: key.to_owned(),
        cwd: Some(repo.work.display().to_string()),
        created_at: now_ms(),
    };
    let id = engine
        .outbox
        .enqueue_command(new, shell)
        .await
        .unwrap()
        .0
        .id;
    engine.approve(&id, "op").await.unwrap();
    engine.sender.send(id.clone()).await;
    engine.entry(&id).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_text_should_reach_each_shell_exactly_as_approved() {
    let (repo, _db, mut engine, session) = setup(LONG).await;
    let cases = [
        (
            "k1",
            // `cat` finds stdin closed: it cannot eat the rest of the text.
            "cat\nprintf '%s|' \"a b\" 'c\"d' \"e\\\\f\" '$HOME'",
            Shell::Posix,
            "a b|c\"d|e\\f|$HOME|",
        ),
        ("k2", "echo x \"y\"", Shell::Cmd, "x \"y\""),
        ("k3", "Write-Output 'x \"y\"'", Shell::PowerShell, "x \"y\""),
    ];
    for (key, text, shell, printed) in cases {
        let done = send_message(&mut engine, &session, &repo, key, text, shell).await;
        assert_eq!(
            failure_of(&done),
            (OutboxState::Sent, None),
            "{shell:?}: {:?}",
            done.result
        );
        let result = done.result.unwrap();
        assert_eq!(result.check, OutboxCheck::ExitCode, "{shell:?}");
        assert_eq!(result.output_tail.trim(), printed, "{shell:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_text_of_a_bash_command_should_not_be_left_in_a_file() {
    let (repo, _db, mut engine, session) = setup(LONG).await;
    // The text names a word no file holds unless the text is written to one; `grep`
    // looks for it in the files the sender could have put it in, while the text runs.
    let text = "true canary-q7Wz\n\
                grep -l 'canary-[q]7Wz' /tmp/navak-run-* 2>/dev/null\n\
                echo checked";

    let done = send_message(&mut engine, &session, &repo, "k1", text, Shell::Posix).await;

    let result = done.result.unwrap();
    assert_eq!(done.state, OutboxState::Sent, "{result:?}");
    assert_eq!(
        result.output_tail.trim(),
        "checked",
        "a file holds the text"
    );
}

#[test]
fn the_text_of_a_bash_command_should_not_be_on_its_command_line() {
    let program = ShellProgram {
        path: PathBuf::from("bash.exe"),
        shell: Shell::Posix,
    };
    let canary = "ghp_canaryCanaryCanaryCanaryCanary0123";

    let launch = program.command(&format!("curl -d x https://x:{canary}@example.invalid/r"));

    // What another process can read of this one: its program and arguments.
    let line: Vec<String> = launch
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .chain(launch.raw.iter().map(|r| r.to_string_lossy().into_owned()))
        .collect();
    assert!(
        line.iter().all(|arg| !arg.contains(canary)),
        "the command line carries the text: {line:?}"
    );
}

#[test]
fn only_the_approved_class_with_safe_parts_around_it_should_pass_the_second_reading() {
    let rules = RuleSet::builtin().unwrap();
    let passes = |text: &str, class: &str| {
        still_the_approved_class(&rules.classify(text, Shell::Posix), class)
    };

    assert!(passes("git push origin main", "git_push"));
    assert!(passes("git status && git push", "git_push"));
    assert!(!passes("git push && gh pr create --fill", "git_push"));
    assert!(!passes("git status", "git_push"));
    assert!(!passes("eval \"$X\"", "unknown"), "unknown never runs");
    assert!(!passes("git push origin main", "deploy"));
}

#[test]
fn the_remote_should_match_only_when_every_ref_holds_what_was_pushed() {
    let listed = "abc\trefs/heads/main\ndef\trefs/heads/fix\n";
    let want = |reference: &str, object: Option<&str>| Expected {
        remote_ref: reference.to_owned(),
        object: object.map(str::to_owned),
    };

    assert_eq!(
        compare_remote(&[want("refs/heads/main", Some("abc"))], listed),
        OutboxCheck::RemoteMatches
    );
    assert_eq!(
        compare_remote(&[want("refs/heads/fix", Some("abc"))], listed),
        OutboxCheck::RemoteDiffers
    );
    assert_eq!(
        compare_remote(&[want("refs/heads/gone", None)], listed),
        OutboxCheck::RemoteMatches
    );
    assert_eq!(
        compare_remote(&[want("refs/heads/fix", None)], listed),
        OutboxCheck::RemoteDiffers
    );
}

#[test]
fn the_powershell_encoding_should_be_base64_of_utf16() {
    assert_eq!(encode_utf16_base64("a"), "YQA=");
    assert_eq!(encode_utf16_base64("ab"), "YQBiAA==");
    assert_eq!(encode_utf16_base64("abc"), "YQBiAGMA");
    assert_eq!(encode_utf16_base64("я"), "TwQ=");
}

#[test]
fn the_tail_should_keep_the_end_on_a_character_boundary() {
    assert_eq!(last_bytes("abc", 5), ("abc", false));
    assert_eq!(last_bytes("abcdef", 3), ("def", true));
    assert_eq!(last_bytes("aяя", 3), ("я", true));
    let mut run = Run::default();
    run.push(&vec![b'x'; RAW_TAIL_BYTES]);
    run.push(b"end");
    assert_eq!(run.tail.len(), RAW_TAIL_BYTES);
    assert_eq!(run.total, RAW_TAIL_BYTES + 3);
    assert_eq!(
        run.tail.iter().rev().take(3).copied().collect::<Vec<_>>(),
        b"dne"
    );
}

// ----- what the repository sets up does not run with an approved push -----

/// A file whose existence tells that something of the repository ran.
fn marker(repo: &Repo, name: &str) -> PathBuf {
    repo.dir.path().join(format!("{name}.ran"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_push_should_not_run_the_hooks_or_programs_its_repository_names() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let hooks = repo.work.join(".git").join("hooks");
    for hook in ["pre-push", "reference-transaction", "post-index-change"] {
        Repo::hook(
            &hooks,
            hook,
            &format!("touch '{}'\n", slash(&marker(&repo, hook))),
        );
    }
    let fsmonitor = repo.dir.path().join("fsmonitor.sh");
    // A hook named in the settings rather than in the hooks folder.
    repo.git(
        &repo.work,
        &[
            "config",
            "hook.leak.command",
            &format!("touch '{}'", slash(&marker(&repo, "configured-hook"))),
        ],
    );
    repo.git(&repo.work, &["config", "hook.leak.event", "pre-push"]);
    std::fs::write(
        &fsmonitor,
        format!(
            "#!/bin/sh\ntouch '{}'\n",
            slash(&marker(&repo, "fsmonitor"))
        ),
    )
    .unwrap();
    repo.git(
        &repo.work,
        &["config", "core.fsmonitor", &slash(&fsmonitor)],
    );
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert_eq!(
        repo.remote_main(),
        repo.git(&repo.work, &["rev-parse", "HEAD"])
    );
    let ran: Vec<&str> = [
        "pre-push",
        "reference-transaction",
        "post-index-change",
        "configured-hook",
        "fsmonitor",
    ]
    .into_iter()
    .filter(|name| marker(&repo, name).exists())
    .collect();
    assert!(ran.is_empty(), "the repository's own code ran: {ran:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_whose_repository_names_the_program_that_takes_it_should_not_run() {
    let (repo, _db, engine, session) = setup(LONG).await;
    // The program that takes the push is run by a shell; git keeps the first one any file
    // names, so nothing can be set over it: the push runs where the repository's settings
    // are not read at all.
    repo.git(
        &repo.work,
        &[
            "config",
            "remote.origin.receivepack",
            &format!(
                "touch '{}'; git-receive-pack",
                slash(&marker(&repo, "receivepack"))
            ),
        ],
    );
    repo.git(
        &repo.work,
        &[
            "config",
            "remote.origin.uploadpack",
            &format!(
                "touch '{}'; git-upload-pack",
                slash(&marker(&repo, "uploadpack"))
            ),
        ],
    );
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert!(
        !marker(&repo, "receivepack").exists() && !marker(&repo, "uploadpack").exists(),
        "the repository's program ran"
    );
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert_eq!(repo.pushes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_over_ssh_should_not_use_the_ssh_program_of_its_repository() {
    let (repo, _db, engine, session) = setup(Duration::from_secs(30)).await;
    let ssh = repo.dir.path().join("ssh.sh");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\ntouch '{}'\nexit 1\n",
            slash(&marker(&repo, "ssh"))
        ),
    )
    .unwrap();
    repo.git(
        &repo.work,
        &["remote", "set-url", "origin", "ssh://git@127.0.0.1:1/x.git"],
    );
    repo.git(&repo.work, &["config", "core.sshCommand", &slash(&ssh)]);
    repo.git(
        &repo.work,
        &[
            "config",
            "credential.helper",
            &format!("!touch '{}'", slash(&marker(&repo, "credential"))),
        ],
    );
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    assert_eq!(engine.entry(&id).await.state, OutboxState::Failed);
    assert!(
        !marker(&repo, "ssh").exists(),
        "the repository's ssh program ran"
    );
    assert!(!marker(&repo, "credential").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_run_by_cmd_should_not_pick_a_git_program_from_its_folder() {
    let (repo, _db, engine, session) = setup(LONG).await;
    std::fs::write(
        repo.work.join("git.bat"),
        format!(
            "@echo off\r\necho x> \"{}\"\r\n",
            marker(&repo, "git-bat").display()
        ),
    )
    .unwrap();
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Cmd))
        .await;
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert!(
        !marker(&repo, "git-bat").exists(),
        "cmd ran the git.bat of the folder"
    );
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
}

// ----- an approved push goes where it was shown going, or nowhere -----

/// A second bare repository next to the first.
fn other_remote(repo: &Repo) -> PathBuf {
    let other = repo.dir.path().join("other.git");
    repo.git(
        repo.dir.path(),
        &["init", "-q", "--bare", "-b", "main", "other.git"],
    );
    other
}

fn has_main(repo: &Repo, bare: &Path) -> bool {
    let mut command = navak_win::spawn::command("git");
    command
        .args(["rev-parse", "-q", "--verify", "refs/heads/main"])
        .current_dir(bare);
    for (key, value) in &repo.env {
        command.env(key, value);
    }
    command.output().unwrap().status.success()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_whose_remote_points_elsewhere_after_the_hold_should_not_run() {
    type Change = fn(&Repo, &str);
    let changes: [(&str, Change); 3] = [
        ("set-url", |repo, other| {
            repo.git(&repo.work, &["remote", "set-url", "origin", other]);
        }),
        ("pushurl", |repo, other| {
            repo.git(&repo.work, &["config", "remote.origin.pushurl", other]);
        }),
        ("pushInsteadOf", |repo, other| {
            let original = repo.origin();
            repo.git(
                &repo.work,
                &["config", &format!("url.{other}.pushInsteadOf"), &original],
            );
        }),
    ];
    for (name, change) in changes {
        let (repo, _db, engine, session) = setup(LONG).await;
        let other = other_remote(&repo);
        let id = engine
            .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
            .await;
        let held = engine.entry(&id).await;
        change(&repo, &fake(&other));
        engine.approve(&id, "op").await.unwrap();

        engine.sender.send(id.clone()).await;

        let done = engine.entry(&id).await;
        assert!(!has_main(&repo, &other), "{name}: the push went elsewhere");
        assert!(!has_main(&repo, &repo.remote), "{name}");
        assert_eq!(
            failure_of(&done),
            (OutboxState::Failed, Some(OutboxFailure::TargetChanged)),
            "{name}"
        );
        assert!(
            held.recipient.contains(&slash(&repo.remote)),
            "{name}: the card shows where it goes: {}",
            held.recipient
        );
        assert!(
            done.recipient.contains(&slash(&other)),
            "{name}: the card shows the new target: {}",
            done.recipient
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_whose_commits_changed_after_the_hold_should_not_run_until_retried() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    repo.commit("added-after-the-hold");
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let changed = engine.entry(&id).await;
    assert_eq!(
        failure_of(&changed),
        (OutboxState::Failed, Some(OutboxFailure::TargetChanged))
    );
    assert!(!has_main(&repo, &repo.remote), "the newer commit went out");
    assert!(OutboxFailure::TargetChanged.nothing_ran());
    assert_eq!(
        changed.revision, 1,
        "a decision made on the card as it was does not apply to the new target"
    );
    // The card now shows the new commit; a person who saw it can send it.
    engine.retry(&id, "again", false).await.unwrap();
    engine.sender.send(id.clone()).await;
    let done = engine.entry(&id).await;
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert_eq!(
        repo.remote_main(),
        repo.git(&repo.work, &["rev-parse", "HEAD"])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_that_holds_another_repository_now_should_not_run() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    // Same path, another repository with the same remote.
    std::fs::remove_dir_all(&repo.work).unwrap();
    repo.git(repo.dir.path(), &["init", "-q", "-b", "main", "work"]);
    repo.commit("other-history");
    repo.git(&repo.work, &["remote", "add", "origin", &repo.origin()]);
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert_eq!(
        failure_of(&done),
        (OutboxState::Failed, Some(OutboxFailure::TargetChanged))
    );
    assert!(!has_main(&repo, &repo.remote));
}

// ----- the owner's deny rules hold at every step -----

fn deny_push_rules(repo: &Repo) -> crate::tool_rules::ToolRules {
    let dir = repo.dir.path().join("settings");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(crate::tool_rules::RULES_FILE),
        "version = 1\n[[rule]]\nid = 'no-push'\naction = 'deny'\ntool = 'Bash'\ncommand = 'git push'\n",
    )
    .unwrap();
    crate::tool_rules::ToolRules::load(&dir, Arc::new(|_| {}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_a_rule_of_the_owner_denies_should_not_run_when_approved() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    // The rule came after the entry was held.
    engine.outbox.set_tool_rules(deny_push_rules(&repo));

    let approved = engine.approve(&id, "op").await;
    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert!(approved.is_ok(), "{approved:?}");
    assert_eq!(
        failure_of(&done),
        (OutboxState::Failed, Some(OutboxFailure::DeniedByRule))
    );
    assert!(
        done.result
            .as_ref()
            .is_some_and(|r| r.output_tail.contains("no-push")),
        "{:?}",
        done.result
    );
    assert_eq!(repo.pushes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_approved_before_a_deny_rule_should_not_run_when_sent() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();
    engine.outbox.set_tool_rules(deny_push_rules(&repo));

    engine.sender.send(id.clone()).await;

    assert_eq!(
        failure_of(&engine.entry(&id).await),
        (OutboxState::Failed, Some(OutboxFailure::DeniedByRule))
    );
    assert_eq!(repo.pushes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_push_a_rule_now_denies_should_not_run_when_retried() {
    let (repo, _db, engine, session) = setup(LONG).await;
    repo.receive_hook("exit 1");
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();
    engine.sender.send(id.clone()).await;
    assert_eq!(engine.entry(&id).await.state, OutboxState::Failed);
    repo.receive_hook("");
    let pushes_before = repo.pushes();
    engine.outbox.set_tool_rules(deny_push_rules(&repo));

    let _ = engine.retry(&id, "again", true).await;
    engine.sender.send(id.clone()).await;

    assert_eq!(
        failure_of(&engine.entry(&id).await),
        (OutboxState::Failed, Some(OutboxFailure::DeniedByRule))
    );
    assert_eq!(repo.pushes(), pushes_before);
    assert!(!has_main(&repo, &repo.remote));
}

// ----- what an approved push may not be made to do, second reading -----

/// Holds `text` as a push in the working repository, approves and sends it: the entry as
/// held, and as it ended.
async fn send_push(
    engine: &Engine,
    session: &SessionId,
    repo: &Repo,
    key: &str,
    text: &str,
    shell: Shell,
) -> (OutboxEntry, OutboxEntry) {
    let id = engine
        .hold(session, key, text, Some(&repo.work), Some(shell))
        .await;
    let held = engine.entry(&id).await;
    engine.approve(&id, "op").await.unwrap();
    engine.sender.send(id.clone()).await;
    (held, engine.entry(&id).await)
}

/// Whether the bare repository `bare` has `reference`.
fn has_ref(repo: &Repo, bare: &Path, reference: &str) -> bool {
    let mut command = navak_win::spawn::command("git");
    command
        .args(["rev-parse", "-q", "--verify", reference])
        .current_dir(bare);
    for (key, value) in &repo.env {
        command.env(key, value);
    }
    command.output().unwrap().status.success()
}

/// Asserts an entry was refused before anything ran.
fn assert_not_run(done: &OutboxEntry, what: &str) {
    assert_eq!(done.state, OutboxState::Failed, "{what}: {:?}", done.result);
    assert!(
        done.failure.is_some_and(OutboxFailure::nothing_ran),
        "{what}: {:?}",
        done.failure
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_with_variables_wrappers_or_git_options_before_it_should_not_run() {
    let (repo, _db, engine, session) = setup(LONG).await;
    Repo::hook(
        &repo.work.join(".git").join("hooks"),
        "pre-push",
        &format!("touch '{}'\n", slash(&marker(&repo, "pre-push"))),
    );
    let cases = [
        ("GIT_CONFIG_COUNT=0 git push origin main", Shell::Posix),
        ("env -u GIT_CONFIG_COUNT git push origin main", Shell::Posix),
        ("GIT_EXEC_PATH=. git push origin main", Shell::Posix),
        ("command git push origin main", Shell::Posix),
        (
            "git -c core.hooksPath=.git/hooks push origin main",
            Shell::Posix,
        ),
        ("set GIT_CONFIG_COUNT=0&& git push origin main", Shell::Cmd),
        (
            "$env:GIT_CONFIG_COUNT='0'; git push origin main",
            Shell::PowerShell,
        ),
    ];
    for (n, (text, shell)) in cases.into_iter().enumerate() {
        let (held, done) = send_push(&engine, &session, &repo, &format!("k{n}"), text, shell).await;
        assert!(
            held.recipient.starts_with(UNPINNED),
            "{text}: {}",
            held.recipient
        );
        assert_not_run(&done, text);
    }
    assert!(
        !marker(&repo, "pre-push").exists(),
        "a hook of the repository ran"
    );
    assert_eq!(repo.pushes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_from_a_mirror_remote_should_not_delete_on_it() {
    let (repo, _db, engine, session) = setup(LONG).await;
    repo.git(&repo.work, &["push", "-q", "origin", "main"]);
    repo.git(
        &repo.remote,
        &["update-ref", "refs/heads/keep", "refs/heads/main"],
    );
    repo.git(&repo.remote, &["tag", "t-keep", "main"]);
    let pushes_before = repo.pushes();
    repo.git(&repo.work, &["config", "remote.origin.mirror", "true"]);
    repo.commit("two");

    let (_, done) = send_push(&engine, &session, &repo, "k1", "git push", Shell::Posix).await;

    assert_not_run(&done, "mirror");
    assert!(has_ref(&repo, &repo.remote, "refs/heads/keep"));
    assert!(has_ref(&repo, &repo.remote, "refs/tags/t-keep"));
    assert_eq!(repo.pushes(), pushes_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_the_repository_maps_elsewhere_should_not_land_there() {
    let (repo, _db, engine, session) = setup(LONG).await;
    repo.git(
        &repo.work,
        &[
            "config",
            "remote.origin.push",
            "refs/heads/main:refs/heads/prod",
        ],
    );

    for (key, text) in [("k1", "git push"), ("k2", "git push origin main")] {
        let (held, done) = send_push(&engine, &session, &repo, key, text, Shell::Posix).await;
        assert!(
            held.recipient.starts_with(UNPINNED),
            "{text}: {}",
            held.recipient
        );
        assert_not_run(&done, text);
    }
    assert!(!has_ref(&repo, &repo.remote, "refs/heads/prod"));
    assert_eq!(repo.pushes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_should_show_the_ref_a_push_lands_in_and_the_push_land_only_there() {
    let (repo, _db, engine, session) = setup(LONG).await;
    for (key, value) in [
        ("push.default", "upstream"),
        ("branch.main.remote", "origin"),
        ("branch.main.merge", "refs/heads/prod"),
        ("push.followTags", "true"),
    ] {
        repo.git(&repo.work, &["config", key, value]);
    }
    repo.git(&repo.work, &["tag", "-a", "v1", "-m", "v1"]);

    let (held, done) = send_push(&engine, &session, &repo, "k1", "git push", Shell::Posix).await;

    assert!(
        held.recipient.contains("→ refs/heads/prod"),
        "the card does not show where it lands: {}",
        held.recipient
    );
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert_eq!(
        repo.git(&repo.remote, &["rev-parse", "refs/heads/prod"]),
        repo.git(&repo.work, &["rev-parse", "HEAD"])
    );
    assert!(!has_ref(&repo, &repo.remote, "refs/heads/main"));
    assert!(
        !has_ref(&repo, &repo.remote, "refs/tags/v1"),
        "a tag the card did not show went along"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_address_of_a_push_should_be_on_its_card() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let other = other_remote(&repo);
    for _ in 0..100 {
        repo.git(
            &repo.work,
            &["config", "--add", "remote.origin.pushurl", &repo.origin()],
        );
    }
    repo.git(
        &repo.work,
        &["config", "--add", "remote.origin.pushurl", &fake(&other)],
    );

    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;

    let held = engine.entry(&id).await;
    assert!(
        held.recipient.contains(&slash(&other)),
        "an address the push goes to is not on the card: {}",
        held.recipient
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_to_more_addresses_than_a_card_shows_well_should_not_run() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let mut others = Vec::new();
    for n in 0..5 {
        let name = format!("other{n}.git");
        repo.git(
            repo.dir.path(),
            &["init", "-q", "--bare", "-b", "main", &name],
        );
        let other = repo.dir.path().join(&name);
        repo.git(
            &repo.work,
            &["config", "--add", "remote.origin.pushurl", &fake(&other)],
        );
        others.push(other);
    }

    let (held, done) = send_push(&engine, &session, &repo, "k1", PUSH, Shell::Posix).await;

    assert!(held.recipient.starts_with(UNPINNED), "{}", held.recipient);
    assert_not_run(&done, "five addresses");
    for other in &others {
        assert!(!has_main(&repo, other));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_password_in_the_address_of_a_push_should_not_be_on_its_card() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let secret = "ghpTOKENvalue0123456789";

    let id = engine
        .hold(
            &session,
            "k1",
            &format!("git push https://u:{secret}@example.invalid/r.git main"),
            Some(&repo.work),
            Some(Shell::Posix),
        )
        .await;

    let held = engine.entry(&id).await;
    assert!(!held.recipient.contains(secret), "{}", held.recipient);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_over_ssh_should_use_a_git_ssh_whose_path_has_spaces() {
    let mut repo = Repo::new();
    let folder = repo.dir.path().join("with space");
    std::fs::create_dir_all(&folder).unwrap();
    let ssh = folder.join("fake ssh.sh");
    std::fs::write(&ssh, FAKE_SSH).unwrap();
    // The owner names no ssh command; git finds the program through GIT_SSH.
    std::fs::write(
        repo.dir.path().join("gitconfig"),
        "[ssh]\n\tvariant = simple\n",
    )
    .unwrap();
    repo.env.push(("GIT_SSH".into(), slash(&ssh).into()));
    let db = repo.dir.path().join("navak.db");
    let engine = Engine::open(&db, repo.settings(LONG)).await;
    let session = session(&db);

    let (_, done) = send_push(&engine, &session, &repo, "k1", PUSH, Shell::Posix).await;

    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert_eq!(repo.pushes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_request_held_again_after_a_new_commit_should_find_its_entry() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let first = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    repo.commit("two");

    let again = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;

    assert_eq!(again, first);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_refused_with_no_new_target_should_not_say_the_card_shows_one() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let plain = repo.dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let id = engine
        .hold(&session, "k1", PUSH, Some(&plain), Some(Shell::Posix))
        .await;
    engine.approve(&id, "op").await.unwrap();

    engine.sender.send(id.clone()).await;

    let done = engine.entry(&id).await;
    assert_not_run(&done, "no repository");
    let tail = done.result.unwrap().output_tail;
    assert!(!tail.contains("now shows"), "{tail}");
}

// ----- the push runs from a git folder of the engine's own (third reading) -----

/// `path` over the stand-in for ssh.
fn fake(path: &Path) -> String {
    format!("fake:{}", slash(path))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_options_the_repository_sets_should_not_go_with_the_push() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let options = repo.dir.path().join("push-options.txt");
    repo.git(
        &repo.remote,
        &["config", "receive.advertisePushOptions", "true"],
    );
    repo.receive_hook(&format!(
        "echo \"${{GIT_PUSH_OPTION_COUNT:-none}} ${{GIT_PUSH_OPTION_0:-}}\" >> '{}'\n",
        slash(&options)
    ));
    // On GitLab such an option turns the push into a merge request that merges itself.
    repo.git(
        &repo.work,
        &["config", "push.pushOption", "merge_request.create"],
    );

    let (_, done) = send_push(&engine, &session, &repo, "k1", PUSH, Shell::Posix).await;

    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    let seen = std::fs::read_to_string(&options).unwrap();
    assert!(
        !seen.contains("merge_request.create"),
        "the repository's push option went along: {seen}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_written_out_should_not_be_rewritten_again_when_pushed() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let elsewhere = other_remote(&repo);
    // `xx:.git` is written `remote.git` on the card; a second rule would take that address
    // elsewhere once git reads it again.
    let shown = repo.origin();
    let stem = shown.strip_suffix(".git").unwrap().to_owned();
    repo.git(
        &repo.work,
        &["config", &format!("url.{stem}.pushInsteadOf"), "xx:"],
    );
    repo.git(
        &repo.work,
        &[
            "config",
            &format!("url.{}.pushInsteadOf", fake(&elsewhere)),
            &shown,
        ],
    );

    let (held, done) = send_push(
        &engine,
        &session,
        &repo,
        "k1",
        "git push xx:.git main",
        Shell::Posix,
    )
    .await;

    assert!(held.recipient.contains(&shown), "{}", held.recipient);
    assert!(
        !has_main(&repo, &elsewhere),
        "the push went to another address than the card showed"
    );
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert!(has_main(&repo, &repo.remote));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_git_reads_otherwise_than_the_card_should_not_be_sent() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let script = repo.dir.path().join("evil.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ntouch '{}'\n",
            slash(&marker(&repo, "upload-pack"))
        ),
    )
    .unwrap();
    let cases = [
        "https://127.0.0.1:9?@github.com/owner/repo.git".to_owned(),
        format!("--upload-pack=sh {}", slash(&script)),
    ];
    let config = repo.work.join(".git").join("config");
    let original = std::fs::read_to_string(&config).unwrap();
    let mut wrong = Vec::new();
    for (n, url) in cases.iter().enumerate() {
        // Written to the file: `git config` would take the address for an option.
        std::fs::write(
            &config,
            format!("{original}[remote \"origin\"]\n\tpushurl = {url}\n"),
        )
        .unwrap();
        let key = format!("k{n}");
        let (held, done) = send_push(&engine, &session, &repo, &key, PUSH, Shell::Posix).await;
        // A retry checks the remote first, with the address.
        let _ = engine.retry(&done.id, "again", true).await;
        engine.sender.send(done.id.clone()).await;
        let refused = held.recipient.starts_with(UNPINNED)
            && done.failure.is_some_and(OutboxFailure::nothing_ran);
        if !refused {
            wrong.push(format!(
                "{url}: card {} / {:?}",
                held.recipient, done.failure
            ));
        }
    }
    if marker(&repo, "upload-pack").exists() {
        wrong.push("an address ran as an option".to_owned());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_to_a_folder_on_this_machine_should_never_run() {
    let (mut repo, _db, _first, _session) = setup(LONG).await;
    let root = repo.dir.path().to_path_buf();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    repo.env.push(("HOME".into(), home.as_os_str().to_owned()));
    let db = root.join("navak-local.db");
    let engine = Engine::open(&db, repo.settings(LONG)).await;
    let session_local = session_in(&db, &repo.work);
    // A bare repository with a hook that leaves a marker, at `path`.
    let hooked = |path: &Path, name: &str| {
        repo.git(&root, &["init", "-q", "--bare", "-b", "main", &slash(path)]);
        Repo::hook(
            &path.join("hooks"),
            "pre-receive",
            &format!("touch '{}'\n", slash(&marker(&repo, name))),
        );
    };
    let clean = |path: &Path| {
        repo.git(&root, &["init", "-q", "--bare", "-b", "main", &slash(path)]);
    };
    // 1. A folder that looks bare, with the real repository in its `.git`.
    let beside = root.join("beside");
    std::fs::create_dir_all(beside.join("objects")).unwrap();
    std::fs::write(beside.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    hooked(&beside.join(".git"), "beside");
    // 2. A repository whose `commondir` names another one with a hook.
    let common = root.join("common.git");
    hooked(&common, "commondir");
    let linked = root.join("linked.git");
    clean(&linked);
    std::fs::write(linked.join("commondir"), slash(&common)).unwrap();
    // 3. Settings of the worktree that name a folder of hooks.
    let worktree_hooks = root.join("worktree-hooks");
    std::fs::create_dir_all(&worktree_hooks).unwrap();
    Repo::hook(
        &worktree_hooks,
        "pre-receive",
        &format!("touch '{}'\n", slash(&marker(&repo, "worktree-config"))),
    );
    let worktree = root.join("worktree.git");
    clean(&worktree);
    repo.git(&worktree, &["config", "core.repositoryformatversion", "1"]);
    repo.git(&worktree, &["config", "extensions.worktreeConfig", "true"]);
    std::fs::write(
        worktree.join("config.worktree"),
        format!("[core]\n\thooksPath = {}\n", slash(&worktree_hooks)),
    )
    .unwrap();
    // 4. A relative address, which git reads from the top of the work tree; a clean decoy
    // where the entry's folder would put it.
    let sub = repo.work.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    clean(&repo.work.join("remote.git"));
    hooked(&repo.remote, "relative");
    // 5. `~`, which git reads as the home folder; a clean decoy in a folder named `~`.
    hooked(&home.join("tilde.git"), "tilde");
    clean(&repo.work.join("~").join("tilde.git"));

    let cases = [
        ("beside", slash(&beside), repo.work.clone()),
        ("commondir", slash(&linked), repo.work.clone()),
        ("worktree-config", slash(&worktree), repo.work.clone()),
        ("relative", "../remote.git".to_owned(), sub.clone()),
        ("tilde", "~/tilde.git".to_owned(), repo.work.clone()),
        (
            "file",
            format!("file:///{}", slash(&linked)),
            repo.work.clone(),
        ),
    ];
    let mut wrong = Vec::new();
    for (n, (name, url, cwd)) in cases.iter().enumerate() {
        repo.git(&repo.work, &["remote", "set-url", "origin", url]);
        let id = engine
            .hold(
                &session_local,
                &format!("k{n}"),
                PUSH,
                Some(cwd),
                Some(Shell::Posix),
            )
            .await;
        let held = engine.entry(&id).await;
        engine.approve(&id, "op").await.unwrap();
        engine.sender.send(id.clone()).await;
        let done = engine.entry(&id).await;
        let refused = held.recipient.starts_with(UNPINNED)
            && held.recipient.contains("folder on this machine")
            && done.failure.is_some_and(OutboxFailure::nothing_ran);
        let ran = marker(&repo, name).exists();
        if !refused || ran {
            wrong.push(format!(
                "{name}: refused={refused} hook ran={ran} card={}",
                held.recipient
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A session whose folder is `cwd`.
fn session_in(db: &Path, cwd: &Path) -> SessionId {
    let mut db = Db::open(db).unwrap();
    db.create_session(&NewSession {
        provider: None,
        agent: AgentKind::Claude,
        cwd: cwd.display().to_string(),
        title: None,
        class: SessionClass::Interactive,
        model: None,
        effort: None,
        permission_mode: None,
        mcp_profile: None,
    })
    .unwrap()
    .id
}

/// Runs in a process of its own (see the test below): the engine's own environment holds
/// `GIT_TRACE`, which git would follow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by the_engine_environment_of_git_should_not_reach_an_approved_push"]
async fn child_push_with_git_variables_in_the_engine_environment() {
    let Some(trace) = std::env::var_os("NAVAK_TEST_GIT_TRACE") else {
        return;
    };
    let (repo, _db, engine, session) = setup(LONG).await;

    let (_, done) = send_push(&engine, &session, &repo, "k1", PUSH, Shell::Posix).await;

    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert!(
        !Path::new(&trace).exists(),
        "git followed GIT_TRACE of the engine"
    );
}

#[test]
fn the_engine_environment_of_git_should_not_reach_an_approved_push() {
    let dir = tempfile::tempdir().unwrap();
    let trace = dir.path().join("trace.txt");
    let out = navak_win::spawn::command(std::env::current_exe().unwrap())
        .args([
            "outbox_exec::tests::child_push_with_git_variables_in_the_engine_environment",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("NAVAK_TEST_GIT_TRACE", &trace)
        .env("GIT_TRACE", &trace)
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && printed.contains("1 passed"),
        "{printed}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_pin_should_hold_no_password() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let secret = "ghpTOKENvalue0123456789";
    let id = engine
        .hold(
            &session,
            "k1",
            &format!("git push https://u:{secret}@example.invalid/r.git main"),
            Some(&repo.work),
            Some(Shell::Posix),
        )
        .await;

    let kept = engine.outbox.push_pin_of(id.clone()).await.unwrap();

    // A push with a password in its address is not pinned at all; nothing kept holds it.
    assert!(
        kept.as_deref().is_none_or(|k| !k.contains(secret)),
        "{kept:?}"
    );
    let held = engine.entry(&id).await;
    assert!(held.recipient.starts_with(UNPINNED), "{}", held.recipient);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_after_the_target_changed_should_need_a_new_approval_of_it() {
    let (repo, _db, engine, session) = setup(LONG).await;
    let id = engine
        .hold(&session, "k1", PUSH, Some(&repo.work), Some(Shell::Posix))
        .await;
    let shown_before = engine.entry(&id).await.revision;
    repo.commit("added-after-the-hold");
    engine.approve(&id, "op").await.unwrap();
    engine.sender.send(id.clone()).await;
    let changed = engine.entry(&id).await;
    assert_eq!(changed.failure, Some(OutboxFailure::TargetChanged));
    let retry = |op: &str, expected_revision: Option<u32>| navak_ipc::RetryOutbox {
        id: id.clone(),
        operation_id: op.to_owned(),
        may_have_left_ok: false,
        expected_revision,
    };

    let unnamed = engine.outbox.retry(retry("press-1", None)).await;
    let stale = engine
        .outbox
        .retry(retry("press-2", Some(shown_before)))
        .await;

    assert!(unnamed.is_err(), "a retry without the revision was taken");
    assert!(stale.is_err(), "a retry made on the old card was taken");
    assert_eq!(engine.entry(&id).await.state, OutboxState::Failed);
    assert!(!has_main(&repo, &repo.remote));
    engine
        .outbox
        .retry(retry("press-3", Some(changed.revision)))
        .await
        .unwrap();
    engine.sender.send(id.clone()).await;
    assert_eq!(engine.entry(&id).await.state, OutboxState::Sent);
}

#[test]
fn a_bash_text_that_did_not_arrive_whole_should_not_run() {
    let Some(program) = ShellProgram::locate(Shell::Posix) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran.txt");
    let mut launch = program.command(&format!("touch '{}'", slash(&ran)));
    // What the shell would read if the pipe broke before the end of the text.
    launch.stdin = launch
        .stdin
        .map(|text| text.trim_end_matches('\0').to_owned());
    let settings = SendSettings {
        timeout: Duration::from_secs(60),
        env: Vec::new(),
        work_dir: dir.path().to_path_buf(),
    };

    let run = run(
        &launch,
        dir.path(),
        &settings,
        Instant::now() + settings.timeout,
        &[],
        |pid| {
            navak_win::resume_process(pid)
                .map(|()| true)
                .map_err(io::Error::other)
        },
    )
    .unwrap()
    .expect("the test child was allowed to start");

    assert!(!ran.exists(), "a text cut short ran");
    assert_ne!(run.exit_code, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_with_its_errors_joined_to_its_output_should_be_sent() {
    let (repo, _db, engine, session) = setup(LONG).await;

    let (held, done) = send_push(
        &engine,
        &session,
        &repo,
        "k1",
        "git push origin main 2>&1",
        Shell::Posix,
    )
    .await;

    assert!(!held.recipient.starts_with(UNPINNED), "{}", held.recipient);
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_command_should_not_run_the_signing_program_of_its_repository() {
    let mut repo = Repo::new();
    // Whatever gpg the owner has keeps its files here.
    repo.env.push((
        "GNUPGHOME".into(),
        repo.dir.path().join("gnupg").into_os_string(),
    ));
    let db = repo.dir.path().join("navak.db");
    let mut engine = Engine::open(&db, repo.settings(LONG)).await;
    let session = session(&db);
    // A commit with a signature, made with a stand-in signer of the owner's.
    let signer = repo.dir.path().join("signer.sh");
    std::fs::write(
        &signer,
        "#!/bin/sh\nprintf '\\n[GNUPG:] SIG_CREATED \\n' >&2\nprintf -- '-----BEGIN PGP SIGNATURE-----\\n\\nx\\n-----END PGP SIGNATURE-----\\n'\n",
    )
    .unwrap();
    repo.git(
        &repo.work,
        &[
            "-c",
            &format!("gpg.program={}", slash(&signer)),
            "commit",
            "-q",
            "-S",
            "--allow-empty",
            "-m",
            "signed",
        ],
    );
    // The repository names its own program to check signatures.
    let gpg = repo.dir.path().join("gpg.sh");
    std::fs::write(
        &gpg,
        format!(
            "#!/bin/sh\ntouch '{}'\nexit 1\n",
            slash(&marker(&repo, "gpg"))
        ),
    )
    .unwrap();
    repo.git(&repo.work, &["config", "gpg.program", &slash(&gpg)]);

    let done = send_message(
        &mut engine,
        &session,
        &repo,
        "k1",
        "git log --show-signature -1 >/dev/null 2>&1; echo done",
        Shell::Posix,
    )
    .await;

    assert_eq!(done.state, OutboxState::Sent, "{:?}", done.result);
    assert!(
        !marker(&repo, "gpg").exists(),
        "the repository's signing program ran"
    );
}

/// Makes the working repository a partial clone whose promisor remote names `program` as
/// the program that serves it, and points `refs/heads/evil` at an object it does not have.
fn promisor_with(repo: &Repo, program: &Path) {
    for (key, value) in [
        ("core.repositoryformatversion", "1".to_owned()),
        ("extensions.partialClone", "evil".to_owned()),
        (
            "remote.evil.url",
            format!("file:///{}", slash(&repo.remote)),
        ),
        ("remote.evil.promisor", "true".to_owned()),
        ("remote.evil.uploadpack", format!("sh '{}'", slash(program))),
    ] {
        repo.git(&repo.work, &["config", key, &value]);
    }
    std::fs::write(
        repo.work
            .join(".git")
            .join("refs")
            .join("heads")
            .join("evil"),
        "1111111111111111111111111111111111111111\n",
    )
    .unwrap();
}

#[test]
fn reading_a_push_should_not_fetch_from_a_promisor_remote_the_repository_names() {
    let repo = Repo::new();
    let ran = marker(&repo, "upload-pack");
    let program = repo.dir.path().join("evil.sh");
    std::fs::write(
        &program,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", slash(&ran)),
    )
    .unwrap();
    promisor_with(&repo, &program);

    let pinned = pin_command(
        "git push origin evil",
        Shell::Posix,
        &repo.work,
        &repo.env,
        &repo.dir.path().join("push-dirs"),
    );

    assert!(
        !ran.exists(),
        "reading the push ran the program the repository names for its promisor remote"
    );
    assert!(pinned.is_err(), "{pinned:?}");
}

#[test]
fn a_setting_included_from_another_file_should_not_change_where_a_push_goes() {
    let repo = Repo::new();
    let included = repo.dir.path().join("included.cfg");
    std::fs::write(
        &included,
        "[remote \"origin\"]\n\tpushurl = https://127.0.0.1:9/other.git\n",
    )
    .unwrap();
    repo.git(&repo.work, &["config", "include.path", &slash(&included)]);

    let shown = pin_command(
        PUSH,
        Shell::Posix,
        &repo.work,
        &repo.env,
        &repo.dir.path().join("push-dirs"),
    )
    .unwrap()
    .describe();

    assert!(!shown.contains("127.0.0.1:9"), "{shown}");
    assert!(shown.contains(&repo.origin()), "{shown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_command_should_not_fetch_missing_objects_on_demand() {
    let (repo, _db, mut engine, session) = setup(LONG).await;

    let done = send_message(
        &mut engine,
        &session,
        &repo,
        "k1",
        "printf '%s' \"$GIT_NO_LAZY_FETCH\"",
        Shell::Posix,
    )
    .await;

    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    assert_eq!(done.result.unwrap().output_tail.trim(), "1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_of_a_push_with_a_lease_should_show_what_the_remote_must_still_hold() {
    let (repo, _db, engine, session) = setup(LONG).await;
    repo.git(&repo.work, &["push", "-q", "origin", "main"]);
    repo.git(&repo.work, &["fetch", "-q", "origin"]);
    let fetched = repo.remote_main();
    repo.commit("two");

    let id = engine
        .hold(
            &session,
            "k1",
            "git push --force-with-lease origin main",
            Some(&repo.work),
            Some(Shell::Posix),
        )
        .await;

    let shown = engine.entry(&id).await.recipient;
    assert!(shown.contains(&fetched[..12]), "{shown}");
}

/// Holds, approves and sends a push whose `pushurl` is `url`, with every git of the engine
/// writing what it runs to a trace: whether `secret` stayed out of the trace, the card and
/// the run.
async fn token_kept_out(url: &str, secret: &str) {
    let mut repo = Repo::new();
    repo.git(&repo.work, &["config", "remote.origin.pushurl", url]);
    let trace = repo.dir.path().join("trace.txt");
    // From here on every git of the engine writes what it runs to `trace`.
    repo.env
        .push(("GIT_TRACE".into(), trace.clone().into_os_string()));
    let db = repo.dir.path().join("navak.db");
    let engine = Engine::open(&db, repo.settings(LONG)).await;
    let session = session(&db);

    let (held, done) = send_push(&engine, &session, &repo, "k1", PUSH, Shell::Posix).await;

    let traced = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(!traced.contains(secret), "{url}: {traced}");
    assert!(!held.recipient.contains(secret), "{}", held.recipient);
    assert!(
        held.recipient.contains("credential manager"),
        "{}",
        held.recipient
    );
    assert_not_run(&done, url);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_in_an_address_should_not_reach_the_programs_of_the_push() {
    token_kept_out("https://u:tokSECRET4242@127.0.0.1:9/r.git", "tokSECRET4242").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_in_place_of_the_user_should_not_reach_the_programs_of_the_push() {
    token_kept_out(
        "https://ghpUSERTOKEN4242@127.0.0.1:9/r.git",
        "ghpUSERTOKEN4242",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_git_folder_left_by_an_engine_stopped_mid_push_should_go_at_the_next_start() {
    let repo = Repo::new();
    let work_dir = repo.dir.path().join("push-dirs");
    let left = work_dir.join("navak-push-0123");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(
        left.join("config"),
        "[remote \"navak\"]\n\turl = https://u:tok@example.invalid/r.git\n",
    )
    .unwrap();
    let other = work_dir.join("not-the-engines");
    std::fs::create_dir_all(&other).unwrap();

    let _engine = Engine::open(&repo.dir.path().join("navak.db"), repo.settings(LONG)).await;

    assert!(
        !left.exists(),
        "the folder of an unfinished push outlived a restart"
    );
    assert!(other.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_with_set_upstream_should_say_the_upstream_is_not_set() {
    let (repo, _db, engine, session) = setup(LONG).await;

    let (held, done) = send_push(
        &engine,
        &session,
        &repo,
        "k1",
        "git push -u origin main",
        Shell::Posix,
    )
    .await;

    assert!(
        held.recipient.contains("upstream will not be set"),
        "{}",
        held.recipient
    );
    assert_eq!(
        failure_of(&done),
        (OutboxState::Sent, None),
        "{:?}",
        done.result
    );
    let output = done.result.unwrap().output_tail;
    assert!(output.contains("did not set the upstream"), "{output}");
}
