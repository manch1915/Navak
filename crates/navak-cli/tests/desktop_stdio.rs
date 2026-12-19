//! The stock CLI must keep the agent's stdio stream usable after retiring its worker.
#![cfg(windows)]

use anyhow::{Context as _, ensure};
use navak_win::pipe_peer::PeerProcess;
use serde_json::{Value, json};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    process::{ChildStdin, ChildStdout, Command},
    sync::mpsc,
    time::{sleep, timeout},
};

const SESSION: &str = "desktop-stdio-test";
static NEXT_PIPE: AtomicU32 = AtomicU32::new(0);

enum Seen {
    Connected(PeerProcess),
    Tool,
}

async fn reply_to_peer(server: NamedPipeServer, events: &mpsc::Sender<Seen>) -> anyhow::Result<()> {
    let peer = PeerProcess::of_pipe_client(&server)?;
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();
    let mut peer = Some(peer);
    while let Some(line) = lines.next_line().await? {
        let req: Value = serde_json::from_str(&line)?;
        let result = match req["method"].as_str() {
            Some("hello") => {
                events
                    .send(Seen::Connected(peer.take().context("duplicate hello")?))
                    .await?;
                json!({"protocol_version":{"major":1,"minor":78},"engine_version":"fixture","pid":1})
            }
            Some("desktop.apps") => {
                ensure!(req["params"]["session_id"] == SESSION);
                events.send(Seen::Tool).await?;
                json!({"apps":[]})
            }
            other => anyhow::bail!("unexpected engine method {other:?}"),
        };
        let mut frame = serde_json::to_vec(&json!({"id":req["id"],"result":result}))?;
        frame.push(b'\n');
        write.write_all(&frame).await?;
    }
    Ok(())
}

async fn request(
    input: &mut ChildStdin,
    output: &mut BufReader<ChildStdout>,
    req: Value,
) -> anyhow::Result<Value> {
    let mut frame = serde_json::to_vec(&req)?;
    frame.push(b'\n');
    input.write_all(&frame).await?;
    response(output, &req["id"]).await
}

async fn response(output: &mut BufReader<ChildStdout>, id: &Value) -> anyhow::Result<Value> {
    let mut line = String::new();
    timeout(Duration::from_secs(15), output.read_line(&mut line)).await??;
    let msg: Value = serde_json::from_str(&line)?;
    ensure!(
        &msg["id"] == id && msg["error"].is_null(),
        "unexpected MCP reply"
    );
    Ok(msg["result"].clone())
}

async fn connected(events: &mut mpsc::Receiver<Seen>) -> anyhow::Result<PeerProcess> {
    match events.recv().await {
        Some(Seen::Connected(peer)) => Ok(peer),
        _ => anyhow::bail!("missing pipe peer"),
    }
}

async fn stopped(peer: &PeerProcess) -> anyhow::Result<()> {
    timeout(Duration::from_secs(12), async {
        while peer.is_running()? {
            sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

fn start_adapter(dir: &std::path::Path, pipe: &str) -> anyhow::Result<tokio::process::Child> {
    let mut command = navak_win::spawn::command(env!("CARGO_BIN_EXE_navak"));
    command.env_clear().current_dir(dir);
    for name in ["SystemRoot", "WINDIR", "SystemDrive"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for name in [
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
        command.env(name, dir);
    }
    command
        .env("NAVAK_PIPE", pipe)
        .args(["--no-autostart", "desktop-mcp", "--session", SESSION]);
    Ok(Command::from(command)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?)
}

async fn scenario(idle: bool) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let pipe = format!(
        r"\\.\pipe\navak-desktop-idle-{}-{}",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    );
    let first = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe)?;
    let (tx, mut events) = mpsc::channel(8);
    let name = pipe.clone();
    let fixture = tokio::spawn(async move {
        let mut listener = first;
        // The adapter only negotiates the version. Every worker opens its own pipe.
        let expected = if idle { 3 } else { 2 };
        for _ in 0..expected {
            listener.connect().await?;
            let next = ServerOptions::new().create(&name)?;
            reply_to_peer(listener, &tx).await?;
            listener = next;
        }
        Ok::<_, anyhow::Error>(())
    });
    let mut adapter = start_adapter(dir.path(), &pipe)?;
    let mut input = adapter.stdin.take().context("missing adapter stdin")?;
    let mut output = BufReader::new(adapter.stdout.take().context("missing adapter stdout")?);
    let caller = connected(&mut events).await?;
    ensure!(Some(caller.pid()) == adapter.id());
    let list = |id| json!({"jsonrpc":"2.0","id":id,"method":"tools/list"});
    let call = |id| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"desktop_apps","arguments":{}}});
    let catalog = request(&mut input, &mut output, list(1)).await?;
    ensure!(
        catalog["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["name"] == "desktop_apps"))
    );
    ensure!(events.try_recv().is_err());
    let answer = request(&mut input, &mut output, call(2)).await?;
    ensure!(
        answer["content"][0]["text"]
            .as_str()
            .is_some_and(|s| s.contains("\"apps\":[]"))
    );
    ensure!(answer.get("isError").is_none());
    let worker = connected(&mut events).await?;
    ensure!(
        worker.pid() != caller.pid()
            && worker.is_running()?
            && matches!(events.recv().await, Some(Seen::Tool))
    );
    let last = if idle {
        sleep(Duration::from_secs(80)).await;
        ensure!(worker.is_running()?);
        ensure!(request(&mut input, &mut output, list(3)).await? == catalog);
        // A partial next frame and a catalog probe must not reset the 120-second timer.
        let next = serde_json::to_vec(&call(4))?;
        input.write_all(&next[..12]).await?;
        timeout(Duration::from_secs(55), async {
            while worker.is_running()? {
                sleep(Duration::from_millis(100)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        ensure!(caller.is_running()?);
        input.write_all(&next[12..]).await?;
        input.write_all(b"\n").await?;
        ensure!(response(&mut output, &json!(4)).await? == answer);
        let again = connected(&mut events).await?;
        ensure!(again.pid() != worker.pid() && matches!(events.recv().await, Some(Seen::Tool)));
        again
    } else {
        ensure!(request(&mut input, &mut output, call(3)).await? == answer);
        ensure!(matches!(events.recv().await, Some(Seen::Tool)));
        worker
    };
    drop(input);
    ensure!(adapter.wait().await?.success());
    stopped(&last).await?;
    fixture.await??;
    Ok(())
}

#[tokio::test]
async fn catalog_is_lazy_and_two_calls_share_one_authenticated_worker_connection()
-> anyhow::Result<()> {
    timeout(Duration::from_secs(35), scenario(false)).await?
}

#[tokio::test]
#[ignore = "uses the production 120-second idle interval"]
async fn worker_exits_after_idle_and_the_same_open_stream_starts_another() -> anyhow::Result<()> {
    timeout(Duration::from_secs(165), scenario(true)).await?
}

#[derive(Clone, Copy, Debug)]
enum End {
    HalfClose,
    BothClosed,
    AdapterKilled,
    ExplicitCancel,
    ReplyLost,
}

async fn pending_consent(end: End) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let pipe = format!(
        r"\\.\pipe\navak-desktop-close-{}-{}",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    );
    let listener = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe)?;
    let other = pipe.clone();
    let (ready, pending) = tokio::sync::oneshot::channel();
    let (resume, resumed) = tokio::sync::oneshot::channel();
    let fixture = tokio::spawn(async move {
        listener.connect().await?;
        let next = ServerOptions::new().create(&other)?;
        let (tx, mut events) = mpsc::channel(2);
        reply_to_peer(listener, &tx).await?;
        let adapter = connected(&mut events).await?;
        next.connect().await?;
        let peer = PeerProcess::of_pipe_client(&next)?;
        ensure!(peer.pid() != adapter.pid() && peer.image_path()? == adapter.image_path()?);
        let mut channel = BufReader::new(next);
        let mut line = String::new();
        channel.read_line(&mut line).await?;
        let hello: Value = serde_json::from_str(&line)?;
        ensure!(hello["method"] == "hello");
        let result =
            json!({"protocol_version":{"major":1,"minor":78},"engine_version":"fixture","pid":1});
        async fn send(
            channel: &mut BufReader<NamedPipeServer>,
            id: &Value,
            result: Value,
        ) -> anyhow::Result<()> {
            let mut frame = serde_json::to_vec(&json!({"id":id,"result":result}))?;
            frame.push(b'\n');
            channel.get_mut().write_all(&frame).await?;
            Ok(())
        }
        send(&mut channel, &hello["id"], result).await?;
        line.clear();
        channel.read_line(&mut line).await?;
        let call: Value = serde_json::from_str(&line)?;
        ensure!(
            call["method"] == "desktop.request_access" && call["params"]["session_id"] == SESSION
        );
        ready
            .send(peer)
            .map_err(|_| anyhow::anyhow!("fixture caller closed"))?;
        if matches!(end, End::ReplyLost) {
            return Ok::<(), anyhow::Error>(());
        }
        if matches!(end, End::HalfClose) {
            resumed.await?;
            send(
                &mut channel,
                &call["id"],
                json!({"target":"fixture-target","level":"view"}),
            )
            .await?;
        }
        // No replay is permitted while the first request is pending or after cancellation.
        line.clear();
        ensure!(channel.read_line(&mut line).await? == 0);
        Ok(())
    });
    let mut adapter = start_adapter(dir.path(), &pipe)?;
    let outer = navak_win::job::Job::new()?;
    let parent = PeerProcess::open(adapter.id().context("adapter id")?)?;
    // The adapter Child retains the original process handle until the test ends.
    outer.assign_pid(parent.pid())?;
    let mut input = adapter.stdin.take().context("adapter stdin")?;
    let mut output = BufReader::new(adapter.stdout.take().context("adapter stdout")?);
    let mut frame = serde_json::to_vec(
        &json!({"jsonrpc":"2.0","id":"pending","method":"tools/call","params":{"name":"desktop_request_access","arguments":{"process_id":std::process::id(),"level":"view"}}}),
    )?;
    frame.push(b'\n');
    input.write_all(&frame).await?;
    let worker = pending.await?;
    ensure!(outer.contains(&worker)? && worker.pid() != parent.pid());
    match end {
        End::HalfClose => {
            drop(input);
            resume
                .send(())
                .map_err(|_| anyhow::anyhow!("fixture closed"))?;
            let result = response(&mut output, &json!("pending")).await?;
            ensure!(
                result
                    == json!({"content":[{"type":"text","text":"Granted view · target fixture-target"}]})
            );
            ensure!(adapter.wait().await?.success());
        }
        End::BothClosed => {
            drop(input);
            drop(output);
            ensure!(adapter.wait().await?.success());
        }
        End::AdapterKilled => {
            adapter.kill().await?;
        }
        End::ExplicitCancel => {
            input.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":\"pending\"}}\n").await?;
            let mut line = String::new();
            output.read_line(&mut line).await?;
            let reply: Value = serde_json::from_str(&line)?;
            ensure!(reply["id"] == "pending" && reply["error"]["code"] == -32800);
            drop(input);
            ensure!(adapter.wait().await?.success());
        }
        End::ReplyLost => {
            let result = response(&mut output, &json!("pending")).await?;
            ensure!(result["isError"] == true);
            drop(input);
            ensure!(adapter.wait().await?.success());
        }
    }
    fixture.await??;
    stopped(&worker).await?;
    Ok(())
}

#[tokio::test]
async fn pending_consent_survives_half_close_and_ends_on_disconnect_or_cancellation()
-> anyhow::Result<()> {
    for end in [
        End::HalfClose,
        End::BothClosed,
        End::AdapterKilled,
        End::ExplicitCancel,
        End::ReplyLost,
    ] {
        timeout(Duration::from_secs(35), pending_consent(end))
            .await?
            .with_context(|| format!("consent case {end:?}"))?;
    }
    Ok(())
}
