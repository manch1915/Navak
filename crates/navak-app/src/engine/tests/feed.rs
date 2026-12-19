//! The feed through the bridge, against a fake engine that answers pages and
//! publishes live output on its bus: answers that come behind more live
//! events than the client buffers still arrive, quick switches leave only
//! the last session subscribed, and no feed request is lost while the
//! bridge lags behind the window.

use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_core::event::{AgentEvent, FeedItem};
use navak_core::model::SessionId;
use navak_ipc::{
    Call, ConnectionContext, ErrorCode, Event, EventBus, Handler, Reply, RpcError, TranscriptPage,
};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::{FakeServer, WAIT, options, stop_in_time, unique_pipe};
use crate::engine::{
    ActionError, Bridge, Command, FeedJob, FeedTicket, FeedUpdate, RequestId, SessionAction, Update,
};

/// Live events the engine writes ahead of an answer: far more than the
/// client below buffers.
const BURST: usize = 64;
/// The client's event buffer in these tests.
const SMALL_BUFFER: usize = 4;

fn session(name: &str) -> SessionId {
    SessionId(name.to_owned())
}

fn piece(session_id: &str, n: usize) -> Event {
    Event::SessionEvent {
        session_id: session(session_id),
        event: AgentEvent::TextDelta {
            text: format!("piece {n}"),
            parent_tool_use_id: None,
        },
        seq: None,
        at: None,
    }
}

/// Pages without items; an older page and an action come only after a
/// burst of live output of session `a`.
struct FeedEngine {
    bus: EventBus,
}

impl FeedEngine {
    fn burst(&self) {
        for n in 0..BURST {
            self.bus.publish(&piece("a", n));
        }
    }
}

impl Handler for FeedEngine {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::SessionsTranscript(query) => {
                let older = query.before.is_some();
                if older {
                    self.burst();
                }
                Ok(Reply::Transcript(TranscriptPage {
                    items: Vec::new(),
                    next_cursor: (!older).then(|| "b1".to_owned()),
                    live: None,
                }))
            }
            Call::SessionsPin(_) => {
                self.burst();
                Err(RpcError::new(ErrorCode::Conflict, "busy"))
            }
            other => Err(RpcError::bad_request(format!(
                "fake does not implement {}",
                other.method()
            ))),
        }
    }
}

fn start(test: &str) -> FakeServer {
    let pipe = unique_pipe(test);
    let bus = EventBus::new();
    let engine = Arc::new(FeedEngine { bus: bus.clone() });
    FakeServer::start_with(&pipe, bus, engine)
}

fn small_buffer_bridge(server: &FakeServer) -> (Bridge, mpsc::Receiver<Update>) {
    let mut options = options(&server.pipe);
    options.client.event_buffer = SMALL_BUFFER;
    options.client.call_timeout = Duration::from_secs(2);
    Bridge::spawn(options).unwrap()
}

fn open(name: &str) -> FeedJob {
    FeedJob::Open {
        session: session(name),
        known: Vec::new(),
    }
}

/// Collects updates until `done` says so; a gap (a reconnection) is
/// recorded, not hidden.
async fn collect_until(
    updates: &mut mpsc::Receiver<Update>,
    limit: Duration,
    mut done: impl FnMut(&Update) -> bool,
) -> (Vec<Update>, bool) {
    let mut seen = Vec::new();
    let end = Instant::now() + limit;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match timeout(left, updates.recv()).await {
            Ok(Some(update)) => {
                let stop = done(&update);
                seen.push(update);
                if stop {
                    return (seen, true);
                }
            }
            Ok(None) | Err(_) => return (seen, false),
        }
    }
}

fn pieces_of(updates: &[Update], name: &str) -> usize {
    updates
        .iter()
        .filter(|update| {
            matches!(update, Update::Event(Event::SessionEvent { session_id, .. }) if session_id.0 == name)
        })
        .count()
}

fn reconnected(updates: &[Update]) -> bool {
    updates.iter().any(|update| matches!(update, Update::Gap))
}

/// Opens the feed of `a` and waits until its live stream is on.
async fn open_a(bridge: &Bridge, updates: &mut mpsc::Receiver<Update>) {
    bridge
        .send(Command::Feed {
            ticket: FeedTicket(1),
            job: open("a"),
        })
        .unwrap();
    let (_, resumed) = collect_until(updates, WAIT, |update| {
        matches!(
            update,
            Update::Feed {
                update: FeedUpdate::Resumed(_),
                ..
            }
        )
    })
    .await;
    assert!(resumed, "the feed of a never opened");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_history_page_behind_a_burst_of_live_output_arrives_without_a_reconnection() {
    let server = start("feed-older-burst");
    let (bridge, mut updates) = small_buffer_bridge(&server);
    open_a(&bridge, &mut updates).await;
    bridge
        .send(Command::Feed {
            ticket: FeedTicket(1),
            job: FeedJob::Older {
                session: session("a"),
                before: "b1".to_owned(),
            },
        })
        .unwrap();
    let (seen, arrived) = collect_until(&mut updates, Duration::from_secs(8), |update| {
        matches!(
            update,
            Update::Feed {
                update: FeedUpdate::Older(_),
                ..
            }
        )
    })
    .await;
    assert!(!reconnected(&seen), "the connection was dropped");
    assert!(arrived, "the older page never arrived");
    assert_eq!(
        pieces_of(&seen, "a"),
        BURST,
        "every live piece, before the page"
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_action_answer_behind_a_burst_of_live_output_arrives_without_a_reconnection() {
    let server = start("action-burst");
    let (bridge, mut updates) = small_buffer_bridge(&server);
    open_a(&bridge, &mut updates).await;
    bridge
        .send(Command::Act(crate::engine::ActionRequest {
            request: RequestId(7),
            session: session("a"),
            action: SessionAction::Pin(true),
        }))
        .unwrap();
    let (seen, answered) = collect_until(&mut updates, Duration::from_secs(8), |update| {
        matches!(
            update,
            Update::ActionDone {
                request: RequestId(7),
                ..
            }
        )
    })
    .await;
    assert!(answered, "the action was never answered");
    let outcome = seen.iter().find_map(|update| match update {
        Update::ActionDone { outcome, .. } => Some(*outcome),
        _ => None,
    });
    assert_eq!(
        outcome,
        Some(Err(ActionError::Busy)),
        "the engine's own answer, not a timeout"
    );
    let (after, _) = collect_until(&mut updates, Duration::from_millis(500), |_| false).await;
    assert!(
        !reconnected(&seen) && !reconnected(&after),
        "the connection was dropped"
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

/// Switching sessions faster than the bridge runs their jobs: each switch
/// retires the opening before it, often before it ran at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quick_switches_leave_only_the_last_session_subscribed() {
    let server = start("feed-quick-switch");
    let (bridge, mut updates) = small_buffer_bridge(&server);
    open_a(&bridge, &mut updates).await;
    let names: Vec<String> = (0..20).map(|n| format!("s{n}")).collect();
    for (n, name) in names.iter().enumerate() {
        bridge
            .send(Command::Feed {
                ticket: FeedTicket(2 + 2 * n as u64),
                job: open(name),
            })
            .unwrap();
        bridge
            .send(Command::Feed {
                ticket: FeedTicket(3 + 2 * n as u64),
                job: open(&format!("{name}-next")),
            })
            .unwrap();
        let (_, resumed) = collect_until(&mut updates, WAIT, |update| {
            matches!(
                update,
                Update::Feed {
                    update: FeedUpdate::Resumed(_),
                    ticket,
                } if ticket.0 == 3 + 2 * n as u64
            )
        })
        .await;
        assert!(resumed, "switch {n} never finished");
    }
    // Only the last opening's session hears anything.
    let mut stray = Vec::new();
    for name in std::iter::once("a".to_owned()).chain(names.iter().cloned()) {
        if server.bus.publish(&piece(&name, 0)) > 0 {
            stray.push(name.clone());
        }
        let next = format!("{name}-next");
        if name != "s19" && server.bus.publish(&piece(&next, 0)) > 0 {
            stray.push(next);
        }
    }
    assert!(stray.is_empty(), "still subscribed: {stray:?}");
    assert_eq!(server.bus.publish(&piece("s19-next", 0)), 1);
    stop_in_time(bridge).await;
    server.stop().await;
}

/// The window closes the feed while a job of it waits for the engine, and
/// nothing else happens on the connection afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_feed_during_a_job_unsubscribes_without_waiting_for_another_event() {
    let server = start("feed-close-during-job");
    let (bridge, mut updates) = small_buffer_bridge(&server);
    open_a(&bridge, &mut updates).await;
    // An older page: its answer waits behind a burst, so the close lands
    // while the job runs.
    bridge
        .send(Command::Feed {
            ticket: FeedTicket(1),
            job: FeedJob::Older {
                session: session("a"),
                before: "b1".to_owned(),
            },
        })
        .unwrap();
    bridge.send(Command::CloseFeed(FeedTicket(2))).unwrap();
    // Let the bridge take both and settle, reading what it forwards.
    let _ = collect_until(&mut updates, Duration::from_millis(1500), |_| false).await;
    assert_eq!(
        server.bus.publish(&piece("a", 0)),
        0,
        "the closed feed's session is still subscribed"
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

/// The bridge takes no commands for a while (it is busy or the system is
/// slow) and the window keeps switching: the latest opening must still
/// reach it.
#[test]
fn the_latest_feed_request_reaches_a_lagging_bridge() {
    let (bridge, mut taken) = Bridge::unstarted();
    let mut refused = 0;
    for n in 1..=40 {
        let command = Command::Feed {
            ticket: FeedTicket(n),
            job: open(&format!("s{n}")),
        };
        if bridge.send(command).is_err() {
            refused += 1;
        }
    }
    let got = taken();
    assert_eq!(refused, 0, "requests refused");
    assert!(
        got.iter().any(|command| matches!(
            command,
            Command::Feed { ticket: FeedTicket(40), job: FeedJob::Open { session, .. } } if session.0 == "s40"
        )),
        "the latest opening was lost: {got:?}"
    );
}

/// A transcript of `u0`..`u999`, served newest first in pages of 200; the
/// cursor is the index of a page's first item.
struct PagedEngine;

impl Handler for PagedEngine {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::SessionsTranscript(query) => {
                let end = match query.before {
                    None => 1000,
                    Some(cursor) => cursor
                        .parse::<usize>()
                        .map_err(|_| RpcError::new(ErrorCode::Conflict, "cursor"))?,
                };
                let start = end.saturating_sub(200);
                Ok(Reply::Transcript(TranscriptPage {
                    items: (start..end)
                        .map(|n| FeedItem {
                            at: None,
                            seq: None,
                            event: AgentEvent::UserMessage {
                                id: Some(format!("u{n}")),
                                text: String::new(),
                                truncated: None,
                                images: Vec::new(),
                            },
                        })
                        .collect(),
                    next_cursor: (start > 0).then(|| start.to_string()),
                    live: None,
                }))
            }
            other => Err(RpcError::bad_request(format!(
                "fake does not implement {}",
                other.method()
            ))),
        }
    }
}

async fn newest_page(updates: &mut mpsc::Receiver<Update>) -> TranscriptPage {
    let (seen, _) = collect_until(updates, WAIT, |update| {
        matches!(
            update,
            Update::Feed {
                update: FeedUpdate::Newest(_),
                ..
            }
        )
    })
    .await;
    seen.into_iter()
        .find_map(|update| match update {
            Update::Feed {
                update: FeedUpdate::Newest(page),
                ..
            } => Some(page),
            _ => None,
        })
        .expect("no newest page")
}

fn first_id(page: &TranscriptPage) -> Option<String> {
    page.items.first().and_then(|item| item.event.item_key())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reload_reads_back_until_it_meets_an_item_the_window_shows() {
    let server = FakeServer::start_with(
        &unique_pipe("feed-read-back"),
        EventBus::new(),
        Arc::new(PagedEngine),
    );
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge
        .send(Command::Feed {
            ticket: FeedTicket(1),
            job: FeedJob::Open {
                session: session("a"),
                known: vec!["m:u450".to_owned()],
            },
        })
        .unwrap();
    let page = newest_page(&mut updates).await;
    assert_eq!(
        page.items.len(),
        600,
        "three pages, the last one meets u450"
    );
    assert_eq!(first_id(&page).as_deref(), Some("m:u400"));
    assert_eq!(page.next_cursor.as_deref(), Some("400"));
    // A first opening names nothing and reads one page.
    bridge
        .send(Command::Feed {
            ticket: FeedTicket(2),
            job: open("a"),
        })
        .unwrap();
    let page = newest_page(&mut updates).await;
    assert_eq!(page.items.len(), 200);
    assert_eq!(first_id(&page).as_deref(), Some("m:u800"));
    stop_in_time(bridge).await;
    server.stop().await;
}
