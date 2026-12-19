//! The send queue against a stand-in API and against the stand-in server.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{OWNER, Reply, SECRET, Server, TOKEN};
use navak_redact::{KnownSecrets, Lang, Redactor, Rules};
use navak_telegram::{
    ANSWER_TTL, ApiError, CHAT_INTERVAL, Dispatcher, DropReason, FilteredKeyboard, FilteredText,
    MAX_TEXT_UNITS, MessageApi, Outgoing, PlainFilter, QueueLimits, RETRY_ATTEMPTS, RedactFilter,
    SendOutcome, utf16_len,
};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Records calls with their time; scripted errors are returned first, per method.
#[derive(Clone, Default)]
struct Recorder {
    calls: Arc<Mutex<Vec<(Instant, String)>>>,
    errors: Arc<Mutex<HashMap<&'static str, VecDeque<ApiError>>>>,
}

impl Recorder {
    fn calls(&self) -> Vec<(Instant, String)> {
        self.calls.lock().unwrap().clone()
    }

    fn named(&self, prefix: &str) -> Vec<Instant> {
        self.calls()
            .into_iter()
            .filter(|(_, w)| w.starts_with(prefix))
            .map(|(t, _)| t)
            .collect()
    }

    fn fail(&self, method: &'static str, error: ApiError) {
        self.errors
            .lock()
            .unwrap()
            .entry(method)
            .or_default()
            .push_back(error);
    }

    fn record(&self, method: &'static str, what: String) -> Result<(), ApiError> {
        self.calls.lock().unwrap().push((Instant::now(), what));
        match self
            .errors
            .lock()
            .unwrap()
            .get_mut(method)
            .and_then(VecDeque::pop_front)
        {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl MessageApi for Recorder {
    async fn send(
        &self,
        chat_id: i64,
        text: &FilteredText,
        _: Option<&FilteredKeyboard>,
        _: bool,
    ) -> Result<i64, ApiError> {
        self.record("send", format!("send {chat_id} {}", text.as_str()))?;
        Ok(i64::try_from(self.calls.lock().unwrap().len()).unwrap())
    }

    async fn edit(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &FilteredText,
        _: Option<&FilteredKeyboard>,
    ) -> Result<(), ApiError> {
        self.record(
            "edit",
            format!("edit {chat_id} {message_id} {}", text.as_str()),
        )
    }

    async fn clear_buttons(&self, chat_id: i64, message_id: i64) -> Result<(), ApiError> {
        self.record("clear", format!("clear {chat_id} {message_id}"))
    }

    async fn delete(&self, chat_id: i64, message_id: i64) -> Result<(), ApiError> {
        self.record("delete", format!("delete {chat_id} {message_id}"))
    }

    async fn answer(&self, query_id: &str, text: Option<&FilteredText>) -> Result<(), ApiError> {
        self.record(
            "answer",
            format!("answer {query_id} {:?}", text.map(FilteredText::as_str)),
        )
    }
}

fn send(tag: u64, text: &str) -> Outgoing {
    Outgoing::Send {
        tag,
        chat_id: OWNER,
        text: text.into(),
        keyboard: None,
        silent: false,
    }
}

fn answer(tag: u64) -> Outgoing {
    Outgoing::Answer {
        tag,
        query_id: format!("q{tag}"),
        text: Some("done".into()),
    }
}

/// Runs a dispatcher over `items` until it drains; returns the outcomes.
async fn drain(api: &Recorder, items: Vec<Outgoing>) -> Vec<SendOutcome> {
    let (in_tx, in_rx) = mpsc::channel(64);
    let (out_tx, mut out_rx) = mpsc::channel(64);
    let task = tokio::spawn(Dispatcher::new(api.clone(), PlainFilter).run(
        in_rx,
        out_tx,
        CancellationToken::new(),
    ));
    for item in items {
        in_tx.send(item).await.unwrap();
    }
    drop(in_tx);
    task.await.unwrap();
    let mut outcomes = Vec::new();
    while let Ok(o) = out_rx.try_recv() {
        outcomes.push(o);
    }
    outcomes
}

#[tokio::test(start_paused = true)]
async fn messages_in_a_chat_keep_a_second_apart_and_answers_go_at_once() {
    let api = Recorder::default();
    let outcomes = drain(
        &api,
        vec![send(1, "one"), send(2, "two"), send(3, "three"), answer(4)],
    )
    .await;
    assert_eq!(outcomes.len(), 4);
    let sends = api.named("send");
    assert_eq!(sends.len(), 3);
    for pair in sends.windows(2) {
        assert!(pair[1] - pair[0] >= CHAT_INTERVAL);
    }
    let answer = api.named("answer")[0];
    assert!(answer < sends[2], "the answer waited for the chat pace");
}

#[tokio::test(start_paused = true)]
async fn a_throttled_send_is_repeated_after_retry_after() {
    let api = Recorder::default();
    api.fail("send", ApiError::RetryAfter(Duration::from_secs(5)));
    let outcomes = drain(&api, vec![send(1, "hello")]).await;
    assert!(matches!(outcomes[0], SendOutcome::Sent { tag: 1, .. }));
    let calls = api.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].0 - calls[0].0 >= Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn a_throttled_answer_waits_its_retry_after() {
    let api = Recorder::default();
    api.fail("answer", ApiError::RetryAfter(Duration::from_secs(5)));
    let outcomes = drain(&api, vec![answer(1), send(2, "hi")]).await;
    let answers = api.named("answer");
    assert_eq!(answers.len(), 2, "answer calls: {answers:?}");
    assert!(
        answers[1] - answers[0] >= Duration::from_secs(5),
        "repeated after {:?}",
        answers[1] - answers[0]
    );
    // The chat message did not wait for the answers' pause.
    assert!(api.named("send")[0] - answers[0] < Duration::from_secs(5));
    assert!(outcomes.contains(&SendOutcome::Done { tag: 1 }));
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_runs_out_is_dropped_with_an_outcome() {
    let api = Recorder::default();
    api.fail("answer", ApiError::RetryAfter(ANSWER_TTL * 3));
    let outcomes = tokio::time::timeout(Duration::from_secs(600), drain(&api, vec![answer(1)]))
        .await
        .expect("the dispatcher never finished");
    assert_eq!(
        outcomes,
        vec![SendOutcome::Dropped {
            tag: 1,
            reason: DropReason::Expired
        }]
    );
    assert_eq!(api.named("answer").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn input_is_not_drained_while_the_queue_is_full() {
    let api = Recorder::default();
    // The chat is held for a long time after the first message.
    api.fail("send", ApiError::RetryAfter(Duration::from_secs(3600)));
    let (in_tx, in_rx) = mpsc::channel(4);
    let (out_tx, mut out_rx) = mpsc::channel(1024);
    let limits = QueueLimits {
        per_chat_units: 1000,
        total_units: 8,
        total_bytes: 1 << 20,
    };
    let dispatcher = Dispatcher::with_settings(api.clone(), PlainFilter, CHAT_INTERVAL, limits);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(dispatcher.run(in_rx, out_tx, cancel.clone()));
    let mut accepted = 0;
    for tag in 0..100 {
        match tokio::time::timeout(Duration::from_secs(1), in_tx.send(send(tag, "x"))).await {
            Ok(Ok(())) => accepted += 1,
            _ => break,
        }
    }
    // Eight queued plus the four the channel holds; the rest waits at the sender.
    assert!(accepted <= 8 + 4 + 1, "accepted {accepted} items");
    cancel.cancel();
    task.await.unwrap();
    while let Ok(o) = out_rx.try_recv() {
        assert!(!matches!(o, SendOutcome::Dropped { .. }), "{o:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn excess_status_edits_get_dropped_outcomes_in_a_full_chat() {
    let api = Recorder::default();
    api.fail("send", ApiError::RetryAfter(Duration::from_secs(3600)));
    let (in_tx, in_rx) = mpsc::channel(64);
    let (out_tx, mut out_rx) = mpsc::channel(1024);
    let limits = QueueLimits {
        per_chat_units: 3,
        total_units: 100,
        total_bytes: 1 << 20,
    };
    let dispatcher = Dispatcher::with_settings(api.clone(), PlainFilter, CHAT_INTERVAL, limits);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(dispatcher.run(in_rx, out_tx, cancel.clone()));
    in_tx.send(send(0, "x")).await.unwrap();
    for id in 1..10u32 {
        in_tx
            .send(Outgoing::EditStatus {
                tag: u64::from(id),
                chat_id: OWNER,
                message_id: i64::from(id),
                text: "x".into(),
                keyboard: None,
            })
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    cancel.cancel();
    task.await.unwrap();
    let mut dropped = 0;
    while let Ok(o) = out_rx.try_recv() {
        if matches!(
            o,
            SendOutcome::Dropped {
                reason: DropReason::QueueFull,
                ..
            }
        ) {
            dropped += 1;
        }
    }
    assert_eq!(dropped, 7);
}

#[tokio::test(start_paused = true)]
async fn accepted_owner_messages_survive_chat_and_byte_pressure_before_deletes_and_edits() {
    let api = Recorder::default();
    api.fail("send", ApiError::RetryAfter(Duration::from_secs(30)));
    let limits = QueueLimits {
        per_chat_units: 3,
        total_units: 8,
        total_bytes: 12,
    };
    let (input, rx) = mpsc::channel(8);
    let (tx, mut results) = mpsc::channel(8);
    for item in [
        send(0, "a"),
        Outgoing::Delete {
            tag: 1,
            chat_id: OWNER,
            message_id: 42,
        },
        Outgoing::EditStatus {
            tag: 2,
            chat_id: OWNER,
            message_id: 43,
            text: "status".into(),
            keyboard: None,
        },
        send(3, "owner"),
        send(4, "next notice"),
    ] {
        input.send(item).await.unwrap();
    }
    drop(input);
    Dispatcher::with_settings(api.clone(), PlainFilter, CHAT_INTERVAL, limits)
        .run(rx, tx, CancellationToken::new())
        .await;
    let mut tags = Vec::new();
    while let Some(result) = results.recv().await {
        match result {
            SendOutcome::Sent { tag, .. } | SendOutcome::Done { tag } => tags.push(tag),
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    assert_eq!(tags, [0, 3, 4, 1, 2]);
    assert_eq!(api.named(&format!("send {OWNER} owner")).len(), 1);
    assert_eq!(api.named(&format!("send {OWNER} next notice")).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_send_that_never_connected_is_repeated() {
    let api = Recorder::default();
    api.fail("send", ApiError::Connect("refused".into()));
    api.fail(
        "send",
        ApiError::Api {
            code: 502,
            description: "Bad Gateway".into(),
        },
    );
    let outcomes = drain(&api, vec![send(1, "hello")]).await;
    assert!(
        matches!(outcomes[0], SendOutcome::Sent { tag: 1, .. }),
        "{outcomes:?}"
    );
    let sends = api.named("send");
    assert_eq!(sends.len(), 3);
    assert!(sends[1] - sends[0] >= Duration::from_secs(1));
    assert!(sends[2] - sends[1] >= Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn repeats_stop_after_the_allowed_attempts() {
    let api = Recorder::default();
    for _ in 0..10 {
        api.fail("delete", ApiError::Network("reset".into()));
    }
    let outcomes = drain(
        &api,
        vec![Outgoing::Delete {
            tag: 1,
            chat_id: OWNER,
            message_id: 5,
        }],
    )
    .await;
    assert!(matches!(outcomes[0], SendOutcome::Failed { tag: 1, .. }));
    assert_eq!(api.named("delete").len(), RETRY_ATTEMPTS as usize);
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_part_is_not_resent_and_the_rest_is_reported() {
    let api = Recorder::default();
    let line = "z".repeat(99);
    let text = [line.as_str(); 100].join("\n"); // three parts
    // The first part goes, the second times out after leaving.
    let outcomes = {
        let api2 = api.clone();
        let (in_tx, in_rx) = mpsc::channel(4);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let task = tokio::spawn(Dispatcher::new(api2, PlainFilter).run(
            in_rx,
            out_tx,
            CancellationToken::new(),
        ));
        in_tx.send(send(1, &text)).await.unwrap();
        // Arm the failure for the second call only.
        while api.named("send").is_empty() {
            tokio::task::yield_now().await;
        }
        api.fail("send", ApiError::Timeout);
        drop(in_tx);
        task.await.unwrap();
        let mut v = Vec::new();
        while let Ok(o) = out_rx.try_recv() {
            v.push(o);
        }
        v
    };
    assert_eq!(
        api.named("send").len(),
        2,
        "a timed-out part was sent again"
    );
    let SendOutcome::Failed {
        tag,
        message_ids,
        unsent,
        maybe_sent,
        ..
    } = &outcomes[0]
    else {
        panic!("not a failure: {outcomes:?}");
    };
    assert_eq!(*tag, 1);
    assert_eq!(message_ids.len(), 1);
    assert_eq!(unsent.len(), 2);
    assert!(*maybe_sent);
    assert!(unsent.iter().all(|p| p.starts_with('z')));
}

#[tokio::test(start_paused = true)]
async fn an_edit_that_timed_out_is_repeated() {
    let api = Recorder::default();
    api.fail("edit", ApiError::Timeout);
    let outcomes = drain(
        &api,
        vec![Outgoing::EditStatus {
            tag: 1,
            chat_id: OWNER,
            message_id: 5,
            text: "working".into(),
            keyboard: None,
        }],
    )
    .await;
    assert_eq!(outcomes, vec![SendOutcome::Done { tag: 1 }]);
    assert_eq!(api.named("edit").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn cancel_stops_the_dispatcher() {
    let api = Recorder::default();
    let (_in_tx, in_rx) = mpsc::channel::<Outgoing>(4);
    let (out_tx, _out_rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(Dispatcher::new(api, PlainFilter).run(in_rx, out_tx, cancel.clone()));
    tokio::task::yield_now().await;
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn long_text_reaches_the_server_in_parts_with_secrets_and_paths_masked() {
    let server = Server::start(|i, _| {
        Reply::ok(
            json!({ "message_id": 100 + i, "date": 1, "chat": {"id": OWNER, "type": "private"} }),
        )
    })
    .await;
    let redactor = Redactor::new(
        Rules::builtin().unwrap(),
        KnownSecrets::from_values([TOKEN]),
        Lang::En,
    );
    let line = "y".repeat(99);
    let mut text = format!("token {TOKEN} in C:\\Users\\owner\\project\\.env\n");
    text.push_str(&[line.as_str(); 60].join("\n"));
    let (in_tx, in_rx) = mpsc::channel(4);
    let (out_tx, mut out_rx) = mpsc::channel(4);
    let dispatcher = Dispatcher::with_settings(
        server.api(),
        RedactFilter::new(redactor),
        Duration::from_millis(10),
        QueueLimits::default(),
    );
    let task = tokio::spawn(dispatcher.run(in_rx, out_tx, CancellationToken::new()));
    in_tx
        .send(Outgoing::Send {
            tag: 9,
            chat_id: OWNER,
            text,
            keyboard: None,
            silent: false,
        })
        .await
        .unwrap();
    drop(in_tx);
    task.await.unwrap();
    assert_eq!(
        out_rx.recv().await.unwrap(),
        SendOutcome::Sent {
            tag: 9,
            message_ids: vec![100, 101]
        }
    );
    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    for request in &seen {
        let text = request.body["text"].as_str().unwrap();
        assert!(utf16_len(text) <= MAX_TEXT_UNITS);
        assert!(!text.contains(SECRET));
        assert!(!text.contains("owner\\project"));
        assert!(request.body.get("parse_mode").is_none());
        assert_eq!(request.body["protect_content"], json!(true));
    }
    let first = seen[0].body["text"].as_str().unwrap();
    assert!(first.contains("‹path›"));
}
