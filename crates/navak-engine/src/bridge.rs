//! Forwards what the session manager announces to subscribed clients.

use navak_core::event::AgentEvent;
use navak_ipc::{Event, EventBus, NoticeLevel};
use navak_sessions::{ManagerEvent, SessionManager};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::commands::KnownCommands;
use crate::notifier::{Notifier, notification_for};

/// The protocol event for a manager event.
pub(crate) fn to_protocol(event: &ManagerEvent) -> Event {
    match event {
        ManagerEvent::SessionCreated(session) => Event::SessionCreated {
            session: Box::new(session.clone()),
        },
        ManagerEvent::SessionDeleted(session_id) => Event::SessionDeleted {
            session_id: session_id.clone(),
        },
        // The live settings are added by `run`, which can ask the manager.
        ManagerEvent::SessionUpdated(session) => Event::SessionUpdated {
            session: Box::new(session.clone()),
            live_settings: None,
        },
        ManagerEvent::StateChanged {
            session_id,
            state,
            last_error,
        } => Event::SessionState {
            session_id: session_id.clone(),
            state: *state,
            last_error: last_error.clone(),
            failure: navak_core::model::FailureCode::of_last_error(last_error.as_deref()),
        },
        // Clients re-read the queue on this event, so a pause, which changes
        // whether the queue moves on, is announced the same way.
        ManagerEvent::QueueChanged {
            session_id,
            item,
            answer_starts,
            outcome,
        } => Event::QueueChanged {
            session_id: session_id.clone(),
            transition: Some(navak_ipc::QueueTransition {
                id: item.id,
                status: item.status,
                answer_starts: *answer_starts,
                outcome: *outcome,
            }),
        },
        ManagerEvent::QueuePaused { session_id, .. } => Event::QueueChanged {
            transition: None,
            session_id: session_id.clone(),
        },
        ManagerEvent::RuntimeChanged {
            session_id,
            queue_paused,
            waiting_for_slot,
            limit_paused,
            agent,
            outbox_unguarded,
            limit_resume_at,
        } => Event::SessionRuntime {
            session_id: session_id.clone(),
            queue_paused: *queue_paused,
            waiting_for_slot: *waiting_for_slot,
            limit_paused: *limit_paused,
            outbox_unguarded: *outbox_unguarded,
            limit_hold: limit_paused.then_some(navak_ipc::LimitHold {
                agent: *agent,
                resume_at: *limit_resume_at,
            }),
        },
        ManagerEvent::InterruptChanged { session_id, state } => Event::SessionInterrupt {
            session_id: session_id.clone(),
            state: *state,
        },
        ManagerEvent::RequestOpened(request) => Event::RequestOpened {
            request: request.clone(),
        },
        ManagerEvent::RequestClosed {
            session_id,
            request_id,
            reason,
        } => Event::RequestClosed {
            session_id: session_id.clone(),
            request_id: request_id.clone(),
            reason: *reason,
        },
        // Its own event rather than a `session.event`: an older client reads
        // an unknown `session.event` as a lost number in the stream and
        // reloads the feed, while an unknown event of its own is just skipped.
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::PromptSuggestion { text, turn_id },
        } => Event::SessionPromptSuggestion {
            session_id: session_id.clone(),
            text: text.clone(),
            turn_id: turn_id.clone(),
        },
        // The bus numbers and stamps session events when it publishes them.
        ManagerEvent::Agent { session_id, event } => Event::SessionEvent {
            session_id: session_id.clone(),
            event: event.clone(),
            seq: None,
            at: None,
        },
    }
}

/// Adds what the session's live process runs with to a `session.updated`.
/// Read when the event goes out, so it is never older than the row: a
/// settings change publishes the live values before it announces the row.
fn with_live_settings(event: &mut Event, manager: &SessionManager) {
    if let Event::SessionUpdated {
        session,
        live_settings,
    } = event
    {
        *live_settings = manager
            .live_settings(&session.id)
            .map(crate::handler::live_to_protocol);
    }
}

/// Frees the events the bus keeps for catch-up once a session's process is
/// gone: its transcript is then complete, and a client that missed events
/// reads the transcript. Nothing is kept "just in case" for sleeping sessions.
fn release_kept_events(bus: &EventBus, event: &ManagerEvent) {
    match event {
        ManagerEvent::StateChanged {
            session_id, state, ..
        } if !state.has_process() => bus.release_session(session_id, false),
        ManagerEvent::SessionDeleted(session_id) => bus.release_session(session_id, true),
        _ => {}
    }
}

/// Keeps the command names each process reports and announces a change,
/// after the `session_started` event that carried it.
fn track_commands(known: &KnownCommands, bus: &EventBus, event: &ManagerEvent) {
    match event {
        ManagerEvent::Agent {
            session_id,
            event: navak_core::event::AgentEvent::SessionStarted(info),
        } => {
            if known.update(session_id, info) {
                bus.publish(&Event::SessionCommands {
                    session_id: session_id.clone(),
                });
            }
        }
        ManagerEvent::SessionDeleted(session_id) => known.remove(session_id),
        _ => {}
    }
}

/// The manager's broadcast outran this task and `missed` events are gone.
fn on_lag(bus: &EventBus, missed: u64) {
    tracing::warn!(missed, "engine fell behind the session events");
    // The lost events cannot be attributed to a session, so every stream
    // takes a loss mark: a resume across it answers with a gap.
    bus.mark_loss(None);
    bus.publish(&Event::EngineNotice {
        missed_session_events: true,
        level: NoticeLevel::Warning,
        message: format!("{missed} session events were dropped; re-read the sessions and queues"),
    });
}

/// Runs until the manager's event stream closes.
///
/// The bus never waits for a client, and the manager never waits for this
/// task beyond its broadcast capacity; if this task falls behind anyway,
/// clients are told to re-read the state.
pub(crate) async fn run(
    mut events: broadcast::Receiver<ManagerEvent>,
    bus: EventBus,
    notifier: Notifier,
    known: KnownCommands,
    manager: SessionManager,
) {
    loop {
        match events.recv().await {
            Ok(event) => {
                let mut outgoing = to_protocol(&event);
                with_live_settings(&mut outgoing, &manager);
                let delivered = bus.publish(&outgoing);
                release_kept_events(&bus, &event);
                track_commands(&known, &bus, &event);
                // "Not looking" is approximated by "no client is subscribed to
                // this session": the publish just told us how many were.
                if let Some(pending) = notification_for(&event, delivered > 0) {
                    notifier.show(pending);
                }
            }
            Err(RecvError::Lagged(missed)) => on_lag(&bus, missed),
            Err(RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use navak_core::event::AgentEvent;
    use navak_core::model::{QueueItem, QueueItemId, QueueStatus, SessionId, SessionState};

    use super::*;

    fn sid() -> SessionId {
        SessionId("s1".to_owned())
    }

    #[test]
    fn state_change_should_become_session_state() {
        let event = to_protocol(&ManagerEvent::StateChanged {
            session_id: sid(),
            state: SessionState::Failed,
            last_error: Some("boom".to_owned()),
        });

        assert_eq!(
            event,
            Event::SessionState {
                session_id: sid(),
                state: SessionState::Failed,
                last_error: Some("boom".to_owned()),
                failure: None,
            }
        );
    }

    #[test]
    fn a_sandbox_failure_should_carry_its_code_beside_the_text() {
        let text = navak_agents::Error::SandboxNotReady("notConfigured".to_owned()).to_string();

        let event = to_protocol(&ManagerEvent::StateChanged {
            session_id: sid(),
            state: SessionState::Failed,
            last_error: Some(text.clone()),
        });

        assert_eq!(
            event,
            Event::SessionState {
                session_id: sid(),
                state: SessionState::Failed,
                last_error: Some(text),
                failure: Some(navak_core::model::FailureCode::CodexSandboxNotReady),
            }
        );
    }

    #[test]
    fn queue_change_and_pause_should_both_become_queue_changed() {
        let item = QueueItem {
            id: QueueItemId(1),
            session_id: sid(),
            position: 0,
            text: "t".to_owned(),
            status: QueueStatus::Queued,
            created_at: 0,
            attachments: Vec::new(),
            delivery: navak_core::model::DeliveryMode::AfterTurn,
            delivered_at: None,
            taken_at: None,
        };
        let changed = to_protocol(&ManagerEvent::QueueChanged {
            answer_starts: false,
            session_id: sid(),
            item,
            outcome: None,
        });
        let paused = to_protocol(&ManagerEvent::QueuePaused {
            session_id: sid(),
            paused: true,
        });

        assert_eq!(
            serde_json::to_value(changed).unwrap(),
            serde_json::json!({"event":"queue.changed", "data":{
                "session_id":"s1", "transition":{"id":1,"status":"queued"}
            }})
        );
        assert_eq!(
            serde_json::to_value(paused).unwrap(),
            serde_json::json!({"event":"queue.changed", "data":{"session_id":"s1"}})
        );
    }

    #[test]
    fn runtime_change_should_become_session_runtime() {
        let event = to_protocol(&ManagerEvent::RuntimeChanged {
            session_id: sid(),
            queue_paused: true,
            waiting_for_slot: false,
            limit_paused: true,
            agent: navak_core::model::AgentKind::Codex,
            outbox_unguarded: true,
            limit_resume_at: Some(7_000),
        });
        let free = to_protocol(&ManagerEvent::RuntimeChanged {
            session_id: sid(),
            queue_paused: false,
            waiting_for_slot: false,
            limit_paused: false,
            agent: navak_core::model::AgentKind::Codex,
            outbox_unguarded: false,
            limit_resume_at: Some(7_000),
        });

        assert_eq!(
            event,
            Event::SessionRuntime {
                session_id: sid(),
                queue_paused: true,
                waiting_for_slot: false,
                limit_paused: true,
                outbox_unguarded: true,
                limit_hold: Some(navak_ipc::LimitHold {
                    agent: navak_core::model::AgentKind::Codex,
                    resume_at: Some(7_000),
                }),
            }
        );
        assert!(matches!(
            free,
            Event::SessionRuntime {
                limit_hold: None,
                ..
            }
        ));
    }

    #[test]
    fn agent_event_should_be_nested_unchanged() {
        let inner = AgentEvent::Status {
            status: "requesting".to_owned(),
        };

        let event = to_protocol(&ManagerEvent::Agent {
            session_id: sid(),
            event: inner.clone(),
        });

        assert_eq!(
            event,
            Event::SessionEvent {
                session_id: sid(),
                event: inner,
                seq: None,
                at: None,
            }
        );
    }

    #[test]
    fn a_prompt_suggestion_should_get_its_own_event_and_spend_no_stream_number() {
        let bus = EventBus::new();
        let suggestion = to_protocol(&ManagerEvent::Agent {
            session_id: sid(),
            event: AgentEvent::PromptSuggestion {
                text: "run the tests".to_owned(),
                turn_id: Some("r1".to_owned()),
            },
        });

        bus.publish(&suggestion);
        bus.publish(&to_protocol(&ManagerEvent::Agent {
            session_id: sid(),
            event: AgentEvent::Status {
                status: "requesting".to_owned(),
            },
        }));

        assert_eq!(
            suggestion,
            Event::SessionPromptSuggestion {
                session_id: sid(),
                text: "run the tests".to_owned(),
                turn_id: Some("r1".to_owned()),
            }
        );
        // The status after it is the stream's first event: an older client
        // sees no hole in the numbers.
        assert_eq!(bus.live_tail(&sid()).position.seq, 1);
    }

    /// Answers nothing; the tests only use the server's own methods.
    struct NoHandler;

    impl navak_ipc::Handler for NoHandler {
        async fn handle(
            &self,
            _call: navak_ipc::Call,
            _ctx: navak_ipc::ConnectionContext,
        ) -> Result<navak_ipc::Reply, navak_ipc::RpcError> {
            Err(navak_ipc::RpcError::bad_request("not served here"))
        }
    }

    #[tokio::test]
    async fn events_lost_before_the_bus_should_be_a_gap_for_resume() {
        let bus = EventBus::new();
        let publish = |text: &str| {
            bus.publish(&to_protocol(&ManagerEvent::Agent {
                session_id: sid(),
                event: AgentEvent::TextDelta {
                    text: text.to_owned(),
                    parent_tool_use_id: None,
                },
            }));
        };
        publish("before");
        on_lag(&bus, 5);
        publish("after");

        let pipe = format!(r"\\.\pipe\navak-bridge-loss-{}", std::process::id());
        let mut config = navak_ipc::ServerConfig::new("0");
        config.pipe_name = pipe.clone();
        let server = navak_ipc::Server::bind(config, bus.clone()).unwrap();
        let stop = std::sync::Arc::new(tokio::sync::Notify::new());
        let signal = std::sync::Arc::clone(&stop);
        let task = tokio::spawn(server.serve(std::sync::Arc::new(NoHandler), async move {
            signal.notified().await;
        }));
        let mut client_config = navak_ipc::ClientConfig::new("test", "0");
        client_config.pipe_name = pipe;
        let client = navak_ipc::Client::connect_with(client_config)
            .await
            .unwrap();
        let after_first = navak_ipc::StreamPosition {
            epoch: bus.epoch().to_owned(),
            seq: 1,
        };
        let resumed = client
            .resume_events(sid(), Some(after_first))
            .await
            .unwrap();
        drop(client);
        stop.notify_one();
        let _ = task.await;

        assert!(
            resumed.gap,
            "events were lost after seq 1, yet resume reports a whole stream: {resumed:?}"
        );
    }
}
