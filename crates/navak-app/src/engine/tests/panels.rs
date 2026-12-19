//! The side panels' calls through the bridge: a restart that takes long
//! stops nothing else, and a call cut by a lost connection is answered.

use std::sync::Arc;
use std::time::Duration;

use navak_core::mcp::ServerName;
use navak_ipc::{Call, ConnectionContext, EventBus, Handler, McpStatus, Reply, RpcError};
use tokio::time::timeout;

use super::{FakeServer, WAIT, options, stop_in_time, unique_pipe};
use crate::engine::{
    ActionError, Bridge, Command, PanelOp, PanelReply, PanelRequest, RequestId, Update,
};

/// Restarts take `restart`; the status is quick.
struct SlowRestart {
    restart: Duration,
}

impl Handler for SlowRestart {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::McpRestart(_) => {
                tokio::time::sleep(self.restart).await;
                Ok(Reply::Done)
            }
            Call::McpStatus => Ok(Reply::McpStatus(McpStatus::default())),
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

fn server() -> ServerName {
    ServerName::new("github").unwrap()
}

fn panel(request: u64, op: PanelOp) -> Command {
    Command::Panel(PanelRequest {
        request: RequestId(request),
        op,
    })
}

fn voice_options(pipe: &str) -> crate::engine::Options {
    let mut opt = options(pipe);
    opt.dictation = crate::engine::DictationInput::Manual;
    opt
}

async fn accept_voice(bridge: &mut Bridge, updates: &mut tokio::sync::mpsc::Receiver<Update>) {
    timeout(WAIT, async {
        loop {
            if let Update::DictationReady(input) = updates.recv().await.unwrap() {
                bridge.enable_dictation(input);
                return;
            }
        }
    })
    .await
    .unwrap();
}

/// Hold every ordinary panel slot and leave the Start reply outstanding.
/// A real microphone is never opened by this handler.
struct VoiceFixture {
    calls: tokio::sync::mpsc::UnboundedSender<&'static str>,
    release_start: tokio::sync::Notify,
}

impl Handler for VoiceFixture {
    async fn handle(&self, call: Call, _: ConnectionContext) -> Result<Reply, RpcError> {
        use navak_ipc::{DictationReply, DictationRequest};
        let (label, answer) = match call {
            Call::McpRestart(_) => ("restart", None),
            Call::McpStatus => return Ok(Reply::McpStatus(McpStatus::default())),
            Call::Dictate(DictationRequest::Start { .. }) => {
                let _ = self.calls.send("start");
                self.release_start.notified().await;
                return Ok(Reply::Dictation(DictationReply::Recording));
            }
            Call::Dictate(DictationRequest::Finish { .. }) => (
                "finish",
                Some(DictationReply::Finished {
                    text: String::new(),
                }),
            ),
            Call::Dictate(DictationRequest::Cancel { .. }) => {
                ("cancel", Some(DictationReply::Cancelled))
            }
            other => return Err(RpcError::bad_request(other.method().to_owned())),
        };
        let _ = self.calls.send(label);
        match answer {
            Some(answer) => Ok(Reply::Dictation(answer)),
            None => std::future::pending().await,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn microphone_release_bypasses_full_panel_slots_and_a_pending_start() {
    use navak_ipc::{DictationModel, DictationReply, DictationRequest};
    let pipe = unique_pipe("voice-release");
    let (calls, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let fixture = Arc::new(VoiceFixture {
        calls,
        release_start: Default::default(),
    });
    let task = FakeServer::start_with(&pipe, EventBus::new(), fixture.clone());
    let (mut bridge, mut updates) = Bridge::spawn(voice_options(&pipe)).unwrap();
    super::wait_for_state(&mut updates, &super::connected()).await;
    accept_voice(&mut bridge, &mut updates).await;
    for n in 0..crate::engine::PANEL_CALLS_IN_FLIGHT {
        bridge
            .send(panel(n as u64, PanelOp::McpRestart(server())))
            .unwrap();
    }
    for _ in 0..crate::engine::PANEL_CALLS_IN_FLIGHT {
        assert_eq!(timeout(WAIT, seen.recv()).await.unwrap(), Some("restart"));
    }
    let take = std::num::NonZeroU64::new(1).unwrap();
    let start = DictationRequest::Start {
        take,
        model: DictationModel::Base,
    };
    bridge.send(panel(41, PanelOp::Dictate(start))).unwrap();
    assert_eq!(timeout(WAIT, seen.recv()).await.unwrap(), Some("start"));
    bridge
        .send(panel(
            42,
            PanelOp::Dictate(DictationRequest::Finish { take }),
        ))
        .unwrap();
    assert_eq!(timeout(WAIT, seen.recv()).await.unwrap(), Some("finish"));
    bridge
        .send(panel(
            43,
            PanelOp::Dictate(DictationRequest::Cancel { take }),
        ))
        .unwrap();
    assert_eq!(timeout(WAIT, seen.recv()).await.unwrap(), Some("cancel"));
    let next = std::num::NonZeroU64::new(2).unwrap();
    bridge
        .send(panel(
            44,
            PanelOp::Dictate(DictationRequest::Start {
                take: next,
                model: DictationModel::Base,
            }),
        ))
        .unwrap();
    bridge
        .send(panel(
            45,
            PanelOp::Dictate(DictationRequest::Cancel { take: next }),
        ))
        .unwrap();
    assert_eq!(timeout(WAIT, seen.recv()).await.unwrap(), Some("cancel"));
    fixture.release_start.notify_one();
    loop {
        let (id, reply) = next_panel(&mut updates).await;
        if id == RequestId(44) {
            assert_eq!(reply, Ok(PanelReply::Dictation(DictationReply::Cancelled)));
            break;
        }
    }
    assert!(seen.try_recv().is_err());
    stop_in_time(bridge).await;
    task.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_microphone_start_requested_offline_is_never_sent_to_the_next_engine() {
    use navak_ipc::{DictationModel, DictationRequest};
    let pipe = unique_pipe("voice-offline");
    let (mut bridge, mut updates) = Bridge::spawn(voice_options(&pipe)).unwrap();
    let take = std::num::NonZeroU64::new(1).unwrap();
    let start = DictationRequest::Start {
        take,
        model: DictationModel::Base,
    };
    assert!(matches!(
        bridge.send(panel(44, PanelOp::Dictate(start))),
        Err(crate::engine::SendError::Stopped)
    ));
    let (calls, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let task = FakeServer::start_with(
        &pipe,
        EventBus::new(),
        Arc::new(VoiceFixture {
            calls,
            release_start: Default::default(),
        }),
    );
    super::wait_for_state(&mut updates, &super::connected()).await;
    accept_voice(&mut bridge, &mut updates).await;
    bridge
        .send(panel(
            45,
            PanelOp::Dictate(DictationRequest::Cancel { take }),
        ))
        .unwrap();
    assert_eq!(timeout(WAIT, seen.recv()).await.unwrap(), Some("cancel"));
    stop_in_time(bridge).await;
    task.stop().await;
    assert!(!matches!(seen.try_recv(), Ok("start")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_reconnect_cannot_record_until_the_window_accepts_the_new_connection() {
    use navak_ipc::{DictationModel, DictationRequest};
    let pipe = unique_pipe("voice-hidden-reconnect");
    let (calls, _old_calls) = tokio::sync::mpsc::unbounded_channel();
    let first = FakeServer::start_with(
        &pipe,
        EventBus::new(),
        Arc::new(VoiceFixture {
            calls,
            release_start: Default::default(),
        }),
    );
    let mut opts = voice_options(&pipe);
    opts.show_outage_after = Duration::from_secs(60);
    let (mut bridge, mut updates) = Bridge::spawn(opts).unwrap();
    accept_voice(&mut bridge, &mut updates).await;
    first.stop().await;
    let (calls, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let second = FakeServer::start_with(
        &pipe,
        EventBus::new(),
        Arc::new(VoiceFixture {
            calls,
            release_start: Default::default(),
        }),
    );
    let (new_token, gap) = timeout(WAIT, async {
        let mut gap = false;
        loop {
            match updates.recv().await.unwrap() {
                Update::Gap => gap = true,
                Update::DictationReady(token) => break (token, gap),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(
        gap,
        "the window must encounter Gap before the new input token"
    );
    let take = std::num::NonZeroU64::new(1).unwrap();
    let start = DictationRequest::Start {
        take,
        model: DictationModel::Base,
    };
    assert!(matches!(
        bridge.send(panel(47, PanelOp::Dictate(start))),
        Err(crate::engine::SendError::Stopped)
    ));
    bridge.enable_dictation(new_token);
    bridge
        .send(panel(
            48,
            PanelOp::Dictate(DictationRequest::Cancel { take }),
        ))
        .unwrap();
    assert_eq!(timeout(WAIT, seen.recv()).await.unwrap(), Some("cancel"));
    stop_in_time(bridge).await;
    second.stop().await;
    assert!(seen.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_windows_cannot_send_microphone_controls_to_a_regular_engine() {
    use navak_ipc::{DictationModel, DictationRequest};
    let pipe = unique_pipe("voice-check-run");
    let (calls, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let server = FakeServer::start_with(
        &pipe,
        EventBus::new(),
        Arc::new(VoiceFixture {
            calls,
            release_start: Default::default(),
        }),
    );
    let mut options = options(&pipe);
    options.dictation = crate::engine::DictationInput::Scripted;
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    super::wait_for_state(&mut updates, &super::connected()).await;
    bridge.send(panel(38, PanelOp::McpStatus)).unwrap();
    timeout(WAIT, async {
        loop {
            match updates.recv().await.unwrap() {
                Update::DictationReady(_) => panic!("diagnostic received microphone permission"),
                Update::Panel {
                    request: RequestId(38),
                    outcome: Ok(PanelReply::McpStatus(_)),
                } => break,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    let take = std::num::NonZeroU64::new(1).unwrap();
    for op in [
        DictationRequest::Start {
            take,
            model: DictationModel::Base,
        },
        DictationRequest::Finish { take },
        DictationRequest::Cancel { take },
    ] {
        assert!(matches!(
            bridge.send(panel(46, PanelOp::Dictate(op))),
            Err(crate::engine::SendError::Stopped)
        ));
    }
    stop_in_time(bridge).await;
    server.stop().await;
    assert!(seen.try_recv().is_err());
}

async fn next_panel(
    updates: &mut tokio::sync::mpsc::Receiver<Update>,
) -> (RequestId, Result<PanelReply, ActionError>) {
    timeout(WAIT, async {
        loop {
            match updates.recv().await.expect("the bridge closed its updates") {
                Update::Panel { request, outcome } => return (request, outcome),
                _ => continue,
            }
        }
    })
    .await
    .expect("a panel answer within the limit")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_restart_does_not_hold_up_the_calls_after_it() {
    let pipe = unique_pipe("panel-restart");
    let handler = Arc::new(SlowRestart {
        restart: Duration::from_secs(3),
    });
    let server_task = FakeServer::start_with(&pipe, EventBus::new(), handler);
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge
        .send(panel(1, PanelOp::McpRestart(server())))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    bridge.send(panel(2, PanelOp::McpStatus)).unwrap();
    let started = std::time::Instant::now();
    let first = next_panel(&mut updates).await;
    assert_eq!(first.0, RequestId(2), "the status overtakes the restart");
    assert!(matches!(first.1, Ok(PanelReply::McpStatus(_))));
    assert!(started.elapsed() < Duration::from_secs(2));
    let second = next_panel(&mut updates).await;
    assert_eq!(second, (RequestId(1), Ok(PanelReply::Done)));
    stop_in_time(bridge).await;
    server_task.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_cut_by_a_lost_connection_is_answered_as_unknown() {
    let pipe = unique_pipe("panel-lost");
    let handler = Arc::new(SlowRestart {
        restart: Duration::from_secs(30),
    });
    let server_task = FakeServer::start_with(&pipe, EventBus::new(), handler);
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge
        .send(panel(7, PanelOp::McpRestart(server())))
        .unwrap();
    // Answered, so the restart is surely under way on the connection.
    bridge.send(panel(8, PanelOp::McpStatus)).unwrap();
    assert_eq!(next_panel(&mut updates).await.0, RequestId(8));
    server_task.stop().await;
    let cut = next_panel(&mut updates).await;
    assert_eq!(cut, (RequestId(7), Err(ActionError::Unknown)));
    stop_in_time(bridge).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panel_call_with_no_engine_is_refused() {
    let pipe = unique_pipe("panel-none");
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(panel(3, PanelOp::Resources)).unwrap();
    let refused = next_panel(&mut updates).await;
    assert_eq!(refused, (RequestId(3), Err(ActionError::Unavailable)));
    stop_in_time(bridge).await;
}

/// Counts the restarts it is asked for.
struct CountingRestarts {
    restarts: Arc<std::sync::atomic::AtomicUsize>,
}

impl Handler for CountingRestarts {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::McpRestart(_) => {
                self.restarts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Reply::Done)
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panel_call_during_the_pause_is_refused_and_never_runs_after_reconnect() {
    let pipe = unique_pipe("panel-pause");
    let mut options = options(&pipe);
    options.jitter = Box::new(|_| Duration::from_secs(3));
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    super::wait_for_state(
        &mut updates,
        &crate::engine::LinkState::Unavailable(crate::engine::UnavailableReason::NotRunning),
    )
    .await;
    // Inside the pause now.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let asked = std::time::Instant::now();
    bridge
        .send(panel(5, PanelOp::McpRestart(server())))
        .unwrap();
    let refused = next_panel(&mut updates).await;
    assert_eq!(refused, (RequestId(5), Err(ActionError::Unavailable)));
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "the refusal waited for the pause to end: {:?}",
        asked.elapsed()
    );
    let restarts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler = Arc::new(CountingRestarts {
        restarts: Arc::clone(&restarts),
    });
    let server_task = FakeServer::start_with(&pipe, EventBus::new(), handler);
    super::wait_for_state(&mut updates, &super::connected()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        restarts.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a restart refused during the outage ran after it"
    );
    stop_in_time(bridge).await;
    server_task.stop().await;
}
