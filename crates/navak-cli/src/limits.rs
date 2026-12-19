//! `navak limits`: the agents' subscription limits as the engine last saw them, for
//! checking `limits.get` by hand.

use std::fmt::Write as _;
use std::process::ExitCode;

use navak_core::limits::{LimitState, LimitWindow};
use navak_core::model::{AgentKind, Timestamp};
use navak_ipc::{AgentLimits, Client, LimitsView};

use crate::commands::print_json;
use crate::format::{age, table};

/// `navak limits [--json]`.
pub(crate) async fn limits(client: &Client, json: bool) -> anyhow::Result<ExitCode> {
    let view = client.limits_get().await?;
    if json {
        print_json(&view)?;
    } else {
        print!("{}", limits_text(&view));
    }
    Ok(ExitCode::SUCCESS)
}

fn agent_name(agent: AgentKind) -> &'static str {
    agent.as_str()
}

fn state_name(state: LimitState) -> &'static str {
    match state {
        LimitState::Normal => "normal",
        LimitState::Warning => "warning",
        LimitState::Paused => "paused",
    }
}

fn window_name(window: &LimitWindow) -> String {
    match window {
        LimitWindow::FiveHour => "5 hours".to_owned(),
        LimitWindow::Week => "week".to_owned(),
        LimitWindow::Other(name) => name.clone(),
    }
}

/// A time ahead of `now`: `in 3h`, or `now` once it has passed.
fn until(now: Timestamp, at: Timestamp) -> String {
    if at <= now {
        "now".to_owned()
    } else {
        format!("in {}", age(at, now))
    }
}

/// One block per agent: its state and hold, then a table of its windows.
pub(crate) fn limits_text(view: &LimitsView) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "warn at {}%, pause at {}%{}",
        view.warn_percent,
        view.pause_percent,
        if view.pause_queue {
            ""
        } else {
            " (queues are never held)"
        }
    );
    if view.accounts.is_empty() {
        out.push_str("No agent has reported its limits yet.\n");
        return out;
    }
    for limits in &view.accounts {
        out.push('\n');
        out.push_str(&agent_text(view.now, limits));
    }
    out
}

fn agent_text(now: Timestamp, limits: &AgentLimits) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "{}: {}",
        agent_name(limits.agent),
        state_name(limits.state)
    );
    if limits.queue_held {
        out.push_str(", queued messages wait");
        match limits.resume_at {
            Some(at) => {
                let _ = write!(out, " until {}", until(now, at));
            }
            None => out.push_str(" until fresh data shows room"),
        }
    }
    out.push('\n');
    if let Some(rejection) = &limits.rejection {
        let _ = writeln!(
            out,
            "refused: {}",
            rejection
                .window
                .as_ref()
                .map_or_else(|| "a limit".to_owned(), window_name)
        );
    }
    let rows: Vec<[String; 5]> = limits
        .windows
        .iter()
        .map(|window| {
            [
                window_name(&window.window),
                window
                    .used
                    .map_or_else(|| "?".to_owned(), |used| format!("{:.0}%", used * 100.0)),
                window.resets_at.map_or_else(
                    || "?".to_owned(),
                    |resets_at| until(now, resets_at.saturating_mul(1000)),
                ),
                format!("{} ago", age(now, window.received_at)),
                if window.current {
                    state_name(window.state).to_owned()
                } else {
                    "reset since".to_owned()
                },
            ]
        })
        .collect();
    if !rows.is_empty() {
        out.push_str(&table(["WINDOW", "USED", "RESETS", "SEEN", "STATE"], &rows));
    }
    out
}

#[cfg(test)]
mod tests {
    use navak_core::limits::LimitSource;
    use navak_ipc::LimitWindowView;

    use super::*;

    const NOW: Timestamp = 1_700_000_000_000;

    fn view(accounts: Vec<AgentLimits>) -> LimitsView {
        LimitsView {
            now: NOW,
            warn_percent: 80,
            pause_percent: 95,
            pause_queue: true,
            accounts,
        }
    }

    #[test]
    fn no_data_should_say_so() {
        assert_eq!(
            limits_text(&view(Vec::new())),
            "warn at 80%, pause at 95%\nNo agent has reported its limits yet.\n"
        );
    }

    #[test]
    fn a_held_agent_should_say_until_when_and_show_ages() {
        let text = limits_text(&view(vec![AgentLimits {
            provider: None,
            agent: AgentKind::Codex,
            profile: navak_ipc::LIMITS_PROFILE.to_owned(),
            state: LimitState::Paused,
            queue_held: true,
            resume_at: Some(NOW + 2 * 3_600_000),
            windows: vec![LimitWindowView {
                window: LimitWindow::FiveHour,
                used: Some(0.96),
                resets_at: Some(NOW / 1000 + 7140),
                source: LimitSource::StreamEvent,
                received_at: NOW - 90_000,
                age_ms: 90_000,
                current: true,
                state: LimitState::Paused,
            }],
            rejection: None,
        }]));

        assert!(
            text.contains("codex: paused, queued messages wait until in 2h"),
            "{text}"
        );
        assert!(text.contains("96%") && text.contains("1m ago"), "{text}");
    }

    #[test]
    fn a_window_that_reset_should_not_show_its_old_state() {
        let text = agent_text(
            NOW,
            &AgentLimits {
                provider: None,
                agent: AgentKind::Claude,
                profile: navak_ipc::LIMITS_PROFILE.to_owned(),
                state: LimitState::Normal,
                queue_held: false,
                resume_at: None,
                windows: vec![LimitWindowView {
                    window: LimitWindow::Week,
                    used: Some(1.0),
                    resets_at: Some(NOW / 1000 - 10),
                    source: LimitSource::StreamEvent,
                    received_at: NOW - 86_400_000,
                    age_ms: 86_400_000,
                    current: false,
                    state: LimitState::Normal,
                }],
                rejection: None,
            },
        );

        assert!(
            text.contains("reset since") && text.contains("now"),
            "{text}"
        );
    }
}
