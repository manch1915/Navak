//! Content-free permission decisions in the engine's rotating log.
use navak_core::{
    desktop::{DesktopAction, permissions::AccessLevel},
    model::SessionId,
};
use navak_ipc::{ErrorCode, RpcError};
use std::{collections::hash_map::RandomState, fmt, hash::BuildHasher, sync::LazyLock};

// Correlate events during one engine run without persisting a session ID or a
// reusable digest of a caller-supplied string. This tag grants no authority.
static SESSION_TAGS: LazyLock<RandomState> = LazyLock::new(RandomState::new);

#[derive(Clone, Copy)]
pub(super) enum Action {
    ListApps,
    ListAppsWithTitles,
    ReadTitle,
    Snapshot,
    Check(DesktopAction),
    Request(AccessLevel),
    Decide(Option<AccessLevel>),
    Revoke,
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ListApps => f.write_str("apps"),
            Self::ListAppsWithTitles => f.write_str("apps.titles"),
            Self::ReadTitle => f.write_str("apps.read_title"),
            Self::Snapshot => f.write_str("snapshot"),
            Self::Check(action) => f.write_str(match action {
                DesktopAction::Snapshot => "check.snapshot",
                DesktopAction::Screenshot => "check.screenshot",
                DesktopAction::Invoke => "check.invoke",
                DesktopAction::Toggle => "check.toggle",
                DesktopAction::Select => "check.select",
                DesktopAction::Expand => "check.expand",
                DesktopAction::Scroll => "check.scroll",
                DesktopAction::Focus => "check.focus",
                DesktopAction::LeftClick => "check.left_click",
                DesktopAction::DoubleClick => "check.double_click",
                DesktopAction::SetValue => "check.set_value",
                DesktopAction::Type => "check.type",
                DesktopAction::Key => "check.key",
                DesktopAction::RightClick => "check.right_click",
                DesktopAction::Drag => "check.drag",
            }),
            Self::Request(level) => write!(f, "request.{}", level.as_str()),
            Self::Decide(Some(level)) => write!(f, "decide.{}", level.as_str()),
            Self::Decide(None) => f.write_str("decide.deny"),
            Self::Revoke => f.write_str("revoke"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Returned,
    Allowed,
    Denied,
    Granted,
    Declined,
    Revoked,
    Absent,
    Reloaded,
    Unavailable,
    Failed,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Returned => "returned",
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::Granted => "granted",
            Self::Declined => "declined",
            Self::Revoked => "revoked",
            Self::Absent => "absent",
            Self::Reloaded => "reloaded",
            Self::Unavailable => "unavailable",
            Self::Failed => "failed",
        }
    }
    pub(super) fn failure(code: &ErrorCode) -> Self {
        match code {
            ErrorCode::Other(code) if code == navak_ipc::roles::FORBIDDEN_CODE => Self::Denied,
            ErrorCode::Unavailable => Self::Unavailable,
            _ => Self::Failed,
        }
    }
}

pub(super) struct Event {
    session_tag: u64,
    action: Action,
    target: Option<TargetTags>,
}

/// Correlation only. No path, publisher, granted reference or element text is retained.
#[derive(Clone, Copy, Debug)]
pub(super) struct TargetTags {
    app: u64,
    reference: u64,
}
impl TargetTags {
    pub(super) fn from_binding(
        session: &SessionId,
        app: &navak_core::desktop::permissions::AppId,
        reference: &str,
    ) -> Self {
        Self {
            app: SESSION_TAGS.hash_one(("desktop-app", app)),
            reference: SESSION_TAGS.hash_one(("desktop-ref", session, reference)),
        }
    }
}

impl Event {
    pub(super) fn new(session: &SessionId, action: Action) -> Self {
        Self {
            session_tag: SESSION_TAGS.hash_one(session),
            action,
            target: None,
        }
    }

    pub(super) fn bind(&mut self, tags: Option<TargetTags>) {
        self.target = tags;
    }

    pub(super) fn emit(self, outcome: Outcome) {
        if let Some(t) = self.target {
            tracing::info!(target:"navak_engine::desktop_policy::audit",parent:None,
                session_tag=%format_args!("{:016x}",self.session_tag),
                app_tag=%format_args!("{:016x}",t.app),ref_tag=%format_args!("{:016x}",t.reference),
                action=%self.action,outcome=%outcome.as_str(),"desktop policy");
            return;
        }
        tracing::info!(target:"navak_engine::desktop_policy::audit",parent:None,
            session_tag=%format_args!("{:016x}",self.session_tag),action=%self.action,outcome=%outcome.as_str(),"desktop policy");
    }

    pub(super) fn result<T>(self, result: &Result<T, RpcError>, success: Outcome) {
        self.emit(
            result
                .as_ref()
                .err()
                .map_or(success, |e| Outcome::failure(&e.code)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flushed_events_use_only_the_tag_and_closed_fields_even_inside_a_private_span() {
        let dir = tempfile::tempdir().unwrap();
        let (subscriber, guard) =
            navak_core::logging::file_subscriber(dir.path(), "engine", "info").unwrap();
        let session = SessionId("private synthetic session text".into());
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "test_context",
                fixture_value = "private synthetic window title"
            );
            let _entered = span.enter();
            Event::new(&session, Action::Check(DesktopAction::Type)).emit(Outcome::Allowed);
            Event::new(&session, Action::Revoke).emit(Outcome::Absent);
        });
        drop(guard);
        let log = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|p| std::fs::read_to_string(p.unwrap().path()).unwrap())
            .collect::<String>();
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        let tags: Vec<_> = lines
            .iter()
            .map(|line| {
                let stamp = line.split_whitespace().next().unwrap();
                assert!(stamp.contains('T') && stamp.ends_with('Z'));
                let tag = line
                    .split("session_tag=")
                    .nth(1)
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap();
                assert!(tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()));
                tag
            })
            .collect();
        assert_eq!(tags[0], tags[1]);
        assert!(!log.contains(&session.0) && !log.contains("private synthetic window title"));
        assert!(
            log.contains("action=check.type outcome=allowed")
                && log.contains("action=revoke outcome=absent")
        );
    }
}
