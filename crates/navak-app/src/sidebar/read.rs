//! When a session that waits for the user counts as seen.
//!
//! Opening a session on purpose (a click, `Enter`) marks it read at once.
//! Arrow keys only pass over rows: a waiting session is marked read only
//! once the selection has rested on it for [`READ_DWELL`] while the window
//! is in front, so running down the list through three waiting sessions
//! leaves all three waiting. Each wait is marked once: the engine's answer
//! arrives as an event, and a second request for the same wait would only
//! repeat it. Pure logic: the panel turns [`ReadStep`]s into timers and
//! requests.

use std::collections::HashMap;
use std::time::Duration;

use navak_core::model::{SessionId, SessionSummary, Timestamp};

/// How long the selection must rest on a waiting session before it counts
/// as seen. Longer than a key repeat or a deliberate press-and-look at the
/// next row, short enough that reading the row's last line is enough.
pub const READ_DWELL: Duration = Duration::from_millis(1500);

/// Identifies one scheduled mark; a newer selection makes older ones void.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadToken(u64);

/// What the panel has to do after the selection changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadStep {
    /// Ask the engine to mark this session read now.
    Now(SessionId),
    /// Call [`ReadMarks::fire`] with `token` after `delay`.
    After {
        /// The mark to confirm.
        token: ReadToken,
        /// How long to wait.
        delay: Duration,
    },
    /// Nothing to mark.
    Nothing,
}

/// The read marks of one panel.
#[derive(Debug, Default)]
pub struct ReadMarks {
    /// The mark waiting for its timer: which session and which wait.
    pending: Option<(SessionId, Timestamp, ReadToken)>,
    issued: u64,
    /// The wait (its `since`) last marked per session.
    sent: HashMap<SessionId, Timestamp>,
}

impl ReadMarks {
    /// The selection moved without the user opening anything: arrows, a
    /// neighbour taking over after an archive, the window coming to the
    /// front. `selected` is the selection now.
    pub fn selection_moved(
        &mut self,
        selected: Option<&SessionSummary>,
        window_active: bool,
    ) -> ReadStep {
        self.pending = None;
        let Some(since) = self.unmarked_wait(selected) else {
            return ReadStep::Nothing;
        };
        if !window_active {
            return ReadStep::Nothing;
        }
        let Some(summary) = selected else {
            return ReadStep::Nothing;
        };
        self.issued += 1;
        let token = ReadToken(self.issued);
        self.pending = Some((summary.id.clone(), since, token));
        ReadStep::After {
            token,
            delay: READ_DWELL,
        }
    }

    /// The user opened `summary` on purpose (a click, `Enter`).
    pub fn opened(&mut self, summary: &SessionSummary) -> ReadStep {
        self.pending = None;
        match self.unmarked_wait(Some(summary)) {
            Some(since) => self.mark(summary, since),
            None => ReadStep::Nothing,
        }
    }

    /// A dwell timer fired. Returns the session to mark, if the selection
    /// still rests on the same wait and the window is still in front.
    pub fn fire(
        &mut self,
        token: ReadToken,
        selected: Option<&SessionSummary>,
        window_active: bool,
    ) -> Option<SessionId> {
        let (id, since, pending) = self.pending.take()?;
        let summary = selected.filter(|summary| summary.id == id)?;
        let still = self.unmarked_wait(Some(summary)) == Some(since);
        if pending != token || !window_active || !still {
            return None;
        }
        match self.mark(summary, since) {
            ReadStep::Now(id) => Some(id),
            _ => None,
        }
    }

    /// The `since` of a wait not marked yet.
    fn unmarked_wait(&self, summary: Option<&SessionSummary>) -> Option<Timestamp> {
        let summary = summary?;
        let since = summary.attention.as_ref()?.since;
        (self.sent.get(&summary.id) != Some(&since)).then_some(since)
    }

    fn mark(&mut self, summary: &SessionSummary, since: Timestamp) -> ReadStep {
        self.sent.insert(summary.id.clone(), since);
        ReadStep::Now(summary.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::{AgentKind, Attention, AttentionReason, ProjectId, SessionState};

    use super::*;

    fn session(id: &str, waiting_since: Option<Timestamp>) -> SessionSummary {
        SessionSummary {
            provider: None,
            id: SessionId(id.to_owned()),
            agent: AgentKind::Claude,
            project_id: ProjectId(1),
            title: id.to_owned(),
            state: SessionState::Idle,
            attention: waiting_since.map(|since| Attention {
                reason: AttentionReason::TurnFinished,
                since,
            }),
            pinned: false,
            archived: false,
            created_at: 0,
            last_activity_at: 0,
            preview: None,
        }
    }

    fn token(step: ReadStep) -> ReadToken {
        match step {
            ReadStep::After { token, delay } => {
                assert_eq!(delay, READ_DWELL);
                token
            }
            other => panic!("expected a dwell, got {other:?}"),
        }
    }

    #[test]
    fn passing_over_waiting_rows_with_arrows_marks_none_of_them() {
        let mut marks = ReadMarks::default();
        let (a, b, c) = (
            session("a", Some(1)),
            session("b", Some(2)),
            session("c", None),
        );
        let first = token(marks.selection_moved(Some(&a), true));
        let second = token(marks.selection_moved(Some(&b), true));
        assert_eq!(marks.selection_moved(Some(&c), true), ReadStep::Nothing);
        // The timers of the rows passed over fire late and change nothing.
        assert_eq!(marks.fire(first, Some(&c), true), None);
        assert_eq!(marks.fire(second, Some(&c), true), None);
    }

    #[test]
    fn resting_on_a_waiting_row_marks_it_once() {
        let mut marks = ReadMarks::default();
        let a = session("a", Some(1));
        let rest = token(marks.selection_moved(Some(&a), true));
        assert_eq!(marks.fire(rest, Some(&a), true), Some(a.id.clone()));
        // The same wait again (an event repeated the row): nothing to send.
        assert_eq!(marks.selection_moved(Some(&a), true), ReadStep::Nothing);
        assert_eq!(marks.opened(&a), ReadStep::Nothing);
        // A new wait of the same session is marked again.
        let later = session("a", Some(5));
        assert_eq!(marks.opened(&later), ReadStep::Now(a.id));
    }

    #[test]
    fn opening_marks_at_once_and_quiet_rows_need_nothing() {
        let mut marks = ReadMarks::default();
        let a = session("a", Some(1));
        assert_eq!(marks.opened(&a), ReadStep::Now(a.id.clone()));
        assert_eq!(marks.opened(&session("b", None)), ReadStep::Nothing);
    }

    #[test]
    fn a_window_behind_others_marks_nothing() {
        let mut marks = ReadMarks::default();
        let a = session("a", Some(1));
        assert_eq!(marks.selection_moved(Some(&a), false), ReadStep::Nothing);
        let rest = token(marks.selection_moved(Some(&a), true));
        assert_eq!(marks.fire(rest, Some(&a), false), None, "went behind");
    }

    #[test]
    fn a_wait_that_ended_meanwhile_is_not_marked() {
        let mut marks = ReadMarks::default();
        let rest = token(marks.selection_moved(Some(&session("a", Some(1))), true));
        assert_eq!(marks.fire(rest, Some(&session("a", None)), true), None);
    }
}
