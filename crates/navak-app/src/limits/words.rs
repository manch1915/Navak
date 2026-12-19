//! The limits in words: local times, "in N min", ages, the gauge, the
//! queue's line. Pure functions, tested without a window.

use jiff::tz::TimeZone;
use navak_core::limits::LimitWindow;
use navak_core::model::{AgentKind, Timestamp};

use super::strings::LimitsStrings;
use super::{AccountRow, Gauge, LimitHold, Thresholds, Tone, WindowRow, percent};
use crate::engine::ActionError;
use crate::i18n::Strings;

/// The agent's short name.
pub fn agent(s: &LimitsStrings, agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => s.agent_claude,
        AgentKind::Codex => s.agent_codex,
        AgentKind::Other(id) => id.as_str(),
    }
}

/// The window's name; one this build does not know by its own name, with
/// the underscores of its id as spaces.
pub fn window_name(s: &LimitsStrings, window: &LimitWindow) -> String {
    match window {
        LimitWindow::FiveHour => s.five_hour.to_owned(),
        LimitWindow::Week => s.week.to_owned(),
        LimitWindow::Other(name) => name.replace('_', " "),
    }
}

/// `at` on the local clock: `14:30` today, `06.12 14:30` another day.
pub fn clock(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let (Ok(at), Ok(now)) = (
        jiff::Timestamp::from_millisecond(at),
        jiff::Timestamp::from_millisecond(now),
    ) else {
        return String::from("—");
    };
    let at = tz.to_datetime(at);
    let time = format!("{:02}:{:02}", at.hour(), at.minute());
    if at.date() == tz.to_datetime(now).date() {
        time
    } else {
        format!("{:02}.{:02} {time}", at.day(), at.month())
    }
}

/// A span of milliseconds in words, rounded up to the minute: "in 1 h 20
/// min" never promises earlier than the clock says.
pub fn span(s: &LimitsStrings, ms: i64) -> String {
    if ms < 60_000 {
        return s.under_minute.to_owned();
    }
    let minutes = ms.saturating_add(59_999) / 60_000;
    let (days, hours, mins) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    if days > 0 {
        s.days
            .replace("{d}", &days.to_string())
            .replace("{h}", &hours.to_string())
    } else if hours > 0 {
        s.hours
            .replace("{h}", &hours.to_string())
            .replace("{m}", &mins.to_string())
    } else {
        s.minutes.replace("{n}", &mins.to_string())
    }
}

/// An age, rounded down: a value 90 s old was updated "1 min" ago.
pub fn age(s: &LimitsStrings, age_ms: i64) -> String {
    if age_ms < 60_000 {
        return s.updated_now.to_owned();
    }
    let floored = age_ms / 60_000 * 60_000;
    // `span` rounds up; a whole number of minutes stays as it is.
    s.updated.replace("{age}", &span(s, floored))
}

/// The status bar's text of a gauge.
pub fn gauge(s: &LimitsStrings, gauge: &Gauge, now: Timestamp, tz: &TimeZone) -> String {
    let name = agent(s, gauge.agent);
    let with_profile = gauge
        .profile
        .as_ref()
        .map(|profile| format!("{name} · {profile}"));
    let name = with_profile.as_deref().unwrap_or(name);
    match (gauge.tone, gauge.resume_at) {
        (Tone::Paused, Some(at)) if at > now => s
            .gauge_paused_until
            .replace("{agent}", name)
            .replace("{time}", &clock(at, now, tz)),
        (Tone::Paused, _) => s.gauge_paused.replace("{agent}", name),
        _ => match gauge.percent {
            Some(percent) => s
                .gauge
                .replace("{agent}", name)
                .replace("{percent}", &percent.to_string()),
            None => s.gauge_unknown.replace("{agent}", name),
        },
    }
}

/// The account's state in words.
pub fn state(s: &LimitsStrings, row: &AccountRow) -> &'static str {
    match row.tone {
        Tone::Normal => s.state_normal,
        Tone::Warning => s.state_warning,
        Tone::Paused if row.queue_held => s.state_held,
        Tone::Paused => s.state_paused_not_held,
    }
}

/// How much of a window is used.
pub fn used(s: &LimitsStrings, window: &WindowRow) -> String {
    match window.used {
        Some(share) => s.used.replace("{percent}", &percent(share).to_string()),
        None => s.used_unknown.to_owned(),
    }
}

/// When a window resets, or that it already has.
pub fn reset(s: &LimitsStrings, window: &WindowRow, now: Timestamp, tz: &TimeZone) -> String {
    if !window.current {
        return s.reset_passed.to_owned();
    }
    match window.resets_at {
        Some(at) => s
            .resets
            .replace("{time}", &clock(at, now, tz))
            .replace("{left}", &span(s, at.saturating_sub(now))),
        None => s.resets_unknown.to_owned(),
    }
}

/// When a held queue goes on; nothing while it is not held.
pub fn resume(
    s: &LimitsStrings,
    row: &AccountRow,
    now: Timestamp,
    tz: &TimeZone,
) -> Option<String> {
    if !row.queue_held {
        return None;
    }
    Some(match row.resume_at {
        Some(at) if at > now => s
            .resume_at
            .replace("{time}", &clock(at, now, tz))
            .replace("{left}", &span(s, at - now)),
        _ => s.resume_on_data.to_owned(),
    })
}

/// When the agent's values come.
pub fn note(s: &LimitsStrings, of: AgentKind) -> &'static str {
    match of {
        AgentKind::Claude => s.claude_note,
        AgentKind::Codex => s.codex_note,
        AgentKind::Other(_) => "",
    }
}

/// The thresholds in words.
pub fn thresholds(s: &LimitsStrings, thresholds: Thresholds) -> String {
    if thresholds.pause_queue {
        s.thresholds
            .replace("{warn}", &thresholds.warn.to_string())
            .replace("{pause}", &thresholds.pause.to_string())
    } else {
        s.thresholds_no_pause
            .replace("{warn}", &thresholds.warn.to_string())
    }
}

/// The line of a queue held by a limit.
pub fn hold(s: &LimitsStrings, hold: LimitHold, now: Timestamp, tz: &TimeZone) -> String {
    let name = agent(s, hold.agent);
    match hold.resume_at {
        Some(at) if at > now => s
            .hold_until
            .replace("{time}", &clock(at, now, tz))
            .replace("{agent}", name),
        _ => s.hold_open.replace("{agent}", name),
    }
}

/// A failed read in words.
pub fn failed(strings: &Strings, error: ActionError) -> String {
    strings.limits.failed.replace(
        "{reason}",
        crate::side_panel::view::reason(&strings.panels, error),
    )
}
