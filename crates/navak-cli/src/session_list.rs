//! Arguments and display shared by the local session-list clients.
use anyhow::bail;
use clap::{Args, ValueEnum};
use navak_core::model::{
    Project, ProjectId, Session, SessionId, SessionOrigin, SessionState, Timestamp,
};
use navak_ipc::{ListSessions, SessionPage, SessionRuntime};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};
#[derive(Args, Debug, Clone)]
pub(crate) struct SessionsArgs {
    /// Only sessions of this project (its name or path).
    #[arg(long)]
    pub(crate) project: Option<String>,
    /// Only sessions in this state.
    #[arg(long, value_enum)]
    pub(crate) state: Option<StateArg>,
    /// Only sessions created through Navak or imported from history.
    #[arg(long, value_enum)]
    pub(crate) origin: Option<OriginArg>,
    /// Only sessions whose title contains this text.
    #[arg(long)]
    pub(crate) query: Option<String>,
    /// Only archived sessions (by default they are left out).
    #[arg(long)]
    pub(crate) archived: bool,
    /// Only the session of this conversation of its agent (the agent's own id, as
    /// `navak search` prints it), archived or not.
    #[arg(long, conflicts_with = "archived")]
    pub(crate) agent_session_id: Option<String>,
    /// How many sessions to show.
    #[arg(long, default_value_t = 20)]
    pub(crate) limit: u32,
    /// Show every matching session.
    #[arg(long, conflicts_with = "limit")]
    pub(crate) all: bool,
    /// Print the page as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateArg {
    Asleep,
    Waking,
    Active,
    Idle,
    Failed,
}

impl From<StateArg> for SessionState {
    fn from(state: StateArg) -> Self {
        match state {
            StateArg::Asleep => Self::Asleep,
            StateArg::Waking => Self::Waking,
            StateArg::Active => Self::Active,
            StateArg::Idle => Self::Idle,
            StateArg::Failed => Self::Failed,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OriginArg {
    Navak,
    Imported,
}

impl From<OriginArg> for SessionOrigin {
    fn from(origin: OriginArg) -> Self {
        match origin {
            OriginArg::Navak => Self::Navak,
            OriginArg::Imported => Self::Imported,
        }
    }
}

/// Characters of a session id shown in tables.
pub(crate) const SHORT_ID: usize = 8;
/// Longest title shown in the sessions table.
pub(crate) const TITLE_CHARS: usize = 60;
/// The first [`SHORT_ID`] characters of an id.
pub(crate) fn short_id(id: &SessionId) -> &str {
    let text = id.as_str();
    text.char_indices()
        .nth(SHORT_ID)
        .map_or(text, |(end, _)| &text[..end])
}

/// `45s`, `12m`, `3h`, `5d`, `14w` since `then`.
pub(crate) fn age(now: Timestamp, then: Timestamp) -> String {
    let seconds = (now - then).max(0) / 1000;
    match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s if s < 14 * 86_400 => format!("{}d", s / 86_400),
        s => format!("{}w", s / (7 * 86_400)),
    }
}

/// The lower-case name of a state, as the protocol spells it.
pub(crate) fn state_name(state: SessionState) -> &'static str {
    match state {
        SessionState::Asleep => "asleep",
        SessionState::Waking => "waking",
        SessionState::Active => "active",
        SessionState::Idle => "idle",
        SessionState::Failed => "failed",
    }
}

/// The state as the sessions table shows it: the state name, plus why the
/// queue may not move (`paused`, `waiting` for a process slot).
pub(crate) fn state_label(state: SessionState, runtime: Option<&SessionRuntime>) -> String {
    let mut marks = Vec::new();
    if let Some(runtime) = runtime {
        if runtime.waiting_for_slot {
            marks.push("waiting");
        }
        if runtime.queue_paused {
            marks.push("paused");
        }
        if runtime.limit_paused {
            marks.push("limit");
        }
    }
    if marks.is_empty() {
        state_name(state).to_owned()
    } else {
        format!("{} ({})", state_name(state), marks.join(", "))
    }
}

/// Short id, state, queued count, age of last activity, project and title.
/// `runtime` lists the sessions whose queue is paused or that wait for a slot.
pub(crate) fn sessions_table(
    sessions: &[Session],
    runtime: &[SessionRuntime],
    projects: &HashMap<ProjectId, String>,
    now: Timestamp,
) -> String {
    let rows: Vec<[String; 6]> = sessions
        .iter()
        .map(|s| {
            [
                short_id(&s.id).to_owned(),
                state_label(s.state, runtime.iter().find(|r| r.session_id == s.id)),
                s.queued.to_string(),
                age(now, s.last_activity_at),
                projects.get(&s.project_id).cloned().unwrap_or_default(),
                if s.title.trim().is_empty() {
                    "(untitled)".to_owned()
                } else {
                    one_line(&s.title, TITLE_CHARS)
                },
            ]
        })
        .collect();
    table(
        ["ID", "STATE", "QUEUED", "ACTIVE", "PROJECT", "TITLE"],
        &rows,
    )
}

/// Left-aligned columns separated by two spaces, header first.
pub(crate) fn table<const N: usize>(header: [&str; N], rows: &[[String; N]]) -> String {
    let mut widths = header.map(|h| h.chars().count());
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    let mut line = |cells: Vec<&str>| {
        let mut text = String::new();
        for (i, (cell, width)) in cells.iter().zip(widths).enumerate() {
            if i + 1 == N {
                text.push_str(cell);
            } else {
                let _ = write!(text, "{cell:<width$}  ");
            }
        }
        out.push_str(text.trim_end());
        out.push('\n');
    };
    line(header.to_vec());
    for row in rows {
        line(row.iter().map(String::as_str).collect());
    }
    out
}

/// Shortens `text` to one line of at most `max` characters, marking the cut with `...`.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let kept: String = flat.chars().take(max.saturating_sub(3)).collect();
    format!("{kept}...")
}

pub(crate) fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// The project named `wanted`: its name or its path, ignoring letter case.
pub(crate) fn find_project(projects: &[Project], wanted: &str) -> anyhow::Result<ProjectId> {
    let by_path: Vec<&Project> = projects
        .iter()
        .filter(|p| p.path.eq_ignore_ascii_case(wanted))
        .collect();
    let candidates = if by_path.is_empty() {
        projects
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case(wanted))
            .collect()
    } else {
        by_path
    };
    match candidates.as_slice() {
        [] => bail!("no project named {wanted:?}"),
        [one] => Ok(one.id),
        many => bail!(
            "{} projects are named {wanted:?}; give the path instead: {}",
            many.len(),
            many.iter()
                .map(|p| p.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub(crate) fn filter(args: SessionsArgs, projects: &[Project]) -> anyhow::Result<ListSessions> {
    let project_id = args
        .project
        .as_ref()
        .map(|wanted| find_project(projects, wanted))
        .transpose()?;
    Ok(ListSessions {
        project_id,
        state: args.state.map(Into::into),
        class: None,
        origin: args.origin.map(Into::into),
        query: args.query,
        id_prefix: None,
        // A conversation's session is found wherever it is, archive included.
        archived: args.agent_session_id.is_none().then_some(args.archived),
        agent_session_id: args.agent_session_id,
        limit: if args.all { u32::MAX } else { args.limit },
        offset: 0,
    })
}

pub(crate) fn print_page(
    page: SessionPage,
    projects: Vec<Project>,
    json: bool,
) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&page)?);
        return Ok(());
    }
    let names = projects.into_iter().map(|p| (p.id, p.name)).collect();
    print!(
        "{}",
        sessions_table(&page.sessions, &page.runtime, &names, now_ms())
    );
    if (page.sessions.len() as u64) < page.total {
        println!(
            "{} of {} sessions; --limit N or --all shows more",
            page.sessions.len(),
            page.total
        );
    }
    Ok(())
}
