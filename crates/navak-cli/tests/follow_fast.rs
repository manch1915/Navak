//! A private named pipe speaking the negotiated wire version. The real CLI
//! receives the entire burst before the send RPC returns the target item's id.
#![cfg(windows)]

use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ServerOptions;

const SESSION: &str = "79935fff-ade7-4fe1-8976-09c6459329af";
const RECEIPT: &str = "79935fff: message #42 was already accepted\n";
const FINISH: &str = "-- completed in 1.0 s, session fixture\n";
const OWN: i64 = 42;
static NEXT: AtomicU32 = AtomicU32::new(0);

fn change(id: i64, status: &str, starts: bool) -> Value {
    json!({"event":"queue.changed","data":{"session_id":SESSION,
        "transition":{"id":id,"status":status,"answer_starts":starts}}})
}

fn text(part: &str) -> Value {
    json!({"kind":"text_delta","text":part})
}

fn end(outcome: &str) -> Value {
    json!({"kind":"turn_completed","outcome":outcome,"duration_ms":1000,"session_id":"fixture"})
}

struct Fixture {
    minor: u32,
    events: Vec<Value>,
    repeat: Option<&'static str>,
    missing: u64,
    disconnect: bool,
}

impl Fixture {
    fn new(events: Vec<Value>) -> Self {
        Self {
            minor: 73,
            events,
            repeat: None,
            missing: 0,
            disconnect: false,
        }
    }

    async fn cli(self, args: &[&str]) -> anyhow::Result<Output> {
        let dir = tempfile::tempdir()?;
        let pipe = format!(
            r"\\.\pipe\navak-follow-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe)?;
        let mut cmd = navak_win::spawn::command(env!("CARGO_BIN_EXE_navak"));
        cmd.env_clear().current_dir(dir.path());
        for key in ["SystemRoot", "WINDIR", "SystemDrive"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "NAVAK_HOME",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
        ] {
            cmd.env(key, dir.path());
        }
        cmd.env("NAVAK_PIPE", pipe).arg("--no-autostart").args(args);
        let mut child = tokio::process::Command::from(cmd);
        let attach = args.first() == Some(&"attach");
        child
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = child.spawn()?;
        if let Some(mut stdin) = child.stdin.take()
            && attach
        {
            stdin.write_all(b"identical\n").await?;
        }
        let serve = async move {
            server.connect().await?;
            let (read, mut write) = tokio::io::split(server);
            let mut lines = BufReader::new(read).lines();
            let mut subscribed = false;
            let mut sends = 0;
            let mut events = self.events;
            let mut after_eof = Vec::new();
            let row = json!({"id": OWN, "session_id":SESSION,"position":2,"text":"identical",
                "status":"queued","created_at":1,"delivery":"after_turn"});
            while let Some(line) = lines.next_line().await? {
                let call: Value = serde_json::from_str(&line)?;
                let mut burst = Vec::new();
                let result = match call["method"].as_str() {
                    Some("hello") => {
                        json!({"protocol_version":{"major":1,"minor":self.minor},"engine_version":"fixture","pid":1})
                    }
                    Some("sessions.get" | "sessions.create") => {
                        json!({"id":SESSION,"agent":"fixture","project_id":1,
                        "cwd":".","title":"Fixture","state":"idle","class":"interactive","origin":"navak",
                        "created_at":1,"last_activity_at":1,"queued":0})
                    }
                    Some("events.resume" | "events.subscribe") => {
                        ensure!(call["params"]["session_id"] == SESSION);
                        subscribed = true;
                        if self.minor >= 73 {
                            ensure!(call["method"] == "events.resume");
                            json!({"position":{"epoch":"test","seq":0},"replayed":0,"gap":false})
                        } else {
                            ensure!(call["method"] == "events.subscribe");
                            Value::Null
                        }
                    }
                    Some("sessions.send") => {
                        ensure!(subscribed && call["params"]["text"] == "identical");
                        sends += 1;
                        let mut seq = self.missing;
                        for event in events.drain(..) {
                            if event.get("kind").is_some() {
                                seq += 1;
                                burst.push(json!({"event":"session.event","data":{"session_id":SESSION,"seq":seq,"event":event}}));
                            } else {
                                burst.push(event);
                            }
                        }
                        if attach && self.minor < 73 {
                            std::mem::swap(&mut after_eof, &mut burst);
                        }
                        let mut item = row.clone();
                        if let Some(status) = self.repeat {
                            ensure!(call["params"]["client_message_id"].is_string());
                            item["already_accepted"] = json!(true);
                            item["status"] = json!(status);
                        }
                        item
                    }
                    Some("queue.list") if self.minor < 73 => {
                        burst.append(&mut after_eof);
                        let mut item = row.clone();
                        item["status"] = json!("done");
                        json!([item])
                    }
                    other => anyhow::bail!("unexpected RPC {other:?}"),
                };
                burst.push(json!({"id":call["id"],"result":result}));
                for msg in burst {
                    let mut bytes = serde_json::to_vec(&msg)?;
                    bytes.push(b'\n');
                    write.write_all(&bytes).await?;
                }
                if self.disconnect && sends != 0 {
                    break;
                }
            }
            ensure!(sends == 1);
            Ok::<_, anyhow::Error>(())
        };
        let run = async {
            let (_, output) =
                tokio::try_join!(serve, async { Ok(child.wait_with_output().await?) })?;
            Ok(output)
        };
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .context("follow hung")?
    }

    async fn check(self, args: &[&str], code: i32, stdout: &str) -> anyhow::Result<()> {
        let output = self.cli(args).await?;
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout)?.replace("\r\n", "\n"),
            stdout
        );
        Ok(())
    }
}

const SEND: &[&str] = &["send", SESSION, "--follow", "identical"];
const NEW: &[&str] = &["new", "--agent", "fixture", "--follow", "identical"];
const ATTACH: &[&str] = &["attach", SESSION];
const ATTACHED: &str = "attached to 79935fff \"Fixture\" (idle); type a message and press Enter; Ctrl+C detaches, the session keeps running\n";
const RETRY: &[&str] = &[
    "send",
    SESSION,
    "--follow",
    "--id",
    "same-request",
    "identical",
];

#[tokio::test]
async fn legacy_fast_follow_and_terminal_retry() -> anyhow::Result<()> {
    // The old engine announces a queue change with the session id alone.
    let changed = json!({"event":"queue.changed","data":{"session_id":SESSION}});
    Fixture {
        minor: 66,
        ..Fixture::new(vec![
            changed.clone(),
            text("one"),
            end("completed"),
            changed,
        ])
    }
    .check(NEW, 0, &format!("created 79935fff in .\none\n{FINISH}"))
    .await?;
    Fixture {
        minor: 66,
        repeat: Some("done"),
        ..Fixture::new(Vec::new())
    }
    .check(RETRY, 0, RECEIPT)
    .await
}

#[tokio::test]
async fn attach_eof_drains_the_last_answer() -> anyhow::Result<()> {
    let changed = json!({"event":"queue.changed","data":{"session_id":SESSION}});
    Fixture {
        minor: 66,
        ..Fixture::new(vec![changed, text("last"), end("completed")])
    }
    .check(ATTACH, 0, &format!("{ATTACHED}last\n{FINISH}"))
    .await?;
    Fixture::new(vec![
        change(41, "sending", true),
        text("earlier"),
        end("completed"),
        change(41, "done", false),
        change(OWN, "sending", true),
        text("last"),
        change(OWN, "done", false),
        end("completed"),
    ])
    .check(
        ATTACH,
        0,
        &format!("{ATTACHED}earlier\n{FINISH}last\n{FINISH}"),
    )
    .await
}

#[tokio::test]
async fn new_drains_a_fast_turn_before_the_send_response() -> anyhow::Result<()> {
    // More than the IPC client's receive buffer can hold before the RPC reply.
    let mut events = vec![change(OWN, "sending", true)];
    events.extend((0..1025).map(|_| text("x")));
    events.push(end("completed"));
    events.push(change(OWN, "done", false));
    Fixture::new(events)
        .check(
            NEW,
            0,
            &format!("created 79935fff in .\n{}\n{FINISH}", "x".repeat(1025)),
        )
        .await
}

#[tokio::test]
async fn follows_only_the_middle_of_three_identical_messages() -> anyhow::Result<()> {
    let prompt = json!({"kind":"user_message","text":"identical"});
    Fixture::new(vec![
        change(OWN, "queued", false),
        change(41, "sending", true),
        prompt.clone(),
        text("earlier"),
        end("completed"),
        change(41, "done", false),
        change(OWN, "sending", true),
        prompt.clone(),
        text("right "),
        text("answer"),
        end("completed"),
        change(OWN, "done", false),
        change(43, "sending", true),
        prompt,
        text("later"),
        end("completed"),
    ])
    .check(SEND, 0, &format!("right answer\n{FINISH}"))
    .await
}

#[tokio::test]
async fn follows_the_steer_after_the_agent_takes_it() -> anyhow::Result<()> {
    Fixture::new(vec![
        change(OWN, "sending", false),
        text("earlier"),
        end("completed"),
        change(OWN, "sending", true),
        text("right "),
        change(OWN, "done", false),
        text("answer"),
        end("completed"),
    ])
    .check(
        &["send", SESSION, "--steer", "--follow", "identical"],
        0,
        &format!("right answer\n{FINISH}"),
    )
    .await
}

#[tokio::test]
async fn terminal_receipt_and_unobserved_answer_are_distinct() -> anyhow::Result<()> {
    Fixture {
        repeat: Some("done"),
        ..Fixture::new(vec![text("foreign"), end("completed")])
    }
    .check(RETRY, 0, RECEIPT)
    .await?;
    Fixture {
        repeat: Some("sending"),
        ..Fixture::new(vec![
            change(OWN, "sending", true),
            text("observed"),
            end("completed"),
        ])
    }
    .check(RETRY, 0, &format!("{RECEIPT}observed\n{FINISH}"))
    .await?;
    Fixture {
        repeat: Some("sending"),
        ..Fixture::new(vec![
            text("tail"),
            end("completed"),
            change(OWN, "done", false),
        ])
    }
    .check(RETRY, 1, RECEIPT)
    .await?;
    Fixture::new(vec![
        change(OWN, "done", false),
        text("foreign"),
        end("completed"),
    ])
    .check(SEND, 1, "")
    .await?;
    Fixture::new(vec![
        change(OWN, "cancelled", false),
        text("foreign"),
        end("completed"),
    ])
    .check(SEND, 1, "")
    .await
}

#[tokio::test]
async fn reports_failures_and_stream_loss() -> anyhow::Result<()> {
    Fixture::new(vec![
        change(OWN, "queued", false),
        json!({"event":"engine.notice","data":{"level":"warning","message":"lost","missed_session_events":true}}),
    ])
    .check(SEND, 1, "")
    .await?;
    Fixture::new(vec![
        change(OWN, "sending", true),
        text("mine"),
        end("failed"),
        change(OWN, "done", false),
    ])
    .check(SEND, 1, "mine\n-- failed in 1.0 s, session fixture\n")
    .await?;
    Fixture {
        missing: 1,
        ..Fixture::new(vec![
            change(OWN, "sending", true),
            text("incomplete"),
            end("completed"),
        ])
    }
    .check(SEND, 1, "")
    .await?;
    Fixture {
        disconnect: true,
        ..Fixture::new(vec![change(OWN, "sending", true), text("partial")])
    }
    .check(SEND, 1, "partial")
    .await
}
