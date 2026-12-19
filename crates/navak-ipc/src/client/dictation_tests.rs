use std::num::NonZeroU64;

use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt as _;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::time::timeout;

use super::*;
use crate::{DictationModel, DictationProblem, DictationReply, DictationRequest};

const IO_LIMIT: Duration = Duration::from_secs(3);
const SHORT: Duration = Duration::from_millis(70);

fn take() -> NonZeroU64 {
    NonZeroU64::new(937).unwrap()
}

fn start() -> DictationRequest {
    DictationRequest::Start {
        take: take(),
        model: DictationModel::Base,
    }
}

fn finish() -> DictationRequest {
    DictationRequest::Finish { take: take() }
}

fn cancel() -> DictationRequest {
    DictationRequest::Cancel { take: take() }
}

struct Peer {
    reader: BufReader<ReadHalf<NamedPipeServer>>,
    writer: WriteHalf<NamedPipeServer>,
}

impl Peer {
    async fn next(&mut self) -> Request {
        let mut frame = Vec::new();
        assert!(
            timeout(
                IO_LIMIT,
                read_frame(&mut self.reader, &mut frame, DEFAULT_MAX_FRAME_BYTES)
            )
            .await
            .unwrap()
            .unwrap()
        );
        serde_json::from_slice(&frame).unwrap()
    }

    async fn voice(&mut self, expected: DictationRequest) -> u64 {
        let request = self.next().await;
        assert_eq!(request.call, Call::Dictate(expected));
        request.id
    }

    async fn send(&mut self, message: Value) {
        self.writer
            .write_all(&encode_frame(&message, DEFAULT_MAX_FRAME_BYTES).unwrap())
            .await
            .unwrap();
    }

    async fn reply(&mut self, id: u64, value: impl serde::Serialize) {
        self.send(json!({"id": id, "result": value})).await;
    }

    async fn expect_disconnect(&mut self) {
        match timeout(IO_LIMIT, self.reader.fill_buf()).await.unwrap() {
            Ok(bytes) => assert!(bytes.is_empty()),
            Err(error) => assert!(
                matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::UnexpectedEof
                ),
                "{error}"
            ),
        }
    }
}

async fn fixture(name: &str) -> (Arc<Client>, Peer) {
    let mut config = ClientConfig::new("dictation-fixture", "1");
    config.pipe_name = format!(
        r"\\.\pipe\navak-dictation-client-{}-{name}",
        std::process::id()
    );
    config.call_timeout = SHORT;
    let server = crate::server::create_instance(&config.pipe_name, true).unwrap();
    let accept = async {
        server.connect().await.unwrap();
        let (reader, writer) = tokio::io::split(server);
        let mut peer = Peer {
            reader: BufReader::new(reader),
            writer,
        };
        let hello = peer.next().await;
        assert!(matches!(hello.call, Call::Hello(_)));
        peer.reply(
            hello.id,
            Welcome {
                protocol_version: PROTOCOL_VERSION,
                engine_version: "fixture".into(),
                pid: 22,
            },
        )
        .await;
        peer
    };
    let (client, peer) = tokio::join!(Client::connect_with(config), accept);
    (Arc::new(client.unwrap()), peer)
}

#[tokio::test]
async fn a_lost_start_ack_cancels_the_same_take_and_preserves_the_confirmed_connection() {
    let (client, mut peer) = fixture("lost-start").await;
    let serve = async {
        let started = peer.voice(start()).await;
        let cancelled = peer.voice(cancel()).await;
        // A late response to the original request must not count as acknowledgement of cancel.
        peer.reply(started, DictationReply::Recording).await;
        peer.reply(cancelled, DictationReply::Cancelled).await;
    };
    let (result, ()) = tokio::join!(
        client.dictate_with_timeouts(start(), SHORT, IO_LIMIT),
        serve
    );
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(client.is_connected());
}

#[tokio::test]
async fn malformed_unexpected_and_rpc_errors_revoke_start_without_returning_private_text() {
    for (name, response) in [
        (
            "malformed",
            json!({"result": {"state":"recording","private":"fixture-secret"}}),
        ),
        (
            "wrong-state",
            json!({"result": {"state":"finished","text":"fixture-secret"}}),
        ),
        (
            "rpc",
            json!({"error":{"code":"internal","message":"fixture error"}}),
        ),
    ] {
        let (client, mut peer) = fixture(name).await;
        let serve = async {
            let mut message = response;
            message["id"] = json!(peer.voice(start()).await);
            peer.send(message).await;
            let id = peer.voice(cancel()).await;
            peer.reply(id, DictationReply::Cancelled).await;
        };
        let (result, ()) = tokio::join!(
            client.dictate_with_timeouts(start(), IO_LIMIT, IO_LIMIT),
            serve
        );
        let error = result.unwrap_err();
        assert!(!error.to_string().contains("fixture-secret"));
        assert!(client.is_connected());
    }
}

#[tokio::test]
async fn a_missing_cancel_ack_closes_the_pipe_and_all_other_waiters() {
    for (name, request) in [
        ("lost-cleanup", start()),
        ("lost-finish", finish()),
        ("explicit", cancel()),
    ] {
        let (client, mut peer) = fixture(name).await;
        let mut events = client.events();
        let other = client.clone();
        let pending = tokio::spawn(async move {
            other
                .call_with_timeout::<Value>(Call::EngineStatus, IO_LIMIT)
                .await
        });
        assert_eq!(peer.next().await.call, Call::EngineStatus);
        let serve = async {
            let id = peer.voice(request).await;
            if request != cancel() {
                peer.reply(id, json!({"state":"unexpected"})).await;
                peer.voice(cancel()).await;
            }
            peer.expect_disconnect().await;
        };
        let (result, ()) = tokio::join!(client.dictate_with_timeouts(request, SHORT, SHORT), serve);
        assert!(result.is_err());
        assert!(!client.is_connected());
        assert!(matches!(
            pending.await.unwrap(),
            Err(ClientError::Disconnected)
        ));
        assert!(timeout(IO_LIMIT, events.next()).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn a_typed_cancel_failure_closes_the_transport_even_if_the_window_has_moved_on() {
    let (client, mut peer) = fixture("cancel-refused").await;
    let failure = DictationReply::Unavailable {
        reason: DictationProblem::Failed,
    };
    let serve = async {
        let id = peer.voice(cancel()).await;
        peer.reply(id, &failure).await;
        peer.expect_disconnect().await;
    };
    let (result, ()) = tokio::join!(client.dictate(cancel()), serve);
    assert_eq!(result.unwrap(), failure);
    assert!(!client.is_connected());
}

#[tokio::test]
async fn slow_confirmed_calls_and_typed_start_rejections_need_no_recovery() {
    let (client, mut peer) = fixture("typed").await;
    for (request, response) in [
        (
            start(),
            DictationReply::Unavailable {
                reason: DictationProblem::Busy,
            },
        ),
        (start(), DictationReply::Cancelled),
        (start(), DictationReply::Recording),
        (
            finish(),
            DictationReply::Finished {
                text: "fixture".into(),
            },
        ),
    ] {
        let serve = async {
            let id = peer.voice(request).await;
            tokio::time::sleep(SHORT * 2).await;
            peer.reply(id, &response).await;
        };
        let (result, ()) = tokio::join!(client.dictate(request), serve);
        assert_eq!(result.unwrap(), response);
        assert!(client.is_connected());
    }
}

#[tokio::test]
async fn abandoning_an_outstanding_start_closes_its_own_pipe() {
    let (client, mut peer) = fixture("abort").await;
    let window = client.clone();
    let call = tokio::spawn(async move { window.dictate(start()).await });
    peer.voice(start()).await;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    peer.expect_disconnect().await;
    assert!(!client.is_connected());
}
