//! The stand-in engine's MCP gateway and process snapshot, for the
//! right-hand panel: `mcp.status`, `mcp.calls`, `mcp.restart`, `mcp.stop`,
//! `mcp.release`, `resources.snapshot`, `sessions.sleep` and
//! `sessions.kill`.
//!
//! Six made-up servers in every state; a restart takes `--mcp-restart-ms`
//! (3 000 by default) between `starting` and `running`, as a slow `npx`
//! server would. Each call that changes something prints an `MCP op=` or a
//! `RES op=` line, each snapshot a `RES snapshot n=` line: a check counts
//! them. Names of servers and processes only, never a message.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_core::mcp::{
    CallKind, CallOutcome, CallRecord, Policy, QueuedCall, ServerName, ServerState, ServerStatus,
};
use navak_core::model::{
    JobAccounting, KillOutcome, ProcessInfo, ResourceTotals, SessionId, SessionResources,
    SessionState,
};
use navak_ipc::{
    Event, EventBus, McpImport, McpImportAction, McpImportSummary, McpImportedServer,
    McpNotImported, McpSecretName, McpServerResources, McpStatus, Reply, ResourceSnapshot,
    RpcError,
};

use super::{Data, now_ms};

const MB: u64 = 1024 * 1024;

fn name(text: &str) -> ServerName {
    // The names below are valid; a bad one would be a bug of this file.
    ServerName::new(text).unwrap_or_else(|_| unreachable!("server names here are valid"))
}

/// A fixed Claude Code import preview for the panel shot. The stand-in
/// never reads a configuration file or accepts a confirmed import.
pub(crate) fn import_preview(import: &McpImport) -> Result<Reply, RpcError> {
    if !import.dry_run || !import.claude_code || import.preview_token.is_some() {
        return Err(RpcError::bad_request(
            "only the Claude Code preview is available",
        ));
    }
    let docs = name("catalog-search");
    let browser = name("browser-claude");
    let github = name("github");
    Ok(Reply::McpImport(McpImportSummary {
        dry_run: true,
        preview_token: Some("fixture-preview-only".into()),
        found: vec![docs.clone(), browser.clone(), github.clone()],
        added: vec![docs.clone(), browser.clone()],
        skipped: vec![github.clone()],
        secrets: vec![McpSecretName {
            server: docs.clone(),
            name: "Authorization".into(),
        }],
        servers: vec![
            McpImportedServer {
                name: docs,
                source_name: "catalog-search".into(),
                origin: ".claude.json".into(),
                transport: "http".into(),
                profiles: vec!["default".into()],
                action: McpImportAction::Added,
                secrets: vec!["Authorization".into()],
            },
            McpImportedServer {
                name: browser,
                source_name: "browser".into(),
                origin: "portal/.mcp.json".into(),
                transport: "stdio".into(),
                profiles: vec!["claude-portal".into()],
                action: McpImportAction::Renamed,
                secrets: Vec::new(),
            },
            McpImportedServer {
                name: github,
                source_name: "github".into(),
                origin: ".claude.json".into(),
                transport: "http".into(),
                profiles: vec!["default".into()],
                action: McpImportAction::Present,
                secrets: Vec::new(),
            },
        ],
        not_imported: vec![McpNotImported {
            name: "archive".into(),
            origin: "portal/.mcp.json".into(),
            reason: "Unsupported transport: websocket".into(),
        }],
        profiles: vec!["claude-portal".into(), "default".into()],
        ..McpImportSummary::default()
    }))
}

fn server(text: &str, state: ServerState, policy: Policy) -> ServerStatus {
    ServerStatus {
        name: name(text),
        state,
        policy,
        pid: None,
        tool_count: Some(4),
        in_flight: 0,
        queued: 0,
        restarts: 0,
        last_error: None,
        last_used_at: None,
        catalog_cached: true,
        lease_holder: None,
        queue: Vec::new(),
        next_attempt_at: None,
        calls: Some(0),
        errors: Some(0),
        last_error_at: None,
        memory: None,
    }
}

/// The gateway's servers and the snapshot's counters.
pub(crate) struct Gateway {
    servers: Mutex<Vec<ServerStatus>>,
    restart_after: Duration,
    snapshots: AtomicU64,
    /// Sessions killed or put to sleep: they have no processes any more.
    stopped: Mutex<Vec<SessionId>>,
}

impl Gateway {
    /// Six servers: running, waiting for a call, held, in back-off and failed.
    pub(crate) fn new(restart_after: Duration) -> Self {
        let now = now_ms();
        let mut context7 = server("context7", ServerState::Running, Policy::Parallel);
        context7.pid = Some(7_001);
        context7.calls = Some(42);
        context7.errors = Some(1);
        context7.tool_count = Some(2);
        let github = server("github", ServerState::Stopped, Policy::Parallel);
        let mut browser = server("browser", ServerState::Running, Policy::Exclusive);
        browser.pid = Some(7_003);
        browser.lease_holder = Some("anonymous".to_owned());
        browser.queued = 1;
        browser.queue = vec![QueuedCall {
            client: "fake-session".to_owned(),
            since: now - 4_000,
        }];
        let postgres = server("postgres", ServerState::Running, Policy::Serial);
        let mut docs = server("docs-search", ServerState::Backoff, Policy::Parallel);
        docs.next_attempt_at = Some(now + 60_000);
        docs.last_error = Some("connection closed".to_owned());
        docs.restarts = 2;
        let mut telegram = server("telegram", ServerState::Failed, Policy::Exclusive);
        telegram.last_error = Some("start: handshake timed out".to_owned());
        telegram.errors = Some(3);
        let mut servers = vec![context7, github, browser, postgres, docs, telegram];
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            servers: Mutex::new(servers),
            restart_after,
            snapshots: AtomicU64::new(0),
            stopped: Mutex::new(Vec::new()),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Vec<ServerStatus>) -> T) -> T {
        f(&mut self.servers.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn set_state(&self, bus: &EventBus, server: &ServerName, state: ServerState) {
        self.with(|servers| {
            if let Some(row) = servers.iter_mut().find(|row| &row.name == server) {
                row.state = state;
                row.next_attempt_at = None;
                if state == ServerState::Running {
                    row.pid = Some(7_100);
                    row.last_error = None;
                } else {
                    row.pid = None;
                }
            }
        });
        bus.publish(&Event::McpServerState {
            server: server.clone(),
            state,
        });
    }

    fn known(&self, server: &ServerName) -> Result<(), RpcError> {
        if self.with(|servers| servers.iter().any(|row| &row.name == server)) {
            Ok(())
        } else {
            Err(RpcError::new(
                navak_ipc::ErrorCode::NotFound,
                format!("no server {}", server.as_str()),
            ))
        }
    }

    /// Configuration matching the fixture's status rows, for the MCP toolbar and editor.
    pub(crate) fn config(&self) -> Reply {
        use navak_core::mcp::{ServerSpec, Transport};
        let profiles = super::switches::profiles();
        let servers = self.with(|rows| {
            rows.iter()
                .map(|row| {
                    let transport = Transport::Http {
                        url: format!("http://127.0.0.1:1/{}/mcp", row.name),
                        headers: Default::default(),
                        secret_headers: Vec::new(),
                    };
                    let mut spec = ServerSpec::new(row.name.clone(), transport);
                    spec.policy = row.policy;
                    spec
                })
                .collect()
        });
        Reply::McpConfig(navak_ipc::McpConfigView {
            servers,
            profiles: profiles
                .profiles
                .into_iter()
                .filter(|p| p.name != "all")
                .collect(),
            default_profile: profiles.default_profile,
            fingerprint: "fixture".into(),
            config_error: None,
            held: Vec::new(),
        })
    }

    /// `mcp.status`, with the memory of running servers.
    pub(crate) fn status(&self) -> Reply {
        let servers = self.with(|servers| {
            servers
                .iter()
                .cloned()
                .map(|mut row| {
                    if row.state == ServerState::Running {
                        row.memory = Some(ResourceTotals::of(&self.server_processes(&row)));
                    }
                    row
                })
                .collect()
        });
        Reply::McpStatus(McpStatus {
            address: Some("http://127.0.0.1:47000".to_owned()),
            servers,
            config_error: None,
            ..Default::default()
        })
    }

    /// `mcp.calls` of one server: a few made-up calls, one failed.
    pub(crate) fn calls(&self, server: Option<&ServerName>, limit: u32) -> Reply {
        let server = server.cloned().unwrap_or_else(|| name("context7"));
        let now = now_ms();
        let calls = (0..limit.min(6))
            .map(|n| CallRecord {
                at: now - i64::from(n) * 30_000,
                server: server.clone(),
                kind: CallKind::Tool,
                name: Some(["search", "fetch", "list"][n as usize % 3].to_owned()),
                client: Some("fake-session".to_owned()),
                queue_ms: 0,
                duration_ms: 120 + u64::from(n) * 40,
                outcome: if n == 2 {
                    CallOutcome::ToolError
                } else {
                    CallOutcome::Ok
                },
                error: (n == 2).then(|| "tool error".to_owned()),
            })
            .collect();
        Reply::McpCalls(calls)
    }

    /// `mcp.restart`: `starting`, a pause, `running`.
    pub(crate) async fn restart(
        &self,
        bus: &EventBus,
        server: &ServerName,
    ) -> Result<Reply, RpcError> {
        self.known(server)?;
        println!("MCP op=restart server={}", server.as_str());
        self.set_state(bus, server, ServerState::Starting);
        tokio::time::sleep(self.restart_after).await;
        self.with(|servers| {
            if let Some(row) = servers.iter_mut().find(|row| &row.name == server) {
                row.restarts += 1;
                row.calls = Some(0);
                row.errors = Some(0);
            }
        });
        self.set_state(bus, server, ServerState::Running);
        println!("MCP op=restarted server={}", server.as_str());
        Ok(Reply::Done)
    }

    /// `mcp.stop`.
    pub(crate) fn stop(&self, bus: &EventBus, server: &ServerName) -> Result<Reply, RpcError> {
        self.known(server)?;
        println!("MCP op=stop server={}", server.as_str());
        self.set_state(bus, server, ServerState::Stopped);
        Ok(Reply::Done)
    }

    /// `mcp.release`.
    pub(crate) fn release(
        &self,
        bus: &EventBus,
        server: &ServerName,
        client: &str,
    ) -> Result<Reply, RpcError> {
        self.known(server)?;
        let held = self.with(|servers| {
            let row = servers.iter_mut().find(|row| &row.name == server)?;
            if row.lease_holder.as_deref() != Some(client) {
                return Some(false);
            }
            row.lease_holder = None;
            Some(true)
        });
        let held = held.unwrap_or(false);
        println!("MCP op=release server={} held={held}", server.as_str());
        if held {
            let queue = self.with(|servers| {
                servers
                    .iter()
                    .find(|row| &row.name == server)
                    .map(|row| row.queue.clone())
                    .unwrap_or_default()
            });
            bus.publish(&Event::McpServerQueue {
                server: server.clone(),
                holder: None,
                queue,
            });
        }
        Ok(Reply::Flag(held))
    }

    fn server_processes(&self, row: &ServerStatus) -> Vec<ProcessInfo> {
        let pid = row.pid.unwrap_or(7_000);
        vec![
            process(pid, 4, "node.exe", 38, now_ms() as u64 / 50 % 10_000),
            process(pid + 1, pid, "conhost.exe", 6, 10),
        ]
    }

    /// `resources.snapshot`: two or three processes per living session.
    pub(crate) fn snapshot(&self, data: &Arc<Mutex<Data>>) -> Reply {
        let n = self.snapshots.fetch_add(1, Ordering::Relaxed) + 1;
        let started = std::time::Instant::now();
        let stopped = self
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let ticks = now_ms() as u64 / 100;
        let sessions: Vec<SessionResources> = data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .summaries
            .iter()
            .filter(|summary| summary.state.has_process() && !stopped.contains(&summary.id))
            .take(40)
            .enumerate()
            .map(|(index, summary)| {
                let root = 10_000 + index as u32 * 10;
                let busy = summary.state == SessionState::Active;
                let cpu = if busy { ticks * 3 } else { ticks / 20 };
                let mut processes = vec![
                    process(root, 4, "claude.exe", 180 + index as u64 * 7 % 60, cpu),
                    process(root + 1, root, "conhost.exe", 9, 20),
                ];
                if index % 3 == 0 {
                    processes.push(process(root + 2, root, "node.exe", 64, cpu / 4));
                }
                SessionResources {
                    session_id: summary.id.clone(),
                    job: Some(JobAccounting {
                        cpu_time_ms: cpu + 500,
                        active_processes: processes.len() as u32,
                        total_processes: processes.len() as u32 + 1,
                    }),
                    processes,
                }
            })
            .collect();
        let mcp: Vec<McpServerResources> = self.with(|servers| {
            servers
                .iter()
                .filter(|row| row.state == ServerState::Running)
                .map(|row| McpServerResources {
                    server: row.name.clone(),
                    processes: self.server_processes(row),
                })
                .collect()
        });
        let engine = process(4, 1, "navak-engine.exe", 14, ticks / 50);
        let mut total = ResourceTotals::of(std::iter::once(&engine));
        for session in &sessions {
            total.add(&session.totals());
        }
        for server in &mcp {
            total.add(&server.totals());
        }
        println!("RES snapshot n={n} sessions={}", sessions.len());
        Reply::Resources(ResourceSnapshot {
            engine,
            sessions,
            mcp,
            total: Some(total),
            taken_at: Some(now_ms()),
            took_us: Some(started.elapsed().as_micros() as u64 + 7_000),
            system_processes: Some(410),
        })
    }

    /// `sessions.sleep` and `sessions.kill`: the session loses its
    /// processes and its row says it sleeps.
    pub(crate) fn end_session(
        &self,
        bus: &EventBus,
        data: &Arc<Mutex<Data>>,
        session: &SessionId,
        kill: bool,
    ) -> Result<Reply, RpcError> {
        let mut data = data.lock().unwrap_or_else(PoisonError::into_inner);
        data.revision += 1;
        let revision = data.revision;
        let Some(summary) = data.summaries.iter_mut().find(|s| &s.id == session) else {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::NotFound,
                format!("no session {}", session.0),
            ));
        };
        let had = summary.state.has_process();
        summary.state = SessionState::Asleep;
        let changed = summary.clone();
        drop(data);
        self.stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(session.clone());
        println!(
            "RES op={} session={} had_process={had}",
            if kill { "kill" } else { "sleep" },
            session.0
        );
        bus.publish(&Event::SummaryChanged {
            revision,
            summary: Box::new(changed),
        });
        Ok(if kill {
            Reply::Killed(if had {
                KillOutcome::Killed
            } else {
                KillOutcome::NotRunning
            })
        } else {
            Reply::Done
        })
    }
}

fn process(pid: u32, parent: u32, name: &str, memory_mb: u64, cpu_ms: u64) -> ProcessInfo {
    ProcessInfo {
        pid,
        parent_pid: parent,
        name: name.to_owned(),
        working_set_bytes: memory_mb * MB * 3 / 2,
        private_bytes: memory_mb * MB,
        private_working_set_bytes: Some(memory_mb * MB),
        cpu_time_ms: Some(cpu_ms),
        created_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_import_fixture_only_serves_a_preview() {
        let mut import = McpImport {
            dry_run: true,
            claude_code: true,
            ..Default::default()
        };
        let Ok(Reply::McpImport(summary)) = import_preview(&import) else {
            panic!("the scene needs a preview");
        };
        assert!(summary.dry_run && !summary.added.is_empty());
        assert!(summary.preview_token.is_some());
        import.dry_run = false;
        assert!(import_preview(&import).is_err());
        import.preview_token = summary.preview_token;
        assert!(import_preview(&import).is_err());
    }
}
