//! The Bot API client against a stand-in server on 127.0.0.1.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Reply, SECRET, Server, TOKEN, token};
use navak_telegram::{
    ApiConfig, ApiError, BotApi, BotCommand, File, FilteredKeyboard, FilteredText, InlineButton,
    InlineKeyboard, PlainFilter,
};
use serde_json::json;

fn ft(text: &str) -> FilteredText {
    FilteredText::from_filter(&PlainFilter, text)
}

#[tokio::test]
async fn messages_go_as_protected_plain_text() {
    let server = Server::start(|_, seen| match seen.method.as_str() {
        "sendMessage" => Reply::ok(json!({
            "message_id": 55, "date": 1, "chat": {"id": 1001, "type": "private"}
        })),
        _ => Reply::ok(json!(true)),
    })
    .await;
    let api = server.api();
    let keyboard = InlineKeyboard::row(vec![InlineButton {
        text: "Approve".into(),
        callback_data: "00".repeat(16),
    }]);
    let sent = api
        .send_message(
            1001,
            &ft("hello <b>x</b> *y*"),
            Some(&FilteredKeyboard::from_filter(&PlainFilter, keyboard)),
            true,
        )
        .await
        .unwrap();
    assert_eq!(sent.message_id, 55);
    let seen = server.seen();
    let body = &seen[0].body;
    assert_eq!(seen[0].path, format!("/bot{TOKEN}/sendMessage"));
    assert_eq!(body["protect_content"], json!(true));
    assert_eq!(body["disable_notification"], json!(true));
    assert_eq!(body["link_preview_options"]["is_disabled"], json!(true));
    assert!(body.get("parse_mode").is_none());
    assert_eq!(body["text"], json!("hello <b>x</b> *y*"));
    assert_eq!(
        body["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
        json!("00".repeat(16))
    );
}

#[tokio::test]
async fn the_other_methods_send_the_documented_fields() {
    let server = Server::start(|_, seen| match seen.method.as_str() {
        "getMe" => Reply::ok(json!({"id": 424242, "is_bot": true, "first_name": "Navak", "username": "navak_bot"})),
        "getFile" => Reply::ok(json!({"file_id": "f", "file_unique_id": "u", "file_size": 3, "file_path": "voice/a.oga"})),
        "editMessageText" => Reply::error(400, "Bad Request: message is not modified", None),
        _ => Reply::ok(json!(true)),
    })
    .await;
    let api = server.api();
    let me = api.get_me().await.unwrap();
    assert_eq!(me.username.as_deref(), Some("navak_bot"));
    api.edit_message_text(1001, 5, &ft("same"), None)
        .await
        .unwrap();
    api.edit_message_reply_markup(1001, 5, None).await.unwrap();
    api.answer_callback_query("q1", Some(&ft("done")))
        .await
        .unwrap();
    api.delete_message(1001, 5).await.unwrap();
    api.set_my_commands(&[BotCommand::new("sessions", "Sessions").unwrap()])
        .await
        .unwrap();
    api.forbid_groups().await.unwrap();
    api.leave_chat(-100).await.unwrap();
    let file = api.get_file("f").await.unwrap();
    assert_eq!(file.file_path.as_deref(), Some("voice/a.oga"));

    let seen = server.seen();
    let by = |m: &str| seen.iter().find(|s| s.method == m).unwrap().body.clone();
    assert_eq!(
        by("editMessageText")["reply_markup"],
        json!({"inline_keyboard": []})
    );
    assert_eq!(
        by("editMessageReplyMarkup")["reply_markup"],
        json!({"inline_keyboard": []})
    );
    assert_eq!(
        by("answerCallbackQuery"),
        json!({"callback_query_id": "q1", "text": "done"})
    );
    assert_eq!(
        by("deleteMessage"),
        json!({"chat_id": 1001, "message_id": 5})
    );
    assert_eq!(
        by("setMyCommands"),
        json!({"commands": [{"command": "sessions", "description": "Sessions"}]})
    );
    assert_eq!(
        by("setMySettings"),
        json!({"can_join_groups": false, "can_read_all_group_messages": false})
    );
    assert_eq!(by("leaveChat"), json!({"chat_id": -100}));
    assert_eq!(by("getFile"), json!({"file_id": "f"}));
}

#[tokio::test]
async fn status_codes_map_to_their_errors() {
    let server = Server::start(|i, _| match i {
        0 => Reply::error(429, "Too Many Requests: retry after 7", Some(7)),
        1 => Reply::error(
            409,
            "Conflict: terminated by other getUpdates request",
            None,
        ),
        2 => Reply::error(401, "Unauthorized", None),
        3 => Reply::error(400, "Bad Request: chat not found", None),
        _ => Reply {
            status: 502,
            body: b"<html>bad gateway</html>".to_vec(),
            delay: Duration::ZERO,
            length: true,
        },
    })
    .await;
    let api = server.api();
    assert_eq!(
        api.get_me().await.unwrap_err(),
        ApiError::RetryAfter(Duration::from_secs(7))
    );
    assert_eq!(api.get_me().await.unwrap_err(), ApiError::Conflict);
    assert_eq!(api.get_me().await.unwrap_err(), ApiError::Unauthorized);
    assert_eq!(
        api.get_me().await.unwrap_err(),
        ApiError::Api {
            code: 400,
            description: "Bad Request: chat not found".into()
        }
    );
    assert!(matches!(
        api.get_me().await.unwrap_err(),
        ApiError::Api { code: 502, .. }
    ));
}

/// Writer for captured log lines.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_token_appears_in_no_error_debug_or_log() {
    let logs = Captured::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    // A server that echoes the token in its error text, one that is too slow, and a port
    // nobody listens on.
    let echo = Server::start(|_, seen| {
        Reply::error(
            400,
            &format!("Bad Request: path {} rejected", seen.path),
            None,
        )
    })
    .await;
    let slow = Server::start(|_, _| Reply::ok(json!(true)).delayed(Duration::from_secs(30))).await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_base = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);

    let mut errors = Vec::new();
    errors.push(echo.api().get_me().await.unwrap_err());
    let slow_api = BotApi::with_client_builder(
        BotApi::client_builder().no_proxy(),
        token(),
        ApiConfig {
            base_url: slow.base.clone(),
            require_https: false,
            request_timeout: Duration::from_millis(200),
            ..ApiConfig::default()
        },
    )
    .unwrap();
    errors.push(slow_api.get_me().await.unwrap_err());
    let closed_api = BotApi::with_client_builder(
        BotApi::client_builder().no_proxy(),
        token(),
        ApiConfig {
            base_url: closed_base,
            require_https: false,
            ..ApiConfig::default()
        },
    )
    .unwrap();
    errors.push(closed_api.get_me().await.unwrap_err());
    let file = File {
        file_id: "f".into(),
        file_unique_id: "u".into(),
        file_size: None,
        file_path: Some("voice/a.oga".into()),
    };
    errors.push(closed_api.download_file(&file, 1024).await.unwrap_err());
    assert_eq!(errors[1], ApiError::Timeout);
    // Nothing listens: the connection was never set up.
    assert!(matches!(errors[2], ApiError::Connect(_)), "{:?}", errors[2]);

    // The poller logs failures too.
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let cancel = tokio_util::sync::CancellationToken::new();
    let poller = navak_telegram::Poller::new(
        closed_api.clone(),
        navak_telegram::PollConfig {
            backoff_first: Duration::from_millis(1),
            ..navak_telegram::PollConfig::default()
        },
        navak_telegram::Access::unlinked().shared(),
    );
    let stop = cancel.clone();
    let run = poller.run(navak_telegram::MemoryUpdateStore::default(), tx, cancel);
    let watch = async {
        let event = rx.recv().await.unwrap();
        stop.cancel();
        event
    };
    let (_, event) = tokio::join!(run, watch);
    assert!(matches!(event, navak_telegram::PollEvent::Trouble { .. }));

    let mut printed = String::new();
    for e in &errors {
        printed.push_str(&format!("{e} {e:?}\n"));
    }
    printed.push_str(&format!("{:?} {:?} {:?}", echo.api(), closed_api, token()));
    printed.push_str(&format!("{event:?}"));
    let log = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains("telegram polling failed"),
        "nothing was logged: {log}"
    );
    for text in [&printed, &log] {
        assert!(!text.contains(SECRET), "token leaked: {text}");
        assert!(!text.contains("424242:"), "token leaked: {text}");
    }
}

#[tokio::test]
async fn downloads_stop_at_the_limit() {
    let server = Server::start(|i, _| match i {
        0 => Reply {
            status: 200,
            body: b"OggS-small".to_vec(),
            delay: Duration::ZERO,
            length: true,
        },
        1 => Reply {
            status: 200,
            body: vec![7u8; 4096],
            delay: Duration::ZERO,
            length: true,
        },
        _ => Reply {
            status: 200,
            body: vec![7u8; 4096],
            delay: Duration::ZERO,
            length: false,
        },
    })
    .await;
    let api = server.api();
    let file = |size: Option<u64>, path: &str| File {
        file_id: "f".into(),
        file_unique_id: "u".into(),
        file_size: size,
        file_path: Some(path.into()),
    };
    let bytes = api
        .download_file(&file(Some(10), "voice/a.oga"), 1024)
        .await
        .unwrap();
    assert_eq!(bytes, b"OggS-small");
    assert_eq!(
        server.seen()[0].path,
        format!("/file/bot{TOKEN}/voice/a.oga")
    );

    // Announced too large: refused before any request.
    let err = api
        .download_file(&file(Some(5000), "voice/b.oga"), 1024)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ApiError::FileTooLarge {
            size: 5000,
            limit: 1024
        }
    );
    assert_eq!(server.seen().len(), 1);

    // Content-Length over the limit, and a body without a length that runs past it.
    for _ in 0..2 {
        let err = api
            .download_file(&file(None, "voice/c.oga"), 1024)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::FileTooLarge { limit: 1024, .. }),
            "{err:?}"
        );
    }

    // Unusual paths never reach the server.
    for bad in ["../x", "/abs", "a?b"] {
        assert_eq!(
            api.download_file(&file(None, bad), 1024).await.unwrap_err(),
            ApiError::BadFilePath
        );
    }
    assert_eq!(server.seen().len(), 3);
}
