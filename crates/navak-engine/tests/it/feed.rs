//! The session feed through a real engine: transcript pages read from the
//! agent's file, numbered live events, and the join of the two. The fake
//! agent keeps a transcript like Claude Code (`<fake exe>.transcripts`).

// Helpers outside `#[test]` functions fail the test by panicking.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use common::{TestEnv, wait_state};
use navak_core::event::AgentEvent;
use navak_core::model::{SessionId, SessionState};
use navak_ipc::{Client, ErrorCode, Event, EventStream, FeedState};
use tokio::time::{Duration, timeout};

const WAIT: Duration = Duration::from_secs(20);

async fn feed_env(name: &str) -> TestEnv {
    let mut env = TestEnv::new(name);
    let history = env.home().join("history").display().to_string();
    std::fs::write(format!("{}.transcripts", env.fake.display()), history).unwrap();
    env.start_engine().await;
    env
}

/// Applies events to `feed` until the turn ends; returns how many arrived.
async fn apply_turn(feed: &mut FeedState, events: &mut EventStream, id: &SessionId) -> usize {
    let mut seen = 0;
    timeout(WAIT, async {
        loop {
            match events.next().await {
                Some(Event::SessionEvent {
                    session_id,
                    event,
                    seq,
                    at,
                }) if &session_id == id => {
                    seen += 1;
                    let done = matches!(event, AgentEvent::TurnCompleted(_));
                    feed.apply(seq, at, event);
                    if done {
                        return;
                    }
                }
                Some(_) => {}
                None => panic!("the engine closed the connection"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the turn did not end"));
    seen
}

fn kinds(feed: &FeedState) -> Vec<String> {
    feed.items()
        .iter()
        .map(|item| match &item.event {
            AgentEvent::UserMessage { text, .. } => format!("you: {text}"),
            AgentEvent::AssistantMessage { .. } => "answer".to_owned(),
            AgentEvent::TurnCompleted(_) => "end".to_owned(),
            other => format!("{other:?}"),
        })
        .collect()
}

async fn send_and_wait(client: &Client, id: &SessionId, text: &str) {
    let mut events = client.events();
    client
        .resume_events(id.clone(), None)
        .await
        .unwrap_or_else(|e| panic!("resume: {e}"));
    client
        .send(id.clone(), text, false)
        .await
        .unwrap_or_else(|e| panic!("send: {e}"));
    let mut scratch = FeedState::default();
    apply_turn(&mut scratch, &mut events, id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_and_the_live_stream_should_join_without_gaps_or_repeats() {
    let env = feed_env("feed-join").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let id = session.id.clone();
    send_and_wait(&client, &id, "one").await;

    // A window opens the session now: newest page, then the stream after it.
    let viewer = env.client().await;
    let page = viewer.transcript(id.clone(), None, 50).await.unwrap();
    let live = page.live.clone().unwrap();
    let mut feed = FeedState::from_page(page);
    let mut events = viewer.events();
    let resumed = viewer.resume_events(id.clone(), Some(live)).await.unwrap();
    assert!(feed.resumed(&resumed));
    client.send(id.clone(), "two", false).await.unwrap();
    apply_turn(&mut feed, &mut events, &id).await;

    assert_eq!(
        kinds(&feed),
        ["you: one", "answer", "end", "you: two", "answer", "end"]
    );
    // The same message from the file and from the stream has the same id.
    let live_ids: Vec<Option<String>> = feed
        .items()
        .iter()
        .filter(|item| item.seq.is_some())
        .map(|item| item.event.item_key())
        .collect();
    assert!(live_ids.iter().flatten().any(|key| key.starts_with("m:")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sleeping_session_should_be_read_without_waking_it() {
    let env = feed_env("feed-asleep").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let id = session.id.clone();
    send_and_wait(&client, &id, "first").await;
    send_and_wait(&client, &id, "second").await;
    client.sleep(id.clone()).await.unwrap();
    wait_state(&client, &id, SessionState::Asleep).await;

    let newest = client.transcript(id.clone(), None, 2).await.unwrap();
    let cursor = newest
        .next_cursor
        .clone()
        .unwrap_or_else(|| panic!("no older page: {newest:?}"));
    let older = client
        .transcript(id.clone(), Some(cursor), 50)
        .await
        .unwrap();
    let mut feed = FeedState::from_page(newest);
    feed.prepend_page(older);
    let still = client.session(id.clone()).await.unwrap();

    assert_eq!(
        kinds(&feed),
        ["you: first", "answer", "you: second", "answer"]
    );
    assert_eq!(still.state, SessionState::Asleep);
    let bad = client
        .transcript(id.clone(), Some("nonsense".to_owned()), 5)
        .await;
    assert!(matches!(bad, Err(navak_ipc::ClientError::Rpc(e)) if e.code == ErrorCode::BadRequest));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_parts_should_be_not_found_and_a_new_session_an_empty_page() {
    let env = feed_env("feed-missing").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let id = session.id.clone();

    let empty = client.transcript(id.clone(), None, 10).await.unwrap();
    send_and_wait(&client, &id, "hi").await;
    let output = client
        .tool_output(id.clone(), "toolu_none".to_owned())
        .await;
    let picture = client.image(id.clone(), "t:toolu_none:0".to_owned()).await;

    assert!(empty.items.is_empty() && empty.next_cursor.is_none());
    assert_eq!(empty.live.map(|p| p.seq), Some(0));
    for result in [output.err(), picture.err()] {
        assert!(
            matches!(&result, Some(navak_ipc::ClientError::Rpc(e)) if e.code == ErrorCode::NotFound),
            "{result:?}"
        );
    }
}

// ----- review round -----

/// The transcript the fake agent keeps for the test's only session.
fn transcript_file(env: &TestEnv) -> std::path::PathBuf {
    let history = env.home().join("history");
    std::fs::read_dir(&history)
        .unwrap()
        .filter_map(Result::ok)
        .flat_map(|dir| {
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
        })
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|e| e == "jsonl"))
        .unwrap_or_else(|| panic!("no transcript under {}", history.display()))
}

fn append(path: &std::path::Path, line: &str) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(file, "{line}").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn escape_heavy_tool_output_should_still_fit_one_answer() {
    let env = feed_env("feed-escapes").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    send_and_wait(&client, &session.id, "hi").await;
    let record = serde_json::json!({
        "type": "user", "uuid": "r-escape",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_esc",
                                 "content": "\\".repeat(4 * 1024 * 1024)}]},
    });
    append(&transcript_file(&env), &record.to_string());

    let output = client
        .tool_output(session.id.clone(), "toolu_esc".to_owned())
        .await;

    let output = output.unwrap_or_else(|e| panic!("the whole output did not come back: {e}"));
    assert!(output.truncated.is_some() && !output.content.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cursor_into_a_replaced_file_should_be_refused() {
    let env = feed_env("feed-cursor-file").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    send_and_wait(&client, &session.id, "one").await;
    send_and_wait(&client, &session.id, "two").await;
    let newest = client
        .transcript(session.id.clone(), None, 1)
        .await
        .unwrap();
    let cursor = newest.next_cursor.clone().unwrap();
    // The file is replaced by another of the same length, then the old
    // cursor is used.
    let path = transcript_file(&env);
    let before = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(&path, vec![b'\n'; before.len()]).unwrap();

    let older = client
        .transcript(session.id.clone(), Some(cursor), 50)
        .await;

    assert!(
        older.is_err(),
        "a cursor into the old file was served from the new one: {older:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_wrapped_picture_should_fit_one_answer_or_be_refused() {
    let env = feed_env("feed-wrapped-image").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    send_and_wait(&client, &session.id, "hi").await;
    // 4.5 MiB decoded, under the 5 MiB limit; a line break after every four
    // characters makes the escaped answer far larger than a frame.
    let wrapped: String = "QUJD"
        .repeat(1_572_864)
        .as_bytes()
        .chunks(4)
        .map(|c| format!("{}\n", std::str::from_utf8(c).unwrap()))
        .collect();
    let record = serde_json::json!({
        "type": "user", "uuid": "r-wrapped",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_img",
            "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": wrapped}}]}]},
    });
    append(&transcript_file(&env), &record.to_string());

    let picture = client
        .image(session.id.clone(), "t:toolu_img:0".to_owned())
        .await;

    match picture {
        Ok(data) => assert!(!data.data.contains('\n')),
        Err(navak_ipc::ClientError::Rpc(e)) => assert_eq!(e.code, ErrorCode::TooLarge, "{e:?}"),
        Err(other) => panic!("{other}"),
    }
}

/// A tool result carrying `bytes` as its only picture, appended to the
/// session's transcript.
fn append_picture(env: &TestEnv, tool_use_id: &str, bytes: &[u8]) {
    let record = serde_json::json!({
        "type": "user", "uuid": format!("r-{tool_use_id}"),
        "message": {"content": [{"type": "tool_result", "tool_use_id": tool_use_id,
            "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png",
                "data": navak_agents::base64::encode(bytes)}}]}]},
    });
    append(&transcript_file(env), &record.to_string());
}

fn picture_bytes(len: usize, seed: u32) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u32).wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_picture_asked_as_a_file_should_come_as_a_path_to_its_bytes() {
    let mut env = TestEnv::new("feed-image-file");
    let history = env.home().join("history").display().to_string();
    std::fs::write(format!("{}.transcripts", env.fake.display()), history).unwrap();
    // What an earlier engine run left in the cache goes when the engine starts.
    let cache = env.home().join("data").join("feed-images");
    std::fs::create_dir_all(cache.join("old")).unwrap();
    std::fs::write(cache.join("old").join("left.png"), b"x").unwrap();
    env.start_engine().await;
    assert!(!cache.join("old").exists());

    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    send_and_wait(&client, &session.id, "hi").await;
    let bytes = picture_bytes(300_000, 7);
    append_picture(&env, "toolu_file", &bytes);

    let file = client
        .image_file(session.id.clone(), "t:toolu_file:0".to_owned())
        .await
        .unwrap();
    let path = std::path::PathBuf::from(&file.path);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        (file.bytes, file.media_type.as_str(), file.image_id.as_str()),
        (bytes.len() as u64, "image/png", "t:toolu_file:0")
    );
    assert!(path.starts_with(cache.join(&session.id.0)), "{path:?}");
    // The name is the engine's own, not the picture's id.
    assert!(!file.path.contains("toolu_file"));

    // Asked again: the same file, not written again.
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let again = client
        .image_file(session.id.clone(), "t:toolu_file:0".to_owned())
        .await
        .unwrap();
    assert_eq!(again, file);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        written
    );

    // A 1.9 client asks without the flag and still gets the bytes.
    let data = client
        .image(session.id.clone(), "t:toolu_file:0".to_owned())
        .await
        .unwrap();
    assert_eq!(navak_agents::base64::decode(&data.data).unwrap(), bytes);

    let missing = client
        .image_file(session.id.clone(), "t:toolu_none:0".to_owned())
        .await;
    assert!(
        matches!(&missing, Err(navak_ipc::ClientError::Rpc(e)) if e.code == ErrorCode::NotFound),
        "{missing:?}"
    );

    // Deleting the session deletes its pictures.
    client.sleep(session.id.clone()).await.ok();
    wait_state(&client, &session.id, SessionState::Asleep).await;
    client.delete_session(session.id.clone()).await.unwrap();
    assert!(!path.exists());
    assert!(!cache.join(&session.id.0).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attached_picture_should_be_served_as_its_own_file() {
    let env = feed_env("feed-image-attached").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let id = session.id.clone();
    let source = env.home().join("shot.png");
    let bytes = picture_bytes(1000, 3);
    std::fs::write(&source, &bytes).unwrap();
    // Not a real picture by its signature, so it goes as a file: prepend one.
    let mut png = navak_agents::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=",
    )
    .unwrap();
    png.extend_from_slice(&bytes);
    std::fs::write(&source, &png).unwrap();
    let picture = client
        .put_attachment(navak_ipc::PutAttachment {
            session_id: id.clone(),
            path: Some(source.display().to_string()),
            name: None,
            data: None,
            upload: None,
            offset: 0,
            last: true,
        })
        .await
        .unwrap();
    let mut events = client.events();
    client.resume_events(id.clone(), None).await.unwrap();
    client
        .send_with(id.clone(), "look", false, vec![picture.id.clone()])
        .await
        .unwrap();
    let mut scratch = FeedState::default();
    apply_turn(&mut scratch, &mut events, &id).await;

    let page = client.transcript(id.clone(), None, 50).await.unwrap();
    let uuid = page
        .items
        .iter()
        .find_map(|item| match &item.event {
            AgentEvent::UserMessage { id, text, .. } if text == "look" => id.clone(),
            _ => None,
        })
        .unwrap();
    let file = client
        .image_file(id.clone(), format!("u:{uuid}:0"))
        .await
        .unwrap();

    let attachments = env.home().join("data").join("attachments").join(&id.0);
    let path = std::path::PathBuf::from(&file.path);
    assert!(path.starts_with(&attachments), "{path:?}");
    assert_eq!(std::fs::read(&path).unwrap(), png);
    assert_eq!(
        (file.bytes, file.media_type.as_str()),
        (png.len() as u64, "image/png")
    );
    // No copy in the cache.
    assert!(
        !env.home()
            .join("data")
            .join("feed-images")
            .join(&id.0)
            .exists()
    );
}

/// Engine memory around 50 pictures of 5 MB asked as files. Prints the
/// numbers; run by hand: `cargo test -p navak-engine --test it -- --ignored
/// --nocapture feed::engine_memory`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement: writes 330 MB of transcript and takes a while"]
async fn engine_memory_should_stay_in_budget_after_fifty_pictures() {
    const MIB: f64 = 1024.0 * 1024.0;
    let env = feed_env("feed-image-memory").await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    send_and_wait(&client, &session.id, "hi").await;
    let engine = |label: &'static str| {
        let client = &client;
        async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let info = client.resources().await.unwrap().engine;
            println!(
                "{label}: private {:.1} MiB, working set {:.1} MiB",
                info.private_bytes as f64 / MIB,
                info.working_set_bytes as f64 / MIB
            );
            info
        }
    };
    let before = engine("before").await;
    let mut most = 0u64;
    for n in 0..50u32 {
        let bytes = picture_bytes(5_000_000, n);
        let tool = format!("toolu_m{n}");
        append_picture(&env, &tool, &bytes);
        drop(bytes);
        let file = client
            .image_file(session.id.clone(), format!("t:{tool}:0"))
            .await
            .unwrap();
        assert_eq!(file.bytes, 5_000_000);
        if n % 10 == 9 {
            let info = client.resources().await.unwrap().engine;
            most = most.max(info.private_bytes);
        }
    }
    let after = engine("after 50 pictures").await;
    println!("highest sampled private: {:.1} MiB", most as f64 / MIB);
    let (files, bytes) = std::fs::read_dir(
        env.home()
            .join("data")
            .join("feed-images")
            .join(&session.id.0),
    )
    .unwrap()
    .filter_map(Result::ok)
    .fold((0, 0), |(n, b), e| (n + 1, b + e.metadata().unwrap().len()));
    println!("cache: {files} files, {:.1} MiB", bytes as f64 / MIB);
    assert!(
        after.private_bytes < 30 * 1024 * 1024,
        "{before:?} {after:?}"
    );
    assert!(bytes <= 128 * 1024 * 1024);
}
