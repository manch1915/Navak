//! Long polling: the owner filter, pairing, duplicates, stops, pauses and cancellation.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{OWNER, Reply, STRANGER, Server, chat_text, press, private_text};
use navak_telegram::{
    Accepted, Access, ApiError, ButtonError, Buttons, IgnoreReason, Inbound, MAX_WRONG_CODES,
    MemoryButtonStore, MemoryUpdateStore, Owner, PairingEvent, PollConfig, PollEvent, Poller,
    SharedAccess, StopReason, Update, UpdateSource, UpdateStore, WallClock, classify,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

fn owner_access() -> SharedAccess {
    Access::linked(Owner {
        user_id: OWNER,
        chat_id: OWNER,
    })
    .shared()
}

/// The `date` the helpers put on messages.
const SENT_AT: i64 = 1_796_000_000;

/// Defaults with a wall clock one minute after [`SENT_AT`].
fn config() -> PollConfig {
    PollConfig {
        clock: WallClock::fixed(SENT_AT + 60),
        ..PollConfig::default()
    }
}

fn quick() -> PollConfig {
    PollConfig {
        timeout_secs: 1,
        ..config()
    }
}

/// Collects events until `n` arrived, then cancels.
async fn collect(
    rx: &mut mpsc::Receiver<PollEvent>,
    n: usize,
    cancel: &CancellationToken,
) -> Vec<PollEvent> {
    let mut out = Vec::new();
    while out.len() < n {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(mut event)) => {
                if let PollEvent::Update { handled, .. } = &mut event
                    && let Some(receipt) = handled.take()
                {
                    receipt.send(true).unwrap();
                }
                out.push(event);
            }
            _ => break,
        }
    }
    cancel.cancel();
    out
}

fn accepted(events: &[PollEvent]) -> Vec<(i64, Accepted)> {
    events
        .iter()
        .filter_map(|e| match e {
            PollEvent::Update {
                update_id,
                accepted,
                ..
            } => Some((*update_id, accepted.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn only_the_owner_gets_through_and_nobody_is_answered() {
    let batch = json!([
        private_text(1, STRANGER, "/sessions"),
        chat_text(2, OWNER, -500, "group", "/sessions"),
        chat_text(3, OWNER, -600, "supergroup", "hello"),
        { "update_id": 4, "channel_post": { "message_id": 1, "date": 1, "chat": {"id": -700, "type": "channel"}, "text": "x" } },
        private_text(5, OWNER, "/Sessions all"),
        private_text(6, OWNER, "please continue"),
        { "update_id": 7, "message": {
            "message_id": 70, "date": 1_796_000_000, "chat": {"id": OWNER, "type": "private"},
            "from": {"id": OWNER, "is_bot": false, "first_name": "Me"},
            "forward_origin": {"type": "user", "date": 1, "sender_user": {"id": 9, "is_bot": false, "first_name": "Other"}},
            "text": "/stop" } },
        { "update_id": 8, "poll": { "id": "p" } },
        press(9, STRANGER, STRANGER, &"ab".repeat(16)),
        press(10, OWNER, OWNER, "approve:42"),
        { "update_id": 11, "message": {
            "message_id": 110, "date": 1_796_000_000, "chat": {"id": OWNER, "type": "private"},
            "from": {"id": OWNER, "is_bot": false, "first_name": "Me"},
            "voice": {"file_id": "VOICE", "file_unique_id": "u", "duration": 4, "mime_type": "audio/ogg", "file_size": 9000} } },
        { "update_id": 12, "my_chat_member": {
            "chat": {"id": -800, "type": "group", "title": "Room"},
            "from": {"id": STRANGER, "is_bot": false, "first_name": "X"}, "date": 1,
            "old_chat_member": {}, "new_chat_member": {} } },
        { "update_id": 13, "message": {
            "message_id": 130, "date": 1, "chat": {"id": OWNER, "type": "private"},
            "from": {"id": OWNER, "is_bot": false, "first_name": "Me"},
            "via_bot": {"id": 5, "is_bot": true, "first_name": "B"}, "text": "/stop" } },
    ]);
    let server = Server::start(move |i, seen| match seen.method.as_str() {
        "getUpdates" if i == 0 => Reply::ok(batch.clone()),
        "getUpdates" => Reply::ok(json!([])).delayed(Duration::from_millis(50)),
        _ => Reply::ok(json!(true)),
    })
    .await;
    let poller = Poller::new(server.api(), quick(), owner_access());
    let store = MemoryUpdateStore::default();
    let (tx, mut rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let store = store.clone();
        let cancel = cancel.clone();
        async move { poller.run(store, tx, cancel).await }
    });
    // Let the next request go out (it confirms the batch) before stopping.
    let wait_second = async {
        while server.seen().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let never = CancellationToken::new();
    let (events, ()) = tokio::join!(collect(&mut rx, 13, &never), wait_second);
    cancel.cancel();
    assert_eq!(task.await.unwrap(), StopReason::Cancelled);

    let got = accepted(&events);
    let ignored = |r| Accepted::Ignored(r);
    assert_eq!(got[0], (1, ignored(IgnoreReason::Stranger)));
    assert_eq!(got[1], (2, ignored(IgnoreReason::NotPrivate)));
    assert_eq!(got[2], (3, ignored(IgnoreReason::NotPrivate)));
    assert_eq!(got[3], (4, ignored(IgnoreReason::NotPrivate)));
    assert_eq!(
        got[4],
        (
            5,
            Accepted::Owner(Inbound::Command {
                message_id: 50,
                date: 1_796_000_000,
                name: "sessions".into(),
                args: "all".into()
            })
        )
    );
    assert!(
        matches!(&got[5].1, Accepted::Owner(Inbound::Text { text, .. }) if text == "please continue")
    );
    assert!(
        matches!(&got[6].1, Accepted::Owner(Inbound::Forwarded { text: Some(t), .. }) if t == "/stop")
    );
    assert_eq!(got[7], (8, ignored(IgnoreReason::Unsupported)));
    assert_eq!(got[8], (9, ignored(IgnoreReason::Stranger)));
    assert_eq!(got[9], (10, ignored(IgnoreReason::Malformed)));
    assert!(
        matches!(&got[10].1, Accepted::Owner(Inbound::Voice { voice, .. }) if voice.file_id == "VOICE" && voice.file_size == Some(9000))
    );
    assert_eq!(got[11], (12, Accepted::Leave { chat_id: -800 }));
    assert_eq!(got[12], (13, ignored(IgnoreReason::Indirect)));
    // No command came from anyone but the owner, and nothing was sent to anyone.
    assert_eq!(
        got.iter()
            .filter(|(_, a)| matches!(a, Accepted::Owner(Inbound::Command { .. })))
            .count(),
        1
    );
    assert!(server.methods().iter().all(|m| m == "getUpdates"));
    assert_eq!(store.committed_count(), 13);
    // The second request confirmed the whole batch.
    let requests = server.seen();
    assert_eq!(requests[0].body.get("offset"), None);
    assert_eq!(requests[1].body["offset"], json!(14));
    assert_eq!(requests[0].body["timeout"], json!(1));
    assert_eq!(
        requests[0].body["allowed_updates"],
        json!(["message", "callback_query", "my_chat_member"])
    );
}

#[tokio::test]
async fn a_repeated_update_is_processed_once() {
    // The server ignores the offset and keeps sending update 40.
    let server = Server::start(|i, _| {
        let reply = Reply::ok(json!([private_text(40, OWNER, "run tests")]));
        if i == 0 {
            reply
        } else {
            reply.delayed(Duration::from_millis(20))
        }
    })
    .await;
    let poller = Poller::new(server.api(), quick(), owner_access());
    let store = MemoryUpdateStore::default();
    let (tx, mut rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let (store, cancel) = (store.clone(), cancel.clone());
        async move { poller.run(store, tx, cancel).await }
    });
    let never = CancellationToken::new();
    let mut events = collect(&mut rx, 1, &never).await;
    // Wait for several repeats.
    while server.seen().len() < 4 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cancel.cancel();
    task.await.unwrap();
    while let Ok(e) = rx.try_recv() {
        events.push(e);
    }
    assert_eq!(accepted(&events).len(), 1);
    assert_eq!(store.committed_count(), 1);
    assert!(
        server.seen()[1..]
            .iter()
            .all(|s| s.body["offset"] == json!(41))
    );

    // After a restart the stored offset is used and the repeat is still dropped.
    let mut resumed = store.clone();
    assert_eq!(resumed.resume_offset().unwrap(), Some(41));
}

#[tokio::test]
async fn conflict_stops_polling() {
    let server = Server::start(|_, _| {
        Reply::error(
            409,
            "Conflict: terminated by other getUpdates request",
            None,
        )
    })
    .await;
    let poller = Poller::new(server.api(), quick(), owner_access());
    let (tx, _rx) = mpsc::channel(8);
    let stop = tokio::time::timeout(
        Duration::from_secs(10),
        poller.run(MemoryUpdateStore::default(), tx, CancellationToken::new()),
    )
    .await
    .unwrap();
    assert_eq!(stop, StopReason::Conflict);
    assert_eq!(server.seen().len(), 1);
}

#[tokio::test]
async fn revoked_token_stops_polling() {
    let server = Server::start(|_, _| Reply::error(401, "Unauthorized", None)).await;
    let poller = Poller::new(server.api(), quick(), owner_access());
    let (tx, _rx) = mpsc::channel(8);
    let stop = poller
        .run(MemoryUpdateStore::default(), tx, CancellationToken::new())
        .await;
    assert_eq!(stop, StopReason::Unauthorized);
}

#[tokio::test]
async fn cancel_ends_a_request_in_flight() {
    // The server holds every request far longer than the test waits.
    let server = Server::start(|_, _| Reply::ok(json!([])).delayed(Duration::from_secs(600))).await;
    let poller = Poller::new(server.api(), config(), owner_access());
    let (tx, _rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { poller.run(MemoryUpdateStore::default(), tx, cancel).await }
    });
    while server.seen().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = std::time::Instant::now();
    cancel.cancel();
    let stop = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_store_failure_stops_without_confirming() {
    let server = Server::start(|_, _| Reply::ok(json!([private_text(3, OWNER, "x")]))).await;
    let poller = Poller::new(server.api(), quick(), owner_access());
    let store = MemoryUpdateStore::default();
    store.fail_commits(true);
    let (tx, _rx) = mpsc::channel(8);
    let stop = poller.run(store, tx, CancellationToken::new()).await;
    assert!(matches!(stop, StopReason::Store(_)));
    // Only one request: the offset past update 3 was never sent.
    assert_eq!(server.seen().len(), 1);
}

type Scripted = Result<Vec<Update>, ApiError>;
/// When the source was asked, and with which offset.
type Call = (Instant, Option<i64>);

/// A stand-in source with scripted answers; records when it was asked.
#[derive(Clone, Default)]
struct Script {
    replies: Arc<Mutex<VecDeque<Scripted>>>,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Script {
    fn new(replies: Vec<Scripted>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.into())),
            calls: Arc::default(),
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl UpdateSource for Script {
    async fn fetch_updates(
        &self,
        offset: Option<i64>,
        _: &PollConfig,
    ) -> Result<Vec<Update>, ApiError> {
        self.calls.lock().unwrap().push((Instant::now(), offset));
        let next = self.replies.lock().unwrap().pop_front();
        match next {
            Some(reply) => reply,
            // Out of script: hang like an idle long poll.
            None => std::future::pending().await,
        }
    }
}

fn updates(values: Vec<Value>) -> Vec<Update> {
    values
        .into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn too_many_requests_waits_the_retry_after() {
    let script = Script::new(vec![
        Err(ApiError::RetryAfter(Duration::from_secs(30))),
        Ok(updates(vec![private_text(1, OWNER, "hi")])),
    ]);
    let poller = Poller::new(script.clone(), config(), owner_access());
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { poller.run(MemoryUpdateStore::default(), tx, cancel).await }
    });
    assert!(
        matches!(rx.recv().await.unwrap(), PollEvent::Throttled { wait } if wait == Duration::from_secs(30))
    );
    assert!(matches!(
        rx.recv().await.unwrap(),
        PollEvent::Update { update_id: 1, .. }
    ));
    cancel.cancel();
    task.await.unwrap();
    let calls = script.calls();
    assert!(calls[1].0 - calls[0].0 >= Duration::from_secs(30));
    assert!(calls[1].0 - calls[0].0 < Duration::from_secs(31));
}

#[tokio::test(start_paused = true)]
async fn network_trouble_backs_off_and_resets_after_success() {
    let net = || Err(ApiError::Network("connection reset".into()));
    let script = Script::new(vec![
        net(),
        net(),
        net(),
        Ok(Vec::new()),
        net(),
        Ok(Vec::new()),
    ]);
    let poller = Poller::new(script.clone(), config(), owner_access());
    let (tx, mut rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { poller.run(MemoryUpdateStore::default(), tx, cancel).await }
    });
    let mut waits = Vec::new();
    let mut recovered = 0;
    while recovered < 2 {
        match rx.recv().await.unwrap() {
            PollEvent::Trouble { wait, .. } => waits.push(wait.as_secs()),
            PollEvent::Recovered => recovered += 1,
            other => panic!("unexpected {other:?}"),
        }
    }
    cancel.cancel();
    task.await.unwrap();
    assert_eq!(waits, vec![1, 2, 4, 1]);
    let calls = script.calls();
    let gaps: Vec<u64> = calls[..6]
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).as_secs())
        .collect();
    assert_eq!(gaps, vec![1, 2, 4, 0, 1]);
}

#[tokio::test(start_paused = true)]
async fn restart_drops_the_request_in_flight() {
    let script = Script::new(Vec::new());
    let poller = Poller::new(script.clone(), config(), owner_access());
    let control = poller.control();
    let (tx, _rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { poller.run(MemoryUpdateStore::default(), tx, cancel).await }
    });
    while script.calls().is_empty() {
        tokio::task::yield_now().await;
    }
    control.restart();
    while script.calls().len() < 2 {
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    assert_eq!(task.await.unwrap(), StopReason::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn waking_after_a_week_releases_an_old_offset() {
    let mut store = MemoryUpdateStore::default();
    store.commit(999, None).unwrap();
    let script = Script::new(Vec::new());
    let poller = Poller::new(script.clone(), config(), owner_access());
    let control = poller.control();
    let (tx, _rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let run = tokio::spawn({
        let cancel = cancel.clone();
        async move { poller.run(store, tx, cancel).await }
    });
    while script.calls().is_empty() {
        tokio::task::yield_now().await;
    }
    assert_eq!(script.calls()[0].1, Some(1000));
    tokio::time::advance(Duration::from_secs(8 * 24 * 60 * 60)).await;
    control.restart();
    while script.calls().len() < 2 {
        tokio::task::yield_now().await;
    }
    assert_eq!(script.calls()[1].1, None);
    cancel.cancel();
    assert_eq!(run.await.unwrap(), StopReason::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn pairing_takes_one_right_code_and_resists_guessing() {
    let access = Access::unlinked().shared();
    let code = access.lock().unwrap().issue_code(Instant::now()).unwrap();
    let code = code.as_str().to_owned();
    let start = format!("/start {code}");
    let script = Script::new(vec![Ok(updates(vec![
        // The right code in a group does not count and is not an attempt.
        chat_text(1, STRANGER, -500, "group", &start),
        // A stranger chatting does not burn the code.
        private_text(2, STRANGER, "hello"),
        // A wrong code from a stranger.
        private_text(3, STRANGER, "/start ZZZZZZZZ"),
        // The owner with the right code.
        private_text(4, OWNER, &start),
        // The same code again, from anyone, is useless.
        private_text(5, STRANGER, &start),
    ]))]);
    let poller = Poller::new(script, config(), access.clone());
    let (tx, mut rx) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { poller.run(MemoryUpdateStore::default(), tx, cancel).await }
    });
    let events = collect(&mut rx, 5, &cancel).await;
    task.await.unwrap();
    let got: Vec<Accepted> = accepted(&events).into_iter().map(|(_, a)| a).collect();
    assert_eq!(got[0], Accepted::Ignored(IgnoreReason::NotPrivate));
    assert_eq!(got[1], Accepted::Ignored(IgnoreReason::NotLinked));
    assert_eq!(
        got[2],
        Accepted::Pairing(PairingEvent::Wrong {
            remaining: MAX_WRONG_CODES - 1
        })
    );
    let Accepted::Pairing(PairingEvent::Matched(candidate)) = &got[3] else {
        panic!("no match: {:?}", got[3]);
    };
    assert_eq!(candidate.user_id, OWNER);
    assert_eq!(got[4], Accepted::Ignored(IgnoreReason::NotLinked));
    // Linked only after the window confirms.
    assert_eq!(access.lock().unwrap().owner(), None);
    let owner = access
        .lock()
        .unwrap()
        .confirm(OWNER, Instant::now())
        .unwrap();
    assert_eq!(owner.chat_id, OWNER);
}

#[tokio::test(start_paused = true)]
async fn guessing_revokes_the_code_and_expiry_ends_it() {
    let access = Access::unlinked().shared();
    let code = access.lock().unwrap().issue_code(Instant::now()).unwrap();
    let mut batch: Vec<Value> = (1..=i64::from(MAX_WRONG_CODES))
        .map(|i| private_text(i, STRANGER + i, "/start ZZZZZZZZ"))
        .collect();
    batch.push(private_text(
        10,
        OWNER,
        &format!("/start {}", code.as_str()),
    ));
    let script = Script::new(vec![Ok(updates(batch))]);
    let poller = Poller::new(script, config(), access.clone());
    let (tx, mut rx) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let n = MAX_WRONG_CODES as usize + 1;
    let (stop, events) = tokio::join!(
        poller.run(MemoryUpdateStore::default(), tx, cancel.clone()),
        collect(&mut rx, n, &cancel)
    );
    assert_eq!(stop, StopReason::Cancelled);
    let got: Vec<Accepted> = accepted(&events).into_iter().map(|(_, a)| a).collect();
    assert_eq!(got[n - 2], Accepted::Pairing(PairingEvent::Revoked));
    assert_eq!(got[n - 1], Accepted::Ignored(IgnoreReason::NotLinked));

    // A fresh code that runs out before use.
    let code = access.lock().unwrap().issue_code(Instant::now()).unwrap();
    tokio::time::advance(navak_telegram::CODE_TTL).await;
    let script = Script::new(vec![Ok(updates(vec![private_text(
        20,
        OWNER,
        code.as_str(),
    )]))]);
    let poller = Poller::new(script, config(), access.clone());
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let (_, events) = tokio::join!(
        poller.run(MemoryUpdateStore::default(), tx, cancel.clone()),
        collect(&mut rx, 1, &cancel)
    );
    assert_eq!(
        accepted(&events)[0].1,
        Accepted::Ignored(IgnoreReason::NotLinked)
    );
}

#[tokio::test(start_paused = true)]
async fn buttons_resolve_once_and_expire() {
    let now = Instant::now();
    let mut buttons = Buttons::new(MemoryButtonStore::default(), 3, now);
    let fresh = buttons.issue("approve:1", OWNER, now).unwrap();
    let late = buttons.issue("approve:2", OWNER, now).unwrap();
    let script = Script::new(vec![Ok(updates(vec![
        press(1, OWNER, OWNER, &fresh.to_callback_data()),
        press(2, OWNER, OWNER, &fresh.to_callback_data()),
        press(3, STRANGER, STRANGER, &late.to_callback_data()),
    ]))]);
    let poller = Poller::new(script, config(), owner_access());
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let (_, events) = tokio::join!(
        poller.run(MemoryUpdateStore::default(), tx, cancel.clone()),
        collect(&mut rx, 3, &cancel)
    );
    let got = accepted(&events);
    let key_of = |a: &Accepted| match a {
        Accepted::Owner(Inbound::Button { key, .. }) => *key,
        other => panic!("not a press: {other:?}"),
    };
    assert_eq!(
        buttons.resolve(&key_of(&got[0].1), OWNER, now),
        Ok("approve:1")
    );
    assert_eq!(
        buttons.resolve(&key_of(&got[1].1), OWNER, now),
        Err(ButtonError::AlreadyUsed)
    );
    // The stranger's press of a real key never reached the resolver.
    assert_eq!(got[2].1, Accepted::Ignored(IgnoreReason::Stranger));
    tokio::time::advance(navak_telegram::BUTTON_TTL).await;
    assert_eq!(
        buttons.resolve(&late, OWNER, Instant::now()),
        Err(ButtonError::Expired)
    );
}

#[tokio::test(start_paused = true)]
async fn old_messages_from_the_owner_come_as_stale() {
    let old = SENT_AT - 3600;
    let mut voice = private_text(3, OWNER, "");
    voice["message"]["date"] = json!(old);
    voice["message"]["voice"] = json!({"file_id": "V", "duration": 1});
    let mut stale_command = private_text(1, OWNER, "/stop");
    stale_command["message"]["date"] = json!(old);
    let mut stale_text = private_text(2, OWNER, "delete everything");
    stale_text["message"]["date"] = json!(old);
    let script = Script::new(vec![Ok(updates(vec![
        stale_command,
        stale_text,
        voice,
        private_text(4, OWNER, "/sessions"),
    ]))]);
    let poller = Poller::new(script, config(), owner_access());
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let (_, events) = tokio::join!(
        poller.run(MemoryUpdateStore::default(), tx, cancel.clone()),
        collect(&mut rx, 4, &cancel)
    );
    let got = accepted(&events);
    assert!(
        matches!(&got[0].1, Accepted::Stale(Inbound::Command { name, .. }) if name == "stop"),
        "an hour-old command came as {:?}",
        got[0].1
    );
    assert!(
        matches!(&got[1].1, Accepted::Stale(Inbound::Text { .. })),
        "{:?}",
        got[1].1
    );
    assert!(
        matches!(&got[2].1, Accepted::Stale(Inbound::Voice { .. })),
        "{:?}",
        got[2].1
    );
    assert!(
        matches!(&got[3].1, Accepted::Owner(Inbound::Command { .. })),
        "{:?}",
        got[3].1
    );
}

/// One update classified against a linked owner.
fn classify_for_owner(update: Value) -> Accepted {
    let update: Update = serde_json::from_value(update).unwrap();
    let mut access = Access::linked(Owner {
        user_id: OWNER,
        chat_id: OWNER,
    });
    classify(&update, &mut access, Instant::now())
}

/// A private message from the owner with one field changed.
fn owner_message_with(path: &[&str], value: Value) -> Value {
    let mut update = private_text(1, OWNER, "/stop");
    let mut node = &mut update["message"];
    for key in &path[..path.len() - 1] {
        node = &mut node[*key];
    }
    node[path[path.len() - 1]] = value;
    update
}

#[test]
fn each_indirect_sender_check_holds_on_its_own() {
    // Control: the unchanged message is the owner's command.
    assert!(matches!(
        classify_for_owner(private_text(1, OWNER, "/stop")),
        Accepted::Owner(Inbound::Command { .. })
    ));
    let cases = [
        (
            "sender_chat",
            owner_message_with(&["sender_chat"], json!({"id": OWNER, "type": "private"})),
            IgnoreReason::Indirect,
        ),
        (
            "business_connection_id",
            owner_message_with(&["business_connection_id"], json!("bc")),
            IgnoreReason::Indirect,
        ),
        (
            "guest_query_id",
            owner_message_with(&["guest_query_id"], json!("gq")),
            IgnoreReason::Indirect,
        ),
        (
            "from.is_bot",
            owner_message_with(&["from", "is_bot"], json!(true)),
            IgnoreReason::Indirect,
        ),
        (
            "chat.is_direct_messages",
            owner_message_with(&["chat", "is_direct_messages"], json!(true)),
            IgnoreReason::NotPrivate,
        ),
    ];
    let leaks: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, update, reason)| {
            let got = classify_for_owner(update);
            (got != Accepted::Ignored(reason)).then(|| format!("{name}: {got:?}"))
        })
        .collect();
    assert!(
        leaks.is_empty(),
        "checks that let the message through: {leaks:#?}"
    );
}

#[test]
fn the_owner_pressing_a_button_in_a_group_is_refused() {
    let key = "ab".repeat(16);
    // Control: the same press in the private chat is accepted.
    assert!(matches!(
        classify_for_owner(press(1, OWNER, OWNER, &key)),
        Accepted::Owner(Inbound::Button { .. })
    ));
    let mut in_group = press(1, OWNER, OWNER, &key);
    in_group["callback_query"]["message"]["chat"]["type"] = json!("group");
    assert_eq!(
        classify_for_owner(in_group),
        Accepted::Ignored(IgnoreReason::NotPrivate),
        "a press in a group was let through"
    );
}

#[test]
fn a_pairing_candidate_carries_the_id_and_a_missing_username() {
    let mut access = Access::unlinked();
    let now = Instant::now();
    let code = access.issue_code(now).unwrap();
    let mut update = private_text(1, OWNER, &format!("/start {}", code.as_str()));
    update["message"]["from"]
        .as_object_mut()
        .unwrap()
        .remove("username");
    let update: Update = serde_json::from_value(update).unwrap();
    let Accepted::Pairing(PairingEvent::Matched(candidate)) = classify(&update, &mut access, now)
    else {
        panic!("no match");
    };
    assert_eq!(candidate.user_id, OWNER);
    assert_eq!(candidate.username, None);
}
