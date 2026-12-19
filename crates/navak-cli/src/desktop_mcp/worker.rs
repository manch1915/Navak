//! A private, lazy MCP worker in the same Windows job as the session's stdio adapter.
use anyhow::{Context as _, ensure};
use navak_desktop::stdio::{IDLE_STOP, MAX_FRAME};
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::{Instant, timeout},
};

pub(super) struct Worker {
    _lifetime: navak_win::job::Job,
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    pub(super) idle_at: Instant,
    next_id: u32,
}

impl Worker {
    pub(super) async fn start(session: &str) -> anyhow::Result<Self> {
        // Inherit the session job and the same engine pipe. The engine independently
        // classifies this new OS peer before it can access any application.
        let lifetime = navak_win::job::Job::new()?;
        let mut child = Command::from(navak_win::spawn::command(std::env::current_exe()?))
            .args([
                "--no-autostart",
                "desktop-mcp",
                "--session",
                session,
                "--worker",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        // The owned Child keeps its process object and PID alive throughout assignment.
        let pid = child.id().context("desktop worker PID unavailable")?;
        lifetime.assign_pid(pid)?;
        let mut worker = Self {
            _lifetime: lifetime,
            input: child
                .stdin
                .take()
                .context("desktop worker stdin unavailable")?,
            output: BufReader::new(
                child
                    .stdout
                    .take()
                    .context("desktop worker stdout unavailable")?,
            ),
            child,
            idle_at: Instant::now() + IDLE_STOP,
            next_id: 2,
        };
        timeout(Duration::from_secs(5), worker.initialize()).await??;
        Ok(worker)
    }

    pub(super) fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn initialize(&mut self) -> anyhow::Result<()> {
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"navak-desktop-adapter","version":env!("CARGO_PKG_VERSION")}
        }});
        self.send(&init).await?;
        let reply = self.reply(1).await?;
        ensure!(
            reply["result"]["serverInfo"]["name"] == "navak-desktop",
            "invalid desktop worker"
        );
        self.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await
    }

    async fn send(&mut self, message: &Value) -> anyhow::Result<()> {
        let mut frame = serde_json::to_vec(message)?;
        ensure!(
            frame.len() < MAX_FRAME,
            "desktop worker frame exceeds limit"
        );
        frame.push(b'\n');
        self.input.write_all(&frame).await?;
        self.input.flush().await?;
        Ok(())
    }

    async fn reply(&mut self, expected_id: u32) -> anyhow::Result<Value> {
        let mut line = Vec::new();
        (&mut self.output)
            .take(MAX_FRAME as u64 + 1)
            .read_until(b'\n', &mut line)
            .await?;
        ensure!(
            line.len() <= MAX_FRAME && line.last() == Some(&b'\n'),
            "invalid desktop worker frame"
        );
        let reply: Value = serde_json::from_slice(&line)?;
        ensure!(
            reply["jsonrpc"] == "2.0"
                && reply["id"] == expected_id
                && (reply.get("result").is_some() ^ reply.get("error").is_some()),
            "unexpected desktop worker reply"
        );
        Ok(reply)
    }

    pub(super) async fn call(&mut self, params: &Value) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).context("desktop request IDs exhausted")?;
        // Owner consent can outlive the idle interval. Reading a window or listing apps
        // already has a shorter deadline in IPC. Do not retire a worker mid-operation.
        let seconds = if params["name"] == "desktop_request_access" {
            135
        } else {
            35
        };
        let reply = timeout(Duration::from_secs(seconds), async {
            self.send(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params}))
                .await?;
            self.reply(id).await
        })
        .await??;
        self.idle_at = Instant::now() + IDLE_STOP;
        Ok(reply)
    }

    /// The caller closed while an operation was still pending: release its engine peer now.
    pub(super) async fn abort(mut self) {
        let _ = self.child.kill().await;
    }

    pub(super) async fn stop(mut self) {
        drop(self.input);
        if !matches!(
            timeout(Duration::from_millis(1500), self.child.wait()).await,
            Ok(Ok(_))
        ) {
            let _ = self.child.kill().await;
        }
    }
}
