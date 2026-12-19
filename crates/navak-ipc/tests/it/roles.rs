//! The roles of pipe clients on a real server, with real processes on the other end: a program
//! of the install folder outside every agent job is the owner; the same program inside a
//! listed agent job, or any program from another folder, is an agent and is refused the
//! person's decisions and reads beyond its own session.

#![cfg(windows)]
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use navak_ipc::roles::{FORBIDDEN_CODE, JobRoles};
use navak_ipc::{
    Call, ConnectionContext, ErrorCode, EventBus, Handler, PROTOCOL_VERSION, Reply, RpcError,
    Server, ServerConfig,
};
use navak_win::pipe_peer::{InstallDirs, new_agent_job};
use serde_json::{Value, json};
use tokio::sync::Notify;

/// Code of the answer every call that reaches the handler gets.
const HANDLED: &str = "handled";

/// Answers every call with an error that names it, so a test sees which calls got through.
struct Echo;

impl Handler for Echo {
    fn handle(
        &self,
        call: Call,
        _ctx: ConnectionContext,
    ) -> impl Future<Output = Result<Reply, RpcError>> + Send {
        let method = call.method().to_owned();
        async move { Err(RpcError::new(ErrorCode::Other(HANDLED.to_owned()), method)) }
    }
}

/// Kills and reaps the child when dropped, whatever the test outcome.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The built `pipe_caller` example; walks up from the test binary to the profile folder.
fn caller_exe() -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join("examples").join("pipe_caller.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("examples/pipe_caller.exe not found above {}", exe.display()))
}

/// The folder standing for the install folder: the build profile, which holds the example
/// and this test.
fn profile_dir() -> PathBuf {
    caller_exe()
        .parent()
        .and_then(Path::parent)
        .expect("profile folder")
        .to_path_buf()
}

fn unique_pipe(test: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\navak-ipc-roles-{test}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A server with the engine's resolver, trusting `install`.
struct Harness {
    pipe: String,
    bus: EventBus,
    stop: Arc<Notify>,
    server: tokio::task::JoinHandle<Result<(), navak_ipc::ServeError>>,
}

impl Harness {
    fn start(test: &str, install: InstallDirs) -> Self {
        let pipe = unique_pipe(test);
        let mut config = ServerConfig::new("9.9.9");
        config.pipe_name.clone_from(&pipe);
        config.roles = Some(Arc::new(JobRoles::new(install)));
        let bus = EventBus::new();
        let server = Server::bind(config, bus.clone()).unwrap();
        let stop = Arc::new(Notify::new());
        let signal = Arc::clone(&stop);
        let server = tokio::spawn(server.serve(Arc::new(Echo), async move {
            signal.notified().await;
        }));
        Self {
            pipe,
            bus,
            stop,
            server,
        }
    }

    async fn stop(self) {
        self.stop.notify_one();
        let _ = tokio::time::timeout(Duration::from_secs(10), self.server).await;
    }
}

/// One running `pipe_caller`.
struct Caller {
    child: ChildGuard,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Caller {
    /// Starts `exe` waiting for orders; `suspended` keeps it from running any code yet.
    fn start(exe: &Path, pipe: &str, suspended: bool) -> Self {
        use navak_win::spawn::NoWindow as _;

        let mut command = navak_win::spawn::command(exe);
        if suspended {
            command.no_window_with(navak_win::CREATE_SUSPENDED);
        }
        let mut child = command
            .arg(pipe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start pipe_caller");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child: ChildGuard(child),
            stdin,
            stdout,
        }
    }

    fn order(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").expect("write order");
        self.stdin.flush().expect("flush order");
    }

    fn send(&mut self, request: &Value) {
        self.order(&request.to_string());
    }

    /// The next answer the caller printed, read on a blocking thread.
    async fn answer(&mut self) -> Value {
        let mut line = String::new();
        let read = tokio::task::block_in_place(|| self.stdout.read_line(&mut line));
        assert!(
            matches!(read, Ok(n) if n > 0),
            "pipe_caller printed nothing: {read:?}"
        );
        serde_json::from_str(&line).expect("an answer of the server")
    }

    /// Sends `request` and returns the answer's error code, or `"ok"` for a result.
    async fn code_of(&mut self, request: &Value) -> String {
        self.send(request);
        let answer = self.answer().await;
        assert_eq!(answer["id"], request["id"], "{answer}");
        answer["error"]["code"]
            .as_str()
            .map_or_else(|| "ok".to_owned(), str::to_owned)
    }

    fn hello() -> Value {
        json!({"id": 1, "method": "hello", "params": {
            "protocol_version": PROTOCOL_VERSION,
            "client_name": "roles-test", "client_version": "0"}})
    }

    /// Connects and says hello; the server's welcome must come back.
    async fn greet(&mut self) {
        self.order("connect");
        assert_eq!(self.code_of(&Self::hello()).await, "ok");
    }
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"id": id, "method": method, "params": params})
}

/// The person's decisions, with parameters the protocol accepts.
fn decisions() -> Vec<Value> {
    vec![
        request(
            10,
            "outbox.decide",
            json!({"id": "o1", "decision": "approve", "operation_id": "op-1"}),
        ),
        request(
            11,
            "requests.answer",
            json!({"request_id": "r1", "decision": "allow_once"}),
        ),
        request(12, "rules.save", json!({"rules": []})),
        request(13, "sessions.send", json!({"id": "s-own", "text": "hi"})),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pairing_owner_operations_require_the_installed_desktop_outside_agent_jobs() {
    let install = tempfile::tempdir().unwrap();
    let desktop_exe = install.path().join("navak-app.exe");
    let cli_exe = install.path().join("navak.exe");
    for exe in [&desktop_exe, &cli_exe] {
        std::fs::copy(caller_exe(), exe).unwrap();
    }
    let harness = Harness::start(
        "desktop-pairing",
        InstallDirs::new([install.path().to_owned()]),
    );
    let mut desktop = Caller::start(&desktop_exe, &harness.pipe, false);
    let mut console = Caller::start(&cli_exe, &harness.pipe, false);
    let job = new_agent_job(Some("s-pairing")).unwrap();
    let mut agent = Caller::start(&desktop_exe, &harness.pipe, true);
    job.assign(&agent.child.0).unwrap();
    navak_win::resume_process(agent.child.0.id()).unwrap();
    for caller in [&mut desktop, &mut console, &mut agent] {
        caller.greet().await;
    }
    for call in [
        request(2, "pairing.offer", json!({"origin":"https://box.test"})),
        json!({"id":3, "method":"pairing.list"}),
        request(
            4,
            "pairing.confirm",
            json!({"id":"fixture","key_fingerprint":"printed","check_code":"09","scopes":["read"]}),
        ),
        request(5, "pairing.refuse", json!({"id":"fixture"})),
    ] {
        assert_eq!(desktop.code_of(&call).await, HANDLED);
        assert_eq!(console.code_of(&call).await, FORBIDDEN_CODE);
        assert_eq!(agent.code_of(&call).await, FORBIDDEN_CODE);
    }
    drop((desktop, console, agent));
    harness.stop().await;
}

fn transcript_of(id: u64, session: &str) -> Value {
    request(id, "sessions.transcript", json!({"id": session}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_of_the_install_folder_outside_every_job_should_be_the_owner() {
    let harness = Harness::start("owner", InstallDirs::new([profile_dir()]));
    let mut caller = Caller::start(&caller_exe(), &harness.pipe, false);
    caller.greet().await;

    // Each reaches the handler, or at least the reading of its parameters.
    for call in decisions() {
        let code = caller.code_of(&call).await;
        assert_ne!(code, FORBIDDEN_CODE, "{call}");
    }
    assert_eq!(caller.code_of(&decisions()[0]).await, HANDLED);
    assert_eq!(caller.code_of(&transcript_of(20, "s-other")).await, HANDLED);
    assert_eq!(harness.bus.clients_by_minor(0), (1, 0));

    drop(caller);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_program_in_a_listed_session_job_should_be_an_agent_of_that_session() {
    let harness = Harness::start("session-agent", InstallDirs::new([profile_dir()]));
    let job = new_agent_job(Some("s-own")).expect("agent job");
    let mut caller = Caller::start(&caller_exe(), &harness.pipe, false);
    job.assign(&caller.child.0).expect("assign caller");
    caller.greet().await;

    for call in decisions() {
        assert_eq!(caller.code_of(&call).await, FORBIDDEN_CODE, "{call}");
    }
    assert_eq!(
        caller.code_of(&transcript_of(20, "s-other")).await,
        FORBIDDEN_CODE
    );
    assert_eq!(
        caller
            .code_of(&request(21, "events.subscribe", json!({})))
            .await,
        FORBIDDEN_CODE,
        "a subscription to every session"
    );
    assert_eq!(caller.code_of(&transcript_of(22, "s-own")).await, HANDLED);
    assert_eq!(
        caller
            .code_of(&request(
                23,
                "events.subscribe",
                json!({"session_id": "s-own"})
            ))
            .await,
        "ok"
    );
    assert_eq!(
        caller
            .code_of(&request(24, "engine.status", json!(null)))
            .await,
        HANDLED
    );
    // Neither a client that could answer a request nor an old one.
    assert_eq!(harness.bus.clients_by_minor(0), (0, 0));

    drop(caller);
    drop(job);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_from_another_folder_should_be_an_agent_outside_every_job() {
    let harness = Harness::start("foreign", InstallDirs::new([profile_dir()]));
    let elsewhere = tempfile::tempdir().expect("temp dir");
    let copy = elsewhere.path().join("navak.exe");
    std::fs::copy(caller_exe(), &copy).expect("copy pipe_caller");
    let mut caller = Caller::start(&copy, &harness.pipe, false);
    caller.greet().await;

    for call in decisions() {
        assert_eq!(caller.code_of(&call).await, FORBIDDEN_CODE, "{call}");
    }
    // No session is its own.
    assert_eq!(
        caller.code_of(&transcript_of(20, "s-own")).await,
        FORBIDDEN_CODE
    );
    assert_eq!(
        caller
            .code_of(&request(21, "agents.list", json!(null)))
            .await,
        HANDLED
    );
    assert_eq!(harness.bus.clients_by_minor(0), (0, 0));

    drop(caller);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_listed_before_it_resumes_should_be_an_agent_from_its_first_line() {
    let harness = Harness::start("suspended", InstallDirs::new([profile_dir()]));
    let job = new_agent_job(Some("s-early")).expect("agent job");
    let mut caller = Caller::start(&caller_exe(), &harness.pipe, true);
    job.assign(&caller.child.0).expect("assign caller");
    // Everything it will do is queued before it runs a single instruction.
    caller.order("connect");
    caller.send(&Caller::hello());
    caller.send(&decisions()[2]);
    navak_win::resume_process(caller.child.0.id()).expect("resume");

    assert!(caller.answer().await["error"].is_null(), "welcome");
    let first = caller.answer().await;
    assert_eq!(first["id"], 12);
    assert_eq!(first["error"]["code"], FORBIDDEN_CODE, "{first}");

    drop(caller);
    drop(job);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_method_should_get_the_same_answer_for_every_role() {
    let harness = Harness::start("unknown", InstallDirs::new([profile_dir()]));
    let job = new_agent_job(Some("s-own")).expect("agent job");
    let mut owner = Caller::start(&caller_exe(), &harness.pipe, false);
    let mut agent = Caller::start(&caller_exe(), &harness.pipe, false);
    job.assign(&agent.child.0).expect("assign caller");
    owner.greet().await;
    agent.greet().await;

    let unknown = request(30, "no.such_method", json!({}));
    let by_owner = owner.code_of(&unknown).await;
    let by_agent = agent.code_of(&unknown).await;

    assert_eq!(by_owner, "unknown_method");
    assert_eq!(by_agent, by_owner);

    drop((owner, agent, job));
    harness.stop().await;
}

/// Installing and switching skills, writing and reading notes, with parameters the protocol
/// accepts.
fn skills_and_notes() -> Vec<Value> {
    vec![
        request(
            40,
            "skills.install",
            json!({"preview_id": "p1", "hash": "h1", "agent": "claude", "scope": "user",
                "accept_risks": true}),
        ),
        request(
            41,
            "skills.set_state",
            json!({"agent": "claude", "name": "pdf", "state": "on"}),
        ),
        request(
            42,
            "notes.capture",
            json!({"text": "remember", "session_id": "s-own"}),
        ),
        request(43, "notes.list", json!({})),
        request(44, "notes.read", json!({"path": "inbox/a.md"})),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_and_notes_should_reach_the_handler_for_the_owner_alone() {
    let harness = Harness::start("skills-notes", InstallDirs::new([profile_dir()]));
    let job = new_agent_job(Some("s-own")).expect("agent job");
    let elsewhere = tempfile::tempdir().expect("temp dir");
    let copy = elsewhere.path().join("navak.exe");
    std::fs::copy(caller_exe(), &copy).expect("copy pipe_caller");
    let mut owner = Caller::start(&caller_exe(), &harness.pipe, false);
    let mut agent = Caller::start(&caller_exe(), &harness.pipe, false);
    job.assign(&agent.child.0).expect("assign caller");
    let mut foreign = Caller::start(&copy, &harness.pipe, false);
    owner.greet().await;
    agent.greet().await;
    foreign.greet().await;

    for call in skills_and_notes() {
        assert_eq!(owner.code_of(&call).await, HANDLED, "{call}");
        assert_eq!(agent.code_of(&call).await, FORBIDDEN_CODE, "{call}");
        assert_eq!(foreign.code_of(&call).await, FORBIDDEN_CODE, "{call}");
    }

    drop((owner, agent, foreign, job));
    harness.stop().await;
}

/// The MCP methods of protocol 1.37, which change which programs the engine starts.
fn mcp_edits() -> Vec<Value> {
    let spec = json!({"name": "docs", "transport": {"type": "stdio", "command": "docs-mcp"}});
    vec![
        json!({"id": 50, "method": "mcp.config"}),
        request(51, "mcp.server.add", json!({"spec": spec})),
        request(
            52,
            "mcp.server.update",
            json!({"spec": spec, "keep_rules": true}),
        ),
        request(53, "mcp.server.remove", json!({"server": "docs"})),
        request(
            54,
            "mcp.profile.set",
            json!({"profile": {"name": "web", "servers": ["docs"]}}),
        ),
        request(55, "mcp.profile.remove", json!({"name": "web"})),
        request(
            56,
            "mcp.session.profile",
            json!({"session_id": "s-own", "profile": "web"}),
        ),
        json!({"id": 57, "method": "mcp.sessions"}),
        request(58, "mcp.reload", json!({"confirm": true})),
        // Importing programs and credentials is an owner operation.
        request(
            59,
            "mcp.import",
            json!({"dry_run": false, "claude_code": true}),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_configuration_changes_should_reach_the_handler_for_the_owner_alone() {
    let harness = Harness::start("mcp-edits", InstallDirs::new([profile_dir()]));
    let job = new_agent_job(Some("s-own")).expect("agent job");
    let elsewhere = tempfile::tempdir().expect("temp dir");
    let copy = elsewhere.path().join("navak.exe");
    std::fs::copy(caller_exe(), &copy).expect("copy pipe_caller");
    let mut owner = Caller::start(&caller_exe(), &harness.pipe, false);
    let mut agent = Caller::start(&caller_exe(), &harness.pipe, false);
    job.assign(&agent.child.0).expect("assign caller");
    let mut foreign = Caller::start(&copy, &harness.pipe, false);
    owner.greet().await;
    agent.greet().await;
    foreign.greet().await;

    for call in mcp_edits() {
        assert_eq!(owner.code_of(&call).await, HANDLED, "{call}");
        assert_eq!(agent.code_of(&call).await, FORBIDDEN_CODE, "{call}");
        assert_eq!(foreign.code_of(&call).await, FORBIDDEN_CODE, "{call}");
    }

    drop((owner, agent, foreign, job));
    harness.stop().await;
}
