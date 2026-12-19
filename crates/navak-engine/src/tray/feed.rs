//! The session manager's announcements, as the icon's model wants them.

use navak_core::model::{SessionId, SessionState};
use navak_core::tray::{TrayEvent, TrayModel};
use navak_sessions::{ManagerEvent, SessionManager};
use navak_store::SessionFilter;

/// Most sessions of one state read when the icon starts.
const SNAPSHOT_LIMIT: u32 = 1000;

/// One manager event, translated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Translated {
    /// Apply this event to the model.
    Event(TrayEvent),
    /// The state of a session changed; its title comes from the model or,
    /// for a session the model does not know, from the store.
    State {
        /// The session.
        id: SessionId,
        /// Its new state.
        state: SessionState,
    },
    /// A request opened; the model needs the session's title if it does not
    /// know the session yet.
    Request(TrayEvent),
    /// Nothing the icon shows.
    Ignore,
}

/// What `event` means for the icon.
pub(crate) fn translate(event: &ManagerEvent) -> Translated {
    match event {
        ManagerEvent::SessionCreated(session) | ManagerEvent::SessionUpdated(session) => {
            Translated::Event(TrayEvent::Session {
                id: session.id.clone(),
                state: session.state,
                title: session.title.clone(),
            })
        }
        ManagerEvent::SessionDeleted(id) => {
            Translated::Event(TrayEvent::SessionRemoved(id.clone()))
        }
        ManagerEvent::StateChanged {
            session_id, state, ..
        } => Translated::State {
            id: session_id.clone(),
            state: *state,
        },
        ManagerEvent::RequestOpened(request) => Translated::Request(TrayEvent::RequestOpened {
            id: request.id.clone(),
            session: request.session_id.clone(),
        }),
        ManagerEvent::RequestClosed { request_id, .. } => {
            Translated::Event(TrayEvent::RequestClosed(request_id.clone()))
        }
        _ => Translated::Ignore,
    }
}

/// Whether a session event can change what the icon shows. Sessions at rest
/// that the model has never heard of are left out, so a history rescan that
/// touches thousands of rows does not fill the model with titles nobody sees.
pub(crate) fn worth_tracking(model: &TrayModel, event: &TrayEvent) -> bool {
    match event {
        TrayEvent::Session { id, state, .. } => {
            model.title(id).is_some() || !matches!(state, SessionState::Asleep | SessionState::Idle)
        }
        _ => true,
    }
}

/// Applies one translated event, reading the store only for a session the
/// model has not heard of.
pub(crate) async fn apply(model: &mut TrayModel, manager: &SessionManager, translated: Translated) {
    match translated {
        Translated::Ignore => {}
        Translated::Event(event) => {
            if worth_tracking(model, &event) {
                model.apply(event);
            }
        }
        Translated::State { id, state } => {
            let title = match model.title(&id) {
                Some(title) => Some(title.to_owned()),
                None if matches!(state, SessionState::Asleep | SessionState::Idle) => None,
                None => Some(title_from_store(manager, &id).await),
            };
            if let Some(title) = title {
                model.apply(TrayEvent::Session { id, state, title });
            }
        }
        Translated::Request(event) => {
            if let TrayEvent::RequestOpened { session, .. } = &event
                && model.title(session).is_none()
                && let Ok(row) = manager.session(session).await
            {
                model.apply(TrayEvent::Session {
                    id: row.id,
                    state: row.state,
                    title: row.title,
                });
            }
            model.apply(event);
        }
    }
}

async fn title_from_store(manager: &SessionManager, id: &SessionId) -> String {
    manager
        .session(id)
        .await
        .map(|session| session.title)
        .unwrap_or_default()
}

/// A model of the engine as it is now: sessions that are starting, working
/// or failed, and every open request with its session.
pub(crate) async fn snapshot(manager: &SessionManager) -> TrayModel {
    let mut model = TrayModel::new();
    for state in [
        SessionState::Waking,
        SessionState::Active,
        SessionState::Failed,
    ] {
        let filter = SessionFilter {
            state: Some(state),
            limit: SNAPSHOT_LIMIT,
            ..SessionFilter::default()
        };
        match manager.sessions(filter).await {
            Ok(sessions) => {
                for session in sessions {
                    model.apply(TrayEvent::Session {
                        id: session.id,
                        state: session.state,
                        title: session.title,
                    });
                }
            }
            Err(err) => tracing::warn!(%err, ?state, "tray: cannot list sessions"),
        }
    }
    for request in manager.requests(None) {
        let event = TrayEvent::RequestOpened {
            id: request.id,
            session: request.session_id,
        };
        apply(&mut model, manager, Translated::Request(event)).await;
    }
    model.apply(TrayEvent::EngineReady);
    model
}

#[cfg(test)]
mod tests {
    use navak_core::request::{RequestClosed, RequestId};
    use navak_core::tray::TrayState;

    use super::*;

    fn sid(n: u32) -> SessionId {
        SessionId(format!("s{n}"))
    }

    #[test]
    fn state_changes_and_requests_should_be_translated() {
        let state = ManagerEvent::StateChanged {
            session_id: sid(1),
            state: SessionState::Active,
            last_error: None,
        };
        let closed = ManagerEvent::RequestClosed {
            session_id: sid(1),
            request_id: RequestId("r1".to_owned()),
            reason: RequestClosed::Answered,
        };

        assert_eq!(
            translate(&state),
            Translated::State {
                id: sid(1),
                state: SessionState::Active
            }
        );
        assert_eq!(
            translate(&closed),
            Translated::Event(TrayEvent::RequestClosed(RequestId("r1".to_owned())))
        );
        assert_eq!(
            translate(&ManagerEvent::SessionDeleted(sid(2))),
            Translated::Event(TrayEvent::SessionRemoved(sid(2)))
        );
        assert_eq!(
            translate(&ManagerEvent::QueuePaused {
                session_id: sid(1),
                paused: true
            }),
            Translated::Ignore
        );
    }

    #[test]
    fn resting_sessions_should_be_tracked_only_once_known() {
        let mut model = TrayModel::new();
        let resting = TrayEvent::Session {
            id: sid(1),
            state: SessionState::Asleep,
            title: "a".to_owned(),
        };
        let working = TrayEvent::Session {
            id: sid(1),
            state: SessionState::Active,
            title: "a".to_owned(),
        };

        let before = worth_tracking(&model, &resting);
        model.apply(working.clone());
        let after = worth_tracking(&model, &resting);

        assert_eq!(
            (before, worth_tracking(&model, &working), after),
            (false, true, true)
        );
        model.apply(TrayEvent::EngineReady);
        assert_eq!(model.state(), TrayState::Working { sessions: 1 });
    }
}
