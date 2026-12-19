//! The history search in words: a hit's line, the state of the index, the
//! filters and what went wrong.

use jiff::tz::TimeZone;
use navak_core::model::{AgentKind, Timestamp};
use navak_ipc::{SearchHit, SearchRole, SearchStatus};

use super::strings::HistorySearchStrings;
use super::{Filters, Notice, Period};
use crate::engine::ActionError;
use crate::i18n::Strings;
use crate::outbox::visible;

/// The agent's name.
pub fn agent_name(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "Claude Code",
        AgentKind::Codex => "Codex",
        AgentKind::Other(id) => id.as_str(),
    }
}

/// Who wrote the place.
pub fn role_text(s: &HistorySearchStrings, role: SearchRole) -> &'static str {
    let at = match role {
        SearchRole::User => 0,
        SearchRole::Assistant => 1,
        SearchRole::ToolCall => 2,
        SearchRole::ToolOutput => 3,
        SearchRole::Other => 4,
    };
    s.roles[at]
}

/// The period's name.
pub fn period_text(s: &HistorySearchStrings, period: Period) -> &'static str {
    let at = match period {
        Period::All => 0,
        Period::Today => 1,
        Period::Week => 2,
        Period::Month => 3,
    };
    s.periods[at]
}

/// The last part of a folder's path, its name in the list.
pub fn folder_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let name = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    visible(if name.is_empty() { trimmed } else { name })
}

/// A moment by the local clock: today and yesterday by name, other days by
/// date.
pub fn local_time(
    s: &HistorySearchStrings,
    at: Timestamp,
    now: Timestamp,
    tz: &TimeZone,
) -> String {
    let (Ok(at), Ok(now)) = (
        jiff::Timestamp::from_millisecond(at),
        jiff::Timestamp::from_millisecond(now),
    ) else {
        return String::from("—");
    };
    let at = tz.to_datetime(at);
    let today = tz.to_datetime(now).date();
    let time = format!("{:02}:{:02}", at.hour(), at.minute());
    let day = at.date();
    if day == today {
        return s.today.replace("{time}", &time);
    }
    if today.yesterday().is_ok_and(|d| d == day) {
        return s.yesterday.replace("{time}", &time);
    }
    if day.year() == today.year() {
        format!("{:02}.{:02} {time}", day.day(), day.month())
    } else {
        format!("{:02}.{:02}.{} {time}", day.day(), day.month(), day.year())
    }
}

/// The line under a hit's excerpt: project, agent, role, tool, time.
pub fn hit_meta(
    s: &HistorySearchStrings,
    hit: &SearchHit,
    now: Timestamp,
    tz: &TimeZone,
) -> String {
    let project = if hit.project.trim().is_empty() {
        s.no_project.to_owned()
    } else {
        folder_name(&hit.project)
    };
    let mut parts = vec![
        project,
        agent_name(hit.agent).to_owned(),
        role_text(s, hit.role).to_owned(),
    ];
    if let Some(tool) = hit.tool.as_deref().filter(|t| !t.is_empty()) {
        parts.push(visible(tool));
    }
    parts.push(local_time(s, hit.time, now, tz));
    parts.join(" · ")
}

/// The state of the index worth a line, or `None` when it is ready.
pub fn index_text(
    s: &HistorySearchStrings,
    status: &SearchStatus,
    building: bool,
) -> Option<String> {
    if !status.enabled {
        return None;
    }
    if let Some(why) = &status.error {
        return Some(s.index_error.replace("{why}", &visible(why)));
    }
    if status.indexing || (building && status.open) {
        return Some(
            s.building
                .replace("{files}", &status.files.to_string())
                .replace("{documents}", &status.documents.to_string()),
        );
    }
    (!status.open).then(|| s.opening.to_owned())
}

/// A failed query in words.
pub fn failed_text(strings: &Strings, error: ActionError) -> String {
    let s = &strings.history_search;
    match error {
        ActionError::Unknown => s.failed_unsure.to_owned(),
        other => s.failed.replace(
            "{reason}",
            crate::side_panel::view::reason(&strings.panels, other),
        ),
    }
}

/// A notice in words.
pub fn notice_text(s: &HistorySearchStrings, notice: Notice) -> &'static str {
    match notice {
        Notice::RebuildStarted => s.rebuild_started,
        Notice::OpenedNearest => s.opened_nearest,
        Notice::NotInList => s.not_in_list,
    }
}

/// The value of each filter in words: agent, project, tool, period.
pub fn filter_values(s: &HistorySearchStrings, filters: &Filters) -> [String; 4] {
    [
        filters
            .agent
            .map_or_else(|| s.any.to_owned(), |a| agent_name(a).to_owned()),
        filters
            .project
            .as_deref()
            .map_or_else(|| s.any.to_owned(), folder_name),
        filters
            .tool
            .as_deref()
            .map_or_else(|| s.any.to_owned(), visible),
        period_text(s, filters.period).to_owned(),
    ]
}

/// How many hits show of all.
pub fn counted(s: &HistorySearchStrings, shown: usize, total: u64) -> String {
    s.counted
        .replace("{shown}", &shown.to_string())
        .replace("{total}", &total.to_string())
}
