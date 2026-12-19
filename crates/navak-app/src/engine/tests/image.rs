//! A picture of the feed through the bridge: asked for as a file of a 1.10
//! engine, as bytes of an older one or of one whose picture cache is off.

use std::sync::{Arc, Mutex};

use navak_core::model::SessionId;
use navak_ipc::{
    Call, Client, ClientConfig, ConnectionContext, ErrorCode, EventBus, Handler, ImageData,
    ImageFile, Reply, RpcError,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use super::{FakeServer, WAIT, unique_pipe};
use crate::engine::drain::Drain;
use crate::engine::feed::{self, FeedJob, FeedUpdate, ImagePayload};

fn job() -> FeedJob {
    FeedJob::Image {
        session: SessionId("s".to_owned()),
        image_id: "t:x:0".to_owned(),
    }
}

async fn client(pipe: &str) -> Client {
    let mut config = ClientConfig::new("navak-app-test", "0.0.1");
    config.pipe_name = pipe.to_owned();
    timeout(WAIT, Client::connect_with(config))
        .await
        .expect("connected in time")
        .expect("connected")
}

async fn picture(client: &Client) -> ImagePayload {
    let mut drain = Drain::default();
    let mut subscribed = Vec::new();
    let outcome = timeout(
        WAIT,
        feed::run(client, &mut drain, &mut subscribed, &[], &job()),
    )
    .await
    .expect("answered in time")
    .expect("not a broken connection");
    match outcome.update {
        Some(FeedUpdate::Image {
            result: Ok(payload),
            ..
        }) => payload,
        other => panic!("not a picture: {other:?}"),
    }
}

/// Answers `sessions.image` as a file, or refuses files as `unavailable`
/// and gives bytes; records whether each request asked for a file.
struct Pictures {
    files: bool,
    asked: Mutex<Vec<bool>>,
}

impl Handler for Pictures {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        let Call::SessionsImage(query) = call else {
            return Err(RpcError::bad_request("only pictures"));
        };
        self.asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(query.as_file);
        match (query.as_file, self.files) {
            (true, true) => Ok(Reply::ImageFile(ImageFile {
                image_id: query.image_id,
                media_type: "image/png".to_owned(),
                path: r"C:\cache\a.png".to_owned(),
                bytes: 12,
            })),
            (true, false) => Err(RpcError::new(ErrorCode::Unavailable, "cache off")),
            (false, _) => Ok(Reply::Image(ImageData {
                image_id: query.image_id,
                media_type: "image/png".to_owned(),
                data: "AAAA".to_owned(),
            })),
        }
    }
}

async fn with_engine(files: bool) -> (ImagePayload, Vec<bool>) {
    let pipe = unique_pipe("picture");
    let handler = Arc::new(Pictures {
        files,
        asked: Mutex::new(Vec::new()),
    });
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::clone(&handler));
    let client = client(&pipe).await;
    let payload = picture(&client).await;
    drop(client);
    server.stop().await;
    let asked = handler
        .asked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    (payload, asked)
}

#[tokio::test]
async fn a_1_10_engine_gives_the_picture_as_a_file() {
    let (payload, asked) = with_engine(true).await;
    assert!(
        matches!(&payload, ImagePayload::File(file) if file.bytes == 12),
        "{payload:?}"
    );
    assert_eq!(asked, [true]);
}

#[tokio::test]
async fn an_engine_with_its_picture_cache_off_gives_bytes() {
    let (payload, asked) = with_engine(false).await;
    assert!(
        matches!(&payload, ImagePayload::Bytes(data) if data.data == "AAAA"),
        "{payload:?}"
    );
    assert_eq!(asked, [true, false]);
}

/// An engine of protocol 1.9 on `pipe`: answers the handshake and
/// `sessions.image` with bytes, and records every request.
async fn engine_1_9(pipe: &str, requests: Arc<Mutex<Vec<Value>>>) -> tokio::task::JoinHandle<()> {
    let server = navak_ipc::server::create_instance(pipe, true).expect("pipe created");
    tokio::spawn(async move {
        if server.connect().await.is_err() {
            return;
        }
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap_or_default();
            requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(request.clone());
            let result = match request["method"].as_str().unwrap_or_default() {
                "hello" => json!({
                    "protocol_version": {"major": 1, "minor": 9},
                    "engine_version": "0.1.0",
                    "pid": 1
                }),
                "sessions.image" => json!({
                    "image_id": request["params"]["image_id"],
                    "media_type": "image/png",
                    "data": "AAAA"
                }),
                _ => Value::Null,
            };
            let mut out = serde_json::to_vec(&json!({"id": request["id"], "result": result}))
                .unwrap_or_default();
            out.push(b'\n');
            if write.write_all(&out).await.is_err() {
                return;
            }
        }
    })
}

#[tokio::test]
async fn a_1_9_engine_is_asked_for_bytes_and_never_for_a_file() {
    let pipe = unique_pipe("picture-1-9");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let engine = engine_1_9(&pipe, Arc::clone(&requests)).await;
    let client = client(&pipe).await;
    let payload = picture(&client).await;
    drop(client);
    let _ = timeout(WAIT, engine).await;

    assert!(
        matches!(&payload, ImagePayload::Bytes(data) if data.data == "AAAA"),
        "{payload:?}"
    );
    let requests = requests
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let images: Vec<&Value> = requests
        .iter()
        .filter(|request| request["method"] == "sessions.image")
        .collect();
    assert_eq!(images.len(), 1, "{requests:?}");
    assert_ne!(images[0]["params"]["as_file"], json!(true), "{requests:?}");
}
