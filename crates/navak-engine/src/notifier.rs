//! Desktop notifications about sessions nobody is watching.
//!
//! The decision is a pure function ([`notification_for`]) so it is tested
//! without showing anything; [`Notifier::show`] does the slow part (reading
//! the title, the blocking toast call) on its own task, so a notification can
//! never hold up event delivery, and its failure is only logged.

use std::path::Path;

use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{SessionId, SessionState};
use navak_notify::{Kind, MAX_BODY_CHARS, Notification, truncate};
use navak_sessions::{ManagerEvent, SessionManager};

/// A notification decided on, before its title is known. `body` is whole and not yet
/// masked: [`Notifier::show`] masks, then cuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pending {
    pub(crate) session_id: SessionId,
    pub(crate) kind: Kind,
    pub(crate) body: String,
}

/// Whether `event` deserves a notification, given whether a client watches
/// the session. A user interrupt does not: the user caused it.
pub(crate) fn notification_for(event: &ManagerEvent, watched: bool) -> Option<Pending> {
    if watched {
        return None;
    }
    let (session_id, kind, body) = match event {
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::TurnCompleted(summary),
        } => match summary.outcome {
            TurnOutcome::Completed => (
                session_id,
                Kind::TurnCompleted,
                summary
                    .result
                    .clone()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| "The turn is complete.".to_owned()),
            ),
            TurnOutcome::Failed => (
                session_id,
                Kind::Failed,
                summary
                    .result
                    .clone()
                    .or_else(|| summary.terminal_reason.clone())
                    .unwrap_or_else(|| "The turn failed.".to_owned()),
            ),
            TurnOutcome::Interrupted => return None,
        },
        ManagerEvent::StateChanged {
            session_id,
            state: SessionState::Failed,
            last_error,
        } => (
            session_id,
            Kind::Failed,
            last_error
                .clone()
                .unwrap_or_else(|| "The session failed.".to_owned()),
        ),
        _ => return None,
    };
    Some(Pending {
        session_id: session_id.clone(),
        kind,
        body,
    })
}

/// `text` as a toast shows it: masked (the rules and the known values), then cut to
/// `max_chars`. A toast is drawn by the system, outside the window that masks the feed,
/// and masking before the cut leaves no piece of a value the mask no longer finds.
pub(crate) fn toast_text(
    masking: &crate::secrets::Masking,
    text: &str,
    max_chars: usize,
) -> String {
    truncate(&masking.mask(text), max_chars)
}

/// Shows notifications when enabled.
#[derive(Debug, Clone)]
pub(crate) struct Notifier {
    enabled: bool,
    manager: SessionManager,
    masking: crate::secrets::Masking,
}

impl Notifier {
    pub(crate) fn new(
        enabled: bool,
        manager: SessionManager,
        masking: crate::secrets::Masking,
    ) -> Self {
        Self {
            enabled,
            manager,
            masking,
        }
    }

    /// Shows `pending` in the background. Never fails the caller.
    pub(crate) fn show(&self, pending: Pending) {
        if !self.enabled {
            return;
        }
        let manager = self.manager.clone();
        let masking = self.masking.clone();
        tokio::spawn(async move {
            let (title, project) = match manager.session(&pending.session_id).await {
                Ok(session) => {
                    let project = Path::new(&session.cwd)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (session.title, project)
                }
                Err(_) => (String::new(), String::new()),
            };
            let notification = Notification {
                title: if title.trim().is_empty() {
                    "Untitled session".to_owned()
                } else {
                    // Stored masked since the title hook; one made before it may not be.
                    masking.mask(&title)
                },
                body: toast_text(&masking, &pending.body, MAX_BODY_CHARS),
                kind: pending.kind,
                session_key: pending.session_id.0,
                session_title: project,
            };
            match tokio::task::spawn_blocking(move || navak_notify::notify(&notification)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::warn!(%err, "could not show a notification"),
                Err(err) => tracing::warn!(%err, "the notification task failed"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use navak_core::event::TurnSummary;

    use super::*;

    fn turn(outcome: TurnOutcome, result: Option<&str>) -> ManagerEvent {
        ManagerEvent::Agent {
            session_id: SessionId("s1".to_owned()),
            event: AgentEvent::TurnCompleted(TurnSummary {
                outcome,
                result: result.map(str::to_owned),
                terminal_reason: None,
                duration_ms: 1,
                total_cost_usd: None,
                session_id: Some("a".to_owned()),
                turn_id: None,
                usage: None,
                duration_api_ms: None,
                num_turns: None,
                id: None,
            }),
        }
    }

    #[test]
    fn completed_turn_should_notify_with_the_result_when_unwatched() {
        let pending = notification_for(&turn(TurnOutcome::Completed, Some("Done.")), false);

        assert_eq!(
            pending,
            Some(Pending {
                session_id: SessionId("s1".to_owned()),
                kind: Kind::TurnCompleted,
                body: "Done.".to_owned(),
            })
        );
    }

    #[test]
    fn a_toast_body_should_be_masked_before_it_is_cut() {
        let masking = crate::secrets::Masking::detached();
        // Made up and plain: only the known set finds it.
        let value = ["made-up-toast", "-known-value-0001"].concat();
        masking.learn(&value);
        let token = ["gh", "p_", &"Zq8wXv3Lm9".repeat(3), "TrKp2Y"].concat();
        let long = format!("{} {value}", "word ".repeat(40));

        let short = toast_text(&masking, &format!("Pushed with {token} and {value}."), 500);
        let cut = toast_text(&masking, &long, 210);

        assert_eq!(
            short,
            "Pushed with \u{2039}secret: github-token\u{203A} and \u{2039}secret: known-secret\u{203A}."
        );
        assert!(!cut.contains("made-up"), "{cut}");
        assert!(cut.chars().count() <= 210);
    }

    #[test]
    fn completed_turn_should_not_notify_when_a_client_watches() {
        assert_eq!(
            notification_for(&turn(TurnOutcome::Completed, Some("Done.")), true),
            None
        );
    }

    #[test]
    fn interrupted_turn_should_not_notify() {
        assert_eq!(
            notification_for(&turn(TurnOutcome::Interrupted, None), false),
            None
        );
    }

    #[test]
    fn failed_turn_should_notify_as_a_failure() {
        let pending = notification_for(&turn(TurnOutcome::Failed, None), false);

        assert_eq!(pending.map(|p| p.kind), Some(Kind::Failed));
    }

    #[test]
    fn failed_session_should_notify_with_its_error() {
        let event = ManagerEvent::StateChanged {
            session_id: SessionId("s1".to_owned()),
            state: SessionState::Failed,
            last_error: Some("claude executable not found".to_owned()),
        };

        let pending = notification_for(&event, false);

        assert_eq!(
            pending.map(|p| (p.kind, p.body)),
            Some((Kind::Failed, "claude executable not found".to_owned()))
        );
    }

    #[test]
    fn other_state_changes_should_not_notify() {
        let event = ManagerEvent::StateChanged {
            session_id: SessionId("s1".to_owned()),
            state: SessionState::Idle,
            last_error: None,
        };

        assert_eq!(notification_for(&event, false), None);
    }

    #[test]
    fn long_results_should_be_truncated() {
        let long = "x".repeat(MAX_BODY_CHARS * 2);

        let pending = notification_for(&turn(TurnOutcome::Completed, Some(&long)), false);
        let shown = pending.map(|p| {
            toast_text(
                &crate::secrets::Masking::detached(),
                &p.body,
                MAX_BODY_CHARS,
            )
        });

        assert!(shown.is_some_and(|body| body.chars().count() <= MAX_BODY_CHARS));
    }
}
