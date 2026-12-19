//! Tables and short forms printed by the engine commands. Pure functions, so
//! the format is unit-tested; the commands only print.

use std::collections::HashMap;
use std::fmt::Write as _;

use navak_core::model::{
    KillOutcome, ProcessInfo, ProjectId, QueueItem, QueueStatus, ResourceTotals, SessionId,
    SessionResources, SessionSummary, Timestamp,
};
use navak_ipc::{EngineStatus, ResourceSnapshot};
use navak_ipc::{Event, SessionRuntime};

use crate::session_list::{TITLE_CHARS, one_line};
pub(crate) use crate::session_list::{age, short_id, state_label, state_name, table};

/// Longest message text shown in the queue table.
const QUEUE_TEXT_CHARS: usize = 70;

/// `812 KB`, `23.4 MB`, `1.20 GB`.
pub(crate) fn bytes(n: u64) -> String {
    const KB: f64 = 1024.0;
    let n = n as f64;
    if n < KB * KB {
        format!("{:.0} KB", n / KB)
    } else if n < KB * KB * KB {
        format!("{:.1} MB", n / KB / KB)
    } else {
        format!("{:.2} GB", n / KB / KB / KB)
    }
}

fn queue_status_name(status: QueueStatus) -> &'static str {
    match status {
        QueueStatus::Queued => "queued",
        QueueStatus::Sending => "sending",
        QueueStatus::Done => "done",
        QueueStatus::Interrupted => "interrupted",
        QueueStatus::Cancelled => "cancelled",
    }
}

/// One line explaining why a queue does not move, or `None` when it does.
pub(crate) fn queue_runtime_line(id: &SessionId, runtime: &SessionRuntime) -> Option<String> {
    let short = short_id(id);
    match (runtime.queue_paused, runtime.waiting_for_slot) {
        (true, _) => Some(format!(
            "{short}: the queue is paused; the next message or `navak queue {short} resume` starts it again"
        )),
        (false, true) => Some(format!(
            "{short}: waiting for a free process slot; it starts when another session sleeps"
        )),
        (false, false) if runtime.limit_paused => {
            let until = runtime
                .limit_hold
                .and_then(|hold| hold.resume_at)
                .map(|at| format!(" (about {})", crate::schedule::utc(at)))
                .unwrap_or_default();
            Some(format!(
                "{short}: the agent's subscription limit is almost used up; the queue goes on by itself when it resets{until} (`navak limits`)"
            ))
        }
        (false, false) => None,
    }
}

/// One row per summary: id, state, marks, age, project and title.
///
/// Marks: `P` pinned, `A` archived, `*` a finished turn not seen yet.
pub(crate) fn summaries_table(
    rows: &[SessionSummary],
    projects: &HashMap<ProjectId, String>,
    now: Timestamp,
) -> String {
    let rows: Vec<[String; 6]> = rows
        .iter()
        .map(|s| summary_cells(s, projects, now))
        .collect();
    table(
        ["ID", "STATE", "MARKS", "ACTIVE", "PROJECT", "TITLE"],
        &rows,
    )
}

fn summary_cells(
    s: &SessionSummary,
    projects: &HashMap<ProjectId, String>,
    now: Timestamp,
) -> [String; 6] {
    let mut marks = String::new();
    for (on, mark) in [
        (s.pinned, 'P'),
        (s.archived, 'A'),
        (s.attention.is_some(), '*'),
    ] {
        if on {
            marks.push(mark);
        }
    }
    [
        short_id(&s.id).to_owned(),
        state_label(s.state, None),
        if marks.is_empty() {
            "-".to_owned()
        } else {
            marks
        },
        age(now, s.last_activity_at),
        projects.get(&s.project_id).cloned().unwrap_or_default(),
        if s.title.trim().is_empty() {
            "(untitled)".to_owned()
        } else {
            one_line(&s.title, TITLE_CHARS)
        },
    ]
}

/// A line for a change of the session list, or `None` for other events and
/// for changes already contained in a list read at `seen` revision.
pub(crate) fn summary_event_line(
    event: &Event,
    seen: u64,
    projects: &HashMap<ProjectId, String>,
    now: Timestamp,
) -> Option<String> {
    match event {
        Event::SummaryChanged { revision, summary } if *revision > seen => {
            let cells = summary_cells(summary, projects, now);
            Some(format!("changed  {}", cells.join("  ")))
        }
        Event::SummaryRemoved {
            revision,
            session_id,
        } if *revision > seen => Some(format!("removed  {}", short_id(session_id))),
        Event::SummaryReset { revision } if *revision > seen => Some(format!(
            "reset    the list changed broadly (revision {revision}); run `navak summaries` again"
        )),
        _ => None,
    }
}

/// Number, position, status and text of each message.
pub(crate) fn queue_table(items: &[QueueItem]) -> String {
    let rows: Vec<[String; 4]> = items
        .iter()
        .map(|item| {
            [
                item.id.0.to_string(),
                if item.status == QueueStatus::Queued {
                    item.position.to_string()
                } else {
                    "-".to_owned()
                },
                if item.delivery.is_steer() {
                    format!("{}*", queue_status_name(item.status))
                } else {
                    queue_status_name(item.status).to_owned()
                },
                one_line(&item.text, QUEUE_TEXT_CHARS),
            ]
        })
        .collect();
    table(["#", "POS", "STATUS", "TEXT"], &rows)
}

/// `#12 queued at 2: text`
pub(crate) fn queue_item_line(item: &QueueItem) -> String {
    let position = if item.status == QueueStatus::Queued {
        format!(" at {}", item.position)
    } else {
        String::new()
    };
    let attached = match item.attachments.len() {
        0 => String::new(),
        1 => " [+1 attachment]".to_owned(),
        n => format!(" [+{n} attachments]"),
    };
    let steer = if item.delivery.is_steer() {
        " (into the turn)"
    } else {
        ""
    };
    format!(
        "#{} {}{steer}{position}: {}{attached}",
        item.id.0,
        queue_status_name(item.status),
        one_line(&item.text, QUEUE_TEXT_CHARS)
    )
}

/// The engine's process and every session's tree, with totals.
pub(crate) fn ps_table(snapshot: &ResourceSnapshot, titles: &HashMap<SessionId, String>) -> String {
    let mut rows: Vec<[String; 7]> = Vec::new();
    rows.push(process_row("engine", &snapshot.engine, ""));
    let mut computed = ResourceTotals::default();
    computed.add_process(&snapshot.engine);
    for session in &snapshot.sessions {
        let title = titles
            .get(&session.session_id)
            .map(|t| one_line(t, 40))
            .unwrap_or_default();
        let totals = session.totals();
        // The job counts processes that already exited too, so its time is preferred.
        let cpu = session
            .job
            .map_or(totals.cpu_time_ms, |job| job.cpu_time_ms);
        rows.push(group_row(
            short_id(&session.session_id),
            &format!("{} processes {title}", session.processes.len()),
            &totals,
            cpu,
        ));
        for process in &session.processes {
            rows.push(process_row("", process, "  "));
        }
        computed.add(&totals);
    }
    for server in &snapshot.mcp {
        let totals = server.totals();
        rows.push(group_row(
            "mcp",
            &format!("{} processes {}", server.processes.len(), server.server),
            &totals,
            totals.cpu_time_ms,
        ));
        for process in &server.processes {
            rows.push(process_row("", process, "  "));
        }
        computed.add(&totals);
    }
    // An engine older than 1.11 sends no total.
    let total = snapshot.total.unwrap_or(computed);
    rows.push(group_row(
        "total",
        &format!("{} processes", total.processes),
        &total,
        total.cpu_time_ms,
    ));
    let mut out = table(
        [
            "SESSION",
            "PID",
            "NAME",
            "WORKING SET",
            "PRIVATE WS",
            "PRIVATE",
            "CPU",
        ],
        &rows,
    );
    if let (Some(took_us), Some(listed)) = (snapshot.took_us, snapshot.system_processes) {
        let _ = write!(
            out,
            "\nsnapshot of {listed} system processes took {}.{} ms\n",
            took_us / 1000,
            (took_us % 1000) / 100
        );
    }
    out
}

fn group_row(label: &str, name: &str, totals: &ResourceTotals, cpu_ms: u64) -> [String; 7] {
    [
        label.to_owned(),
        String::new(),
        name.to_owned(),
        bytes(totals.working_set_bytes),
        bytes(totals.private_working_set_bytes),
        bytes(totals.private_bytes),
        cpu_time(Some(cpu_ms)),
    ]
}

fn process_row(label: &str, process: &ProcessInfo, indent: &str) -> [String; 7] {
    [
        label.to_owned(),
        process.pid.to_string(),
        format!("{indent}{}", process.name),
        bytes(process.working_set_bytes),
        process
            .private_working_set_bytes
            .map_or_else(|| "-".to_owned(), bytes),
        bytes(process.private_bytes),
        cpu_time(process.cpu_time_ms),
    ]
}

/// Processor time as seconds with one decimal; `-` when unknown.
fn cpu_time(ms: Option<u64>) -> String {
    ms.map_or_else(
        || "-".to_owned(),
        |ms| format!("{}.{}s", ms / 1000, (ms % 1000) / 100),
    )
}

/// What `navak kill` reports.
pub(crate) fn kill_text(short: &str, outcome: KillOutcome) -> String {
    match outcome {
        KillOutcome::Killed => {
            format!("{short}: processes killed; the session is asleep and the queue paused")
        }
        KillOutcome::NotRunning => format!("{short}: no process was running; nothing changed"),
        KillOutcome::StartCancelled => {
            format!("{short}: the start was cancelled before a process ran; the queue is paused")
        }
    }
}

/// What `navak engine prepare-update` reports once the engine saved everything.
pub(crate) fn update_ready_text(ready: &navak_ipc::UpdateReady) -> String {
    let mut out = String::from("the engine saved everything and is exiting\n");
    let list = |ids: &[navak_core::model::SessionId]| {
        ids.iter().map(short_id).collect::<Vec<_>>().join(", ")
    };
    if !ready.interrupted.is_empty() {
        let _ = writeln!(
            out,
            "turns stopped when the wait ran out: {}",
            list(&ready.interrupted)
        );
    }
    if !ready.not_asleep.is_empty() {
        let _ = writeln!(
            out,
            "not put to sleep in time (their processes end with the engine): {}",
            list(&ready.not_asleep)
        );
    }
    out
}

/// `engine status` in human form.
pub(crate) fn status_text(status: &EngineStatus, resources: Option<&ResourceSnapshot>) -> String {
    let mut out = String::new();
    let uptime = age(i64::try_from(status.uptime_ms).unwrap_or(i64::MAX), 0);
    let _ = writeln!(
        out,
        "engine {} running, pid {}, up {uptime}",
        status.engine_version, status.pid
    );
    if status.session_service == Some(false) {
        if let Some(problem) = status
            .agent_cli
            .as_ref()
            .and_then(|agent| agent.problem.as_deref())
        {
            let _ = writeln!(out, "{problem}");
        } else {
            let _ = writeln!(out, "session service unavailable");
        }
        return out;
    }
    let c = status.sessions;
    let _ = writeln!(
        out,
        "sessions: {} active, {} idle, {} waking, {} asleep, {} failed",
        c.active, c.idle, c.waking, c.asleep, c.failed
    );
    let limits = match (status.max_interactive, status.max_background) {
        (Some(i), Some(b)) => format!("{i} interactive + {b} background"),
        _ => status.live_process_limit.to_string(),
    };
    let idle = status
        .idle_sleep_secs
        .map(|s| {
            format!(
                ", sleep after {} idle",
                age(i64::try_from(s * 1000).unwrap_or(0), 0)
            )
        })
        .unwrap_or_default();
    let _ = writeln!(out, "live processes: at most {limits}{idle}");
    if let Some(cli) = &status.agent_cli {
        match (&cli.path, &cli.problem) {
            (_, Some(problem)) => {
                let _ = writeln!(out, "agent CLI: PROBLEM: {problem}");
            }
            (Some(path), None) => {
                let _ = writeln!(out, "agent CLI: {path}");
            }
            (None, None) => {}
        }
    }
    if let Some(resources) = resources {
        let sessions: u64 = resources
            .sessions
            .iter()
            .map(SessionResources::working_set_bytes)
            .sum();
        let _ = writeln!(
            out,
            "memory: engine {} working set, {} private; sessions {} in {} live",
            bytes(resources.engine.working_set_bytes),
            bytes(resources.engine.private_bytes),
            bytes(sessions),
            resources.sessions.len()
        );
    }
    out
}

/// Why a prefix does not name exactly one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrefixError {
    /// Nothing starts with it.
    NotFound(String),
    /// More than one session starts with it; up to five of them.
    Ambiguous {
        prefix: String,
        count: usize,
        examples: Vec<String>,
    },
}

impl std::fmt::Display for PrefixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(prefix) => write!(f, "no session id starts with {prefix:?}"),
            Self::Ambiguous {
                prefix,
                count,
                examples,
            } => write!(
                f,
                "{prefix:?} is ambiguous: {count} sessions start with it ({}); type more characters",
                examples.join(", ")
            ),
        }
    }
}

impl std::error::Error for PrefixError {}

/// The one id in `ids` that starts with `prefix` (ignoring letter case).
pub(crate) fn match_prefix<'a>(
    ids: impl IntoIterator<Item = &'a SessionId>,
    prefix: &str,
) -> Result<SessionId, PrefixError> {
    let wanted = prefix.trim().to_ascii_lowercase();
    let matches: Vec<&SessionId> = ids
        .into_iter()
        .filter(|id| id.as_str().to_ascii_lowercase().starts_with(&wanted))
        .collect();
    match matches.as_slice() {
        [] => Err(PrefixError::NotFound(prefix.to_owned())),
        [one] => Ok((*one).clone()),
        many => Err(PrefixError::Ambiguous {
            prefix: prefix.to_owned(),
            count: many.len(),
            examples: many
                .iter()
                .take(5)
                .map(|id| short_id(id).to_owned())
                .collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use crate::session_list::sessions_table;
    use navak_core::model::{AgentKind, QueueItemId, SessionClass, SessionOrigin};
    use navak_core::model::{Session, SessionState};

    use super::*;

    fn sid(id: &str) -> SessionId {
        SessionId(id.to_owned())
    }

    fn session(id: &str, title: &str) -> Session {
        Session {
            provider: None,
            id: sid(id),
            agent: AgentKind::Claude,
            agent_session_id: None,
            project_id: ProjectId(1),
            cwd: r"C:\work\demo".to_owned(),
            title: title.to_owned(),
            state: SessionState::Idle,
            class: SessionClass::Interactive,
            origin: SessionOrigin::Navak,
            model: None,
            effort: None,
            permission_mode: None,
            transcript_path: None,
            last_error: None,
            failure: None,
            created_at: 0,
            last_activity_at: 0,
            queued: 2,
            mcp_profile: None,
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        }
    }

    fn summary(id: &str) -> SessionSummary {
        SessionSummary {
            provider: None,
            id: sid(id),
            agent: AgentKind::Claude,
            project_id: ProjectId(1),
            title: "Починить сборку".to_owned(),
            state: SessionState::Asleep,
            attention: Some(navak_core::model::Attention {
                reason: navak_core::model::AttentionReason::TurnFinished,
                since: 0,
            }),
            pinned: true,
            archived: false,
            created_at: 0,
            last_activity_at: 0,
            preview: None,
        }
    }

    #[test]
    fn summaries_table_should_show_pin_and_unread_marks() {
        let projects = HashMap::from([(ProjectId(1), "navak".to_owned())]);

        let text = summaries_table(&[summary("0b1d2c3e-1111")], &projects, 1000);

        assert!(
            text.contains("P*") && text.contains("Починить сборку") && text.contains("navak"),
            "{text}"
        );
    }

    #[test]
    fn summary_event_line_should_skip_changes_the_list_already_has() {
        let projects = HashMap::new();
        let event = |revision| Event::SummaryRemoved {
            revision,
            session_id: sid("0b1d2c3e-1111"),
        };

        assert_eq!(
            (
                summary_event_line(&event(5), 5, &projects, 0),
                summary_event_line(&event(6), 5, &projects, 0)
            ),
            (None, Some("removed  0b1d2c3e".to_owned()))
        );
    }

    #[test]
    fn short_id_should_keep_eight_characters() {
        assert_eq!(
            short_id(&sid("0b1d2c3e-aaaa-bbbb-cccc-dddddddddddd")),
            "0b1d2c3e"
        );
    }

    #[test]
    fn age_should_pick_the_largest_whole_unit() {
        let units: Vec<String> = [5, 120, 7200, 3 * 86_400, 30 * 86_400]
            .iter()
            .map(|s| age(s * 1000, 0))
            .collect();

        assert_eq!(units, ["5s", "2m", "2h", "3d", "4w"]);
    }

    #[test]
    fn bytes_should_use_megabytes_in_the_middle_range() {
        assert_eq!(bytes(23 * 1024 * 1024 + 400 * 1024), "23.4 MB");
    }

    #[test]
    fn sessions_table_should_align_columns_and_show_the_project() {
        let projects = HashMap::from([(ProjectId(1), "demo".to_owned())]);
        let sessions = [
            session("0b1d2c3e-1", "Fix the build"),
            session("ffff0000-2", ""),
        ];

        let text = sessions_table(&sessions, &[], &projects, 90_000);

        assert_eq!(
            text,
            "ID        STATE  QUEUED  ACTIVE  PROJECT  TITLE\n\
             0b1d2c3e  idle   2       1m      demo     Fix the build\n\
             ffff0000  idle   2       1m      demo     (untitled)\n"
        );
    }

    #[test]
    fn sessions_table_should_mark_paused_and_waiting_sessions() {
        let projects = HashMap::from([(ProjectId(1), "demo".to_owned())]);
        let sessions = [session("0b1d2c3e-1", "a"), session("ffff0000-2", "b")];
        let runtime = [SessionRuntime {
            session_id: sid("ffff0000-2"),
            queue_paused: true,
            waiting_for_slot: true,
            outbox_unguarded: false,
            limit_paused: false,
            limit_hold: None,
        }];

        let text = sessions_table(&sessions, &runtime, &projects, 90_000);

        assert!(
            text.contains("0b1d2c3e  idle  ") && text.contains("ffff0000  idle (waiting, paused)"),
            "{text}"
        );
    }

    #[test]
    fn queue_runtime_line_should_explain_a_pause_first() {
        let runtime = |queue_paused, waiting_for_slot| SessionRuntime {
            session_id: sid("abcdef12-x"),
            queue_paused,
            waiting_for_slot,
            outbox_unguarded: false,
            limit_paused: false,
            limit_hold: None,
        };

        let lines = [
            queue_runtime_line(&sid("abcdef12-x"), &runtime(true, true)),
            queue_runtime_line(&sid("abcdef12-x"), &runtime(false, true)),
            queue_runtime_line(&sid("abcdef12-x"), &runtime(false, false)),
        ];

        assert!(
            lines[0]
                .as_deref()
                .is_some_and(|l| l.contains("navak queue abcdef12 resume"))
                && lines[1]
                    .as_deref()
                    .is_some_and(|l| l.contains("process slot"))
                && lines[2].is_none(),
            "{lines:?}"
        );
    }

    #[test]
    fn queue_table_should_show_positions_only_for_waiting_messages() {
        let item = |id, status, position| QueueItem {
            id: QueueItemId(id),
            session_id: sid("s"),
            position,
            text: format!("message {id}"),
            status,
            created_at: 0,
            attachments: Vec::new(),
            delivery: navak_core::model::DeliveryMode::AfterTurn,
            delivered_at: None,
            taken_at: None,
        };
        let mut steered = item(3, QueueStatus::Sending, 0);
        steered.delivery = navak_core::model::DeliveryMode::Steer;

        let text = queue_table(&[
            item(1, QueueStatus::Done, 0),
            item(2, QueueStatus::Queued, 0),
            steered,
        ]);

        assert_eq!(
            text,
            "#  POS  STATUS    TEXT\n1  -    done      message 1\n2  0    queued    message 2\n3  -    sending*  message 3\n"
        );
    }

    #[test]
    fn match_prefix_should_find_the_only_match_ignoring_case() {
        let ids = [sid("ab12-x"), sid("cd34-y")];

        assert_eq!(match_prefix(&ids, "AB"), Ok(sid("ab12-x")));
    }

    #[test]
    fn match_prefix_should_report_ambiguity_with_examples() {
        let ids = [sid("ab12aaaa-x"), sid("ab34bbbb-y"), sid("cd56-z")];

        let error = match_prefix(&ids, "ab").unwrap_err();

        assert_eq!(
            error.to_string(),
            "\"ab\" is ambiguous: 2 sessions start with it (ab12aaaa, ab34bbbb); type more characters"
        );
    }

    #[test]
    fn match_prefix_should_report_no_match() {
        assert_eq!(
            match_prefix(&[sid("ab")], "zz"),
            Err(PrefixError::NotFound("zz".to_owned()))
        );
    }

    #[test]
    fn ps_table_should_total_the_engine_and_the_sessions() {
        let process = |pid, ws| ProcessInfo {
            pid,
            parent_pid: 1,
            name: format!("p{pid}.exe"),
            working_set_bytes: ws,
            private_bytes: ws / 2,
            private_working_set_bytes: None,
            cpu_time_ms: None,
            created_at: None,
        };
        let snapshot = ResourceSnapshot {
            engine: process(1, 10 * 1024 * 1024),
            sessions: vec![SessionResources {
                session_id: sid("0b1d2c3e-1"),
                processes: vec![process(2, 20 * 1024 * 1024), process(3, 2 * 1024 * 1024)],
                job: None,
            }],
            mcp: Vec::new(),
            total: None,
            taken_at: None,
            took_us: None,
            system_processes: None,
        };

        let text = ps_table(&snapshot, &HashMap::new());

        assert!(
            text.lines().last().is_some_and(|l| l.starts_with("total")
                && l.contains("32.0 MB")
                && l.contains("16.0 MB")),
            "{text}"
        );
    }

    #[test]
    fn ps_table_should_show_the_fields_of_1_11_and_the_mcp_servers() {
        let process = |pid, ws, cpu| ProcessInfo {
            pid,
            parent_pid: 1,
            name: format!("p{pid}.exe"),
            working_set_bytes: ws,
            private_bytes: ws / 2,
            private_working_set_bytes: Some(ws / 4),
            cpu_time_ms: Some(cpu),
            created_at: None,
        };
        const MB: u64 = 1024 * 1024;
        let session = SessionResources {
            session_id: sid("0b1d2c3e-1"),
            processes: vec![process(2, 20 * MB, 1500)],
            job: Some(navak_core::model::JobAccounting {
                cpu_time_ms: 4200,
                active_processes: 1,
                total_processes: 3,
            }),
        };
        let server = navak_ipc::McpServerResources {
            server: navak_core::mcp::ServerName::new("echo").unwrap(),
            processes: vec![process(5, 8 * MB, 300)],
        };
        let engine = process(1, 12 * MB, 100);
        let mut total = ResourceTotals::default();
        total.add_process(&engine);
        total.add(&session.totals());
        total.add(&server.totals());
        let snapshot = ResourceSnapshot {
            engine,
            sessions: vec![session],
            mcp: vec![server],
            total: Some(total),
            taken_at: Some(1),
            took_us: Some(2345),
            system_processes: Some(600),
        };

        let text = ps_table(&snapshot, &HashMap::new());

        let expected = [
            "SESSION   PID  NAME              WORKING SET  PRIVATE WS  PRIVATE  CPU",
            "engine    1    p1.exe            12.0 MB      3.0 MB      6.0 MB   0.1s",
            "0b1d2c3e       1 processes       20.0 MB      5.0 MB      10.0 MB  4.2s",
            "          2      p2.exe          20.0 MB      5.0 MB      10.0 MB  1.5s",
            "mcp            1 processes echo  8.0 MB       2.0 MB      4.0 MB   0.3s",
            "          5      p5.exe          8.0 MB       2.0 MB      4.0 MB   0.3s",
            "total          3 processes       40.0 MB      10.0 MB     20.0 MB  1.9s",
            "",
            "snapshot of 600 system processes took 2.3 ms",
        ]
        .join("\n");
        assert_eq!(text.trim_end(), expected);
    }

    #[test]
    fn kill_text_should_say_what_happened_in_each_case() {
        assert_eq!(
            [
                KillOutcome::Killed,
                KillOutcome::NotRunning,
                KillOutcome::StartCancelled
            ]
            .map(|outcome| kill_text("0b1d2c3e", outcome)),
            [
                "0b1d2c3e: processes killed; the session is asleep and the queue paused",
                "0b1d2c3e: no process was running; nothing changed",
                "0b1d2c3e: the start was cancelled before a process ran; the queue is paused",
            ]
        );
    }

    #[test]
    fn a_limit_hold_should_be_marked_and_explained() {
        let runtime = SessionRuntime {
            session_id: sid("abcdef12-x"),
            queue_paused: false,
            waiting_for_slot: false,
            outbox_unguarded: false,
            limit_paused: true,
            limit_hold: None,
        };

        let label = state_label(SessionState::Idle, Some(&runtime));
        let line = queue_runtime_line(&sid("abcdef12-x"), &runtime);

        assert_eq!(label, "idle (limit)");
        assert!(
            line.as_deref().is_some_and(|l| l.contains("navak limits")),
            "{line:?}"
        );
    }

    #[test]
    fn a_limit_hold_with_its_end_should_say_when_the_queue_goes_on() {
        let runtime = SessionRuntime {
            session_id: sid("abcdef12-x"),
            queue_paused: false,
            waiting_for_slot: false,
            outbox_unguarded: false,
            limit_paused: true,
            limit_hold: Some(navak_ipc::LimitHold {
                agent: navak_core::model::AgentKind::Codex,
                resume_at: Some(1_765_000_000_000),
            }),
        };

        let line = queue_runtime_line(&sid("abcdef12-x"), &runtime).unwrap_or_default();

        assert!(line.contains("(about 2025-12-06 05:46 UTC)"), "{line}");
    }
}
