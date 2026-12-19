//! A stand-in Bot API server on 127.0.0.1 and helpers shared by the tests.

#![allow(dead_code, unreachable_pub, missing_docs)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use navak_telegram::{ApiConfig, BotApi, BotToken};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A fake token; never a real one.
pub const TOKEN: &str = "424242:TEST-fake-token-value_0123456789abcdef";
/// Its secret part, which must not leak either.
pub const SECRET: &str = "TEST-fake-token-value_0123456789abcdef";

pub const OWNER: i64 = 1001;
pub const STRANGER: i64 = 2002;

/// One request as the server saw it.
#[derive(Debug, Clone)]
pub struct Seen {
    pub path: String,
    pub method: String,
    pub body: Value,
}

/// What the server answers.
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    /// Pause before answering.
    pub delay: Duration,
    /// Send `Content-Length` (otherwise the body runs to the end of the connection).
    pub length: bool,
}

impl Reply {
    pub fn ok(result: Value) -> Self {
        Self::json(200, json!({ "ok": true, "result": result }))
    }

    pub fn error(code: u16, description: &str, retry_after: Option<u64>) -> Self {
        let mut body = json!({ "ok": false, "error_code": code, "description": description });
        if let Some(secs) = retry_after {
            body["parameters"] = json!({ "retry_after": secs });
        }
        Self::json(code, body)
    }

    pub fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: serde_json::to_vec(&body).unwrap(),
            delay: Duration::ZERO,
            length: true,
        }
    }

    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

type Behaviour = dyn Fn(usize, &Seen) -> Reply + Send + Sync;

pub struct Server {
    pub base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    pub async fn start(behaviour: impl Fn(usize, &Seen) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));
        let behaviour: Arc<Behaviour> = Arc::new(behaviour);
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (behaviour, log, count) = (behaviour.clone(), log.clone(), count.clone());
                tokio::spawn(async move { serve(stream, &*behaviour, &log, &count).await });
            }
        });
        Self { base, seen }
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub fn methods(&self) -> Vec<String> {
        self.seen().into_iter().map(|s| s.method).collect()
    }

    pub fn api(&self) -> BotApi {
        let config = ApiConfig {
            base_url: self.base.clone(),
            require_https: false,
            request_timeout: Duration::from_secs(10),
            ..ApiConfig::default()
        };
        BotApi::with_client_builder(BotApi::client_builder().no_proxy(), token(), config).unwrap()
    }
}

pub fn token() -> BotToken {
    BotToken::new(TOKEN).unwrap()
}

async fn serve(
    mut stream: TcpStream,
    behaviour: &Behaviour,
    log: &Mutex<Vec<Seen>>,
    count: &AtomicUsize,
) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let path = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("")
        .to_owned();
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if stream.read_exact(&mut body).await.is_err() {
        return;
    }
    let method = path.rsplit('/').next().unwrap_or("").to_owned();
    let seen = Seen {
        path,
        method,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    log.lock().unwrap().push(seen.clone());
    let index = count.fetch_add(1, Ordering::SeqCst);
    let reply = behaviour(index, &seen);
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    let mut out = format!(
        "HTTP/1.1 {} X\r\nConnection: close\r\nContent-Type: application/json\r\n",
        reply.status
    );
    if reply.length {
        out.push_str(&format!("Content-Length: {}\r\n", reply.body.len()));
    }
    out.push_str("\r\n");
    let _ = stream.write_all(out.as_bytes()).await;
    let _ = stream.write_all(&reply.body).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

/// A private text message from `from` in its own chat.
pub fn private_text(update_id: i64, from: i64, text: &str) -> Value {
    json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id * 10,
            "date": 1_796_000_000,
            "chat": { "id": from, "type": "private", "first_name": "Name" },
            "from": { "id": from, "is_bot": false, "first_name": "Name", "username": "name" },
            "text": text,
        }
    })
}

/// A message in a group or channel from `from`.
pub fn chat_text(update_id: i64, from: i64, chat_id: i64, kind: &str, text: &str) -> Value {
    json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id * 10,
            "date": 1_796_000_000,
            "chat": { "id": chat_id, "type": kind, "title": "Room" },
            "from": { "id": from, "is_bot": false, "first_name": "Name" },
            "text": text,
        }
    })
}

/// A button press.
pub fn press(update_id: i64, from: i64, chat_id: i64, data: &str) -> Value {
    json!({
        "update_id": update_id,
        "callback_query": {
            "id": format!("q{update_id}"),
            "from": { "id": from, "is_bot": false, "first_name": "Name" },
            "chat_instance": "ci",
            "message": {
                "message_id": 77,
                "date": 1_796_000_000,
                "chat": { "id": chat_id, "type": "private" },
            },
            "data": data,
        }
    })
}
