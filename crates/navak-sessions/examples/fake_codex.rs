//! A stand-in for `codex app-server`, for the session manager's offline tests.
//!
//! It speaks the part of the protocol Navak uses, in the shapes recorded
//! from Codex 0.173.0 (`crates/navak-agents/tests/fixtures/codex/`): the
//! handshake, `windowsSandbox/readiness`, `thread/start`, `thread/resume`,
//! `turn/start`, `turn/interrupt`, `thread/items/list`, `thread/delete`,
//! `model/list` and `mcpServerStatus/list`. Threads are kept as files in `<exe>.threads/`, so a thread
//! started by one process can be resumed by the next, as with a saved
//! rollout. Words in a message change the turn:
//!
//! - `recall` — answer with the text of the thread's previous user message;
//! - `ask` — run a command that needs approval: ask
//!   (`item/commandExecution/requestApproval`), wait for the answer and act
//!   on it the way 0.173.0 did (`accept` runs it, `decline` declines it and
//!   the turn goes on, `cancel` ends the turn `interrupted`); a `turn/steer`
//!   that comes while it waits is logged as `steer while asking`;
//! - `withdraw` — ask, then withdraw the request (`serverRequest/resolved`
//!   with no answer) and end the turn;
//! - `sleep:N` — take N seconds (fractions allowed); `turn/interrupt`
//!   meanwhile ends the turn `interrupted`, and `turn/steer` naming the turn
//!   takes the steered text in (a `userMessage` item) and ends the wait: the
//!   answer is `echo: <text> | steered: <steered text>`;
//! - `stale-steer` — refuse `turn/steer` as naming another turn, the way
//!   0.173.0 does, and go on;
//! - `end-on-steer` — when `turn/steer` comes, end the turn first, then
//!   refuse it (`no active turn to steer`), as when the turn ended just
//!   before the steer arrived;
//! - `late-steer` — when `turn/steer` comes, take it, but end the turn
//!   before answering, as when Codex reports the end of the turn that took
//!   the message before its answer to the steer;
//! - `flood-steer` — when `turn/steer` comes, write [`FLOOD`] answer deltas
//!   (`f0 `, `f1 `, …, one item completed after them) before anything else
//!   of the steer, more than the pipes and channels between Codex and the
//!   session hold; combines with `late-steer`;
//! - `flood-approval` — as `flood-steer`, then ask to run a command before
//!   answering the steer, and wait for the decision after it;
//! - `flood-interrupt` — when `turn/interrupt` naming the turn comes, write
//!   the same flood before answering it;
//! - `crash` — exit in the middle of the turn;
//! - `early-crash` — exit after answering `turn/start`, before `turn/started`;
//! - `announce-other` — announce another thread (`thread/started`) before
//!   answering;
//! - `exec: <command>` (the rest of the text) — run a shell command the way 0.173.0
//!   decides it: first the `PreToolUse` hook given with `-c hooks.PreToolUse=…`, only
//!   when `-c hooks.state=…` trusts it (run by PowerShell, as 0.173.0 does, with the call
//!   as JSON on stdin; `deny` or exit code 2 blocks, a failure blocks with
//!   `onFailure="block"`), then the thread's approval policy: `never` runs it, anything
//!   else would ask. A command that runs is only logged (`executed <command>`) and
//!   answered `executed: <command>`; a blocked one `hook-blocked: <reason>`; an
//!   untrusted hook is skipped (`hook untrusted`). `hooks/list` lists the `-c` hook as
//!   `sessionFlags` with the hash `sha256:fake`, or nothing with `<exe>.no-hooks`.
//!
//! A message that starts with `Review step: <step>` (a review of a diff) is answered
//! from the file `<exe>.review-<step>` when there is one: its lines are the final
//! message, except lines `!sleep N` (wait as `sleep:N` does), `!crash` (exit) and
//! `!ask` (ask to run a command first, as `ask` does). Such a turn logs
//! `review <step> schema=<whether turn/start carried an outputSchema object>`.
//!
//! A file `<exe>.sandbox` next to the executable holds the readiness status
//! to report (`ready` without it); `<exe>.resume-as` names the thread
//! `thread/resume` answers with instead of the one asked for; `<exe>.mcp`
//! names, one per line, the MCP servers of "the user's configuration" that
//! `mcpServerStatus/list` reports beside those given with
//! `-c mcp_servers.<name>=…`; with `<exe>.mcp-late` an `mcpServerStatus/list`
//! sent before the first `turn/start` is read only after it, so it lands
//! inside the turn. Read-only requests (`mcpServerStatus/list`, `model/list`,
//! `config/read`, `thread/items/list`) are answered at once also while a
//! turn runs or waits for an approval, as Codex does. Each start logs `token-env <length>` (or
//! `token-env none`) for `NAVAK_MCP_TOKEN`, never its value. `config/read`
//! answers with two layers: the `-c` servers as `sessionFlags`, and
//! `<exe>.layers` (JSON, `{}` without it) as the `user` layer.
//! `<exe>.policy` (JSON) replaces the effective sandbox the thread reports. While a turn
//! waits (`sleep:N`) it writes `tick` to the log every 50 ms, also after
//! stdin closed, like a command that runs until the process is killed. Every start (with its arguments) and every
//! request method is appended to `<exe>.log`, and for every input of
//! `turn/start` and `turn/steer` a line `input <kinds>` and, per picture,
//! `image <path> exists=<bool> bytes=<n>`. Tests copy the executable under
//! a unique name per test, so logs and threads never mix.

#[path = "fake_codex/responses.rs"]
mod responses;
#[path = "fake_codex/rollout.rs"]
mod rollout;

use std::collections::VecDeque;
use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("fake_codex.exe"))
}

fn beside(suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}.{suffix}", exe().display()))
}

fn log(line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(beside("log"))
    {
        let _ = writeln!(file, "{line}");
    }
}

/// `CODEX_HOME`'s `config.toml`; `None` without `CODEX_HOME`, so a test never reaches
/// the user's own file.
fn user_config() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME").map(|home| PathBuf::from(home).join("config.toml"))
}

/// A version of the file's content, as Codex gives one per layer.
fn file_version(file: &std::path::Path) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::fs::read(file).unwrap_or_default().hash(&mut hasher);
    format!("v{:x}", hasher.finish())
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn new_id(prefix: &str) -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{prefix}{:x}-{n}-{}", now_ms(), std::process::id())
}

fn send(value: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn notify(method: &str, params: Value) {
    send(&json!({ "method": method, "params": params, "emittedAtMs": now_ms() }));
}

fn thread_file(id: &str) -> PathBuf {
    beside("threads").join(format!("{id}.jsonl"))
}

/// Items of a saved thread, oldest first: `{turnId, item}` per line.
fn saved_items(id: &str) -> Option<Vec<Value>> {
    let text = std::fs::read_to_string(thread_file(id)).ok()?;
    Some(
        text.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect(),
    )
}

fn save_item(thread: &str, turn: &str, item: &Value) {
    if rollout::message(thread, item).is_err() {
        log("could not append the fixture rollout");
        std::process::exit(2);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(thread_file(thread))
    {
        let _ = writeln!(
            file,
            "{}",
            json!({ "turnId": turn, "item": item, "startedAtMs": now_ms(), "completedAtMs": now_ms() })
        );
    }
}

/// How many answer deltas `flood-steer` writes before answering the steer.
const FLOOD: usize = 4000;

/// The command `ask` asks to run.
const ASKED_COMMAND: &str = "echo hi";

// The phone fixtures supply a temporary project path. Commands are fixed test
// text. The fake only records the decision and emits a synthetic completion.
fn asked_fixture() -> (String, String, Value) {
    let Ok(cwd) = std::fs::read_to_string(beside("phone-project")) else {
        return (ASKED_COMMAND.into(), r"C:\w".into(), json!([]));
    };
    if beside("phone-outside").is_file() {
        let command = r#"Get-ChildItem -LiteralPath "../outside""#;
        return (
            command.into(),
            cwd,
            json!([{"type":"listFiles","command":command,"path":"../outside"}]),
        );
    }
    let shell = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default())
        .join(r"PowerShell\7\pwsh.exe");
    let recorded = shell.display().to_string().replace('\\', r"\\");
    if beside("phone-multiline").is_file() {
        let body = "git status --short\nGet-Location";
        let command = format!("\"{recorded}\" -Command '{body}'");
        return (command, cwd, json!([{"type":"unknown","command":body}]));
    }
    let body = r#"Get-ChildItem -LiteralPath "folder with spaces""#;
    let command = format!("\"{recorded}\" -Command '{body}'");
    (
        command,
        cwd,
        json!([{"type":"listFiles","command":body,"path":"folder with spaces"}]),
    )
}

/// The key and hash `hooks/list` gives the `-c` hook.
const HOOK_KEY: &str = "C:\\<session-flags>\\config.toml:pre_tool_use:0:0";
const HOOK_HASH: &str = "sha256:fake";

/// The first TOML basic string after `key=` in `text`.
fn toml_string_after(text: &str, key: &str) -> Option<String> {
    let start = text.find(&format!("{key}=\""))? + key.len() + 2;
    let mut out = String::new();
    let mut chars = text[start..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

struct Server {
    /// Servers named with `-c mcp_servers.<name>=…`.
    mcp_given: Vec<String>,
    /// The command line of the `-c` `PreToolUse` hook, and whether it blocks on failure.
    hook: Option<(String, bool)>,
    /// `-c hooks.state=…` trusts the hook.
    hook_trusted: bool,
    /// The thread's `approvalPolicy`.
    approval: String,
    lines: mpsc::Receiver<String>,
    /// Lines read while a turn waited for something else.
    held: VecDeque<String>,
    thread: Option<String>,
    model: String,
    next_request: i64,
    total_tokens: u64,
}

#[cfg(target_os = "linux")]
fn spawn_fixture_child() -> std::io::Result<()> {
    // This descendant deliberately inherits the streams and outlives the
    // leader. The lifecycle test runs with an init that reaps orphans.
    #[allow(clippy::zombie_processes)]
    let mut child = navak_win::spawn::command(exe())
        .arg("--fixture-sleeper")
        .spawn()?;
    if let Err(err) = std::fs::write(beside("child-pid"), child.id().to_string()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err);
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(target_os = "linux")]
    {
        if args.as_slice() == ["--fixture-sleeper"] {
            std::thread::sleep(Duration::from_secs(120));
            return;
        }
        if beside("spawn-child").is_file()
            && let Err(err) = spawn_fixture_child()
        {
            eprintln!("could not start fixture descendant: {err}");
            std::process::exit(1);
        }
    }
    if args.ends_with(&["login".to_owned(), "status".to_owned()]) {
        let signed_in = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .is_some_and(|dir| dir.join("signed-in.fake").is_file());
        std::process::exit(if signed_in { 0 } else { 1 });
    }
    let cwd = std::env::current_dir()
        .map(|dir| dir.display().to_string())
        .unwrap_or_default();
    log(&format!("start {} cwd={cwd}", args.join(" ")));
    if let Ok(expected) = std::fs::read_to_string(beside("expected-home")) {
        if std::env::var_os("CODEX_HOME").map(PathBuf::from) != Some(PathBuf::from(expected)) {
            log("unexpected private home");
            return;
        }
        let relay = std::env::vars_os().any(|(name, _)| {
            name.to_string_lossy()
                .starts_with("NAVAK_PROVIDER_API_KEY_")
        });
        let guard = std::env::var_os("NAVAK_HOOK_TOKEN").is_some();
        log(&format!("private profile: relay={relay} guard={guard}"));
    }
    match std::env::var("NAVAK_MCP_TOKEN") {
        Ok(token) => log(&format!("token-env {}", token.len())),
        Err(_) => log("token-env none"),
    }
    let mcp_given: Vec<String> = args
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .filter_map(|pair| pair[1].strip_prefix("mcp_servers."))
        .filter_map(|rest| rest.split_once('=').map(|(name, _)| name.to_owned()))
        .collect();
    let overrides: Vec<&String> = args
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| &pair[1])
        .collect();
    let hook = overrides
        .iter()
        .find_map(|value| value.strip_prefix("hooks.PreToolUse="))
        .and_then(|value| {
            toml_string_after(value, "command")
                .map(|command| (command, value.contains("onFailure=\"block\"")))
        });
    let hook_trusted = overrides.iter().any(|value| {
        value.starts_with("hooks.state=") && value.contains(HOOK_KEY) && value.contains(HOOK_HASH)
    });
    let _ = std::fs::create_dir_all(beside("threads"));
    let mcp_late = beside("mcp-late").is_file();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // `<exe>.mcp-late`: an `mcpServerStatus/list` that comes before the
        // first `turn/start` is handed on right after it, so it arrives while
        // the turn runs, as on a slow machine.
        let mut late: Option<String> = None;
        let mut turn_seen = false;
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let method = serde_json::from_str::<Value>(&line)
                .ok()
                .and_then(|message| message.get("method")?.as_str().map(str::to_owned));
            if mcp_late && !turn_seen && method.as_deref() == Some("mcpServerStatus/list") {
                late = Some(line);
                continue;
            }
            turn_seen |= method.as_deref() == Some("turn/start");
            if tx.send(line).is_err() {
                break;
            }
            if turn_seen
                && let Some(line) = late.take()
                && tx.send(line).is_err()
            {
                break;
            }
        }
    });
    let mut server = Server {
        mcp_given,
        hook,
        hook_trusted,
        approval: "on-request".to_owned(),
        lines: rx,
        held: VecDeque::new(),
        thread: None,
        model: "fake-model".to_owned(),
        next_request: 0,
        total_tokens: 0,
    };
    while let Some(line) = server.next_line(None) {
        server.handle(&line);
    }
    log("exit");
}

impl Server {
    /// The next line, waiting at most `wait` (forever without it); `None`
    /// once stdin closed or the wait ran out.
    fn next_line(&mut self, wait: Option<Duration>) -> Option<String> {
        if let Some(line) = self.held.pop_front() {
            return Some(line);
        }
        self.fresh_line(wait)
    }

    /// The next line from stdin, past the held ones: a turn that waits must
    /// not take back what it held itself, or it spins on that line and
    /// never sees the answer, steer or interrupt behind it.
    fn fresh_line(&mut self, wait: Option<Duration>) -> Option<String> {
        match wait {
            Some(wait) => self.lines.recv_timeout(wait).ok(),
            None => self.lines.recv().ok(),
        }
    }

    /// Answers `line` at once when it is a request that only reads, as
    /// Codex does while a turn runs; whether it did.
    fn answer_aside(&mut self, line: &str) -> bool {
        let method = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|message| message.get("method")?.as_str().map(str::to_owned));
        let aside = matches!(
            method.as_deref(),
            Some("mcpServerStatus/list" | "model/list" | "config/read" | "thread/items/list")
        );
        if aside {
            self.handle(line);
        }
        aside
    }

    fn handle(&mut self, line: &str) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return;
        };
        let Some(id) = message.get("id").cloned() else {
            log(&format!("notification {method}"));
            return;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        log(&format!("method {method} {}", summary(&params)));
        let reply = |result: Value| send(&json!({ "id": id, "result": result }));
        let error = |message: String| {
            send(&json!({ "error": { "code": -32600, "message": message }, "id": id }))
        };
        match method {
            "initialize" => reply(json!({
                "userAgent": "navak/0.173.0 (Windows 10.0.19045; x86_64) fake",
                "codexHome": "C:\\Users\\user\\.codex",
                "platformFamily": "windows",
                "platformOs": "windows",
            })),
            "hooks/list" => {
                let cwd = params
                    .pointer("/cwds/0")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // `<exe>.no-hooks`: a Codex that does not run hooks given with `-c`.
                let listed = if beside("no-hooks").is_file() {
                    None
                } else {
                    self.hook.as_ref()
                };
                let hooks: Vec<Value> = listed
                    .iter()
                    .map(|(command, _)| {
                        json!({ "key": HOOK_KEY, "eventName": "preToolUse", "handlerType": "command",
                            "command": command, "matcher": "Bash", "source": "sessionFlags",
                            "currentHash": HOOK_HASH,
                            "trustStatus": if self.hook_trusted { "trusted" } else { "untrusted" } })
                    })
                    .collect();
                reply(
                    json!({ "data": [{ "cwd": cwd, "hooks": hooks, "warnings": [], "errors": [] }] }),
                );
            }
            "windowsSandbox/readiness" => {
                let status = std::fs::read_to_string(beside("sandbox"))
                    .map(|text| text.trim().to_owned())
                    .unwrap_or_else(|_| "ready".to_owned());
                reply(json!({ "status": status }));
            }
            "thread/start" => {
                if let Some(policy) = params.get("approvalPolicy").and_then(Value::as_str) {
                    self.approval = policy.to_owned();
                }
                let thread = if beside("local-responses").is_file() {
                    uuid::Uuid::new_v4().to_string()
                } else {
                    new_id("019a0000-")
                };
                if rollout::start(&thread, &params).is_err() {
                    log("could not start the fixture rollout");
                    std::process::exit(2);
                }
                let _ = std::fs::write(thread_file(&thread), "");
                if let Some(model) = params.get("model").and_then(Value::as_str) {
                    self.model = model.to_owned();
                }
                let object = self.thread_object(&thread, &params);
                reply(json!({ "thread": object, "model": self.model,
                    "modelProvider": params.get("modelProvider"),
                    "approvalPolicy": params.get("approvalPolicy"), "sandbox": sandbox_policy(&params) }));
                notify("thread/started", json!({ "thread": object }));
                self.thread = Some(thread);
            }
            "thread/resume" => {
                let thread = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if saved_items(&thread).is_none() {
                    error(format!(
                        "no rollout found for thread id {thread} in C:\\Users\\someone\\secret-sentinel"
                    ));
                    return;
                }
                if let Some(model) = params.get("model").and_then(Value::as_str) {
                    self.model = model.to_owned();
                }
                if let Some(policy) = params.get("approvalPolicy").and_then(Value::as_str) {
                    self.approval = policy.to_owned();
                }
                // `<exe>.resume-as`: answer with another thread, and announce it.
                let thread = std::fs::read_to_string(beside("resume-as"))
                    .map(|other| other.trim().to_owned())
                    .unwrap_or(thread);
                let object = self.thread_object(&thread, &params);
                let provider = std::fs::read_to_string(beside("resume-provider"))
                    .ok()
                    .map(Value::String)
                    .or_else(|| params.get("modelProvider").cloned());
                reply(json!({ "thread": object, "model": self.model,
                    "modelProvider": provider,
                    "approvalPolicy": params.get("approvalPolicy"), "sandbox": sandbox_policy(&params) }));
                self.thread = Some(thread);
            }
            "thread/items/list" => {
                let thread = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(mut items) = saved_items(thread) else {
                    error(format!("no rollout found for thread id {thread}"));
                    return;
                };
                items.reverse();
                let start: usize = params
                    .get("cursor")
                    .and_then(Value::as_str)
                    .and_then(|cursor| cursor.strip_prefix("at"))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(50);
                let end = (start + limit).min(items.len());
                let next = (end < items.len()).then(|| format!("at{end}"));
                let page: Vec<Value> = items.get(start..end).unwrap_or_default().to_vec();
                reply(json!({ "data": page, "nextCursor": next, "backwardsCursor": null }));
            }
            "thread/delete" => {
                let thread = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let _ = std::fs::remove_file(thread_file(thread));
                reply(json!({}));
            }
            "model/list" => reply(json!({ "data": [
                { "id": "fake-model", "model": "fake-model", "displayName": "Fake",
                  "description": "The default", "hidden": false, "isDefault": true,
                  "supportedReasoningEfforts": [
                      { "reasoningEffort": "low", "description": "" },
                      { "reasoningEffort": "high", "description": "" } ],
                  "defaultReasoningEffort": "low" },
                { "id": "fake-hidden", "model": "fake-hidden", "displayName": "Hidden",
                  "hidden": true, "isDefault": false, "supportedReasoningEfforts": [] }
            ], "nextCursor": null })),
            "config/read" if beside("config-write").exists() => match user_config() {
                Some(file) => reply(json!({ "config": {}, "origins": {}, "layers": [
                    { "name": { "type": "user", "file": file.display().to_string(),
                      "profile": null }, "version": file_version(&file), "config": {},
                      "disabledReason": null }
                ] })),
                None => send(&json!({ "id": id, "error": { "code": -32603,
                    "message": "CODEX_HOME is not set" } })),
            },
            "config/batchWrite" => {
                // Writes only into `CODEX_HOME`, never the user's own folder. With
                // `<exe>.config-race` someone else changes the file first.
                let Some(file) = user_config() else {
                    send(&json!({ "id": id, "error": { "code": -32603,
                        "message": "CODEX_HOME is not set" } }));
                    return;
                };
                if beside("config-race").exists() {
                    let _ = std::fs::remove_file(beside("config-race"));
                    let mut text = std::fs::read_to_string(&file).unwrap_or_default();
                    text.push_str("# changed by someone else\n");
                    let _ = std::fs::write(&file, text);
                }
                let expected = params.get("expectedVersion").and_then(Value::as_str);
                let named = params.get("filePath").and_then(Value::as_str);
                if named.is_some_and(|named| std::path::Path::new(named) != file) {
                    send(&json!({ "id": id, "error": { "code": -32602,
                        "message": "another file" } }));
                } else if expected.is_some_and(|v| v != file_version(&file)) {
                    send(&json!({ "id": id, "error": { "code": -32600,
                        "message": "config version conflict" } }));
                } else {
                    let mut text = std::fs::read_to_string(&file).unwrap_or_default();
                    for edit in params
                        .get("edits")
                        .and_then(Value::as_array)
                        .map_or(&[][..], Vec::as_slice)
                    {
                        let key = edit.get("keyPath").and_then(Value::as_str).unwrap_or("");
                        let value = edit.get("value").cloned().unwrap_or(Value::Null);
                        text.push_str(&format!("{key} = {value}\n"));
                    }
                    let _ = std::fs::write(&file, text);
                    reply(json!({ "status": "ok", "version": file_version(&file),
                        "filePath": file.display().to_string(), "overriddenMetadata": null }));
                }
            }
            "config/read" => {
                // `<exe>.layers`: the `config` of a "user" layer, as JSON.
                let user: Value = std::fs::read_to_string(beside("layers"))
                    .ok()
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_else(|| json!({}));
                let flags: serde_json::Map<String, Value> = self
                    .mcp_given
                    .iter()
                    .map(|name| (name.clone(), json!({ "url": "http://127.0.0.1:1/mcp" })))
                    .collect();
                reply(json!({ "config": {}, "origins": {}, "layers": [
                    { "name": { "type": "sessionFlags" }, "version": "1",
                      "config": { "mcp_servers": flags }, "disabledReason": null },
                    { "name": { "type": "user", "file": "C:/Users/user/.codex/config.toml",
                      "profile": null }, "version": "2", "config": user, "disabledReason": null }
                ] }));
            }
            "mcpServerStatus/list" => {
                let mut names: Vec<String> = std::fs::read_to_string(beside("mcp"))
                    .unwrap_or_default()
                    .lines()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect();
                for name in &self.mcp_given {
                    if !names.contains(name) {
                        names.push(name.clone());
                    }
                }
                let data: Vec<Value> = names
                    .iter()
                    .map(|name| {
                        json!({ "name": name, "runtimeStatus": "connected",
                        "httpOrigin": "http://127.0.0.1:1", "tools": {}, "toolsError": null,
                        "resources": [], "resourceTemplates": [], "authStatus": "bearerToken" })
                    })
                    .collect();
                reply(json!({ "data": data, "nextCursor": null }));
            }
            "turn/start" => self.turn(&id, &params),
            "turn/interrupt" => error("no active turn to interrupt".to_owned()),
            "turn/steer" => {
                log_input(&params);
                error("no active turn to steer".to_owned());
            }
            _ => {
                send(&json!({ "error": { "code": -32601, "message": "unknown method" }, "id": id }))
            }
        }
    }

    fn thread_object(&self, thread: &str, params: &Value) -> Value {
        json!({
            "id": thread,
            "model": self.model,
            "cwd": params.get("cwd"),
            "cliVersion": "0.173.0",
            "ephemeral": params.get("ephemeral").and_then(Value::as_bool).unwrap_or(false),
            "path": null,
        })
    }

    fn turn(&mut self, id: &Value, params: &Value) {
        let Some(thread) = self.thread.clone() else {
            send(&json!({ "error": { "code": -32600, "message": "no thread" }, "id": id }));
            return;
        };
        log_input(params);
        let text = first_text(params);
        if let Some(model) = params.get("model").and_then(Value::as_str) {
            self.model = model.to_owned();
        }
        if text.contains("announce-other") {
            notify(
                "thread/started",
                json!({ "thread": { "id": "019a-other-thread", "model": self.model } }),
            );
        }
        let previous = saved_items(&thread)
            .unwrap_or_default()
            .into_iter()
            .rev()
            .filter_map(|entry| {
                (entry.pointer("/item/type").and_then(Value::as_str) == Some("userMessage"))
                    .then(|| {
                        entry
                            .pointer("/item/content/0/text")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .flatten()
            })
            .next();
        let turn = new_id("019b0000-");
        send(
            &json!({ "id": id, "result": { "turn": { "id": turn, "status": "inProgress", "items": [] } } }),
        );
        if text.contains("early-crash") {
            log("crashing before the turn started");
            std::process::exit(3);
        }
        notify(
            "turn/started",
            json!({ "threadId": thread, "turn": { "id": turn, "status": "inProgress", "items": [] } }),
        );
        let user = json!({ "type": "userMessage", "id": new_id("u-"),
            "content": [{ "type": "text", "text": text, "text_elements": [] }] });
        notify(
            "item/completed",
            json!({ "threadId": thread, "turnId": turn, "item": user }),
        );
        save_item(&thread, &turn, &user);
        if let Some(step) = text
            .strip_prefix("Review step: ")
            .and_then(|rest| rest.split_whitespace().next())
            && let Ok(script) = std::fs::read_to_string(beside(&format!("review-{step}")))
        {
            log(&format!(
                "review {step} schema={}",
                params.get("outputSchema").is_some_and(Value::is_object)
            ));
            self.review_turn(&thread, &turn, &text, &script);
            return;
        }
        if text.contains("crash") {
            log("crashing");
            eprintln!("panic in C:\\Users\\someone\\.codex\\secret-sentinel");
            std::process::exit(3);
        }
        let mut status = "completed";
        let mut steered = None;
        if let Some(seconds) = text
            .split_whitespace()
            .find_map(|word| word.strip_prefix("sleep:"))
            .and_then(|n| n.parse::<f64>().ok())
        {
            match self.wait_unless_interrupted(
                &thread,
                &turn,
                &text,
                Duration::from_secs_f64(seconds),
            ) {
                Wait::Elapsed => {}
                Wait::Interrupted => status = "interrupted",
                Wait::Steered(more) => steered = Some(more),
                Wait::Ended => return,
            }
        }
        let executed = text
            .split_once("exec:")
            .map(|(_, command)| self.exec(&thread, &turn, command.trim()));
        if executed.is_none()
            && status == "completed"
            && (text.contains("ask") || text.contains("withdraw"))
        {
            status = self.ask(&thread, &turn, text.contains("withdraw"));
        }
        if status == "completed" {
            let answer = if let Some(answer) = executed {
                answer
            } else if beside("local-responses").is_file() {
                responses::answer(&self.model, &text)
                    .unwrap_or_else(|| "local Responses fixture failed".to_owned())
            } else if text.contains("recall") {
                format!("recalled: {}", previous.unwrap_or_default())
            } else if let Some(more) = &steered {
                format!("echo: {text} | steered: {more}")
            } else {
                format!("echo: {text}")
            };
            let item_id = new_id("msg_");
            notify(
                "item/agentMessage/delta",
                json!({ "threadId": thread, "turnId": turn, "itemId": item_id, "delta": answer }),
            );
            let message = json!({ "type": "agentMessage", "id": item_id, "text": answer });
            notify(
                "item/completed",
                json!({ "threadId": thread, "turnId": turn, "item": message }),
            );
            save_item(&thread, &turn, &message);
            let last = json!({ "totalTokens": 110, "inputTokens": 100, "cachedInputTokens": 40,
                "cacheWriteInputTokens": 0, "outputTokens": 10, "reasoningOutputTokens": 0 });
            self.total_tokens += 110;
            let total = json!({ "totalTokens": self.total_tokens, "inputTokens": self.total_tokens - 10 * (self.total_tokens / 110),
                "cachedInputTokens": 40 * (self.total_tokens / 110), "cacheWriteInputTokens": 0,
                "outputTokens": 10 * (self.total_tokens / 110), "reasoningOutputTokens": 0 });
            notify(
                "thread/tokenUsage/updated",
                json!({ "threadId": thread, "turnId": turn,
                    "tokenUsage": { "total": total, "last": last, "modelContextWindow": 1000 } }),
            );
            notify(
                "account/rateLimits/updated",
                json!({ "rateLimits": { "limitId": "codex", "primary":
                    { "usedPercent": 25, "windowDurationMins": 300, "resetsAt": 1_900_000_000 },
                    "secondary": null, "rateLimitReachedType": null } }),
            );
        }
        notify(
            "turn/completed",
            json!({ "threadId": thread, "turn": { "id": turn, "status": status, "error": null,
                "durationMs": 5, "items": [] } }),
        );
    }

    /// A turn of a review answered from `script` (see the module's documentation).
    fn review_turn(&mut self, thread: &str, turn: &str, text: &str, script: &str) {
        let mut answer = String::new();
        for line in script.lines() {
            let Some(directive) = line.strip_prefix('!') else {
                answer.push_str(line);
                answer.push('\n');
                continue;
            };
            let mut words = directive.split_whitespace();
            match words.next() {
                Some("crash") => {
                    log("crashing");
                    std::process::exit(3);
                }
                Some("sleep") => {
                    let seconds: f64 = words.next().and_then(|n| n.parse().ok()).unwrap_or(1.0);
                    if !matches!(
                        self.wait_unless_interrupted(
                            thread,
                            turn,
                            text,
                            Duration::from_secs_f64(seconds)
                        ),
                        Wait::Elapsed
                    ) {
                        return;
                    }
                }
                Some("ask") => {
                    let _ = self.ask(thread, turn, false);
                }
                _ => {}
            }
        }
        let item_id = new_id("msg_");
        let message = json!({ "type": "agentMessage", "id": item_id, "text": answer.trim_end() });
        notify(
            "item/completed",
            json!({ "threadId": thread, "turnId": turn, "item": message }),
        );
        notify(
            "turn/completed",
            json!({ "threadId": thread, "turn": { "id": turn, "status": "completed", "error": null,
                "durationMs": 5, "items": [] } }),
        );
    }

    /// Waits `duration`, answering requests that arrive meanwhile; what
    /// ended the wait.
    fn wait_unless_interrupted(
        &mut self,
        thread: &str,
        turn: &str,
        text: &str,
        duration: Duration,
    ) -> Wait {
        let until = Instant::now() + duration;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Wait::Elapsed;
            }
            // Like a command still running: it ticks into the log, and goes
            // on when stdin closes, until the process is killed.
            let Some(line) = self.fresh_line(Some(left.min(Duration::from_millis(50)))) else {
                log("tick");
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let message: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            if message.get("method").and_then(Value::as_str) == Some("turn/interrupt") {
                log("method turn/interrupt");
                let matches = message.pointer("/params/turnId").and_then(Value::as_str)
                    == Some(turn)
                    && message.pointer("/params/threadId").and_then(Value::as_str) == Some(thread);
                if matches && text.contains("flood-interrupt") {
                    flood_deltas(thread, turn);
                }
                if let Some(id) = message.get("id") {
                    send(&json!({ "id": id, "result": {} }));
                }
                if matches {
                    return Wait::Interrupted;
                }
            } else if message.get("method").and_then(Value::as_str) == Some("turn/steer") {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                log(&format!("method turn/steer {}", summary(&params)));
                log_input(&params);
                let id = message.get("id").cloned().unwrap_or(Value::Null);
                let refuse = |message: String| {
                    send(&json!({ "error": { "code": -32600, "message": message }, "id": id }));
                };
                let expected = params.get("expectedTurnId").and_then(Value::as_str);
                let flood = text.contains("flood-steer") || text.contains("flood-approval");
                if flood && expected == Some(turn) {
                    flood_deltas(thread, turn);
                }
                if text.contains("end-on-steer") {
                    notify(
                        "turn/completed",
                        json!({ "threadId": thread, "turn": { "id": turn, "status": "completed",
                            "error": null, "durationMs": 5, "items": [] } }),
                    );
                    refuse("no active turn to steer".to_owned());
                    return Wait::Ended;
                }
                if text.contains("late-steer") && expected == Some(turn) {
                    notify(
                        "turn/completed",
                        json!({ "threadId": thread, "turn": { "id": turn, "status": "completed",
                            "error": null, "durationMs": 5, "items": [] } }),
                    );
                    send(&json!({ "id": id, "result": { "turnId": turn } }));
                    return Wait::Ended;
                }
                if text.contains("stale-steer") || expected != Some(turn) {
                    refuse(format!(
                        "expected active turn id `{}` but found `{turn}`",
                        expected.unwrap_or_default()
                    ));
                    continue;
                }
                // Asked before the answer to the steer, decided after it.
                let asked = text
                    .contains("flood-approval")
                    .then(|| self.ask_send(thread, turn));
                send(&json!({ "id": id, "result": { "turnId": turn } }));
                let more = first_text(&params);
                let user = json!({ "type": "userMessage", "id": new_id("u-"),
                    "content": [{ "type": "text", "text": more, "text_elements": [] }] });
                notify(
                    "item/completed",
                    json!({ "threadId": thread, "turnId": turn, "item": user }),
                );
                save_item(thread, turn, &user);
                if let Some((item, request)) = asked
                    && self.ask_wait(thread, turn, &item, request) != "completed"
                {
                    return Wait::Interrupted;
                }
                return Wait::Steered(more);
            } else if !self.answer_aside(&line) {
                self.held.push_back(line);
            }
        }
    }

    /// Runs a shell command as 0.173.0 decides it (see the module's documentation).
    fn exec(&mut self, thread: &str, turn: &str, command: &str) -> String {
        if let Some((hook, block_on_failure)) = self.hook.clone() {
            if self.hook_trusted {
                let input = json!({
                    "session_id": thread, "turn_id": turn, "transcript_path": null,
                    "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
                    "hook_event_name": "PreToolUse", "model": self.model,
                    "permission_mode": "bypassPermissions", "tool_name": "Bash",
                    "tool_input": { "command": command }, "tool_use_id": new_id("call_"),
                });
                match run_hook(&hook, &input) {
                    Ok((0, stdout, _)) => {
                        let output: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
                        if output.pointer("/hookSpecificOutput/permissionDecision")
                            == Some(&json!("deny"))
                        {
                            log(&format!("hook blocked {command}"));
                            let reason = output
                                .pointer("/hookSpecificOutput/permissionDecisionReason")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            return format!("hook-blocked: {reason}");
                        }
                    }
                    Ok((2, _, stderr)) => {
                        log(&format!("hook blocked {command}"));
                        return format!("hook-blocked: {}", stderr.trim());
                    }
                    Ok((code, _, _)) if block_on_failure => {
                        log(&format!("hook blocked {command}"));
                        return format!("hook-blocked: the hook failed with {code}");
                    }
                    Err(why) if block_on_failure => {
                        log(&format!("hook blocked {command}"));
                        return format!("hook-blocked: the hook failed: {why}");
                    }
                    Ok(_) | Err(_) => {}
                }
            } else {
                log("hook untrusted");
            }
        }
        if self.approval == "never" {
            log(&format!("executed {command}"));
            format!("executed: {command}")
        } else {
            format!("would ask: {command}")
        }
    }

    /// Asks to run a command and acts on the answer; the turn's status.
    fn ask(&mut self, thread: &str, turn: &str, withdraw: bool) -> &'static str {
        let (item, request) = self.ask_send(thread, turn);
        if withdraw {
            notify(
                "serverRequest/resolved",
                json!({ "threadId": thread, "requestId": request }),
            );
            return "completed";
        }
        self.ask_wait(thread, turn, &item, request)
    }

    /// Asks to run a command; its item and the request's id.
    fn ask_send(&mut self, thread: &str, turn: &str) -> (String, i64) {
        let (command, cwd, actions) = asked_fixture();
        let item = new_id("exec-");
        notify(
            "item/started",
            json!({ "threadId": thread, "turnId": turn, "item": { "type": "commandExecution",
                "id": item, "command": command, "cwd": cwd, "commandActions": actions, "status": "inProgress" } }),
        );
        let request = self.next_request;
        self.next_request += 1;
        send(
            &json!({ "method": "item/commandExecution/requestApproval", "id": request, "params": {
            "kind": "command", "threadId": thread, "turnId": turn, "itemId": item,
            "startedAtMs": now_ms(), "environmentId": "local", "reason": "May I?",
            "command": command, "cwd": cwd, "commandActions": actions,
            "availableDecisions": ["accept", "cancel"] } }),
        );
        (item, request)
    }

    /// Waits for the decision on `request` and acts on it; the turn's status.
    fn ask_wait(&mut self, thread: &str, turn: &str, item: &str, request: i64) -> &'static str {
        let (command, cwd, actions) = asked_fixture();
        let decision = loop {
            let Some(line) = self.fresh_line(None) else {
                return "failed";
            };
            let message: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            if message.get("method").is_none() && message.get("id") == Some(&json!(request)) {
                break message
                    .pointer("/result/decision")
                    .and_then(Value::as_str)
                    .unwrap_or("decline")
                    .to_owned();
            }
            if message.get("method").and_then(Value::as_str) == Some("turn/interrupt") {
                log("method turn/interrupt");
                if let Some(id) = message.get("id") {
                    send(&json!({ "id": id, "result": {} }));
                }
                notify(
                    "serverRequest/resolved",
                    json!({ "threadId": thread, "requestId": request }),
                );
                return "interrupted";
            }
            if message.get("method").and_then(Value::as_str) == Some("turn/steer") {
                log("steer while asking");
            }
            if !self.answer_aside(&line) {
                self.held.push_back(line);
            }
        };
        log(&format!("decision {decision}"));
        notify(
            "serverRequest/resolved",
            json!({ "threadId": thread, "requestId": request }),
        );
        let (status, output) = match decision.as_str() {
            "accept" => ("completed", "hi"),
            _ => ("declined", ""),
        };
        let done = json!({ "type": "commandExecution", "id": item, "command": command,
            "cwd": cwd, "commandActions": actions, "status": status,
            "exitCode": if status == "completed" { json!(0) } else { Value::Null },
            "aggregatedOutput": output });
        notify(
            "item/completed",
            json!({ "threadId": thread, "turnId": turn, "item": done }),
        );
        save_item(thread, turn, &done);
        if decision == "cancel" {
            "interrupted"
        } else {
            "completed"
        }
    }
}

/// Runs a hook's command line with PowerShell, as Codex 0.173.0 does on Windows, with
/// `input` on stdin: its exit code, stdout and stderr.
#[cfg(not(windows))]
fn run_hook(_: &str, _: &Value) -> Result<(i32, String, String), String> {
    Err("PowerShell hooks require Windows".to_owned())
}

#[cfg(windows)]
fn run_hook(command_line: &str, input: &Value) -> Result<(i32, String, String), String> {
    use std::io::Read as _;

    // A hook never shows a console.
    let mut command = navak_win::spawn::command("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", command_line])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().map_err(|err| err.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut stderr);
                }
                return Ok((status.code().unwrap_or(-1), stdout, stderr));
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                return Err("timed out".to_owned());
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

/// What ended a wait inside a turn.
enum Wait {
    Elapsed,
    Interrupted,
    /// A message came into the turn (`turn/steer`).
    Steered(String),
    /// The turn was ended while waiting; nothing more of it is sent.
    Ended,
}

/// Writes [`FLOOD`] answer deltas of one item, then the item, as one long
/// answer streams. Blocks while nobody reads stdout.
fn flood_deltas(thread: &str, turn: &str) {
    log("flood");
    let item_id = new_id("flood-");
    let mut whole = String::new();
    for n in 0..FLOOD {
        let delta = format!("f{n} ");
        whole.push_str(&delta);
        notify(
            "item/agentMessage/delta",
            json!({ "threadId": thread, "turnId": turn, "itemId": item_id, "delta": delta }),
        );
    }
    let message = json!({ "type": "agentMessage", "id": item_id, "text": whole });
    notify(
        "item/completed",
        json!({ "threadId": thread, "turnId": turn, "item": message }),
    );
    log("flood written");
}

/// The text of the first `text` input.
fn first_text(params: &Value) -> String {
    params
        .get("input")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|input| input.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|input| input.get("text").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

/// Logs the kinds of a request's input and, per picture, its file.
fn log_input(params: &Value) {
    let inputs = params
        .get("input")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let kinds: Vec<&str> = inputs
        .iter()
        .filter_map(|input| input.get("type").and_then(Value::as_str))
        .collect();
    log(&format!("input {}", kinds.join(",")));
    for input in &inputs {
        if let Some(path) = input.get("path").and_then(Value::as_str) {
            let meta = std::fs::metadata(path);
            log(&format!(
                "image {path} exists={} bytes={}",
                meta.is_ok(),
                meta.map(|m| m.len()).unwrap_or(0)
            ));
        }
    }
}

/// A short, value-free view of request parameters for the log.
/// The effective sandbox `thread/start` and `thread/resume` answer with:
/// `<exe>.policy` (JSON) when it exists, else the asked mode as Codex
/// reports it with no settings of its own.
fn sandbox_policy(params: &Value) -> Value {
    if let Some(policy) = std::fs::read_to_string(beside("policy"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
    {
        return policy;
    }
    match params.get("sandbox").and_then(Value::as_str) {
        Some("workspace-write") => json!({ "type": "workspaceWrite", "writableRoots": [],
            "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false }),
        Some("danger-full-access") => json!({ "type": "dangerFullAccess" }),
        _ => json!({ "type": "readOnly", "networkAccess": false }),
    }
}

fn summary(params: &Value) -> String {
    let mut parts = Vec::new();
    for key in [
        "threadId",
        "model",
        "modelProvider",
        "effort",
        "sandbox",
        "approvalPolicy",
        "approvalsReviewer",
        "ephemeral",
        "excludeTurns",
        "cursor",
        "limit",
        "expectedTurnId",
    ] {
        if let Some(value) = params.get(key) {
            parts.push(format!("{key}={value}"));
        }
    }
    parts.join(" ")
}
