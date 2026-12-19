//! Bridge tests against a fake engine on a uniquely named pipe.
//!
//! Every wait has a wall-clock limit: a hang fails the test instead of
//! blocking the run. Pauses between attempts are shortened through
//! [`Options`], so no test waits for the production back-off.
// Shared helpers live outside `#[test]` functions, where clippy's test
// exemption does not reach; panicking there is still how a test fails.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use navak_ipc::{
    Call, ClientConfig, ConnectionContext, Event, EventBus, Handler, NoticeLevel, Reply, RpcError,
    ServeError, Server, ServerConfig,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::{Bridge, Command, LinkState, Options, UnavailableReason, Update};

mod actions;
mod engine_wide;
mod feed;
mod image;
mod order;
mod panels;
mod queue;
mod requests;
mod summaries;
mod switches;

const WAIT: Duration = Duration::from_secs(10);
/// A stop must be far quicker than a connect or call timeout.
const STOP_LIMIT: Duration = Duration::from_secs(1);

fn unique_pipe(test: &str) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\navak-app-test-{}-{}-{test}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Quick retries, outages shown at once, never starts an engine.
fn options(pipe: &str) -> Options {
    let mut client = ClientConfig::new("navak-app-test", "0.0.1");
    client.pipe_name = pipe.to_owned();
    client.connect_timeout = Duration::from_secs(5);
    client.call_timeout = Duration::from_secs(5);
    let mut options = Options::new(client, false);
    options.jitter = Box::new(|ceiling| ceiling);
    options.backoff_base = Duration::from_millis(10);
    options.backoff_cap = Duration::from_millis(40);
    options.show_outage_after = Duration::ZERO;
    options
}

/// A launcher that only counts its calls.
fn counting_launcher(options: &mut Options) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    options.launcher = Some(Box::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(4242)
    }));
    calls
}

/// Answers nothing but the calls the server handles itself.
struct FakeEngine;

impl Handler for FakeEngine {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        Err(RpcError::bad_request(format!(
            "fake does not implement {}",
            call.method()
        )))
    }
}

struct FakeServer {
    pipe: String,
    bus: EventBus,
    stop: Arc<Notify>,
    task: JoinHandle<Result<(), ServeError>>,
}

impl FakeServer {
    fn start(test: &str) -> Self {
        Self::start_on(&unique_pipe(test))
    }

    fn start_on(pipe: &str) -> Self {
        Self::start_with(pipe, EventBus::new(), Arc::new(FakeEngine))
    }

    /// A server on `pipe` with its own handler and an event bus the handler
    /// may publish on.
    fn start_with<H: Handler>(pipe: &str, bus: EventBus, handler: Arc<H>) -> Self {
        let mut config = ServerConfig::new("7.7.7");
        config.pipe_name = pipe.to_owned();
        let server = Server::bind(config, bus.clone()).unwrap();
        let stop = Arc::new(Notify::new());
        let signal = Arc::clone(&stop);
        let task = tokio::spawn(server.serve(handler, async move { signal.notified().await }));
        Self {
            pipe: pipe.to_owned(),
            bus,
            stop,
            task,
        }
    }

    /// Publishes `event` until it shows up among `updates`, which proves the
    /// connection is subscribed. Returns what arrived before it.
    async fn publish_until_received(
        &self,
        event: &Event,
        updates: &mut mpsc::Receiver<Update>,
    ) -> Vec<Update> {
        let mut before = Vec::new();
        timeout(WAIT, async {
            loop {
                self.bus.publish(event);
                while let Ok(Some(update)) =
                    timeout(Duration::from_millis(50), updates.recv()).await
                {
                    match update {
                        Update::Event(received) if &received == event => return,
                        other => before.push(other),
                    }
                }
            }
        })
        .await
        .expect("the event never reached the window side");
        before
    }

    async fn stop(self) {
        self.stop.notify_one();
        timeout(WAIT, self.task).await.unwrap().unwrap().unwrap();
        // `serve` has dropped its pipe handles, but tokio closes a handle with a
        // cancelled read or connect only once the runtime's I/O driver has
        // collected the cancellation, which can be after this point. A new
        // server on the same name needs it free (`first_pipe_instance`).
        wait_until("the pipe to be released", || !pipe_exists(&self.pipe)).await;
    }
}

/// Whether any instance of `pipe` is still open. Listing the pipe directory
/// opens none of them, unlike a client connect.
fn pipe_exists(pipe: &str) -> bool {
    let name = pipe.trim_start_matches(r"\\.\pipe\");
    std::fs::read_dir(r"\\.\pipe\")
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| entry.file_name() == name)
}

fn notice(message: &str) -> Event {
    Event::EngineNotice {
        missed_session_events: false,
        level: NoticeLevel::Info,
        message: message.to_owned(),
    }
}

async fn next_update(updates: &mut mpsc::Receiver<Update>) -> Update {
    timeout(WAIT, updates.recv())
        .await
        .expect("no update within the limit")
        .expect("the bridge closed its updates")
}

async fn next_state(updates: &mut mpsc::Receiver<Update>) -> LinkState {
    match next_update(updates).await {
        Update::State(state) => state,
        other => panic!("expected a state change, got {other:?}"),
    }
}

/// Skips updates until `state` arrives.
async fn wait_for_state(updates: &mut mpsc::Receiver<Update>, state: &LinkState) {
    timeout(WAIT, async {
        loop {
            if let Update::State(seen) = next_update(updates).await
                && &seen == state
            {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never reached {state:?}"));
}

async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    timeout(WAIT, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

fn connected() -> LinkState {
    LinkState::Connected {
        engine_version: "7.7.7".to_owned(),
    }
}

/// Shuts the bridge down off the runtime thread and checks it took little time.
async fn stop_in_time(mut bridge: Bridge) {
    let started = Instant::now();
    let stopped = timeout(
        WAIT,
        tokio::task::spawn_blocking(move || bridge.shutdown(STOP_LIMIT)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        stopped,
        "the bridge thread did not end within {STOP_LIMIT:?}"
    );
    assert!(
        started.elapsed() < STOP_LIMIT,
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_and_delivers_engine_events() {
    let server = FakeServer::start("events");
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();

    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);
    assert_eq!(next_state(&mut updates).await, connected());
    let before = server
        .publish_until_received(&notice("hello window"), &mut updates)
        .await;
    assert!(before.is_empty(), "unexpected updates: {before:?}");

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_engine_is_unavailable_and_the_bridge_still_stops() {
    let pipe = unique_pipe("missing");
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();

    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);
    assert_eq!(
        next_state(&mut updates).await,
        LinkState::Unavailable(UnavailableReason::NotRunning)
    );

    // Still alive and taking commands while it keeps retrying.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(bridge.is_running());
    bridge.send(Command::SubscribeAll).unwrap();

    stop_in_time(bridge).await;
    // The thread is gone, so its end of the channel is closed.
    assert!(timeout(WAIT, updates.recv()).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_with_a_live_connection_ends_the_thread_quickly() {
    let server = FakeServer::start("stop");
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();
    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);
    assert_eq!(next_state(&mut updates).await, connected());

    stop_in_time(bridge).await;
    // The engine sees the connection go away; it is not asked to do anything else.
    wait_until("the engine to see no connection", || {
        server.bus.connection_count() == 0
    })
    .await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_is_not_held_up_by_a_full_window_queue() {
    let server = FakeServer::start("full");
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();
    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);
    assert_eq!(next_state(&mut updates).await, connected());

    // Nobody reads `updates` from here on: fill the window queue so the
    // bridge is parked waiting for room.
    let flood = notice("flood");
    timeout(WAIT, async {
        while updates.capacity() != 0 {
            server.bus.publish(&flood);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the window queue never filled");

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_restart_is_survived_with_one_gap_signal() {
    let server = FakeServer::start("restart");
    let pipe = server.pipe.clone();
    let mut options = options(&pipe);
    // Longer than the restart below: the status bar must not change.
    options.show_outage_after = Duration::from_secs(30);
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();
    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);
    assert_eq!(next_state(&mut updates).await, connected());
    let before = server
        .publish_until_received(&notice("before"), &mut updates)
        .await;
    assert!(before.is_empty(), "unexpected updates: {before:?}");

    server.stop().await;
    let server = FakeServer::start_on(&pipe);
    // Arrives only if the new connection subscribed again by itself.
    let before = server
        .publish_until_received(&notice("after"), &mut updates)
        .await;
    let gaps = before.iter().filter(|u| matches!(u, Update::Gap)).count();
    assert_eq!(gaps, 1, "updates before the event: {before:?}");
    assert!(
        before
            .iter()
            .all(|u| matches!(u, Update::Gap | Update::Event(_))),
        "a short outage changed the status bar: {before:?}"
    );
    // No second gap trails behind.
    if let Ok(Some(update)) = timeout(Duration::from_millis(200), updates.recv()).await {
        assert!(matches!(update, Update::Event(_)), "{update:?}");
    }

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_window_started_before_the_engine_connects_when_it_appears() {
    let pipe = unique_pipe("late");
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();
    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);
    assert_eq!(
        next_state(&mut updates).await,
        LinkState::Unavailable(UnavailableReason::NotRunning)
    );

    let server = FakeServer::start_on(&pipe);
    let before = server
        .publish_until_received(&notice("late"), &mut updates)
        .await;
    // The first connection follows no gap.
    assert!(
        matches!(before.as_slice(), [Update::State(state)] if *state == connected()),
        "{before:?}"
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engine_is_started_once_per_outage() {
    let pipe = unique_pipe("launch");
    let mut options = options(&pipe);
    let launches = counting_launcher(&mut options);
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();

    wait_until("the first start", || launches.load(Ordering::SeqCst) == 1).await;
    // Many more failed attempts, still a single start; the window keeps
    // saying it is connecting while the started engine gets its grace.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);

    let server = FakeServer::start_on(&pipe);
    wait_for_state(&mut updates, &connected()).await;
    server.stop().await;

    // A new outage may start the engine again, once.
    wait_until("the second start", || launches.load(Ordering::SeqCst) == 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(launches.load(Ordering::SeqCst), 2);

    stop_in_time(bridge).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_engine_is_not_started_again() {
    let pipe = unique_pipe("busy");
    // One instance, taken by another client: every open reports "busy".
    let server = navak_win::pipe_owner::create_owner_only_pipe(
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1),
        &pipe,
    )
    .unwrap();
    let _occupant = ClientOptions::new().open(&pipe).unwrap();
    server.connect().await.unwrap();

    let mut options = options(&pipe);
    options.client.connect_timeout = Duration::from_millis(100);
    let launches = counting_launcher(&mut options);
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    wait_for_state(
        &mut updates,
        &LinkState::Unavailable(UnavailableReason::Busy),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(launches.load(Ordering::SeqCst), 0);

    stop_in_time(bridge).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_incompatible_engine_is_not_started_again() {
    let pipe = unique_pipe("incompatible");
    // Answers every `hello` (always id 1 on a fresh client) with a version error.
    let mut instance = navak_ipc::server::create_instance(&pipe, true).unwrap();
    let refusing = tokio::spawn({
        let pipe = pipe.clone();
        async move {
            loop {
                instance.connect().await.unwrap();
                let connected = instance;
                instance = navak_ipc::server::create_instance(&pipe, false).unwrap();
                tokio::spawn(async move {
                    let (read, mut write) = tokio::io::split(connected);
                    let mut line = String::new();
                    if BufReader::new(read).read_line(&mut line).await.is_ok() {
                        let refusal = br#"{"id":1,"error":{"code":"unsupported_version","message":"too old"}}"#;
                        let _ = write.write_all(refusal).await;
                        let _ = write.write_all(b"\n").await;
                        let _ = write.flush().await;
                    }
                });
            }
        }
    });

    let mut options = options(&pipe);
    let launches = counting_launcher(&mut options);
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    wait_for_state(
        &mut updates,
        &LinkState::Unavailable(UnavailableReason::Incompatible),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(launches.load(Ordering::SeqCst), 0);

    stop_in_time(bridge).await;
    refusing.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_during_a_long_pause_is_quick() {
    let pipe = unique_pipe("pause");
    let mut options = options(&pipe);
    options.jitter = Box::new(|_| Duration::from_secs(60));
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    assert_eq!(next_state(&mut updates).await, LinkState::Connecting);
    assert_eq!(
        next_state(&mut updates).await,
        LinkState::Unavailable(UnavailableReason::NotRunning)
    );
    // Now inside the 60 s pause.
    tokio::time::sleep(Duration::from_millis(50)).await;
    stop_in_time(bridge).await;
}

#[test]
fn closing_the_window_side_ends_the_thread() {
    let pipe = unique_pipe("dropped");
    let (mut bridge, updates) = Bridge::spawn(options(&pipe)).unwrap();
    drop(updates);
    let started = Instant::now();
    while bridge.is_running() && started.elapsed() < WAIT {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!bridge.is_running());
    assert!(bridge.shutdown(STOP_LIMIT));
}

#[test]
fn client_errors_map_to_reasons_without_raw_text() {
    use navak_ipc::ClientError;
    let pipe = r"\\.\pipe\x".to_owned();
    let cases = [
        (
            ClientError::EngineNotRunning { pipe: pipe.clone() },
            UnavailableReason::NotRunning,
        ),
        (ClientError::Busy { pipe }, UnavailableReason::Busy),
        (
            ClientError::UnsupportedVersion {
                message: "old".to_owned(),
            },
            UnavailableReason::Incompatible,
        ),
        (ClientError::Disconnected, UnavailableReason::ConnectionLost),
        (
            ClientError::Timeout {
                method: "hello",
                timeout: Duration::from_secs(1),
            },
            UnavailableReason::Failed,
        ),
    ];
    for (error, reason) in cases {
        assert_eq!(UnavailableReason::from_error(&error), reason, "{error}");
    }
}

impl Bridge {
    /// A bridge whose thread never runs, and what it would have been given.
    fn unstarted() -> (Self, impl FnMut() -> Vec<Command>) {
        let (commands, mut taken) = mpsc::channel(super::COMMAND_CAPACITY);
        let (_, finished) = std::sync::mpsc::channel();
        let feed = Arc::new(super::FeedInbox::default());
        let inbox = Arc::clone(&feed);
        let bridge = Self {
            commands: Some(commands),
            feed,
            voice: Default::default(),
            finished,
            thread: None,
        };
        let take = move || {
            let mut got = Vec::new();
            while let Ok(command) = taken.try_recv() {
                got.push(command);
            }
            while let Some(command) = inbox.take() {
                got.push(command);
            }
            got
        };
        (bridge, take)
    }
}
