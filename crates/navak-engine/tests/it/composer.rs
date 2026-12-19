//! What the message composer needs from the engine, end to end: the command
//! list of a session, attachments by path and in pieces, their delivery to
//! the agent, the limits, and the clean-up.

use crate::common;

use common::{TestEnv, next_event, stdout, wait_item};
use navak_core::model::{
    AttachmentKind, CommandKind, CommandSource, CommandsOrigin, QueueStatus, SessionState,
};
use navak_ipc::{ErrorCode, Event, MAX_ATTACHMENT_PIECE_BYTES, PutAttachment};

/// A 3×2 PNG.
const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

fn piece(session: &navak_core::model::SessionId, data: &[u8], last: bool) -> PutAttachment {
    PutAttachment {
        session_id: session.clone(),
        path: None,
        name: Some("notes.txt".to_owned()),
        data: Some(navak_agents::base64::encode(data)),
        upload: None,
        offset: 0,
        last,
    }
}

fn error_code(err: navak_ipc::ClientError) -> ErrorCode {
    match err {
        navak_ipc::ClientError::Rpc(err) => err.code,
        other => panic!("expected an error from the engine, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachments_and_commands_should_reach_the_agent_and_the_client() {
    let mut env = TestEnv::new("composer");
    // A project skill with a description, also reported by the fake agent.
    let skill = env.work.join(".claude").join("skills").join("review");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Review the diff\nargument-hint: [path]\n---\n",
    )
    .unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    // Before any process: read from the directories only.
    let scanned = client.commands(session.id.clone()).await.unwrap();
    assert_eq!(scanned.origin, CommandsOrigin::Scanned);
    assert!(scanned.capabilities.images && scanned.capabilities.steer);

    let picture_path = env.home().join("shot.png");
    std::fs::write(
        &picture_path,
        navak_agents::base64::decode(PNG_3X2).unwrap(),
    )
    .unwrap();
    let picture = client
        .put_attachment(PutAttachment {
            session_id: session.id.clone(),
            path: Some(picture_path.display().to_string()),
            name: None,
            data: None,
            upload: None,
            offset: 0,
            last: true,
        })
        .await
        .unwrap();
    let first = client
        .put_attachment(piece(&session.id, b"hello ", false))
        .await
        .unwrap();
    let mut rest = piece(&session.id, b"world", true);
    rest.upload = Some(first.id.clone());
    rest.offset = 6;
    let notes = client.put_attachment(rest).await.unwrap();
    assert_eq!(
        (
            picture.kind,
            picture.width,
            first.pending,
            notes.pending,
            notes.bytes
        ),
        (AttachmentKind::Image, Some(3), true, false, 11)
    );

    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let sent = client
        .send_with(
            session.id.clone(),
            "",
            false,
            vec![picture.id.clone(), notes.id.clone()],
        )
        .await
        .unwrap();
    let mut seen = Vec::new();
    next_event(&mut events, &mut seen, |event| {
        matches!(event, Event::SessionCommands { .. }).then_some(())
    })
    .await;
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;

    let log = env.fake_log();
    let image_lines: Vec<_> = log.iter().filter(|l| l.starts_with("image ")).collect();
    assert_eq!(image_lines, [&format!("image image/png {}", PNG_3X2.len())]);
    let delivered = env.delivered();
    assert!(
        delivered[0].starts_with("Attached files:\\n- ")
            && delivered[0].contains("- notes.txt: ")
            && delivered[0].ends_with("file.txt"),
        "{delivered:?}"
    );
    assert_eq!(sent.attachments.len(), 2);

    let live = client.commands(session.id.clone()).await.unwrap();
    let entries: Vec<_> = live
        .commands
        .iter()
        .map(|c| (c.name.as_str(), c.kind, c.source.clone(), c.terminal_only))
        .collect();
    assert_eq!(live.origin, CommandsOrigin::Live);
    assert_eq!(
        entries,
        [
            ("compact", CommandKind::Command, CommandSource::Agent, false),
            ("review", CommandKind::Skill, CommandSource::Project, false),
            ("doctor", CommandKind::Command, CommandSource::Agent, true),
        ]
    );
    assert_eq!(live.commands[1].argument_hint.as_deref(), Some("[path]"));

    // Deleting the session deletes its files.
    let attachments_dir = env
        .home()
        .join("data")
        .join("attachments")
        .join(&session.id.0);
    assert!(attachments_dir.is_dir());
    client.sleep(session.id.clone()).await.ok();
    common::wait_state(&client, &session.id, SessionState::Asleep).await;
    let remembered = client.commands(session.id.clone()).await.unwrap();
    assert_eq!(remembered.origin, CommandsOrigin::Remembered);
    client.delete_session(session.id.clone()).await.unwrap();
    assert!(!attachments_dir.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_limits_and_bad_requests_should_have_clear_codes() {
    let mut env = TestEnv::new("composer-limits");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    let oversized_piece = client
        .put_attachment(piece(
            &session.id,
            &vec![b'x'; MAX_ATTACHMENT_PIECE_BYTES + 1],
            true,
        ))
        .await;
    let mut big_picture = navak_agents::base64::decode(PNG_3X2).unwrap();
    big_picture.resize(4 * 1024 * 1024, 0);
    let started = client
        .put_attachment(PutAttachment {
            name: Some("big.png".to_owned()),
            ..piece(&session.id, &big_picture, false)
        })
        .await
        .unwrap();
    let mut second = piece(&session.id, &vec![0; 2 * 1024 * 1024], true);
    second.upload = Some(started.id.clone());
    second.offset = started.bytes;
    let picture_over_limit = client.put_attachment(second).await;
    let relative = client
        .put_attachment(PutAttachment {
            path: Some("relative.txt".to_owned()),
            data: None,
            ..piece(&session.id, b"", true)
        })
        .await;
    let both_missing = client
        .put_attachment(PutAttachment {
            data: None,
            ..piece(&session.id, b"", true)
        })
        .await;
    let unknown = client
        .send_with(session.id.clone(), "x", false, vec!["0".repeat(32)])
        .await;
    let empty = client.send(session.id.clone(), "  ", false).await;
    let no_session = client
        .put_attachment(piece(
            &navak_core::model::SessionId("missing".to_owned()),
            b"x",
            true,
        ))
        .await;

    assert_eq!(
        [
            error_code(oversized_piece.unwrap_err()),
            error_code(picture_over_limit.unwrap_err()),
            error_code(relative.unwrap_err()),
            error_code(both_missing.unwrap_err()),
            error_code(unknown.unwrap_err()),
            error_code(empty.unwrap_err()),
            error_code(no_session.unwrap_err()),
        ],
        [
            ErrorCode::TooLarge,
            ErrorCode::TooLarge,
            ErrorCode::BadRequest,
            ErrorCode::BadRequest,
            ErrorCode::NotFound,
            ErrorCode::BadRequest,
            ErrorCode::NotFound,
        ]
    );
    // The refused picture left nothing behind, and the log names no file.
    let session_dir = env
        .home()
        .join("data")
        .join("attachments")
        .join(&session.id.0);
    let left = std::fs::read_dir(&session_dir).map_or(0, Iterator::count);
    assert_eq!(left, 0);
    let output = env.navak(&["engine", "stop"]);
    assert!(output.status.success(), "{}", stdout(&output));
    let logs = std::fs::read_dir(env.home().join("data").join("logs")).unwrap();
    for log in logs {
        let text = std::fs::read_to_string(log.unwrap().path()).unwrap_or_default();
        assert!(!text.contains("big.png") && !text.contains("relative.txt"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_agent_prints_on_stderr_should_stay_out_of_the_engine_log() {
    let mut env = TestEnv::new("composer-stderr");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    let sent = client
        .send(
            session.id.clone(),
            "say-on-stderr: STDERR-SENTINEL-16",
            false,
        )
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let output = env.navak(&["engine", "stop"]);
    assert!(output.status.success(), "{}", stdout(&output));

    let mut lines = 0;
    for log in std::fs::read_dir(env.home().join("data").join("logs")).unwrap() {
        let text = std::fs::read_to_string(log.unwrap().path()).unwrap_or_default();
        lines += text.lines().count();
        assert!(
            !text.contains("STDERR-SENTINEL-16"),
            "the log holds the agent's stderr"
        );
    }
    assert!(lines > 0, "the engine wrote no log at all");
}
