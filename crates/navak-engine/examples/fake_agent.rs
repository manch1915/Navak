//! A stand-in for the `claude` CLI, for the engine's offline tests.
//!
//! It speaks just enough of the stream-json protocol (see
//! `crates/navak-agents/tests/fixtures/claude/*.jsonl`): for every user line
//! on stdin it prints `system/init`, one text delta, the assistant message and
//! a `result` that echoes the text. A line that carries a `uuid` is
//! acknowledged like the real CLI does (`replay_*.jsonl`): `command_lifecycle`
//! `queued` when read, `started` before the turn, the echo of the line with
//! `isReplay` after `system/init` (only with `--replay-user-messages`), and
//! `completed` after the `result`, or `cancelled` when interrupted. Words in
//! the prompt change its behaviour:
//!
//! - `sleep:N` — the turn takes N seconds (fractions allowed); an interrupt
//!   or a user line may arrive meanwhile, as with the real CLI.
//! - `wait-for-release` — hold the turn until the test creates `<exe>.release-turn`.
//!   Control messages and interrupts are handled while the turn is held.
//! - `spawn-child` — start a long-running child process (this executable with
//!   `--child`), to check that process trees die with the engine.
//! - `crash` — exit abruptly in the middle of the turn.
//! - `append:<file>:<text>` — append the line `<text>` to `<file>` in the
//!   working directory, as an agent editing a file would.
//!
//! Control requests other than `interrupt` are answered the way CLI 2.1.302
//! answered them: `initialize` with a short `models` list, `set_model` (the
//! next `system/init` names the new model; with `--replay-user-messages` the
//! change is first replayed as a `<local-command-stdout>` user line), `set_permission_mode` and
//! `apply_flag_settings`; each is logged as `control <subtype> <value>`.
//!
//! - `ask:<tool>` — with `--permission-prompt-tool stdio`, ask for permission
//!   to run `<tool>` (`Bash` with `{"command":"echo hi"}`, `AskUserQuestion`
//!   with one question, `Write` with a file of 200 KiB) the way CLI 2.1.302
//!   does (`control_request` `can_use_tool`), wait for the `control_response`, and answer
//!   `allowed: <input>` or `denied: <message>`. An interrupt meanwhile
//!   withdraws the request (`control_cancel_request`) and ends the turn.
//! - `run: <command>` — the same for `Bash` with `<command>` (the rest of the text), with
//!   a rule offered to allow it for the session.
//! - `exec: <command>` — run `Bash` with `<command>` the way CLI 2.1.302 decides it: first
//!   every `PreToolUse` hook of the file given with `--settings` (exec form: `command`
//!   with `args`, the call as JSON on stdin; `deny` or exit code 2 blocks, `ask` asks, a
//!   hook that fails or times out blocks with `onFailure: "block"`), then the permission
//!   mode: `bypassPermissions` and `auto` run it without asking, other modes ask (as
//!   `run:` does). A command that runs is only logged, `executed <command>`, and
//!   answered `executed: <command>`; a blocked one is answered `hook-blocked: <reason>`.
//!   The file `<exe>.hook-env` (lines `NAME=VALUE`) changes the hook's environment.
//!
//! A prompt that starts with `Review step: <step>` (a review of a diff) is answered
//! from the file `<exe>.review-<step>` when there is one: its lines are the answer,
//! except lines `!sleep N` (wait N seconds), `!crash` (exit at once) and `!ask` (ask
//! to run `Bash` first, as `ask:Bash` does). Such a turn logs `review <step>`.
//!
//! Two files next to the executable change how control requests are
//! answered: with `<exe>.refuse`, every settings change is refused with the
//! file's text as the reason; with `<exe>.mute`, `initialize` is read and
//! never answered.
//!
//! When a file `<exe>.transcripts` next to the executable names a folder, it
//! also keeps a transcript the way Claude Code does,
//! `<folder>/<encoded cwd>/<session id>.jsonl`: the user message and the
//! answer, each written to the file before it is printed, under the same
//! `uuid` as on stdout. (A file, not a variable: the engine starts agents
//! with a cleaned environment.)
//!
//! The content of every file passed with `--mcp-config` is logged as
//! `mcp-config <json>`, because the engine deletes the file with the process.
//!
//! `auth status` does what the real command does with its exit code only: 0 when the
//! file `signed-in.fake` is in the folder `CLAUDE_CONFIG_DIR` names, 1 otherwise.
//! `--version` prints `2.1.302 (Claude Code)`, or the content of `<exe>.version`; with
//! `<exe>.version-gate` it first writes `<exe>.probing` and waits for `<exe>.go`.
//!
//! - `env:<NAME>` — answer whether the agent's own process has the variable `<NAME>`
//!   and an FNV-1a hash of its value (`env NAME=set fnv=…` or `env NAME=unset`), so a
//!   test can check a value without it ever being printed.
//!
//! `--settings` takes a file or inline JSON, as the CLI does. Its `env` table is set in
//! the environment of the hooks (flag settings rank above the process environment), and
//! with `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1` the hooks get no variable whose name looks
//! like a credential, as CLI 2.1.302 does.
//!
//! Every start and every received message is appended to a log file next to
//! the executable (`<exe>.log`), so tests can check arguments such as
//! `--resume <id>` and the order in which messages arrived. Tests copy the
//! executable under a unique name per test, so logs and process names never
//! mix between tests running in parallel.

use std::collections::VecDeque;
use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The content of the file `<exe>.<suffix>`, if there is one.
fn beside_exe(suffix: &str) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    std::fs::read_to_string(format!("{}.{suffix}", exe.display())).ok()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--child") {
        std::thread::sleep(Duration::from_secs(600));
        return;
    }
    if args.first().map(String::as_str) == Some("--version") {
        // A test that orders a start against something else: with `<exe>.version-gate`
        // the answer waits, after saying so in `<exe>.probing`, until `<exe>.go` exists.
        if beside_exe("version-gate").is_some()
            && let Ok(exe) = std::env::current_exe()
        {
            let _ = std::fs::write(format!("{}.probing", exe.display()), "");
            let go = format!("{}.go", exe.display());
            while !std::path::Path::new(&go).exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let version = beside_exe("version").unwrap_or_else(|| "2.1.302 (Claude Code)".to_owned());
        println!("{}", version.trim());
        return;
    }
    if args.first().map(String::as_str) == Some("auth")
        && args.get(1).map(String::as_str) == Some("status")
    {
        let signed_in = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .is_some_and(|d| d.join("signed-in.fake").is_file());
        std::process::exit(if signed_in { 0 } else { 1 });
    }
    let value_of = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let session_id = value_of("--resume").unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let model = value_of("--model").unwrap_or_else(|| "fake-model".to_owned());
    let replay = args.iter().any(|a| a == "--replay-user-messages");
    let prompts = value_of("--permission-prompt-tool").as_deref() == Some("stdio");
    let mode = value_of("--permission-mode").unwrap_or_else(|| "default".to_owned());
    let settings = value_of("--settings")
        .and_then(|value| {
            if value.trim_start().starts_with('{') {
                Some(value)
            } else {
                std::fs::read_to_string(value).ok()
            }
        })
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    log(&format!("start {}", json!(args)));
    if args.iter().any(|arg| arg == "--no-session-persistence")
        && value_of("--tools").as_deref() == Some("")
    {
        let cwd = std::env::current_dir().ok();
        let profile = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        let empty = |dir: Option<&PathBuf>| {
            dir.and_then(|dir| std::fs::read_dir(dir).ok())
                .is_some_and(|mut entries| entries.next().is_none())
        };
        log(&format!(
            "diff-only-context {}",
            json!({
                "empty_work": empty(cwd.as_ref()), "empty_profile": empty(profile.as_ref()),
                "separate": cwd.is_some() && profile.is_some() && cwd != profile,
                "no_instructions": std::env::var("CLAUDE_CODE_DISABLE_CLAUDE_MDS").as_deref() == Ok("1")
            })
        ));
    }
    // A file named by --mcp-config is gone once the process ends; its
    // content goes to the log so tests can still check it.
    for (flag, value) in args.iter().zip(args.iter().skip(1)) {
        if flag == "--mcp-config"
            && let Ok(text) = std::fs::read_to_string(value)
        {
            log(&format!("mcp-config {}", text.replace(['\n', '\r'], " ")));
        }
    }

    let lines = stdin_lines();
    let transcripts_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::read_to_string(format!("{}.transcripts", exe.display())).ok())
        .map(|dir| dir.trim().to_owned());
    let transcript = transcripts_dir.map(|dir| {
        let cwd = std::env::current_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_default();
        let folder: String = cwd
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let folder = PathBuf::from(dir).join(folder);
        let _ = std::fs::create_dir_all(&folder);
        folder.join(format!("{session_id}.jsonl"))
    });
    let mut agent = Agent {
        session_id,
        model,
        replay,
        prompts,
        lines,
        pending: VecDeque::new(),
        transcript,
        answers: 0,
        mode,
        settings,
    };
    agent.run();
}

struct Agent {
    session_id: String,
    model: String,
    /// `--replay-user-messages`: echo each user line when a turn takes it in.
    replay: bool,
    /// `--permission-prompt-tool stdio`: requests go to stdout.
    prompts: bool,
    lines: mpsc::Receiver<String>,
    pending: VecDeque<Message>,
    /// Where to keep a transcript, when asked to.
    transcript: Option<PathBuf>,
    /// Answers given so far, for their record ids.
    answers: u64,
    /// `--permission-mode`.
    mode: String,
    /// The file given with `--settings`, read.
    settings: Option<Value>,
}

/// What the hooks said about a call.
enum HookSaid {
    Nothing,
    Ask,
    Blocked(String),
}

/// One user line: its text and the `uuid` it was sent with, if any.
#[derive(Clone)]
struct Message {
    text: String,
    uuid: Option<String>,
}

/// What a line on stdin asked for.
enum Input {
    User(Message),
    Interrupt(String),
    /// Any other control request: its id and the request.
    Control(String, Value),
    /// The answer to one of our requests: its id and the answer.
    Answer(String, Value),
    Other,
}

impl Agent {
    fn run(&mut self) {
        loop {
            let message = match self.pending.pop_front() {
                Some(message) => message,
                None => match self.lines.recv() {
                    Ok(line) => match parse(&line) {
                        Input::User(message) => {
                            self.lifecycle(&message, "queued");
                            message
                        }
                        Input::Interrupt(id) => {
                            // Interrupting an idle session is harmless.
                            self.control_response(&id);
                            continue;
                        }
                        Input::Control(id, request) => {
                            self.control(&id, &request);
                            continue;
                        }
                        Input::Answer(..) | Input::Other => continue,
                    },
                    // End of input: the engine asked us to exit.
                    Err(_) => return,
                },
            };
            self.turn(&message);
        }
    }

    /// A `command_lifecycle` line for a message sent with a `uuid`.
    fn lifecycle(&self, message: &Message, state: &str) {
        if let Some(uuid) = &message.uuid {
            self.emit(json!({
                "type": "command_lifecycle", "command_uuid": uuid, "state": state,
                "session_id": self.session_id,
            }));
        }
    }

    fn turn(&mut self, message: &Message) {
        let text = message.text.as_str();
        let started = Instant::now();
        self.lifecycle(message, "started");
        self.emit(json!({
            "type": "system", "subtype": "init", "session_id": self.session_id,
            "model": self.model, "permissionMode": "default",
            "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
            "claude_code_version": "0.0.0-fake", "tools": [], "mcp_servers": [],
            "slash_commands": ["compact", "review"], "skills": ["review"],
            "terminal_slash_commands": ["doctor"],
        }));
        if let Some(uuid) = &message.uuid {
            self.record(json!({
                "type": "user", "sessionId": self.session_id, "uuid": uuid,
                "timestamp": "2026-01-02T03:04:05.000Z",
                "message": {"role": "user", "content": [{"type": "text", "text": text}]},
            }));
        }
        if self.replay
            && let Some(uuid) = &message.uuid
        {
            self.emit(json!({
                "type": "user", "session_id": self.session_id, "parent_tool_use_id": null,
                "uuid": uuid, "isReplay": true,
                "message": {"role": "user", "content": [{"type": "text", "text": text}]},
            }));
        }
        if let Some(step) = review_step(text)
            && let Some(script) = beside_exe(&format!("review-{step}"))
        {
            log(&format!("review {step}"));
            let mut answer = String::new();
            for line in script.lines() {
                match line.strip_prefix('!').map(str::split_whitespace) {
                    Some(mut words) => match words.next() {
                        Some("crash") => {
                            log("crash");
                            std::process::exit(3);
                        }
                        Some("sleep") => {
                            let seconds: f64 =
                                words.next().and_then(|n| n.parse().ok()).unwrap_or(1.0);
                            std::thread::sleep(Duration::from_secs_f64(seconds));
                        }
                        Some("ask")
                            if self.prompts
                                && self.ask("Bash", None, message, started).is_none() =>
                        {
                            return;
                        }
                        _ => {}
                    },
                    None => {
                        answer.push_str(line);
                        answer.push('\n');
                    }
                }
            }
            self.answer(message, started, answer.trim_end().to_owned());
            return;
        }
        if let Some(line) = text.split("say-on-stderr:").nth(1) {
            eprintln!("{}", line.trim());
        }
        if let Some(name) = text
            .split_whitespace()
            .find_map(|word| word.strip_prefix("env:"))
        {
            let answer = match std::env::var(name) {
                Ok(value) => format!("env {name}=set fnv={:016x}", fnv(&value)),
                Err(_) => format!("env {name}=unset"),
            };
            log(&answer);
            self.answer(message, started, answer);
            return;
        }
        if text.contains("limit-rejected") {
            // The subscription's five-hour window is used up, as Claude Code reports it.
            let resets = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs())
                + 3600;
            self.emit(json!({
                "type": "rate_limit_event", "session_id": self.session_id,
                "rate_limit_info": {"status": "rejected", "resetsAt": resets,
                                    "rateLimitType": "five_hour", "utilization": 1.0},
            }));
        }
        if text.contains("crash") {
            log("crash");
            std::process::exit(3);
        }
        if text.contains("spawn-child") {
            spawn_child();
        }
        for word in text.split_whitespace() {
            append_line(word);
        }
        if text == "wait-for-release" {
            log("waiting for release");
        }
        while let Some(left) = turn_wait(text, started) {
            match self.lines.recv_timeout(left) {
                Ok(line) => match parse(&line) {
                    Input::User(next) => {
                        self.lifecycle(&next, "queued");
                        self.pending.push_back(next);
                    }
                    Input::Interrupt(id) => {
                        self.control_response(&id);
                        self.emit(json!({
                            "type": "result", "subtype": "error_during_execution",
                            "is_error": true, "terminal_reason": "aborted_streaming",
                            "duration_ms": started.elapsed().as_millis() as u64,
                            "session_id": self.session_id,
                        }));
                        self.lifecycle(message, "cancelled");
                        return;
                    }
                    Input::Control(id, request) => self.control(&id, &request),
                    Input::Answer(..) | Input::Other => {}
                },
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => std::process::exit(0),
            }
        }
        if let Some(command) = text.trim().strip_prefix("exec:").map(str::trim) {
            let command = command.to_owned();
            if let Some(answer) = self.exec(&command, message, started) {
                self.answer(message, started, answer);
            }
            return;
        }
        let command = text
            .trim()
            .strip_prefix("run:")
            .map(str::trim)
            .filter(|_| self.prompts);
        if let Some(command) = command {
            let command = command.to_owned();
            if let Some(answer) = self.ask("Bash", Some(&command), message, started) {
                self.answer(message, started, answer);
            }
            return;
        }
        let answer = match text
            .split_whitespace()
            .find_map(|word| word.strip_prefix("ask:"))
            .filter(|_| self.prompts)
        {
            Some(tool) => match self.ask(tool, None, message, started) {
                Some(answer) => answer,
                None => return,
            },
            None => format!("echo: {text}"),
        };
        self.answer(message, started, answer);
    }

    /// Ends the turn with `answer`: a delta, the message and the result.
    fn answer(&mut self, message: &Message, started: Instant, answer: String) {
        self.emit(json!({
            "type": "stream_event", "session_id": self.session_id, "parent_tool_use_id": null,
            "event": {"type": "content_block_delta", "index": 0,
                      "delta": {"type": "text_delta", "text": answer}},
        }));
        self.answers += 1;
        let uuid = format!("{}-answer-{}", self.session_id, self.answers);
        let usage = json!({"input_tokens": 3, "output_tokens": 4});
        self.record(json!({
            "type": "assistant", "sessionId": self.session_id, "uuid": uuid,
            "timestamp": "2026-01-02T03:04:06.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": answer}], "usage": usage},
        }));
        self.emit(json!({
            "type": "assistant", "session_id": self.session_id, "parent_tool_use_id": null,
            "uuid": uuid,
            "message": {"role": "assistant", "content": [{"type": "text", "text": answer}], "usage": usage},
        }));
        self.emit(json!({
            "type": "result", "subtype": "success", "is_error": false, "result": answer,
            "terminal_reason": "completed",
            "duration_ms": started.elapsed().as_millis() as u64,
            "session_id": self.session_id,
        }));
        self.lifecycle(message, "completed");
    }

    /// The input of `ask:Write`: a file of 200 KiB, too large for a request's
    /// announcement. Tests build the same value to compare with what the engine
    /// sends.
    fn big_write() -> Value {
        let content: String = (0..8 * 1024)
            .map(|n| format!("line {n:05} \"quoted\"\t\n"))
            .collect();
        json!({"file_path": "big.txt", "content": content})
    }

    /// Asks whether `tool` may run and waits for the answer; `None` when the
    /// turn was interrupted meanwhile (and already ended).
    fn ask(
        &mut self,
        tool: &str,
        command: Option<&str>,
        message: &Message,
        started: Instant,
    ) -> Option<String> {
        self.answers += 1;
        let request_id = format!("{}-ask-{}", self.session_id, self.answers);
        let input = if tool == "AskUserQuestion" {
            json!({"questions": [{"question": "Which colour?", "header": "Colour", "multiSelect": false,
                                  "options": [{"label": "Red", "description": "Red"},
                                              {"label": "Blue", "description": "Blue"}]}]})
        } else if tool == "Write" {
            Self::big_write()
        } else {
            json!({"command": command.unwrap_or("echo hi"), "description": "Say hi"})
        };
        let mut request = json!({"subtype": "can_use_tool", "tool_name": tool, "display_name": tool,
            "input": input, "tool_use_id": format!("toolu_{request_id}")});
        if tool == "AskUserQuestion" {
            request["requires_user_interaction"] = json!(true);
        } else {
            request["description"] = json!("Say hi");
            request["permission_suggestions"] = json!([{"type": "addRules",
                "rules": [{"toolName": tool, "ruleContent": command.unwrap_or("echo hi")}],
                "behavior": "allow", "destination": "localSettings"}]);
        }
        log(&format!("ask {tool}"));
        self.emit(json!({"type": "control_request", "request_id": request_id, "request": request}));
        loop {
            let Ok(line) = self.lines.recv() else {
                std::process::exit(0);
            };
            match parse(&line) {
                Input::Answer(id, answer) if id == request_id => {
                    // As the CLI does, the answer is echoed.
                    self.emit(json!({"type": "control_response", "response":
                        {"subtype": "success", "request_id": id, "response": answer}}));
                    if answer["interrupt"] == json!(true) {
                        self.interrupted(message, started);
                        return None;
                    }
                    return Some(match answer["behavior"].as_str() {
                        Some("allow") => format!("allowed: {}", answer["updatedInput"]),
                        _ => format!("denied: {}", answer["message"].as_str().unwrap_or_default()),
                    });
                }
                Input::User(next) => {
                    self.lifecycle(&next, "queued");
                    self.pending.push_back(next);
                }
                Input::Interrupt(id) => {
                    self.emit(json!({"type": "control_cancel_request", "request_id": request_id}));
                    self.control_response(&id);
                    self.interrupted(message, started);
                    return None;
                }
                Input::Control(id, request) => self.control(&id, &request),
                Input::Answer(..) | Input::Other => {}
            }
        }
    }

    /// Runs `Bash` with `command` as the CLI decides it: hooks, then the mode. The
    /// answer, or `None` when the turn was interrupted.
    fn exec(&mut self, command: &str, message: &Message, started: Instant) -> Option<String> {
        self.answers += 1;
        let tool_use_id = format!("toolu_{}-exec-{}", self.session_id, self.answers);
        let said = self.hooks(command, &tool_use_id);
        let ask = match said {
            HookSaid::Blocked(reason) => {
                log(&format!("hook blocked {command}"));
                return Some(format!("hook-blocked: {reason}"));
            }
            HookSaid::Ask => true,
            HookSaid::Nothing => !matches!(self.mode.as_str(), "bypassPermissions" | "auto"),
        };
        if ask {
            let answer = self.ask("Bash", Some(command), message, started)?;
            if !answer.starts_with("allowed") {
                return Some(answer);
            }
        }
        log(&format!("executed {command}"));
        Some(format!("executed: {command}"))
    }

    /// Runs every `PreToolUse` hook of the settings whose matcher names `Bash`.
    fn hooks(&self, command: &str, tool_use_id: &str) -> HookSaid {
        let groups = self
            .settings
            .as_ref()
            .and_then(|s| s.pointer("/hooks/PreToolUse"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let input = json!({
            "session_id": self.session_id, "transcript_path": "",
            "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
            "permission_mode": self.mode, "hook_event_name": "PreToolUse",
            "tool_name": "Bash", "tool_input": {"command": command, "description": "run"},
            "tool_use_id": tool_use_id,
        });
        let mut said = HookSaid::Nothing;
        for group in groups {
            let matcher = group["matcher"].as_str().unwrap_or_default();
            if !matcher.is_empty() && !matcher.split('|').any(|name| name == "Bash") {
                continue;
            }
            for hook in group["hooks"].as_array().cloned().unwrap_or_default() {
                let block_on_failure = hook["onFailure"].as_str() == Some("block");
                match run_hook(&hook, &input, self.settings.as_ref()) {
                    Ok((0, stdout, _)) => {
                        let output: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
                        let decision = output.pointer("/hookSpecificOutput/permissionDecision");
                        let reason = output
                            .pointer("/hookSpecificOutput/permissionDecisionReason")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        match decision.and_then(Value::as_str) {
                            Some("deny") => return HookSaid::Blocked(reason),
                            Some("ask") => said = HookSaid::Ask,
                            _ => {}
                        }
                    }
                    Ok((2, _, stderr)) => return HookSaid::Blocked(stderr.trim().to_owned()),
                    Ok((code, _, _)) if block_on_failure => {
                        return HookSaid::Blocked(format!("hook failed with {code}"));
                    }
                    Err(why) if block_on_failure => {
                        return HookSaid::Blocked(format!("hook failed: {why}"));
                    }
                    Ok(_) | Err(_) => {}
                }
            }
        }
        said
    }

    /// Ends the turn as interrupted.
    fn interrupted(&self, message: &Message, started: Instant) {
        self.emit(json!({
            "type": "result", "subtype": "error_during_execution",
            "is_error": true, "terminal_reason": "aborted_tools",
            "duration_ms": started.elapsed().as_millis() as u64,
            "session_id": self.session_id,
        }));
        self.lifecycle(message, "cancelled");
    }

    /// Answers a control request other than `interrupt`.
    fn control(&mut self, request_id: &str, request: &Value) {
        let subtype = request["subtype"].as_str().unwrap_or_default();
        if subtype == "initialize" && beside_exe("mute").is_some() {
            log("control initialize unanswered");
            return;
        }
        if let Some(reason) = beside_exe("refuse")
            && subtype != "initialize"
        {
            log(&format!("control {subtype} refused"));
            self.emit(json!({"type": "control_response", "response": {
                "subtype": "error", "request_id": request_id, "error": reason.trim()}}));
            return;
        }
        let (ok, response) = match subtype {
            "initialize" => (
                true,
                json!({"models": [
                    {"value": "fake-small", "displayName": "Fake Small", "resolvedModel": "fake-small-1",
                     "supportsEffort": true, "supportedEffortLevels": ["low", "high"]},
                    {"value": "fake-old", "displayName": "Fake Old"}
                ]}),
            ),
            "set_model" => {
                self.model = request["model"].as_str().unwrap_or("fake-model").to_owned();
                // As CLI 2.1.302 does: the change is replayed as a user line
                // under a uuid of its own, before the answer.
                if self.replay {
                    self.emit(json!({
                        "type": "user", "session_id": self.session_id, "parent_tool_use_id": null,
                        "uuid": format!("{}-model-{}", self.session_id, self.answers), "isReplay": true,
                        "message": {"role": "user", "content": format!(
                            "<local-command-stdout>Set model to `{}`</local-command-stdout>", self.model)},
                    }));
                }
                (true, json!({}))
            }
            "set_permission_mode" => (true, json!({"mode": request["mode"]})),
            "apply_flag_settings" => (true, json!({})),
            _ => (false, Value::Null),
        };
        let value = match subtype {
            "set_model" => request["model"].to_string(),
            "set_permission_mode" => request["mode"].to_string(),
            "apply_flag_settings" => request["settings"].to_string(),
            _ => String::new(),
        };
        log(&format!("control {subtype} {value}"));
        let answer = if ok {
            json!({"subtype": "success", "request_id": request_id, "response": response})
        } else {
            json!({"subtype": "error", "request_id": request_id,
                   "error": format!("Unsupported control request subtype: {subtype}")})
        };
        self.emit(json!({"type": "control_response", "response": answer}));
    }

    fn control_response(&self, request_id: &str) {
        self.emit(json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": request_id,
                         "response": {"still_queued": []}},
        }));
    }

    /// Appends a record to the transcript, when one is kept.
    fn record(&self, mut value: Value) {
        let Some(path) = &self.transcript else {
            return;
        };
        value["cwd"] = json!(std::env::current_dir().ok());
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{value}"));
        if let Err(err) = written {
            log(&format!("transcript write failed: {err}"));
        }
    }

    fn emit(&self, value: Value) {
        let mut out = std::io::stdout().lock();
        // A closed stdout means the engine is gone; nothing left to do.
        if writeln!(out, "{value}").and_then(|()| out.flush()).is_err() {
            std::process::exit(0);
        }
    }
}

fn parse(line: &str) -> Input {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Input::Other;
    };
    match value["type"].as_str() {
        Some("user") => {
            let text = value["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("");
            // One log line per message, whatever the text holds.
            log(&format!("user {}", text.replace('\n', "\\n")));
            // Pictures are logged by type and size only.
            for block in value["message"]["content"].as_array().into_iter().flatten() {
                if block["type"] == "image" {
                    let source = &block["source"];
                    log(&format!(
                        "image {} {}",
                        source["media_type"].as_str().unwrap_or_default(),
                        source["data"].as_str().map_or(0, str::len)
                    ));
                }
            }
            Input::User(Message {
                text,
                uuid: value["uuid"].as_str().map(str::to_owned),
            })
        }
        Some("control_request") if value["request"]["subtype"] == "interrupt" => {
            log("interrupt");
            Input::Interrupt(value["request_id"].as_str().unwrap_or_default().to_owned())
        }
        Some("control_response") => {
            let response = &value["response"];
            log(&format!(
                "answer {}",
                response["response"]["behavior"].as_str().unwrap_or("?")
            ));
            Input::Answer(
                response["request_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                response["response"].clone(),
            )
        }
        Some("control_request") => Input::Control(
            value["request_id"].as_str().unwrap_or_default().to_owned(),
            value["request"].clone(),
        ),
        _ => Input::Other,
    }
}

/// The step of a review prompt: the word after `Review step: ` at its start.
fn review_step(text: &str) -> Option<&str> {
    text.strip_prefix("Review step: ")?
        .split_whitespace()
        .next()
}

/// Wait in short steps only when the fixture releases this turn from another process.
fn turn_wait(text: &str, started: Instant) -> Option<Duration> {
    if text == "wait-for-release" {
        if beside_exe("release-turn").is_some() {
            return None;
        }
        if started.elapsed() >= Duration::from_secs(120) {
            eprintln!("fixture timed out waiting for turn release");
            std::process::exit(3);
        }
        return Some(Duration::from_millis(50));
    }
    let deadline = started + Duration::from_secs_f64(sleep_seconds(text)?);
    deadline.checked_duration_since(Instant::now())
}

/// `sleep:2.5` anywhere in the text.
fn sleep_seconds(text: &str) -> Option<f64> {
    text.split_whitespace()
        .find_map(|word| word.strip_prefix("sleep:"))
        .and_then(|n| n.parse().ok())
}

/// `append:<file>:<text>` — append the line `<text>` to `<file>` in the working
/// directory (a plain name, nothing outside it), as an agent editing a file would.
fn append_line(word: &str) {
    let Some((file, text)) = word
        .strip_prefix("append:")
        .and_then(|rest| rest.split_once(':'))
    else {
        return;
    };
    if file.is_empty() || file.contains(['/', '\\', ':']) || file.starts_with('.') {
        return;
    }
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| writeln!(f, "{text}"));
    let cwd = std::env::current_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_default();
    log(&format!("append {file} in {cwd}: {}", written.is_ok()));
}

fn spawn_child() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    match navak_win::spawn::command(exe)
        .arg("--child")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => log(&format!("child {}", child.id())),
        Err(err) => log(&format!("child failed {err}")),
    }
}

/// FNV-1a of `text`.
fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Whether CLI 2.1.302's subprocess scrub would take `name` from a hook's environment.
fn scrubbed(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["TOKEN", "KEY", "SECRET", "PASSWORD", "AUTH", "CREDENTIAL"]
        .iter()
        .any(|part| upper.contains(part))
}

/// Reads stdin on a thread, so a turn can wait for time and input at once.
/// Runs one exec-form hook with `input` on stdin: its exit code, stdout and stderr.
fn run_hook(
    hook: &Value,
    input: &Value,
    settings: Option<&Value>,
) -> Result<(i32, String, String), String> {
    use std::io::Read as _;

    let program = hook["command"].as_str().ok_or("no command")?;
    let args: Vec<String> = hook["args"]
        .as_array()
        .map(|args| {
            args.iter()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let timeout = Duration::from_secs(hook["timeout"].as_u64().unwrap_or(60));
    // A hook never shows a console.
    let mut command = navak_win::spawn::command(program);
    command
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(env) = settings
        .and_then(|s| s.get("env"))
        .and_then(Value::as_object)
    {
        for (name, value) in env {
            command.env(name, value.as_str().unwrap_or_default());
        }
    }
    if std::env::var("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB").as_deref() == Ok("1") {
        for (name, _) in std::env::vars_os() {
            if scrubbed(&name.to_string_lossy()) {
                command.env_remove(&name);
            }
        }
    }
    if let Some(text) = beside_exe("hook-env") {
        for line in text.lines() {
            if let Some((name, value)) = line.split_once('=') {
                command.env(name.trim(), value.trim());
            }
        }
    }
    let mut child = command.spawn().map_err(|err| err.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
    let deadline = Instant::now() + timeout;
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

fn stdin_lines() -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn log_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .map(|exe| exe.with_extension("log"))
}

fn log(line: &str) {
    let Some(path) = log_path() else { return };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{} {line}", std::process::id());
    }
}
